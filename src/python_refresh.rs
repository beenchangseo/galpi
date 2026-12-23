//! Python: whose calls to judge again after an edit.
//!
//! What a call links to (`python_types.rs`) depends on definitions, and each of them is come by through a name: one the call writes, or one written by a definition a name led to before.
//! So starting from the definitions an edit changed, every definition that writes the name of a changed one counts as changed too. The files whose calls write the name of any of them are judged again.
//! Names are followed, not types: some files are judged again for nothing, but none is left out.
//! - A name of a file's top level is followed to other files through their import rows. A member is looked for by its name alone.
//! - pytest gives a parameter the fixture of its name. The name of a parameter leads to the function of that name wherever it is, and a `conftest.py` to the files below it.
//! - A member can be read without its name being written: `with` reads `__enter__`, an overload is chosen by the members a protocol asks for, a named tuple is taken apart by places. Then its class counts as changed.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rusqlite::Connection;

use crate::index::widen_sql;
use crate::lang;
use crate::python_read::split;
use crate::python_types::{Def, asked_outside, defs};

type Read<T> = rusqlite::Result<T>;
/// A definition of a file by its name and owner: a class, `` for the file's top level, `^` for a function.
pub(crate) type Moved = (i64, String, String);

const INSIDE: &str = "^";
/// Stands for every name a star import brings.
pub(crate) const STAR: &str = "*";

/// What other files can read of a file.
pub(crate) struct Told {
    /// Its definitions by the names around them, numbered where a name is defined more than once.
    defs: BTreeMap<String, (String, String, String)>,
    /// What its imports bring, by local name and owner (`bound`).
    brought: BTreeMap<(String, String), Vec<String>>,
}

/// The name a definition is looked up by with its owner.
fn owner(defs: &[Def], def: &Def) -> String {
    match def.above.map(|above| &defs[above as usize]) {
        None => String::new(),
        Some(above) if above.kind == 'C' => above.name.to_string(),
        Some(_) => INSIDE.to_string(),
    }
}

/// The name an import row gives a meaning, and its owner.
pub(crate) fn bound(local: &str) -> (&str, &'static str) {
    match local.split_once(':') {
        // An import inside a function is written with the name it has in its module.
        Some((_, name)) => (name.split('.').next().unwrap_or(name), INSIDE),
        None if local.is_empty() => (STAR, ""),
        None => (local.split('.').next().unwrap_or(""), ""),
    }
}

/// An import row that says what a name of its file means (`bound`).
struct Brought {
    local: String,
    owner: &'static str,
    name: String,
    spec: String,
    target: Option<i64>,
    def_file: Option<i64>,
    def_name: Option<String>,
}

fn brought(tx: &Connection, file: i64) -> Read<Vec<Brought>> {
    let mut rows = tx.prepare_cached("SELECT local, name, spec || ' ' || COALESCE(other, ''), target, def_file, def_name FROM import WHERE file = ?1 ORDER BY rowid")?;
    let rows = rows.query_map([file], |row| {
        let (local, owner) = bound(row.get_ref(0)?.as_str()?);
        Ok(Brought { local: local.to_string(), owner, name: row.get(1)?, spec: row.get(2)?, target: row.get(3)?, def_file: row.get(4)?, def_name: row.get(5)? })
    })?;
    rows.collect()
}

/// The name of a module in its package, which leads to it without an import row.
pub(crate) fn member(tx: &Connection, file: i64) -> Read<Option<Moved>> {
    let mut found = tx.prepare_cached(&format!("SELECT p.id, f.path FROM file f CROSS JOIN file p ON p.path = {} WHERE f.id = ?1", lang::sql_package("f.path")))?;
    let mut rows = found.query([file])?;
    let Some(row) = rows.next()? else { return Ok(None) };
    let path: String = row.get(1)?;
    let Some(lang) = lang::of(&path) else { return Ok(None) };
    let package = lang.package_init.iter().find_map(|init| path.strip_suffix(init)?.strip_suffix('/'));
    let module = package.or_else(|| lang.module_suffixes.iter().find_map(|end| path.strip_suffix(end))).unwrap_or(&path);
    Ok(Some((row.get(0)?, module.rsplit('/').next().unwrap_or(module).to_string(), String::new())))
}

pub(crate) fn told(tx: &Connection, file: i64) -> Read<Told> {
    let every = defs(tx, file)?;
    let (mut paths, mut times): (Vec<String>, HashMap<String, usize>) = (Vec::new(), HashMap::new());
    let mut told = Told { defs: BTreeMap::new(), brought: BTreeMap::new() };
    for def in &every {
        let path = format!("{}.{}", def.above.map_or("", |above| &paths[above as usize]), def.name);
        let nth = times.entry(path.clone()).or_default();
        *nth += 1;
        paths.push(format!("{path}~{nth}"));
        told.defs.insert(paths[paths.len() - 1].clone(), (def.name.to_string(), owner(&every, def), def.written.to_string()));
    }
    for row in brought(tx, file)? {
        let written = format!("{} {} {:?} {:?} {:?}", row.spec, row.name, row.target, row.def_file, row.def_name);
        told.brought.entry((row.local, row.owner.to_string())).or_default().push(written);
    }
    let mut rows = tx.prepare_cached("SELECT name, local, from_spec, from_file, from_other, from_name FROM export WHERE file = ?1 ORDER BY rowid")?;
    let mut rows = rows.query([file])?;
    while let Some(row) = rows.next()? {
        let written = (1..6).map(|at| row.get::<_, rusqlite::types::Value>(at).map(|value| format!("{value:?}"))).collect::<Read<Vec<_>>>()?;
        told.brought.entry((row.get(0)?, String::new())).or_default().push(written.join(" "));
    }
    Ok(told)
}

/// A class's text without its fields, and each field with its text. The calls a text names follow it.
fn parts(written: &str) -> (Vec<&str>, Vec<(&str, Vec<&str>)>) {
    fn with_calls<'t>(mut texts: Vec<&'t str>, calls: &[&'t str]) -> Vec<&'t str> {
        if texts.iter().any(|text| text.contains('#')) {
            texts.extend(calls);
        }
        texts
    }
    let pieces = split(written, ';');
    let calls = pieces.get(6..).unwrap_or_default();
    let mut head: Vec<&str> = pieces.iter().take(5).copied().collect();
    // A named tuple is taken apart by the places of its fields.
    let by_place = head.get(3).is_some_and(|bases| bases.contains("NamedTuple"));
    let mut fields = Vec::new();
    for one in split(pieces.get(5).copied().unwrap_or(""), ',').into_iter().filter(|one| !one.is_empty()) {
        let one = one.trim_start_matches('.');
        let end = one.find([':', '=']).unwrap_or(one.len());
        fields.push((&one[..end], with_calls(vec![&one[end..]], calls)));
        if by_place {
            head.push(one);
        }
    }
    (with_calls(head, calls), fields)
}

/// The names a function gives a meaning besides its own: those it declares global and sets, and the one a decorator gives it (`fixture(name="x")`).
fn sets(written: &str) -> Vec<&str> {
    let pieces = if written.starts_with('F') { split(written, ';') } else { Vec::new() };
    let piece = |at: usize| split(pieces.get(at).copied().unwrap_or(""), ',');
    let globals = piece(8).into_iter().filter_map(|one| Some(one.split_once('=')?.0));
    let named = piece(5).into_iter().filter_map(|by| {
        let call = pieces.get(9 + by.strip_prefix('#')?.parse::<usize>().ok()?)?;
        call.split_once("name=\"")?.1.split('"').next()
    });
    globals.chain(named).collect()
}

/// The definitions that differ, by name and owner. None: any name may mean something else.
pub(crate) fn moved(before: &Told, after: &Told) -> Option<BTreeSet<(String, String)>> {
    let mut names = BTreeSet::new();
    for (local, owner) in before.brought.keys().chain(after.brought.keys()) {
        let key = (local.clone(), owner.clone());
        if before.brought.get(&key) != after.brought.get(&key) {
            if local == STAR {
                return None;
            }
            names.insert(key);
        }
    }
    for path in before.defs.keys().chain(after.defs.keys()) {
        let (old, new) = (before.defs.get(path), after.defs.get(path));
        if old == new {
            continue;
        }
        if let (Some((name, owner, old)), Some((.., new))) = (old, new) {
            if old.starts_with('C') && new.starts_with('C') {
                let ((one, fields), (other, more)) = (parts(old), parts(new));
                if one != other {
                    names.insert((name.clone(), owner.clone()));
                }
                let of = |fields: &[(&str, Vec<&str>)], name: &str| fields.iter().filter(|(field, _)| *field == name).map(|(_, texts)| texts.concat()).collect::<Vec<_>>();
                names.extend(fields.iter().chain(&more).filter(|(field, _)| of(&fields, field) != of(&more, field)).map(|(field, _)| (field.to_string(), name.clone())));
                continue;
            }
        }
        for (name, owner, written) in [old, new].into_iter().flatten() {
            names.insert((name.clone(), owner.clone()));
            names.extend(sets(written).into_iter().map(|name| (name.to_string(), String::new())));
        }
    }
    Some(names)
}

/// How a text can lead to a definition.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key<'t> {
    /// A name written in this file.
    Plain(i64, &'t str),
    /// `^.m/x`: a parameter of a method of the class itself.
    Own(i64, &'t str, &'t str),
    /// `.name` written anywhere.
    Member(&'t str),
    /// `^m/x`: a parameter of a method takes its type from the method of an ancestor when it has none of its own.
    Above(&'t str),
    /// `^f/x`: the fixture named x gives the parameter its value.
    Given(&'t str),
}

fn is_special(name: &str) -> bool {
    name.starts_with("__") && name.ends_with("__")
}

/// The names a text writes. `class`: the class it is the text of.
fn keys<'t>(text: &'t str, file: i64, class: &'t str, out: &mut impl FnMut(Key<'t>)) {
    let bytes = text.as_bytes();
    let word = |at: usize| bytes[at..].iter().position(|b| !(b.is_ascii_alphanumeric() || *b == b'_' || *b >= 0x80)).unwrap_or(bytes.len() - at);
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            // A literal can name a member: `x["name"]` of a typed dict.
            b'"' => {
                let end = text[at + 1..].find('"').map_or(bytes.len(), |more| at + 1 + more);
                out(Key::Member(&text[at + 1..end]));
                at = end + 1;
            }
            b'\'' => at += 2,
            b'&' => at += text[at..].find(':').unwrap_or(0) + 1,
            b'!' => at += 1 + word(at + 1),
            b'/' => {
                let end = at + 1 + word(at + 1);
                out(Key::Given(&text[at + 1..end]));
                at = end;
            }
            b'0'..=b'9' => at += word(at),
            _ => {
                let length = word(at);
                if length == 0 {
                    at += 1;
                    continue;
                }
                let (before, name, next) = (&text[..at], &text[at..at + length], &text[at + length..]);
                at += length;
                // The name of an argument, a parameter or a field.
                if next.starts_with(':') || next.starts_with('=') && !next.starts_with("==") {
                    continue;
                }
                let of_method = before.ends_with('^') || before.ends_with("^.");
                match before.ends_with('.') {
                    true if of_method => out(Key::Own(file, class, name)),
                    true => out(Key::Member(name)),
                    false => out(Key::Plain(file, name)),
                }
                // A special method of an ancestor counts through its class.
                if of_method && !is_special(name) {
                    out(Key::Above(name));
                }
            }
        }
    }
}

/// A definition or a field: its file, name and owner.
type Place<'t> = (i64, &'t str, &'t str);

/// Which definitions write which names.
#[derive(Default)]
struct Writing<'t> {
    places: Vec<Place<'t>>,
    /// The top-level names a function of `places` sets.
    sets: HashMap<u32, Vec<&'t str>>,
    by: HashMap<Key<'t>, Vec<u32>>,
}

impl<'t> Writing<'t> {
    fn add(&mut self, place: Place<'t>, texts: &[&'t str]) {
        let at = self.places.len() as u32;
        self.places.push(place);
        for text in texts {
            keys(text, place.0, place.2, &mut |key| {
                let every = self.by.entry(key).or_default();
                if every.last() != Some(&at) {
                    every.push(at);
                }
            });
        }
    }
}

/// The members protocols of the repository and of the library ask for.
/// shortcut: a protocol whose bases do not spell Protocol (imported by another name) is not seen; follow the import rows if one turns up.
fn asked(tx: &Connection) -> Read<HashSet<String>> {
    let mut names: HashSet<String> = asked_outside().map(str::to_string).collect();
    let files: Vec<i64> = tx.prepare_cached("SELECT DISTINCT file FROM symbol WHERE written LIKE 'C;%Protocol%'")?.query_map([], |row| row.get(0))?.collect::<Read<_>>()?;
    for file in files {
        let every = defs(tx, file)?;
        let protocol = |def: &Def| def.kind == 'C' && split(&def.written, ';').get(3).is_some_and(|bases| bases.contains("Protocol"));
        names.extend(every.iter().filter(|def| def.above.is_some_and(|above| protocol(&every[above as usize]))).map(|def| def.name.to_string()));
        names.extend(every.iter().filter(|def| protocol(def)).flat_map(|def| parts(&def.written).1).map(|(field, _)| field.to_string()));
    }
    Ok(names)
}

/// The files whose calls can link to something else since these definitions changed. That the calls of an edited file themselves changed is the caller's to know. None: more than `most` files depend on the edited ones.
pub(crate) fn again(tx: &Connection, moved: &[Moved], most: usize) -> Read<Option<Vec<i64>>> {
    let edited: BTreeSet<i64> = moved.iter().map(|(file, ..)| *file).collect();
    let seeds: Vec<String> = edited.into_iter().map(|file| format!("({file})")).collect();
    let sql = format!("WITH RECURSIVE hit(file) AS (VALUES {} {}) SELECT file FROM hit LIMIT {}", seeds.join(","), widen_sql(), most.saturating_add(1).min(i64::MAX as usize));
    let hit: Vec<i64> = tx.prepare(&sql)?.query_map([], |row| row.get(0))?.collect::<Read<_>>()?;
    if hit.len() > most {
        return Ok(None);
    }
    let every: Vec<(i64, Vec<Def>, Vec<String>)> = hit
        .iter()
        .map(|&file| {
            let defs = defs(tx, file)?;
            let owners = defs.iter().map(|def| owner(&defs, def)).collect();
            Ok((file, defs, owners))
        })
        .collect::<Read<_>>()?;
    let imports: Vec<(i64, Vec<Brought>)> = hit.iter().map(|&file| Ok((file, brought(tx, file)?))).collect::<Read<_>>()?;

    let mut writing = Writing::default();
    let mut classes: HashMap<(i64, &str), Vec<&str>> = HashMap::new();
    for (file, defs, owners) in &every {
        for (def, owner) in defs.iter().zip(owners) {
            let place = (*file, &*def.name, &**owner);
            if def.kind == 'C' {
                classes.entry((*file, &def.name)).or_default().push(owner);
                let (head, fields) = parts(&def.written);
                writing.add(place, &head);
                for (field, texts) in fields {
                    writing.add((*file, field, &*def.name), &texts);
                }
                continue;
            }
            let mut texts = split(&def.written, ';');
            if def.kind == 'F' && texts.len() > 3 {
                // The names of the parameters are not names of the file.
                let params = split(texts.remove(3), ',');
                texts.extend(params.into_iter().map(|one| one.trim_start_matches('*').trim_start_matches(|c: char| c.is_alphanumeric() || c == '_')));
                let names = sets(&def.written);
                if !names.is_empty() {
                    writing.sets.insert(writing.places.len() as u32, names);
                }
            }
            writing.add(place, &texts);
        }
    }
    // What an import row brings, by the file and name it leads to.
    let mut leads: HashMap<(i64, &str), Vec<Place>> = HashMap::new();
    let mut stars: HashMap<i64, Vec<i64>> = HashMap::new();
    for (file, rows) in &imports {
        for row in rows {
            let place = (*file, &*row.local, row.owner);
            if row.local == STAR {
                row.target.into_iter().for_each(|target| stars.entry(target).or_default().push(*file));
                continue;
            }
            if let (Some(def_file), Some(def_name)) = (row.def_file, &row.def_name) {
                leads.entry((def_file, def_name)).or_default().push(place);
            }
            if let Some(target) = row.target {
                leads.entry((target, &row.name)).or_default().push(place);
            }
        }
    }

    let asked = asked(tx)?;
    let (mut known, mut seen): (HashSet<Key>, HashSet<Place>) = Default::default();
    let mut todo: Vec<Place> = moved.iter().map(|(file, name, owner)| (*file, &**name, &**owner)).collect();
    while let Some((file, name, owner)) = todo.pop() {
        if !seen.insert((file, name, owner)) {
            continue;
        }
        let mut leading = vec![Key::Plain(file, name)];
        match owner {
            INSIDE => {}
            "" => {
                leading.extend([Key::Member(name), Key::Given(name)]);
                todo.extend(leads.get(&(file, name)).into_iter().flatten());
                todo.extend(stars.get(&file).into_iter().flatten().map(|&file| (file, name, "")));
            }
            class => {
                leading.extend([Key::Own(file, class, name), Key::Member(name), Key::Above(name), Key::Given(name)]);
                if is_special(name) || asked.contains(name) {
                    todo.extend(classes.get(&(file, class)).into_iter().flatten().map(|owner| (file, class, *owner)));
                }
            }
        }
        for key in leading.into_iter().filter(|key| known.insert(*key)) {
            for at in writing.by.get(&key).into_iter().flatten() {
                let place = writing.places[*at as usize];
                todo.push(place);
                todo.extend(writing.sets.get(at).into_iter().flatten().map(|name| (place.0, *name, "")));
            }
        }
    }

    let known: &HashSet<Key> = &known;
    let mut out = Vec::new();
    let mut calls = tx.prepare_cached("SELECT expr || ' ' || COALESCE(receiver, '') FROM call WHERE file = ?1 AND expr IS NOT NULL")?;
    for file in hit {
        let mut rows = calls.query([file])?;
        while let Some(row) = rows.next()? {
            let mut found = false;
            keys(row.get_ref(0)?.as_str()?, file, "", &mut |key| found |= known.contains(&key));
            if found {
                out.push(file);
                break;
            }
        }
    }
    Ok(Some(out))
}

/// The names of the file itself a text writes.
#[cfg(test)]
pub(crate) fn plain_names(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    keys(text, 0, "", &mut |key| {
        if let Key::Plain(_, name) = key {
            names.push(name);
        }
    });
    names
}
