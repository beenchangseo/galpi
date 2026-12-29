//! Java: the types, methods and call expressions of a file as written, for the type rules in `java_types.rs`.
//!
//! `read` walks the syntax tree once. It writes `Symbol::written` on types, methods and constructors, and `Call::expr` on calls.
//!
//! Types are written without whitespace and annotations. `%T` is a type variable of a class, `^T` one of a method, `?`, `?+B` (extends) and `?-B` (super) are wildcards,
//! `<*>` are type arguments not written (`new C<>()`), `C<@>` is the class C around the place itself, and `*` is a type not read. In an expression a type variable carries its bound: `%T{Foo}`, or `%T{}` without one.
//! - A type: `<T:Bound&Bound,U>+Super<%T>;Interface|field Type|*component Type`. `+` marks the superclass. An enum's constants are fields of the enum's type.
//! - A method: `!<R:Bound>Return(Param;Param...)`. `!` marks a method without a body. A constructor returns nothing.
//!
//! `Call::expr` is what the call is made on, then `|` and one piece per argument (after a `<A,B>` piece when type arguments are written), then a `>E` piece for what the call is made for when a lambda among the arguments may need it.
//! What it is made on is an expression, `b(LEVELS)` for a bare call, or `k(Type)` for a constructor (`k(x(E))` for `super(...)`). LEVELS are the classes around the place, innermost first, that may have the name: `C:Name`, or `A:Type` for an anonymous class of Type.
//! `#L.M:Type` is the anonymous class of Type itself: it declares methods of the called name on lines L and M. `A~B~T` is a type name in the bodies of anonymous classes of A and, around it, B: T may be a member type they inherit. An expression is one of:
//! - `t(Type)` a value, `s(Type)` a type name, `c(N)` the value of the file's Nth call, `f(E;name)` a field, `a(E)` an array's element, `e(E)` what a for loop takes from E, `x(E)` E's superclass (super), `x(E;I)` E's interface I (I.super), `i(E;Type)` an instance of the member type of E's type (outer.new Inner())
//! - `n(name;LEVELS;E)` a name no scope around declares, looked up in LEVELS first and then E if there is one
//! - `l(KIND;COUNT;i|x;E...)` a lambda: v returns nothing, r returns a value, b fits both; its parameter count; parameters without types (i) or with; the values it returns
//! - `m(E;name)` a method reference, `q(E;E...)` one of several values (a conditional, a switch, what a multi-catch caught), `w(E)` what a `var` variable holds, `o(+|-;E;E)` an operator, `u()` not read
//! - What something is made for: `g(N;I)` what argument I of call N is, `y(E)` what a lambda made for E returns, `h(Type;COUNT;I)` argument I of an enum constant with COUNT of them
//! - A lambda's parameter J: `p(N;I;J)` of argument I of call N, `z(E;J)` of a lambda made for E
//!
//! Where a field or enum constant is asked for (`Extractor::member`), `read` also returns each place it is named: the line, then one of
//! - `.E` selected from E. `.E F` where the names before it are fields (E) or a package and a type (F): F counts when E has no type
//! - `:ITEMS` a name alone. ITEMS are the classes around that may inherit it, innermost first (`C:Name`, `A:Type`), then `@N` for the class whose body starts at byte N and declares it, or `L` for a local
//! - `?E ITEMS` a `case` label: a constant of the enum E is, else the name alone
use std::collections::{BTreeSet, HashMap, HashSet};

use tree_sitter::Node;

use crate::{
    extract::{Call, Symbol},
    java_types::java_lang,
};

/// Deeper code than this is not read. It guards the stack.
const DEEPEST: usize = 300;
/// A longer expression is not kept.
const LONGEST: usize = 2000;

/// A class around the place being read.
struct Level {
    /// The class's name, or an anonymous class's written type.
    of: String,
    anonymous: bool,
    /// Whether it names an ancestor, which may have members this file does not show.
    open: bool,
    fields: HashMap<String, String>,
    /// Method name → the lines its declarations start on, as in `#L.M:Type`.
    methods: HashMap<String, String>,
    /// How many local names were in scope where the class starts.
    locals: usize,
    /// Where its body starts.
    at: usize,
}

/// What an expression's value is made for: an argument of a call, the type of an expression, or what a lambda made for something returns.
#[derive(Clone)]
enum Target {
    Argument(usize, usize),
    Typed(String),
    Returned(Box<Target>),
}

impl Target {
    fn written(&self) -> String {
        match self {
            Target::Argument(call, argument) => format!("g({call};{argument})"),
            Target::Typed(of) => of.clone(),
            Target::Returned(of) => format!("y({})", of.written()),
        }
    }
}

struct Reader<'a, 't> {
    text: &'t str,
    call_index: &'a HashMap<usize, usize>,
    symbol_at: &'a HashMap<usize, usize>,
    locals: Vec<(&'t str, String)>,
    /// Type variables in scope: name, `%` or `^`, bound.
    generics: Vec<(&'t str, char, String)>,
    levels: Vec<Level>,
    /// The values the lambdas around return and what those are made for, innermost last. None for a method body.
    returns: Vec<Option<(Vec<String>, Option<Target>)>>,
    /// The return type of the method around, for a returned lambda.
    result: Option<String>,
    /// The values of the switches around and what those are made for, innermost last.
    yields: Vec<(Vec<String>, Option<Target>)>,
    written: Vec<(usize, String)>,
    exprs: Vec<(usize, String)>,
    wanted: BTreeSet<String>,
    /// The types this file declares or imports by name.
    known: HashSet<String>,
    /// A field or enum constant whose places are asked for, and the places found.
    member: Option<&'a str>,
    places: Vec<(usize, String)>,
    /// What the switches around are made on, innermost last, where a member is asked for.
    switched: Vec<String>,
    depth: usize,
}

const NONE: &str = "u()";
const BOOLEAN: &str = "t(boolean)";
const STRING: &str = "t(java.lang.String)";

/// What a `var` variable holds: its type is not what the variable is passed for later.
fn settled(value: Option<String>) -> String {
    match value {
        Some(value) if value.starts_with("c(") || value.starts_with("q(") => format!("w({value})"),
        Some(value) => value,
        None => NONE.to_string(),
    }
}

fn children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).filter(|child| !child.is_extra()).collect()
}

fn child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    children(node).into_iter().find(|child| child.kind() == kind)
}

/// Fills `Symbol::written` and `Call::expr`, and returns the type names they write: simple ones, and whole ones that start with a package. `symbol_at` and `call_index` give a definition and a call by where its name starts.
/// With `member`, also returns where that field or enum constant is named: the byte its name starts at, and the place as the top of this file writes it.
pub(crate) fn read(root: Node, text: &str, symbol_at: &HashMap<usize, usize>, call_index: &HashMap<usize, usize>, symbols: &mut [Symbol], calls: &mut [Call], member: Option<&str>) -> (BTreeSet<String>, Vec<(usize, String)>) {
    let imported = children(root).into_iter().filter(|one| one.kind() == "import_declaration").filter_map(|one| child(one, "scoped_identifier")?.child_by_field_name("name"));
    let mut known: HashSet<String> = imported.map(|name| text[name.byte_range()].to_string()).collect();
    known.extend(symbols.iter().filter(|symbol| matches!(symbol.kind.as_str(), "class" | "interface" | "enum" | "record" | "annotation")).map(|symbol| symbol.name.clone()));
    let mut reader = Reader {
        text,
        call_index,
        symbol_at,
        locals: Vec::new(),
        generics: Vec::new(),
        levels: Vec::new(),
        returns: Vec::new(),
        result: None,
        yields: Vec::new(),
        written: Vec::new(),
        exprs: Vec::new(),
        wanted: BTreeSet::new(),
        known,
        member,
        places: Vec::new(),
        switched: Vec::new(),
        depth: 0,
    };
    reader.visit(root);
    for (index, written) in reader.written {
        symbols[index].written = Some(written);
    }
    for (index, expr) in reader.exprs {
        calls[index].expr = Some(expr).filter(|expr| expr.len() <= LONGEST);
    }
    (reader.wanted, reader.places)
}

impl<'t> Reader<'_, 't> {
    fn text(&self, node: Node<'t>) -> &'t str {
        &self.text[node.byte_range()]
    }

    /// Notes a dotted type name: the type it starts with, or all of it when it starts with a package.
    fn want(&mut self, name: &str) {
        let first = name.split('.').next().unwrap_or("");
        self.wanted.insert(if first.starts_with(|c: char| c.is_ascii_lowercase()) { name } else { first }.to_string());
    }

    /// A type name after the types of the anonymous classes around, innermost first (`A~B~T`): T may be a member type one of them inherits. A name this file declares or imports is taken as that.
    fn inside(&self, name: &str) -> String {
        let first = name.split('.').next().unwrap_or("");
        if first.starts_with(|c: char| c.is_ascii_lowercase()) || self.known.contains(first) || java_lang(first) {
            return name.to_string();
        }
        let around = self.levels.iter().rev().filter(|level| level.anonymous).filter_map(|level| level.of.split('<').next()?.rsplit('~').next());
        around.filter(|of| !of.contains(['*', '['])).chain([name]).collect::<Vec<_>>().join("~")
    }

    fn dims(&self, node: Option<Node<'t>>) -> String {
        "[]".repeat(node.map_or(0, |node| self.text(node).matches('[').count()))
    }

    /// A written type. With `bounds`, type variables carry their bounds.
    fn ty(&mut self, node: Node<'t>, bounds: bool) -> String {
        match node.kind() {
            "type_identifier" | "identifier" => {
                let name = self.text(node);
                if let Some((_, mark, bound)) = self.generics.iter().rev().find(|(of, ..)| *of == name) {
                    return if bounds { format!("{mark}{name}{{{bound}}}") } else { format!("{mark}{name}") };
                }
                self.wanted.insert(name.to_string());
                self.inside(name)
            }
            "scoped_type_identifier" => {
                let mut name = String::new();
                for part in children(node) {
                    let one = match part.kind() {
                        "type_identifier" | "identifier" => self.text(part).to_string(),
                        "scoped_type_identifier" => self.ty(part, false),
                        // Outer<A>.Inner: Outer's arguments are dropped.
                        "generic_type" => self.ty(part, false).split('<').next().unwrap_or("").to_string(),
                        _ => continue,
                    };
                    name = if name.is_empty() { one } else { format!("{name}.{one}") };
                }
                self.want(&name);
                self.inside(&name)
            }
            "generic_type" => {
                let parts = children(node);
                let Some(&base) = parts.first() else { return "*".to_string() };
                let name = self.ty(base, bounds);
                let args: Vec<String> = parts.iter().skip(1).filter(|part| part.kind() == "type_arguments").flat_map(|part| children(*part)).map(|arg| self.ty(arg, bounds)).collect();
                format!("{name}<{}>", if args.is_empty() { "*".to_string() } else { args.join(",") })
            }
            "array_type" => {
                let element = node.child_by_field_name("element").map_or_else(|| "*".to_string(), |element| self.ty(element, bounds));
                format!("{element}{}", self.dims(node.child_by_field_name("dimensions")))
            }
            "annotated_type" => children(node).into_iter().rfind(|part| !part.kind().ends_with("annotation")).map_or_else(|| "*".to_string(), |part| self.ty(part, bounds)),
            "wildcard" => {
                let mut cursor = node.walk();
                let mut mark = None;
                for part in node.children(&mut cursor) {
                    match part.kind() {
                        "extends" => mark = Some('+'),
                        "super" => mark = Some('-'),
                        kind if part.is_named() && !kind.ends_with("annotation") => return format!("?{}{}", mark.unwrap_or('+'), self.ty(part, bounds)),
                        _ => {}
                    }
                }
                "?".to_string()
            }
            "integral_type" | "floating_point_type" | "boolean_type" | "void_type" => self.text(node).to_string(),
            _ => "*".to_string(),
        }
    }

    /// Puts a declaration's type parameters in scope and returns them as written (`<T:Bound,U>`).
    fn generic(&mut self, node: Node<'t>, mark: char) -> String {
        let Some(list) = node.child_by_field_name("type_parameters").or_else(|| child(node, "type_parameters")) else { return String::new() };
        let from = self.generics.len();
        let mut bounds = Vec::new();
        for one in children(list) {
            let Some(name) = child(one, "type_identifier").or_else(|| child(one, "identifier")) else { continue };
            self.generics.push((self.text(name), mark, "*".to_string()));
            bounds.push(child(one, "type_bound"));
        }
        for (index, bound) in bounds.into_iter().enumerate() {
            self.generics[from + index].2 = bound.map(children).unwrap_or_default().into_iter().map(|one| self.ty(one, false)).collect::<Vec<_>>().join("&");
        }
        let written: Vec<String> = self.generics[from..].iter().map(|(name, _, bound)| if bound.is_empty() { name.to_string() } else { format!("{name}:{bound}") }).collect();
        format!("<{}>", written.join(","))
    }

    /// The type of a declared name: its written type with the dimensions written after the name.
    fn declared(&mut self, of: Node<'t>, declarator: Node<'t>, bounds: bool) -> String {
        format!("{}{}", self.ty(of, bounds), self.dims(declarator.child_by_field_name("dimensions")))
    }

    /// A type a class header names. A member type of the class is not in scope there (JLS 6.3): its name is what the file imports, else the package's type, written with the package.
    fn ancestor(&mut self, of: Node<'t>, body: Option<Node<'t>>) -> String {
        let written = self.ty(of, false);
        let end = written.find('<').unwrap_or(written.len());
        let name = &written[..end];
        let member = |one: &Node<'t>| one.kind().ends_with("_declaration") && one.child_by_field_name("name").is_some_and(|at| self.text(at) == name) && !matches!(one.kind(), "method_declaration" | "constructor_declaration");
        if !body.map(children).unwrap_or_default().iter().any(member) {
            return written;
        }
        let mut root = of;
        while let Some(up) = root.parent() {
            root = up;
        }
        let path = |one: Node<'t>| child(one, "scoped_identifier").or_else(|| child(one, "identifier")).map_or("", |path| self.text(path)).to_string();
        let mut full = None;
        for one in children(root) {
            match (one.kind(), path(one)) {
                ("package_declaration", package) => full = full.or(Some(format!("{package}.{name}"))),
                ("import_declaration", spec) if spec.rsplit('.').next() == Some(name) => full = Some(spec),
                _ => {}
            }
        }
        let Some(full) = full else { return "*".to_string() };
        self.want(&full);
        format!("{full}{}", &written[end..])
    }

    fn class(&mut self, node: Node<'t>) {
        let Some(name) = node.child_by_field_name("name") else { return };
        let generics = self.generics.len();
        let vars = self.generic(node, '%');
        let named = self.text(name).to_string();
        let mut above: Vec<String> = Vec::new();
        let body = node.child_by_field_name("body");
        if let Some(of) = node.child_by_field_name("superclass").and_then(|list| children(list).into_iter().next()) {
            above.push(format!("+{}", self.ancestor(of, body)));
        }
        for list in node.child_by_field_name("interfaces").into_iter().chain(child(node, "extends_interfaces")).filter_map(|list| child(list, "type_list")) {
            for of in children(list) {
                above.push(self.ancestor(of, body));
            }
        }
        let mut fields: Vec<(String, String, String)> = Vec::new();
        if let Some(components) = node.child_by_field_name("parameters") {
            for one in children(components) {
                if let (Some(of), Some(at)) = (one.child_by_field_name("type"), one.child_by_field_name("name")) {
                    fields.push((format!("*{}", self.text(at)), self.declared(of, one, false), self.declared(of, one, true)));
                } else if let Some(at) = child(one, "variable_declarator").and_then(|declarator| declarator.child_by_field_name("name")) {
                    fields.push((format!("*{}", self.text(at)), "*".to_string(), "*".to_string()));
                }
            }
        }
        self.fields(body, &named, &mut fields);
        let rows: Vec<String> = std::iter::once(format!("{vars}{}", above.join(";"))).chain(fields.iter().map(|(name, of, _)| format!("{name} {of}"))).collect();
        if let Some(&index) = self.symbol_at.get(&name.start_byte()) {
            self.written.push((index, rows.join("|")));
        }
        let mut methods = self.methods(body);
        let fields: HashMap<String, String> = fields
            .into_iter()
            .map(|(name, _, of)| match name.strip_prefix('*') {
                Some(component) => {
                    methods.entry(component.to_string()).or_default();
                    (component.to_string(), of)
                }
                None => (name, of),
            })
            .collect();
        let open = !above.is_empty() || matches!(node.kind(), "enum_declaration" | "record_declaration" | "annotation_type_declaration");
        self.levels.push(Level { of: named, anonymous: false, open, fields, methods, locals: self.locals.len(), at: body.map_or(usize::MAX, |body| body.start_byte()) });
        self.body(body);
        self.levels.pop();
        self.generics.truncate(generics);
    }

    /// Reads the members of a class body.
    fn body(&mut self, body: Option<Node<'t>>) {
        let (locals, result) = (self.locals.len(), self.result.take());
        self.returns.push(None);
        for member in body.map(children).unwrap_or_default() {
            self.visit(member);
        }
        self.returns.pop();
        self.locals.truncate(locals);
        self.result = result;
    }

    fn members(body: Option<Node<'t>>) -> Vec<Node<'t>> {
        body.map(children).unwrap_or_default().into_iter().flat_map(|member| if member.kind() == "enum_body_declarations" { children(member) } else { vec![member] }).collect()
    }

    /// The fields a body declares: (name, type, type with bounds).
    fn fields(&mut self, body: Option<Node<'t>>, class: &str, out: &mut Vec<(String, String, String)>) {
        for member in Self::members(body) {
            match member.kind() {
                "enum_constant" => {
                    if let Some(name) = member.child_by_field_name("name") {
                        out.push((self.text(name).to_string(), class.to_string(), class.to_string()));
                    }
                }
                "field_declaration" | "constant_declaration" => {
                    let Some(of) = member.child_by_field_name("type") else { continue };
                    for declarator in children(member).into_iter().filter(|one| one.kind() == "variable_declarator") {
                        if let Some(name) = declarator.child_by_field_name("name") {
                            out.push((self.text(name).to_string(), self.declared(of, declarator, false), self.declared(of, declarator, true)));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn methods(&self, body: Option<Node<'t>>) -> HashMap<String, String> {
        let mut out: HashMap<String, String> = HashMap::new();
        for member in Self::members(body) {
            if !matches!(member.kind(), "method_declaration" | "annotation_type_element_declaration") {
                continue;
            }
            let Some(name) = member.child_by_field_name("name") else { continue };
            let lines = out.entry(self.text(name).to_string()).or_default();
            let mark = if lines.is_empty() { "" } else { "." };
            lines.push_str(&format!("{mark}{}", member.start_position().row + 1));
        }
        out
    }

    fn method(&mut self, node: Node<'t>) {
        let (generics, locals) = (self.generics.len(), self.locals.len());
        let vars = self.generic(node, '^');
        let body = node.child_by_field_name("body");
        let of = node.child_by_field_name("type");
        // A compact constructor takes the record's components, which hide its fields there. Only the places of a member tell them apart.
        if let Some(list) = node.parent().and_then(|body| body.parent()).and_then(|record| record.child_by_field_name("parameters")).filter(|_| self.member.is_some() && node.kind() == "compact_constructor_declaration") {
            self.parameters(list);
        }
        // `Mode mode() default Mode.READ;` names a constant.
        if let Some(value) = node.child_by_field_name("value").filter(|_| self.member.is_some()) {
            self.given(value);
        }
        let mut params: Vec<String> = Vec::new();
        let mut whole = true;
        if let Some(list) = node.child_by_field_name("parameters") {
            whole = list.children(&mut list.walk()).all(|one| !one.has_error() || self.annotated_rest(one).is_some());
            params = self.parameters(list);
        }
        if let Some(index) = node.child_by_field_name("name").and_then(|name| self.symbol_at.get(&name.start_byte())).filter(|_| (whole || of.is_some()) && node.kind() != "compact_constructor_declaration") {
            let returned = of.map_or(String::new(), |of| self.declared(of, node, false));
            let bare = if body.is_none() && of.is_some() { "!" } else { "" };
            // A parameter list the grammar cannot read is left out.
            let params = if whole { format!("({})", params.join(";")) } else { String::new() };
            self.written.push((*index, format!("{bare}{vars}{returned}{params}")));
        }
        let result = std::mem::replace(&mut self.result, None);
        self.result = of.map(|of| format!("t({})", self.declared(of, node, true)));
        self.returns.push(None);
        if let Some(body) = body {
            self.visit(body);
        }
        self.returns.pop();
        self.result = result;
        self.locals.truncate(locals);
        self.generics.truncate(generics);
    }

    /// Puts written parameters in scope and returns their types.
    fn parameters(&mut self, list: Node<'t>) -> Vec<String> {
        let mut params = Vec::new();
        // Errors count as extras, which `children` leaves out.
        for one in list.named_children(&mut list.walk()) {
            if self.member.is_some() {
                child(one, "modifiers").map(children).unwrap_or_default().into_iter().for_each(|one| self.given(one));
            }
            match one.kind() {
                "formal_parameter" => {
                    let (Some(of), Some(name)) = (one.child_by_field_name("type"), one.child_by_field_name("name")) else { continue };
                    params.push(self.declared(of, one, false));
                    let of = self.declared(of, one, true);
                    self.locals.push((self.text(name), format!("t({of})")));
                }
                "spread_parameter" => {
                    let parts = children(one);
                    let of = parts.iter().find(|part| !matches!(part.kind(), "modifiers" | "variable_declarator") && !part.kind().ends_with("annotation"));
                    let name = parts.iter().find(|part| part.kind() == "variable_declarator").and_then(|declarator| declarator.child_by_field_name("name"));
                    let (Some(&of), Some(name)) = (of, name) else { continue };
                    params.push(format!("{}...", self.ty(of, false)));
                    let of = self.ty(of, true);
                    self.locals.push((self.text(name), format!("t({of}[])")));
                }
                "ERROR" => {
                    let Some((of, name)) = self.annotated_rest(one) else { continue };
                    params.push(format!("{}...", self.ty(of, false)));
                    let of = self.ty(of, true);
                    self.locals.push((self.text(name), format!("t({of}[])")));
                }
                _ => {}
            }
        }
        params
    }

    /// The type and the name in `T @A ... x`. The grammar reads it as an error: T, then the annotation `@A.x` with two dots skipped.
    fn annotated_rest(&self, error: Node<'t>) -> Option<(Node<'t>, Node<'t>)> {
        let parts: Vec<Node> = children(error).into_iter().filter(|part| part.kind() != "modifiers").collect();
        let [of, annotation] = parts[..] else { return None };
        let path = annotation.child_by_field_name("name").filter(|_| error.is_error() && annotation.kind() == "marker_annotation")?;
        let (scope, name) = (path.child_by_field_name("scope")?, path.child_by_field_name("name")?);
        (self.text[scope.end_byte()..name.start_byte()].trim() == "...").then_some((of, name))
    }

    fn scoped(&mut self, nodes: Vec<Node<'t>>) {
        let locals = self.locals.len();
        for node in nodes {
            self.visit(node);
        }
        self.locals.truncate(locals);
    }

    /// Reads a value of the switch around.
    fn yielded(&mut self, value: Node<'t>) {
        let target = self.yields.last().and_then(|(_, target)| target.clone());
        let value = self.expr(value, target);
        if let Some((values, _)) = self.yields.last_mut() {
            values.push(value);
        }
    }

    /// Reads a declaration or a statement.
    fn visit(&mut self, node: Node<'t>) {
        if self.depth > DEEPEST {
            return;
        }
        self.depth += 1;
        if self.member.is_some() {
            // What an annotation is given names constants, in the scope around what it is written on.
            child(node, "modifiers").map(children).unwrap_or_default().into_iter().for_each(|one| self.given(one));
        }
        match node.kind() {
            // `case RED` names a constant of the enum the switch is made on, whatever else has the name.
            "switch_label" if self.member.is_some() => {
                for one in children(node) {
                    if one.kind() == "identifier" && self.asked(one) {
                        let on = self.switched.last().map_or(NONE, |on| on.as_str());
                        self.place(one, format!("?{on} {}", self.seen(self.text(one))));
                    } else {
                        self.visit(one);
                    }
                }
            }
            // A label is no name of a value.
            "labeled_statement" if self.member.is_some() => children(node).into_iter().skip(1).for_each(|one| self.visit(one)),
            "break_statement" | "continue_statement" if self.member.is_some() => {}
            "class_declaration" | "interface_declaration" | "enum_declaration" | "record_declaration" | "annotation_type_declaration" => self.class(node),
            "method_declaration" | "constructor_declaration" | "compact_constructor_declaration" | "annotation_type_element_declaration" => self.method(node),
            "enum_constant" => {
                // RED("r") { ... }: the body is an anonymous class of the enum.
                let of = self.levels.last().map(|level| level.of.clone()).unwrap_or_default();
                let arguments = node.child_by_field_name("arguments").map(children).unwrap_or_default();
                for (index, one) in arguments.iter().enumerate() {
                    let _ = self.expr(*one, Some(Target::Typed(format!("h({of};{};{index})", arguments.len()))));
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.anonymous(of, body);
                }
            }
            "marker_annotation" | "annotation" | "modifiers" | "import_declaration" | "package_declaration" => {}
            "field_declaration" | "constant_declaration" | "local_variable_declaration" => {
                let Some(of) = node.child_by_field_name("type") else { return self.depth -= 1 };
                let field = node.kind() != "local_variable_declaration";
                for declarator in children(node).into_iter().filter(|one| one.kind() == "variable_declarator") {
                    let var = self.text(of) == "var";
                    let of = if var { String::new() } else { format!("t({})", self.declared(of, declarator, true)) };
                    let value = declarator.child_by_field_name("value").map(|value| self.expr(value, Some(Target::Typed(of.clone())).filter(|_| !var)));
                    if let Some(name) = declarator.child_by_field_name("name").filter(|_| !field) {
                        self.locals.push((self.text(name), if var { settled(value) } else { of }));
                    }
                }
            }
            // A local of one group of `case`s is in scope in the groups after it (JLS 6.3). The rows of calls keep the scope they had.
            "switch_block_statement_group" if self.member.is_some() => children(node).into_iter().for_each(|one| self.visit(one)),
            "for_statement" | "switch_block_statement_group" | "block" | "constructor_body" | "try_statement" => self.scoped(children(node)),
            // case A -> E; gives E.
            "switch_rule" => {
                let locals = self.locals.len();
                for one in children(node) {
                    match children(one).into_iter().next().filter(|_| one.kind() == "expression_statement") {
                        Some(value) => self.yielded(value),
                        None => self.visit(one),
                    }
                }
                self.locals.truncate(locals);
            }
            "yield_statement" => children(node).into_iter().for_each(|value| self.yielded(value)),
            "try_with_resources_statement" => self.scoped(children(node)),
            "resource" => {
                let value = node.child_by_field_name("value").map(|value| self.expr(value, None));
                match (node.child_by_field_name("type"), node.child_by_field_name("name")) {
                    (Some(of), Some(name)) => {
                        let of = if self.text(of) == "var" { settled(value) } else { format!("t({})", self.declared(of, node, true)) };
                        self.locals.push((self.text(name), of));
                    }
                    _ => children(node).into_iter().filter(|_| value.is_none()).for_each(|one| self.visit(one)),
                }
            }
            "enhanced_for_statement" => {
                let locals = self.locals.len();
                let value = node.child_by_field_name("value").map_or_else(|| NONE.to_string(), |value| self.expr(value, None));
                if let (Some(of), Some(name)) = (node.child_by_field_name("type"), node.child_by_field_name("name")) {
                    let of = if self.text(of) == "var" { format!("e({value})") } else { format!("t({})", self.declared(of, node, true)) };
                    self.locals.push((self.text(name), of));
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.visit(body);
                }
                self.locals.truncate(locals);
            }
            "catch_clause" => {
                let locals = self.locals.len();
                if let Some(one) = child(node, "catch_formal_parameter") {
                    let types: Vec<Node> = child(one, "catch_type").map(children).unwrap_or_default();
                    if let Some(name) = one.child_by_field_name("name") {
                        let types = types.into_iter().map(|of| format!("t({})", self.ty(of, true))).collect();
                        self.locals.push((self.text(name), one_of(types)));
                    }
                }
                if let Some(body) = node.child_by_field_name("body") {
                    self.visit(body);
                }
                self.locals.truncate(locals);
            }
            "if_statement" | "while_statement" => {
                let locals = self.locals.len();
                if let Some(condition) = node.child_by_field_name("condition") {
                    self.visit(condition);
                    for part in ["consequence", "alternative", "body"].iter().filter_map(|part| node.child_by_field_name(part)) {
                        self.visit(part);
                    }
                    // `if (!(o instanceof T t)) return;` leaves t in scope after the statement.
                    if !self.text(condition).contains('!') {
                        self.locals.truncate(locals);
                    }
                }
            }
            "return_statement" => {
                if let Some(value) = children(node).into_iter().next() {
                    let target = match self.returns.last() {
                        Some(Some((_, target))) => target.clone(),
                        _ => self.result.clone().map(Target::Typed),
                    };
                    let value = self.expr(value, target);
                    if let Some(Some((values, _))) = self.returns.last_mut() {
                        values.push(value);
                    }
                }
            }
            "type_pattern" => {
                let parts = children(node);
                if let [.., of, name] = parts[..] {
                    let of = format!("t({})", self.ty(of, true));
                    self.locals.push((self.text(name), of));
                }
            }
            "record_pattern_component" => {
                let parts = children(node);
                if let [.., of, name] = parts[..] {
                    let of = if self.text(of) == "var" { NONE.to_string() } else { format!("t({})", self.ty(of, true)) };
                    self.locals.push((self.text(name), of));
                }
            }
            kind if kind.ends_with("_statement") || kind.ends_with("_block") || kind.ends_with("_clause") || kind.ends_with("_body") || kind.ends_with("_declarations") || kind.ends_with("pattern") || matches!(kind, "program" | "pattern" | "switch_label" | "resource_specification" | "static_initializer" | "guard" | "record_pattern_body" | "ERROR") => {
                children(node).into_iter().for_each(|one| self.visit(one));
            }
            _ => drop(self.expr(node, None)),
        }
        self.depth -= 1;
    }

    fn anonymous(&mut self, of: String, body: Node<'t>) {
        let mut fields = Vec::new();
        self.fields(Some(body), "*", &mut fields);
        let methods = self.methods(Some(body));
        self.levels.push(Level { of, anonymous: true, open: true, fields: fields.into_iter().map(|(name, _, of)| (name, of)).collect(), methods, locals: self.locals.len(), at: body.start_byte() });
        self.body(Some(body));
        self.levels.pop();
    }

    fn asked(&self, name: Node<'t>) -> bool {
        self.member == Some(self.text(name))
    }

    /// Notes a place of the member asked for: its line and what it is a member of there.
    fn place(&mut self, name: Node<'t>, of: String) {
        self.places.push((name.start_byte(), format!("{}{of}", name.start_position().row + 1)));
    }

    /// Where a name written alone may be declared, as the ITEMS of a place. It follows `name`.
    fn seen(&self, name: &str) -> String {
        let mut until = self.locals.len();
        let mut items: Vec<String> = Vec::new();
        for level in self.levels.iter().rev() {
            if self.locals[level.locals.min(until)..until].iter().any(|(local, _)| *local == name) {
                items.push("L".to_string());
                break;
            }
            until = level.locals.min(until);
            if level.fields.contains_key(name) {
                items.push(format!("@{}", level.at));
                break;
            }
            if level.open {
                items.push(format!("{}:{}", if level.anonymous { 'A' } else { 'C' }, level.of));
            }
        }
        items.join(";")
    }

    /// Notes the member asked for where it is written as a name alone.
    fn alone(&mut self, node: Node<'t>) {
        if self.asked(node) {
            self.place(node, format!(":{}", self.seen(self.text(node))));
        }
    }

    /// Notes the member asked for among the names of `a.b.c`, which are read as a package and a type: each may be a field of the one before. Returns the value they have as fields.
    fn chained(&mut self, node: Node<'t>) -> String {
        let (Some(object), Some(name)) = (node.child_by_field_name("object"), node.child_by_field_name("field")) else {
            self.alone(node);
            return self.name(self.text(node));
        };
        let of = self.chained(object);
        if self.asked(name) {
            self.place(name, format!(".{of} s({})", self.dotted(object).unwrap_or_default()));
        }
        format!("f({of};{})", self.text(name))
    }

    /// Reads what an annotation is given: an expression, a list of them, or another annotation.
    fn given(&mut self, value: Node<'t>) {
        match value.kind() {
            "annotation" => value.child_by_field_name("arguments").into_iter().for_each(|one| self.given(one)),
            "annotation_argument_list" | "element_value_array_initializer" => children(value).into_iter().for_each(|one| self.given(one)),
            "element_value_pair" => value.child_by_field_name("value").into_iter().for_each(|one| self.given(one)),
            "marker_annotation" => {}
            _ => drop(self.expr(value, None)),
        }
    }

    /// The instance `this` of the innermost class, or of the class around named `of`.
    fn this(&self, of: Option<&str>) -> Option<String> {
        let level = self.levels.iter().rev().find(|level| of.is_none_or(|of| !level.anonymous && level.of == of))?;
        if level.anonymous {
            return Some(level.of.clone());
        }
        // Only the innermost class's own type variables are told apart from those of the classes around it by the query, which reads the class's list.
        Some(format!("{}<@>", level.of))
    }

    /// The expression of a name: a local, a field of a class around, or a name to look up.
    fn name(&mut self, name: &str) -> String {
        let mut until = self.locals.len();
        let mut levels: Vec<String> = Vec::new();
        let mut found = None;
        for level in self.levels.iter().rev() {
            if let Some((_, of)) = self.locals[level.locals.min(until)..until].iter().rev().find(|(local, _)| *local == name) {
                found = Some(of.clone());
                break;
            }
            until = level.locals.min(until);
            if let Some(of) = level.fields.get(name) {
                found = Some(format!("t({of})"));
                break;
            }
            if level.open {
                levels.push(format!("{}:{}", if level.anonymous { 'A' } else { 'C' }, level.of));
            }
        }
        match found {
            Some(of) if levels.is_empty() => of,
            Some(of) => format!("n({name};{};{of})", levels.join(";")),
            None => {
                self.wanted.insert(name.to_string());
                format!("n({name}{})", levels.iter().map(|level| format!(";{level}")).collect::<String>())
            }
        }
    }

    fn bound(&self, name: &str) -> bool {
        self.locals.iter().any(|(local, _)| *local == name) || self.levels.iter().any(|level| level.fields.contains_key(name))
    }

    /// Reads an expression, records the calls in it, and returns what the query needs to know its type.
    fn expr(&mut self, node: Node<'t>, target: Option<Target>) -> String {
        if self.depth > DEEPEST {
            return NONE.to_string();
        }
        self.depth += 1;
        let found = self.expr_read(node, target);
        self.depth -= 1;
        if found.len() > LONGEST { NONE.to_string() } else { found }
    }

    fn expr_read(&mut self, node: Node<'t>, target: Option<Target>) -> String {
        let field = |name: &str| node.child_by_field_name(name);
        match node.kind() {
            "parenthesized_expression" => children(node).into_iter().next().map_or_else(|| NONE.to_string(), |inner| self.expr(inner, target)),
            "decimal_integer_literal" | "hex_integer_literal" | "octal_integer_literal" | "binary_integer_literal" => if self.text(node).ends_with(['l', 'L']) { "t(long)" } else { "t(int)" }.to_string(),
            "decimal_floating_point_literal" | "hex_floating_point_literal" => if self.text(node).ends_with(['f', 'F']) { "t(float)" } else { "t(double)" }.to_string(),
            "true" | "false" => BOOLEAN.to_string(),
            "character_literal" => "t(char)".to_string(),
            "string_literal" => STRING.to_string(),
            "null_literal" => "t(null)".to_string(),
            "class_literal" => {
                let of = children(node).into_iter().next().map_or_else(|| "*".to_string(), |of| self.ty(of, true));
                let boxed = crate::lang::JAVA_BOXES.iter().find(|(primitive, _)| *primitive == of).map(|(_, boxed)| boxed.to_string());
                format!("t(java.lang.Class<{}>)", boxed.unwrap_or(of))
            }
            "identifier" => {
                self.alone(node);
                self.name(self.text(node))
            }
            "this" => self.this(None).map_or_else(|| NONE.to_string(), |of| format!("t({of})")),
            "field_access" => {
                let (Some(object), Some(name)) = (field("object"), field("field")) else { return NONE.to_string() };
                if name.kind() == "this" {
                    return self.this(Some(self.text(object))).map_or_else(|| NONE.to_string(), |of| format!("t({of})"));
                }
                let named = self.text(name);
                let asked = self.asked(name);
                if let Some((of, at)) = self.levels.last().filter(|level| level.anonymous && object.kind() == "this").and_then(|level| Some((level.fields.get(named)?.clone(), level.at))) {
                    if asked {
                        self.place(name, format!(":@{at}"));
                    }
                    return format!("t({of})");
                }
                if let Some(dotted) = self.dotted(object) {
                    // a.b.C.X: a package-qualified type. No name around is a.
                    let first = dotted.split('.').next().unwrap_or("");
                    if first.starts_with(|c: char| c.is_ascii_lowercase()) && !self.bound(first) {
                        if self.member.is_some() {
                            self.chained(node);
                        }
                        self.want(&format!("{dotted}.{named}"));
                        return format!("s({dotted}.{named})");
                    }
                }
                if object.kind() == "super" {
                    let this = self.this(None);
                    if let (true, Some(of)) = (asked, &this) {
                        // The superclass's field. An anonymous class is known by the type it is written for.
                        let above = if self.levels.last().is_some_and(|level| level.anonymous) { format!(".t({of})") } else { format!(".x(t({of}))") };
                        self.place(name, above);
                    }
                    return this.map_or_else(|| NONE.to_string(), |of| format!("f(t({of});{named})"));
                }
                // `T.super.x` is a field of an ancestor of T, which is not read: no place says of what.
                let above = children(node).iter().any(|part| part.kind() == "super");
                let object = self.expr(object, None);
                if asked && !above {
                    self.place(name, format!(".{object}"));
                }
                match object.strip_prefix("s(").and_then(|of| of.strip_suffix(')')).filter(|of| of.rsplit('.').next().is_some_and(|last| last.starts_with(|c: char| c.is_ascii_lowercase()))) {
                    Some(package) => format!("s({package}.{named})"),
                    None => format!("f({object};{named})"),
                }
            }
            // A constructor of the class around, or of its superclass.
            "explicit_constructor_invocation" => {
                field("object").into_iter().for_each(|object| drop(self.expr(object, None)));
                let constructor = field("constructor");
                let call = constructor.and_then(|name| self.call_index.get(&name.start_byte())).copied();
                let class = self.this(None).unwrap_or_default();
                let mut out = if constructor.is_some_and(|name| name.kind() == "super") { format!("k(x(t({class})))") } else { format!("k({class})") };
                self.arguments(field("arguments"), call, None, &mut out);
                if let Some(call) = call {
                    self.exprs.push((call, out));
                }
                NONE.to_string()
            }
            "array_access" => {
                let array = field("array").map_or_else(|| NONE.to_string(), |array| self.expr(array, None));
                field("index").into_iter().for_each(|index| drop(self.expr(index, None)));
                format!("a({array})")
            }
            "method_invocation" => self.invocation(node, target),
            "object_creation_expression" => self.creation(node, target),
            "array_creation_expression" => {
                let of = field("type").map_or_else(|| "*".to_string(), |of| self.ty(of, true));
                let mut dims = 0;
                for part in children(node) {
                    match part.kind() {
                        "dimensions_expr" => {
                            dims += 1;
                            children(part).into_iter().for_each(|one| self.visit(one));
                        }
                        "dimensions" => dims += self.text(part).matches('[').count(),
                        "array_initializer" => drop(self.expr(part, Some(Target::Typed(format!("t({of}{})", "[]".repeat(dims)))))),
                        _ => {}
                    }
                }
                format!("t({of}{})", "[]".repeat(dims))
            }
            "array_initializer" => {
                for one in children(node) {
                    let _ = self.expr(one, target.as_ref().map(|of| Target::Typed(format!("a({})", of.written()))));
                }
                NONE.to_string()
            }
            "cast_expression" => {
                let types: Vec<Node> = {
                    let mut cursor = node.walk();
                    node.children_by_field_name("type", &mut cursor).collect()
                };
                let of = types.first().map_or_else(|| "*".to_string(), |of| self.ty(*of, true));
                let of = if types.len() > 1 { NONE.to_string() } else { format!("t({of})") };
                // Only a lambda is made for the type of a cast: a call is not (JLS 15.12).
                let mut inner = field("value");
                while let Some(one) = inner.filter(|one| one.kind() == "parenthesized_expression") {
                    inner = children(one).into_iter().next();
                }
                let target = inner.filter(|one| one.kind() == "lambda_expression").map(|_| Target::Typed(of.clone()));
                field("value").into_iter().for_each(|value| drop(self.expr(value, target.clone())));
                of
            }
            "instanceof_expression" => {
                field("left").into_iter().for_each(|left| drop(self.expr(left, None)));
                if let Some(pattern) = field("pattern") {
                    self.visit(pattern);
                }
                if let (Some(of), Some(name)) = (field("right"), field("name")) {
                    let of = format!("t({})", self.ty(of, true));
                    self.locals.push((self.text(name), of));
                }
                BOOLEAN.to_string()
            }
            "lambda_expression" => self.lambda(node, target),
            "method_reference" => {
                let parts = children(node);
                let Some(&first) = parts.first() else { return NONE.to_string() };
                let made = self.text(node).ends_with("new");
                let of = match first.kind() {
                    "super" => NONE.to_string(),
                    "type_identifier" | "scoped_type_identifier" | "generic_type" | "array_type" | "integral_type" | "floating_point_type" | "boolean_type" => format!("s({})", self.ty(first, true)),
                    _ => self.expr(first, None),
                };
                let name = if made { Some("new") } else { parts.last().filter(|last| parts.len() > 1 && last.kind() == "identifier").map(|last| self.text(*last)) };
                name.map_or_else(|| NONE.to_string(), |name| format!("m({of};{name})"))
            }
            "ternary_expression" => {
                field("condition").into_iter().for_each(|condition| drop(self.expr(condition, None)));
                let one = field("consequence").map_or_else(|| NONE.to_string(), |one| self.expr(one, target.clone()));
                let other = field("alternative").map_or_else(|| NONE.to_string(), |other| self.expr(other, target));
                one_of(vec![one, other])
            }
            "switch_expression" => {
                self.yields.push((Vec::new(), target));
                // What it is made on is kept for its `case` labels where a member is asked for.
                let on = field("condition").filter(|_| self.member.is_some());
                if let Some(on) = on {
                    let on = self.expr(on, None);
                    self.switched.push(on);
                }
                let locals = self.locals.len();
                children(node).into_iter().filter(|one| Some(*one) != on).for_each(|one| self.visit(one));
                if on.is_some() {
                    self.switched.pop();
                    self.locals.truncate(locals);
                }
                self.yields.pop().map_or_else(|| NONE.to_string(), |(values, _)| one_of(values))
            }
            "assignment_expression" => {
                let left = field("left").map_or_else(|| NONE.to_string(), |left| self.expr(left, None));
                field("right").into_iter().for_each(|right| drop(self.expr(right, Some(Target::Typed(left.clone())))));
                left
            }
            "update_expression" => children(node).into_iter().next().map_or_else(|| NONE.to_string(), |operand| self.expr(operand, None)),
            "unary_expression" => {
                let operand = field("operand").map_or_else(|| NONE.to_string(), |operand| self.expr(operand, None));
                if field("operator").is_some_and(|operator| self.text(operator) == "!") { BOOLEAN.to_string() } else { operated("-", operand, "t(int)".to_string()) }
            }
            "binary_expression" => {
                // a + b + c + ... nests on the left: walk it without going deeper.
                let (mut spine, mut left) = (Vec::new(), node);
                while left.kind() == "binary_expression" {
                    spine.push(left);
                    let Some(next) = left.child_by_field_name("left") else { return NONE.to_string() };
                    left = next;
                }
                let mut value = self.expr(left, None);
                for one in spine.into_iter().rev() {
                    let right = one.child_by_field_name("right").map_or_else(|| NONE.to_string(), |right| self.expr(right, None));
                    let operator = one.child_by_field_name("operator").map_or("", |operator| self.text(operator));
                    value = match operator {
                        "&&" | "||" | "==" | "!=" | "<" | ">" | "<=" | ">=" => BOOLEAN.to_string(),
                        "<<" | ">>" | ">>>" => operated("-", value, "t(int)".to_string()),
                        "+" => operated("+", value, right),
                        _ => operated("-", value, right),
                    };
                }
                value
            }
            _ => {
                children(node).into_iter().for_each(|one| self.visit(one));
                NONE.to_string()
            }
        }
    }

    fn dotted(&self, node: Node<'t>) -> Option<String> {
        match node.kind() {
            "identifier" => Some(self.text(node).to_string()),
            "field_access" => Some(format!("{}.{}", self.dotted(node.child_by_field_name("object")?)?, node.child_by_field_name("field").filter(|field| field.kind() == "identifier").map(|field| self.text(field))?)),
            _ => None,
        }
    }

    /// Adds the arguments of a call, and what its value is made for when a lambda among them may have its parameters from that.
    fn arguments(&mut self, list: Option<Node<'t>>, call: Option<usize>, target: Option<Target>, out: &mut String) {
        for (index, one) in list.map(children).unwrap_or_default().into_iter().enumerate() {
            let one = self.expr(one, call.map(|call| Target::Argument(call, index)));
            out.push('|');
            out.push_str(&one);
        }
        if let Some(target) = target.filter(|_| list.is_some_and(|list| self.text(list).contains("->"))) {
            out.push_str("|>");
            out.push_str(&target.written());
        }
    }

    fn invocation(&mut self, node: Node<'t>, target: Option<Target>) -> String {
        let Some(name) = node.child_by_field_name("name") else { return NONE.to_string() };
        let call = self.call_index.get(&name.start_byte()).copied();
        let called = self.text(name);
        let object = node.child_by_field_name("object");
        let mut cursor = node.walk();
        let above = node.children(&mut cursor).any(|part| part.kind() == "super");
        let mut out = match object {
            Some(object) if above => match self.levels.last() {
                Some(level) if object.kind() == "super" && level.anonymous => format!("t({})", level.of),
                Some(_) if object.kind() == "super" => format!("x(t({}))", self.this(None).unwrap_or_default()),
                // T.super.f(): the superclass of the class T around, else this class's interface T (JLS 15.12.1).
                Some(_) => match (self.this(Some(self.text(object))), self.this(None)) {
                    (Some(of), _) => format!("x(t({of}))"),
                    (None, Some(this)) => format!("x(t({this});t({}))", self.ty(object, false)),
                    _ => NONE.to_string(),
                },
                None => NONE.to_string(),
            },
            Some(object) => match self.levels.last().filter(|level| level.anonymous && object.kind() == "this").and_then(|level| Some((level.methods.get(called)?, &level.of))) {
                Some((lines, of)) => format!("t(#{lines}:{of})"),
                None => self.expr(object, None),
            },
            None => {
                let mut levels: Vec<String> = Vec::new();
                for level in self.levels.iter().rev() {
                    let has = level.methods.get(called);
                    match (level.anonymous, has) {
                        (true, Some(lines)) => levels.push(format!("A:#{lines}:{}", level.of)),
                        (true, None) => levels.push(format!("A:{}", level.of)),
                        (false, Some(_)) => levels.push(format!("C:{}", level.of)),
                        (false, None) if level.open => levels.push(format!("C:{}", level.of)),
                        _ => {}
                    }
                    if has.is_some() {
                        break;
                    }
                }
                format!("b({})", levels.join(";"))
            }
        };
        if let Some(types) = node.child_by_field_name("type_arguments").or_else(|| child(node, "type_arguments")) {
            let types: Vec<String> = children(types).into_iter().map(|of| self.ty(of, true)).collect();
            out.push_str(&format!("|<{}>", types.join(",")));
        }
        self.arguments(node.child_by_field_name("arguments"), call, target, &mut out);
        let Some(call) = call else { return NONE.to_string() };
        self.exprs.push((call, out));
        format!("c({call})")
    }

    fn creation(&mut self, node: Node<'t>, target: Option<Target>) -> String {
        let Some(of) = node.child_by_field_name("type") else { return NONE.to_string() };
        // outer.new T(): T is a member type of outer's type.
        let outer = children(node).into_iter().take_while(|part| part.id() != of.id()).find(|part| !part.kind().ends_with("annotation") && part.kind() != "type_arguments").map(|part| self.expr(part, None));
        let written = self.ty(of, true);
        let mut value = outer.as_ref().map_or_else(|| format!("t({written})"), |outer| format!("i({outer};{written})"));
        let mut last = of;
        while !matches!(last.kind(), "type_identifier" | "identifier") {
            let parts = children(last);
            let Some(next) = (if last.kind() == "generic_type" { parts.first() } else { parts.last() }) else { break };
            last = *next;
        }
        let call = self.call_index.get(&last.start_byte()).copied();
        let mut out = format!("k({})", if outer.is_some() { &value } else { &written });
        self.arguments(node.child_by_field_name("arguments"), call, target, &mut out);
        let body = child(node, "class_body");
        if let Some(call) = call {
            self.exprs.push((call, out));
            // new T<>(...): the arguments say what the type arguments are.
            if written.ends_with("<*>") && outer.is_none() && body.is_none() {
                value = format!("c({call})");
            }
        }
        if let Some(body) = body {
            // A method called on `new T() { }` right away may be one the body declares.
            let methods = self.methods(Some(body));
            self.anonymous(written.clone(), body);
            let called = node.parent().filter(|parent| parent.kind() == "method_invocation").and_then(|parent| parent.child_by_field_name("name")).map(|name| self.text(name));
            if let Some(lines) = called.and_then(|called| methods.get(called)) {
                return format!("t(#{lines}:{written})");
            }
        }
        value
    }

    fn lambda(&mut self, node: Node<'t>, target: Option<Target>) -> String {
        let locals = self.locals.len();
        let made = |index: usize| match &target {
            Some(Target::Argument(call, argument)) => format!("p({call};{argument};{index})"),
            Some(of) => format!("z({};{index})", of.written()),
            None => NONE.to_string(),
        };
        let returned = target.clone().map(|of| Target::Returned(Box::new(of)));
        let (mut count, mut typed) = (0, true);
        if let Some(params) = node.child_by_field_name("parameters") {
            match params.kind() {
                "identifier" => {
                    self.locals.push((self.text(params), made(0)));
                    (count, typed) = (1, false);
                }
                "inferred_parameters" => {
                    for (index, one) in children(params).into_iter().enumerate() {
                        self.locals.push((self.text(one), made(index)));
                        (count, typed) = (index + 1, false);
                    }
                }
                _ => {
                    count = self.parameters(params).len();
                    // (var x, var y) -> ...
                    for (index, one) in children(params).into_iter().enumerate() {
                        if one.child_by_field_name("type").is_some_and(|of| self.text(of) == "var") {
                            self.locals[locals + index].1 = made(index);
                            typed = false;
                        }
                    }
                }
            }
        }
        let Some(body) = node.child_by_field_name("body") else { return NONE.to_string() };
        let (kind, values) = if body.kind() == "block" {
            self.returns.push(Some((Vec::new(), returned)));
            self.visit(body);
            let values = self.returns.pop().flatten().map(|(values, _)| values).unwrap_or_default();
            let thrown = children(body).last().is_some_and(|last| last.kind() == "throw_statement");
            (if !values.is_empty() { 'r' } else if thrown { 'b' } else { 'v' }, values)
        } else {
            let value = self.expr(body, returned);
            (if matches!(body.kind(), "method_invocation" | "object_creation_expression" | "assignment_expression" | "update_expression") { 'b' } else { 'r' }, vec![value])
        };
        self.locals.truncate(locals);
        format!("l({kind};{count};{}{})", if typed { 'x' } else { 'i' }, values.iter().map(|value| format!(";{value}")).collect::<String>())
    }
}

/// The expression of a value that is any of these.
fn one_of(mut values: Vec<String>) -> String {
    let mut seen = HashSet::new();
    values.retain(|value| seen.insert(value.clone()));
    match &values[..] {
        [] => NONE.to_string(),
        [only] => only.clone(),
        _ => format!("q({})", values.join(";")),
    }
}

/// The type of a string concatenation or a numeric operator, when both operands show it (JLS 15.18.1, 5.6).
fn operated(operator: &str, left: String, right: String) -> String {
    if operator == "+" && (left == STRING || right == STRING) {
        return STRING.to_string();
    }
    fn primitive(of: &str) -> Option<&str> {
        of.strip_prefix("t(")?.strip_suffix(')').filter(|of| crate::lang::JAVA_BOXES.iter().any(|(primitive, _)| primitive == of))
    }
    match (primitive(&left), primitive(&right)) {
        (Some(one), Some(other)) => format!("t({})", promoted(one, other)),
        _ => format!("o({operator};{left};{right})"),
    }
}

/// Binary numeric promotion (JLS 5.6), and boolean for two booleans.
pub(crate) fn promoted(one: &str, other: &str) -> &'static str {
    let either = |of: &str| one == of || other == of;
    if either("boolean") {
        "boolean"
    } else if either("double") {
        "double"
    } else if either("float") {
        "float"
    } else if either("long") {
        "long"
    } else {
        "int"
    }
}
