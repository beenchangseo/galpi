//! Rust: calls of macros the same file writes with `macro_rules!`, written out in place.
//!
//! What such a call makes stands in the file itself, so it is read as ordinary code: the items of `impl_ids!(A, B);`, the values its arguments are used as.
//! `rust_shared.rs` gives the macros of other files of the repository. Of a few well-known crates, `rules/rust-macros.txt` says what their macros make. Any other macro stays closed. So does a call whose arguments fit no rule, or whose text does not parse where it stands.
//!
//! The text written out has other lines than the file. `Grown` keeps where each part came from: what was given to the macro keeps its place, and what the macro's rule writes has the lines of the call.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use tree_sitter::{InputEdit, Node, Parser, Point, Tree};

use crate::rust_shared::{called, Macros};

const LISTED: &str = include_str!("../rules/rust-macros.txt");

/// Macros that call macros are written out in turns.
// shortcut: a macro that eats its arguments one by one stays closed after this many steps; raise it when one matters.
const TURNS: usize = 8;
/// A text that grows beyond this is given up: a macro may call itself without end.
const LARGEST: usize = 4 << 20;

/// Where a part of the text comes from.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Origin {
    /// This byte of the file.
    File(usize),
    /// The rule of a macro called on these lines (first, last).
    Rule(usize, usize),
}

/// A file's text with macro calls written out.
#[derive(Default)]
pub(crate) struct Grown {
    pub(crate) text: String,
    /// Where each part starts, and its origin.
    parts: Vec<(usize, Origin)>,
    /// Of each line of the text, whether a macro's rule wrote part of it, and the first and last line in the file of what else is in it.
    lines: Vec<(bool, Option<(usize, usize)>)>,
    /// Where each line of the file starts.
    starts: Vec<usize>,
}

impl Grown {
    fn origin(&self, at: usize) -> Origin {
        let (start, origin) = self.parts[self.parts.partition_point(|(start, _)| *start <= at) - 1];
        match origin {
            Origin::File(from) => Origin::File(from + (at - start)),
            rule => rule,
        }
    }

    /// Where the file writes what stands at this byte. None if a macro's rule writes it.
    pub(crate) fn written(&self, at: usize) -> Option<usize> {
        match self.origin(at) {
            Origin::File(from) => Some(from),
            Origin::Rule(..) => None,
        }
    }

    /// The line in the file of what stands at this byte.
    pub(crate) fn line(&self, at: usize) -> Option<usize> {
        self.written(at).map(|from| line_at(&self.starts, from))
    }

    /// The lines in the file of a definition, by where its name stands and its lines in the text. One whose name a macro's rule writes has the lines of the call.
    pub(crate) fn lines(&self, name: usize, first: usize, last: usize) -> (usize, usize) {
        let own = match self.origin(name) {
            Origin::File(from) => line_at(&self.starts, from),
            Origin::Rule(first, last) => return (first, last),
        };
        let inside = &self.lines[first - 1..last];
        let from = match inside[0] {
            (false, Some((line, _))) => line.min(own),
            _ => own,
        };
        let to = match inside[inside.len() - 1] {
            (false, Some((_, line))) => line,
            _ => inside.iter().filter_map(|(_, written)| written.map(|(_, line)| line)).max().unwrap_or(own),
        };
        (from, to.max(own))
    }

    /// Finds `lines`.
    fn number(mut self, starts: Vec<usize>) -> Self {
        let mut lines = vec![(false, None)];
        for (nth, &(start, origin)) in self.parts.iter().enumerate() {
            let end = self.parts.get(nth + 1).map_or(self.text.len(), |(next, _)| *next);
            let mut at = 0;
            for (row, of) in self.text[start..end].split('\n').enumerate() {
                if row > 0 {
                    lines.push((false, None));
                }
                if let Some((ruled, written)) = lines.last_mut().filter(|_| !of.trim().is_empty()) {
                    match origin {
                        Origin::Rule(..) => *ruled = true,
                        Origin::File(from) => {
                            let own = line_at(&starts, from + at);
                            *written = Some(written.map_or((own, own), |(first, last): (usize, usize)| (first.min(own), last.max(own))));
                        }
                    }
                }
                at += of.len() + 1;
            }
        }
        (self.lines, self.starts) = (lines, starts);
        self
    }
}

fn line_at(starts: &[usize], at: usize) -> usize {
    starts.partition_point(|&start| start <= at)
}

/// The rules of the macros of other files, by the path they are called with.
type Others<'t> = HashMap<&'t str, Option<Vec<Rule<'t>>>>;

/// A macro `LISTED` describes.
struct Listed {
    /// `bitflags::bitflags`
    path: String,
    name: &'static str,
    rules: Option<Vec<Rule<'static>>>,
}

impl Listed {
    fn standard(&self) -> bool {
        self.path.starts_with("std::")
    }
}

/// The macros of `LISTED` this file may call: it writes the path of one, or the name of one of the standard library.
fn listed(text: &str) -> impl Iterator<Item = &'static Listed> {
    static READ: LazyLock<Vec<Listed>> = LazyLock::new(|| {
        let mut parser = Parser::new();
        parser.set_language(&tree_sitter_rust::LANGUAGE.into()).expect("the grammar fits the library");
        // Kept for good, like the table read from it.
        let tree: &'static Tree = Box::leak(Box::new(parser.parse(LISTED, None).expect("no time limit is set")));
        let named = |node: Node| node.child_by_field_name("name").map_or("", |name| &LISTED[name.byte_range()]);
        let modules = children(tree.root_node()).into_iter().filter(|node| node.kind() == "mod_item");
        modules
            .flat_map(|module| {
                let macros = module.child_by_field_name("body").map(children).unwrap_or_default().into_iter().filter(|node| node.kind() == "macro_definition");
                macros.map(|one| Listed { path: format!("{}::{}", named(module), named(one)), name: named(one), rules: rules(one, LISTED) }).collect::<Vec<_>>()
            })
            .collect()
    });
    // `matches` asks for a guard. Looking for that first saves walking the tree of most files.
    let guarded = |name: &str| {
        text.match_indices(name).filter_map(|(at, _)| text[at + name.len()..].strip_prefix("!(")).any(|rest| {
            let mut depth = 1;
            let end = rest.find(|c| {
                depth += i32::from(c == '(') - i32::from(c == ')');
                depth == 0
            });
            rest[..end.unwrap_or(0)].contains(" if ")
        })
    };
    READ.iter().filter(move |one| match one.name {
        "matches" => guarded(one.name),
        name if one.standard() => text.contains(name),
        _ => text.contains(&one.path),
    })
}

/// The names macros defined in this file are called by there. `use _ids as ids;` gives one another name. Those of `LISTED` that it uses count as defined.
pub(crate) fn defined(text: &str) -> HashSet<&str> {
    let word = |from: usize| text[from..].trim_start().split(|c: char| !(c.is_alphanumeric() || c == '_')).next().unwrap_or("");
    let mut names: HashSet<&str> = text.match_indices("macro_rules!").map(|(at, sign)| word(at + sign.len())).collect();
    if !names.is_empty() {
        let given: Vec<&str> = text.match_indices("use ").filter(|(at, sign)| names.contains(word(at + sign.len()))).filter_map(|(at, _)| Some(word(at + text[at..].find(" as ")? + 4))).collect();
        names.extend(given);
    }
    names.extend(listed(text).map(|one| one.name));
    names
}

/// Writes out the calls of macros `text` defines. None if there are none. `tree` is its syntax tree; the returned tree is that of the new text.
/// `given` holds those of other files.
pub(crate) fn write_out(parser: &mut Parser, text: &str, tree: &Tree, given: &Macros) -> Option<(Grown, Tree)> {
    let given: Others = given.iter().map(|(path, of)| (path.as_str(), children(of.tree.root_node()).into_iter().find(|node| node.kind() == "macro_definition").and_then(|node| rules(node, &of.text)))).collect();
    let starts: Vec<usize> = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1)).collect();
    let first = Grown { text: text.to_string(), parts: vec![(0, Origin::File(0))], ..Grown::default() };
    let mut names = defined(text);
    names.extend(given.keys().map(|path| path.rsplit("::").next().unwrap_or(path)));
    let (mut done, mut more) = turn(parser, &first, tree, &starts, &given, &names)?;
    for _ in 1..TURNS {
        let Some(next) = more.then(|| turn(parser, &done.0, &done.1, &starts, &given, &names)).flatten() else { break };
        (done, more) = next;
    }
    Some((done.0.number(starts), done.1))
}

/// Writes out every call that stands open in `old`. None if there is none left. Says too whether what was written may hold others, of the macros `names`.
fn turn(parser: &mut Parser, old: &Grown, tree: &Tree, starts: &[usize], given: &Others, names: &HashSet<&str>) -> Option<((Grown, Tree), bool)> {
    let mut read = HashMap::new();
    let mut made: Vec<Made> = calls(tree, &old.text, given)
        .into_iter()
        .filter_map(|call| match call.rules {
            Ok(node) => call.made(read.entry(node.id()).or_insert_with(|| rules(node, &old.text)), old, starts),
            Err(rules) => call.made(rules, old, starts),
        })
        .collect();
    // A text that does not parse can spoil what follows it, so this repeats until all that is left parses.
    for _ in 0..3 {
        if made.is_empty() {
            return None;
        }
        let mut out = Grown::default();
        let mut at = 0;
        for one in &mut made {
            copy(&mut out, old, at, one.node.start_byte());
            let from = out.text.len();
            out.parts.extend(one.grown.parts.iter().map(|(start, origin)| (start + from, *origin)));
            out.text.push_str(&one.grown.text);
            one.span = (from, out.text.len());
            at = one.node.end_byte();
        }
        copy(&mut out, old, at, old.text.len());
        if out.text.len() > LARGEST {
            return None;
        }
        // Told what changed, the parser reads only that again. From the last on, so that what is before keeps its place.
        let mut edited = tree.clone();
        for one in made.iter().rev() {
            let (text, start) = (&one.grown.text, one.node.start_position());
            let last = text.rfind('\n').map(|at| at + 1);
            let end = Point { row: start.row + text.matches('\n').count(), column: text.len() - last.unwrap_or(0) + if last.is_some() { 0 } else { start.column } };
            edited.edit(&InputEdit {
                start_byte: one.node.start_byte(),
                old_end_byte: one.node.end_byte(),
                new_end_byte: one.node.start_byte() + text.len(),
                start_position: start,
                old_end_position: one.node.end_position(),
                new_end_position: end,
            });
        }
        let tree = parser.parse(&out.text, Some(&edited))?;
        let errors = errors(&tree);
        let before = made.len();
        made.retain(|one| errors.get(errors.partition_point(|(_, end)| *end < one.span.0)).is_none_or(|(start, _)| *start > one.span.1));
        if made.len() == before {
            let more = made.iter().any(|one| one.grown.text.contains("macro_rules!") || called(&one.grown.text).any(|path| names.contains(path.rsplit("::").next().unwrap_or(path))));
            return Some(((out, tree), more));
        }
    }
    None
}

/// Where the text does not parse, in order.
fn errors(tree: &Tree) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut cursor = tree.walk();
    loop {
        let node = cursor.node();
        if node.is_error() || node.is_missing() {
            out.push((node.start_byte(), node.end_byte()));
        } else if node.has_error() && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return out;
            }
        }
    }
}

/// Adds `old[start..end]` with its origins.
fn copy(out: &mut Grown, old: &Grown, start: usize, end: usize) {
    if start == end {
        return;
    }
    let to = out.text.len();
    out.parts.push((to, old.origin(start)));
    let after = old.parts.partition_point(|(at, _)| *at <= start);
    out.parts.extend(old.parts[after..].iter().take_while(|(at, _)| *at < end).map(|(at, origin)| (to + at - start, *origin)));
    out.text.push_str(&old.text[start..end]);
}

/// A macro call to write out.
struct Call<'t> {
    node: Node<'t>,
    /// Where the block around it ends.
    until: usize,
    /// Where the attributes and comments in front of it start.
    top: usize,
    given: Node<'t>,
    /// The macro's definition in the file, or else its rules.
    rules: Result<Node<'t>, &'t Option<Vec<Rule<'t>>>>,
    /// It stands among items, or else in the code of a function.
    item: bool,
    /// It is part of an expression.
    value: bool,
    /// The `#[cfg]`s in front of it, which hold for everything it makes.
    cfg: String,
}

/// What a call makes.
struct Made<'t> {
    node: Node<'t>,
    grown: Grown,
    /// Where it stands in the new text.
    span: (usize, usize),
}

/// The calls whose macro is defined before them in the block or module around, or used there by a `use`, in order.
fn calls<'t>(tree: &'t Tree, text: &'t str, others: &'t Others<'t>) -> Vec<Call<'t>> {
    struct Rules<'t> {
        name: &'t str,
        node: Node<'t>,
        until: usize,
        /// Its `#[cfg]`s hold in the build that is read. None if that is open.
        holds: Option<bool>,
    }
    let of = |node: Node<'t>| node.utf8_text(text.as_bytes()).unwrap_or("");
    let (mut rules, mut names, mut found): (Vec<Rules>, Vec<(&str, &str, Node)>, Vec<(Node, Node, Node, usize)>) = (Vec::new(), Vec::new(), Vec::new());
    let mut cursor = tree.walk();
    let mut above: Vec<Node> = Vec::new();
    let mut down = true;
    loop {
        let node = cursor.node();
        let kind = if down { node.kind() } else { "" };
        match (kind, above.last()) {
            ("macro_definition", Some(around)) if !node.has_error() => {
                if let Some(name) = node.child_by_field_name("name") {
                    let cfgs = cfgs(node, text);
                    let holds = cfgs.iter().map(|cfg| crate::rust::cfg_holds(cfg)).fold(Some(true), |all, one| if all == Some(false) || one == Some(false) { Some(false) } else { all.and(one) });
                    rules.push(Rules { name: of(name), node, until: around.end_byte(), holds });
                }
            }
            // `ids!(A);` at the top of a file reads as a statement.
            ("macro_invocation", Some(around)) if !node.has_error() => match above[..] {
                [.., outer, statement] if statement.kind() == "expression_statement" && outer.kind() == "source_file" => found.push((node, statement, outer, outer.end_byte())),
                [.., outer, statement] if statement.kind() == "expression_statement" => found.push((node, node, statement, outer.end_byte())),
                _ => found.push((node, node, *around, around.end_byte())),
            },
            // `use ids;` and `use _ids as ids;` give the whole module the macro by that name, before its definition too.
            ("use_declaration", Some(around)) => {
                let named = node.child_by_field_name("argument").into_iter().flat_map(|one| if one.kind() == "use_list" { children(one) } else { vec![one] });
                names.extend(named.filter(|one| matches!(one.kind(), "identifier" | "scoped_identifier" | "use_as_clause")).map(|one| {
                    let (by, path) = match one.kind() {
                        "use_as_clause" => (one.child_by_field_name("alias"), one.child_by_field_name("path")),
                        _ => (one.child_by_field_name("name"), None),
                    };
                    (of(by.unwrap_or(one)), of(path.unwrap_or(one)), *around)
                }));
            }
            _ => {}
        }
        if down && !matches!(kind, "macro_definition" | "macro_invocation" | "token_tree" | "attribute_item" | "use_declaration") && cursor.goto_first_child() {
            above.push(node);
            continue;
        }
        if cursor.goto_next_sibling() {
            down = true;
            continue;
        }
        if !cursor.goto_parent() {
            break;
        }
        above.pop();
        down = false;
    }
    let listed: Vec<&Listed> = listed(text).collect();
    if rules.is_empty() && listed.is_empty() && others.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (node, whole, around, until) in found {
        let Some(path) = node.child_by_field_name("macro") else { continue };
        let Some(given) = node.named_children(&mut node.walk()).find(|child| child.kind() == "token_tree") else { continue };
        let start = node.start_byte();
        let seen = |name: &str| -> Vec<&Rules> { rules.iter().filter(|one| one.name == name && one.node.end_byte() <= start && start < one.until && one.holds != Some(false)).collect() };
        let name = of(path);
        let mut known = seen(name);
        let mut used: Vec<(&str, Node)> = names.iter().filter(|(given, _, around)| *given == name && (around.start_byte()..around.end_byte()).contains(&start)).map(|(_, path, around)| (*path, *around)).collect();
        if !used.is_empty() {
            let module = std::iter::successors(node.parent(), |up| up.parent()).find(|up| up.kind() == "declaration_list" && up.parent().is_some_and(|up| up.kind() == "mod_item")).map_or(0, |module| module.start_byte());
            used.retain(|(_, around)| module <= around.start_byte());
        }
        let used: Vec<&str> = used.into_iter().map(|(path, _)| path).collect();
        if known.is_empty() {
            known = used.iter().flat_map(|path| rules.iter().filter(|one| one.name == *path && one.holds != Some(false))).collect();
        }
        // The last one written counts, unless features choose between them.
        let rules = match known[..] {
            [only] => Ok(only.node),
            [.., last] if last.holds == Some(true) => Ok(last.node),
            [] => match others.get(name).or_else(|| listed.iter().find(|one| one.path == name || used.contains(&one.path.as_str()) || one.standard() && one.name == name).map(|one| &one.rules)) {
                Some(rules) => Err(rules),
                None => continue,
            },
            _ => continue,
        };
        let item = matches!(around.kind(), "source_file" | "declaration_list");
        let statement = matches!(around.kind(), "expression_statement" | "block");
        let field = |name: &str| around.child_by_field_name(name).is_some_and(|child| child.id() == node.id());
        // A macro that writes a type, a pattern or what is called.
        if !item && !statement && (field("function") || around.kind().ends_with("_type") || around.kind().ends_with("_pattern") || around.kind() == "type_arguments" || field("type") || field("return_type") || field("pattern") || field("trait")) {
            continue;
        }
        let cfg = if item { cfgs(whole, text).into_iter().map(|cfg| format!("#[cfg({cfg})] ")).collect() } else { String::new() };
        out.push(Call { node, until, top: top(whole, text), given, rules, item, value: !item && !statement, cfg });
    }
    out
}

/// Where an item starts with its attributes and the comments right above it.
fn top(node: Node, text: &str) -> usize {
    let mut top = node.start_byte();
    for before in std::iter::successors(node.prev_sibling(), |before| before.prev_sibling()) {
        let of = &text[before.byte_range()];
        let near = text[before.end_byte()..top].matches('\n').count() + usize::from(of.ends_with('\n')) < 2;
        match before.kind() {
            "attribute_item" => {}
            "line_comment" | "block_comment" if near || of.starts_with("///") => {}
            _ => break,
        }
        top = before.start_byte();
    }
    top
}

/// The conditions of the `#[cfg]`s in front of an item.
pub(crate) fn cfgs<'t>(node: Node<'t>, text: &'t str) -> Vec<&'t str> {
    std::iter::successors(node.prev_sibling(), |before| before.prev_sibling())
        .take_while(|before| matches!(before.kind(), "attribute_item" | "line_comment" | "block_comment"))
        .filter_map(|before| before.utf8_text(text.as_bytes()).ok()?.strip_prefix("#[cfg(")?.trim_end().strip_suffix(")]"))
        .collect()
}

/// A token given to a macro, or a group of them.
struct Token {
    start: usize,
    end: usize,
    literal: bool,
    inside: Option<Vec<Token>>,
}

fn tokens(group: Node) -> Vec<Token> {
    let mut out = Vec::new();
    for node in within(group).into_iter().filter(|node| !node.is_extra()) {
        let (start, end) = (node.start_byte(), node.end_byte());
        // `>>` may close two lists of type arguments.
        if node.kind() == ">>" {
            out.extend([(start, start + 1), (start + 1, end)].map(|(start, end)| Token { start, end, literal: false, inside: None }));
            continue;
        }
        out.push(Token { start, end, literal: node.kind().ends_with("_literal"), inside: (node.kind() == "token_tree").then(|| tokens(node)) });
    }
    out
}

/// A part of what a rule asks for.
enum Asked<'t> {
    Word(&'t str),
    /// Delimiter and what is inside.
    Group(&'t str, Vec<Asked<'t>>),
    /// `$name:kind`
    Part(&'t str, &'t str),
    /// `$(..)`, what stands between two of them, and whether it comes at most once.
    Many(Vec<Asked<'t>>, &'t str, bool),
}

/// What stands between the repetitions of `$(..),*`, and its last sign.
fn repeated<'t>(node: Node<'t>, text: &'t str) -> Option<(Vec<Node<'t>>, &'t str, &'t str)> {
    let all = children(node);
    let close = all.iter().rposition(|child| child.kind() == ")")?;
    let sign = all.last()?;
    let between = text[all[close].end_byte()..sign.start_byte()].trim();
    Some((all.get(2..close)?.iter().filter(|child| !child.is_extra()).copied().collect(), between, &text[sign.byte_range()]))
}

fn asked<'t>(nodes: impl IntoIterator<Item = Node<'t>>, text: &'t str) -> Option<Vec<Asked<'t>>> {
    let mut out = Vec::new();
    for node in nodes.into_iter().filter(|node| !node.is_extra()) {
        let of = &text[node.byte_range()];
        match node.kind() {
            "token_tree_pattern" => out.push(Asked::Group(&of[..1], asked(within(node), text)?)),
            "token_repetition_pattern" => {
                let (inside, between, sign) = repeated(node, text)?;
                out.push(Asked::Many(asked(inside, text)?, between, sign == "?"));
            }
            "token_binding_pattern" => out.push(Asked::Part(text[node.child_by_field_name("name")?.byte_range()].strip_prefix('$')?, &text[node.child_by_field_name("type")?.byte_range()])),
            "metavariable" => return None,
            ">>" => out.extend([Asked::Word(&of[..1]), Asked::Word(&of[1..])]),
            _ => out.push(Asked::Word(of)),
        }
    }
    Some(out)
}

/// The nodes between the delimiters of a group.
fn within(group: Node) -> Vec<Node> {
    let all = children(group);
    all.get(1..all.len().saturating_sub(1)).unwrap_or_default().to_vec()
}

pub(crate) fn children(node: Node) -> Vec<Node> {
    node.children(&mut node.walk()).collect()
}

/// What a name of a rule stands for: a piece of the text and its kind, or one per repetition.
#[derive(Clone)]
enum Bound<'t> {
    One(usize, usize, &'t str, bool),
    Many(Vec<Bound<'t>>),
}

type Names<'t> = HashMap<&'t str, Bound<'t>>;

/// The names a rule binds.
fn binds<'t>(asked: &[Asked<'t>], out: &mut Vec<&'t str>) {
    for one in asked {
        match one {
            Asked::Part(name, _) => out.push(name),
            Asked::Group(_, inside) | Asked::Many(inside, ..) => binds(inside, out),
            Asked::Word(_) => {}
        }
    }
}

/// Reads `asked` from the start of `given`. Returns how many tokens it took.
fn read<'t>(asked: &[Asked<'t>], given: &[Token], text: &str, names: &mut Names<'t>) -> Option<usize> {
    let mut at = 0;
    for one in asked {
        match one {
            Asked::Word(word) => {
                given.get(at).filter(|token| token.inside.is_none() && text[token.start..token.end] == **word)?;
                at += 1;
            }
            Asked::Group(open, inside) => {
                let token = given.get(at)?;
                let tokens = token.inside.as_ref().filter(|_| text[token.start..].starts_with(open))?;
                if read(inside, tokens, text, names)? != tokens.len() {
                    return None;
                }
                at += 1;
            }
            Asked::Part(name, kind) => {
                let took = taken(kind, &given[at..], text)?;
                let (start, end) = if took == 0 { (0, 0) } else { (given[at].start, given[at + took - 1].end) };
                names.insert(name, Bound::One(start, end, kind, took > 1));
                at += took;
            }
            Asked::Many(inside, between, once) => {
                let mut bound = Vec::new();
                binds(inside, &mut bound);
                let mut all: Vec<Vec<Bound>> = bound.iter().map(|_| Vec::new()).collect();
                let mut times = 0;
                while at < given.len() {
                    let mut from = at;
                    if times > 0 && !between.is_empty() {
                        let next = &given[at];
                        if next.inside.is_some() || text[next.start..next.end] != **between {
                            break;
                        }
                        from += 1;
                    }
                    let mut inner = Names::new();
                    let Some(took) = read(inside, &given[from..], text, &mut inner).filter(|took| *took > 0) else { break };
                    for (name, all) in bound.iter().zip(&mut all) {
                        all.push(inner.remove(name)?);
                    }
                    at = from + took;
                    times += 1;
                    if *once {
                        break;
                    }
                }
                names.extend(bound.into_iter().zip(all.into_iter().map(Bound::Many)));
            }
        }
    }
    Some(at)
}

/// Words that start no expression.
const NO_VALUE: &[&str] = &["fn", "struct", "enum", "trait", "type", "mod", "use", "impl", "let", "pub", "where", "as", "else", "in", "mut", "ref", "extern", "dyn", "=>", ",", ";", "=", ".", ":", "?", "@", ")", "]", "}", ">", "+", "/", "%", "^", "==", "!=", ">=", "<=", "->", "_"];

/// Words a value follows.
const BEFORE_VALUE: &[&str] = &["move", "return", "async", "in", "match", "if", "else", "while", "for", "let", "mut", "ref", "unsafe", "loop", "break", "const", "as", "dyn", "impl"];

/// How many tokens a part of this kind takes from the start of `given`. None if it cannot start there.
fn taken(kind: &str, given: &[Token], text: &str) -> Option<usize> {
    let word = |at: usize| given.get(at).map_or("", |token| if token.inside.is_some() { &text[token.start..token.start + 1] } else { &text[token.start..token.end] });
    let wordy = |of: &str| of.starts_with(|c: char| c.is_alphabetic() || c == '_');
    let first = word(0);
    if first.is_empty() {
        return (kind == "vis").then_some(0);
    }
    match kind {
        "tt" => Some(if first == "'" && wordy(word(1)) { 2 } else { 1 }),
        "ident" => (wordy(first) && first != "_" && !given[0].literal).then_some(1),
        "lifetime" => (first == "'").then_some(2),
        "literal" => {
            let minus = usize::from(first == "-");
            given.get(minus).is_some_and(|token| token.literal).then_some(minus + 1)
        }
        "block" => (first == "{").then_some(1),
        "vis" => Some(match first {
            "pub" => {
                let narrowed = given.get(1).and_then(|token| token.inside.as_ref()).and_then(|inside| inside.first()).is_some_and(|token| matches!(&text[token.start..token.end], "crate" | "self" | "super" | "in"));
                1 + usize::from(word(1) == "(" && narrowed)
            }
            _ => 0,
        }),
        "meta" => {
            let path = (0..).take_while(|&at| wordy(word(at)) || word(at) == "::").count();
            match word(path) {
                _ if path == 0 => None,
                "(" | "[" | "{" => Some(path + 1),
                "=" => Some(given.len()),
                _ => Some(path),
            }
        }
        "item" => {
            let mut at = 0;
            while word(at) == "#" {
                at += 2;
            }
            let head = (at..).map(word).find(|word| !matches!(*word, "pub" | "(" | "unsafe" | "async" | "default"))?;
            let ends = matches!(head, "static" | "type" | "use") || head == "const" && !(at..at + 6).any(|at| word(at) == "fn");
            if !wordy(head) || NO_ITEM.contains(&head) {
                return None;
            }
            (at..given.len()).find(|&at| word(at) == ";" || !ends && word(at) == "{").map(|at| at + 1)
        }
        "ty" | "path" => {
            if NO_VALUE.contains(&first) && !matches!(first, "fn" | "impl" | "dyn" | "extern" | "?" | "_") || given[0].literal || first == "{" {
                return None;
            }
            let (mut at, mut depth, mut whole) = (0, 0i32, false);
            while at < given.len() {
                let of = word(at);
                if depth == 0 && (matches!(of, "," | "=>" | ";" | "=" | ":" | "|" | ">" | "as" | "where" | "{") || whole && (of == "[" || wordy(of))) {
                    break;
                }
                depth += i32::from(of == "<") - i32::from(of == ">");
                let lifetime = at > 0 && word(at - 1) == "'";
                whole = !lifetime && (matches!(of, ">" | "(" | "[" | "!") || wordy(of) && !matches!(of, "dyn" | "impl" | "mut" | "const" | "for" | "fn" | "unsafe" | "extern"));
                at += 1;
            }
            (at > 0).then_some(at)
        }
        "pat" | "pat_param" => {
            let ends = |of: &str| matches!(of, "=>" | "," | "=" | "if" | "in") || kind == "pat_param" && of == "|";
            let took = (0..given.len()).find(|&at| ends(word(at))).unwrap_or(given.len());
            (took > 0).then_some(took)
        }
        "expr" | "expr_2021" | "stmt" => {
            if kind != "stmt" && NO_VALUE.contains(&first) {
                return None;
            }
            let mut at = 0;
            while at < given.len() {
                let of = word(at);
                if matches!(of, "," | ";" | "=>") {
                    break;
                }
                let before = at.checked_sub(1).map_or("", word);
                // Whether what stands before is a whole value, so that a sign here joins it and another word ends the expression.
                let starts = at == 0 || !(wordy(before) && !BEFORE_VALUE.contains(&before) || matches!(before, "(" | "[" | "{" | ">" | "?") || given[at - 1].literal);
                if !starts && kind != "stmt" && before != ">" && (wordy(of) && !matches!(of, "as" | "else" | "in") || given[at].literal) {
                    break;
                }
                if of == "|" && starts {
                    // The commas between a closure's parameters are part of it.
                    at = (at + 1..given.len()).find(|&at| word(at) == "|")?;
                } else if of == "<" && (starts || before == "::") {
                    let mut depth = 0i32;
                    at = (at..given.len()).find(|&at| {
                        depth += i32::from(word(at) == "<") - i32::from(word(at) == ">");
                        depth <= 0
                    })?;
                }
                at += 1;
            }
            (at > 0).then_some(at)
        }
        _ => None,
    }
}

const NO_ITEM: &[&str] = &["let", "if", "match", "for", "while", "loop", "return", "self", "Self", "move"];

/// One rule of a macro.
struct Rule<'t> {
    asked: Vec<Asked<'t>>,
    writes: Vec<Written<'t>>,
    /// The names it writes that may be variables: no field, function, macro or path.
    names: Vec<&'t str>,
    /// It binds variables outside of any block of its own.
    binds: bool,
}

/// A part of the text a rule writes, and the space before it.
struct Written<'t> {
    gap: &'static str,
    part: Part<'t>,
}

enum Part<'t> {
    Word(&'t str),
    /// `$name`
    Given(&'t str),
    /// `$(..)`, what stands between two of them, and the names used inside.
    Many(Vec<Written<'t>>, &'t str, Vec<&'t str>),
    /// The code of a function that calls nothing by a name given, and the names used inside.
    Code(Vec<Written<'t>>, Vec<&'t str>),
}

/// The rules of a macro. None if one of them holds what is not read here.
fn rules<'t>(definition: Node<'t>, text: &'t str) -> Option<Vec<Rule<'t>>> {
    let all = children(definition).into_iter().filter(|child| child.kind() == "macro_rule");
    all.map(|rule| {
        let (left, right) = (rule.child_by_field_name("left")?, within(rule.child_by_field_name("right")?));
        let mut names = Vec::new();
        plain(&right, text, &mut names);
        Some(Rule { asked: asked(within(left), text)?, writes: written(&right, text)?, names, binds: binds_variable(&right) })
    })
    .collect()
}

fn written<'t>(nodes: &[Node<'t>], text: &'t str) -> Option<Vec<Written<'t>>> {
    let mut out: Vec<Written> = Vec::new();
    let (mut end, mut gap, mut function) = (nodes.first().map_or(0, |node| node.start_byte()), "", false);
    for (at, node) in nodes.iter().enumerate() {
        gap = match &text[end..node.start_byte()] {
            space if space.contains('\n') => "\n",
            space if !space.is_empty() && gap.is_empty() => " ",
            _ => gap,
        };
        end = node.end_byte();
        let of = &text[node.byte_range()];
        let part = match node.kind() {
            "line_comment" | "block_comment" => {
                gap = "\n";
                continue;
            }
            "token_tree" if of.starts_with('{') && std::mem::take(&mut function) && !calls_given(&within(*node), text) => {
                let mut used = Vec::new();
                metavariables(&[*node], text, &mut used);
                Part::Code(written(&children(*node), text)?, used)
            }
            "token_tree" => {
                let mut inside = written(&children(*node), text)?.into_iter();
                out.extend(inside.next().map(|open| Written { gap, ..open }).into_iter().chain(inside));
                gap = "";
                continue;
            }
            "token_repetition" => {
                let (inside, between, _) = repeated(*node, text)?;
                let mut used = Vec::new();
                metavariables(&inside, text, &mut used);
                Part::Many(written(&inside, text)?, between, used)
            }
            "metavariable" if of == "$crate" => Part::Word("crate"),
            "metavariable" => Part::Given(of.strip_prefix('$')?),
            _ if of == "$" => return None,
            _ => Part::Word(of),
        };
        function = of == "fn" && nodes.get(at + 1).is_some_and(|next| next.kind() != "token_tree") || function && of != ";";
        out.push(Written { gap, part });
        gap = "";
    }
    Some(out)
}

/// Whether a rule calls what it is given: `$name(..)`.
fn calls_given(nodes: &[Node], text: &str) -> bool {
    nodes.iter().enumerate().any(|(at, node)| match node.kind() {
        "metavariable" | "token_repetition" if nodes.get(at + 1).is_some_and(|next| text[next.byte_range()].starts_with(['(', ':', '<', '!'])) => true,
        "token_tree" | "token_repetition" => calls_given(&children(*node), text),
        _ => false,
    })
}

fn binds_variable(nodes: &[Node]) -> bool {
    nodes.iter().any(|node| node.kind() == "let" || node.kind() == "token_repetition" && binds_variable(&children(*node)))
}

/// The names written here that may be variables.
fn plain<'t>(nodes: &[Node<'t>], text: &'t str, out: &mut Vec<&'t str>) {
    for (at, node) in nodes.iter().enumerate() {
        let near = |at: Option<usize>| at.and_then(|at| nodes.get(at)).map_or("", |node| if node.child_count() > 0 { &text[node.start_byte()..node.start_byte() + 1] } else { &text[node.byte_range()] });
        let of = &text[node.byte_range()];
        if node.child_count() > 0 {
            plain(&children(*node), text, out);
        } else if node.kind() == "identifier" && of.starts_with(|c: char| c.is_lowercase() || c == '_') && !matches!(near(at.checked_sub(1)), "." | "::" | "'") && !matches!(near(Some(at + 1)), "(" | "!" | "::") && !BEFORE_VALUE.contains(&of) {
            out.push(of);
        }
    }
}

impl<'t> Call<'t> {
    /// What the call makes. None if its arguments fit no rule or the rule writes what is not read here.
    fn made(&self, rules: &Option<Vec<Rule>>, old: &Grown, starts: &[usize]) -> Option<Made<'t>> {
        let text = old.text.as_str();
        let given = tokens(self.given);
        for rule in rules.as_ref()? {
            let mut names = Names::new();
            if read(&rule.asked, &given, text, &mut names) != Some(given.len()) {
                continue;
            }
            if !self.item && self.shadows(rule, text, &given) {
                return None;
            }
            // A call that a rule wrote has the lines of the outermost one.
            let from = match old.origin(self.node.start_byte()) {
                Origin::File(start) => Origin::Rule(line_at(starts, old.written(self.top).unwrap_or(start)), line_at(starts, old.written(self.node.end_byte() - 1).unwrap_or(start))),
                rule => rule,
            };
            let mut writer = Writer { old, rule: from, out: Grown::default(), gap: "", copied: None, tall: false, depth: 0, cfg: &self.cfg, fresh: false, used: HashSet::new() };
            if self.value {
                writer.word("(");
            }
            writer.all(&rule.writes, &names.iter().map(|(name, bound)| (*name, bound)).collect())?;
            if self.value {
                writer.word(")");
            }
            return Some(Made { node: self.node, grown: writer.out, span: (0, 0) });
        }
        None
    }

    /// Whether the rule writes a name that the arguments write too, or the code after a variable of the rule. In Rust these are two names; written out they would be one.
    fn shadows(&self, rule: &Rule, text: &str, given: &[Token]) -> bool {
        fn words<'t>(tokens: &[Token], text: &'t str, out: &mut HashSet<&'t str>) {
            for (at, token) in tokens.iter().enumerate() {
                match &token.inside {
                    Some(inside) => words(inside, text, out),
                    None if at > 0 && matches!(&text[tokens[at - 1].start..tokens[at - 1].end], "." | "::" | "'") => {}
                    None => drop(out.insert(&text[token.start..token.end])),
                }
            }
        }
        if rule.names.is_empty() {
            return false;
        }
        let mut names = HashSet::new();
        words(given, text, &mut names);
        if rule.binds {
            names.extend(text[self.node.end_byte()..self.until].split(|c: char| !c.is_alphanumeric() && c != '_'));
        }
        rule.names.iter().any(|name| names.contains(name))
    }
}

struct Writer<'a> {
    old: &'a Grown,
    rule: Origin,
    out: Grown,
    /// The space due before the next token.
    gap: &'static str,
    /// Where the piece of `old` ends that was written last. The next one keeps the space between them.
    copied: Option<usize>,
    /// The last line holds the end of a piece of several lines.
    tall: bool,
    depth: usize,
    cfg: &'a str,
    /// The next token starts another item of the call.
    fresh: bool,
    /// Pieces with functions already written.
    used: HashSet<(usize, usize)>,
}

impl Writer<'_> {
    fn all(&mut self, parts: &[Written], names: &HashMap<&str, &Bound>) -> Option<()> {
        let text = self.old.text.as_str();
        for Written { gap, part } in parts {
            if self.gap.is_empty() || *gap == "\n" {
                self.gap = gap;
            }
            match part {
                Part::Word(word) => self.word(word),
                // Calls the rule writes are no call sites, so code without any of its own is left out.
                Part::Code(_, used) if !used.iter().any(|name| names.get(name).is_some_and(|bound| holds_call(bound, self.old))) => ["{", "}"].iter().for_each(|word| self.word(word)),
                Part::Code(inside, _) => self.all(inside, names)?,
                Part::Many(inside, between, used) => {
                    let many: Vec<(&str, &Vec<Bound>)> = used.iter().filter_map(|name| if let Some(Bound::Many(all)) = names.get(name) { Some((*name, all)) } else { None }).collect();
                    let times = many.first()?.1.len();
                    if many.iter().any(|(_, all)| all.len() != times) {
                        return None;
                    }
                    let functions = Self::functions(&many, text);
                    if functions.is_some_and(|span| self.used.contains(&span)) {
                        continue;
                    }
                    let mut inner = names.clone();
                    for nth in 0..times {
                        if nth > 0 && !between.is_empty() {
                            self.word(between);
                        }
                        self.gap = if self.gap.is_empty() { " " } else { self.gap };
                        inner.extend(many.iter().map(|(name, all)| (*name, &all[nth])));
                        self.all(inside, &inner)?;
                    }
                    self.used.extend(functions);
                }
                Part::Given(name) => match names.get(name)? {
                    Bound::One(start, end, ..) if start == end => {}
                    Bound::One(start, end, kind, several) => {
                        let functions = holds_function(&text[*start..*end]).then_some((*start, *end));
                        if functions.is_some_and(|span| self.used.contains(&span)) {
                            continue;
                        }
                        // An expression given to a macro stays one: `$e.f()` with `a + b`.
                        let wrapped = *several && kind.starts_with("expr");
                        if wrapped {
                            self.word("(");
                        }
                        self.piece(*start, *end);
                        if wrapped {
                            self.word(")");
                        }
                        self.used.extend(functions);
                    }
                    Bound::Many(_) => return None,
                },
            }
        }
        Some(())
    }

    /// The piece these repetitions give, if it holds functions. A macro that repeats tests for each of its settings gives the same ones each time; they are written once.
    fn functions(many: &[(&str, &Vec<Bound>)], text: &str) -> Option<(usize, usize)> {
        fn ends(of: &Bound, span: &mut (usize, usize)) {
            match of {
                Bound::One(start, end, ..) if start < end => *span = (span.0.min(*start), span.1.max(*end)),
                Bound::One(..) => {}
                Bound::Many(all) => all.iter().for_each(|of| ends(of, span)),
            }
        }
        let mut span = (usize::MAX, 0);
        many.iter().flat_map(|(_, all)| all.iter()).for_each(|of| ends(of, &mut span));
        (span.0 < span.1 && holds_function(&text[span.0..span.1])).then_some(span)
    }

    fn before(&mut self, word: &str) {
        let first = word.chars().next().unwrap_or(' ');
        if self.fresh && self.depth == 0 && !self.cfg.is_empty() && (first.is_alphabetic() || matches!(first, '#' | '_')) {
            self.fresh = false;
            let cfg = self.cfg;
            self.gap = "\n";
            self.word(cfg);
        }
        let wordy = |c: char| c.is_alphanumeric() || c == '_';
        if self.gap.is_empty() && wordy(first) && self.out.text.ends_with(wordy) {
            self.gap = " ";
        }
    }

    fn after(&mut self, word: &str) {
        match word {
            "{" | "(" | "[" => self.depth += 1,
            "}" | ")" | "]" => self.depth = self.depth.saturating_sub(1),
            _ => {}
        }
        self.fresh = self.depth == 0 && word.ends_with(['}', ';']);
        // Each definition gets its own line: some are found by it.
        self.gap = if word.ends_with(['{', '}', ';']) { "\n" } else { "" };
    }

    fn ruled(&mut self, text: &str) {
        if self.out.parts.last().is_none_or(|(_, origin)| *origin != self.rule) {
            self.out.parts.push((self.out.text.len(), self.rule));
        }
        self.out.text.push_str(text);
    }

    /// Writes a token of the rule.
    fn word(&mut self, word: &str) {
        self.before(word);
        if self.tall {
            self.gap = "\n";
            self.tall = false;
        }
        self.ruled(self.gap);
        self.ruled(word);
        self.copied = None;
        self.after(word);
    }

    /// Writes a piece of what was given.
    fn piece(&mut self, start: usize, end: usize) {
        let text = self.old.text.as_str();
        self.before(&text[start..end]);
        let from = match self.copied {
            Some(before) if before <= start && blank(&text[before..start]) => before,
            _ => {
                self.ruled(if text[start..end].contains('\n') { "\n" } else { self.gap });
                start
            }
        };
        copy(&mut self.out, self.old, from, end);
        self.tall |= text[from..end].contains('\n');
        self.copied = Some(end);
        self.after(&text[start..end]);
    }
}

/// Whether nothing but space and comments is written here.
fn blank(text: &str) -> bool {
    let mut rest = text.trim_start();
    while !rest.is_empty() {
        let end = if rest.starts_with("//") { rest.find('\n') } else if rest.starts_with("/*") { rest.find("*/").map(|at| at + 2) } else { return false };
        rest = end.map_or("", |end| rest[end..].trim_start());
    }
    true
}

/// Whether what a name stands for may hold a call that the file writes.
fn holds_call(bound: &Bound, old: &Grown) -> bool {
    match bound {
        Bound::One(start, end, ..) => old.text[*start..*end].match_indices(['(', '!']).any(|(at, _)| old.written(start + at).is_some()),
        Bound::Many(all) => all.iter().any(|bound| holds_call(bound, old)),
    }
}

/// Whether the piece writes a function with a name.
fn holds_function(text: &str) -> bool {
    text.match_indices("fn ").any(|(at, _)| !text[..at].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
}

/// The names used in the rule's text.
fn metavariables<'t>(nodes: &[Node], text: &'t str, out: &mut Vec<&'t str>) {
    for node in nodes {
        match node.kind() {
            "metavariable" => out.push(&text[node.start_byte() + 1..node.end_byte()]),
            "token_tree" | "token_repetition" => metavariables(&children(*node), text, out),
            _ => {}
        }
    }
}
