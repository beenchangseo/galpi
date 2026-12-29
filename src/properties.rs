//! Properties, fields and enum members: where one of a name is declared, where it is written and where it is read.
//!
//! Nothing is stored for them. A question reads the files that have the name again, all of them. Rows of other files come from the index, so only files that are as they were indexed are read.
//! - TypeScript and JavaScript: `ts_read.rs` numbers the declarations of the name in the rows it writes and says what each place is a property of, and `ts_types.rs` finds the declaration by the type of that.
//! - Go and Rust: a rule file (`rules/members/`) says which names declare a field and which read, write or call one. The language's reader says what each of those is selected from (`Facts::places`),
//!   and its type rules name the type that declares it (`Held`).
//! - Java: the same for fields, record components and enum constants. `java.rs` says what each name is selected from or which classes are around a name written alone.
//! - Python: the same, for the attributes of classes. A class that writes no type for an attribute declares it where it first gives it a value (`@declared.weak` in the rule file).
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use rusqlite::{Connection, OptionalExtension, params};
use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator};

use crate::{
    components,
    diff::{count, some},
    extract::Extractor,
    go_types, java_types,
    lang::{self, Grammar, Resolver},
    links::full,
    list::{Item, List},
    python_types,
    query::unchanged,
    rust_shared::Shared,
    rust_types, ts_read,
    ts_types::{self, Again, Property},
};

/// More declarations than this are listed with their counts alone. One of them is asked for as `Owner.name`.
const FEW: usize = 4;
/// Files read for one question. The more files have a name, the less it says.
// shortcut: past this many files, in path order, the answer says it is not of all. Store the places when a repository needs more.
const MOST: usize = 3000;

/// What is done with a property at a place.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum How {
    Write,
    Read,
    Call,
}

impl How {
    fn word(self) -> &'static str {
        match self {
            How::Write => "write",
            How::Read => "read",
            How::Call => "call",
        }
    }
}

/// Where the property is declared.
#[derive(Clone, Debug)]
pub struct Declared {
    pub path: String,
    pub line: usize,
    /// What has it: `Order`, `Order.items`, `defaults`.
    pub owner: String,
    /// A key of an object literal. It declares the property only when the literal is written for no type.
    pub literal: bool,
}

/// Where the property is used.
#[derive(Clone, Debug)]
pub struct Place {
    pub path: String,
    pub line: usize,
    pub how: How,
    /// Places in `Found::declared`. None when it is not known which it is.
    pub of: Option<Vec<usize>>,
    pub outside: bool,
    /// Which of `Found::declared` it is itself: a key of an object literal.
    pub(crate) own: Option<usize>,
}

#[derive(Default)]
pub struct Found {
    pub declared: Vec<Declared>,
    pub places: Vec<Place>,
    /// Files that have the name but changed since they were indexed.
    pub changed: Vec<String>,
    /// Files that have the name and were not read (`MOST`).
    pub unread: usize,
}

/// What has the member a place names, as the type rules of a language find it.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum Held {
    /// The definitions of the repository that write it: types, or what else the rule file names `@holder`.
    By(Vec<i64>),
    /// What is written at this byte of the file itself and has no definition: a struct without a name (`@written` in the rule file).
    At(usize),
    /// Something outside the repository.
    Outside,
    Unknown,
    /// It is no field: a method, a name of a package, a key of a map.
    Not,
}

/// One file read again by the rules of `rules/members/`.
struct Told {
    file: i64,
    path: String,
    declared: Vec<Declared>,
    /// What writes each of `declared`: its name and the line of that name.
    holders: Vec<Option<(String, usize)>>,
    /// Where what writes each of `declared` starts, if the rule file says.
    written: Vec<Option<usize>>,
    /// Which of `declared` what inherits from what writes it may not have: nowhere (true, `@private` in the rule file) or outside its package (false, `@package`).
    hidden: Vec<Option<bool>>,
    /// Where a holder gives the name a value without a type (`@declared.weak`): the holder's name, the line of that name, the line of the place.
    weak: Vec<(String, usize, usize)>,
    /// Line and use of each place, which of `declared` it is itself, and what the reader says it is a member of.
    places: Vec<(usize, How, Option<usize>, Option<String>)>,
}

enum File {
    Script(Read),
    Told(Told),
}

fn members(grammar: &'static Grammar) -> &'static Query {
    static RULES: [std::sync::OnceLock<Query>; 16] = [const { std::sync::OnceLock::new() }; 16];
    let at = lang::LANGS.iter().flat_map(|lang| lang.grammars).position(|known| std::ptr::eq(known, grammar)).expect("a grammar of the table");
    RULES[at].get_or_init(|| {
        let sources: Vec<&str> = grammar.members.iter().map(|(_, source)| *source).collect();
        Query::new(&(grammar.language)(), &sources.join("\n")).expect("rule file does not fit the grammar")
    })
}

/// A file of a language whose rule file says where members are declared and used.
fn told(extractor: &mut Extractor, parser: &mut Parser, grammar: &'static Grammar, file: i64, path: &str, text: &str, name: &str) -> Option<Told> {
    // Rust is read with its macros opened, as its reader reads it (`rust::open_macros`): `place` says where the file writes what stands at a node, its byte and line. What the rule of a macro writes has no place.
    let opened = if lang::of(path)?.resolver == Resolver::Rust { Some(crate::rust::open_macros(parser, text, &extractor.given)?) } else { None };
    let tree = match &opened {
        Some(opened) => opened.tree.clone(),
        None => parser.parse(text, None)?,
    };
    let (source, text, grown) = opened.as_ref().map_or((text, text, None), |opened| (text, opened.text.as_str(), opened.grown.as_ref()));
    let place = |node: Node| match grown {
        Some(grown) => Some((grown.written(node.start_byte())?, grown.line(node.start_byte())?)),
        None => Some((node.start_byte(), node.start_position().row + 1)),
    };
    let rules = members(grammar);
    let roles = rules.capture_names();
    // Where a declaration of the name starts: its line and what writes it. Where a use starts: its line and the use.
    let (mut declared, mut uses): (BTreeMap<usize, (usize, Option<(String, usize)>, Option<usize>, bool)>, BTreeMap<usize, (usize, How, bool)>) = Default::default();
    // What is declared anywhere inside belongs to the holder, unless a scope further in has it.
    let mut scopes: Vec<(std::ops::Range<usize>, (String, usize))> = Vec::new();
    let mut hidden: BTreeMap<usize, bool> = BTreeMap::new();
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(rules, tree.root_node(), text.as_bytes());
    while let Some(one) = matches.next() {
        let (mut holder, mut scope, mut written, mut said) = (None, None, None, Vec::new());
        for capture in one.captures() {
            let node = capture.node;
            match roles[capture.index as usize] {
                "holder" => holder = place(node).map(|(_, line)| (text[node.byte_range()].to_string(), line)),
                "scope" => scope = Some(node.byte_range()),
                "written" => written = Some(node.start_byte()),
                role if text[node.byte_range()] == *name => said.push((node, role)),
                _ => {}
            }
        }
        if let (Some(scope), Some(holder)) = (&scope, &holder) {
            scopes.push((scope.clone(), holder.clone()));
        }
        for (node, role) in said {
            let Some((at, line)) = place(node) else { continue };
            // A use the rule file is not sure of counts only where the reader says what it is a member of.
            let (sure, role) = role.strip_prefix("maybe.").map_or((true, role), |role| (false, role));
            let how = match role {
                "declared" | "declared.weak" => {
                    let known = declared.entry(at).or_insert((line, None, None, true));
                    known.1 = known.1.take().or_else(|| holder.clone().filter(|_| scope.is_none()));
                    known.2 = known.2.or(written);
                    known.3 &= role != "declared";
                    continue;
                }
                "private" | "package" => {
                    hidden.insert(at, role == "private");
                    continue;
                }
                "write" => How::Write,
                "call" => How::Call,
                "read" => How::Read,
                _ => continue,
            };
            // Of several on one name: write, then call, then read.
            let rank = |how: How| [How::Write, How::Call, How::Read].iter().position(|known| *known == how);
            let known = uses.entry(at).or_insert((line, how, sure));
            *known = (line, if rank(how) < rank(known.1) { how } else { known.1 }, known.2 || sure);
        }
    }
    if declared.is_empty() && uses.is_empty() {
        return None;
    }
    extractor.member = Some(name.to_string());
    let mut of: HashMap<usize, String> = extractor.extract(Path::new(path), source).places.into_iter().collect();
    let mut found = Told { file, path: path.to_string(), declared: Vec::new(), holders: Vec::new(), written: Vec::new(), hidden: Vec::new(), weak: Vec::new(), places: Vec::new() };
    for (at, (line, holder, written, weak)) in declared {
        let holder = holder.or_else(|| scopes.iter().filter(|(scope, _)| scope.contains(&at)).min_by_key(|(scope, _)| scope.len()).map(|(_, holder)| holder.clone()));
        // Whether it declares the name is known when a use is found to be of its holder (`find`). It stays a use itself.
        if weak {
            found.weak.extend(holder.map(|(name, at)| (name, at, line)));
            continue;
        }
        // A declaration that gives a value writes the field. A read the rule file is not sure of is the name itself, taken for a name written alone.
        if let Some((_, how, _)) = uses.remove(&at).filter(|(_, how, sure)| *sure || *how == How::Write) {
            found.places.push((line, how, Some(found.declared.len()), None));
        }
        found.declared.push(Declared { path: path.to_string(), line, owner: holder.as_ref().map(|(name, _)| name.clone()).unwrap_or_default(), literal: false });
        found.holders.push(holder);
        found.written.push(written);
        found.hidden.push(hidden.get(&at).copied());
    }
    found.places.extend(uses.into_iter().map(|(at, (line, how, sure))| (line, how, sure, of.remove(&at))).filter(|(.., sure, of)| *sure || of.is_some()).map(|(line, how, _, of)| (line, how, None, of)));
    Some(found)
}

/// The type rules of each language, made when a file of it is read.
struct Rules<'a> {
    db: &'a Connection,
    /// The file and the line of the holder's name, of each declaration that is not inherited everywhere, and whether nowhere (`Told::hidden`).
    hidden: Vec<(i64, i64, bool)>,
    go_rules: Option<go_types::Rules<'a>>,
    java_rules: Option<java_types::Rules<'a>>,
    python_rules: Option<python_types::Rules<'a>>,
    rust_rules: Option<rust_types::Rules<'a>>,
}

impl<'a> Rules<'a> {
    fn held(&mut self, path: &str, file: i64, expr: &str, name: &str) -> rusqlite::Result<Held> {
        match lang::of(path).map(|lang| lang.resolver) {
            Some(Resolver::Go) => self.go_rules.get_or_insert_with(|| go_types::Rules::new(self.db)).member(file, expr, name),
            Some(Resolver::Java) => self.java_rules.get_or_insert_with(|| java_types::Rules::new(self.db)).member(file, expr, name, &self.hidden),
            Some(Resolver::Python) => self.python_rules.get_or_insert_with(|| python_types::Rules::new(self.db)).attribute(file, expr, name),
            Some(Resolver::Rust) => self.rust_rules.get_or_insert_with(|| rust_types::Rules::new(self.db)).member(file, expr),
            _ => Ok(Held::Unknown),
        }
    }
}

/// One file read again.
struct Read {
    again: Again,
    path: String,
    declared: Vec<Declared>,
    /// Line and use of each of `again.places`, and which of `declared` it is itself.
    places: Vec<(usize, How, Option<usize>)>,
}

/// Whether `text` has `name` as a whole word.
fn has(text: &str, name: &str) -> bool {
    words(text, name).next().is_some()
}

/// Where `text` has `name` as a whole word.
fn words<'a>(text: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    let part = |letter: Option<char>| letter.is_some_and(|letter| letter.is_alphanumeric() || matches!(letter, '_' | '$'));
    text.match_indices(name).map(|(at, _)| at).filter(move |&at| !part(text[..at].chars().next_back()) && !part(text[at + name.len()..].chars().next()))
}

/// What a name written at a node is to the property.
enum Is {
    /// Its declaration. `true` for a key of an object literal, which is a use as well.
    Declared(bool),
    Used(How),
}

/// The use of the property a member expression names.
fn used(mut node: Node) -> How {
    loop {
        let Some(parent) = node.parent() else { return How::Read };
        let is = |field: &str| parent.child_by_field_name(field) == Some(node);
        return match parent.kind() {
            "parenthesized_expression" | "non_null_expression" | "as_expression" | "satisfies_expression" if parent.named_child(0) == Some(node) => {
                node = parent;
                continue;
            }
            "assignment_expression" | "augmented_assignment_expression" | "for_in_statement" if is("left") => How::Write,
            "update_expression" => How::Write,
            "unary_expression" if parent.child(0).is_some_and(|operator| operator.kind() == "delete") => How::Write,
            // `[x.name] = pair`, `({ a: x.name } = pair)`
            "array_pattern" | "pair_pattern" | "rest_pattern" => How::Write,
            // What is right of the `=` is a default value.
            "assignment_pattern" if is("left") => How::Write,
            "call_expression" if is("function") => How::Call,
            _ => How::Read,
        };
    }
}

/// What the name at `node` is to the property, and the node that `ts_read.rs` knows it by.
fn role<'a>(node: Node<'a>, text: &str) -> Option<(Node<'a>, Is)> {
    // The text of a string is a node of its own.
    let node = if node.kind() == "string_fragment" { node.parent()? } else { node };
    let parent = node.parent()?;
    let is = |field: &str| parent.child_by_field_name(field) == Some(node);
    let is = match parent.kind() {
        "property_signature" | "method_signature" | "abstract_method_signature" | "method_definition" | "public_field_definition" if is("name") => Is::Declared(parent.parent().is_some_and(|around| around.kind() == "object")),
        "field_definition" if is("property") => Is::Declared(false),
        "pair" if is("key") => Is::Declared(true),
        "object" if node.kind() == "shorthand_property_identifier" => Is::Declared(true),
        "enum_body" => Is::Declared(false),
        "enum_assignment" if is("name") => Is::Declared(false),
        // A parameter that declares a property of the class.
        "required_parameter" | "optional_parameter" if is("pattern") && node.kind() == "identifier" => {
            let mut cursor = parent.walk();
            parent.children(&mut cursor).any(|one| matches!(one.kind(), "accessibility_modifier" | "override_modifier" | "readonly")).then_some(Is::Declared(false))?
        }
        "member_expression" if is("property") => Is::Used(used(parent)),
        "subscript_expression" if is("index") => Is::Used(used(parent)),
        "object_pattern" if node.kind() == "shorthand_property_identifier_pattern" => Is::Used(How::Read),
        "object_assignment_pattern" if is("left") => Is::Used(How::Read),
        "pair_pattern" if is("key") => Is::Used(How::Read),
        // `Order["status"]`, `Pick<Order, "status">`: a type names it.
        "literal_type" if named_by_type(parent, text) => Is::Used(How::Read),
        "jsx_attribute" if parent.named_child(0) == Some(node) => Is::Used(How::Write),
        _ => return None,
    };
    Some((node, is))
}

/// Whether the string of the literal type `node` is the name of a property: `Order["status"]`, `Pick<Order, "status" | "id">`.
fn named_by_type(mut node: Node, text: &str) -> bool {
    while let Some(around) = node.parent() {
        match around.kind() {
            "union_type" | "parenthesized_type" => node = around,
            "lookup_type" => return around.named_child(1) == Some(node),
            "type_arguments" => return around.named_child(1) == Some(node) && around.parent().and_then(|generic| generic.child_by_field_name("name")).is_some_and(|name| matches!(&text[name.byte_range()], "Pick" | "Omit")),
            _ => return false,
        }
    }
    false
}

/// What has the property declared at `node`: the names of the declarations around it, from the outermost type, variable or function on.
fn owner(node: Node, text: &str) -> String {
    let mut names: Vec<&str> = Vec::new();
    let mut around = node.parent().and_then(|node| node.parent());
    while let Some(node) = around {
        let name = node.child_by_field_name(if node.kind() == "pair" { "key" } else { "name" });
        match node.kind() {
            "interface_declaration" | "class_declaration" | "abstract_class_declaration" | "class" | "type_alias_declaration" | "enum_declaration" | "function_declaration" => {
                names.extend(name.map(|name| &text[name.byte_range()]));
                break;
            }
            "variable_declarator" | "property_signature" | "public_field_definition" | "pair" | "method_definition" | "method_signature" => names.extend(name.map(|name| &text[name.byte_range()])),
            _ => {}
        }
        around = node.parent();
    }
    names.reverse();
    names.join(".")
}

fn read(parsers: &mut HashMap<*const Grammar, Parser>, file: i64, path: &str, text: &str, name: &str) -> Option<Read> {
    let grammar = lang::of(path)?.grammar(path)?;
    let parser = parsers.entry(grammar as *const Grammar).or_insert_with(|| {
        let mut parser = Parser::new();
        parser.set_language(&(grammar.language)()).expect("grammar version does not match");
        parser
    });
    // Of a component file its TypeScript is read, which has the same lines.
    let made = components::typescript(path, text);
    let text = made.as_deref().unwrap_or(text);
    let tree = parser.parse(text, None)?;
    let root = tree.root_node();
    let (mut declared, mut at, mut uses): (Vec<Declared>, HashMap<usize, usize>, HashMap<usize, (usize, How, Option<usize>)>) = Default::default();
    for word in words(text, name) {
        let Some((node, is)) = root.descendant_for_byte_range(word, word + name.len()).filter(|node| node.byte_range() == (word..word + name.len())).and_then(|node| role(node, text)) else { continue };
        let line = node.start_position().row + 1;
        let own = if let Is::Declared(literal) = is {
            at.insert(node.start_byte(), declared.len());
            declared.push(Declared { path: path.to_string(), line, owner: owner(node, text).replace(components::COMPONENT, &components::name(path).unwrap_or_default()), literal });
            Some(declared.len() - 1)
        } else {
            None
        };
        let how = if let Is::Used(how) = is { how } else { How::Write };
        uses.insert(node.start_byte(), (line, how, own));
    }
    if uses.is_empty() {
        return None;
    }
    let names = vec![name; declared.len()];
    let written = ts_read::read(root, text, &names, &at, &HashMap::new(), &|_| false, Some(name));
    let mut kept = Vec::new();
    let mut places = Vec::new();
    for (at, of) in written.places {
        if let Some(&place) = uses.get(&at) {
            kept.push((at, of));
            places.push(place);
            uses.remove(&at);
        }
    }
    // What was not come by where the code runs is not known.
    for (at, (line, how, own)) in uses.into_iter().filter(|(_, (.., own))| own.is_none_or(|own| declared[own].literal)).collect::<BTreeMap<_, _>>() {
        kept.push((at, String::new()));
        places.push((line, how, own));
    }
    Some(Read { again: Again { file, rows: written.rows, places: kept }, path: path.to_string(), declared, places })
}

/// Whether a question that does not ask for properties can look for them too: every file is searched for the name.
// shortcut: in larger repositories (vscode has 17,000 files) that takes seconds, so there only a question for them does it. Lift this once the places are stored.
pub(crate) fn cheap(db: &Connection) -> rusqlite::Result<bool> {
    let files = db.prepare_cached("SELECT path FROM file")?.query_map([], |row| row.get::<_, String>(0))?.filter(|path| path.as_ref().is_ok_and(|path| readable(path))).count();
    Ok((1..=5000).contains(&files))
}

/// Whether the properties of a file can be read: its language has rules for them.
fn readable(path: &str) -> bool {
    lang::of(path).is_some_and(|lang| lang.resolver == Resolver::Oxc || lang.grammar(path).is_some_and(|grammar| !grammar.members.is_empty()))
}

/// Every declaration and use of the property `name`. If there are too many files with it, those that have the name `owner` too are read first.
pub fn find(db: &Connection, root: &Path, name: &str, owner: Option<&str>) -> rusqlite::Result<Found> {
    let mut found = Found::default();
    let mut files: Vec<(i64, String, i64)> = db.prepare_cached("SELECT id, path, hash FROM file ORDER BY path")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
    files.retain(|(_, path, _)| readable(path));
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(1, |cores| cores.get()).min(files.len().div_ceil(16)).max(1);
    // The text of a file that has the name, or None if it changed since it was indexed.
    let mut texts: Vec<(usize, Option<String>)> = std::thread::scope(|scope| {
        let look = || {
            let mut texts = Vec::new();
            while let Some((at, (_, path, hash))) = Some(next.fetch_add(1, Ordering::Relaxed)).and_then(|at| Some((at, files.get(at)?))) {
                if std::fs::read_to_string(root.join(path)).is_ok_and(|text| has(&text, name)) {
                    texts.push((at, unchanged(root, path, *hash)));
                }
            }
            texts
        };
        let threads: Vec<_> = (0..threads).map(|_| scope.spawn(look)).collect();
        threads.into_iter().flat_map(|thread| thread.join().expect("no step panics")).collect()
    });
    texts.sort_unstable_by_key(|(at, _)| *at);
    found.changed = texts.iter().filter(|(_, text)| text.is_none()).map(|(at, _)| files[*at].1.clone()).collect();
    texts.retain(|(_, text)| text.is_some());
    found.unread = texts.len().saturating_sub(MOST);
    if let Some(owner) = owner.filter(|_| found.unread > 0) {
        let owner = owner.rsplit('.').next().unwrap_or(owner);
        texts.sort_by_cached_key(|(_, text)| !text.as_deref().is_some_and(|text| has(text, owner)));
    }
    texts.truncate(MOST);
    // A Rust file is read with the macros other files give it, as when it was indexed: its calls have the numbers of its rows only then.
    let rusted = |path: &str| lang::of(path).is_some_and(|lang| lang.resolver == Resolver::Rust);
    let macros = if texts.iter().any(|(at, _)| rusted(&files[*at].1)) { Some(Shared::load(db)?) } else { None };
    let next = AtomicUsize::new(0);
    let mut reads: Vec<(usize, File)> = std::thread::scope(|scope| {
        let look = || {
            let (mut parsers, mut extractor, mut reads) = (HashMap::new(), Extractor::default(), Vec::new());
            while let Some((at, text)) = texts.get(next.fetch_add(1, Ordering::Relaxed)) {
                let (id, path, _) = &files[*at];
                let text = text.as_deref().unwrap_or_default();
                let read = match lang::of(path).and_then(|lang| lang.grammar(path)).filter(|grammar| !grammar.members.is_empty()) {
                    Some(grammar) => {
                        let parser = parsers.entry(grammar as *const Grammar).or_insert_with(|| {
                            let mut parser = Parser::new();
                            parser.set_language(&(grammar.language)()).expect("grammar version does not match");
                            parser
                        });
                        if let Some(macros) = macros.as_ref().filter(|_| rusted(path)) {
                            extractor.given = macros.given(path, text).0;
                        }
                        told(&mut extractor, parser, grammar, *id, path, text, name).map(File::Told)
                    }
                    None => read(&mut parsers, *id, path, text, name).map(File::Script),
                };
                reads.extend(read.map(|read| (*at, read)));
            }
            reads
        };
        let threads: Vec<_> = (0..threads).map(|_| crate::index::deep(scope, look)).collect();
        threads.into_iter().flat_map(|thread| thread.join().expect("no step panics")).collect()
    });
    reads.sort_unstable_by_key(|(at, _)| *at);

    let (mut again, mut rest, mut first) = (Vec::new(), Vec::new(), HashMap::new());
    type Holders = HashMap<(String, String), Vec<(usize, usize)>>;
    let (mut others, mut holders, mut weak): (Vec<(usize, Told)>, Holders, Holders) = Default::default();
    let mut hidden = Vec::new();
    for (_, read) in reads {
        match read {
            File::Script(read) => {
                first.insert(read.again.file, found.declared.len());
                found.declared.extend(read.declared);
                rest.push((read.again.file, read.path, read.places));
                again.push(read.again);
            }
            File::Told(mut told) => {
                for (nth, (name, line)) in std::mem::take(&mut told.holders).into_iter().enumerate().filter_map(|(nth, holder)| Some((nth, holder?))) {
                    holders.entry((told.path.clone(), name)).or_default().push((line, found.declared.len() + nth));
                    if let Some(nowhere) = told.hidden[nth] {
                        hidden.push((told.file, line as i64, nowhere));
                    }
                }
                for (name, at, line) in std::mem::take(&mut told.weak) {
                    weak.entry((told.path.clone(), name)).or_default().push((at, line));
                }
                let from = found.declared.len();
                found.declared.append(&mut told.declared);
                others.push((from, told));
            }
        }
    }
    for (properties, (file, path, places)) in ts_types::properties(db, name, again)?.into_iter().zip(rest) {
        for (property, (line, how, own)) in properties.into_iter().zip(places) {
            let own = own.map(|own| first[&file] + own);
            let of: Option<Vec<usize>> = match &property {
                Property::Of(defs) => Some(defs.iter().filter_map(|(file, nth)| Some(first.get(file)? + *nth as usize)).collect()),
                Property::Own => own.map(|own| vec![own]),
                Property::Outside | Property::Unknown => None,
            };
            // A type parameter that got its type from the literal says nothing of the literal.
            let of = of.map(|of| own.filter(|own| of.contains(own)).map_or(of, |own| vec![own]));
            let outside = property == Property::Outside;
            found.places.push(Place { path: path.clone(), line, how, of, outside, own });
        }
    }
    let mut rules = Rules { db, hidden, go_rules: None, java_rules: None, python_rules: None, rust_rules: None };
    // Which of `declared` a definition writes: the one whose holder has its name, in its file and lines.
    let mut written: HashMap<i64, Vec<usize>> = HashMap::new();
    let mut writes = |symbol: i64, declared: &mut Vec<Declared>| -> rusqlite::Result<Vec<usize>> {
        if let Some(known) = written.get(&symbol) {
            return Ok(known.clone());
        }
        let row: Option<(String, String, usize, usize)> = db
            .prepare_cached("SELECT f.path, s.name, s.line, s.end_line FROM symbol s JOIN file f ON f.id = s.file WHERE s.id = ?1")?
            .query_row([symbol], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .optional()?;
        let Some((path, name, line, end)) = row else { return Ok(Vec::new()) };
        let key = (path, name);
        let first = |all: &Holders| {
            let within: Vec<(usize, usize)> = all.get(&key).into_iter().flatten().filter(|(at, _)| (line..=end).contains(at)).copied().collect();
            // A type of the same name further in has its name on a later line.
            let first = within.iter().map(|(at, _)| *at).min();
            within.into_iter().filter(|(at, _)| Some(*at) == first).map(|(_, nth)| nth).collect::<Vec<usize>>()
        };
        let mut found = first(&holders);
        // What declares it nowhere declares it at the first place it gives it a value.
        if let (true, Some(line)) = (found.is_empty(), first(&weak).into_iter().min()) {
            found.push(declared.len());
            declared.push(Declared { path: key.0.clone(), line, owner: key.1.clone(), literal: false });
        }
        written.insert(symbol, found.clone());
        Ok(found)
    };
    for (from, told) in others {
        for (line, how, own, of) in told.places {
            let own = own.map(|own| from + own);
            let held = match (own, of) {
                (Some(own), _) => Some(vec![own]),
                (None, Some(expr)) if expr.is_empty() => continue,
                (None, Some(expr)) => match rules.held(&told.path, told.file, &expr, name)? {
                    Held::Not => continue,
                    Held::Outside => {
                        found.places.push(Place { path: told.path.clone(), line, how, of: None, outside: true, own: None });
                        continue;
                    }
                    Held::Unknown => None,
                    Held::At(byte) => Some((0..told.written.len()).filter(|&nth| told.written[nth] == Some(byte)).map(|nth| from + nth).collect::<Vec<_>>()).filter(|of| !of.is_empty()),
                    Held::By(symbols) => {
                        let mut of = Vec::new();
                        for symbol in symbols {
                            of.extend(writes(symbol, &mut found.declared)?);
                        }
                        Some(of).filter(|of| !of.is_empty())
                    }
                },
                (None, None) => None,
            };
            found.places.push(Place { path: told.path.clone(), line, how, of: held, outside: false, own });
        }
    }
    Ok(found)
}

impl Found {
    /// What of the files with the name was not looked at.
    pub(crate) fn missing(&self) -> Option<String> {
        let changed = (!self.changed.is_empty()).then(|| format!("changed since indexed and not read: {}", some(&self.changed, 3)));
        let unread = (self.unread > 0).then(|| format!("{} more files have this name and were not read", self.unread));
        Some(changed.into_iter().chain(unread).collect::<Vec<_>>().join("; ")).filter(|missing| !missing.is_empty())
    }
}

/// `2 writes, 5 reads, 1 call` of these places.
fn counted<'a>(places: impl Iterator<Item = &'a Place>) -> String {
    let mut counts: BTreeMap<How, usize> = BTreeMap::new();
    places.for_each(|place| *counts.entry(place.how).or_default() += 1);
    let counts: Vec<String> = counts.into_iter().map(|(how, number)| count(number, how.word())).collect();
    if counts.is_empty() { "not used".to_string() } else { counts.join(", ") }
}

/// The answer about the property `name`, of `owner` if one is given, declared in the file or folder `file` if one is given, and in how many places it is declared. None if there is no such property.
pub(crate) fn listing(db: &Connection, root: &Path, owner: Option<&str>, name: &str, file: Option<&str>) -> rusqlite::Result<Option<(List, usize)>> {
    let found = find(db, root, name, owner)?;
    let within = |path: &str| file.is_none_or(|file| path == file || path.strip_prefix(file.trim_end_matches('/')).is_some_and(|rest| rest.starts_with('/')));
    let mut of: Vec<Vec<&Place>> = vec![Vec::new(); found.declared.len()];
    for place in &found.places {
        for &at in place.of.iter().flatten() {
            // A key of an object literal that declares the property is no use of it, nor of another literal in the same list.
            if place.own.is_none() || !found.declared[at].literal {
                of[at].push(place);
            }
        }
    }
    let asked = |at: usize| within(&found.declared[at].path) && owner.is_none_or(|owner| {
        // A parameter that declares a property is written in the constructor.
        let of = found.declared[at].owner.as_str();
        format!(".{}", of.strip_suffix(".constructor").unwrap_or(of)).ends_with(&format!(".{owner}"))
    });
    let mut declared: Vec<usize> = (0..found.declared.len()).filter(|&at| asked(at) && (!found.declared[at].literal || !of[at].is_empty())).collect();
    // Object literals written for no type, whose property nothing is known to read.
    let loose = (0..found.declared.len()).filter(|&at| asked(at) && found.declared[at].literal && of[at].is_empty() && found.places.iter().any(|place| place.own == Some(at) && place.of.as_ref().is_some_and(|of| of.contains(&at)))).count();
    let unknown: Vec<&Place> = found.places.iter().filter(|place| place.of.is_none() && !place.outside).collect();
    let outside: Vec<&Place> = found.places.iter().filter(|place| place.outside).collect();
    let missing = found.missing();
    let sought = owner.is_some() || file.is_some();
    if declared.is_empty() && (sought || found.places.is_empty()) {
        let summary = format!("property {}: no declaration in the files that were read", full(owner, name));
        return Ok(missing.map(|missing| (List { summary, note: Some(missing), ..List::default() }, 0)));
    }

    let mut parts = vec![format!("property {}", full(owner, name))];
    match declared.len() {
        0 => parts.push("not declared by a type here".to_string()),
        // One place may be of several declarations: the members of a union.
        number => parts.push(format!("declared in {}; {}", count(number, "place"), counted(found.places.iter().filter(|place| place.of.iter().flatten().any(|&at| declared.contains(&at) && (place.own.is_none() || !found.declared[at].literal)))))),
    }
    let mut also = |places: &[&Place], what: &str| parts.extend((!places.is_empty()).then(|| format!("{} {what}", counted(places.iter().copied()))));
    also(&unknown, "of a type that is not known");
    also(&outside, "on library types");
    parts.extend((loose > 0).then(|| format!("{} of object literals written for no type", count(loose, "key"))));
    let mut list = List { summary: parts.join("; "), ..List::default() };
    list.also(missing);

    let mut around = db.prepare_cached(
        "SELECT s.container, s.name FROM symbol s JOIN file f ON f.id = s.file WHERE f.path = ?1 AND s.line <= ?2 AND s.end_line >= ?2 ORDER BY s.line DESC, s.end_line, s.id DESC LIMIT 1",
    )?;
    let mut listed = |places: &[&Place], note: &str| -> rusqlite::Result<Vec<(String, Vec<Item>)>> {
        let mut files: BTreeMap<&str, BTreeMap<usize, BTreeSet<How>>> = BTreeMap::new();
        for place in places {
            files.entry(&place.path).or_default().entry(place.line).or_default().insert(place.how);
        }
        let mut files: Vec<_> = files.into_iter().collect();
        // Files that write it come first.
        files.sort_by_key(|(_, lines)| !lines.values().any(|hows| hows.contains(&How::Write)));
        let mut groups = Vec::new();
        for (path, lines) in files {
            let mut items = Vec::new();
            for (line, hows) in lines {
                let within = around.query_row(params![path, line], |row| Ok(full(row.get::<_, Option<String>>(0)?.as_deref(), &row.get::<_, String>(1)?))).optional()?;
                let hows: Vec<&str> = hows.into_iter().map(How::word).collect();
                items.push(Item { text: format!("{line} {} {}", hows.join(","), within.as_deref().unwrap_or("-")), quote: Some((path.to_string(), line, name.to_string())) });
            }
            groups.push((format!("{path}{note}"), items));
        }
        Ok(groups)
    };
    let line = |at: usize| {
        let Declared { path, line, owner, .. } = &found.declared[at];
        let uses = counted(of[at].iter().copied());
        Item { text: format!("{} {path}:{line}: {uses}", if owner.is_empty() { name.to_string() } else { format!("{owner}.{name}") }), quote: Some((path.clone(), *line, name.to_string())) }
    };
    if declared.len() > FEW {
        declared.sort_by_key(|&at| std::cmp::Reverse(of[at].len()));
        list.groups.push(("declared by; ask for one as `Owner.name` to get its places:".to_string(), declared.iter().map(|&at| line(at)).collect()));
        return Ok(Some((list, declared.len())));
    }
    for at in declared.iter().copied() {
        list.groups.push((String::new(), vec![line(at)]));
        list.groups.extend(listed(&of[at], "")?);
    }
    list.groups.extend(listed(&unknown, " (of a type that is not known)")?);
    if declared.is_empty() {
        list.groups.extend(listed(&outside, " (on library types)")?);
    }
    Ok(Some((list, declared.len())))
}
