//! Go: a type implements an interface by having its methods, without saying so. Read here are the methods' signatures as written, and compared when asked: which types have every method of an interface.
//!
//! A signature is `(P,P)R` or `(P,P)(R,R)`: types without spaces, parameter names and comments, `...T` for a variadic parameter, `any` for `interface{}`, `%N` for the Nth type parameter of the type that has the method.
//! Types keep the names their file gives them. Two are the same if the import rows of both files lead to one definition, or to one name of a package outside the repository.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fmt::Write,
    rc::Rc,
    sync::LazyLock,
};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use tree_sitter::Node;

use crate::hierarchy::{Def, TYPE, above, below, defs};

/// Deeper types are not read. It guards the stack.
const DEEPEST: usize = 100;
/// The text kept for an interface that lists types (`~int | string`): no value has it as its type.
const LISTS_TYPES: &str = "|";
/// The one predeclared interface with a method. A type that embeds it has no row for that in `base`.
const ERROR: &str = "error";
/// Before the type that another name stands for (`type A = p.B[int]`).
const STANDS_FOR: &str = "=";

fn children(node: Node<'_>) -> impl Iterator<Item = Node<'_>> {
    (0..node.named_child_count()).filter_map(move |at| node.named_child(at as u32))
}

/// The signature of every method in the file, and what `base` cannot say of the types that hold others.
pub(crate) fn read(root: Node, source: &str, symbol_at: &HashMap<usize, usize>) -> Vec<(usize, String)> {
    let mut found = Vec::new();
    let symbol = |node: Node| node.child_by_field_name("name").and_then(|name| symbol_at.get(&name.start_byte()).copied());
    let text = |node: Node| &source[node.byte_range()];
    for top in children(root) {
        if top.kind() == "method_declaration" {
            let mut names = Vec::new();
            let mut inside = Vec::from_iter(top.child_by_field_name("receiver"));
            while let Some(node) = inside.pop() {
                match node.kind() {
                    "type_arguments" => names.extend(children(node).map(text)),
                    _ => inside.extend(children(node)),
                }
            }
            found.extend(symbol(top).map(|symbol| (symbol, signature(top, source, &names, 0))));
        }
        for spec in children(top).filter(|_| top.kind() == "type_declaration") {
            let names: Vec<&str> = spec.child_by_field_name("type_parameters").into_iter().flat_map(children).flat_map(|group| children(group).filter(|name| name.kind() == "identifier")).map(text).collect();
            let Some(of) = spec.child_by_field_name("type") else { continue };
            // An alias of a type written out in full is taken as a type of its own.
            if spec.kind() == "type_alias" && names.is_empty() && !matches!(of.kind(), "struct_type" | "interface_type") {
                let mut text = STANDS_FOR.to_string();
                write(of, source, &names, 0, &mut text);
                found.extend(symbol(spec).map(|symbol| (symbol, text)));
                continue;
            }
            let mut says = "";
            for part in children(of).flat_map(|part| if part.kind() == "field_declaration_list" { children(part).collect() } else { vec![part] }) {
                match part.kind() {
                    "method_elem" => found.extend(symbol(part).map(|symbol| (symbol, signature(part, source, &names, 0)))),
                    "type_elem" => match (part.named_child_count(), part.named_child(0)) {
                        (1, Some(one)) if one.kind() == "type_identifier" && text(one) == ERROR => says = ERROR,
                        (1, Some(one)) if matches!(one.kind(), "qualified_type" | "generic_type") || one.kind() == "type_identifier" && !PREDECLARED.contains(&text(one)) => {}
                        (1, Some(one)) if text(one) == "any" => {}
                        _ => says = LISTS_TYPES,
                    },
                    "field_declaration" if part.child_by_field_name("name").is_none() && part.child_by_field_name("type").is_some_and(|of| text(of) == ERROR) => says = ERROR,
                    _ => {}
                }
                if says == LISTS_TYPES {
                    break;
                }
            }
            found.extend(symbol(spec).filter(|_| !says.is_empty()).map(|symbol| (symbol, says.to_string())));
        }
    }
    found.sort();
    found.dedup_by_key(|(symbol, _)| *symbol);
    found
}

const PREDECLARED: &[&str] = &[
    "any", "bool", "byte", "comparable", "complex128", "complex64", "error", "float32", "float64", "int", "int16", "int32", "int64", "int8", "rune", "string", "uint", "uint16", "uint32", "uint64", "uint8", "uintptr",
];
const KEYWORDS: &[&str] = &["chan", "func", "interface", "map", "struct"];

/// What a method or a function type takes and gives. `names` are the type parameters around it.
fn signature(node: Node, source: &str, names: &[&str], depth: usize) -> String {
    let list = |list: Node| {
        let mut types = Vec::new();
        for one in children(list) {
            let Some(of) = one.child_by_field_name("type") else { continue };
            let mut text = if one.kind() == "variadic_parameter_declaration" { "...".to_string() } else { String::new() };
            write(of, source, names, depth + 1, &mut text);
            let count = one.children_by_field_name("name", &mut one.walk()).filter(|name| name.is_named()).count().max(1);
            types.extend(std::iter::repeat_n(text, count));
        }
        types
    };
    let takes = node.child_by_field_name("parameters").map(list).unwrap_or_default();
    let mut text = format!("({})", takes.join(","));
    match node.child_by_field_name("result") {
        Some(gives) if gives.kind() == "parameter_list" => match &list(gives)[..] {
            [] => {}
            [one] => text.push_str(one),
            several => write!(text, "({})", several.join(",")).expect("writing to a String does not fail"),
        },
        Some(gives) => write(gives, source, names, depth + 1, &mut text),
        None => {}
    }
    text
}

fn write(node: Node, source: &str, names: &[&str], depth: usize, out: &mut String) {
    let text = &source[node.byte_range()];
    let word = |letter: char| letter.is_alphanumeric() || letter == '_';
    match node.kind() {
        "comment" => {}
        // Equal to nothing.
        _ if depth > DEEPEST => out.push('?'),
        "function_type" => {
            out.push_str("func");
            out.push_str(&signature(node, source, names, depth + 1));
        }
        "interface_type" if node.named_child_count() == 0 => out.push_str("any"),
        "parenthesized_type" => {
            if let Some(of) = node.named_child(0) {
                write(of, source, names, depth + 1, out);
            }
        }
        "type_identifier" if names.contains(&text) => write!(out, "%{}", names.iter().position(|name| *name == text).unwrap_or_default()).expect("writing to a String does not fail"),
        _ if node.child_count() == 0 => {
            // Two words in a row (`chan T`, `a int`) stay apart.
            if out.ends_with(word) && text.starts_with(word) {
                out.push(' ');
            }
            out.push_str(match (node.kind(), text) {
                ("type_identifier", "uint8") => "byte",
                ("type_identifier", "int32") => "rune",
                _ => text.trim(),
            });
        }
        "qualified_type" => {
            if out.ends_with(word) {
                out.push(' ');
            }
            out.extend(text.split_whitespace());
        }
        _ => (0..node.child_count()).filter_map(|at| node.child(at as u32)).for_each(|part| write(part, source, names, depth + 1, out)),
    }
}

/// A method of a type.
#[derive(Debug, Clone)]
pub(crate) struct Method {
    /// Its definition. 0 for a method of an interface of the standard library.
    pub symbol: i64,
    /// The file whose names the signature is written in. 0 if they are written in full.
    file: i64,
    text: String,
}

/// The methods of a type, by name.
type Methods = BTreeMap<String, Method>;

/// Interfaces of the standard library by their names written in full, each with its methods, and other names given to such types (`rules/go-interfaces.txt`).
struct Library {
    interfaces: BTreeMap<&'static str, Methods>,
    renamed: HashMap<&'static str, &'static str>,
}

static LIBRARY: LazyLock<Library> = LazyLock::new(|| {
    let mut library = Library { interfaces: BTreeMap::new(), renamed: HashMap::new() };
    for line in include_str!("../rules/go-interfaces.txt").lines().filter(|line| !line.is_empty() && !line.starts_with('#')) {
        let (name, has) = line.split_once(' ').expect("a line is a name and what it has");
        let mut methods = Methods::new();
        for part in has.split("; ") {
            match (part.strip_prefix('='), part.find('(')) {
                (Some(of), _) => _ = library.renamed.insert(name, of),
                (None, Some(at)) => _ = methods.insert(part[..at].to_string(), Method { symbol: 0, file: 0, text: part[at..].to_string() }),
                (None, None) => methods.extend(library.interfaces.get(part).unwrap_or_else(|| panic!("rules/go-interfaces.txt: {part} is not listed before {name}")).clone()),
            }
        }
        if !methods.is_empty() {
            library.interfaces.insert(name, methods);
        }
    }
    library
});

/// The types one embeds.
#[derive(Default)]
struct Embedded {
    here: Vec<Def>,
    /// The names of those outside the index.
    outside: Vec<Rc<str>>,
    /// The fields they make.
    fields: HashSet<String>,
}

/// Answers about method sets, remembered for the length of one question.
pub(crate) struct Sets<'a> {
    db: &'a Connection,
    /// The files of the package a file belongs to, with their place in the order of paths.
    packages: HashMap<i64, Rc<HashMap<i64, usize>>>,
    /// What a file means by the name of a type.
    meanings: HashMap<(i64, String), Rc<str>>,
    embedded: HashMap<i64, Rc<Embedded>>,
    /// The methods written on a type.
    own: HashMap<i64, Rc<Methods>>,
    /// All methods of an interface. None if they are not all known, or it is an interface no value has as its type.
    wanted: HashMap<i64, Option<Rc<Methods>>>,
    held: HashMap<(i64, String), Option<Method>>,
    /// The interfaces that declare a method, by its name.
    declaring: HashMap<String, Rc<Vec<Def>>>,
}

impl<'a> Sets<'a> {
    pub fn new(db: &'a Connection) -> Self {
        Self { db, packages: HashMap::new(), meanings: HashMap::new(), embedded: HashMap::new(), own: HashMap::new(), wanted: HashMap::new(), held: HashMap::new(), declaring: HashMap::new() }
    }

    fn package(&mut self, file: i64) -> rusqlite::Result<Rc<HashMap<i64, usize>>> {
        if !self.packages.contains_key(&file) {
            let path: String = self.db.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([file], |row| row.get(0))?;
            let folder = path.rfind('/').map_or("", |at| &path[..=at]);
            // The paths from `folder/` up to those with the letter after `/`. A file the build leaves out exports nothing.
            let end = folder.strip_suffix('/').map_or("\u{10ffff}".to_string(), |folder| format!("{folder}0"));
            let mut beside = self.db.prepare_cached("SELECT f.id, e.local FROM file f CROSS JOIN export e ON e.file = f.id AND e.name = '' WHERE f.path >= ?1 AND f.path < ?2 AND instr(substr(f.path, ?3), '/') = 0 ORDER BY f.path")?;
            // A folder also holds the package of its outer tests.
            let mut named: HashMap<Option<String>, HashMap<i64, usize>> = HashMap::new();
            for row in beside.query_map(params![folder, end, folder.chars().count() + 1], |row| Ok((row.get(0)?, row.get(1)?)))? {
                let (id, name) = row?;
                let files = named.entry(name).or_default();
                files.insert(id, files.len());
            }
            for files in named.into_values().map(Rc::new) {
                self.packages.extend(files.keys().map(|id| (*id, files.clone())));
            }
        }
        Ok(self.packages.entry(file).or_default().clone())
    }

    /// The type a method is written on, which may stand in another file of the package.
    pub fn owner(&mut self, method: &Def) -> rusqlite::Result<Option<Def>> {
        method.container.as_ref().map_or(Ok(None), |holder| self.holder(method.file, holder))
    }

    fn holder(&mut self, file: i64, name: &str) -> rusqlite::Result<Option<Def>> {
        let package = self.package(file)?;
        Ok(defs(self.db, &format!("WHERE s.name = ?1 AND {TYPE} AND s.binding = 'module'"), [name])?.into_iter().find(|of| package.contains_key(&of.file)))
    }

    /// Every method called `name`, with the type it is written on.
    fn called(&mut self, name: &str) -> rusqlite::Result<Vec<(Def, Method)>> {
        let mut rows = self.db.prepare_cached("SELECT g.holder, g.symbol, g.file, g.text FROM symbol s CROSS JOIN signature g ON g.file = s.file AND g.holder = s.container AND g.name = s.name AND g.symbol = s.id WHERE s.name = ?1")?;
        let rows = rows.query_map([name], |row| Ok((row.get::<_, String>(0)?, Method { symbol: row.get(1)?, file: row.get(2)?, text: row.get(3)? })))?.collect::<Result<Vec<_>, _>>()?;
        let mut found = Vec::new();
        for (holder, method) in rows {
            found.extend(self.holder(method.file, &holder)?.map(|of| (of, method)));
        }
        Ok(found)
    }

    /// The files of the package `file` belongs to, by path.
    fn in_order(&mut self, file: i64) -> rusqlite::Result<Vec<i64>> {
        let package = self.package(file)?;
        let mut files: Vec<i64> = package.keys().copied().collect();
        files.sort_by_key(|file| package[file]);
        Ok(files)
    }

    /// The methods written on the type `of`, in any file of its package.
    fn own(&mut self, of: &Def) -> rusqlite::Result<Rc<Methods>> {
        if let Some(known) = self.own.get(&of.id) {
            return Ok(known.clone());
        }
        // An interface has them inside it.
        let files = if of.kind == "interface" { vec![of.file] } else { self.in_order(of.file)? };
        let mut held = self.db.prepare_cached("SELECT name, symbol, file, text FROM signature WHERE file = ?1 AND holder = ?2 AND name <> ''")?;
        let mut own = Methods::new();
        for file in files {
            for row in held.query_map(params![file, of.name], |row| Ok((row.get(0)?, Method { symbol: row.get(1)?, file: row.get(2)?, text: row.get(3)? })))? {
                // Two of one name do not compile. The first counts.
                let (name, method) = row?;
                own.entry(name).or_insert(method);
            }
        }
        Ok(self.own.entry(of.id).or_insert(Rc::new(own)).clone())
    }

    fn says(&self, of: &Def) -> rusqlite::Result<Option<String>> {
        self.db.prepare_cached("SELECT text FROM signature WHERE file = ?1 AND holder = ?2 AND name = '' AND symbol = ?3")?.query_row(params![of.file, of.name, of.id], |row| row.get(0)).optional()
    }

    /// What file `file` means by the name of a type: a definition (`file:name`), a name of a library written in full, or what another name for a type stands for.
    // shortcut: a package that declares a type with a predeclared name (`type error ...`) is misread; look them up too if one turns up.
    fn meaning(&mut self, file: i64, name: &str) -> rusqlite::Result<Rc<str>> {
        if file == 0 || PREDECLARED.contains(&name) {
            return Ok(name.into());
        }
        let key = (file, name.to_string());
        if let Some(known) = self.meanings.get(&key) {
            return Ok(known.clone());
        }
        // A name that stands for itself does not compile.
        self.meanings.insert(key.clone(), name.into());
        let mut imported = self.db.prepare_cached(
            "SELECT i.def_file, i.def_name FROM import i WHERE i.file = ?1 AND i.local = ?2 AND i.def_file IS NOT NULL
             UNION ALL SELECT s.file, s.name FROM symbol s WHERE s.file = ?1 AND +s.name = ?2 AND s.binding = 'module' AND s.kind NOT IN ('function', 'variable') LIMIT 1",
        )?;
        let there: Option<(i64, String)> = imported.query_row(params![file, name], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        let meaning = match (there, name.split_once('.')) {
            (Some((to, of)), _) => {
                let mut says = self.db.prepare_cached("SELECT text FROM signature WHERE file = ?1 AND holder = ?2 AND name = ''")?;
                let text: Option<String> = says.query_row(params![to, of], |row| row.get(0)).optional()?;
                match text.as_deref().and_then(|text| text.strip_prefix(STANDS_FOR)) {
                    Some(text) => self.whole(to, text)?,
                    None => format!("{to}:{of}").into(),
                }
            }
            (None, Some((package, of))) => {
                let mut whole = self.db.prepare_cached("SELECT spec, local FROM import WHERE file = ?1 AND name = '*' AND spec <> ''")?;
                let mut specs = whole.query_map([file], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?.into_iter();
                let version = |part: &str| part.len() > 1 && part.starts_with('v') && part[1..].bytes().all(|digit| digit.is_ascii_digit());
                let spec = specs.find(|(spec, local)| if local.is_empty() { spec.rsplit('/').find(|part| !version(part)) == Some(package) } else { local == package });
                let full = spec.map_or_else(|| name.to_string(), |(spec, _)| format!("{spec}.{of}"));
                LIBRARY.renamed.get(full.as_str()).map_or(full.as_str(), |of| of).into()
            }
            (None, None) => name.into(),
        };
        self.meanings.insert(key, meaning.clone());
        Ok(meaning)
    }

    /// `text`, written in file `file`, with what every name in it means.
    fn whole(&mut self, file: i64, text: &str) -> rusqlite::Result<Rc<str>> {
        let mut whole = String::new();
        for token in tokens(text) {
            if token.starts_with(|letter: char| letter.is_alphabetic() || letter == '_') && !KEYWORDS.contains(&token) {
                whole.push_str(&self.meaning(file, token)?);
            } else {
                whole.push_str(token);
            }
        }
        Ok(whole.into())
    }

    /// The types `of` embeds, with other names for them followed.
    fn embeds(&mut self, of: &Def) -> rusqlite::Result<Rc<Embedded>> {
        if let Some(known) = self.embedded.get(&of.id) {
            return Ok(known.clone());
        }
        let mut found = Embedded::default();
        if self.says(of)?.as_deref() == Some(ERROR) {
            found.outside.push(ERROR.into());
        }
        for step in above(self.db, of)? {
            if of.kind != "interface" {
                found.fields.extend(step.name.rsplit('.').next().map(str::to_string));
            }
            let meaning = self.meaning(of.file, &step.name)?;
            match meaning.split_once(':').and_then(|(file, name)| Some((file.parse::<i64>().ok()?, name))) {
                Some((file, name)) => found.here.extend(defs(self.db, &format!("WHERE s.file = ?1 AND +s.name = ?2 AND {TYPE} AND s.binding = 'module'"), params![file, name])?),
                None => found.outside.push(meaning),
            }
        }
        Ok(self.embedded.entry(of.id).or_insert(Rc::new(found)).clone())
    }

    /// An interface outside the index that `of` embeds, itself or through others: without it not all of its methods are known.
    pub fn missing(&mut self, of: &Def) -> rusqlite::Result<Option<String>> {
        let (mut left, mut seen) = (vec![of.clone()], HashSet::from([of.id]));
        while let Some(of) = left.pop() {
            let embedded = self.embeds(&of)?;
            if let Some(name) = embedded.outside.iter().find(|name| !LIBRARY.interfaces.contains_key(&***name)) {
                return Ok(Some(name.to_string()));
            }
            left.extend(embedded.here.iter().filter(|def| seen.insert(def.id)).cloned());
        }
        Ok(None)
    }

    /// All methods of the interface `of`.
    fn wanted(&mut self, of: &Def) -> rusqlite::Result<Option<Rc<Methods>>> {
        if let Some(known) = self.wanted.get(&of.id) {
            return Ok(known.clone());
        }
        // An interface that embeds itself does not compile.
        self.wanted.insert(of.id, None);
        if self.says(of)?.as_deref() == Some(LISTS_TYPES) {
            return Ok(None);
        }
        let mut methods = Methods::new();
        let embedded = self.embeds(of)?;
        for name in &embedded.outside {
            let Some(inherited) = LIBRARY.interfaces.get(&**name) else { return Ok(None) };
            methods.extend(inherited.clone());
        }
        for def in &embedded.here {
            let Some(inherited) = self.wanted(def)? else { return Ok(None) };
            methods.extend(inherited.iter().map(|(name, method)| (name.clone(), method.clone())));
        }
        methods.extend(self.own(of)?.iter().map(|(name, method)| (name.clone(), method.clone())));
        let known = (!methods.is_empty()).then(|| Rc::new(methods));
        self.wanted.insert(of.id, known.clone());
        Ok(known)
    }

    /// The method `name` a value of type `of` has: the only one at the shallowest depth, its own first, then those of the types it embeds.
    // shortcut: fields hide methods that lie deeper too, but only those that embed a type are known here; look the others up when fields are definitions.
    pub fn method(&mut self, of: &Def, name: &str) -> rusqlite::Result<Option<Method>> {
        let key = (of.id, name.to_string());
        if let Some(known) = self.held.get(&key) {
            return Ok(known.clone());
        }
        let (mut level, mut seen) = (vec![of.clone()], HashSet::from([of.id]));
        let (mut given, mut found) = (Vec::new(), None);
        while !level.is_empty() || !given.is_empty() {
            let (mut here, mut next, mut hidden) = (std::mem::take(&mut given), Vec::new(), false);
            for of in &level {
                if of.kind == "interface" && let Some(all) = self.wanted(of)? {
                    here.extend(all.get(name).cloned());
                    continue;
                }
                here.extend(self.own(of)?.get(name).cloned());
                let embedded = self.embeds(of)?;
                hidden |= embedded.fields.contains(name);
                given.extend(embedded.outside.iter().filter_map(|of| LIBRARY.interfaces.get(&**of)?.get(name)).cloned());
                next.extend(embedded.here.iter().filter(|def| seen.insert(def.id)).cloned());
            }
            if hidden || !here.is_empty() {
                found = here.pop().filter(|_| !hidden && here.is_empty());
                break;
            }
            level = next;
        }
        self.held.insert(key, found.clone());
        Ok(found)
    }

    fn has_all(&mut self, of: &Def, wanted: &Methods) -> rusqlite::Result<bool> {
        let mut stands = HashMap::new();
        for (name, theirs) in wanted {
            let Some(ours) = self.method(of, name)? else { return Ok(false) };
            // A name that is not exported is another name in another package.
            if !name.starts_with(char::is_uppercase) && theirs.file != 0 && !self.package(theirs.file)?.contains_key(&ours.file) {
                return Ok(false);
            }
            if !same(&self.whole(ours.file, &ours.text)?, &self.whole(theirs.file, &theirs.text)?, &mut stands) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub fn implements(&mut self, of: &Def, interface: &Def) -> rusqlite::Result<bool> {
        match self.wanted(interface)? {
            Some(wanted) => self.has_all(of, &wanted),
            None => Ok(false),
        }
    }

    /// The types that embed an interface of the library that `fits`, so they may have methods no file of the index declares.
    fn leaning(&self, fits: impl Fn(&Methods) -> bool) -> rusqlite::Result<Vec<Def>> {
        let last = |name: &str| name.rsplit('.').next().unwrap_or(name).to_string();
        let given: HashSet<String> = LIBRARY.interfaces.iter().filter(|(_, methods)| fits(methods)).map(|(name, _)| last(name)).collect();
        if given.is_empty() {
            return Ok(Vec::new());
        }
        let mut outside = self.db.prepare_cached("SELECT sub, name FROM base WHERE def = 0")?;
        let rows = outside.query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>()?;
        let ids: Vec<i64> = rows.into_iter().filter(|(_, name)| given.contains(&last(name))).map(|(id, _)| id).collect();
        defs(self.db, "WHERE s.id IN (SELECT value FROM json_each(?1)) AND EXISTS (SELECT 1 FROM export e WHERE e.file = s.file AND e.name = '')", [json!(ids).to_string()])
    }

    /// The types that have every method of the interface `of`. None if its methods are not all known.
    pub fn implementing(&mut self, of: &Def) -> rusqlite::Result<Option<Vec<Def>>> {
        let Some(wanted) = self.wanted(of)? else { return Ok(None) };
        let mut rarest = (i64::MAX, "");
        let mut count = self.db.prepare_cached("SELECT COUNT(*) FROM symbol WHERE name = ?1")?;
        for name in wanted.keys() {
            rarest = rarest.min((count.query_row([name], |row| row.get(0))?, name));
        }
        let mut left = self.leaning(|methods| methods.contains_key(rarest.1))?;
        let mut called = Vec::new();
        for (owner, method) in self.called(rarest.1)? {
            called.push((self.package(method.file)?.get(&method.file).copied(), method.symbol, owner, method));
        }
        // The first of two in one package counts, as in `own`.
        called.sort_by_key(|(place, symbol, ..)| (*place, *symbol));
        for (.., owner, method) in called {
            self.held.entry((owner.id, rarest.1.to_string())).or_insert(Some(method));
            left.push(owner);
        }
        let (mut seen, mut found) = (HashSet::new(), Vec::new());
        while let Some(def) = left.pop() {
            if !seen.insert(def.id) {
                continue;
            }
            // What embeds a type or an interface has its methods.
            left.extend(below(self.db, &def, usize::MAX)?.into_iter().flat_map(|step| step.defs));
            if def.kind != "interface" && self.has_all(&def, &wanted)? {
                found.push(def);
            }
        }
        found.sort_by(|a, b| (&a.path, a.line).cmp(&(&b.path, b.line)));
        Ok(Some(found))
    }

    /// The interfaces whose every method the type `of` has: those of the repository, the ones with most methods first, and the names of those of the standard library.
    /// With `name`, only those that declare a method of that name themselves.
    pub fn implemented(&mut self, of: &Def, name: Option<&str>) -> rusqlite::Result<(Vec<Def>, Vec<&'static str>)> {
        let names: Vec<String> = match name {
            Some(name) => vec![name.to_string()],
            None => self.names(of)?,
        };
        let mut left = Vec::new();
        for name in &names {
            left.extend(self.declaring(name)?.iter().cloned());
        }
        if name.is_none() {
            left.extend(self.leaning(|methods| methods.keys().all(|name| names.contains(name)))?);
        }
        let (mut seen, mut found) = (HashSet::new(), Vec::new());
        while let Some(def) = left.pop() {
            if def.kind != "interface" || !seen.insert(def.id) {
                continue;
            }
            // An interface that only embeds others declares no method.
            if name.is_none() {
                left.extend(below(self.db, &def, usize::MAX)?.into_iter().flat_map(|step| step.defs));
            }
            if let Some(wanted) = self.wanted(&def)? && self.has_all(of, &wanted)? {
                found.push((wanted.len(), def));
            }
        }
        found.sort_by(|(many, a), (few, b)| (few, &a.path, a.line).cmp(&(many, &b.path, b.line)));
        let mut outside = Vec::new();
        for (interface, methods) in &LIBRARY.interfaces {
            let asked = match name {
                Some(name) => methods.contains_key(name),
                None => methods.keys().all(|name| names.contains(name)),
            };
            if asked && self.has_all(of, methods)? {
                outside.push(*interface);
            }
        }
        Ok((found.into_iter().map(|(_, def)| def).collect(), outside))
    }

    fn declaring(&mut self, name: &str) -> rusqlite::Result<Rc<Vec<Def>>> {
        if !self.declaring.contains_key(name) {
            let which = "WHERE s.id IN (SELECT i.id FROM symbol m CROSS JOIN symbol i ON i.file = m.file AND i.name = m.container WHERE m.name = ?1 AND m.kind = 'method' AND i.kind = 'interface')
                 AND EXISTS (SELECT 1 FROM export e WHERE e.file = s.file AND e.name = '')";
            self.declaring.insert(name.to_string(), Rc::new(defs(self.db, which, [name])?));
        }
        Ok(self.declaring[name].clone())
    }

    /// The names of all methods a value of type `of` may have.
    fn names(&mut self, of: &Def) -> rusqlite::Result<Vec<String>> {
        let (mut names, mut level, mut seen) = (HashSet::new(), vec![of.clone()], HashSet::from([of.id]));
        while let Some(of) = level.pop() {
            names.extend(self.own(&of)?.keys().cloned());
            let embedded = self.embeds(&of)?;
            names.extend(embedded.outside.iter().filter_map(|name| LIBRARY.interfaces.get(&**name)).flat_map(BTreeMap::keys).cloned());
            level.extend(embedded.here.iter().filter(|def| seen.insert(def.id)).cloned());
        }
        let mut names: Vec<String> = names.into_iter().collect();
        names.sort();
        Ok(names)
    }

    /// `of` and the types that have the method `method` through it, because they embed it.
    pub fn having(&mut self, of: &Def, method: &Def) -> rusqlite::Result<Vec<Def>> {
        let (mut found, mut left, mut seen) = (Vec::new(), vec![of.clone()], HashSet::from([of.id]));
        while let Some(of) = left.pop() {
            if self.method(&of, &method.name)?.is_none_or(|found| found.symbol != method.id) {
                continue;
            }
            left.extend(below(self.db, &of, usize::MAX)?.into_iter().flat_map(|step| step.defs).filter(|def| def.kind != "interface" && seen.insert(def.id)));
            found.push(of);
        }
        Ok(found)
    }
}

/// Whether two signatures are the same. A type parameter of the interface stands for any type, the same one each time.
fn same(ours: &str, theirs: &str, stands: &mut HashMap<String, String>) -> bool {
    if !theirs.contains('%') {
        return ours == theirs && !ours.contains('?');
    }
    let (ours, mut at) = (tokens(ours), 0);
    for token in tokens(theirs) {
        let from = at;
        if !token.starts_with('%') {
            at += 1;
            if ours.get(from) != Some(&token) {
                return false;
            }
            continue;
        }
        let mut depth = 0;
        while let Some(own) = ours.get(at) {
            match *own {
                ")" | "]" | "}" | "," if depth == 0 => break,
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                _ => {}
            }
            at += 1;
        }
        let own = ours[from..at].concat();
        if own.is_empty() || *stands.entry(token.to_string()).or_insert_with(|| own.clone()) != own {
            return false;
        }
    }
    at == ours.len()
}

/// Names, with what qualifies them, and single signs.
fn tokens(text: &str) -> Vec<&str> {
    let part = |letter: char| letter.is_alphanumeric() || matches!(letter, '_' | '.' | '/' | '%' | ':');
    let (mut found, mut rest) = (Vec::new(), text);
    while let Some(first) = rest.chars().next() {
        // `...T` is a sign and a name.
        let end = if first == '.' || !part(first) { first.len_utf8() } else { rest.find(|letter| !part(letter)).unwrap_or(rest.len()) };
        found.push(&rest[..end]);
        rest = &rest[end..];
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_is_the_same_however_it_is_written() {
        let read = |source: &str| {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&tree_sitter_go::LANGUAGE.into()).unwrap();
            let tree = parser.parse(source, None).unwrap();
            // Every name is a symbol of its own here.
            let at: HashMap<usize, usize> = source.char_indices().map(|(at, _)| (at, at)).collect();
            super::read(tree.root_node(), source, &at).into_iter().map(|(_, text)| text).collect::<Vec<_>>()
        };
        for (written, expected) in [
            ("func (s *S) M(a, b int, rest ...string) (n int, err error) {}", "(int,int,...string)(int,error)"),
            ("func (s S) M(\n\tctx context.Context, // why\n\tf func(x uint8, y map[string][]*p.T) (ok bool),\n) (err error) {}", "(context.Context,func(byte,map[string][]*p.T)bool)error"),
            ("func (s *Set[K, V]) M(k K, all chan<- V, done <-chan struct{}) (map[K]V, interface{}) {}", "(%0,chan<-%1,<-chan struct{})(map[%0]%1,any)"),
            ("func (S) M() {}", "()"),
        ] {
            assert_eq!(read(&format!("package a\n\n{written}\n")), [expected]);
        }
        assert_eq!(read("package a\n\ntype I[T any] interface {\n\terror\n\tJ\n\tGet(key string) T\n}\n"), ["error", "(string)%0"]);
        assert_eq!(read("package a\n\ntype N interface {\n\t~int | ~string\n}\n\ntype E struct {\n\terror\n\tn int\n}\n"), ["|", "error"]);
        assert_eq!(tokens("(...string,map[%0]*p.T)io/fs.File"), ["(", ".", ".", ".", "string", ",", "map", "[", "%0", "]", "*", "p.T", ")", "io/fs.File"]);
    }
}
