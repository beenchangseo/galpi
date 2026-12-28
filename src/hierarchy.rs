//! What types extend and implement, what methods override, and which calls of another method may run this one.
//!
//! Read when asked, from the ancestors each file names (`base` rows, `uses.rs`), linked through the same `import` rows as calls. In Go a type implements an interface by having its methods (`go_sets.rs`).
//! Nothing about it is judged ahead, so a refresh has nothing to redo.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    path::Path,
    rc::Rc,
};

use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::{
    change::Family,
    diff::some,
    go_sets::Sets,
    go_types, java_types,
    lang::{self, Resolver},
    links::{Callers, Reached, SUMMARY, Site, full, in_a_line},
    list::{Item, List},
    python_types,
    query::{Found, WHOLE, Window},
    rust_types, ts_types,
    uses::Kind,
};

/// Types looked at in one walk. Past that the walk stops and says so.
const MOST: usize = 6000;
/// The same for an answer about something else, and the calls such an answer looks at.
pub(crate) const FEW: usize = 300;
/// Lines about ancestors and the like in an answer about something else.
const LINES: usize = 6;

/// A definition: a type, or a method of one.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Def {
    pub id: i64,
    pub file: i64,
    pub path: String,
    pub name: String,
    pub container: Option<String>,
    pub kind: String,
    binding: Option<String>,
    pub line: usize,
    pub end: usize,
    access: Option<String>,
    written: Option<String>,
}

/// Kinds that are no types. A variable may hold a class (`const A = class extends B {}`).
pub(crate) const TYPE: &str = "s.kind NOT IN ('function', 'method', 'constructor')";

/// What a definition writes, with the names of types alone. Java writes one in the body of an anonymous class of A as `A~T` (`java.rs`), as T may be a member type of A: here that is looked for where it matters (`inherited`).
fn plain(written: String) -> String {
    if !written.contains('~') {
        return written;
    }
    let names = written.split_inclusive(|letter: char| !(letter.is_alphanumeric() || matches!(letter, '_' | '$' | '.')));
    names.filter(|part| !part.ends_with('~')).collect()
}

/// The definitions `which` picks (a WHERE clause, tables that join may stand before it).
pub(crate) fn defs(db: &Connection, which: &str, given: impl rusqlite::Params) -> rusqlite::Result<Vec<Def>> {
    let read = |row: &Row| {
        Ok(Def {
            id: row.get(0)?,
            file: row.get(1)?,
            path: row.get(2)?,
            name: row.get(3)?,
            container: row.get(4)?,
            kind: row.get(5)?,
            binding: row.get(6)?,
            line: row.get(7)?,
            end: row.get(8)?,
            access: row.get(9)?,
            written: row.get::<_, Option<String>>(10)?.map(plain),
        })
    };
    let sql = format!("SELECT s.id, s.file, f.path, s.name, s.container, s.kind, s.binding, s.line, s.end_line, s.access, s.written FROM symbol s CROSS JOIN file f ON f.id = s.file {which}");
    db.prepare_cached(&sql)?.query_map(given, read)?.collect()
}

pub(crate) fn resolver_of(path: &str) -> Option<Resolver> {
    lang::of(path).map(|lang| lang.resolver)
}

impl Def {
    fn resolver(&self) -> Option<Resolver> {
        resolver_of(&self.path)
    }

    /// Whether a class of its language may have no name.
    fn nameless(&self) -> bool {
        !matches!(self.resolver(), Some(Resolver::Go | Resolver::Rust | Resolver::Python))
    }

    /// `Circle.area`, or the name alone.
    fn full(&self) -> String {
        full(self.container.as_deref(), &self.name)
    }

    fn is_method(&self) -> bool {
        matches!(self.kind.as_str(), "function" | "method" | "constructor")
    }

    fn reached(&self) -> Reached {
        Reached { path: self.path.clone(), holder: self.container.clone(), name: self.name.clone(), kind: self.kind.clone(), line: self.line, end_line: self.end, at: Vec::new() }
    }
}

/// A type that only its row in `base` tells of: a class without a name (`new Shape() { ... }` in Java, `class extends Shape { ... }` in JavaScript), or what an `impl` in Rust is for when the index has no type of that name (`Vec`, `for &T`).
fn unlisted(db: &Connection, (file, name, _, _, by, line, last, kind): &Base) -> rusqlite::Result<Def> {
    let path: String = db.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([file], |row| row.get(0))?;
    // No symbol has a negative id. Two such types on the same lines are one.
    let id = -(file << 40 | (*line as i64) << 20 | *last as i64);
    let name = match by.as_str() {
        "" if resolver_of(&path) == Some(Resolver::Java) => format!("new {name}"),
        "" => format!("class {} {name}", if *kind == Kind::Implements as u8 { "implements" } else { "extends" }),
        by => by.to_string(),
    };
    Ok(Def { id, file: *file, path, name, container: None, kind: "class".to_string(), binding: None, line: *line, end: *last, access: None, written: None })
}

/// A step from a type to one it names as an ancestor, or back.
#[derive(Debug, Clone)]
pub(crate) struct Step {
    kind: Kind,
    /// The other end as written.
    pub name: String,
    /// The definitions at the other end: several when declarations merge, none when the index has none of that name.
    pub defs: Vec<Def>,
    /// The declaration that says so: file and lines.
    file: i64,
    lines: (usize, usize),
}

/// The types a name of file `file` means when the file itself defines none it could be.
fn imported(db: &Connection, file: i64, name: &str) -> rusqlite::Result<Vec<Def>> {
    let which = format!(
        "WHERE {TYPE} AND s.id IN (SELECT t.id FROM import i CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL
             CROSS JOIN symbol t ON t.file = e.file AND t.name = e.local WHERE i.file = ?1 AND i.local = ?2)"
    );
    let mut found = defs(db, &which, params![file, name])?;
    // An associated type of an `impl` (Rust) is no type that an import means: it has no binding.
    found.retain(|def| def.binding.is_some() || def.resolver() != Some(Resolver::Rust));
    Ok(found)
}

/// One `base` row: file, name, def, sub, by, line, last, kind.
type Base = (i64, String, i64, i64, String, usize, usize, u8);

fn bases(db: &Connection, tables: &str, given: impl rusqlite::Params) -> rusqlite::Result<Vec<Base>> {
    let sql = format!("SELECT b.file, b.name, b.def, b.sub, b.by, b.line, b.last, b.kind FROM {tables}");
    let mut rows: Vec<Base> = db.prepare_cached(&sql)?.query_map(given, |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?)))?.collect::<Result<_, _>>()?;
    // Sorted here: `DISTINCT` takes SQLite several times as long.
    rows.sort_unstable();
    rows.dedup();
    Ok(rows)
}

/// The steps rows say: to the ancestor, or back to the type that has it.
fn steps(db: &Connection, rows: Vec<Base>, up: bool) -> rusqlite::Result<Vec<Step>> {
    // One question for all definitions: a popular class has thousands of heirs.
    let ids: Vec<i64> = rows.iter().map(|row| if up { row.2 } else { row.3 }).filter(|id| *id != 0).collect();
    let there: HashMap<i64, Def> = defs(db, "WHERE s.id IN (SELECT value FROM json_each(?1))", [json!(ids).to_string()])?.into_iter().map(|def| (def.id, def)).collect();
    rows.into_iter().map(|row| step(db, row, up, &there)).collect()
}

fn step(db: &Connection, row: Base, up: bool, there: &HashMap<i64, Def>) -> rusqlite::Result<Step> {
    let (id, name) = if up { (row.2, &row.1) } else { (row.3, &row.4) };
    let mut defs = if id == 0 { imported(db, row.0, name)? } else { Vec::from_iter(there.get(&id).cloned()) };
    if defs.is_empty() && !up {
        defs.push(unlisted(db, &row)?);
    }
    let (file, name, .., line, last, kind) = if up { row } else { (row.0, row.4, row.2, row.3, String::new(), row.5, row.6, row.7) };
    Ok(Step { kind: if kind == Kind::Implements as u8 { Kind::Implements } else { Kind::Extends }, name, defs, file, lines: (line, last) })
}

/// The import rows of files that name the type of file ?1 called ?2 there.
const NAMED: &str = "export e CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name CROSS JOIN base b ON b.file = i.file";

/// The ancestors a type names itself.
pub(crate) fn above(db: &Connection, of: &Def) -> rusqlite::Result<Vec<Step>> {
    let mut rows = match of.id {
        1.. => bases(db, "base b WHERE b.file = ?1 AND b.sub = ?2", params![of.file, of.id])?,
        _ => bases(db, "base b WHERE b.file = ?1 AND b.sub = 0 AND b.by = '' AND b.line = ?2 AND b.last = ?3", params![of.file, of.line, of.end])?,
    };
    if of.resolver() == Some(Resolver::Rust) {
        // `impl Shape for Circle` stands in any file.
        rows.extend(bases(db, &format!("{NAMED} AND b.by = i.local AND b.sub = 0 WHERE e.file = ?1 AND e.local = ?2 AND e.from_name IS NULL"), params![of.file, of.name])?);
    }
    steps(db, rows, true)
}

fn paths(db: &Connection, files: impl Iterator<Item = i64>) -> rusqlite::Result<HashMap<i64, String>> {
    let files: HashSet<i64> = files.collect();
    db.prepare_cached("SELECT id, path FROM file WHERE id IN (SELECT value FROM json_each(?1))")?.query_map([json!(files).to_string()], |row| Ok((row.get(0)?, row.get(1)?)))?.collect()
}

/// The types that name `of` as an ancestor. If they are more than `most`, one more than that, the first by path.
pub(crate) fn below(db: &Connection, of: &Def, most: usize) -> rusqlite::Result<Vec<Step>> {
    if of.id < 0 {
        return Ok(Vec::new());
    }
    let mut rows = bases(db, "base b WHERE b.file = ?1 AND b.name = ?2 AND b.def = ?3", params![of.file, of.name, of.id])?;
    rows.extend(bases(db, &format!("{NAMED} AND b.name = i.local AND b.def = 0 WHERE e.file = ?1 AND e.local = ?2 AND e.from_name IS NULL"), params![of.file, of.name])?);
    if rows.len() > most {
        let paths = paths(db, rows.iter().map(|row| row.0))?;
        rows.sort_by(|a, b| (&paths[&a.0], a.5, a.3).cmp(&(&paths[&b.0], b.5, b.3)));
        rows.truncate(most + 1);
    }
    // `new T() { ... }` in Java does not say whether T is an interface.
    let unsaid = of.kind == "interface" && of.resolver() == Some(Resolver::Java);
    let mut steps = steps(db, rows, false)?;
    for step in steps.iter_mut().filter(|step| unsaid && step.defs.first().is_some_and(|def| def.id < 0)) {
        step.kind = Kind::Implements;
    }
    Ok(steps)
}

/// The classes around a line, the innermost first.
fn holders(db: &Connection, file: i64, line: usize) -> rusqlite::Result<Vec<Def>> {
    let mut found = defs(db, &format!("WHERE s.file = ?1 AND s.line < ?2 AND s.end_line >= ?2 AND {TYPE}"), params![file, line])?;
    for row in bases(db, "base b WHERE b.file = ?1 AND b.sub = 0 AND b.by = '' AND b.line < ?2 AND b.last >= ?2", params![file, line])? {
        found.push(unlisted(db, &row)?);
    }
    found.sort_by_key(|def| std::cmp::Reverse(def.line));
    Ok(found)
}

/// The member types called `name` of `of`, unless only its ancestors count, or else of the nearest ancestor that has any.
fn member_types(db: &Connection, of: Def, name: &str, itself: bool) -> rusqlite::Result<Vec<Def>> {
    let mut seen = HashSet::from([of.id]);
    let mut queue = VecDeque::from([(of, itself)]);
    while let Some((of, look)) = queue.pop_front() {
        if look {
            let own = defs(db, &format!("WHERE s.file = ?1 AND +s.name = ?2 AND s.container = ?3 AND s.line >= ?4 AND s.end_line <= ?5 AND {TYPE}"), params![of.file, name, of.name, of.line, of.end])?;
            if !own.is_empty() {
                return Ok(own);
            }
        }
        queue.extend(above(db, &of)?.into_iter().flat_map(|step| step.defs).filter(|def| seen.insert(def.id)).map(|def| (def, true)));
    }
    Ok(Vec::new())
}

/// The member types called `name` that the classes around a line inherit. Java names them without saying whose they are.
fn inherited(db: &Connection, file: i64, line: usize, name: &str) -> rusqlite::Result<Vec<Def>> {
    // A type of this file with the same name makes it `package.Name` (`type_facts` in extract.rs).
    let name = match name.rsplit_once('.') {
        Some((package, name)) if db.prepare_cached("SELECT EXISTS (SELECT 1 FROM export WHERE file = ?1 AND name = '' AND local = ?2)")?.query_row(params![file, package], |row| row.get(0))? => name,
        _ => name,
    };
    for class in holders(db, file, line)? {
        let found = member_types(db, class, name, false)?;
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

/// The class without a name a method is written in.
fn around(db: &Connection, of: &Def) -> rusqlite::Result<Option<Def>> {
    // Members of a class with a name are bound to it.
    if of.binding.is_some() || !of.nameless() {
        return Ok(None);
    }
    let rows = bases(db, "base b WHERE b.file = ?1 AND b.sub = 0 AND b.by = '' AND b.line <= ?2 AND b.last >= ?3", params![of.file, of.line, of.end])?;
    rows.iter().max_by_key(|(.., line, last, _)| (*line, std::cmp::Reverse(*last))).map(|row| unlisted(db, row)).transpose()
}

/// The type a method is written in.
fn owner(db: &Connection, of: &Def) -> rusqlite::Result<Option<Def>> {
    if let Some(class) = around(db, of)? {
        return Ok(Some(class));
    }
    let which = format!("WHERE s.file = ?1 AND s.name = ?2 AND s.line <= ?3 AND s.end_line >= ?4 AND s.id <> ?5 AND {TYPE} ORDER BY s.line DESC, s.end_line LIMIT 1");
    Ok(defs(db, &which, params![of.file, of.container, of.line, of.end, of.id])?.pop())
}

/// The parts of a list of Java types.
fn parts(of: &str, by: char) -> Vec<&str> {
    let mut depth = 0;
    let apart = |letter: char| {
        depth += i32::from(letter == '<') - i32::from(letter == '>');
        letter == by && depth == 0
    };
    of.split(apart).filter(|part| !part.is_empty()).collect()
}

/// The parameter types of a Java method (`written` in java.rs).
fn taken(written: &str) -> Vec<&str> {
    parts(written.split_once('(').map_or("", |(_, rest)| rest.strip_suffix(')').unwrap_or(rest)), ';')
}

/// The type variables of a Java type, and its ancestors as written (`written` in java.rs).
fn header(written: &str) -> (Vec<&str>, Vec<&str>) {
    let head = written.split('|').next().unwrap_or_default();
    let mut depth = 0;
    let end = head.find(|letter: char| {
        depth += i32::from(letter == '<') - i32::from(letter == '>');
        depth == 0
    });
    let (variables, rest) = if head.starts_with('<') { head.split_at(end.map_or(head.len(), |end| end + 1)) } else { ("", head) };
    let variables = parts(variables.trim_start_matches('<'), ',').into_iter().map(|of| of.split([':', '>']).next().unwrap_or(of)).collect();
    (variables, parts(rest, ';').into_iter().map(|of| of.trim_start_matches('+')).collect())
}

/// The type arguments of a Java type.
fn arguments(of: &str) -> Vec<&str> {
    of.split_once('<').map_or(Vec::new(), |(_, rest)| parts(rest.strip_suffix('>').unwrap_or(rest), ','))
}

/// The last name of a Java type without its type arguments, and how many dimensions it has as an array. A type variable keeps its mark: `%` of a class, `^` of a method.
fn erased(of: &str) -> (&str, usize) {
    let name = of.split(['<', '[']).next().unwrap_or(of).trim_end_matches("...");
    let rest = of.rfind('>').map_or(of, |at| &of[at..]);
    (name.rsplit('.').next().unwrap_or(name), rest.matches("[]").count() + usize::from(rest.ends_with("...")))
}

/// The type that a type variable of a Java method or type extends: `Appendable` for B of `<B:Appendable>^B(^B)`.
fn bound<'a>(written: &'a str, variable: &str) -> &'a str {
    let bound = written.split(['<', ',', '>', '(']).find_map(|part| part.strip_prefix(variable)?.strip_prefix(':')).unwrap_or("Object");
    erased(bound.split('&').next().unwrap_or(bound)).0
}

/// Whether parameter `own` of the method written `ours` overrides parameter `wanted` of the one written `theirs` in a type above, as far as the texts say.
fn takes((own, ours): (&str, &str), (wanted, theirs): (&str, &str)) -> bool {
    let ((name, deep), (above, depth)) = (erased(own), erased(wanted));
    if above.starts_with('%') {
        // It stands for any type but a primitive one.
        return deep > depth || deep == depth && (name.starts_with(['%', '^']) || name.starts_with(char::is_uppercase) || own.contains('.'));
    }
    let same = match (name.strip_prefix('^'), above.strip_prefix('^')) {
        (Some(own), Some(wanted)) => {
            let (own, wanted) = (bound(ours, own), bound(theirs, wanted));
            own == wanted || own.starts_with('%') || wanted.starts_with('%')
        }
        // Without type parameters of its own a method takes what those of the other extend.
        (None, Some(wanted)) => name == bound(theirs, wanted),
        _ => name == above,
    };
    deep == depth && same
}

/// Whether `over`, in a type below, overrides `of`. Both have the same name.
fn overrides(over: &Def, of: &Def) -> bool {
    // In Rust that is a function without `self`, which a type has of its own too.
    let apart = |def: &Def| def.binding.as_deref() == Some("static") && def.resolver() != Some(Resolver::Rust) || def.access.as_deref() == Some("-") || def.kind == "constructor" || matches!(def.name.as_str(), "constructor" | "__init__" | "__new__");
    if apart(over) || apart(of) {
        return false;
    }
    let java = |def: &Def| def.resolver() == Some(Resolver::Java);
    let (Some(ours), Some(theirs)) = (over.written.as_deref().filter(|_| java(over)), of.written.as_deref().filter(|_| java(of))) else { return true };
    let (own, wanted) = (taken(ours), taken(theirs));
    // A method without an access word is known in its package only.
    // shortcut: packages are told apart by their last folder; read the package rows if one hierarchy has two of the same.
    let package = |def: &Def| def.path.rsplit('/').nth(1).unwrap_or_default().to_string();
    own.len() == wanted.len() && own.iter().zip(&wanted).all(|(own, wanted)| takes((own, ours), (wanted, theirs))) && (of.access.as_deref() != Some("~") || package(over) == package(of))
}

/// The methods one overrides or implements, nearest first, each with whether an interface has it, and the names of ancestors the index has not.
type Overridden = (Vec<(Def, bool)>, BTreeSet<String>);

/// The types above one, nearest first, with how many steps away, and the names of those the index has not.
#[derive(Default)]
struct Ancestry {
    types: Vec<(Def, usize)>,
    /// Each with a file that names it.
    outside: BTreeMap<String, i64>,
}

/// The types below one.
#[derive(Default)]
struct Descendants {
    /// Each with the declaration that says so, and the type between if it is further down.
    types: Vec<(Step, Def, Option<String>)>,
    stopped: bool,
}

/// How a definition relates to others, in the words of an answer.
pub(crate) struct Relation {
    word: &'static str,
    /// The others, nearest first, and the type between if there is one.
    defs: Vec<(Def, Option<String>)>,
    outside: BTreeSet<String>,
    /// There may be more: the walk ended early.
    stopped: bool,
    /// Why nothing is known of it.
    unknown: Option<String>,
}

/// What a call is made on, as far as the types are known.
pub(crate) enum On {
    /// `super.f()`, `new A().f()`, `A.f()`: it runs the method it names, never one that overrides it.
    Itself,
    /// A value of one of these types (definitions).
    Types(Vec<i64>),
    Unknown,
}

/// The type rules of each language, made when first needed.
#[derive(Default)]
struct Typed<'a> {
    ts: Option<ts_types::Rules<'a>>,
    python: Option<python_types::Rules<'a>>,
    java: Option<java_types::Rules<'a>>,
    go: Option<go_types::Rules<'a>>,
    rust: Option<rust_types::Rules<'a>>,
}

/// What an answer about something else says of ancestors and overrides.
#[derive(Default)]
pub(crate) struct Near {
    pub lines: Vec<String>,
    /// The methods they tell of.
    pub methods: Vec<i64>,
    /// A longer answer would have each with its code.
    pub short: bool,
    /// None is left out.
    pub whole: bool,
}

/// Answers about ancestors, remembered for the length of one question.
pub(crate) struct Kin<'a> {
    db: &'a Connection,
    typed: Typed<'a>,
    sets: Sets<'a>,
    ancestries: HashMap<i64, Rc<Ancestry>>,
    overridden: HashMap<i64, Rc<Overridden>>,
    /// The types below one that has member types.
    heirs: HashMap<i64, Rc<Vec<Def>>>,
    related: HashMap<(i64, i64), bool>,
    /// What a file means by the name of a type.
    meant: HashMap<(i64, String), Rc<Vec<Def>>>,
}

impl<'a> Kin<'a> {
    pub fn new(db: &'a Connection) -> Self {
        Self { db, typed: Typed::default(), sets: Sets::new(db), ancestries: HashMap::new(), overridden: HashMap::new(), heirs: HashMap::new(), related: HashMap::new(), meant: HashMap::new() }
    }

    /// The ancestors a type names itself.
    fn up(&mut self, of: &Def) -> rusqlite::Result<Vec<Step>> {
        let mut steps = above(self.db, of)?;
        for step in steps.iter_mut().filter(|step| step.defs.is_empty()) {
            step.defs = self.unlinked(of.resolver(), step.file, step.lines.0, &step.name)?;
        }
        Ok(steps)
    }

    /// The types an ancestor's name means when no import row leads to one: a member type the classes around inherit, or one of a class written before it (`Form.Meta`).
    fn unlinked(&mut self, resolver: Option<Resolver>, file: i64, line: usize, name: &str) -> rusqlite::Result<Vec<Def>> {
        if matches!(resolver, Some(Resolver::Go | Resolver::Rust)) {
            return Ok(Vec::new());
        }
        if resolver == Some(Resolver::Java) {
            let found = inherited(self.db, file, line, name)?;
            if !found.is_empty() {
                return Ok(found);
            }
        }
        let Some((holder, name)) = name.rsplit_once('.') else { return Ok(Vec::new()) };
        for holder in self.meant(file, holder)?.iter() {
            let found = member_types(self.db, holder.clone(), name, true)?;
            if !found.is_empty() {
                return Ok(found);
            }
        }
        Ok(Vec::new())
    }

    /// The types that name `of` as an ancestor, as `below`.
    fn under(&mut self, of: &Def, most: usize) -> rusqlite::Result<Vec<Step>> {
        let mut found = below(self.db, of, most)?;
        let Some(holder) = of.container.as_ref().filter(|_| !matches!(of.resolver(), Some(Resolver::Go | Resolver::Rust))) else { return Ok(found) };
        // The other way round of `unlinked`.
        for holder in defs(self.db, &format!("WHERE s.file = ?1 AND +s.name = ?2 AND s.line <= ?3 AND s.end_line >= ?3 AND s.id <> ?4 AND {TYPE}"), params![of.file, holder, of.line, of.id])? {
            for class in std::iter::once(&holder).chain(self.heirs(&holder)?.iter()) {
                let own = "base b WHERE b.file = ?1 AND (b.name = ?2 OR b.name = (SELECT local FROM export WHERE file = ?1 AND name = '') || '.' || ?2) AND b.def = 0 AND b.line > ?3 AND b.last <= ?4";
                let mut rows = bases(self.db, own, params![class.file, of.name, class.line, class.end])?;
                rows.extend(bases(self.db, "base b WHERE b.file = ?1 AND b.name = ?2 AND b.def = 0", params![class.file, format!("{}.{}", class.name, of.name)])?);
                rows.extend(bases(self.db, &format!("{NAMED} AND b.name = i.local || '.' || ?3 AND b.def = 0 WHERE e.file = ?1 AND e.local = ?2 AND e.from_name IS NULL"), params![class.file, class.name, of.name])?);
                for row in rows {
                    if !imported(self.db, row.0, &row.1)?.is_empty() || !self.unlinked(of.resolver(), row.0, row.5, &row.1)?.iter().any(|def| def.id == of.id) {
                        continue;
                    }
                    if !found.iter().any(|known| known.file == row.0 && known.lines == (row.5, row.6)) {
                        found.extend(steps(self.db, vec![row], false)?);
                    }
                }
            }
        }
        Ok(found)
    }

    fn heirs(&mut self, of: &Def) -> rusqlite::Result<Rc<Vec<Def>>> {
        if let Some(known) = self.heirs.get(&of.id) {
            return Ok(known.clone());
        }
        let (mut seen, mut found, mut at) = (HashSet::from([of.id]), Vec::new(), 0);
        let mut next = Some(of.clone());
        // shortcut: heirs past the first MOST are not looked at; count them as `stopped` if a class with member types ever has more.
        while let Some(of) = next.take().filter(|_| found.len() < MOST) {
            found.extend(below(self.db, &of, MOST)?.into_iter().flat_map(|step| step.defs).filter(|def| seen.insert(def.id)));
            next = found.get(at).cloned();
            at += 1;
        }
        Ok(self.heirs.entry(of.id).or_insert(Rc::new(found)).clone())
    }

    fn ancestry(&mut self, of: &Def) -> rusqlite::Result<Rc<Ancestry>> {
        if let Some(known) = self.ancestries.get(&of.id) {
            return Ok(known.clone());
        }
        let mut found = Ancestry::default();
        let (mut seen, mut queue) = (HashSet::from([of.id]), VecDeque::from([(of.clone(), 0)]));
        while let Some((of, depth)) = queue.pop_front() {
            for step in self.up(&of)? {
                if step.defs.is_empty() {
                    found.outside.insert(step.name, step.file);
                }
                for def in step.defs.into_iter().filter(|def| seen.insert(def.id)) {
                    queue.push_back((def.clone(), depth + 1));
                    found.types.push((def, depth + 1));
                }
            }
        }
        Ok(self.ancestries.entry(of.id).or_insert(Rc::new(found)).clone())
    }

    /// The types below `of` and the types between: those one step away, or all, nearest first. Past `most` it stops.
    fn descendants(&mut self, of: &Def, far: bool, most: usize) -> rusqlite::Result<Descendants> {
        let mut seen = HashSet::from([of.id]);
        let mut queue = VecDeque::from([(of.clone(), 0)]);
        let mut found = Descendants::default();
        while let Some((from, depth)) = queue.pop_front() {
            let mut next: Vec<(Step, Def)> = Vec::new();
            for step in self.under(&from, most)? {
                next.extend(step.defs.clone().into_iter().map(|def| (step.clone(), def)));
            }
            next.sort_by(|(_, a), (_, b)| (&a.path, a.line, a.id).cmp(&(&b.path, b.line, b.id)));
            for (step, def) in next {
                // A Rust type may implement one trait in several places (`impl From<A> for X`, `impl From<B> for X`).
                let again = def.resolver() == Some(Resolver::Rust) && depth == 0 && def.id != of.id;
                if !seen.insert(def.id) && !again {
                    continue;
                }
                if found.types.len() == most {
                    found.stopped = true;
                    return Ok(found);
                }
                if far {
                    queue.push_back((def.clone(), depth + 1));
                }
                found.types.push((step, def, (depth > 0).then(|| from.name.clone())));
            }
        }
        Ok(found)
    }

    /// The methods called `name` that the type `of` has in lines `lines` of file `file`.
    fn members(&self, of: &Def, name: &str, file: i64, lines: (usize, usize)) -> rusqlite::Result<Vec<Def>> {
        // `+` keeps SQLite to the index by file: a common name has thousands of rows.
        let which = "WHERE s.file = ?1 AND +s.name = ?2 AND s.line >= ?4 AND s.end_line <= ?5 AND s.kind IN ('method', 'function') AND (?3 IS NULL OR s.container = ?3 OR s.container LIKE ?3 || ' as %')";
        let mut found = defs(self.db, which, params![file, name, Some(&of.name).filter(|_| of.id > 0), lines.0, lines.1])?;
        // Those of a class without a name are named after the type around it.
        for at in (0..found.len()).rev() {
            if of.nameless() && !around(self.db, &found[at])?.map_or(of.id > 0, |class| class.id == of.id) {
                found.remove(at);
            }
        }
        Ok(found)
    }

    /// Whether method `over` of type `below` overrides method `of` of type `above`.
    fn runs_for(&mut self, (over, below): (&Def, &Def), (of, above): (&Def, &Def)) -> rusqlite::Result<bool> {
        if !overrides(over, of) {
            return Ok(false);
        }
        let (Some(ours), Some(theirs)) = (over.written.as_deref().filter(|_| of.resolver() == Some(Resolver::Java)), of.written.as_deref()) else { return Ok(true) };
        for (own, wanted) in taken(ours).into_iter().zip(taken(theirs)) {
            if let Some(variable) = wanted.trim_end_matches(['[', ']', '.']).strip_prefix('%') {
                // `implements Handler<Request>`: a parameter T is a Request.
                if let Some(of) = self.stands_for(below, above, variable)?.filter(|_| below.id != above.id) {
                    let of = format!("{of}{}", &wanted[1 + variable.len()..]);
                    let same = match of.strip_prefix('%') {
                        Some(_) => erased(own) == erased(&of) || erased(own) == (bound(below.written.as_deref().unwrap_or_default(), &erased(&of).0[1..]), erased(&of).1),
                        None => takes((own, ours), (&of, theirs)),
                    };
                    if !same {
                        return Ok(false);
                    }
                }
                continue;
            }
            // Two types of one name.
            let name = |of: &str| of.split(['<', '[']).next().unwrap_or_default().trim_end_matches("...").to_string();
            let (mut mine, mut other) = (self.meant(over.file, &name(own))?, self.meant(of.file, &name(wanted))?);
            let shared = |mine: &[Def], other: &[Def]| mine.iter().any(|def| other.iter().any(|other| other.id == def.id));
            if mine.is_empty() && other.is_empty() || shared(&mine, &other) {
                continue;
            }
            // Member types that the classes around inherit hide what is imported.
            for (of, name, known) in [(over, name(own), &mut mine), (of, name(wanted), &mut other)] {
                let hiding = inherited(self.db, of.file, of.line, &name)?;
                if !hiding.is_empty() {
                    *known = Rc::new(hiding);
                }
            }
            if !mine.is_empty() && !other.is_empty() && !shared(&mine, &other) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// What type variable `variable` of `above` is in `below`, a Java type under it: a type as written there, or a variable of its own. None if it does not say.
    fn stands_for(&mut self, below: &Def, above: &Def, variable: &str) -> rusqlite::Result<Option<String>> {
        let away = |of: &Def, all: &Ancestry| if of.id == above.id { Some(0) } else { all.types.iter().find(|(def, _)| def.id == above.id).map(|(_, away)| *away) };
        let Some(far) = away(below, &*self.ancestry(below)?) else { return Ok(None) };
        let written = below.written.clone().unwrap_or_default();
        for step in self.up(below)? {
            let Some(ancestor) = header(&written).1.into_iter().find(|of| of.split('<').next() == Some(&step.name) || step.defs.iter().any(|def| erased(of).0 == def.name)) else { continue };
            for def in &step.defs {
                // One step nearer each time, so a circle ends.
                if away(def, &*self.ancestry(def)?).is_none_or(|away| away >= far) {
                    continue;
                }
                let variable = if def.id == above.id { Some(format!("%{variable}")) } else { self.stands_for(def, above, variable)? };
                let Some(own) = variable.as_deref().and_then(|of| of.strip_prefix('%')) else { return Ok(variable) };
                let of = def.written.as_deref().unwrap_or_default();
                return Ok(header(of).0.iter().position(|name| *name == own).and_then(|at| arguments(ancestor).get(at).map(|of| of.to_string())));
            }
        }
        Ok(None)
    }

    fn overridden(&mut self, of: &Def) -> rusqlite::Result<Rc<Overridden>> {
        if !self.overridden.contains_key(&of.id) {
            let found = self.overrides(of)?;
            self.overridden.insert(of.id, Rc::new(found));
        }
        Ok(self.overridden[&of.id].clone())
    }

    fn overrides(&mut self, of: &Def) -> rusqlite::Result<Overridden> {
        let (mut found, mut outside) = (Vec::new(), BTreeSet::new());
        if !of.is_method() || of.container.is_none() || !overrides(of, of) {
            return Ok((found, outside));
        }
        match of.resolver() {
            Some(Resolver::Go) => {
                let Some(owner) = self.sets.owner(of)?.filter(|owner| owner.kind != "interface") else { return Ok((found, outside)) };
                for holder in self.sets.having(&owner, of)? {
                    let (interfaces, library) = self.sets.implemented(&holder, Some(&of.name))?;
                    outside.extend(library.into_iter().map(str::to_string));
                    for interface in interfaces {
                        let own = self.sets.method(&interface, &of.name)?.map_or(0, |method| method.symbol);
                        if found.iter().all(|(def, _): &(Def, bool)| def.id != own) {
                            found.extend(defs(self.db, "WHERE s.id = ?1", [own])?.into_iter().map(|own| (own, true)));
                        }
                    }
                }
            }
            Some(Resolver::Rust) => {
                // The trait of the `impl` the method stands in.
                for step in steps(self.db, bases(self.db, "base b WHERE b.file = ?1 AND b.line <= ?2 AND b.last >= ?3 AND b.kind = 3", params![of.file, of.line, of.end])?, true)? {
                    if step.defs.is_empty() {
                        outside.insert(step.name);
                    }
                    for def in step.defs {
                        found.extend(self.members(&def, &of.name, def.file, (def.line, def.end))?.into_iter().map(|own| (own, true)));
                    }
                }
            }
            _ => {
                let Some(owner) = owner(self.db, of)? else { return Ok((found, outside)) };
                let above = self.ancestry(&owner)?;
                for (name, file) in &above.outside {
                    let db = self.db;
                    if of.resolver() != Some(Resolver::Python) || self.typed.python.get_or_insert_with(|| python_types::Rules::new(db)).may_have(*file, name, &of.name)? {
                        outside.insert(name.clone());
                    }
                }
                // The body of an enum constant is a class below the enum.
                let itself = Some((owner.clone(), 0)).filter(|_| owner.kind == "enum" && of.binding.is_none());
                for (def, _) in itself.iter().chain(&above.types) {
                    for own in self.members(def, &of.name, def.file, (def.line, def.end))? {
                        if own.id != of.id && (own.binding.is_some() || def.id != owner.id) && self.runs_for((of, &owner), (&own, def))? {
                            found.push((own, def.kind == "interface"));
                        }
                    }
                }
            }
        }
        Ok((found, outside))
    }

    /// The methods that override or implement `of`, nearest first. True if there may be more than those of `most` types.
    fn overriding(&mut self, of: &Def, most: usize) -> rusqlite::Result<(Vec<Def>, bool)> {
        if of.container.is_none() || !overrides(of, of) {
            return Ok((Vec::new(), false));
        }
        if of.resolver() == Some(Resolver::Go) {
            let Some(owner) = self.sets.owner(of)?.filter(|owner| owner.kind == "interface") else { return Ok((Vec::new(), false)) };
            let mut found: Vec<Def> = Vec::new();
            for holder in self.sets.implementing(&owner)?.unwrap_or_default() {
                let own = self.sets.method(&holder, &of.name)?.map_or(0, |method| method.symbol);
                if own != of.id && found.iter().all(|def| def.id != own) {
                    found.extend(defs(self.db, "WHERE s.id = ?1", [own])?);
                }
            }
            return Ok((found, false));
        }
        let Some(owner) = owner(self.db, of)? else { return Ok((Vec::new(), false)) };
        let Descendants { types, stopped, .. } = self.descendants(&owner, true, most)?;
        if stopped {
            // A class that everything extends: go up from the methods of that name, if they are fewer.
            let named = defs(self.db, "WHERE s.name = ?1 AND s.kind IN ('method', 'function') AND s.container IS NOT NULL AND s.id <> ?2 LIMIT ?3", params![of.name, of.id, most + 1])?;
            if named.len() <= most {
                let mut found = Vec::new();
                for own in named.into_iter().filter(|own| own.resolver() == of.resolver()) {
                    if self.overridden(&own)?.0.iter().any(|(def, _)| def.id == of.id) {
                        let class = self::owner(self.db, &own)?;
                        let away = class.map(|class| self.ancestry(&class)).transpose()?.and_then(|above| above.types.iter().find(|(def, _)| def.id == owner.id).map(|(_, away)| *away));
                        found.push((away, own));
                    }
                }
                found.sort_by(|(a, own), (b, other)| (a, &own.path, own.line).cmp(&(b, &other.path, other.line)));
                return Ok((found.into_iter().map(|(_, own)| own).collect(), false));
            }
        }
        let mut found = Vec::new();
        if owner.kind == "enum" && of.binding.is_some() {
            found.extend(self.members(&owner, &of.name, owner.file, (owner.line, owner.end))?.into_iter().filter(|own| own.binding.is_none() && overrides(own, of)));
        }
        for (step, def, _) in types {
            let (file, lines) = if def.resolver() == Some(Resolver::Rust) { (step.file, step.lines) } else { (def.file, (def.line, def.end)) };
            for own in self.members(&def, &of.name, file, lines)? {
                if own.id != of.id && self.runs_for((&own, &def), (of, &owner))? {
                    found.push(own);
                }
            }
        }
        Ok((found, stopped))
    }

    /// The definitions that have to take the same parameters as `found`. None if there are too many to look at.
    pub fn family(&mut self, found: &[&Found]) -> rusqlite::Result<Option<Family>> {
        let own = defs(self.db, "WHERE s.id IN (SELECT value FROM json_each(?1)) ORDER BY s.line", [json!(found.iter().map(|row| row.0).collect::<Vec<_>>()).to_string()])?;
        let mut all = Family { defs: Vec::new(), also: Vec::new(), outside: BTreeSet::new() };
        let mut seen = HashSet::new();
        for def in own {
            let (above, outside) = &*self.overridden(&def)?;
            all.outside.extend(outside.iter().cloned());
            all.defs.extend(std::iter::once(def).chain(above.iter().map(|(def, _)| def.clone())).filter(|def| seen.insert(def.id)));
        }
        for def in all.defs.clone().iter().filter(|def| def.is_method()) {
            let (under, stopped) = self.overriding(def, MOST)?;
            if stopped {
                return Ok(None);
            }
            all.defs.extend(under.into_iter().filter(|def| seen.insert(def.id)));
        }
        for def in &all.defs {
            for (other, _) in self.overridden(def)?.0.iter().filter(|(other, _)| !seen.contains(&other.id)) {
                all.also.push((format!("{} {}:{}", def.full(), def.path, def.line), format!("{} {}:{}", other.full(), other.path, other.line)));
            }
        }
        Ok(Some(all))
    }

    /// Whether the method `of` is one that others implement, not override.
    fn is_interface(&self, of: &Def) -> rusqlite::Result<bool> {
        Ok(matches!(of.resolver(), Some(Resolver::Go | Resolver::Rust)) || owner(self.db, of)?.is_some_and(|owner| owner.kind == "interface"))
    }

    /// How `of` relates to others. Unless `far`, of types only those one step away and of methods those in the nearest types.
    fn relations(&mut self, of: &Def, far: bool) -> rusqlite::Result<Vec<Relation>> {
        let relation = |word, defs: Vec<(Def, Option<String>)>, outside, stopped| Relation { word, defs, outside, stopped, unknown: None };
        let mut found = Vec::new();
        if of.is_method() {
            let over = self.overridden(of)?;
            let (interfaces, classes): (Vec<_>, Vec<_>) = over.0.iter().cloned().partition(|(_, interface)| *interface);
            for (word, defs) in [("overrides", classes), ("implements", interfaces)] {
                found.push(relation(word, defs.into_iter().map(|(def, _)| (def, None)).collect(), BTreeSet::new(), false));
            }
            // An ancestor the index has not says nothing of the method, except in Go, where it has the method.
            if of.resolver() == Some(Resolver::Go) {
                found[1].outside = over.1.clone();
            }
            let (under, stopped) = self.overriding(of, if far { MOST } else { FEW })?;
            found.push(relation(if self.is_interface(of)? { "implemented by" } else { "overridden by" }, under.into_iter().map(|def| (def, None)).collect(), BTreeSet::new(), stopped));
        } else {
            let up = self.up(of)?;
            for (word, kind) in [("extends", Kind::Extends), ("implements", Kind::Implements)] {
                let steps = up.iter().filter(|step| step.kind == kind);
                let outside = steps.clone().filter(|step| step.defs.is_empty()).map(|step| step.name.clone()).collect();
                found.push(relation(word, steps.flat_map(|step| step.defs.iter().map(|def| (def.clone(), None))).collect(), outside, false));
            }
            let go = of.resolver() == Some(Resolver::Go);
            if far && !go {
                let direct: HashSet<i64> = up.iter().flat_map(|step| step.defs.iter().map(|def| def.id)).collect();
                let all = self.ancestry(of)?;
                let further = all.types.iter().filter(|(def, _)| !direct.contains(&def.id)).map(|(def, _)| (def.clone(), None)).collect();
                found.push(relation("further up", further, all.outside.keys().filter(|name| up.iter().all(|step| step.name != **name)).cloned().collect(), false));
            }
            if go && of.kind != "interface" {
                let (interfaces, library) = self.sets.implemented(of, None)?;
                found[1] = relation("implements", interfaces.into_iter().map(|def| (def, None)).collect(), library.into_iter().map(str::to_string).collect(), false);
            }
            let under = self.descendants(of, far, if far { MOST } else { FEW })?;
            for (word, kind) in [("extended by", Kind::Extends), ("implemented by", Kind::Implements)] {
                let mut defs = Vec::new();
                for (step, mut def, via) in under.types.iter().filter(|(step, ..)| step.kind == kind).cloned() {
                    if def.resolver() == Some(Resolver::Rust) {
                        // The `impl` says more than the type: it holds the methods.
                        let path: String = self.db.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([step.file], |row| row.get(0))?;
                        (def.path, def.line, def.end) = (path, step.lines.0, step.lines.1);
                    }
                    defs.push((def, via));
                }
                let stopped = under.stopped && (!defs.is_empty() || kind == Kind::Extends && under.types.is_empty());
                found.push(relation(word, defs, BTreeSet::new(), stopped));
            }
            if go && of.kind == "interface" {
                let implementing = self.sets.implementing(of)?;
                let missing = self.sets.missing(of)?.filter(|_| implementing.is_none());
                let mut by = relation("implemented by", implementing.unwrap_or_default().into_iter().map(|def| (def, None)).collect(), BTreeSet::new(), false);
                by.unknown = missing.map(|name| format!("not known without the methods of {name}"));
                found.push(by);
            }
        }
        found.retain(|relation| !relation.defs.is_empty() || !relation.outside.is_empty() || relation.stopped || relation.unknown.is_some());
        Ok(found)
    }

    /// The relations of the definitions `found`, all of one file. Those of one name and holder (overloads, merged declarations) are one. True if `most` relations left some out.
    fn all(&mut self, found: &[&Found], far: bool, most: usize) -> rusqlite::Result<(Vec<(String, Relation)>, bool)> {
        let mut all: Vec<(String, Relation)> = Vec::new();
        for row in found {
            if all.len() >= most {
                return Ok((all, true));
            }
            let Some(def) = defs(self.db, "WHERE s.id = ?1", [row.0])?.pop() else { continue };
            for relation in self.relations(&def, far)? {
                match all.iter_mut().find(|(of, known)| *of == def.full() && known.word == relation.word) {
                    Some((_, known)) => {
                        known.defs.extend(relation.defs.into_iter().filter(|(def, _)| known.defs.iter().all(|(other, _)| other.id != def.id)).collect::<Vec<_>>());
                        known.outside.extend(relation.outside);
                    }
                    None => all.push((def.full(), relation)),
                }
            }
        }
        Ok((all, false))
    }

    /// The same in a few lines, for an answer about something else. With `code`, up to that many methods that override or implement one are given with their code: whoever changes a method changes those too.
    pub fn lines(&mut self, root: &Path, found: &[&Found], mut code: Option<usize>, beneath: Option<&Beneath>) -> rusqlite::Result<Near> {
        let (mut all, more) = self.all(found, false, LINES)?;
        all.truncate(if more { LINES - 1 } else { LINES });
        let several = found.iter().any(|row| row.4 != found[0].4);
        let families = all.iter().filter(|(_, relation)| relation.word.ends_with("by")).count();
        let (mut lines, mut methods, mut short, mut whole) = (Vec::new(), Vec::new(), false, !more);
        for (of, Relation { word, defs, outside, stopped, unknown }) in &all {
            // Overloads of one method are one. Two types of one name, or two `impl`s for one type, have a method each.
            let mut seen = HashSet::new();
            let mut reached: Vec<Reached> = Vec::new();
            for (def, _) in defs {
                let overloads = def.is_method() && !matches!(def.resolver(), Some(Resolver::Go | Resolver::Rust));
                let of = if overloads { holders(self.db, def.file, def.line)?.first().map(|of| of.line) } else { Some(def.line) };
                if seen.insert((def.file, &def.container, &def.name, &def.binding, of)) {
                    reached.push(def.reached());
                }
            }
            let below = word.ends_with("by") && defs.iter().all(|(def, _)| def.is_method());
            methods.extend(defs.iter().filter(|(def, _)| def.is_method()).map(|(def, _)| def.id));
            let head = format!("{}{word}", if several { format!("{of} ") } else { String::new() });
            whole &= !stopped && unknown.is_none();
            // Without this some agents ask for each of them.
            let (who, own) = if reached.len() == 1 { ("the only one", "its") } else { ("all there are", "their") };
            let told = match beneath.filter(|beneath| families == 1 && !beneath.more).map(|beneath| beneath.calls.len()) {
                _ if !below || *stopped || reached.is_empty() => String::new(),
                Some(0) => format!(" ({who}, without calls of {own} own)"),
                Some(_) => format!(" ({who}, every call of {own} own is below)"),
                None => " (calls in this answer too)".to_string(),
            };
            if let Some(room) = code.as_mut().filter(|_| below && !stopped && !reached.is_empty()) {
                if reached.len() <= *room {
                    *room -= reached.len();
                    let item = |one: &Reached| Item { text: format!("{}:{} {}", one.path, one.line, full(one.holder.as_deref(), &one.name)), quote: Some((one.path.clone(), one.line, one.name.clone())) };
                    let list = List { summary: format!("{head} {}{told}:", reached.len()), note: None, groups: vec![(String::new(), reached.iter().map(item).collect())] };
                    let mut part = json!({});
                    list.write(self.db, root, &Window { source: 0, snippets: true, offset: 0, limit: usize::MAX, lines: usize::MAX, skip_unconfirmed: false }, &mut part)?;
                    let written = part["lines"].as_array().into_iter().flatten().filter_map(Value::as_str);
                    match reached.len() {
                        1 => lines.extend(written.skip(1).map(|line| format!("{head}{told}: {}", line.trim_start()))),
                        _ => lines.extend(written.map(str::to_string)),
                    }
                    continue;
                }
                short |= reached.len() <= WHOLE / 3;
            }
            let (mut line, shown) = in_a_line(&found[0].2, if below { 10 * SUMMARY } else { SUMMARY }, reached.iter());
            line.extend(unknown.clone());
            let left = reached.len() - shown;
            let count = if reached.len() > 1 && word.ends_with("by") { format!(" {}{}", reached.len(), if *stopped { "+" } else { "" }) } else { String::new() };
            whole &= left == 0;
            if left > 0 || *stopped {
                line.push_str(&format!("; {left}{} more (`show: \"type_hierarchy\"`)", if *stopped { "+" } else { "" }));
            }
            if !outside.is_empty() {
                let some: Vec<&str> = outside.iter().take(LINES).map(String::as_str).collect();
                let more = if outside.len() > some.len() { format!(", {} more", outside.len() - some.len()) } else { String::new() };
                line.push_str(&format!("{}not in the index: {}{more}", if line.is_empty() { "" } else { "; " }, some.join(", ")));
            }
            lines.push(format!("{head}{count}{told}: {line}"));
        }
        if more {
            lines.push("what other definitions here implement or override: ask for `Owner.name`".to_string());
        }
        Ok(Near { lines, methods, short, whole })
    }

    /// Those of `found` that override or implement none of the others: an answer about them has the others with it. All, if they are too many to look at.
    pub fn tops<'f>(&mut self, found: &'f [Found]) -> rusqlite::Result<Vec<&'f Found>> {
        let under = self.among(&found.iter().map(|row| row.0).collect())?;
        Ok(found.iter().filter(|row| !under.contains_key(&row.0)).collect())
    }

    /// Those of the definitions `ids` that override or implement another of them, and that one. None, if they are too many to look at.
    pub fn among(&mut self, ids: &HashSet<i64>) -> rusqlite::Result<HashMap<i64, i64>> {
        let mut under = HashMap::new();
        if ids.len() <= FEW {
            for def in defs(self.db, "WHERE s.id IN (SELECT value FROM json_each(?1))", [json!(ids).to_string()])? {
                if let Some((over, _)) = self.overridden(&def)?.0.iter().find(|(over, _)| ids.contains(&over.id)) {
                    under.insert(def.id, over.id);
                }
            }
        }
        Ok(under)
    }

    /// The types file `file` means by the name `name`.
    fn meant(&mut self, file: i64, name: &str) -> rusqlite::Result<Rc<Vec<Def>>> {
        if let Some(known) = self.meant.get(&(file, name.to_string())) {
            return Ok(known.clone());
        }
        let mut found = defs(self.db, &format!("WHERE s.file = ?1 AND +s.name = ?2 AND {TYPE} AND s.kind <> 'variable'"), params![file, name])?;
        if found.is_empty() {
            found = imported(self.db, file, name)?;
        }
        Ok(self.meant.entry((file, name.to_string())).or_insert(Rc::new(found)).clone())
    }

    /// What the calls of `name` at a place are made on, without those that run the method they name and never one that overrides it. With it the overload a Java call names, if known.
    fn open_calls(&mut self, file: i64, line: usize, name: &str, resolver: Option<Resolver>) -> rusqlite::Result<Vec<(On, Option<i64>)>> {
        let mut calls = self.db.prepare_cached("SELECT id, expr FROM call WHERE file = ?1 AND name = ?2 AND line = ?3 AND outer IS NULL")?;
        let calls = calls.query_map(params![file, name, line], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<Vec<(i64, Option<String>)>, _>>()?;
        let (db, Typed { ts, python, java, go, rust }) = (self.db, &mut self.typed);
        let mut open = Vec::new();
        for (call, expr) in calls {
            let mut chosen = None;
            let on = match (resolver, expr) {
                (Some(Resolver::Oxc), Some(expr)) => ts.get_or_insert_with(|| ts_types::Rules::new(db)).made_on(file, &expr)?,
                (Some(Resolver::Python), Some(_)) => python.get_or_insert_with(|| python_types::Rules::new(db)).made_on(call, name)?,
                (Some(Resolver::Java), Some(_)) => {
                    let rules = java.get_or_insert_with(|| java_types::Rules::new(db));
                    chosen = rules.chosen(call)?;
                    rules.made_on(call)?
                }
                (Some(Resolver::Go), Some(expr)) => go.get_or_insert_with(|| go_types::Rules::new(db)).made_on(file, &expr)?,
                (Some(Resolver::Rust), Some(_)) => {
                    let rules = rust.get_or_insert_with(|| rust_types::Rules::new(db));
                    chosen = rules.runs(call)?;
                    rules.made_on(call)?
                }
                _ => On::Unknown,
            };
            open.extend(Some((on, chosen)).filter(|(on, _)| !matches!(on, On::Itself)));
        }
        Ok(open)
    }

    /// Whether the calls at a place, linked to a method `over` that one of the type `owner` overrides, may run that one: not if they name another overload, or are made on a type that shares no object with `owner`.
    fn may_run(&mut self, file: i64, line: usize, over: &Def, owner: &Def) -> rusqlite::Result<bool> {
        for (on, chosen) in self.open_calls(file, line, &over.name, owner.resolver())? {
            let named = if owner.resolver() == Some(Resolver::Rust) { owner.id } else { over.id };
            if chosen.is_some_and(|chosen| chosen != named) {
                continue;
            }
            let On::Types(types) = on else { return Ok(true) };
            let types = defs(self.db, "WHERE s.id IN (SELECT value FROM json_each(?1))", [json!(types).to_string()])?;
            if types.is_empty() {
                return Ok(true);
            }
            for of in &types {
                let may = match owner.resolver() {
                    // A struct that embeds the interface may hold any type that implements it.
                    Some(Resolver::Go) => of.kind != "interface" || self.sets.implements(owner, of)?,
                    Some(Resolver::Rust) => true,
                    _ => self.related(of, owner)?,
                };
                if may {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether each call of `name` at a place is known to name one of `others`, the overloads beside those asked about. A link goes by name and holder. Only Java tells which one a call names.
    pub fn names_others(&mut self, file: i64, line: usize, name: &str, others: &HashSet<i64>) -> rusqlite::Result<bool> {
        let calls = self.db.prepare_cached("SELECT id FROM call WHERE file = ?1 AND name = ?2 AND line = ?3")?.query_map(params![file, name, line], |row| row.get(0))?.collect::<Result<Vec<i64>, _>>()?;
        let (db, Typed { java, .. }) = (self.db, &mut self.typed);
        for &call in &calls {
            let chosen = java.get_or_insert_with(|| java_types::Rules::new(db)).chosen(call)?;
            if chosen.is_none_or(|chosen| !others.contains(&chosen)) {
                return Ok(false);
            }
        }
        Ok(!calls.is_empty())
    }

    /// The overload that `call` names, where the arguments tell.
    pub fn overload(&mut self, call: i64) -> rusqlite::Result<Option<i64>> {
        let (db, Typed { java, .. }) = (self.db, &mut self.typed);
        java.get_or_insert_with(|| java_types::Rules::new(db)).chosen(call)
    }

    /// The other overloads of a Java method.
    fn overloads(&self, of: &Def) -> rusqlite::Result<HashSet<i64>> {
        if of.resolver() != Some(Resolver::Java) {
            return Ok(HashSet::new());
        }
        Ok(self.alike(of)?.into_iter().map(|def| def.id).collect())
    }

    /// The other definitions of the file with the name and the holder of this one. A link that goes by those is of all of them.
    pub fn alike(&self, of: &Def) -> rusqlite::Result<Vec<Def>> {
        defs(self.db, "WHERE s.file = ?1 AND +s.name = ?2 AND s.container IS ?3 AND s.id <> ?4", params![of.file, of.name, of.container, of.id])
    }

    /// Whether an object may be both: one type is the other or below it, or a type is below both.
    fn related(&mut self, a: &Def, b: &Def) -> rusqlite::Result<bool> {
        let key = (a.id.min(b.id), a.id.max(b.id));
        if let Some(known) = self.related.get(&key) {
            return Ok(*known);
        }
        let mut found = a.id == b.id || self.has_above(a, b)? || self.has_above(b, a)?;
        for heir in if found { Rc::default() } else { self.heirs(b)? }.iter() {
            found = found || self.has_above(heir, a)?;
        }
        self.related.insert(key, found);
        Ok(found)
    }

    fn has_above(&mut self, of: &Def, above: &Def) -> rusqlite::Result<bool> {
        Ok(self.ancestry(of)?.types.iter().any(|(def, _)| def.id == above.id))
    }

    /// The methods that `symbol` overrides or implements, for a walk: a call of theirs may run it.
    pub fn over(&mut self, symbol: i64) -> rusqlite::Result<Vec<(i64, String)>> {
        let Some(def) = defs(self.db, "WHERE s.id = ?1", [symbol])?.pop() else { return Ok(Vec::new()) };
        Ok(self.overridden(&def)?.0.iter().map(|(def, _)| (def.id, def.full())).collect())
    }

    /// The ancestors outside the index of the methods `found`, by which they may be called.
    pub fn outside(&mut self, found: &[&Found]) -> rusqlite::Result<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        for row in found {
            if let Some(def) = defs(self.db, "WHERE s.id = ?1", [row.0])?.pop() {
                names.extend(self.overridden(&def)?.1.iter().cloned());
            }
        }
        Ok(names)
    }

    /// Whether a call linked to a method may run one that overrides it: it does not say which one it runs.
    pub fn open(&mut self, site: &Site) -> rusqlite::Result<bool> {
        let Some(def) = defs(self.db, "WHERE s.id = ?1", [site.symbol])?.pop() else { return Ok(false) };
        Ok(!self.open_calls(site.file, site.line, &def.name, def.resolver())?.is_empty())
    }

    /// The calls that may run the methods `found` though they name a method these override or implement, at most `most`.
    pub fn through(&mut self, found: &[&Found], most: usize) -> rusqlite::Result<Through> {
        let mut over: Vec<(Def, Vec<Def>)> = Vec::new();
        let mut outside = BTreeSet::new();
        for row in found {
            let Some(def) = defs(self.db, "WHERE s.id = ?1", [row.0])?.pop().filter(Def::is_method) else { continue };
            let (above, names) = &*self.overridden(&def)?;
            outside.extend(names.iter().cloned());
            if above.is_empty() {
                continue;
            }
            let holders = match (def.resolver(), owner(self.db, &def)?) {
                (Some(Resolver::Go), _) => match self.sets.owner(&def)? {
                    Some(owner) => self.sets.having(&owner, &def)?,
                    None => continue,
                },
                (Some(Resolver::Rust), _) => vec![def.clone()],
                (_, owner) => Vec::from_iter(owner),
            };
            for (above, _) in above {
                match over.iter_mut().find(|(known, _)| known.id == above.id) {
                    Some((_, owners)) => owners.extend(holders.iter().cloned()),
                    None => over.push((above.clone(), holders.clone())),
                }
            }
        }
        let ids: Vec<i64> = over.iter().map(|(def, _)| def.id).collect();
        let mut sites = if ids.is_empty() { Vec::new() } else { Callers::new(self.db)?.of(lang::of(&found[0].2).map(|lang| lang.resolver), &ids)? };
        let paths = paths(self.db, sites.iter().map(|site| site.file))?;
        sites.sort_by(|a, b| (&paths[&a.file], a.line).cmp(&(&paths[&b.file], b.line)));
        let mut around = self.db.prepare_cached("SELECT container, name FROM symbol WHERE id = ?1")?;
        let mut all: HashMap<i64, BTreeSet<Place>> = HashMap::new();
        let (mut count, mut more) = (0, false);
        for site in sites {
            let Some((named, _)) = over.iter().find(|(def, _)| def.id == site.symbol) else { continue };
            // A link that goes by name and holder stands for every overload.
            let mut may = None;
            for (def, owners) in over.iter().filter(|(def, _)| def.file == named.file && def.name == named.name && def.container == named.container) {
                for owner in owners {
                    if may.is_none() && self.may_run(site.file, site.line, def, owner)? {
                        may = Some(def.id);
                    }
                }
            }
            let Some(of) = may else { continue };
            more = count == most;
            if more {
                break;
            }
            let within = around.query_row([site.caller], |row| Ok(full(row.get::<_, Option<String>>(0)?.as_deref(), &row.get::<_, String>(1)?))).optional()?.unwrap_or("-".to_string());
            count += usize::from(all.entry(of).or_default().insert((paths[&site.file].clone(), site.line, within)));
        }
        Ok(Through { calls: over.into_iter().filter_map(|(def, _)| Some((all.remove(&def.id)?, def))).map(|(places, def)| (def, places)).collect(), outside, more })
    }

    /// The calls of the methods that override or implement those of `found`, at most `most`, by the method they name. They run another method, but whoever changes what `found` takes has to change them too.
    pub fn beneath(&mut self, found: &[&Found], most: usize) -> rusqlite::Result<Beneath> {
        let mut under: Vec<Def> = Vec::new();
        let (mut interface, mut more) = (false, false);
        for row in found {
            let Some(def) = defs(self.db, "WHERE s.id = ?1", [row.0])?.pop().filter(Def::is_method) else { continue };
            let (over, stopped) = self.overriding(&def, most)?;
            interface |= !over.is_empty() && self.is_interface(&def)?;
            more |= stopped;
            under.extend(over);
        }
        let mut seen: HashSet<i64> = found.iter().map(|row| row.0).collect();
        under.retain(|def| seen.insert(def.id));
        let word = (!under.is_empty()).then_some(if interface { "implements" } else { "overrides" });
        let ids: Vec<i64> = under.iter().map(|def| def.id).collect();
        let mut others: HashMap<i64, HashSet<i64>> = HashMap::new();
        for def in &under {
            others.insert(def.id, self.overloads(def)?.into_iter().filter(|id| !ids.contains(id)).collect());
        }
        let mut sites = if ids.is_empty() { Vec::new() } else { Callers::new(self.db)?.of(lang::of(&found[0].2).map(|lang| lang.resolver), &ids)? };
        let paths = paths(self.db, sites.iter().map(|site| site.file))?;
        sites.sort_by(|a, b| (&paths[&a.file], a.line).cmp(&(&paths[&b.file], b.line)));
        let mut around = self.db.prepare_cached("SELECT container, name FROM symbol WHERE id = ?1")?;
        let mut all: HashMap<i64, BTreeSet<Place>> = HashMap::new();
        // Overloads share their calls, and a call may be linked to several of the methods.
        let mut placed = HashSet::new();
        for site in sites {
            let others = others.get(&site.symbol).filter(|others| !others.is_empty());
            if others.is_some_and(|others| self.names_others(site.file, site.line, &under[0].name, others).unwrap_or(false)) {
                continue;
            }
            if placed.insert((site.file, site.line)) {
                if placed.len() > most {
                    more = true;
                    break;
                }
                let within = around.query_row([site.caller], |row| Ok(full(row.get::<_, Option<String>>(0)?.as_deref(), &row.get::<_, String>(1)?))).optional()?.unwrap_or("-".to_string());
                all.entry(site.symbol).or_default().insert((paths[&site.file].clone(), site.line, within));
            }
        }
        Ok(Beneath { calls: under.into_iter().filter_map(|def| Some((all.remove(&def.id)?, def))).map(|(places, def)| (def, places)).collect(), word, more })
    }
}

/// A call: file, line and caller.
type Place = (String, usize, String);

/// Calls that may run a method though they name another, by the method they name, the nearest first.
#[derive(Default)]
pub(crate) struct Through {
    calls: Vec<(Def, BTreeSet<Place>)>,
    /// Ancestors the index has not, whose callers it cannot know.
    outside: BTreeSet<String>,
    /// There are more than those looked at.
    more: bool,
}

impl Through {
    /// Whether an answer with `shown` of the calls has all there may be.
    pub fn whole(&self, shown: usize) -> bool {
        shown == self.count() && !self.more && self.outside.is_empty()
    }

    pub fn places(&self) -> impl Iterator<Item = (String, usize)> {
        self.calls.iter().flat_map(|(_, places)| places).map(|(path, line, _)| (path.clone(), *line))
    }

    pub fn count(&self) -> usize {
        self.calls.iter().map(|(_, places)| places.len()).sum()
    }

    /// What the line that counts callers says of them.
    pub fn counted(&self) -> Vec<String> {
        let named = |names: Vec<String>| match &names[..] {
            [one] => one.clone(),
            [one, other] => format!("{one} and {other}"),
            [one, rest @ ..] => format!("{one} and {} others", rest.len()),
            [] => String::new(),
        };
        let through = (self.count() > 0).then(|| format!("{}{} through {}", self.count(), if self.more { "+" } else { "" }, named(self.calls.iter().map(|(of, _)| of.full()).collect())));
        let outside = (!self.outside.is_empty()).then(|| format!("may be called through {}, not in the index", named(self.outside.iter().cloned().collect())));
        through.into_iter().chain(outside).collect()
    }

    /// The same with the first `most` places, for a line about one definition.
    pub fn told(&self, most: usize) -> Vec<String> {
        let mut told = self.counted();
        let places: Vec<String> = self.calls.iter().flat_map(|(_, places)| places).map(|(path, line, within)| format!("{path} {within}:{line}")).collect();
        if let (Some(line), false) = (told.first_mut(), places.is_empty()) {
            line.push_str(&format!(": {}", some(&places, most)));
        }
        told
    }

    /// The first few, for an answer about a definition of file `own`: lines, and how many calls they give.
    pub fn first(&self, db: &Connection, root: &Path, own: &str, window: &Window) -> rusqlite::Result<(Vec<Value>, usize)> {
        let mut list = List::default();
        let mut left = window.limit;
        for (of, places) in &self.calls {
            let shown = left.min(places.len());
            left -= shown;
            let items = places.iter().take(shown).map(|(path, line, within)| Item { text: format!("{path}:{line} {within}"), quote: Some((path.clone(), *line, String::new())) }).collect();
            let some = if shown < places.len() { format!(" ({shown} of {}{}; ask for {} to see all)", places.len(), if self.more { "+" } else { "" }, of.full()) } else { String::new() };
            list.groups.push((format!("calls of {} {}:{}, which may run this one{some}:", of.full(), if of.path == own { "here" } else { &of.path }, of.line), items));
        }
        let mut part = json!({});
        let shown = list.write(db, root, window, &mut part)?.at;
        let lines = part["lines"].as_array_mut().filter(|_| shown > 0).map(|lines| lines.split_off(1));
        Ok((lines.unwrap_or_default(), shown))
    }
}

/// Calls of the methods that override or implement one, by the method, the nearest first.
pub(crate) struct Beneath {
    calls: Vec<(Def, BTreeSet<Place>)>,
    /// What those methods do to it. None if there are none.
    word: Option<&'static str>,
    /// There are more than those looked at.
    pub more: bool,
}

impl Beneath {
    pub fn places(&self) -> impl Iterator<Item = (String, usize)> {
        self.calls.iter().flat_map(|(_, places)| places).map(|(path, line, _)| (path.clone(), *line))
    }

    /// What the line that counts callers says of them. None is said too, or each of the methods would be asked for.
    pub fn counted(&self) -> Option<String> {
        Some(format!("{}{} of what {} it", self.places().count(), if self.more { "+" } else { "" }, self.word?))
    }

    /// As many as fit in `window`, for an answer about a definition of file `own`: lines, how many calls they give, and whether a longer answer would have them all.
    pub fn first(&self, db: &Connection, root: &Path, own: &str, window: &Window) -> rusqlite::Result<(Vec<Value>, usize, bool)> {
        let mut list = List::default();
        let word = self.word.unwrap_or_default();
        for (of, places) in &self.calls {
            let items = places.iter().map(|(path, line, within)| Item { text: format!("{path}:{line} {within}"), quote: Some((path.clone(), *line, String::new())) }).collect();
            list.groups.push((format!("calls of {} {}:{}, which {} this one:", of.full(), if of.path == own { "here" } else { &of.path }, of.line, word), items));
        }
        let mut part = json!({});
        let end = list.write(db, root, window, &mut part)?;
        let mut lines = part["lines"].as_array_mut().filter(|_| end.at > 0).map(|lines| lines.split_off(1)).unwrap_or_default();
        let left = end.at < end.total;
        if (left || self.more) && window.lines > 0 {
            lines.push(json!(format!("{}{} more calls of what {} this one (`show: \"type_hierarchy\"` names it all): ask for each, or with a higher `limit`", end.total - end.at, if self.more { "+" } else { "" }, word)));
        }
        Ok((lines, end.at, left && !self.more))
    }
}

/// Everything the definitions `found` extend, implement and override, and what does so to them, at any distance.
pub(crate) fn listing(db: &Connection, found: &[&Found]) -> rusqlite::Result<List> {
    let (all, _) = Kin::new(db).all(found, true, usize::MAX)?;
    let several = found.iter().any(|row| row.4 != found[0].4);
    let mut counts = Vec::new();
    let mut groups = Vec::new();
    let mut stopped = false;
    for (of, relation) in all {
        let of = if several { format!("{of} ") } else { String::new() };
        match &relation.unknown {
            Some(why) => counts.push(format!("{of}{} {why}", relation.word)),
            None => counts.push(format!("{of}{} {}", relation.word, relation.defs.len() + relation.outside.len())),
        }
        stopped |= relation.stopped;
        let mut items: Vec<Item> = Vec::new();
        for (def, via) in relation.defs {
            let via = via.map(|via| format!(" via {via}")).unwrap_or_default();
            items.push(Item { text: format!("{}:{}-{} {}{via}", def.path, def.line, def.end, def.full()), quote: Some((def.path, def.line, def.name)) });
        }
        items.extend(relation.outside.into_iter().map(|name| Item { text: format!("{name} (not in the index)"), quote: None }));
        if !items.is_empty() {
            groups.push((format!("{of}{}", relation.word), items));
        }
    }
    let summary = if counts.is_empty() { "hierarchy: no ancestors, nothing implements, extends or overrides it".to_string() } else { format!("hierarchy: {}", counts.join(", ")) };
    let note = stopped.then(|| format!("not followed: types past the first {MOST} below it"));
    Ok(List { summary, note, groups })
}

/// Every method with those it overrides or implements and the calls that may run it by them, and every type with the ancestors it names, for measuring: one JSON line each.
pub fn dump(db: &Connection, mut each: impl FnMut(String)) -> rusqlite::Result<()> {
    let mut kin = Kin::new(db);
    let place = |def: &Def| json!([def.path, def.line, def.full()]);
    let nameless = bases(db, "base b WHERE b.sub = 0 AND b.by = ''", [])?.iter().map(|row| unlisted(db, row)).collect::<Result<Vec<_>, _>>()?;
    for def in defs(db, "ORDER BY f.path, s.line, s.id", [])?.into_iter().chain(nameless) {
        if def.is_method() {
            let over = kin.overridden(&def)?;
            for (over, _) in &over.0 {
                each(json!(["over", place(&def), place(over)]).to_string());
            }
            if !over.0.is_empty() {
                let row = (def.id, def.file, def.path.clone(), def.kind.clone(), def.container.clone(), def.binding.clone(), def.line, def.end, 0);
                for (of, places) in kin.through(&[&row], usize::MAX)?.calls {
                    let places: Vec<Value> = places.iter().map(|(path, line, _)| json!([path, line])).collect();
                    each(json!(["call", place(&def), place(&of), places]).to_string());
                }
            }
        } else {
            for step in kin.up(&def)? {
                for of in &step.defs {
                    each(json!(["base", place(&def), place(of)]).to_string());
                }
            }
            if def.resolver() == Some(Resolver::Go) && def.kind != "interface" {
                for of in kin.sets.implemented(&def, None)?.0 {
                    each(json!(["base", place(&def), place(&of)]).to_string());
                }
            }
        }
    }
    Ok(())
}
