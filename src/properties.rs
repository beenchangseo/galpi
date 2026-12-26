//! Properties, fields and enum members of TypeScript and JavaScript: where one of a name is declared, where it is written and where it is read.
//!
//! Nothing is stored for them. A question reads the files that have the name again, all of them: `ts_read.rs` numbers the declarations of the name in the rows it writes and says what each place is a property of, and `ts_types.rs` finds the
//! declaration by the type of that. Rows of other files come from the index, so only files that are as they were indexed are read.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use rusqlite::{Connection, OptionalExtension, params};
use tree_sitter::{Node, Parser};

use crate::{
    components,
    diff::{count, some},
    lang::{self, Resolver},
    links::full,
    list::{Item, List},
    query::unchanged,
    ts_read,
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

fn read(parsers: &mut HashMap<*const lang::Grammar, Parser>, file: i64, path: &str, text: &str, name: &str) -> Option<Read> {
    let grammar = lang::of(path)?.grammar(path)?;
    let parser = parsers.entry(grammar).or_insert_with(|| {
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
    let files: usize = db.prepare_cached(&format!("SELECT COUNT(*) FROM file WHERE {}", lang::sql_like("path", Resolver::Oxc)))?.query_row([], |row| row.get(0))?;
    Ok((1..=5000).contains(&files))
}

/// Every declaration and use of the property `name`. If there are too many files with it, those that have the name `owner` too are read first.
pub fn find(db: &Connection, root: &Path, name: &str, owner: Option<&str>) -> rusqlite::Result<Found> {
    let mut found = Found::default();
    let files: Vec<(i64, String, i64)> = db
        .prepare_cached(&format!("SELECT id, path, hash FROM file WHERE {} ORDER BY path", lang::sql_like("path", Resolver::Oxc)))?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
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
    let next = AtomicUsize::new(0);
    let mut reads: Vec<(usize, Read)> = std::thread::scope(|scope| {
        let look = || {
            let (mut parsers, mut reads) = (HashMap::new(), Vec::new());
            while let Some((at, text)) = texts.get(next.fetch_add(1, Ordering::Relaxed)) {
                let (id, path, _) = &files[*at];
                reads.extend(read(&mut parsers, *id, path, text.as_deref().unwrap_or_default(), name).map(|read| (*at, read)));
            }
            reads
        };
        // Deep code is read by functions that call themselves.
        let threads: Vec<_> = (0..threads).map(|_| std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(scope, look).expect("a thread can start")).collect();
        threads.into_iter().flat_map(|thread| thread.join().expect("no step panics")).collect()
    });
    reads.sort_unstable_by_key(|(at, _)| *at);

    let (mut again, mut rest, mut first) = (Vec::new(), Vec::new(), HashMap::new());
    for (_, read) in reads {
        first.insert(read.again.file, found.declared.len());
        found.declared.extend(read.declared);
        rest.push((read.again.file, read.path, read.places));
        again.push(read.again);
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
