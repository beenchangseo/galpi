//! Python: writes down what definitions say (`Symbol::written`) and what calls are made on (`Call::expr`), as text `python_types.rs` gives types to.
//!
//! One walk over the file follows the values of names through the code: assignments, branches, loops, `try`, `with`, `isinstance`. What it writes for a name is the value it holds at that place,
//! so the text is read without the file. A value two branches leave is the union of both. A loop is walked again when its body changes a value it starts from.
//!
//! A value is written close to Python itself, without spaces: `x.name`, `f(a,k=b,*c)`, `x[i]`, `(a,b)`, `[a]`, `{a}`, `{:k,v}` (a dict). Beyond that:
//! - `name` is a name of the file (its top level, its imports, the builtins), `@name~2` the second class or function of that name in the file, `&module:name` what an import inside a function brings.
//! - `$C` is an instance of class C as its methods see it (`self`), `%C` that class (`cls`), `^f/x` parameter x of function f (`^/x` of the function itself, `^.m/x` of method m of the class itself).
//! - `#4` is the value of a call: in `Call::expr` the file's call of that number, in `Symbol::written` one of the calls listed at its end.
//! - `?` is unknown, `'n` None, `'t` `'f` `'o` True, False, a bool, `'i` `'d` `'j` `'s` `'b` an int, float, complex, str, bytes, `'e` an ellipsis, `':` a slice; `7` and `"text"` are literals.
//! - `!u(a,b)` a value of either; `!j(a,b)` elements written in one container; `!e(x)` `!E(x)` an element (async); `!v(0/2,x)` an item of x taken apart; `!g(x)` a generator of x; `!w(x)` what x awaits to;
//!   `!c(x)` `!C(x)` what `with x` gives (async); `!x(E)` a caught exception; `!b(op,a,b)` `!o(op,a)` operators; `!a(d,x)` x assigned to what is declared as d; `!t(T)` a value of written type T;
//!   `!n(how,x,C)` x after a check, `!p(how,x,C)` x where it was checked and is either again; `!l(n,x)` a lambda of n parameters giving x; `!h(4,0,1)` the parameter at 1 of the callable that argument 0 of call 4 is for; `!s(C,i)` `!S(C,x)` super(); `!T(name,bound)` a type parameter.
//!
//! What a definition writes, split at `;`:
//! - `C;flags;type parameters;bases and keywords;decorators;fields`: a field is `name:Type` or `name=value`, `.name` when set through self.
//! - `F;flags;type parameters;parameters;return type;decorators;returned values;yielded values;globals`: values only without a return type, globals `name=value` for each name declared global it sets.
//! - `V;flags;Type;values`. The calls the values name follow at the end of each.
//! - Flags: `a` async, `y` yields, `e` the end is reached, `x` only raises NotImplementedError, `d` in a branch type checkers do not read, `h` in an `except` of the top level.
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;

use tree_sitter::Node;

use crate::extract::Structure;

/// Longer values are not written.
const LONGEST: usize = 600;
/// What a definition writes grows no longer than this; its values are left out then.
const LONGEST_WRITTEN: usize = 6000;
/// Expressions nested deeper are not read (generated code).
const DEEPEST: usize = 120;
/// Builtins whose answer says nothing about the type of their argument.
const NO_GUARD: &[&str] = &["hasattr", "len", "any", "all", "bool", "str", "int", "getattr", "set", "list", "sorted", "repr", "print", "id", "hash", "isinstance", "issubclass", "callable"];

type Name = Rc<str>;

pub struct Def {
    /// Where the name starts.
    pub at: usize,
    pub name: String,
    /// `C` class, `F` function, `V` top-level variable.
    pub kind: char,
    /// The class or function around it (into `Read::defs`).
    pub above: Option<usize>,
    pub written: String,
}

#[derive(Default)]
pub struct Read {
    pub defs: Vec<Def>,
    /// Calls by where their names start, with what the name is defined or imported as if its value says something else (`Call::receiver`).
    pub calls: Vec<(usize, String, String)>,
    /// (module, name, local name, inside a function or class).
    pub imports: Vec<(String, String, String, bool)>,
    /// Where the attribute asked for is named: where its name starts, and the value it is an attribute of.
    pub places: Vec<(usize, String)>,
}

/// Values changed since a mark. None: no longer bound, or no longer known better than by its owner.
#[derive(Clone, Default)]
struct Changes {
    vars: BTreeMap<Name, Option<Name>>,
    dead: bool,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Module,
    Class(usize),
    Function(usize),
    /// Names of the functions around a function.
    Captured,
    /// A comprehension or lambda.
    Inner,
}

struct Level {
    kind: Kind,
    vars: BTreeMap<Name, Name>,
    /// How many of `vars` are members or elements (`x.y`, `x[0]`).
    parts: usize,
    log: Vec<(Name, Option<Name>)>,
    dead: bool,
    /// Written types of variables.
    declared: HashMap<Name, String>,
    /// Every value given to a name, with where.
    assigned: Vec<(Name, usize, Name)>,
    /// What definitions and imports give a name.
    refers: Vec<(Name, Name)>,
    globals: HashSet<Name>,
    returns: Vec<Name>,
    yields: Vec<Name>,
    /// How many `raise`, and how many of NotImplementedError.
    raises: (usize, usize),
    loops: Vec<Loop>,
    /// The parameter holding the instance or class.
    this: Option<Name>,
}

struct Loop {
    mark: usize,
    breaks: Vec<Changes>,
    continues: Vec<Changes>,
}

/// A function body to be walked after the code around it.
struct Body<'a> {
    node: Node<'a>,
    def: usize,
    captured: Option<BTreeMap<Name, Name>>,
    /// The class whose method this is in, and whether the first parameter is the class.
    class: Option<(usize, bool)>,
    this: Option<Name>,
    params: Vec<(Name, bool)>,
}

struct Field {
    class: usize,
    name: String,
    of: String,
}

struct Function {
    head: [String; 4],
    flags: String,
    returns: Vec<Name>,
    yields: Vec<Name>,
    /// Names declared global with what they are set to.
    globals: Vec<String>,
}

struct Reader<'a, 'b> {
    text: &'a [u8],
    numbers: &'b HashMap<usize, usize>,
    /// An attribute whose places are asked for (`Read::places`).
    member: Option<&'b str>,
    places: HashMap<usize, String>,
    exprs: HashMap<usize, (usize, String, String)>,
    defs: Vec<Def>,
    def_at: HashMap<usize, usize>,
    /// `name~2` of a class or function, and back.
    tags: Vec<String>,
    tag_at: HashMap<String, usize>,
    levels: Vec<Level>,
    queue: Vec<Body<'a>>,
    fields: Vec<Field>,
    classes: HashMap<usize, [String; 4]>,
    functions: HashMap<usize, Function>,
    /// Values of top-level variables: written type, values, whether in an `except`.
    variables: HashMap<usize, (String, Vec<Name>, bool)>,
    imports: Vec<(String, String, String, bool)>,
    class: Option<(usize, bool)>,
    unread: usize,
    /// Inside an `except` of the file's top level.
    caught: bool,
    depth: usize,
}

/// Reads one file. `numbers`: calls by where their names start, numbered as the file's call rows are.
pub fn read<'a>(root: Node<'a>, source: &'a str, numbers: &HashMap<usize, usize>, member: Option<&str>) -> Read {
    let mut reader = Reader {
        text: source.as_bytes(),
        numbers,
        member,
        places: HashMap::new(),
        exprs: HashMap::new(),
        defs: Vec::new(),
        def_at: HashMap::new(),
        tags: Vec::new(),
        tag_at: HashMap::new(),
        levels: Vec::new(),
        queue: Vec::new(),
        fields: Vec::new(),
        classes: HashMap::new(),
        functions: HashMap::new(),
        variables: HashMap::new(),
        imports: Vec::new(),
        class: None,
        unread: 0,
        caught: false,
        depth: 0,
    };
    let mut counts = HashMap::new();
    reader.scan(root, None, &mut counts);
    reader.levels.push(level(Kind::Module));
    reader.block(root);
    let mut at = 0;
    while at < reader.queue.len() {
        reader.body(at);
        at += 1;
    }
    reader.finish()
}

/// Writes what the reader found on the definitions and calls of a file. Returns what its functions import (module, name), and the places of `member`.
pub fn enrich(root: Node, source: &str, facts: &mut Structure, member: Option<&str>) -> (Vec<(String, String)>, Vec<(usize, String)>) {
    let read = read(root, source, &facts.named_at.1, member);
    for def in read.defs {
        if let Some(&symbol) = facts.named_at.0.get(&def.at) {
            facts.symbols[symbol].written = Some(def.written);
        }
    }
    for (at, text, refers) in read.calls {
        if let Some(&call) = facts.named_at.1.get(&at) {
            let call = &mut facts.calls[call];
            let of = if refers.is_empty() { text.split(';').next().unwrap_or("") } else { &refers };
            if call.lexical && of != call.name {
                call.receiver = Some(refers);
            }
            call.expr = Some(text);
        }
    }
    (read.imports.into_iter().filter(|(_, _, local, inside)| *inside && !local.is_empty()).map(|(module, name, ..)| (module, name)).collect(), read.places)
}

fn level(kind: Kind) -> Level {
    Level {
        kind,
        vars: BTreeMap::new(),
        parts: 0,
        log: Vec::new(),
        dead: false,
        declared: HashMap::new(),
        assigned: Vec::new(),
        refers: Vec::new(),
        globals: HashSet::new(),
        returns: Vec::new(),
        yields: Vec::new(),
        raises: (0, 0),
        loops: Vec::new(),
        this: None,
    }
}

impl Level {
    /// Sets or drops a value and returns the one before.
    fn store(&mut self, key: &Name, value: Option<Name>) -> Option<Name> {
        let part = key.contains(['.', '[']);
        self.parts += usize::from(part && value.is_some());
        let before = match value {
            Some(value) => self.vars.insert(key.clone(), value),
            None => self.vars.remove(key),
        };
        self.parts -= usize::from(part && before.is_some());
        before
    }
}

fn children<'a>(node: Node<'a>) -> Vec<Node<'a>> {
    let mut walker = node.walk();
    node.named_children(&mut walker).filter(|child| !child.is_extra()).collect()
}

fn is_async(node: Node) -> bool {
    node.child(0).is_some_and(|first| first.kind() == "async")
}

/// Splits at `by` outside brackets and quotes.
pub fn split(text: &str, by: char) -> Vec<&str> {
    let (mut out, mut depth, mut start, mut quoted) = (Vec::new(), 0, 0, false);
    for (at, c) in text.char_indices() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            c if c == by && depth == 0 => {
                out.push(&text[start..at]);
                start = at + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&text[start..]);
    out
}

/// What stands between the brackets when `text` is `form(..)` as a whole.
pub fn enclosed<'t>(text: &'t str, form: &str) -> Option<&'t str> {
    let inner = text.strip_prefix(form)?.strip_prefix('(')?.strip_suffix(')')?;
    let (mut depth, mut quoted) = (0i32, false);
    for c in inner.bytes() {
        match c {
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'(' => depth += 1,
            b')' => depth -= 1,
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    Some(inner)
}

/// One text for a value that is any of `values`.
fn union(values: impl IntoIterator<Item = Name>, form: &str) -> Name {
    let mut every: Vec<Name> = Vec::new();
    for value in values {
        match enclosed(&value, form) {
            Some(inner) => every.extend(split(inner, ',').into_iter().map(Name::from)),
            None => every.push(value),
        }
    }
    let mut seen = HashSet::new();
    every.retain(|value| seen.insert(value.clone()));
    match every.len() {
        0 => "?".into(),
        1 => every.remove(0),
        _ => {
            let text = format!("{form}({})", every.join(","));
            if text.len() > LONGEST { "?".into() } else { text.into() }
        }
    }
}

/// A value checked one way and the other, as one value: x and `!n(i,x,C)` are `!p(i,x,C)`.
fn rejoined(one: &str, other: &str) -> Option<String> {
    if one == other {
        return Some(one.to_string());
    }
    // The check, and whether it held: yes, no, or either (`!p`).
    let check = |text: &str| -> Option<([String; 3], Option<bool>)> {
        let either = enclosed(text, "!p");
        let (how, rest) = either.or_else(|| enclosed(text, "!n"))?.split_once(',')?;
        let parts = split(rest, ',');
        let (how, held) = match how {
            "x" => ("i", false),
            "X" => ("I", false),
            "G" => ("g", false),
            "C" => ("c", false),
            how => (how, true),
        };
        Some(([how.to_string(), parts.first()?.to_string(), parts.get(1..)?.join(",")], either.is_none().then_some(held)))
    };
    let (first, second) = (check(one), check(other));
    for (known, other) in [(&first, other), (&second, one)] {
        if let Some(([how, of, by], held)) = known {
            if of == other {
                // What it is not adds nothing to what it may be.
                return Some(if *held == Some(false) { other.to_string() } else { format!("!p({how},{of},{by})") });
            }
        }
    }
    if let (Some((first, _)), Some((second, _))) = (&first, &second) {
        if first == second {
            return Some(format!("!p({})", first.join(",")));
        }
    }
    // A second check of what a first one left: `elif`. One that held one way only is not folded in, or it would add what it ruled out.
    // A check by a function is: any call in a condition may be one, but few are, and the text would double each time.
    for (known, other) in [(&first, other), (&second, one)] {
        let Some(([how, of, by], held)) = known else { continue };
        if (held.is_none() || how == "g") && (of.starts_with("!n(") || of.starts_with("!p(")) {
            if let Some(of) = rejoined(of, other) {
                return Some(if *held == Some(false) { of } else { format!("!p({how},{of},{by})") });
            }
        }
    }
    None
}

/// The values a name may hold where ways through the code meet.
fn met(values: Vec<Name>) -> Name {
    let mut every: Vec<Name> = Vec::new();
    for value in values {
        match enclosed(&value, "!u") {
            Some(inner) => every.extend(split(inner, ',').into_iter().map(Name::from)),
            None => every.push(value),
        }
    }
    let mut at = 0;
    while at < every.len() {
        match (at + 1..every.len()).find_map(|next| Some((next, rejoined(&every[at], &every[next])?))) {
            Some((next, text)) => {
                every.remove(next);
                every[at] = text.into();
                at = 0;
            }
            None => at += 1,
        }
    }
    union(every, "!u")
}

fn held(text: String) -> Name {
    if text.len() > LONGEST { "?".into() } else { text.into() }
}

impl<'a> Reader<'a, '_> {
    fn str(&self, node: Node) -> &'a str {
        std::str::from_utf8(&self.text[node.byte_range()]).unwrap_or("")
    }

    fn top(&mut self) -> &mut Level {
        self.levels.last_mut().expect("a level is open while reading")
    }

    fn kind(&self) -> Kind {
        self.levels.last().map_or(Kind::Module, |level| level.kind)
    }

    // Definitions.

    /// Numbers classes and functions in the order they are written.
    fn scan(&mut self, node: Node<'a>, above: Option<usize>, counts: &mut HashMap<String, usize>) {
        for child in children(node) {
            match child.kind() {
                "function_definition" | "class_definition" => {
                    let Some(name) = child.child_by_field_name("name") else { continue };
                    let (at, text) = (name.start_byte(), self.str(name).to_string());
                    let count = counts.entry(text.clone()).or_insert(0);
                    *count += 1;
                    let tag = if *count == 1 { text.clone() } else { format!("{text}~{count}") };
                    let index = self.defs.len();
                    self.def_at.insert(at, index);
                    self.tag_at.insert(tag.clone(), index);
                    self.tags.push(tag);
                    self.defs.push(Def { at, name: text, kind: if child.kind() == "class_definition" { 'C' } else { 'F' }, above, written: String::new() });
                    if let Some(body) = child.child_by_field_name("body") {
                        self.scan(body, Some(index), counts);
                    }
                }
                "decorated_definition" | "block" | "if_statement" | "elif_clause" | "else_clause" | "for_statement" | "while_statement" | "try_statement" | "except_clause" | "except_group_clause" | "finally_clause"
                | "with_statement" | "match_statement" | "case_clause" | "ERROR" => self.scan(child, above, counts),
                _ => {}
            }
        }
    }

    fn finish(mut self) -> Read {
        let mut written: Vec<(usize, String)> = Vec::new();
        for (&def, head) in &self.classes {
            let fields: Vec<String> = self.fields.iter().filter(|field| field.class == def).map(|field| format!("{}{}", field.name, field.of)).collect();
            let mut seen = HashSet::new();
            let fields: Vec<String> = fields.into_iter().filter(|field| seen.insert(field.clone())).collect();
            let [flags, params, bases, decorators] = head;
            let mut text = self.packed(&["C", flags, params, bases, decorators, &fields.join(",")]);
            if text.len() > LONGEST_WRITTEN {
                // Too long with every value: those that name calls go.
                let fields: Vec<String> = fields.iter().map(|field| if field.contains('#') { format!("{}=?", &field[..field.find(['=', ':']).unwrap_or(0)]) } else { field.clone() }).collect();
                text = self.pack(&["C", flags, params, bases, decorators, &fields.join(",")], 5);
            }
            // Its methods' parameters are named within the class, so the text stays when other classes come and go.
            let mut counts: HashMap<&str, usize> = HashMap::new();
            for (method, _) in self.defs.iter().enumerate().filter(|(_, method)| method.above == Some(def) && method.kind == 'F') {
                let name = &*self.defs[method].name;
                let count = counts.entry(name).or_insert(0);
                *count += 1;
                if text.contains('^') {
                    let nth = if *count == 1 { String::new() } else { format!("~{count}") };
                    text = text.replace(&format!("^{}/", self.tags[method]), &format!("^.{name}{nth}/"));
                }
            }
            written.push((def, text));
        }
        for (&def, function) in &self.functions {
            let [params, given, returned, decorators] = &function.head;
            let list = |values: &[Name]| if values.len() > 12 { "?".to_string() } else { values.join(",") };
            let text = self.pack(&["F", &function.flags, params, given, returned, decorators, &list(&function.returns), &list(&function.yields), &function.globals.join(",")], 6);
            written.push((def, text.replace(&format!("^{}/", self.tags[def]), "^/")));
        }
        for (&def, (of, values, caught)) in &self.variables {
            let mut seen = HashSet::new();
            let values: Vec<&str> = values.iter().map(|value| &**value).filter(|value| seen.insert(value.to_string())).collect();
            let flags = if values.is_empty() && of.is_empty() { "d" } else if *caught { "h" } else { "" };
            written.push((def, self.pack(&["V", flags, of, &if values.len() > 12 { "?".to_string() } else { values.join(",") }], 3)));
        }
        for (def, text) in written {
            self.defs[def].written = text;
        }
        let mut calls: Vec<(usize, String, String)> = self.exprs.into_values().collect();
        calls.sort();
        Read { defs: self.defs, calls, imports: self.imports, places: self.places.into_iter().collect() }
    }

    /// Joins the parts of a definition and lists the calls their values name, as long as that is.
    fn packed(&self, parts: &[&str]) -> String {
        let mut order: Vec<usize> = Vec::new();
        let mut out = String::new();
        for (at, part) in parts.iter().enumerate() {
            if at > 0 {
                out.push(';');
            }
            renumber(part, &mut order, &mut out);
        }
        // The list grows while calls that name further calls are written.
        let mut at = 0;
        while at < order.len() && out.len() <= 4 * LONGEST_WRITTEN {
            out.push(';');
            match self.exprs.get(&order[at]) {
                Some((_, text, _)) => {
                    let (of, given) = text.split_once(';').unwrap_or((text, ""));
                    renumber(&format!("{of}({given})"), &mut order, &mut out);
                }
                None => out.push('?'),
            }
            at += 1;
        }
        out
    }

    /// `packed`, without the parts from `values` on when that grows too long.
    fn pack(&self, parts: &[&str], values: usize) -> String {
        let text = self.packed(parts);
        if text.len() <= LONGEST_WRITTEN {
            return text;
        }
        let short: Vec<&str> = parts.iter().enumerate().map(|(at, part)| if at < values || part.is_empty() { part } else { "?" }).collect();
        renumbered_away(&short.join(";"))
    }
}

/// Copies `text`, giving each call it names (`#4`) its place in `order`.
fn renumber(text: &str, order: &mut Vec<usize>, out: &mut String) {
    let mut rest = text;
    while let Some(at) = rest.find('#') {
        out.push_str(&rest[..=at]);
        rest = &rest[at + 1..];
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        let call = rest[..end].parse().unwrap_or(usize::MAX);
        let index = order.iter().position(|&known| known == call).unwrap_or_else(|| {
            order.push(call);
            order.len() - 1
        });
        out.push_str(&index.to_string());
        rest = &rest[end..];
    }
    out.push_str(rest);
}

/// `text` with every call it names unknown.
fn renumbered_away(text: &str) -> String {
    let mut out = String::new();
    let mut parts = text.split('#');
    out.push_str(parts.next().unwrap_or(""));
    for part in parts {
        out.push('?');
        out.push_str(part.trim_start_matches(|c: char| c.is_ascii_digit()));
    }
    out
}

// Values of names while walking.
impl<'a> Reader<'a, '_> {
    fn put(&mut self, key: &str, value: Option<Name>) {
        let level = self.top();
        let key: Name = key.into();
        let before = level.store(&key, value);
        level.log.push((key, before));
    }

    /// Drops what is known of the members and elements of `key`.
    fn forget(&mut self, key: &str) {
        if self.top().parts == 0 {
            return;
        }
        for next in ['.', '['] {
            let start = format!("{key}{next}");
            let known: Vec<Name> = self.top().vars.range::<str, _>((std::ops::Bound::Included(start.as_str()), std::ops::Bound::Unbounded)).map(|(key, _)| key.clone()).take_while(|key| key.starts_with(&start)).collect();
            for key in known {
                self.put(&key, None);
            }
        }
    }

    /// The value a name holds here. None for a name of the file's top level, seen from inside a function, and for one not bound yet.
    fn name(&self, name: &str) -> Option<&Name> {
        let mut inside = true;
        for level in self.levels.iter().rev() {
            // Functions do not see the names of the class around them.
            if inside || !matches!(level.kind, Kind::Class(_)) {
                if let Some(value) = level.vars.get(name) {
                    return Some(value);
                }
            }
            inside = inside && level.kind == Kind::Inner;
        }
        None
    }

    /// What changed since `mark`, as it stands.
    fn since(&self, mark: usize) -> Changes {
        let level = self.levels.last().expect("a level is open while reading");
        let vars = level.log[mark..].iter().map(|(key, _)| (key.clone(), level.vars.get(key).cloned())).collect();
        Changes { vars, dead: level.dead }
    }

    fn mark(&mut self) -> usize {
        self.top().log.len()
    }

    /// Takes back every change since `mark` and returns them.
    fn undo(&mut self, mark: usize, dead: bool) -> Changes {
        let changes = self.since(mark);
        let level = self.top();
        while level.log.len() > mark {
            if let Some((key, before)) = level.log.pop() {
                level.store(&key, before);
            }
        }
        level.dead = dead;
        changes
    }

    /// Goes on from where any of `ways` ends.
    fn merge(&mut self, ways: Vec<Changes>) {
        let live: Vec<&Changes> = ways.iter().filter(|way| !way.dead).collect();
        if live.is_empty() {
            // Code after it does not run. It is read with the last values.
            if let Some(last) = ways.last() {
                for (key, value) in last.vars.clone() {
                    self.put(&key, value);
                }
            }
            self.top().dead = true;
            return;
        }
        let keys: std::collections::BTreeSet<Name> = live.iter().flat_map(|way| way.vars.keys().cloned()).collect();
        for key in keys {
            let before = self.top().vars.get(&key).cloned();
            let values: Vec<Option<Name>> = live.iter().map(|way| way.vars.get(&key).cloned().unwrap_or_else(|| before.clone())).collect();
            // A member not known better on one way is as declared after both.
            let value = match key.contains(['.', '[']) && values.iter().any(Option::is_none) {
                true => None,
                false => Some(values.into_iter().flatten().collect::<Vec<_>>()).filter(|values| !values.is_empty()).map(met),
            };
            if value != before {
                self.put(&key, value);
            }
        }
    }

    /// Runs `walk` twice: each time from the same values, with what `split` narrows, and goes on from both ends.
    fn fork(&mut self, one: impl FnOnce(&mut Self), other: impl FnOnce(&mut Self)) {
        let (mark, dead) = (self.mark(), self.top().dead);
        one(self);
        let first = self.undo(mark, dead);
        other(self);
        let second = self.undo(mark, dead);
        self.merge(vec![first, second]);
    }

    /// Records a value given to a name.
    fn assign_name(&mut self, name: &str, at: usize, value: Name) {
        let value = match self.top().declared.get(name) {
            Some(of) => held(format!("!a({of},{value})")),
            None => value,
        };
        self.forget(name);
        self.top().assigned.push((name.into(), at, value.clone()));
        self.outer(name, &value);
        self.put(name, Some(value));
    }

    /// A value given to a name a function declares global.
    fn outer(&mut self, name: &str, value: &str) {
        if let (Kind::Function(def), true, 0) = (self.kind(), self.top().globals.contains(name), self.unread) {
            let set = format!("{name}={value}");
            if let Some(function) = self.functions.get_mut(&def).filter(|function| !function.globals.contains(&set)) {
                function.globals.push(set);
            }
        }
    }

    /// Gives `value` to an assignment's target.
    fn assign(&mut self, target: Node<'a>, value: &Name) {
        match target.kind() {
            "identifier" => {
                let name = self.str(target);
                match self.kind() {
                    Kind::Module if self.unread == 0 => self.variable(target, None, Some(value.clone())),
                    Kind::Module => self.variable(target, None, None),
                    Kind::Class(class) if self.unread == 0 => {
                        self.place(target, &format!("${}", self.tags[class]));
                        self.fields.push(Field { class, name: name.to_string(), of: format!("={value}") });
                    }
                    _ => {}
                }
                self.assign_name(name, target.start_byte(), value.clone());
            }
            "attribute" => {
                let (Some(object), Some(member)) = (target.child_by_field_name("object"), target.child_by_field_name("attribute")) else { return };
                let of = self.value(object);
                self.place(member, &of);
                self.field(object, member, &format!("={value}"));
                if let Some(key) = self.key(target) {
                    self.forget(&key);
                    let member = self.str(member);
                    self.put(&key, Some(held(format!("!a({of}.{member},{value})"))));
                }
            }
            "subscript" => {
                let _ = self.value(target);
                if let Some(key) = self.key(target) {
                    self.forget(&key);
                    self.put(&key, Some(value.clone()));
                }
            }
            "pattern_list" | "tuple_pattern" | "list_pattern" => {
                let targets = children(target);
                let parts = enclosed(value, "").map(|inner| split(inner, ',')).filter(|parts| parts.len() == targets.len() && parts.iter().all(|part| !part.starts_with('*')));
                let starred = targets.iter().position(|target| target.kind() == "list_splat_pattern");
                for (at, target) in targets.iter().enumerate() {
                    let part = match &parts {
                        Some(parts) if starred.is_none() => held(parts[at].to_string()),
                        // After a starred target, places are counted from the end.
                        _ if starred == Some(at) => held(format!("[!e({value})]")),
                        _ if starred.is_some_and(|star| at > star) => held(format!("!v(-{}/{},{value})", targets.len() - at, targets.len())),
                        _ => held(format!("!v({at}/{},{value})", targets.len())),
                    };
                    self.assign(*target, &part);
                }
            }
            "list_splat_pattern" | "parenthesized_expression" => {
                if let Some(inner) = target.named_child(0) {
                    self.assign(inner, value);
                }
            }
            _ => {}
        }
    }

    /// A top-level variable's written type or value.
    fn variable(&mut self, target: Node<'a>, of: Option<&str>, value: Option<Name>) {
        let at = target.start_byte();
        let index = *self.def_at.entry(at).or_insert(self.defs.len());
        if index == self.defs.len() {
            let name = std::str::from_utf8(&self.text[target.byte_range()]).unwrap_or("").to_string();
            self.defs.push(Def { at, name, kind: 'V', above: None, written: String::new() });
        }
        let known = self.variables.entry(index).or_default();
        known.2 = self.caught;
        if let Some(of) = of {
            known.0 = of.to_string();
        }
        known.1.extend(value);
    }

    /// Notes what the attribute asked for is an attribute of, where it is named. A place read again (a loop) keeps the last value, as calls do.
    fn place(&mut self, name: Node<'a>, of: &str) {
        if self.member == Some(self.str(name)) {
            self.places.insert(name.start_byte(), of.to_string());
        }
    }

    /// Records what a method sets on its own instance or class.
    fn field(&mut self, object: Node<'a>, member: Node<'a>, of: &str) {
        let (Some((class, _)), true) = (self.class, self.unread == 0) else { return };
        let level = self.levels.last().expect("a level is open while reading");
        if matches!(level.kind, Kind::Function(_)) && object.kind() == "identifier" && level.this.as_deref() == Some(self.str(object)) {
            self.fields.push(Field { class, name: format!(".{}", self.str(member)), of: of.to_string() });
        }
    }

    /// The text under which what is known of a name, a member of one or an element of one is kept.
    fn key(&self, node: Node<'a>) -> Option<String> {
        match node.kind() {
            "identifier" => Some(self.str(node).to_string()),
            "attribute" => Some(format!("{}.{}", self.key(node.child_by_field_name("object")?)?, self.str(node.child_by_field_name("attribute")?))),
            "subscript" => {
                let index = node.child_by_field_name("subscript")?;
                let text = self.str(index);
                let literal = matches!(index.kind(), "integer" | "string") && text.len() < 40 && !text.contains(['\\', '{']);
                literal.then_some(())?;
                Some(format!("{}[{}]", self.key(node.child_by_field_name("value")?)?, text.replace('\'', "\"")))
            }
            "parenthesized_expression" => self.key(node.named_child(0)?),
            _ => None,
        }
    }
}

// Expressions.
impl<'a> Reader<'a, '_> {
    fn value(&mut self, node: Node<'a>) -> String {
        if self.depth >= DEEPEST {
            return "?".to_string();
        }
        self.depth += 1;
        let text = self.value_of(node);
        self.depth -= 1;
        text
    }

    fn value_of(&mut self, node: Node<'a>) -> String {
        match node.kind() {
            "identifier" => {
                let name = self.str(node);
                self.name(name).map_or_else(|| name.to_string(), |value| value.to_string())
            }
            "attribute" => {
                let (Some(object), Some(member)) = (node.child_by_field_name("object"), node.child_by_field_name("attribute")) else { return "?".to_string() };
                let of = self.value(object);
                self.place(member, &of);
                if let Some(known) = self.known(node) {
                    return known;
                }
                format!("{of}.{}", self.str(member))
            }
            "subscript" => {
                let Some(of) = node.child_by_field_name("value") else { return "?".to_string() };
                let of = self.value(of);
                let mut walker = node.walk();
                let indexes: Vec<Node> = node.children_by_field_name("subscript", &mut walker).collect();
                let indexes: Vec<String> = indexes.into_iter().map(|index| self.short(index)).collect();
                if let Some(known) = self.known(node) {
                    return known;
                }
                format!("{of}[{}]", indexes.join(","))
            }
            "call" => self.call(node),
            "list_splat" => node.named_child(0).map_or("?".to_string(), |inner| self.value(inner)),
            "string" => self.string(node),
            "concatenated_string" => {
                let parts: Vec<String> = children(node).into_iter().map(|part| self.value(part)).collect();
                if parts.first().is_some_and(|part| part == "'b") { "'b" } else { "'s" }.to_string()
            }
            "integer" => {
                let text = self.str(node);
                match text.bytes().all(|c| c.is_ascii_digit()) && text.len() < 10 {
                    true => text.to_string(),
                    false => if text.ends_with(['j', 'J']) { "'j" } else { "'i" }.to_string(),
                }
            }
            "float" => if self.str(node).ends_with(['j', 'J']) { "'j" } else { "'d" }.to_string(),
            "true" => "'t".to_string(),
            "false" => "'f".to_string(),
            "none" => "'n".to_string(),
            "ellipsis" => "'e".to_string(),
            "parenthesized_expression" | "type" | "interpolation" => match children(node).first() {
                Some(&inner) => self.value(inner),
                None => "?".to_string(),
            },
            "tuple" | "expression_list" | "pattern_list" => {
                let parts: Vec<String> = children(node).into_iter().map(|part| self.item(part)).collect();
                match parts.len() {
                    0..=12 => format!("({})", parts.join(",")),
                    _ => format!("(*[{}])", union(parts.into_iter().map(|part| if part.starts_with('*') { "?".into() } else { part.into() }), "!j")),
                }
            }
            "list" | "set" => {
                let (open, close) = if node.kind() == "list" { ('[', ']') } else { ('{', '}') };
                let parts: Vec<Name> = children(node).into_iter().map(|part| self.item(part).into()).collect();
                format!("{open}{}{close}", if parts.is_empty() { String::new() } else { few(parts) })
            }
            "dictionary" => {
                let (mut keys, mut values): (Vec<Name>, Vec<Name>) = Default::default();
                for part in children(node) {
                    match (part.child_by_field_name("key"), part.child_by_field_name("value")) {
                        (Some(key), Some(value)) => {
                            keys.push(self.short(key).into());
                            values.push(self.short(value).into());
                        }
                        _ => {
                            let of = children(part).first().map_or("?".to_string(), |&inner| self.short(inner));
                            keys.push(format!("!v(k,{of})").into());
                            values.push(format!("!v(v,{of})").into());
                        }
                    }
                }
                if keys.is_empty() { "{:}".to_string() } else { format!("{{:{},{}}}", few(keys), few(values)) }
            }
            "list_comprehension" | "set_comprehension" | "generator_expression" | "dictionary_comprehension" => self.comprehension(node),
            "conditional_expression" => {
                let parts = children(node);
                let [then, condition, other] = parts[..] else { return "?".to_string() };
                self.condition(condition);
                let (mut first, mut second) = (String::new(), String::new());
                self.fork(
                    |this| {
                        this.narrow(condition, true);
                        first = this.short(then);
                    },
                    |this| {
                        this.narrow(condition, false);
                        second = this.short(other);
                    },
                );
                match always(self, condition) {
                    Some(true) => first,
                    Some(false) => second,
                    None => met(vec![first.into(), second.into()]).to_string(),
                }
            }
            "boolean_operator" => {
                let (Some(left), Some(right), Some(op)) = (node.child_by_field_name("left"), node.child_by_field_name("right"), node.child_by_field_name("operator")) else { return "?".to_string() };
                let first = self.short(left);
                let mut second = String::new();
                let and = op.kind() == "and";
                self.fork(
                    |_| {},
                    |this| {
                        this.narrow(left, and);
                        second = this.short(right);
                    },
                );
                format!("!b({},{first},{second})", op.kind())
            }
            "not_operator" => {
                self.walk(node);
                "'o".to_string()
            }
            "comparison_operator" => {
                let mut walker = node.walk();
                let ops: Vec<Node> = node.children_by_field_name("operators", &mut walker).collect();
                let parts: Vec<String> = children(node).into_iter().map(|part| self.short(part)).collect();
                match (&ops[..], &parts[..]) {
                    ([op], [left, right]) if matches!(op.kind(), "==" | "!=" | "<" | "<=" | ">" | ">=") => format!("!b({},{left},{right})", op.kind()),
                    _ => "'o".to_string(),
                }
            }
            "binary_operator" => {
                let (Some(left), Some(right), Some(op)) = (node.child_by_field_name("left"), node.child_by_field_name("right"), node.child_by_field_name("operator")) else { return "?".to_string() };
                let (left, right) = (self.short(left), self.short(right));
                let is_text = |of: &str| of.starts_with('"') || of == "'s";
                // Text put together or filled in is text.
                match op.kind() {
                    "+" if is_text(&left) && is_text(&right) => "'s".to_string(),
                    "%" if is_text(&left) && (is_text(&right) || right.starts_with(['(', '{'])) => "'s".to_string(),
                    op => format!("!b({op},{left},{right})"),
                }
            }
            "unary_operator" => {
                let of = node.child_by_field_name("argument").map_or("?".to_string(), |of| self.short(of));
                let op = node.child(0).map_or("-", |op| op.kind());
                match of.bytes().all(|c| c.is_ascii_digit()) {
                    true if op == "-" => format!("-{of}"),
                    true => "'i".to_string(),
                    false => format!("!o({op},{of})"),
                }
            }
            "await" => match children(node).first() {
                Some(&inner) => format!("!w({})", self.value(inner)),
                None => "?".to_string(),
            },
            "lambda" => self.lambda(node, None),
            "named_expression" => {
                let (Some(name), Some(value)) = (node.child_by_field_name("name"), node.child_by_field_name("value")) else { return "?".to_string() };
                let value: Name = self.short(value).into();
                self.assign_name(self.str(name), name.start_byte(), value.clone());
                value.to_string()
            }
            "yield" => {
                let from = node.child(1).is_some_and(|word| word.kind() == "from");
                let of = children(node).first().map_or("'n".to_string(), |&inner| self.short(inner));
                self.top().yields.push(if from { format!("!e({of})") } else { of.clone() }.into());
                match self.kind() {
                    _ if from => format!("!v(r,{of})"),
                    // What is sent in, if the function's written type says it.
                    Kind::Function(def) if !self.functions[&def].head[2].is_empty() => format!("!v(s,!t({}))", self.functions[&def].head[2]),
                    _ => "?".to_string(),
                }
            }
            "slice" => {
                self.walk(node);
                "':".to_string()
            }
            _ => {
                self.walk(node);
                "?".to_string()
            }
        }
    }

    /// Reads the parts of an expression whose own value is of no use.
    fn walk(&mut self, node: Node<'a>) {
        for child in children(node) {
            self.value(child);
        }
    }

    /// A value short enough to stand inside another.
    fn short(&mut self, node: Node<'a>) -> String {
        let text = self.value(node);
        if text.len() > LONGEST { "?".to_string() } else { text }
    }

    /// An element of a tuple, list or argument list.
    fn item(&mut self, node: Node<'a>) -> String {
        match node.kind() {
            "list_splat" | "dictionary_splat" => {
                let of = children(node).first().map_or("?".to_string(), |&inner| self.short(inner));
                format!("{}{of}", if node.kind() == "list_splat" { "*" } else { "**" })
            }
            // The grammar puts the star of `[*f(x).y]`, alone in its brackets, on the first name: `(*f)(x).y`.
            _ => {
                let first = std::iter::successors(Some(node), |node| ["function", "object", "value"].iter().find_map(|field| node.child_by_field_name(field))).last();
                format!("{}{}", if first.is_some_and(|first| first.kind() == "list_splat") { "*" } else { "" }, self.short(node))
            }
        }
    }

    /// What is known here of a member or element, better than what its owner says.
    fn known(&self, node: Node<'a>) -> Option<String> {
        let level = self.levels.last()?;
        (level.parts > 0).then_some(())?;
        level.vars.get(self.key(node)?.as_str()).map(|value| value.to_string())
    }

    fn string(&mut self, node: Node<'a>) -> String {
        let parts = children(node);
        for part in parts.iter().filter(|part| part.kind() == "interpolation") {
            self.walk(*part);
        }
        let start = parts.first().map_or("", |start| self.str(*start));
        if start.contains(['b', 'B']) {
            return "'b".to_string();
        }
        match parts[..] {
            [_, _] => "\"\"".to_string(),
            [_, content, _] if content.kind() == "string_content" && !start.contains(['f', 'F', 't', 'T']) => {
                let text = self.str(content);
                let plain = text.len() <= 100 && text.bytes().all(|c| (b' '..0x7f).contains(&c) && !matches!(c, b'"' | b'\\' | b'#' | b';'));
                if plain { format!("\"{text}\"") } else { "'s".to_string() }
            }
            _ => "'s".to_string(),
        }
    }

    fn call(&mut self, node: Node<'a>) -> String {
        let (Some(function), Some(list)) = (node.child_by_field_name("function"), node.child_by_field_name("arguments")) else { return "?".to_string() };
        let function = if function.kind() == "list_splat" { function.named_child(0).unwrap_or(function) } else { function };
        // The call of a call's result has no name of its own.
        let name = match function.kind() {
            "attribute" => function.child_by_field_name("attribute"),
            "identifier" => Some(function),
            _ => None,
        };
        let number = name.and_then(|name| self.numbers.get(&name.start_byte())).copied();
        let shadowed = function.kind() == "identifier" && self.name(self.str(function)).is_some();
        let of = self.value(function);
        let mut given: Vec<String> = Vec::new();
        match list.kind() {
            "argument_list" => {
                for part in children(list) {
                    let place = given.len();
                    let one = match part.kind() {
                        "keyword_argument" => {
                            let (Some(name), Some(value)) = (part.child_by_field_name("name"), part.child_by_field_name("value")) else { continue };
                            let name = self.str(name);
                            format!("{name}={}", self.argument(value, number.map(|number| (number, name.to_string()))))
                        }
                        _ => self.argument(part, number.map(|number| (number, place.to_string()))),
                    };
                    given.push(one);
                }
            }
            _ => given.push(self.short(list)),
        }
        // super() is the instance or class of the method around it, looked at from after its class.
        let special = match (&*of, &given[..], self.class) {
            ("super", [], Some((class, itself))) if !shadowed => Some(format!("!s({},{})", self.tags[class], if itself { 'c' } else { 'i' })),
            ("super", [after, of], _) if !shadowed => Some(format!("!S({after},{of})")),
            _ => None,
        };
        let given = given.join(",");
        if let (Some(number), Some(name)) = (number, name) {
            let refers = if function.kind() == "identifier" { self.refers(self.str(function), &of) } else { String::new() };
            self.exprs.insert(number, (name.start_byte(), format!("{of};{given}"), refers));
        }
        match (special, number) {
            (Some(special), _) => special,
            (None, Some(number)) => format!("#{number}"),
            (None, None) => format!("{of}({given})"),
        }
    }

    /// What a called name is defined or imported as: what of that its value still is, or all when it has another value by now (`x = wrap(x)`). Empty when its value says it.
    fn refers(&self, name: &str, value: &str) -> String {
        for level in self.levels.iter().rev() {
            let every: Vec<Name> = level.refers.iter().filter(|(of, _)| &**of == name).map(|(_, value)| value.clone()).collect();
            if !every.is_empty() && (level.kind != Kind::Module || value != name) {
                let parts = enclosed(value, "!u").map_or(vec![value], |inner| split(inner, ','));
                let held: Vec<Name> = every.iter().filter(|one| parts.contains(&&***one)).cloned().collect();
                let of = union(if held.is_empty() { every } else { held }, "!u");
                return if &*of == value { String::new() } else { of.to_string() };
            }
            if level.vars.contains_key(name) {
                break;
            }
        }
        String::new()
    }

    fn argument(&mut self, node: Node<'a>, place: Option<(usize, String)>) -> String {
        match node.kind() {
            "lambda" => {
                let text = self.lambda(node, place);
                if text.len() > LONGEST { "?".to_string() } else { text }
            }
            _ => self.item(node),
        }
    }

    /// `place`: the call a lambda is written in and as which argument, which says what its parameters are.
    fn lambda(&mut self, node: Node<'a>, place: Option<(usize, String)>) -> String {
        let mut names: Vec<(&str, Name)> = Vec::new();
        for (at, param) in node.child_by_field_name("parameters").map(children).unwrap_or_default().into_iter().enumerate() {
            let own = || match &place {
                Some((call, argument)) => format!("!h({call},{argument},{at})").into(),
                None => "?".into(),
            };
            match param.kind() {
                "identifier" => names.push((self.str(param), own())),
                "default_parameter" => {
                    let (Some(name), Some(value)) = (param.child_by_field_name("name"), param.child_by_field_name("value")) else { continue };
                    let value = self.short(value);
                    names.push((self.str(name), value.into()));
                }
                _ => names.extend(param.named_child(0).map(|name| (self.str(name), "?".into()))),
            }
        }
        let mut inner = level(Kind::Inner);
        inner.this = self.top().this.clone();
        self.levels.push(inner);
        let count = names.len();
        for (name, value) in names {
            self.put(name, Some(value));
        }
        let body = node.child_by_field_name("body").map_or("?".to_string(), |body| self.short(body));
        self.levels.pop();
        format!("!l({count},{body})")
    }

    fn comprehension(&mut self, node: Node<'a>) -> String {
        let parts = children(node);
        self.levels.push(level(Kind::Inner));
        for part in &parts {
            match part.kind() {
                "for_in_clause" => {
                    let (Some(left), Some(right)) = (part.child_by_field_name("left"), part.child_by_field_name("right")) else { continue };
                    let of = self.short(right);
                    let one: Name = format!("{}({of})", if is_async(*part) { "!E" } else { "!e" }).into();
                    self.assign(left, &one);
                }
                "if_clause" => {
                    if let Some(condition) = part.named_child(0) {
                        self.condition(condition);
                        self.narrow(condition, true);
                    }
                }
                _ => {}
            }
        }
        let body = node.child_by_field_name("body");
        let text = match (node.kind(), body) {
            ("dictionary_comprehension", Some(pair)) => {
                let (key, value) = (pair.child_by_field_name("key"), pair.child_by_field_name("value"));
                let (key, value) = (key.map_or("?".to_string(), |key| self.short(key)), value.map_or("?".to_string(), |value| self.short(value)));
                format!("{{:{key},{value}}}")
            }
            (kind, Some(body)) => {
                let one = self.short(body);
                match kind {
                    "list_comprehension" => format!("[{one}]"),
                    "set_comprehension" => format!("{{{one}}}"),
                    _ => format!("!g({one})"),
                }
            }
            _ => "?".to_string(),
        };
        self.levels.pop();
        text
    }

    /// Reads a condition. What a part says of a name goes no further than the parts after it: `narrow` says it to what follows. A name the condition assigns keeps its value.
    fn condition(&mut self, node: Node<'a>) {
        match node.kind() {
            "boolean_operator" => {
                let (Some(left), Some(right), Some(op)) = (node.child_by_field_name("left"), node.child_by_field_name("right"), node.child_by_field_name("operator")) else { return };
                self.condition(left);
                let (mark, dead, from) = (self.mark(), self.top().dead, self.top().assigned.len());
                self.narrow(left, op.kind() == "and");
                self.condition(right);
                let assigned: Vec<Name> = self.top().assigned[from..].iter().map(|(name, ..)| name.clone()).collect();
                let mut after = self.undo(mark, dead);
                after.vars.retain(|name, _| assigned.contains(name));
                self.merge(vec![Changes { dead, ..Changes::default() }, after]);
            }
            "not_operator" | "parenthesized_expression" => children(node).into_iter().for_each(|inner| self.condition(inner)),
            _ => drop(self.value(node)),
        }
    }

    /// Narrows names to what a condition says of them when it holds (`yes`) or does not.
    fn narrow(&mut self, node: Node<'a>, yes: bool) {
        match node.kind() {
            "parenthesized_expression" => {
                if let Some(inner) = node.named_child(0) {
                    self.narrow(inner, yes);
                }
            }
            "not_operator" => {
                if let Some(inner) = node.child_by_field_name("argument") {
                    self.narrow(inner, !yes);
                }
            }
            "boolean_operator" => {
                let (Some(left), Some(right), Some(op)) = (node.child_by_field_name("left"), node.child_by_field_name("right"), node.child_by_field_name("operator")) else { return };
                if (op.kind() == "and") == yes {
                    self.narrow(left, yes);
                    self.narrow(right, yes);
                } else {
                    self.fork(
                        |this| this.narrow(left, yes),
                        |this| {
                            this.narrow(left, !yes);
                            this.narrow(right, yes);
                        },
                    );
                }
            }
            "comparison_operator" => {
                // type(x) is C and x.__class__ is C.
                let mut walker = node.walk();
                let ops: Vec<&str> = node.children_by_field_name("operators", &mut walker).map(|op| op.kind()).collect();
                let parts = children(node);
                let ([op], [left, right]) = (&ops[..], &parts[..]) else { return };
                let same = matches!(*op, "is" | "==");
                let of = match left.kind() {
                    "call" => left.child_by_field_name("function").filter(|function| self.str(*function) == "type").and_then(|_| left.child_by_field_name("arguments")?.named_child(0)),
                    "attribute" => left.child_by_field_name("attribute").filter(|member| self.str(*member) == "__class__").and_then(|_| left.child_by_field_name("object")),
                    _ => None,
                };
                if let (Some(of), true, true) = (of, yes, same || matches!(*op, "is not" | "!=")) {
                    if same {
                        let class = self.short(*right);
                        self.narrow_to(of, "i", &class);
                    }
                }
            }
            "call" => {
                let (Some(function), Some(list)) = (node.child_by_field_name("function"), node.child_by_field_name("arguments")) else { return };
                let given = if list.kind() == "argument_list" { children(list) } else { Vec::new() };
                let Some(&of) = given.first() else { return };
                match (self.str(function), &given[..]) {
                    ("isinstance", [_, class]) => {
                        let class = self.short(*class);
                        self.narrow_to(of, if yes { "i" } else { "x" }, &class);
                    }
                    ("issubclass", [_, class]) => {
                        let class = self.short(*class);
                        self.narrow_to(of, if yes { "I" } else { "X" }, &class);
                    }
                    ("callable", [_]) => self.narrow_to(of, if yes { "c" } else { "C" }, ""),
                    (name, _) if matches!(function.kind(), "identifier" | "attribute") && !NO_GUARD.contains(&name) => {
                        let guard = self.short(function);
                        self.narrow_to(of, if yes { "g" } else { "G" }, &guard);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn narrow_to(&mut self, mut node: Node<'a>, how: &str, class: &str) {
        // `isinstance(x := f(), A)` says it of x.
        while let Some(inner) = match node.kind() {
            "parenthesized_expression" => node.named_child(0),
            "named_expression" => node.child_by_field_name("name"),
            _ => None,
        } {
            node = inner;
        }
        let Some(key) = self.key(node) else { return };
        let of = self.value(node);
        let text = format!("!n({how},{of},{class})");
        if text.len() <= LONGEST {
            self.put(&key, Some(text.into()));
        }
    }

    /// A written type, with names bound in functions and classes replaced and quotes taken off.
    fn written(&mut self, node: Node<'a>) -> String {
        let mut out = String::new();
        self.written_in(node, false, &mut out);
        if out.is_empty() || out.len() > LONGEST { "?".to_string() } else { out }
    }

    fn written_in(&mut self, node: Node<'a>, literal: bool, out: &mut String) {
        match node.kind() {
            "identifier" => out.push_str(&self.type_name(self.str(node))),
            "attribute" => {
                if let (Some(object), Some(member)) = (node.child_by_field_name("object"), node.child_by_field_name("attribute")) {
                    self.written_in(object, literal, out);
                    out.push('.');
                    out.push_str(self.str(member));
                }
            }
            "string" => {
                let text = self.string(node);
                match text.strip_prefix('"').and_then(|text| text.strip_suffix('"')).filter(|_| !literal) {
                    Some(text) => {
                        // Names in quotes are resolved as the same names outside.
                        let mut rest = text;
                        while let Some(at) = rest.find(|c: char| c.is_alphanumeric() || c == '_') {
                            let member = rest[..at].ends_with('.');
                            out.extend(rest[..at].chars().filter(|c| *c != ' '));
                            rest = &rest[at..];
                            let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
                            match &rest[..end] {
                                "None" => out.push_str("'n"),
                                word if member => out.push_str(word),
                                word => out.push_str(&self.type_name(word)),
                            }
                            rest = &rest[end..];
                        }
                        out.extend(rest.chars().filter(|c| *c != ' '));
                    }
                    None => out.push_str(&text),
                }
            }
            "concatenated_string" => out.push('?'),
            "parenthesized_expression" => {
                if let Some(inner) = node.named_child(0) {
                    self.written_in(inner, literal, out);
                }
            }
            "none" => out.push_str("'n"),
            "true" => out.push_str("'t"),
            "false" => out.push_str("'f"),
            "ellipsis" => out.push_str("'e"),
            "integer" => out.push_str(self.str(node)),
            "call" => {
                let _ = self.value(node);
                out.push('?');
            }
            "lambda" | "conditional_expression" => out.push('?'),
            _ => {
                let literal = literal || node.child(0).is_some_and(|of| self.str(of).ends_with("Literal"));
                let mut walker = node.walk();
                let every: Vec<Node> = node.children(&mut walker).filter(|child| !child.is_extra()).collect();
                // `A | B` as an operator and as a union type write the same.
                for child in every {
                    match child.is_named() {
                        true => self.written_in(child, literal, out),
                        false => {
                            // `Union[A, B,]`
                            if child.kind() == "]" && out.ends_with(',') {
                                out.pop();
                            }
                            out.push_str(child.kind());
                        }
                    }
                }
            }
        }
    }

    /// A name in a written type: as it is, unless a function or class around it binds it.
    fn type_name(&self, name: &str) -> String {
        for level in self.levels.iter().rev().filter(|level| level.kind != Kind::Module) {
            if let Some(value) = level.vars.get(name).filter(|value| value.starts_with(['@', '&', '!'])) {
                let known = self.def_kind(value) != Some('F');
                if known && !value.starts_with("!n") {
                    return value.to_string();
                }
            }
        }
        name.to_string()
    }

    fn def_kind(&self, value: &str) -> Option<char> {
        self.tag_at.get(value.strip_prefix('@')?).map(|&at| self.defs[at].kind)
    }
}

/// A pattern without what only wraps it: `(p)` is p.
fn bare(mut node: Node) -> Node {
    while node.kind() == "case_pattern" || node.kind() == "tuple_pattern" && node.child_count() == 3 && node.named_child_count() == 1 {
        let Some(inner) = node.named_child(0) else { break };
        node = inner;
    }
    node
}

/// The elements of a container, as few as tell whether they are of one type.
fn few(mut parts: Vec<Name>) -> String {
    let mut seen = HashSet::new();
    parts.retain(|part| seen.insert(part.clone()));
    parts.truncate(4);
    union(parts, "!j").to_string()
}

/// Whether a condition type checkers decide themselves holds.
fn always<'a>(reader: &Reader<'a, '_>, node: Node<'a>) -> Option<bool> {
    match node.kind() {
        "parenthesized_expression" => always(reader, node.named_child(0)?),
        "true" => Some(true),
        "false" => Some(false),
        "integer" => Some(reader.str(node) != "0"),
        "identifier" | "attribute" => (reader.str(node).rsplit('.').next() == Some("TYPE_CHECKING")).then_some(true),
        "not_operator" => always(reader, node.child_by_field_name("argument")?).map(|known| !known),
        "boolean_operator" => {
            let (left, right) = (always(reader, node.child_by_field_name("left")?), always(reader, node.child_by_field_name("right")?));
            let ends = node.child_by_field_name("operator")?.kind() == "or";
            match (left, right) {
                (Some(known), _) | (_, Some(known)) if known == ends => Some(ends),
                (Some(_), Some(_)) => Some(!ends),
                _ => None,
            }
        }
        "comparison_operator" => {
            let mut walker = node.walk();
            let ops: Vec<&str> = node.children_by_field_name("operators", &mut walker).map(|op| op.kind()).collect();
            let parts = children(node);
            let ([op], [left, right]) = (&ops[..], &parts[..]) else { return None };
            match (reader.str(*left), *op) {
                ("sys.version_info", ">=" | ">") if right.kind() == "tuple" => Some(true),
                ("sys.version_info", "<" | "<=") if right.kind() == "tuple" => Some(false),
                // Read as on a POSIX system. Which one is left open.
                ("os.name" | "sys.platform", "==" | "!=") => match reader.str(*right).trim_matches(['"', '\'']) {
                    "nt" | "win32" | "cygwin" => Some(*op == "!="),
                    "posix" => Some(*op == "=="),
                    _ => None,
                },
                _ => None,
            }
        }
        _ => None,
    }
}

// Statements.
impl<'a> Reader<'a, '_> {
    fn block(&mut self, node: Node<'a>) {
        for child in children(node) {
            self.statement(child);
        }
    }

    fn body_of(&mut self, node: Node<'a>, field: &str) {
        if let Some(body) = node.child_by_field_name(field) {
            self.block(body);
        }
    }

    fn statement(&mut self, node: Node<'a>) {
        match node.kind() {
            "expression_statement" => {
                for child in children(node) {
                    match child.kind() {
                        "assignment" => self.assignment(child),
                        "augmented_assignment" => {
                            let (Some(left), Some(right), Some(op)) = (child.child_by_field_name("left"), child.child_by_field_name("right"), child.child_by_field_name("operator")) else { continue };
                            let (first, second) = (self.short(left), self.short(right));
                            // `__all__ += [..]` tells nothing new of a top-level list.
                            if left.kind() == "identifier" {
                                let value = held(format!("!b({},{first},{second})", op.kind()));
                                self.assign_name(self.str(left), left.start_byte(), value);
                            }
                        }
                        _ => drop(self.value(child)),
                    }
                }
            }
            "function_definition" => self.function(node, Vec::new()),
            "class_definition" => self.class_definition(node, Vec::new()),
            "decorated_definition" => {
                let mut decorators = Vec::new();
                for child in children(node) {
                    match child.kind() {
                        "decorator" => decorators.extend(child.named_child(0).map(|of| self.short(of))),
                        "function_definition" => self.function(child, std::mem::take(&mut decorators)),
                        "class_definition" => self.class_definition(child, std::mem::take(&mut decorators)),
                        _ => {}
                    }
                }
            }
            "if_statement" => {
                let alternatives: Vec<Node> = children(node).into_iter().filter(|child| matches!(child.kind(), "elif_clause" | "else_clause")).collect();
                self.branches(node, &alternatives);
            }
            "while_statement" => {
                let Some(condition) = node.child_by_field_name("condition") else { return };
                self.looped(node, |this| {
                    this.condition(condition);
                    this.narrow(condition, true);
                });
                if always(self, condition) != Some(true) {
                    self.narrow(condition, false);
                }
            }
            "for_statement" => {
                let (Some(left), Some(right)) = (node.child_by_field_name("left"), node.child_by_field_name("right")) else { return };
                let of = self.short(right);
                let one: Name = format!("{}({of})", if is_async(node) { "!E" } else { "!e" }).into();
                self.looped(node, |this| this.assign(left, &one));
            }
            "break" | "break_statement" | "continue_statement" => {
                let changes = self.top().loops.last().map(|open| open.mark).map(|mark| self.since(mark));
                let breaks = node.kind() != "continue_statement";
                if let (Some(changes), Some(open)) = (changes, self.top().loops.last_mut()) {
                    if breaks { open.breaks.push(changes) } else { open.continues.push(changes) }
                }
                self.top().dead = true;
            }
            "try_statement" => self.attempt(node),
            "with_statement" => {
                let entered = if is_async(node) { "!C" } else { "!c" };
                let clauses = children(node).into_iter().filter(|child| child.kind() == "with_clause").flat_map(children);
                // `with (a as b, c as d):` may be read as one tuple.
                let items: Vec<Node> = clauses.filter_map(|item| item.child_by_field_name("value")).flat_map(|value| if value.kind() == "tuple" { children(value) } else { vec![value] }).collect();
                for item in items {
                    let alias = item.child_by_field_name("alias").filter(|_| item.kind() == "as_pattern");
                    match (alias.and_then(|alias| alias.named_child(0)), item.named_child(0)) {
                        (Some(target), Some(value)) => {
                            let of = self.short(value);
                            self.assign(target, &format!("{entered}({of})").into());
                        }
                        _ => drop(self.value(item)),
                    }
                }
                let dead = self.top().dead;
                self.body_of(node, "body");
                // What is entered may stop an exception, so the code after it can run.
                self.top().dead = dead;
            }
            "return_statement" => {
                let value = children(node).first().map_or("'n".to_string(), |&value| self.short(value));
                if self.unread == 0 {
                    self.top().returns.push(value.into());
                }
                self.top().dead = true;
            }
            "raise_statement" => {
                let parts = children(node);
                self.walk(node);
                let of = parts.first().map_or("", |of| self.str(of.child_by_field_name("function").unwrap_or(*of)));
                let level = self.top();
                level.raises.0 += 1;
                level.raises.1 += usize::from(of == "NotImplementedError");
                level.dead = true;
            }
            "assert_statement" => {
                if let Some((condition, said)) = children(node).split_first() {
                    self.condition(*condition);
                    said.iter().for_each(|said| drop(self.value(*said)));
                    self.narrow(*condition, true);
                }
            }
            "delete_statement" => {
                self.walk(node);
                let targets = children(node).into_iter().flat_map(|child| if child.kind() == "expression_list" { children(child) } else { vec![child] });
                for key in targets.filter_map(|target| self.key(target)).collect::<Vec<_>>() {
                    self.forget(&key);
                    self.put(&key, None);
                }
            }
            "global_statement" => {
                let names: Vec<Name> = children(node).into_iter().map(|name| self.str(name).into()).collect();
                self.top().globals.extend(names);
            }
            "import_statement" | "import_from_statement" | "future_import_statement" => self.import(node),
            "match_statement" => self.matched(node),
            "type_alias_statement" => {
                if let (Some(left), Some(right)) = (node.child_by_field_name("left").and_then(|left| left.named_child(0)), node.child_by_field_name("right")) {
                    let value = format!("!t({})", self.written(right));
                    if left.kind() == "identifier" {
                        self.assign_name(self.str(left), left.start_byte(), value.into());
                    }
                }
            }
            "block" | "ERROR" => self.block(node),
            _ => self.walk(node),
        }
    }

    fn assignment(&mut self, node: Node<'a>) {
        let of = node.child_by_field_name("type").map(|of| self.written(of));
        let mut targets: Vec<Node> = node.child_by_field_name("left").into_iter().collect();
        let mut right = node.child_by_field_name("right");
        while let Some(chained) = right.filter(|right| right.kind() == "assignment") {
            targets.extend(chained.child_by_field_name("left"));
            right = chained.child_by_field_name("right");
        }
        let value: Option<Name> = right.map(|right| self.short(right).into());
        let Some(of) = of else {
            for target in targets {
                self.assign(target, value.as_ref().unwrap_or(&"?".into()));
            }
            return;
        };
        let Some(&target) = targets.first() else { return };
        // `x: Final = v` and `x: ClassVar = v` leave the type to the value.
        let open = matches!(of.rsplit('.').next(), Some("Final" | "ClassVar"));
        let given = value.as_ref().filter(|_| open || of.ends_with("TypeAlias")).map_or(String::new(), |value| format!("={value}"));
        match target.kind() {
            "identifier" => {
                let name = self.str(target);
                match self.kind() {
                    Kind::Module => self.variable(target, Some(&of), value.clone().filter(|_| !given.is_empty())),
                    Kind::Class(class) if self.unread == 0 => {
                        self.place(target, &format!("${}", self.tags[class]));
                        self.fields.push(Field { class, name: name.to_string(), of: format!(":{of}{given}") });
                    }
                    _ => {}
                }
                if given.is_empty() {
                    self.top().declared.insert(name.into(), format!("!t({of})"));
                }
                match value {
                    Some(value) => self.assign_name(name, target.start_byte(), value),
                    // At the top level its own name says it.
                    None if self.kind() == Kind::Module => {}
                    None => self.put(name, Some(format!("!t({of})").into())),
                }
            }
            "attribute" => {
                let (Some(object), Some(member)) = (target.child_by_field_name("object"), target.child_by_field_name("attribute")) else { return };
                // The value of the object is read only for the question: the rows of the index do not have it.
                if self.member.is_some() {
                    let of = self.value(object);
                    self.place(member, &of);
                }
                self.field(object, member, &format!(":{of}{given}"));
                if let (Some(key), Some(value)) = (self.key(target), value) {
                    self.forget(&key);
                    self.put(&key, Some(held(if given.is_empty() { format!("!a(!t({of}),{value})") } else { value.to_string() })));
                }
            }
            _ => {}
        }
    }

    /// An if or elif with what follows it.
    fn branches(&mut self, node: Node<'a>, rest: &[Node<'a>]) {
        let Some(condition) = node.child_by_field_name("condition") else { return };
        self.condition(condition);
        let known = always(self, condition);
        let (mark, dead) = (self.mark(), self.top().dead);
        self.narrow(condition, true);
        self.unread += usize::from(known == Some(false));
        self.body_of(node, "consequence");
        self.unread -= usize::from(known == Some(false));
        let mut first = self.undo(mark, dead);
        self.narrow(condition, false);
        self.unread += usize::from(known == Some(true));
        match rest.split_first() {
            Some((next, rest)) if next.kind() == "elif_clause" => self.branches(*next, rest),
            Some((next, _)) => self.body_of(*next, "body"),
            None => {}
        }
        self.unread -= usize::from(known == Some(true));
        let mut second = self.undo(mark, dead);
        first.dead |= known == Some(false);
        second.dead |= known == Some(true);
        self.merge(vec![first, second]);
    }

    /// A loop. `start` binds or narrows what each round starts with.
    fn looped(&mut self, node: Node<'a>, start: impl Fn(&mut Self)) {
        let (mark, dead) = (self.mark(), self.top().dead);
        let level = self.top();
        let kept = (level.returns.len(), level.yields.len(), level.assigned.len(), level.raises);
        let fields = self.fields.len();
        let round = |this: &mut Self| {
            let from = this.mark();
            this.top().loops.push(Loop { mark: from, breaks: Vec::new(), continues: Vec::new() });
            start(this);
            this.body_of(node, "body");
            let mut ends = this.top().loops.pop().map_or((Vec::new(), Vec::new()), |open| (open.breaks, open.continues));
            ends.1.push(this.undo(from, dead));
            ends
        };
        let (mut breaks, mut ends) = round(self);
        // A value the body changes is another one when the next round starts.
        let changed: Vec<Name> = ends.iter().filter(|end| !end.dead).flat_map(|end| end.vars.keys()).filter(|key| self.top().vars.contains_key(*key)).cloned().collect();
        let moved = |this: &mut Self, ends: &[Changes]| {
            let ends: Vec<Changes> = ends.iter().filter(|end| !end.dead).cloned().chain([Changes::default()]).collect();
            this.merge(ends);
            this.top().dead = dead;
        };
        let again = !changed.is_empty() && self.top().loops.len() < 3;
        if again {
            let level = self.top();
            level.returns.truncate(kept.0);
            level.yields.truncate(kept.1);
            level.assigned.truncate(kept.2);
            level.raises = kept.3;
            self.fields.truncate(fields);
            moved(self, &ends);
            (breaks, ends) = round(self);
        }
        moved(self, &ends);
        // `while True` ends only at a break.
        let endless = node.child_by_field_name("condition").is_some_and(|condition| always(self, condition) == Some(true));
        if let Some(last) = node.child_by_field_name("alternative") {
            self.body_of(last, "body");
        }
        for change in breaks.iter_mut() {
            change.dead = false;
        }
        // The breaks count from where the last round started: what the loop changed before is in both.
        let after = self.undo(mark, dead);
        let from = |mut change: Changes| {
            for (key, value) in &after.vars {
                change.vars.entry(key.clone()).or_insert_with(|| value.clone());
            }
            change
        };
        let mut ways: Vec<Changes> = breaks.into_iter().map(from).collect();
        if !endless {
            ways.push(after);
        } else if ways.is_empty() {
            ways.push(Changes { dead: true, ..after });
        }
        self.merge(ways);
    }

    fn attempt(&mut self, node: Node<'a>) {
        let (mark, dead) = (self.mark(), self.top().dead);
        self.body_of(node, "body");
        // An exception may leave the body after any of its assignments.
        let level = self.top();
        let mut every: BTreeMap<Name, Vec<Option<Name>>> = BTreeMap::new();
        for (key, before) in &level.log[mark..] {
            every.entry(key.clone()).or_default().push(before.clone());
        }
        let caught: Vec<(Name, Option<Name>)> = every
            .into_iter()
            .map(|(key, mut values)| {
                values.push(level.vars.get(&key).cloned());
                let part = key.contains(['.', '[']) && values.iter().any(Option::is_none);
                let values: Vec<Name> = values.into_iter().flatten().collect();
                let value = if part || values.is_empty() { None } else { Some(met(values)) };
                (key, value)
            })
            .collect();
        let parts = children(node);
        for part in parts.iter().filter(|part| part.kind() == "else_clause") {
            self.body_of(*part, "body");
        }
        let mut ways = vec![self.undo(mark, dead)];
        for part in parts.iter().filter(|part| matches!(part.kind(), "except_clause" | "except_group_clause")) {
            for (key, value) in &caught {
                self.put(key, value.clone());
            }
            let (mut value, mut alias) = (part.child_by_field_name("value"), part.child_by_field_name("alias"));
            // `except E as e` is one pattern in the grammar.
            if let Some(both) = value.filter(|value| value.kind() == "as_pattern") {
                alias = both.child_by_field_name("alias").and_then(|alias| alias.named_child(0));
                value = both.named_child(0);
            }
            let of = value.map(|value| self.short(value));
            let name = alias.filter(|alias| alias.kind() == "identifier").map(|alias| (self.str(alias), alias.start_byte()));
            if let (Some((name, at)), Some(of)) = (name, of) {
                let group = part.kind() == "except_group_clause" || part.child(1).is_some_and(|star| star.kind() == "*");
                self.assign_name(name, at, if group { "?".into() } else { format!("!x({of})").into() });
            }
            let around = self.caught;
            self.caught |= self.kind() == Kind::Module;
            for block in children(*part).into_iter().filter(|child| child.kind() == "block") {
                self.block(block);
            }
            self.caught = around;
            if let Some((name, _)) = name {
                self.put(name, None);
            }
            ways.push(self.undo(mark, dead));
        }
        self.merge(ways);
        for part in parts.iter().filter(|part| part.kind() == "finally_clause") {
            let ended = self.top().dead;
            for block in children(*part).into_iter().filter(|child| child.kind() == "block") {
                self.block(block);
            }
            self.top().dead |= ended;
        }
    }

    fn matched(&mut self, node: Node<'a>) {
        let mut walker = node.walk();
        let mut subjects: Vec<Node> = node.children_by_field_name("subject", &mut walker).collect();
        let tuple = subjects.len() > 1 || subjects[0].kind() == "tuple" && children(subjects[0]).iter().all(|part| part.kind() != "list_splat");
        if let ([only], true) = (&subjects[..], tuple) {
            subjects = children(*only);
        }
        // A case says of the names in `match a, b:` what it says of the parts.
        let keys: Vec<Option<String>> = subjects.iter().map(|subject| self.key(*subject)).collect();
        let mut of: Vec<Name> = subjects.iter().map(|subject| self.short(*subject).into()).collect();
        let mut left = vec![false; of.len()];
        let (mark, dead) = (self.mark(), self.top().dead);
        let mut ways = Vec::new();
        let mut every = false;
        for case in node.child_by_field_name("body").map(children).unwrap_or_default() {
            let mut patterns: Vec<Node> = children(case).into_iter().filter(|child| child.kind() == "case_pattern").map(bare).collect();
            let guard = case.child_by_field_name("guard");
            for at in (0..of.len()).filter(|&at| left[at]) {
                if let Some(key) = &keys[at] {
                    self.put(key, Some(of[at].clone()));
                }
            }
            if let ([only], true) = (&patterns[..], tuple) {
                if matches!(only.kind(), "tuple_pattern" | "list_pattern") {
                    patterns = children(*only).into_iter().map(bare).collect();
                }
            }
            let starred = patterns.iter().any(|part| part.kind() == "splat_pattern");
            if patterns.len() == of.len() && !starred {
                for (at, pattern) in patterns.iter().enumerate() {
                    if let (Some(known), Some(key)) = (self.pattern(*pattern, &of[at]), &keys[at]) {
                        self.put(key, Some(known));
                    }
                }
                // Later cases see what it leaves. Of several parts, only one can have been the reason that it did not fit.
                let open: Vec<usize> = (0..of.len()).filter(|&at| !self.fits_all(patterns[at])).collect();
                every |= guard.is_none() && open.is_empty();
                if let ([at], None) = (&open[..], guard) {
                    if let Some(classes) = self.asked(patterns[*at]) {
                        of[*at] = held(format!("!n(x,{},{classes})", of[*at]));
                        left[*at] = true;
                    }
                }
            } else {
                let whole: Name = if tuple { format!("({})", of.join(",")).into() } else { of[0].clone() };
                match patterns[..] {
                    [only] => drop(self.pattern(only, &whole)),
                    _ => self.taken_apart(&patterns, &whole),
                }
                every |= guard.is_none() && patterns.len() == 1 && self.fits_all(patterns[0]);
            }
            if let Some(guard) = guard.and_then(|guard| guard.named_child(0)) {
                self.condition(guard);
                self.narrow(guard, true);
            }
            self.body_of(case, "consequence");
            ways.push(self.undo(mark, dead));
        }
        if !every {
            for at in (0..of.len()).filter(|&at| left[at]) {
                if let Some(key) = &keys[at] {
                    self.put(key, Some(of[at].clone()));
                }
            }
            ways.push(self.undo(mark, dead));
        }
        self.merge(ways);
    }

    fn fits_all(&self, node: Node<'a>) -> bool {
        match node.kind() {
            "as_pattern" => node.named_child(0).is_some_and(|inner| self.fits_all(bare(inner))),
            "dotted_name" => node.named_child_count() == 1,
            _ => self.str(node) == "_",
        }
    }

    /// The classes a pattern asks for, if it asks for nothing else.
    fn asked(&self, node: Node<'a>) -> Option<String> {
        match node.kind() {
            "as_pattern" => self.asked(bare(node.named_child(0)?)),
            "class_pattern" if node.named_child_count() == 1 => Some(self.dotted(node.named_child(0)?)),
            "union_pattern" => {
                let every: Option<Vec<String>> = children(node).into_iter().map(|part| self.asked(bare(part))).collect();
                Some(format!("({})", every?.join(",")))
            }
            _ => None,
        }
    }

    /// Binds the names of patterns for the elements of `of`.
    fn taken_apart(&mut self, parts: &[Node<'a>], of: &Name) {
        let star = parts.iter().position(|part| bare(*part).kind() == "splat_pattern");
        for (at, part) in parts.iter().enumerate() {
            let one = match star {
                None => format!("!v({at}/{},{of})", parts.len()),
                Some(star) if at < star => format!("{of}[{at}]"),
                Some(star) if at > star => format!("{of}[-{}]", parts.len() - at),
                Some(_) => format!("[!e({of})]"),
            };
            self.pattern(*part, &held(one));
        }
    }

    /// Binds the names of a pattern `of` is matched with. Returns what `of` is known to be when it fits, if more than before.
    fn pattern(&mut self, node: Node<'a>, of: &Name) -> Option<Name> {
        let node = bare(node);
        let parts = children(node);
        match node.kind() {
            "dotted_name" => {
                if parts.len() == 1 {
                    let name = self.str(node);
                    self.assign_name(name, node.start_byte(), of.clone());
                }
                None
            }
            "as_pattern" => {
                let known = parts.first().and_then(|inner| self.pattern(*inner, of));
                if let Some(name) = parts.get(1).filter(|name| name.kind() == "identifier") {
                    self.assign_name(self.str(*name), name.start_byte(), known.clone().unwrap_or_else(|| of.clone()));
                }
                known
            }
            "class_pattern" => {
                let class = parts.first().map(|class| self.dotted(*class))?;
                let known: Name = held(format!("!n(i,{of},{class})"));
                for part in &parts[1..] {
                    let inner = if part.kind() == "case_pattern" { part.named_child(0) } else { Some(*part) };
                    match inner.filter(|inner| inner.kind() == "keyword_pattern").map(children) {
                        Some(pair) if pair.len() == 2 => drop(self.pattern(pair[1], &held(format!("{known}.{}", self.str(pair[0]))))),
                        _ => drop(self.pattern(*part, &"?".into())),
                    }
                }
                Some(known)
            }
            "union_pattern" => {
                let classes: Vec<String> = parts.iter().filter(|part| part.kind() == "class_pattern").filter_map(|part| part.named_child(0)).map(|class| self.dotted(class)).collect();
                (classes.len() == parts.len()).then(|| held(format!("!n(i,{of},({}))", classes.join(","))))
            }
            "list_pattern" | "tuple_pattern" => {
                self.taken_apart(&parts, of);
                None
            }
            _ => {
                for part in parts {
                    if part.kind() == "identifier" {
                        // `*rest` is given what it stands for, a `**rest` is not.
                        let of = if node.kind() == "splat_pattern" { of.clone() } else { "?".into() };
                        self.assign_name(self.str(part), part.start_byte(), of);
                    } else {
                        self.pattern(part, &"?".into());
                    }
                }
                None
            }
        }
    }

    fn dotted(&self, node: Node<'a>) -> String {
        let text = self.str(node);
        let (first, rest) = text.split_once('.').map_or((text, String::new()), |(first, rest)| (first, format!(".{rest}")));
        format!("{}{rest}", self.name(first).map_or(first, |value| value))
    }

    fn import(&mut self, node: Node<'a>) {
        let inside = self.kind() != Kind::Module;
        let module: Option<String> = node.child_by_field_name("module_name").map(|module| self.str(module).split_whitespace().collect());
        let mut walker = node.walk();
        let names: Vec<Node> = node.children_by_field_name("name", &mut walker).collect();
        if node.kind() == "future_import_statement" {
            return;
        }
        if let (Some(module), true) = (&module, names.is_empty()) {
            self.imports.push((module.clone(), "*".to_string(), String::new(), inside));
        }
        for name in names {
            let (of, alias) = match name.kind() {
                "aliased_import" => (name.child_by_field_name("name"), name.child_by_field_name("alias")),
                _ => (Some(name), None),
            };
            let Some(of) = of.map(|of| self.str(of)) else { continue };
            let at = name.start_byte();
            let (from, what, local) = match (&module, alias.map(|alias| self.str(alias))) {
                (Some(module), alias) => (module.clone(), of.to_string(), alias.unwrap_or(of)),
                (None, Some(alias)) => (of.to_string(), "*".to_string(), alias),
                (None, None) => {
                    // `import a.b` binds a.
                    let first = of.split('.').next().unwrap_or(of);
                    if first != of {
                        self.imports.push((of.to_string(), "*".to_string(), of.to_string(), inside));
                    }
                    (first.to_string(), "*".to_string(), first)
                }
            };
            // A plain name means the function or class of that name, if the file has one too.
            let again = self.tag_at.contains_key(local) && self.defs.iter().any(|def| def.above.is_none() && def.name == local);
            let value: Name = if inside || again { format!("&{from}:{what}").into() } else { local.into() };
            self.imports.push((from, what, local.to_string(), inside));
            self.forget(local);
            self.top().assigned.push((local.into(), at, value.clone()));
            self.top().refers.push((local.into(), value.clone()));
            self.put(local, Some(value));
        }
    }

    /// Type parameters written on a function or class (`def f[T]()`), bound for what is inside.
    fn type_params(&mut self, node: Node<'a>) -> String {
        let Some(list) = node.child_by_field_name("type_parameters") else { return String::new() };
        let mut out = Vec::new();
        for param in children(list) {
            let inner = param.named_child(0).unwrap_or(param);
            let (name, bound) = match inner.kind() {
                "constrained_type" => {
                    let parts = children(inner);
                    (parts.first().map(|name| self.str(*name)), parts.get(1).map(|bound| self.written(*bound)))
                }
                "splat_type" => (inner.named_child(0).map(|name| self.str(name)), None),
                _ => (Some(self.str(inner)), None),
            };
            if let Some(name) = name {
                let text = format!("!T({name},{})", bound.unwrap_or_default());
                self.put(name, Some(text.clone().into()));
                out.push(text);
            }
        }
        out.join(",")
    }

    fn function(&mut self, node: Node<'a>, decorators: Vec<String>) {
        let Some(name) = node.child_by_field_name("name") else { return };
        let Some(&def) = self.def_at.get(&name.start_byte()) else { return };
        let tag = self.tags[def].clone();
        // The type parameters are names only in the signature and the body.
        let mark = self.mark();
        let given = self.type_params(node);
        let mut flags = String::new();
        if is_async(node) {
            flags.push('a');
        }
        if self.unread > 0 {
            flags.push('d');
        }
        if self.caught && self.kind() == Kind::Module {
            flags.push('h');
        }
        let method = match self.kind() {
            Kind::Class(class) => Some(class),
            _ => None,
        };
        let is = |of: &str| decorators.iter().any(|decorator| decorator == of);
        let text = self.str(name);
        let of_class = is("classmethod") || matches!(text, "__new__" | "__init_subclass__" | "__class_getitem__");
        let mut this: Option<Name> = None;
        let mut params: Vec<String> = Vec::new();
        let mut names: Vec<(Name, bool)> = Vec::new();
        for param in node.child_by_field_name("parameters").map(children).unwrap_or_default() {
            let (mut inner, of, value) = match param.kind() {
                "keyword_separator" => {
                    params.push("*".to_string());
                    continue;
                }
                "positional_separator" => {
                    params.push("/".to_string());
                    continue;
                }
                "typed_parameter" => (param.named_child(0), param.child_by_field_name("type"), None),
                "default_parameter" | "typed_default_parameter" => (param.child_by_field_name("name"), param.child_by_field_name("type"), param.child_by_field_name("value")),
                _ => (Some(param), None, None),
            };
            let star = match inner.map(|inner| inner.kind()) {
                Some("list_splat_pattern") => "*",
                Some("dictionary_splat_pattern") => "**",
                _ => "",
            };
            if !star.is_empty() {
                inner = inner.and_then(|inner| inner.named_child(0));
            }
            let Some(inner) = inner.map(|inner| self.str(inner)) else { continue };
            let of = of.map(|of| format!(":{}", self.written(of))).unwrap_or_default();
            let value = value.map(|value| format!("={}", self.short(value))).unwrap_or_default();
            // A first parameter without a type is the instance or class.
            if method.is_some() && params.is_empty() && star.is_empty() && !is("staticmethod") {
                this = Some(inner.into());
            }
            names.push((inner.into(), !of.is_empty()));
            params.push(format!("{star}{inner}{of}{value}"));
        }
        let returned = node.child_by_field_name("return_type").map(|of| self.written(of)).unwrap_or_default();
        let captured = self.captured();
        let dead = self.top().dead;
        self.undo(mark, dead);
        self.functions.insert(def, Function { head: [given, params.join(","), returned, decorators.join(",")], flags, returns: Vec::new(), yields: Vec::new(), globals: Vec::new() });
        let class = method.map(|class| (class, of_class)).or(self.class);
        self.queue.retain(|body| body.def != def);
        self.queue.push(Body { node, def, captured, class, this, params: names });
        let value: Name = format!("@{tag}").into();
        self.outer(text, &value);
        self.forget(text);
        self.top().assigned.push((text.into(), name.start_byte(), value.clone()));
        self.top().refers.push((text.into(), value.clone()));
        self.put(text, Some(value));
    }

    /// The names of the functions around, as they are here. None at the file's top level, whose names functions look up when they run.
    fn captured(&self) -> Option<BTreeMap<Name, Name>> {
        let mut out: Option<BTreeMap<Name, Name>> = None;
        for level in &self.levels {
            let seen = match level.kind {
                Kind::Captured | Kind::Function(_) | Kind::Inner => true,
                // Type parameters of the class are seen in its methods, its other names are not.
                Kind::Class(_) => false,
                Kind::Module => continue,
            };
            let vars = level.vars.iter().filter(|(key, value)| (seen && !key.contains(['.', '['])) || value.starts_with("!T(")).map(|(key, value)| (key.clone(), value.clone()));
            let mut vars = vars.peekable();
            if vars.peek().is_some() {
                out.get_or_insert_with(BTreeMap::new).extend(vars);
            }
        }
        out
    }

    fn class_definition(&mut self, node: Node<'a>, decorators: Vec<String>) {
        let Some(name) = node.child_by_field_name("name") else { return };
        let Some(&def) = self.def_at.get(&name.start_byte()) else { return };
        let tag = self.tags[def].clone();
        // Bases see the names of a class around this one.
        self.levels.push(level(Kind::Inner));
        let given = self.type_params(node);
        let mut bases = Vec::new();
        for base in node.child_by_field_name("superclasses").map(children).unwrap_or_default() {
            bases.push(match base.kind() {
                "keyword_argument" => {
                    let (Some(name), Some(value)) = (base.child_by_field_name("name"), base.child_by_field_name("value")) else { continue };
                    format!("{}={}", self.str(name), self.short(value))
                }
                _ => self.item(base),
            });
        }
        let mut flags = String::new();
        if self.unread > 0 {
            flags.push('d');
        }
        if self.caught && self.levels.len() == 2 {
            flags.push('h');
        }
        let text = self.str(name);
        self.fields.retain(|field| field.class != def || field.name.starts_with('.'));
        self.top().kind = Kind::Class(def);
        self.body_of(node, "body");
        self.levels.pop();
        self.classes.insert(def, [flags, given, bases.join(","), decorators.join(",")]);
        let value: Name = format!("@{tag}").into();
        self.outer(text, &value);
        self.forget(text);
        // Bound after its body: its methods see it.
        self.top().assigned.push((text.into(), node.end_byte(), value.clone()));
        self.top().refers.push((text.into(), value.clone()));
        self.put(text, Some(value));
    }

    /// Walks a function's body, after the code around it.
    fn body(&mut self, at: usize) {
        let Body { node, def, class, .. } = self.queue[at];
        let (captured, this, params) = (self.queue[at].captured.take(), self.queue[at].this.take(), std::mem::take(&mut self.queue[at].params));
        self.levels.truncate(1);
        self.class = class;
        self.unread = usize::from(self.functions[&def].flags.contains('d'));
        if let Some(vars) = captured {
            let mut around = level(Kind::Captured);
            around.vars = vars;
            self.levels.push(around);
        }
        let mut own = level(Kind::Function(def));
        own.this = this.clone();
        let tag = self.tags[def].clone();
        for (at, (name, written)) in params.into_iter().enumerate() {
            let value: Name = match (at, &this, self.class) {
                (0, Some(this), Some((class, itself))) if !written && **this == *name => format!("{}{}", if itself { '%' } else { '$' }, self.tags[class]).into(),
                _ => format!("^{tag}/{name}").into(),
            };
            if written {
                own.declared.insert(name.clone(), format!("^{tag}/{name}"));
            }
            own.vars.insert(name, value);
        }
        self.levels.push(own);
        // The module's names are looked up when the function runs, not as they are where it is written.
        let outside = std::mem::replace(&mut self.levels[0], level(Kind::Module));
        self.body_of(node, "body");
        self.levels[0] = outside;
        let own = self.levels.pop().unwrap_or_else(|| level(Kind::Module));
        // A name the function gives another value after an inner function is written has any of its values there.
        let end = self.queue.len();
        for inner in &mut self.queue[at + 1..end] {
            let place = inner.node.start_byte();
            let (true, Some(vars)) = (node.start_byte() < place && place < node.end_byte(), inner.captured.as_mut()) else { continue };
            let mut every: HashMap<&Name, (Vec<Name>, bool)> = HashMap::new();
            for (name, at, value) in &own.assigned {
                let known = every.entry(name).or_default();
                known.0.push(value.clone());
                known.1 |= *at > place;
            }
            for (name, (mut values, later)) in every.into_iter().filter(|(_, (_, later))| *later) {
                let _ = later;
                values.extend(vars.get(name).filter(|value| value.starts_with(['^', '$', '%'])).cloned());
                vars.insert(name.clone(), union(values, "!u"));
            }
        }
        let function = self.functions.get_mut(&def).expect("the function was read before its body");
        if !own.yields.is_empty() {
            function.flags.push('y');
        }
        if !own.dead {
            function.flags.push('e');
        }
        if own.returns.is_empty() && own.yields.is_empty() && own.raises.0 > 0 && own.raises.0 == own.raises.1 {
            function.flags.push('x');
        }
        if function.head[2].is_empty() {
            let short = |mut values: Vec<Name>| {
                let mut seen = HashSet::new();
                values.retain(|value| seen.insert(value.clone()));
                values
            };
            function.returns = short(own.returns);
            function.yields = short(own.yields);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use crate::extract::{Extractor, Facts};

    fn read(source: &str) -> Facts {
        Extractor::default().extract(Path::new("a.py"), source)
    }

    /// Checks what the definitions of each name write, or what the calls of each name are made on, in the order of the source.
    fn check(source: &str, defs: &[(&str, &str)], calls: &[(&str, &str)]) {
        let facts = read(source);
        for (name, expected) in defs {
            let written: Vec<&str> = facts.symbols.iter().filter(|symbol| symbol.name == *name).filter_map(|symbol| symbol.written.as_deref()).collect();
            assert_eq!(written.join(" / "), *expected, "{name}");
        }
        for (name, expected) in calls {
            let made: Vec<&str> = facts.calls.iter().filter(|call| call.name == *name).filter_map(|call| call.expr.as_deref()).collect();
            assert_eq!(made.join(" / "), *expected, "{name}()");
        }
    }

    #[test]
    fn definitions_write_their_types_or_else_their_values() {
        check(
            "T = TypeVar(\"T\", bound=\"Base[int]\")\n@thing.register\nclass Box(Base[T], Generic[T], metaclass=Meta):\n    size: int = 3\n    kind = make\n    other: \"Optional[Box]\"\n\
             \x20   def __init__(self, item: T, *rest, name=\"x\", **more):\n        self.item = item\n        self.made = make(1)\n        self.size = None\n\
             \x20   @property\n    def first(self) -> \"T\": ...\n    @classmethod\n    async def build(cls, n: int | None = None):\n        if n:\n            return cls(n)\n        return await make()\n\
             \x20   def each(self):\n        for x in self.rest:\n            yield x\n    def stub(self):\n        raise NotImplementedError\n\
             def plain(a, b=None):\n    global shared\n    shared = make()\n    return a\n",
            &[
                ("T", "V;;;#0;TypeVar(\"T\",bound=\"Base[int]\")"),
                ("Box", "C;;;Base[#0],Generic[#0],metaclass=Meta;thing.register;size:int,kind=make,other:Optional[Box],.item=^.__init__/item,.made=#1,.size='n;TypeVar(\"T\",bound=\"Base[int]\");make(1)"),
                ("__init__", "F;e;;self,item:T,*rest,name=\"x\",**more;;;;;"),
                ("first", "F;e;;self;T;property;;;"),
                ("build", "F;a;;cls,n:int|'n='n;;classmethod;%Box(^/n),!w(#0);;;make()"),
                ("each", "F;ye;;self;;;;!e($Box.rest);"),
                ("stub", "F;x;;self;;;;;"),
                ("plain", "F;;;a,b='n;;;^/a;;shared=#0;make()"),
            ],
            &[],
        );
        // Which of two of one name is meant is written where it is not the last.
        check("class A: ...\ndef f() -> A: ...\nclass A(A): ...\n", &[("A", "C;;;;; / C;;;@A;;")], &[]);
    }

    #[test]
    fn calls_are_made_on_the_value_a_name_holds_there() {
        check(
            "from typing import cast\ndef f(q: \"Box[int]\", flag):\n    q.first.a()\n    cast(\"Box[int]\", q).b()\n    v = make()\n    v.c()\n    if flag:\n        v = Box(1)\n        v.d()\n    v.e()\n\
             \x20   for w in [q, v]:\n        w.g()\n    try:\n        u = q\n    except ValueError as error:\n        error.h()\n        u = None\n    u.i()\n    with open(\"x\") as o:\n        o.j()\n\
             \x20   one, (two, *rest) = make()\n    two.k()\n    [y.l() for y in q]\n    q[\"key\"][0].m()\n    (q or flag).n()\n    while flag := q.next():\n        flag.o()\n",
            &[],
            &[
                ("a", "^f/q.first.a;"),
                ("b", "#1.b;"),
                ("c", "#3.c;"),
                ("d", "#5.d;"),
                ("e", "!u(#5,#3).e;"),
                ("g", "!e([!j(^f/q,!u(#5,#3))]).g;"),
                ("h", "!x(ValueError).h;"),
                ("i", "!u(^f/q,'n).i;"),
                ("j", "!c(#11).j;"),
                ("k", "!v(0/2,!v(1/2,#13)).k;"),
                ("l", "!e(^f/q).l;"),
                ("m", "^f/q[\"key\"][0].m;"),
                ("n", "!b(or,^f/q,^f/flag).n;"),
                ("o", "#18.o;"),
            ],
        );
        // What a check leaves of a value, in the branch and after it.
        check("def f(v):\n    if isinstance(v, A):\n        v.a()\n        return\n    v.b()\n", &[], &[("a", "!n(i,^f/v,A).a;"), ("b", "!n(x,^f/v,A).b;")]);
    }

    #[test]
    fn calls_in_classes_and_functions_write_whose_names_they_mean() {
        check(
            "class Box(Base):\n    def __init__(self):\n        super().__init__(1)\n        self.each().close()\n        def inner():\n            self.item.run()\n        inner()\n    @classmethod\n    def build(cls): cls().run()\n\
             def next(): ...\ndef next(): next()\ndef go():\n    from .far import helper\n    import far.away as away\n    helper().one()\n    away.two()\n",
            &[],
            &[
                ("__init__", "!s(Box,i).__init__;1"),
                ("each", "$Box.each;"),
                ("close", "#2.close;"),
                ("run", "$Box.item.run; / %Box().run;"),
                ("inner", "@inner;"),
                ("next", "next;"),
                ("helper", "&.far:helper;"),
                ("two", "&far.away:*.two;"),
            ],
        );
        // What two functions import under one name gets rows by the name it has in its module.
        let facts = read("def one():\n    from .far import helper\ndef two():\n    from .near import other as helper\n");
        assert_eq!(facts.imports.iter().map(|import| (&*import.spec, &*import.name, &*import.local)).collect::<Vec<_>>(), [(".far", "helper", ".far:helper"), (".near", "other", ".near:other")]);
    }
}
