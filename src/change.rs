//! Adds or removes a parameter: in a definition, in what overrides or implements it, and in every call the graph confirms.
//!
//! What the graph does not confirm is listed and left alone. Nothing is written if a file differs from what was indexed, or if a file would no longer parse.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    ops::Range,
    path::Path,
    sync::OnceLock,
};

use rusqlite::{Connection, params};
use tree_sitter::{Node, Parser, Query, QueryCursor, StreamingIterator, Tree};

use crate::{
    diff::count,
    hierarchy::{Def, Kin},
    index::{View, each_of, view},
    lang::{self, Grammar, Resolver},
    links::{Callers, full},
    mentions::{self, Given},
    query::{Found, clip, definitions, split_owner, unchanged},
    uses,
};

/// Changed lines written out. More are counted.
const SHOWN: usize = 120;
/// Lines for what was not changed.
const ROOM: usize = 60;
/// Lines for what the text search finds besides.
const MENTIONED: usize = 20;

/// Methods that are called by the name of their class.
const CONSTRUCTORS: [&str; 3] = [lang::PYTHON_CONSTRUCTOR, "__new__", "constructor"];

pub struct Change {
    pub name: String,
    /// Where it is defined: `path`, or `path:line` for one of several there.
    pub file: Option<String>,
    /// Among the parameters a call passes, from 0. None is the last.
    pub position: Option<usize>,
    pub what: What,
}

pub enum What {
    /// The parameter as a definition writes it, and what calls pass for it. Without the latter calls stay as they are.
    Add { parameter: String, argument: Option<String> },
    Remove,
}

// What the rule files say of an entry of a list (`rules/lists/javascript.scm`).
const MARKS: [&str; 10] = ["self", "class", "rest", "optional", "spread", "named", "apart", "unnamed", "untyped", "path"];
const SELF: u16 = 1;
const CLASS: u16 = 1 << 1;
const REST: u16 = 1 << 2;
const OPTIONAL: u16 = 1 << 3;
const SPREAD: u16 = 1 << 4;
const NAMED: u16 = 1 << 5;
const APART: u16 = 1 << 6;
const UNNAMED: u16 = 1 << 7;
const UNTYPED: u16 = 1 << 8;
const PATH: u16 = 1 << 9;

struct Entry {
    at: Range<usize>,
    marks: u16,
    /// Go writes several names before one type.
    names: usize,
}

/// The parameters of a definition or the arguments of a call.
struct List {
    name: Range<usize>,
    /// The line of the name.
    line: usize,
    passed: bool,
    inside: Range<usize>,
    entries: Vec<Entry>,
    marks: u16,
    /// What a method is called on, as written.
    of: Option<Range<usize>>,
    /// Where the scope around it starts. None in languages where definitions of one name are never one function.
    scope: Option<usize>,
}

fn rules(grammar: &'static Grammar) -> &'static Query {
    static RULES: [OnceLock<Query>; 16] = [const { OnceLock::new() }; 16];
    let at = lang::LANGS.iter().flat_map(|lang| lang.grammars).position(|known| std::ptr::eq(known, grammar)).expect("a grammar of the table");
    RULES[at].get_or_init(|| {
        let sources: Vec<&str> = grammar.lists.iter().map(|(_, source)| *source).collect();
        Query::new(&(grammar.language)(), &sources.join("\n")).expect("rule file does not fit the grammar")
    })
}

fn parse(grammar: &'static Grammar, source: &str) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(&(grammar.language)()).ok()?;
    parser.parse(source, None)
}

/// Every list of the file, in the order written, and the strings with code in them. None if it is in no form that is read here: a component file is not the TypeScript it stands for.
fn lists(path: &str, source: &str) -> Option<(Vec<List>, Vec<Range<usize>>)> {
    let grammar = lang::of(path).filter(|_| !lang::is_component(path))?.grammar(path)?;
    let mut tree = parse(grammar, source)?;
    let mut text = None;
    if matches!(lang::of(path)?.imports, lang::Imports::Rust) {
        // Opened macros keep byte positions, written out ones do not.
        let mut parser = Parser::new();
        parser.set_language(&(grammar.language)()).ok()?;
        if let Some(opened) = crate::rust::open_macros(&mut parser, source, &Default::default()).filter(|opened| opened.grown.is_none()) {
            (tree, text) = (opened.tree, Some(opened.text));
        }
    }
    let source = text.as_deref().unwrap_or(source);
    let rules = rules(grammar);
    let names = rules.capture_names();
    let (mut found, mut marks): (Vec<(Node, Node, bool, u16, Option<Range<usize>>)>, HashMap<usize, u16>) = Default::default();
    let (mut texts, mut scopes) = (Vec::new(), Vec::<Range<usize>>::new());
    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(rules, tree.root_node(), source.as_bytes());
    while let Some(one) = matches.next() {
        let (mut name, mut list, mut on, mut of) = (None, None, 0, None);
        for capture in one.captures() {
            match names[capture.index as usize] {
                "name" => name = Some(capture.node),
                "passed" => list = Some((capture.node, true)),
                "taken" => list = Some((capture.node, false)),
                "of" => of = Some(capture.node.byte_range()),
                "text" => texts.push(capture.node.byte_range()),
                "scope" => scopes.push(capture.node.byte_range()),
                other => {
                    if let Some(mark) = MARKS.iter().position(|mark| *mark == other) {
                        on |= 1 << mark;
                        *marks.entry(capture.node.id()).or_default() |= 1 << mark;
                    }
                }
            }
        }
        if let (Some(name), Some((list, passed))) = (name, list) {
            found.push((name, list, passed, on, of));
        }
    }
    let entry = |node: Node| Entry { at: node.byte_range(), marks: marks.get(&node.id()).copied().unwrap_or(0), names: node.children_by_field_name("name", &mut node.walk()).count().max(1) };
    let mut lists: Vec<List> = found
        .into_iter()
        .map(|(name, list, passed, on, of)| List {
            name: name.byte_range(),
            line: name.start_position().row + 1,
            passed,
            inside: list.start_byte() + 1..list.end_byte() - 1,
            entries: list.named_children(&mut list.walk()).filter(|node| !node.is_extra()).map(entry).filter(|entry| entry.marks & APART == 0).collect(),
            marks: on | marks.get(&list.id()).copied().unwrap_or(0),
            of,
            scope: if passed { None } else { scopes.iter().filter(|scope| scope.contains(&name.start_byte())).map(|scope| scope.start).max() },
        })
        .collect();
    lists.sort_by_key(|list| (list.name.start, list.inside.start));
    lists.dedup_by_key(|list| (list.name.start, list.inside.start));
    Some((lists, texts))
}

/// Bytes replaced, and with what.
type Edit = (Range<usize>, String);

impl List {
    /// Entries that no call passes among its arguments.
    fn first(&self) -> usize {
        self.entries.iter().take_while(|entry| entry.marks & (SELF | CLASS) != 0).count()
    }

    /// The entry at `position`, counted from entry `from`: one past the last is where another would go. None if the list is shorter, or the place is between names that share a type.
    fn at(&self, from: usize, position: usize) -> Option<usize> {
        let mut left = position;
        for (at, entry) in self.entries.iter().enumerate().skip(from) {
            if left == 0 {
                return Some(at);
            }
            left = left.checked_sub(entry.names)?;
        }
        (left == 0).then_some(self.entries.len())
    }

    /// The position after all parameters but those that stay last.
    fn last(&self) -> usize {
        self.entries.iter().skip(self.first()).take_while(|entry| entry.marks & REST == 0).map(|entry| entry.names).sum()
    }

    fn insert(&self, source: &str, at: usize, text: &str) -> Edit {
        // An entry on a line of its own gets company in the same way.
        let between = |entry: &Entry| {
            let lead = &source[source[..entry.at.start].rfind('\n').map_or(0, |end| end + 1)..entry.at.start];
            let ends = if source.contains("\r\n") { "\r\n" } else { "\n" };
            if lead.trim().is_empty() && entry.at.start > lead.len() { format!(",{ends}{lead}") } else { ", ".to_string() }
        };
        match (self.entries.get(at), self.entries.last()) {
            (Some(next), _) => (next.at.start..next.at.start, format!("{text}{}", between(next))),
            (None, Some(last)) => (last.at.end..last.at.end, format!("{}{text}", between(last))),
            (None, None) => (self.inside.start..self.inside.start, text.to_string()),
        }
    }

    fn remove(&self, source: &str, at: usize) -> Edit {
        let own = &self.entries[at].at;
        let range = match self.entries.get(at + 1) {
            Some(next) => own.start..next.at.start,
            None if at > 0 => self.entries[at - 1].at.end..own.end,
            None => {
                let rest = &source[own.end..self.inside.end];
                own.start..own.end + if rest.trim_start().starts_with(',') { rest.find(',').map_or(0, |comma| comma + 1) } else { 0 }
            }
        };
        (range, String::new())
    }

    /// `parameter` as this definition has to write it.
    fn written(&self, parameter: &str) -> String {
        let entries = &self.entries[self.first()..];
        if self.marks & UNTYPED != 0 {
            let (name, rest) = parameter.split_once(':').unwrap_or((parameter, ""));
            let value = rest.split_once(" = ").map_or(String::new(), |(_, value)| format!(" = {}", value.trim()));
            return format!("{}{value}", name.trim().trim_end_matches('?'));
        }
        if entries.iter().any(|entry| entry.marks & UNNAMED != 0) {
            return parameter.split_once(char::is_whitespace).map_or(parameter, |(_, of)| of.trim()).to_string();
        }
        parameter.to_string()
    }
}

/// The names of what is written as one parameter, or as several.
fn own_names(parameter: &str, resolver: Option<Resolver>) -> impl Iterator<Item = &str> {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
    parameter.split(',').filter_map(move |one| {
        let one = one.split([':', '=']).next()?;
        let mut words = one.split(|c| !word(c)).filter(|text| !text.is_empty() && *text != "mut");
        // Java writes the type first. A type alone (Go) is no name.
        if resolver == Some(Resolver::Java) { words.last() } else if resolver == Some(Resolver::Go) && !one.trim().contains(' ') && !parameter.contains(',') { None } else { words.next() }
    })
}

/// The name a parameter starts with.
fn named(parameter: &str) -> &str {
    let end = parameter.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).unwrap_or(parameter.len());
    &parameter[..end]
}

/// Places where the text does not parse.
fn faults(node: Node) -> usize {
    if !node.has_error() {
        return 0;
    }
    usize::from(node.is_error() || node.is_missing()) + node.children(&mut node.walk()).map(faults).sum::<usize>()
}

/// A file with its lists, and what changes in it.
struct File {
    path: String,
    source: String,
    lists: Vec<List>,
    texts: Vec<Range<usize>>,
    /// Each with the name it belongs to.
    edits: Vec<(Edit, Range<usize>)>,
}

impl File {
    /// The scope of the definition of `name` on these lines.
    fn scope(&self, line: usize, end: usize, name: &str) -> Option<usize> {
        self.lists.iter().find(|list| !list.passed && (line..=end).contains(&list.line) && self.source[list.name.clone()] == *name)?.scope
    }

    /// `argument` as it can be written at byte `at`: inside a string (`f"{area("x")}"`) with other quotes. None if that takes more than to swap them.
    fn quoted(&self, at: usize, argument: &str) -> Option<String> {
        let around = self.texts.iter().filter(|text| text.contains(&at)).filter_map(|text| {
            let from = &self.source[text.clone()];
            let from = &from[from.find(['"', '\''])?..];
            let own = &from[..1];
            (!from.starts_with(&own.repeat(3))).then_some(own)
        });
        let taken: BTreeSet<&str> = around.collect();
        if !taken.iter().any(|own| argument.contains(own)) {
            return Some(argument.to_string());
        }
        let other = ["\"", "'"].into_iter().find(|other| !taken.contains(other) && !argument.contains(other) && !argument.contains('\\'))?;
        Some(taken.iter().fold(argument.to_string(), |argument, own| argument.replace(own, other)))
    }

    /// How many lines the text at byte `at` moves down.
    fn moved(&self, at: usize) -> isize {
        let lines = |text: &str| text.matches('\n').count() as isize;
        self.edits.iter().filter(|((range, _), _)| range.start <= at).map(|((range, text), _)| lines(text) - lines(&self.source[range.clone()])).sum()
    }

    /// The text after the change, and the lines to show of it.
    fn changed(&mut self) -> (String, Vec<(usize, String)>) {
        // An argument that is taken out takes changes inside it along.
        let gone: Vec<Range<usize>> = self.edits.iter().map(|((range, _), _)| range.clone()).filter(|range| !range.is_empty()).collect();
        self.edits.retain(|((range, _), _)| !gone.iter().any(|gone| gone != range && gone.start <= range.start && range.end <= gone.end));
        self.edits.sort_by_key(|((range, _), _)| (range.start, range.end));
        let (mut text, mut from) = (String::with_capacity(self.source.len() + 32 * self.edits.len()), 0);
        let mut places = Vec::new();
        for ((range, new), name) in &self.edits {
            text.push_str(&self.source[from..range.start]);
            let gone = &self.source[range.clone()];
            places.push((name.start, gone.contains('(').then(|| clip(gone.trim_matches([',', ' ', '\n']))), text.len() + new.len() - new.trim_start_matches([',', ' ', '\t', '\r', '\n']).len()));
            text.push_str(new);
            from = range.end;
        }
        text.push_str(&self.source[from..]);
        let lines: Vec<&str> = text.lines().collect();
        let mut shown: Vec<(usize, String)> = Vec::new();
        for (name, gone, new) in places {
            let line = self.source[..name].matches('\n').count().saturating_add_signed(self.moved(name));
            let beside = text[..new.min(text.len())].matches('\n').count();
            let mut told = clip(lines.get(line).unwrap_or(&""));
            if beside != line {
                told.push_str(&format!(" … {}", clip(lines.get(beside).unwrap_or(&""))));
            }
            // What an argument does when it is run is gone with it.
            if let Some(gone) = gone {
                told.push_str(&format!("   (took out `{gone}`)"));
            }
            if shown.last() != Some(&(line + 1, told.clone())) {
                shown.push((line + 1, told));
            }
        }
        (text, shown)
    }
}

/// The files a change reads, by their number in the index.
struct Files<'a> {
    db: &'a Connection,
    root: &'a Path,
    read: BTreeMap<i64, File>,
}

impl Files<'_> {
    /// The error names a file that is not as it was indexed.
    fn get(&mut self, id: i64) -> rusqlite::Result<Result<&mut File, String>> {
        if !self.read.contains_key(&id) {
            let (path, hash): (String, i64) = self.db.prepare_cached("SELECT path, hash FROM file WHERE id = ?1")?.query_row([id], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let Some(source) = unchanged(self.root, &path, hash) else { return Ok(Err(format!("{path} changed after it was indexed. Nothing was written. Ask again."))) };
            let (lists, texts) = lists(&path, &source).unwrap_or_default();
            self.read.insert(id, File { path, source, lists, texts, edits: Vec::new() });
        }
        Ok(Ok(self.read.get_mut(&id).expect("just read")))
    }
}

/// What was asked for, or why it cannot be done.
type Outcome = Result<String, String>;

/// Makes the change in the worktree at `root` and says what was changed and what was not. The error says why nothing was.
pub fn change(db: &Connection, root: &Path, asked: &Change) -> rusqlite::Result<Outcome> {
    let View::Mine(tx) = view(db, root)? else { return Ok(Err("The index of this worktree is not ready. Nothing was written. Ask again.".to_string())) };
    let mut files = Files { db: &tx, root, read: BTreeMap::new() };
    let found = match chosen(&tx, &mut files, asked)? {
        Ok(found) => found,
        Err(why) => return Ok(Err(why)),
    };
    let found: Vec<&Found> = found.iter().collect();
    let resolver = lang::of(&found[0].2).map(|lang| lang.resolver);
    let (_, name) = split_owner(&asked.name);
    let title = full(found[0].4.as_deref(), name);
    let mut kin = Kin::new(&tx);
    let Some(mut family) = kin.family(&found)? else { return Ok(Err(format!("Too many types may override {title} to know them all. Nothing was written."))) };
    let mut ids: HashSet<i64> = family.defs.iter().map(|def| def.id).collect();
    // Definitions a link may be of as well, by the one of the family it is of.
    let mut others: HashMap<i64, HashSet<i64>> = HashMap::new();
    for def in family.defs.clone() {
        for other in kin.alike(&def)? {
            let file = match files.get(def.file)? {
                Ok(file) => file,
                Err(why) => return Ok(Err(why)),
            };
            let scope = file.scope(def.line, def.end, &def.name);
            if scope.is_some() && scope == file.scope(other.line, other.end, &other.name) {
                if ids.insert(other.id) {
                    family.defs.push(other);
                }
            } else {
                others.entry(def.id).or_default().insert(other.id);
            }
        }
    }
    others.values_mut().for_each(|others| others.retain(|id| !ids.contains(id)));
    // Places that are not changed though they may have to be, each with the reason.
    let mut left: BTreeMap<(String, usize), &str> = BTreeMap::new();

    let mut position = None;
    let (mut takes_self, mut parameter, mut exactly) = (false, String::new(), None);
    let mut taken: HashSet<(i64, usize)> = HashSet::new();
    for def in &family.defs {
        let own = found.iter().any(|row| row.0 == def.id);
        let file = match files.get(def.file)? {
            Ok(file) => file,
            Err(why) => return Ok(Err(why)),
        };
        let at = file.lists.iter().position(|list| !list.passed && (def.line..=def.end).contains(&list.line) && file.source[list.name.clone()] == def.name && !taken.contains(&(def.file, list.name.start)));
        let Some(list) = at.map(|at| &file.lists[at]) else {
            if own {
                return Ok(Err(format!("The parameters of {title} at {}:{} are written in a form this tool does not change. Nothing was written.", def.path, def.line)));
            }
            left.insert((def.path.clone(), def.line), "a definition in a form this tool does not change");
            continue;
        };
        taken.insert((def.file, list.name.start));
        let first = list.first();
        let wanted = *position.get_or_insert_with(|| asked.position.unwrap_or(if matches!(asked.what, What::Remove) { list.last().saturating_sub(1) } else { list.last() }));
        let at = list.at(first, wanted).filter(|&at| matches!(asked.what, What::Add { .. }) || at < list.entries.len() && list.entries[at].names == 1);
        let Some(at) = at else {
            if own {
                return Ok(Err(format!("{title} has {}, so there is no position {wanted} to change by itself. Nothing was written.", count(list.entries[first..].iter().map(|entry| entry.names).sum(), "parameter"))));
            }
            left.insert((def.path.clone(), list.line), "a definition with other parameters");
            continue;
        };
        let edit = match &asked.what {
            What::Add { parameter: new, .. } if list.entries.iter().any(|entry| own_names(&file.source[entry.at.clone()], resolver).any(|name| own_names(new, resolver).any(|new| new == name))) => {
                if own {
                    return Ok(Err(format!("{title} at {}:{} has a parameter of that name already. Nothing was written.", def.path, list.line)));
                }
                left.insert((def.path.clone(), list.line), "a definition that has a parameter of that name already");
                continue;
            }
            What::Add { parameter: new, .. } => {
                let optional = |text: &str| text.contains('=') || text.split(':').next().is_some_and(|name| name.trim_end().ends_with('?'));
                if own && !optional(new) && list.entries[..at].iter().any(|entry| entry.marks & OPTIONAL != 0) {
                    let most: usize = list.entries[first..].iter().take_while(|entry| entry.marks & OPTIONAL == 0).map(|entry| entry.names).sum();
                    return Ok(Err(format!("A parameter that calls must pass cannot follow one they may leave out. Give `position` {most} or lower, or a default value. Nothing was written.")));
                }
                list.insert(&file.source, at, &list.written(new))
            }
            What::Remove => list.remove(&file.source, at),
        };
        if own {
            // Go writes the receiver before the name.
            takes_self = list.entries[..first].iter().any(|entry| entry.marks & SELF != 0) || resolver == Some(Resolver::Go) && def.container.is_some();
            exactly = list.entries.iter().all(|entry| entry.marks & REST == 0).then(|| list.entries[first..].iter().map(|entry| entry.names).sum::<usize>());
            parameter = named(match &asked.what {
                What::Add { parameter, .. } => parameter,
                What::Remove => &file.source[list.entries[at].at.clone()],
            })
            .to_string();
        }
        let name = list.name.clone();
        file.edits.push((edit, name));
    }
    let definitions = files.read.values().map(|file| file.edits.len()).sum::<usize>();
    let position = position.expect("a definition was found");

    let argument = match &asked.what {
        What::Add { argument, .. } => argument.as_deref(),
        What::Remove => Some(""),
    };
    if argument.is_some() {
        let mut callers = Callers::new(&tx)?;
        let sites = callers.of(resolver, &ids.iter().copied().collect::<Vec<_>>())?;
        if !callers.unsorted.is_empty() {
            return Ok(Err("The index is still sorting out calls after the last edits. Nothing was written. Ask again.".to_string()));
        }
        let mut alike: HashMap<i64, i64> = others.iter().flat_map(|(&def, others)| others.iter().map(move |&other| (other, def))).collect();
        alike.extend(ids.iter().map(|&id| (id, id)));
        let mut written = tx.prepare_cached("SELECT id, CASE WHEN length(via) > 1 AND substr(via, 1, 1) = '=' THEN substr(via, 2) ELSE name END FROM call WHERE file = ?1 AND line = ?2 ORDER BY id")?;
        let mut on_line = |file: i64, line: usize| written.query_map(params![file, line], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)))?.collect::<Result<Vec<_>, _>>();
        let mut calls: BTreeMap<i64, (i64, i64, usize)> = sites.iter().map(|site| (site.call, (site.symbol, site.file, site.line))).collect();
        // Of several calls on one line the index may have one.
        let mut crowded = BTreeSet::new();
        for site in &sites {
            let here = on_line(site.file, site.line)?;
            let name = here.iter().find(|(call, _)| *call == site.call).map(|(_, name)| name);
            if here.iter().any(|(call, other)| Some(other) == name && !calls.contains_key(call)) {
                crowded.insert(site.file);
            }
        }
        let places: HashSet<(i64, usize)> = calls.values().map(|(_, file, line)| (*file, *line)).collect();
        for (call, symbol, file, line) in each_of(&tx, crowded.iter())? {
            if let Some(&def) = alike.get(&symbol).filter(|_| places.contains(&(file, line))) {
                calls.entry(call).or_insert((def, file, line));
            }
        }
        let mut confirmed: BTreeMap<(i64, usize), HashSet<i64>> = BTreeMap::new();
        for (call, (symbol, file, line)) in calls {
            if let Some(others) = others.get(&symbol).filter(|others| !others.is_empty()) {
                let chosen = match resolver {
                    Some(Resolver::Java) => kin.overload(call)?,
                    _ => tx.prepare_cached("SELECT target FROM call WHERE id = ?1")?.query_row([call], |row| row.get(0))?,
                };
                match chosen {
                    Some(chosen) if others.contains(&chosen) => continue,
                    Some(_) => {}
                    None => {
                        let path = tx.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([file], |row| row.get(0))?;
                        left.insert((path, line), "a call that may be of another definition with that name there");
                        continue;
                    }
                }
            }
            confirmed.entry((file, line)).or_default().insert(call);
        }
        let holders: HashSet<&str> = family.defs.iter().filter_map(|def| def.container.as_deref()).collect();
        for ((id, line), calls) in confirmed {
            let rows = on_line(id, line)?;
            let names: BTreeSet<&str> = rows.iter().filter(|(call, _)| calls.contains(call)).map(|(_, name)| name.as_str()).collect();
            let file = match files.get(id)? {
                Ok(file) => file,
                Err(why) => return Ok(Err(why)),
            };
            for name in names {
                let here: Vec<&List> = file.lists.iter().filter(|list| list.passed && list.line == line && file.source[list.name.clone()].trim_start_matches('#') == name.trim_start_matches('#')).collect();
                // Both are in the order of the names.
                let of: Vec<bool> = rows.iter().filter(|(_, other)| other == name).map(|(call, _)| calls.contains(call)).collect();
                let all = of.iter().all(|own| *own);
                let mut skip = |why| {
                    left.insert((file.path.clone(), line), why);
                };
                if here.is_empty() {
                    skip("a call in a form this tool does not change");
                    continue;
                }
                if !all && here.len() != of.len() {
                    skip("only some of the calls on this line are of it");
                    continue;
                }
                let mut edits = Vec::new();
                for (_, list) in here.into_iter().enumerate().filter(|(at, _)| all || of[*at]) {
                    // `Shape::area(&circle)`, `Shape.area(circle)` and `(*Shape).Area(circle)` pass what the method is called on.
                    let of = list.of.clone().map(|of| &file.source[of]).map(|of| of.strip_prefix("(*").and_then(|of| of.strip_suffix(')')).unwrap_or(of));
                    let typed = of.is_some_and(|of| holders.contains(of.rsplit('.').next().unwrap_or_default()));
                    // Go names variables and fields like their types. One more argument than there are parameters tells.
                    let more = resolver != Some(Resolver::Go) || exactly.is_some_and(|taken| list.entries.len() == taken + 1);
                    let explicit = takes_self && (list.marks & PATH != 0 || typed && more);
                    let Some(argument) = argument.map(|argument| file.quoted(list.name.start, argument)).unwrap_or_default() else {
                        skip("a call inside a string with the quotes of the argument");
                        continue;
                    };
                    match passed(list, &file.source, position + usize::from(explicit), Some(&*argument).filter(|text| !text.is_empty()), &parameter, resolver) {
                        Ok(edit) => edits.extend(edit.map(|edit| (edit, list.name.clone()))),
                        Err(why) => skip(why),
                    }
                }
                file.edits.extend(edits);
            }
        }
    }
    let calls = files.read.values().map(|file| file.edits.len()).sum::<usize>() - definitions;

    let mut given = Given { methods: ids, ..Given::default() };
    let (mut texts, mut told, mut shown) = (Vec::new(), Vec::new(), 0);
    let mut read: Vec<File> = std::mem::take(&mut files.read).into_values().filter(|file| !file.edits.is_empty()).collect();
    read.sort_by(|a, b| a.path.cmp(&b.path));
    for file in &mut read {
        let grammar = lang::of(&file.path).and_then(|lang| lang.grammar(&file.path)).expect("an indexed file");
        let (text, lines) = file.changed();
        let broken = |source: &str| parse(grammar, source).map_or(usize::MAX, |tree| faults(tree.root_node()));
        if broken(&text) > broken(&file.source) {
            let (line, code) = lines.first().cloned().unwrap_or_default();
            return Ok(Err(format!("{} would no longer parse, with `{code}` on line {line}. Nothing was written.", file.path)));
        }
        given.printed.extend(file.edits.iter().map(|(_, name)| (file.path.clone(), file.source[..name.start].matches('\n').count() + 1)));
        if shown < SHOWN {
            told.push(file.path.clone());
            told.extend(lines.iter().take(SHOWN - shown).map(|(line, code)| format!("  {line}| {code}")));
        }
        shown += lines.len();
        texts.push(text);
    }
    // `audit` where `"audit"` was meant. A name in capitals (`None`) may come with the language.
    if let Some(name) = argument.filter(|name| *name != parameter && name.starts_with(|letter: char| letter.is_lowercase() || letter == '_') && read.iter().all(|file| word(&file.source, name).is_none())) {
        let written = read.iter().zip(&texts).any(|(file, text)| {
            let tree = lang::of(&file.path).and_then(|lang| lang.grammar(&file.path)).and_then(|grammar| parse(grammar, text));
            tree.zip(word(text, name)).is_some_and(|(tree, at)| tree.root_node().descendant_for_byte_range(at, at + name.len()).is_some_and(|node| node.kind() == "identifier"))
        });
        if written && !tx.prepare_cached("SELECT 1 FROM symbol WHERE name = ?1")?.exists([name])? {
            return Ok(Err(format!("`{name}` would be passed as a name, and neither these files nor the index have one. Text needs its quotes in `argument`: `\"{name}\"`. Nothing was written.")));
        }
    }
    if shown > SHOWN {
        told.push(format!("{} more, changed in the same way (`git diff` has them)", shown - SHOWN));
    }

    if let Some(uses) = uses::of(&tx, name, &found)? {
        given.counted.extend(uses.split(true));
        left.extend(uses.split(false).map(|place| (place, "passed on, not called")));
    }
    // Read before anything is written: the index knows the lines as they are now.
    let moved = |path: &str, line: usize| {
        let Some(file) = read.iter().find(|file| file.path == path) else { return line };
        let start = file.source.split_inclusive('\n').take(line - 1).map(str::len).sum::<usize>();
        line.saturating_add_signed(file.moved(start.saturating_sub(1)))
    };
    let mut open = Vec::new();
    for (at, (path, line)) in left.keys().enumerate() {
        let text = if at < ROOM { fs::read_to_string(root.join(path)).unwrap_or_default() } else { String::new() };
        open.push(format!("  {path}:{} | {}   ({})", moved(path, *line), clip(text.lines().nth(line - 1).unwrap_or_default()), left[&(path.clone(), *line)]));
    }
    given.printed.extend(left.into_keys());
    let mut lines = vec![format!("changed {} and {} of {title} in {}, worktree {}", count(definitions, "definition"), count(calls, "call"), count(read.len(), "file"), root.display())];
    lines.append(&mut told);
    if matches!(asked.what, What::Remove) {
        lines.push("what the bodies did with the parameter is not changed".to_string());
    }
    if !open.is_empty() {
        lines.push(format!("not changed, {} to look at:", count(open.len(), "place")));
        lines.extend(open.iter().take(ROOM).cloned());
        lines.extend((open.len() > ROOM).then(|| format!("  {} more", open.len() - ROOM)));
    }
    lines.extend(family.also.iter().map(|(own, other)| format!("{own} implements {other} too, which is not changed")));
    if !family.outside.is_empty() {
        lines.push(format!("{title} may be one of {}, not in the index, which would have to stay as it is", family.outside.iter().cloned().collect::<Vec<_>>().join(", ")));
    }
    let note = mentions::note(&tx, root, name, &found, &given, MENTIONED, &moved)?;
    if let Some(file) = read.iter().find(|file| fs::read_to_string(root.join(&file.path)).ok().as_ref() != Some(&file.source)) {
        return Ok(Err(format!("{} was changed just now. Nothing was written. Ask again.", file.path)));
    }
    for (file, text) in read.iter().zip(&texts) {
        if let Err(error) = fs::write(root.join(&file.path), text) {
            return Ok(Err(format!("{} cannot be written: {error}. `git diff` shows what was written before it.", file.path)));
        }
    }
    // Without a search nothing is known of lines that are no use in the graph.
    let Some((searched, _, unlinked, may)) = note else { return Ok(Ok(lines.join("\n"))) };
    let mentioned = searched.len() > 1;
    lines.extend(searched);
    let rest = open.len() + unlinked + family.also.len() + family.outside.len() + may.len();
    lines.push(match rest {
        0 => format!(
            "complete: the definition, every override and {} changed{}",
            if argument.is_some() { "every call are" } else { "no call is" },
            if mentioned { ". The lines just above only name it: edit one only if it writes out the parameters" } else { "" }
        ),
        _ => format!("all changed but {}: look at those only", some_left(open.len(), unlinked, family.also.len() + family.outside.len(), may)),
    });
    Ok(Ok(lines.join("\n")))
}

/// What is left to look at.
fn some_left(open: usize, unlinked: usize, others: usize, may: Vec<String>) -> String {
    let parts = [(open, format!("the {} not changed", count(open, "place"))), (unlinked, format!("the {} not linked, if any is of it", count(unlinked, "call"))), (others, "the types named above".to_string())];
    parts.into_iter().filter_map(|(number, told)| (number > 0).then_some(told)).chain(may).collect::<Vec<_>>().join(", ")
}

/// The change of one call. None if it does not pass what is taken out.
fn passed(list: &List, source: &str, position: usize, argument: Option<&str>, parameter: &str, resolver: Option<Resolver>) -> Result<Option<Edit>, &'static str> {
    let before = &list.entries[..position.min(list.entries.len())];
    let by_name = || list.entries.iter().position(|entry| entry.marks & NAMED != 0 && named(&source[entry.at.clone()]) == parameter && source[entry.at.start + parameter.len()..].trim_start().starts_with('='));
    let spread = before.iter().any(|entry| entry.marks & SPREAD != 0);
    // Only Python passes arguments by name.
    let python = resolver == Some(Resolver::Python);
    let Some(argument) = argument else {
        return match by_name() {
            Some(at) => Ok(Some(list.remove(source, at))),
            None if spread => Err("a call that passes a list of arguments"),
            None => Ok((position < list.entries.len() && list.entries[position].marks & NAMED == 0).then(|| list.remove(source, position))),
        };
    };
    if python && (spread || before.len() < position || before.iter().any(|entry| entry.marks & NAMED != 0)) {
        // One given by name may stand anywhere before `**`.
        let at = list.entries.iter().position(|entry| entry.marks & NAMED != 0).unwrap_or(list.entries.len());
        return Ok(Some(list.insert(source, at, &format!("{parameter}={argument}"))));
    }
    if spread {
        return Err("a call that passes a list of arguments");
    }
    if before.len() < position {
        return Err("a call that leaves out arguments before this one");
    }
    Ok(Some(list.insert(source, position, argument)))
}

/// Where `name` stands as a word of its own.
fn word(text: &str, name: &str) -> Option<usize> {
    let joins = |letter: char| letter.is_alphanumeric() || letter == '_';
    text.match_indices(name).map(|(at, _)| at).find(|&at| !text[..at].ends_with(joins) && !text[at + name.len()..].starts_with(joins))
}

/// The definitions of the one function or method that is asked for: overloads are several.
fn chosen(db: &Connection, files: &mut Files, asked: &Change) -> rusqlite::Result<Result<Vec<Found>, String>> {
    let (file, line) = match asked.file.as_deref().and_then(|file| file.rsplit_once(':')).and_then(|(file, line)| Some((file, line.parse::<usize>().ok()?))) {
        Some((file, line)) => (Some(file), Some(line)),
        None => (asked.file.as_deref(), None),
    };
    let named = definitions(db, &asked.name, file)?;
    // Overloads in TypeScript and Python are one function. Functions of one name in two blocks are not.
    let mut scopes: HashMap<i64, usize> = HashMap::new();
    for row in named.iter().filter(|row| matches!(row.3.as_str(), "function" | "method")) {
        let file = match files.get(row.1)? {
            Ok(file) => file,
            Err(why) => return Ok(Err(why)),
        };
        scopes.extend(file.scope(row.6, row.7, split_owner(&asked.name).1).map(|scope| (row.0, scope)));
    }
    let one = |a: &Found, b: &Found| a.0 == b.0 || a.1 == b.1 && a.4 == b.4 && scopes.get(&a.0).is_some_and(|scope| scopes.get(&b.0) == Some(scope));
    if CONSTRUCTORS.contains(&split_owner(&asked.name).1) {
        return Ok(Err("This tool changes functions and methods, no constructors: calls name the class. Nothing was written.".to_string()));
    }
    let around = named.iter().filter(|row| line.is_none_or(|line| (row.6..=row.7).contains(&line)));
    let mut found: Vec<&Found> = around.filter(|row| matches!(row.3.as_str(), "function" | "method" | "variable" | "constant")).collect();
    if found.is_empty() {
        return Ok(Err(match named.first() {
            Some(row) if line.is_none() => format!("{} is a {}. This tool changes functions and methods, no constructors. Nothing was written.", asked.name, row.3),
            _ => format!("The index has no function or method {}{}. Nothing was written.", asked.name, asked.file.as_ref().map_or(String::new(), |file| format!(" at {file}"))),
        }));
    }
    if line.is_some() && let Some(&inner) = found.iter().max_by_key(|row| row.6) {
        found = named.iter().filter(|row| one(row, inner)).collect();
    }
    if found.iter().any(|row| !one(row, found[0])) {
        let all: Vec<Found> = found.iter().map(|&row| row.clone()).collect();
        let tops: HashSet<i64> = Kin::new(db).tops(&all)?.into_iter().map(|row| row.0).collect();
        let top: Vec<&Found> = found.iter().copied().filter(|row| tops.contains(&row.0)).collect();
        if top.is_empty() || top.iter().any(|row| !one(row, top[0])) {
            let places: Vec<String> = found.iter().take(ROOM).map(|row| format!("  {}:{} {}", row.2, row.6, full(row.4.as_deref(), split_owner(&asked.name).1))).collect();
            return Ok(Err(format!("{} is defined in {} places. Nothing was written. Choose one: `file` with its line (`path:line`):\n{}", asked.name, found.len(), places.join("\n"))));
        }
        found = top;
    }
    Ok(Ok(found.into_iter().cloned().collect()))
}

/// A method with those above it, and all that override or implement one of them.
pub(crate) struct Family {
    pub defs: Vec<Def>,
    /// Some implement a method of another family too: that one and its own.
    pub also: Vec<(String, String)>,
    /// Ancestors the index has not, which may have the method.
    pub outside: BTreeSet<String>,
}
