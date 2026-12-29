//! Rust language support: AST enrichment (nested `use`/`pub use`, `mod`/`#[path]`, raw `r#` identifiers,
//! macro-argument call sites, `impl`/`trait`/`Self`/UFCS wiring) and `Cargo.toml` workspace/module-tree resolution.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    hash::{DefaultHasher, Hash, Hasher},
};

use toml_edit::{DocumentMut, Item, TableLike};
use tree_sitter::{Node, Parser, Tree};

use crate::{
    extract::{Binding, Call, Export, Facts, Import, Typed},
    lang::{RUST_BUILD, RUST_EXT, RUST_LIB, RUST_MAIN, RUST_MAIN_FILE, RUST_MOD},
    rust_macros::Grown,
    rust_shared::Macros,
    uses::{Ancestor, Kind},
};

/// Drops a Rust raw identifier prefix (`r#match` -> `match`).
pub(crate) fn strip_raw(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// Macro names whose argument token trees are literals, cfg predicates, or file-inclusion syntax rather than runtime calls.
const SKIP_MACROS: &[&str] = &[
    "stringify",
    "cfg",
    "include",
    "include_str",
    "include_bytes",
    "env",
    "option_env",
    "concat",
    "column",
    "line",
    "file",
    "module_path",
    "compile_error",
];

/// Keywords or sigils directly before `ident(...)` inside a macro token tree that mean it is not a call site (contract 4).
const NOT_CALL_BEFORE: &[&str] = &[
    "fn", "struct", "enum", "trait", "type", "mod", "use", "macro", "macro_rules", "impl", "let", "const", "static", "pub", "for", "where", "crate", "extern", "#", "$",
];

/// Common wrapper/smart-pointer/collection types whose element or deref target is their first type argument.
const UNWRAP_METHODS: &[&str] = &["unwrap", "expect", "as_ref", "as_mut", "deref", "deref_mut", "borrow", "borrow_mut", "clone", "to_owned", "into_inner", "lock", "read", "write"];
const ITER_METHODS: &[&str] = &["iter", "iter_mut", "into_iter"];
/// Methods of `Option`, `Result`, `bool` and iterators whose value is (or yields) what the function they are given returns.
// shortcut: known by name only. A repository type whose own `and_then` or `find_map` gives something else than its closure does would link wrong; read the receiver's type when one turns up.
const RESULT_OF_CLOSURE: &[&str] = &["and_then", "filter_map", "find_map", "map_while", "then"];
const CLOSURE_ELEM_METHODS: &[&str] = &["map", "filter", "filter_map", "flat_map", "for_each", "any", "all", "find", "find_map", "position", "inspect", "partition", "take_while", "skip_while"];

/// Macros whose first argument is an expression and the rest a pattern. Only the expression is opened; the pattern is blanked out, since a pattern holds no call sites.
const PATTERN_MACROS: &[&str] = &["matches", "assert_matches", "debug_assert_matches"];

/// Macros whose argument is code to be written somewhere else, so what it calls is not known here.
const QUOTE_MACROS: &[&str] = &["quote", "quote_spanned", "parse_quote", "parse_quote_spanned"];

/// One macro call `open_macros` opens: where its path starts, its `!`, where it ends, its opening delimiter, the line and name of the macro, and the bytes blanked out (a pattern).
#[derive(Clone)]
struct Closed {
    start: usize,
    bang: usize,
    end: usize,
    open: u8,
    line: usize,
    name: String,
    blank: Option<(usize, usize)>,
}

/// A file as the rules read it.
pub(crate) struct Opened {
    pub(crate) text: String,
    pub(crate) tree: Tree,
    /// The (line, name) of each opened `name!(..)`, whose own call `keep_calls` removes (a macro call is not a call site).
    pub(crate) names: Vec<(usize, String)>,
    /// The text after macros of this file were written out (`rust_macros.rs`). None if there were none.
    pub(crate) grown: Option<Grown>,
}

/// The source with macro calls opened, so the rules read what they hold as ordinary code.
/// - Calls of macros the file defines itself or another file gives are written out (`rust_macros::write_out`). All else only replaces bytes with spaces, so lines and byte positions stay.
/// - Item-level macros whose braced body is items (`cfg_rt! { pub fn spawn() {} }`) open first (`open_item_macros`): their items are read where the macro stands.
/// - Expression-position macros (`assert_eq!(a.f(), 1)` becomes `assert_eq (a.f(), 1)`, `vec![x.g()]` becomes `     [x.g()]`). Macros inside macro arguments (`assert!(matches!(..))`) open with the outer one.
///   `name! { x.f() }` becomes a block. A macro whose opened text does not parse as one call, array or block (a pattern, a DSL) is left as written, and `scan_token_tree` reads its arguments as before.
/// None if the source does not parse.
pub(crate) fn open_macros(parser: &mut Parser, source: &str, given: &Macros) -> Option<Opened> {
    let mut own = crate::rust_macros::defined(source);
    own.extend(given.keys().map(|path| path.rsplit("::").next().unwrap_or(path)));
    let tree = parser.parse(source, None)?;
    let (mut text, mut original) = open_item_macros(parser, source.to_string(), tree, &own);
    let mut grown = None;
    if !own.is_empty() {
        if let Some((written, tree)) = crate::rust_macros::write_out(parser, &text, &original, given) {
            (text, original) = (written.text.clone(), tree);
            grown = Some(written);
        }
        // Macros it holds, and those of its own that could not be written out.
        (text, original) = open_item_macros(parser, text, original, &HashSet::new());
    }
    let mut candidates = macros_to_open(&original, &text);
    let ranges = |m: &Closed| [Some((if m.open == b'(' { m.bang } else { m.start }, m.bang + 1)), m.blank].into_iter().flatten();
    // Keep a macro only if the opened text is one call (`name (..)`), array (`[..]`) or block node spanning it without errors.
    let parsed = |tree: &Tree, m: &Closed| {
        let from = if m.open == b'(' { m.start } else { m.bang + 1 + text[m.bang + 1..].find(m.open as char).unwrap_or(0) };
        let kind = match m.open {
            b'(' => "call_expression",
            b'[' => "array_expression",
            _ => "block",
        };
        let node = tree.root_node().descendant_for_byte_range(from, m.end).filter(|node| node.start_byte() == from && node.end_byte() == m.end && !node.has_error() && node.kind() == kind);
        // An item declared in the block would be taken for one of the whole function.
        node.is_some_and(|node| kind != "block" || !node.named_children(&mut node.walk()).any(|child| child.kind().ends_with("_item")))
    };
    // Dropping a macro that did not parse can change how others parse, so this repeats until all left parse.
    for _ in 0..3 {
        if candidates.is_empty() {
            break;
        }
        let (opened, edited) = blanked(&text, &original, candidates.iter().flat_map(ranges))?;
        let tree = parser.parse(&opened, Some(&edited))?;
        let before = candidates.len();
        candidates.retain(|m| parsed(&tree, m));
        if candidates.len() == before {
            let names = candidates.into_iter().filter(|m| m.open == b'(').map(|m| (m.line, m.name)).collect();
            return Some(Opened { text: opened, tree, names, grown });
        }
    }
    Some(Opened { text, tree: original, names: Vec::new(), grown })
}

/// `source` with the byte ranges replaced by spaces (line feeds kept), and `tree` told of each as an edit of equal length, so a parse given it reads again only around them.
/// None if the result is not text (a range cut a character).
fn blanked(source: &str, tree: &Tree, ranges: impl Iterator<Item = (usize, usize)>) -> Option<(String, Tree)> {
    let line_starts: Vec<usize> = std::iter::once(0).chain(source.match_indices('\n').map(|(at, _)| at + 1)).collect();
    let point = |at: usize| {
        let row = line_starts.partition_point(|&start| start <= at) - 1;
        tree_sitter::Point { row, column: at - line_starts[row] }
    };
    let (mut bytes, mut edited) = (source.as_bytes().to_vec(), tree.clone());
    for (from, to) in ranges {
        bytes[from..to].iter_mut().filter(|b| **b != b'\n').for_each(|b| *b = b' ');
        edited.edit(&tree_sitter::InputEdit { start_byte: from, old_end_byte: to, new_end_byte: to, start_position: point(from), old_end_position: point(to), new_end_position: point(to) });
    }
    Some((String::from_utf8(bytes).ok()?, edited))
}

/// Opens item-level macro calls whose braced body is items (tokio's `cfg_rt! { .. }` and `feature! { .. }`, `pin_project! { struct .. }`): the path, `!` and the two braces become spaces,
/// so the items stand where the macro stood, at the top of the file, a `mod` or an `impl`/`trait` body, and are read as definitions there.
/// A macro is opened only if its items then parse there without errors (`bitflags!`, `lazy_static!` and DSL bodies stay as written; `handle_item_macro` reads them as before).
/// Macros held in opened ones become item-level macros themselves and open in the next round. Those named in `own` stay closed.
fn open_item_macros(parser: &mut Parser, mut text: String, mut tree: Tree, own: &HashSet<&str>) -> (String, Tree) {
    // ponytail: four rounds of nesting; tokio nests two deep (`cfg_rt! { cfg_unstable! { .. } }`).
    for _ in 0..4 {
        let mut found = item_macros(&tree, &text, own);
        let mut done = None;
        // Dropping a macro whose items did not parse can change how others parse, so this repeats until all left parse.
        for _ in 0..3 {
            if found.is_empty() {
                break;
            }
            let Some((next, edited)) = blanked(&text, &tree, found.iter().flat_map(|(_, blank)| blank.iter().copied())) else { break };
            let Some(next_tree) = parser.parse(&next, Some(&edited)) else { break };
            let before = found.len();
            found.retain(|&(span, _)| items_fit(&next_tree, span));
            if found.len() == before {
                done = Some((next, next_tree));
                break;
            }
        }
        let Some((next, next_tree)) = done else { break };
        (text, tree) = (next, next_tree);
    }
    (text, tree)
}

/// Item-level macro calls with a braced body, not in `SKIP_MACROS` or `own`: their span, and the ranges to blank (path and `!`, opening brace, closing brace).
fn item_macros(tree: &Tree, source: &str, own: &HashSet<&str>) -> Vec<((usize, usize), [(usize, usize); 3])> {
    let mut found = Vec::new();
    let mut cursor = tree.walk();
    let mut down = true;
    loop {
        let node = cursor.node();
        // Asked once and only on the way down: the kind is read as text each time.
        let kind = if down { node.kind() } else { "" };
        if matches!(kind, "source_file" | "declaration_list") {
            for call in node.named_children(&mut node.walk()).filter(|child| child.kind() == "macro_invocation") {
                let path = call.child_by_field_name("macro");
                let name = path.and_then(|path| if path.kind() == "scoped_identifier" { path.child_by_field_name("name") } else { Some(path) });
                let body = call.named_children(&mut call.walk()).find(|child| child.kind() == "token_tree");
                let (Some(path), Some(name), Some(body)) = (path, name, body) else { continue };
                let word = strip_raw(name.utf8_text(source.as_bytes()).unwrap_or(""));
                let Some(bang) = source[..body.start_byte()].rfind('!').filter(|&at| at >= name.end_byte()) else { continue };
                if SKIP_MACROS.contains(&word) || own.contains(word) || source.as_bytes()[body.start_byte()] != b'{' || body.named_child_count() == 0 || call.end_byte() != body.end_byte() {
                    continue;
                }
                let (start, end) = (path.start_byte(), body.end_byte());
                found.push(((start, end), [(start, bang + 1), (body.start_byte(), body.start_byte() + 1), (end - 1, end)]));
            }
        }
        // Token trees hold no item nodes; macros inside an opened body are found in the next round.
        if down && kind != "token_tree" && kind != "macro_invocation" && cursor.goto_first_child() {
            continue;
        }
        if cursor.goto_next_sibling() {
            down = true;
            continue;
        }
        if !cursor.goto_parent() {
            break;
        }
        down = false;
    }
    found
}

/// Whether the opened span holds only whole items without errors at the top of a file, `mod` or `impl`/`trait` body.
fn items_fit(tree: &Tree, (start, end): (usize, usize)) -> bool {
    let Some(holder) = tree.root_node().descendant_for_byte_range(start, end) else { return false };
    if !matches!(holder.kind(), "source_file" | "declaration_list") {
        return false;
    }
    let inside: Vec<Node> = holder.children(&mut holder.walk()).filter(|child| child.end_byte() > start && child.start_byte() < end).collect();
    !inside.is_empty()
        && inside.iter().all(|child| {
            matches!(child.kind(), "line_comment" | "block_comment")
                || child.start_byte() >= start && child.end_byte() <= end && child.is_named() && !child.has_error() && !matches!(child.kind(), "expression_statement" | "ERROR")
        })
}

/// The macro calls in expression position that `open_macros` may open: macro nodes, and inside the arguments of those that open the `path ! (..)` tokens of macros they hold.
/// The walk keeps the kinds of the nodes above it and reads token lists in order, since asking a node for its parent or previous sibling walks the tree again.
fn macros_to_open(tree: &Tree, source: &str) -> Vec<Closed> {
    let mut found = Vec::new();
    let mut cursor = tree.walk();
    let mut above: Vec<&str> = Vec::new();
    let mut down = true;
    loop {
        let node = cursor.node();
        let kind = if down { node.kind() } else { "" };
        if kind == "macro_invocation" && !matches!(above.last(), Some(&("source_file" | "declaration_list"))) {
            let path = node.child_by_field_name("macro");
            let name = path.and_then(|path| if path.kind() == "scoped_identifier" { path.child_by_field_name("name") } else { Some(path) });
            let args = node.named_children(&mut node.walk()).find(|child| child.kind() == "token_tree");
            if let (Some(path), Some(name), Some(args)) = (path, name, args) {
                if push_opened(&mut found, source, path.start_byte(), name, args) {
                    nested_macros(&mut found, source, args);
                }
            }
        }
        // Token trees hold no macro nodes: `nested_macros` reads the ones that open.
        if down && kind != "token_tree" && cursor.goto_first_child() {
            above.push(kind);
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
    found
}

/// Macros written as `path ! (..)` among the tokens of an opened macro's arguments, through groups (`((matches!(..)))`), and those they hold.
fn nested_macros(found: &mut Vec<Closed>, source: &str, tokens: Node) {
    let tokens: Vec<Node> = tokens.children(&mut tokens.walk()).collect();
    for (at, group) in tokens.iter().enumerate().filter(|(_, token)| token.kind() == "token_tree") {
        let name = at.checked_sub(2).map(|before| (tokens[before], tokens[before + 1])).filter(|(name, bang)| name.kind() == "identifier" && bang.kind() == "!").map(|(name, _)| name);
        let Some(name) = name else {
            nested_macros(found, source, *group);
            continue;
        };
        let mut start = at - 2;
        while start >= 2 && tokens[start - 1].kind() == "::" && tokens[start - 2].kind() == "identifier" {
            start -= 2;
        }
        if push_opened(found, source, tokens[start].start_byte(), name, *group) {
            nested_macros(found, source, *group);
        }
    }
}

/// Adds the macro named `name` with arguments `args` if it may open. A pattern macro opens only with a pattern after its first comma and no guard: calls in a guard are call sites.
fn push_opened(found: &mut Vec<Closed>, source: &str, start: usize, name: Node, args: Node) -> bool {
    let word = strip_raw(name.utf8_text(source.as_bytes()).unwrap_or(""));
    let open = source.as_bytes()[args.start_byte()];
    let blank = PATTERN_MACROS.contains(&word).then(|| {
        let tokens: Vec<Node> = args.children(&mut args.walk()).collect();
        let comma = tokens.iter().position(|t| t.kind() == ",")?;
        let guarded = tokens[comma..].iter().any(|t| t.kind() == "if");
        (!guarded && comma + 2 < tokens.len()).then(|| (tokens[comma].start_byte(), tokens[tokens.len() - 1].start_byte()))
    });
    if SKIP_MACROS.contains(&word) || QUOTE_MACROS.contains(&word) || blank == Some(None) || args.named_child_count() == 0 {
        return false;
    }
    let Some(bang) = source[..args.start_byte()].rfind('!').filter(|&at| at >= name.end_byte()) else {
        return false;
    };
    let (end, line, name) = (args.end_byte(), name.start_position().row + 1, word.to_string());
    found.push(Closed { start, bang, end, open, line, name, blank: blank.flatten() });
    true
}

/// Removes calls that are no call sites: those an opened `name!(..)` left for its own name (`Opened::names`), those the rule of a macro writes, and those of an argument the rule writes again.
/// A call holding one of them as its value loses that value.
pub(crate) fn keep_calls(calls: &mut Vec<Call>, called: &mut Vec<usize>, opened: &Opened) {
    if opened.names.is_empty() && opened.grown.is_none() {
        return;
    }
    let names: HashSet<(usize, &str)> = opened.names.iter().map(|(line, name)| (*line, name.as_str())).collect();
    let mut seen = HashSet::new();
    let mut kept_at: Vec<Option<usize>> = Vec::with_capacity(calls.len());
    let mut next = 0;
    for (call, at) in calls.iter().zip(called.iter()) {
        let kept = !names.contains(&(call.line, strip_raw(&call.name))) && opened.grown.as_ref().is_none_or(|grown| grown.written(*at).is_some_and(|from| seen.insert(from)));
        kept_at.push(kept.then(|| {
            next += 1;
            next - 1
        }));
    }
    let mut at = 0;
    calls.retain(|_| {
        at += 1;
        kept_at[at - 1].is_some()
    });
    let mut kept = kept_at.iter();
    called.retain(|_| kept.next().is_some_and(Option::is_some));
    for call in calls.iter_mut() {
        call.value = call.value.and_then(|value| kept_at[value]);
    }
}

/// Gives uses the lines they have in the file. Those the rule of a macro writes have none.
pub(crate) fn keep_uses(uses: &mut Vec<(String, Option<usize>, (usize, usize), Kind)>, opened: &Opened) {
    let Some(grown) = &opened.grown else { return };
    uses.retain_mut(|(_, _, (line, at), _)| grown.line(*at).map(|own| *line = own).is_some());
}

/// Gives what types implement the lines it has in the file. `at` is where each trait is named.
pub(crate) fn place_bases(bases: &mut [Ancestor], at: &[usize], opened: &Opened) {
    let Some(grown) = &opened.grown else { return };
    bases.iter_mut().zip(at).for_each(|(base, at)| base.lines = grown.lines(*at, base.lines.0, base.lines.1));
}

/// Enriches generic tree-sitter `Facts` with Rust-specific AST structure (`use`, `pub use`, `mod`, `#[path]`,
/// `impl`/`trait`, `Self`, `<T as Tr>::f`, raw identifiers, macro-argument calls, and empty-spec scope rows).
/// `called` is where the name of each call starts, `named` that of each definition. `source` is the file itself. `member` is a field whose places are asked for (`Facts::places`).
pub(crate) fn enrich(mut facts: Facts, called: Vec<usize>, named: &[usize], opened: &Opened, source: &str, member: Option<&str>) -> Facts {
    let grown = opened.grown.as_ref();
    // The text before macros of other files were opened, of equal length.
    let (source, original) = (opened.text.as_str(), grown.map_or(source, |grown| grown.text.as_str()));
    let text = source.as_bytes();
    let root = opened.tree.root_node();

    // 1. Normalize `r#` raw identifiers across symbols, calls, and typed rows.
    for s in &mut facts.symbols {
        if let Some(rest) = s.name.strip_prefix("r#") {
            s.name = rest.to_string();
        }
        if let Some(c) = s.container.as_mut() {
            if let Some(rest) = c.strip_prefix("r#") {
                *c = rest.to_string();
            }
        }
        if let Some(r) = s.returns.as_mut() {
            if let Some(rest) = r.strip_prefix("r#") {
                *r = rest.to_string();
            }
        }
    }
    for c in &mut facts.calls {
        if let Some(rest) = c.name.strip_prefix("r#") {
            c.name = rest.to_string();
        }
        if let Some(r) = c.receiver.as_mut() {
            if let Some(rest) = r.strip_prefix("r#") {
                *r = rest.to_string();
            }
        }
        if let Some(v) = c.via.as_mut() {
            if let Some(rest) = v.strip_prefix("r#") {
                *v = rest.to_string();
            }
        }
        if let Some(f) = c.field.as_mut() {
            if let Some(rest) = f.strip_prefix("r#") {
                *f = rest.to_string();
            }
        }
    }
    for t in &mut facts.typed {
        if let Some(rest) = t.holder.strip_prefix("r#") {
            t.holder = rest.to_string();
        }
        if let Some(rest) = t.name.strip_prefix("r#") {
            t.name = rest.to_string();
        }
        if let Some(rest) = t.of.strip_prefix("r#") {
            t.of = rest.to_string();
        }
    }

    // Index existing symbols by (line, end_line, name) so we can adjust impl method bindings, containers, and enum variant returns.
    let mut sym_by_span_name: HashMap<(usize, usize, String), Vec<usize>> = HashMap::new();
    for (idx, s) in facts.symbols.iter().enumerate() {
        sym_by_span_name.entry((s.line, s.end_line, s.name.clone())).or_default().push(idx);
    }
    // Index existing calls by line to avoid duplicates when adding macro-arg calls.
    let mut calls_on: HashMap<usize, Vec<usize>> = HashMap::new();
    for (idx, c) in facts.calls.iter().enumerate() {
        calls_on.entry(c.line).or_default().push(idx);
    }

    // Top-level symbols defined directly in this file.
    let mut top_defs: HashMap<String, usize> = HashMap::new();
    let mut top_types: HashMap<String, usize> = HashMap::new();
    for (idx, s) in facts.symbols.iter().enumerate() {
        if s.binding == Some(Binding::Module) {
            top_defs.entry(s.name.clone()).or_insert(idx);
            if matches!(s.kind.as_str(), "class" | "enum" | "interface" | "type") {
                top_types.entry(s.name.clone()).or_insert(idx);
            }
        }
    }

    // Enum variants: return their enum type and export as `Enum::Variant` for `use Enum::*` / `use Enum::Variant`.
    let mut exports: Vec<Export> = Vec::new();
    let mut imports: Vec<Import> = Vec::new();
    for s in &mut facts.symbols {
        if s.binding == Some(Binding::Module) {
            exports.push(Export { name: s.name.clone(), local: Some(s.name.clone()), from: None });
        } else if s.binding == Some(Binding::Static) && s.kind == "variable" {
            if let Some(en) = &s.container {
                s.returns = Some(en.clone());
                let scoped = format!("{en}::{}", s.name);
                exports.push(Export { name: scoped.clone(), local: Some(scoped), from: None });
            }
        }
    }

    // 2. Walk AST for `mod`, `#[path]`, `use`/`pub use`, `extern crate`, `#[proc_macro_derive]`, `impl`, `Self(...)`, `<T as Tr>::f`, `scoped_identifier` calls,
    //    item-level `{ ... }` macros (`cfg_*!`, `bitflags!`, `newtype_index!`), `matches!`/closure element propagation, and macro-argument calls.
    let mut ctx = WalkCtx {
        text,
        facts: &mut facts,
        sym_by_span_name: &sym_by_span_name,
        calls_on: &mut calls_on,
        call_at: called.iter().enumerate().map(|(id, at)| (*at, id)).collect(),
        sites: grown.map(|grown| called.iter().filter_map(|at| grown.written(*at)).collect()).unwrap_or_default(),
        called,
        grown,
        top_defs: &top_defs,
        top_types: &top_types,
        exports: &mut exports,
        imports: &mut imports,
        mod_stack: Vec::new(),
        impl_stack: Vec::new(),
        local_types: Vec::new(),
        local_elems: Vec::new(),
        has_glob: false,
        external_holders: BTreeMap::new(),
        inherent_impl_types: BTreeSet::new(),
        inherent_methods: HashSet::new(),
        trait_impl_methods: Vec::new(),
        scoped_calls_to_resolve: BTreeSet::new(),
        bare_names_to_scope: BTreeSet::new(),
        block_locals: BTreeSet::new(),
        macro_parser: None,
        closure_results: Vec::new(),
        closures: HashMap::new(),
        dereferenced: HashSet::new(),
        derived: Vec::new(),
        wrapped_impls: HashSet::new(),
        above: Vec::new(),
        given: Vec::new(),
        closure_params: HashMap::new(),
        generic_fields: HashMap::new(),
        joined_bounds: HashSet::new(),
        open_variants: HashMap::new(),
        macro_targets: HashSet::new(),
        block: Default::default(),
        block_is_module: false,
        block_uses: Vec::new(),
        on_self: HashSet::new(),
        in_left_out: false,
        left_out: HashSet::new(),
        left_out_uses: Vec::new(),
        built_globs: HashSet::new(),
    };
    ctx.record_generic_fields(root);
    ctx.walk(root, root.kind());
    ctx.record_left_out_uses();
    let (call_at, called) = (std::mem::take(&mut ctx.call_at), std::mem::take(&mut ctx.called));
    let (closure_results, closures) = (std::mem::take(&mut ctx.closure_results), std::mem::take(&mut ctx.closures));
    let has_glob = ctx.has_glob;
    let external_holders = std::mem::take(&mut ctx.external_holders);
    let inherent_impl_types = std::mem::take(&mut ctx.inherent_impl_types);
    let inherent_methods = std::mem::take(&mut ctx.inherent_methods);
    let trait_impl_methods = std::mem::take(&mut ctx.trait_impl_methods);
    let scoped_calls = std::mem::take(&mut ctx.scoped_calls_to_resolve);
    let bare_names = std::mem::take(&mut ctx.bare_names_to_scope);
    let (dereferenced, derived, wrapped_impls) = (std::mem::take(&mut ctx.dereferenced), std::mem::take(&mut ctx.derived), std::mem::take(&mut ctx.wrapped_impls));
    let left_out = std::mem::take(&mut ctx.left_out);
    let (macro_targets, block_uses, on_self) = (std::mem::take(&mut ctx.macro_targets), std::mem::take(&mut ctx.block_uses), std::mem::take(&mut ctx.on_self));
    let mut scoped_calls = scoped_calls;
    let (mut block_locals, mut block_uses) = (std::mem::take(&mut ctx.block_locals), block_uses);
    follow_block_uses(&mut facts.calls, &mut block_uses, &on_self, &top_defs, &mut imports, &mut exports, &mut block_locals, &mut scoped_calls);
    for local in block_locals {
        exports.push(Export { name: format!("@block_use:{local}"), local: None, from: None });
    }

    // A derived method is on the type itself, so a call on it does not go on to the `Deref` target.
    facts.typed.extend(derived.into_iter().filter(|(ty, _)| dereferenced.contains(ty)).map(|(ty, method)| Typed { holder: ty, name: method.to_string(), of: String::new(), rank: 0 }));
    let types_left_out = yield_to_built(&mut facts, &left_out);
    hold_themselves(&mut facts);
    part_aliases(&mut facts);
    follow_closures(&mut facts.calls, closure_results, &closures);

    // In Rust, inherent methods always shadow trait-impl methods of the same name on `Type`.
    // Move shadowed trait-impl methods to container `"{Type} as {Trait}"` so `val.method()` links
    // uniquely to the inherent method while `<Type as Trait>::method(&val)` and `find_symbol` still find the trait impl.
    for (idx, ty, tr, fname) in trait_impl_methods {
        // `From` is implemented once per source type, and `impl_from!(A, B for Type)` hides further ones: the one seen here need not be the one called.
        let hidden = matches!(tr.as_str(), "From" | "TryFrom") && macro_targets.contains(&ty);
        if hidden {
            facts.typed.push(Typed { holder: ty.clone(), name: "from()".to_string(), of: ty.clone(), rank: 0 });
        }
        if hidden || inherent_methods.contains(&(ty.clone(), fname)) || wrapped_impls.contains(&(tr.clone(), ty.clone())) {
            facts.symbols[idx].container = Some(format!("{ty} as {tr}"));
        }
    }
    facts.typed.retain(|row| !(row.name.is_empty() && wrapped_impls.iter().any(|(tr, ty)| *ty == row.holder && *tr == row.of)));

    // Build lookup of names explicitly imported in this file.
    let mut explicit_locals: HashSet<String> = imports.iter().filter(|i| !i.local.is_empty() && i.local != "*").map(|i| i.local.clone()).collect();

    // Inherent `impl Type { ... }` for a type not defined locally by a syntax `struct`/`enum` and not imported
    // indicates a macro-generated local type (e.g. `impl_intern!(ImplId, ...)`). Record as a fallback export.
    if !has_glob {
        for ty in &inherent_impl_types {
            if !top_types.contains_key(ty) && !explicit_locals.contains(ty) {
                exports.push(Export { name: format!("@impl_type:{ty}"), local: Some(ty.clone()), from: None });
                exports.push(Export { name: ty.clone(), local: Some(ty.clone()), from: None });
            }
        }
    }

    // 3. Emit empty-spec scope rows (`spec = ""`) for:
    //    - Cross-file impl target types (`impl Type` where `Type` is not defined in this file)
    //    - Module/crate-qualified calls (`util::helper()`, `shape::circle_area()`, `::shape::total()`, `shape::solid::Cube::new()`)
    //    - Qualified type paths (`ignore::DirEntry`, `crate::flags::HiArgs`, `ast::Expr`) in `typed`, `call.via`, and `symbol.returns`
    //    - Unbound bare calls or receiver types when the file has a glob import (`use shape::Kind::*`, `use shape::solid::*`)
    for (holder, path) in external_holders {
        if !top_types.contains_key(&holder) && !explicit_locals.contains(&holder) {
            if path.contains("::") {
                explicit_locals.insert(holder.clone());
            }
            imports.push(Import { spec: String::new(), name: path, local: holder });
        }
    }
    for (local, name) in scoped_calls {
        imports.push(Import { spec: String::new(), name, local });
    }
    let mut qualified_types: BTreeSet<String> = BTreeSet::new();
    for t in &facts.typed {
        if t.of.contains("::") {
            qualified_types.insert(t.of.clone());
        }
    }
    for c in &facts.calls {
        for of in [&c.via, &c.arg].into_iter().flatten().filter(|of| of.contains("::")) {
            qualified_types.insert(of.clone());
        }
    }
    for s in &facts.symbols {
        if let Some(ret) = &s.returns {
            if ret.contains("::") {
                qualified_types.insert(ret.clone());
            }
        }
    }
    for q in qualified_types {
        if let Some(tail) = q.rsplit("::").next().filter(|s| !s.is_empty()) {
            imports.push(Import { spec: String::new(), name: tail.to_string(), local: q });
        }
    }
    if has_glob {
        for call in &facts.calls {
            if call.lexical && call.target.is_none() && call.receiver.is_none() && call.via.is_none() && call.value.is_none() && !explicit_locals.contains(&call.name) {
                imports.push(Import { spec: String::new(), name: call.name.clone(), local: call.name.clone() });
            }
            if let Some(recv) = &call.receiver {
                if !recv.contains("::") && !top_defs.contains_key(recv) && !explicit_locals.contains(recv) {
                    imports.push(Import { spec: String::new(), name: recv.clone(), local: recv.clone() });
                }
            }
            for via in [&call.via, &call.arg].into_iter().flatten() {
                if !via.is_empty() && !via.contains("::") && !top_types.contains_key(via) && !explicit_locals.contains(via) {
                    imports.push(Import { spec: String::new(), name: via.clone(), local: via.clone() });
                }
            }
        }
        for name in bare_names {
            if !top_defs.contains_key(&name) && !explicit_locals.contains(&name) {
                imports.push(Import { spec: String::new(), name: name.clone(), local: name });
            }
        }
        // Also resolve glob-imported type names used in `typed` (struct fields, trait impls, supertraits, type aliases) and `returns`.
        for t in &facts.typed {
            for ty in [&t.holder, &t.of] {
                if !ty.is_empty() && !ty.contains("::") && !ty.starts_with('@') && !top_types.contains_key(ty) && !explicit_locals.contains(ty) {
                    imports.push(Import { spec: String::new(), name: ty.clone(), local: ty.clone() });
                }
            }
        }
        for s in &facts.symbols {
            if let Some(ret) = &s.returns {
                if !ret.is_empty() && !ret.contains("::") && !ret.starts_with('@') && !top_types.contains_key(ret) && !explicit_locals.contains(ret) {
                    imports.push(Import { spec: String::new(), name: ret.clone(), local: ret.clone() });
                }
            }
        }
    }

    // What `rust_types.rs` reads. The names it writes get a row where the ones above left them out.
    let (impls, wanted, places) = crate::rust_read::read(root, source, original, &sym_by_span_name, &call_at, &mut facts.symbols, &mut facts.calls, &block_uses, member);
    // A place is known by where the file writes it; what the rule of a macro writes is none. Its line goes before what it is a field of: it tells the function it stands in (`rust_types::Rules::member`).
    facts.places = places
        .into_iter()
        .filter_map(|(at, of)| {
            let (at, line) = grown.map_or_else(|| Some((at, source[..at].matches('\n').count() + 1)), |grown| Some((grown.written(at)?, grown.line(at)?)))?;
            Some((at, if of.is_empty() { of } else { format!("{line};{of}") }))
        })
        .collect();
    facts.typed.extend(impls);
    for idx in types_left_out {
        facts.symbols[idx].written = None;
    }
    // A star import inside a function would give a prelude name its meaning in the whole file.
    const PRELUDE: &[&str] = &["Option", "Result", "String", "Vec", "Box", "Iterator", "IntoIterator", "Fn", "FnMut", "FnOnce", "Clone", "Default", "Into", "From", "Send", "Sync", "Sized", "Copy", "AsRef", "ToString"];
    for of in wanted.into_iter().filter(|of| !of.starts_with("std::") && !top_types.contains_key(of) && !explicit_locals.contains(of) && (has_glob && !PRELUDE.contains(&of.as_str()) || of.contains("::"))) {
        imports.push(Import { spec: String::new(), name: of.rsplit("::").next().unwrap_or(&of).to_string(), local: of });
    }

    // Uses that are not calls: a name an import names, a path, or with a star import any name this file does not define.
    facts.uses.retain_mut(|found| {
        if found.target.is_some() || found.at.iter().all(|&(_, kind)| kind == Kind::Import) {
            return true;
        }
        found.name = strip_raw(&found.name).to_string();
        let path = found.name.contains("::");
        if explicit_locals.contains(&found.name) {
            return true;
        }
        if ["std::", "core::", "alloc::", "Self::"].iter().any(|outside| found.name.starts_with(outside)) || !path && (!has_glob || PRELUDE.contains(&found.name.as_str())) {
            return false;
        }
        imports.push(Import { spec: String::new(), name: found.name.rsplit("::").next().unwrap_or(&found.name).to_string(), local: found.name.clone() });
        true
    });
    facts.bases.iter_mut().for_each(|base| base.name = strip_raw(&base.name).to_string());

    // Keep explicit imports before empty-spec scope rows (so `put_imports` sees explicit/glob rows first, matching Go/Java).
    imports.sort_by(|a, b| a.spec.is_empty().cmp(&b.spec.is_empty()).then_with(|| a.cmp(b)));
    imports.dedup();
    exports.sort();
    exports.dedup();
    facts.typed.sort();
    facts.typed.dedup();
    facts.imports = imports;
    facts.exports = exports;
    if let Some(grown) = grown {
        for (call, at) in facts.calls.iter_mut().zip(called) {
            call.line = grown.line(at).unwrap_or(call.line);
        }
        for (symbol, name) in facts.symbols.iter_mut().zip(named) {
            (symbol.line, symbol.end_line) = grown.lines(*name, symbol.line, symbol.end_line);
        }
    }
    facts
}

/// The paths of one `use` (segments, alias, star), whether it starts with `::`, whether it is `pub`, and the inline modules around it.
type LeftOutUse = (Vec<(Vec<String>, Option<String>, bool)>, bool, bool, Vec<String>);

struct ImplInfo {
    target_type: String,
    /// The type parameters written on the `impl`.
    params: Vec<String>,
    /// What `*self` leads to where the `impl` is on a pointer (`impl_inner`).
    inner: Option<String>,
    /// Whether the `impl` is on a reference or an owning pointer.
    pointer: bool,
    /// The type arguments written for the type, lifetimes left out (`impl_arguments`).
    arguments: Vec<Option<String>>,
}

/// Where a name bound by a closure parameter or a pattern gets its type.
#[derive(Clone)]
enum Given {
    /// A property of a type (type, path of properties), such as the field of an enum variant (`Expr`, `Lit:0`).
    Part(String, String),
    /// What the call hands to the closure, a property of the type the call is made on (`add(3:0)`: the first parameter of the closure at argument 3 of `add`).
    Handed(usize, String),
    /// The value inside the `Option` or `Result` that `map` and the like are called on. The call on the name already holds that value and `[]`.
    Inside,
}

/// Methods of both `Option` and iterators that hand the closure what the value holds.
const OPTION_OR_ITER: &[&str] = &["map", "filter", "inspect"];

/// Methods `Box` and `Option` have themselves. A field bound by a pattern may be written with them, and types are read without them.
const BOXED_OWN: &[&str] = &["clone", "fmt", "description", "eq", "cmp", "partial_cmp", "hash"];

/// Methods of `Option` and `Result` a generic type of a repository may have too. An alias written with type parameters does not lead to these: an `Option` of it reads the same.
const OPTION_OWN: &[&str] = &["map", "as_ref", "as_mut", "and_then", "filter", "unwrap_or", "unwrap_or_default", "ok", "take", "replace", "insert", "zip", "transpose", "flatten", "cloned", "copied", "iter", "expect", "unwrap"];

/// The step from a value that may be an `Option` to what it holds (`Given::Inside`). Types here are read without `Option`, so on a type of the repository it stays on that type.
const INSIDE: &str = "?";

/// What makes a value: a call of this file (an index into `Facts::calls`), or the method a path names (type, `method()`).
#[derive(Clone)]
enum Made {
    Call(usize),
    Path(String, String),
}

struct WalkCtx<'a> {
    text: &'a [u8],
    /// The texts of the attributes above the node being walked.
    above: Vec<&'a str>,
    facts: &'a mut Facts,
    sym_by_span_name: &'a HashMap<(usize, usize, String), Vec<usize>>,
    calls_on: &'a mut HashMap<usize, Vec<usize>>,
    /// Where the name of a call starts -> the call. A line may call two things of one name (`Bag::new(Item::new())`).
    call_at: HashMap<usize, usize>,
    /// Where the name of each call starts.
    called: Vec<usize>,
    grown: Option<&'a Grown>,
    /// Where the file writes the names of calls, if macros were written out: an argument may stand in the text several times.
    sites: HashSet<usize>,
    top_defs: &'a HashMap<String, usize>,
    top_types: &'a HashMap<String, usize>,
    exports: &'a mut Vec<Export>,
    imports: &'a mut Vec<Import>,
    mod_stack: Vec<String>,
    impl_stack: Vec<ImplInfo>,
    /// Scoped local variable -> type name (for macro-arg calls and `.unwrap()`/`.iter().map()` propagation).
    local_types: Vec<HashMap<String, String>>,
    /// Scoped local variable -> element type name (for `for`/`matches!`/`iter().map()`).
    local_elems: Vec<HashMap<String, String>>,
    has_glob: bool,
    /// Types and traits an `impl` names that this file does not declare: the name, and the path as written (`ast::BinExpr` in `impl ast::BinExpr`).
    external_holders: BTreeMap<String, String>,
    inherent_impl_types: BTreeSet<String>,
    inherent_methods: HashSet<(String, String)>,
    trait_impl_methods: Vec<(usize, String, String, String)>,
    scoped_calls_to_resolve: BTreeSet<(String, String)>,
    bare_names_to_scope: BTreeSet<String>,
    /// Names a `use` inside a function body or block binds. Kept as `@block_use:<local>` (`RustWorkspace::clashing`).
    block_locals: BTreeSet<String>,
    macro_parser: Option<Parser>,
    /// Calls whose value is what a closure returns: the call, what makes the closure's value, and whether the value is used as it is (else only its elements, `[]`).
    closure_results: Vec<(usize, Made, bool)>,
    /// Local closures (`let make = |x| x.part()`): the definition and what makes its value.
    closures: HashMap<usize, Made>,
    /// Types with an `impl Deref` in this file, and the methods `derive` writes on this file's types.
    dereferenced: HashSet<String>,
    derived: Vec<(String, &'static str)>,
    /// (trait, type) of each `impl Trait for Option<Type>` and the like: types here are read without the wrapper, so such a method cannot be told from the one on the type itself.
    wrapped_impls: HashSet<(String, String)>,
    /// What names bound by closure parameters and patterns hold, per scope (`Given`). None hides an outer name.
    given: Vec<HashMap<String, Option<Given>>>,
    /// Closures handed to a call: the names of their parameters and what they hold, until the walk enters the closure.
    closure_params: HashMap<usize, Vec<(String, Given)>>,
    /// Fields a struct of this file writes with its own type parameter (struct, field), and the position of that parameter.
    generic_fields: HashMap<(String, String), usize>,
    /// Variants of this file's enums that a `use Enum::*` lets patterns name alone, and their enum. None if two enums have it.
    open_variants: HashMap<String, Option<String>>,
    /// Names made of several bounds (`Read + Seek`), whose ancestors are recorded.
    joined_bounds: HashSet<String>,
    /// Whether an inline module around is left out like the definitions below.
    in_left_out: bool,
    /// Definitions `#[cfg]` leaves out of the build that is read (`cfg_holds`).
    left_out: HashSet<usize>,
    /// `use`s left out of that build (paths, `::` first, `pub`, the inline modules around), and the inline modules with a star import under a `#[cfg]` that holds.
    left_out_uses: Vec<LeftOutUse>,
    built_globs: HashSet<String>,
    /// Types an item macro names after `for` (`impl_from!(A, B for Type)`).
    macro_targets: HashSet<String>,
    /// The lines of the block around the `use` being read, and the signatures of the functions around it.
    block: ((usize, usize), String),
    /// That block is the body of an inline module.
    block_is_module: bool,
    /// `use`s inside a block.
    block_uses: Vec<BlockUse>,
    /// Calls on `self` or a part of it.
    on_self: HashSet<usize>,
}

/// A `use` inside a block or an inline module, or a type of an inline module: the name it binds, the path, and the lines of the block.
pub(crate) struct BlockUse {
    pub(crate) local: String,
    pub(crate) spec: String,
    pub(crate) lines: (usize, usize),
    /// The path starts where the file is read from, and no function around the block writes the name in its signature with its outer meaning.
    pub(crate) clear: bool,
    /// The name of its export row.
    row: String,
    /// An inline module's own `use` or type, which other modules can reach. It counts here only where the name means something else in the rest of the file.
    module: bool,
}

/// A name that a `use` in a block binds and that means something else in the rest of the file gets its path written out in the calls of the block, and is bound nowhere else.
/// Import rows have no block, so without this such a name links nowhere in the file (`RustWorkspace::clashing`).
#[allow(clippy::too_many_arguments)]
fn follow_block_uses(
    calls: &mut [Call],
    uses: &mut Vec<BlockUse>,
    on_self: &HashSet<usize>,
    top_defs: &HashMap<String, usize>,
    imports: &mut [Import],
    exports: &mut Vec<Export>,
    block_locals: &mut BTreeSet<String>,
    scoped: &mut BTreeSet<(String, String)>,
) {
    let clashing: HashSet<String> = uses.iter().filter(|one| top_defs.contains_key(&one.local) || imports.iter().any(|import| import.local == one.local && import.spec != one.spec)).map(|one| one.local.clone()).collect();
    uses.retain(|one| !one.module || clashing.contains(&one.local));
    // The innermost block counts first.
    uses.sort_by_key(|one| one.lines.1 - one.lines.0);
    for local in &clashing {
        let here: Vec<&BlockUse> = uses.iter().filter(|one| one.local == *local).collect();
        // A bare call has no place for a path.
        if here.iter().any(|one| !one.clear) || calls.iter().any(|call| call.lexical && call.name == *local) {
            continue;
        }
        for one in here {
            for (_, call) in calls.iter_mut().enumerate().filter(|(id, call)| (one.lines.0..=one.lines.1).contains(&call.line) && !on_self.contains(id)) {
                for name in [&mut call.receiver, &mut call.via, &mut call.arg].into_iter().flatten() {
                    if let Some(rest) = name.strip_prefix(local.as_str()).filter(|rest| rest.is_empty() || rest.starts_with("::")) {
                        *name = format!("{}{rest}", one.spec);
                    }
                }
                if let Some(path) = call.receiver.as_ref().filter(|path| path.starts_with(&one.spec)) {
                    scoped.insert((format!("{path}.{}", call.name), call.name.clone()));
                    scoped.extend(path.rsplit("::").next().map(|last| (path.clone(), last.to_string())));
                }
            }
            // The file still names the item, but binds nothing.
            if let Some(import) = imports.iter_mut().find(|import| import.local == *local && import.spec == one.spec) {
                import.local = String::new();
            }
            if one.module {
                continue;
            }
            if let Some(at) = exports.iter().position(|row| row.name == one.row && row.local.as_ref() == Some(&one.spec)) {
                exports.remove(at);
            }
        }
        block_locals.remove(local);
    }
}

/// Whether a `cfg` predicate holds in the one build that is read: x86-64 linux, no `--cfg` flags of its own, like the build Go files are read in, with every cargo feature on.
/// Cargo wants features to only add to a crate, so that build is a valid one, and it has the most code. None if it depends on tests or the build profile.
// shortcut: definitions under features that exclude each other stay undecided, read the default features of `Cargo.toml` if that matters.
pub(crate) fn cfg_holds(cfg: &str) -> Option<bool> {
    let cfg = cfg.trim();
    if let Some((op, inner)) = cfg.strip_suffix(')').and_then(|cfg| cfg.split_once('(')) {
        let (mut parts, mut depth, mut from) = (Vec::new(), 0, 0);
        for (at, c) in inner.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(&inner[from..at]);
                    from = at + 1;
                }
                _ => {}
            }
        }
        parts.push(&inner[from..]);
        let held: Vec<Option<bool>> = parts.into_iter().filter(|part| !part.trim().is_empty()).map(cfg_holds).collect();
        return match op.trim() {
            "not" => held.first().copied().flatten().map(|holds| !holds),
            "all" if held.contains(&Some(false)) => Some(false),
            "all" => held.iter().all(|holds| *holds == Some(true)).then_some(true),
            "any" if held.contains(&Some(true)) => Some(true),
            "any" => held.iter().all(|holds| *holds == Some(false)).then_some(false),
            _ => None,
        };
    }
    if let Some((key, value)) = cfg.split_once('=') {
        let value = value.trim().trim_matches('"');
        return match key.trim() {
            "target_os" => Some(value == "linux"),
            "target_family" => Some(value == "unix"),
            "target_arch" => Some(value == "x86_64"),
            "target_pointer_width" => Some(value == "64"),
            "target_endian" => Some(value == "little"),
            "target_env" => Some(value == "gnu"),
            "target_has_atomic" => Some(value != "128"),
            "feature" => Some(true),
            _ => None,
        };
    }
    match cfg {
        "unix" => Some(true),
        "windows" => Some(false),
        "test" | "debug_assertions" | "overflow_checks" => None,
        _ => Some(false),
    }
}

/// Where `#[cfg]` writes one definition several times, only those of the build that is read are reached by name, and calls settled on another move to it. Returns the types among the others.
fn yield_to_built(facts: &mut Facts, left_out: &HashSet<usize>) -> Vec<usize> {
    let mut types = Vec::new();
    if left_out.is_empty() {
        return types;
    }
    let mut built: HashMap<(String, Option<String>), Vec<usize>> = HashMap::new();
    for (idx, symbol) in facts.symbols.iter().enumerate().filter(|(idx, symbol)| symbol.binding.is_some() && !left_out.contains(idx)) {
        built.entry((symbol.name.clone(), symbol.container.clone())).or_default().push(idx);
    }
    let mut moved: HashMap<usize, Option<usize>> = HashMap::new();
    for &idx in left_out {
        let symbol = &mut facts.symbols[idx];
        if let Some(twins) = built.get(&(symbol.name.clone(), symbol.container.clone())) {
            // A type written several times is already read as one type; hiding one of them would make the name look like a nested type.
            if matches!(symbol.kind.as_str(), "function" | "method") {
                symbol.binding = None;
            } else {
                types.push(idx);
            }
            moved.insert(idx, if let [only] = twins.as_slice() { Some(*only) } else { None });
        }
    }
    // What is itself left out is built together with the others.
    for call in facts.calls.iter_mut().filter(|call| call.caller.is_none_or(|caller| !left_out.contains(&caller))) {
        if let Some(to) = call.target.and_then(|target| moved.get(&target)) {
            call.target = to.or(call.target);
        }
    }
    types
}

/// `impl AstId<N> { fn node() }` on an alias and `impl Shared<A, B> { fn node() }` on its target write one method for different type arguments. Types here are read without arguments,
/// so neither can be told: the climb from another alias stops, and the target's own method is not reached by name.
fn part_aliases(facts: &mut Facts) {
    let up: HashMap<&str, &str> = facts.typed.iter().filter(|t| t.name.is_empty() && t.rank == crate::extract::SAME).map(|t| (t.holder.as_str(), t.of.rsplit("::").next().unwrap_or(&t.of))).collect();
    if up.is_empty() {
        return;
    }
    let root = |name: &str| (0..8).try_fold(name.to_string(), |at, _| up.get(at.as_str()).map_or(Err(at.clone()), |next| Ok(next.to_string()))).unwrap_or_else(|end| end);
    let mut written: HashMap<(String, &str), HashSet<&str>> = HashMap::new();
    for symbol in facts.symbols.iter().filter(|s| s.kind == "method") {
        if let Some(holder) = symbol.container.as_deref() {
            written.entry((root(holder), symbol.name.as_str())).or_default().insert(holder);
        }
    }
    let (mut stops, mut hidden) = (Vec::new(), HashSet::new());
    for ((target, method), holders) in written.iter().filter(|(_, holders)| holders.len() > 1) {
        hidden.insert((target.clone(), method.to_string()));
        for alias in up.keys().filter(|alias| !holders.contains(**alias) && root(alias) == *target) {
            stops.push(Typed { holder: alias.to_string(), name: method.to_string(), of: String::new(), rank: 0 });
        }
    }
    facts.typed.extend(stops);
    for symbol in facts.symbols.iter_mut().filter(|s| !hidden.is_empty() && s.kind == "method") {
        if symbol.container.clone().is_some_and(|holder| hidden.contains(&(holder, symbol.name.clone()))) {
            symbol.binding = None;
        }
    }
}

/// Types of this file (not aliases, whose target answers) that neither iterate nor write such a method themselves are what an `Option` of them holds (`INSIDE`).
fn hold_themselves(facts: &mut Facts) {
    let own: HashSet<&str> = facts.symbols.iter().filter(|s| OPTION_OR_ITER.contains(&s.name.as_str())).filter_map(|s| s.container.as_deref()).collect();
    let iterates: HashSet<&str> = facts.typed.iter().filter(|t| t.name.is_empty() && matches!(t.of.rsplit("::").next(), Some("Iterator" | "DoubleEndedIterator" | "ExactSizeIterator"))).map(|t| t.holder.as_str()).collect();
    let rows: Vec<Typed> = facts
        .symbols
        .iter()
        .filter(|s| s.binding == Some(Binding::Module) && matches!(s.kind.as_str(), "class" | "enum" | "interface") && !own.contains(s.name.as_str()) && !iterates.contains(s.name.as_str()))
        .map(|s| Typed { holder: s.name.clone(), name: INSIDE.to_string(), of: "@this".to_string(), rank: 0 })
        .collect();
    facts.typed.extend(rows);
}

/// Moves calls on the value of a call that hands on a closure's result to what makes that result.
fn follow_closures(calls: &mut [Call], results: Vec<(usize, Made, bool)>, closures: &HashMap<usize, Made>) {
    let mut made: HashMap<usize, (Made, bool)> = results.into_iter().map(|(id, made, whole)| (id, (made, whole))).collect();
    for (id, call) in calls.iter().enumerate() {
        if let Some(result) = call.target.and_then(|target| closures.get(&target)) {
            made.insert(id, (result.clone(), true));
        }
    }
    for id in 0..calls.len() {
        // ponytail: a closure's result that is another closure's is followed once more by `made_by`; longer cycles cannot form because each step goes inward.
        let Some((result, whole)) = calls[id].value.and_then(|value| made.get(&value)) else { continue };
        let rest = match calls[id].field.as_deref() {
            Some("[]" | INSIDE) => None,
            Some(field) if field.starts_with("[].") => Some(field[3..].to_string()),
            Some(field) if field.starts_with(INSIDE) => Some(field[INSIDE.len() + 1..].to_string()),
            field if *whole => field.map(str::to_string),
            _ => continue,
        };
        match result {
            Made::Call(call) if *call != id => (calls[id].value, calls[id].field) = (Some(*call), rest),
            Made::Call(_) => {}
            Made::Path(of, step) => {
                calls[id].value = None;
                calls[id].via = Some(of.clone());
                calls[id].field = Some(rest.map_or_else(|| step.clone(), |rest| format!("{step}.{rest}")));
            }
        }
    }
}

impl<'a> WalkCtx<'a> {
    fn text(&self, node: Node) -> &'a str {
        node.utf8_text(self.text).unwrap_or("")
    }

    fn clean_ident(&self, node: Node) -> String {
        strip_raw(self.text(node)).to_string()
    }

    fn lookup_local_type(&self, name: &str) -> Option<String> {
        self.local_types.iter().rev().find_map(|m| m.get(name).cloned())
    }

    fn lookup_local_elem(&self, name: &str) -> Option<String> {
        self.local_elems.iter().rev().find_map(|m| m.get(name).cloned())
    }

    fn enclosing_caller(&self, line: usize) -> Option<usize> {
        self.facts
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s.kind.as_str(), "function" | "method") && s.line <= line && line <= s.end_line)
            .min_by_key(|(_, s)| s.end_line - s.line)
            .map(|(idx, _)| idx)
    }

    fn has_visibility(&self, node: Node) -> bool {
        let mut w = node.walk();
        node.children(&mut w).any(|c| c.kind() == "visibility_modifier")
    }

    /// Reads a preceding `#[path = "..."]` attribute on `node`, if any.
    fn path_attr(&self, node: Node) -> Option<String> {
        let mut cur = node.prev_sibling();
        while let Some(sib) = cur {
            if sib.kind() == "attribute_item" {
                let raw = self.text(sib);
                if let Some(rest) = raw.split("path").nth(1) {
                    let rest = rest.trim_start();
                    if let Some(rest) = rest.strip_prefix('=') {
                        let rest = rest.trim_start();
                        if let Some(inner) = rest.strip_prefix('"').and_then(|s| s.split('"').next()) {
                            return Some(inner.to_string());
                        }
                    }
                }
            } else if !matches!(sib.kind(), "line_comment" | "block_comment") {
                break;
            }
            cur = sib.prev_sibling();
        }
        None
    }

    /// Extracts the clean base type name from a Rust type node (stripping `&`, `&mut`, `Box<...>`, `dyn`, `impl`, generic args).
    fn type_name(&self, node: Node) -> Option<String> {
        match node.kind() {
            "type_identifier" | "identifier" => {
                let s = strip_raw(self.text(node));
                (!is_rust_primitive(s)).then(|| s.to_string())
            }
            "scoped_type_identifier" | "scoped_identifier" => {
                let name = node.child_by_field_name("name")?;
                let s = strip_raw(self.text(name));
                (!is_rust_primitive(s)).then(|| s.to_string())
            }
            "reference_type" | "pointer_type" => node.child_by_field_name("type").and_then(|t| self.type_name(t)),
            "dynamic_type" | "abstract_type" => node.child_by_field_name("trait").and_then(|t| self.type_name(t)),
            "bounded_type" => {
                let mut w = node.walk();
                node.named_children(&mut w).find_map(|c| (c.kind() != "lifetime").then(|| self.type_name(c)).flatten())
            }
            "generic_type" => {
                let outer = node.child_by_field_name("type").and_then(|t| self.type_name(t));
                if let Some(ref o) = outer {
                    if matches!(o.as_str(), "Box" | "Arc" | "Rc" | "Pin" | "Cow" | "Ref" | "RefMut" | "MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard" | "NonNull") {
                        if let Some(args) = node.child_by_field_name("type_arguments") {
                            let mut w = args.walk();
                            for c in args.named_children(&mut w) {
                                if c.kind() != "lifetime" {
                                    return self.type_name(c);
                                }
                            }
                        }
                        return None;
                    }
                    if matches!(o.as_str(), "Vec" | "Option" | "Result" | "HashSet" | "BTreeSet" | "VecDeque" | "SmallVec") {
                        return None;
                    }
                }
                outer
            }
            _ => None,
        }
    }

    /// Like `type_name`, with the path as written (`ast::Expr`).
    fn type_path(&self, node: Node) -> Option<String> {
        let name = self.type_name(node)?;
        let mut at = node;
        loop {
            at = match at.kind() {
                "scoped_type_identifier" | "scoped_identifier" => {
                    let path = self.text(at);
                    return Some(if path.contains(['<', ' ', '\n', '#']) { name } else { path.to_string() });
                }
                "reference_type" | "pointer_type" => at.child_by_field_name("type")?,
                "dynamic_type" | "abstract_type" => at.child_by_field_name("trait")?,
                "generic_type" => {
                    let outer = at.child_by_field_name("type")?;
                    if self.type_name(outer).as_deref() == Some(name.as_str()) { outer } else { self.first_type_argument(at)? }
                }
                _ => return Some(name),
            };
        }
    }

    /// The first type argument written on a generic type or a turbofish, lifetimes skipped.
    fn first_type_argument<'t>(&self, node: Node<'t>) -> Option<Node<'t>> {
        let args = node.child_by_field_name("type_arguments")?;
        let mut w = args.walk();
        let first = args.named_children(&mut w).find(|c| c.kind() != "lifetime");
        first
    }

    /// Extracts the element type of a slice/Vec/Option/Result/array type node (e.g. `&[Box<dyn Shape>]` -> `"Shape"`).
    fn elem_type_name(&self, node: Node) -> Option<String> {
        match node.kind() {
            "reference_type" => node.child_by_field_name("type").and_then(|t| self.elem_type_name(t)),
            "array_type" => node.child_by_field_name("element").and_then(|c| self.type_name(c)),
            "generic_type" => {
                let outer = node.child_by_field_name("type").map(|t| strip_raw(self.text(t))).unwrap_or("");
                let outer_tail = outer.rsplit("::").next().unwrap_or(outer);
                if matches!(outer_tail, "Vec" | "VecDeque" | "LinkedList" | "HashSet" | "BTreeSet" | "SmallVec" | "Option" | "Result" | "Iter" | "Slice") {
                    let args = node.child_by_field_name("type_arguments")?;
                    let mut w = args.walk();
                    for c in args.named_children(&mut w) {
                        if c.kind() != "lifetime" {
                            return self.type_name(c);
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn walk(&mut self, node: Node, kind: &str) {
        // Record zero-arg `macro_rules! name { () => { ... }; }` definitions for item-level re-exports (e.g. serde's `crate_root!()`),
        // without scanning macro bodies as calls (contract 4).
        if kind == "macro_definition" {
            self.record_zero_arg_macro(node);
            return;
        }
        if matches!(kind, "function_item" | "function_signature_item" | "struct_item" | "enum_item" | "trait_item" | "type_item" | "const_item" | "static_item") && self.cfg_off() {
            self.left_out.extend(self.symbols_of(node));
            if kind == "trait_item" {
                self.leave_out_items(node);
            }
        }
        let pushed_scope = matches!(kind, "function_item" | "block" | "closure_expression" | "for_expression" | "if_expression" | "while_expression" | "match_arm" | "impl_item" | "mod_item");
        if pushed_scope {
            self.local_types.push(HashMap::new());
            self.local_elems.push(HashMap::new());
        }
        let given = self.given.len();
        if matches!(kind, "function_item" | "block" | "closure_expression" | "for_expression" | "if_expression" | "while_expression" | "match_arm") {
            self.given.push(HashMap::new());
        }
        // `let x = x.part()` and `for x in x.parts()` still mean the outer `x` in the value.
        let late = if matches!(kind, "let_declaration" | "let_condition" | "for_expression") { node.child_by_field_name("value") } else { None };
        if late.is_none() {
            self.bind_given(node, kind);
        }

        match kind {
            "mod_item" => {
                self.handle_mod(node);
                if pushed_scope {
                    self.local_types.pop();
                    self.local_elems.pop();
                }
                return;
            }
            "use_declaration" => {
                self.block_is_module = node.parent().is_some_and(|up| up.kind() == "declaration_list");
                self.block = node.parent().filter(|up| up.kind() == "block" || up.kind() == "declaration_list" && !self.mod_stack.is_empty()).map_or_else(Default::default, |block| {
                    let around = std::iter::successors(block.parent(), |up| up.parent()).filter(|up| up.kind() == "function_item").map(|up| self.text(up).split('{').next().unwrap_or("")).collect::<Vec<_>>();
                    ((block.start_position().row + 1, block.end_position().row + 1), around.join(" "))
                });
                self.handle_use(node);
                if pushed_scope {
                    self.local_types.pop();
                    self.local_elems.pop();
                }
                return;
            }
            "extern_crate_declaration" => {
                self.handle_extern_crate(node);
                if pushed_scope {
                    self.local_types.pop();
                    self.local_elems.pop();
                }
                return;
            }
            "impl_item" => {
                self.handle_impl(node);
                if pushed_scope {
                    self.local_types.pop();
                    self.local_elems.pop();
                }
                return;
            }
            "function_item" => {
                self.record_proc_macro_derive(node);
                self.record_fn_params(node);
                self.record_passes(node);
                self.record_handed(node);
            }
            "function_signature_item" => {
                self.record_passes(node);
                self.record_handed(node);
            }
            "trait_item" => self.record_trait_selves(node),
            "struct_item" => self.record_derives(node),
            "type_item" if node.child_by_field_name("type_parameters").is_some() => {
                if let Some(holder) = node.child_by_field_name("name").map(|n| self.clean_ident(n)) {
                    self.facts.typed.extend(OPTION_OWN.iter().map(|name| Typed { holder: holder.clone(), name: name.to_string(), of: String::new(), rank: 0 }));
                }
            }
            "enum_item" => {
                self.record_derives(node);
                self.record_variants(node);
            }
            "let_declaration" => {
                self.record_let_binding(node);
                self.record_local_closure(node);
            }
            "for_expression" => {
                self.record_for_binding(node);
            }
            "call_expression" => {
                self.handle_call_expr(node);
            }
            "macro_invocation" => {
                let at_item = node.parent().is_some_and(|p| {
                    matches!(p.kind(), "source_file" | "declaration_list")
                        || (p.kind() == "expression_statement" && p.parent().is_some_and(|gp| matches!(gp.kind(), "source_file" | "declaration_list")))
                });
                if at_item {
                    let mut words = self.text(node).split(|c: char| !c.is_alphanumeric() && c != '_').filter(|word| !word.is_empty());
                    // `ops!(impl Add for Type)` names its trait.
                    let other = words.clone().any(|word| word == "impl") && !words.clone().any(|word| word == "From");
                    while !other && words.any(|word| word == "for") {
                        self.macro_targets.extend(words.clone().next().map(str::to_string));
                    }
                    self.handle_item_macro(node);
                }
                // Always scan macro token trees for runtime call sites (including item-level macros like `lazy_static!`, `rgtest!`, `cfg_test!`).
                self.handle_macro_invocation(node);
                if pushed_scope {
                    self.local_types.pop();
                    self.local_elems.pop();
                }
                return;
            }
            _ => {}
        }

        self.walk_children(node, late);
        self.given.truncate(given);

        if pushed_scope {
            self.local_types.pop();
            self.local_elems.pop();
        }
    }

    fn record_derives(&mut self, node: Node) {
        let Some(name) = node.child_by_field_name("name").map(|n| self.clean_ident(n)) else { return };
        for attribute in self.above.clone().into_iter().filter(|text| text.contains("derive")) {
            for word in attribute.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                let methods: &[&'static str] = match word {
                    "Clone" => &["clone", "clone_from", "to_owned"],
                    "PartialEq" => &["eq", "ne"],
                    "PartialOrd" => &["partial_cmp"],
                    "Ord" => &["cmp"],
                    "Hash" => &["hash"],
                    "Debug" => &["fmt"],
                    "Default" => &["default"],
                    _ => continue,
                };
                self.derived.extend(methods.iter().map(|method| (name.clone(), *method)));
            }
        }
    }

    /// Walks an item's children in order, noting the attributes written above each.
    // Asking a node for its previous sibling makes tree-sitter read its parent's children again, which grows with the square of the file.
    fn walk_children(&mut self, node: Node, late: Option<Node>) {
        // A cursor is an allocation, and most nodes are leaves.
        if node.named_child_count() == 0 {
            return;
        }
        let mut above = Vec::new();
        let mut w = node.walk();
        for child in node.named_children(&mut w) {
            match child.kind() {
                "attribute_item" => above.push(self.text(child)),
                "line_comment" | "block_comment" => {}
                kind => {
                    self.above = std::mem::take(&mut above);
                    self.walk(child, kind);
                    if late == Some(child) {
                        self.bind_given(node, node.kind());
                    }
                }
            }
        }
    }

    /// Leaves out what stands in the body of an `impl` or a trait.
    fn leave_out_items(&mut self, node: Node) {
        let Some(body) = node.child_by_field_name("body") else { return };
        let mut w = body.walk();
        for item in body.named_children(&mut w) {
            self.left_out.extend(self.symbols_of(item));
        }
    }

    /// Whether a `#[cfg(..)]` above the item or an inline module around it leaves it out of the build that is read.
    fn cfg_off(&self) -> bool {
        self.in_left_out || self.above.iter().any(|text| text.strip_prefix("#[cfg(").and_then(|text| text.trim_end().strip_suffix(")]")).is_some_and(|cfg| cfg_holds(cfg) == Some(false)))
    }

    fn record_proc_macro_derive(&mut self, node: Node) {
        if !self.mod_stack.is_empty() && !node.parent().is_some_and(|p| matches!(p.kind(), "source_file" | "declaration_list")) {
            return;
        }
        for raw in self.above.clone() {
            if let Some(rest) = raw.split("proc_macro_derive").nth(1) {
                if let Some(inner) = rest.trim_start().strip_prefix('(') {
                    let ident: String = inner.trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                    if !ident.is_empty() {
                        let exp = if self.mod_stack.is_empty() { ident } else { format!("{}::{ident}", self.mod_stack.join("::")) };
                        self.exports.push(Export { name: format!("@derive:{exp}"), local: None, from: None });
                        self.exports.push(Export { name: exp.clone(), local: Some(exp), from: None });
                    }
                }
            }
        }
    }

    fn record_zero_arg_macro(&mut self, node: Node) {
        let Some(name_node) = node.child_by_field_name("name") else { return };
        let name = self.clean_ident(name_node);
        // Record `#[macro_export] macro_rules! name` so `RustWorkspace` exports it at the crate root.
        let mut cur = node.prev_sibling();
        while let Some(sib) = cur {
            if sib.kind() == "attribute_item" {
                if self.text(sib).contains("macro_export") {
                    self.exports.push(Export { name: format!("@macro_export:{name}"), local: Some(name.clone()), from: None });
                    break;
                }
            } else if !matches!(sib.kind(), "line_comment" | "block_comment") {
                break;
            }
            cur = sib.prev_sibling();
        }
        let mut w = node.walk();
        for child in node.named_children(&mut w) {
            if child.kind() == "macro_rule" {
                let Some(left) = child.child_by_field_name("left") else { continue };
                let Some(right) = child.child_by_field_name("right") else { continue };
                if self.text(left).trim() == "()" {
                    let rtext = self.text(right).trim();
                    if rtext.len() >= 2 && rtext.starts_with('{') && rtext.ends_with('}') {
                        let body = rtext[1..rtext.len() - 1].to_string();
                        self.record_zero_arg_macro_exports(&name, &body);
                        return;
                    }
                }
            }
        }
    }

    /// Captures `mod` and `pub use` items inside a zero-arg `macro_rules! name { () => { ... }; }` definition
    /// as hidden metadata so cross-file invocations (`#[macro_use] mod crate_root; crate_root!();`) can expand them.
    fn record_zero_arg_macro_exports(&mut self, macro_name: &str, body: &str) {
        if !body.contains("mod ") && !body.contains("use ") {
            return;
        }
        if self.macro_parser.is_none() {
            let mut p = Parser::new();
            p.set_language(&tree_sitter_rust::LANGUAGE.into()).expect("rust grammar");
            self.macro_parser = Some(p);
        }
        let Some(tree) = self.macro_parser.as_mut().unwrap().parse(body, None) else { return };
        let bytes = body.as_bytes();
        let mut w = tree.root_node().walk();
        for child in tree.root_node().named_children(&mut w) {
            match child.kind() {
                "mod_item" => {
                    if let Some(n) = child.child_by_field_name("name") {
                        let m = strip_raw(n.utf8_text(bytes).unwrap_or(""));
                        if !m.is_empty() {
                            if child.child_by_field_name("body").is_some() {
                                self.exports.push(Export {
                                    name: format!("@m_inline:{macro_name}:{m}"),
                                    local: Some(m.to_string()),
                                    from: None,
                                });
                            } else {
                                let is_pub = {
                                    let mut cw = child.walk();
                                    child.children(&mut cw).any(|c| c.kind() == "visibility_modifier")
                                };
                                self.exports.push(Export {
                                    name: format!("@m_mod:{macro_name}:{m}"),
                                    local: Some(if is_pub { format!("pub:mod {m}") } else { format!("mod {m}") }),
                                    from: None,
                                });
                            }
                        }
                    }
                }
                "use_declaration" => {
                    let is_pub = {
                        let mut cw = child.walk();
                        child.children(&mut cw).any(|c| c.kind() == "visibility_modifier")
                    };
                    if is_pub {
                        if let Some(arg) = child.child_by_field_name("argument") {
                            let mut leaves = Vec::new();
                            flatten_use_bytes(arg, bytes, Vec::new(), &mut leaves);
                            for (segs, alias, is_glob) in leaves {
                                if segs.is_empty() {
                                    continue;
                                }
                                let spec = if is_glob { format!("{}::*", segs.join("::")) } else { segs.join("::") };
                                let local = if is_glob {
                                    "*".to_string()
                                } else {
                                    alias.unwrap_or_else(|| segs.last().cloned().unwrap_or_default())
                                };
                                if !local.is_empty() && local != "_" {
                                    self.exports.push(Export {
                                        name: format!("@m_re:{macro_name}:{local}"),
                                        local: Some(spec),
                                        from: None,
                                    });
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn handle_extern_crate(&mut self, node: Node) {
        let Some(name_node) = node.child_by_field_name("name") else { return };
        let crate_name = self.clean_ident(name_node);
        let local = node.child_by_field_name("alias").map(|a| self.clean_ident(a)).unwrap_or_else(|| crate_name.clone());
        if local == "_" {
            return;
        }
        let mod_prefix = if self.mod_stack.is_empty() { None } else { Some(self.mod_stack.join("::")) };
        let scoped_local = match &mod_prefix {
            Some(p) => format!("{p}::{local}"),
            None => local,
        };
        // Stored as hidden `@pub_extern:` metadata (with `from = None`) so `galpi edges` does not emit `extern crate` as a `use` edge.
        if self.has_visibility(node) {
            self.exports.push(Export { name: format!("@pub_extern:{scoped_local}"), local: Some(crate_name), from: None });
        } else {
            self.exports.push(Export { name: format!("@use:{scoped_local}"), local: Some(crate_name), from: None });
        }
    }

    /// A tuple a method of `ty` returns that holds `Self` (`-> (Self, SyntaxNode)`) holds `ty` there: the method returns the tuple written with `ty`, whose elements are the tuple's with `ty` for `Self`.
    fn own_tuple(&mut self, idx: usize, tuple: &str, ty: &str) {
        let mut own = String::new();
        let mut rest = tuple;
        while let Some(at) = rest.find("Self") {
            let alone = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            let whole = alone(rest[..at].chars().next_back()) && alone(rest[at + 4..].chars().next());
            own.push_str(&rest[..at]);
            own.push_str(if whole { ty } else { "Self" });
            rest = &rest[at + 4..];
        }
        own.push_str(rest);
        if own == tuple {
            return;
        }
        let rows: Vec<Typed> = self.facts.typed.iter().filter(|row| row.holder == tuple).map(|row| Typed { holder: own.clone(), name: row.name.clone(), of: if row.of == "Self" { ty.to_string() } else { row.of.clone() }, rank: row.rank }).collect();
        for row in rows {
            if !self.facts.typed.contains(&row) {
                self.facts.typed.push(row);
            }
        }
        self.facts.symbols[idx].returns = Some(own);
    }

    /// Reads Rust items (`mod`, `use`, `pub use`, `struct`, `enum`, `trait`, `fn`, `type`, nested `cfg_*!`)
    /// inside item-level macro invocations (`cfg_fs! { pub mod fs; }`, `newtype_index! { pub struct Id; }`, `bitflags! { ... }`)
    /// and zero-argument macros (`crate_root!()`).
    fn handle_item_macro(&mut self, node: Node) {
        let Some(macro_node) = node.child_by_field_name("macro") else { return };
        let macro_raw = self.text(macro_node);
        let macro_name = strip_raw(macro_raw.rsplit("::").next().unwrap_or(macro_raw));
        if SKIP_MACROS.contains(&macro_name) {
            return;
        }
        let mut w = node.walk();
        let Some(tt) = node.named_children(&mut w).find(|c| c.kind() == "token_tree") else { return };
        let raw_tt = self.text(tt).trim();
        // Zero-arg macro (`crate_root!()`): record `@m_call:` so `RustWorkspace` expands local or `#[macro_use] mod` definitions
        // without emitting macro-expanded `pub use` items as spurious source edges.
        if raw_tt == "()" {
            self.exports.push(Export { name: format!("@m_call:{macro_name}"), local: Some(macro_name.to_string()), from: None });
            return;
        }
        if raw_tt.len() >= 2 && raw_tt.starts_with('{') && raw_tt.ends_with('}') {
            let inner = &raw_tt[1..raw_tt.len() - 1];
            let has_item = ["mod ", "use ", "struct ", "enum ", "trait ", "fn ", "type ", "extern ", "impl ", "!"]
                .iter()
                .any(|kw| inner.contains(kw));
            if has_item {
                self.parse_and_walk_items(inner);
            }
            self.scan_macro_item_exports(tt);
        } else if raw_tt.len() >= 2 && raw_tt.starts_with('(') && raw_tt.ends_with(')') {
            // Record top-level uppercase type names passed to item-level definition macros (e.g. `impl_intern!(ConstId, ConstLoc);`,
            // `interned_slice!(TysStorage, Tys, StoredTys, ...);`) as fallback exports for `RustWorkspace`.
            self.scan_macro_paren_types(tt);
        }
    }

    /// A type an item-level macro makes: a fallback for path resolution (`@impl_type:`), and the row that leads from a resolved path to its members.
    fn macro_made_type(&mut self, name: String) {
        if self.mod_stack.is_empty() && self.top_defs.contains_key(&name) {
            return;
        }
        let exp = if self.mod_stack.is_empty() { name.clone() } else { format!("{}::{name}", self.mod_stack.join("::")) };
        self.exports.push(Export { name: format!("@impl_type:{exp}"), local: Some(exp.clone()), from: None });
        self.exports.push(Export { name: exp, local: Some(name), from: None });
    }

    fn scan_macro_paren_types(&mut self, tt: Node) {
        let mut w = tt.walk();
        let children: Vec<Node> = tt.children(&mut w).filter(|c| !matches!(c.kind(), "line_comment" | "block_comment")).collect();
        for (i, &c) in children.iter().enumerate() {
            if matches!(c.kind(), "identifier" | "type_identifier") {
                let prev = i.checked_sub(1).map(|p| self.text(children[p]));
                if matches!(prev, Some("::" | "." | ":")) {
                    continue;
                }
                let name = self.clean_ident(c);
                if name.starts_with(|ch: char| ch.is_ascii_uppercase()) && !is_rust_primitive(&name) {
                    self.macro_made_type(name);
                }
            }
        }
    }

    fn parse_and_walk_items(&mut self, snippet: &str) {
        if self.macro_parser.is_none() {
            let mut p = Parser::new();
            p.set_language(&tree_sitter_rust::LANGUAGE.into()).expect("rust grammar");
            self.macro_parser = Some(p);
        }
        let Some(tree) = self.macro_parser.as_mut().unwrap().parse(snippet, None) else { return };
        let bytes = snippet.as_bytes();
        let root = tree.root_node();
        self.walk_snippet_items(root, bytes);
    }

    fn walk_snippet_items(&mut self, node: Node, bytes: &[u8]) {
        let mut w = node.walk();
        for child in node.named_children(&mut w) {
            match child.kind() {
                "mod_item" => self.handle_mod_with(child, bytes),
                "use_declaration" => self.handle_use_with(child, bytes),
                "extern_crate_declaration" => self.handle_extern_crate_with(child, bytes),
                "struct_item" | "enum_item" | "trait_item" | "type_item" | "union_item" | "function_item" | "const_item" | "static_item" => {
                    if let Some(name_node) = child.child_by_field_name("name") {
                        let name = strip_raw(name_node.utf8_text(bytes).unwrap_or("")).to_string();
                        if !name.is_empty() {
                            let exp = if self.mod_stack.is_empty() { name } else { format!("{}::{name}", self.mod_stack.join("::")) };
                            self.exports.push(Export { name: exp.clone(), local: Some(exp), from: None });
                        }
                    }
                    if child.kind() == "enum_item" {
                        if let Some(en_node) = child.child_by_field_name("name") {
                            let en = strip_raw(en_node.utf8_text(bytes).unwrap_or(""));
                            let prefix = if self.mod_stack.is_empty() { en.to_string() } else { format!("{}::{en}", self.mod_stack.join("::")) };
                            if let Some(body) = child.child_by_field_name("body") {
                                let mut bw = body.walk();
                                for v in body.named_children(&mut bw) {
                                    if v.kind() == "enum_variant" {
                                        if let Some(vn) = v.child_by_field_name("name") {
                                            let vname = strip_raw(vn.utf8_text(bytes).unwrap_or(""));
                                            let scoped = format!("{prefix}::{vname}");
                                            self.exports.push(Export { name: scoped.clone(), local: Some(scoped), from: None });
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                "macro_invocation" => {
                    let mut mw = child.walk();
                    if let Some(tt) = child.named_children(&mut mw).find(|c| c.kind() == "token_tree") {
                        let raw = tt.utf8_text(bytes).unwrap_or("").trim();
                        if raw.len() >= 2 && raw.starts_with('{') && raw.ends_with('}') {
                            let inner = raw[1..raw.len() - 1].to_string();
                            self.parse_and_walk_items(&inner);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn scan_macro_item_exports(&mut self, tt: Node) {
        let mut children: Vec<Node> = Vec::new();
        let mut w = tt.walk();
        for c in tt.children(&mut w) {
            if !matches!(c.kind(), "line_comment" | "block_comment") {
                children.push(c);
            }
        }
        for i in 0..children.len() {
            let cur = children[i];
            if i + 1 < children.len() {
                let kw = self.text(cur);
                if matches!(kw, "struct" | "enum" | "trait" | "type" | "fn") && matches!(children[i + 1].kind(), "identifier" | "type_identifier") {
                    let name = self.clean_ident(children[i + 1]);
                    if !name.is_empty() {
                        let exp = if self.mod_stack.is_empty() { name } else { format!("{}::{name}", self.mod_stack.join("::")) };
                        self.exports.push(Export { name: exp.clone(), local: Some(exp), from: None });
                    }
                    continue;
                }
            }
            // DSL item declarations like `events! { PostInsertChar<'a, 'cx> { ... } }`: top-level UpperIdent followed by `<` or `{...}`.
            if matches!(cur.kind(), "identifier" | "type_identifier") {
                let name = self.clean_ident(cur);
                let prev = i.checked_sub(1).map(|p| self.text(children[p]));
                let next = children.get(i + 1).map(|n| self.text(*n));
                if name.starts_with(|ch: char| ch.is_ascii_uppercase())
                    && !matches!(prev, Some("::" | "." | ":" | "impl" | "for" | "where" | "as"))
                    && next.is_some_and(|t| t == "<" || t.starts_with('{'))
                {
                    self.macro_made_type(name);
                }
            }
        }
    }

    fn handle_extern_crate_with(&mut self, node: Node, bytes: &[u8]) {
        let Some(name_node) = node.child_by_field_name("name") else { return };
        let crate_name = strip_raw(name_node.utf8_text(bytes).unwrap_or("")).to_string();
        let local = node.child_by_field_name("alias").map(|a| strip_raw(a.utf8_text(bytes).unwrap_or("")).to_string()).unwrap_or_else(|| crate_name.clone());
        if local == "_" || crate_name.is_empty() {
            return;
        }
        let scoped_local = if self.mod_stack.is_empty() { local } else { format!("{}::{local}", self.mod_stack.join("::")) };
        let is_pub = {
            let mut w = node.walk();
            node.children(&mut w).any(|c| c.kind() == "visibility_modifier")
        };
        if is_pub {
            self.exports.push(Export { name: format!("@pub_extern:{scoped_local}"), local: Some(crate_name), from: None });
        } else {
            self.exports.push(Export { name: format!("@use:{scoped_local}"), local: Some(crate_name), from: None });
        }
    }

    fn handle_mod_with(&mut self, node: Node, bytes: &[u8]) {
        let Some(name_node) = node.child_by_field_name("name") else { return };
        let name = strip_raw(name_node.utf8_text(bytes).unwrap_or("")).to_string();
        let is_pub = {
            let mut w = node.walk();
            node.children(&mut w).any(|c| c.kind() == "visibility_modifier")
        };
        if let Some(body) = node.child_by_field_name("body") {
            let prefix = if self.mod_stack.is_empty() { name.clone() } else { format!("{}::{name}", self.mod_stack.join("::")) };
            self.exports.push(Export { name: prefix.clone(), local: Some(prefix.clone()), from: None });
            self.mod_stack.push(name);
            self.walk_snippet_items(body, bytes);
            self.mod_stack.pop();
        } else {
            let spec = format!("mod {name}");
            let scoped_local = if self.mod_stack.is_empty() { name.clone() } else { format!("{}::{name}", self.mod_stack.join("::")) };
            self.imports.push(Import { spec: spec.clone(), name: "*".to_string(), local: scoped_local.clone() });
            // Read preceding #[path = "..."] attribute inside the snippet.
            let mut cur = node.prev_sibling();
            while let Some(sib) = cur {
                if sib.kind() == "attribute_item" {
                    let raw = sib.utf8_text(bytes).unwrap_or("");
                    if let Some(rest) = raw.split("path").nth(1).map(str::trim_start).and_then(|s| s.strip_prefix('=')).map(str::trim_start) {
                        if let Some(inner) = rest.strip_prefix('"').and_then(|s| s.split('"').next()) {
                            self.exports.push(Export { name: format!("@path:{scoped_local}"), local: Some(inner.to_string()), from: None });
                            break;
                        }
                    }
                } else if !matches!(sib.kind(), "line_comment" | "block_comment") {
                    break;
                }
                cur = sib.prev_sibling();
            }
            self.exports.push(Export { name: format!("@mod:{scoped_local}"), local: Some(spec.clone()), from: None });
            if is_pub {
                self.exports.push(Export { name: scoped_local, local: None, from: Some((spec, "*".to_string())) });
            }
        }
    }

    fn handle_use_with(&mut self, node: Node, bytes: &[u8]) {
        let Some(arg) = node.child_by_field_name("argument") else { return };
        let is_pub = {
            let mut w = node.walk();
            node.children(&mut w).any(|c| c.kind() == "visibility_modifier")
        };
        let leading_colons = arg.utf8_text(bytes).unwrap_or("").trim_start().starts_with("::");
        let mut leaves = Vec::new();
        flatten_use_bytes(arg, bytes, Vec::new(), &mut leaves);
        self.record_use_leaves(leaves, leading_colons, is_pub);
    }

    fn handle_mod(&mut self, node: Node) {
        let Some(name_node) = node.child_by_field_name("name") else { return };
        let name = self.clean_ident(name_node);
        let is_pub = self.has_visibility(node);
        if let Some(body) = node.child_by_field_name("body") {
            // Inline module `mod foo { ... }`
            let prefix = if self.mod_stack.is_empty() { name.clone() } else { format!("{}::{name}", self.mod_stack.join("::")) };
            self.exports.push(Export { name: prefix.clone(), local: Some(prefix.clone()), from: None });
            self.mod_stack.push(name);
            let around = self.in_left_out;
            self.in_left_out = self.cfg_off();
            // Export direct items of inline module under `prefix::item` and attach container.
            let mut w = body.walk();
            for child in body.named_children(&mut w) {
                self.register_inline_mod_item(&prefix, child);
            }
            self.walk_children(body, None);
            self.in_left_out = around;
            self.mod_stack.pop();
        } else {
            // External module `mod foo;`
            let spec = format!("mod {name}");
            let scoped_local = if self.mod_stack.is_empty() { name.clone() } else { format!("{}::{name}", self.mod_stack.join("::")) };
            self.imports.push(Import { spec: spec.clone(), name: "*".to_string(), local: scoped_local.clone() });
            if let Some(override_path) = self.path_attr(node) {
                let kind = if self.cfg_off() { "@other_path" } else { "@path" };
                self.exports.push(Export { name: format!("{kind}:{scoped_local}"), local: Some(override_path), from: None });
            }
            self.exports.push(Export { name: format!("@mod:{scoped_local}"), local: Some(spec.clone()), from: None });
            if is_pub {
                self.exports.push(Export { name: scoped_local, local: None, from: Some((spec, "*".to_string())) });
            }
        }
    }

    fn register_inline_mod_item(&mut self, prefix: &str, item: Node) {
        let item_name = match item.kind() {
            "function_item" | "struct_item" | "enum_item" | "trait_item" | "type_item" | "union_item" | "const_item" | "static_item" => {
                item.child_by_field_name("name").map(|n| self.clean_ident(n))
            }
            _ => None,
        };
        let Some(name) = item_name else { return };
        let (line, end_line) = (item.start_position().row + 1, item.end_position().row + 1);
        if let Some(indices) = self.sym_by_span_name.get(&(line, end_line, name.clone())) {
            for &idx in indices {
                self.facts.symbols[idx].container = Some(prefix.to_string());
                self.facts.symbols[idx].binding = Some(Binding::Static);
            }
        }
        let full = format!("{prefix}::{name}");
        self.exports.push(Export { name: full.clone(), local: Some(full.clone()), from: None });
        // Members and written types of a type are held by its bare name, so a second row leads there.
        if matches!(item.kind(), "struct_item" | "enum_item" | "trait_item" | "type_item" | "union_item") {
            if let Some(body) = item.parent() {
                let lines = (body.start_position().row + 1, body.end_position().row + 1);
                self.block_uses.push(BlockUse { local: name.clone(), spec: format!("self::{full}"), lines, clear: true, row: String::new(), module: true });
            }
            self.exports.push(Export { name: full, local: Some(name), from: None });
        }
    }

    fn handle_use(&mut self, node: Node) {
        let Some(arg) = node.child_by_field_name("argument") else { return };
        let is_pub = self.has_visibility(node);
        let leading_colons = self.text(arg).trim_start().starts_with("::");
        let mut leaves = Vec::new();
        flatten_use_bytes(arg, self.text, Vec::new(), &mut leaves);
        if self.cfg_off() {
            self.left_out_uses.push((leaves, leading_colons, is_pub, self.mod_stack.clone()));
            return;
        }
        if self.above.iter().any(|text| text.starts_with("#[cfg(")) && leaves.iter().any(|(_, _, glob)| *glob) {
            self.built_globs.insert(self.mod_stack.join("::"));
        }
        self.record_use_leaves(leaves, leading_colons, is_pub);
    }

    /// `use`s that `#[cfg]` leaves out of the build: they bind only the names no other `use` in the same module binds (a `mod` may have the name of a function), and star imports only beside no other star under a `#[cfg]`.
    fn record_left_out_uses(&mut self) {
        for (leaves, leading_colons, is_pub, stack) in std::mem::take(&mut self.left_out_uses) {
            let scope = stack.join("::");
            let stack = std::mem::replace(&mut self.mod_stack, stack);
            for (segments, alias, glob) in leaves {
                let local = alias.as_ref().or(segments.last()).cloned().unwrap_or_default();
                let scoped = if scope.is_empty() { local.clone() } else { format!("{scope}::{local}") };
                let private = format!("@use:{scoped}");
                let bound = if glob { self.built_globs.contains(&scope) } else { self.exports.iter().any(|e| e.name == private || e.name == scoped && e.from.as_ref().is_some_and(|(from, _)| !from.starts_with("mod "))) };
                if !bound {
                    self.record_use_leaves(vec![(segments, alias, glob)], leading_colons, is_pub);
                } else if let Some(last) = segments.last() {
                    // The file still names the module, but binds nothing.
                    let spec = format!("{}{}{}", if leading_colons { "::" } else { "" }, segments.join("::"), if glob { "::*" } else { "" });
                    self.imports.push(Import { spec, name: if glob { "*".to_string() } else { last.clone() }, local: String::new() });
                }
            }
            self.mod_stack = stack;
        }
    }

    fn record_use_leaves(&mut self, leaves: Vec<(Vec<String>, Option<String>, bool)>, leading_colons: bool, is_pub: bool) {
        let mod_prefix = if self.mod_stack.is_empty() { None } else { Some(self.mod_stack.join("::")) };
        for (segments, alias, is_glob) in leaves {
            if segments.is_empty() {
                continue;
            }
            let base = segments.join("::");
            let base = if leading_colons { format!("::{base}") } else { base };
            let spec = if is_glob { format!("{base}::*") } else { base };
            if let Some(ref mp) = mod_prefix {
                if segments.first().map(String::as_str) == Some("super") || segments.first().map(String::as_str) == Some("self") {
                    self.exports.push(Export { name: format!("@inline_use:{spec}"), local: Some(mp.clone()), from: None });
                }
            }
            if is_glob {
                self.has_glob = true;
                self.imports.push(Import { spec: spec.clone(), name: "*".to_string(), local: "*".to_string() });
                if is_pub {
                    let exp_name = match &mod_prefix {
                        Some(p) => format!("{p}::*"),
                        None => "*".to_string(),
                    };
                    self.exports.push(Export { name: exp_name, local: None, from: Some((spec, "*".to_string())) });
                } else {
                    let exp_name = match &mod_prefix {
                        Some(p) => format!("@use_glob:{p}::*"),
                        None => "@use_glob:*".to_string(),
                    };
                    self.exports.push(Export { name: exp_name, local: Some(spec), from: None });
                }
            } else {
                let item = segments.last().cloned().unwrap_or_default();
                let local = match alias {
                    Some(a) if a == "_" => String::new(),
                    Some(a) => a,
                    None => item.clone(),
                };
                if !local.is_empty() && !self.local_types.is_empty() {
                    self.block_locals.insert(local.clone());
                    let (lines, around) = &self.block;
                    let row = format!("@use:{}", mod_prefix.as_ref().map_or_else(|| local.clone(), |p| format!("{p}::{local}")));
                    let clear = (mod_prefix.is_none() || !matches!(segments[0].as_str(), "self" | "super")) && !is_pub && lines.1 > 0 && !around.split(|c: char| !c.is_alphanumeric() && c != '_').any(|word| word == local);
                    self.block_uses.push(BlockUse { local: local.clone(), spec: spec.clone(), lines: *lines, clear, row, module: self.block_is_module });
                }
                self.imports.push(Import { spec: spec.clone(), name: item.clone(), local: local.clone() });
                if !local.is_empty() {
                    let scoped_local = match &mod_prefix {
                        Some(p) => format!("{p}::{local}"),
                        None => local.clone(),
                    };
                    if is_pub {
                        self.exports.push(Export { name: scoped_local, local: None, from: Some((spec, item)) });
                    } else {
                        self.exports.push(Export { name: format!("@use:{scoped_local}"), local: Some(spec), from: None });
                    }
                }
            }
        }
    }

    fn push_scoped_segments(&self, node: Node, out: &mut Vec<String>) {
        match node.kind() {
            "identifier" | "type_identifier" | "crate" | "super" | "self" => {
                out.push(self.clean_ident(node));
            }
            "scoped_identifier" | "scoped_type_identifier" => {
                if let Some(p) = node.child_by_field_name("path") {
                    self.push_scoped_segments(p, out);
                }
                if let Some(n) = node.child_by_field_name("name") {
                    out.push(self.clean_ident(n));
                }
            }
            "generic_type" => {
                if let Some(t) = node.child_by_field_name("type") {
                    self.push_scoped_segments(t, out);
                }
            }
            _ => {}
        }
    }

    fn handle_impl(&mut self, node: Node) {
        let target_type = node.child_by_field_name("type").and_then(|t| self.type_name(t));
        let trait_name = node.child_by_field_name("trait").and_then(|t| self.type_name(t));
        if let (Some(tr), Some(outer)) = (&trait_name, node.child_by_field_name("type").filter(|t| t.kind() == "generic_type")) {
            if let Some(inner) = self.unwrapped(outer).filter(|inner| inner.id() != outer.id()).and_then(|t| self.type_name(t)) {
                self.wrapped_impls.insert((tr.clone(), inner));
            }
        }
        // `impl<N: Node> NodeExt for N {}`: whatever is a `Node` is a `NodeExt` too. With methods of its own the `impl` is what is called, not the trait.
        let empty = node.child_by_field_name("body").is_none_or(|body| {
            let mut w = body.walk();
            let none = !body.named_children(&mut w).any(|item| item.kind() == "function_item");
            none
        });
        if let (true, Some(tr), Some(param)) = (empty, &trait_name, node.child_by_field_name("type").filter(|t| t.kind() == "type_identifier" && self.impl_params(node).iter().any(|param| param == self.text(*t)))) {
            for bound in self.all_bounds(node, self.text(param)) {
                let Some(of) = self.type_name(bound).filter(|of| of != tr) else { continue };
                for (name, written) in [(&of, Some(bound)), (tr, node.child_by_field_name("trait"))] {
                    if !self.top_types.contains_key(name) {
                        let path = written.and_then(|t| self.type_path(t)).unwrap_or_else(|| name.clone());
                        self.external_holders.entry(name.clone()).or_insert(path);
                    }
                }
                // An `Option` of a `Node` reads the same as a `Node`, so these stop here (`OPTION_OWN`).
                self.facts.typed.extend(OPTION_OWN.iter().map(|name| Typed { holder: of.clone(), name: name.to_string(), of: String::new(), rank: 0 }));
                self.facts.typed.push(Typed { holder: of, name: String::new(), of: tr.clone(), rank: 0 });
            }
        }
        if let Some(ref ty) = target_type {
            if !self.top_types.contains_key(ty) {
                let path = node.child_by_field_name("type").and_then(|t| self.type_path(t)).unwrap_or_else(|| ty.clone());
                self.external_holders.entry(ty.clone()).or_insert(path);
            }
            if trait_name.is_none() && self.mod_stack.is_empty() {
                self.inherent_impl_types.insert(ty.clone());
            }
            if let Some(ref tr) = trait_name {
                // `impl Trait for Type` makes `Trait` an ancestor of `Type` so default trait methods resolve on `Type`.
                self.facts.typed.push(Typed { holder: ty.clone(), name: String::new(), of: tr.clone(), rank: 0 });
                if !self.top_types.contains_key(tr) {
                    let path = node.child_by_field_name("trait").and_then(|t| self.type_path(t)).unwrap_or_else(|| tr.clone());
                    self.external_holders.entry(tr.clone()).or_insert(path);
                }
            }
            // `impl<T: Show> Show for Shared<T>` holds only for some `T`. Where it does not, the method is the one `Shared` leads to through `Deref`, which another file writes.
            if let Some(tr) = &trait_name {
                let written = node.child_by_field_name("type").filter(|t| t.kind() == "generic_type");
                let passes = written.and_then(|t| self.first_type_argument(t)).is_some_and(|t| self.bound_nodes(node).get(self.text(t)).and_then(|bound| self.type_name(*bound)).as_ref() == Some(tr));
                if passes && !self.top_types.contains_key(ty) {
                    self.wrapped_impls.insert((tr.clone(), ty.clone()));
                }
            }
            // `impl Deref for Type { type Target = Other; }`: members `Type` lacks are looked up in `Other`, as method lookup does.
            if trait_name.as_deref() == Some("Deref") {
                if let Some(target) = self.assoc_type(node, "Target").and_then(|t| self.type_path(t)).filter(|t| !self.impl_params(node).contains(t)) {
                    self.facts.typed.push(Typed { holder: ty.clone(), name: String::new(), of: target, rank: 0 });
                    self.dereferenced.insert(ty.clone());
                }
            }
            // Adjust binding on impl methods: without `self_parameter` -> Static, with `self_parameter` -> Shared.
            // Also resolve `-> Self` to `ty` for inherent/trait impl methods.
            if let Some(body) = node.child_by_field_name("body") {
                let mut w = body.walk();
                for item in body.named_children(&mut w) {
                    if item.kind() == "function_item" {
                        let Some(name_node) = item.child_by_field_name("name") else { continue };
                        let fname = self.clean_ident(name_node);
                        let (line, end_line) = (item.start_position().row + 1, item.end_position().row + 1);
                        let has_self = item.child_by_field_name("parameters").is_some_and(|params| {
                            let mut pw = params.walk();
                            params.named_children(&mut pw).any(|p| {
                                p.kind() == "self_parameter"
                                    || (p.kind() == "parameter" && p.child_by_field_name("pattern").is_some_and(|pat| pat.kind() == "self"))
                            })
                        });
                        if let Some(indices) = self.sym_by_span_name.get(&(line, end_line, fname.clone())) {
                            for &idx in indices {
                                self.facts.symbols[idx].container = Some(ty.clone());
                                self.facts.symbols[idx].binding = Some(if has_self { Binding::Shared } else { Binding::Static });
                                if self.facts.symbols[idx].returns.as_deref() == Some("Self") {
                                    self.facts.symbols[idx].returns = Some(ty.clone());
                                } else if let Some(tuple) = self.facts.symbols[idx].returns.clone().filter(|returns| returns.starts_with('(')) {
                                    self.own_tuple(idx, &tuple, &ty);
                                }
                                if let Some(ref tr) = trait_name {
                                    self.trait_impl_methods.push((idx, ty.clone(), tr.clone(), fname.clone()));
                                } else {
                                    self.inherent_methods.insert((ty.clone(), fname.clone()));
                                }
                            }
                        }
                    }
                }
            }
            if self.cfg_off() {
                self.leave_out_items(node);
            }
            let (inner, arguments) = (self.impl_inner(node), self.impl_arguments(node));
            let pointer = node.child_by_field_name("type").is_some_and(|written| self.unwrapped(written).is_none_or(|inner| inner.id() != written.id()));
            self.impl_stack.push(ImplInfo { target_type: ty.clone(), params: self.impl_params(node), inner, pointer, arguments });
        }
        if let Some(body) = node.child_by_field_name("body") {
            self.walk_children(body, None);
        }
        if target_type.is_some() {
            self.impl_stack.pop();
        }
    }

    /// The type an `impl` block writes for its associated type `name`.
    fn assoc_type<'t>(&self, node: Node<'t>, name: &str) -> Option<Node<'t>> {
        let body = node.child_by_field_name("body")?;
        let mut w = body.walk();
        let item = body.named_children(&mut w).find(|item| item.kind() == "type_item" && item.child_by_field_name("name").is_some_and(|n| self.text(n) == name));
        item?.child_by_field_name("type")
    }

    /// The type parameters an item declares (`T`, `U` in `fn f<'a, T, U: Shape>`), in order. Lifetimes and constants are left out.
    fn impl_params(&self, node: Node) -> Vec<String> {
        let Some(params) = node.child_by_field_name("type_parameters") else { return Vec::new() };
        let mut w = params.walk();
        params.named_children(&mut w).filter(|p| p.kind() == "type_parameter").filter_map(|p| p.child_by_field_name("name")).map(|n| self.clean_ident(n)).collect()
    }

    /// A trait's `-> Self` (also in `Option`, `Result` or a pointer) is the type the method is called on, not the trait.
    fn record_trait_selves(&mut self, node: Node) {
        let Some(body) = node.child_by_field_name("body") else { return };
        let mut w = body.walk();
        for item in body.named_children(&mut w).filter(|item| matches!(item.kind(), "function_item" | "function_signature_item")) {
            if item.child_by_field_name("return_type").and_then(|t| self.unwrapped(t)).is_some_and(|t| self.text(t) == "Self") {
                for idx in self.symbols_of(item) {
                    self.facts.symbols[idx].returns = Some("@this".to_string());
                }
            }
        }
    }

    /// The definitions read from an item.
    fn symbols_of(&self, item: Node) -> Vec<usize> {
        let Some(name) = item.child_by_field_name("name").map(|n| self.clean_ident(n)) else { return Vec::new() };
        self.sym_by_span_name.get(&(item.start_position().row + 1, item.end_position().row + 1, name)).cloned().unwrap_or_default()
    }

    /// A type with references, `Option`, `Result` and owning pointers taken off, the way types are read here.
    fn unwrapped<'t>(&self, mut node: Node<'t>) -> Option<Node<'t>> {
        loop {
            node = match node.kind() {
                "reference_type" => node.child_by_field_name("type")?,
                "generic_type" => {
                    let outer = node.child_by_field_name("type").map(|t| self.text(t)).unwrap_or("");
                    if !matches!(outer.rsplit("::").next(), Some("Option" | "Result" | "Box" | "Arc" | "Rc")) {
                        return Some(node);
                    }
                    self.first_type_argument(node)?
                }
                _ => return Some(node),
            };
        }
    }

    /// `fn find<N: Node>(&self) -> Option<N>` returns the type the call writes first (`x.find::<Name>()`), kept in `Call::arg`.
    fn record_passes(&mut self, node: Node) {
        let Some(returned) = node.child_by_field_name("return_type").and_then(|t| self.unwrapped(t)) else { return };
        let mut params = self.impl_params(node);
        if returned.kind() == "tuple_type" {
            params.extend(self.impl_stack.last().into_iter().flat_map(|up| up.params.clone()));
            self.record_generic_tuple(node, returned, &params);
            return;
        }
        let Some(first) = params.first() else { return };
        if returned.kind() != "type_identifier" || self.text(returned) != first.as_str() {
            return;
        }
        for idx in self.symbols_of(node) {
            self.facts.symbols[idx].passes = 1;
        }
    }

    /// `fn with<T>(root: &T) -> (Self, T)`: the elements that are no type parameter are known for every call.
    fn record_generic_tuple(&mut self, node: Node, tuple: Node, params: &[String]) {
        let ids: Vec<usize> = self.symbols_of(node).into_iter().filter(|&idx| self.facts.symbols[idx].returns.is_none()).collect();
        if ids.is_empty() {
            return;
        }
        let own = self.impl_stack.last().map(|up| up.target_type.clone());
        let mut w = tuple.walk();
        let elements: Vec<(usize, String)> = tuple.named_children(&mut w).filter(|c| !c.is_extra()).enumerate().filter_map(|(at, element)| Some((at, self.type_path(element)?))).collect();
        // Named by the function too: `T` in two signatures is two types.
        let holder = format!("{} {}", self.text(node.child_by_field_name("name").unwrap_or(node)), self.text(tuple));
        for (at, of) in elements.into_iter().filter(|(_, of)| !params.contains(of)) {
            let Some(of) = (if of == "Self" { own.clone() } else { Some(of) }) else { continue };
            self.facts.typed.push(Typed { holder: holder.clone(), name: at.to_string(), of, rank: 0 });
        }
        for idx in ids {
            self.facts.symbols[idx].returns = Some(holder.clone());
        }
    }

    /// The call that makes the value of an expression, through `?`, `.await`, parentheses, `Some(..)`, blocks and methods that hand on their object.
    fn made_by(&self, node: Node) -> Option<Made> {
        match node.kind() {
            "try_expression" | "await_expression" | "parenthesized_expression" => self.made_by(node.named_child(0)?),
            "reference_expression" => self.made_by(node.child_by_field_name("value")?),
            "block" => {
                let mut w = node.walk();
                let last = node.named_children(&mut w).filter(|c| !matches!(c.kind(), "line_comment" | "block_comment")).last()?;
                self.made_by(last)
            }
            "call_expression" => {
                let mut func = node.child_by_field_name("function")?;
                if func.kind() == "generic_function" {
                    func = func.child_by_field_name("function")?;
                }
                let name = match func.kind() {
                    "identifier" if matches!(self.text(func), "Some" | "Ok") => {
                        return self.made_by(node.child_by_field_name("arguments")?.named_child(0)?);
                    }
                    "identifier" => func,
                    "scoped_identifier" => func.child_by_field_name("name")?,
                    "field_expression" => {
                        let name = func.child_by_field_name("field")?;
                        let method = self.text(name);
                        if UNWRAP_METHODS.contains(&method) && !matches!(method, "lock" | "read" | "write") {
                            return self.made_by(func.child_by_field_name("value")?);
                        }
                        if RESULT_OF_CLOSURE.contains(&method) {
                            return self.closure_result(node);
                        }
                        name
                    }
                    _ => return None,
                };
                self.call_named(name).map(Made::Call)
            }
            _ => None,
        }
    }

    /// What the function given to `x.and_then(..)` returns: a closure's last expression, or the method a path names (`Name::cast`).
    fn closure_result(&self, node: Node) -> Option<Made> {
        let given = node.child_by_field_name("arguments")?.named_child(0)?;
        // `bool::then` hands its closure nothing. A `then` that hands it something is another type's (a stream's gives a stream).
        let method = node.child_by_field_name("function").and_then(|f| f.child_by_field_name("field")).map_or("", |f| self.text(f));
        if method == "then" && given.child_by_field_name("parameters").is_none_or(|params| params.named_child_count() > 0) {
            return None;
        }
        match given.kind() {
            "closure_expression" => self.made_by(given.child_by_field_name("body")?),
            "scoped_identifier" => {
                let path = given.child_by_field_name("path")?;
                let mut of = self.text(path).to_string();
                if of == "Self" {
                    of = self.impl_stack.last()?.target_type.clone();
                }
                let tail = of.rsplit("::").next().unwrap_or("");
                if !tail.starts_with(|c: char| c.is_ascii_uppercase()) || of.contains(['<', ' ', '\n']) {
                    return None;
                }
                Some(Made::Path(of, format!("{}()", self.clean_ident(given.child_by_field_name("name")?))))
            }
            _ => None,
        }
    }

    /// `x.and_then(|y| y.part())`: a value of this call is what the closure returns, so calls on it follow the call that ends the closure.
    /// `map` is left out: a type of the repository may have its own, and a `?` after it does not tell them apart (it may return a `Result` of its own type).
    fn record_closure_result(&mut self, node: Node, method: &str, name: Node) {
        if !RESULT_OF_CLOSURE.contains(&method) {
            return;
        }
        let Some(id) = self.call_named(name) else { return };
        let Some(made) = self.closure_result(node) else { return };
        // These give an iterator: only an element of it is what the closure returns.
        let whole = !matches!(method, "filter_map" | "map_while");
        self.closure_results.push((id, made, whole));
    }

    fn record_fn_params(&mut self, node: Node) {
        // Map type-parameter bounds (`<S: Shape>`, `where S: Shape`) so `items: &[S]` knows element type is `Shape`.
        let mut bounds: HashMap<String, String> = HashMap::new();
        if let Some(tps) = node.child_by_field_name("type_parameters") {
            let mut w = tps.walk();
            for tp in tps.named_children(&mut w) {
                if tp.kind() == "type_parameter" {
                    if let (Some(n), Some(b)) = (tp.child_by_field_name("name"), tp.child_by_field_name("bounds")) {
                        let mut bw = b.walk();
                        if let Some(tr) = b.named_children(&mut bw).find_map(|c| self.type_name(c)) {
                            bounds.insert(self.clean_ident(n), tr);
                        }
                    }
                }
            }
        }
        let mut nw = node.walk();
        for child in node.named_children(&mut nw) {
            if child.kind() == "where_clause" {
                let mut ww = child.walk();
                for pred in child.named_children(&mut ww) {
                    if pred.kind() == "where_predicate" {
                        if let (Some(l), Some(b)) = (pred.child_by_field_name("left"), pred.child_by_field_name("bounds")) {
                            let mut bw = b.walk();
                            if let Some(tr) = b.named_children(&mut bw).find_map(|c| self.type_name(c)) {
                                bounds.insert(self.clean_ident(l), tr);
                            }
                        }
                    }
                }
            }
        }
        let Some(params) = node.child_by_field_name("parameters") else { return };
        let mut pw = params.walk();
        for param in params.named_children(&mut pw) {
            if param.kind() == "parameter" {
                let Some(pat) = param.child_by_field_name("pattern") else { continue };
                let Some(ty) = param.child_by_field_name("type") else { continue };
                let Some(var) = self.pattern_ident(pat) else { continue };
                if let Some(t) = self.type_name(ty) {
                    let resolved = bounds.get(&t).cloned().unwrap_or(t);
                    if let Some(top) = self.local_types.last_mut() {
                        top.insert(var.clone(), resolved);
                    }
                }
                if let Some(el) = self.elem_type_name(ty) {
                    let resolved = bounds.get(&el).cloned().unwrap_or(el);
                    if let Some(top) = self.local_elems.last_mut() {
                        top.insert(var, resolved);
                    }
                }
            }
        }
    }

    fn pattern_ident(&self, node: Node) -> Option<String> {
        match node.kind() {
            "identifier" => Some(self.clean_ident(node)),
            "mut_pattern" | "ref_pattern" => {
                let mut w = node.walk();
                node.named_children(&mut w).next().and_then(|c| self.pattern_ident(c))
            }
            _ => None,
        }
    }

    fn record_local_closure(&mut self, node: Node) {
        let Some(closure) = node.child_by_field_name("value").filter(|v| v.kind() == "closure_expression") else { return };
        let Some(name) = node.child_by_field_name("pattern").and_then(|p| self.pattern_ident(p)) else { return };
        let Some(made) = closure.child_by_field_name("body").and_then(|b| self.made_by(b)) else { return };
        if let Some(&[idx]) = self.sym_by_span_name.get(&(node.start_position().row + 1, node.end_position().row + 1, name)).map(Vec::as_slice) {
            self.closures.insert(idx, made);
        }
    }

    fn record_let_binding(&mut self, node: Node) {
        let Some(pat) = node.child_by_field_name("pattern") else { return };
        let Some(var) = self.pattern_ident(pat) else { return };
        if let Some(ty) = node.child_by_field_name("type") {
            if let Some(t) = self.type_name(ty) {
                if let Some(top) = self.local_types.last_mut() {
                    top.insert(var.clone(), t);
                }
            }
            if let Some(el) = self.elem_type_name(ty) {
                if let Some(top) = self.local_elems.last_mut() {
                    top.insert(var.clone(), el);
                }
            }
            return;
        }
        let Some(val) = node.child_by_field_name("value") else { return };
        if let Some(t) = self.infer_expr_type(val) {
            if let Some(top) = self.local_types.last_mut() {
                top.insert(var, t);
            }
        }
    }

    fn record_for_binding(&mut self, node: Node) {
        let Some(pat) = node.child_by_field_name("pattern") else { return };
        let Some(val) = node.child_by_field_name("value") else { return };
        let Some(var) = self.pattern_ident(pat) else { return };
        if let Some(el) = self.infer_expr_elem_type(val) {
            if let Some(top) = self.local_types.last_mut() {
                top.insert(var, el);
            }
        }
    }

    fn infer_expr_elem_type(&self, node: Node) -> Option<String> {
        match node.kind() {
            "identifier" => self.lookup_local_elem(&self.clean_ident(node)),
            "reference_expression" => node.child_by_field_name("value").and_then(|v| self.infer_expr_elem_type(v)),
            "parenthesized_expression" => node.named_child(0).and_then(|v| self.infer_expr_elem_type(v)),
            "call_expression" => {
                if let Some(func) = node.child_by_field_name("function") {
                    if func.kind() == "field_expression" {
                        let m = func.child_by_field_name("field").map(|f| strip_raw(self.text(f))).unwrap_or("");
                        if ITER_METHODS.contains(&m) || UNWRAP_METHODS.contains(&m) {
                            return func.child_by_field_name("value").and_then(|v| self.infer_expr_elem_type(v));
                        }
                    }
                }
                None
            }
            _ => None,
        }
    }

    fn infer_expr_type(&self, node: Node) -> Option<String> {
        match node.kind() {
            "identifier" => self.lookup_local_type(&self.clean_ident(node)),
            "self" => self.impl_stack.last().map(|i| i.target_type.clone()),
            "struct_expression" => node.child_by_field_name("name").and_then(|n| self.type_name(n)),
            "reference_expression" => node.child_by_field_name("value").and_then(|v| self.infer_expr_type(v)),
            "try_expression" | "await_expression" | "parenthesized_expression" => node.named_child(0).and_then(|v| self.infer_expr_type(v)),
            "call_expression" => {
                let func = node.child_by_field_name("function")?;
                match func.kind() {
                    "field_expression" => {
                        let m = func.child_by_field_name("field").map(|f| strip_raw(self.text(f))).unwrap_or("");
                        if UNWRAP_METHODS.contains(&m) {
                            let recv = func.child_by_field_name("value")?;
                            return self.infer_expr_elem_type(recv).or_else(|| self.infer_expr_type(recv));
                        }
                        None
                    }
                    "scoped_identifier" => {
                        let method = func.child_by_field_name("name").map(|n| self.clean_ident(n))?;
                        let path = func.child_by_field_name("path")?;
                        let ty = self.type_name(path)?;
                        if matches!(method.as_str(), "new" | "default" | "from" | "with_capacity") || method == "clone" && matches!(ty.as_str(), "Arc" | "Rc") {
                            return Some(ty);
                        }
                        None
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn handle_call_expr(&mut self, node: Node) {
        let Some(mut func) = node.child_by_field_name("function") else { return };
        while func.kind() == "parenthesized_expression" {
            let Some(inner) = func.named_child(0) else { return };
            func = inner;
        }
        if func.kind() == "generic_function" {
            let written = self.first_type_argument(func).filter(|t| self.text(*t) != "_").and_then(|t| self.type_path(t));
            let Some(inner) = func.child_by_field_name("function") else { return };
            func = inner;
            let name = func.child_by_field_name("name").or_else(|| func.child_by_field_name("field")).unwrap_or(func);
            if let (Some(written), Some(id)) = (written, self.call_named(name)) {
                self.facts.calls[id].arg = Some(written);
            }
        }

        match func.kind() {
            "identifier" => {
                let name = self.clean_ident(func);
                // `Self(x)` inside `impl Type` links directly to `struct Type` in the same file.
                if name == "Self" {
                    if let Some(ty) = self.impl_stack.last().map(|i| i.target_type.clone()) {
                        if let Some(&sym_idx) = self.top_types.get(&ty) {
                            if let Some(id) = self.call_named(func) {
                                self.facts.calls[id].target = Some(sym_idx);
                            }
                        }
                    }
                }
            }
            "field_expression" => {
                // Propagate element types into iterator-combinator closures: `items.iter().map(|s| s.area())`!
                let Some(field) = func.child_by_field_name("field") else { return };
                let method = self.clean_ident(field);
                self.use_given(node, func, &method, field);
                self.record_closure_result(node, &method, field);
                let value = func.child_by_field_name("value");
                if let (Some(id), Some(value)) = (self.call_named(field), value) {
                    // `Arc::new(x)` is read as x (rules/rust.scm), but cloning it is not the method of x.
                    if method == "clone" && value.kind() == "identifier" && self.lookup_local_type(&self.clean_ident(value)).is_some_and(|of| matches!(of.as_str(), "Arc" | "Rc")) {
                        let c = &mut self.facts.calls[id];
                        (c.via, c.value, c.field) = (None, None, None);
                        return;
                    }
                    if self.text[value.start_byte()..].iter().skip_while(|c| matches!(c, b'(' | b'*' | b'&')).take(4).eq(b"self") {
                        self.on_self.insert(id);
                    }
                }
                // If receiver is an `unwrap`/`expect`/`as_ref` chain, wire `via` from inferred type!
                if let Some(recv) = func.child_by_field_name("value") {
                    if let Some(inferred) = self.infer_expr_type(recv) {
                        if let Some(id) = self.call_named(field) {
                            let c = &mut self.facts.calls[id];
                            if c.target.is_none() && c.via.is_none() && c.value.is_none() {
                                c.via = Some(inferred);
                                c.receiver = None;
                            }
                        }
                    }
                    if CLOSURE_ELEM_METHODS.contains(&method.as_str()) {
                        if let Some(elem_ty) = self.infer_expr_elem_type(recv) {
                            if let Some(args) = node.child_by_field_name("arguments") {
                                if let Some(first_arg) = args.named_child(0) {
                                    if first_arg.kind() == "closure_expression" {
                                        self.inject_closure_param_type(first_arg, &elem_ty);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            "scoped_identifier" => {
                let Some(name_node) = func.child_by_field_name("name") else { return };
                let Some(path_node) = func.child_by_field_name("path") else { return };
                let method = self.clean_ident(name_node);
                self.wire_scoped_call(path_node, &method, name_node);
                // `Type::from(x)` is a `Type` whichever `From` it is.
                if let Some(id) = self.call_named(name_node).filter(|_| method == "from") {
                    if let Some(of) = self.type_path(path_node).filter(|of| of != "Self" && of.rsplit("::").next().is_some_and(|last| last.starts_with(|c: char| c.is_ascii_uppercase()))) {
                        self.closure_results.push((id, Made::Path(of, "from()".to_string()), true));
                    }
                }
                if let (Some(arguments), Some(id)) = (node.child_by_field_name("arguments"), self.call_named(name_node)) {
                    self.hand_closures(arguments, id, &method, "=", false);
                }
            }
            _ => {}
        }
    }

    /// The name and written type of each type parameter's first bound (`<S: Shape>`, `where S: Shape`), of a function or an `impl`.
    fn bound_nodes<'t>(&self, item: Node<'t>) -> HashMap<String, Node<'t>> {
        let mut found = HashMap::new();
        let mut w = item.walk();
        for list in item.named_children(&mut w).filter(|child| matches!(child.kind(), "type_parameters" | "where_clause")) {
            let mut lw = list.walk();
            for one in list.named_children(&mut lw) {
                let name = one.child_by_field_name(if list.kind() == "where_clause" { "left" } else { "name" });
                let bound = one.child_by_field_name("bounds").and_then(|bounds| {
                    let mut bw = bounds.walk();
                    bounds.named_children(&mut bw).find(|bound| !matches!(bound.kind(), "lifetime" | "removed_trait_bound"))
                });
                if let (Some(name), Some(bound)) = (name, bound) {
                    found.entry(self.text(name).to_string()).or_insert(bound);
                }
            }
        }
        found
    }

    /// Every trait written as a bound of a type parameter (`<N: Node + Clone>`, `where N: Node`).
    fn all_bounds<'t>(&self, item: Node<'t>, param: &str) -> Vec<Node<'t>> {
        let mut found = Vec::new();
        let mut w = item.walk();
        for list in item.named_children(&mut w).filter(|child| matches!(child.kind(), "type_parameters" | "where_clause")) {
            let mut lw = list.walk();
            for one in list.named_children(&mut lw) {
                let name = one.child_by_field_name(if list.kind() == "where_clause" { "left" } else { "name" });
                if let Some(bounds) = one.child_by_field_name("bounds").filter(|_| name.is_some_and(|name| self.text(name) == param)) {
                    let mut bw = bounds.walk();
                    found.extend(bounds.named_children(&mut bw).filter(|bound| !matches!(bound.kind(), "lifetime" | "removed_trait_bound")));
                }
            }
        }
        found
    }

    /// The parameters a written closure type takes (`impl FnOnce(&mut Builder)`, `&dyn Fn(&T)`, `fn(T)`, `for<'a> Fn(&'a T)`, or a type parameter bound by one).
    fn closure_type<'t>(&self, mut node: Node<'t>, bounds: &HashMap<String, Node<'t>>) -> Option<Node<'t>> {
        for _ in 0..6 {
            node = match node.kind() {
                "function_type" => return node.child_by_field_name("parameters"),
                "abstract_type" | "dynamic_type" => node.child_by_field_name("trait")?,
                "higher_ranked_trait_bound" => node.child_by_field_name("type")?,
                "bounded_type" => node.named_child(0)?,
                "type_identifier" => *bounds.get(self.text(node))?,
                "reference_type" | "generic_type" => self.unwrapped(node).filter(|inner| inner.id() != node.id())?,
                _ => return None,
            };
        }
        None
    }

    /// `fn add(&self, id: Id, f: impl FnOnce(&mut Builder))` hands `Builder` to the closure: a property `add(1:0)` of the type the method is on.
    /// A function without `self` is called by its path, so its arguments are counted apart (`add(=1:0)`).
    fn record_handed(&mut self, node: Node) {
        let header = self.text(node).split('{').next().unwrap_or("");
        if !(header.contains("Fn") || header.contains(": fn(")) {
            return;
        }
        let (Some(name), Some(params)) = (node.child_by_field_name("name").map(|n| self.clean_ident(n)), node.child_by_field_name("parameters")) else { return };
        let mut above = node.parent();
        while above.is_some_and(|up| !matches!(up.kind(), "impl_item" | "trait_item" | "block" | "source_file" | "mod_item")) {
            above = above.and_then(|up| up.parent());
        }
        let own = above.filter(|up| matches!(up.kind(), "impl_item" | "trait_item"));
        let holder = match own.map(|up| (up.kind(), up)) {
            Some(("trait_item", up)) => up.child_by_field_name("name").map(|n| self.clean_ident(n)),
            Some((_, up)) => up.child_by_field_name("type").and_then(|t| self.type_name(t)),
            None if above.is_some_and(|up| up.kind() == "source_file") => Some(String::new()),
            None => None,
        };
        let Some(holder) = holder else { return };
        let mut bounds = self.bound_nodes(node);
        let generic: HashSet<String> = own.map(|up| self.impl_params(up)).unwrap_or_default().into_iter().chain(self.impl_params(node)).collect();
        if let Some(up) = own {
            for (name, bound) in self.bound_nodes(up) {
                bounds.entry(name).or_insert(bound);
            }
        }
        let mut w = params.walk();
        let written: Vec<Node> = params.named_children(&mut w).filter(|p| matches!(p.kind(), "parameter" | "self_parameter")).collect();
        let mark = if written.first().is_some_and(|p| p.kind() == "self_parameter") { "" } else { "=" };
        for (at, param) in written.iter().filter(|p| p.kind() == "parameter").enumerate() {
            let Some(takes) = param.child_by_field_name("type").and_then(|t| self.closure_type(t, &bounds)) else { continue };
            let mut tw = takes.walk();
            for (nth, taken) in takes.named_children(&mut tw).enumerate() {
                let Some(of) = self.unwrapped(taken) else { continue };
                let of = match self.text(of) {
                    "Self" if own.is_some_and(|up| up.kind() == "trait_item") => "@this".to_string(),
                    "Self" => holder.clone(),
                    // `Self::Item` in a trait is what the trait bounds it by (`type Item: Shape;`).
                    // Only for calls on the trait itself: a type implementing it writes its own.
                    text if text.starts_with("Self::") => {
                        if let Some(of) = own.and_then(|up| self.assoc_bound(up, &text[6..])) {
                            self.facts.typed.push(Typed { holder: holder.clone(), name: format!("{name}!({mark}{at}:{nth})"), of, rank: 0 });
                        }
                        continue;
                    }
                    text if generic.contains(text) => match bounds.get(text).and_then(|bound| self.type_path(*bound)) {
                        Some(bound) => bound,
                        None => continue,
                    },
                    _ => match self.named_type(of) {
                        Some(of) => of,
                        None => continue,
                    },
                };
                if own.is_some_and(|up| up.kind() == "trait_item") {
                    self.facts.typed.push(Typed { holder: holder.clone(), name: format!("{name}!({mark}{at}:{nth})"), of: of.clone(), rank: 0 });
                }
                self.facts.typed.push(Typed { holder: holder.clone(), name: format!("{name}({mark}{at}:{nth})"), of, rank: 0 });
            }
        }
    }

    /// The trait that bounds an associated type of a trait (`type Item: Shape;`).
    fn assoc_bound(&self, item: Node, name: &str) -> Option<String> {
        let body = item.child_by_field_name("body").filter(|_| item.kind() == "trait_item")?;
        let mut w = body.walk();
        let found = body.named_children(&mut w).find(|one| one.kind() == "associated_type" && one.child_by_field_name("name").is_some_and(|n| self.text(n) == name))?;
        self.type_path(found.child_by_field_name("bounds")?.named_child(0)?)
    }

    /// The path of a written type that names one type (`Circle`, `ast::Expr<T>`, `dyn Shape`), not a collection, tuple or primitive.
    fn named_type(&self, node: Node) -> Option<String> {
        match node.kind() {
            "type_identifier" | "scoped_type_identifier" | "generic_type" | "dynamic_type" | "abstract_type" => {
                let path = self.type_path(node)?;
                let last = path.rsplit("::").next().unwrap_or(&path);
                (!matches!(last, "String" | "Vec" | "Option" | "Result" | "Box" | "Arc" | "Rc" | "Self") && !path.starts_with("Self::")).then_some(path)
            }
            _ => None,
        }
    }

    /// Fields of enum variants with several fields or named ones: a property `Variant:0` or `Variant:name` of the enum. A single unnamed field is `Variant`, read by the rule file.
    fn record_variants(&mut self, node: Node) {
        let (Some(holder), Some(body)) = (node.child_by_field_name("name").map(|n| self.clean_ident(n)), node.child_by_field_name("body")) else { return };
        let generic = self.impl_params(node);
        let mut w = body.walk();
        for variant in body.named_children(&mut w).filter(|v| v.kind() == "enum_variant") {
            let (Some(name), Some(fields)) = (variant.child_by_field_name("name").map(|n| self.clean_ident(n)), variant.child_by_field_name("body")) else { continue };
            let mut fw = fields.walk();
            let types: Vec<(String, Node)> = match fields.kind() {
                "field_declaration_list" => fields.named_children(&mut fw).filter_map(|f| Some((self.clean_ident(f.child_by_field_name("name")?), f.child_by_field_name("type")?))).collect(),
                _ => fields.children_by_field_name("type", &mut fw).enumerate().map(|(at, t)| (at.to_string(), t)).collect(),
            };
            if fields.kind() != "field_declaration_list" && types.len() < 2 {
                continue;
            }
            for (part, written) in types {
                let Some(of) = self.unwrapped(written).and_then(|t| if self.text(t) == "Self" { Some(holder.clone()) } else { self.named_type(t) }).filter(|of| !generic.contains(of)) else { continue };
                self.facts.typed.push(Typed { holder: holder.clone(), name: format!("{name}:{part}"), of, rank: 0 });
            }
        }
    }

    /// Fields of the file's top-level structs written with a type parameter of the struct (`inner: R`, `inner: Option<R>`) or a trait with more bounds (`Box<dyn Shape + Send>`),
    /// and the enum variants patterns name alone.
    fn record_generic_fields(&mut self, root: Node) {
        let mut w = root.walk();
        for item in root.named_children(&mut w).filter(|item| item.kind() == "enum_item") {
            let (Some(name), Some(body)) = (item.child_by_field_name("name").map(|n| self.clean_ident(n)), item.child_by_field_name("body")) else { continue };
            let opened = std::str::from_utf8(self.text).is_ok_and(|text| text.contains(&format!("{name}::*;")));
            if opened {
                let mut bw = body.walk();
                for variant in body.named_children(&mut bw).filter_map(|v| v.child_by_field_name("name")) {
                    self.open_variants.entry(self.clean_ident(variant)).and_modify(|of| *of = None).or_insert_with(|| Some(name.clone()));
                }
            }
        }
        for item in root.named_children(&mut w).filter(|item| item.kind() == "struct_item") {
            let params = self.impl_params(item);
            let (Some(name), Some(body)) = (item.child_by_field_name("name").map(|n| self.clean_ident(n)), item.child_by_field_name("body")) else { continue };
            let mut bw = body.walk();
            for field in body.named_children(&mut bw).filter(|f| f.kind() == "field_declaration") {
                let (Some(field_name), Some(written)) = (field.child_by_field_name("name"), field.child_by_field_name("type").and_then(|t| self.unwrapped(t))) else { continue };
                if let Some(at) = params.iter().position(|param| param == self.text(written)) {
                    self.generic_fields.insert((name.clone(), self.clean_ident(field_name)), at);
                } else if written.kind() == "bounded_type" {
                    if let Some(of) = written.named_child(0).and_then(|first| self.named_type(first)) {
                        self.facts.typed.push(Typed { holder: name.clone(), name: self.clean_ident(field_name), of, rank: 0 });
                    }
                }
            }
        }
    }

    /// Records what the names a node binds hold, in the innermost scope.
    fn bind_given(&mut self, node: Node, kind: &str) {
        match kind {
            "closure_expression" => {
                let mut held = self.closure_params.remove(&node.id()).unwrap_or_default();
                if let Some(params) = node.child_by_field_name("parameters") {
                    let mut w = params.walk();
                    for param in params.named_children(&mut w) {
                        self.bind_pattern(if param.kind() == "parameter" { param.child_by_field_name("pattern").unwrap_or(param) } else { param }, None);
                    }
                }
                if let Some(top) = self.given.last_mut() {
                    top.extend(held.drain(..).map(|(name, given)| (name, Some(given))));
                }
            }
            "match_arm" | "let_condition" | "let_declaration" | "for_expression" => {
                if let Some(pattern) = node.child_by_field_name("pattern") {
                    self.bind_pattern(pattern, None);
                }
            }
            _ => {}
        }
    }

    /// Records what the names of a pattern hold: the field of the variant or struct written around them, else nothing.
    fn bind_pattern(&mut self, node: Node, part: Option<(String, String)>) {
        let kind = node.kind();
        let mut w = node.walk();
        match kind {
            "identifier" | "shorthand_field_identifier" => {
                let name = strip_raw(self.text(node));
                // A name that holds nothing known matters only where it hides one that does.
                if part.is_some() || self.given.iter().any(|scope| scope.contains_key(name)) {
                    if let Some(top) = self.given.last_mut() {
                        top.insert(name.to_string(), part.map(|(of, path)| Given::Part(of, path)));
                    }
                }
            }
            "tuple_struct_pattern" => {
                let Some(ty) = node.child_by_field_name("type") else { return };
                let variant = match ty.kind() {
                    "scoped_identifier" => ty.child_by_field_name("path").and_then(|path| self.enum_path(path)).zip(ty.child_by_field_name("name").map(|name| self.clean_ident(name))),
                    _ => self.open_variants.get(self.text(ty)).cloned().flatten().map(|of| (of, self.text(ty).to_string())),
                };
                let unwraps = matches!(self.text(ty), "Some" | "Ok");
                let several = node.children(&mut w).any(|c| c.kind() == ",");
                let mut at = Some(0);
                for child in node.children(&mut node.walk()).filter(|c| c.id() != ty.id()) {
                    match child.kind() {
                        "," => at = at.map(|at| at + 1),
                        "remaining_field_pattern" => at = None,
                        _ if child.is_named() => {
                            let held = match (&variant, at) {
                                (Some((of, name)), Some(at)) => Some((of.clone(), if several { format!("{name}:{at}") } else { name.clone() })),
                                (None, _) if unwraps => part.clone(),
                                _ => None,
                            };
                            self.bind_pattern(child, held);
                        }
                        _ => {}
                    }
                }
            }
            "struct_pattern" => {
                let Some(ty) = node.child_by_field_name("type") else { return };
                // `Shape::Round { edge }` names a variant, `Circle { edge }` or `shape::Circle { edge }` a struct.
                let variant = (ty.kind() == "scoped_type_identifier")
                    .then(|| Some((self.enum_path(ty.child_by_field_name("path")?)?, self.clean_ident(ty.child_by_field_name("name")?))))
                    .flatten()
                    .filter(|(of, _)| of.rsplit("::").next().is_some_and(|last| last.starts_with(|c: char| c.is_ascii_uppercase())));
                let whole = if self.text(ty) == "Self" { self.impl_stack.last().map(|i| i.target_type.clone()) } else { self.type_path(ty) };
                for field in node.named_children(&mut w).filter(|c| c.kind() == "field_pattern") {
                    let Some(name) = field.child_by_field_name("name") else { continue };
                    let written = self.clean_ident(name);
                    let held = match (&variant, &whole) {
                        (Some((of, variant)), _) => Some((of.clone(), format!("{variant}:{written}"))),
                        (None, Some(of)) => Some((of.clone(), written)),
                        _ => None,
                    };
                    self.bind_pattern(field.child_by_field_name("pattern").unwrap_or(name), held);
                }
            }
            "match_pattern" => {
                if let Some(inner) = node.named_child(0) {
                    self.bind_pattern(inner, part);
                }
            }
            "mut_pattern" | "ref_pattern" | "reference_pattern" | "captured_pattern" | "or_pattern" => {
                for child in node.named_children(&mut w) {
                    self.bind_pattern(child, part.clone());
                }
            }
            "tuple_pattern" | "slice_pattern" => {
                for child in node.named_children(&mut w) {
                    self.bind_pattern(child, None);
                }
            }
            _ => {}
        }
    }

    /// What `*self` leads to in an `impl` on a pointer (`impl<S: Sink> Sink for Box<S>`, `for &mut S`): the written type, or the bounds of the type parameter.
    fn impl_inner(&mut self, node: Node) -> Option<String> {
        let written = node.child_by_field_name("type")?;
        let inner = self.unwrapped(written)?;
        if inner.id() == written.id() {
            return None;
        }
        if self.impl_params(node).iter().any(|name| name == self.text(inner)) { self.bounds_of(node, self.text(inner)) } else { self.named_type(inner) }
    }

    /// The type arguments an `impl` writes for its type (`impl<R: Read> Reader<R>`), a type parameter as its bounds.
    fn impl_arguments(&mut self, node: Node) -> Vec<Option<String>> {
        let params = self.impl_params(node);
        let Some(list) = node.child_by_field_name("type").and_then(|ty| ty.child_by_field_name("type_arguments")) else { return Vec::new() };
        let mut w = list.walk();
        let written: Vec<Node> = list.named_children(&mut w).filter(|one| one.kind() != "lifetime").collect();
        written
            .into_iter()
            .map(|one| {
                let one = self.unwrapped(one)?;
                if params.iter().any(|name| name == self.text(one)) { self.bounds_of(node, self.text(one)) } else { self.named_type(one) }
            })
            .collect()
    }

    /// The traits that bound a type parameter of an item. Several (`R: Read + Seek`) become one name whose ancestors they are.
    fn bounds_of(&mut self, item: Node, param: &str) -> Option<String> {
        let mut traits: Vec<String> = Vec::new();
        let mut w = item.walk();
        for list in item.named_children(&mut w).filter(|child| matches!(child.kind(), "type_parameters" | "where_clause")) {
            let field = if list.kind() == "where_clause" { "left" } else { "name" };
            let mut lw = list.walk();
            for one in list.named_children(&mut lw).filter(|one| one.child_by_field_name(field).is_some_and(|n| self.text(n) == param)) {
                let Some(bounds) = one.child_by_field_name("bounds") else { continue };
                let mut bw = bounds.walk();
                traits.extend(bounds.named_children(&mut bw).filter_map(|bound| self.named_type(bound)));
            }
        }
        traits.dedup();
        if traits.len() < 2 {
            return traits.pop();
        }
        let name = traits.join(" + ");
        if self.joined_bounds.insert(name.clone()) {
            self.facts.typed.extend(traits.into_iter().map(|of| Typed { holder: name.clone(), name: String::new(), of, rank: 0 }));
        }
        Some(name)
    }

    /// `self.field.method()` where the struct writes the field with its own type parameter: what the `impl` around the call writes for it.
    fn use_generic_field(&mut self, id: usize) {
        let call = &self.facts.calls[id];
        let (Some(via), Some(field)) = (&call.via, &call.field) else { return };
        let (first, rest) = field.split_once('.').map_or((field.as_str(), None), |(first, rest)| (first, Some(rest.to_string())));
        let Some(info) = self.impl_stack.last().filter(|info| info.target_type == *via) else { return };
        let Some(at) = self.generic_fields.get(&(via.clone(), first.to_string())) else { return };
        if let Some(Some(of)) = info.arguments.get(*at) {
            let call = &mut self.facts.calls[id];
            (call.via, call.field) = (Some(of.clone()), rest);
        }
    }

    /// The path of the enum in a variant's path (`ast::Expr` in `ast::Expr::Lit`), with `Self` read as the type the `impl` is for.
    fn enum_path(&self, path: Node) -> Option<String> {
        match self.text(path) {
            "Self" => self.impl_stack.last().map(|i| i.target_type.clone()),
            text => text.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | ':')).then(|| text.to_string()),
        }
    }

    /// The call `x.f.method()`, or closures handed to it, on names whose type a closure parameter or a pattern gives.
    fn use_given(&mut self, call: Node, func: Node, method: &str, field: Node) {
        let mut path = Vec::new();
        let mut at = func.child_by_field_name("value");
        while let Some(field) = at.filter(|node| node.kind() == "field_expression") {
            let Some(name) = field.child_by_field_name("field") else { return };
            path.insert(0, self.clean_ident(name));
            at = field.child_by_field_name("value");
        }
        let name = at.filter(|node| node.kind() == "identifier").map(|node| strip_raw(self.text(node)));
        let given = name.and_then(|name| self.given.iter().rev().find_map(|scope| scope.get(name))).cloned().flatten();
        let of_self = at.is_some_and(|node| node.kind() == "self") && !path.is_empty() && !self.generic_fields.is_empty();
        let deref_self = path.is_empty() && at.is_some_and(|node| self.is_deref_self(node));
        let arguments = call.child_by_field_name("arguments").filter(|list| {
            let mut w = list.walk();
            let found = list.named_children(&mut w).any(|argument| argument.kind() == "closure_expression");
            found
        });
        // Most calls have none of these.
        if given.is_none() && !of_self && !deref_self && arguments.is_none() {
            return;
        }
        let Some(id) = self.call_named(field) else { return };
        if of_self {
            self.use_generic_field(id);
        }
        if deref_self {
            let call = &self.facts.calls[id];
            if call.target.is_none() && call.via.is_none() && call.value.is_none() && call.receiver.is_none() {
                // `**self` on a type that is not a pointer goes through its `Deref`.
                let once = at.is_some_and(|node| self.text(node) == "(*self)");
                if let Some(of) = self.impl_stack.last().and_then(|info| info.inner.clone().or_else(|| (once && !info.pointer).then(|| info.target_type.clone()))) {
                    self.facts.calls[id].via = Some(of);
                }
            }
        }
        if let Some(name) = name {
            let call = &self.facts.calls[id];
            let open = call.target.is_none() && call.via.is_none() && call.value.is_none() && !call.lexical && call.receiver.as_ref().is_none_or(|receiver| *receiver == name);
            let start = match given {
                Some(Given::Part(..)) if path.is_empty() && BOXED_OWN.contains(&method) => None,
                Some(Given::Part(of, part)) if open => Some((Some(of), None, Some(part))),
                Some(Given::Handed(from, part)) if open => self.called_on(from).map(|(via, value, field)| {
                    let part = match &field {
                        Some(field) => format!("{field}.{part}"),
                        // On the trait itself, what it hands may be written with its associated types (`record_handed`).
                        None if via.as_ref().is_some_and(|of| self.is_trait_here(func, of)) => part.replacen('(', "!(", 1),
                        None => part,
                    };
                    (via, value, Some(part))
                }),
                Some(Given::Inside) => {
                    let call = &mut self.facts.calls[id];
                    if let Some(at) = call.field.as_ref().and_then(|field| field.rfind("[]")) {
                        call.field.as_mut().unwrap().replace_range(at..at + 2, INSIDE);
                    }
                    None
                }
                _ => None,
            };
            if let Some((via, value, field)) = start {
                let call = &mut self.facts.calls[id];
                (call.via, call.value, call.receiver) = (via, value, None);
                call.field = field.map(|field| if path.is_empty() { field } else { format!("{field}.{}", path.join(".")) });
            }
        }
        let Some(arguments) = arguments else { return };
        let inside = OPTION_OR_ITER.contains(&method) && func.child_by_field_name("value").is_some_and(|value| !self.iterates(value));
        self.hand_closures(arguments, id, method, "", inside);
    }

    /// `(*self)` or `(**self)`.
    fn is_deref_self(&self, node: Node) -> bool {
        node.kind() == "parenthesized_expression" && matches!(self.text(node), "(*self)" | "(**self)" | "(***self)")
    }

    /// Whether a type name is a trait around a node: the trait whose body it is in, or a bound of a type parameter.
    fn is_trait_here(&self, node: Node, of: &str) -> bool {
        std::iter::successors(node.parent(), |up| up.parent()).any(|up| match up.kind() {
            "trait_item" => up.child_by_field_name("name").is_some_and(|name| self.text(name) == of),
            "function_item" | "impl_item" => self.bound_nodes(up).values().any(|bound| self.type_path(*bound).as_deref() == Some(of)),
            _ => false,
        })
    }

    /// Notes what the closures among a call's arguments are handed, for when the walk enters them.
    fn hand_closures(&mut self, arguments: Node, id: usize, name: &str, mark: &str, inside: bool) {
        let mut w = arguments.walk();
        for (at, closure) in arguments.named_children(&mut w).filter(|a| !matches!(a.kind(), "line_comment" | "block_comment")).enumerate().filter(|(_, a)| a.kind() == "closure_expression") {
            let Some(params) = closure.child_by_field_name("parameters") else { continue };
            let mut pw = params.walk();
            let mut held = Vec::new();
            for (nth, param) in params.named_children(&mut pw).enumerate() {
                if let Some(name_of) = self.pattern_ident(param) {
                    // The closures of the standard iterator methods are read by the rule file.
                    if inside {
                        held.push((name_of, Given::Inside));
                    } else if !CLOSURE_ELEM_METHODS.contains(&name) {
                        held.push((name_of, Given::Handed(id, format!("{name}({mark}{at}:{nth})"))));
                    }
                }
            }
            self.closure_params.insert(closure.id(), held);
        }
    }

    /// Whether a chain starts an iterator (`xs.iter().rev()`), so a closure after it gets elements.
    fn iterates(&self, mut node: Node) -> bool {
        while node.kind() == "call_expression" {
            let Some(func) = node.child_by_field_name("function").filter(|f| f.kind() == "field_expression") else { return false };
            if !func.child_by_field_name("field").is_some_and(|f| matches!(self.text(f), "as_ref" | "as_mut" | "as_deref" | "as_deref_mut" | "cloned" | "copied" | "clone" | "take" | "ok" | "filter" | "inspect")) {
                return ITER_METHODS.contains(&func.child_by_field_name("field").map_or("", |f| self.text(f)));
            }
            let Some(value) = func.child_by_field_name("value") else { return false };
            node = value;
        }
        false
    }

    /// The type a call is made on, as a start for other calls: type, producing call and property path.
    fn called_on(&self, id: usize) -> Option<(Option<String>, Option<usize>, Option<String>)> {
        let call = &self.facts.calls[id];
        if let Some(target) = call.target {
            return Some((Some(self.facts.symbols[target].container.clone().unwrap_or_default()), None, None));
        }
        if call.via.is_some() || call.value.is_some() {
            return Some((call.via.clone(), call.value, call.field.clone()));
        }
        call.receiver.clone().filter(|name| name.rsplit("::").next().is_some_and(|last| last.starts_with(|c: char| c.is_ascii_uppercase()))).map(|name| (Some(name), None, None))
    }

    fn inject_closure_param_type(&mut self, closure: Node, elem_ty: &str) {
        let Some(params) = closure.child_by_field_name("parameters") else { return };
        let Some(first) = params.named_child(0) else { return };
        let param_name = match first.kind() {
            "identifier" => Some(self.clean_ident(first)),
            "parameter" => first.child_by_field_name("pattern").and_then(|p| self.pattern_ident(p)),
            _ => None,
        };
        let Some(param_name) = param_name else { return };
        let (c_start, c_end) = (closure.start_position().row + 1, closure.end_position().row + 1);
        for c in &mut self.facts.calls {
            if c.line >= c_start && c.line <= c_end && !c.lexical && c.target.is_none() && c.via.is_none() && c.value.is_none() {
                if c.receiver.as_deref() == Some(param_name.as_str()) {
                    c.via = Some(elem_ty.to_string());
                    c.receiver = None;
                }
            }
        }
        // Also record on `local_types` for nested macro calls (e.g., `println!("{}", s.area())`).
        if let Some(top) = self.local_types.last_mut() {
            top.insert(param_name, elem_ty.to_string());
        }
    }

    fn wire_scoped_call(&mut self, path_node: Node, method: &str, name: Node) {
        let Some(cid) = self.call_named(name) else { return };
        // `<Circle as Shape>::area(c)` -> bracketed_type
        if path_node.kind() == "bracketed_type" {
            let mut w = path_node.walk();
            let types: Vec<String> = path_node.named_children(&mut w).filter_map(|c| self.type_name(c)).collect();
            if let Some(ty) = types.first() {
                // If an inherent method shadowed the trait impl on `ty` (moved to `"{ty} as {tr}"`), target it directly.
                let specific = types.get(1).and_then(|tr| self.find_member_in_file(&format!("{ty} as {tr}"), method));
                let c = &mut self.facts.calls[cid];
                if let Some(t) = specific {
                    c.target = Some(t);
                    c.via = None;
                } else {
                    c.via = Some(ty.clone());
                }
                c.receiver = None;
            }
            return;
        }
        let mut segs = Vec::new();
        self.push_scoped_segments(path_node, &mut segs);
        // `super::f()` in an inline module of this file (`mod tests { .. }`) names the file's own `f`.
        let depth = self.mod_stack.len();
        if depth > 0 && segs.len() >= depth && segs.iter().take(depth).all(|seg| seg == "super") {
            segs.drain(..depth);
            if let (true, Some(&target)) = (segs.is_empty(), self.top_defs.get(method)) {
                let c = &mut self.facts.calls[cid];
                (c.target, c.receiver, c.via) = (Some(target), None, None);
                return;
            }
        }
        if segs.is_empty() {
            return;
        }
        // `Self::new(1.0)` inside `impl Type`
        if segs.len() == 1 && segs[0] == "Self" {
            if let Some(ty) = self.impl_stack.last().map(|i| i.target_type.clone()) {
                let same_file_target = self.find_member_in_file(&ty, method);
                let c = &mut self.facts.calls[cid];
                c.receiver = None;
                if let Some(t) = same_file_target {
                    c.target = Some(t);
                    c.via = None;
                } else {
                    c.via = Some(ty.clone());
                }
            }
            return;
        }
        // Single segment: `Circle::new()`, `Kind::Boxy()`, `Shape::name()`, `util::helper()`, `shape::circle_area()`
        if segs.len() == 1 {
            let head = &segs[0];
            let line = path_node.start_position().row + 1;
            let bound_here = self.block_uses.iter().any(|one| one.local == *head && (one.lines.0..=one.lines.1).contains(&line));
            if self.top_types.contains_key(head) && !bound_here {
                let same_file_target = self.find_member_in_file(head, method);
                let c = &mut self.facts.calls[cid];
                c.receiver = None;
                if let Some(t) = same_file_target {
                    c.target = Some(t);
                    c.via = None;
                } else {
                    c.via = Some(head.clone());
                }
                return;
            }
            // Could be an imported type (`Circle::new`, `Kind::Boxy`, `Shape::name`) OR a module/crate (`util::helper`, `shape::circle_area`).
            // Set receiver = head; THROUGH_HOLDER handles imported types, and empty-spec `head.method` lets rust_scope + THROUGH_MODULE handle modules/crates!
            let c = &mut self.facts.calls[cid];
            c.receiver = Some(head.clone());
            c.via = None;
            self.scoped_calls_to_resolve.insert((format!("{head}.{method}"), method.to_string()));
            return;
        }
        // Multi-segment path: `crate::area::circle_area()`, `shape::units::to_cm()`, `shape::solid::Cube::new()`, `super::foo::bar()`
        let joined = segs.join("::");
        let c = &mut self.facts.calls[cid];
        c.receiver = Some(joined.clone());
        c.via = None;
        self.scoped_calls_to_resolve.insert((format!("{joined}.{method}"), method.to_string()));
        // Also allow resolving `joined` as a type holder (`shape::solid::Cube::new()` -> THROUGH_HOLDER with receiver = "shape::solid::Cube")!
        if let Some(last) = segs.last() {
            if last.starts_with(|ch: char| ch.is_ascii_uppercase()) {
                self.scoped_calls_to_resolve.insert((joined, last.clone()));
            }
        }
    }

    fn find_member_in_file(&self, holder: &str, name: &str) -> Option<usize> {
        let mut found = self
            .facts
            .symbols
            .iter()
            .enumerate()
            .filter(|(_, s)| s.container.as_deref() == Some(holder) && s.name == name && matches!(s.binding, Some(Binding::Static | Binding::Shared | Binding::Member)));
        let (first, _) = found.next()?;
        if found.next().is_none() { Some(first) } else { None }
    }

    /// Scans `macro_invocation` token trees for call sites per contract 4 (`vec![Circle::unit()]`, `println!("{}", s.area())`,
    /// `assert_eq!(util::helper(), 3)`, `matches!(c, Some(inner) if inner.radius() > 0.0)`, `twice!(to_cm(Meters(m)))`).
    fn handle_macro_invocation(&mut self, node: Node) {
        let Some(macro_node) = node.child_by_field_name("macro") else { return };
        let macro_raw = self.text(macro_node);
        let macro_name = strip_raw(macro_raw.rsplit("::").next().unwrap_or(macro_raw));
        if SKIP_MACROS.contains(&macro_name) {
            return;
        }
        let mut w = node.walk();
        let Some(tt) = node.named_children(&mut w).find(|c| c.kind() == "token_tree") else { return };

        // Special pattern-binding recognition for `matches!(expr, Some(inner) if ...)` so `inner.radius()` gets `expr`'s element type!
        let mut extra_locals: HashMap<String, String> = HashMap::new();
        if macro_name == "matches" {
            self.extract_matches_bindings(tt, &mut extra_locals);
        }
        let pushed = !extra_locals.is_empty();
        if pushed {
            self.local_types.push(extra_locals);
        }

        self.scan_token_tree(tt);

        if pushed {
            self.local_types.pop();
        }
    }

    fn extract_matches_bindings(&self, tt: Node, out: &mut HashMap<String, String>) {
        // Look for tokens: `<ident> , ... Some ( <inner> )`
        let mut tokens: Vec<Node> = Vec::new();
        let mut w = tt.walk();
        for c in tt.children(&mut w) {
            if !matches!(c.kind(), "(" | ")" | "[" | "]" | "{" | "}" | "line_comment" | "block_comment") {
                tokens.push(c);
            }
        }
        let Some(first_ident) = tokens.first().filter(|n| n.kind() == "identifier").map(|n| self.clean_ident(*n)) else { return };
        let Some(elem_ty) = self.lookup_local_elem(&first_ident).or_else(|| self.lookup_local_type(&first_ident)) else { return };
        for pair in tokens.windows(2) {
            if pair[0].kind() == "identifier" && matches!(self.text(pair[0]), "Some" | "Ok") && pair[1].kind() == "token_tree" && self.text(pair[1]).starts_with('(') {
                let mut iw = pair[1].walk();
                for inner in pair[1].children(&mut iw) {
                    if inner.kind() == "identifier" {
                        let name = self.clean_ident(inner);
                        if !matches!(name.as_str(), "ref" | "mut" | "_") {
                            out.insert(name, elem_ty.clone());
                            break;
                        }
                    }
                }
            }
        }
    }

    fn scan_token_tree(&mut self, tt: Node) {
        let mut children: Vec<Node> = Vec::new();
        let mut w = tt.walk();
        for c in tt.children(&mut w) {
            if !matches!(c.kind(), "line_comment" | "block_comment") {
                children.push(c);
            }
        }
        let mut i = 0;
        while i < children.len() {
            let cur = children[i];
            // Skip attribute groups `# [ ... ]` or `# ! [ ... ]`
            if self.text(cur) == "#" {
                if i + 1 < children.len() && children[i + 1].kind() == "token_tree" && self.text(children[i + 1]).starts_with('[') {
                    i += 2;
                    continue;
                }
                if i + 2 < children.len() && self.text(children[i + 1]) == "!" && children[i + 2].kind() == "token_tree" && self.text(children[i + 2]).starts_with('[') {
                    i += 3;
                    continue;
                }
            }
            if cur.kind() == "token_tree" {
                self.scan_token_tree(cur);
                i += 1;
                continue;
            }
            if cur.kind() == "identifier" {
                // Check if immediately followed by `(...)` or `:: <...> (...)`
                let next_is_call = (i + 1 < children.len() && children[i + 1].kind() == "token_tree" && self.text(children[i + 1]).starts_with('('))
                    || (i + 3 < children.len()
                        && self.text(children[i + 1]) == "::"
                        && self.text(children[i + 2]) == "<"
                        && children[i + 3..].iter().take(8).any(|n| n.kind() == "token_tree" && self.text(*n).starts_with('(')));
                if next_is_call {
                    let prev_text = i.checked_sub(1).map(|p| self.text(children[p]));
                    let blocked = prev_text.is_some_and(|p| NOT_CALL_BEFORE.contains(&p));
                    let is_macro = i + 1 < children.len() && self.text(children[i + 1]) == "!";
                    if !blocked && !is_macro {
                        let name = self.clean_ident(cur);
                        let line = cur.start_position().row + 1;
                        let caller = self.enclosing_caller(line);
                        if prev_text == Some(".") {
                            // Method call `recv.name(...)` inside macro args
                            let recv_node = i.checked_sub(2).map(|p| children[p]);
                            let (via, receiver) = match recv_node {
                                Some(r) if r.kind() == "self" => (self.impl_stack.last().map(|im| im.target_type.clone()), None),
                                Some(r) if r.kind() == "identifier" => {
                                    let rname = self.clean_ident(r);
                                    match self.lookup_local_type(&rname) {
                                        Some(ty) => (Some(ty), None),
                                        None => (None, Some(rname)),
                                    }
                                }
                                _ => (None, None),
                            };
                            self.push_macro_call(Call {
                                name,
                                line,
                                lexical: false,
                                caller,
                                target: None,
                                receiver,
                                via,
                                field: None,
                                value: None,
                                arg: None,
                                arity: None,
                                free: false,
                                outer: None,
                                expr: None,
                            }, cur.start_byte());
                        } else if prev_text == Some("::") {
                            // Path call `A::B::name(...)` inside macro args
                            let mut segs: Vec<String> = Vec::new();
                            let mut k = i - 1; // at "::"
                            while k >= 1 {
                                let seg_node = children[k - 1];
                                if matches!(seg_node.kind(), "identifier" | "crate" | "super" | "self") {
                                    segs.push(self.clean_ident(seg_node));
                                    if k >= 2 && self.text(children[k - 2]) == "::" {
                                        k -= 2;
                                    } else {
                                        break;
                                    }
                                } else {
                                    break;
                                }
                            }
                            segs.reverse();
                            let mut target = None;
                            let mut via = None;
                            let mut receiver = None;
                            if segs.len() == 1 && segs[0] == "Self" {
                                if let Some(ty) = self.impl_stack.last().map(|im| im.target_type.clone()) {
                                    target = self.find_member_in_file(&ty, &name);
                                    if target.is_none() {
                                        via = Some(ty);
                                    }
                                }
                            } else if segs.len() == 1 && self.top_types.contains_key(&segs[0]) {
                                target = self.find_member_in_file(&segs[0], &name);
                                if target.is_none() {
                                    via = Some(segs[0].clone());
                                }
                            } else if !segs.is_empty() {
                                let joined = segs.join("::");
                                receiver = Some(joined.clone());
                                self.scoped_calls_to_resolve.insert((format!("{joined}.{name}"), name.clone()));
                                if segs.len() > 1 && segs.last().is_some_and(|s| s.starts_with(|ch: char| ch.is_ascii_uppercase())) {
                                    self.scoped_calls_to_resolve.insert((joined, segs.last().unwrap().clone()));
                                }
                            }
                            self.push_macro_call(Call {
                                name,
                                line,
                                lexical: false,
                                caller,
                                target,
                                receiver,
                                via,
                                field: None,
                                value: None,
                                arg: None,
                                arity: None,
                                free: false,
                                outer: None,
                                expr: None,
                            }, cur.start_byte());
                        } else {
                            // Bare call `name(...)` inside macro args (`Meters(m)`, `to_cm(...)`, `render(...)`, `b(...)`, `lost(1)`)
                            let target = if name == "Self" {
                                self.impl_stack.last().and_then(|im| self.top_types.get(&im.target_type).copied())
                            } else {
                                self.find_local_def_in_caller(caller, &name, line)
                                    .or_else(|| self.find_inline_mod_def(&name))
                                    .or_else(|| self.top_defs.get(&name).copied())
                            };
                            if target.is_none() {
                                self.bare_names_to_scope.insert(name.clone());
                            }
                            self.push_macro_call(Call {
                                name,
                                line,
                                lexical: true,
                                caller,
                                target,
                                receiver: None,
                                via: None,
                                field: None,
                                value: None,
                                arg: None,
                                arity: None,
                                free: false,
                                outer: None,
                                expr: None,
                            }, cur.start_byte());
                        }
                    }
                }
            }
            i += 1;
        }
    }

    fn find_local_def_in_caller(&self, caller: Option<usize>, name: &str, call_line: usize) -> Option<usize> {
        let caller_idx = caller?;
        let (c_start, c_end) = (self.facts.symbols[caller_idx].line, self.facts.symbols[caller_idx].end_line);
        self.facts
            .symbols
            .iter()
            .enumerate()
            .filter(|&(_, s)| s.name == name && s.binding == Some(Binding::Local) && s.line >= c_start && s.end_line <= c_end && s.line <= call_line)
            .max_by_key(|&(_, s)| s.line)
            .map(|(idx, _)| idx)
    }

    fn find_inline_mod_def(&self, name: &str) -> Option<usize> {
        if self.mod_stack.is_empty() {
            return None;
        }
        let prefix = self.mod_stack.join("::");
        let mut found = self
            .facts
            .symbols
            .iter()
            .enumerate()
            .filter(|&(_, s)| s.container.as_deref() == Some(prefix.as_str()) && s.name == name && s.binding == Some(Binding::Static));
        let (first, _) = found.next()?;
        if found.next().is_none() { Some(first) } else { None }
    }

    /// The call whose name is this node.
    fn call_named(&self, name: Node) -> Option<usize> {
        self.call_at.get(&name.start_byte()).copied()
    }

    fn push_macro_call(&mut self, call: Call, at: usize) {
        if self.grown.is_some_and(|grown| !grown.written(at).is_some_and(|from| self.sites.insert(from))) {
            return;
        }
        let on_line = self.calls_on.entry(call.line).or_default();
        if on_line.iter().any(|&idx| self.facts.calls[idx].name == call.name && self.facts.calls[idx].lexical == call.lexical) {
            return;
        }
        on_line.push(self.facts.calls.len());
        self.facts.calls.push(call);
        self.called.push(at);
    }
}

pub(crate) fn is_rust_primitive(s: &str) -> bool {
    matches!(s, "bool" | "char" | "str" | "u8" | "u16" | "u32" | "u64" | "u128" | "usize" | "i8" | "i16" | "i32" | "i64" | "i128" | "isize" | "f32" | "f64")
}

fn push_scoped_segments_bytes(node: Node, bytes: &[u8], out: &mut Vec<String>) {
    match node.kind() {
        "identifier" | "type_identifier" | "crate" | "super" | "self" => {
            out.push(strip_raw(node.utf8_text(bytes).unwrap_or("")).to_string());
        }
        "scoped_identifier" | "scoped_type_identifier" => {
            if let Some(p) = node.child_by_field_name("path") {
                push_scoped_segments_bytes(p, bytes, out);
            }
            if let Some(n) = node.child_by_field_name("name") {
                out.push(strip_raw(n.utf8_text(bytes).unwrap_or("")).to_string());
            }
        }
        "generic_type" => {
            if let Some(t) = node.child_by_field_name("type") {
                push_scoped_segments_bytes(t, bytes, out);
            }
        }
        _ => {}
    }
}

fn flatten_use_bytes(node: Node, bytes: &[u8], mut prefix: Vec<String>, out: &mut Vec<(Vec<String>, Option<String>, bool)>) {
    match node.kind() {
        "identifier" | "crate" | "super" => {
            prefix.push(strip_raw(node.utf8_text(bytes).unwrap_or("")).to_string());
            out.push((prefix, None, false));
        }
        "self" => {
            if !prefix.is_empty() {
                out.push((prefix, None, false));
            }
        }
        "scoped_identifier" => {
            push_scoped_segments_bytes(node, bytes, &mut prefix);
            out.push((prefix, None, false));
        }
        "use_as_clause" => {
            if let (Some(path), Some(alias)) = (node.child_by_field_name("path"), node.child_by_field_name("alias")) {
                let alias_s = strip_raw(alias.utf8_text(bytes).unwrap_or("")).to_string();
                if path.kind() == "self" {
                    if !prefix.is_empty() {
                        out.push((prefix, Some(alias_s), false));
                    }
                } else {
                    push_scoped_segments_bytes(path, bytes, &mut prefix);
                    out.push((prefix, Some(alias_s), false));
                }
            }
        }
        "use_wildcard" => {
            let mut w = node.walk();
            for c in node.named_children(&mut w) {
                push_scoped_segments_bytes(c, bytes, &mut prefix);
            }
            out.push((prefix, None, true));
        }
        "scoped_use_list" => {
            if let Some(path) = node.child_by_field_name("path") {
                push_scoped_segments_bytes(path, bytes, &mut prefix);
            }
            if let Some(list) = node.child_by_field_name("list") {
                flatten_use_bytes(list, bytes, prefix, out);
            }
        }
        "use_list" => {
            let mut w = node.walk();
            for c in node.named_children(&mut w) {
                flatten_use_bytes(c, bytes, prefix.clone(), out);
            }
        }
        _ => {}
    }
}

// ============================================================================
// Cargo.toml Workspace & Module Tree Resolver
// ============================================================================

/// One Cargo crate target (lib, bin, test, bench, example, or build script).
#[derive(Debug, Clone, Default)]
struct CrateInfo {
    /// Normalized crate name (`-` replaced with `_`). Empty for a target no path can name: in `tests/task.rs`, `task::f()` is not the test itself.
    name: String,
    /// Extern crate name (normalized) -> lib root path of the dependency crate inside the repository.
    deps: HashMap<String, String>,
    /// Extern crate names of the dependencies that are not in the repository.
    others: HashSet<String>,
}

/// Resolved module-tree metadata for one indexed `.rs` file.
#[derive(Debug, Clone)]
struct FileNode {
    /// Crate root file path this file belongs to.
    crate_root: String,
    /// Parent module file path (`None` for crate roots).
    parent: Option<String>,
    /// Inline module prefix inside `parent` if this file was declared inside `mod inline { mod child; }`.
    parent_inline: Option<String>,
    /// Direct child module declarations: `mod_name` -> child file path (or `inline_mod::child` -> file path).
    children: HashMap<String, String>,
}

/// Export metadata loaded from SQLite for Rust path resolution and `pub use` re-export traversal.
#[derive(Debug, Default, Clone)]
struct FileExports {
    /// Direct items exported by this file: export name -> local name.
    direct: HashMap<String, String>,
    /// Macro-generated types inferred from top-level inherent `impl Type { ... }` blocks.
    impl_types: HashSet<String>,
    /// Derive macros this file defines (`@derive:<name>`). A trait may have the same name.
    derives: HashSet<String>,
    /// Re-exports (`pub use` / `pub mod` / `pub extern crate`): exported name -> from_spec. `#[cfg]` alternatives give a name several.
    reexports: HashMap<String, Vec<String>>,
    /// Non-pub `use` / `extern crate` bindings in this file (`@use:<local>` -> spec).
    private_uses: HashMap<String, String>,
    /// Relative `use super::...` / `use self::...` written inside an inline module (`@inline_use:<spec>` -> inline mod prefix).
    inline_uses: HashMap<String, String>,
    /// Names a `use` inside a function body or block binds (`@block_use:<local>`).
    block_uses: HashSet<String>,
    /// Glob re-exports (`pub use sub::*;`): inline prefix (`""` for top-level) -> list of `from_spec`.
    globs: HashMap<String, Vec<String>>,
    /// Private glob imports (`use sub::*;`): inline prefix (`""` for top-level) -> list of `spec`.
    private_globs: HashMap<String, Vec<String>>,
    /// File-level `#[path = "..."]` overrides recorded as `@path:<mod>`.
    path_overrides: HashMap<String, String>,
    /// The files of modules `#[cfg]` leaves out of the build that is read (`@other_path:<mod>`). They have a place in the module tree, but a path leads there only where the build has no module of that name.
    other_paths: Vec<(String, String)>,
    /// `mod <name>;` declarations recorded as `@mod:<name>` -> `"mod <name>"`.
    mod_decls: Vec<(String, String)>,
    /// `#[macro_export] macro_rules! name` names defined in this file.
    macro_exports: Vec<String>,
    /// Zero-arg macro definitions (`@m_mod:<macro>:<mod>`, `@m_inline:<macro>:<mod>`, `@m_re:<macro>:<local>`).
    macro_mods: HashMap<String, Vec<(String, bool)>>,
    macro_inlines: HashMap<String, Vec<String>>,
    macro_reexports: HashMap<String, Vec<(String, String)>>,
    /// Zero-arg macro invocations (`@m_call:<macro>`).
    macro_calls: Vec<String>,
}

/// What the manifests say, as one value to keep in the index. The version is in it because another version may resolve the same manifests and rows by other rules.
pub(crate) fn fingerprint(manifests: &[(String, String)]) -> String {
    let mut sorted: Vec<_> = manifests.iter().collect();
    sorted.sort();
    let mut hash = DefaultHasher::new();
    (env!("CARGO_PKG_VERSION"), sorted).hash(&mut hash);
    format!("{:016x}", hash.finish())
}

/// The name that an export row of a Rust file gives, or `None` for a row that can bring any name: a module, a star import, what a macro holds.
pub(crate) fn named(row: &str) -> Option<&str> {
    let name = match row.strip_prefix('@').map(|row| row.split_once(':')) {
        None => row,
        Some(Some(("use" | "block_use" | "impl_type" | "derive" | "pub_extern" | "macro_export", name))) => name,
        Some(_) => return None,
    };
    name.rsplit("::").next().filter(|name| *name != "*")
}

/// Whether a path has one of `names` in it.
pub(crate) fn mentions(path: &str, names: &HashSet<String>) -> bool {
    path.split([':', '.']).any(|part| names.contains(part))
}

/// Steps one path lookup took, as hashes, with what each found. A step still under way found nothing yet, which ends star imports that lead back to themselves.
type Steps = HashMap<u64, Option<Place>>;

/// Where a path leads.
#[derive(Debug, Clone, PartialEq)]
struct Place {
    file: String,
    /// The item, or the inline module or enum, in that file.
    inside: Option<String>,
    /// The path names an item. Otherwise it names a module, or is one that a star follows.
    item: bool,
}

/// A star import of a module.
struct Star {
    spec: String,
    private: bool,
    /// The module or enum it brings the names of. None if it is outside the repository.
    to: Option<Place>,
}

/// Resolves Rust `mod` declarations, `use`/`pub use` paths, and empty-spec scope lookups across Cargo workspaces.
#[derive(Default)]
pub(crate) struct RustWorkspace {
    /// Crate root file path -> CrateInfo.
    crates: HashMap<String, CrateInfo>,
    /// File path -> FileNode (only files reachable from a crate root, plus standalone fallback for orphan files).
    files: HashMap<String, FileNode>,
    /// File path -> SQLite file id.
    path_to_id: HashMap<String, i64>,
    /// File path -> exports & mod metadata.
    exports: HashMap<String, FileExports>,
    /// Crate root file path -> (`#[macro_export]` macro name -> declaring file path).
    crate_macros: HashMap<String, HashMap<String, String>>,
    /// All known crate lib roots by normalized package name.
    lib_by_name: HashMap<String, String>,
    /// What the targets of a package other than its library can name, by the package's folder.
    packages: HashMap<String, CrateInfo>,
    /// SQLite file id -> file path.
    id_to_path: HashMap<i64, String>,
    /// Names already looked up from a crate root (`resolve_scope`), by crate root and name. Most names no `use` brings in repeat across the files of a crate.
    /// The workspace does not change once built, so an answer stays right.
    from_root: RefCell<HashMap<String, HashMap<String, Option<(i64, Option<String>)>>>>,
    /// Where the last path looked up left the repository through a `use` or re-export in it (`crate::Rope` is `ropey::Rope`), and whether that names the path's last part itself.
    outside: RefCell<Option<(String, bool)>>,
    /// Modules looked up through the star imports of a file (`star_module`), by file and name.
    from_stars: RefCell<HashMap<String, HashMap<String, Option<String>>>>,
    /// The star imports of each file by the inline module they are written in (`""` for top-level), those that export first.
    stars: HashMap<String, HashMap<String, Vec<Star>>>,
}

impl RustWorkspace {
    /// Builds the workspace, crate target list, and module trees from `Cargo.toml` manifests on disk
    /// and the indexed `.rs` files' export rows in SQLite.
    pub(crate) fn build(
        configs: &[(String, String)],
        rs_files: &HashMap<String, i64>,
        raw_exports: &HashMap<String, Vec<(String, Option<String>, Option<String>, Option<String>)>>,
    ) -> RustWorkspace {
        let mut ws = RustWorkspace::of_manifests(configs, rs_files);
        // 2. Organize per-file export/mod tables.
        for (path, rows) in raw_exports {
            let entry = ws.exports.entry(path.clone()).or_default();
            for (name, local, from_spec, from_name) in rows {
                if let Some(m) = name.strip_prefix("@path:") {
                    if let Some(p) = local {
                        entry.path_overrides.insert(m.to_string(), p.clone());
                    }
                } else if let Some(m) = name.strip_prefix("@other_path:") {
                    entry.other_paths.extend(local.clone().map(|path| (m.to_string(), path)));
                } else if let Some(m) = name.strip_prefix("@mod:") {
                    if let Some(spec) = local {
                        entry.mod_decls.push((m.to_string(), spec.clone()));
                    }
                } else if let Some(u) = name.strip_prefix("@use:") {
                    if let Some(spec) = local {
                        entry.private_uses.insert(u.to_string(), spec.clone());
                    }
                } else if let Some(local) = name.strip_prefix("@block_use:") {
                    entry.block_uses.insert(local.to_string());
                } else if let Some(g) = name.strip_prefix("@use_glob:") {
                    if let Some(spec) = local {
                        let prefix = g.strip_suffix("::*").unwrap_or("").to_string();
                        entry.private_globs.entry(prefix).or_default().push(spec.clone());
                    }
                } else if let Some(spec) = name.strip_prefix("@inline_use:") {
                    if let Some(prefix) = local {
                        entry.inline_uses.insert(spec.to_string(), prefix.clone());
                    }
                } else if let Some(ty) = name.strip_prefix("@impl_type:") {
                    entry.impl_types.insert(ty.to_string());
                } else if let Some(derive) = name.strip_prefix("@derive:") {
                    entry.derives.insert(derive.to_string());
                } else if let Some(ext_local) = name.strip_prefix("@pub_extern:") {
                    if let Some(crate_name) = local {
                        entry.reexports.entry(ext_local.to_string()).or_default().push(crate_name.clone());
                    }
                } else if let Some(mname) = name.strip_prefix("@macro_export:") {
                    entry.macro_exports.push(mname.to_string());
                } else if let Some(rest) = name.strip_prefix("@m_mod:") {
                    if let (Some((mac, mname)), Some(val)) = (rest.split_once(':'), local) {
                        entry.macro_mods.entry(mac.to_string()).or_default().push((mname.to_string(), val.starts_with("pub:")));
                    }
                } else if let Some(rest) = name.strip_prefix("@m_inline:") {
                    if let Some((mac, mname)) = rest.split_once(':') {
                        entry.macro_inlines.entry(mac.to_string()).or_default().push(mname.to_string());
                    }
                } else if let Some(rest) = name.strip_prefix("@m_re:") {
                    if let (Some((mac, loc)), Some(spec)) = (rest.split_once(':'), local) {
                        entry.macro_reexports.entry(mac.to_string()).or_default().push((loc.to_string(), spec.clone()));
                    }
                } else if let Some(mac) = name.strip_prefix("@m_call:") {
                    entry.macro_calls.push(mac.to_string());
                } else if let (Some(spec), Some(_)) = (from_spec, from_name) {
                    if name == "*" || name.ends_with("::*") {
                        let prefix = name.strip_suffix("::*").unwrap_or("").to_string();
                        entry.globs.entry(prefix).or_default().push(spec.clone());
                    } else {
                        entry.reexports.entry(name.clone()).or_default().push(spec.clone());
                    }
                } else if let Some(loc) = local {
                    entry.direct.insert(name.clone(), loc.clone());
                }
            }
        }

        // A macro-made type is a fallback: its own row does not make it a direct item.
        for entry in ws.exports.values_mut() {
            let FileExports { direct, impl_types, .. } = entry;
            direct.retain(|name, _| !impl_types.contains(name));
        }

        // 2b. Expand local & cross-file zero-arg macro invocations (`#[macro_use] mod crate_root; crate_root!();`).
        let caller_paths: Vec<(String, Vec<String>)> = ws
            .exports
            .iter()
            .filter(|(_, e)| !e.macro_calls.is_empty())
            .map(|(p, e)| (p.clone(), e.macro_calls.clone()))
            .collect();
        for (caller_path, calls) in caller_paths {
            let is_root = ws.crates.contains_key(&caller_path) || caller_path.ends_with(&format!("/{RUST_MOD}")) || caller_path == RUST_MOD;
            let (mod_decls, overrides) = ws
                .exports
                .get(&caller_path)
                .map(|e| (e.mod_decls.clone(), e.path_overrides.clone()))
                .unwrap_or_default();
            let mut provider_files = vec![caller_path.clone()];
            for (mkey, _) in &mod_decls {
                if let Some(child) = resolve_mod_file(&caller_path, is_root, mkey, overrides.get(mkey).map(String::as_str), &ws.path_to_id) {
                    provider_files.push(child);
                }
            }
            let mut add_mods: Vec<(String, bool)> = Vec::new();
            let mut add_inlines: Vec<String> = Vec::new();
            let mut add_re: Vec<(String, String)> = Vec::new();
            for mac in &calls {
                for provider in &provider_files {
                    if let Some(ce) = ws.exports.get(provider) {
                        if let Some(ms) = ce.macro_mods.get(mac) {
                            add_mods.extend(ms.iter().cloned());
                        }
                        if let Some(ins) = ce.macro_inlines.get(mac) {
                            add_inlines.extend(ins.iter().cloned());
                        }
                        if let Some(rs) = ce.macro_reexports.get(mac) {
                            add_re.extend(rs.iter().cloned());
                        }
                    }
                }
            }
            if !add_mods.is_empty() || !add_inlines.is_empty() || !add_re.is_empty() {
                let entry = ws.exports.entry(caller_path).or_default();
                for (mname, is_pub) in add_mods {
                    let spec = format!("mod {mname}");
                    if !entry.mod_decls.iter().any(|(k, _)| k == &mname) {
                        entry.mod_decls.push((mname.clone(), spec.clone()));
                    }
                    if is_pub {
                        entry.reexports.entry(mname).or_insert_with(|| vec![spec]);
                    }
                }
                for iname in add_inlines {
                    entry.direct.entry(iname.clone()).or_insert(iname);
                }
                for (loc, spec) in add_re {
                    if loc == "*" {
                        let list = entry.globs.entry(String::new()).or_default();
                        if !list.contains(&spec) {
                            list.push(spec);
                        }
                    } else {
                        entry.reexports.entry(loc).or_insert_with(|| vec![spec]);
                    }
                }
            }
        }

        // 3. Walk module trees starting from every crate root (in deterministic path order).
        let mut roots: Vec<String> = ws.crates.keys().cloned().collect();
        roots.sort();
        for crate_root in roots {
            ws.walk_module_tree(&crate_root, &crate_root, None, None);
        }
        // Files that no module names: without a Cargo.toml, or named by a macro that is not read (`automod::dir!`). They can name what their package can.
        let mut remaining: Vec<String> = rs_files.keys().filter(|p| !ws.files.contains_key(*p)).cloned().collect();
        remaining.sort();
        for path in remaining {
            if !ws.files.contains_key(&path) {
                let mut of = ancestors(parent_dir(&path)).find_map(|dir| ws.packages.get(dir)).cloned().unwrap_or_default();
                of.name = stem_of(&path).replace('-', "_");
                ws.crates.entry(path.clone()).or_insert(of);
                ws.walk_module_tree(&path, &path, None, None);
            }
        }
        // 4. Register every `#[macro_export]` macro at its crate's root module. Of several files with one name, the first by path has it in every process.
        for (file, node) in ws.files.iter().collect::<BTreeMap<_, _>>() {
            if let Some(exps) = ws.exports.get(file) {
                for mac in &exps.macro_exports {
                    ws.crate_macros.entry(node.crate_root.clone()).or_default().entry(mac.clone()).or_insert_with(|| file.clone());
                }
            }
        }
        ws.settle_stars();
        ws
    }

    /// The crates by their root files: the name of each, and the root files of those it depends on by the names it gives them.
    pub(crate) fn crates(configs: &[(String, String)], rs_files: &HashMap<String, i64>) -> BTreeMap<String, (String, BTreeMap<String, String>)> {
        RustWorkspace::of_manifests(configs, rs_files).crates.into_iter().map(|(root, of)| (root, (of.name, of.deps.into_iter().collect()))).collect()
    }

    /// Only the crates the manifests name.
    fn of_manifests(configs: &[(String, String)], rs_files: &HashMap<String, i64>) -> RustWorkspace {
        let mut ws = RustWorkspace { path_to_id: rs_files.clone(), id_to_path: rs_files.iter().map(|(path, id)| (*id, path.clone())).collect(), ..Default::default() };

        // 1. Parse every Cargo.toml in the repository.
        let manifests: BTreeMap<String, DocumentMut> = configs.iter().filter_map(|(path, text)| Some((parent_dir(path).to_string(), text.parse().ok()?))).collect();
        // Collect `[workspace.dependencies]` and `[patch.crates-io]` per workspace dir.
        let mut ws_deps: HashMap<String, HashMap<String, (String, Option<String>)>> = HashMap::new();
        let mut ws_patches: HashMap<String, HashMap<String, String>> = HashMap::new();
        for (dir, doc) in &manifests {
            if let Some(table) = doc.get("workspace").and_then(Item::as_table_like) {
                if let Some(deps) = table.get("dependencies").and_then(Item::as_table_like) {
                    let mut map = HashMap::new();
                    for (k, v) in deps.iter() {
                        if let Some((pkg, rel_path)) = read_dep_entry(k, v) {
                            let resolved = rel_path.and_then(|p| join_rel(dir, &p));
                            map.insert(k.to_string(), (pkg, resolved));
                        }
                    }
                    ws_deps.insert(dir.clone(), map);
                }
            }
            if let Some(patch) = doc.get("patch").and_then(Item::as_table_like) {
                if let Some(crates_io) = patch.get("crates-io").and_then(Item::as_table_like) {
                    let mut map = HashMap::new();
                    for (k, v) in crates_io.iter() {
                        if let Some((pkg, Some(rel_path))) = read_dep_entry(k, v) {
                            if let Some(resolved) = join_rel(dir, &rel_path) {
                                map.insert(pkg.replace('-', "_"), resolved.clone());
                                map.insert(k.replace('-', "_"), resolved);
                            }
                        }
                    }
                    ws_patches.insert(dir.clone(), map);
                }
            }
        }

        // First pass: discover every `[package]` directory -> (pkg_name, lib_root_path).
        let mut pkg_libs: HashMap<String, (String, Option<String>)> = HashMap::new();
        for (dir, doc) in &manifests {
            let Some(pkg) = doc.get("package").and_then(Item::as_table_like) else { continue };
            let Some(pkg_name) = pkg.get("name").and_then(Item::as_str) else { continue };
            let norm_name = pkg_name.replace('-', "_");
            let lib_table = doc.get("lib").and_then(Item::as_table_like);
            let lib_name = lib_table.and_then(|t| t.get("name")).and_then(Item::as_str).map(|s| s.replace('-', "_")).unwrap_or_else(|| norm_name.clone());
            let lib_path = lib_table
                .and_then(|t| t.get("path"))
                .and_then(Item::as_str)
                .and_then(|p| join_rel(dir, p))
                .or_else(|| join_rel(dir, RUST_LIB));
            let lib_root = lib_path.filter(|p| rs_files.contains_key(p));
            if let Some(ref lr) = lib_root {
                ws.lib_by_name.entry(lib_name.clone()).or_insert_with(|| lr.clone());
            }
            pkg_libs.insert(dir.clone(), (lib_name, lib_root));
        }

        // Second pass: build CrateInfo for every target of every package.
        for (dir, doc) in &manifests {
            let Some(pkg) = doc.get("package").and_then(Item::as_table_like) else { continue };
            let Some(pkg_name) = pkg.get("name").and_then(Item::as_str) else { continue };
            let norm_pkg = pkg_name.replace('-', "_");
            let (lib_name, lib_root) = pkg_libs.get(dir).cloned().unwrap_or((norm_pkg.clone(), None));

            // Find enclosing workspace's `[workspace.dependencies]` and `[patch.crates-io]` if any.
            let enclosing_ws = ancestors(dir).find_map(|d| ws_deps.get(d));
            let enclosing_patch = ancestors(dir).find_map(|d| ws_patches.get(d));

            let mut deps: HashMap<String, String> = HashMap::new();
            let mut others: HashSet<String> = HashSet::new();
            let mut collect_deps = |table: &dyn TableLike| {
                for (dep_key, dep_val) in table.iter() {
                    let alias = dep_key.replace('-', "_");
                    let real = |from: &dyn TableLike| from.get("package").and_then(Item::as_str).unwrap_or(dep_key).replace('-', "_");
                    if !ws.lib_by_name.contains_key(&dep_val.as_table_like().map_or(alias.clone(), real)) {
                        others.insert(alias.clone());
                    }
                    // Code names a dependency by its library (`[lib] name`), or by the key if `package` renames it.
                    let named = |package: &str, lib: &String| if package == dep_key { lib.clone() } else { alias.clone() };
                    // Check `workspace = true`
                    let is_ws = dep_val.as_table_like().and_then(|t| t.get("workspace")).and_then(Item::as_bool).unwrap_or(false);
                    if is_ws {
                        let lookup_key = dep_val.as_table_like().and_then(|t| t.get("package")).and_then(Item::as_str).unwrap_or(dep_key);
                        if let Some((pkg, Some(target_dir))) = enclosing_ws.and_then(|m| m.get(lookup_key)) {
                            if let Some((lib, Some(lr))) = pkg_libs.get(target_dir) {
                                deps.insert(named(pkg, lib), lr.clone());
                                continue;
                            }
                        }
                        if let Some(target_dir) = enclosing_patch.and_then(|m| m.get(&lookup_key.replace('-', "_"))) {
                            if let Some((lib, Some(lr))) = pkg_libs.get(target_dir) {
                                deps.insert(named(lookup_key, lib), lr.clone());
                            }
                        }
                        continue;
                    }
                    let (real_pkg, rel_path) = read_dep_entry(dep_key, dep_val).unwrap_or_else(|| (dep_key.to_string(), None));
                    if let Some(target_dir) = rel_path.as_deref().and_then(|p| join_rel(dir, p)) {
                        if let Some((lib, Some(lr))) = pkg_libs.get(&target_dir) {
                            deps.insert(named(&real_pkg, lib), lr.clone());
                            continue;
                        }
                    }
                    let real_norm = real_pkg.replace('-', "_");
                    if let Some(target_dir) = enclosing_patch.and_then(|m| m.get(&real_norm)) {
                        if let Some((lib, Some(lr))) = pkg_libs.get(target_dir) {
                            deps.insert(named(&real_pkg, lib), lr.clone());
                            continue;
                        }
                    }
                    if rel_path.is_some() {
                        if let Some(lr) = ws.lib_by_name.get(&real_norm) {
                            deps.insert(alias, lr.clone());
                        }
                    }
                }
            };
            for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                if let Some(t) = doc.get(section).and_then(Item::as_table_like) {
                    collect_deps(t);
                }
            }
            if let Some(targets) = doc.get("target").and_then(Item::as_table_like) {
                for (_, target_cfg) in targets.iter() {
                    if let Some(tt) = target_cfg.as_table_like() {
                        for section in ["dependencies", "dev-dependencies", "build-dependencies"] {
                            if let Some(t) = tt.get(section).and_then(Item::as_table_like) {
                                collect_deps(t);
                            }
                        }
                    }
                }
            }

            // Register lib crate.
            if let Some(ref lr) = lib_root {
                ws.crates.insert(lr.clone(), CrateInfo { name: lib_name.clone(), deps: deps.clone(), others: others.clone() });
            }

            // Non-lib targets (bin, test, bench, example) can import their own package's lib crate.
            let mut target_deps = deps.clone();
            if let Some(ref lr) = lib_root {
                target_deps.insert(lib_name.clone(), lr.clone());
            }

            // Explicit targets (`[[bin]]`, `[[test]]`, `[[bench]]`, `[[example]]`) + auto-discovery honoring `auto* = false`.
            let mut target_roots: Vec<String> = Vec::new();
            for (kind, default_dir, auto_key) in [
                ("bin", "src/bin", "autobins"),
                ("test", "tests", "autotests"),
                ("bench", "benches", "autobenches"),
                ("example", "examples", "autoexamples"),
            ] {
                if let Some(arr) = doc.get(kind).and_then(Item::as_array_of_tables) {
                    for entry in arr.iter() {
                        let tname = entry.get("name").and_then(Item::as_str).unwrap_or(pkg_name).replace('-', "_");
                        let explicit = entry.get("path").and_then(Item::as_str).and_then(|p| join_rel(dir, p));
                        let candidate = explicit
                            .or_else(|| join_rel(dir, &format!("{default_dir}/{tname}{RUST_EXT}")))
                            .or_else(|| join_rel(dir, &format!("{default_dir}/{tname}/{RUST_MAIN_FILE}")));
                        if let Some(p) = candidate.filter(|p| rs_files.contains_key(p)) {
                            target_roots.push(p);
                        }
                    }
                }
                let auto_enabled = pkg.get(auto_key).and_then(Item::as_bool).unwrap_or(true);
                if auto_enabled {
                    let prefix = if dir.is_empty() { format!("{default_dir}/") } else { format!("{dir}/{default_dir}/") };
                    let main_suffix = format!("/{RUST_MAIN_FILE}");
                    for path in rs_files.keys() {
                        if let Some(rest) = path.strip_prefix(&prefix) {
                            if [RUST_EXT, &main_suffix].iter().any(|end| rest.strip_suffix(*end).is_some_and(|stem| !stem.contains('/'))) {
                                target_roots.push(path.clone());
                            }
                        }
                    }
                }
            }
            if let Some(main_rs) = join_rel(dir, RUST_MAIN).filter(|p| rs_files.contains_key(p)) {
                target_roots.push(main_rs);
            }
            if let Some(build_rs) = join_rel(dir, RUST_BUILD).filter(|p| rs_files.contains_key(p)) {
                target_roots.push(build_rs);
            }
            let target = CrateInfo { name: String::new(), deps: target_deps, others };
            for troot in target_roots {
                ws.crates.entry(troot).or_insert_with(|| target.clone());
            }
            ws.packages.insert(dir.clone(), target);
        }
        ws
    }

    /// Finds the module each star import leads to, before any name is looked up through one. The path of a star import can itself go through another,
    /// so those not found yet are looked up again with what the last round found.
    /// Looking up the whole path for every name instead takes the paths of all star imports on the way in every order: modules that star each other never got done.
    fn settle_stars(&mut self) {
        for (file, exports) in &self.exports {
            for (private, globs) in [(false, &exports.globs), (true, &exports.private_globs)] {
                for (inline, specs) in globs {
                    let stars = specs.iter().map(|spec| Star { spec: spec.clone(), private, to: None });
                    self.stars.entry(file.clone()).or_default().entry(inline.clone()).or_default().extend(stars);
                }
            }
        }
        let mut open: Vec<(String, String, usize)> = self.stars.iter().flat_map(|(file, inside)| inside.iter().flat_map(move |(inline, stars)| (0..stars.len()).map(move |at| (file.clone(), inline.clone(), at)))).collect();
        loop {
            let found: Vec<Option<Place>> = open.iter().map(|(file, inline, at)| self.starred_module(file, &self.stars[file][inline][*at].spec, &[], Some(inline).filter(|inline| !inline.is_empty()).map(String::as_str))).collect();
            if found.iter().all(Option::is_none) {
                break;
            }
            let mut left = Vec::new();
            for ((file, inline, at), place) in open.into_iter().zip(found) {
                match place {
                    Some(place) => self.stars.get_mut(&file).and_then(|inside| inside.get_mut(&inline)).expect("listed above")[at].to = Some(place),
                    None => left.push((file, inline, at)),
                }
            }
            open = left;
        }
        self.outside.take();
    }

    /// The module or enum whose names the star import `spec` of `from` brings in.
    fn starred_module(&self, from: &str, spec: &str, from_uses: &[(String, String, String)], origin: Option<&str>) -> Option<Place> {
        let left = self.outside.take();
        let path = spec.strip_suffix("::*").unwrap_or(spec);
        let segs = segments(path);
        let found = self.start_file(from, "", &segs, from_uses, origin).and_then(|(file, idx, inside)| self.walk(from, Place { file, inside, item: false }, &segs[idx..], true, true, 0, &mut Steps::new()));
        *self.outside.borrow_mut() = left;
        found
    }

    fn walk_module_tree(&mut self, crate_root: &str, file: &str, parent: Option<&str>, parent_inline: Option<&str>) {
        if self.files.contains_key(file) {
            return;
        }
        if !self.path_to_id.contains_key(file) {
            return;
        }
        let mod_suffix = format!("/{RUST_MOD}");
        let is_root_style = file == crate_root || file.ends_with(&mod_suffix) || file == RUST_MOD;
        let decls = self.exports.get(file).map(|e| (e.mod_decls.clone(), e.path_overrides.clone())).unwrap_or_default();
        let mut children: HashMap<String, String> = HashMap::new();
        let mut to_visit: Vec<(String, Option<String>)> = Vec::new();
        for (mod_key, _spec) in &decls.0 {
            if let Some(child_path) = resolve_mod_file(file, is_root_style, mod_key, decls.1.get(mod_key).map(String::as_str), &self.path_to_id) {
                let inline_parent = mod_key.rsplit_once("::").map(|(p, _)| p.to_string());
                children.insert(mod_key.clone(), child_path.clone());
                to_visit.push((child_path, inline_parent));
            }
        }
        for (mod_key, path) in self.exports.get(file).map(|e| e.other_paths.clone()).unwrap_or_default() {
            if let Some(child_path) = resolve_mod_file(file, is_root_style, &mod_key, Some(&path), &self.path_to_id) {
                // Without a module of that name in the build, this one is as good.
                children.entry(mod_key.clone()).or_insert_with(|| child_path.clone());
                to_visit.push((child_path, mod_key.rsplit_once("::").map(|(p, _)| p.to_string())));
            }
        }
        self.files.insert(
            file.to_string(),
            FileNode {
                crate_root: crate_root.to_string(),
                parent: parent.map(str::to_string),
                parent_inline: parent_inline.map(str::to_string),
                children,
            },
        );
        for (child, inline_parent) in to_visit {
            self.walk_module_tree(crate_root, &child, Some(file), inline_parent.as_deref());
        }
    }

    /// Resolves a Rust import `spec` (`"mod foo"`, `"shape::Cube"`, `"crate::area::circle_area"`, `"shape::solid::*"`) written in `from`.
    /// Follows `pub use` re-exports to the declaring file, matching `measure/truth-rust/main.rs`.
    pub(crate) fn resolve_spec(&self, from: &str, spec: &str) -> Option<i64> {
        self.resolve_full(from, spec).map(|(file_id, _)| file_id)
    }

    /// Resolves a Rust `spec` to `(declaring_file_id, Option<export_name>)`.
    /// For modules and `*` globs, `export_name` is `Some("*")` (or `None` for enum globs where `target` is the declaring file).
    /// Names that a `use` inside a block of `from` binds and that the file's `use`s (spec, name, local) bind to different items,
    /// such as `use crate::f::one as pick;` in one function and `use crate::f::two as pick;` in another.
    /// Import rows have no block, so a call through such a name cannot tell which one it means. Its rows get no definition and resolve no other name.
    /// Two paths to the same item (`super::Specs` and `crate::color::Specs`) do not clash. Names bound only outside blocks (`#[cfg]` alternatives) keep the first `use`.
    // ponytail: the block of a `use` is not kept. If such names turn out common, store it and pick by the call's line.
    pub(crate) fn clashing(&self, from: &str, uses: &[(String, String, String)]) -> HashSet<String> {
        let Some(block) = self.exports.get(from).map(|e| &e.block_uses).filter(|block| !block.is_empty()) else { return HashSet::new() };
        let mut first: HashMap<&str, &str> = HashMap::new();
        let mut clash = HashSet::new();
        for (spec, _, local) in uses.iter().filter(|(_, name, local)| name != "*" && block.contains(local)) {
            let earlier = *first.entry(local).or_insert(spec);
            let differs = if earlier != spec {
                self.resolve_full(from, earlier) != self.resolve_full(from, spec)
            } else {
                // The file's own top-level type of that name is what the name means outside the block.
                self.exports.get(from).is_some_and(|e| e.direct.contains_key(local)) && self.resolve_full(from, spec).is_some_and(|(file, _)| self.path_to_id.get(from) != Some(&file))
            };
            if differs {
                clash.insert(local.clone());
            }
        }
        clash
    }

    pub(crate) fn resolve_full(&self, from: &str, spec: &str) -> Option<(i64, Option<String>)> {
        self.outside.take();
        self.resolve_inner_opt(from, spec, &[], 0, &mut Steps::new())
    }

    /// The path (`::tokio::time::sleep`) that `path`, written in `from`, has outside the repository: it starts at a crate of the standard library or at a dependency that is not here, maybe through a `use`.
    pub(crate) fn beyond(&self, from: &str, path: &str, uses: &[(String, String, String)]) -> Option<String> {
        let path = path.strip_prefix("::").unwrap_or(path);
        let segs = segments(path);
        let head = *segs.first()?;
        if let Some((spec, ..)) = uses.iter().find(|(_, name, local)| local == head && name != "*") {
            // `use tokio::time; use time::sleep;`: the second is read without the first being asked for itself.
            let uses: Vec<_> = uses.iter().filter(|(.., local)| local != head).cloned().collect();
            let whole = self.beyond(from, spec, &uses)?;
            return Some(segs[1..].iter().fold(whole, |whole, seg| whole + "::" + seg));
        }
        let of = self.crates.get(&self.files.get(from)?.crate_root)?;
        let known = matches!(head, "std" | "core" | "alloc" | "proc_macro") || of.others.contains(head);
        (known && self.start_file(from, path, &segs, &[], None).is_none()).then(|| format!("::{path}"))
    }

    /// The columns `def_file` and `def_name` of an import: a definition of the repository, or only the path that a name re-exported here has outside.
    pub(crate) fn columns(&self, found: Option<(i64, String)>) -> (Option<i64>, Option<String>) {
        match found {
            Some((file, name)) => (Some(file), Some(name)),
            None => (None, self.outside.take().map(|(path, _)| path)),
        }
    }

    /// Looks a name up through a star import. A star of something outside (`use Kind::*`) may bring the name in or not: only a `use` that writes the name says where it is.
    fn starred<T>(&self, look: impl FnOnce() -> Option<T>) -> Option<T> {
        let left = self.outside.take();
        let found = look();
        let mut outside = self.outside.borrow_mut();
        *outside = left.or_else(|| outside.take().filter(|(_, itself)| *itself));
        found
    }

    /// Whether `file` is `module` or one of the modules in it.
    fn lies_in(&self, file: &str, module: &str) -> bool {
        std::iter::successors(Some(file), |file| self.files.get(*file)?.parent.as_deref()).any(|file| file == module)
    }

    fn resolve_inner(&self, from: &str, spec: &str, from_uses: &[(String, String, String)], visited: &mut Steps) -> Option<(i64, Option<String>)> {
        self.resolve_inner_opt(from, spec, from_uses, 0, visited)
    }

    fn resolve_inner_opt(&self, from: &str, spec: &str, from_uses: &[(String, String, String)], depth: usize, visited: &mut Steps) -> Option<(i64, Option<String>)> {
        self.resolve_place(from, spec, from_uses, depth, visited).and_then(|place| self.answer(place))
    }

    /// A place as the index keeps it: the file, and the item in it or `*` for a module.
    fn answer(&self, place: Place) -> Option<(i64, Option<String>)> {
        Some((*self.path_to_id.get(&place.file)?, place.inside.filter(|_| place.item).or_else(|| Some("*".to_string()))))
    }

    fn resolve_place(&self, from: &str, spec: &str, from_uses: &[(String, String, String)], depth: usize, visited: &mut Steps) -> Option<Place> {
        if let Some(mod_name) = spec.strip_prefix("mod ") {
            let node = self.files.get(from)?;
            let child = node.children.get(mod_name).or_else(|| {
                // Also support `mod foo;` inside an inline module `bar { mod foo; }` stored under `bar::foo`.
                node.children.iter().filter(|(k, _)| k.strip_suffix(mod_name).is_some_and(|within| within.ends_with("::"))).min().map(|(_, v)| v)
            })?;
            return Some(Place { file: child.clone(), inside: None, item: false });
        }
        let cleaned = spec.strip_prefix("::").unwrap_or(spec);
        let (path_str, is_glob) = match cleaned.strip_suffix("::*") {
            Some(rest) => (rest, true),
            None => (cleaned, false),
        };
        let segs = segments(path_str);
        // Determine starting file, segment index, and any initial inline/enum prefix.
        let (file, idx, inside) = self.start_file(from, spec, &segs, from_uses, None)?;
        self.walk(from, Place { file, inside, item: false }, &segs[idx..], is_glob, false, depth, visited)
    }

    /// Follows the rest `segs` of a path written in `from` that has led to `at`. With `is_glob` a star follows the path, so it names a module or an enum.
    #[allow(clippy::too_many_arguments)]
    fn walk(&self, from: &str, at: Place, segs: &[&str], is_glob: bool, allow_parent_private: bool, depth: usize, visited: &mut Steps) -> Option<Place> {
        // Star imports lead through thousands of steps in a large crate, so a step is kept as its hash, not as its paths.
        let mut step = DefaultHasher::new();
        (from, &at.file, &at.inside, segs, is_glob, allow_parent_private).hash(&mut step);
        let step = step.finish();
        if depth > 12 {
            return None;
        }
        if let Some(known) = visited.get(&step) {
            return known.clone();
        }
        visited.insert(step, None);
        let found = self.walk_on(from, at, segs, is_glob, allow_parent_private, depth, visited);
        if found.is_some() {
            visited.insert(step, found.clone());
        }
        found
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_on(&self, from: &str, at: Place, segs: &[&str], is_glob: bool, allow_parent_private: bool, depth: usize, visited: &mut Steps) -> Option<Place> {
        let Place { file: mut cur_file, inside: mut inline_prefix, .. } = at;
        let mut idx = 0;

        while idx < segs.len() {
            let seg = segs[idx];
            let is_last = idx + 1 == segs.len();
            let exports = self.exports.get(&cur_file);
            let mod_key = match &inline_prefix {
                Some(p) => format!("{p}::{seg}"),
                None => seg.to_string(),
            };
            // 1. Check `super` inside a path (`crate::a::super::b`).
            if seg == "super" {
                if inline_prefix.is_some() {
                    inline_prefix = inline_prefix.as_deref().and_then(|p| p.rsplit_once("::").map(|(a, _)| a.to_string()));
                } else {
                    let node = self.files.get(&cur_file)?;
                    let next_inline = node.parent_inline.clone();
                    cur_file = node.parent.clone()?;
                    inline_prefix = next_inline;
                }
                idx += 1;
                continue;
            }
            // 2. If `is_last && !is_glob` and `cur_file` directly defines a public item with this name (e.g. a proc-macro `fn extension`
            //    shadowing a private `mod extension;`), prefer the direct item over a private child module.
            if is_last && !is_glob {
                if let Some(exps) = exports {
                    if exps.direct.contains_key(&mod_key) && !exps.reexports.contains_key(&mod_key) {
                        return Some(Place { file: cur_file, inside: Some(mod_key), item: true });
                    }
                }
            }
            // 3. Check direct child file module `mod seg;`. As the last segment, an item re-exported under the same name comes first
            //    (`mod canonicalize; pub use self::canonicalize::canonicalize;` makes `fs::canonicalize` the function).
            let reexported = is_last && !is_glob && exports.is_some_and(|e| e.reexports.contains_key(&mod_key));
            if let Some(child) = self.files.get(&cur_file).and_then(|n| n.children.get(&mod_key)).filter(|_| !reexported) {
                cur_file = child.clone();
                inline_prefix = None;
                idx += 1;
                continue;
            }
            // 4. Check `pub use` / `pub mod` / `pub extern crate` re-exports in `cur_file`,
            //    plus private `use` bindings when `from` is that module or lies inside it.
            let can_see_private = allow_parent_private || self.lies_in(from, &cur_file);
            let re_specs = exports.map_or(&[][..], |e| match e.reexports.get(&mod_key) {
                Some(specs) => specs,
                None => e.private_uses.get(&mod_key).filter(|_| can_see_private).map_or(&[], std::slice::from_ref),
            });
            // A derive macro leaves room for the trait of its name: `pub use clap_builder::*; pub use clap_derive::Parser;` brings both.
            let mut derive = None;
            if !re_specs.is_empty() {
                let left = self.outside.borrow().is_some();
                // Of `#[cfg]` alternatives, one the repository defines comes first.
                let target = re_specs.iter().rev().find_map(|re_spec| {
                    let target = self.resolve_place(&cur_file, re_spec, &[], depth + 1, visited)?;
                    let is_derive = is_last && target.inside.as_ref().is_some_and(|name| self.exports.get(&target.file).is_some_and(|exports| exports.derives.contains(name)));
                    if is_derive {
                        derive = Some(target);
                        return None;
                    }
                    Some(target)
                });
                if let Some(target) = target {
                    if is_last && !is_glob {
                        return Some(target);
                    }
                    cur_file = target.file;
                    inline_prefix = target.inside.filter(|_| target.item);
                    idx += 1;
                    continue;
                }
                if let ([re_spec], None, false, false) = (re_specs, &derive, left, is_glob) {
                    let mut outside = self.outside.borrow_mut();
                    if outside.is_none() {
                        let re_spec = re_spec.trim_start_matches("::");
                        let starts_here = self.start_file(&cur_file, re_spec, &re_spec.split("::").collect::<Vec<_>>(), &[], None).is_some();
                        *outside = (!starts_here).then(|| (self.beyond(&cur_file, re_spec, &[]).unwrap_or_else(|| re_spec.to_string()), true));
                    }
                    if let Some((path, itself)) = outside.as_mut() {
                        segs[idx + 1..].iter().for_each(|seg| path.extend(["::", seg]));
                        *itself = is_last;
                    }
                }
            }
            // 5. Check direct items (functions, structs, enums, traits, inline mods, enum variants, macro-generated types) in `cur_file`.
            if let Some(exps) = exports {
                // A type known only by its `impl` is one a macro makes, unless a star import of the module brings it in (`use leaf_types::*; impl Leaf { .. }`).
                let stars = self.stars.get(&cur_file).and_then(|inside| inside.get(inline_prefix.as_deref().unwrap_or(""))).map_or(&[][..], Vec::as_slice);
                let mut is_made = || !stars.iter().filter_map(|star| star.to.clone()).any(|to| self.starred(|| self.walk(&cur_file, to, &segs[idx..=idx], false, true, depth + 1, visited)).is_some());
                if exps.direct.contains_key(&mod_key) || exps.impl_types.contains(&mod_key) && is_made() {
                    if is_last {
                        return Some(Place { file: cur_file, inside: Some(mod_key), item: !is_glob });
                    }
                    inline_prefix = Some(mod_key);
                    idx += 1;
                    continue;
                }
                // A name that a `use` writes comes through no star import. Following one all the same goes round where the star is of that name (`use outside::Kind; use Kind::*;`).
                if !re_specs.is_empty() && derive.is_none() {
                    return None;
                }
                // 6. Check glob re-exports (`pub use sub::*;`) and (when visible) private globs (`use sub::*;`) in `cur_file`.
                for star in stars.iter().filter(|star| can_see_private || !star.private) {
                    let Some(to) = star.to.clone() else { continue };
                    if let Some(found) = self.starred(|| self.walk(&cur_file, to, &segs[idx..], is_glob, star.private, depth + 1, visited)) {
                        return Some(found);
                    }
                }
            }
            // 7. Check `#[macro_export]` macros exported at the crate root.
            if is_last && !is_glob && inline_prefix.is_none() {
                if let Some(mac_file) = self.crate_macros.get(&cur_file).and_then(|m| m.get(&mod_key)) {
                    return Some(Place { file: mac_file.clone(), inside: Some(mod_key), item: true });
                }
            }
            return derive;
        }
        // Ended on a module file (e.g. `use shape::solid;` or `use shape::solid::*;` or `mod tests { use super::*; }`).
        Some(Place { file: cur_file, inside: inline_prefix, item: false })
    }

    /// All names that can lead elsewhere once the rows of `names` changed: a path is looked up by its parts alone, so also the names a `use` gives to a path with one of them in it.
    /// `None` if a star import has one in its path. It may bring any name.
    pub(crate) fn reached(&self, mut names: HashSet<String>) -> Option<HashSet<String>> {
        loop {
            let known = names.len();
            for exports in self.exports.values() {
                if exports.globs.values().chain(exports.private_globs.values()).flatten().any(|star| mentions(star, &names)) {
                    return None;
                }
                let bound = exports.reexports.iter().flat_map(|(name, paths)| paths.iter().map(move |path| (name, path))).chain(&exports.private_uses);
                let more: Vec<String> = bound.filter(|(_, path)| mentions(path, &names)).filter_map(|(name, _)| Some(named(name)?.to_string())).collect();
                names.extend(more);
            }
            if names.len() == known {
                return Some(names);
            }
        }
    }

    fn start_file(
        &self,
        from: &str,
        raw_spec: &str,
        segs: &[&str],
        from_uses: &[(String, String, String)],
        origin_override: Option<&str>,
    ) -> Option<(String, usize, Option<String>)> {
        let node = self.files.get(from)?;
        let crate_info = self.crates.get(&node.crate_root)?;
        let inline_origin = origin_override.or_else(|| self.exports.get(from).and_then(|e| e.inline_uses.get(raw_spec)).map(String::as_str));
        match segs[0] {
            "crate" => Some((node.crate_root.clone(), 1, None)),
            "self" => Some((from.to_string(), 1, inline_origin.map(str::to_string))),
            "super" => {
                let mut cur = from.to_string();
                let mut inline_parts: Vec<String> = inline_origin.map(|p| p.split("::").map(str::to_string).collect()).unwrap_or_default();
                let mut idx = 0;
                while idx < segs.len() && segs[idx] == "super" {
                    if !inline_parts.is_empty() {
                        inline_parts.pop();
                    } else {
                        let cur_node = self.files.get(&cur)?;
                        let next_inline = cur_node.parent_inline.clone();
                        cur = cur_node.parent.clone()?;
                        if let Some(pi) = next_inline {
                            inline_parts = pi.split("::").map(str::to_string).collect();
                        }
                    }
                    idx += 1;
                }
                let prefix = (!inline_parts.is_empty()).then(|| inline_parts.join("::"));
                Some((cur, idx, prefix))
            }
            head => {
                // 1. Check explicit dependencies of this crate.
                if let Some(dep_root) = crate_info.deps.get(head) {
                    return Some((dep_root.clone(), 1, None));
                }
                // 2. Check own crate name (e.g., `use my_crate::...` inside `my_crate`).
                if head == crate_info.name {
                    return Some((node.crate_root.clone(), 1, None));
                }
                // 3. Check local child `mod head;` in `from`.
                if let Some(child) = node.children.get(head) {
                    return Some((child.clone(), 1, None));
                }
                // 4. Check crate root's child `mod head;` (Rust 2015 or root-relative use), unless a `use` or an item of `from` binds `head`
                //    (`use std::io; io::stderr()` in a crate with its own `mod io`).
                let bound_here = from_uses.iter().any(|(_, _, local)| local == head)
                    || self.exports.get(from).is_some_and(|e| e.direct.contains_key(head) || e.reexports.contains_key(head) || e.private_uses.contains_key(head));
                if let Some(child) = self.files.get(&node.crate_root).and_then(|n| n.children.get(head)).filter(|_| !bound_here) {
                    return Some((child.clone(), 1, None));
                }
                // 5. Check direct inline mod, enum, re-export, or private `use` in `from` (e.g. `use Kind::*`, `use CharCategory::Eol`).
                //    `pub use ropey::{self}` gives on the crate `ropey`, not something of `from`.
                let leads = |spec: &String| spec.trim_start_matches("::") != head;
                if self.exports.get(from).is_some_and(|e| e.direct.contains_key(head) || e.reexports.get(head).is_some_and(|specs| specs.iter().any(leads)) || e.private_uses.get(head).is_some_and(leads)) {
                    return Some((from.to_string(), 0, None));
                }
                // 6. Check if `head` was imported by another `use` in `from` (e.g. `use shape::solid; solid::Cube::new()`).
                if let Some((u_spec, _, _)) = from_uses.iter().find(|(_, _, local)| local == head) {
                    if let Some(target) = self.resolve_place(from, u_spec, &[], 0, &mut Steps::new()) {
                        return Some((target.file, 1, target.inside.filter(|_| target.item)));
                    }
                }
                // 7. A module a star import brings in, private ones of a parent too (`use super::*; paths::parse()`).
                if !bound_here && !from_uses.is_empty() && head.starts_with(|c: char| c.is_ascii_lowercase()) {
                    let known = self.from_stars.borrow().get(from).and_then(|heads| heads.get(head)).cloned();
                    let module = known.unwrap_or_else(|| {
                        let module = self.star_module(from, head, from_uses);
                        self.from_stars.borrow_mut().entry(from.to_string()).or_default().insert(head.to_string(), module.clone());
                        module
                    });
                    return module.map(|file| (file, 1, None));
                }
                None
            }
        }
    }

    /// The one module file of that name the star imports of `from` bring in.
    fn star_module(&self, from: &str, name: &str, from_uses: &[(String, String, String)]) -> Option<String> {
        let mut found: Vec<String> = Vec::new();
        for (glob, _, _) in from_uses.iter().filter(|(_, name, local)| name == "*" && !local.is_empty()) {
            let origin = self.exports.get(from).and_then(|e| e.inline_uses.get(glob)).map(String::as_str);
            // Without the `use`s: a star import's own path does not start at a star import.
            let place = self.starred_module(from, glob, &[], origin).and_then(|to| self.walk(from, to, &[name], false, true, 0, &mut Steps::new()));
            found.extend(place.filter(|place| !place.item && !found.contains(&place.file)).map(|place| place.file));
        }
        if found.len() == 1 { found.pop() } else { None }
    }

    fn id_to_path(&self, id: i64) -> Option<&str> {
        self.id_to_path.get(&id).map(String::as_str)
    }

    /// Resolves a Rust empty-spec scope import row (`spec == ""`):
    /// - `local = "util.helper"` / `"shape.circle_area"` / `"shape::units.to_cm"` -> path `util::helper`, `shape::circle_area`, `shape::units::to_cm`
    /// - `local = "shape::solid::Cube"` -> path `shape::solid::Cube`
    /// - `local = "Round"` / `"Cube"` -> looks up `name` across the file's glob imports (`use shape::Kind::*`, `use shape::solid::*`) and crate scope!
    pub(crate) fn resolve_scope(&self, from: &str, name: &str, local: &str, from_uses: &[(String, String, String)]) -> Option<(i64, String)> {
        self.outside.take();
        // A path through a name that `use`s in blocks bind to different items (`clashing`, left out of `from_uses`) means neither (`mpsc::channel`, `mpsc::Sender`).
        let head = local.split(['.', ':']).next().unwrap_or(local);
        if head != local && self.exports.get(from).is_some_and(|e| e.block_uses.contains(head)) && !from_uses.iter().any(|(_, _, bound)| bound == head) {
            return None;
        }
        // 1. Module/crate-qualified call (`util.helper` -> `util::helper`, `shape::units.to_cm` -> `shape::units::to_cm`).
        if let Some((prefix, member)) = local.rsplit_once('.') {
            let path = format!("{prefix}::{member}");
            let mut visited = Steps::new();
            if let Some((file_id, Some(exp))) = self.resolve_inner(from, &path, from_uses, &mut visited) {
                if exp != "*" {
                    return Some((file_id, exp));
                }
            }
            return None;
        }
        // 2. Multi-segment type holder (`shape::solid::Cube`), also under the bare name an `impl shape::solid::Cube` gives its members (`name` is the path then).
        if local.contains("::") || name.contains("::") {
            let mut visited = Steps::new();
            if let Some((file_id, Some(exp))) = self.resolve_inner(from, if local.contains("::") { local } else { name }, from_uses, &mut visited) {
                if exp != "*" {
                    return Some((file_id, exp));
                }
            }
            return None;
        }
        // 3. Bare name from glob imports (`use shape::Kind::*` -> `Round`, `use shape::solid::*` -> `Cube`,
        //    `mod tests { use super::*; }` -> parent/same-file items, child `use super::*;` -> parent private `use`s).
        let mut found: Vec<(i64, String)> = Vec::new();
        for (g_spec, g_name, local) in from_uses {
            if g_name == "*" && !local.is_empty() {
                let origin = self.exports.get(from).and_then(|e| e.inline_uses.get(g_spec)).map(String::as_str);
                let Some(to) = self.starred_module(from, g_spec, from_uses, origin) else { continue };
                if let Some((file_id, Some(exp))) = self.starred(|| self.walk(from, to, &[name], false, true, 0, &mut Steps::new())).and_then(|place| self.answer(place)) {
                    if exp != "*" && !found.contains(&(file_id, exp.clone())) {
                        found.push((file_id, exp));
                    }
                }
            }
        }
        // Two star imports that both bring the name in do not compile, so a type only seen given to a macro is not there beside a declared one.
        if found.len() > 1 {
            found.retain(|(file, name)| !self.id_to_path(*file).and_then(|path| self.exports.get(path)).is_some_and(|e| e.impl_types.contains(name)));
        }
        if let [only] = found.as_slice() {
            return Some(only.clone());
        }
        // 4. Fallback for cross-file `impl Type`: check crate root exports if unique.
        if let Some(node) = self.files.get(from) {
            let outside = self.outside.take();
            let known = self.from_root.borrow().get(&node.crate_root).and_then(|names| names.get(name)).cloned();
            let found = known.unwrap_or_else(|| {
                let found = self.resolve_full(&node.crate_root, &format!("crate::{name}"));
                self.from_root.borrow_mut().entry(node.crate_root.clone()).or_default().insert(name.to_string(), found.clone());
                found
            });
            // The memo keeps no outside path, so one found here would depend on who asked first.
            *self.outside.borrow_mut() = outside;
            if let Some((file_id, Some(exp))) = found {
                if exp != "*" {
                    return Some((file_id, exp));
                }
            }
        }
        None
    }
}

fn read_dep_entry(key: &str, val: &Item) -> Option<(String, Option<String>)> {
    if let Some(t) = val.as_table_like() {
        let pkg = t.get("package").and_then(Item::as_str).unwrap_or(key).to_string();
        let path = t.get("path").and_then(Item::as_str).map(str::to_string);
        return Some((pkg, path));
    }
    None
}

fn segments(path: &str) -> Vec<&str> {
    path.split("::").filter(|seg| !seg.is_empty()).collect()
}

fn parent_dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn stem_of(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.strip_suffix(RUST_EXT).unwrap_or(file)
}

fn ancestors(dir: &str) -> impl Iterator<Item = &str> {
    let mut cur = Some(dir);
    std::iter::from_fn(move || {
        let out = cur?;
        cur = if out.is_empty() { None } else { Some(parent_dir(out)) };
        Some(out)
    })
}

fn join_rel(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = if base.is_empty() { Vec::new() } else { base.split('/').collect() };
    for seg in rel.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

fn resolve_mod_file(from: &str, is_root_style: bool, mod_key: &str, path_override: Option<&str>, rs_files: &HashMap<String, i64>) -> Option<String> {
    let dir = parent_dir(from);
    // Split inline module prefix if `mod_key` is `inline::sub`.
    let (inline_dirs, mod_name) = match mod_key.rsplit_once("::") {
        Some((p, n)) => (p.replace("::", "/"), n),
        None => (String::new(), mod_key),
    };
    let base_dir = if is_root_style {
        if inline_dirs.is_empty() { dir.to_string() } else { join_rel(dir, &inline_dirs)? }
    } else {
        let stem = stem_of(from);
        let sub = if inline_dirs.is_empty() { stem.to_string() } else { format!("{stem}/{inline_dirs}") };
        join_rel(dir, &sub)?
    };
    if let Some(ov) = path_override {
        // Explicit `#[path = "..."]` is relative to the file's directory (or base_dir for inline mods).
        if let Some(p) = join_rel(&base_dir, ov).filter(|p| rs_files.contains_key(p)) {
            return Some(p);
        }
        if let Some(p) = join_rel(dir, ov).filter(|p| rs_files.contains_key(p)) {
            return Some(p);
        }
        return None;
    }
    for candidate in [format!("{mod_name}{RUST_EXT}"), format!("{mod_name}/{RUST_MOD}")] {
        if let Some(p) = join_rel(&base_dir, &candidate).filter(|p| rs_files.contains_key(p)) {
            return Some(p);
        }
    }
    // Fallback: Rust 2015 style directly next to non-mod.rs file if present.
    if !is_root_style {
        for candidate in [format!("{mod_name}{RUST_EXT}"), format!("{mod_name}/{RUST_MOD}")] {
            if let Some(p) = join_rel(dir, &candidate).filter(|p| rs_files.contains_key(p)) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use super::*;
    use crate::extract::Extractor;

    fn extract_rs(source: &str) -> Facts {
        let mut ex = Extractor::default();
        ex.extract(Path::new("src/lib.rs"), source)
    }

    #[test]
    fn strips_raw_identifiers_and_handles_nested_uses_and_extern_crates() {
        let src = r#"
extern crate core_dep as core_alias;
pub extern crate helper_crate;
#[path = "custom_sub.rs"]
pub mod sub;
mod inline_mod {
    pub fn r#match() {}
    use super::*;
}
pub use crate::a::{self, b::Item as Aliased, c::*, d as _};
use ::root_dep::Thing;

pub struct r#type {
    pub r#use: Aliased,
}
impl r#type {
    pub fn r#fn(&self) -> Self { Self { r#use: self.r#use } }
}
"#;
        let facts = extract_rs(src);
        assert!(facts.symbols.iter().any(|s| s.name == "match" && s.container.as_deref() == Some("inline_mod")));
        assert!(facts.symbols.iter().any(|s| s.name == "type" && s.kind == "class"));
        assert!(facts.symbols.iter().any(|s| s.name == "fn" && s.container.as_deref() == Some("type") && s.returns.as_deref() == Some("type")));
        assert!(facts.typed.iter().any(|t| t.holder == "type" && t.name == "use" && t.of == "Aliased"));
        // Explicit imports preserve leading `::`, nested groups, `as _`, and `mod sub`.
        assert!(facts.imports.iter().any(|i| i.spec == "mod sub" && i.local == "sub"));
        assert!(facts.imports.iter().any(|i| i.spec == "crate::a" && i.local == "a"));
        assert!(facts.imports.iter().any(|i| i.spec == "crate::a::b::Item" && i.local == "Aliased"));
        assert!(facts.imports.iter().any(|i| i.spec == "crate::a::c::*" && i.name == "*"));
        assert!(facts.imports.iter().any(|i| i.spec == "crate::a::d" && i.local.is_empty()));
        assert!(facts.imports.iter().any(|i| i.spec == "::root_dep::Thing" && i.local == "Thing"));
        // Hidden metadata captures `#[path]`, `extern crate`, `pub extern crate`, and inline `use super::*`.
        assert!(facts.exports.iter().any(|e| e.name == "@path:sub" && e.local.as_deref() == Some("custom_sub.rs")));
        assert!(facts.exports.iter().any(|e| e.name == "@use:core_alias" && e.local.as_deref() == Some("core_dep")));
        assert!(facts.exports.iter().any(|e| e.name == "@pub_extern:helper_crate" && e.local.as_deref() == Some("helper_crate") && e.from.is_none()));
        assert!(facts.exports.iter().any(|e| e.name == "@inline_use:super::*" && e.local.as_deref() == Some("inline_mod")));
        assert!(facts.exports.iter().any(|e| e.name == "@use_glob:inline_mod::*" && e.local.as_deref() == Some("super::*")));
    }

    #[test]
    fn opened_macros_are_not_calls_and_item_level_or_guarded_pattern_macros_stay_closed() {
        let src = "thread_local! { static X: u8 = 0; }\nmake_items!(A, B);\nfn f(a: A) -> String {\n    assert_eq!(a.get(), 1);\n    let v = vec![a.get()];\n    if matches!(a.kind(), Kind::Round(_)\n        | Kind::Flat(_)) {}\n    log::info!(\"{}\", a.name());\n    format!(\"{}\", v.len()).len().to_string()\n}\nfn g(a: A) -> bool {\n    matches!(a.kind(), Some(k) if k.ok())\n}\n";
        let facts = extract_rs(src);
        let names: Vec<(usize, &str)> = facts.calls.iter().map(|c| (c.line, c.name.as_str())).collect();
        for (line, name) in [(4, "get"), (5, "get"), (6, "kind"), (8, "name"), (9, "len"), (9, "to_string"), (12, "kind"), (12, "ok")] {
            assert!(names.contains(&(line, name)), "{name} at {line} in {names:?}");
        }
        for name in ["assert_eq", "vec", "matches", "info", "format", "make_items", "thread_local", "Round", "Flat"] {
            assert!(!names.iter().any(|(_, n)| *n == name), "{name} is a macro, not a call: {names:?}");
        }
        // The call after an opened macro's value no longer points at the dropped macro call.
        let len = facts.calls.iter().filter(|c| c.line == 9 && c.name == "len").find_map(|c| c.value);
        assert!(len.is_none_or(|v| facts.calls[v].name != "format"));
    }

    #[test]
    fn inherent_methods_shadow_same_named_trait_impl_methods() {
        let src = r#"
pub trait Shape {
    fn area(&self) -> f64;
    fn tag(&self) -> f64 { 0.0 }
}
pub struct Circle;
impl Circle {
    pub fn area(&self) -> f64 { 1.0 }
}
impl Shape for Circle {
    fn area(&self) -> f64 { 2.0 }
    fn tag(&self) -> f64 { 3.0 }
}
"#;
        let facts = extract_rs(src);
        let inherent_area: Vec<_> = facts.symbols.iter().filter(|s| s.name == "area" && s.container.as_deref() == Some("Circle")).collect();
        let shadowed_area: Vec<_> = facts.symbols.iter().filter(|s| s.name == "area" && s.container.as_deref() == Some("Circle as Shape")).collect();
        let unshadowed_tag: Vec<_> = facts.symbols.iter().filter(|s| s.name == "tag" && s.container.as_deref() == Some("Circle")).collect();
        assert_eq!(inherent_area.len(), 1);
        assert_eq!(shadowed_area.len(), 1);
        assert_eq!(unshadowed_tag.len(), 1);
    }

    #[test]
    fn scans_macro_arg_calls_and_skips_non_call_macros_and_definitions() {
        let src = r#"
macro_rules! ignored_body {
    () => { should_not_appear(); };
}
#[macro_export]
macro_rules! crate_root {
    () => {
        pub mod hidden_mod;
        mod lib { pub use core::fmt; }
        pub use crate::hidden_mod::Exported;
    };
}

pub struct Circle;
impl Circle {
    pub fn unit() -> Self { Circle }
    pub fn radius(&self) -> f64 { 1.0 }
}
pub fn run(opt: Option<Circle>) {
    let _ = vec![Circle::unit()];
    let _ = matches!(opt, Some(inner) if inner.radius() > 0.0);
    let _ = stringify!(not_a_call());
    let _ = cfg!(feature = "foo");
}
"#;
        let facts = extract_rs(src);
        assert!(!facts.calls.iter().any(|c| c.name == "should_not_appear" || c.name == "not_a_call"));
        assert!(facts.calls.iter().any(|c| c.name == "unit"));
        assert!(facts.calls.iter().any(|c| c.name == "radius" && c.via.as_deref() == Some("Circle")));
        // What a zero-arg macro of another file writes is recorded where the macro is defined, without emitting its `pub use` as a source edge there.
        assert!(extract_rs("crate_root!();\n").exports.iter().any(|e| e.name == "@m_call:crate_root"));
        assert!(facts.exports.iter().any(|e| e.name == "@m_mod:crate_root:hidden_mod" && e.local.as_deref() == Some("pub:mod hidden_mod")));
        assert!(facts.exports.iter().any(|e| e.name == "@m_inline:crate_root:lib"));
        assert!(facts.exports.iter().any(|e| e.name == "@m_re:crate_root:Exported"));
        assert!(facts.exports.iter().any(|e| e.name == "@macro_export:crate_root"));
        assert!(!facts.exports.iter().any(|e| e.from.is_some()), "a macro definition must not emit source pub use edges");
        // Called in its own file, it is written out there: these are the file's own.
        let written = extract_rs(&format!("{src}crate_root!();\n")).exports;
        assert!(written.iter().any(|e| e.name == "Exported" && e.from.is_some()));
        assert!(!written.iter().any(|e| e.name == "@m_call:crate_root"));
    }

    #[test]
    fn scoped_result_and_option_wrappers_are_taken_off_like_their_bare_names() {
        let src = r#"
pub struct Circle;
pub fn open() -> io::Result<Circle> { Ok(Circle) }
pub fn find() -> std::option::Option<&'static Circle> { None }
pub fn text() -> ast::String { todo!() }
pub fn run(c: anyhow::Result<Circle>, s: &ast::String) {}
pub fn lookup() -> Option<&'static dyn Shape> { None }
"#;
        let facts = extract_rs(src);
        let returns = |name: &str| facts.symbols.iter().find(|s| s.name == name).and_then(|s| s.returns.clone());
        assert_eq!(returns("open").as_deref(), Some("Circle"));
        assert_eq!(returns("find").as_deref(), Some("Circle"));
        // A type of the repository whose name ends like a std type stays.
        assert_eq!(returns("text").as_deref(), Some("ast::String"));
        // A trait object behind a reference in a wrapper is the trait.
        assert_eq!(returns("lookup").as_deref(), Some("Shape"));
    }

    #[test]
    fn a_let_hides_an_earlier_binding_of_the_same_name_from_where_it_ends() {
        let src = r#"
pub struct Socket;
impl Socket {
    pub fn datagram(&self) -> Datagram { Datagram }
    pub fn connect(&self) {}
}
pub struct Datagram;
impl Datagram {
    pub fn connect(&self) {}
}
pub fn run() {
    let socket = Socket {};
    socket.connect();
    let socket = socket.datagram();
    socket.connect();
}
"#;
        let facts = extract_rs(src);
        let connect: Vec<_> = facts.calls.iter().filter(|c| c.name == "connect").collect();
        assert_eq!(connect.len(), 2);
        // The first is on the Socket bound first; the second on the value `datagram` returned, not on that Socket.
        assert_eq!(connect[0].via.as_deref(), Some("Socket"));
        let datagram = facts.calls.iter().position(|c| c.name == "datagram").unwrap();
        assert_eq!(connect[1].value, Some(datagram));
        assert_eq!(connect[1].via, None);
        // The receiver of `datagram` is still the first binding.
        assert_eq!(facts.calls[datagram].via.as_deref(), Some("Socket"));
    }


    #[test]
    fn items_inside_item_level_macros_are_read_where_the_macro_stands() {
        let src = r#"
cfg_rt! {
    pub struct Pool {}
    impl Pool {
        cfg_metrics! {
            pub fn count(&self) -> usize { 0 }
        }
        pub fn run(&self) {}
    }
}
pub struct Thing {}
impl Thing {
    forward_to_deserialize_any! {
        bool i8 struct enum
    }
    pub fn make(&self) -> Pool { Pool {} }
}
pub fn main() {
    let pool = Pool {};
    pool.run();
    Thing {}.make().count();
}
"#;
        let facts = extract_rs(src);
        let symbol = |name: &str| facts.symbols.iter().find(|s| s.name == name).map(|s| (s.line, s.container.clone()));
        assert_eq!(symbol("Pool").map(|s| s.0), Some(3));
        assert_eq!(symbol("run"), Some((8, Some("Pool".to_string()))));
        // A macro inside an opened one opens too.
        assert_eq!(symbol("count"), Some((6, Some("Pool".to_string()))));
        // A body that is not items stays as written, and the items after it are read.
        assert_eq!(symbol("make").map(|s| s.0), Some(16));
        assert!(symbol("bool").is_none());
        let run = facts.calls.iter().find(|c| c.name == "run").unwrap();
        assert_eq!(run.via.as_deref(), Some("Pool"));
        assert!(facts.calls.iter().all(|c| !c.name.starts_with("cfg_")));
    }

    #[test]
    fn a_tuple_variant_pattern_binds_the_field_the_variant_holds() {
        let src = r#"
pub struct Literal;
impl Literal {
    pub fn token(&self) {}
}
pub enum Expr {
    Lit(Literal),
    Pair(Literal, Literal),
    Boxed(Box<Literal>),
    Empty,
}
pub fn run(e: Expr, o: Option<Literal>) {
    match e {
        Expr::Lit(lit) => lit.token(),
        Expr::Pair(a, _) => a.token(),
        _ => {}
    }
    if let Expr::Lit(ref l) = e {
        l.token();
    }
    if let Some(l) = o {
        l.token();
    }
    let Expr::Lit(lit) = e else { return };
    lit.token();
}
"#;
        let facts = extract_rs(src);
        let token: Vec<_> = facts.calls.iter().filter(|c| c.name == "token").map(|c| (c.via.as_deref(), c.field.as_deref())).collect();
        // A variant with two fields is read by position; `Some(l)` is the value the Option holds.
        assert_eq!(token, [(Some("Expr"), Some("Lit")), (Some("Expr"), Some("Pair:0")), (Some("Expr"), Some("Lit")), (Some("Literal"), None), (Some("Expr"), Some("Lit"))]);
        let lit = facts.typed.iter().find(|t| t.holder == "Expr" && t.name == "Lit").map(|t| t.of.as_str());
        assert_eq!(lit, Some("Literal"));
        let boxed = facts.typed.iter().find(|t| t.holder == "Expr" && t.name == "Boxed").map(|t| t.of.as_str());
        assert_eq!(boxed, Some("Literal"));
        assert!(!facts.typed.iter().any(|t| t.holder == "Expr" && t.name == "Pair"));
    }

    #[test]
    fn a_tuple_pattern_takes_each_name_from_its_position_in_the_value() {
        let src = r#"
pub struct Sender;
impl Sender {
    pub fn send(&self) {}
}
pub struct Receiver;
impl Receiver {
    pub fn recv(&self) {}
}
pub fn channel() -> (Sender, Receiver) { (Sender, Receiver) }
pub fn split() -> io::Result<(u8, Receiver)> { todo!() }
impl Receiver {
    pub fn pair() -> (Self, Sender) { (Receiver, Sender) }
}
pub fn run() {
    let (tx, mut rx) = channel();
    tx.send();
    rx.recv();
    let (_, rx) = split().unwrap();
    rx.recv();
    let (rx, _) = Receiver::pair();
    rx.recv();
}
"#;
        let facts = extract_rs(src);
        let returns = |name: &str| facts.symbols.iter().find(|s| s.name == name).and_then(|s| s.returns.clone());
        assert_eq!(returns("channel").as_deref(), Some("(Sender, Receiver)"));
        assert_eq!(returns("split").as_deref(), Some("(u8, Receiver)"));
        let rows: Vec<_> = facts.typed.iter().filter(|t| t.holder.starts_with('(')).map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(
            rows,
            [
                ("(Receiver, Sender)", "0", "Receiver"),
                ("(Receiver, Sender)", "1", "Sender"),
                ("(Self, Sender)", "0", "Self"),
                ("(Self, Sender)", "1", "Sender"),
                ("(Sender, Receiver)", "0", "Sender"),
                ("(Sender, Receiver)", "1", "Receiver"),
                ("(u8, Receiver)", "1", "Receiver")
            ]
        );
        // `Self` in a tuple a method returns is the impl's type.
        assert_eq!(returns("pair").as_deref(), Some("(Receiver, Sender)"));
        let by_value = |name: &str| facts.calls.iter().filter(|c| c.name == name).map(|c| (c.field.clone(), c.value.map(|v| facts.calls[v].name.clone()))).collect::<Vec<_>>();
        let step = |field: &str, value: &str| (Some(field.to_string()), Some(value.to_string()));
        assert_eq!(by_value("send"), [step("0", "channel")]);
        // `?`, `.unwrap()` and `_` keep the positions.
        assert_eq!(by_value("recv"), [step("1", "channel"), step("1", "split"), step("0", "pair")]);
    }

    /// Forty modules that star the crate root and are starred by it, each with star imports that lead nowhere. Following the whole paths takes them in every order and never ends.
    #[test]
    fn modules_that_star_each_other_are_looked_up_once() {
        let names: Vec<String> = (0..40).map(|at| format!("m{at}")).collect();
        let mut sources = vec![("src/lib.rs".to_string(), names.iter().map(|name| format!("mod {name};\npub use {name}::*;\n")).collect::<String>())];
        sources.extend(names.iter().map(|name| (format!("src/{name}.rs"), format!("use crate::*;\nuse crate::made_by_build::*;\nuse crate::Missing{name}::*;\nmake_ids!(Made, Loc);\npub fn in_{name}() {{}}\n"))));
        let (mut rs_files, mut raw_exports, mut ex) = (HashMap::new(), HashMap::new(), Extractor::default());
        for (id, (path, source)) in (1..).zip(&sources) {
            rs_files.insert(path.clone(), id);
            let rows = ex.extract(Path::new(path), source).exports.into_iter().map(|e| (e.name, e.local, e.from.as_ref().map(|(spec, _)| spec.clone()), e.from.map(|(_, name)| name))).collect();
            raw_exports.insert(path.clone(), rows);
        }
        let ws = RustWorkspace::build(&[("Cargo.toml".to_string(), "[package]\nname = \"app\"\n".to_string())], &rs_files, &raw_exports);
        let uses = vec![("crate::*".to_string(), "*".to_string(), "*".to_string())];
        assert_eq!(ws.resolve_scope("src/m0.rs", "in_m39", "in_m39", &uses), Some((rs_files["src/m39.rs"], "in_m39".to_string())));
        assert_eq!(ws.resolve_scope("src/m0.rs", "nowhere", "nowhere", &uses), None);
    }

    #[test]
    fn workspace_resolves_cross_crate_deps_zero_arg_macros_and_inline_mod_private_globs() {
        let dir = std::env::temp_dir().join(format!("galpi-rust-ws-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let write = |rel: &str, body: &str| {
            let p = dir.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, body).unwrap();
        };
        write("Cargo.toml", "[workspace]\nmembers = [\"core\", \"app\"]\n[workspace.dependencies]\nmy-core = { path = \"core\" }\n");
        write("core/Cargo.toml", "[package]\nname = \"my-core\"\nversion = \"0.1.0\"\n");
        write("core/src/crate_root.rs", "macro_rules! crate_root { () => { pub mod inner; mod lib {} pub use self::inner::Thing; }; }\n");
        write("core/src/inner.rs", "pub struct Thing;\n#[macro_export]\nmacro_rules! exported_mac { () => {}; }\n");
        write("core/src/lib.rs", "#[macro_use]\nmod crate_root;\ncrate_root!();\n");
        write("app/Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nmy-core = { workspace = true }\n");
        write("app/src/lib.rs", "use my_core::{Thing, exported_mac};\n");
        write("app/tests/integration.rs", "mod test {\n    mod helpers;\n    use self::helpers::*;\n    mod suite;\n}\n");
        write("app/tests/test/helpers.rs", "pub fn helper_fn() {}\n");
        write("app/tests/test/suite.rs", "use super::*;\nfn run() { helper_fn(); }\n");

        let configs = ["Cargo.toml", "core/Cargo.toml", "app/Cargo.toml"].map(|path| (path.to_string(), fs::read_to_string(dir.join(path)).unwrap()));
        let rs_paths = [
            "core/src/lib.rs",
            "core/src/crate_root.rs",
            "core/src/inner.rs",
            "app/src/lib.rs",
            "app/tests/integration.rs",
            "app/tests/test/helpers.rs",
            "app/tests/test/suite.rs",
        ];
        let mut rs_files = HashMap::new();
        let mut raw_exports = HashMap::new();
        let mut ex = Extractor::default();
        for (i, path) in rs_paths.iter().enumerate() {
            let id = (i + 1) as i64;
            rs_files.insert((*path).to_string(), id);
            let src = fs::read_to_string(dir.join(path)).unwrap();
            let facts = ex.extract(Path::new(path), &src);
            let rows = facts
                .exports
                .into_iter()
                .map(|e| (e.name, e.local, e.from.as_ref().map(|(s, _)| s.clone()), e.from.map(|(_, n)| n)))
                .collect();
            raw_exports.insert((*path).to_string(), rows);
        }

        let ws = RustWorkspace::build(&configs, &rs_files, &raw_exports);
        assert_eq!(ws.resolve_spec("app/src/lib.rs", "my_core::Thing"), Some(rs_files["core/src/inner.rs"]));
        assert_eq!(ws.resolve_spec("app/src/lib.rs", "my_core::exported_mac"), Some(rs_files["core/src/inner.rs"]));
        assert_eq!(ws.resolve_spec("core/src/inner.rs", "crate::lib::*"), Some(rs_files["core/src/lib.rs"]));
        // Child module `suite.rs` declared inside inline `mod test` sees `use self::helpers::*` via `use super::*`!
        let suite_uses = vec![("super::*".to_string(), "*".to_string(), "*".to_string())];
        assert_eq!(
            ws.resolve_scope("app/tests/test/suite.rs", "helper_fn", "helper_fn", &suite_uses),
            Some((rs_files["app/tests/test/helpers.rs"], "helper_fn".to_string()))
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
