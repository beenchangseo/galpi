//! Go: the types, functions and receivers of a file as written, for the type rules in `go_types.rs`.
//!
//! `read` walks the syntax tree once. It writes `Symbol::written` on package-level types, functions and variables and on methods, and `Call::expr` on calls through a value.
//!
//! Types are Go source without spaces, parameter names, tags and array lengths:
//! - `*T`, `[]T` (arrays too), `map[K]V`, `<-T` a channel, `func(P,P)R` or `func(P)(R,R)`, `&T` a variadic parameter, `T[A,B]`, `p.T`, `!PATH.T` a name of `rules/go-library.txt`, `~T`, `A|B`, `?` a type not read
//! - `struct{a,b T;*E;}` with embedded types without a name, `interface{.M#N(P)R;E;}` where method M is the file's Nth definition of that name.
//!   `struct{@N;a T;}` is the struct written at byte N of the file, where a member is asked for
//! - `%N` is the Nth type parameter of a type (in a method, of its receiver's type), `^N` of a function. In an expression they carry their constraint, `^N{T}`, or the type that declares it, `%N{@T}`
//! - `=T` is a type declared in a function as T: T's fields, not its methods
//!
//! `Symbol::written`:
//! - A type: `[CONSTRAINT,CONSTRAINT]TYPE`, the list only with type parameters. `:TYPE` is another name for TYPE. The methods of an interface are definitions of their own and left out.
//! - A function: `[CONSTRAINT](P,P)RESULT`. Parameters are written only with type parameters, or when a function is the only one (`for x := range f`). A variable holding a function literal too.
//! - A variable: its type, or `=EXPR` when only a value is written.
//!
//! `Call::expr` is what the call is made on, an expression. An expression is one of:
//! - `t(TYPE)` a value of a type, `y(TYPE)` a type, `v(x)` a name of the package, `g(p.X)` or `g(!PATH.X)` a name of package p, or X of x when no package is called so
//! - `f(E;x)` field or method x of E. `m(E;x)` is the same where x may be a method no call names: a value called later, an argument
//! - `c(E;E...)` a call's value with its arguments (`~E` for `x...`) where E can have type parameters, `r(E;N)` its Nth value, `j(E;T,T)` E with type arguments, or an element of it
//! - `e(E)` an element by index, `k(E)` and `w(E)` the first and second value of a range over E, `s(E)` a value received from E
//! - `a(E)` `&E`, `d(E)` `*E`, `o(E;E)` an operator, `u()` not read
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;

use tree_sitter::Node;

use crate::extract::{Call, Symbol};

/// Deeper code than this is not read. It guards the stack.
const DEEPEST: usize = 300;
/// A longer expression is not kept.
const LONGEST: usize = 4000;
/// Arguments that make a call longer than this are left out.
const ARGUMENTS: usize = 1000;
/// A value that is not read.
const NONE: &str = "u()";
pub(crate) const PREDECLARED: &[&str] = &[
    "any", "bool", "byte", "comparable", "complex128", "complex64", "error", "float32", "float64", "int", "int16", "int32", "int64", "int8", "rune", "string", "uint", "uint16", "uint32", "uint64", "uint8", "uintptr",
];

/// What a name declared in a function, or a type parameter, stands for.
#[derive(Clone, Copy)]
enum Kind<'t> {
    /// A type: its `type_spec` or `type_alias`.
    Type(Node<'t>),
    /// Type parameter number `.1` with mark `%` or `^`, and its constraint. A method writes none: it is the receiver's type's (`.2` is that type's name).
    Param(char, usize, &'t str, Option<Node<'t>>),
    /// A value of a written type.
    Of(Node<'t>),
    /// A variadic parameter.
    Spread(Node<'t>),
    /// Value `.1` of the `.2` that one expression gives.
    Value(Node<'t>, usize, usize),
    /// A step (`k`, `w`) from the value of a range.
    Step(char, Node<'t>),
    Unread,
}

struct Local<'t> {
    name: &'t str,
    kind: Kind<'t>,
    /// How many of the names before it its declaration sees.
    sees: usize,
    /// Its expression, or a type's text, once asked for.
    known: Option<Rc<str>>,
}

struct Reader<'a, 't> {
    text: &'t str,
    /// Names that look like the names of imported packages, with their paths.
    named: &'a HashMap<String, String>,
    symbol_at: &'a HashMap<usize, usize>,
    call_at: &'a HashMap<usize, usize>,
    symbols: &'a [Symbol],
    calls: &'a [Call],
    /// A field whose places are asked for (`Found::places`).
    member: Option<&'a str>,
    locals: Vec<Local<'t>>,
    /// Where the innermost scope starts in `locals`.
    scope: usize,
    /// How many functions are around.
    inside: usize,
    found: Found,
    depth: usize,
}

/// What `read` found besides expressions.
#[derive(Default)]
pub(crate) struct Found {
    written: Vec<(usize, String)>,
    exprs: Vec<(usize, String)>,
    /// Names whose definition other files may have: `T`, `p.T`.
    pub wanted: BTreeSet<String>,
    /// Where the member asked for is selected or is a key of a literal: where its name starts, and the expression it is selected from. '' for a name of a package.
    pub places: Vec<(usize, String)>,
}

/// The named parts without comments. An error counts as one, so that what stands around it is not taken for the whole.
fn children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).filter(|child| !child.is_extra() || child.is_error()).collect()
}

fn field<'t>(node: Node<'t>, name: &str) -> Option<Node<'t>> {
    node.child_by_field_name(name)
}

/// The parts of a list field (`name`, `type`), without the commas.
fn fields<'t>(node: Node<'t>, name: &str) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.children_by_field_name(name, &mut cursor).filter(|child| child.is_named()).collect()
}

/// A selector whose name is not the name of a call.
fn unnamed(expr: String) -> String {
    expr.strip_prefix("f(").map(|rest| format!("m({rest}")).unwrap_or(expr)
}

/// Whether a clause declares the names on its left (`:=`) instead of assigning to them.
fn declares(node: Node) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| child.kind() == ":=")
}

/// Fills `Symbol::written` and `Call::expr`. `symbol_at` and `call_at` give a definition and a call by where its name starts.
#[allow(clippy::too_many_arguments)]
pub(crate) fn read(root: Node, text: &str, named: &HashMap<String, String>, symbol_at: &HashMap<usize, usize>, call_at: &HashMap<usize, usize>, symbols: &mut [Symbol], calls: &mut [Call], member: Option<&str>) -> Found {
    let mut reader = Reader { text, named, symbol_at, call_at, symbols, calls, member, locals: Vec::new(), scope: 0, inside: 0, found: Found::default(), depth: 0 };
    reader.visit(root);
    let mut found = reader.found;
    for (at, written) in found.written.drain(..) {
        symbols[at].written = Some(written);
    }
    for (at, expr) in found.exprs.drain(..) {
        calls[at].expr = Some(expr);
    }
    found
}

impl<'t> Reader<'_, 't> {
    fn text(&self, node: Node<'t>) -> &'t str {
        &self.text[node.byte_range()]
    }

    fn want(&mut self, name: &str) {
        if !self.found.wanted.contains(name) {
            self.found.wanted.insert(name.to_string());
        }
    }

    fn find(&self, name: &str, sees: usize) -> Option<usize> {
        self.locals[..sees].iter().rposition(|local| local.name == name)
    }

    fn push(&mut self, name: Node<'t>, kind: Kind<'t>, sees: usize) {
        let name = self.text(name);
        if name != "_" {
            self.locals.push(Local { name, kind, sees, known: None });
        }
    }

    // Types.

    /// Writes a type. `open`: how many constraints of type parameters to write into one another. A declaration writes none.
    fn ty(&mut self, node: Node<'t>, sees: usize, open: u8, out: &mut String) {
        if self.depth > DEEPEST || out.len() > 1 << 16 {
            return out.push('?');
        }
        self.depth += 1;
        self.ty_read(node, sees, open, out);
        self.depth -= 1;
    }

    fn ty_read(&mut self, node: Node<'t>, sees: usize, open: u8, out: &mut String) {
        match node.kind() {
            "type_identifier" | "identifier" => {
                let name = self.text(node);
                // A value of the same name does not hide the type: in `f(client client)` the second is the package's.
                match self.locals[..sees].iter().rposition(|local| local.name == name && matches!(local.kind, Kind::Type(_) | Kind::Param(..))) {
                    Some(at) => self.local_type(at, open, out),
                    None => {
                        if !PREDECLARED.contains(&name) {
                            self.want(name);
                        }
                        out.push_str(name);
                    }
                }
            }
            "qualified_type" | "selector_expression" => {
                let name: String = self.text(node).split_whitespace().collect();
                match name.split_once('.').and_then(|(package, name)| self.listed(package, name)) {
                    Some(listed) => out.push_str(&listed),
                    None => {
                        self.want(&name);
                        out.push_str(&name);
                    }
                }
            }
            "generic_type" => {
                if let Some(base) = field(node, "type") {
                    self.ty(base, sees, open, out);
                }
                if let Some(list) = field(node, "type_arguments") {
                    self.list(&children(list), sees, open, '[', ']', out);
                }
            }
            "index_expression" => {
                let (Some(base), Some(index)) = (field(node, "operand"), field(node, "index")) else { return out.push('?') };
                self.ty(base, sees, open, out);
                self.list(&[index], sees, open, '[', ']', out);
            }
            "pointer_type" => {
                out.push('*');
                self.only(node, sees, open, out);
            }
            "unary_expression" if field(node, "operator").is_some_and(|operator| operator.kind() == "*") => {
                out.push('*');
                self.only(node, sees, open, out);
            }
            "negated_type" => {
                out.push('~');
                self.only(node, sees, open, out);
            }
            "parenthesized_type" | "parenthesized_expression" => self.only(node, sees, open, out),
            "slice_type" | "array_type" | "implicit_length_array_type" => {
                out.push_str("[]");
                self.part(node, "element", sees, open, out);
            }
            "map_type" => {
                out.push_str("map[");
                self.part(node, "key", sees, open, out);
                out.push(']');
                self.part(node, "value", sees, open, out);
            }
            "channel_type" => {
                out.push_str("<-");
                self.part(node, "value", sees, open, out);
            }
            "function_type" => {
                out.push_str("func");
                self.signature(node, true, sees, open, out);
            }
            "struct_type" => {
                out.push_str("struct{");
                // Where it is written tells a struct without a name from another with the same fields (`Held::At`). Rows that are kept do not have it.
                if self.member.is_some() {
                    out.push_str(&format!("@{};", node.start_byte()));
                }
                for part in children(node).into_iter().flat_map(children).filter(|part| part.kind() == "field_declaration") {
                    let names = fields(part, "name");
                    for (at, name) in names.iter().enumerate() {
                        out.push_str(if at > 0 { "," } else { "" });
                        out.push_str(self.text(*name));
                    }
                    if !names.is_empty() {
                        out.push(' ');
                    } else if part.child(0).is_some_and(|first| first.kind() == "*") {
                        out.push('*');
                    }
                    self.part(part, "type", sees, open, out);
                    out.push(';');
                }
                out.push('}');
            }
            "interface_type" => {
                out.push_str("interface{");
                self.interface(node, true, sees, open, out);
                out.push('}');
            }
            "type_elem" | "type_constraint" => {
                for (at, one) in children(node).into_iter().enumerate() {
                    if at > 0 {
                        out.push('|');
                    }
                    self.ty(one, sees, open, out);
                }
            }
            _ => out.push('?'),
        }
    }

    fn part(&mut self, node: Node<'t>, name: &str, sees: usize, open: u8, out: &mut String) {
        match field(node, name) {
            Some(part) => self.ty(part, sees, open, out),
            None => out.push('?'),
        }
    }

    fn only(&mut self, node: Node<'t>, sees: usize, open: u8, out: &mut String) {
        match children(node).first() {
            Some(&part) => self.ty(part, sees, open, out),
            None => out.push('?'),
        }
    }

    fn list(&mut self, parts: &[Node<'t>], sees: usize, open: u8, start: char, end: char, out: &mut String) {
        out.push(start);
        for (at, &part) in parts.iter().enumerate() {
            if at > 0 {
                out.push(',');
            }
            self.ty(part, sees, open, out);
        }
        out.push(end);
    }

    /// The embedded types of an interface, and with `methods` its methods.
    fn interface(&mut self, node: Node<'t>, methods: bool, sees: usize, open: u8, out: &mut String) {
        for part in children(node) {
            if part.kind() != "method_elem" {
                self.ty(part, sees, open, out);
                out.push(';');
            } else if let Some(name) = field(part, "name").filter(|_| methods) {
                let word = self.text(name);
                let nth = self.symbol_at.get(&name.start_byte()).map_or(0, |&at| self.symbols[..at].iter().filter(|symbol| symbol.name == word).count());
                out.push_str(&format!(".{word}#{nth}"));
                self.signature(part, true, sees, open, out);
                out.push(';');
            }
        }
    }

    /// `(P,P)RESULT` of a function, method or function type.
    fn signature(&mut self, node: Node<'t>, params: bool, sees: usize, open: u8, out: &mut String) {
        out.push('(');
        if let Some(list) = field(node, "parameters").filter(|_| params) {
            self.params(list, sees, open, out);
        }
        out.push(')');
        match field(node, "result") {
            Some(list) if list.kind() == "parameter_list" => {
                out.push('(');
                self.params(list, sees, open, out);
                out.push(')');
            }
            Some(one) => self.ty(one, sees, open, out),
            None => {}
        }
    }

    fn params(&mut self, list: Node<'t>, sees: usize, open: u8, out: &mut String) {
        let mut some = false;
        for part in children(list) {
            let Some(of) = field(part, "type") else { continue };
            let mut one = String::from(if part.kind() == "variadic_parameter_declaration" { "&" } else { "" });
            self.ty(of, sees, open, &mut one);
            for _ in 0..fields(part, "name").len().max(1) {
                if some {
                    out.push(',');
                }
                some = true;
                out.push_str(&one);
            }
        }
    }

    /// The text of a type declared in a function, or of a type parameter.
    fn local_type(&mut self, at: usize, open: u8, out: &mut String) {
        let Local { kind, sees, .. } = self.locals[at];
        match kind {
            Kind::Param(mark, nth, of, constraint) => {
                out.push(mark);
                out.push_str(&nth.to_string());
                if open > 0 {
                    out.push('{');
                    match constraint {
                        Some(constraint) => self.ty(constraint, sees, open - 1, out),
                        None => out.push_str(&format!("@{of}")),
                    }
                    out.push('}');
                }
            }
            Kind::Type(spec) => {
                if let Some(known) = &self.locals[at].known {
                    return out.push_str(known);
                }
                // What it says of itself is not read.
                self.locals[at].known = Some("?".into());
                let mut own = String::new();
                if let Some(of) = field(spec, "type").filter(|_| field(spec, "type_parameters").is_none()) {
                    if spec.kind() == "type_spec" && matches!(of.kind(), "type_identifier" | "qualified_type" | "generic_type") {
                        own.push('=');
                    }
                    self.ty(of, sees, open, &mut own);
                } else {
                    own.push('?');
                }
                out.push_str(&own);
                self.locals[at].known = Some(own.into());
            }
            _ => out.push('?'),
        }
    }

    // Expressions.

    fn typed(&mut self, mark: &str, node: Node<'t>, sees: usize) -> String {
        let mut out = String::from(mark);
        self.ty(node, sees, 2, &mut out);
        out.push(')');
        out
    }

    /// The expression of a value.
    fn value(&mut self, node: Node<'t>, sees: usize) -> String {
        if self.depth > DEEPEST {
            return NONE.to_string();
        }
        self.depth += 1;
        let found = self.value_read(node, sees);
        self.depth -= 1;
        if found.len() > LONGEST { NONE.to_string() } else { found }
    }

    fn local(&mut self, at: usize) -> String {
        if let Kind::Type(_) | Kind::Param(..) = self.locals[at].kind {
            let mut out = String::from("y(");
            self.local_type(at, 2, &mut out);
            out.push(')');
            return out;
        }
        if let Some(known) = &self.locals[at].known {
            return known.to_string();
        }
        let sees = self.locals[at].sees;
        let found = match self.locals[at].kind {
            Kind::Of(of) => self.typed("t(", of, sees),
            Kind::Spread(of) => self.typed("t([]", of, sees),
            Kind::Value(node, _, 1) => self.value(node, sees),
            Kind::Value(node, nth, _) => {
                let call = node.kind() == "call_expression" || node.kind() == "type_conversion_expression";
                match self.value(node, sees) {
                    of if of == NONE => of,
                    of if call => format!("r({of};{nth})"),
                    // v, ok := m[k], <-c, x.(T)
                    of if nth == 0 => of,
                    _ => NONE.to_string(),
                }
            }
            Kind::Step(step, node) => self.step(step, node, sees),
            _ => NONE.to_string(),
        };
        self.locals[at].known = Some(found.as_str().into());
        found
    }

    fn step(&mut self, step: char, node: Node<'t>, sees: usize) -> String {
        match self.value(node, sees) {
            of if of == NONE => of,
            of => format!("{step}({of})"),
        }
    }

    /// A name of the package, unless a local has it.
    fn name(&mut self, node: Node<'t>, sees: usize) -> String {
        let name = self.text(node);
        match self.find(name, sees) {
            Some(at) => self.local(at),
            None if PREDECLARED.contains(&name) => format!("y({name})"),
            None => {
                self.want(name);
                format!("v({name})")
            }
        }
    }

    /// A name of an imported package that the list of libraries has.
    fn listed(&self, package: &str, name: &str) -> Option<String> {
        let path = self.named.get(package)?;
        crate::go_types::lists(path, name).then(|| format!("!{path}.{name}"))
    }

    /// `x.y`: a name of package x when no local is called so.
    fn selected(&mut self, of: Node<'t>, name: Node<'t>, sees: usize) -> String {
        let (first, name) = (self.text(of), self.text(name));
        if matches!(of.kind(), "identifier" | "package_identifier") && self.find(first, sees).is_none() {
            if let Some(listed) = self.listed(first, name) {
                return format!("g({listed})");
            }
            let whole = format!("{first}.{name}");
            self.want(&whole);
            if !self.named.contains_key(first) {
                self.want(first);
            }
            return format!("g({whole})");
        }
        match if of.kind() == "package_identifier" { self.name(of, sees) } else { self.value(of, sees) } {
            of if of == NONE => of,
            of => format!("f({of};{name})"),
        }
    }

    /// `x[y]`: type arguments, or an element.
    fn indexed(&mut self, of: Node<'t>, args: &[Node<'t>], sees: usize) -> String {
        let of = self.value(of, sees);
        if of == NONE {
            return of;
        }
        if of.starts_with("v(") || of.starts_with("g(") {
            if let Some(args) = args.iter().map(|&arg| self.as_type(arg, sees)).collect::<Option<Vec<_>>>() {
                return format!("j({of};{})", args.join(","));
            }
        }
        format!("e({of})")
    }

    /// A type written where a value may stand (an index, the argument of new). None if it is a value.
    fn as_type(&mut self, node: Node<'t>, sees: usize) -> Option<String> {
        let mut start = node;
        while matches!(start.kind(), "parenthesized_expression" | "unary_expression" | "index_expression" | "generic_type" | "pointer_type" | "parenthesized_type" | "type_elem") {
            start = children(start).first().copied()?;
        }
        let name = match start.kind() {
            "identifier" | "type_identifier" => start,
            "selector_expression" => field(start, "operand").filter(|of| of.kind() == "identifier")?,
            "qualified_type" => field(start, "package")?,
            kind if kind.ends_with("_type") => return Some(self.typed("", node, sees)).map(|text| text[..text.len() - 1].to_string()),
            _ => return None,
        };
        if self.find(self.text(name), sees).is_some_and(|at| !matches!(self.locals[at].kind, Kind::Type(_) | Kind::Param(..))) {
            return None;
        }
        let mut out = String::new();
        self.ty(node, sees, 2, &mut out);
        Some(out)
    }

    fn value_read(&mut self, node: Node<'t>, sees: usize) -> String {
        match node.kind() {
            "identifier" | "type_identifier" | "package_identifier" => self.name(node, sees),
            "selector_expression" | "qualified_type" => {
                let (of, name) = if node.kind() == "qualified_type" { ("package", "name") } else { ("operand", "field") };
                field(node, of).zip(field(node, name)).map_or(NONE.to_string(), |(of, name)| self.selected(of, name, sees))
            }
            "parenthesized_expression" => children(node).first().map_or(NONE.to_string(), |&inner| self.value(inner, sees)),
            "call_expression" => self.called(node, sees),
            // `f[T](x)` has the shape of a conversion.
            "type_conversion_expression" => match field(node, "type") {
                Some(of) if of.kind() == "generic_type" => {
                    let of = self.value(of, sees);
                    self.applied(of, &field(node, "operand").into_iter().collect::<Vec<_>>(), sees)
                }
                Some(of) => self.typed("t(", of, sees),
                None => NONE.to_string(),
            },
            "type_instantiation_expression" => match children(node).split_first() {
                Some((&of, args)) => self.indexed(of, args, sees),
                None => NONE.to_string(),
            },
            "generic_type" => match (field(node, "type"), field(node, "type_arguments")) {
                (Some(of), Some(list)) => self.indexed(of, &children(list), sees),
                _ => NONE.to_string(),
            },
            "index_expression" => match (field(node, "operand"), field(node, "index")) {
                (Some(of), Some(index)) => self.indexed(of, &[index], sees),
                _ => NONE.to_string(),
            },
            "slice_expression" => field(node, "operand").map_or(NONE.to_string(), |of| self.value(of, sees)),
            "type_assertion_expression" | "composite_literal" => field(node, "type").map_or(NONE.to_string(), |of| self.typed("t(", of, sees)),
            "func_literal" => {
                let mut out = String::from("t(func");
                self.signature(node, true, sees, 2, &mut out);
                out.push(')');
                out
            }
            "unary_expression" => {
                let Some(of) = field(node, "operand") else { return NONE.to_string() };
                match field(node, "operator").map_or("", |operator| operator.kind()) {
                    "&" => match self.value(of, sees) {
                        of if of == NONE => of,
                        of => of.strip_prefix("t(").map(|rest| format!("t(*{rest}")).unwrap_or_else(|| format!("a({of})")),
                    },
                    "*" => self.step('d', of, sees),
                    "<-" => self.step('s', of, sees),
                    "!" => NONE.to_string(),
                    _ => self.value(of, sees),
                }
            }
            "binary_expression" => {
                let (Some(left), Some(right)) = (field(node, "left"), field(node, "right")) else { return NONE.to_string() };
                match field(node, "operator").map_or("", |operator| operator.kind()) {
                    "==" | "!=" | "<" | "<=" | ">" | ">=" | "&&" | "||" => NONE.to_string(),
                    "<<" | ">>" => self.value(left, sees),
                    _ => match (self.value(left, sees), self.value(right, sees)) {
                        (left, right) if left == NONE => right,
                        (left, right) if right == NONE => left,
                        (left, right) => format!("o({left};{right})"),
                    },
                }
            }
            "pointer_type" | "slice_type" | "array_type" | "map_type" | "channel_type" | "function_type" | "struct_type" | "interface_type" | "parenthesized_type" => {
                self.typed("y(", node, sees)
            }
            _ => NONE.to_string(),
        }
    }

    /// The value of a call.
    fn called(&mut self, node: Node<'t>, sees: usize) -> String {
        let Some(function) = field(node, "function") else { return NONE.to_string() };
        let args = field(node, "arguments").map(children).unwrap_or_default();
        if function.kind() == "identifier" && self.find(self.text(function), sees).is_none() {
            let first = args.first().copied();
            match self.text(function) {
                "new" => {
                    let Some(first) = first else { return NONE.to_string() };
                    // The grammar reads `new(x.m())` as `new(x` and a call of m on it.
                    let mut cursor = node.walk();
                    if field(node, "arguments").is_some_and(|list| list.children(&mut cursor).any(|part| part.is_missing())) {
                        return self.value(first, sees);
                    }
                    // `new(x)` of a value is a pointer to it.
                    return match self.as_type(first, sees) {
                        Some(of) => format!("t(*{of})"),
                        None => match self.value(first, sees) {
                            of if of == NONE => of,
                            of => format!("a({of})"),
                        },
                    };
                }
                "make" => return first.map_or(NONE.to_string(), |of| self.typed("t(", of, sees)),
                "append" | "min" | "max" => return first.map_or(NONE.to_string(), |of| self.value(of, sees)),
                "len" | "cap" | "copy" | "panic" | "print" | "println" | "delete" | "clear" | "close" | "recover" | "complex" | "real" | "imag" => return NONE.to_string(),
                _ => {}
            }
        }
        let mut of = self.value(function, sees);
        if of == NONE {
            return of;
        }
        if function.kind() != "selector_expression" {
            of = unnamed(of);
        }
        if let Some(list) = field(node, "type_arguments") {
            let mut args = String::new();
            self.list(&children(list), sees, 2, '[', ']', &mut args);
            of = format!("j({of};{})", &args[1..args.len() - 1]);
        }
        self.applied(of, &args, sees)
    }

    /// The call of a value. Its arguments are written where it can have type parameters.
    fn applied(&mut self, of: String, args: &[Node<'t>], sees: usize) -> String {
        if of == NONE {
            return of;
        }
        let mut out = format!("c({of}");
        if matches!(of.as_bytes()[0], b'v' | b'g' | b'j') {
            self.arguments(args, sees, &mut out);
            if out.len() > ARGUMENTS {
                out.truncate("c(".len() + of.len());
            }
        }
        out.push(')');
        out
    }

    /// The arguments up to the last one that is read.
    fn arguments(&mut self, args: &[Node<'t>], sees: usize, out: &mut String) {
        let mut end = out.len();
        for &arg in args {
            let (mark, arg) = match arg.kind() {
                "variadic_argument" => ("~", children(arg).first().copied().unwrap_or(arg)),
                _ => ("", arg),
            };
            let one = unnamed(self.value(arg, sees));
            out.push(';');
            out.push_str(mark);
            out.push_str(&one);
            if one != NONE {
                end = out.len();
            }
        }
        out.truncate(end);
    }

    // Declarations and statements.

    fn note(&mut self, name: Node<'t>, written: String) {
        if let Some(&at) = self.symbol_at.get(&name.start_byte()).filter(|_| !written.is_empty()) {
            self.found.written.push((at, written));
        }
    }

    fn scoped(&mut self, read: impl FnOnce(&mut Self)) {
        let (scope, count) = (self.scope, self.locals.len());
        self.scope = count;
        read(self);
        self.locals.truncate(count);
        self.scope = scope;
    }

    fn all(&mut self, node: Node<'t>) {
        for child in children(node) {
            self.visit(child);
        }
    }

    fn generics(&mut self, list: Option<Node<'t>>, mark: char) -> usize {
        let (start, mut nth) = (self.locals.len(), 0);
        for part in list.map(children).unwrap_or_default() {
            for name in fields(part, "name") {
                self.locals.push(Local { name: self.text(name), kind: Kind::Param(mark, nth, "", field(part, "type")), sees: 0, known: None });
                nth += 1;
            }
        }
        let end = self.locals.len();
        self.locals[start..].iter_mut().for_each(|local| local.sees = end);
        nth
    }

    /// `[CONSTRAINT,CONSTRAINT]` of the last `count` names.
    fn constraints(&mut self, count: usize, out: &mut String) {
        let sees = self.locals.len();
        let parts: Vec<Node> = self.locals[sees - count..].iter().filter_map(|local| if let Kind::Param(_, _, _, of) = local.kind { of } else { None }).collect();
        if !parts.is_empty() {
            self.list(&parts, sees, 0, '[', ']', out);
        }
    }

    fn function(&mut self, node: Node<'t>) {
        self.scoped(|this| {
            // The names a method gives to its receiver's type parameters.
            let receiver = field(node, "receiver");
            if let Some(mut of) = receiver.and_then(|list| children(list).first().copied()).and_then(|one| field(one, "type")) {
                while let "pointer_type" | "parenthesized_type" = of.kind() {
                    let Some(&inner) = children(of).first() else { break };
                    of = inner;
                }
                if let (Some(base), Some(list)) = (field(of, "type"), field(of, "type_arguments")) {
                    let base = this.text(base);
                    for (nth, name) in children(list).into_iter().enumerate() {
                        let sees = this.locals.len();
                        this.push(name, Kind::Param('%', nth, base, None), sees);
                    }
                }
            }
            let count = this.generics(field(node, "type_parameters"), '^');
            if let Some(name) = field(node, "name") {
                let mut written = String::new();
                this.constraints(count, &mut written);
                this.wrote(node, count > 0, &mut written);
                this.note(name, written);
            }
            this.body(node, receiver);
        });
    }

    /// The signature a definition writes: nothing if it says nothing of a value.
    fn wrote(&mut self, node: Node<'t>, generic: bool, out: &mut String) {
        let sees = self.locals.len();
        let params = field(node, "parameters").map(children).unwrap_or_default();
        // for x := range f
        let ranged = params.len() == 1 && field(params[0], "type").is_some_and(|of| of.kind() == "function_type");
        if generic || ranged || field(node, "result").is_some() {
            self.signature(node, generic || ranged, sees, 0, out);
        }
    }

    /// Reads a function's body in one scope with its parameters and named results.
    fn body(&mut self, node: Node<'t>, receiver: Option<Node<'t>>) {
        let sees = self.locals.len();
        for list in receiver.into_iter().chain(field(node, "parameters")).chain(field(node, "result").filter(|list| list.kind() == "parameter_list")) {
            for part in children(list) {
                let Some(of) = field(part, "type") else { continue };
                let kind = if part.kind() == "variadic_parameter_declaration" { Kind::Spread(of) } else { Kind::Of(of) };
                for name in fields(part, "name") {
                    self.push(name, kind, sees);
                }
            }
        }
        if let Some(body) = field(node, "body") {
            self.inside += 1;
            self.all(body);
            self.inside -= 1;
        }
    }

    fn type_spec(&mut self, spec: Node<'t>) {
        let Some((name, of)) = field(spec, "name").zip(field(spec, "type")) else { return };
        if self.inside > 0 {
            let sees = self.locals.len() + 1;
            return self.push(name, Kind::Type(spec), sees);
        }
        self.scoped(|this| {
            let count = this.generics(field(spec, "type_parameters"), '%');
            let sees = this.locals.len();
            let mut written = String::new();
            this.constraints(count, &mut written);
            if spec.kind() == "type_alias" {
                written.push(':');
            }
            if of.kind() == "interface_type" {
                written.push_str("interface{");
                this.interface(of, false, sees, 0, &mut written);
                written.push('}');
                for method in children(of).into_iter().filter(|part| part.kind() == "method_elem") {
                    let mut own = String::new();
                    this.wrote(method, false, &mut own);
                    if let Some(name) = field(method, "name") {
                        this.note(name, own);
                    }
                }
            } else {
                this.ty(of, sees, 0, &mut written);
            }
            this.note(name, written);
        });
    }

    fn var_spec(&mut self, spec: Node<'t>) {
        let (names, of, values) = (fields(spec, "name"), field(spec, "type"), field(spec, "value").map(children).unwrap_or_default());
        for &value in &values {
            self.visit(value);
        }
        let sees = self.locals.len();
        for (nth, &name) in names.iter().enumerate() {
            let kind = match (of, values.len()) {
                (Some(of), _) => Kind::Of(of),
                (None, count) if count == names.len() => Kind::Value(values[nth], 0, 1),
                (None, 1) => Kind::Value(values[0], nth, names.len()),
                _ => Kind::Unread,
            };
            if self.inside > 0 {
                self.push(name, kind, sees);
                continue;
            }
            let mut written = String::new();
            match kind {
                Kind::Of(of) => self.ty(of, sees, 0, &mut written),
                Kind::Value(value, _, 1) if value.kind() == "func_literal" => self.wrote(value, false, &mut written),
                // Its expression, read as a local's.
                _ => {
                    self.locals.push(Local { name: "", kind, sees, known: None });
                    let own = self.local(sees);
                    self.locals.truncate(sees);
                    if own != NONE {
                        written = format!("={own}");
                    }
                }
            }
            self.note(name, written);
        }
    }

    /// A constant written without a type and a value has those of the one before it.
    fn const_declaration(&mut self, node: Node<'t>) {
        let mut last: (Option<Node>, Vec<Node>) = (None, Vec::new());
        for spec in children(node) {
            let (of, values) = (field(spec, "type"), field(spec, "value").map(children).unwrap_or_default());
            for &value in &values {
                self.visit(value);
            }
            if of.is_some() || !values.is_empty() {
                last = (of, values);
            }
            let sees = self.locals.len();
            for (nth, name) in fields(spec, "name").into_iter().enumerate() {
                let kind = match (last.0, last.1.get(nth)) {
                    (Some(of), _) => Kind::Of(of),
                    (None, Some(&value)) => Kind::Value(value, 0, 1),
                    _ => Kind::Unread,
                };
                if self.inside > 0 {
                    self.push(name, kind, sees);
                    continue;
                }
                let mut of = String::new();
                match kind {
                    Kind::Of(node) => self.ty(node, sees, 0, &mut of),
                    // const X = T(1)
                    Kind::Value(node, ..) if node.kind() == "call_expression" => match field(node, "function") {
                        Some(function) if matches!(function.kind(), "identifier" | "selector_expression") => self.ty(function, sees, 0, &mut of),
                        _ => {}
                    },
                    _ => {}
                }
                let plain = |of: &str| of.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '.') && !PREDECLARED.contains(&of);
                if plain(&of) && !matches!(of.as_str(), "len" | "cap" | "min" | "max" | "real" | "imag" | "complex") {
                    self.note(name, of);
                }
            }
        }
    }

    /// Declares the names on the left of `:=`. A name the scope already has keeps its type.
    fn declare(&mut self, names: &[Node<'t>], kind: impl Fn(usize) -> Kind<'t>) {
        let (sees, scope) = (self.locals.len(), self.scope);
        for (nth, &name) in names.iter().enumerate().filter(|(_, name)| name.kind() == "identifier") {
            let word = self.text(name);
            if !self.locals[scope..sees].iter().any(|local| local.name == word) {
                self.push(name, kind(nth), sees);
            }
        }
    }

    /// Writes what a call is made on.
    fn call(&mut self, node: Node<'t>) {
        let Some(mut function) = field(node, "function") else { return };
        while function.kind() == "parenthesized_expression" {
            let Some(&inner) = children(function).first() else { return };
            function = inner;
        }
        if let (Some(of), Some(name)) = (field(function, "operand"), field(function, "field")) {
            self.made_on(of, name);
        }
    }

    fn made_on(&mut self, of: Node<'t>, name: Node<'t>) {
        let Some(&at) = self.call_at.get(&name.start_byte()).filter(|&&at| self.calls[at].target.is_none()) else { return };
        let sees = self.locals.len();
        if matches!(of.kind(), "identifier" | "package_identifier") && self.named.contains_key(self.text(of)) && self.find(self.text(of), sees).is_none() {
            return;
        }
        let expr = self.value(of, sees);
        if expr != NONE {
            self.found.exprs.push((at, expr));
        }
    }

    /// Notes what the member asked for is selected from.
    fn place(&mut self, of: Node<'t>, name: Node<'t>) {
        if self.member != Some(self.text(name)) {
            return;
        }
        let sees = self.locals.len();
        let package = matches!(of.kind(), "identifier" | "package_identifier") && self.named.contains_key(self.text(of)) && self.find(self.text(of), sees).is_none();
        let expr = if package { String::new() } else { self.value(of, sees) };
        self.found.places.push((name.start_byte(), expr));
    }

    /// The value the braces of a literal make: of its written type, or an element of the literal around where none is written (`[]T{{..}}`).
    fn literal(&mut self, braces: Node<'t>, sees: usize) -> String {
        let Some(holder) = braces.parent() else { return NONE.to_string() };
        if holder.kind() == "composite_literal" {
            return self.value(holder, sees);
        }
        // An element is `literal_element` in `literal_value`, or the value of a `keyed_element` in one. A key that is a literal has the type of the keys, which is not read.
        let around = holder.parent().filter(|_| holder.kind() == "literal_element");
        let outer = match around {
            Some(list) if list.kind() == "literal_value" => Some(list),
            Some(pair) if pair.kind() == "keyed_element" && field(pair, "value") == Some(holder) => pair.parent(),
            _ => None,
        };
        outer.filter(|list| list.kind() == "literal_value").map_or(NONE.to_string(), |list| format!("e({})", self.literal(list, sees)))
    }

    fn visit(&mut self, node: Node<'t>) {
        if self.depth > DEEPEST {
            return;
        }
        self.depth += 1;
        self.visit_read(node);
        self.depth -= 1;
    }

    fn visit_read(&mut self, node: Node<'t>) {
        match node.kind() {
            "identifier" | "field_identifier" | "type_identifier" | "interpreted_string_literal" | "raw_string_literal" | "int_literal" | "float_literal" | "rune_literal" | "nil" | "true" | "false" | "import_declaration" | "package_clause"
            | "comment" => {}
            "function_declaration" | "method_declaration" => self.function(node),
            "func_literal" => self.scoped(|this| this.body(node, None)),
            "block" | "if_statement" | "for_statement" | "expression_switch_statement" | "select_statement" | "expression_case" | "default_case" | "communication_case" => self.scoped(|this| this.all(node)),
            "type_switch_statement" => self.scoped(|this| {
                let alias = field(node, "alias").and_then(|list| children(list).first().copied());
                let value = field(node, "value");
                for part in [field(node, "initializer"), value].into_iter().flatten() {
                    this.visit(part);
                }
                for case in children(node).into_iter().filter(|part| matches!(part.kind(), "type_case" | "default_case")) {
                    this.scoped(|this| {
                        if let (Some(alias), Some(value)) = (alias, value) {
                            let sees = this.locals.len();
                            // In a case of several types, of nil, and in default, it has the type of what is switched on.
                            let kind = match fields(case, "type")[..] {
                                [one] if this.text(one) != "nil" => Kind::Of(one),
                                _ => Kind::Value(value, 0, 1),
                            };
                            this.push(alias, kind, sees);
                        }
                        this.all(case);
                    });
                }
            }),
            "short_var_declaration" => {
                let (names, values) = (field(node, "left").map(children).unwrap_or_default(), field(node, "right").map(children).unwrap_or_default());
                for &value in &values {
                    self.visit(value);
                }
                self.declare(&names, |nth| match values.len() {
                    count if count == names.len() => Kind::Value(values[nth], 0, 1),
                    1 => Kind::Value(values[0], nth, names.len()),
                    _ => Kind::Unread,
                });
            }
            "range_clause" | "receive_statement" => {
                let Some(of) = field(node, "right") else { return };
                self.visit(of);
                if let Some(names) = field(node, "left").filter(|_| declares(node)).map(children) {
                    let ranged = node.kind() == "range_clause";
                    self.declare(&names, |nth| match (ranged, nth) {
                        (true, _) => Kind::Step(if nth == 0 { 'k' } else { 'w' }, of),
                        (false, 0) => Kind::Value(of, 0, 1),
                        _ => Kind::Unread,
                    });
                }
            }
            "type_declaration" => children(node).into_iter().for_each(|spec| self.type_spec(spec)),
            "var_declaration" => {
                for part in children(node) {
                    match part.kind() {
                        "var_spec_list" => children(part).into_iter().for_each(|spec| self.var_spec(spec)),
                        _ => self.var_spec(part),
                    }
                }
            }
            "const_declaration" => self.const_declaration(node),
            "call_expression" => {
                self.call(node);
                self.all(node);
            }
            // `new(x.f())` is read as `new` of a type `x.f` (see the rules on `new(expression)`).
            "qualified_type" => {
                if let (Some(of), Some(name)) = (field(node, "package"), field(node, "name")) {
                    self.made_on(of, name);
                    // `c.handlers[c.index](c)` is read as a conversion to the type `c.handlers` with the type argument `c.index`.
                    self.place(of, name);
                }
            }
            "selector_expression" if self.member.is_some() => {
                if let (Some(of), Some(name)) = (field(node, "operand"), field(node, "field")) {
                    self.place(of, name);
                }
                self.all(node);
            }
            "keyed_element" if self.member.is_some() => {
                let key = field(node, "key").and_then(|key| children(key).first().copied()).filter(|key| key.kind() == "identifier" && self.member == Some(self.text(*key)));
                if let (Some(key), Some(braces)) = (key, node.parent()) {
                    let sees = self.locals.len();
                    let of = self.literal(braces, sees);
                    self.found.places.push((key.start_byte(), of));
                }
                self.all(node);
            }
            _ => self.all(node),
        }
    }
}
