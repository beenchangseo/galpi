//! Rust: the types, signatures and call expressions of a file as written, for the type rules in `rust_types.rs`.
//!
//! `read` walks the syntax tree once. It writes `Symbol::written` on types and functions, `Call::expr` on calls, and one `typed` row named `IMPL` per trait `impl`.
//!
//! Types are Rust source without whitespace, comments, lifetimes and array lengths. The parts of a definition are joined with `|`:
//! - A struct or enum: `S|<T:Bound>|field:Type;Variant.0:Type`. An alias: `A|<T>|Type`. A trait: `T|<T>|Super+Super|Item:Bound=Default;...`. A constant: `C|Type`.
//! - A function: `KIND|<T:Bound>|Trait|Self type|where|<U:Bound>|self;Param type;...|Return type|where`, the first where and what is before it from the `impl` or `trait` around.
//!   A `self` by value is written `self:own` and a `self: Pin<..>` `self:Pin`. KIND is `f` (no `impl` around), `i` (in an `impl`), `t` (in a trait), then `p` when an `impl` does not make it `pub` or `pub(crate)` (`ps` for `pub(super)`, `po` for `pub(in ..)`), and `a` when it is async.
//! - A `LET` row: the value, then what the code after it says about the type: `N` for a call N made on it or on what such a call gives, `=E` for an expression of the same type.
//! - An `impl` row: `<T:Bound>|Trait|Self type|where|Item=Type;const NAME=Type;...`. Its holder is the type, or for a type parameter (`impl<N: Node> Ext for N`) the trait, with rank 1.
//!   An `impl` of no trait has one when it declares constants.
//!
//! `Call::expr` is what the call is made on, a `<A,B>` piece when type arguments are written, and one piece per argument, joined with `|`. What it is made on is an expression, or `P(path)` for `path(..)`. An expression is one of:
//! - `u(N)` a local that a `LET` row describes, `t(Type)` a value of a type, `s()` self, `g(path)` a constant, `c(N)` the value of the file's Nth call, `k(path;E...)` a value made by `Some(E)` and the like, `T(E;E)` a tuple, `A(E)` an array
//! - `f(E;name)` a field, `v(E;path;name)` a field of a variant or struct a pattern names, `i(E;INDEX)` an element, `e(E)` what a for loop takes from E
//! - `m(ON;NAME;PIECE...)` the value of a call of NAME that has no row: the rule of a macro writes it. N below may be one, too
//! - `d(E)` `*E` (`*self` of a `&self` is `s()`), `r(E)` `&*E`, `q(E)` `E?`, `w(E)` `E.await`, `o(E)` what calling E gives, `a(Type;E)` E where a type with open parts (`Vec<_>`) is asked for, `b(E;E)` branches of one type, `l(COUNT;E)` a closure and its value, `p(N;I;J)` parameter J of the closure that is argument I of call N, `n(N;I)` what call N asks for as argument I, `j(E;J)` parameter J of the function E, and nothing for what is not read
//!
//! A last piece `>E` is the type asked for where the call stands.
//!
//! Where a field is asked for (`Reader::member`), each place that names it gets what it is a field of: `f(E;name)` for `E.name`, `v(E;PATH;name)` for a field of a struct expression or pattern of PATH,
//! and nothing for the name of a method call. The rows are the same with and without it.
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
use std::sync::LazyLock;

use tree_sitter::{Language, Node, TreeCursor};

use crate::extract::{Call, Symbol, Typed};
use crate::rust::BlockUse;

/// The name of a `typed` row holding a trait `impl`.
pub(crate) const IMPL: &str = "<impl>";
/// The name of a `typed` row holding a local whose value leaves its type open. Its holder is N of `u(N)`.
pub(crate) const LET: &str = "<let>";
/// Deeper code than this is not read. It guards the stack.
const DEEPEST: usize = 200;
/// A longer expression is not kept.
const LONGEST: usize = 400;
/// A value that is not read.
const NONE: &str = "";
/// Traits whose `impl` says nothing about the type of a value: no associated type, and methods that give none of the type's own parts.
const PLAIN: &[&str] = &[
    "Debug", "Display", "Clone", "Copy", "PartialEq", "Eq", "PartialOrd", "Ord", "Hash", "Default", "From", "TryFrom", "Drop", "Send", "Sync", "Unpin", "Error", "FromStr", "AsRef", "AsMut", "Write",
    "Serialize", "Deserialize", "LowerHex", "UpperHex", "Binary",
];

/// Ids of the grammar's fields: looking one up by name for every node costs more than reading the node.
struct Fields {
    alternative: u16,
    arguments: u16,
    body: u16,
    bounds: u16,
    condition: u16,
    consequence: u16,
    element: u16,
    field: u16,
    function: u16,
    name: u16,
    operator: u16,
    parameters: u16,
    pattern: u16,
    return_type: u16,
    of_trait: u16,
    of_type: u16,
    type_arguments: u16,
    type_parameters: u16,
    value: u16,
    /// The kind of an attribute.
    attribute: u16,
}

static FIELDS: LazyLock<Fields> = LazyLock::new(|| {
    let grammar: Language = tree_sitter_rust::LANGUAGE.into();
    let id = |name: &str| grammar.field_id_for_name(name).map_or(0, |id| id.get());
    Fields {
        alternative: id("alternative"),
        arguments: id("arguments"),
        body: id("body"),
        bounds: id("bounds"),
        condition: id("condition"),
        consequence: id("consequence"),
        element: id("element"),
        field: id("field"),
        function: id("function"),
        name: id("name"),
        operator: id("operator"),
        parameters: id("parameters"),
        pattern: id("pattern"),
        return_type: id("return_type"),
        of_trait: id("trait"),
        of_type: id("type"),
        type_arguments: id("type_arguments"),
        type_parameters: id("type_parameters"),
        value: id("value"),
        attribute: grammar.id_for_node_kind("attribute_item", true),
    }
});

struct Reader<'a, 't> {
    text: &'t str,
    /// The source before macros were opened (`rust::open_macros`): of equal length, it tells `vec![x]` from `[x]`.
    original: &'t str,
    call_at: &'a HashMap<usize, usize>,
    symbol_at: &'a HashMap<(usize, usize, String), Vec<usize>>,
    block_uses: &'a [BlockUse],
    /// A field whose places are asked for (`Facts::places`).
    member: Option<&'a str>,
    /// Where it is named, and what it is a field of there.
    places: Vec<(usize, String)>,
    locals: Vec<(&'t str, Rc<str>)>,
    /// The first five parts of a function's text, of the `impl` or `trait` around.
    header: Option<String>,
    /// The function around takes `self` by reference.
    borrowed: bool,
    /// What `self` is there: `s()`, or the type written for it (`self: Pin<&mut Self>`).
    this: String,
    /// What `return` gives in the closure around, and `break` in the loop around.
    returned: Vec<String>,
    broken: Vec<String>,
    /// An expression of the type that the place of the expression read next asks for.
    asked: String,
    /// The same for what the function or closure around gives.
    gives: String,
    /// The calls whose arguments were read by what the call asks for.
    asking: BTreeSet<usize>,
    /// The `LET` rows, and which of them a call goes back to.
    lets: Vec<String>,
    rooted: HashMap<usize, usize>,
    written: Vec<(usize, String)>,
    exprs: Vec<(usize, String)>,
    impls: Vec<Typed>,
    wanted: BTreeSet<String>,
    depth: usize,
    cursor: TreeCursor<'t>,
}

/// Fills `Symbol::written` and `Call::expr`. Returns the `impl` rows, the type names and paths they write, and the places of `member`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read(
    root: Node,
    text: &str,
    original: &str,
    symbol_at: &HashMap<(usize, usize, String), Vec<usize>>,
    call_at: &HashMap<usize, usize>,
    symbols: &mut [Symbol],
    calls: &mut [Call],
    block_uses: &[BlockUse],
    member: Option<&str>,
) -> (Vec<Typed>, BTreeSet<String>, Vec<(usize, String)>) {
    let mut reader = Reader { text, original, call_at, symbol_at, block_uses, member, places: Vec::new(), locals: Vec::new(), header: None, borrowed: false, this: "s()".to_string(), returned: Vec::new(), broken: Vec::new(), asked: String::new(), gives: String::new(), asking: BTreeSet::new(), lets: Vec::new(), rooted: HashMap::new(), written: Vec::new(), exprs: Vec::new(), impls: Vec::new(), wanted: BTreeSet::new(), depth: 0, cursor: root.walk() };
    reader.all(root);
    for (at, written) in reader.written {
        symbols[at].written = Some(written);
    }
    for (at, expr) in reader.exprs {
        calls[at].expr = Some(expr);
    }
    // Calls in macros that stay closed are no part of the tree. The scan of their words noted the type or call they are made on.
    for call in calls.iter_mut().filter(|call| call.expr.is_none() && !call.lexical && call.target.is_none() && call.receiver.is_none() && call.arg.is_none()) {
        let on = match (&call.via, call.value) {
            (Some(of), None) => format!("t({of})"),
            (None, Some(at)) => format!("c({at})"),
            _ => continue,
        };
        call.expr = Some(call.field.iter().flat_map(|path| path.split('.')).fold(on, |on, name| format!("f({on};{name})")));
    }
    let lets = reader.lets.into_iter().enumerate().map(|(at, of)| Typed { holder: at.to_string(), name: LET.to_string(), of, rank: 0 });
    (reader.impls.into_iter().chain(lets).collect(), reader.wanted, reader.places)
}

impl<'t> Reader<'_, 't> {
    fn children(&mut self, node: Node<'t>) -> Vec<Node<'t>> {
        let mut out = Vec::with_capacity(node.named_child_count());
        if out.capacity() > 0 {
            out.extend(node.named_children(&mut self.cursor).filter(|child| !child.is_extra() && child.kind_id() != FIELDS.attribute));
        }
        out
    }

    /// The parts of a list with their positions. `_` is no node of its own, so the commas are counted.
    fn listed(&mut self, node: Node<'t>) -> Vec<(usize, Node<'t>)> {
        let mut nth = 0;
        let mut out = Vec::new();
        for child in node.children(&mut self.cursor) {
            match child.is_named() {
                true if !child.is_extra() => out.push((nth, child)),
                _ => nth += usize::from(child.kind() == ","),
            }
        }
        out
    }

    fn child(&mut self, node: Node<'t>, kind: &str) -> Option<Node<'t>> {
        self.children(node).into_iter().find(|child| child.kind() == kind)
    }

    fn text(&self, node: Node<'t>) -> &'t str {
        let text = &self.text[node.byte_range()];
        text.strip_prefix("r#").unwrap_or(text)
    }

    /// A type, bound or path as written, without what types are compared without.
    fn squash(&mut self, node: Node<'t>, out: &mut String) {
        match node.kind() {
            "line_comment" | "block_comment" | "lifetime" | "attribute_item" | "mutable_specifier" => return,
            "array_type" => {
                out.push('[');
                if let Some(element) = node.child_by_field_id(FIELDS.element) {
                    self.squash(element, out);
                }
                out.push(']');
                return;
            }
            "scoped_type_identifier" | "scoped_identifier" if self.child(node, "generic_type").is_none() && self.child(node, "bracketed_type").is_none() => {
                let path = self.meant(self.text(node).split_whitespace().collect(), node);
                self.want(&path);
                self.push(&path, out);
                return;
            }
            "type_identifier" => {
                let name = self.meant(self.text(node).to_string(), node);
                self.wanted.insert(name.clone());
                return self.push(&name, out);
            }
            _ => {}
        }
        if node.child_count() == 0 {
            return self.push(self.text(node), out);
        }
        let mut cursor = node.walk();
        for part in node.children(&mut cursor).collect::<Vec<_>>() {
            self.squash(part, out);
        }
    }

    /// A path in full where a `use` in a block around gives its first name.
    fn meant(&self, path: String, node: Node<'t>) -> String {
        if self.block_uses.is_empty() {
            return path;
        }
        let head = path.split("::").next().unwrap_or("");
        let line = node.start_position().row + 1;
        match self.block_uses.iter().find(|one| one.clear && one.local == head && (one.lines.0..=one.lines.1).contains(&line)) {
            Some(one) => format!("{}{}", one.spec, &path[head.len()..]),
            None => path,
        }
    }

    /// A name of a value or function, in full where a `use` in a block around gives it.
    fn used(&mut self, node: Node<'t>) -> String {
        let name = self.text(node);
        let path = self.meant(name.to_string(), node);
        if path != name {
            self.want(&path);
        }
        path
    }

    fn push(&self, word: &str, out: &mut String) {
        let wordy = |c: char| c.is_alphanumeric() || c == '_';
        if word.starts_with(wordy) && out.ends_with(wordy) {
            out.push(' ');
        }
        out.push_str(word);
    }

    /// Notes a path whose meaning the file's `use`s give. `T::Item` starts at a type.
    fn want(&mut self, path: &str) {
        if path.starts_with("Self") {
            return;
        }
        // `ast::Expr::Call` is looked up by its type.
        let of = path.rsplit_once("::").map(|(of, _)| of).filter(|of| last(of).starts_with(|c: char| c.is_ascii_uppercase()));
        self.wanted.insert(of.unwrap_or(path).to_string());
    }

    fn part(&mut self, node: Option<Node<'t>>) -> String {
        let mut out = String::new();
        if let Some(node) = node {
            self.squash(node, &mut out);
        }
        out
    }

    fn note(&mut self, item: Node<'t>, written: String) {
        let Some(name) = item.child_by_field_id(FIELDS.name) else { return };
        let key = (item.start_position().row + 1, item.end_position().row + 1, self.text(name).to_string());
        for &at in self.symbol_at.get(&key).into_iter().flatten() {
            self.written.push((at, written.clone()));
        }
    }

    fn all(&mut self, node: Node<'t>) {
        for child in self.children(node) {
            self.value(child);
        }
    }

    /// Notes what the field asked for is a field of where `name` names it. '' says that it is none.
    fn seen(&mut self, name: Option<Node<'t>>, of: impl FnOnce() -> String) {
        if let Some(name) = name.filter(|name| self.member == Some(&self.text[name.byte_range()])) {
            self.places.push((name.start_byte(), of()));
        }
    }

    /// Reads fields: `name:Type;`, or `0:Type;` where they have no names.
    fn fields(&mut self, body: Option<Node<'t>>, under: &str, out: &mut String) {
        let Some(body) = body else { return };
        let mut nth = 0;
        for field in self.children(body).into_iter().filter(|field| field.kind() != "visibility_modifier") {
            let (name, of) = match field.kind() {
                "field_declaration" => (field.child_by_field_id(FIELDS.name).map_or("", |name| self.text(name)).to_string(), field.child_by_field_id(FIELDS.of_type)),
                _ => (nth.to_string(), Some(field)),
            };
            nth += 1;
            let of = self.part(of);
            out.push_str(&format!("{under}{name}:{of};"));
            // What `project()` of `pin_project!` gives for it.
            if self.text[..field.start_byte()].trim_end().ends_with("#[pin]") {
                out.push_str(&format!("{under}{name}!:Pin<{of}>;"));
            }
        }
    }

    fn function(&mut self, node: Node<'t>) {
        // Of what the function around names, only constants reach into this one.
        let constants = self.locals.iter().filter(|(name, _)| name.starts_with(|c: char| c.is_ascii_uppercase())).cloned().collect();
        let (around, locals, borrowed, this) = (self.header.take(), std::mem::replace(&mut self.locals, constants), self.borrowed, std::mem::replace(&mut self.this, "s()".to_string()));
        let head = around.clone().unwrap_or_else(|| "f||||".to_string());
        let generics = self.part(node.child_by_field_id(FIELDS.type_parameters));
        let mut params = Vec::new();
        for param in node.child_by_field_id(FIELDS.parameters).map(|node| self.children(node)).unwrap_or_default() {
            match param.kind() {
                "self_parameter" => {
                    self.borrowed = self.text(param).starts_with('&');
                    params.push(if self.borrowed { "self" } else { "self:own" }.to_string());
                }
                "parameter" => {
                    let of = self.part(param.child_by_field_id(FIELDS.of_type));
                    let pattern = param.child_by_field_id(FIELDS.pattern);
                    if pattern.is_some_and(|pattern| pattern.kind() == "self") {
                        self.borrowed = of.starts_with('&');
                        if of.contains('<') {
                            self.this = format!("t({of})");
                        }
                        params.push(if of.starts_with("Pin<") || of.contains("::Pin<") { "self:Pin" } else { "self" }.to_string());
                        continue;
                    }
                    if let Some(pattern) = pattern {
                        self.bind(pattern, &format!("t({of})"));
                    }
                    params.push(of);
                }
                _ => {}
            }
        }
        let returns = self.part(node.child_by_field_id(FIELDS.return_type));
        let parts = self.children(node);
        let part = |kind: &str| parts.iter().copied().find(|part| part.kind() == kind);
        let bounds = self.part(part("where_clause"));
        let is_async = part("function_modifiers").is_some_and(|words| self.text(words).contains("async"));
        let (kind, rest) = head.split_at(1);
        let hidden = match part("visibility_modifier").map(|word| self.text(word)) {
            _ if kind != "i" => "",
            Some("pub" | "pub(crate)") => "",
            Some("pub(super)") => "ps",
            Some(word) if word.starts_with("pub(in") => "po",
            _ => "p",
        };
        self.note(node, format!("{kind}{hidden}{}{rest}|{generics}|{}|{returns}|{bounds}", if is_async { "a" } else { "" }, params.join(";")));
        if let Some(body) = node.child_by_field_id(FIELDS.body) {
            let of = if returns.is_empty() { String::new() } else { format!("t({returns})") };
            let around = (std::mem::take(&mut self.returned), std::mem::replace(&mut self.gives, of.clone()));
            self.asking(body, of);
            (self.returned, self.gives) = around;
        }
        (self.header, self.locals, self.borrowed, self.this) = (around, locals, borrowed, this);
    }

    /// Whether an item stands in `thread_local! { .. }`, whose statics are `LocalKey<T>`. The macro is opened, so only the source before that shows it.
    fn thread_local(&self, node: Node) -> bool {
        let before = &self.original[..node.start_byte()];
        before.rfind("thread_local!").is_some_and(|at| {
            let mut open = 0;
            before[at..].bytes().all(|byte| {
                open += i32::from(byte == b'{') - i32::from(byte == b'}');
                byte != b'}' || open > 0
            }) && open > 0
        })
    }

    fn item(&mut self, node: Node<'t>, kind: &str) -> bool {
        let generics = |reader: &mut Self| reader.part(node.child_by_field_id(FIELDS.type_parameters));
        match kind {
            "function_item" | "function_signature_item" => self.function(node),
            "struct_item" | "union_item" => {
                let mut out = format!("S|{}|", generics(self));
                self.fields(node.child_by_field_id(FIELDS.body), "", &mut out);
                self.note(node, out);
            }
            "enum_item" => {
                let mut out = format!("S|{}|", generics(self));
                for variant in node.child_by_field_id(FIELDS.body).map(|node| self.children(node)).unwrap_or_default() {
                    if let Some(name) = variant.child_by_field_id(FIELDS.name) {
                        let under = format!("{}.", self.text(name));
                        self.fields(variant.child_by_field_id(FIELDS.body), &under, &mut out);
                    }
                }
                self.note(node, out);
            }
            // What an `impl` gives a trait is no type of the file: `type Error = Error;` means the one imported.
            "type_item" if self.header.is_none() => {
                let (generics, of) = (generics(self), self.part(node.child_by_field_id(FIELDS.of_type)));
                self.note(node, format!("A|{generics}|{of}"));
            }
            "const_item" | "static_item" => {
                let of = self.part(node.child_by_field_id(FIELDS.of_type));
                self.note(node, if self.thread_local(node) { format!("C|LocalKey<{of}>") } else { format!("C|{of}") });
                if let Some(value) = node.child_by_field_id(FIELDS.value) {
                    self.value(value);
                }
            }
            "trait_item" | "impl_item" => {
                let (generics, bounds) = (generics(self), self.child(node, "where_clause"));
                let bounds = self.part(bounds);
                let is_trait = kind == "trait_item";
                let of = self.part(node.child_by_field_id(if is_trait { FIELDS.name } else { FIELDS.of_trait }));
                let this = if is_trait { "Self".to_string() } else { self.part(node.child_by_field_id(FIELDS.of_type)) };
                let body = node.child_by_field_id(FIELDS.body);
                let mut types = String::new();
                for item in body.map(|node| self.children(node)).unwrap_or_default() {
                    let Some(name) = item.child_by_field_id(FIELDS.name).filter(|_| matches!(item.kind(), "associated_type" | "type_item")) else { continue };
                    let (bounds, of) = (self.part(item.child_by_field_id(FIELDS.bounds)), self.part(item.child_by_field_id(FIELDS.of_type)));
                    types.push_str(&format!("{}{bounds}={of};", self.text(name)));
                }
                for item in body.filter(|_| !is_trait).map(|node| self.children(node)).unwrap_or_default().into_iter().filter(|item| item.kind() == "const_item") {
                    if let Some(name) = item.child_by_field_id(FIELDS.name) {
                        let of = self.part(item.child_by_field_id(FIELDS.of_type));
                        types.push_str(&format!("const {}={of};", self.text(name)));
                    }
                }
                if is_trait {
                    let above = self.part(node.child_by_field_id(FIELDS.bounds));
                    self.note(node, format!("T|{generics}|{}|{types}", above.trim_start_matches(':')));
                } else if if of.is_empty() { !types.is_empty() } else { !PLAIN.contains(&last(&of)) } {
                    let name = this.split('<').next().unwrap_or("").to_string();
                    let own = node.child_by_field_id(FIELDS.type_parameters).map(|node| self.children(node)).unwrap_or_default().into_iter().any(|param| param.child_by_field_id(FIELDS.name).is_some_and(|of| self.text(of) == name));
                    let holder = if own { of.split('<').next().unwrap_or("").to_string() } else { name };
                    if holder.starts_with(|c: char| c.is_alphabetic()) && !holder.contains(' ') {
                        self.impls.push(Typed { holder, name: IMPL.to_string(), of: format!("{generics}|{of}|{this}|{bounds}|{types}"), rank: u32::from(own) });
                    }
                }
                let around = self.header.replace(format!("{}|{generics}|{of}|{this}|{bounds}", if is_trait { "t" } else { "i" }));
                if let Some(body) = body {
                    self.all(body);
                }
                self.header = around;
            }
            "mod_item" => self.all(node),
            "type_item" | "use_declaration" | "macro_definition" | "extern_crate_declaration" | "attribute_item" | "inner_attribute_item" => {}
            _ => return false,
        }
        true
    }

    /// Names the constants of a block or module: they are there from its start.
    fn constants(&mut self, items: &[Node<'t>]) {
        for item in items.iter().filter(|item| matches!(item.kind(), "const_item" | "static_item")) {
            if let Some(name) = item.child_by_field_id(FIELDS.name) {
                let of = self.part(item.child_by_field_id(FIELDS.of_type));
                self.locals.push((self.text(name), format!("t({of})").into()));
            }
        }
    }

    /// `value` where the place asks for a type.
    fn asking(&mut self, node: Node<'t>, asked: String) -> String {
        self.asked = if asked.len() > LONGEST / 2 { String::new() } else { asked };
        self.value(node)
    }

    /// Notes the call whose argument is read by what it asks for (`n(CALL;AT)`).
    fn uses(&mut self, asked: &str) {
        self.asking.extend(asked.split("n(").nth(1).and_then(|rest| rest.split(';').next()?.parse::<usize>().ok()));
    }

    /// Whether a value may leave its type open: `None`, `[]`, `Vec::new()`, or such a value given on.
    fn vague(&mut self, node: Node<'t>) -> bool {
        match node.kind() {
            "identifier" => self.text(node) == "None",
            "array_expression" => node.named_child_count() == 0,
            "macro_invocation" => self.empty_vec(node).is_some(),
            "call_expression" => {
                let of = node.child_by_field_id(FIELDS.function).filter(|of| of.kind() != "field_expression");
                let given = node.child_by_field_id(FIELDS.arguments).map(|given| self.children(given)).unwrap_or_default();
                of.is_some_and(|of| self.text(of).ends_with("::with_capacity")) || of.is_some() && given.into_iter().all(|given| given.kind() == "integer_literal" || self.vague(given))
            }
            _ => false,
        }
    }

    /// The macro of `vec![]`: with nothing in it, it is not opened.
    fn empty_vec(&self, node: Node<'t>) -> Option<&'static str> {
        let (name, given) = self.text(node).split_once('!')?;
        vec_word(name.trim_end()).filter(|_| given.chars().all(|c| c.is_whitespace() || "[](){}".contains(c)))
    }

    /// The open local that a value is, or is a part of.
    fn root(&self, of: &str) -> Option<usize> {
        let of = of.trim_start_matches("f(");
        match of.strip_prefix("u(") {
            Some(at) => at.split(')').next()?.parse().ok(),
            None => self.rooted.get(&of.strip_prefix("c(")?.strip_suffix(')')?.parse().ok()?).copied(),
        }
    }

    /// Adds what the code says about an open local.
    fn hint(&mut self, at: usize, says: &str) {
        let known = &mut self.lets[at];
        if known.len() + says.len() < LONGEST {
            known.push('|');
            known.push_str(says);
        }
    }

    /// Reads an expression or statement and everything in it, and says what its value is.
    fn value(&mut self, node: Node<'t>) -> String {
        let kind = node.kind();
        let asked = std::mem::take(&mut self.asked);
        if self.depth >= DEEPEST || self.item(node, kind) {
            return NONE.to_string();
        }
        self.depth += 1;
        let of = self.valued(node, kind, asked);
        self.depth -= 1;
        if of.len() > LONGEST { NONE.to_string() } else { of }
    }

    /// `letter(E)`, or not read when E is not.
    fn over(&mut self, letter: char, node: Option<Node<'t>>) -> String {
        match node.map(|node| self.value(node)) {
            Some(of) if of != NONE => format!("{letter}({of})"),
            _ => NONE.to_string(),
        }
    }

    /// `over` the operand of `*x`, `x?` or `x.await`.
    fn operand(&mut self, letter: char, node: Node<'t>) -> String {
        let inner = self.children(node).first().copied();
        self.over(letter, inner)
    }

    /// The statement `pin!(x);` makes x the pinned one from there on.
    fn pin(&mut self, given: &'t str) {
        let name = given.trim_matches(|c: char| !(c.is_alphanumeric() || c == '_'));
        if let Some((_, of)) = self.locals.iter().rev().find(|(of, value)| *of == name && !value.is_empty()) {
            self.locals.push((name, format!("k(pin;{of})").into()));
        }
    }

    fn valued(&mut self, node: Node<'t>, kind: &str, asked: String) -> String {
        let field = |id: u16| node.child_by_field_id(id);
        let mark = self.locals.len();
        match kind {
            "identifier" => {
                let name = self.text(node);
                match self.locals.iter().rev().find(|(of, _)| *of == name).map(|(_, of)| of.clone()) {
                    Some(of) => {
                        if let Some(at) = self.root(&of).filter(|at| !asked.is_empty() && *of == format!("u({at})")) {
                            self.uses(&asked);
                            self.hint(at, &format!("={asked}"));
                        }
                        of.to_string()
                    }
                    None => format!("g({})", self.used(node)),
                }
            }
            "self" => self.this.clone(),
            "scoped_identifier" => format!("g({})", self.part(Some(node))),
            "string_literal" | "raw_string_literal" => "t(str)".to_string(),
            "boolean_literal" => "t(bool)".to_string(),
            "char_literal" => "t(char)".to_string(),
            "call_expression" => self.call(node, asked),
            "field_expression" => {
                let of = field(FIELDS.value).map_or(NONE.to_string(), |value| self.value(value));
                let name = field(FIELDS.field).map_or("", |name| self.text(name));
                self.seen(field(FIELDS.field), || format!("f({of};{name})"));
                if of == NONE { of } else { format!("f({of};{name})") }
            }
            "parenthesized_expression" => self.children(node).first().map_or(NONE.to_string(), |inner| self.asking(*inner, asked)),
            "tuple_expression" => {
                let part = |at: usize| if asked.is_empty() { String::new() } else { format!("f({asked};{at})") };
                format!("T({})", self.children(node).into_iter().enumerate().map(|(at, child)| self.asking(child, part(at))).collect::<Vec<_>>().join(";"))
            }
            "array_expression" => {
                let part = if asked.is_empty() { asked } else { format!("i({asked})") };
                let of: Vec<String> = self.children(node).into_iter().map(|child| self.asking(child, part.clone())).collect();
                let of = of.first().map_or(NONE, |first| first);
                // Opened, `vec![x]` is `[x]`. What another macro makes of it is not known.
                match self.original[..node.start_byte()].trim_end().strip_suffix('!').map(|before| vec_word(before.trim_end())) {
                    Some(Some(vec)) => format!("k({vec};{of})"),
                    Some(None) => NONE.to_string(),
                    None => format!("A({of})"),
                }
            }
            "reference_expression" => {
                let of = field(FIELDS.value).map_or(NONE.to_string(), |value| self.asking(value, asked));
                if let Some(of) = of.strip_prefix("d(") { format!("r({of}") } else { of }
            }
            "unary_expression" => match self.text(node).starts_with('*') {
                // `*self` where self is `&Self`.
                true if self.borrowed && self.text(node) == "*self" => "s()".to_string(),
                true => self.operand('d', node),
                false => {
                    self.all(node);
                    NONE.to_string()
                }
            },
            "try_expression" => self.operand('q', node),
            "await_expression" => self.operand('w', node),
            "binary_expression" => {
                self.all(node);
                let compares = field(FIELDS.operator).is_some_and(|operator| matches!(self.text(operator), "==" | "!=" | "<" | ">" | "<=" | ">=" | "&&" | "||"));
                if compares { "t(bool)" } else { NONE }.to_string()
            }
            "index_expression" => {
                let parts = self.children(node);
                let of = parts.first().map_or(NONE.to_string(), |of| self.value(*of));
                let range = parts.get(1).is_some_and(|by| by.kind() == "range_expression");
                let by = parts.get(1).map_or(NONE.to_string(), |by| self.value(*by));
                match by.is_empty() || by.len() > LONGEST / 4 {
                    _ if range || of == NONE => of,
                    true => format!("i({of})"),
                    false => format!("i({of};{by})"),
                }
            }
            "type_cast_expression" => {
                field(FIELDS.value).map(|value| self.value(value));
                format!("t({})", self.part(field(FIELDS.of_type)))
            }
            "struct_expression" => {
                let of = self.part(field(FIELDS.name));
                for part in field(FIELDS.body).map(|body| self.children(body)).unwrap_or_default() {
                    let asked = match part.child_by_field_id(FIELDS.field) {
                        Some(name) => format!("v(;{of};{})", self.text(name)),
                        None => format!("t({of})"),
                    };
                    if self.member.is_some() {
                        // `S { name }` gives the field of the name its value.
                        let name = part.child_by_field_id(FIELDS.field).or_else(|| self.children(part).first().copied().filter(|_| part.kind() == "shorthand_field_initializer"));
                        let written = name.map_or("", |name| self.text(name));
                        // Outside a function no row says what `Self` is: the `impl` around does.
                        let this = self.header.as_deref().and_then(|header| header.split('|').nth(3)).filter(|_| of == "Self" || of.starts_with("Self::"));
                        let of = this.map_or(of.clone(), |this| format!("{this}{}", &of[4..]));
                        self.seen(name, || format!("v(;{of};{written})"));
                    }
                    self.asking(part, asked);
                }
                format!("t({of})")
            }
            "field_initializer" => field(FIELDS.value).or(field(FIELDS.field)).map_or(NONE.to_string(), |value| self.asking(value, asked)),
            "base_field_initializer" => self.children(node).first().map_or(NONE.to_string(), |value| self.asking(*value, asked)),
            "closure_expression" => self.closure(node, None, asked),
            "assignment_expression" => {
                let parts = self.children(node);
                let of = parts.first().map_or(NONE.to_string(), |of| self.value(*of));
                let value = parts.get(1).map_or(NONE.to_string(), |value| self.asking(*value, of.clone()));
                if let Some(at) = self.root(&of).filter(|at| value != NONE && of == format!("u({at})")) {
                    self.hint(at, &format!("={value}"));
                }
                NONE.to_string()
            }
            "let_declaration" => {
                let written = self.part(field(FIELDS.of_type));
                let asked = if written.is_empty() { String::new() } else { format!("t({written})") };
                let of = field(FIELDS.value).map_or(NONE.to_string(), |value| self.asking(value, asked));
                field(FIELDS.alternative).map(|other| self.value(other));
                // `Vec<_>` leaves the rest to the value.
                let of = match written.is_empty() {
                    true => of,
                    false if of != NONE && partial(&written) => format!("a({written};{of})"),
                    false => format!("t({written})"),
                };
                let of = match (written.is_empty() || partial(&written)) && field(FIELDS.value).is_none_or(|value| self.vague(value)) {
                    true => {
                        self.lets.push(of);
                        format!("u({})", self.lets.len() - 1)
                    }
                    false => of,
                };
                if let Some(pattern) = field(FIELDS.pattern) {
                    self.bind(pattern, &of);
                }
                NONE.to_string()
            }
            "let_condition" => {
                let of = field(FIELDS.value).map_or(NONE.to_string(), |value| self.value(value));
                if let Some(pattern) = field(FIELDS.pattern) {
                    self.bind(pattern, &of);
                }
                NONE.to_string()
            }
            "if_expression" => {
                field(FIELDS.condition).map(|condition| self.value(condition));
                let first = field(FIELDS.consequence).map_or(NONE.to_string(), |then| self.asking(then, asked.clone()));
                self.locals.truncate(mark);
                let other = field(FIELDS.alternative).map_or(NONE.to_string(), |other| self.children(other).first().map_or(NONE.to_string(), |other| self.asking(*other, asked)));
                branches(vec![first, other])
            }
            "while_expression" => {
                self.all(node);
                self.locals.truncate(mark);
                NONE.to_string()
            }
            "for_expression" => {
                let of = self.over('e', field(FIELDS.value));
                if let Some(pattern) = field(FIELDS.pattern) {
                    self.bind(pattern, &of);
                }
                field(FIELDS.body).map(|body| self.value(body));
                self.locals.truncate(mark);
                NONE.to_string()
            }
            "match_expression" => {
                let of = field(FIELDS.value).map_or(NONE.to_string(), |value| self.value(value));
                let mut arms = Vec::new();
                for arm in field(FIELDS.body).map(|node| self.children(node)).unwrap_or_default().into_iter().filter(|arm| arm.kind() == "match_arm") {
                    let mark = self.locals.len();
                    if let Some(pattern) = arm.child_by_field_id(FIELDS.pattern) {
                        if let Some(inner) = self.children(pattern).first() {
                            self.bind(*inner, &of);
                        }
                        pattern.child_by_field_id(FIELDS.condition).map(|guard| self.value(guard));
                    }
                    if let Some(value) = arm.child_by_field_id(FIELDS.value) {
                        arms.push(self.asking(value, asked.clone()));
                    }
                    self.locals.truncate(mark);
                }
                branches(arms)
            }
            "block" => {
                let parts = self.children(node);
                let ends = parts.last().is_some_and(|last| last.kind() == "expression_statement" && self.text(*last).ends_with(';'));
                self.constants(&parts);
                let mut last = NONE.to_string();
                for (at, part) in parts.iter().enumerate() {
                    last = self.asking(*part, if at + 1 == parts.len() && !ends { asked.clone() } else { String::new() });
                }
                self.locals.truncate(mark);
                if ends { NONE.to_string() } else { last }
            }
            // Of an inline module. The constants of the file itself are symbols.
            "declaration_list" => {
                let items = self.children(node);
                self.constants(&items);
                items.into_iter().for_each(|item| drop(self.value(item)));
                self.locals.truncate(mark);
                NONE.to_string()
            }
            "expression_statement" | "unsafe_block" | "const_block" => {
                let mut last = NONE.to_string();
                for part in self.children(node) {
                    last = self.asking(part, asked.clone());
                }
                last
            }
            "async_block" => {
                let around = (std::mem::take(&mut self.returned), std::mem::take(&mut self.gives));
                let of = self.child(node, "block").map_or(NONE.to_string(), |body| self.value(body));
                let of = branches(std::iter::once(of).chain(std::mem::replace(&mut self.returned, around.0)).collect());
                self.gives = around.1;
                if of == NONE { of } else { format!("k(async;{of})") }
            }
            "return_expression" => {
                let of = self.children(node).first().map_or(NONE.to_string(), |of| self.asking(*of, self.gives.clone()));
                self.returned.push(of);
                NONE.to_string()
            }
            "loop_expression" => {
                let around = std::mem::take(&mut self.broken);
                self.all(node);
                self.locals.truncate(mark);
                branches(std::mem::replace(&mut self.broken, around))
            }
            "break_expression" => {
                let parts = self.children(node);
                let of = parts.last().map_or(NONE.to_string(), |of| self.value(*of));
                // `break 'outer x` may leave another loop.
                if parts.len() == 1 {
                    self.broken.push(of);
                }
                NONE.to_string()
            }
            "macro_invocation" => {
                if let Some(vec) = self.empty_vec(node) {
                    return format!("k({vec};)");
                }
                let stands = node.parent().is_some_and(|around| matches!(around.kind(), "expression_statement" | "block"));
                if let Some((_, given)) = self.text(node).split_once('!').filter(|(name, _)| stands && matches!(last(name), "pin" | "pin_mut")) {
                    self.pin(given);
                }
                NONE.to_string()
            }
            "token_tree" | "line_comment" | "block_comment" => NONE.to_string(),
            _ => {
                if node.named_child_count() > 0 {
                    self.all(node);
                }
                NONE.to_string()
            }
        }
    }

    /// A closure. `made` is the call and the position it is an argument of.
    fn closure(&mut self, node: Node<'t>, made: Option<(&str, usize)>, asked: String) -> String {
        let mark = self.locals.len();
        let params = node.child_by_field_id(FIELDS.parameters).map(|node| self.listed(node)).unwrap_or_default();
        for (nth, param) in &params {
            let (pattern, written) = match param.kind() {
                "parameter" => (param.child_by_field_id(FIELDS.pattern).unwrap_or(*param), self.part(param.child_by_field_id(FIELDS.of_type))),
                _ => (*param, String::new()),
            };
            let of = match (written.is_empty() || partial(&written), made) {
                (false, _) => format!("t({written})"),
                (true, Some((call, at))) => {
                    self.asking.extend(call.parse::<usize>());
                    format!("p({call};{at};{nth})")
                }
                _ if asked.is_empty() => NONE.to_string(),
                _ => {
                    self.uses(&asked);
                    format!("j({asked};{nth})")
                }
            };
            self.bind(pattern, &of);
        }
        let returns = self.part(node.child_by_field_id(FIELDS.return_type));
        let gives = if returns.is_empty() { String::new() } else { format!("t({returns})") };
        let around = (std::mem::take(&mut self.returned), std::mem::replace(&mut self.gives, gives.clone()));
        let of = node.child_by_field_id(FIELDS.body).map_or(NONE.to_string(), |body| self.asking(body, gives));
        let of = branches(std::iter::once(of).chain(std::mem::replace(&mut self.returned, around.0)).collect());
        self.gives = around.1;
        self.locals.truncate(mark);
        let of = if returns.is_empty() { of } else { format!("t({returns})") };
        format!("l({};{of})", params.len())
    }

    fn call(&mut self, node: Node<'t>, asked: String) -> String {
        let (Some(mut func), arguments) = (node.child_by_field_id(FIELDS.function), node.child_by_field_id(FIELDS.arguments).map(|node| self.children(node)).unwrap_or_default()) else { return NONE.to_string() };
        let mut given = String::new();
        if func.kind() == "generic_function" {
            given = self.part(func.child_by_field_id(FIELDS.type_arguments)).trim_start_matches("::").to_string();
            func = func.child_by_field_id(FIELDS.function).unwrap_or(func);
        }
        let (on, name) = match func.kind() {
            "field_expression" => {
                // `x.name()` calls a method, whatever fields x has.
                self.seen(func.child_by_field_id(FIELDS.field), String::new);
                (func.child_by_field_id(FIELDS.value).map_or(NONE.to_string(), |value| self.value(value)), func.child_by_field_id(FIELDS.field))
            }
            "identifier" if !self.locals.iter().any(|(of, _)| *of == self.text(func)) => (format!("P({})", self.used(func)), Some(func)),
            "scoped_identifier" => {
                let path = self.part(Some(func));
                if let Some((of, _)) = path.rsplit_once("::") {
                    self.want(of);
                }
                (format!("P({path})"), func.child_by_field_id(FIELDS.name))
            }
            // A local or a field that holds a function. A closure written in the file gives what its body does.
            _ => match self.value(func) {
                of if of == NONE => (of, None),
                of => (of.strip_prefix("l(").and_then(|of| of.strip_suffix(')')?.split_once(';')).map_or_else(|| format!("o({of})"), |(_, gives)| gives.to_string()), None),
            },
        };
        let id = name.and_then(|name| self.call_at.get(&name.start_byte()).copied());
        // A call that the rule of a macro writes has no row, so it is written out where its value is used. `Some(x)` and an opened `name!(x)` are no calls.
        let ruled = id.is_none() && on != NONE && name.is_some_and(|name| {
            func.kind() == "field_expression" || self.text(name).starts_with(|c: char| c.is_lowercase() || c == '_') && !self.original[func.end_byte()..].trim_start().starts_with('!')
        });
        let head = if ruled { format!("m({on};{}", name.map_or("", |name| self.text(name))) } else { on };
        // What is given to a call after what it is made on: type arguments, then one piece per argument.
        let whole = |by: char, pieces: &[String]| Some(&given).filter(|given| !given.is_empty()).into_iter().chain(pieces).fold(head.clone(), |out, piece| format!("{out}{by}{piece}"));
        let mut pieces = Vec::new();
        let opened = id.is_none() && self.original[func.end_byte()..].trim_start().starts_with('!');
        let root = id.and_then(|_| self.root(&head));
        for (at, argument) in arguments.into_iter().enumerate() {
            // `&|x| ..` is given where `&dyn Fn(X)` is asked for.
            let argument = argument.child_by_field_id(FIELDS.value).filter(|value| argument.kind() == "reference_expression" && value.kind() == "closure_expression").unwrap_or(argument);
            pieces.push(match argument.kind() {
                "closure_expression" => {
                    let call = if ruled { Some(whole(';', &pieces) + ")") } else { id.map(|id| id.to_string()) };
                    let of = if call.is_none() && !opened { self.place(&head, None, at, &asked) } else { String::new() };
                    self.closure(argument, call.as_deref().map(|call| (call, at)), of)
                }
                "call_expression" | "reference_expression" | "if_expression" | "match_expression" | "block" | "tuple_expression" | "array_expression" if !ruled && !opened => {
                    let of = self.place(&head, id, at, &asked);
                    self.asking(argument, of)
                }
                "identifier" if !ruled && !opened && !self.lets.is_empty() => {
                    let of = self.place(&head, id, at, &asked);
                    self.asking(argument, of)
                }
                _ => self.value(argument),
            });
        }
        if id.is_none() && !ruled {
            if matches!(last(self.text(func)), "pin" | "pin_mut") && node.parent().is_some_and(|around| around.kind() == "expression_statement") {
                self.pin(node.child_by_field_id(FIELDS.arguments).map_or("", |given| self.text(given)));
            }
            return match head.strip_prefix("P(").and_then(|path| path.strip_suffix(')')) {
                Some(path) => format!("k({path};{})", pieces.join(";")),
                None => head,
            };
        }
        if head == NONE {
            return head;
        }
        while pieces.last().is_some_and(|last| last == NONE) {
            pieces.pop();
        }
        match id {
            Some(id) => {
                let mut expr = whole('|', &pieces);
                // What is asked for picks an `impl`, or tells a type parameter that an argument was read by.
                if !asked.is_empty() && (self.asking.contains(&id) || pieces.is_empty() && matches!(name.map(|name| self.text(name)), Some("default" | "as_ref"))) {
                    self.uses(&asked);
                    expr = format!("{expr}|>{asked}");
                }
                self.exprs.push((id, expr));
                if let Some(at) = root {
                    self.rooted.insert(id, at);
                    if !pieces.is_empty() {
                        self.hint(at, &id.to_string());
                    }
                }
                format!("c({id})")
            }
            None => whole(';', &pieces) + ")",
        }
    }

    /// The type asked for as argument `at` of a call, or of a variant or tuple struct when the call has no row.
    fn place(&self, head: &str, id: Option<usize>, at: usize, asked: &str) -> String {
        match (id, head.strip_prefix("P(").and_then(|path| path.strip_suffix(')'))) {
            (Some(id), _) => format!("n({id};{at})"),
            (None, Some("Some" | "Ok" | "Err")) if asked.is_empty() => String::new(),
            (None, Some(path)) => format!("v({};{path};{at})", if matches!(path, "Some" | "Ok" | "Err") { asked } else { "" }),
            _ => String::new(),
        }
    }

    /// Gives the names of a pattern their part of `of`.
    fn bind(&mut self, pattern: Node<'t>, of: &str) {
        let known = of != NONE;
        match pattern.kind() {
            "identifier" | "shorthand_field_identifier" => {
                let name = self.text(pattern);
                // A constant or a unit variant binds nothing.
                if !name.starts_with(|c: char| c.is_ascii_uppercase()) {
                    self.locals.push((name, of.into()));
                }
            }
            "mut_pattern" | "ref_pattern" | "reference_pattern" => self.children(pattern).into_iter().filter(|inner| inner.kind() != "mutable_specifier").for_each(|inner| self.bind(inner, of)),
            "captured_pattern" => self.children(pattern).into_iter().for_each(|inner| self.bind(inner, of)),
            // The names of each side are the same names.
            "or_pattern" => {
                let sides = self.children(pattern);
                sides.first().map(|first| self.bind(*first, of)).unwrap_or(());
                // The other sides are read only for the fields they name.
                for side in sides.into_iter().skip(if self.member.is_some() { 1 } else { usize::MAX }) {
                    let mark = self.locals.len();
                    self.bind(side, of);
                    self.locals.truncate(mark);
                }
            }
            "tuple_pattern" | "slice_pattern" => {
                let mut after = false;
                for (nth, inner) in self.listed(pattern) {
                    after |= inner.kind() == "remaining_field_pattern";
                    let part = match pattern.kind() {
                        "slice_pattern" if known => format!("i({of})"),
                        "tuple_pattern" if known && !after => format!("f({of};{nth})"),
                        _ => NONE.to_string(),
                    };
                    self.bind(inner, &part);
                }
            }
            "tuple_struct_pattern" | "struct_pattern" => {
                let path = self.part(pattern.child_by_field_id(FIELDS.of_type));
                let mut after = false;
                for (nth, inner) in self.listed(pattern).into_iter().filter(|(_, inner)| Some(*inner) != pattern.child_by_field_id(FIELDS.of_type)) {
                    if inner.kind() == "remaining_field_pattern" {
                        after = true;
                        continue;
                    }
                    if inner.kind() == "field_pattern" {
                        let name = inner.child_by_field_id(FIELDS.name);
                        let part = format!("v({of};{path};{})", name.map_or("", |name| self.text(name)));
                        self.seen(name, || part.clone());
                        if let Some(inner) = inner.child_by_field_id(FIELDS.pattern).or(name) {
                            self.bind(inner, &part);
                        }
                        continue;
                    }
                    let part = if after { NONE.to_string() } else { format!("v({of};{path};{nth})") };
                    self.bind(inner, &part);
                }
            }
            _ => {}
        }
    }
}

/// The last name of a path, without type arguments.
pub(crate) fn last(path: &str) -> &str {
    let path = path.split('<').next().unwrap_or("");
    path.rsplit("::").next().unwrap_or(path)
}

/// The names and paths in a written type.
pub(crate) fn names(text: &str) -> impl Iterator<Item = &str> {
    let wordy = |c: char| c.is_alphanumeric() || c == '_';
    let mut rest = text;
    std::iter::from_fn(move || {
        rest = &rest[rest.find(wordy)?..];
        let mut end = 0;
        loop {
            end += rest[end..].find(|c: char| !wordy(c)).unwrap_or(rest.len() - end);
            if !(rest[end..].starts_with("::") && rest[end + 2..].starts_with(wordy)) {
                break;
            }
            end += 2;
        }
        let name;
        (name, rest) = rest.split_at(end);
        Some(name)
    })
}

/// The function that stands for the macro a text ends with, when it is `vec`, `smallvec` or the like.
fn vec_word(text: &str) -> Option<&'static str> {
    match text.rsplit(|c: char| !(c.is_alphanumeric() || c == '_')).next() {
        Some("smallvec") => Some("smallvec"),
        Some(word) if word.ends_with("vec") => Some("vec"),
        _ => None,
    }
}

/// Whether a written type leaves a part open (`Vec<_>`).
fn partial(of: &str) -> bool {
    of.split(|c: char| !(c.is_alphanumeric() || c == '_')).any(|word| word == "_")
}

/// The branches of an `if` or `match` have one type. The first few that are read are kept, `None` last: it says the least.
fn branches(of: Vec<String>) -> String {
    let mut read: Vec<String> = of.into_iter().filter(|of| of != NONE).collect();
    read.sort_by_key(|of| of == "g(None)");
    read.dedup();
    read.truncate(3);
    match read.len() {
        0 => NONE.to_string(),
        1 => read.remove(0),
        _ => format!("b({})", read.join(";")),
    }
}
