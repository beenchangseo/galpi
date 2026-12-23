//! What a folder holds, and which files use a file or folder: those that import it or call something it defines. The index has no rows for other mentions (a Go type in a signature, a Java annotation of the same package), so the answers say "imported or called".
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
};

use rusqlite::{Connection, ToSql};

use crate::{
    lang::{self, Resolver},
    links,
    list::{Item, List},
    query::{Found, Show},
    walk::{self, Importing, is_test},
};

/// Names shown for one file or folder, and files for one `used by` line.
const NAMES: usize = 6;
const USERS: usize = 3;

/// `12 files (a, b, c, 9 more) and 4 test files`, those that use the most names first, `most` of them by name. `users` are (path, names).
fn used_by(mut users: Vec<(String, usize)>, most: usize) -> String {
    users.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let (tests, others): (Vec<_>, Vec<_>) = users.into_iter().map(|user| user.0).partition(|path| is_test(path, None));
    let count = |paths: &[String], what: &str| format!("{} {what}{}", paths.len(), if paths.len() == 1 { "" } else { "s" });
    let first = |paths: &[String]| {
        let mut shown = paths.iter().take(most).cloned().collect::<Vec<_>>();
        shown.extend((paths.len() > most).then(|| format!("{} more", paths.len() - most)));
        if most > 0 { format!(" ({})", shown.join(", ")) } else { String::new() }
    };
    match (others.is_empty(), tests.is_empty()) {
        (true, true) => "no indexed file".to_string(),
        (true, false) => count(&tests, "test file") + &first(&tests),
        (false, true) => count(&others, "file") + &first(&others),
        (false, false) => format!("{}{} and {}", count(&others, "file"), first(&others), count(&tests, "test file")),
    }
}

/// What is said after a count of users while calls through objects wait to be sorted out after an edit.
fn not_yet(db: &Connection) -> rusqlite::Result<&'static str> {
    let waiting = db.prepare_cached("SELECT EXISTS (SELECT 1 FROM stale)")?.query_row([], |row| row.get(0))?;
    Ok(if waiting { "; calls through objects not counted yet" } else { "" })
}

/// Hands every use of the files the SQL `files` selects to `each`: (used file, name, using file). No name when a whole file is used, and none for calls through an object, which only `calls` asks for. Uses of one name follow each other.
fn uses(db: &Connection, files: &str, of: &dyn ToSql, calls: bool, mut each: impl FnMut(i64, Option<&str>, i64) -> rusqlite::Result<()>) -> rusqlite::Result<()> {
    // The indexes hold every column asked for, in this order, so nothing is fetched or sorted.
    let mut named = db.prepare_cached(&format!("SELECT def_file, def_name, file FROM import WHERE def_file IN ({files}) ORDER BY def_file, def_name, file"))?;
    let mut rows = named.query([of])?;
    while let Some(row) = rows.next()? {
        each(row.get(0)?, row.get_ref(1)?.as_str_or_null()?.filter(|name| !matches!(*name, "" | "*")), row.get(2)?)?;
    }
    let imports = [format!("SELECT target, file FROM import WHERE target IN ({files})"), format!("SELECT from_file, file FROM export WHERE from_file IN ({files})")];
    for whole in imports.into_iter().chain(calls.then(|| format!("SELECT DISTINCT def, file FROM tied WHERE def IN ({files})"))) {
        let mut whole = db.prepare_cached(&whole)?;
        let mut rows = whole.query([of])?;
        while let Some(row) = rows.next()? {
            each(row.get(0)?, None, row.get(1)?)?;
        }
    }
    Ok(())
}

/// Which files import the file `id`, or with `calls` call something of it too: their paths and how many of its names each brings.
pub(crate) fn users(db: &Connection, id: i64, calls: bool) -> rusqlite::Result<Vec<(String, usize)>> {
    let mut users: BTreeMap<i64, usize> = BTreeMap::new();
    let mut last = None;
    uses(db, "?1", &id, calls, |_, name, user| {
        if user != id {
            let names = users.entry(user).or_default();
            // A name can have several rows in one file (`X` and `X.f`), which follow each other.
            if name.is_some() && last.replace((name.map(str::to_string), user)) != Some((name.map(str::to_string), user)) {
                *names += 1;
            }
        }
        Ok(())
    })?;
    let mut path = db.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
    users.into_iter().map(|(user, names)| Ok((path.query_row([user], |row| row.get(0))?, names))).collect()
}

/// How many files use the file `id`, for the first line about it: `imported or called by 12 files and 4 test files`. Nothing for a test that no file uses.
pub(crate) fn file_used_by(db: &Connection, id: i64, path: &str) -> rusqlite::Result<Option<String>> {
    let users = users(db, id, true)?;
    let not_yet = not_yet(db)?;
    Ok((!users.is_empty() || !is_test(path, None)).then(|| format!("imported or called by {}{not_yet}", used_by(users, 0))))
}

/// What is asked about a whole file, other than its outline.
pub(crate) fn file(db: &Connection, id: i64, path: &str, show: Show) -> rusqlite::Result<List> {
    let mut list = if show == Show::Calls {
        links::listing(db, &[&(0, id, path.to_string(), String::new(), None, None, 1, usize::MAX >> 1, 0)])?
    } else {
        let found: Vec<Found> = db
            .prepare_cached("SELECT s.id, s.kind, s.container, s.binding, s.line, s.end_line FROM symbol s WHERE s.file = ?1 AND s.binding IS NOT 'local'")?
            .query_map([id], |row| Ok((row.get(0)?, id, path.to_string(), row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, 0)))?
            .collect::<Result<_, _>>()?;
        let walk = walk::callers(db, &found.iter().collect::<Vec<_>>(), &HashSet::from([id]))?;
        let importing = Importing { what: "it".to_string(), paths: users(db, id, false)?.into_iter().map(|user| user.0).collect() };
        if show == Show::Tests { walk.tests(importing, &BTreeSet::new()) } else { walk.impact(importing) }
    };
    list.summary.insert_str(0, &format!("{path}: "));
    Ok(list)
}

/// What is directly in a folder: a file, or a folder with everything below it.
#[derive(Default)]
struct Entry {
    /// A folder's ends in `/`.
    name: String,
    test: bool,
    files: usize,
    /// The one file, if this is a file.
    file: Option<i64>,
    users: HashSet<i64>,
    /// Files other than tests that use each name: (file, name, users).
    names: Vec<(i64, String, usize)>,
}

/// A folder as the index writes it (`src/api/`), from any way to write it. The top is empty.
fn prefix(asked: &str) -> String {
    let path = asked.trim_end_matches('/').trim_start_matches("./");
    if path.is_empty() || path == "." { String::new() } else { format!("{path}/") }
}

/// What the folder holds, most used first. None if no indexed file is in it.
pub(crate) fn folder(db: &Connection, asked: &str, show: Show) -> rusqlite::Result<Option<List>> {
    let prefix = prefix(asked);
    const INSIDE: &str = "SELECT id FROM file WHERE substr(path, 1, length(?1)) = ?1";
    struct File {
        path: String,
        test: OnceCell<bool>,
        /// Which entry of the folder it is or is in. None if it is outside.
        at: Option<usize>,
    }
    impl File {
        fn is_test(&self) -> bool {
            *self.test.get_or_init(|| is_test(&self.path, None))
        }
    }
    let (mut entries, mut place): (Vec<Entry>, HashMap<String, usize>) = Default::default();
    let (mut total, mut tests) = (0, 0);
    let mut files: HashMap<i64, File> = HashMap::new();
    for row in db.prepare_cached("SELECT id, path FROM file")?.query_map([], |row| Ok((row.get(0)?, row.get::<_, String>(1)?)))? {
        let (id, path) = row?;
        let mut file = File { path, test: OnceCell::new(), at: None };
        if let Some(rest) = file.path.strip_prefix(&prefix) {
            let folder = rest.split_once('/').map(|(folder, _)| format!("{folder}/"));
            let (test, own) = (file.is_test(), folder.is_none().then_some(id));
            let entry = *place.entry(folder.unwrap_or_else(|| rest.to_string())).or_insert_with_key(|name| {
                entries.push(Entry { name: name.clone(), file: own, test, ..Default::default() });
                entries.len() - 1
            });
            entries[entry].files += 1;
            (total, tests, file.at) = (total + 1, tests + usize::from(test), Some(entry));
        }
        files.insert(id, file);
    }
    if total == 0 {
        return Ok(None);
    }
    let mut outside: BTreeMap<i64, usize> = BTreeMap::new();
    let mut last: (i64, String, i64) = Default::default();
    uses(db, INSIDE, &prefix, true, |used, name, user| {
        let (defines, uses) = (&files[&used], &files[&user]);
        let Some(at) = defines.at else { return Ok(()) };
        // A name can have several rows in one file (`X` and `X.f`), which follow each other.
        let again = name.is_some_and(|name| last.0 == used && last.1 == name && last.2 == user);
        if again || used == user {
            return Ok(());
        }
        if uses.at.is_none() {
            *outside.entry(user).or_default() += usize::from(name.is_some());
        }
        if !defines.is_test() && !uses.is_test() {
            let entry = &mut entries[at];
            if uses.at != Some(at) {
                entry.users.insert(user);
            }
            if let Some(name) = name {
                match entry.names.last_mut().filter(|have| have.0 == used && have.1 == name) {
                    Some(have) => have.2 += 1,
                    None => entry.names.push((used, name.to_string(), 1)),
                }
            }
        }
        if let Some(name) = name {
            last = (used, name.to_string(), user);
        }
        Ok(())
    })?;
    // A Go import names a folder, not a file of it.
    let mut packages = db.prepare_cached("SELECT DISTINCT other, file FROM import WHERE other IS NOT NULL AND spec <> ''")?;
    for row in packages.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))? {
        let (package, user) = row?;
        let uses = &files[&user];
        let Some(rest) = format!("{package}/").strip_prefix(&prefix).map(str::to_string).filter(|_| lang::of(&uses.path).is_some_and(|lang| lang.resolver == Resolver::Go)) else { continue };
        if uses.at.is_none() {
            outside.entry(user).or_default();
        }
        let at = rest.split_once('/').and_then(|(folder, _)| place.get(&format!("{folder}/")).copied());
        if let Some(at) = at.filter(|at| uses.at != Some(*at) && !uses.is_test()) {
            entries[at].users.insert(user);
        }
    }
    // A default export is called what its file calls it, or else what most of its users do.
    let mut own_name = db.prepare_cached(
        "SELECT COALESCE((SELECT local FROM export WHERE file = ?1 AND name = 'default' AND from_name IS NULL AND local <> 'default'),
            (SELECT local FROM import WHERE def_file = ?1 AND def_name = 'default' GROUP BY local ORDER BY COUNT(*) DESC, local LIMIT 1))",
    )?;
    let mut defined = db.prepare_cached(
        "SELECT s.name, EXISTS (SELECT 1 FROM export e WHERE e.file = s.file AND e.local = s.name) FROM symbol s
          WHERE s.file = ?1 AND s.container IS NULL AND s.binding IS NOT 'local' AND s.name <> 'default' GROUP BY s.name ORDER BY 2 DESC, MIN(s.line)",
    )?;
    let mut passed_on = db.prepare_cached("SELECT DISTINCT f.path FROM export e CROSS JOIN file f ON f.id = e.from_file WHERE e.file = ?1 ORDER BY f.path")?;
    let mut items: Vec<(bool, usize, String)> = Vec::new();
    // A test file is only counted: what it defines is for itself.
    for entry in entries.into_iter().filter(|entry| entry.file.is_none() || !entry.test) {
        let mut used = entry.names;
        used.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| (a.0, &a.1).cmp(&(b.0, &b.1))));
        let mut names: Vec<String> = Vec::new();
        for (file, name, _) in used {
            if names.len() == NAMES && entry.file.is_none() {
                break;
            }
            let name = if name == "default" { own_name.query_row([file], |row| row.get::<_, Option<String>>(0))?.unwrap_or(name) } else { name };
            if !names.contains(&name) {
                names.push(name);
            }
        }
        let (mut more, mut any) = (names.len().saturating_sub(NAMES), !names.is_empty());
        names.truncate(NAMES);
        if let Some(file) = entry.file {
            // What other files cannot use is only counted, unless there is nothing else.
            for name in defined.query_map([file], |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)))? {
                let (name, exported) = name?;
                if names.contains(&name) {
                    continue;
                }
                if names.len() < NAMES && (exported || names.is_empty() || !any) {
                    any |= exported;
                    names.push(name);
                } else {
                    more += 1;
                }
            }
        }
        // A file with no definitions of its own may stand for others.
        if let Some(file) = entry.file.filter(|_| names.is_empty()) {
            let others: Vec<String> = passed_on.query_map([file], |row| row.get(0))?.collect::<Result<_, _>>()?;
            more = others.len().saturating_sub(NAMES);
            names.extend(others.iter().take(NAMES).enumerate().map(|(at, path)| format!("{}{}", if at == 0 { "exports from " } else { "" }, path.strip_prefix(&prefix).unwrap_or(path))));
        }
        let more = if more > 0 { format!("; {more} more") } else { String::new() };
        let count = if entry.file.is_none() { format!(" {} files", entry.files) } else { String::new() };
        let text = format!("{}{count} ({}) {}{more}", entry.name, entry.users.len(), names.join(", "));
        items.push((entry.file.is_some(), entry.users.len(), text.trim_end().to_string()));
    }
    // Folders first, and in both the most used first.
    items.sort_by(|a, b| (a.0, std::cmp::Reverse(a.1), &a.2).cmp(&(b.0, std::cmp::Reverse(b.1), &b.2)));
    let users = outside.into_iter().map(|(user, names)| (files[&user].path.clone(), names)).collect();
    Ok(Some(List {
        summary: format!("{}: {total} files{}", if prefix.is_empty() { "." } else { prefix.trim_end_matches('/') }, if tests > 0 { format!(", {tests} of them tests") } else { String::new() }),
        note: match (prefix.is_empty(), show == Show::Callers) {
            (_, false) => Some("`show` is for a name or a file; this is what the folder holds".to_string()),
            (true, true) => None,
            (false, true) => Some(format!("imported or called from outside by {}{}", used_by(users, USERS), not_yet(db)?)),
        },
        groups: vec![("(how many other files import or call it, tests not counted)".to_string(), items.into_iter().map(|(_, _, text)| Item { text, quote: None }).collect())],
    }))
}
