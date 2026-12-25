//! TypeScript and JavaScript: the types and values a file writes, for the type rules in `ts_types.rs`.
//!
//! `read` walks the syntax tree once and gives
//! - a row (name, text) per declared name, for the table `typing` (index.rs): a class with its members, an interface, an alias, a function, a variable, an enum, a namespace. Other files read these.
//!   `NS.f` is what namespace NS declares, `C~0` the first C declared inside a function.
//! - what each call through an object is made on (`Call::expr`), and the row named '' with the values those texts share. Only the file's own calls are judged from it.
//!   A call of a name an object pattern declares (`const { f } = x; f()`) has `=` and the property it takes.
//!
//! One pass over a text reads it. Tabs separate a text's pieces: the first is the one meant, `Ln;` names piece n. Lines separate a class's members, carriage returns the declarations of one name.
//!
//! A row, by its first letter (`#n;` is the file's nth definition of the name):
//! - `C<vars>#n;` a class, then `^Base` or `=V` for the value it extends and `|Face` for each interface. A line per member: `.` of an instance or `:` static, `-` when optional, its name and `;` (`[Hook.API];` when computed),
//!   then `:T`, `=V`, a signature, `&` and a signature for a getter, or nothing for the body of an overloaded method, and `#n;`.
//! - `I<vars>^Face..{members}` an interface, `A<vars>=T` an alias, `E` an enum with its names, each ending in `;`, `F` a function: its signature and `#n;`, `V` a variable: `:T`, `=V` or `=_`, and `#n;`, `N` a namespace.
//!   `=V` before that `#n;` is the call or name a variable with a written type gets (`const f: T = g(h)`, `g(h) as T`). Types are not read from it: it says what the variable stands for (`links.rs`).
//! - the row '' begins with a piece for the type parameters in scope of its calls: `%n;=Row;k;,` the kth of that row, `%n;:Bound,` or `%n;,` one of a function. `NS.f~0` is one that namespace NS does not export.
//!
//! A type: `Name<T,..>` or `Name;` (dotted through a namespace), `%n;` a type parameter, `"text"` `#1;` `!t` `!f` literals, `=x` a built-in one (`PREDEFINED`) or this (`=t`), `|(T,..)` union, `&(T,..)` intersection, `[T,-T,*T]` a tuple
//! (optional, rest), `{members}` an object type, `(..)..` or `<..>(..)..` a signature, `'` and a signature for what `new` makes, `@V` typeof, `^T` keyof, `:(T,T)` T[K], `?(T,T,T,T)` conditional, `+%n;` and maybe `:T` infer,
//! `~(%n;T,T,flags,T)` mapped (key, keys, renamed key or `_`, `-` or `+`, value), a backquote for a template literal.
//! A member of an object type: `-` when optional, its name and `;` (`()` a call, `new()` a construct signature, `[]` an index signature), then `:T` or a signature, `#n;` when it is the file's nth definition of its name.
//!
//! A signature: `<%n;:Bound=Default,..>`, then `(P,..)` with P `-` optional, `*` rest and a type (`_` when none is written, `/V` after it for its default), then what it returns: `:T` written, `\n;T` it says parameter n is T
//! (`\!n;` when it asserts, n = -1 for this, T `_` when it only says true), `>` flags (a async, g generator) values and `)`, or `~` when unknown.
//!
//! A value: `_` not read, `:T` something of type T, `Nname;` a name of the file, an import or a global, `Ln;` a shared one, `.name;V` a property, `[VV` an element, `nk;V` item k, `rnames;V` an object without these, `Rk;V` a list
//! from k on, `(V` or `wV` a call or `new` of V, then type arguments `<T,..>`, then `A` and arguments (`*V` spread) and `)`, `{..}` an object literal of `=name;V` `~name;V` (shorthand) `&name;V` (getter) `*V` (spread), `aV..)` a list,
//! `f` a function (what it is written for, `#n;name;` if it has a name of its own, its signature), `Pn;k;` parameter k of function n, `|V..)` one of these, `oVV` a || b, `yVV` a && b, `+VV` their sum, `cV` V as const, `!V` awaited, `eV` what a loop over V takes, `Kname;` a class itself,
//! `$name;` this in class name, `Tn;` this in object literal n, `Sname;` super in class name, `ispec;` an imported module, `G..)V` V as the checks around it narrow it.
//!
//! A check: a letter, `+` when it holds or `-`, then `iV` it is an instance of V, `tname;` typeof, `cn;k;` call n says so of its argument k (-1: of what it is called on), `=name;V..)` its property (or it itself) is one of V, `hname;` it has
//! a property, `bname;` its property is true, `aV` it was given V, `|..)..))` one of these lists of checks holds.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write;

use tree_sitter::Node;

/// Deeper code than this is not read. It guards the stack.
const DEEPEST: usize = 200;
/// A declaration whose value shares more pieces than this is written without it.
const LARGEST: usize = 4000;
/// A longer string is kept as `string`.
const LITERAL: usize = 60;
/// A value under this many checks is not known.
const MOST_CHECKS: usize = 60;

type Id = usize;

#[derive(Default)]
pub(crate) struct Written {
    pub rows: Vec<(String, String)>,
    /// (index of a call, what it is made on)
    pub calls: Vec<(usize, String)>,
    /// Members read through the name of a whole module: (that name, the member).
    pub through: BTreeSet<(String, String)>,
    /// Members read of a module imported where it is used: (module, member).
    pub placed: BTreeSet<(String, String)>,
    /// Where the property asked for (`read`) is written, by where its name starts, and what it is a property of: `=` and a value, `:` and what the object literal around it is written for, `<` and the component it is an attribute of.
    pub places: Vec<(usize, String)>,
}

/// What a property is written on.
enum Of {
    Value(Id),
    Literal(Wanted),
    Component(Id),
}

enum Value {
    Unread,
    Typed(String),
    Free(String),
    Local(usize),
    Prop(Id, String),
    Index(Id, Id),
    Nth(Id, usize),
    Without(Id, Vec<String>),
    From(Id, usize),
    Call(Box<Made>),
    Object(Vec<Held>),
    List(Vec<(bool, Id)>),
    Func(Box<Func>),
    Param(Id, usize),
    Either(Vec<Id>),
    Or(Id, Id),
    And(Id, Id),
    /// a + b: a number or text.
    Sum(Id, Id),
    /// `a as const`
    Fixed(Id),
    Await(Id),
    Each(Id),
    Class(String),
    This(usize),
    Super(usize),
    Module(String),
    Checked(Id, Vec<Guard>),
}

struct Made {
    callee: Id,
    new: bool,
    types: Vec<String>,
    given: Option<Vec<(bool, Id)>>,
}

struct Held {
    /// `=`, `~`, `&` or `*` (then without a name).
    how: char,
    name: String,
    value: Id,
    definition: Option<usize>,
}

#[derive(Clone, Default)]
struct Sig {
    vars: Vec<usize>,
    params: Vec<Param>,
    returns: Returns,
}

#[derive(Clone, Default)]
struct Param {
    optional: bool,
    rest: bool,
    ty: Option<String>,
    default: Option<Id>,
}

#[derive(Clone, Default)]
enum Returns {
    #[default]
    Unknown,
    Written(String),
    Narrows(i32, bool, Option<String>),
    /// Flags and the values returned. When there is one, which parameters it says something of: the parameter's place, what it is when the result is true, and what when it is false.
    Values(&'static str, Vec<Id>, Vec<(usize, Id, Id)>),
}

struct Func {
    sig: Sig,
    wanted: Wanted,
    /// The name it is written with, and which of the file's definitions of that name it is.
    named: Option<(String, usize)>,
}

/// What a function, object or list is written for. It gives parameters their types.
#[derive(Clone)]
enum Wanted {
    Nothing,
    Argument(Id, usize),
    Member(String, Box<Wanted>),
    Element(usize, Box<Wanted>),
    ReturnOf(Id),
    Type(String),
    Like(Id),
    Attribute(Id, String),
}

#[derive(Clone, PartialEq)]
enum Guard {
    Instance(Id, bool),
    TypeOf(String, bool),
    /// A call that may say what its argument (-1: what it is called on) is.
    Told(Id, i32, bool),
    /// The property (or with no name the value itself) is one of these.
    Same(String, Vec<Id>, bool),
    Has(String, bool),
    True(String, bool),
    /// It was given this value.
    Given(Id),
    /// What one of these lists says holds.
    Any(Vec<Vec<Guard>>),
}

/// The only result of a function, and what holds when it is true and when it is false.
struct Only {
    result: usize,
    yes: Vec<(String, Guard)>,
    no: Vec<(String, Guard)>,
}

/// One way the code may go.
struct Way {
    /// How many places had been given a value before it.
    from: usize,
    /// It does not come to what follows.
    leaves: bool,
    /// What was found out on it.
    facts: Vec<(String, Guard)>,
    /// Facts from before it that no longer hold at its end.
    void: Vec<usize>,
    /// Places it gave a value.
    changed: Vec<String>,
}

#[derive(Default)]
struct Local {
    ty: Option<String>,
    value: Option<Id>,
    /// Values given to a name declared without one.
    assigned: Vec<Id>,
    constant: bool,
    /// It holds a function or class: which of the file's definitions of its name.
    definition: Option<usize>,
    /// The property an object pattern takes it from.
    part: Option<Id>,
}

struct Var {
    bound: Option<String>,
    default: Option<String>,
    infer: bool,
    /// The row that declares it, and its place among that row's type parameters.
    row: Option<(String, usize)>,
}

#[derive(Clone)]
enum Bound {
    Local(usize),
    /// A name of the file, by the row it has.
    Row(String),
}

#[derive(Clone)]
enum TypeName {
    Var(usize),
    Row(String),
}

#[derive(Clone)]
enum This {
    Unread,
    Class(String, bool),
    Object(Id),
    Typed(String),
}

enum Part {
    Class { vars: Vec<usize>, base: Option<Base>, faces: Vec<String>, members: Vec<Member>, definition: Option<usize> },
    Interface { vars: Vec<usize>, faces: Vec<String>, body: String },
    Alias { vars: Vec<usize>, of: String },
    Enum(Vec<String>),
    /// Without a signature when overloads of its name are written: only they are called.
    Function { sig: Option<Sig>, body: bool, definition: Option<usize> },
    Variable { ty: Option<String>, value: Option<Id>, definition: Option<usize> },
    Space,
}

enum Base {
    Type(String),
    Value(Id),
}

struct Member {
    fixed: bool,
    optional: bool,
    name: String,
    what: What,
    definition: Option<usize>,
}

enum What {
    Typed(String),
    Value(Id),
    Method(Sig),
    Get(Sig),
    /// The body of a method whose overloads are written.
    Body,
}

struct Row {
    name: String,
    part: Part,
    /// Type parameters in scope around the declaration. A row counts them as their bounds.
    outer: Vec<usize>,
}

struct Reader<'a, 't> {
    text: &'t str,
    symbol_at: &'a HashMap<usize, usize>,
    call_index: &'a HashMap<usize, usize>,
    /// Calls to write what they are made on for.
    asked: &'a dyn Fn(usize) -> bool,
    /// Per definition, which of the file's definitions of its name it is.
    nth: Vec<usize>,
    values: Vec<Value>,
    locals: Vec<Local>,
    vars: Vec<Var>,
    thises: Vec<This>,
    this: Vec<usize>,
    rows: Vec<Row>,
    scopes: Vec<HashMap<&'t str, Bound>>,
    types: Vec<(&'t str, TypeName)>,
    facts: Vec<(String, Guard)>,
    /// Facts made void, by their place in `facts` and the name they had, for `way` to take back.
    void: Vec<(usize, String)>,
    /// Places given a new value, in order.
    changed: Vec<String>,
    /// Per loop (None) or `switch` around: where `changed` was when its case began, and what each `break` in it had changed by then.
    breaks: Vec<Option<(usize, Vec<Vec<String>>)>>,
    returns: Vec<Vec<Id>>,
    /// Whether each function around is a generator: it gives what it yields, not what it returns.
    generators: Vec<bool>,
    /// What a value returned from each function around is written for, innermost last.
    inside: Vec<Wanted>,
    /// Where declared names go: `Some("")` at the top of the file, `Some("NS.")` in a namespace, None in a function or block.
    space: Option<String>,
    /// Whether what is being declared is not exported by its namespace: `NS.f~0`, a name no other place can write.
    hidden: bool,
    whole: HashSet<&'t str>,
    counted: HashMap<String, usize>,
    /// What each value with a type written on it is (`cast`), or one the grammar does not take for the call it is (`tagged`).
    casts: HashMap<Id, Id>,
    /// Top-level names declared without a value, with the local that collects what they are given.
    given: HashMap<String, usize>,
    /// The constructor being read: its `this` (`thises`), and how many functions and scopes are around its statements.
    making: Option<(usize, usize, usize)>,
    /// What that constructor gives the fields of its class.
    made: HashMap<String, Vec<Id>>,
    /// Values of a condition's nodes, so that reading what it checks does not read it again.
    kept: HashMap<usize, Id>,
    keeping: usize,
    /// The only result of the function around, when it may tell what a parameter is.
    only: Option<Only>,
    /// Whether a name alone in a condition says that its value is true.
    truths: bool,
    roots: Vec<(usize, Id)>,
    /// Calls of a name alone.
    named_roots: Vec<(usize, Bound)>,
    /// The properties object patterns take names of the file from.
    parts: HashMap<String, Id>,
    /// The property asked for, and where it is written.
    property: Option<&'a str>,
    places: BTreeMap<usize, Of>,
    out: Written,
    depth: usize,
}

const UNREAD: Id = 0;
const UNDEFINED: &str = "=u";
const BOOLEAN: &str = "=b";
const NUMBER: &str = "=n";
const STRING: &str = "=s";
const UNKNOWN: &str = "=k";
const ANY: &str = "=a";
/// The type `this` in a declaration.
const THIS: &str = "=t";

/// `=` and a letter.
const PREDEFINED: [(&str, &str); 11] = [
    ("string", STRING),
    ("number", NUMBER),
    ("boolean", BOOLEAN),
    ("void", UNDEFINED),
    ("unknown", UNKNOWN),
    ("never", "=x"),
    ("symbol", "=y"),
    ("unique symbol", "=y"),
    ("object", "=o"),
    ("bigint", "=i"),
    ("any", ANY),
];

/// In a text not yet given to a row: a type parameter by its place in `Reader::vars`, a local (typeof).
const VAR: char = '\u{2}';
const LOCAL: char = '\u{1}';

fn children<'t>(node: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).filter(|child| !child.is_extra()).collect()
}

fn first<'t>(node: Node<'t>) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).find(|child| !child.is_extra())
}

fn child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    let mut cursor = node.walk();
    node.named_children(&mut cursor).find(|child| child.kind() == kind)
}

/// The declaration `using x = y` or `await using x = y`, which the grammar reads as an assignment.
fn using(statement: Node) -> Option<Node> {
    let inner = first(statement)?;
    let inner = if inner.kind() == "await_expression" { first(inner)? } else { inner };
    Some(inner).filter(|inner| inner.kind() == "assignment_expression" && token(*inner, "using"))
}

fn token(node: Node, text: &str) -> bool {
    let mut cursor = node.walk();
    node.children(&mut cursor).any(|child| !child.is_named() && child.kind() == text)
}

/// A namespace written with `declare` exports everything in it.
fn ambient(node: Node) -> bool {
    std::iter::successors(node.parent(), |node| node.parent()).any(|node| node.kind() == "ambient_declaration")
}

/// The words and signs written in front of a member's name or a function.
#[derive(Default)]
struct Marks {
    fixed: bool,
    optional: bool,
    get: bool,
    set: bool,
    asynchronous: bool,
    star: bool,
}

fn marks(node: Node) -> Marks {
    let mut found = Marks::default();
    let mut cursor = node.walk();
    for child in node.children(&mut cursor) {
        match child.kind() {
            "static" => found.fixed = true,
            "?" => found.optional = true,
            "get" => found.get = true,
            "set" => found.set = true,
            "async" => found.asynchronous = true,
            "*" => found.star = true,
            "formal_parameters" | "=" | "statement_block" => break,
            _ => {}
        }
    }
    found
}

/// Whether control never goes on after a statement.
fn leaves(node: Node) -> bool {
    match node.kind() {
        "return_statement" | "throw_statement" | "continue_statement" | "break_statement" => true,
        "statement_block" => children(node).last().is_some_and(|last| leaves(*last)),
        "else_clause" => first(node).is_some_and(leaves),
        "if_statement" => match (node.child_by_field_name("consequence"), node.child_by_field_name("alternative")) {
            (Some(yes), Some(no)) => leaves(yes) && leaves(no),
            _ => false,
        },
        _ => false,
    }
}

/// The only result of a function, when it may tell what a parameter is.
fn only_result(body: Node) -> Option<Node> {
    let result = match body.kind() {
        "statement_block" => first(children(body).pop().filter(|last| last.kind() == "return_statement")?)?,
        _ => body,
    };
    let mut inner = result;
    while inner.kind() == "parenthesized_expression" {
        inner = first(inner)?;
    }
    matches!(inner.kind(), "binary_expression" | "unary_expression" | "call_expression").then_some(result)
}

fn operator<'t>(node: Node<'t>) -> &'t str {
    node.child_by_field_name("operator").map_or("", |operator| operator.kind())
}

/// The grammar takes ``f<T>`x` `` for comparisons unless T can only be a type: f and the template. Comparisons are not written that close.
fn tagged(node: Node) -> Option<(Node, Node)> {
    let binary = |node: &Node| node.kind() == "binary_expression";
    let last = std::iter::successors(Some(node), |node| node.child_by_field_name("right").filter(binary)).last()?;
    let first = std::iter::successors(Some(node), |node| node.child_by_field_name("left").filter(binary)).filter(|node| operator(*node) == "<").last()?;
    let (callee, template) = (first.child_by_field_name("left")?, last.child_by_field_name("right")?);
    let close = callee.end_byte() == first.child_by_field_name("operator")?.start_byte() && last.child_by_field_name("operator")?.end_byte() == template.start_byte();
    (close && operator(last).ends_with('>') && template.kind() == "template_string" && matches!(callee.kind(), "identifier" | "member_expression" | "call_expression")).then_some((callee, template))
}

/// The grammar takes `!f`, `await f` or `1 + f` for what `!f<T>()` calls and for what is not null in `!f!`: what goes around instead, the outermost first, and f.
fn misread(node: Node) -> (Vec<Node>, Option<Node>) {
    let mut inner = if node.kind() == "non_null_expression" { first(node) } else { node.child_by_field_name("function") };
    let mut around = Vec::new();
    if node.kind() == "non_null_expression" || node.child_by_field_name("type_arguments").is_some() {
        while let Some(part) = inner.filter(|part| matches!(part.kind(), "await_expression" | "unary_expression" | "binary_expression")) {
            around.push(part);
            inner = if part.kind() == "binary_expression" { part.child_by_field_name("right") } else { first(part) };
        }
    }
    (around, inner)
}

/// What belongs around the outermost part of a chain like `!f<T>(x).y`, which the grammar reads as `((!f)<T>(x)).y`, the outermost first.
fn around(node: Node) -> Vec<Node> {
    let mut inner = node;
    let around = loop {
        let (around, next) = match inner.kind() {
            "member_expression" | "subscript_expression" => (Vec::new(), inner.child_by_field_name("object")),
            "call_expression" | "non_null_expression" => misread(inner),
            _ => return Vec::new(),
        };
        if !around.is_empty() {
            break around;
        }
        let Some(next) = next else { return around };
        inner = next;
    };
    // A part of the chain leaves it to the whole.
    let whole = node.parent().is_none_or(|parent| match parent.kind() {
        "member_expression" | "subscript_expression" => parent.child_by_field_name("object") != Some(node),
        "call_expression" => parent.child_by_field_name("function") != Some(node),
        "non_null_expression" => false,
        _ => true,
    });
    if whole { around } else { Vec::new() }
}

/// Whether a statement ends with a `break` of what is around it.
fn breaks_off(node: Node) -> bool {
    match node.kind() {
        "break_statement" => first(node).is_none(),
        "statement_block" => children(node).last().is_some_and(|last| breaks_off(*last)),
        _ => false,
    }
}

/// How many checks these lists hold.
fn weight(lists: &[Vec<Guard>]) -> usize {
    lists.iter().flatten().map(|guard| if let Guard::Any(inner) = guard { 1 + weight(inner) } else { 1 }).sum()
}

fn case_statements<'t>(case: Node<'t>) -> Vec<Node<'t>> {
    let mut cursor = case.walk();
    case.children_by_field_name("body", &mut cursor).filter(|one| one.is_named() && !one.is_extra()).collect()
}

/// The names `infer` gives in a condition.
fn inferred<'t>(node: Option<Node<'t>>, out: &mut Vec<Node<'t>>) {
    let Some(node) = node else { return };
    match node.kind() {
        "conditional_type" => {}
        "infer_type" => out.extend(first(node)),
        _ => children(node).into_iter().for_each(|inner| inferred(Some(inner), out)),
    }
}

/// Whether a type may have several alternatives beside undefined: a union, or a name that may stand for one.
fn alternatives(ty: &str) -> bool {
    let Some(union) = ty.strip_prefix("|(") else { return ty.starts_with(|first: char| first.is_alphabetic() || matches!(first, '_' | '$')) };
    let (mut depth, mut quoted, mut from, mut count) = (0, false, 0, 0);
    for (at, one) in union.bytes().enumerate() {
        match one {
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'(' | b'<' | b'[' | b'{' => depth += 1,
            b')' | b'>' | b']' | b'}' if depth > 0 => depth -= 1,
            b',' | b')' if depth == 0 => {
                count += usize::from(&union[from..at] != UNDEFINED);
                from = at + 1;
            }
            _ => {}
        }
    }
    count > 1
}

fn flat<'t>(node: Node<'t>, kind: &str, out: &mut Vec<Node<'t>>) {
    for one in children(node) {
        if one.kind() == kind {
            flat(one, kind, out);
        } else {
            out.push(one);
        }
    }
}

/// `names` are the definitions' names in order; `symbol_at` and `call_index` give a definition and a call by where its name starts.
/// With `property` the definitions are the declarations of the property of that name (`properties.rs`), and the rows number them.
pub(crate) fn read<'t>(root: Node<'t>, text: &'t str, names: &[&str], symbol_at: &HashMap<usize, usize>, call_index: &HashMap<usize, usize>, asked: &dyn Fn(usize) -> bool, property: Option<&str>) -> Written {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    let mut nth = Vec::with_capacity(names.len());
    for name in names {
        let count = counts.entry(name).or_default();
        nth.push(*count);
        *count += 1;
    }
    let mut reader = Reader {
        text,
        symbol_at,
        call_index,
        asked,
        nth,
        values: vec![Value::Unread],
        locals: Vec::new(),
        vars: Vec::new(),
        thises: vec![This::Unread],
        this: vec![0],
        rows: Vec::new(),
        scopes: vec![HashMap::new()],
        types: Vec::new(),
        facts: Vec::new(),
        void: Vec::new(),
        changed: Vec::new(),
        breaks: Vec::new(),
        returns: Vec::new(),
        generators: Vec::new(),
        inside: Vec::new(),
        space: Some(String::new()),
        hidden: false,
        whole: HashSet::new(),
        counted: HashMap::new(),
        casts: HashMap::new(),
        given: HashMap::new(),
        making: None,
        made: HashMap::new(),
        kept: HashMap::new(),
        keeping: 0,
        only: None,
        truths: false,
        roots: Vec::new(),
        named_roots: Vec::new(),
        parts: HashMap::new(),
        property,
        places: BTreeMap::new(),
        out: Written::default(),
        depth: 0,
    };
    let statements = children(root);
    for &statement in &statements {
        reader.import(statement);
    }
    reader.declare(&statements);
    reader.statements(statements);
    reader.finish()
}

impl<'t> Reader<'_, 't> {
    fn text(&self, node: Node<'t>) -> &'t str {
        &self.text[node.byte_range()]
    }

    fn put(&mut self, value: Value) -> Id {
        self.values.push(value);
        self.values.len() - 1
    }

    fn typed(&mut self, ty: impl Into<String>) -> Id {
        self.put(Value::Typed(ty.into()))
    }

    /// `of as ty`
    fn cast(&mut self, of: Id, ty: String) -> Id {
        let id = self.typed(ty);
        self.casts.insert(id, of);
        id
    }

    /// A property name without quotes. None when it is computed or cannot be written in a row.
    fn key(&self, node: Node<'t>) -> Option<String> {
        let text = self.text(node);
        let name = match node.kind() {
            "string" => text.get(1..text.len().max(2) - 1).unwrap_or("").to_string(),
            "computed_property_name" => {
                let inner = first(node)?;
                match inner.kind() {
                    "string" => return self.key(inner),
                    "member_expression" | "identifier" => format!("[{}]", self.text(inner)),
                    _ => return None,
                }
            }
            "property_identifier" | "identifier" | "private_property_identifier" | "number" | "shorthand_property_identifier" | "shorthand_property_identifier_pattern" | "type_identifier" => text.to_string(),
            _ => return None,
        };
        (!name.is_empty() && !name.contains(|c: char| c.is_control() || matches!(c, ';' | ','))).then_some(name)
    }

    fn definition(&self, name: Node<'t>) -> Option<usize> {
        self.symbol_at.get(&name.start_byte()).map(|&index| self.nth[index])
    }

    /// Notes where the property asked for is written.
    fn property_at(&mut self, name: Node<'t>, of: impl FnOnce() -> Of) {
        if self.property.is_some_and(|property| self.key(name).as_deref() == Some(property)) {
            self.places.insert(name.start_byte(), of());
        }
    }

    // --- names ---

    fn import(&mut self, node: Node<'t>) {
        if node.kind() != "import_statement" {
            return;
        }
        for clause in children(node) {
            let name = match clause.kind() {
                "import_clause" => child(clause, "namespace_import").and_then(first),
                "import_require_clause" => child(clause, "identifier"),
                _ => None,
            };
            self.whole.extend(name.map(|name| self.text(name)));
        }
    }

    fn row(&self, name: &str) -> Option<String> {
        self.space.as_ref().map(|space| format!("{space}{name}{}", if self.hidden { "~0" } else { "" }))
    }

    /// The row a type, class or function declared inside a function gets.
    fn inner(&mut self, name: &str) -> String {
        let count = self.counted.entry(name.to_string()).or_default();
        *count += 1;
        format!("{name}~{}", *count - 1)
    }

    fn bind(&mut self, name: &'t str, bound: Bound) {
        self.scopes.last_mut().expect("a scope").insert(name, bound);
    }

    fn local(&mut self, name: &'t str, local: Local) {
        self.locals.push(local);
        self.bind(name, Bound::Local(self.locals.len() - 1));
    }

    fn bound(&self, name: &str) -> Option<&Bound> {
        self.scopes.iter().rev().find_map(|scope| scope.get(name))
    }

    fn row_of(&self, name: &str) -> String {
        match self.bound(name) {
            Some(Bound::Row(row)) => row.clone(),
            _ => name.to_string(),
        }
    }

    /// Binds what a list of statements declares before its code is read: code may use a name above its declaration.
    fn declare(&mut self, statements: &[Node<'t>]) {
        for &statement in statements {
            let declared = match statement.kind() {
                "export_statement" => statement.child_by_field_name("declaration"),
                "expression_statement" => child(statement, "internal_module").or_else(|| using(statement)),
                _ => Some(statement),
            };
            let Some(mut node) = declared else { continue };
            if node.kind() == "ambient_declaration" {
                let Some(inner) = first(node) else { continue };
                node = inner;
            }
            let named = node.child_by_field_name("name").map(|name| self.text(name));
            self.hidden = statement.kind() != "export_statement" && self.space.as_ref().is_some_and(|space| !space.is_empty()) && !ambient(statement);
            match (node.kind(), named) {
                ("assignment_expression", _) => {
                    if let Some(name) = node.child_by_field_name("left") {
                        self.declare_pattern(name, true);
                    }
                }
                ("lexical_declaration" | "variable_declaration" | "using_declaration", _) => {
                    let constant = !self.text(node).starts_with(['l', 'v']);
                    for one in children(node) {
                        if let Some(name) = one.child_by_field_name("name") {
                            self.declare_pattern(name, constant);
                        }
                    }
                }
                ("function_declaration" | "generator_function_declaration" | "function_signature", Some(name)) => match self.row(name) {
                    Some(row) => self.bind(name, Bound::Row(row)),
                    None if matches!(self.scopes.last().and_then(|scope| scope.get(name)), Some(Bound::Local(_))) => {}
                    None => self.local(name, Local { constant: true, ..Local::default() }),
                },
                ("class_declaration" | "abstract_class_declaration" | "enum_declaration", Some(name)) => {
                    let row = self.row(name).unwrap_or_else(|| self.inner(name));
                    if self.space.as_deref() != Some("") {
                        self.types.push((name, TypeName::Row(row.clone())));
                    }
                    self.bind(name, Bound::Row(row));
                }
                ("interface_declaration" | "type_alias_declaration", Some(name)) if self.space.as_deref() != Some("") => {
                    let row = match (self.row(name), self.scopes.last().and_then(|scope| scope.get(name))) {
                        (Some(row), _) => row,
                        // One type with the class of its name in the same block.
                        (None, Some(Bound::Row(row))) => row.clone(),
                        (None, _) => self.inner(name),
                    };
                    self.types.push((name, TypeName::Row(row)));
                }
                ("internal_module" | "module", Some(name)) if node.child_by_field_name("name").is_some_and(|name| name.kind() == "identifier") => {
                    let row = self.row(name).unwrap_or_else(|| self.inner(name));
                    if self.space.as_deref() != Some("") {
                        self.types.push((name, TypeName::Row(row.clone())));
                    }
                    self.bind(name, Bound::Row(row));
                }
                _ => {}
            }
        }
        self.hidden = false;
    }

    fn declare_pattern(&mut self, pattern: Node<'t>, constant: bool) {
        match pattern.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                let name = self.text(pattern);
                match self.row(name) {
                    Some(row) => self.bind(name, Bound::Row(row)),
                    None => self.local(name, Local { constant, ..Local::default() }),
                }
            }
            "pair_pattern" => {
                if let Some(value) = pattern.child_by_field_name("value") {
                    self.declare_pattern(value, constant);
                }
            }
            "object_assignment_pattern" | "assignment_pattern" => {
                if let Some(left) = pattern.child_by_field_name("left") {
                    self.declare_pattern(left, constant);
                }
            }
            "object_pattern" | "array_pattern" | "rest_pattern" => {
                for one in children(pattern) {
                    self.declare_pattern(one, constant);
                }
            }
            _ => {}
        }
    }

    fn named(&mut self, name: &'t str) -> Id {
        let value = match self.bound(name) {
            Some(Bound::Local(local)) => Value::Local(*local),
            Some(Bound::Row(row)) => Value::Free(row.clone()),
            None if name == "undefined" => Value::Typed(UNDEFINED.to_string()),
            None => Value::Free(name.to_string()),
        };
        self.put(value)
    }

    /// Gives the names of a pattern the parts of `from` they take. `ty` is the type written on a single name.
    fn take(&mut self, pattern: Node<'t>, from: Id, ty: Option<String>) {
        match pattern.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => match self.bound(self.text(pattern)).cloned() {
                Some(Bound::Local(local)) => {
                    let known = &mut self.locals[local];
                    known.ty = known.ty.take().or(ty);
                    known.value = known.value.or(Some(from));
                }
                Some(Bound::Row(name)) => self.add(name, Part::Variable { ty, value: Some(from), definition: None }),
                None => {}
            },
            "object_pattern" => {
                let mut taken = Vec::new();
                for one in children(pattern) {
                    match one.kind() {
                        "shorthand_property_identifier_pattern" => {
                            let name = self.text(one).to_string();
                            self.property_at(one, || Of::Value(from));
                            taken.push(name.clone());
                            let part = self.prop(from, name);
                            self.part_of(one, part);
                            self.take(one, part, None);
                        }
                        "object_assignment_pattern" => {
                            let (Some(left), Some(right)) = (one.child_by_field_name("left"), one.child_by_field_name("right")) else { continue };
                            let name = self.text(left).to_string();
                            self.property_at(left, || Of::Value(from));
                            taken.push(name.clone());
                            let part = self.prop(from, name);
                            self.part_of(left, part);
                            let default = self.expr(right, Wanted::Like(part));
                            let part = self.put(Value::Or(part, default));
                            self.take(left, part, None);
                        }
                        "pair_pattern" => {
                            let (Some(key), Some(value)) = (one.child_by_field_name("key"), one.child_by_field_name("value")) else { continue };
                            self.property_at(key, || Of::Value(from));
                            let part = match self.key(key) {
                                Some(name) => {
                                    taken.push(name.clone());
                                    self.prop(from, name)
                                }
                                None => UNREAD,
                            };
                            self.part_of(value, part);
                            self.take(value, part, None);
                        }
                        "rest_pattern" => {
                            let part = self.put(Value::Without(from, taken.clone()));
                            if let Some(name) = first(one) {
                                self.take(name, part, None);
                            }
                        }
                        _ => {}
                    }
                }
            }
            "array_pattern" => {
                let mut cursor = pattern.walk();
                let mut at = 0;
                for one in pattern.children(&mut cursor) {
                    match one.kind() {
                        "," => at += 1,
                        "rest_pattern" => {
                            let part = self.put(Value::From(from, at));
                            if let Some(name) = first(one) {
                                self.take(name, part, None);
                            }
                        }
                        _ if one.is_named() && !one.is_extra() => {
                            let part = self.put(Value::Nth(from, at));
                            self.take(one, part, None);
                        }
                        _ => {}
                    }
                }
            }
            "assignment_pattern" => {
                let (Some(left), Some(right)) = (pattern.child_by_field_name("left"), pattern.child_by_field_name("right")) else { return };
                let default = self.expr(right, ty.clone().map_or(Wanted::Like(from), Wanted::Type));
                let part = if from == UNREAD { default } else { self.put(Value::Or(from, default)) };
                self.take(left, part, ty);
            }
            _ => {}
        }
    }

    /// A call of a name an object pattern declares is a call of the property it takes.
    fn part_of(&mut self, pattern: Node<'t>, part: Id) {
        let name = if pattern.kind() == "assignment_pattern" { pattern.child_by_field_name("left").unwrap_or(pattern) } else { pattern };
        match self.bound(self.text(name)).cloned() {
            Some(Bound::Local(local)) => self.locals[local].part = self.locals[local].part.or(Some(part)),
            Some(Bound::Row(row)) => drop(self.parts.entry(row).or_insert(part)),
            None => {}
        }
    }

    /// `[a, b] = x`, `({ a } = x)`: names declared without a value learn from it.
    fn take_assigned(&mut self, pattern: Node<'t>, from: Id) {
        match pattern.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => {
                self.assign(self.text(pattern), from);
                let into = self.named(self.text(pattern));
                self.give(into, Some(from));
            }
            "member_expression" => {
                let into = self.expr(pattern, Wanted::Nothing);
                self.assign_field(pattern, from);
                self.give(into, Some(from));
            }
            "object_pattern" => {
                for one in children(pattern) {
                    let (key, value) = match one.kind() {
                        "pair_pattern" => (one.child_by_field_name("key"), one.child_by_field_name("value")),
                        "shorthand_property_identifier_pattern" => (Some(one), Some(one)),
                        _ => (None, None),
                    };
                    if let Some(key) = key {
                        self.property_at(key, || Of::Value(from));
                    }
                    if let (Some(name), Some(value)) = (key.and_then(|key| self.key(key)), value) {
                        let part = self.prop(from, name);
                        self.take_assigned(value, part);
                    }
                }
            }
            "array_pattern" => {
                for (at, one) in children(pattern).into_iter().enumerate() {
                    let part = self.put(Value::Nth(from, at));
                    self.take_assigned(one, part);
                }
            }
            _ => {}
        }
    }

    /// `this.a = x` right in a constructor: what a field declared with no type and no value is.
    fn assign_field(&mut self, place: Node<'t>, value: Id) {
        let (Some(of), Some(name), Some((this, functions, scopes))) = (place.child_by_field_name("object"), place.child_by_field_name("property"), self.making) else { return };
        if of.kind() != "this" || self.this.last() != Some(&this) || self.returns.len() != functions {
            return;
        }
        let values = self.made.entry(self.text(name).to_string()).or_default();
        if self.scopes.len() == scopes {
            // Whatever it was given before is gone.
            values.clear();
        }
        values.push(value);
    }

    fn assign(&mut self, name: &str, value: Id) {
        let local = match self.bound(name) {
            Some(Bound::Local(local)) => Some(*local),
            Some(Bound::Row(row)) => self.given.get(row).copied(),
            None => None,
        };
        if let Some(local) = local {
            self.locals[local].assigned.push(value);
        }
    }

    // --- types ---

    /// Adds type parameters to those in scope and gives their numbers. `row` is the declaration they belong to when other texts may name them through it.
    fn generics(&mut self, node: Node<'t>, row: Option<&str>) -> Vec<usize> {
        let mut vars = Vec::new();
        let Some(list) = node.child_by_field_name("type_parameters") else { return vars };
        let params = children(list);
        for one in &params {
            let Some(name) = one.child_by_field_name("name") else { continue };
            self.vars.push(Var { bound: None, default: None, infer: false, row: row.map(|row| (row.to_string(), vars.len())) });
            self.types.push((self.text(name), TypeName::Var(self.vars.len() - 1)));
            vars.push(self.vars.len() - 1);
        }
        for (one, &var) in params.iter().zip(&vars) {
            let bound = one.child_by_field_name("constraint").and_then(first).map(|bound| self.ty(bound));
            let default = one.child_by_field_name("value").and_then(first).map(|value| self.ty(value));
            self.vars[var].bound = bound;
            self.vars[var].default = default;
        }
        vars
    }

    fn annotation(&mut self, node: Option<Node<'t>>) -> Option<String> {
        Some(self.ty(first(node?)?))
    }

    fn ty(&mut self, node: Node<'t>) -> String {
        let mut out = String::new();
        self.write_ty(node, &mut out);
        out
    }

    fn write_first(&mut self, node: Option<Node<'t>>, out: &mut String) {
        match node {
            Some(inner) => self.write_ty(inner, out),
            None => out.push_str(ANY),
        }
    }

    fn list(&mut self, nodes: Vec<Node<'t>>, open: &str, close: char, out: &mut String) {
        out.push_str(open);
        for (at, one) in nodes.into_iter().enumerate() {
            if at > 0 {
                out.push(',');
            }
            self.write_ty(one, out);
        }
        out.push(close);
    }

    fn type_name(&mut self, text: &'t str, out: &mut String) {
        let mut parts = text.split('.').map(str::trim);
        let name = parts.next().unwrap_or("");
        let rest: Vec<&str> = parts.collect();
        match self.types.iter().rev().find(|(of, _)| *of == name).map(|(_, to)| to) {
            Some(TypeName::Var(var)) => write!(out, "{VAR}{var};").expect("a String"),
            Some(TypeName::Row(row)) => out.push_str(row),
            None => {
                if self.whole.contains(name)
                    && let Some(member) = rest.first()
                {
                    self.out.through.insert((name.to_string(), member.to_string()));
                }
                out.push_str(name);
            }
        }
        for part in rest {
            out.push('.');
            out.push_str(part);
        }
    }

    fn quoted(text: &str, out: &mut String) {
        if text.len() > LITERAL || text.contains(|c: char| c.is_control() || matches!(c, '"' | '\\')) {
            out.push_str(STRING);
        } else {
            out.push('"');
            out.push_str(text);
            out.push('"');
        }
    }

    fn write_ty(&mut self, node: Node<'t>, out: &mut String) {
        if self.depth > DEEPEST {
            return out.push_str(UNKNOWN);
        }
        self.depth += 1;
        self.write_ty_at(node, out);
        self.depth -= 1;
    }

    fn write_ty_at(&mut self, node: Node<'t>, out: &mut String) {
        let text = self.text(node);
        match node.kind() {
            // The grammar reads this one as a name.
            "type_identifier" if text == "bigint" => out.push_str("=i"),
            "type_identifier" | "identifier" | "nested_type_identifier" | "nested_identifier" => {
                self.type_name(text, out);
                if !out.ends_with(';') {
                    out.push(';');
                }
            }
            "generic_type" => {
                if let Some(name) = node.child_by_field_name("name") {
                    self.type_name(self.text(name), out);
                }
                match node.child_by_field_name("type_arguments") {
                    Some(given) => self.list(children(given), "<", '>', out),
                    None => out.push(';'),
                }
            }
            "predefined_type" => out.push_str(PREDEFINED.iter().find(|(name, _)| *name == text).map_or(ANY, |(_, to)| to)),
            "array_type" => {
                out.push_str("Array");
                self.list(children(node), "<", '>', out);
            }
            "readonly_type" => {
                // The grammar reads `readonly T[] | U` as `readonly (T[] | U)`.
                let Some(inner) = first(node) else { return out.push_str(UNKNOWN) };
                let mut nodes = vec![inner];
                if matches!(inner.kind(), "union_type" | "intersection_type") {
                    nodes.clear();
                    flat(inner, inner.kind(), &mut nodes);
                }
                let rest = nodes.split_off(1);
                if !rest.is_empty() {
                    out.push_str(if inner.kind() == "union_type" { "|(" } else { "&(" });
                }
                if nodes[0].kind() == "array_type" {
                    out.push_str("ReadonlyArray");
                    self.list(children(nodes[0]), "<", '>', out);
                } else {
                    self.write_ty(nodes[0], out);
                }
                if !rest.is_empty() {
                    self.list(rest, ",", ')', out);
                }
            }
            "parenthesized_type" | "type_annotation" | "adding_type_annotation" | "opting_type_annotation" | "omitting_type_annotation" | "optional_type" | "rest_type" | "flow_maybe_type" => self.write_first(first(node), out),
            "union_type" | "intersection_type" => {
                let mut nodes = Vec::new();
                flat(node, node.kind(), &mut nodes);
                match nodes[..] {
                    // `| A` alone.
                    [one] => self.write_ty(one, out),
                    _ => self.list(nodes, if node.kind() == "union_type" { "|(" } else { "&(" }, ')', out),
                }
            }
            "tuple_type" => {
                out.push('[');
                for (at, one) in children(node).into_iter().enumerate() {
                    if at > 0 {
                        out.push(',');
                    }
                    match one.kind() {
                        "required_parameter" | "optional_parameter" => {
                            let rest = one.child_by_field_name("name").or_else(|| one.child_by_field_name("pattern")).is_some_and(|name| name.kind() == "rest_pattern");
                            out.push_str(if rest { "*" } else if one.kind() == "optional_parameter" { "-" } else { "" });
                            self.write_first(one.child_by_field_name("type"), out);
                        }
                        "optional_type" => {
                            out.push('-');
                            self.write_ty(one, out);
                        }
                        "rest_type" => {
                            out.push('*');
                            self.write_ty(one, out);
                        }
                        _ => self.write_ty(one, out),
                    }
                }
                out.push(']');
            }
            "literal_type" => match (first(node).map(|inner| inner.kind()), text) {
                (Some("string"), _) => Self::quoted(text.get(1..text.len() - 1).unwrap_or(""), out),
                (Some("number" | "unary_expression"), _) => write!(out, "#{};", text.replace(char::is_whitespace, "")).expect("a String"),
                (_, "true") => out.push_str("!t"),
                (_, "false") => out.push_str("!f"),
                (_, "null" | "undefined") => out.push_str(UNDEFINED),
                _ => out.push_str(ANY),
            },
            "this_type" | "this" => match self.this.last().map(|this| &self.thises[*this]) {
                // In a body the class is named: the text may be read apart from it.
                Some(This::Class(row, false)) => write!(out, "@${row};").expect("a String"),
                _ => out.push_str(THIS),
            },
            "function_type" | "constructor_type" => {
                if node.kind() == "constructor_type" {
                    out.push('\'');
                }
                let sig = self.sig(node);
                self.write_sig(&sig, &mut |_, out| out.push('_'), out);
            }
            "object_type" | "interface_body" => self.object_ty(node, out),
            "type_query" => {
                out.push('@');
                let names = first(node).map(|of| self.queried(of)).unwrap_or_default();
                self.write_queried(&names, out);
            }
            "index_type_query" => {
                out.push('^');
                self.write_first(first(node), out);
            }
            "lookup_type" => self.list(children(node), ":(", ')', out),
            "conditional_type" => {
                let start = self.types.len();
                out.push_str("?(");
                for (at, field) in ["left", "right", "consequence", "alternative"].into_iter().enumerate() {
                    if at > 0 {
                        out.push(',');
                    }
                    match at {
                        // The names `infer` gives, however deep, are seen in the branch taken only.
                        1 => {
                            let mut names = Vec::new();
                            inferred(node.child_by_field_name(field), &mut names);
                            for name in names {
                                self.vars.push(Var { bound: None, default: None, infer: true, row: None });
                                self.types.push((self.text(name), TypeName::Var(self.vars.len() - 1)));
                            }
                        }
                        3 => self.types.truncate(start),
                        _ => {}
                    }
                    self.write_first(node.child_by_field_name(field), out);
                }
                out.push(')');
            }
            "infer_type" => {
                let parts = children(node);
                let Some(name) = parts.first().map(|name| self.text(*name)) else { return out.push_str(UNKNOWN) };
                let known = self.types.iter().rev().find(|(of, _)| *of == name).and_then(|(_, to)| if let TypeName::Var(var) = to { Some(*var) } else { None });
                let Some(var) = known.filter(|var| self.vars[*var].infer) else { return out.push_str(UNKNOWN) };
                write!(out, "+{VAR}{var};").expect("a String");
                if let Some(&bound) = parts.get(1) {
                    out.push(':');
                    self.write_ty(bound, out);
                }
            }
            "template_literal_type" => out.push('`'),
            "type_predicate" | "type_predicate_annotation" => out.push_str(BOOLEAN),
            "asserts" | "asserts_annotation" => out.push_str(UNDEFINED),
            _ => out.push_str(UNKNOWN),
        }
    }

    /// The names of `typeof a.b`.
    fn queried(&self, node: Node<'t>) -> Vec<&'t str> {
        match node.kind() {
            "identifier" | "this" => vec![self.text(node)],
            "member_expression" => {
                let mut names = node.child_by_field_name("object").map(|of| self.queried(of)).unwrap_or_default();
                if !names.is_empty() {
                    names.extend(node.child_by_field_name("property").map(|name| self.text(name)));
                }
                names
            }
            "instantiation_expression" => node.child_by_field_name("function").or_else(|| first(node)).map(|of| self.queried(of)).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn write_queried(&mut self, names: &[&'t str], out: &mut String) {
        let Some((name, rest)) = names.split_first() else { return out.push('_') };
        for property in rest.iter().rev() {
            write!(out, ".{property};").expect("a String");
        }
        if *name == "this" {
            return match self.this.last().map(|this| &self.thises[*this]) {
                Some(This::Class(row, fixed)) => write!(out, "{}{row};", if *fixed { 'K' } else { '$' }).expect("a String"),
                _ => out.push('_'),
            };
        }
        match self.bound(name) {
            Some(Bound::Local(local)) => write!(out, "{LOCAL}{local};").expect("a String"),
            Some(Bound::Row(row)) => write!(out, "N{row};").expect("a String"),
            None => {
                write!(out, "N{name};").expect("a String");
                if self.whole.contains(name)
                    && let Some(member) = rest.first()
                {
                    self.out.through.insert((name.to_string(), member.to_string()));
                }
            }
        }
    }

    fn object_ty(&mut self, node: Node<'t>, out: &mut String) {
        out.push('{');
        for one in children(node) {
            let named = one.child_by_field_name("name");
            let name = named.and_then(|name| self.key(name));
            let property = named.filter(|_| self.property.is_some()).and_then(|name| self.definition(name));
            match (one.kind(), name) {
                ("property_signature", Some(name)) => {
                    write!(out, "{}{name};:", if marks(one).optional { "-" } else { "" }).expect("a String");
                    self.write_first(one.child_by_field_name("type"), out);
                    property.iter().for_each(|nth| write!(out, "#{nth};").expect("a String"));
                }
                ("method_signature", Some(name)) => {
                    let marks = marks(one);
                    if marks.set {
                        continue;
                    }
                    write!(out, "{}{name};", if marks.optional { "-" } else { "" }).expect("a String");
                    if marks.get {
                        out.push(':');
                        self.write_first(one.child_by_field_name("return_type"), out);
                        property.iter().for_each(|nth| write!(out, "#{nth};").expect("a String"));
                    } else {
                        let sig = self.sig(one);
                        self.write_sig(&sig, &mut |_, out| out.push('_'), out);
                        if let Some(nth) = named.and_then(|name| self.definition(name)) {
                            write!(out, "#{nth};").expect("a String");
                        }
                    }
                }
                ("call_signature" | "construct_signature", _) => {
                    out.push_str(if one.kind() == "call_signature" { "();" } else { "new();" });
                    let sig = self.sig(one);
                    self.write_sig(&sig, &mut |_, out| out.push('_'), out);
                }
                ("index_signature", _) => match child(one, "mapped_type_clause") {
                    Some(clause) => {
                        // An object type of one mapped clause is that mapped type.
                        out.pop();
                        return self.mapped(one, clause, out);
                    }
                    None => {
                        out.push_str("[];");
                        self.write_first(one.child_by_field_name("index_type"), out);
                        out.push(':');
                        self.write_first(one.child_by_field_name("type"), out);
                    }
                },
                _ => continue,
            }
            out.push(',');
        }
        out.push('}');
    }

    fn mapped(&mut self, node: Node<'t>, clause: Node<'t>, out: &mut String) {
        let start = self.types.len();
        let Some(name) = clause.child_by_field_name("name") else { return out.push_str(UNKNOWN) };
        let keys = clause.child_by_field_name("type").map_or(UNKNOWN.to_string(), |keys| self.ty(keys));
        self.vars.push(Var { bound: None, default: None, infer: false, row: None });
        let var = self.vars.len() - 1;
        self.types.push((self.text(name), TypeName::Var(var)));
        let renamed = clause.child_by_field_name("alias").map_or("_".to_string(), |alias| self.ty(alias));
        let ty = node.child_by_field_name("type");
        let flag = match ty.map(|ty| ty.kind()) {
            Some("opting_type_annotation" | "adding_type_annotation") => "+",
            Some("omitting_type_annotation") => "-",
            _ => "",
        };
        write!(out, "~({VAR}{var};{keys},{renamed},{flag},").expect("a String");
        self.write_first(ty, out);
        out.push(')');
        self.types.truncate(start);
    }

    /// The signature a node writes, without a body.
    fn sig(&mut self, node: Node<'t>) -> Sig {
        let start = self.types.len();
        let vars = self.generics(node, None);
        let mut names = Vec::new();
        let params = self.params(node, &mut names);
        let returns = node.child_by_field_name("return_type").or_else(|| node.child_by_field_name("type")).map_or(Returns::Unknown, |ty| self.returned(ty, &names));
        self.types.truncate(start);
        Sig { vars, params, returns }
    }

    fn returned(&mut self, node: Node<'t>, names: &[&'t str]) -> Returns {
        let inner = match node.kind() {
            "type_annotation" | "type_predicate_annotation" | "asserts_annotation" => first(node),
            _ => Some(node),
        };
        let Some(inner) = inner else { return Returns::Unknown };
        let at = |name: &str| if name == "this" { -1 } else { names.iter().position(|of| *of == name).map_or(-2, |at| at as i32) };
        let told = |reader: &mut Self, node: Node<'t>, asserts: bool| {
            let name = node.child_by_field_name("name").map_or("", |name| reader.text(name));
            let ty = node.child_by_field_name("type").map(|ty| reader.ty(ty));
            Returns::Narrows(at(name), asserts, ty)
        };
        match inner.kind() {
            "type_predicate" => told(self, inner, false),
            "asserts" => match first(inner) {
                Some(one) if one.kind() == "type_predicate" => told(self, one, true),
                Some(one) => Returns::Narrows(at(self.text(one)), true, None),
                None => Returns::Written(UNDEFINED.to_string()),
            },
            _ => Returns::Written(self.ty(inner)),
        }
    }

    /// Parameters as written, without a parameter `this`. `names` gets each one that is a single name.
    fn params(&mut self, node: Node<'t>, names: &mut Vec<&'t str>) -> Vec<Param> {
        let mut params = Vec::new();
        if let Some(one) = node.child_by_field_name("parameter") {
            names.push(self.text(one));
            params.push(Param::default());
        }
        for one in node.child_by_field_name("parameters").map(children).unwrap_or_default() {
            let Some((pattern, typescript)) = Self::pattern(one) else { continue };
            if pattern.kind() == "this" {
                continue;
            }
            let rest = pattern.kind() == "rest_pattern";
            let named = if rest { first(pattern).unwrap_or(pattern) } else { pattern };
            names.push(if named.kind() == "identifier" { self.text(named) } else { "" });
            let ty = if typescript { self.annotation(one.child_by_field_name("type")) } else { None };
            let default = one.child_by_field_name("value").is_some() || pattern.kind() == "assignment_pattern";
            params.push(Param { optional: one.kind() == "optional_parameter" || default, rest, ty, default: None });
        }
        params
    }

    /// The pattern of a parameter, and whether the TypeScript grammar wrapped it.
    fn pattern(one: Node<'t>) -> Option<(Node<'t>, bool)> {
        match one.kind() {
            "required_parameter" | "optional_parameter" => Some((one.child_by_field_name("pattern").or_else(|| one.child_by_field_name("name"))?, true)),
            _ => Some((one, false)),
        }
    }

    fn write_sig(&self, sig: &Sig, value: &mut dyn FnMut(Id, &mut String), out: &mut String) {
        if !sig.vars.is_empty() {
            self.write_vars(&sig.vars, out);
        }
        out.push('(');
        for (at, param) in sig.params.iter().enumerate() {
            if at > 0 {
                out.push(',');
            }
            if param.optional {
                out.push('-');
            }
            if param.rest {
                out.push('*');
            }
            match (&param.ty, param.default) {
                (Some(ty), _) => out.push_str(ty),
                (None, Some(default)) => {
                    out.push_str("_/");
                    value(default, out);
                }
                (None, None) => out.push('_'),
            }
        }
        out.push(')');
        match &sig.returns {
            Returns::Unknown => out.push('~'),
            Returns::Written(ty) => {
                out.push(':');
                out.push_str(ty);
            }
            Returns::Narrows(at, asserts, ty) => write!(out, "\\{}{at};{}", if *asserts { "!" } else { "" }, ty.as_deref().unwrap_or("_")).expect("a String"),
            Returns::Values(flags, values, tells) => {
                out.push('>');
                out.push_str(flags);
                for &(at, yes, no) in tells {
                    write!(out, "?{at};").expect("a String");
                    value(yes, out);
                    value(no, out);
                }
                for &one in values {
                    value(one, out);
                }
                out.push(')');
            }
        }
    }

    fn write_vars(&self, vars: &[usize], out: &mut String) {
        out.push('<');
        for (at, &var) in vars.iter().enumerate() {
            if at > 0 {
                out.push(',');
            }
            write!(out, "{VAR}{var};").expect("a String");
            if let Some(bound) = &self.vars[var].bound {
                out.push(':');
                out.push_str(bound);
            }
            if let Some(default) = &self.vars[var].default {
                out.push('=');
                out.push_str(default);
            }
        }
        out.push('>');
    }

    // --- statements ---

    /// Reads code whose declarations are its own.
    fn scoped(&mut self, work: impl FnOnce(&mut Self)) {
        let (types, space) = (self.types.len(), self.space.take());
        self.scopes.push(HashMap::new());
        work(self);
        self.scopes.pop();
        self.types.truncate(types);
        self.space = space;
    }

    fn statements(&mut self, statements: Vec<Node<'t>>) {
        for statement in statements {
            self.statement(statement);
        }
    }

    // --- the ways code goes ---

    /// Reads one way the code may go, from what holds now. What it finds out is taken back, for `meet`.
    fn way(&mut self, leaves: bool, work: impl FnOnce(&mut Self)) -> Way {
        let (start, before, changed) = (self.facts.len(), std::mem::take(&mut self.void), self.changed.len());
        work(self);
        let mut facts = self.facts.split_off(start);
        facts.retain(|(path, _)| !path.is_empty());
        let mut void = Vec::new();
        for (at, path) in std::mem::replace(&mut self.void, before) {
            if at < start {
                self.facts[at].0 = path;
                void.push(at);
            }
        }
        Way { from: changed, leaves, facts, void, changed: self.changed[changed..].to_vec() }
    }

    /// What holds after the code went one of these ways: of a place given a value on some of them, what each says of it at its end.
    fn meet(&mut self, ways: Vec<Way>) {
        let from = ways.first().map_or(0, |way| way.from);
        let mut ends: Vec<Way> = ways.into_iter().filter(|way| !way.leaves).collect();
        if ends.len() == 1 {
            let Way { facts, void, .. } = ends.remove(0);
            for at in void {
                let path = std::mem::take(&mut self.facts[at].0);
                self.void.push((at, path));
            }
            self.facts.extend(facts);
            return;
        }
        let places: BTreeSet<String> = ends.iter().flat_map(|way| way.changed.iter().cloned()).collect();
        for place in places {
            let mut lists: Vec<Vec<Guard>> = Vec::new();
            for way in &ends {
                let before = self.facts.iter().enumerate().filter(|(at, _)| !way.void.contains(at)).map(|(_, fact)| fact);
                let list: Vec<Guard> = before.chain(&way.facts).filter(|(path, _)| *path == place).map(|(_, guard)| guard.clone()).collect();
                match &list[..] {
                    // What several ways say already.
                    [Guard::Any(inner)] => inner.iter().for_each(|list| if !lists.contains(list) { lists.push(list.clone()) }),
                    _ if lists.contains(&list) => {}
                    _ => lists.push(list),
                }
            }
            self.drop_facts(&place);
            // A name declared with no value is undefined on a way that gives it none.
            if self.unsaid(&place) && !self.changed[..from].contains(&place) {
                lists.retain(|list| !list.is_empty());
            }
            // A way that says nothing of it leaves all it is declared to be.
            if lists.iter().any(Vec::is_empty) || weight(&lists) > MOST_CHECKS / 2 {
                continue;
            }
            let guards = if lists.len() == 1 { lists.remove(0) } else { vec![Guard::Any(lists)] };
            self.facts.extend(guards.into_iter().map(|guard| (place.clone(), guard)));
        }
    }

    /// Whatever was known of a place, or of what it holds, no longer holds.
    fn drop_facts(&mut self, place: &str) {
        for (at, (of, _)) in self.facts.iter_mut().enumerate() {
            if of.strip_prefix(place).is_some_and(|rest| rest.is_empty() || rest.starts_with('.')) {
                self.void.push((at, std::mem::take(of)));
            }
        }
    }

    /// A place given a new value. None: one that says nothing.
    fn give(&mut self, place: Id, value: Option<Id>) {
        let Some(path) = self.path(place) else { return };
        self.drop_facts(&path);
        // A value whose type comes from where it is given tells nothing of that.
        if let Some(value) = value.filter(|value| self.unsaid(&path) || self.tells(*value)) {
            self.facts.push((path.clone(), Guard::Given(value)));
        }
        self.changed.push(path);
    }

    /// Whether a path is a name declared with neither a type nor a value.
    fn unsaid(&self, path: &str) -> bool {
        match (path.strip_prefix('L').map(str::parse::<usize>), path.strip_prefix('N')) {
            (Some(Ok(local)), _) => self.locals[local].ty.is_none() && self.locals[local].value.is_none(),
            (_, Some(name)) => self.given.contains_key(name),
            _ => false,
        }
    }

    /// Before a loop: what is given a value in it may have that one from the start.
    fn loosen(&mut self, node: Node<'t>) {
        if self.facts.iter().all(|(path, _)| path.is_empty()) {
            return;
        }
        let mut waiting = vec![node];
        while let Some(node) = waiting.pop() {
            match node.kind() {
                "arrow_function" | "function_expression" | "generator_function" | "function_declaration" | "generator_function_declaration" | "class" | "class_declaration" => continue,
                "assignment_expression" | "augmented_assignment_expression" => {
                    if let Some(left) = node.child_by_field_name("left") {
                        self.loosen_places(left);
                    }
                }
                "for_in_statement" if node.child_by_field_name("kind").is_none() => {
                    if let Some(left) = node.child_by_field_name("left") {
                        self.loosen_places(left);
                    }
                }
                _ => {}
            }
            waiting.extend(children(node));
        }
    }

    fn loosen_places(&mut self, node: Node<'t>) {
        match self.place(node) {
            Some(path) => {
                self.drop_facts(&path);
                self.changed.push(path);
            }
            None => {
                for one in children(node) {
                    self.loosen_places(one.child_by_field_name("value").unwrap_or(one));
                }
            }
        }
    }

    /// The path of a name or a member of one, as `path` gives it.
    fn place(&self, node: Node<'t>) -> Option<String> {
        match node.kind() {
            "identifier" | "shorthand_property_identifier_pattern" => Some(match self.bound(self.text(node)) {
                Some(Bound::Local(local)) => format!("L{local}"),
                Some(Bound::Row(row)) => format!("N{row}"),
                None => format!("N{}", self.text(node)),
            }),
            "this" => self.this.last().map(|this| format!("T{this}")),
            "member_expression" => Some(format!("{}.{}", self.place(node.child_by_field_name("object")?)?, self.text(node.child_by_field_name("property")?))),
            _ => None,
        }
    }

    /// A block, or a statement in the place of one.
    fn nested(&mut self, node: Node<'t>) {
        self.scoped(|reader| {
            let statements = if node.kind() == "statement_block" { children(node) } else { vec![node] };
            reader.declare(&statements);
            reader.statements(statements);
        });
    }

    fn statement(&mut self, node: Node<'t>) {
        if self.depth > DEEPEST {
            return;
        }
        self.depth += 1;
        self.statement_at(node);
        self.depth -= 1;
    }

    fn condition(&mut self, node: Option<Node<'t>>) {
        if let Some(node) = node {
            self.keeping += 1;
            self.expr(node, Wanted::Nothing);
            self.keeping -= 1;
        }
    }

    fn statement_at(&mut self, node: Node<'t>) {
        let field = |name: &str| node.child_by_field_name(name);
        match node.kind() {
            "export_statement" => {
                for one in children(node).into_iter().filter(|one| one.kind() == "decorator") {
                    self.visit(one);
                }
                if let Some(declared) = field("declaration") {
                    self.statement(declared);
                } else if let Some(value) = field("value") {
                    let held = self.expr(value, Wanted::Nothing);
                    // The definition named default starts at the value or at that word.
                    let mut cursor = node.walk();
                    let at = node.children(&mut cursor).filter(|one| one.kind() == "default").map(|word| word.start_byte()).chain([value.start_byte()]).find_map(|at| self.symbol_at.get(&at));
                    let definition = at.map(|&index| self.nth[index]);
                    self.add("default".to_string(), Part::Variable { ty: None, value: Some(held), definition });
                }
            }
            "ambient_declaration" => {
                for one in children(node).into_iter().filter(|one| one.kind() != "statement_block") {
                    self.statement(one);
                }
            }
            "lexical_declaration" | "variable_declaration" | "using_declaration" => {
                for one in children(node).into_iter().filter(|one| one.kind() == "variable_declarator") {
                    if let Some(name) = one.child_by_field_name("name") {
                        self.declarator(name, one.child_by_field_name("type"), one.child_by_field_name("value"));
                    }
                }
            }
            "function_declaration" | "generator_function_declaration" | "function_signature" => self.function(node),
            "class_declaration" | "abstract_class_declaration" => {
                let Some(name) = field("name") else { return };
                self.class(node, self.row_of(self.text(name)), self.definition(name));
            }
            "interface_declaration" => {
                let Some(name) = field("name") else { return };
                let (row, outer, start) = (self.type_row(self.text(name)), self.outer(), self.types.len());
                let vars = self.generics(node, Some(&row));
                let faces = child(node, "extends_type_clause").map(children).unwrap_or_default().into_iter().map(|one| self.ty(one)).collect();
                let mut body = String::new();
                if let Some(node) = field("body") {
                    self.object_ty(node, &mut body);
                }
                self.types.truncate(start);
                self.rows.push(Row { name: row, part: Part::Interface { vars, faces, body }, outer });
            }
            "type_alias_declaration" => {
                let (Some(name), Some(value)) = (field("name"), field("value")) else { return };
                let (row, outer, start) = (self.type_row(self.text(name)), self.outer(), self.types.len());
                let vars = self.generics(node, Some(&row));
                let of = self.ty(value);
                self.types.truncate(start);
                self.rows.push(Row { name: row, part: Part::Alias { vars, of }, outer });
            }
            "enum_declaration" => {
                let Some(name) = field("name") else { return };
                let mut members = Vec::new();
                for one in field("body").map(children).unwrap_or_default() {
                    if let Some(value) = one.child_by_field_name("value") {
                        self.expr(value, Wanted::Nothing);
                    }
                    let name = one.child_by_field_name("name").unwrap_or(one);
                    let nth = self.property.and_then(|_| self.definition(name)).map(|nth| format!("#{nth}")).unwrap_or_default();
                    members.extend(self.key(name).map(|name| name + &nth));
                }
                self.add(self.row_of(self.text(name)), Part::Enum(members));
            }
            "internal_module" | "module" => {
                let Some(body) = field("body") else { return };
                let row = field("name").filter(|name| name.kind() == "identifier").map(|name| self.row_of(self.text(name)));
                if let Some(row) = &row {
                    self.add(row.clone(), Part::Space);
                }
                self.scoped(|reader| {
                    reader.space = row.map(|row| format!("{row}."));
                    let statements = children(body);
                    reader.declare(&statements);
                    reader.statements(statements);
                });
            }
            "import_alias" => {
                // import A = ns.A;
                if let [name, of] = children(node)[..] {
                    let mut ty = String::new();
                    self.type_name(self.text(of), &mut ty);
                    let mut value = None;
                    for name in self.text(of).split('.').map(str::trim) {
                        value = Some(match value {
                            None => self.named(name),
                            Some(of) => self.prop(of, name.to_string()),
                        });
                    }
                    if let Some(row) = self.row(self.text(name)) {
                        self.add(row.clone(), Part::Alias { vars: Vec::new(), of: ty });
                        self.add(row, Part::Variable { ty: None, value, definition: None });
                    }
                }
            }
            "expression_statement" => {
                if let Some(declared) = using(node) {
                    if let Some(name) = declared.child_by_field_name("left") {
                        self.declarator(name, None, declared.child_by_field_name("right"));
                    }
                    return;
                }
                for one in children(node) {
                    if one.kind() == "internal_module" {
                        self.statement(one);
                        continue;
                    }
                    if self.asserts(one) {
                        self.condition(Some(one));
                        self.asserted(one);
                    } else {
                        self.expr(one, Wanted::Nothing);
                    }
                }
            }
            "if_statement" => {
                let (condition, yes, no) = (field("condition"), field("consequence"), field("alternative").and_then(first));
                self.condition(condition);
                let one = self.under(yes.is_some_and(leaves), condition, true, |reader| yes.into_iter().for_each(|yes| reader.nested(yes)));
                let other = self.under(no.is_some_and(leaves), condition, false, |reader| no.into_iter().for_each(|no| reader.nested(no)));
                self.meet(vec![one, other]);
            }
            "while_statement" => {
                let condition = field("condition");
                self.loosen(node);
                self.condition(condition);
                self.repeated(condition, field("body"));
            }
            "do_statement" => {
                self.loosen(node);
                self.repeated(None, field("body"));
                self.condition(field("condition"));
            }
            "for_statement" => self.scoped(|reader| {
                if let Some(start) = field("initializer") {
                    reader.declare(&[start]);
                    reader.statement(start);
                }
                let condition = field("condition").filter(|condition| condition.is_named());
                [condition, field("increment"), field("body")].into_iter().flatten().for_each(|part| reader.loosen(part));
                reader.condition(condition);
                if let Some(step) = field("increment") {
                    reader.expr(step, Wanted::Nothing);
                }
                reader.repeated(condition, field("body"));
            }),
            "for_in_statement" => {
                let from = field("right").map_or(UNREAD, |right| self.expr(right, Wanted::Nothing));
                self.loosen(node);
                self.breaks.push(None);
                let way = self.way(false, |reader| reader.scoped(|reader| {
                    if let Some(left) = field("left") {
                        let mut each = if field("operator").is_some_and(|operator| operator.kind() == "of") { reader.put(Value::Each(from)) } else { reader.typed(STRING) };
                        if token(node, "await") {
                            each = reader.put(Value::Await(each));
                        }
                        if field("kind").is_some() {
                            reader.declare_pattern(left, token(node, "const"));
                            reader.take(left, each, None);
                        } else {
                            reader.take_assigned(left, each);
                        }
                    }
                    if let Some(body) = field("body") {
                        reader.nested(body);
                    }
                }));
                self.breaks.pop();
                way.changed.iter().for_each(|place| self.drop_facts(place));
            }
            "switch_statement" => {
                let value = field("value").and_then(first);
                self.condition(value);
                let cases = field("body").map(children).unwrap_or_default();
                self.scoped(|reader| {
                    let inner: Vec<Node> = cases.iter().flat_map(|case| case_statements(*case)).collect();
                    reader.declare(&inner);
                    // A case that does not leave goes on into the next.
                    let (mut labels, mut all): (Vec<Node>, Vec<Node>) = (Vec::new(), Vec::new());
                    let (mut ways, mut open): (Vec<Way>, Vec<String>) = (Vec::new(), Vec::new());
                    let (mut whole, mut fell) = (false, false);
                    reader.breaks.push(Some((reader.changed.len(), Vec::new())));
                    for case in cases {
                        if let Some(label) = case.child_by_field_name("value") {
                            reader.condition(Some(label));
                            all.push(label);
                            labels.push(label);
                        }
                        let statements = case_statements(case);
                        let last = statements.last().copied();
                        let (falls, breaks) = (!last.is_some_and(leaves), last.is_some_and(breaks_off));
                        whole |= case.kind() != "switch_case";
                        if let Some(Some((from, _))) = reader.breaks.last_mut() {
                            *from = reader.changed.len();
                        }
                        let way = reader.way(!breaks, |reader| {
                            for place in &open {
                                reader.drop_facts(place);
                                reader.changed.push(place.clone());
                            }
                            match value {
                                Some(value) if case.kind() == "switch_case" => reader.matches(value, &labels, true),
                                Some(value) => reader.matches(value, &all, false),
                                None => {}
                            }
                            reader.statements(statements);
                        });
                        // That one is where the way ends.
                        if breaks && let Some(Some((_, past))) = reader.breaks.last_mut() {
                            past.pop();
                        }
                        open = if falls { way.changed.clone() } else { Vec::new() };
                        if !falls {
                            labels.clear();
                        }
                        ways.push(way);
                        fell = falls;
                    }
                    let past = reader.breaks.pop().flatten().map_or(Vec::new(), |(_, past)| past);
                    // The last case comes to the end by itself.
                    if let Some(last) = ways.last_mut().filter(|_| fell) {
                        last.leaves = false;
                    }
                    if !whole {
                        ways.push(reader.way(false, |reader| value.into_iter().for_each(|value| reader.matches(value, &all, false))));
                    }
                    reader.meet(ways);
                    past.iter().flatten().for_each(|place| reader.drop_facts(place));
                });
            }
            "try_statement" => {
                let body = field("body");
                let from = self.changed.len();
                let mut ways = vec![self.way(body.is_some_and(leaves), |reader| body.into_iter().for_each(|body| reader.nested(body)))];
                if let Some(handler) = field("handler") {
                    let body = handler.child_by_field_name("body");
                    let tried = ways[0].changed.clone();
                    ways.push(self.way(body.is_some_and(leaves), |reader| {
                        // It may start after any statement of what is tried.
                        for place in tried {
                            reader.drop_facts(&place);
                            reader.changed.push(place);
                        }
                        reader.scoped(|reader| {
                            if let Some(name) = handler.child_by_field_name("parameter") {
                                let ty = reader.annotation(handler.child_by_field_name("type"));
                                reader.declare_pattern(name, true);
                                let from = reader.typed(ANY);
                                reader.take(name, from, ty);
                            }
                            body.into_iter().for_each(|body| reader.nested(body));
                        });
                    }));
                }
                if let Some(body) = field("finalizer").and_then(|last| last.child_by_field_name("body").or_else(|| first(last))) {
                    let before = self.changed[from..].to_vec();
                    let last = self.way(false, |reader| {
                        before.iter().for_each(|place| reader.drop_facts(place));
                        reader.nested(body);
                    });
                    self.meet(ways);
                    last.changed.iter().for_each(|place| self.drop_facts(place));
                } else {
                    self.meet(ways);
                }
            }
            "return_statement" => {
                let wanted = self.inside.last().cloned().unwrap_or(Wanted::Nothing);
                let value = match first(node) {
                    Some(value) => self.result(value, wanted),
                    None => self.typed(UNDEFINED),
                };
                if let Some(returns) = self.returns.last_mut()
                    && self.generators.last() == Some(&false)
                {
                    returns.push(value);
                }
            }
            "statement_block" => self.nested(node),
            "labeled_statement" => {
                let from = self.changed.len();
                if let Some(body) = field("body") {
                    self.nested(body);
                }
                // A `break` with the label may leave it anywhere.
                for place in self.changed[from..].to_vec() {
                    self.drop_facts(&place);
                }
            }
            "break_statement" => {
                if first(node).is_none()
                    && let Some(Some((from, past))) = self.breaks.last_mut()
                {
                    past.push(self.changed[*from..].to_vec());
                }
            }
            "import_statement" | "empty_statement" | "continue_statement" | "debugger_statement" => {}
            "with_statement" | "throw_statement" => self.visit(node),
            _ => drop(self.expr(node, Wanted::Nothing)),
        }
    }

    fn type_row(&self, name: &str) -> String {
        match self.types.iter().rev().find(|(of, _)| *of == name) {
            Some((_, TypeName::Row(row))) => row.clone(),
            _ => self.row(name).unwrap_or_else(|| name.to_string()),
        }
    }

    fn outer(&self) -> Vec<usize> {
        self.types.iter().filter_map(|(_, to)| if let TypeName::Var(var) = to { Some(*var) } else { None }).collect()
    }

    fn add(&mut self, name: String, part: Part) {
        let outer = self.outer();
        self.rows.push(Row { name, part, outer });
    }

    fn declarator(&mut self, name: Node<'t>, ty: Option<Node<'t>>, value: Option<Node<'t>>) {
        let ty = self.annotation(ty);
        let value = value.map(|value| self.expr(value, ty.clone().map_or(Wanted::Nothing, Wanted::Type)));
        if name.kind() != "identifier" {
            let from = match ty {
                Some(ty) => self.typed(ty),
                None => value.unwrap_or(UNREAD),
            };
            return self.take(name, from, None);
        }
        let empty = value.is_none_or(|value| matches!(&self.values[value], Value::Typed(ty) if ty == UNDEFINED));
        match self.bound(self.text(name)).cloned() {
            Some(Bound::Local(local)) => {
                let definition = self.held(value).and_then(|_| self.definition(name));
                if let Some(value) = value.filter(|value| !self.locals[local].constant && ty.as_deref().is_some_and(alternatives) && self.tells(*value)) {
                    self.facts.push((format!("L{local}"), Guard::Given(value)));
                }
                let known = &mut self.locals[local];
                known.ty = known.ty.take().or(ty);
                known.value = known.value.or(value.filter(|_| !empty));
                known.definition = known.definition.or(definition);
            }
            Some(Bound::Row(row)) => {
                let definition = self.held(value).and_then(|_| self.definition(name));
                let mut value = value;
                if empty && ty.is_none() {
                    // Its value is what the walk finds it assigned.
                    self.locals.push(Local::default());
                    self.given.insert(row.clone(), self.locals.len() - 1);
                    value = Some(self.put(Value::Local(self.locals.len() - 1)));
                }
                self.add(row, Part::Variable { ty, value, definition });
            }
            None => {}
        }
    }

    /// A value that is a function or class written there.
    fn held(&self, value: Option<Id>) -> Option<Id> {
        value.filter(|value| matches!(self.values[*value], Value::Func(_) | Value::Class(_)))
    }

    fn function(&mut self, node: Node<'t>) {
        let Some(name) = node.child_by_field_name("name") else { return };
        let (bound, definition, body) = (self.bound(self.text(name)).cloned(), self.definition(name), node.kind() != "function_signature");
        match bound {
            Some(Bound::Row(row)) => {
                let outer = self.outer();
                let sig = self.function_sig(node, None, 0);
                let mut same = self.rows.iter_mut().filter(|one| one.name == row).filter_map(|one| if let Part::Function { sig, body, .. } = &mut one.part { Some((sig, *body)) } else { None });
                let sig = (!body || !same.any(|(_, body)| !body)).then_some(sig);
                self.rows.push(Row { name: row, part: Part::Function { sig, body, definition }, outer });
            }
            Some(Bound::Local(local)) => {
                let id = self.put(Value::Unread);
                let sig = self.function_sig(node, Some(id), 0);
                self.values[id] = Value::Func(Box::new(Func { sig, wanted: Wanted::Nothing, named: None }));
                let known = &mut self.locals[local];
                known.value = known.value.or(Some(id));
                known.definition = known.definition.or(definition);
            }
            None => drop(self.function_sig(node, None, 0)),
        }
    }

    /// Reads a function with its body. `of` is the value it is, for parameters without written types; `this` what its `this` is (`thises`).
    fn function_sig(&mut self, node: Node<'t>, of: Option<Id>, this: usize) -> Sig {
        let types = self.types.len();
        let vars = self.generics(node, None);
        let mut names = Vec::new();
        let mut params = self.params(node, &mut names);
        let written = node.child_by_field_name("return_type").map(|ty| self.returned(ty, &names));
        let (arrow, marks) = (node.kind() == "arrow_function", marks(node));
        let (space, kept, keeping) = (self.space.take(), std::mem::take(&mut self.kept), std::mem::take(&mut self.keeping));
        // A check outside still holds inside for names that are not assigned again.
        let facts = std::mem::take(&mut self.facts);
        self.facts = facts.iter().filter(|(path, _)| self.steady(path)).cloned().collect();
        let (void, breaks, changed) = (std::mem::take(&mut self.void), std::mem::take(&mut self.breaks), self.changed.len());
        self.scopes.push(HashMap::new());
        let mut at = 0;
        if let Some(one) = node.child_by_field_name("parameter") {
            self.param(one, None, of, 0, &mut params);
        }
        let list = node.child_by_field_name("parameters").map(children).unwrap_or_default();
        if !arrow {
            // `this: T` comes first. Default values may read it.
            let own = list.first().filter(|one| Self::pattern(**one).is_some_and(|(pattern, _)| pattern.kind() == "this")).and_then(|one| self.annotation(one.child_by_field_name("type")));
            let this = match own {
                Some(ty) => {
                    self.thises.push(This::Typed(ty));
                    self.thises.len() - 1
                }
                None => this,
            };
            self.this.push(this);
        }
        for one in list {
            let Some((pattern, typescript)) = Self::pattern(one).filter(|(pattern, _)| pattern.kind() != "this") else { continue };
            for decorator in children(one).into_iter().filter(|one| one.kind() == "decorator") {
                self.visit(decorator);
            }
            self.param(pattern, one.child_by_field_name("value").filter(|_| typescript), of, at, &mut params);
            at += 1;
        }
        self.returns.push(Vec::new());
        let outer_only = std::mem::take(&mut self.only);
        let generator = marks.star || node.kind().starts_with("generator");
        self.generators.push(generator);
        let wanted = match (&written, of) {
            (_, _) if generator => Wanted::Nothing,
            (Some(Returns::Written(ty)), _) if marks.asynchronous => Wanted::Type(format!("Awaited<{ty}>")),
            (Some(Returns::Written(ty)), _) => Wanted::Type(ty.clone()),
            (None, Some(of)) => Wanted::ReturnOf(of),
            _ => Wanted::Nothing,
        };
        self.inside.push(wanted.clone());
        if written.is_none() && !generator && !marks.asynchronous {
            self.only = node.child_by_field_name("body").and_then(only_result).map(|result| Only { result: result.id(), yes: Vec::new(), no: Vec::new() });
        }
        match node.child_by_field_name("body") {
            Some(body) if body.kind() == "statement_block" => {
                let statements = children(body);
                self.declare(&statements);
                self.statements(statements);
            }
            Some(body) => {
                let value = self.result(body, wanted);
                self.returns.last_mut().expect("this function's").push(value);
            }
            None => {}
        }
        self.inside.pop();
        self.generators.pop();
        let values = self.returns.pop().unwrap_or_default();
        let only = std::mem::replace(&mut self.only, outer_only).filter(|only| values.len() == 1 && !only.yes.is_empty() && !only.no.is_empty());
        let tells = only.map(|only| self.told(node, only)).unwrap_or_default();
        if !arrow {
            self.this.pop();
        }
        self.scopes.pop();
        (self.facts, self.void, self.breaks) = (facts, void, breaks);
        self.changed.truncate(changed);
        (self.space, self.kept, self.keeping) = (space, kept, keeping);
        self.types.truncate(types);
        let flags = match (marks.asynchronous, generator) {
            (true, true) => "ag",
            (true, false) => "a",
            (false, true) => "g",
            (false, false) => "",
        };
        let returns = match written {
            Some(written) => written,
            None if node.child_by_field_name("body").is_none() => Returns::Unknown,
            None => Returns::Values(flags, values, tells),
        };
        Sig { vars, params, returns }
    }

    /// The value of what a function returns. Of its only result, also what it says when it is true and when it is false.
    fn result(&mut self, node: Node<'t>, wanted: Wanted) -> Id {
        if self.only.as_ref().is_none_or(|only| only.result != node.id()) {
            return self.expr(node, wanted);
        }
        self.keeping += 1;
        let value = self.expr(node, wanted);
        self.keeping -= 1;
        let mut said = [true, false].map(|holds| {
            let from = self.facts.len();
            self.truths = true;
            self.assume(Some(node), holds);
            self.truths = false;
            self.facts.split_off(from)
        });
        if let Some(only) = &mut self.only {
            (only.yes, only.no) = (std::mem::take(&mut said[0]), std::mem::take(&mut said[1]));
        }
        value
    }

    /// The parameters the only result of a function says something of.
    fn told(&mut self, node: Node<'t>, only: Only) -> Vec<(usize, Id, Id)> {
        let list = match node.child_by_field_name("parameter") {
            Some(one) => vec![one],
            None => node.child_by_field_name("parameters").map(children).unwrap_or_default(),
        };
        let names = list.into_iter().filter_map(|one| Self::pattern(one).map(|(pattern, _)| pattern)).filter(|pattern| pattern.kind() != "this");
        let mut tells = Vec::new();
        for (at, name) in names.enumerate().filter(|(_, pattern)| pattern.kind() == "identifier") {
            let Some(Bound::Local(local)) = self.bound(self.text(name)).cloned() else { continue };
            let path = format!("L{local}");
            let [yes, no] = [&only.yes, &only.no].map(|facts| facts.iter().filter(|(of, _)| *of == path).map(|(_, guard)| guard.clone()).collect::<Vec<Guard>>());
            if yes.is_empty() || no.is_empty() || weight(&[yes.clone(), no.clone()]) > MOST_CHECKS || !self.locals[local].assigned.is_empty() {
                continue;
            }
            let of = self.put(Value::Local(local));
            tells.push((at, self.put(Value::Checked(of, yes)), self.put(Value::Checked(of, no))));
        }
        tells
    }

    fn param(&mut self, pattern: Node<'t>, default: Option<Node<'t>>, of: Option<Id>, at: usize, params: &mut [Param]) {
        let ty = params.get(at).and_then(|param| param.ty.clone());
        let (pattern, default) = match pattern.kind() {
            "assignment_pattern" => (pattern.child_by_field_name("left").unwrap_or(pattern), pattern.child_by_field_name("right")),
            _ => (pattern, default),
        };
        let given = of.filter(|_| ty.is_none()).map(|of| self.put(Value::Param(of, at)));
        let wanted = ty.clone().map(Wanted::Type).or(given.map(Wanted::Like)).unwrap_or(Wanted::Nothing);
        let default = default.map(|value| self.expr(value, wanted));
        if let Some(param) = params.get_mut(at) {
            param.default = default;
        }
        let pattern = if pattern.kind() == "rest_pattern" { first(pattern).unwrap_or(pattern) } else { pattern };
        self.declare_pattern(pattern, true);
        let from = match (ty, given, default) {
            (Some(ty), ..) => self.typed(ty),
            (None, Some(given), Some(default)) => self.put(Value::Or(given, default)),
            (None, given, default) => given.or(default).unwrap_or(UNREAD),
        };
        self.take(pattern, from, None);
    }

    // --- classes ---

    fn class(&mut self, node: Node<'t>, row: String, definition: Option<usize>) {
        let (outer, types) = (self.outer(), self.types.len());
        let vars = self.generics(node, Some(&row));
        let (mut base, mut faces) = (None, Vec::new());
        for one in children(node) {
            match one.kind() {
                "decorator" => self.visit(one),
                "class_heritage" => {
                    for clause in children(one) {
                        match clause.kind() {
                            "extends_clause" => base = clause.child_by_field_name("value").map(|value| self.base(value, clause.child_by_field_name("type_arguments"))),
                            "implements_clause" => faces.extend(children(clause).into_iter().map(|one| self.ty(one)).collect::<Vec<_>>()),
                            // The JavaScript grammar has the expression right here.
                            _ => base = Some(self.base(clause, None)),
                        }
                    }
                }
                _ => {}
            }
        }
        self.thises.extend([This::Class(row.clone(), false), This::Class(row.clone(), true)]);
        let this = |fixed: bool, count: usize| count - 2 + usize::from(fixed);
        let count = self.thises.len();
        let space = self.space.take();
        let mut members: Vec<Member> = Vec::new();
        // Fields declared with a name alone, and what the constructor gives them.
        let (mut bare, mut made) = (Vec::new(), HashMap::new());
        for one in node.child_by_field_name("body").map(children).unwrap_or_default() {
            let Marks { fixed, optional, get, set, .. } = marks(one);
            let named = one.child_by_field_name("name").or_else(|| one.child_by_field_name("property"));
            let name = named.and_then(|name| self.key(name));
            if let Some(name) = named.filter(|name| name.kind() == "computed_property_name") {
                self.visit(name);
            }
            let definition = named.and_then(|name| self.definition(name));
            match one.kind() {
                "method_definition" => {
                    let constructs = name.as_deref() == Some("constructor");
                    let around = constructs.then(|| (self.making.replace((this(false, count), self.returns.len() + 1, self.scopes.len() + 1)), std::mem::take(&mut self.made)));
                    let sig = self.function_sig(one, None, this(fixed, count));
                    if let Some((making, outer)) = around {
                        self.making = making;
                        made = std::mem::replace(&mut self.made, outer);
                        members.extend(self.properties(one, &sig));
                    }
                    let Some(name) = name else { continue };
                    let same = |known: &&Member| known.name == name && known.fixed == fixed;
                    let what = match (get, set) {
                        (true, _) => What::Get(sig),
                        // What a setter alone takes is what reading the property gives.
                        (_, true) => match sig.params.into_iter().next().and_then(|param| param.ty) {
                            Some(ty) if !members.iter().any(|known| same(&known)) => What::Typed(ty),
                            _ => continue,
                        },
                        _ if members.iter().any(|known| same(&known) && matches!(known.what, What::Method(Sig { returns: Returns::Written(_) | Returns::Unknown | Returns::Narrows(..), .. }))) => What::Body,
                        _ => What::Method(sig),
                    };
                    let definition = definition.filter(|_| self.property.is_some() || !get && !set);
                    members.push(Member { fixed, optional, name, what, definition });
                }
                "method_signature" | "abstract_method_signature" => {
                    let sig = self.sig(one);
                    let Some(name) = name.filter(|_| !set) else { continue };
                    let what = if get { What::Get(sig) } else { What::Method(sig) };
                    members.push(Member { fixed, optional, name, what, definition: definition.filter(|_| self.property.is_some() || !get) });
                }
                "public_field_definition" | "field_definition" => {
                    for decorator in children(one).into_iter().filter(|one| one.kind() == "decorator") {
                        self.visit(decorator);
                    }
                    let ty = self.annotation(one.child_by_field_name("type"));
                    self.this.push(this(fixed, count));
                    self.inside.push(Wanted::Nothing);
                    let value = one.child_by_field_name("value").map(|value| self.expr(value, ty.clone().map_or(Wanted::Nothing, Wanted::Type)));
                    self.inside.pop();
                    self.this.pop();
                    let Some(name) = name else { continue };
                    let definition = definition.filter(|_| self.property.is_some() || self.held(value).is_some());
                    let what = match (ty, value) {
                        (Some(ty), _) => What::Typed(ty),
                        (None, Some(value)) => What::Value(value),
                        (None, None) => {
                            bare.push(members.len());
                            What::Typed(ANY.to_string())
                        }
                    };
                    members.push(Member { fixed, optional, name, what, definition });
                }
                "class_static_block" => {
                    self.this.push(this(true, count));
                    self.inside.push(Wanted::Nothing);
                    if let Some(body) = one.child_by_field_name("body") {
                        self.nested(body);
                    }
                    self.inside.pop();
                    self.this.pop();
                }
                "index_signature" => {
                    let mut ty = String::new();
                    self.write_first(one.child_by_field_name("type"), &mut ty);
                    let numbers = one.child_by_field_name("index_type").is_some_and(|key| self.text(key) == "number");
                    let name = if numbers { "[#]" } else { "[]" };
                    members.push(Member { fixed, optional, name: name.to_string(), what: What::Typed(ty), definition: None });
                }
                "decorator" => self.visit(one),
                _ => {}
            }
        }
        for at in bare {
            if let Some(mut values) = made.remove(&members[at].name).filter(|_| !members[at].fixed) {
                let value = if values.len() == 1 { values.remove(0) } else { self.put(Value::Either(values)) };
                members[at].what = What::Value(value);
            }
        }
        self.space = space;
        self.types.truncate(types);
        self.rows.push(Row { name: row, part: Part::Class { vars, base, faces, members, definition }, outer });
    }

    fn base(&mut self, value: Node<'t>, given: Option<Node<'t>>) -> Base {
        let names = if matches!(value.kind(), "identifier" | "member_expression") { self.queried(value) } else { Vec::new() };
        if let Some(name) = names.first().filter(|name| **name != "this" && !matches!(self.bound(name), Some(Bound::Local(_)))) {
            let mut out = self.row_of(name);
            if self.whole.contains(name)
                && let Some(member) = names.get(1)
            {
                self.out.through.insert((name.to_string(), member.to_string()));
            }
            for part in &names[1..] {
                write!(out, ".{part}").expect("a String");
            }
            match given {
                Some(given) => self.list(children(given), "<", '>', &mut out),
                None => out.push(';'),
            }
            return Base::Type(out);
        }
        Base::Value(self.expr(value, Wanted::Nothing))
    }

    /// Properties a constructor declares in its parameters.
    fn properties(&mut self, node: Node<'t>, sig: &Sig) -> Vec<Member> {
        let mut found = Vec::new();
        let params = node.child_by_field_name("parameters").map(children).unwrap_or_default();
        let params = params.into_iter().filter(|one| Self::pattern(*one).is_some_and(|(pattern, _)| pattern.kind() != "this"));
        for (one, param) in params.zip(&sig.params) {
            if child(one, "accessibility_modifier").is_none() && child(one, "override_modifier").is_none() && !token(one, "readonly") {
                continue;
            }
            let Some(name) = one.child_by_field_name("pattern").filter(|name| name.kind() == "identifier") else { continue };
            let what = match (&param.ty, param.default) {
                (Some(ty), _) => What::Typed(ty.clone()),
                (None, Some(value)) => What::Value(value),
                (None, None) => What::Typed(ANY.to_string()),
            };
            found.push(Member { fixed: false, optional: one.kind() == "optional_parameter", name: self.text(name).to_string(), what, definition: self.definition(name).filter(|_| self.property.is_some()) });
        }
        found
    }

    // --- values ---

    /// Reads the code below a node that has no value of its own.
    fn visit(&mut self, node: Node<'t>) {
        for one in children(node) {
            self.expr(one, Wanted::Nothing);
        }
    }

    fn expr(&mut self, node: Node<'t>, wanted: Wanted) -> Id {
        if self.depth > DEEPEST {
            return UNREAD;
        }
        self.depth += 1;
        let id = self.within(&around(node), node, wanted);
        self.depth -= 1;
        id
    }

    /// The value of an expression within what the grammar took for a part of it (`around`).
    fn within(&mut self, around: &[Node<'t>], node: Node<'t>, wanted: Wanted) -> Id {
        let Some((part, rest)) = around.split_first() else {
            let id = self.expr_at(node, wanted);
            if self.keeping > 0 {
                self.kept.insert(node.id(), id);
            }
            return id;
        };
        match (part.kind(), operator(*part), part.child_by_field_name("left")) {
            ("await_expression", ..) => {
                let of = self.within(rest, node, Wanted::Nothing);
                self.put(Value::Await(of))
            }
            (_, "&&" | "||" | "??", Some(left)) => self.logical(operator(*part), left, wanted.clone(), |reader| reader.within(rest, node, wanted)),
            (_, operator, Some(left)) => {
                let (one, other) = (self.expr(left, Wanted::Nothing), self.within(rest, node, Wanted::Nothing));
                self.binary(operator, one, other)
            }
            _ => {
                self.within(rest, node, Wanted::Nothing);
                self.unary(*part)
            }
        }
    }

    /// `left && right`, `||` or `??`. The right side is read as what the left one says.
    fn logical(&mut self, operator: &str, left: Node<'t>, wanted: Wanted, right: impl FnOnce(&mut Self) -> Id) -> Id {
        self.keeping += 1;
        let one = self.expr(left, if operator == "&&" { Wanted::Nothing } else { wanted });
        self.keeping -= 1;
        let mut other = UNREAD;
        let condition = Some(left).filter(|_| operator != "??");
        let way = self.under(false, condition, operator == "&&", |reader| other = right(reader));
        if !way.changed.is_empty() {
            let beside = self.under(false, condition, operator != "&&", |_| {});
            self.meet(vec![way, beside]);
        }
        self.put(if operator == "&&" { Value::And(one, other) } else { Value::Or(one, other) })
    }

    fn expr_at(&mut self, node: Node<'t>, wanted: Wanted) -> Id {
        let field = |name: &str| node.child_by_field_name(name);
        match node.kind() {
            "identifier" | "shorthand_property_identifier" => {
                let id = self.named(self.text(node));
                self.checked(id)
            }
            "undefined" | "null" => self.typed(UNDEFINED),
            "true" => self.typed("!t"),
            "false" => self.typed("!f"),
            "number" => {
                let text = self.text(node);
                self.typed(if text.len() < 20 && !text.ends_with('n') { format!("#{text};") } else { NUMBER.to_string() })
            }
            "string" => {
                let text = self.text(node);
                let mut out = String::new();
                Self::quoted(text.get(1..text.len().max(2) - 1).unwrap_or(""), &mut out);
                self.typed(out)
            }
            "template_string" => {
                self.visit(node);
                self.typed(STRING)
            }
            "regex" => self.typed("RegExp;"),
            "this" => {
                let this = self.this.last().copied().unwrap_or(0);
                let id = match &self.thises[this] {
                    This::Unread => return UNREAD,
                    This::Typed(ty) => Value::Typed(ty.clone()),
                    _ => Value::This(this),
                };
                let id = self.put(id);
                self.checked(id)
            }
            "super" => match self.this.last().copied().filter(|this| matches!(self.thises[*this], This::Class(..))) {
                Some(this) => self.put(Value::Super(this)),
                None => UNREAD,
            },
            "parenthesized_expression" => first(node).map_or(UNREAD, |inner| self.expr(inner, wanted)),
            "non_null_expression" => misread(node).1.map_or(UNREAD, |inner| self.expr(inner, wanted)),
            "member_expression" => {
                let (Some(object), Some(name)) = (field("object"), field("property")) else { return UNREAD };
                let of = self.expr(object, Wanted::Nothing);
                self.property_at(name, || Of::Value(of));
                let id = self.prop(of, self.text(name).to_string());
                self.checked(id)
            }
            "subscript_expression" => {
                let (Some(object), Some(index)) = (field("object"), field("index")) else { return UNREAD };
                let of = self.expr(object, Wanted::Nothing);
                if index.kind() == "string"
                    && let Some(name) = self.key(index)
                {
                    self.property_at(index, || Of::Value(of));
                    let id = self.prop(of, name);
                    return self.checked(id);
                }
                let at = self.expr(index, Wanted::Nothing);
                self.put(Value::Index(of, at))
            }
            "call_expression" => self.call(node, false),
            "new_expression" => self.call(node, true),
            "yield_expression" => {
                let of = first(node).map_or(UNREAD, |inner| self.expr(inner, Wanted::Nothing));
                let each = if token(node, "*") { self.put(Value::Each(of)) } else { of };
                if self.generators.last() == Some(&true)
                    && let Some(yields) = self.returns.last_mut()
                {
                    yields.push(each);
                }
                UNREAD
            }
            "await_expression" => {
                let of = first(node).map_or(UNREAD, |inner| self.expr(inner, Wanted::Nothing));
                self.put(Value::Await(of))
            }
            "as_expression" | "satisfies_expression" => {
                let parts = children(node);
                let ty = parts.get(1).map(|ty| self.ty(*ty));
                let Some(&inner) = parts.first() else { return UNREAD };
                // `as const` has no type node.
                let of = self.expr(inner, ty.clone().map_or(wanted, Wanted::Type));
                match ty {
                    Some(ty) if node.kind() == "as_expression" => self.cast(of, ty),
                    None if matches!(self.values[of], Value::List(_)) => self.put(Value::Fixed(of)),
                    _ => of,
                }
            }
            "type_assertion" => {
                let parts = children(node);
                let ty = parts.first().and_then(|given| first(*given)).map(|ty| self.ty(ty));
                let of = parts.last().map_or(UNREAD, |inner| self.expr(*inner, ty.clone().map_or(Wanted::Nothing, Wanted::Type)));
                ty.map_or(UNREAD, |ty| self.cast(of, ty))
            }
            "ternary_expression" => {
                let condition = field("condition");
                self.condition(condition);
                let (mut values, mut ways) = (Vec::new(), Vec::new());
                for (part, holds) in [("consequence", true), ("alternative", false)] {
                    let Some(part) = field(part) else { continue };
                    let wanted = wanted.clone();
                    ways.push(self.under(false, condition, holds, |reader| values.push(reader.expr(part, wanted))));
                }
                self.meet(ways);
                self.put(Value::Either(values))
            }
            "binary_expression" => {
                if let Some((callee, template)) = tagged(node) {
                    let callee = self.expr(callee, Wanted::Nothing);
                    self.visit(template);
                    let call = self.put(Value::Call(Box::new(Made { callee, new: false, types: Vec::new(), given: Some(vec![(true, UNREAD)]) })));
                    // T is not read, so what it gives stays what the grammar says.
                    let id = self.binary("<", UNREAD, UNREAD);
                    self.casts.insert(id, call);
                    return id;
                }
                let (Some(left), Some(right)) = (field("left"), field("right")) else { return UNREAD };
                let operator = operator(node);
                match operator {
                    "&&" | "||" | "??" => self.logical(operator, left, wanted.clone(), |reader| reader.expr(right, wanted)),
                    _ => {
                        let (one, other) = (self.expr(left, Wanted::Nothing), self.expr(right, Wanted::Nothing));
                        self.binary(operator, one, other)
                    }
                }
            }
            "unary_expression" => {
                self.visit(node);
                self.unary(node)
            }
            "update_expression" => {
                self.visit(node);
                self.typed(NUMBER)
            }
            "assignment_expression" => {
                let (Some(left), Some(right)) = (field("left"), field("right")) else { return UNREAD };
                if matches!(left.kind(), "object_pattern" | "array_pattern") {
                    let value = self.expr(right, Wanted::Nothing);
                    self.take_assigned(left, value);
                    return value;
                }
                let into = self.expr(left, Wanted::Nothing);
                let value = self.expr(right, Wanted::Like(self.bare(into)));
                match left.kind() {
                    "identifier" => self.assign(self.text(left), value),
                    "member_expression" => self.assign_field(left, value),
                    _ => {}
                }
                self.give(into, Some(value));
                value
            }
            "augmented_assignment_expression" => {
                let (Some(left), Some(right)) = (field("left"), field("right")) else { return UNREAD };
                let into = self.expr(left, Wanted::Nothing);
                let value = self.expr(right, Wanted::Like(self.bare(into)));
                let operator = operator(node);
                if matches!(operator, "??=" | "||=") {
                    self.assign(self.text(left), value);
                    let either = self.put(Value::Or(into, value));
                    self.give(into, Some(either));
                    return either;
                }
                self.give(into, None);
                match operator {
                    "&&=" => value,
                    "+=" => self.binary("+", into, value),
                    _ => self.typed(NUMBER),
                }
            }
            "sequence_expression" => children(node).into_iter().fold(UNREAD, |_, one| self.expr(one, Wanted::Nothing)),
            "arrow_function" | "function_expression" | "generator_function" => self.func(node, wanted, 0),
            "class" => {
                let named = field("name");
                let row = self.inner(named.map_or("class", |name| self.text(name)));
                let types = self.types.len();
                self.scopes.push(HashMap::new());
                if let Some(name) = named.map(|name| self.text(name)) {
                    self.bind(name, Bound::Row(row.clone()));
                    self.types.push((name, TypeName::Row(row.clone())));
                }
                self.class(node, row.clone(), named.and_then(|name| self.definition(name)));
                self.types.truncate(types);
                self.scopes.pop();
                self.put(Value::Class(row))
            }
            "object" => self.object(node, wanted),
            "array" => {
                let mut values = Vec::new();
                for (at, one) in children(node).into_iter().enumerate() {
                    if one.kind() == "spread_element" {
                        values.push((true, first(one).map_or(UNREAD, |inner| self.expr(inner, Wanted::Nothing))));
                        continue;
                    }
                    let wanted = match &wanted {
                        Wanted::Nothing => Wanted::Nothing,
                        wanted => Wanted::Element(at, Box::new(wanted.clone())),
                    };
                    values.push((false, self.expr(one, wanted)));
                }
                self.put(Value::List(values))
            }
            "jsx_element" | "jsx_self_closing_element" | "jsx_fragment" => {
                self.element(node);
                self.typed("JSX.Element;")
            }
            "instantiation_expression" => field("function").or_else(|| first(node)).map_or(UNREAD, |of| self.expr(of, wanted)),
            "type_annotation" | "type_arguments" | "type_parameters" | "import" | "meta_property" | "property_identifier" | "jsx_text" | "string_fragment" | "escape_sequence" => UNREAD,
            // Code where a value is expected.
            "statement_block" | "expression_statement" | "lexical_declaration" | "variable_declaration" | "return_statement" | "if_statement" | "class_declaration" | "function_declaration" => {
                self.nested(node);
                UNREAD
            }
            _ => {
                self.visit(node);
                UNREAD
            }
        }
    }

    fn prop(&mut self, of: Id, name: String) -> Id {
        let value = match &self.values[of] {
            Value::Local(local) => self.locals[*local].value.unwrap_or(of),
            _ => of,
        };
        match &self.values[value] {
            Value::Free(space) if value == of && self.whole.contains(space.as_str()) => drop(self.out.through.insert((space.clone(), name.clone()))),
            // (await import('./m')).f, const m = await import('./m'); m.f
            Value::Await(inner) => {
                if let Value::Module(spec) = &self.values[*inner] {
                    self.out.placed.insert((spec.clone(), name.clone()));
                }
            }
            _ => {}
        }
        self.put(Value::Prop(of, name))
    }

    fn func(&mut self, node: Node<'t>, wanted: Wanted, this: usize) -> Id {
        let id = self.put(Value::Unread);
        let named = node.child_by_field_name("name").filter(|_| node.kind() != "method_definition");
        // Its parameters ask what it is written for while its body is read.
        self.values[id] = Value::Func(Box::new(Func { sig: Sig::default(), wanted, named: named.and_then(|name| Some((self.text(name).to_string(), self.definition(name)?))) }));
        self.scopes.push(HashMap::new());
        if let Some(name) = named {
            self.local(self.text(name), Local { value: Some(id), constant: true, ..Local::default() });
        }
        let read = self.function_sig(node, Some(id), this);
        self.scopes.pop();
        if let Value::Func(func) = &mut self.values[id] {
            func.sig = read;
        }
        id
    }

    fn object(&mut self, node: Node<'t>, wanted: Wanted) -> Id {
        let id = self.put(Value::Unread);
        self.thises.push(This::Object(id));
        let this = self.thises.len() - 1;
        let mut members = Vec::new();
        let inner = |name: &Option<String>| match (name, &wanted) {
            (Some(name), Wanted::Argument(..) | Wanted::Member(..) | Wanted::Element(..) | Wanted::ReturnOf(_) | Wanted::Type(_) | Wanted::Like(_) | Wanted::Attribute(..)) => Wanted::Member(name.clone(), Box::new(wanted.clone())),
            _ => Wanted::Nothing,
        };
        for one in children(node) {
            match one.kind() {
                "pair" => {
                    let (Some(key), Some(value)) = (one.child_by_field_name("key"), one.child_by_field_name("value")) else { continue };
                    let name = self.key(key);
                    if key.kind() == "computed_property_name" {
                        self.visit(key);
                    }
                    let held = match value.kind() {
                        "function_expression" | "generator_function" => self.func(value, inner(&name), this),
                        _ => self.expr(value, inner(&name)),
                    };
                    self.property_at(key, || Of::Literal(wanted.clone()));
                    let definition = self.definition(key).filter(|_| self.property.is_some() || self.held(Some(held)).is_some());
                    members.extend(name.map(|name| Held { how: '=', name, value: held, definition }));
                }
                "shorthand_property_identifier" => {
                    let value = self.expr(one, Wanted::Nothing);
                    self.property_at(one, || Of::Literal(wanted.clone()));
                    members.push(Held { how: '~', name: self.text(one).to_string(), value, definition: self.definition(one) });
                }
                "method_definition" => {
                    let Some(key) = one.child_by_field_name("name") else { continue };
                    let (name, marks) = (self.key(key), marks(one));
                    if key.kind() == "computed_property_name" {
                        self.visit(key);
                    }
                    self.property_at(key, || Of::Literal(wanted.clone()));
                    let value = self.func(one, inner(&name), this);
                    if !marks.set {
                        let definition = self.definition(key).filter(|_| self.property.is_some() || !marks.get);
                        members.extend(name.map(|name| Held { how: if marks.get { '&' } else { '=' }, name, value, definition }));
                    }
                }
                "spread_element" => {
                    let value = first(one).map_or(UNREAD, |inner| self.expr(inner, Wanted::Nothing));
                    members.push(Held { how: '*', name: String::new(), value, definition: None });
                }
                _ => {}
            }
        }
        self.values[id] = Value::Object(members);
        id
    }

    fn binary(&mut self, operator: &str, one: Id, other: Id) -> Id {
        let is = |of: Id, names: &[&str]| matches!(&self.values[of], Value::Typed(ty) if names.iter().any(|name| ty.starts_with(name)));
        self.typed(match operator {
            "+" if is(one, &[STRING, "\""]) || is(other, &[STRING, "\""]) => STRING,
            "+" if is(one, &[NUMBER, "#"]) && is(other, &[NUMBER, "#"]) => NUMBER,
            "+" => return self.put(Value::Sum(one, other)),
            "-" | "*" | "/" | "%" | "**" | "<<" | ">>" | ">>>" | "&" | "|" | "^" => NUMBER,
            _ => BOOLEAN,
        })
    }

    fn unary(&mut self, node: Node<'t>) -> Id {
        self.typed(match operator(node) {
            "typeof" => STRING,
            "-" | "+" | "~" => NUMBER,
            "void" => UNDEFINED,
            _ => BOOLEAN,
        })
    }

    fn call(&mut self, node: Node<'t>, new: bool) -> Id {
        let Some(mut function) = node.child_by_field_name(if new { "constructor" } else { "function" }) else { return UNREAD };
        let written = node.child_by_field_name("type_arguments");
        let list = node.child_by_field_name("arguments");
        if function.kind() == "import" {
            let spec = list.and_then(first).filter(|spec| spec.kind() == "string").and_then(|spec| self.key(spec));
            if let Some(list) = list {
                self.visit(list);
            }
            return spec.map_or(UNREAD, |spec| self.put(Value::Module(spec)));
        }
        if !new {
            function = misread(node).1.unwrap_or(function);
        }
        if function.kind() == "identifier"
            && let Some(&call) = self.call_index.get(&function.start_byte()).filter(|call| (self.asked)(**call))
            && let Some(bound) = self.bound(self.text(function)).cloned()
        {
            self.named_roots.push((call, bound));
        }
        let id = self.put(Value::Unread);
        let callee = match (function.kind(), function.child_by_field_name("object"), function.child_by_field_name("property")) {
            ("member_expression", Some(object), Some(name)) => {
                let of = self.expr(object, Wanted::Nothing);
                let at = if new { function } else { name };
                if let Some(&call) = self.call_index.get(&at.start_byte()).filter(|call| (self.asked)(**call)) {
                    self.roots.push((call, of));
                }
                self.property_at(name, || Of::Value(of));
                let member = self.prop(of, self.text(name).to_string());
                self.checked(member)
            }
            _ => self.expr(function, Wanted::Nothing),
        };
        let types = written.map(children).unwrap_or_default().into_iter().map(|one| self.ty(one)).collect();
        // Visible to the arguments: a function among them asks what it is an argument of.
        self.values[id] = Value::Call(Box::new(Made { callee, new, types, given: None }));
        let given = match list {
            Some(list) if list.kind() == "arguments" => {
                let mut given = Vec::new();
                for (at, one) in children(list).into_iter().enumerate() {
                    given.push(match one.kind() {
                        "spread_element" => (true, first(one).map_or(UNREAD, |inner| self.expr(inner, Wanted::Nothing))),
                        _ => (false, self.expr(one, Wanted::Argument(id, at))),
                    });
                }
                Some(given)
            }
            Some(list) => {
                self.visit(list);
                Some(vec![(true, UNREAD)])
            }
            None => None,
        };
        if let Value::Call(made) = &mut self.values[id] {
            made.given = given;
        }
        id
    }

    fn element(&mut self, node: Node<'t>) {
        let opening = if node.kind() == "jsx_element" { node.child_by_field_name("open_tag") } else { Some(node) };
        let mut component = UNREAD;
        if let Some(opening) = opening {
            if let Some(name) = opening.child_by_field_name("name")
                && (name.kind() == "member_expression" || self.text(name).starts_with(|c: char| c.is_uppercase()))
            {
                component = self.expr(name, Wanted::Nothing);
            }
            for one in children(opening) {
                match one.kind() {
                    "jsx_attribute" => {
                        let parts = children(one);
                        if let Some(name) = parts.first() {
                            self.property_at(*name, || Of::Component(component));
                        }
                        let (Some(name), Some(&value)) = (parts.first(), parts.get(1)) else { continue };
                        let value = if value.kind() == "jsx_expression" { first(value) } else { Some(value) };
                        if let Some(value) = value {
                            let wanted = if component == UNREAD { Wanted::Nothing } else { Wanted::Attribute(component, self.text(*name).to_string()) };
                            self.expr(value, wanted);
                        }
                    }
                    "jsx_expression" => self.visit(one),
                    _ => {}
                }
            }
        }
        if node.kind() != "jsx_self_closing_element" {
            for one in children(node) {
                match one.kind() {
                    "jsx_opening_element" | "jsx_closing_element" => {}
                    "jsx_expression" => {
                        for inner in children(one) {
                            let wanted = if component == UNREAD { Wanted::Nothing } else { Wanted::Attribute(component, "children".to_string()) };
                            self.expr(inner, wanted);
                        }
                    }
                    _ => drop(self.expr(one, Wanted::Nothing)),
                }
            }
        }
    }

    // --- checks that narrow ---

    /// How a value is reached by name: what a check is about.
    fn path(&self, id: Id) -> Option<String> {
        match &self.values[id] {
            Value::Local(local) => Some(format!("L{local}")),
            Value::Free(name) => Some(format!("N{name}")),
            Value::This(this) => Some(format!("T{this}")),
            Value::Prop(of, name) => self.path(*of).map(|of| format!("{of}.{name}")),
            Value::Checked(of, _) => self.path(*of),
            _ => None,
        }
    }

    /// The value without what checks around it say.
    fn bare(&self, id: Id) -> Id {
        match &self.values[id] {
            Value::Checked(of, _) => self.bare(*of),
            _ => id,
        }
    }

    /// A path without what checks around its parts say. With them each of many checks in a row would hold all before it.
    fn plain(&mut self, id: Id) -> Id {
        let bare = self.bare(id);
        let Value::Prop(of, name) = &self.values[bare] else { return bare };
        let (of, name) = (*of, name.clone());
        let plain = self.plain(of);
        if plain == of { bare } else { self.put(Value::Prop(plain, name)) }
    }

    /// A literal, or a name of the file or a member of one: `Kind.A`.
    fn constant(&self, id: Id) -> bool {
        match &self.values[id] {
            Value::Typed(_) | Value::Free(_) => true,
            Value::Prop(of, _) => self.constant(*of),
            _ => false,
        }
    }

    /// Whether a function written later still finds what was checked before it.
    fn steady(&self, path: &str) -> bool {
        match path.strip_prefix('L') {
            Some(rest) => rest.parse::<usize>().is_ok_and(|local| self.locals[local].constant && self.locals[local].assigned.is_empty()),
            None => path.starts_with('N') && !path.contains('.'),
        }
    }

    fn checked(&mut self, id: Id) -> Id {
        if self.facts.is_empty() {
            return id;
        }
        let Some(path) = self.path(id) else { return id };
        let guards: Vec<Guard> = self.facts.iter().filter(|(of, _)| *of == path).map(|(_, guard)| guard.clone()).collect();
        match guards.len() {
            0 => id,
            // Without some of them the type would be too wide.
            MOST_CHECKS.. => UNREAD,
            _ => self.put(Value::Checked(id, guards)),
        }
    }

    /// The way the code goes when a condition holds, or when it does not.
    fn under(&mut self, leaves: bool, condition: Option<Node<'t>>, holds: bool, work: impl FnOnce(&mut Self)) -> Way {
        self.way(leaves, |reader| {
            reader.assume(condition, holds);
            work(reader);
        })
    }

    /// The body of a loop, which runs any number of times.
    fn repeated(&mut self, condition: Option<Node<'t>>, body: Option<Node<'t>>) {
        self.breaks.push(None);
        let way = self.under(false, condition, true, |reader| body.into_iter().for_each(|body| reader.nested(body)));
        self.breaks.pop();
        way.changed.iter().for_each(|place| self.drop_facts(place));
    }

    fn fact(&mut self, id: Id, guard: Guard) {
        if let Some(path) = self.path(id) {
            self.facts.push((path, guard));
        }
    }

    /// The value of a node of a condition.
    fn seen(&self, node: Node<'t>) -> Id {
        self.kept.get(&node.id()).copied().unwrap_or(UNREAD)
    }

    fn assume(&mut self, condition: Option<Node<'t>>, holds: bool) {
        let Some(node) = condition else { return };
        let mut around = &around(node)[..];
        let mut holds = holds;
        while let Some((part, rest)) = around.split_first() {
            around = rest;
            match (operator(*part), part.child_by_field_name("left")) {
                ("!", _) => holds = !holds,
                ("&&", left) if holds => self.assume(left, true),
                ("||", left) if !holds => self.assume(left, false),
                // It says less than what it is a part of.
                _ => return,
            }
        }
        let operator = operator(node);
        match node.kind() {
            "parenthesized_expression" => self.assume(first(node), holds),
            "unary_expression" if operator == "!" => self.assume(node.child_by_field_name("argument"), !holds),
            "binary_expression" => {
                let (Some(left), Some(right)) = (node.child_by_field_name("left"), node.child_by_field_name("right")) else { return };
                match operator {
                    "&&" if holds => {
                        self.assume(Some(left), true);
                        self.assume(Some(right), true);
                    }
                    "||" if !holds => {
                        self.assume(Some(left), false);
                        self.assume(Some(right), false);
                    }
                    "&&" | "||" => {
                        // One side is why, the right one only when the left is not.
                        let start = self.facts.len();
                        self.assume(Some(left), holds);
                        let one = self.facts.split_off(start);
                        self.assume(Some(left), !holds);
                        self.assume(Some(right), holds);
                        let other = self.facts.split_off(start);
                        let mut paths: Vec<&String> = one.iter().map(|(path, _)| path).filter(|path| other.iter().any(|(of, _)| of == *path)).collect();
                        paths.sort_unstable();
                        paths.dedup();
                        for path in paths {
                            let lists = [&one, &other].map(|facts| facts.iter().filter(|(of, _)| of == path).map(|(_, guard)| guard.clone()).collect());
                            self.facts.push((path.clone(), Guard::Any(lists.into())));
                        }
                    }
                    "instanceof" => {
                        let (of, class) = (self.seen(left), self.plain(self.seen(right)));
                        self.fact(of, Guard::Instance(class, holds));
                    }
                    "in" => {
                        if let Some(name) = self.key(left).filter(|_| left.kind() == "string") {
                            self.fact(self.seen(right), Guard::Has(name, holds));
                        }
                    }
                    "===" | "==" | "!==" | "!=" => self.compared(left, right, holds == operator.starts_with('=')),
                    _ => {}
                }
            }
            "call_expression" => {
                // A function may say what its argument, or what it is called on, is.
                let id = self.seen(node);
                let id = if let Value::Await(inner) = self.values[id] { inner } else { id };
                let Value::Call(made) = &self.values[id] else { return };
                let mut told: Vec<(Id, i32)> = made.given.iter().flatten().enumerate().map(|(at, (_, given))| (*given, at as i32)).collect();
                if let Value::Prop(of, _) = self.values[self.bare(made.callee)] {
                    told.push((of, -1));
                }
                for (of, at) in told {
                    self.fact(of, Guard::Told(id, at, holds));
                }
            }
            "identifier" if self.truths => {
                let of = self.seen(node);
                self.fact(of, Guard::True(String::new(), holds));
            }
            "member_expression" => {
                // `if (x.ok)`: which of its alternatives x is.
                if let Value::Prop(of, name) = &self.values[self.bare(self.seen(node))] {
                    self.fact(*of, Guard::True(name.clone(), holds));
                }
            }
            _ => {}
        }
    }

    fn compared(&mut self, left: Node<'t>, right: Node<'t>, same: bool) {
        for (one, other) in [(left, right), (right, left)] {
            let bare = if one.kind() == "parenthesized_expression" { first(one).unwrap_or(one) } else { one };
            if bare.kind() == "unary_expression" && bare.child_by_field_name("operator").is_some_and(|operator| operator.kind() == "typeof") {
                if let (Some(of), Some(name)) = (bare.child_by_field_name("argument"), self.key(other).filter(|_| other.kind() == "string")) {
                    self.fact(self.seen(of), Guard::TypeOf(name, same));
                }
                return;
            }
            if matches!(bare.kind(), "member_expression" | "identifier") {
                self.matches(bare, &[other], same);
            }
        }
    }

    /// `value` is one of `labels`.
    fn matches(&mut self, value: Node<'t>, labels: &[Node<'t>], same: bool) {
        if value.kind() == "true" {
            // switch (true) { case x instanceof A: .. }
            if let ([label], true) = (labels, same) {
                self.assume(Some(*label), true);
            }
            return;
        }
        if labels.is_empty() || !labels.iter().all(|node| matches!(node.kind(), "string" | "number" | "true" | "false" | "member_expression" | "identifier")) {
            return;
        }
        let of = self.bare(self.seen(value));
        let labels: Vec<Id> = labels.iter().map(|label| self.plain(self.seen(*label))).collect();
        // Which alternative x is, `x.kind` says only when it is a constant.
        if let Value::Prop(of, name) = &self.values[of]
            && labels.iter().all(|label| self.constant(*label))
        {
            self.fact(*of, Guard::Same(name.clone(), labels.clone(), same));
        }
        self.fact(of, Guard::Same(String::new(), labels, same));
    }

    /// Whether a statement is a call named as one that asserts. Whether it does, its signature says.
    fn asserts(&self, node: Node<'t>) -> bool {
        let Some(function) = Some(node).filter(|node| node.kind() == "call_expression").and_then(|node| node.child_by_field_name("function")) else { return false };
        let name = if function.kind() == "member_expression" { function.child_by_field_name("property").unwrap_or(function) } else { function };
        matches!(name.kind(), "identifier" | "property_identifier") && matches!(self.text(name), name if name == "ok" || name.contains("assert") || name.contains("Assert"))
    }

    /// `assertIsFoo(x);` and `assert(x instanceof Foo);` say what x is from there on.
    fn asserted(&mut self, node: Node<'t>) {
        self.assume(Some(node), true);
        let given = node.child_by_field_name("arguments").and_then(first);
        if given.is_some_and(|given| matches!(given.kind(), "binary_expression" | "call_expression" | "unary_expression" | "parenthesized_expression")) {
            self.assume(given, true);
        }
    }

    // --- rows ---

    fn finish(mut self) -> Written {
        let mut out = std::mem::take(&mut self.out);
        let mut texts: BTreeMap<&str, String> = BTreeMap::new();
        for row in &self.rows {
            let text = self.write_row(row);
            let whole = texts.entry(&row.name).or_default();
            if !whole.is_empty() {
                whole.push('\r');
            }
            whole.push_str(&text);
        }
        let mut body = Block::new(&[], &[]);
        for &(call, of) in &self.roots {
            let mut text = String::new();
            self.write(of, &mut body, &mut text);
            if text != "_" {
                out.calls.push((call, text));
            }
        }
        for (call, bound) in &self.named_roots {
            let part = match bound {
                Bound::Local(local) => self.locals[*local].part,
                Bound::Row(row) => self.parts.get(row).copied(),
            };
            if let Some(part) = part.filter(|part| matches!(self.values[*part], Value::Prop(..))) {
                let mut text = String::from("=");
                self.write(part, &mut body, &mut text);
                out.calls.push((*call, text));
            }
        }
        for (at, of) in &self.places {
            let mut text = String::new();
            match of {
                Of::Value(of) => {
                    text.push('=');
                    self.write(*of, &mut body, &mut text);
                }
                Of::Literal(wanted) => {
                    text.push(':');
                    self.write_wanted(wanted, &mut body, &mut text);
                }
                Of::Component(of) => {
                    text.push('<');
                    self.write(*of, &mut body, &mut text);
                }
            }
            out.places.push((*at, text));
        }
        self.finish_block(&mut body);
        // The type parameters the body names. A bound may name more of them.
        let mut head = String::new();
        let mut at = 0;
        while at < body.vars.len() {
            let var = &self.vars[body.vars[at]];
            at += 1;
            write!(head, "%{at};").expect("a String");
            match (&var.row, &var.bound) {
                (Some((row, nth)), _) => write!(head, "={row};{nth};").expect("a String"),
                (None, Some(bound)) => {
                    head.push(':');
                    self.copy(bound, &mut body, &mut head);
                }
                (None, None) => {}
            }
            head.push(',');
        }
        self.finish_block(&mut body);
        out.rows = texts.into_iter().map(|(name, text)| (name.to_string(), text)).collect();
        if !body.pieces.is_empty() || !head.is_empty() {
            out.rows.push((String::new(), body.joined(head)));
        }
        out
    }

    /// Writes the values the texts so far share.
    fn finish_block(&self, block: &mut Block) {
        while let Some(shared) = block.waiting.pop_front() {
            let mut text = String::new();
            match shared {
                Shared::Value(id) => self.write_shared(id, block, &mut text),
                Shared::Local(local) => {
                    let known = &self.locals[local];
                    match (&known.ty, known.value) {
                        (Some(ty), value) => {
                            // Of several alternatives the value tells which one it is, until another is given.
                            if let Some(value) = value.filter(|value| known.assigned.is_empty() && self.tells(*value) && alternatives(ty)) {
                                self.write_guards(&[Guard::Given(value)], block, &mut text);
                            }
                            text.push(':');
                            self.copy(ty, block, &mut text);
                        }
                        (None, Some(value)) => self.write(value, block, &mut text),
                        (None, None) => self.write_all(&known.assigned, block, &mut text),
                    }
                }
            }
            block.pieces.push(text);
        }
    }

    /// Whether a value has a type of its own, and not the one it is written for.
    fn tells(&self, value: Id) -> bool {
        !matches!(self.values[value], Value::Unread | Value::Typed(_) | Value::Object(_) | Value::List(_) | Value::Func(_))
    }

    fn write_all(&self, values: &[Id], block: &mut Block, out: &mut String) {
        out.push('|');
        for &value in values {
            self.write(value, block, out);
        }
        out.push(')');
    }

    /// One line of a row with what it shares. Without its value when that is too large.
    fn line(&self, vars: &[usize], outer: &[usize], write: &dyn Fn(&mut Block, &mut String, bool)) -> String {
        for whole in [true, false] {
            let mut block = Block::new(vars, outer);
            let mut text = String::new();
            write(&mut block, &mut text, whole);
            self.finish_block(&mut block);
            if block.pieces.len() <= LARGEST {
                return block.joined(text);
            }
        }
        String::new()
    }

    fn write_row(&self, row: &Row) -> String {
        let outer = &row.outer;
        let nth = |definition: Option<usize>, out: &mut String| {
            if let Some(nth) = definition {
                write!(out, "#{nth};").expect("a String");
            }
        };
        // A signature whose values are left out says nothing of what it returns.
        let sig_text = |sig: &Sig, block: &mut Block, out: &mut String, whole: bool| {
            let mut text = String::new();
            let short = Sig { returns: Returns::Unknown, ..sig.clone() };
            let of = if whole || !matches!(sig.returns, Returns::Values(..)) { sig } else { &short };
            // Values are written as `VALUE` first: `copy` gives them their text.
            self.write_sig(of, &mut |id, out| write!(out, "{VALUE}{id};").expect("a String"), &mut text);
            self.copy(&text, block, out);
        };
        match &row.part {
            Part::Class { vars, base, faces, members, definition } => {
                let mut text = self.line(vars, outer, &|block, out, whole| {
                    out.push('C');
                    if !vars.is_empty() {
                        let mut list = String::new();
                        self.write_vars(vars, &mut list);
                        self.copy(&list, block, out);
                    }
                    nth(*definition, out);
                    match base {
                        Some(Base::Type(ty)) => {
                            out.push('^');
                            self.copy(ty, block, out);
                        }
                        Some(Base::Value(value)) if whole => {
                            out.push('=');
                            self.write(*value, block, out);
                        }
                        Some(Base::Value(_)) => out.push_str("=_"),
                        None => {}
                    }
                    for face in faces {
                        out.push('|');
                        self.copy(face, block, out);
                    }
                });
                for member in members {
                    text.push('\n');
                    text.push_str(&self.line(vars, outer, &|block, out, whole| {
                        write!(out, "{}{}{};", if member.fixed { ':' } else { '.' }, if member.optional { "-" } else { "" }, member.name).expect("a String");
                        match &member.what {
                            What::Typed(ty) => {
                                out.push(':');
                                self.copy(ty, block, out);
                            }
                            What::Value(value) => {
                                out.push('=');
                                if whole { self.write(*value, block, out) } else { out.push('_') }
                            }
                            What::Method(sig) => sig_text(sig, block, out, whole),
                            What::Get(sig) => {
                                out.push('&');
                                sig_text(sig, block, out, whole);
                            }
                            What::Body => {}
                        }
                        nth(member.definition, out);
                    }));
                }
                text
            }
            Part::Interface { vars, faces, body } => self.line(vars, outer, &|block, out, _| {
                out.push('I');
                if !vars.is_empty() {
                    let mut list = String::new();
                    self.write_vars(vars, &mut list);
                    self.copy(&list, block, out);
                }
                for face in faces {
                    out.push('^');
                    self.copy(face, block, out);
                }
                self.copy(body, block, out);
            }),
            Part::Alias { vars, of } => self.line(vars, outer, &|block, out, _| {
                out.push('A');
                if !vars.is_empty() {
                    let mut list = String::new();
                    self.write_vars(vars, &mut list);
                    self.copy(&list, block, out);
                }
                // Set apart from the type parameters before it: a type may start with a signature.
                out.push('=');
                self.copy(of, block, out);
            }),
            Part::Enum(members) => format!("E{}", members.iter().fold(String::new(), |all, name| all + name + ";")),
            Part::Function { sig, definition, .. } => self.line(&[], outer, &|block, out, whole| {
                out.push('F');
                if let Some(sig) = sig {
                    sig_text(sig, block, out, whole);
                }
                nth(*definition, out);
            }),
            Part::Variable { ty, value, definition } => self.line(&[], outer, &|block, out, whole| {
                out.push('V');
                match (ty, value) {
                    (Some(ty), _) => {
                        out.push(':');
                        self.copy(ty, block, out);
                    }
                    (None, Some(value)) if whole => {
                        out.push('=');
                        self.write(*value, block, out);
                    }
                    _ => out.push_str("=_"),
                }
                let (mut made, mut typed) = (*value, ty.is_some());
                while let Some(&of) = made.and_then(|made| self.casts.get(&made)) {
                    (made, typed) = (Some(of), true);
                }
                if let Some(made) = made.map(|made| self.bare(made)).filter(|made| whole && typed && matches!(self.values[*made], Value::Call(_) | Value::Free(_))) {
                    out.push('=');
                    self.write(made, block, out);
                }
                nth(*definition, out);
            }),
            Part::Space => "N".to_string(),
        }
    }

    /// Writes a text of the walk into a row: type parameters get the row's numbers, locals and values their text.
    fn copy(&self, text: &str, block: &mut Block, out: &mut String) {
        let mut rest = text;
        while let Some(at) = rest.find([VAR, LOCAL, VALUE]) {
            out.push_str(&rest[..at]);
            let mark = rest[at..].chars().next().expect("just found");
            let (number, after) = rest[at + mark.len_utf8()..].split_once(';').unwrap_or(("0", ""));
            let number: usize = number.parse().unwrap_or(0);
            rest = after;
            match mark {
                VAR if block.outer.contains(&number) => match &self.vars[number].bound {
                    // A bound may name the parameter itself.
                    Some(bound) if !bound.contains(VAR) => self.copy(bound, block, out),
                    _ => out.push_str(UNKNOWN),
                },
                VAR => write!(out, "%{};", block.number(number)).expect("a String"),
                LOCAL => write!(out, "L{};", block.share(Shared::Local(number))).expect("a String"),
                _ => self.write(number, block, out),
            }
        }
        out.push_str(rest);
    }

    /// A value where it is used: itself when short, else the piece that holds it.
    fn write(&self, id: Id, block: &mut Block, out: &mut String) {
        match &self.values[id] {
            Value::Unread => out.push('_'),
            Value::Typed(ty) => {
                out.push(':');
                self.copy(ty, block, out);
            }
            Value::Free(name) => write!(out, "N{name};").expect("a String"),
            Value::Local(local) => {
                let known = &self.locals[*local];
                match (&known.ty, known.value) {
                    (None, None) if known.assigned.is_empty() => out.push('_'),
                    (None, Some(value)) if matches!(self.values[value], Value::Free(_) | Value::This(_) | Value::Unread | Value::Class(_)) => self.write(value, block, out),
                    _ => write!(out, "L{};", block.share(Shared::Local(*local))).expect("a String"),
                }
            }
            Value::Prop(of, name) => {
                if name.contains(|c: char| c.is_control() || matches!(c, ';' | ',')) {
                    return out.push('_');
                }
                write!(out, ".{name};").expect("a String");
                self.write(*of, block, out);
            }
            Value::Index(of, at) => {
                out.push('[');
                self.write(*of, block, out);
                self.write(*at, block, out);
            }
            Value::Nth(of, at) => {
                write!(out, "n{at};").expect("a String");
                self.write(*of, block, out);
            }
            Value::Without(of, names) => {
                write!(out, "r{};", names.join(",")).expect("a String");
                self.write(*of, block, out);
            }
            Value::From(of, at) => {
                write!(out, "R{at};").expect("a String");
                self.write(*of, block, out);
            }
            Value::Or(one, other) | Value::And(one, other) | Value::Sum(one, other) => {
                out.push(match self.values[id] {
                    Value::Or(..) => 'o',
                    Value::And(..) => 'y',
                    _ => '+',
                });
                self.write(*one, block, out);
                self.write(*other, block, out);
            }
            Value::Fixed(of) => {
                out.push('c');
                self.write(*of, block, out);
            }
            Value::Await(of) => {
                out.push('!');
                self.write(*of, block, out);
            }
            Value::Each(of) => {
                out.push('e');
                self.write(*of, block, out);
            }
            Value::Class(row) => write!(out, "K{row};").expect("a String"),
            Value::This(this) => match &self.thises[*this] {
                This::Class(row, false) => write!(out, "${row};").expect("a String"),
                This::Class(row, true) => write!(out, "K{row};").expect("a String"),
                This::Object(object) => write!(out, "T{};", block.share(Shared::Value(*object))).expect("a String"),
                _ => out.push('_'),
            },
            Value::Super(this) => match &self.thises[*this] {
                This::Class(row, fixed) => write!(out, "{}{row};", if *fixed { 's' } else { 'S' }).expect("a String"),
                _ => out.push('_'),
            },
            Value::Module(spec) => write!(out, "i{spec};").expect("a String"),
            Value::Param(func, at) => write!(out, "P{};{at};", block.share(Shared::Value(*func))).expect("a String"),
            Value::Checked(of, guards) => {
                if self.path(*of).is_some_and(|path| self.unsaid(&path)) && self.write_last(guards, block, out) {
                    return;
                }
                self.write_guards(guards, block, out);
                self.write(*of, block, out);
            }
            Value::Call(_) | Value::Object(_) | Value::List(_) | Value::Func(_) | Value::Either(_) => write!(out, "L{};", block.share(Shared::Value(id))).expect("a String"),
        }
    }

    /// Writes what a name declared with neither a type nor a value was given last. False when that is not known.
    fn write_last(&self, guards: &[Guard], block: &mut Block, out: &mut String) -> bool {
        let Some((first, rest)) = guards.split_first() else { return false };
        let mut text = String::new();
        if !rest.is_empty() {
            self.write_guards(rest, block, &mut text);
        }
        match first {
            Guard::Given(value) => self.write(*value, block, &mut text),
            Guard::Any(lists) => {
                text.push('|');
                if !lists.iter().all(|list| self.write_last(list, block, &mut text)) {
                    return false;
                }
                text.push(')');
            }
            _ => return false,
        }
        out.push_str(&text);
        true
    }

    fn write_guards(&self, guards: &[Guard], block: &mut Block, out: &mut String) {
        out.push('G');
        guards.iter().for_each(|guard| self.write_guard(guard, block, out));
        out.push(')');
    }

    fn write_guard(&self, guard: &Guard, block: &mut Block, out: &mut String) {
        let sign = |holds: bool| if holds { '+' } else { '-' };
        match guard {
            Guard::Instance(class, holds) => {
                write!(out, "i{}", sign(*holds)).expect("a String");
                self.write(*class, block, out);
            }
            Guard::TypeOf(name, holds) => write!(out, "t{}{name};", sign(*holds)).expect("a String"),
            Guard::Told(call, at, holds) => write!(out, "c{}{};{at};", sign(*holds), block.share(Shared::Value(*call))).expect("a String"),
            Guard::Same(name, labels, holds) => {
                write!(out, "={}{name};", sign(*holds)).expect("a String");
                labels.iter().for_each(|label| self.write(*label, block, out));
                out.push(')');
            }
            Guard::Has(name, holds) => write!(out, "h{}{name};", sign(*holds)).expect("a String"),
            Guard::True(name, holds) => write!(out, "b{}{name};", sign(*holds)).expect("a String"),
            Guard::Given(value) => {
                out.push_str("a+");
                self.write(*value, block, out);
            }
            Guard::Any(lists) => {
                out.push_str("|+");
                for list in lists {
                    list.iter().for_each(|guard| self.write_guard(guard, block, out));
                    out.push(')');
                }
                out.push(')');
            }
        }
    }

    fn write_shared(&self, id: Id, block: &mut Block, out: &mut String) {
        match &self.values[id] {
            Value::Call(made) => {
                out.push(if made.new { 'w' } else { '(' });
                self.write(made.callee, block, out);
                if !made.types.is_empty() {
                    out.push('<');
                    for (at, ty) in made.types.iter().enumerate() {
                        if at > 0 {
                            out.push(',');
                        }
                        self.copy(ty, block, out);
                    }
                    out.push('>');
                }
                if let Some(given) = &made.given {
                    out.push('A');
                    self.write_list(given, block, out);
                }
                out.push(')');
            }
            Value::Object(members) => {
                out.push('{');
                for held in members {
                    out.push(held.how);
                    if held.how != '*' {
                        write!(out, "{};", held.name).expect("a String");
                    }
                    // `{ f }` gives the function f too, which may be declared further down.
                    let named = match &self.values[self.bare(held.value)] {
                        Value::Local(local) if held.how == '~' && self.property.is_none() => self.locals[*local].definition,
                        _ => held.definition,
                    };
                    if let Some(nth) = named {
                        write!(out, "#{nth};").expect("a String");
                    }
                    self.write(held.value, block, out);
                }
                out.push('}');
            }
            Value::List(values) => {
                out.push('a');
                self.write_list(values, block, out);
                out.push(')');
            }
            Value::Func(func) => {
                out.push('f');
                self.write_wanted(&func.wanted, block, out);
                if let Some((name, nth)) = &func.named {
                    write!(out, "#{nth};{name};").expect("a String");
                }
                let mut text = String::new();
                self.write_sig(&func.sig, &mut |id, out| write!(out, "{VALUE}{id};").expect("a String"), &mut text);
                self.copy(&text, block, out);
            }
            Value::Either(values) => self.write_all(values, block, out),
            _ => self.write(id, block, out),
        }
    }

    fn write_list(&self, values: &[(bool, Id)], block: &mut Block, out: &mut String) {
        for (spread, value) in values {
            if *spread {
                out.push('*');
            }
            self.write(*value, block, out);
        }
    }

    /// `0` nothing, `1n;k;` argument k of call n, `2name;` a member and `3k;` an item of what follows, `4n;` what function n returns, `5T` a type, `6V` what V is, `7name;V` an attribute of component V.
    fn write_wanted(&self, wanted: &Wanted, block: &mut Block, out: &mut String) {
        match wanted {
            Wanted::Nothing => out.push('0'),
            Wanted::Argument(call, at) => write!(out, "1{};{at};", block.share(Shared::Value(*call))).expect("a String"),
            Wanted::Member(name, of) => {
                write!(out, "2{name};").expect("a String");
                self.write_wanted(of, block, out);
            }
            Wanted::Element(at, of) => {
                write!(out, "3{at};").expect("a String");
                self.write_wanted(of, block, out);
            }
            Wanted::ReturnOf(func) => write!(out, "4{};", block.share(Shared::Value(*func))).expect("a String"),
            Wanted::Type(ty) => {
                out.push('5');
                self.copy(ty, block, out);
            }
            Wanted::Like(value) => {
                out.push('6');
                self.write(*value, block, out);
            }
            Wanted::Attribute(component, name) => {
                write!(out, "7{name};").expect("a String");
                self.write(*component, block, out);
            }
        }
    }
}

/// In a text not yet given to a row: a value by its place in `Reader::values`.
const VALUE: char = '\u{3}';

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Shared {
    Value(Id),
    Local(usize),
}

/// A text being written with the values it shares.
struct Block {
    placed: HashMap<Shared, usize>,
    waiting: VecDeque<Shared>,
    pieces: Vec<String>,
    /// Type parameters by the numbers they get, from 1.
    vars: Vec<usize>,
    outer: Vec<usize>,
}

impl Block {
    fn new(vars: &[usize], outer: &[usize]) -> Block {
        Block { placed: HashMap::new(), waiting: VecDeque::new(), pieces: Vec::new(), vars: vars.to_vec(), outer: outer.to_vec() }
    }

    fn share(&mut self, shared: Shared) -> usize {
        let next = self.placed.len() + 1;
        *self.placed.entry(shared).or_insert_with(|| {
            self.waiting.push_back(shared);
            next
        })
    }

    fn number(&mut self, var: usize) -> usize {
        self.vars.iter().position(|known| *known == var).unwrap_or_else(|| {
            self.vars.push(var);
            self.vars.len() - 1
        }) + 1
    }

    fn joined(self, head: String) -> String {
        self.pieces.into_iter().fold(head, |all, piece| all + "\t" + &piece)
    }
}
