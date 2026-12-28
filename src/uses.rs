//! Uses that are not calls: where a name stands for a definition without calling it (a type in a signature, a constant read, a function passed on, an import, an ancestor).
//!
//! Reading a file gives one row per name and definition, with the lines and kinds packed (`pack`). A name of the same file is settled there by the scopes bare calls use.
//! An imported name is kept under the name this file uses and linked at query time through the same `import` rows as a bare call.
//!
//! Which places are uses is written in `rules/uses/`, as tree-sitter patterns. They are not run as a query, which tries every pattern at every node (+7.8% on the first index of py-django):
//! the tree is walked once and each name's surroundings are compared with the rules for its kind of node (+4.5%). So the files use only what describes one name's place:
//! a node inside a node, `field:`, `!field`, `[a b]`, `_`, a word of the language (`"static"`), a leading `.` and `#any-of?`.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU16,
    ops::Range,
    path::Path,
    sync::Arc,
};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};
use tree_sitter::{Language, Node, TreeCursor};

use crate::{
    diff::{count, some},
    lang::{self, Grammar, Resolver},
    links::full,
    list::{Item, List},
    properties::{self, How},
    query::{Found, Window, exported_as},
};

/// What the place of a name says of the use. The number is what the index stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Import = 0,
    Export = 1,
    Extends = 2,
    Implements = 3,
    Type = 4,
    Write = 5,
    /// Read or passed on.
    Value = 6,
    /// An instance made without a call (`T{}` in Go).
    New = 7,
}

/// The uses of one name in one file.
#[derive(Debug, PartialEq)]
pub struct Use {
    /// The name as this file writes it (`X`, or `ns.X` for a name of a module imported whole). `>X` is the name a re-export statement (`export { X } from './y'`) gives other files.
    pub name: String,
    /// The definition of the same file it means. None for an imported name.
    pub target: Option<usize>,
    /// Lines and kinds, sorted, each pair once.
    pub at: Vec<(usize, Kind)>,
}

/// An ancestor a type names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Ancestor {
    /// The ancestor, named and settled as in `Use`.
    pub name: String,
    pub target: Option<usize>,
    /// `Extends` or `Implements`.
    pub kind: Kind,
    /// The type that has it: a definition of the same file, or else the name this file gives a type of another file (`impl Shape for Circle` in Rust), or `for &T` as written when that is no name of a type.
    /// Neither for a class without a name (`new Shape() { ... }` in Java, `class extends Shape { ... }` in JavaScript).
    pub sub: Option<usize>,
    pub by: String,
    /// First and last line of the declaration that says so. In Rust it is the `impl`, whose methods are those of the ancestor, and of a class without a name it is all there is.
    pub lines: (usize, usize),
}

/// What a rule says of the name it captures (`@use.<...>`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum What {
    Use(Kind),
    Not,
    /// The name a re-export statement gives other files.
    Again,
    /// A module imported whole. Only names after its dot are uses.
    Module,
    /// The text of a quoted type.
    Quoted,
    /// The type `Self` stands for in the node the rule describes. The name is a use of the type too.
    Itself,
}

/// Where a name is looked up.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Among {
    Values,
    Types,
    /// A value, or else a type (`export { X }`).
    Both,
    /// A name before a dot: a type unless a variable has that name.
    Bases,
}

/// One name read from a file, before it is known what it stands for.
pub(crate) struct Name<'a> {
    pub name: &'a str,
    /// The name with what is written before it (`ns.X`). `Self` is written out.
    pub path: Option<Cow<'a, str>>,
    pub at: usize,
    pub line: usize,
    pub what: What,
    pub among: Among,
    /// Where the type is named that has this name as an ancestor (`@use.by`), and the lines of the declaration the rule describes.
    pub by: Option<((usize, usize), (usize, usize))>,
}

/// The rules of one grammar.
pub(crate) struct Rules {
    /// By the kind of the name's node and the kind of the node around it: the rules that may fit, the last written first, as the last one that fits decides. Empty for a kind that is no name.
    names: Vec<Vec<Vec<Arc<Rule>>>>,
    /// Kinds of nodes that are always names of types (a rule for the kind alone says `@use.type`), and kinds of nodes whose names are all uses as types (`@use.types`).
    typed: Vec<bool>,
    types: Vec<bool>,
    /// Kinds of nodes that say names may come from other files without being imported by name (`@use.open`).
    open: Vec<bool>,
}

struct Rule {
    what: What,
    among: Among,
    texts: Vec<String>,
    /// The nodes around the name, from the inside out.
    steps: Vec<Step>,
}

/// A node around the name.
#[derive(Clone)]
struct Step {
    kind: Option<u16>,
    /// The field the inner node fills in this one, and whether it must be the first child.
    field: Option<NonZeroU16>,
    first: bool,
    /// Other children that must be there, and fields that must not.
    with: Vec<Other>,
    without: Vec<NonZeroU16>,
}

/// A child a rule asks for besides the one the name is in.
#[derive(Clone)]
struct Other {
    kind: Option<u16>,
    field: Option<NonZeroU16>,
    first: bool,
    texts: Vec<String>,
    /// It is what is written before the name (`@use.of`).
    of: bool,
    /// It names the type that has the name as an ancestor (`@use.by`).
    by: bool,
    with: Vec<Other>,
}

impl Other {
    /// The child of `node`, other than `inner`, that is meant.
    fn find<'t>(&self, node: Node<'t>, inner: Option<Node>, source: &str) -> Option<Node<'t>> {
        let fits = |child: &Node| {
            inner != Some(*child)
                && self.kind.map_or(child.is_named(), |kind| child.kind_id() == kind)
                && (self.texts.is_empty() || self.texts.iter().any(|text| *text == source[child.byte_range()]))
                && self.with.iter().all(|other| other.find(*child, None, source).is_some())
        };
        match self.field {
            Some(field) => node.child_by_field_id(field.get()).filter(fits),
            None if self.first => node.named_child(0).filter(fits),
            None => node.children(&mut node.walk()).find(fits),
        }
    }

    /// Where the type is named that has the name as an ancestor: `found`, which `find` gave, or a node in it.
    fn named_by<'t>(&self, found: Node<'t>, source: &str) -> Option<Node<'t>> {
        if self.by { Some(found) } else { self.with.iter().find_map(|other| other.named_by(other.find(found, None, source)?, source)) }
    }
}

/// One node of a pattern.
#[derive(Clone, Default)]
struct Pattern {
    kind: String,
    field: Option<String>,
    first: bool,
    inside: Vec<Pattern>,
    without: Vec<String>,
    captures: Vec<String>,
    /// Texts allowed by `#any-of?`. Empty if any is.
    texts: Vec<String>,
}

fn tokens(source: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for line in source.lines() {
        let mut rest = line.trim_start();
        while !rest.is_empty() && !rest.starts_with(';') {
            let end = match rest.as_bytes()[0] {
                b'(' | b')' | b'[' | b']' => 1,
                b'"' => rest[1..].find('"').map_or(rest.len(), |at| at + 2),
                _ => rest.find(|letter: char| letter.is_whitespace() || "()[]".contains(letter)).unwrap_or(rest.len()),
            };
            found.push(&rest[..end]);
            rest = rest[end..].trim_start();
        }
    }
    found
}

/// Reads one pattern. An alternation gives one pattern per choice.
fn pattern<'a>(tokens: &mut std::iter::Peekable<impl Iterator<Item = &'a str>>) -> Vec<Pattern> {
    let mut found: Vec<Pattern> = Vec::new();
    match tokens.next() {
        Some("[") => {
            while tokens.next_if_eq(&"]").is_none() {
                found.extend(pattern(tokens));
            }
        }
        Some("(") if tokens.peek().is_some_and(|next| matches!(*next, "(" | "[")) => {
            found = pattern(tokens);
            while tokens.next_if_eq(&")").is_none() {
                assert_eq!((tokens.next(), tokens.next()), (Some("("), Some("#any-of?")), "only #any-of? is read");
                let of = tokens.next().unwrap_or_default().to_string();
                let texts: Vec<String> = std::iter::from_fn(|| tokens.next_if(|next| *next != ")")).map(|text| text.trim_matches('"').to_string()).collect();
                tokens.next();
                found.iter_mut().for_each(|found| found.limit(&of, &texts));
            }
        }
        Some("(") => {
            found.push(Pattern { kind: tokens.next().unwrap_or_default().to_string(), ..Pattern::default() });
            let mut first = false;
            loop {
                let mut field = None;
                match tokens.peek().copied() {
                    Some(")") => {
                        tokens.next();
                        break;
                    }
                    Some(".") => {
                        (first, _) = (true, tokens.next());
                        continue;
                    }
                    Some(word) if word.starts_with('!') => {
                        found.iter_mut().for_each(|found| found.without.push(word[1..].to_string()));
                        tokens.next();
                        continue;
                    }
                    Some(word) if word.ends_with(':') => (field, _) = (Some(word.trim_end_matches(':').to_string()), tokens.next()),
                    Some("(" | "[") => {}
                    Some(word) if word.starts_with('"') => {}
                    other => panic!("a pattern of rules/uses does not end: {other:?}"),
                }
                let choices = pattern(tokens);
                let with = |around: &Pattern, choice: &Pattern| {
                    let mut around = around.clone();
                    around.inside.push(Pattern { field: field.clone(), first, ..choice.clone() });
                    around
                };
                found = found.iter().flat_map(|around| choices.iter().map(move |choice| with(around, choice))).collect();
                first = false;
            }
        }
        // A word of the language (`"static"`).
        Some(word) if word.starts_with('"') => found.push(Pattern { kind: word.to_string(), ..Pattern::default() }),
        other => panic!("a pattern of rules/uses starts with {other:?}"),
    }
    while let Some(capture) = tokens.next_if(|next| next.starts_with('@')) {
        found.iter_mut().for_each(|found| found.captures.push(capture.to_string()));
    }
    found
}

fn kind_of(language: &Language, name: &str) -> Option<u16> {
    match language.id_for_node_kind(name.trim_matches('"'), !name.starts_with('"')) {
        _ if name == "_" => None,
        0 => panic!("rules/uses: the grammar has no node {name}"),
        id => Some(id),
    }
}

fn field_of(language: &Language, name: &str) -> NonZeroU16 {
    language.field_id_for_name(name).unwrap_or_else(|| panic!("rules/uses: the grammar has no field {name}"))
}

impl Pattern {
    fn beside(&self, language: &Language) -> Other {
        Other {
            kind: kind_of(language, &self.kind),
            field: self.field.as_ref().map(|field| field_of(language, field)),
            first: self.first,
            texts: self.texts.clone(),
            of: self.captures.iter().any(|name| name == "@use.of"),
            by: self.captures.iter().any(|name| name == "@use.by"),
            with: self.inside.iter().map(|inside| inside.beside(language)).collect(),
        }
    }

    fn limit(&mut self, capture: &str, texts: &[String]) {
        if self.captures.iter().any(|name| name == capture) {
            self.texts = texts.to_vec();
        }
        self.inside.iter_mut().for_each(|inside| inside.limit(capture, texts));
    }
}

impl Rules {
    pub(crate) fn new(grammar: &Grammar) -> Rules {
        let language = (grammar.language)();
        let kinds = language.node_kind_count();
        let mut rules = Rules { names: vec![Vec::new(); kinds], typed: vec![false; kinds], types: vec![false; kinds], open: vec![false; kinds] };
        for (_, source) in grammar.uses {
            let mut tokens = tokens(source).into_iter().peekable();
            while tokens.peek().is_some() {
                pattern(&mut tokens).iter().for_each(|pattern| rules.add(&language, pattern, &mut Vec::new()));
            }
        }
        rules.names.iter_mut().flatten().for_each(|rules| rules.reverse());
        rules
    }

    /// Writes a rule for each name captured in `pattern`. `around` holds the nodes around it, from the outside in.
    fn add(&mut self, language: &Language, pattern: &Pattern, around: &mut Vec<Step>) {
        let (kind, field) = (|name: &str| kind_of(language, name), |name: &String| field_of(language, name));
        // What is written before a name (`@use.of`), the type it is an ancestor of (`@use.by`) and names of predicates (`@_x`) belong to the step around them.
        for capture in pattern.captures.iter().filter(|name| *name != "@use.of" && *name != "@use.by" && !name.starts_with("@_")) {
            let id = usize::from(kind(&pattern.kind).expect("rules/uses: only a node with a kind is captured"));
            let what = match &capture[1..] {
                "use.import" => What::Use(Kind::Import),
                "use.export" => What::Use(Kind::Export),
                "use.extends" => What::Use(Kind::Extends),
                "use.implements" => What::Use(Kind::Implements),
                "use.type" | "use.typeof" => What::Use(Kind::Type),
                "use.write" => What::Use(Kind::Write),
                "use.value" | "use.base" => What::Use(Kind::Value),
                "use.new" => What::Use(Kind::New),
                "use.not" => What::Not,
                "use.again" => What::Again,
                "use.module" => What::Module,
                "use.quoted" => What::Quoted,
                "use.itself" => What::Itself,
                "use.types" => {
                    self.types[id] = true;
                    continue;
                }
                "use.open" => {
                    self.open[id] = true;
                    continue;
                }
                other => panic!("rules/uses: capture name the engine does not read: @{other}"),
            };
            self.typed[id] |= capture == "@use.type" && around.is_empty();
            let among = match capture.as_str() {
                "@use.base" => Among::Bases,
                "@use.export" => Among::Both,
                "@use.typeof" => Among::Values,
                _ if matches!(capture.as_str(), "@use.type" | "@use.itself") || self.typed[id] => Among::Types,
                _ => Among::Values,
            };
            let rule = Arc::new(Rule { what, among, texts: pattern.texts.clone(), steps: around.iter().rev().cloned().collect() });
            let parents = &mut self.names[id];
            parents.resize(self.typed.len(), Vec::new());
            match rule.steps.first().and_then(|step| step.kind) {
                Some(parent) => parents[parent as usize].push(rule),
                None => parents.iter_mut().for_each(|rules| rules.push(rule.clone())),
            }
        }
        for (at, inner) in pattern.inside.iter().enumerate() {
            let others = pattern.inside.iter().enumerate().filter(|(other, _)| *other != at);
            around.push(Step {
                kind: kind(&pattern.kind),
                field: inner.field.as_ref().map(field),
                first: inner.first,
                with: others.map(|(_, other)| other.beside(language)).collect(),
                without: pattern.without.iter().map(field).collect(),
            });
            self.add(language, inner, around);
            around.pop();
        }
    }

    /// Every name of the file that may be a use, in the order written, and whether a node that opens the file to unnamed imports is there.
    /// Declared names and names of calls are among them.
    pub(crate) fn names<'a>(&self, root: Node, source: &'a str) -> (Vec<Name<'a>>, bool) {
        let mut names = Vec::new();
        // The nodes around the cursor and their kinds, from the outside in.
        let mut around: Vec<(Node, u16)> = Vec::new();
        let (mut types, mut open) = (0, false);
        // The types `Self` stands for, and where each stops doing so.
        let mut selves: Vec<(&str, usize)> = Vec::new();
        let mut cursor = root.walk();
        loop {
            let node = cursor.node();
            let kind = node.kind_id();
            // A node of a syntax error has a kind past the grammar's own.
            let rules = around.last().and_then(|(_, parent)| self.names.get(kind as usize)?.get(*parent as usize)).map_or(&[][..], Vec::as_slice);
            if let Some((rule, (of, by))) = rules.iter().find_map(|rule| Some((rule, rule.fits(&cursor, node, &around, source)?))) {
                let (name, at, line) = (&source[node.byte_range()], node.start_byte(), node.start_position().row + 1);
                let by = by.map(|by| (by, around[around.len() - rule.steps.len()].0)).map(|(by, whole)| (by, (whole.start_position().row + 1, whole.end_position().row + 1)));
                let what = if types > 0 && rule.what == What::Use(Kind::Value) { What::Use(Kind::Type) } else { rule.what };
                selves.retain(|(_, end)| at < *end);
                let itself = selves.last().map(|(of, _)| *of);
                let path = of.map(|start| Cow::Borrowed(&source[start..node.end_byte()])).map(|path| match (path.strip_prefix("Self::"), itself) {
                    (Some(rest), Some(of)) if rule.among != Among::Types => format!("{of}::{rest}").into(),
                    _ => path,
                });
                match what {
                    What::Not => {}
                    What::Quoted => names.extend(quoted(name, at, line)),
                    What::Itself => {
                        selves.push((name, around[around.len() - rule.steps.len()].0.end_byte()));
                        names.push(Name { name, path, at, line, what: What::Use(Kind::Type), among: rule.among, by });
                    }
                    _ => names.push(Name { name: itself.filter(|_| name == "Self").unwrap_or(name), path, at, line, what, among: rule.among, by }),
                }
            }
            open |= self.open.get(kind as usize) == Some(&true);
            if cursor.goto_first_child() {
                around.push((node, kind));
                types += usize::from(self.types.get(kind as usize) == Some(&true));
                continue;
            }
            while !cursor.goto_next_sibling() {
                let Some((_, kind)) = around.pop().filter(|_| cursor.goto_parent()) else { return (names, open) };
                types -= usize::from(self.types.get(kind as usize) == Some(&true));
            }
        }
    }
}

/// Where what is written before a name starts, and where the type it is an ancestor of is named, if the rule captures them.
type Beside = (Option<usize>, Option<(usize, usize)>);

impl Rule {
    /// Some if the rule fits the name at the cursor.
    fn fits(&self, cursor: &TreeCursor, node: Node, around: &[(Node, u16)], source: &str) -> Option<Beside> {
        // Kinds are compared first: they are at hand, and few rules get past them.
        if around.len() < self.steps.len() || !self.steps.iter().zip(around.iter().rev()).all(|(step, (_, kind))| step.kind.is_none_or(|wanted| wanted == *kind)) {
            return None;
        }
        if !self.texts.is_empty() && !self.texts.iter().any(|allowed| *allowed == source[node.byte_range()]) {
            return None;
        }
        let (mut inner, mut of, mut by, mut up) = (node, None, None, None);
        for (at, (step, &(node, _))) in self.steps.iter().zip(around.iter().rev()).enumerate() {
            if let Some(wanted) = step.field {
                let field = match at {
                    0 => cursor.field_id(),
                    // The field of a node further out is read by a copy of the cursor climbing to it.
                    _ => {
                        let (up, climbed) = up.get_or_insert_with(|| (cursor.clone(), 0));
                        while *climbed < at {
                            up.goto_parent();
                            *climbed += 1;
                        }
                        up.field_id()
                    }
                };
                if field != Some(wanted) {
                    return None;
                }
            }
            if step.first && node.named_child(0) != Some(inner) || step.without.iter().any(|field| node.child_by_field_id(field.get()).is_some()) {
                return None;
            }
            for other in &step.with {
                let found = other.find(node, Some(inner), source)?;
                of = of.or(other.of.then_some(found.start_byte()));
                by = by.or_else(|| other.named_by(found, source).map(|by| (by.start_byte(), by.end_byte())));
            }
            inner = node;
        }
        Some((of, by))
    }
}

/// The names a quoted type holds (`"m.T | None"`).
fn quoted(text: &str, start: usize, line: usize) -> impl Iterator<Item = Name<'_>> {
    text.split(|letter: char| !(letter.is_alphanumeric() || letter == '_' || letter == '.')).filter(|word| word.starts_with(|letter: char| letter.is_alphabetic() || letter == '_')).map(move |word| {
        let (path, name) = word.rsplit_once('.').map_or((None, word), |(_, name)| (Some(word.into()), name));
        Name { name, path, at: start + (name.as_ptr() as usize - text.as_ptr() as usize), line, what: What::Use(Kind::Type), among: Among::Values, by: None }
    })
}

/// Groups uses by name and definition, sorted, so the rows do not depend on the order of reading.
pub(crate) fn grouped(uses: impl IntoIterator<Item = (String, Option<usize>, (usize, usize), Kind)>) -> Vec<Use> {
    let mut rows: BTreeMap<(String, Option<usize>), Vec<(usize, Kind)>> = BTreeMap::new();
    for (name, target, (line, _), kind) in uses {
        rows.entry((name, target)).or_default().push((line, kind));
    }
    rows.into_iter()
        .map(|((name, target), mut at)| {
            at.sort_unstable();
            at.dedup();
            Use { name, target, at }
        })
        .collect()
}

/// Lines and kinds as bytes: for each use the lines passed since the one before it and the kind (the lowest three bits), in groups of seven bits, the high bit set on all but the last.
pub(crate) fn pack(at: &[(usize, Kind)]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(at.len() * 2);
    let mut before = 0;
    for &(line, kind) in at {
        let mut value = (line - before) << 3 | kind as usize;
        before = line;
        while value > 0x7f {
            bytes.push(value as u8 | 0x80);
            value >>= 7;
        }
        bytes.push(value as u8);
    }
    bytes
}

/// The words of an answer, in the order counts are given: what changes with the definition first, mentions in import and export statements last.
const WORDS: [(Kind, &str); 8] = [
    (Kind::Extends, "extends"),
    (Kind::Implements, "implements"),
    (Kind::New, "new"),
    (Kind::Type, "type"),
    (Kind::Value, "value"),
    (Kind::Write, "write"),
    (Kind::Import, "import"),
    (Kind::Export, "export"),
];

/// The uses on one line: the line and its kinds as bits.
type Place = (usize, u8);

/// Whether an answer about something else says it already, or another use in the same file says more: import and export statements, and the types that extend and implement it (`hierarchy.rs`).
fn only_named(kinds: u8) -> bool {
    kinds & !(1 << Kind::Import as u8 | 1 << Kind::Export as u8 | 1 << Kind::Extends as u8 | 1 << Kind::Implements as u8) == 0
}

/// Whether an ancestor of a type is named there.
fn names_ancestor(kinds: u8) -> bool {
    kinds & (1 << Kind::Extends as u8 | 1 << Kind::Implements as u8) != 0
}

/// The words for `kinds`. A variable is read, anything else is passed on as a value.
fn words(kinds: u8, variable: bool) -> impl Iterator<Item = &'static str> {
    WORDS.into_iter().filter(move |(kind, _)| kinds & 1 << *kind as u8 != 0).map(move |(kind, word)| if variable && kind == Kind::Value { "read" } else { word })
}

/// Undoes `pack`: each line with its kinds.
fn unpack(bytes: &[u8]) -> Vec<Place> {
    let mut places: Vec<Place> = Vec::new();
    let (mut line, mut value, mut shift) = (0, 0, 0);
    for byte in bytes {
        value |= usize::from(byte & 0x7f) << shift;
        shift += 7;
        if byte & 0x80 == 0 {
            line += value >> 3;
            let kind = 1 << (value & 7);
            match places.last_mut() {
                Some((last, kinds)) if *last == line => *kinds |= kind,
                _ => places.push((line, kind)),
            }
            (value, shift) = (0, 0);
        }
    }
    places
}

/// Every place some definitions of one file are used without a call.
pub(crate) struct Uses {
    /// By file, each line once with its kinds.
    places: BTreeMap<String, BTreeMap<usize, u8>>,
    /// They are variables: what is taken of them is read. Of anything else it is passed on as a value.
    variable: bool,
}

/// The uses of the definitions `found`, all of one file and named `name`. None for members: theirs are found by the type of what is before the dot (`of_member`).
pub(crate) fn of(db: &Connection, name: &str, found: &[&Found]) -> rusqlite::Result<Option<Uses>> {
    let mut locals = exported_as(name, found);
    if found.iter().any(|row| !matches!(row.3.as_str(), "function" | "method" | "constructor" | "variable")) {
        // A type held by another (Java's `Outer.Inner`) is exported too.
        locals.insert(name.to_string());
    }
    if locals.is_empty() && found.iter().all(|row| matches!(row.5.as_deref(), Some("member" | "shared" | "static"))) {
        return Ok(None);
    }
    let ids: Vec<i64> = found.iter().map(|row| row.0).collect();
    Ok(Some(Uses { places: places(db, found[0].1, name, &ids, &locals)?, variable: found.iter().all(|row| row.3 == "variable") }))
}

/// The uses of the TypeScript or JavaScript members `found`, all of one file and named `name`, and what is not known of others of that name. None for members of other languages.
pub(crate) fn of_member(db: &Connection, root: &Path, name: &str, found: &[&Found]) -> rusqlite::Result<Option<(Uses, Option<String>)>> {
    if lang::of(&found[0].2).is_none_or(|lang| lang.resolver != Resolver::Oxc) {
        return Ok(None);
    }
    let all = properties::find(db, root, name, found[0].4.as_deref())?;
    // The first of that name from where the member begins: what is inside it may have the name too.
    let asked: BTreeSet<usize> = found.iter().filter_map(|row| (0..all.declared.len()).filter(|&at| all.declared[at].path == row.2 && (row.6..=row.7).contains(&all.declared[at].line)).min_by_key(|&at| all.declared[at].line)).collect();
    let mut places: BTreeMap<String, BTreeMap<usize, u8>> = BTreeMap::new();
    for place in all.places.iter().filter(|place| place.of.iter().flatten().any(|at| asked.contains(at)) && place.own.is_none_or(|own| !asked.contains(&own))) {
        let kind = match place.how {
            How::Write => Kind::Write,
            How::Read => Kind::Value,
            How::Call => continue,
        };
        *places.entry(place.path.clone()).or_default().entry(place.line).or_default() |= 1 << kind as u8;
    }
    let unknown = all.places.iter().filter(|place| place.of.is_none() && !place.outside && place.how == How::Read).count();
    let unknown = (unknown > 0).then(|| format!("{} of `{name}` on a type that is not known", count(unknown, "more read")));
    let note = [unknown, all.missing()].into_iter().flatten().collect::<Vec<_>>().join("; ");
    Ok(Some((Uses { places, variable: true }, Some(note).filter(|note| !note.is_empty()))))
}

impl Uses {
    /// Whether one of them is a value passed on or read.
    pub fn any_value(&self) -> bool {
        self.places.values().flat_map(BTreeMap::values).any(|kinds| kinds & 1 << Kind::Value as u8 != 0)
    }

    pub fn lines(&self) -> impl Iterator<Item = (&String, usize)> {
        self.places.iter().flat_map(|(path, lines)| lines.keys().map(move |&line| (path, line)))
    }

    /// Lines that only import or export it, or else those that pass it on.
    pub fn split(&self, statements: bool) -> impl Iterator<Item = (String, usize)> {
        self.places.iter().flat_map(move |(path, lines)| lines.iter().filter(move |(_, kinds)| only_named(**kinds) == statements).map(move |(&line, _)| (path.clone(), line)))
    }

    /// How many lines have each kind of use: `2 read, 1 import`, or `0`.
    pub fn counted(&self) -> String {
        let mut count = [0; 8];
        self.places.values().flat_map(BTreeMap::values).for_each(|kinds| count.iter_mut().enumerate().for_each(|(kind, count)| *count += usize::from(kinds >> kind & 1)));
        let counts: Vec<String> = WORDS.iter().filter(|(kind, _)| count[*kind as usize] > 0).flat_map(|(kind, _)| words(1 << *kind as u8, self.variable).map(|word| format!("{} {word}", count[*kind as usize]))).collect();
        if counts.is_empty() { "0".to_string() } else { counts.join(", ") }
    }

    /// The uses by file. With `few`, the first of those that say something new (`only_named`). Only the ones at the positions `shown` are written out: no others are read.
    fn list(&self, db: &Connection, few: bool, shown: Range<usize>) -> rusqlite::Result<List> {
        // The innermost definition around the line. Around the name of an ancestor it is the type that has it, not a member written on the same line.
        let mut around = db.prepare_cached(
            "SELECT s.container, s.name FROM symbol s JOIN file f ON f.id = s.file
             WHERE f.path = ?1 AND s.line <= ?2 AND s.end_line >= ?2 AND (NOT ?3 OR s.kind NOT IN ('function', 'method', 'constructor', 'variable'))
             ORDER BY s.line DESC, s.end_line, s.id DESC LIMIT 1",
        )?;
        let (mut list, mut at) = (List::default(), 0);
        for (path, lines) in &self.places {
            let mut items = Vec::new();
            for (&line, &kinds) in lines.iter().filter(|(_, kinds)| !few || !only_named(**kinds)) {
                if few && at == shown.end {
                    break;
                }
                let mut text = String::new();
                if shown.contains(&at) {
                    let within: Option<(Option<String>, String)> = around.query_row(params![path, line, names_ancestor(kinds)], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
                    let within = within.map_or("-".to_string(), |(holder, name)| full(holder.as_deref(), &name));
                    text = format!("{line} {} {within}", words(kinds, self.variable).collect::<Vec<_>>().join(","));
                }
                items.push(Item { text, quote: Some((path.clone(), line, String::new())) });
                at += 1;
            }
            list.groups.push((path.clone(), items));
        }
        Ok(list)
    }

    /// The first few under a heading, for an answer about something else: its lines, how many uses they give, and where those and the statements named are.
    pub fn first(&self, db: &Connection, root: &Path, window: &Window) -> rusqlite::Result<(Vec<Value>, usize, Vec<(String, usize)>)> {
        let mut part = json!({});
        let shown = self.list(db, true, 0..window.limit)?.write(db, root, window, &mut part)?.at;
        let mut lines = part["lines"].as_array_mut().filter(|_| shown > 0).map(std::mem::take).unwrap_or_default();
        // What only extends or implements it has a line of its own (`hierarchy.rs`).
        let below = |kinds: u8| only_named(kinds) && names_ancestor(kinds);
        let all: usize = self.places.values().flat_map(BTreeMap::values).filter(|kinds| !below(**kinds)).count();
        // Whoever renames or moves the definition needs these too, and asked once more for them.
        let places = |statements: bool| self.places.iter().flat_map(move |(path, lines)| lines.iter().filter(move |(_, kinds)| only_named(**kinds) == statements && !below(**kinds)).map(move |(&line, _)| (path.clone(), line)));
        let statements: Vec<(String, usize)> = places(true).collect();
        let named = (1..=STATEMENTS).contains(&statements.len()) && shown + statements.len() == all && window.lines > lines.len() + window.limit.max(1);
        if shown > 0 {
            lines[0] = json!(if named || shown == all { "other uses:".to_string() } else { format!("other uses ({shown} of {all} lines; `show: \"uses\"` lists all):") });
        }
        if named {
            lines.push(json!(format!("import and export statements: {}", statements.iter().map(|(path, line)| format!("{path}:{line}")).collect::<Vec<_>>().join(", "))));
        }
        Ok((lines, shown, places(false).take(shown).chain(statements.into_iter().filter(|_| named)).collect()))
    }
}

/// Lines written out for one file.
const LINES: usize = 8;
/// Import and export statements an answer about something else names. A definition with more is asked about with `show: "uses"`.
const STATEMENTS: usize = 20;

/// The files that import something called `asked` from outside the repository, or the package `asked`, and where they use it. None if there are none.
pub(crate) fn imported(db: &Connection, owner: Option<&str>, name: &str, asked: &str, file: Option<&str>) -> rusqlite::Result<Option<List>> {
    // A row without a module is a name nothing in the file binds, which need not be of a library. A path from here that leads to no file is none either.
    let within = "AND (?4 IS NULL OR f.path = ?4 OR substr(f.path, 1, length(rtrim(?4, '/')) + 1) = rtrim(?4, '/') || '/')";
    let library = |spec: &str| format!("{spec} NOT LIKE '.%' AND {spec} NOT LIKE '/%' AND {spec} NOT LIKE 'crate::%' AND {spec} NOT LIKE 'super::%' AND {spec} NOT LIKE 'self::%'");
    let package = |spec: &str| format!("(instr('/' || {spec} || '/', '/' || ?3 || '/') > 0 OR substr({spec}, 1, length(?3) + 1) IN (?3 || '.', ?3 || ':'))");
    // What a file only passes on (`export { debounce } from 'lodash'`) has no name there. Python files pass on all they import.
    let mut rows = db.prepare_cached(&format!(
        "SELECT DISTINCT i.spec, f.path, i.file, i.local, i.name FROM import i JOIN file f ON f.id = i.file
          WHERE i.target IS NULL AND i.other IS NULL AND i.def_file IS NULL AND i.spec <> '' AND {}
            AND ((i.name = ?1 OR i.local = ?1) AND (?2 IS NULL OR i.local = ?3) OR instr(i.local, '.') = 0 AND {}) {within}
          UNION SELECT e.from_spec, f.path, e.file, '', COALESCE(e.from_name, '*') FROM export e JOIN file f ON f.id = e.file
          WHERE e.from_spec IS NOT NULL AND e.from_file IS NULL AND e.from_other IS NULL AND NOT EXISTS (SELECT 1 FROM import i WHERE i.file = e.file AND i.spec = e.from_spec) AND {}
            AND (e.from_name = ?1 AND ?2 IS NULL OR {}) {within}
          ORDER BY 1, 2, 4, 5",
        library("i.spec"), package("i.spec"), library("e.from_spec"), package("e.from_spec")
    ))?;
    let mut used = db.prepare_cached("SELECT at FROM use WHERE file = ?1 AND name = ?2 AND def = 0")?;
    let mut called = db.prepare_cached("SELECT DISTINCT line FROM call WHERE file = ?1 AND (name = ?2 AND lexical = 1 AND target IS NULL OR receiver = ?2) ORDER BY line")?;
    let mut groups: BTreeMap<String, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut found = rows.query(params![name, owner, asked, file])?;
    while let Some(row) = found.next()? {
        let (spec, path, file, local, taken): (String, String, i64, String, String) = (row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?);
        let mut lines: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (line, kinds) in used.query_row(params![file, local], |row| Ok(unpack(row.get_ref(0)?.as_blob()?))).optional()?.unwrap_or_default() {
            words(kinds, false).for_each(|word| lines.entry(word).or_default().push(line));
        }
        lines.extend(Some(("call", called.query_map(params![file, local], |row| row.get(0))?.collect::<Result<Vec<usize>, _>>()?)).filter(|(_, lines)| !lines.is_empty()));
        let lines: Vec<String> = lines.into_iter().map(|(word, at)| format!("{word} {}", some(&at.iter().map(usize::to_string).collect::<Vec<_>>(), LINES))).collect();
        if local.is_empty() {
            groups.entry(spec).or_default().entry(path).or_default().push(format!("exports {taken} again"));
            continue;
        }
        // The name it goes by there, where that is another.
        let named = if local == name && taken == name { String::new() } else if matches!(taken.as_str(), "*" | "default") || taken == local { local } else { format!("{taken} as {local}") };
        let text = [named, lines.join("; ")].into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(": ");
        groups.entry(spec).or_default().entry(path).or_default().push(text);
    }
    if groups.is_empty() {
        return Ok(None);
    }
    let specs: Vec<String> = groups.keys().cloned().collect();
    let files: BTreeSet<&String> = groups.values().flat_map(BTreeMap::keys).collect();
    let summary = format!("\"{asked}\" is imported from outside the index ({}) in {}", some(&specs, 3), count(files.len(), "file"));
    let scripts = files.iter().any(|path| lang::of(path).is_some_and(|lang| lang.resolver == Resolver::Oxc));
    let item = |(path, texts): (String, Vec<String>)| Item { text: format!("{path}: {}", texts.join(", ")), quote: None };
    let groups = groups.into_iter().map(|(spec, files)| (format!("from \"{spec}\":"), files.into_iter().map(item).collect())).collect();
    let mut list = List { summary, note: None, groups };
    list.also(scripts.then(|| "`require(…)` and `import(…)` are not looked at".to_string()));
    Ok(Some(list))
}

/// Every use of the definitions `found`, all of one file and named `name`.
pub(crate) fn listing(db: &Connection, root: &Path, name: &str, found: &[&Found], window: &Window) -> rusqlite::Result<List> {
    let known = match of(db, name, found)? {
        Some(uses) => Some((uses, None)),
        None => of_member(db, root, name, found)?,
    };
    let Some((uses, note)) = known else {
        return Ok(List { summary: "other uses: not known for a member".to_string(), ..Default::default() });
    };
    let list = uses.list(db, false, window.offset..window.offset + window.limit)?;
    let files = uses.places.len();
    Ok(List { summary: format!("other uses: {}; in {files} file{}", uses.counted(), if files == 1 { "" } else { "s" }), note, ..list })
}

/// Where the definitions `ids` of file `file`, all named `name`, are used without a call. `locals` are the names the file's export rows give them.
fn places(db: &Connection, file: i64, name: &str, ids: &[i64], locals: &BTreeSet<String>) -> rusqlite::Result<BTreeMap<String, BTreeMap<usize, u8>>> {
    let mut found: BTreeMap<String, BTreeMap<usize, u8>> = BTreeMap::new();
    let mut add = |rows: &mut rusqlite::Rows| -> rusqlite::Result<()> {
        while let Some(row) = rows.next()? {
            let lines = found.entry(row.get(0)?).or_default();
            unpack(row.get_ref(1)?.as_blob()?).into_iter().for_each(|(line, kinds)| *lines.entry(line).or_default() |= kinds);
        }
        Ok(())
    };
    let mut own = db.prepare_cached("SELECT f.path, u.at FROM use u JOIN file f ON f.id = u.file WHERE u.file = ?1 AND u.name = ?2 AND u.def = ?3")?;
    for id in ids {
        add(&mut own.query(params![file, name, id])?)?;
    }
    let mut imported = db.prepare_cached(
        "SELECT f.path, u.at FROM import i CROSS JOIN use u ON u.file = i.file AND u.name = i.local AND u.def = 0 CROSS JOIN file f ON f.id = u.file WHERE i.def_file = ?1 AND i.def_name = ?2",
    )?;
    let mut again = db.prepare_cached("SELECT f.path, u.at FROM use u JOIN file f ON f.id = u.file WHERE u.file = ?1 AND u.name = '>' || ?2 AND u.def = 0")?;
    // Files that re-export the name, and files that re-export those. `export *` passes a name on without naming it.
    let mut onward = db.prepare_cached("SELECT file, name FROM export WHERE from_file = ?1 AND (from_name = ?2 OR from_name = '*' AND name = '*')")?;
    let mut exported = db.prepare_cached("SELECT name FROM export WHERE file = ?1 AND local = ?2 AND from_name IS NULL")?;
    for local in locals {
        let names: BTreeSet<String> = exported.query_map(params![file, local], |row| row.get(0))?.collect::<Result<_, _>>()?;
        let mut seen: BTreeSet<(i64, String)> = names.into_iter().map(|name| (file, name)).collect();
        for (file, name) in &seen {
            add(&mut imported.query(params![file, name])?)?;
        }
        let mut next: Vec<(i64, String)> = seen.iter().cloned().collect();
        while let Some((from, name)) = next.pop() {
            let there: Vec<(i64, String)> = onward.query_map(params![from, name], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
            for (file, given) in there {
                let step = (file, if given == "*" { name.clone() } else { given });
                if seen.insert(step.clone()) {
                    add(&mut again.query(params![step.0, step.1])?)?;
                    next.push(step);
                }
            }
        }
    }
    Ok(found)
}

/// Files that pass on the definitions `symbols` as values, or read them: the definition, the file, the name it goes by there, the lines. Members are left out.
pub(crate) fn passed_on(db: &Connection, symbols: &[i64]) -> rusqlite::Result<Vec<(i64, i64, String, Vec<usize>)>> {
    let mut used = db.prepare_cached(
        "SELECT s.id, u.file, u.name, u.at FROM json_each(?1) q CROSS JOIN symbol s CROSS JOIN use u ON u.file = s.file AND u.name = s.name AND u.def = s.id WHERE s.id = q.value AND s.binding = 'module'
         UNION ALL SELECT s.id, u.file, u.name, u.at FROM (SELECT DISTINCT s.file FROM json_each(?1) q CROSS JOIN symbol s WHERE s.id = q.value) f
             CROSS JOIN export e ON e.file = f.file AND e.from_name IS NULL CROSS JOIN symbol s ON s.file = e.file AND s.name = e.local AND s.binding = 'module' AND +s.id IN (SELECT value FROM json_each(?1))
             CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name CROSS JOIN use u ON u.file = i.file AND u.name = i.local AND u.def = 0",
    )?;
    let mut found = Vec::new();
    let mut rows = used.query([json!(symbols).to_string()])?;
    while let Some(row) = rows.next()? {
        let lines: Vec<usize> = unpack(row.get_ref(3)?.as_blob()?).into_iter().filter(|(_, kinds)| kinds & 1 << Kind::Value as u8 != 0).map(|(line, _)| line).collect();
        if !lines.is_empty() {
            found.push((row.get(0)?, row.get(1)?, row.get(2)?, lines));
        }
    }
    Ok(found)
}

/// One use linked to a definition: file, line, word, file of the definition, its name there, and its line when it is in the same file.
pub type Linked = (String, usize, &'static str, String, String, Option<usize>);

/// Every use linked to a definition, as `places` finds them, without re-export statements. Used by measurements against compiler answers.
pub fn linked(db: &Connection) -> rusqlite::Result<Vec<Linked>> {
    let mut found = Vec::new();
    for sql in [
        "SELECT f.path, u.at, f.path, s.name, s.line FROM use u JOIN file f ON f.id = u.file JOIN symbol s ON s.id = u.def",
        "SELECT f.path, u.at, d.path, e.local, NULL FROM use u JOIN file f ON f.id = u.file JOIN import i ON i.file = u.file AND i.local = u.name
           JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL JOIN file d ON d.id = e.file WHERE u.def = 0",
    ] {
        let mut statement = db.prepare(sql)?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let (path, there, name, line): (String, String, String, Option<usize>) = (row.get(0)?, row.get(2)?, row.get(3)?, row.get(4)?);
            for (at, kinds) in unpack(row.get_ref(1)?.as_blob()?) {
                found.extend(words(kinds, false).map(|word| (path.clone(), at, word, there.clone(), name.clone(), line)));
            }
        }
    }
    found.sort_unstable();
    found.dedup();
    Ok(found)
}
