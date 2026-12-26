//! Rust: macros one file of the repository calls and another defines.
//!
//! A file is read with the macros it calls written out (`rust_macros.rs`), so what it holds follows from its own text and from those definitions.
//! The table `macro` keeps what each file defines and which names it calls. `Shared` says which definition a call means. When a definition changes, the files that call one of that name are read again (`refresh`).
//!
//! A call means what the code says: a `use` or a path names the crate, and without one the macro comes from a module above, along `#[macro_use]`, or from a crate the root takes the macros of.
//! That a name is the only one in the repository says nothing: the call may mean a macro of another crate.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    sync::{Arc, Mutex, PoisonError},
};

use rusqlite::{params, Connection};
use tree_sitter::{Node, Parser, Tree};

use crate::rust_macros::{cfgs, children};

/// What a row of the table `macro` says of its name (`how`).
const EXPORTED: &str = "exported";
const DEFINED: &str = "defined";
/// `use _ids as ids;`, with the name of the macro as text.
const RENAMED: &str = "renamed";
/// `#[macro_use] mod name;`
const MODULE: &str = "module";
/// `#[macro_use] extern crate name;`
const CRATE: &str = "crate";
/// The names of the macros a file calls, and of those that these call.
const CALLS: &str = "calls";

/// The macro definitions given to a file, by the path it calls them with.
pub(crate) type Macros = HashMap<String, Arc<Definition>>;

/// The text of a macro definition, with `$crate` as the calling file writes it.
pub(crate) struct Definition {
    pub(crate) text: String,
    pub(crate) tree: Tree,
}

type Row = (String, String, String);

/// What a file says of macros: (how, name, text).
fn written(parser: &mut Parser, source: &str) -> Vec<Row> {
    fn walk(of: Node, text: &str, open: bool, out: &mut Vec<Row>, found: &mut BTreeMap<String, Vec<(Option<bool>, Row)>>) {
        for node in children(of) {
            let name = |field: &str| node.child_by_field_name(field).map_or("", |name| &text[name.byte_range()]);
            let marked = |mark: &str| {
                std::iter::successors(node.prev_sibling(), |before| before.prev_sibling())
                    .take_while(|before| matches!(before.kind(), "attribute_item" | "line_comment" | "block_comment"))
                    .any(|before| before.kind() == "attribute_item" && text[before.byte_range()].contains(mark))
            };
            match node.kind() {
                "macro_definition" if !node.has_error() => {
                    let exported = marked("macro_export");
                    let holds = cfgs(node, text).iter().map(|cfg| crate::rust::cfg_holds(cfg)).fold(Some(true), |all, one| if all == Some(false) || one == Some(false) { Some(false) } else { all.and(one) });
                    if (exported || open) && holds != Some(false) {
                        let row = (if exported { EXPORTED } else { DEFINED }.to_string(), name("name").to_string(), text[node.byte_range()].to_string());
                        found.entry(row.1.clone()).or_default().push((holds, row));
                    }
                }
                "mod_item" => match node.child_by_field_name("body") {
                    Some(body) => walk(body, text, open && marked("macro_use"), out, found),
                    None if marked("macro_use") => out.push((MODULE.to_string(), name("name").to_string(), String::new())),
                    None => {}
                },
                "extern_crate_declaration" if marked("macro_use") => out.push((CRATE.to_string(), name("name").to_string(), String::new())),
                "use_declaration" => {
                    let renamed = uses(&text[node.byte_range()]).into_iter().filter(|(path, local)| !path.contains("::") && path != local);
                    out.extend(renamed.map(|(path, local)| (RENAMED.to_string(), local, path)));
                }
                _ => {}
            }
        }
    }
    let Some(tree) = parser.parse(source, None) else { return Vec::new() };
    let (mut out, mut found) = (Vec::new(), BTreeMap::new());
    walk(tree.root_node(), source, true, &mut out, &mut found);
    out.retain(|(how, _, text)| how != RENAMED || found.contains_key(text));
    // As in the file itself, the last one written counts, unless features choose between them.
    out.extend(found.into_values().filter_map(|mut all| all.pop().filter(|(holds, _)| all.is_empty() || *holds == Some(true)).map(|(_, row)| row)));
    out.sort();
    out.dedup();
    out
}

/// The paths of the macros called in a text. A path that starts with `$crate` is one a macro's rule writes.
pub(crate) fn called(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices('!').filter_map(|(at, _)| {
        if !text[at + 1..].trim_start().starts_with(['(', '[', '{']) {
            return None;
        }
        let path = &text[text[..at].rfind(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | ':' | '$'))).map_or(0, |before| before + text[before..].chars().next().map_or(1, char::len_utf8))..at];
        let path = path.trim_start_matches(':');
        (path.starts_with(|c: char| c.is_alphabetic() || c == '_') || path.starts_with("$crate::")).then_some(path)
    })
}

/// What the `use` statements of a text bring in: (path, name here).
fn uses(text: &str) -> Vec<(String, String)> {
    fn expand(tree: &str, before: &str, out: &mut Vec<(String, String)>) {
        let tree = tree.trim();
        if let Some((head, inside)) = tree.split_once('{') {
            let (head, inside) = (format!("{before}{}", head.trim()), inside.rsplit_once('}').map_or(inside, |(inside, _)| inside));
            let (mut depth, mut start) = (0, 0);
            for (at, c) in inside.char_indices().chain([(inside.len(), ',')]) {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    ',' if depth == 0 => {
                        expand(&inside[start..at], &head, out);
                        start = at + 1;
                    }
                    _ => {}
                }
            }
            return;
        }
        let (path, name) = tree.split_once(" as ").map_or((tree, None), |(path, name)| (path, Some(name.trim())));
        let path = format!("{before}{}", path.trim());
        let path = path.trim_start_matches("::");
        let path = path.strip_suffix("::self").unwrap_or(path);
        if !path.is_empty() && !path.contains(char::is_whitespace) {
            out.push((path.to_string(), name.unwrap_or(last(path)).to_string()));
        }
    }
    let mut out = Vec::new();
    for (at, _) in text.match_indices("use ") {
        if !text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_') {
            if let Some(end) = text[at..].find(';') {
                expand(&text[at + 4..at + end], "", &mut out);
            }
        }
    }
    out
}

fn last(path: &str) -> &str {
    path.rsplit("::").next().unwrap_or(path)
}

/// A crate of the repository: its name, and the root files of the crates it depends on by the names it gives them.
type Crate = (String, BTreeMap<String, String>);

/// The crates as one value to keep in the index, by their root files.
pub(crate) fn crates_text(crates: &BTreeMap<String, Crate>) -> String {
    serde_json::to_string(crates).expect("names and paths")
}

/// Where a file or a macro is: the root file of the crate, and the modules down to it.
#[derive(Clone, PartialEq)]
struct Place {
    root: String,
    modules: Vec<String>,
}

struct Macro {
    file: String,
    place: Place,
    exported: bool,
    /// A `use` gives it this name, which only a path leads to.
    renamed: bool,
    text: String,
}

/// The macros of all files.
pub(crate) struct Shared {
    crates: BTreeMap<String, Crate>,
    /// By name, a renamed one by both.
    macros: HashMap<String, Vec<Macro>>,
    /// Modules that hand their macros on to the one above.
    open: Vec<Place>,
    /// Crates whose macros a crate root takes, by that root.
    taken: HashMap<String, Vec<String>>,
    /// Definitions parsed so far, by name, place among those of that name, and what `$crate` is.
    parsed: Mutex<HashMap<(String, usize, String), Option<Arc<Definition>>>>,
}

/// What the content of a file hangs on: names of macros, and which texts they stood for.
#[derive(Default)]
pub(crate) struct Called {
    names: BTreeSet<String>,
    pub(crate) texts: String,
}

impl Shared {
    pub(crate) fn load(db: &Connection) -> rusqlite::Result<Shared> {
        let crates: Option<String> = db.prepare_cached("SELECT max(value) FROM meta WHERE key = 'rust_crates'")?.query_row([], |row| row.get(0))?;
        let crates = crates.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        let mut shared = Shared { crates, macros: HashMap::new(), open: Vec::new(), taken: HashMap::new(), parsed: Mutex::default() };
        let mut statement = db.prepare_cached("SELECT f.path, m.how, m.name, m.text FROM macro m JOIN file f ON f.id = m.file WHERE m.how <> ?1 ORDER BY f.path, m.how, m.name")?;
        let rows: Vec<(String, String, String, String)> = statement.query_map([CALLS], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect::<Result<_, _>>()?;
        for (path, how, name, text) in &rows {
            let Some(mut place) = shared.place(path) else { continue };
            match how.as_str() {
                MODULE => {
                    place.modules.push(name.clone());
                    shared.open.push(place);
                }
                CRATE => shared.taken.entry(path.clone()).or_default().push(name.clone()),
                RENAMED => {
                    let of = rows.iter().find(|(of, how, other, _)| of == path && (how == EXPORTED || how == DEFINED) && other == text);
                    shared.macros.entry(name.clone()).or_default().extend(of.map(|(.., text)| Macro { file: path.clone(), place, exported: false, renamed: true, text: text.clone() }));
                }
                _ => shared.macros.entry(name.clone()).or_default().push(Macro { file: path.clone(), place, exported: how == EXPORTED, renamed: false, text: text.clone() }),
            }
        }
        Ok(shared)
    }

    /// The crate and modules of a file, by the folders it is in. A file under several roots of one folder, as `tests/common/mod.rs` is, belongs to the library or else to the first.
    fn place(&self, path: &str) -> Option<Place> {
        let folder = |root: &str| root.rsplit_once('/').map_or(String::new(), |(folder, _)| format!("{folder}/"));
        if self.crates.contains_key(path) {
            return Some(Place { root: path.to_string(), modules: Vec::new() });
        }
        let around = self.crates.iter().filter(|(root, _)| path.starts_with(&folder(root)));
        let (root, _) = around.max_by_key(|(root, (name, _))| (folder(root).len(), !name.is_empty(), std::cmp::Reverse(root.as_str())))?;
        let (inside, _) = path[folder(root).len()..].rsplit_once('.')?;
        Some(Place { root: root.clone(), modules: inside.strip_suffix("/mod").unwrap_or(inside).split('/').map(str::to_string).collect() })
    }

    /// The one macro of a crate by that name that another crate may call, or with `within` the crate itself.
    fn of_crate(&self, root: &str, name: &str, within: bool) -> Option<usize> {
        let mut all = self.macros.get(name)?.iter().enumerate().filter(|(_, one)| one.place.root == root && (one.exported || within));
        all.next().filter(|_| all.next().is_none()).map(|(at, _)| at)
    }

    /// The crate a path starts in, seen from `from`.
    fn crate_of(&self, from: &Place, head: &str) -> Option<&str> {
        let (root, (name, deps)) = self.crates.get_key_value(&from.root)?;
        if matches!(head, "crate" | "self" | "super") || head == name {
            return Some(root);
        }
        deps.get(head).map(String::as_str)
    }

    /// Which macro of its name the call `path` means.
    fn find(&self, file: &str, from: &Place, path: &str, uses: &[(String, String)]) -> Option<(String, usize)> {
        let by_path = |path: &str| {
            let (head, name) = (path.split("::").next()?, last(path));
            let root = self.crate_of(from, head)?;
            Some((name.to_string(), self.of_crate(root, name, root == from.root)?))
        };
        if path.contains("::") {
            return by_path(path);
        }
        // From a module above, or one that hands its macros on up to there. Where the file itself defines it, `rust_macros.rs` says who sees it.
        let above = |one: &Macro| {
            if one.renamed || one.file == file {
                return false;
            }
            let mut place = one.place.clone();
            while !place.modules.is_empty() && self.open.contains(&place) {
                place.modules.pop();
            }
            place.root == from.root && from.modules.starts_with(&place.modules)
        };
        let mut textual = self.macros.get(path).into_iter().flatten().enumerate().filter(|(_, one)| above(one));
        if let Some((at, _)) = textual.next() {
            return textual.next().is_none().then(|| (path.to_string(), at));
        }
        if let Some((of, _)) = uses.iter().find(|(of, local)| local == path && of.contains("::")) {
            return by_path(of);
        }
        let stars = uses.iter().filter_map(|(of, _)| of.strip_suffix("::*")).filter(|of| !of.contains("::"));
        let taken = self.taken.get(&from.root).into_iter().flatten().map(String::as_str);
        let mut found = stars.chain(taken).filter_map(|head| self.of_crate(self.crate_of(from, head)?, path, false));
        found.next().map(|at| (path.to_string(), at))
    }

    /// The macros of other files that a file calls, and what its content hangs on.
    pub(crate) fn given(&self, file: &str, source: &str) -> (Macros, Called) {
        let mut names: BTreeSet<String> = called(source).map(|path| last(path).to_string()).collect();
        let (mut given, mut texts) = (Macros::new(), BTreeSet::new());
        let Some(from) = self.place(file).filter(|_| names.iter().any(|name| self.macros.contains_key(name))) else { return (given, Called { names, texts: String::new() }) };
        let uses = uses(source);
        let mut open: Vec<(String, Option<(String, usize)>)> = called(source).filter(|path| self.macros.contains_key(last(path)) || !path.contains("::")).map(|path| (path.to_string(), self.find(file, &from, path, &uses))).collect();
        while let Some((path, found)) = open.pop() {
            let Some((name, at)) = found.filter(|_| !given.contains_key(&path)) else { continue };
            names.insert(name.clone());
            let of = &self.macros[&name][at];
            let deps = self.crates.get(&from.root).map(|(_, deps)| deps);
            let word = if of.place.root == from.root {
                "crate".to_string()
            } else {
                deps.and_then(|deps| deps.iter().find(|(_, root)| **root == of.place.root)).map_or_else(|| self.crates[&of.place.root].0.clone(), |(name, _)| name.clone())
            };
            // What its rules call: `$crate::other!` is of its own crate, any other name is looked up where the macro is called.
            for inner in called(&of.text) {
                names.insert(last(inner).to_string());
                match inner.strip_prefix("$crate::") {
                    Some(rest) => open.push((format!("{word}::{rest}"), self.of_crate(&of.place.root, last(rest), true).map(|at| (last(rest).to_string(), at)))),
                    None => open.push((inner.to_string(), self.find(file, &from, inner, &uses))),
                }
            }
            texts.insert((path.clone(), word.clone(), &of.text));
            let parsed = self.parsed.lock().unwrap_or_else(PoisonError::into_inner).entry((name, at, word)).or_insert_with_key(|(.., word)| parse(of.text.replace("$crate", word))).clone();
            given.extend(parsed.map(|parsed| (path, parsed)));
        }
        let texts = if texts.is_empty() { String::new() } else { format!("{:x}", hash(&texts)) };
        (given, Called { names, texts })
    }
}

fn parser() -> Parser {
    let mut parser = Parser::new();
    parser.set_language(&tree_sitter_rust::LANGUAGE.into()).expect("the grammar fits the library");
    parser
}

fn parse(text: String) -> Option<Arc<Definition>> {
    let tree = parser().parse(&text, None)?;
    Some(Arc::new(Definition { text, tree }))
}

/// Which macros may mean something else now.
#[derive(Default)]
pub(crate) struct Moved {
    pub(crate) names: HashSet<String>,
    /// Which crate or module a macro is seen in changed, so any may.
    pub(crate) all: bool,
}

impl Moved {
    fn note(&mut self, rows: impl IntoIterator<Item = Row>) {
        for (how, name, _) in rows {
            self.all |= how == MODULE || how == CRATE;
            self.names.insert(name);
        }
    }

    /// The file is about to go.
    pub(crate) fn gone(&mut self, tx: &Connection, file: i64) -> rusqlite::Result<()> {
        self.note(rows(tx, file)?);
        Ok(())
    }
}

fn rows(tx: &Connection, file: i64) -> rusqlite::Result<Vec<Row>> {
    let mut statement = tx.prepare_cached("SELECT how, name, text FROM macro WHERE file = ?1 AND how <> ?2 ORDER BY how, name, text")?;
    let rows = statement.query_map(params![file, CALLS], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    rows.collect()
}

/// Writes what the changed ones of the Rust files `look` say of macros, before any file is read. Returns the files that call a macro that may mean something else now, with what their macros stood for (`Called::texts`).
pub(crate) fn refresh<'a>(tx: &Connection, root: &Path, look: impl Iterator<Item = (&'a String, Option<i64>)>, mut moved: Moved) -> rusqlite::Result<HashMap<String, String>> {
    let mut parser = parser();
    for (rel, known) in look {
        let Ok(bytes) = fs::read(root.join(rel)) else { continue };
        if known == Some(hash(&bytes)) {
            continue;
        }
        let Some(file) = crate::index::file_id(tx, rel)? else { continue };
        let now = match String::from_utf8(bytes) {
            Ok(source) if source.contains("macro_rules!") || source.contains("macro_use") => written(&mut parser, &source),
            _ => Vec::new(),
        };
        let before = rows(tx, file)?;
        if now == before {
            continue;
        }
        tx.prepare_cached("DELETE FROM macro WHERE file = ?1 AND how <> ?2")?.execute(params![file, CALLS])?;
        for (how, name, text) in &now {
            tx.prepare_cached("INSERT INTO macro (file, how, name, text) VALUES (?1, ?2, ?3, ?4)")?.execute(params![file, how, name, text])?;
        }
        let (one, other): (HashSet<&Row>, HashSet<&Row>) = (before.iter().collect(), now.iter().collect());
        moved.note(one.symmetric_difference(&other).map(|row| (*row).clone()));
    }
    if !moved.all && moved.names.is_empty() {
        return Ok(HashMap::new());
    }
    // One that was given another name moved under that name too.
    let mut renamed = tx.prepare_cached("SELECT name, text FROM macro WHERE how = ?1")?;
    let renamed = renamed.query_map([RENAMED], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<Vec<(String, String)>, _>>()?;
    moved.names.extend(renamed.into_iter().filter(|(_, of)| moved.names.contains(of)).map(|(name, _)| name).collect::<Vec<_>>());
    let mut statement = tx.prepare_cached("SELECT f.path, m.text, m.name FROM macro m JOIN file f ON f.id = m.file WHERE m.how = ?1")?;
    let calls = statement.query_map([CALLS], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<Vec<(String, String, String)>, _>>()?;
    Ok(calls.into_iter().filter(|(_, names, _)| moved.all || names.split(' ').any(|name| moved.names.contains(name))).map(|(path, _, texts)| (path, texts)).collect())
}

/// Keeps what a file hangs on.
pub(crate) fn put_calls(tx: &Connection, file: i64, called: &Called) -> rusqlite::Result<()> {
    tx.prepare_cached("DELETE FROM macro WHERE file = ?1 AND how = ?2")?.execute(params![file, CALLS])?;
    if !called.names.is_empty() {
        let names = called.names.iter().map(String::as_str).collect::<Vec<_>>().join(" ");
        tx.prepare_cached("INSERT INTO macro (file, how, name, text) VALUES (?1, ?2, ?3, ?4)")?.execute(params![file, CALLS, called.texts, names])?;
    }
    Ok(())
}

pub(crate) fn hash(bytes: &(impl Hash + ?Sized)) -> i64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish() as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_of_calls_and_uses_are_read_from_the_text() {
        assert_eq!(called("a!(x) != b::c! {y}; $crate::d![z]; é!(1); !(x) ; ::e!()").collect::<Vec<_>>(), ["a", "b::c", "$crate::d", "é", "e"]);
        let found = uses("use a::{b, c::{self, d as e}, f::*}; pub(crate) use _ids as ids; // we use it\nuse ::g::h;");
        let found: Vec<(&str, &str)> = found.iter().map(|(path, name)| (path.as_str(), name.as_str())).collect();
        assert_eq!(found, [("a::b", "b"), ("a::c", "c"), ("a::c::d", "e"), ("a::f::*", "*"), ("_ids", "ids"), ("g::h", "h")]);
    }
}
