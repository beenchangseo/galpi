//! Rust: the method a call refers to, by the types the code writes (`Symbol::written`, `Call::expr`; `rust_read.rs` says how they are written).
//!
//! `Rules::link` answers the calls the other passes of `through_type` (query.rs) left unlinked. It gives an expression its type with type arguments: fields and return types filled from the receiver,
//! type parameters from the arguments and closures, closure parameters from the written `Fn` bounds, associated types from the `impl`s.
//! - A method is looked for as the language does: on the type, then on what it dereferences to; its own methods before those of traits. Two that fit equally, or a type that is not known, give no link.
//! - References are left out, so `impl T for &X` counts as `impl T for X`.
//! - Types outside the repository are known when `rules/rust-library.txt` lists them. Any other has unknown members and ends the search.
//!
//! These read only rows `shape` (index.rs) covers, so the answer does not depend on which calls are judged together.
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use rusqlite::{Connection, OptionalExtension, params};

use crate::hierarchy::On;
use crate::lang::{RUST_EXT, RUST_LIB, RUST_MAIN_FILE, RUST_MOD};
use crate::properties::Held;
use crate::rust::is_rust_primitive;
use crate::rust_read::{IMPL, LET, last};

const LIBRARY: &str = include_str!("../rules/rust-library.txt");
/// Values nest only as deep as code does; the limit guards the stack.
const DEEPEST: usize = 100;
/// The same for types.
const DEEPEST_TYPE: usize = 40;
/// How many aliases, associated types and traits may stand behind each other. Each can name several, so on code that does not compile more would take forever.
const DEEPEST_SOUGHT: usize = 10;
/// How many open locals (`LET`) may stand behind each other: `a.push(b[0])` reads b, one round less.
const ROUNDS: u8 = 3;
/// The round of what no open local has a part in. It is the same in all of them.
const ANY: u8 = u8::MAX;
/// Pointers and results other crates offer under the library's names, with the same methods (`triomphe::Arc`, `anyhow::Result`).
const ALIKE: &[&str] = &["Arc", "Rc", "Box", "Result", "Option"];
/// Types of `LIBRARY` that are iterators.
const ITERATORS: &[&str] = &["Iter", "Range", "RangeInclusive", "Peekable", "Fuse", "Rev", "Skip", "Take", "StepBy", "Enumerate", "Cloned", "Copied", "Cycle"];

type Read<T> = rusqlite::Result<T>;
type Name = Rc<str>;
type Filled = Vec<(Name, Ty)>;

#[derive(Clone, Debug)]
enum Id {
    /// A type or trait of the repository: (file, name).
    Repo(i64, Name),
    /// One of `LIBRARY`.
    Library(&'static str),
    /// Any other: `::path` one known to be outside the repository, or the name written.
    Other(Name),
}

/// Two files may name one type of another crate and only one of them be known to: `::` does not make it another.
impl PartialEq for Id {
    fn eq(&self, other: &Id) -> bool {
        self.key() == other.key()
    }
}

impl Eq for Id {}

impl std::hash::Hash for Id {
    fn hash<H: std::hash::Hasher>(&self, to: &mut H) {
        self.key().hash(to);
    }
}

impl Id {
    fn key(&self) -> (u8, i64, &str) {
        match self {
            Id::Repo(file, name) => (0, *file, name),
            Id::Library(name) => (1, 0, name),
            Id::Other(name) => (2, 0, name.strip_prefix("::").unwrap_or(name)),
        }
    }

    /// Whether it is known to be of another crate.
    fn is_outside(&self) -> bool {
        matches!(self, Id::Library(_)) || matches!(self, Id::Other(name) if name.starts_with("::"))
    }

    /// The name `impl`s are kept under.
    fn own(&self) -> &str {
        match self {
            Id::Repo(_, name) => name,
            Id::Library("[]") => "",
            // A type of another crate has the methods the repository's traits give it.
            Id::Library(name) => last(name),
            Id::Other(name) => last(name),
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
enum Ty {
    Unknown,
    Named(Id, Rc<[Ty]>),
    Tuple(Rc<[Ty]>),
    /// Something with these traits: a type parameter in scope where the call stands, `impl T`, `dyn T`, `Self` in a trait.
    Bound(Rc<[Trait]>),
    Fn(Rc<[Ty]>, Rc<Ty>),
    /// A type parameter of what is called.
    Param(Name),
    /// `<T as Trait>::Item`.
    Part(Rc<Ty>, Name),
}

#[derive(Clone, PartialEq, Debug)]
struct Trait {
    id: Id,
    args: Rc<[Ty]>,
    parts: Vec<(Name, Ty)>,
}

struct LibraryType {
    vars: Vec<&'static str>,
    deref: &'static str,
    item: &'static str,
    methods: HashMap<&'static str, &'static str>,
}

fn library() -> &'static HashMap<&'static str, LibraryType> {
    static READ: OnceLock<HashMap<&'static str, LibraryType>> = OnceLock::new();
    READ.get_or_init(|| {
        let mut types = HashMap::new();
        let mut of = "";
        for line in LIBRARY.lines().filter(|line| !line.is_empty() && !line.starts_with(['/', '=', '^', '!', '?'])) {
            if let Some(head) = line.strip_prefix('#') {
                let written = head.split([' ']).next().unwrap_or("");
                let at = written.find('<').unwrap_or(written.len());
                of = &written[..at];
                let vars = written[at..].trim_matches(['<', '>']).split(',').filter(|var| !var.is_empty()).collect();
                let after = |key: &str| head.split_once(key).map_or("", |(_, rest)| rest.split(" item=").next().unwrap_or(""));
                types.insert(of, LibraryType { vars, deref: after(" deref="), item: after(" item="), methods: HashMap::new() });
                continue;
            }
            // `a b c<U>(..)->R`: the last name carries the signature.
            let names_end = line.find(['<', '(']).unwrap_or(line.len());
            for name in line[..names_end].split(' ') {
                types.get_mut(of).map(|of: &mut LibraryType| of.methods.entry(name).or_insert(&line[names_end..]));
            }
        }
        types
    })
}

/// A trait of another crate that `LIBRARY` lists: the trait it builds on and its own methods.
struct OtherTrait {
    above: &'static str,
    methods: Vec<&'static str>,
}

/// What `LIBRARY` says of other crates' names: other paths to one name, and traits.
fn others() -> &'static (HashMap<&'static str, &'static str>, HashMap<&'static str, OtherTrait>) {
    static READ: OnceLock<(HashMap<&'static str, &'static str>, HashMap<&'static str, OtherTrait>)> = OnceLock::new();
    READ.get_or_init(|| {
        let (mut paths, mut traits) = (HashMap::new(), HashMap::new());
        for line in LIBRARY.lines() {
            if let Some((name, same)) = line.strip_prefix('=').and_then(|line| line.split_once(' ')) {
                paths.extend(same.split(' ').map(|other| (other, name)));
            } else if let Some(line) = line.strip_prefix('^') {
                let mut words = line.split(' ');
                let (name, above) = words.next().and_then(|head| head.split_once('<')).unwrap_or_default();
                traits.insert(name, OtherTrait { above, methods: words.collect() });
            }
        }
        (paths, traits)
    })
}

/// The methods of library traits that take another type (`!` lines of `LIBRARY`): an `impl` for a type from outside may be the repository's (`impl From<Mine> for String`).
fn ours() -> &'static [&'static str] {
    static READ: OnceLock<Vec<&'static str>> = OnceLock::new();
    READ.get_or_init(|| LIBRARY.lines().filter_map(|line| line.strip_prefix('!')).flat_map(|line| line.split(' ')).collect())
}

/// Whether a path names a trait of the library (`?` lines of `LIBRARY`).
fn is_trait(path: &str) -> bool {
    static READ: OnceLock<HashSet<&'static str>> = OnceLock::new();
    let known = READ.get_or_init(|| LIBRARY.lines().filter_map(|line| line.strip_prefix('?')).flat_map(|line| line.split(' ')).collect());
    let start = path[..path.rfind("::").unwrap_or(0)].rfind("::").map_or(0, |at| at + 2);
    known.contains(last(path)) || known.contains(&path[start..])
}

/// What `LIBRARY` says of a trait of another crate.
fn other_trait(name: &str) -> Option<&'static OtherTrait> {
    others().1.get(name.strip_prefix("::").unwrap_or(name))
}

/// Splits at `by` outside every kind of bracket.
fn split(text: &str, by: char) -> Vec<&str> {
    let (mut out, mut depth, mut start, mut before) = (Vec::new(), 0, 0, ' ');
    for (at, c) in text.char_indices() {
        match c {
            '(' | '[' | '<' | '{' => depth += 1,
            '>' if before == '-' || before == '=' => {}
            ')' | ']' | '>' | '}' => depth -= 1,
            c if c == by && depth == 0 => {
                out.push(&text[start..at]);
                start = at + c.len_utf8();
            }
            _ => {}
        }
        before = c;
    }
    out.push(&text[start..]);
    out
}

/// The type parameters of `<T:Bound=Default,const N:usize>` with their bounds.
fn variables(text: &str) -> Vec<(Name, &str)> {
    let inner = text.strip_prefix('<').and_then(|text| text.strip_suffix('>')).unwrap_or("");
    split(inner, ',')
        .into_iter()
        .filter(|one| !one.is_empty() && !one.starts_with(':'))
        .map(|one| {
            let one = split(one, '=')[0];
            let (name, bounds) = one.split_once(':').unwrap_or((one, ""));
            (name.trim_start_matches("const ").into(), if one.starts_with("const ") { "" } else { bounds })
        })
        .collect()
}

/// The bounds a `where` clause gives type parameters.
fn wheres(text: &str) -> Vec<(&str, &str)> {
    split(text.strip_prefix("where").unwrap_or("").trim_start(), ',').into_iter().filter_map(|one| {
        // The first `:` that is no part of a `::`.
        let at = one.match_indices(':').map(|(at, _)| at).find(|&at| !one[at + 1..].starts_with(':') && !one[..at].ends_with(':'))?;
        Some((&one[..at], &one[at + 1..]))
    }).collect()
}

#[derive(Default)]
struct Scope {
    /// 0 for `LIBRARY`.
    file: i64,
    vars: Filled,
    this: Option<Ty>,
}

struct Info {
    vars: Vec<(Name, String)>,
    /// S, A, T or C, and the parts after the type parameters.
    kind: char,
    parts: Vec<String>,
}

struct Impl {
    file: i64,
    vars: Vec<(Name, String)>,
    of: Option<Trait>,
    this: Ty,
    parts: String,
}

struct Method {
    id: i64,
    file: i64,
    parts: Vec<String>,
    /// A `#[cfg]` leaves it out of the build that is read (`rust::settle_cfg`).
    left_out: bool,
}

#[derive(Default)]
struct Methods {
    /// By the last name of the type the `impl` is for.
    of_types: HashMap<String, Vec<Rc<Method>>>,
    of_traits: Vec<Rc<Method>>,
}

/// A function's types in terms of its own type parameters (`Ty::Param`), `Self` among them.
struct Signature {
    vars: Vec<Name>,
    params: Vec<Ty>,
    /// The first parameter is `self`, which `params` leaves out.
    method: bool,
    /// It is a `self: Pin<&mut Self>`: the method is one of what a `Pin` holds.
    pinned: bool,
    returns: Ty,
    this: Ty,
    of: Option<Trait>,
}

struct Choice {
    id: Option<i64>,
    signature: Rc<Signature>,
    filled: Filled,
}

enum Look {
    Found(Choice),
    /// This type has no such method: the search goes on to what it dereferences to.
    Missing,
    /// It may have one that is not known, or has two.
    Unsure,
}

struct Row {
    file: i64,
    name: String,
    caller: Option<i64>,
    target: Option<i64>,
    expr: String,
}

pub(crate) struct Rules<'a> {
    db: &'a Connection,
    names: HashMap<(i64, String), Option<Id>>,
    infos: HashMap<Id, Option<Rc<Info>>>,
    impls: HashMap<(Id, bool), Rc<Vec<Impl>>>,
    methods: HashMap<String, Rc<Methods>>,
    /// Whether a name is a type alias somewhere.
    aliases: HashMap<String, bool>,
    signatures: HashMap<i64, Rc<Signature>>,
    listed: HashMap<(&'static str, &'static str), Rc<Signature>>,
    scoped: HashMap<(i64, Id), bool>,
    within: HashMap<i64, Option<Id>>,
    scopes: HashMap<(i64, Option<i64>), Rc<Scope>>,
    firsts: HashMap<i64, i64>,
    rows: HashMap<i64, Option<Rc<Row>>>,
    /// By call and round.
    choices: HashMap<(i64, u8), Option<Rc<Choice>>>,
    values: HashMap<(i64, u8), Ty>,
    depth: usize,
    /// What of types is being read now. One that comes back to itself (`type A = (A, A);`) says nothing.
    seeking: Vec<Sought>,
    depth_of_type: usize,
    /// Whether a type was not read to its end.
    stopped: bool,
    /// Of the field read last (`held`).
    placed: bool,
    /// Open locals (`LET`) by file, number and round.
    opens: HashMap<(i64, i64, u8), Ty>,
    round: u8,
    /// Whether an open local was read.
    opened: bool,
    /// What is being read now: the function or the value of a call, and the round.
    reading: Vec<(char, i64, u8)>,
    /// The first of `reading` that a reading went back to, counted from 1, or 0 where `DEEPEST` stopped it. What comes of such a reading is not kept: it is another one when read on its own.
    cut: usize,
}

#[derive(Clone, PartialEq)]
enum Sought {
    Alias(Id),
    /// An associated type of a type.
    Part(Ty, String),
    /// Whether a type has a trait.
    Has(Ty, Id),
}

struct Cursor<'s> {
    text: &'s str,
    at: usize,
}

impl<'s> Cursor<'s> {
    fn peek(&self) -> u8 {
        self.text.as_bytes().get(self.at).copied().unwrap_or(0)
    }

    fn eat(&mut self, what: &str) -> bool {
        let found = self.text[self.at..].starts_with(what);
        self.at += if found { what.len() } else { 0 };
        found
    }

    fn word(&mut self) -> &'s str {
        let rest = &self.text[self.at..];
        let end = rest.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }

    /// Goes past the bracket that closes the one just passed.
    fn close(&mut self) {
        let mut depth = 1;
        while depth > 0 && self.at < self.text.len() {
            match self.peek() {
                b'(' | b'[' | b'<' | b'{' => depth += 1,
                b'>' if self.text[..self.at].ends_with(['-', '=']) => {}
                b')' | b']' | b'>' | b'}' => depth -= 1,
                _ => {}
            }
            self.at += 1;
        }
    }
}

/// The type that `project()` of `pin_project!` was called on, and whether `of` is what that gives.
fn projected(of: Ty) -> (Ty, bool) {
    match of {
        Ty::Named(Id::Library("PinProjection"), args) => (args.first().cloned().unwrap_or(Ty::Unknown), true),
        of => (of, false),
    }
}

/// What a reference refers to that was kept because it stands behind another.
fn referred(of: Ty) -> Ty {
    match of {
        Ty::Named(Id::Library("&"), args) => args[0].clone(),
        of => of,
    }
}

/// Whether a type is one of another crate than the standard library.
fn foreign(id: &Id) -> bool {
    matches!(id, Id::Other(_)) || matches!(id, Id::Library(name) if name.contains("::") && last(name).starts_with(char::is_uppercase))
}

/// Whether file `at` is of the module of file `of` or of one below it, or with `up` of the module above.
// shortcut: a module's place is read from the path of its file, resolve `#[path]` when a repository needs it.
fn in_module(at: &str, of: &str, up: bool) -> bool {
    let (dir, name) = of.rsplit_once('/').unwrap_or(("", of));
    let root = name == RUST_MAIN_FILE || RUST_LIB.rsplit('/').next() == Some(name) || matches!(dir.rsplit('/').next(), Some("tests" | "benches" | "examples" | "bin"));
    let own = if root || name == RUST_MOD { dir } else { of.trim_end_matches(RUST_EXT) };
    let of = if up { own.rsplit_once('/').map_or("", |(dir, _)| dir) } else { own };
    match at.strip_prefix(of) {
        // `main` and what is in `bin` are crates of their own.
        Some(rest) if of.is_empty() || rest.starts_with('/') => rest.trim_start_matches('/') != RUST_MAIN_FILE && !rest.trim_start_matches('/').starts_with("bin/"),
        Some(rest) => up && rest == RUST_EXT,
        None => false,
    }
}

fn of_std(path: &str) -> bool {
    ["std::", "core::", "alloc::"].iter().any(|of| path.starts_with(of))
}

fn named(name: &'static str, args: Vec<Ty>) -> Ty {
    Ty::Named(Id::Library(name), args.into())
}

/// Whether a value has one of these standard traits is not stored: the code compiles, so it is taken to.
fn every_value_has(of: &Id) -> bool {
    matches!(of, Id::Other(name) if matches!(last(name), "Sized" | "Clone" | "Send" | "Sync" | "Unpin" | "Debug" | "Default" | "Into" | "Display" | "Copy" | "Eq" | "PartialEq" | "Hash" | "Ord"))
}

fn has_param(of: &Ty) -> bool {
    match of {
        Ty::Param(_) => true,
        Ty::Named(_, args) | Ty::Tuple(args) => args.iter().any(has_param),
        Ty::Fn(params, returns) => params.iter().any(has_param) || has_param(returns),
        Ty::Bound(of) => of.iter().any(|of| of.args.iter().any(has_param) || of.parts.iter().any(|(_, of)| has_param(of))),
        Ty::Part(of, _) => has_param(of),
        Ty::Unknown => false,
    }
}

fn put(filled: &mut Filled, name: &Name, of: &Ty) {
    match filled.iter_mut().find(|(known, _)| known == name) {
        // `left.map(Either::Left).or_else(|| right.map(Either::Right))`: each says one half.
        Some((_, known)) if open(known) => *known = met(known, of),
        Some(_) => {}
        None if *of != Ty::Unknown => filled.push((name.clone(), of.clone())),
        None => {}
    }
}

/// Fills the type parameters of `pattern` from `of`. False when the two cannot be one type.
fn fit(pattern: &Ty, of: &Ty, filled: &mut Filled) -> bool {
    match (pattern, of) {
        (Ty::Param(name), _) => {
            put(filled, name, of);
            true
        }
        (Ty::Named(one, args), Ty::Named(other, given)) => {
            if one != other {
                // `&Vec<T>` is passed where `&[T]` is asked for, and `&Box<T>` where `&T` is.
                return if *one == Id::Library("[]") && matches!(other, Id::Library("Vec" | "VecDeque")) { fit(&args[0], given.first().unwrap_or(&Ty::Unknown), filled) } else { false };
            }
            args.iter().zip(given.iter()).fold(true, |fits, (one, other)| fit(one, other, filled) && fits)
        }
        (Ty::Tuple(ones), Ty::Tuple(others)) if ones.len() == others.len() => ones.iter().zip(others.iter()).fold(true, |fits, (one, other)| fit(one, other, filled) && fits),
        (Ty::Fn(_, one), Ty::Fn(_, other)) => fit(one, other, filled),
        (Ty::Named(..), Ty::Tuple(_)) | (Ty::Tuple(_), Ty::Named(..)) => false,
        _ => true,
    }
}

/// What a value is without the pointers around it: `Box<dyn Fn(A) -> B>` is called like what it holds.
fn pointed(of: Ty) -> Ty {
    let mut of = referred(of);
    while let Ty::Named(Id::Library("Box" | "Rc" | "Arc"), args) = &of {
        of = args.first().cloned().unwrap_or(Ty::Unknown);
    }
    of
}

/// Whether a part of a type is not known.
fn open(of: &Ty) -> bool {
    match of {
        Ty::Unknown => true,
        Ty::Named(_, args) | Ty::Tuple(args) => args.iter().any(open),
        _ => false,
    }
}

/// A type with what it leaves open taken from another reading of it.
fn met(of: &Ty, other: &Ty) -> Ty {
    let all = |ones: &[Ty], others: &[Ty]| ones.iter().zip(others).map(|(one, other)| met(one, other)).collect::<Rc<[Ty]>>();
    match (of, other) {
        (Ty::Unknown, _) => other.clone(),
        (Ty::Named(id, args), Ty::Named(known, given)) if id == known && args.len() == given.len() => Ty::Named(id.clone(), all(args, given)),
        (Ty::Tuple(ones), Ty::Tuple(others)) if ones.len() == others.len() => Ty::Tuple(all(ones, others)),
        _ => of.clone(),
    }
}

/// The type of an open local with what another reading of it, of a part of it or of what it dereferences to says.
fn refined(of: &Ty, told: &Ty) -> Ty {
    match (of, told) {
        (Ty::Tuple(ones), Ty::Tuple(others)) => Ty::Tuple(ones.iter().enumerate().map(|(at, one)| others.get(at).map_or(one.clone(), |other| refined(one, other))).collect()),
        (Ty::Named(id, args), Ty::Named(other, given)) if id != other => {
            // `&mut Vec<T>` is given where `&mut [T]` is asked for.
            if *other == Id::Library("[]") && matches!(id, Id::Library(name) if library()[name].deref == "[T]") {
                return Ty::Named(id.clone(), Rc::new([met(&args[0], &given[0])]));
            }
            Ty::Named(id.clone(), args.iter().map(|arg| if matches!(arg, Ty::Named(..)) { refined(arg, told) } else { arg.clone() }).collect())
        }
        _ => met(of, told),
    }
}

/// The type a method is called on, in terms of its type parameters.
fn on(choice: &Choice) -> Ty {
    let this = choice.filled.iter().find(|(name, _)| **name == *"Self").map(|(_, of)| of);
    match (choice.id, this) {
        (None, Some(Ty::Named(id @ Id::Library(name), _))) => Ty::Named(id.clone(), library()[name].vars.iter().map(|name| Ty::Param((*name).into())).collect()),
        (None, _) => Ty::Unknown,
        _ => choice.signature.this.clone(),
    }
}

/// The items that a call of `collect()` and the like puts into the type it is asked for.
fn gives(row: &Row, choice: &Choice) -> Option<Ty> {
    let gathers = choice.id.is_none() && matches!(row.name.as_str(), "collect" | "unzip" | "partition");
    gathers.then(|| choice.filled.iter().find(|(name, _)| **name == *"T").map_or(Ty::Unknown, |(_, of)| of.clone()))
}

/// What that call makes of these items when a type with open parts is asked for.
fn gathered(name: &str, asked: &Ty, item: &Ty) -> Ty {
    match (asked, item) {
        (Ty::Tuple(asked), Ty::Tuple(items)) if name == "unzip" && asked.len() == items.len() => Ty::Tuple(asked.iter().zip(items.iter()).map(|(asked, item)| gathered("collect", asked, item)).collect()),
        (Ty::Tuple(asked), _) if name == "partition" => Ty::Tuple(asked.iter().map(|asked| gathered("collect", asked, item)).collect()),
        (Ty::Named(id @ Id::Library("Option" | "Result"), args), Ty::Named(of, given)) if id == of && !args.is_empty() => {
            Ty::Named(id.clone(), args.iter().zip(given.iter()).enumerate().map(|(at, (asked, given))| if at == 0 { gathered(name, asked, given) } else { met(asked, given) }).collect())
        }
        // `Box<[_]>`
        (Ty::Named(id @ Id::Library("Box" | "Rc" | "Arc"), args), _) if matches!(args.first(), Some(Ty::Named(Id::Library("[]"), _))) => Ty::Named(id.clone(), Rc::new([gathered(name, &args[0], item)])),
        (Ty::Named(id @ Id::Library(of), args), _) => {
            let filled: Vec<Ty> = match (library()[of].item, item) {
                ("T", _) => vec![item.clone()],
                ("(K,V)", Ty::Tuple(items)) => items.to_vec(),
                ("" | "(K,V)", _) => Vec::new(),
                // The parameter of a `SmallVec` is an array of its items.
                _ => vec![named("[]", vec![item.clone()])],
            };
            Ty::Named(id.clone(), args.iter().enumerate().map(|(at, asked)| filled.get(at).map_or(asked.clone(), |of| met(asked, of))).collect())
        }
        _ => asked.clone(),
    }
}

/// Whether `of` is what `pattern` asks for and nothing else could be. A type parameter alone takes too much to tell.
fn exact(pattern: &Ty, of: &Ty) -> bool {
    let all = |ones: &[Ty], others: &[Ty]| ones.len() == others.len() && ones.iter().zip(others).all(|(one, other)| matches!(one, Ty::Param(_)) || exact(one, other));
    match (pattern, of) {
        (Ty::Named(one, args), Ty::Named(other, given)) => one == other && all(args, given),
        (Ty::Tuple(ones), Ty::Tuple(others)) => all(ones, others),
        _ => false,
    }
}

impl<'a> Rules<'a> {
    pub(crate) fn new(db: &'a Connection) -> Self {
        Rules {
            db,
            names: HashMap::new(),
            infos: HashMap::new(),
            impls: HashMap::new(),
            methods: HashMap::new(),
            aliases: HashMap::new(),
            signatures: HashMap::new(),
            listed: HashMap::new(),
            scoped: HashMap::new(),
            within: HashMap::new(),
            scopes: HashMap::new(),
            firsts: HashMap::new(),
            rows: HashMap::new(),
            choices: HashMap::new(),
            values: HashMap::new(),
            depth: 0,
            placed: false,
            seeking: Vec::new(),
            depth_of_type: 0,
            stopped: false,
            opens: HashMap::new(),
            round: ROUNDS,
            opened: false,
            reading: Vec::new(),
            cut: usize::MAX,
        }
    }

    /// The method a call made on a value refers to, when these rules decide it.
    pub(crate) fn link(&mut self, call: i64, name: &str) -> Read<Option<i64>> {
        self.cut = usize::MAX;
        let method = if self.named_methods(name)?.is_empty() { None } else { self.choose(call)?.and_then(|choice| choice.id) };
        if method.is_none() && name.starts_with(|c: char| c.is_ascii_uppercase()) {
            return self.built(call, name);
        }
        Ok(method)
    }

    /// Whether call `call`, which `link` found nothing for, is of a function or method from outside the repository.
    /// Traits of the repository give their methods to any type, so with one of that name nothing is said, nor where an `impl` here of a library trait may be meant (`OURS`).
    pub(crate) fn outside(&mut self, call: i64, name: &str) -> Read<bool> {
        self.cut = usize::MAX;
        let found = self.outside_read(call, name)?;
        Ok(found && self.cut == usize::MAX)
    }

    fn outside_read(&mut self, call: i64, name: &str) -> Read<bool> {
        let Some(row) = self.row(call)? else { return Ok(false) };
        let pieces = split(&row.expr, '|');
        let path = pieces[0].strip_prefix("P(").and_then(|path| path.strip_suffix(')'));
        let first = match pieces.get(1).filter(|piece| !piece.starts_with('>') && !piece.is_empty()) {
            Some(piece) => Some(self.value(piece, &row)?),
            None => None,
        };
        let given = match &first {
            Some(first) => self.away(first)?,
            None => true,
        };
        if ours().contains(&name) && path.is_some() && !given {
            return Ok(false);
        }
        let choice = self.choose(call)?;
        let of = match path.map(|path| path.rsplit_once("::")) {
            Some(Some((of, _))) => {
                // `tokio::time::sleep()`, `mem::take()`: a function of a module.
                if last(of).starts_with(|c: char| c.is_ascii_lowercase()) && !is_rust_primitive(of) {
                    return Ok(self.resolve(row.file, of)?.is_some_and(|of| of.is_outside()));
                }
                // A function called through a trait is that of a type.
                let scope = self.scope(&row)?;
                let named = self.parse(of, &scope)?;
                match &named {
                    Ty::Named(Id::Library(of), _) if !is_trait(of) => {}
                    Ty::Named(Id::Other(of), _) if of_std(of.trim_start_matches(':')) && !is_trait(of) => {}
                    // Whether a name of another crate is a trait is not known, but a trait has no variants and hardly a `new`.
                    Ty::Named(of, _) if matches!(of, Id::Other(_)) && of.is_outside() && (given || name == "new" || name.starts_with(|c: char| c.is_ascii_uppercase())) => {}
                    _ => return Ok(false),
                }
                named
            }
            Some(None) => return Ok(false),
            None => self.value(pieces[0], &row)?,
        };
        // What a function returns as `impl Trait` is of a type that may be here.
        if matches!(of, Ty::Bound(_)) && (!pieces[0].starts_with(['t', 'f', 's']) || pieces[0].contains("c(")) {
            return Ok(false);
        }
        let methods = self.named_methods(name)?;
        if let Some(choice) = choice {
            // `clone` of a type of the repository is what `derive` writes.
            let ours = matches!(name, "clone" | "to_owned") && !matches!(&choice.signature.returns, Ty::Named(id, _) if !matches!(id, Id::Repo(..)));
            return Ok(choice.id.is_none() && !ours && (path.is_some() || !self.hides(&of, &methods)?));
        }
        if !methods.of_traits.is_empty() || ours().contains(&name) && !given {
            return Ok(false);
        }
        self.away_with(&of, &methods)
    }

    /// Whether a type and all its type arguments are from outside the repository.
    fn away(&mut self, of: &Ty) -> Read<bool> {
        Ok(match of {
            Ty::Named(id, args) => id.is_outside() && self.all_away(args)?,
            Ty::Tuple(parts) => self.all_away(parts)?,
            _ => false,
        })
    }

    fn all_away(&mut self, of: &[Ty]) -> Read<bool> {
        for one in of {
            if !self.away(one)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether what a pointer of the library points to may have a method that comes before the pointer's own: how the pointer is held (`Pin<&mut T>`) is not read.
    fn hides(&mut self, of: &Ty, methods: &Methods) -> Read<bool> {
        let mut of = of.clone();
        for _ in 0..8 {
            match &of {
                Ty::Named(Id::Library(name), _) if library()[name].deref.is_empty() => return Ok(false),
                Ty::Named(Id::Library(_), _) => {}
                Ty::Named(id @ Id::Repo(..), _) => return Ok(methods.of_types.contains_key(id.own())),
                Ty::Named(..) => return Ok(false),
                _ => return Ok(true),
            }
            of = self.part(&of, "Target", Some("Deref"))?;
        }
        Ok(true)
    }

    /// Whether a method of a value of type `of`, which no `impl` read has, can only be one from outside: neither the type nor what it dereferences to is of the repository.
    fn away_with(&mut self, of: &Ty, methods: &Methods) -> Read<bool> {
        let mut of = of.clone();
        for _ in 0..8 {
            let (deref, args) = match &of {
                Ty::Named(Id::Library(name), args) => (library()[name].deref, args),
                Ty::Named(id, args) if id.is_outside() => ("", args),
                Ty::Bound(traits) => {
                    let above = self.above(traits)?;
                    return Ok(!above.is_empty() && above.iter().all(|of| of.id.is_outside()));
                }
                _ => return Ok(false),
            };
            if deref.is_empty() {
                // It may point to one of its arguments.
                for arg in args.iter() {
                    if !self.away(arg)? && !matches!(arg, Ty::Named(id @ Id::Repo(..), args) if args.is_empty() && !methods.of_types.contains_key(id.own())) {
                        return Ok(false);
                    }
                }
                return Ok(true);
            }
            of = self.part(&of, "Target", Some("Deref"))?;
        }
        Ok(false)
    }

    /// What declares the field a place names (`Facts::places`, `rust_read.rs`): `LINE;f(E;name)` for `E.name`, `LINE;v(E;PATH;name)` for a field of a struct expression or pattern of PATH. The line is that of the place in `file`.
    pub(crate) fn member(&mut self, file: i64, place: &str) -> Read<Held> {
        self.cut = usize::MAX;
        let Some((line, expr)) = place.split_once(';').and_then(|(line, expr)| Some((line.parse::<i64>().ok()?, expr))) else { return Ok(Held::Unknown) };
        // The function around gives the type parameters and `Self`. Of two on the same lines it is not known which it is.
        let around: Vec<(i64, i64, i64)> = self
            .db
            .prepare_cached("SELECT id, line, end_line FROM symbol WHERE file = ?1 AND line <= ?2 AND end_line >= ?2 AND substr(written, 1, 1) IN ('f', 'i', 't') ORDER BY line DESC, end_line LIMIT 2")?
            .query_map(params![file, line], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        if matches!(around[..], [(_, first, last), (_, other_first, other_last)] if (first, last) == (other_first, other_last)) {
            return Ok(Held::Unknown);
        }
        let row = Row { file, name: String::new(), caller: around.first().map(|(id, ..)| *id), target: None, expr: String::new() };
        let parts = split(expr.get(2..expr.len().saturating_sub(1)).unwrap_or(""), ';');
        let held = match (expr.as_bytes().first(), &parts[..]) {
            (Some(b'f'), [of, name]) => {
                let of = self.value(of, &row)?;
                self.holds(of, name, file, line)?
            }
            (Some(b'v'), [of, path, name]) => {
                let (of, _) = projected(referred(self.value(of, &row)?));
                // `E::V::<T> { .. }`: what the variant is of does not say which it is.
                let path = match path.rfind("::<") {
                    Some(at) if path.ends_with('>') && !path[at..].contains(">::") => &path[..at],
                    _ => *path,
                };
                match self.shaped(&of, path, &row)? {
                    // `S { .. }`, `S::Variant { .. }` and `Self` name a type where they stand; a longer path or a variant known by an import does not name one declared in a function.
                    Some((id, under)) => {
                        let named = if under.is_empty() { path } else { path.rsplit_once("::").map_or("::", |(of, _)| of) };
                        self.declares(&id, &under, name, file, line, !named.split('<').next().unwrap_or("").contains("::"))?.unwrap_or(Held::Unknown)
                    }
                    None => {
                        let scope = self.scope(&row)?;
                        let mut outside = false;
                        let mut named = None;
                        for of in [Some(path), path.rsplit_once("::").map(|(of, _)| of)].into_iter().flatten() {
                            match self.parse(of, &scope)? {
                                // A struct or a variant of an enum of another crate.
                                Ty::Named(id, _) if id.is_outside() => outside = true,
                                Ty::Named(id, _) if of == path && !path.contains("::") => named = Some(id),
                                _ => {}
                            }
                        }
                        match named {
                            // A name several types of the file have: the one known where the place stands.
                            Some(id) => self.declares(&id, "", name, file, line, true)?.unwrap_or(Held::Unknown),
                            None if outside => Held::Outside,
                            None => Held::Unknown,
                        }
                    }
                }
            }
            _ => Held::Unknown,
        };
        // What was not read to its end says nothing of what a type lacks.
        Ok(if held == Held::Outside && self.cut != usize::MAX { Held::Unknown } else { held })
    }

    /// What declares field `name` of a value of type `of`: its type, or the first it dereferences to that has a field of the name.
    fn holds(&mut self, of: Ty, name: &str, file: i64, line: i64) -> Read<Held> {
        let (mut of, _) = projected(referred(of));
        for _ in 0..8 {
            let args = match &of {
                Ty::Named(id @ Id::Repo(..), _) => match self.declares(id, "", name, file, line, false)? {
                    Some(held) => return Ok(held),
                    None => None,
                },
                Ty::Named(Id::Library(listed), args) if library()[listed].deref.is_empty() => Some(args.clone()),
                Ty::Named(Id::Library(_), _) => None,
                Ty::Named(id, args) if id.is_outside() => Some(args.clone()),
                _ => return Ok(Held::Unknown),
            };
            // A type of another crate that is not known to dereference has its own fields, unless it may point to one of its arguments.
            if let Some(args) = args {
                return Ok(if self.all_away(&args)? { Held::Outside } else { Held::Unknown });
            }
            of = referred(self.part(&of, "Target", Some("Deref"))?);
        }
        Ok(Held::Unknown)
    }

    /// The definitions that write field `name` of the struct or union `id`, or of its variant written `under`. None if no type of that name has such a field.
    /// `file` and `line` are where the field is named: a type declared in a function is known inside it only. With `here` the place itself writes the name of the type, which means the nearest one.
    fn declares(&mut self, id: &Id, under: &str, name: &str, file: i64, line: i64, here: bool) -> Read<Option<Held>> {
        const AROUND: &str = "s.file = v.file AND s.line <= v.line AND s.end_line >= v.line AND substr(s.written, 1, 1) IN ('f', 'i', 't')";
        let Id::Repo(of_file, of) = id else { return Ok(Some(Held::Unknown)) };
        // The types of the name in its file: the first line of the function each is declared in (0 for none), its definition, its lines and what it writes.
        // The methods a macro writes for a type have the lines of its call, so only a type bound in a function is in one.
        let mut found: Vec<(Option<i64>, i64, i64, i64, String, String)> = self
            .db
            .prepare_cached(&format!(
                "SELECT CASE WHEN v.binding = 'local' THEN (SELECT max(s.line) FROM symbol s WHERE {AROUND}) ELSE 0 END, v.id, v.line, v.end_line, v.written, ifnull(v.container, '') FROM symbol v WHERE v.file = ?1 AND v.name = ?2 AND substr(v.written, 1, 1) = 'S'"
            ))?
            .query_map(params![of_file, &**of], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)))?
            .collect::<Result<_, _>>()?;
        let all = found.len();
        found.retain(|(.., written, _)| split(written, '|').get(2).is_some_and(|fields| split(fields, ';').iter().any(|field| field.strip_prefix(under).and_then(|field| field.strip_prefix(name)).is_some_and(|rest| rest.starts_with(':')))));
        // A type a macro writes, or one that `cfg` leaves out: its fields are not known.
        if found.is_empty() {
            return Ok(if all == 0 { Some(Held::Unknown) } else { None });
        }
        // A value of one of the name that lacks the field has it only through what it dereferences to.
        if found.len() < all && !here && self.impls(id, false)?.iter().any(|one| one.of.as_ref().is_some_and(|of| last(of.id.own()) == "Deref")) {
            return Ok(Some(Held::Unknown));
        }
        let around: Vec<i64> = self
            .db
            .prepare_cached("SELECT line FROM symbol WHERE file = ?1 AND ?1 = ?3 AND line <= ?2 AND end_line >= ?2 AND substr(written, 1, 1) IN ('f', 'i', 't')")?
            .query_map(params![file, line, of_file], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        // One declared in a block outside every function is known in that block only, which is not read.
        if found.iter().any(|(inside, ..)| inside.is_none()) {
            return Ok(Some(Held::Unknown));
        }
        found.retain(|(inside, ..)| *inside == Some(0) || inside.is_some_and(|inside| around.contains(&inside)));
        if here {
            let nearest = found.iter().map(|(inside, ..)| *inside).max();
            found.retain(|(inside, ..)| Some(*inside) == nearest);
        }
        if here && found.len() > 1 {
            // Several outside every function, each in a module of the file: a name means the one of the module it is written in, which the free function or the constant around the place tells.
            // A `use` in a function that gives the name another meaning leaves it unknown before this is asked (`parse`).
            let module: Option<String> = self
                .db
                .prepare_cached("SELECT ifnull(container, '') FROM symbol WHERE file = ?1 AND ?1 = ?3 AND line <= ?2 AND end_line >= ?2 AND binding IN ('module', 'static') AND substr(written, 1, 1) IN ('f', 'C') ORDER BY line LIMIT 1")?
                .query_row(params![file, line, of_file], |row| row.get(0))
                .optional()?;
            if let Some(module) = module {
                found.retain(|(.., within)| *within == module);
            }
        }
        let [(_, symbol, first, last, ..)] = found[..] else { return Ok(Some(Held::Unknown)) };
        let Some(variant) = under.strip_suffix('.') else { return Ok(Some(Held::By(vec![symbol]))) };
        let variants: Vec<i64> = self
            .db
            .prepare_cached("SELECT id FROM symbol WHERE file = ?1 AND name = ?2 AND container = ?3 AND kind = 'variable' AND binding = 'static' AND line BETWEEN ?4 AND ?5")?
            .query_map(params![of_file, variant, &**of, first, last], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(Some(if let [only] = variants[..] { Held::By(vec![only]) } else { Held::Unknown }))
    }

    /// What call `call` is made on: a type of its own runs the method the call is linked to, and `dyn T`, `impl T` or a type parameter may run any other of the trait.
    pub(crate) fn made_on(&mut self, call: i64) -> Read<On> {
        self.cut = usize::MAX;
        let choice = self.choose(call)?;
        Ok(if choice.is_some_and(|choice| matches!(choice.signature.this, Ty::Named(..))) { On::Itself } else { On::Unknown })
    }

    /// The method `Trait::f(x)` runs, by the type of x: such a call is linked to the one the trait declares.
    pub(crate) fn runs(&mut self, call: i64) -> Read<Option<i64>> {
        self.cut = usize::MAX;
        let Some(row) = self.row(call)? else { return Ok(None) };
        let pieces = split(&row.expr, '|');
        let Some((of, name)) = pieces[0].strip_prefix("P(").and_then(|path| path.strip_suffix(')')).and_then(|path| path.rsplit_once("::")) else { return Ok(None) };
        // `<T as Trait>::f(x)` says of which type, whatever x is.
        let Some(first) = pieces.get(1).filter(|piece| !piece.starts_with('>') && !of.starts_with('<')) else { return Ok(None) };
        let scope = self.scope(&row)?;
        let of = self.parse(of, &scope)?;
        Ok(self.by_argument(&of, name, first, &row)?.and_then(|choice| choice.id))
    }

    /// The variant `Self::Circle(..)` or `Alias::Circle(..)` builds. An enum declared in a function counts there only, before others of its name.
    fn built(&mut self, call: i64, name: &str) -> Read<Option<i64>> {
        const INSIDE: &str = "s.line <= v.line AND s.end_line >= v.line AND substr(s.written, 1, 1) IN ('f', 'i', 't')";
        let Some(row) = self.row(call)? else { return Ok(None) };
        let Some((of, _)) = split(&row.expr, '|')[0].strip_prefix("P(").and_then(|path| path.rsplit_once("::")) else { return Ok(None) };
        let scope = self.scope(&row)?;
        let Ty::Named(Id::Repo(file, of), _) = self.parse(of, &scope)? else { return Ok(None) };
        let around: Vec<i64> = self
            .db
            .prepare_cached(&format!("SELECT s.line FROM call v JOIN symbol s ON s.file = v.file AND {INSIDE} WHERE v.id = ?1 AND v.file = ?2"))?
            .query_map([call, file], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let mut found: Vec<(i64, i64)> = self
            .db
            .prepare_cached(&format!("SELECT coalesce((SELECT max(s.line) FROM symbol s WHERE s.file = v.file AND {INSIDE}), 0), v.id FROM symbol v WHERE v.file = ?1 AND v.name = ?2 AND v.container = ?3 AND v.kind = 'variable' AND v.binding = 'static'"))?
            .query_map(params![file, name, &*of], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        found.retain(|(inside, _)| *inside == 0 || around.contains(inside));
        let nearest = found.iter().map(|(inside, _)| *inside).max();
        found.retain(|(inside, _)| Some(*inside) == nearest);
        Ok(if let [(_, only)] = found[..] { Some(only) } else { None })
    }

    // Names and types.

    /// What a type name or path written in `file` names.
    fn resolve(&mut self, file: i64, path: &str) -> Read<Option<Id>> {
        if file == 0 {
            return Ok(library().get_key_value(path).map(|(name, _)| Id::Library(name)));
        }
        if let Some(known) = self.names.get(&(file, path.to_string())) {
            return Ok(known.clone());
        }
        let found = self.resolved(file, path)?;
        self.names.insert((file, path.to_string()), found.clone());
        Ok(found)
    }

    fn resolved(&mut self, file: i64, path: &str) -> Read<Option<Id>> {
        let listed = |name: &str| library().get_key_value(name).map(|(name, _)| Id::Library(name));
        if !path.contains("::") {
            // A type of an inline module is written with its path where a `use` gives the rest of the file another one of that name.
            const HERE: &str = "SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND name = ?2 AND substr(written, 1, 1) IN ('S', 'A', 'T')
                AND (binding IS NOT 'static' OR NOT EXISTS (SELECT 1 FROM import WHERE file = ?1 AND local = ?2 AND spec <> '')))";
            let here: bool = self.db.prepare_cached(HERE)?.query_row(params![file, path], |row| row.get(0))?;
            if here {
                return Ok(Some(Id::Repo(file, path.into())));
            }
        }
        let rows: Vec<(Option<i64>, Option<String>, String, String)> = self
            .db
            // A path to an enum's variant (`Shape::Round`) names no type, also when the file has a type called as the variant.
            .prepare_cached(
                "SELECT def_file, def_name, spec, name FROM import i WHERE file = ?1 AND local = ?2
                    AND NOT EXISTS (SELECT 1 FROM symbol v WHERE v.file = i.def_file AND v.name = i.name AND v.kind = 'variable' AND i.def_name = v.container || '::' || v.name)",
            )?
            .query_map(params![file, path], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
            .collect::<Result<_, _>>()?;
        let mut defined: Vec<(i64, &str)> = rows.iter().filter_map(|(file, name, ..)| Some(((*file)?, last(name.as_deref()?)))).collect();
        defined.sort_unstable();
        defined.dedup();
        // `use serde::Deserialize;` gives a trait and the macro that derives it.
        if defined.len() > 1 {
            let mut types = Vec::new();
            for one in &defined {
                if self.db.prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND name = ?2 AND substr(written, 1, 1) IN ('S', 'A', 'T'))")?.query_row(params![one.0, one.1], |row| row.get(0))? {
                    types.push(*one);
                }
            }
            if types.is_empty() {
                return Ok(None);
            }
            defined = types;
        }
        match defined[..] {
            [(file, name)] => return Ok(Some(Id::Repo(file, name.into()))),
            [] => {}
            _ => return Ok(None),
        }
        // A type a macro writes has no definition to read, but an `impl` in the file names it.
        if rows.is_empty() && !path.contains("::") && listed(path).is_none() {
            let named: bool = self.db.prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND container = ?2 AND substr(written, 1, 1) = 'i')")?.query_row(params![file, path], |row| row.get(0))?;
            if named {
                return Ok(Some(Id::Repo(file, path.into())));
            }
        }
        let outside = rows.iter().map(|(_, def, spec, name)| def.as_deref().unwrap_or(if spec.is_empty() { name } else { spec })).find(|of| of.contains("::")).unwrap_or(path);
        let (known_outside, outside) = outside.strip_prefix("::").map_or((of_std(outside) || is_rust_primitive(outside), outside), |outside| (true, outside));
        let outside = others().0.get(outside).copied().unwrap_or(outside);
        let of = last(outside);
        let known = !outside.contains("::") || of_std(outside) || ALIKE.contains(&of);
        let whole = ["core::", "alloc::"].iter().find_map(|of| outside.strip_prefix(of)).map_or(outside.to_string(), |rest| format!("std::{rest}"));
        Ok(Some(listed(&whole).or_else(|| listed(of).filter(|_| known)).unwrap_or_else(|| Id::Other(if known_outside { format!("::{whole}") } else { whole }.into()))))
    }

    fn info(&mut self, id: &Id) -> Read<Option<Rc<Info>>> {
        let Id::Repo(file, name) = id else { return Ok(None) };
        if let Some(known) = self.infos.get(id) {
            return Ok(known.clone());
        }
        let mut found: Vec<String> = self
            .db
            .prepare_cached("SELECT DISTINCT written FROM symbol WHERE file = ?1 AND name = ?2 AND written IS NOT NULL AND substr(written, 1, 1) IN ('S', 'A', 'T', 'C')")?
            .query_map(params![file, &**name], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let info = (found.len() == 1).then(|| {
            let written = found.remove(0);
            let mut parts = split(&written, '|');
            let kind = parts.remove(0).chars().next().unwrap_or('S');
            let vars = if kind == 'C' { "" } else { parts.remove(0) };
            Rc::new(Info { vars: variables(vars).into_iter().map(|(name, bounds)| (name, bounds.to_string())).collect(), kind, parts: parts.into_iter().map(str::to_string).collect() })
        });
        self.infos.insert(id.clone(), info.clone());
        Ok(info)
    }

    fn parse(&mut self, text: &str, scope: &Scope) -> Read<Ty> {
        let mut at = Cursor { text, at: 0 };
        self.ty(&mut at, scope)
    }

    fn ty(&mut self, at: &mut Cursor, scope: &Scope) -> Read<Ty> {
        if self.depth_of_type >= DEEPEST_TYPE {
            self.stopped = true;
            at.at = at.text.len();
            return Ok(Ty::Unknown);
        }
        self.depth_of_type += 1;
        let of = self.ty_at(at, scope);
        self.depth_of_type -= 1;
        of
    }

    /// Reads something of a type, or gives None where that is being read already.
    fn seek<T>(&mut self, of: Sought, read: impl FnOnce(&mut Self) -> Read<T>) -> Read<Option<T>> {
        if self.seeking.len() >= DEEPEST_SOUGHT || self.seeking.contains(&of) {
            self.stopped = true;
            return Ok(None);
        }
        self.seeking.push(of);
        let found = read(self);
        self.seeking.pop();
        found.map(Some)
    }

    fn ty_at(&mut self, at: &mut Cursor, scope: &Scope) -> Read<Ty> {
        loop {
            match at.peek() {
                b'&' | b'*' | b' ' => at.at += 1,
                _ if at.eat("for<") => at.close(),
                _ if at.eat("const ") || at.eat("unsafe ") || at.eat("extern ") => {}
                _ => break,
            }
        }
        Ok(match at.peek() {
            b'(' => {
                at.at += 1;
                let start = at.at;
                let mut list = self.list(at, scope, b')')?.0;
                match list.len() {
                    1 if !at.text[start..at.at].ends_with(",)") => list.remove(0),
                    _ => Ty::Tuple(list.into()),
                }
            }
            b'[' => {
                at.at += 1;
                let of = self.ty(at, scope)?;
                at.close();
                named("[]", vec![of])
            }
            b'<' => {
                at.at += 1;
                let of = self.ty(at, scope)?;
                at.close();
                self.rest(at, of)
            }
            b'{' => {
                at.at += 1;
                at.close();
                Ty::Unknown
            }
            c if c.is_ascii_alphabetic() || c == b'_' || c == b':' => {
                let start = at.at;
                let word = at.word();
                match word {
                    "impl" | "dyn" => {
                        let bounds = self.bounds(at, scope)?;
                        self.bound(bounds)
                    }
                    "_" => Ty::Unknown,
                    _ => {
                        at.at = start;
                        self.path(at, scope)?
                    }
                }
            }
            _ => {
                at.at += 1;
                at.word();
                Ty::Unknown
            }
        })
    }

    /// Types up to `end`, and the associated types written among them (`Item=T`).
    fn list(&mut self, at: &mut Cursor, scope: &Scope, end: u8) -> Read<(Vec<Ty>, Vec<(Name, Ty)>)> {
        let (mut list, mut parts) = (Vec::new(), Vec::new());
        loop {
            match at.peek() {
                0 => break,
                c if c == end => {
                    at.at += 1;
                    break;
                }
                b',' | b' ' => at.at += 1,
                _ => {
                    let start = at.at;
                    let name = at.word();
                    if !name.is_empty() && at.peek() == b'=' {
                        at.at += 1;
                        let of = self.ty(at, scope)?;
                        parts.push((name.into(), of));
                    } else {
                        at.at = start;
                        list.push(self.ty(at, scope)?);
                        if at.at == start {
                            at.at += 1;
                        }
                    }
                }
            }
        }
        Ok((list, parts))
    }

    /// `::Item` after a type.
    fn rest(&mut self, at: &mut Cursor, mut of: Ty) -> Ty {
        while at.eat("::") {
            let name = at.word();
            of = Ty::Part(Rc::new(of), name.into());
        }
        of
    }

    /// `A+B`: the traits, or a function type.
    fn bounds(&mut self, at: &mut Cursor, scope: &Scope) -> Read<Vec<Ty>> {
        let mut found = Vec::new();
        loop {
            while matches!(at.peek(), b' ' | b'+') {
                at.at += 1;
            }
            match at.peek() {
                b'?' => {
                    at.at += 1;
                    at.word();
                }
                b'(' => {
                    at.at += 1;
                    found.extend(self.bounds(at, scope)?);
                    at.close();
                }
                c if c.is_ascii_alphabetic() || c == b':' => found.push(match self.ty(at, scope)? {
                    // What bounds a type is a trait, so one of another crate is too.
                    Ty::Named(id @ Id::Other(_), args) => Ty::Bound(Rc::new([Trait { id, args, parts: Vec::new() }])),
                    of => of,
                }),
                _ => break,
            }
            if at.peek() != b'+' {
                break;
            }
        }
        Ok(found)
    }

    fn bound(&mut self, of: Vec<Ty>) -> Ty {
        if let Some(function) = of.iter().find(|of| matches!(of, Ty::Fn(..))) {
            return function.clone();
        }
        Ty::Bound(of.into_iter().flat_map(|of| if let Ty::Bound(of) = of { of.to_vec() } else { Vec::new() }).collect())
    }

    /// A path with type arguments. A trait is the type of anything that has it.
    fn path(&mut self, at: &mut Cursor, scope: &Scope) -> Read<Ty> {
        let mut name = String::new();
        let (mut args, mut parts) = (Vec::new(), Vec::new());
        if at.eat("::") {
            name.push_str("::");
        }
        loop {
            let word = at.word();
            if name.is_empty() {
                let var = if word == "Self" { scope.this.clone() } else { scope.vars.iter().rev().find(|(of, _)| **of == *word).map(|(_, of)| of.clone()) };
                if let Some(of) = var {
                    return Ok(self.rest(at, of));
                }
            }
            name.push_str(word);
            if at.eat("::<") || at.eat("<") {
                (args, parts) = self.list(at, scope, b'>')?;
            }
            if at.peek() == b'(' && matches!(word, "Fn" | "FnMut" | "FnOnce" | "AsyncFn" | "AsyncFnMut" | "AsyncFnOnce" | "fn") {
                at.at += 1;
                let params = self.list(at, scope, b')')?.0;
                let returns = if at.eat("->") { self.ty(at, scope)? } else { Ty::Tuple(Rc::new([])) };
                let returns = if word.starts_with("Async") { named("Future", vec![returns]) } else { returns };
                return Ok(Ty::Fn(params.into(), Rc::new(returns)));
            }
            if !at.text[at.at..].starts_with("::") || word.is_empty() {
                break;
            }
            at.at += 2;
            name.push_str("::");
        }
        let Some(id) = self.resolve(scope.file, &name)? else { return Ok(Ty::Unknown) };
        self.of_id(id, args, parts)
    }

    fn of_id(&mut self, id: Id, args: Vec<Ty>, parts: Vec<(Name, Ty)>) -> Read<Ty> {
        match &id {
            Id::Library("Iterator" | "DoubleEndedIterator" | "ExactSizeIterator" | "IntoIterator" | "Deref" | "Future" | "IntoFuture") if !(args.len() == 1 && parts.is_empty()) => Ok(Ty::Bound(Rc::new([Trait { id, args: args.into(), parts }]))),
            Id::Repo(file, _) => {
                let file = *file;
                match self.info(&id)? {
                    Some(info) if info.kind == 'T' => Ok(Ty::Bound(Rc::new([Trait { id, args: args.into(), parts }]))),
                    Some(info) if info.kind == 'A' => {
                        let vars = info.vars.iter().enumerate().map(|(at, (name, _))| (name.clone(), args.get(at).cloned().unwrap_or(Ty::Unknown))).collect();
                        Ok(self.seek(Sought::Alias(id), |rules| rules.parse(&info.parts[0], &Scope { file, vars, this: None }))?.unwrap_or(Ty::Unknown))
                    }
                    _ => Ok(Ty::Named(id, args.into())),
                }
            }
            // Only a trait is written with its associated types.
            Id::Other(_) if !parts.is_empty() => Ok(Ty::Bound(Rc::new([Trait { id, args: args.into(), parts }]))),
            _ => Ok(Ty::Named(id, args.into())),
        }
    }

    /// Puts types in the place of type parameters. One not filled is not known.
    fn fill(&mut self, of: &Ty, filled: &Filled) -> Read<Ty> {
        let all = |rules: &mut Self, of: &Rc<[Ty]>| of.iter().map(|of| rules.fill(of, filled)).collect::<Read<Rc<[Ty]>>>();
        Ok(match of {
            Ty::Unknown => Ty::Unknown,
            Ty::Param(name) => filled.iter().find(|(known, _)| known == name).map_or(Ty::Unknown, |(_, of)| of.clone()),
            Ty::Named(id, args) => Ty::Named(id.clone(), all(self, args)?),
            Ty::Tuple(args) => Ty::Tuple(all(self, args)?),
            Ty::Fn(params, returns) => Ty::Fn(all(self, params)?, Rc::new(self.fill(returns, filled)?)),
            Ty::Bound(traits) => {
                let mut out = Vec::new();
                for of in traits.iter() {
                    let parts = of.parts.iter().map(|(name, of)| Ok((name.clone(), self.fill(of, filled)?))).collect::<Read<_>>()?;
                    out.push(Trait { id: of.id.clone(), args: all(self, &of.args)?, parts });
                }
                Ty::Bound(out.into())
            }
            Ty::Part(of, name) => {
                let of = self.fill(of, filled)?;
                self.part(&of, name, None)?
            }
        })
    }

    /// The associated type `name` of a type, of trait `of_trait` when given.
    fn part(&mut self, of: &Ty, name: &str, of_trait: Option<&str>) -> Read<Ty> {
        Ok(self.seek(Sought::Part(of.clone(), name.to_string()), |rules| rules.part_of(of, name, of_trait, None))?.unwrap_or(Ty::Unknown))
    }

    /// `by` is what the trait must be for (`Index<by>`).
    fn part_of(&mut self, of: &Ty, name: &str, of_trait: Option<&str>, by: Option<&Ty>) -> Read<Ty> {
        match of {
            Ty::Bound(traits) => {
                for of_one in self.above(traits)? {
                    if let Some((_, of)) = of_one.parts.iter().find(|(known, _)| **known == *name) {
                        return Ok(of.clone());
                    }
                    let Id::Repo(file, _) = of_one.id else { continue };
                    let Some(info) = self.info(&of_one.id)? else { continue };
                    let Some(item) = info.parts.get(1).into_iter().flat_map(|items| split(items, ';')).find(|item| item.strip_prefix(name).is_some_and(|rest| rest.starts_with([':', '=']))) else { continue };
                    let bounds = split(item, '=')[0].split_once(':').map_or("", |(_, bounds)| bounds);
                    let vars = info.vars.iter().enumerate().map(|(at, (name, _))| (name.clone(), of_one.args.get(at).cloned().unwrap_or(Ty::Unknown))).collect();
                    let bounds = self.bounds(&mut Cursor { text: bounds, at: 0 }, &Scope { file, vars, this: Some(of.clone()) })?;
                    let bound = self.bound(bounds);
                    return self.fill(&bound, &Vec::new());
                }
                Ok(Ty::Unknown)
            }
            Ty::Named(Id::Library(library_name), args) => {
                let listed = &library()[library_name];
                let written = match name {
                    "Item" | "IntoIter" => listed.item,
                    "Target" => listed.deref,
                    "Output" if *library_name == "Future" => return Ok(args.first().cloned().unwrap_or(Ty::Unknown)),
                    _ => "",
                };
                if written.is_empty() {
                    // `Box<F>` is a future or an iterator when F is.
                    return match name {
                        "Item" | "Output" if !listed.deref.is_empty() && *library_name != "String" => {
                            let of = self.part(of, "Target", None)?;
                            self.part(&of, name, of_trait)
                        }
                        _ => Ok(Ty::Unknown),
                    };
                }
                let vars = listed.vars.iter().enumerate().map(|(at, name)| ((*name).into(), args.get(at).cloned().unwrap_or(Ty::Unknown))).collect();
                let of = self.parse(written, &Scope { file: 0, vars, this: Some(of.clone()) })?;
                self.fill(&of, &Vec::new())
            }
            Ty::Named(id @ Id::Repo(..), _) => {
                let mut found: Vec<Ty> = Vec::new();
                for one in self.impls(id, false)?.iter() {
                    if of_trait.is_some_and(|want| !one.of.as_ref().is_some_and(|of| matches!(&of.id, Id::Library(name) if *name == want) || matches!(&of.id, Id::Other(name) if last(name) == want))) {
                        continue;
                    }
                    if by.is_some_and(|by| !one.of.as_ref().and_then(|of| of.args.first()).is_some_and(|arg| exact(arg, by))) {
                        continue;
                    }
                    let Some(text) = split(&one.parts, ';').into_iter().find_map(|item| item.strip_prefix(name)?.strip_prefix('=')) else { continue };
                    let mut filled = Vec::new();
                    if !fit(&one.this, of, &mut filled) {
                        continue;
                    }
                    let scope = Scope { file: one.file, vars: one.vars.iter().map(|(name, _)| (name.clone(), Ty::Param(name.clone()))).collect(), this: Some(of.clone()) };
                    let text = text.to_string();
                    let written = self.parse(&text, &scope)?;
                    let of = self.fill(&written, &filled)?;
                    if !found.contains(&of) {
                        found.push(of);
                    }
                }
                Ok(if found.len() == 1 { found.remove(0) } else { Ty::Unknown })
            }
            _ => Ok(Ty::Unknown),
        }
    }

    /// Traits and those they build on.
    fn above(&mut self, traits: &[Trait]) -> Read<Vec<Trait>> {
        let mut found: Vec<Trait> = traits.to_vec();
        let mut at = 0;
        while at < found.len() && found.len() < 30 {
            let one = found[at].clone();
            at += 1;
            if let Id::Other(name) = &one.id {
                let above = other_trait(name).map_or("", |of| of.above);
                let above = Id::Other(if one.id.is_outside() { format!("::{above}") } else { above.to_string() }.into());
                if !above.own().is_empty() && !found.iter().any(|known| known.id == above) {
                    found.push(Trait { id: above, ..one });
                }
                continue;
            }
            let Id::Repo(file, _) = one.id else { continue };
            let Some(info) = self.info(&one.id)?.filter(|info| info.kind == 'T') else { continue };
            let vars = info.vars.iter().enumerate().map(|(at, (name, _))| (name.clone(), one.args.get(at).cloned().unwrap_or(Ty::Unknown))).collect();
            for of in self.bounds(&mut Cursor { text: &info.parts[0], at: 0 }, &Scope { file, vars, this: Some(Ty::Unknown) })? {
                if let Ty::Bound(of) = of {
                    for of in of.iter().filter(|of| !found.iter().any(|known| known.id == of.id)).cloned().collect::<Vec<_>>() {
                        found.push(of);
                    }
                }
            }
        }
        Ok(found)
    }

    /// The trait `impl`s of a type, or with `blanket` those of a trait for a type parameter.
    fn impls(&mut self, id: &Id, blanket: bool) -> Read<Rc<Vec<Impl>>> {
        let key = (id.clone(), blanket);
        if let Some(known) = self.impls.get(&key) {
            return Ok(known.clone());
        }
        let Id::Repo(file, name) = id else { return Ok(Rc::default()) };
        let rows: Vec<(i64, String)> = self
            .db
            .prepare_cached(
                "SELECT file, type FROM typed WHERE file = ?1 AND holder = ?2 AND name = ?3 AND rank = ?4
                 UNION SELECT t.file, t.type FROM import i CROSS JOIN typed t ON t.file = i.file AND t.holder = i.local AND t.name = ?3 AND t.rank = ?4 WHERE i.def_file = ?1 AND i.def_name = ?2 ORDER BY 1, 2",
            )?
            .query_map(params![file, &**name, IMPL, u32::from(blanket)], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut found = Vec::new();
        let around = std::mem::replace(&mut self.stopped, false);
        for (file, written) in rows {
            let parts = split(&written, '|');
            let [vars, of, this, bounds, items] = parts[..] else { continue };
            let vars = variables(vars);
            let scope = Scope { file, vars: vars.iter().map(|(name, _)| (name.clone(), Ty::Param(name.clone()))).collect(), this: None };
            let this = self.parse(this, &scope)?;
            let of = self.trait_of(of, &Scope { this: Some(this.clone()), ..scope })?;
            let wheres = wheres(bounds);
            let vars = vars.into_iter().map(|(name, bounds)| {
                let more = wheres.iter().filter(|(of, _)| **of == *name).map(|(_, bounds)| *bounds);
                let bounds = std::iter::once(bounds).chain(more).filter(|bounds| !bounds.is_empty()).collect::<Vec<_>>().join("+");
                (name, bounds)
            });
            found.push(Impl { file, vars: vars.collect(), of, this, parts: items.to_string() });
        }
        let found = Rc::new(found);
        // What is stopped here may not be when read on its own.
        if !self.stopped {
            self.impls.insert(key, found.clone());
        }
        self.stopped |= around;
        Ok(found)
    }

    fn trait_of(&mut self, text: &str, scope: &Scope) -> Read<Option<Trait>> {
        if text.is_empty() {
            return Ok(None);
        }
        Ok(match self.parse(text, scope)? {
            Ty::Bound(of) => of.first().cloned(),
            Ty::Named(id, args) => Some(Trait { id, args, parts: Vec::new() }),
            _ => None,
        })
    }

    /// Whether a file may call the methods of a trait: it declares or imports it, or star-imports a file that does.
    /// A path written in the file (`impl task::Schedule for ..`) has a row too, and brings the trait into scope in that `impl` only.
    /// A row without a local name is a `use` inside a function that gives a name of the file another meaning there: it counts for no other place.
    fn in_scope(&mut self, from: &Row, of: &Id) -> Read<bool> {
        let Id::Repo(at, name) = of else { return Ok(true) };
        let file = from.file;
        if *at == file || self.within(from)?.as_ref() == Some(of) {
            return Ok(true);
        }
        let key = (file, of.clone());
        if let Some(&known) = self.scoped.get(&key) {
            return Ok(known);
        }
        let found = self
            .db
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM import i WHERE i.file = ?1 AND i.def_file = ?2 AND i.def_name = ?3 AND instr(i.local || i.name, ':') = 0
                                      AND NOT (i.local = '' AND EXISTS (SELECT 1 FROM import o WHERE o.file = ?1 AND o.local = ?3)))
                     OR EXISTS (SELECT 1 FROM import g WHERE g.file = ?1 AND g.name = '*' AND g.spec LIKE '%*' AND (g.target = ?2 OR EXISTS (SELECT 1 FROM import i WHERE i.file = g.target AND i.def_file = ?2 AND i.def_name = ?3)))",
            )?
            .query_row(params![file, at, &**name], |row| row.get(0))?;
        self.scoped.insert(key, found);
        Ok(found)
    }

    /// The trait whose `impl` a call stands in.
    fn within(&mut self, from: &Row) -> Read<Option<Id>> {
        let Some(caller) = from.caller else { return Ok(None) };
        if let Some(known) = self.within.get(&caller) {
            return Ok(known.clone());
        }
        let written: Option<String> = self.db.prepare_cached("SELECT written FROM symbol WHERE id = ?1 AND substr(written, 1, 1) = 'i'")?.query_row([caller], |row| row.get(0)).optional()?;
        let found = match written.as_deref().map(|written| split(written, '|')).and_then(|parts| parts.get(2).copied()).filter(|of| !of.is_empty()) {
            Some(of) => self.resolve(from.file, of.split('<').next().unwrap_or(of))?,
            None => None,
        };
        self.within.insert(caller, found.clone());
        Ok(found)
    }

    /// Whether a type has a trait of the repository.
    fn has(&mut self, of: &Ty, wanted: &Id) -> Read<bool> {
        Ok(self.seek(Sought::Has(of.clone(), wanted.clone()), |rules| rules.has_it(of, wanted))?.unwrap_or(false))
    }

    fn has_it(&mut self, of: &Ty, wanted: &Id) -> Read<bool> {
        match of {
            Ty::Bound(traits) => {
                if self.above(traits)?.iter().any(|of| of.id == *wanted) {
                    return Ok(true);
                }
            }
            Ty::Named(id @ Id::Repo(..), _) => {
                if self.impls(id, false)?.iter().any(|one| one.of.as_ref().is_some_and(|of| of.id == *wanted)) {
                    return Ok(true);
                }
            }
            Ty::Named(id, _) if foreign(id) => {}
            Ty::Named(Id::Library(name), _) if ITERATORS.contains(name) => {
                if *wanted == Id::Library("Iterator") {
                    return Ok(true);
                }
            }
            _ => return Ok(false),
        }
        if !matches!(wanted, Id::Repo(..)) {
            return Ok(false);
        }
        for one in self.impls(wanted, true)?.iter() {
            let Ty::Param(name) = &one.this else { continue };
            let scope = Scope { file: one.file, vars: Vec::new(), this: Some(of.clone()) };
            let bounds = one.vars.iter().find(|(of, _)| of == name).map_or("", |(_, bounds)| bounds).to_string();
            let bounds = self.bounds(&mut Cursor { text: &bounds, at: 0 }, &scope)?;
            let mut asked = Vec::new();
            let mut every = !bounds.is_empty();
            for bound in bounds {
                let id = match bound {
                    Ty::Bound(of) if !of.is_empty() => of[0].id.clone(),
                    _ => {
                        every = false;
                        break;
                    }
                };
                if !every_value_has(&id) {
                    every = every && self.has(of, &id)?;
                    asked.push(id);
                }
            }
            // A bound's own methods come before those of a trait in scope, and what another crate's trait has is not known.
            if let (true, Ty::Bound(traits)) = (every, of) {
                every = self.above(traits)?.iter().all(|of| !matches!(&of.id, Id::Other(name) if other_trait(name).is_none()) || every_value_has(&of.id) || asked.contains(&of.id));
            }
            if every {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // Methods.

    fn named_methods(&mut self, name: &str) -> Read<Rc<Methods>> {
        if let Some(known) = self.methods.get(name) {
            return Ok(known.clone());
        }
        let mut found = Methods::default();
        let rows: Vec<(i64, i64, String, bool)> = self
            .db
            .prepare_cached("SELECT id, file, written, binding IS NULL FROM symbol WHERE name = ?1 AND substr(written, 1, 1) IN ('i', 't')")?
            .query_map([name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
            .collect::<Result<_, _>>()?;
        for (id, file, written, left_out) in rows {
            let parts: Vec<String> = split(&written, '|').into_iter().map(str::to_string).collect();
            if parts.len() != 9 {
                continue;
            }
            let method = Rc::new(Method { id, file, parts, left_out });
            match written.starts_with('t') {
                true => found.of_traits.push(method),
                false => found.of_types.entry(last(method.parts[3].trim_start_matches('&')).to_string()).or_default().push(method),
            }
        }
        // Of a trait `#[cfg]` writes twice, the one of the build that is read.
        let built: HashSet<(i64, String)> = found.of_traits.iter().filter(|method| !method.left_out).map(|method| (method.file, method.parts[2].clone())).collect();
        found.of_traits.retain(|method| !method.left_out || !built.contains(&(method.file, method.parts[2].clone())));
        // `impl<N> AstId<N>` where `AstId` is an alias is an `impl` for the type it stands for.
        for alias in found.of_types.keys().cloned().collect::<Vec<_>>() {
            let known = match self.aliases.get(&alias) {
                Some(&known) => known,
                None => {
                    let known: bool = self.db.prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE name = ?1 AND substr(written, 1, 1) = 'A')")?.query_row([&alias], |row| row.get(0))?;
                    self.aliases.insert(alias.clone(), known);
                    known
                }
            };
            for method in found.of_types.get(&alias).filter(|_| known).cloned().into_iter().flatten() {
                if let Ty::Named(of, _) = &self.signature(&method)?.this {
                    if of.own() != alias {
                        found.of_types.entry(of.own().to_string()).or_default().push(method);
                    }
                }
            }
        }
        let found = Rc::new(found);
        self.methods.insert(name.to_string(), found.clone());
        Ok(found)
    }

    fn signature(&mut self, method: &Method) -> Read<Rc<Signature>> {
        if let Some(known) = self.signatures.get(&method.id) {
            return Ok(known.clone());
        }
        let parts: Vec<&str> = method.parts.iter().map(String::as_str).collect();
        let found = Rc::new(self.signed(method.file, &parts)?);
        self.signatures.insert(method.id, found.clone());
        Ok(found)
    }

    /// Reads the nine parts of a function's text.
    fn signed(&mut self, file: i64, parts: &[&str]) -> Read<Signature> {
        let around = variables(parts[1]);
        let own = variables(parts[5]);
        let wheres: Vec<(&str, &str)> = wheres(parts[4]).into_iter().chain(wheres(parts[8])).collect();
        let every: Vec<(Name, &str)> = around.into_iter().chain(own.iter().cloned()).collect();
        let mut scope = Scope { file, vars: every.iter().map(|(name, _)| (name.clone(), Ty::Param(name.clone()))).collect(), this: Some(Ty::Param("Self".into())) };
        for (at, (name, bounds)) in every.iter().enumerate() {
            for bounds in std::iter::once(*bounds).chain(wheres.iter().filter(|(of, _)| **of == **name).map(|(_, bounds)| *bounds)).filter(|bounds| bounds.contains("Fn")) {
                if let Some(function) = self.bounds(&mut Cursor { text: bounds, at: 0 }, &scope)?.into_iter().find(|of| matches!(of, Ty::Fn(..))) {
                    scope.vars[at].1 = function;
                }
            }
        }
        let this = if parts[3].is_empty() || parts[3] == "Self" { Ty::Param("Self".into()) } else { self.parse(parts[3], &scope)? };
        let of = if parts[2].is_empty() { None } else { self.trait_of(parts[2], &scope)? };
        let listed: Vec<&str> = split(parts[6], ';').into_iter().filter(|param| !param.is_empty()).collect();
        let (method, pinned) = (listed.first().is_some_and(|first| first.starts_with("self")), listed.first() == Some(&"self:Pin"));
        let params = listed.into_iter().skip(usize::from(method)).map(|param| self.parse(param, &scope)).collect::<Read<_>>()?;
        let mut returns = if parts[7].is_empty() { Ty::Tuple(Rc::new([])) } else { self.parse(parts[7], &scope)? };
        if parts[0].ends_with('a') {
            returns = named("Future", vec![returns]);
        }
        Ok(Signature { vars: own.into_iter().map(|(name, _)| name).collect(), params, method, pinned, returns, this, of })
    }

    /// A method `LIBRARY` lists for `of`.
    fn listed(&mut self, of: &'static str, name: &str) -> Read<Option<Rc<Signature>>> {
        let Some((&name, &written)) = library().get(of).and_then(|of| of.methods.get_key_value(name)) else { return Ok(None) };
        if let Some(known) = self.listed.get(&(of, name)) {
            return Ok(Some(known.clone()));
        }
        // Type parameters are listed without bounds, so the first bracket opens the parameters.
        let open = written.find('(').unwrap_or(0);
        let mut at = Cursor { text: written, at: open + 1 };
        at.close();
        let params = split(&written[open + 1..at.at - 1], ',').join(";");
        let returns = written[at.at..].trim_start_matches("->");
        let vars = format!("<{}>", library()[of].vars.join(","));
        let found = Rc::new(self.signed(0, &["f", &vars, "", "", "", &written[..open], &params, returns, ""])?);
        self.listed.insert((of, name), found.clone());
        Ok(Some(found))
    }

    /// Whether a value is a reference, which types here do not say: the type it is written with does.
    fn referenced(&mut self, expr: &str, row: &Row) -> Read<Option<bool>> {
        // What a slice pattern names is one when the slice is.
        if let Some(of) = expr.strip_prefix("i(").map(|of| &of[..of.len() - 1]).filter(|of| split(of, ';').len() == 1) {
            return self.referenced(of, row);
        }
        let (inner, opened) = match expr.strip_prefix("q(") {
            Some(inner) => (&inner[..inner.len() - 1], true),
            None => (expr, false),
        };
        const WRITTEN: &str = "SELECT written FROM symbol WHERE id = ?1 AND substr(written, 1, 1) IN ('f', 'i', 't')";
        let written = |id: Option<i64>, at: usize| -> Read<Option<String>> {
            let written: Option<String> = self.db.prepare_cached(WRITTEN)?.query_row([id], |row| row.get(0)).optional()?;
            Ok(written.as_deref().map(|written| split(written, '|')).filter(|parts| parts.len() == 9 && !parts[0].contains('a')).map(|parts| parts[at].to_string()))
        };
        let text = match inner.split_once('(') {
            Some(("t", of)) => Some(of[..of.len() - 1].to_string()),
            Some(("s", _)) => match written(row.caller, 6)?.as_deref().map(|given| split(given, ';')[0]) {
                Some("self:own") => Some("Self".to_string()),
                Some("self") => Some("&Self".to_string()),
                _ => None,
            },
            Some(("c", at)) => {
                let call = self.nth(row.file, &at[..at.len() - 1])?;
                let Some(choice) = self.choose(call)? else { return Ok(None) };
                let returns = match &choice.signature.returns {
                    Ty::Named(_, args) if opened => args.first().cloned().unwrap_or(Ty::Unknown),
                    of => of.clone(),
                };
                // What a type parameter stands for may be a reference.
                if !matches!(returns, Ty::Named(..)) {
                    return Ok(None);
                }
                written(choice.id, 7)?
            }
            _ => None,
        };
        let text = text.as_deref().and_then(|text| if opened { text.split_once('<').map(|(_, inner)| inner) } else { Some(text) });
        Ok(text.map(|text| text.starts_with('&')))
    }

    fn found(&mut self, method: &Method, of: &Ty, mut filled: Filled) -> Read<Look> {
        filled.push(("Self".into(), of.clone()));
        Ok(Look::Found(Choice { id: Some(method.id), signature: self.signature(method)?, filled }))
    }

    /// Method `name` of the library trait or type `of`, on a value of type `this`.
    fn of_library(&mut self, of: &'static str, args: &[Ty], this: &Ty, name: &str) -> Read<Look> {
        let Some(signature) = self.listed(of, name)? else { return Ok(Look::Missing) };
        let mut filled: Filled = library()[of].vars.iter().zip(args).filter(|(_, of)| **of != Ty::Unknown).map(|(name, of)| ((*name).into(), of.clone())).collect();
        filled.push(("Self".into(), this.clone()));
        Ok(Look::Found(Choice { id: None, signature, filled }))
    }

    /// A method of a library trait, or for an iterator one that a trait of another crate adds.
    fn of_iterator(&mut self, of: &'static str, item: Ty, this: &Ty, name: &str) -> Read<Look> {
        let args = [item];
        Ok(match self.of_library(of, &args, this, name)? {
            Look::Missing if of == "Iterator" => self.of_library("+Iterator", &args, this, name)?,
            found => found,
        })
    }

    /// Method `name` of a type itself, before anything it dereferences to.
    /// `from` is the call: a trait's method counts only where the trait is in scope. `pinned`: `of` is what a `Pin` holds.
    fn look(&mut self, of: &Ty, name: &str, from: &Row, pinned: bool, on: &str) -> Read<Look> {
        let methods = self.named_methods(name)?;
        match of {
            // `impl Trait for &T` comes before what the reference refers to.
            Ty::Named(Id::Library("&"), args) => {
                let mut fits: Vec<(Rc<Method>, Filled)> = Vec::new();
                for method in methods.of_types.values().flatten().filter(|method| method.parts[3].starts_with('&')) {
                    let signature = self.signature(method)?;
                    let Some(of_trait) = &signature.of else { continue };
                    let mut filled = Vec::new();
                    if fit(&signature.this, &args[0], &mut filled) && (!matches!(signature.this, Ty::Param(_)) || self.has(&args[0], &of_trait.id)?) && self.in_scope(from, &of_trait.id)? {
                        fits.push((method.clone(), filled));
                    }
                }
                match fits.len() {
                    0 => Ok(Look::Missing),
                    1 => {
                        let (method, filled) = fits.remove(0);
                        self.found(&method, of, filled)
                    }
                    _ => Ok(Look::Unsure),
                }
            }
            Ty::Named(id, args) => {
                let mut fits: Vec<(Rc<Method>, Filled, bool)> = Vec::new();
                let own = id.own();
                // The library's own methods come first.
                if let Id::Library(library_name) = id {
                    match (*library_name, name) {
                        ("Pin", "as_mut" | "as_ref") => {
                            let inner = match args.first() {
                                Some(Ty::Named(Id::Library("Box" | "Rc" | "Arc"), args)) => args.first().cloned().unwrap_or(Ty::Unknown),
                                of => of.cloned().unwrap_or(Ty::Unknown),
                            };
                            return Ok(self.same(&named("Pin", vec![inner])));
                        }
                        ("MutexGuard" | "RwLockReadGuard" | "RwLockWriteGuard" | "Ref" | "RefMut", "clone") => {}
                        (_, "clone") => return Ok(self.same(of)),
                        // The traits a pointer hands on are its own.
                        ("Box" | "Rc" | "Arc" | "Pin" | "Cow", "fmt" | "eq" | "ne" | "cmp" | "partial_cmp" | "hash" | "description" | "source" | "cause") => return Ok(Look::Unsure),
                        _ => {}
                    }
                    if let found @ Look::Found(_) = self.of_library(library_name, args, of, name)? {
                        return Ok(found);
                    }
                    if ITERATORS.contains(library_name) {
                        // What `Iterator` does not have comes from a trait in scope: one of the repository, or else of another crate.
                        let args: Rc<[Ty]> = Rc::new([self.part(of, "Item", None)?]);
                        let args = &args;
                        return Ok(match self.of_library("Iterator", args, of, name)? {
                            Look::Missing => match self.of_traits(of, name, &methods, from)? {
                                Some(found) => found,
                                None => self.of_library("+Iterator", args, of, name)?,
                            },
                            found => found,
                        });
                    }
                }
                for method in methods.of_types.get(own).into_iter().flatten() {
                    let signature = self.signature(method)?;
                    let mut filled = Vec::new();
                    let held = pinned || !signature.pinned || !matches!(id, Id::Library(_));
                    let in_scope = match &signature.of {
                        Some(of) => self.in_scope(from, &of.id)?,
                        None => true,
                    };
                    if held && in_scope && matches!(&signature.this, Ty::Named(known, _) if known == id) && fit(&signature.this, of, &mut filled) {
                        fits.push((method.clone(), filled, signature.of.is_some()));
                    }
                }
                // Only the crate of a type can give it methods of its own.
                if matches!(id, Id::Other(_)) {
                    fits.retain(|(.., of_trait)| *of_trait);
                }
                // On a reference, a trait's method that takes `&self` comes before the type's own that takes `self`. What a trait of another crate has is not known.
                let taking = |of_trait: bool| move |(method, _, of): &&(Rc<Method>, Filled, bool)| *of == of_trait && method.parts[6].starts_with("self") && method.parts[6].starts_with("self:own") != of_trait;
                if fits.iter().find(taking(false)).is_some()
                    && (fits.iter().find(taking(true)).is_some() || self.impls(id, false)?.iter().any(|one| matches!(&one.of, Some(Trait { id: Id::Other(of), .. }) if !of_std(of.trim_start_matches(':')) && other_trait(of).is_none_or(|of| of.methods.contains(&name)))))
                    && self.referenced(on, from)? == Some(true)
                {
                    return Ok(Look::Unsure);
                }
                // A type's own method comes before a trait's where the call can reach it.
                let own_ones = fits.iter().filter(|(.., of_trait)| !of_trait).map(|(method, ..)| self.reaches(method, from)).collect::<Read<Vec<_>>>()?;
                let reached = [Some(true), None].into_iter().find(|one| own_ones.contains(one)).unwrap_or(Some(false));
                if fits.iter().any(|(.., of_trait)| *of_trait) {
                    if let Some(reached) = reached {
                        fits.retain(|(.., of_trait)| *of_trait != reached);
                    }
                } else if !fits.is_empty() && reached != Some(true) {
                    if let Some(found) = self.of_traits(of, name, &methods, from)? {
                        return Ok(if reached.is_none() { Look::Unsure } else { found });
                    }
                }
                if fits.iter().any(|(method, ..)| !method.left_out) {
                    fits.retain(|(method, ..)| !method.left_out);
                }
                // `impl Trait for &T` too, and the method takes `self` by value: it depends on whether this one is a reference.
                if fits.first().is_some_and(|(method, _, of_trait)| *of_trait && method.parts[6].starts_with("self:own")) {
                    let of_trait = self.signature(&fits[0].0)?.of.as_ref().map(|of| of.id.clone());
                    for method in methods.of_types.values().flatten().filter(|method| method.parts[3].starts_with('&')) {
                        let signature = self.signature(method)?;
                        if matches!(signature.this, Ty::Param(_)) && signature.of.as_ref().map(|of| &of.id) == of_trait.as_ref() {
                            let mut filled = Vec::new();
                            fit(&signature.this, of, &mut filled);
                            fits.push((method.clone(), filled, true));
                        }
                    }
                    let of_reference = |(method, ..): &(Rc<Method>, Filled, bool)| method.parts[3].starts_with('&');
                    if fits.iter().any(of_reference) && !fits.iter().all(of_reference) {
                        let Some(referenced) = self.referenced(on, from)? else { return Ok(Look::Unsure) };
                        fits.retain(|fit| of_reference(fit) == referenced);
                    }
                }
                match fits.len() {
                    0 => {}
                    1 => {
                        let (method, filled, _) = fits.remove(0);
                        return self.found(&method, of, filled);
                    }
                    _ => {
                        // `let path: &Path = file.as_ref();` is the one of `AsRef<Path>`.
                        let Some(asked) = split(&from.expr, '|').last().and_then(|piece| piece.strip_prefix('>')) else { return Ok(Look::Unsure) };
                        let asked = self.value(asked, from)?;
                        let mut meant = Vec::new();
                        for (method, filled, _) in fits {
                            if self.signature(&method)?.of.as_ref().and_then(|of| of.args.first()).is_some_and(|arg| exact(arg, &asked)) {
                                meant.push((method, filled));
                            }
                        }
                        let (Some((method, filled)), true) = (meant.pop(), meant.is_empty()) else { return Ok(Look::Unsure) };
                        return self.found(&method, of, filled);
                    }
                }
                if foreign(id) {
                    // An `impl` for a type of this name, read by another path, may be for this one.
                    if methods.of_types.contains_key(own) {
                        return Ok(Look::Unsure);
                    }
                    let further = matches!(id, Id::Library(name) if !library()[name].deref.is_empty());
                    return Ok(self.of_traits(of, name, &methods, from)?.unwrap_or(if further { Look::Missing } else { Look::Unsure }));
                }
                if !matches!(id, Id::Repo(..)) {
                    return Ok(if pinned || library()[own_name(id)].deref.is_empty() { Look::Unsure } else { Look::Missing });
                }
                if let Some(found) = self.of_traits(of, name, &methods, from)? {
                    return Ok(found);
                }
                for one in self.impls(id, false)?.iter() {
                    let Some(Trait { id: Id::Library(library_name), .. }) = &one.of else { continue };
                    let item = self.part(of, if *library_name == "Deref" { "Target" } else if library_name.ends_with("Future") { "Output" } else { "Item" }, None)?;
                    let base = if library_name.ends_with("Iterator") && *library_name != "IntoIterator" { "Iterator" } else { library_name };
                    if let found @ Look::Found(_) = self.of_iterator(base, item, of, name)? {
                        return Ok(found);
                    }
                }
                Ok(match name {
                    "clone" | "to_owned" => self.same(of),
                    _ => Look::Missing,
                })
            }
            Ty::Bound(traits) => {
                let mut fits: Vec<(Rc<Method>, Filled)> = Vec::new();
                let above = self.above(traits)?;
                for one in &above {
                    for method in methods.of_traits.iter().filter(|method| matches!(&one.id, Id::Repo(file, name) if *file == method.file && **name == *method.parts[2])) {
                        let filled = variables(&method.parts[1]).into_iter().map(|(name, _)| name).zip(one.args.iter().cloned()).collect();
                        fits.push((method.clone(), filled));
                    }
                }
                match fits.len() {
                    0 => {}
                    1 => {
                        let (method, filled) = fits.remove(0);
                        return self.found(&method, of, filled);
                    }
                    _ => return Ok(Look::Unsure),
                }
                for one in &above {
                    let Id::Library(library_name) = one.id else { continue };
                    let base = if library_name.ends_with("Iterator") && library_name != "IntoIterator" { "Iterator" } else { library_name };
                    let item = one.parts.first().map(|(_, of)| of.clone()).unwrap_or(Ty::Unknown);
                    if let found @ Look::Found(_) = self.of_library(base, &[item], of, name)? {
                        return Ok(found);
                    }
                }
                if let Some(found) = self.of_traits(of, name, &methods, from)? {
                    return Ok(found);
                }
                if let Some(one) = above.iter().find(|one| matches!(one.id, Id::Library(name) if name.ends_with("Iterator") && name != "IntoIterator")) {
                    let item = one.parts.first().map(|(_, of)| of.clone()).unwrap_or(Ty::Unknown);
                    if let found @ Look::Found(_) = self.of_library("+Iterator", &[item], of, name)? {
                        return Ok(found);
                    }
                }
                Ok(match name {
                    "clone" | "to_owned" => self.same(of),
                    _ if above.iter().any(|of| of.id == Id::Library("Deref")) => Look::Missing,
                    _ => Look::Unsure,
                })
            }
            _ => Ok(Look::Unsure),
        }
    }

    /// Whether a call can name a type's own method. `None`: `pub(in ..)`.
    fn reaches(&self, method: &Method, from: &Row) -> Read<Option<bool>> {
        let kind = &method.parts[0];
        if method.file == from.file || !kind.contains('p') {
            return Ok(Some(true));
        }
        if kind.contains('o') {
            return Ok(None);
        }
        let path = |id: i64| self.db.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([id], |row| row.get::<_, String>(0));
        Ok(Some(in_module(&path(from.file)?, &path(method.file)?, kind.contains('s'))))
    }

    /// `x.clone()` where nothing in the repository says otherwise.
    fn same(&self, of: &Ty) -> Look {
        let signature = Signature { vars: Vec::new(), params: Vec::new(), method: true, pinned: false, returns: of.clone(), this: Ty::Unknown, of: None };
        Look::Found(Choice { id: None, signature: Rc::new(signature), filled: Vec::new() })
    }

    /// A method a trait of the repository gives a type.
    fn of_traits(&mut self, of: &Ty, name: &str, methods: &Methods, from: &Row) -> Read<Option<Look>> {
        if let Ty::Bound(traits) = of {
            if self.above(traits)?.iter().any(|of| matches!(&of.id, Id::Other(of) if other_trait(of).is_some_and(|of| of.methods.contains(&name)))) {
                return Ok(Some(Look::Unsure));
            }
        }
        let mut fits = Vec::new();
        for method in &methods.of_traits {
            let id = Id::Repo(method.file, method.parts[2].as_str().into());
            if self.in_scope(from, &id)? && self.has(of, &id)? {
                fits.push(method.clone());
            }
        }
        match fits.len() {
            0 => Ok(None),
            1 => {
                let id = Id::Repo(fits[0].file, fits[0].parts[2].as_str().into());
                // `impl<T: Bound> Trait for T` may write the method.
                let direct = match of {
                    Ty::Named(own @ Id::Repo(..), _) => self.impls(own, false)?.iter().any(|one| one.of.as_ref().is_some_and(|of| of.id == id)),
                    Ty::Bound(traits) => self.above(traits)?.iter().any(|of| of.id == id),
                    _ => false,
                };
                if !direct {
                    let mut wide = Vec::new();
                    for method in methods.of_types.values().flatten() {
                        let signature = self.signature(method)?;
                        if matches!(signature.this, Ty::Param(_)) && !method.parts[3].starts_with('&') && signature.of.as_ref().is_some_and(|of| of.id == id) {
                            wide.push(method.clone());
                        }
                    }
                    match &wide[..] {
                        [] => {}
                        [method] => return self.found(method, of, Vec::new()).map(Some),
                        _ => return Ok(Some(Look::Unsure)),
                    }
                }
                let args = match of {
                    Ty::Named(own @ Id::Repo(..), _) => self.impls(own, false)?.iter().find_map(|one| one.of.as_ref().filter(|of| of.id == id).map(|of| of.args.clone())),
                    _ => None,
                };
                let filled = variables(&fits[0].parts[1]).into_iter().map(|(name, _)| name).zip(args.iter().flat_map(|args| args.iter().filter(|of| !has_param(of)).cloned())).collect();
                self.found(&fits[0], of, filled).map(Some)
            }
            _ => Ok(Some(Look::Unsure)),
        }
    }

    /// Method `name` of a value of type `of`, through what it dereferences to.
    fn find(&mut self, of: &Ty, name: &str, from: &Row) -> Read<Option<Choice>> {
        let (mut of, mut pinned) = (of.clone(), false);
        let (mut pointed, mut first) = (false, true);
        for _ in 0..8 {
            let on = if first { split(&from.expr, '|')[0] } else { "" };
            first = false;
            match self.look(&of, name, from, pinned, on)? {
                // Those traits are written for pointers to what has them as well, and the pointer's method comes first.
                Look::Found(choice) if pointed && !choice.signature.pinned && matches!(&choice.signature.of, Some(Trait { id: Id::Other(of), .. }) if other_trait(of).is_some()) => return Ok(None),
                Look::Found(choice) => return Ok(Some(choice)),
                Look::Unsure => return Ok(None),
                Look::Missing => {
                    pinned = matches!(of, Ty::Named(Id::Library("Pin"), _));
                    pointed |= pinned || matches!(of, Ty::Named(Id::Library("Box"), _));
                    of = self.part(&of, "Target", Some("Deref"))?;
                }
            }
            if of == Ty::Unknown {
                break;
            }
        }
        Ok(None)
    }

    // Calls and values.

    fn row(&mut self, call: i64) -> Read<Option<Rc<Row>>> {
        if let Some(known) = self.rows.get(&call) {
            return Ok(known.clone());
        }
        let row = self
            .db
            .prepare_cached("SELECT file, name, caller, target, expr FROM call WHERE id = ?1 AND expr IS NOT NULL")?
            .query_row([call], |row| Ok(Row { file: row.get(0)?, name: row.get(1)?, caller: row.get(2)?, target: row.get(3)?, expr: row.get(4)? }))
            .optional()?
            .map(Rc::new);
        self.rows.insert(call, row.clone());
        Ok(row)
    }

    /// The id of the file's `nth` call. A file's calls are written in one go.
    fn nth(&mut self, file: i64, nth: &str) -> Read<i64> {
        let first = match self.firsts.get(&file) {
            Some(&first) => first,
            None => {
                let first = self.db.prepare_cached("SELECT min(id) FROM call WHERE file = ?1")?.query_row([file], |row| row.get::<_, Option<i64>>(0))?.unwrap_or(0);
                self.firsts.insert(file, first);
                first
            }
        };
        Ok(first + nth.parse::<i64>().unwrap_or(-1))
    }

    /// The type parameters and `Self` where a call stands.
    fn scope(&mut self, row: &Row) -> Read<Rc<Scope>> {
        let key = (row.file, row.caller);
        if let Some(known) = self.scopes.get(&key) {
            return Ok(known.clone());
        }
        const OWN: &str = "SELECT written FROM symbol WHERE id = ?1 AND substr(written, 1, 1) IN ('f', 'i', 't')";
        // A closure given a name (`let f = |x| ..`) is a caller too: the function around it has the types.
        const AROUND: &str = "SELECT s.written FROM symbol k CROSS JOIN symbol s ON s.file = k.file AND s.line <= k.line AND s.end_line >= k.end_line AND substr(s.written, 1, 1) IN ('f', 'i', 't')
                               WHERE k.id = ?1 ORDER BY s.line DESC LIMIT 1";
        let mut written: Option<String> = None;
        for find in [OWN, AROUND] {
            if let (Some(caller), None) = (row.caller, &written) {
                written = self.db.prepare_cached(find)?.query_row([caller], |row| row.get(0)).optional()?;
            }
        }
        let mut scope = Scope { file: row.file, vars: Vec::new(), this: None };
        let parts = written.as_deref().map(|written| split(written, '|')).filter(|parts| parts.len() == 9);
        if let Some(parts) = parts {
            let every: Vec<(Name, &str)> = variables(parts[1]).into_iter().chain(variables(parts[5])).collect();
            let wheres: Vec<(&str, &str)> = wheres(parts[4]).into_iter().chain(wheres(parts[8])).collect();
            // A bound may name another parameter, whose own bounds are left out there.
            scope.vars = every.iter().map(|(name, _)| (name.clone(), Ty::Bound(Rc::new([])))).collect();
            // `I: Iterator<Item = T>, T: Read`: the item has T's bounds, known the second time.
            for _ in 0..if parts.iter().any(|part| part.contains('=')) { 2 } else { 1 } {
                let mut vars = Vec::new();
                for (name, bounds) in &every {
                    let mut found = Vec::new();
                    for bounds in std::iter::once(*bounds).chain(wheres.iter().filter(|(of, _)| **of == **name).map(|(_, bounds)| *bounds)) {
                        found.extend(self.bounds(&mut Cursor { text: bounds, at: 0 }, &scope)?);
                    }
                    let mut of = self.bound(found);
                    // `P: Deref, P::Target: Read`
                    for (item, bounds) in wheres.iter().filter_map(|(of, bounds)| Some((of.strip_prefix(&**name)?.strip_prefix("::")?, *bounds))) {
                        let more = self.bounds(&mut Cursor { text: bounds, at: 0 }, &scope)?;
                        let (own, more) = (self.part(&of, item, None)?, self.bound(more));
                        if let (Ty::Bound(traits), Ty::Bound(own), Ty::Bound(more)) = (&mut of, if own == Ty::Unknown { Ty::Bound(Rc::new([])) } else { own }, more) {
                            let mut all = traits.to_vec();
                            if let Some(first) = all.first_mut() {
                                first.parts.retain(|(known, _)| **known != *item);
                                first.parts.push((item.into(), Ty::Bound(own.iter().chain(&*more).cloned().collect())));
                            }
                            *traits = all.into();
                        }
                    }
                    vars.push((name.clone(), of));
                }
                scope.vars = vars;
            }
            let this = match parts[0].starts_with('t') {
                true => {
                    let args = variables(parts[1]).into_iter().filter_map(|(name, _)| scope.vars.iter().find(|(of, _)| *of == name).map(|(_, of)| of.clone())).collect();
                    Some(Ty::Bound(Rc::new([Trait { id: Id::Repo(row.file, parts[2].into()), args, parts: Vec::new() }])))
                }
                false if parts[3].is_empty() => None,
                false => Some(self.parse(parts[3], &scope)?),
            };
            scope.this = this;
        }
        let scope = Rc::new(scope);
        self.scopes.insert(key, scope.clone());
        Ok(scope)
    }

    fn method(row: &rusqlite::Row) -> rusqlite::Result<Method> {
        Ok(Method { id: row.get(0)?, file: row.get(1)?, parts: split(&row.get::<_, String>(2)?, '|').into_iter().map(str::to_string).collect(), left_out: false })
    }

    /// The function a call extraction linked refers to.
    fn linked(&mut self, row: &Row, path: &str, target: i64) -> Read<Option<Choice>> {
        const WRITTEN: &str = "SELECT id, file, written FROM symbol WHERE id = ?1 AND written IS NOT NULL";
        let found = self.db.prepare_cached(WRITTEN)?.query_row([target], Self::method).optional()?.filter(|found| found.parts.len() == 9);
        let Some(found) = found else { return Ok(None) };
        let this = self.scope(row)?.this.clone().filter(|_| path.starts_with("Self::"));
        Ok(Some(Choice { id: Some(found.id), signature: self.signature(&found)?, filled: this.map(|of| ("Self".into(), of)).into_iter().collect() }))
    }

    fn choose(&mut self, call: i64) -> Read<Option<Rc<Choice>>> {
        if let Some(known) = self.kept(call, |rules| &rules.choices) {
            return Ok(known);
        }
        let Some(row) = self.row(call)? else { return Ok(None) };
        let (found, kept) = self.once('f', call, |rules| rules.chosen(&row))?;
        let found = found.flatten();
        if let Some(round) = kept {
            self.choices.insert((call, round), found.clone());
        }
        Ok(found)
    }

    /// What was kept of a call for this round.
    fn kept<T: Clone>(&mut self, call: i64, of: fn(&Self) -> &HashMap<(i64, u8), T>) -> Option<T> {
        if let Some(known) = of(self).get(&(call, ANY)) {
            return Some(known.clone());
        }
        let known = of(self).get(&(call, self.round)).cloned();
        self.opened |= known.is_some();
        known
    }

    /// Reads something of a call, unless it is being read already. Also gives the round it may be kept for.
    fn once<T>(&mut self, what: char, call: i64, read: impl FnOnce(&mut Self) -> Read<T>) -> Read<(Option<T>, Option<u8>)> {
        let of = (what, call, self.round);
        let known = self.reading.iter().position(|known| *known == of);
        if known.is_some() || self.depth >= DEEPEST {
            self.cut = self.cut.min(known.map_or(0, |at| at + 1));
            return Ok((None, None));
        }
        let (cut, opened) = (std::mem::replace(&mut self.cut, usize::MAX), std::mem::replace(&mut self.opened, false));
        self.reading.push(of);
        self.depth += 1;
        let found = read(self)?;
        self.depth -= 1;
        self.reading.pop();
        let kept = (self.cut > self.reading.len()).then_some(if self.opened { self.round } else { ANY });
        self.cut = if kept.is_some() { cut } else { self.cut.min(cut) };
        self.opened |= opened;
        Ok((Some(found), kept))
    }

    fn chosen(&mut self, row: &Row) -> Read<Option<Rc<Choice>>> {
        let on = split(&row.expr, '|')[0];
        let found = match on.strip_prefix("P(").and_then(|path| path.strip_suffix(')')) {
            Some(path) => match row.target {
                Some(target) => self.linked(row, path, target)?,
                None => self.function(row, path, &split(&row.expr, '|')[1..])?,
            },
            None => {
                let of = self.value(on, row)?;
                // `fn len(&self) { self.len() }` in a trait's `impl` for a type of another crate calls that type's own method.
                let itself = |choice: &Choice| choice.id == row.caller && matches!((&of, &choice.signature.this), (Ty::Named(id, _), Ty::Named(of, _)) if id == of && !matches!(id, Id::Repo(..)));
                self.find(&of, &row.name, row)?.filter(|choice| choice.id.is_none() || !itself(choice))
            }
        };
        Ok(found.map(Rc::new))
    }

    /// A call without a row, from the text `m(..)` writes for it: what it is made on, its name and the pieces.
    fn ruled(row: &Row, inner: &str) -> Row {
        let parts = split(inner, ';');
        let expr = parts.iter().take(1).chain(parts.iter().skip(2)).copied().collect::<Vec<_>>().join("|");
        Row { file: row.file, name: parts.get(1).copied().unwrap_or("").to_string(), caller: row.caller, target: None, expr }
    }

    /// The function a path names.
    fn function(&mut self, row: &Row, path: &str, given: &[&str]) -> Read<Option<Choice>> {
        let cut = split(path, ':');
        let (prefix, name) = match cut.len() {
            1 => ("", path),
            _ => {
                let name = cut[cut.len() - 1];
                (&path[..path.len() - name.len() - 2], name)
            }
        };
        let local = if prefix.is_empty() { name.to_string() } else { format!("{prefix}.{name}") };
        let rows: Vec<(Option<(i64, String)>, String)> = self
            .db
            .prepare_cached("SELECT DISTINCT def_file, def_name, spec FROM import WHERE file = ?1 AND local IN (?2, ?3)")?
            .query_map(params![row.file, local, path], |row| Ok((row.get::<_, Option<i64>>(0)?.zip(row.get(1)?), row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        let mut defined: Vec<(i64, String)> = rows.iter().filter_map(|(of, _)| of.clone()).collect();
        defined.sort();
        defined.dedup();
        // A function of the file itself, when no `use` gives the name.
        if prefix.is_empty() && defined.is_empty() && rows.iter().all(|(_, spec)| spec.is_empty()) {
            defined.push((row.file, name.to_string()));
        }
        if let [(file, name)] = &defined[..] {
            let found: Vec<Method> = self
                .db
                .prepare_cached("SELECT id, file, written FROM symbol WHERE file = ?1 AND name = ?2 AND substr(written, 1, 1) = 'f'")?
                .query_map(params![file, last(name)], Self::method)?
                .collect::<Result<_, _>>()?;
            if let [found] = &found[..] {
                return Ok(Some(Choice { id: Some(found.id), signature: self.signature(found)?, filled: Vec::new() }));
            }
        }
        let scope = self.scope(row)?;
        // `use std::iter::successors;`
        let used = match rows.iter().find_map(|(.., spec)| spec.rsplit_once("::")) {
            Some((of, last)) if prefix.is_empty() && last == name && defined.is_empty() => of,
            // `Some(x)`. The other names listed there are macros.
            _ if prefix.is_empty() => {
                let made = if name.starts_with(|c: char| c.is_uppercase()) && rows.iter().all(|(of, spec)| of.is_none() && spec.is_empty()) { self.listed("+prelude", name)? } else { None };
                return Ok(made.map(|signature| Choice { id: None, signature, filled: Vec::new() }));
            }
            _ => prefix,
        };
        let of = self.parse(used, &scope)?;
        let of = self.fill(&of, &Vec::new())?;
        // A library type has more functions of its own than `LIBRARY` lists (`Arc::from_raw`).
        let listed = matches!(&of, Ty::Named(id @ Id::Library(_), _) if !foreign(id));
        match self.look(&of, name, row, true, "")? {
            // Which `impl From<..>` is meant depends on the argument, and macros and derives write more of them.
            Look::Found(choice) if choice.id.is_none() || !listed && !choice.signature.of.as_ref().is_some_and(|of| matches!(of.id, Id::Other(_)) && !of.args.is_empty()) => Ok(Some(choice)),
            _ => match given.first().map(|piece| piece.strip_prefix('>').ok_or(piece)) {
                // `Default::default()` is that of the type asked for.
                Some(Ok(asked)) => {
                    let this = self.value(asked, row)?;
                    let choice = if let Look::Found(choice) = self.look(&this, name, row, true, "")? { Some(choice) } else { None };
                    Ok(choice.filter(|choice| matches!(&of, Ty::Named(id @ Id::Other(_), _) if choice.signature.of.as_ref().is_some_and(|of| of.id == *id))))
                }
                Some(Err(piece)) => self.by_argument(&of, name, piece, row),
                None => Ok(None),
            },
        }
    }

    /// `X::from(a)` where X has several `impl From<A>`: for the type of a there is at most one. `Display::fmt(&x, f)`: the one for the type of x.
    fn by_argument(&mut self, of: &Ty, name: &str, piece: &str, row: &Row) -> Read<Option<Choice>> {
        let (id, wanted) = match of {
            Ty::Named(id, args) => (id, args),
            Ty::Bound(traits) if traits.len() == 1 => (&traits[0].id, &traits[0].args),
            _ => return Ok(None),
        };
        let methods = self.named_methods(name)?;
        let first = self.value(piece, row)?;
        // `Ord::cmp(a, b)` with a `&&X` is the one of `&X`.
        let placed = !piece.starts_with("f(") && !piece.starts_with("v(") || self.placed;
        let Ty::Named(first_id, _) = &first else { return Ok(None) };
        let mut fits = Vec::new();
        for method in methods.of_types.get(id.own()).into_iter().flatten() {
            let signature = self.signature(method)?;
            let by_trait = signature.of.as_ref().is_some_and(|of| !of.args.is_empty()) && !signature.method;
            if by_trait && matches!(&signature.this, Ty::Named(known, _) if known == id) && signature.params.first().is_some_and(|param| exact(param, &first)) {
                fits.push((method.clone(), of.clone()));
            }
        }
        if placed {
            for method in methods.of_types.get(first_id.own()).into_iter().flatten() {
                let signature = self.signature(method)?;
                let of_trait = signature.of.as_ref().is_some_and(|of| of.id == *id && (wanted.is_empty() || of.args.iter().zip(wanted.iter()).all(|(one, other)| exact(one, other))));
                let unfilled = matches!((&signature.this, &first), (Ty::Named(this, _), Ty::Named(of, args)) if this == of && args.is_empty());
                if of_trait && signature.method && (unfilled || exact(&signature.this, &first)) {
                    fits.push((method.clone(), first.clone()));
                }
            }
        }
        let [(method, this)] = &fits[..] else { return Ok(None) };
        let mut filled = Vec::new();
        fit(&self.signature(method)?.this, this, &mut filled);
        Ok(match self.found(method, this, filled)? {
            Look::Found(choice) => Some(choice),
            _ => None,
        })
    }

    /// The type of what a call gives.
    fn result(&mut self, call: i64) -> Read<Ty> {
        // A chain is read from its first call on: going down all of it would take a deep stack.
        let (mut chain, mut first) = (Vec::new(), call);
        while let Some(before) = self.before(first)?.filter(|before| self.kept(*before, |rules| &rules.values).is_none()) {
            chain.push(before);
            first = before;
        }
        while let Some(before) = chain.pop() {
            self.result_of(before)?;
            if self.kept(before, |rules| &rules.values).is_none() {
                break;
            }
        }
        self.result_of(call)
    }

    /// The call whose value, or a part of it, a call is made on.
    fn before(&mut self, call: i64) -> Read<Option<i64>> {
        let Some(row) = self.row(call)? else { return Ok(None) };
        let of = row.expr.trim_start_matches(['d', 'e', 'f', 'q', 'r', 'w', '(']);
        let Some(nth) = of.strip_prefix("c(").and_then(|of| of.split(')').next()) else { return Ok(None) };
        Ok(Some(self.nth(row.file, nth)?).filter(|before| *before < call))
    }

    fn result_of(&mut self, call: i64) -> Read<Ty> {
        if let Some(known) = self.kept(call, |rules| &rules.values) {
            return Ok(known);
        }
        let Some(row) = self.row(call)? else { return Ok(Ty::Unknown) };
        let (found, kept) = self.once('v', call, |rules| {
            let choice = rules.choose(call)?;
            rules.given(&row, choice)
        })?;
        let found = found.unwrap_or(Ty::Unknown);
        if let Some(round) = kept {
            self.values.insert((call, round), found.clone());
        }
        Ok(found)
    }

    fn given(&mut self, row: &Row, choice: Option<Rc<Choice>>) -> Read<Ty> {
        let pieces = split(&row.expr, '|');
        if let ("P(Arc::clone)" | "P(Rc::clone)", Some(piece)) = (pieces[0], pieces.get(1)) {
            return self.value(piece, row);
        }
        let Some(choice) = choice else {
            // A value made by a tuple struct or a variant.
            return match pieces[0].strip_prefix("P(").and_then(|path| path.strip_suffix(')')) {
                Some(path) => match path.rsplit_once("::") {
                    // What the standard traits say these return.
                    Some((of, "default" | "from" | "from_iter")) => {
                        let scope = self.scope(row)?;
                        let of = self.parse(of, &scope)?;
                        self.fill(&of, &Vec::new())
                    }
                    _ => self.made(path, &pieces[1..], row),
                },
                None => self.named_result(&pieces, row),
            };
        };
        let mut filled = choice.filled.clone();
        fit(&choice.signature.this, &filled.iter().find(|(name, _)| **name == *"Self").map_or(Ty::Unknown, |(_, of)| of.clone()), &mut filled);
        let turbofish = pieces.get(1).filter(|piece| piece.starts_with('<'));
        let scope = self.scope(row)?;
        if let Some(piece) = turbofish {
            // `collect::<Vec<_>>()`
            if let Some(item) = gives(row, &choice) {
                let asked = self.parse(&piece[1..piece.len() - 1], &scope)?;
                return Ok(gathered(&row.name, &self.fill(&asked, &Vec::new())?, &item));
            }
            let (given, _) = self.list(&mut Cursor { text: piece, at: 1 }, &scope, b'>')?;
            for (name, of) in choice.signature.vars.iter().zip(&given) {
                let of = self.fill(of, &Vec::new())?;
                put(&mut filled, name, &of);
            }
        }
        if has_param(&choice.signature.returns) {
            let given: Vec<&str> = pieces[1 + usize::from(turbofish.is_some())..].to_vec();
            self.infer(&choice.signature, &given, row, &mut filled, usize::MAX)?;
        }
        // A function extraction linked: `Self` is the type its `impl` is for.
        if !filled.iter().any(|(name, _)| **name == *"Self") {
            let this = self.fill(&choice.signature.this, &filled)?;
            filled.push(("Self".into(), this));
        }
        self.fill(&choice.signature.returns, &filled)
    }

    /// `x.and_then(f)` and `x.find_map(f)` give what f does, whatever x of another crate is. A repository type may have methods of these names.
    fn named_result(&mut self, pieces: &[&str], row: &Row) -> Read<Ty> {
        let (Some(piece), "and_then" | "find_map" | "filter_map") = (pieces.get(1), &*row.name) else { return Ok(Ty::Unknown) };
        if matches!(self.value(pieces[0], row)?, Ty::Named(Id::Repo(..), _) | Ty::Bound(_)) {
            return Ok(Ty::Unknown);
        }
        let of = match piece.strip_prefix("g(").and_then(|path| path.strip_suffix(')')) {
            Some(path) => self.passed(path, row, &[])?,
            None => self.value(piece, row)?,
        };
        Ok(match of {
            Ty::Fn(_, of) => match (&*of, &*row.name) {
                (Ty::Named(Id::Library("Option"), args), "filter_map") => named("Iter", args.to_vec()),
                (Ty::Named(Id::Library("Option" | "Result"), _), _) => (*of).clone(),
                _ => Ty::Unknown,
            },
            _ => Ty::Unknown,
        })
    }

    /// Fills type parameters from the arguments. `but` is a closure whose parameters are asked for.
    fn infer(&mut self, signature: &Signature, given: &[&str], row: &Row, filled: &mut Filled, but: usize) -> Read<()> {
        // `Type::method(x, ..)` passes the object first.
        let skip = usize::from(signature.method && row.expr.starts_with("P("));
        for (at, param) in signature.params.iter().enumerate().filter(|(_, param)| has_param(param)) {
            let Some(piece) = given.get(at + skip).filter(|piece| at + skip != but && !piece.is_empty()) else { continue };
            if but != usize::MAX && piece.starts_with("l(") {
                continue;
            }
            let of = match (param, piece.strip_prefix("g(").and_then(|path| path.strip_suffix(')'))) {
                (Ty::Fn(params, _), Some(path)) => {
                    let handed = params.iter().map(|of| self.fill(of, filled)).collect::<Read<Vec<_>>>()?;
                    self.passed(path, row, &handed)?
                }
                _ => self.value(piece, row)?,
            };
            // `extend(items)`
            let of = if matches!(param, Ty::Named(Id::Library("IntoIterator"), _)) { named("IntoIterator", vec![self.part(&of, "Item", None)?]) } else { of };
            fit(param, &of, filled);
        }
        Ok(())
    }

    /// A function given by its path (`.map(Point::new)`), and what it returns for what it is `handed`.
    fn passed(&mut self, path: &str, row: &Row, handed: &[Ty]) -> Read<Ty> {
        let (signature, mut filled) = match self.function(row, path, &[])? {
            Some(choice) => (choice.signature.clone(), choice.filled.clone()),
            None => match self.maker(path, row)? {
                Some(signature) => (signature, Vec::new()),
                None => return Ok(Ty::Fn(Rc::new([]), Rc::new(Ty::Unknown))),
            },
        };
        for (param, of) in signature.method.then_some(&signature.this).into_iter().chain(&signature.params).zip(handed) {
            fit(param, of, &mut filled);
        }
        if !filled.iter().any(|(name, _)| **name == *"Self") {
            filled.push(("Self".into(), self.fill(&signature.this, &filled)?));
        }
        Ok(Ty::Fn(Rc::new([]), Rc::new(self.fill(&signature.returns, &filled)?)))
    }

    /// `Some(x)`, `Point(x, y)`, `Shape::Circle(c)`.
    fn made(&mut self, path: &str, given: &[&str], row: &Row) -> Read<Ty> {
        let Some(signature) = self.maker(path, row)? else { return Ok(Ty::Unknown) };
        let mut filled = Vec::new();
        // `dbg!(a, b)` gives both.
        if given.len() == signature.params.len() || signature.params.len() == 1 && path != "dbg" {
            self.infer(&signature, given, row, &mut filled, usize::MAX)?;
        }
        self.fill(&signature.returns, &filled)
    }

    /// A tuple struct or variant as the function that makes it.
    fn maker(&mut self, path: &str, row: &Row) -> Read<Option<Rc<Signature>>> {
        let scope = self.scope(row)?;
        let listed = match path.rsplit_once("::") {
            Some((of, name)) if !of_std(path) => match self.parse(of, &scope)? {
                Ty::Named(Id::Library(of), _) => self.listed(of, name)?,
                _ => None,
            },
            _ => self.listed("+prelude", last(path))?,
        };
        if listed.is_some() {
            return Ok(listed);
        }
        let Some((id, under)) = self.variant(path, &scope)? else { return Ok(None) };
        let Id::Repo(file, _) = id else { return Ok(None) };
        let Some(info) = self.info(&id)?.filter(|info| info.kind == 'S') else { return Ok(None) };
        let vars: Vec<Name> = info.vars.iter().map(|(name, _)| name.clone()).collect();
        let inner = Scope { file, vars: vars.iter().map(|name| (name.clone(), Ty::Param(name.clone()))).collect(), this: None };
        let mut params = Vec::new();
        // The fields say nothing about a type without parameters.
        let fields = if vars.is_empty() { Vec::new() } else { split(&info.parts[0], ';') };
        while let Some(field) = fields.iter().find_map(|field| field.strip_prefix(&format!("{under}{}:", params.len()))) {
            params.push(self.parse(field, &inner)?);
        }
        let returns = Ty::Named(id, vars.iter().map(|name| Ty::Param(name.clone())).collect());
        Ok(Some(Rc::new(Signature { vars, params, method: false, pinned: false, returns, this: Ty::Unknown, of: None })))
    }

    /// The type a pattern's or constructor's path belongs to, and what its fields are written under (`Circle.`).
    fn variant(&mut self, path: &str, scope: &Scope) -> Read<Option<(Id, String)>> {
        if let Ty::Named(id @ Id::Repo(..), _) = self.parse(path, scope)? {
            if self.info(&id)?.is_some() {
                return Ok(Some((id, String::new())));
            }
        }
        if let Some((of, name)) = path.rsplit_once("::") {
            if let (Ty::Named(id @ Id::Repo(..), _), _) = projected(self.parse(of, scope)?) {
                return Ok(Some((id, format!("{name}."))));
            }
        }
        // `use Shape::*`: the import row names the variant with its enum.
        let found: Option<(i64, String)> = self
            .db
            .prepare_cached("SELECT def_file, def_name FROM import WHERE file = ?1 AND local IN (?2, ?3) AND def_file IS NOT NULL AND instr(def_name, '::') > 0")?
            .query_row(params![scope.file, path, path.rsplit_once("::").map(|(of, name)| format!("{of}.{name}"))], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        Ok(found.and_then(|(file, name)| name.rsplit_once("::").map(|(of, name)| (Id::Repo(file, last(of).into()), format!("{name}.")))))
    }

    /// The type a struct expression or pattern names with `path` for a value of type `of`, and what its fields are written under.
    fn shaped(&mut self, of: &Ty, path: &str, row: &Row) -> Read<Option<(Id, String)>> {
        let scope = self.scope(row)?;
        let known = match of {
            // `Alone(x)` after `use Local::*`: a pattern names a variant of the type it is matched with.
            Ty::Named(id, _) if !path.contains("::") => {
                let under = format!("{path}.");
                self.info(id)?.filter(|info| info.kind == 'S' && split(&info.parts[0], ';').iter().any(|field| field.starts_with(&under))).map(|_| (id.clone(), under))
            }
            _ => None,
        };
        match known {
            Some(known) => Ok(Some(known)),
            None => self.variant(path, &scope),
        }
    }

    /// The type of field `name` of a value.
    fn field(&mut self, of: &Ty, name: &str) -> Read<Ty> {
        let (mut of, projected) = projected(of.clone());
        for _ in 0..8 {
            match &of {
                Ty::Tuple(parts) => {
                    self.placed = false;
                    return Ok(name.parse::<usize>().ok().and_then(|at| parts.get(at).cloned()).unwrap_or(Ty::Unknown));
                }
                Ty::Named(id @ Id::Repo(..), args) => {
                    if let Some(found) = self.held(id, args, name, projected)? {
                        return Ok(found);
                    }
                }
                _ => {}
            }
            of = self.part(&of, "Target", Some("Deref"))?;
            if of == Ty::Unknown {
                break;
            }
        }
        Ok(Ty::Unknown)
    }

    /// A field's type, or what `project()` gives for it. `placed` says whether it is known to be written as a value, not a reference.
    fn held(&mut self, id: &Id, args: &Rc<[Ty]>, name: &str, projected: bool) -> Read<Option<Ty>> {
        let Id::Repo(file, _) = id else { return Ok(None) };
        let Some(info) = self.info(id)?.filter(|info| info.kind == 'S') else { return Ok(None) };
        let fields = split(&info.parts[0], ';');
        let written = |key: String| fields.iter().find_map(|field| field.strip_prefix(&key));
        let pinned = if projected { written(format!("{name}!:")) } else { None };
        let Some(written) = pinned.or_else(|| written(format!("{name}:"))) else { return Ok(None) };
        let vars = info.vars.iter().enumerate().map(|(at, (name, _))| (name.clone(), args.get(at).cloned().unwrap_or(Ty::Unknown))).collect();
        let found = self.parse(written, &Scope { file: *file, vars, this: Some(Ty::Named(id.clone(), args.clone())) })?;
        let found = self.fill(&found, &Vec::new())?;
        self.placed = !projected && !written.starts_with('&');
        // `project()` gives a reference to the field, which is one itself.
        Ok(Some(if projected && written.starts_with('&') { named("&", vec![found]) } else { found }))
    }

    /// The type of an expression (`rust_read.rs`).
    fn value(&mut self, expr: &str, row: &Row) -> Read<Ty> {
        if self.depth >= DEEPEST {
            self.cut = 0;
            return Ok(Ty::Unknown);
        }
        self.depth += 1;
        let of = self.valued(expr, row);
        self.depth -= 1;
        of
    }

    fn valued(&mut self, expr: &str, row: &Row) -> Read<Ty> {
        let letter = expr.chars().next().unwrap_or(' ');
        let inner = expr.get(2..expr.len().saturating_sub(1)).unwrap_or("");
        let parts = split(inner, ';');
        Ok(match letter {
            't' => {
                let scope = self.scope(row)?;
                let of = self.parse(inner, &scope)?;
                self.fill(&of, &Vec::new())?
            }
            's' => self.scope(row)?.this.clone().unwrap_or(Ty::Unknown),
            'c' => {
                let call = self.nth(row.file, inner)?;
                self.result(call)?
            }
            'u' => self.local(inner, row)?,
            'a' if parts.len() == 2 => {
                let scope = self.scope(row)?;
                let asked = self.parse(parts[0], &scope)?;
                let asked = self.fill(&asked, &Vec::new())?;
                // `let x: Vec<_> = items.collect()`, or `items.collect::<Result<_, _>>()?`
                let tried = parts[1].strip_prefix("q(").and_then(|of| of.strip_suffix(')'));
                if let Some(at) = tried.unwrap_or(parts[1]).strip_prefix("c(").and_then(|of| of.strip_suffix(')')) {
                    let call = self.nth(row.file, at)?;
                    if let (Some(row), Some(choice)) = (self.row(call)?, self.choose(call)?) {
                        if let Some(item) = gives(&row, &choice) {
                            return Ok(match (&item, tried) {
                                (Ty::Named(Id::Library("Option" | "Result"), args), Some(_)) => gathered(&row.name, &asked, args.first().unwrap_or(&Ty::Unknown)),
                                (_, Some(_)) => asked,
                                (_, None) => gathered(&row.name, &asked, &item),
                            });
                        }
                    }
                }
                let of = self.value(parts[1], row)?;
                let met = met(&asked, &of);
                if open(&met) && of != Ty::Unknown { of } else { met }
            }
            'm' => {
                let row = Self::ruled(row, inner);
                let choice = self.chosen(&row)?;
                self.given(&row, choice)?
            }
            'g' => self.constant(inner, row)?,
            'k' => self.made(parts[0], &parts[1..], row)?,
            'T' => Ty::Tuple(parts.iter().filter(|_| !inner.is_empty()).map(|part| self.value(part, row)).collect::<Read<_>>()?),
            'A' => named("[]", vec![self.value(inner, row)?]),
            'f' => {
                let of = self.value(parts[0], row)?;
                self.field(&of, parts.get(1).unwrap_or(&""))?
            }
            'v' if parts.len() == 3 => {
                let of = referred(self.value(parts[0], row)?);
                if let Ty::Named(Id::Library(library_name), _) = &of {
                    // A variant is listed as the function that makes it.
                    let name = last(parts[1]);
                    let made = self.listed(library_name, name)?.map_or_else(|| self.listed("+prelude", name), |of| Ok(Some(of)))?;
                    if let Some(signature) = made {
                        let mut filled = Vec::new();
                        fit(&signature.returns, &of, &mut filled);
                        let found = self.fill(parts[2].parse().ok().and_then(|at: usize| signature.params.get(at)).unwrap_or(&Ty::Unknown), &filled)?;
                        self.placed = true;
                        return Ok(found);
                    }
                }
                if matches!(parts[1], "Some" | "Ok" | "Err") {
                    return Ok(Ty::Unknown);
                }
                let (of, projected) = projected(of);
                let Some((id, under)) = self.shaped(&of, parts[1], row)? else { return Ok(Ty::Unknown) };
                let args = match of {
                    Ty::Named(known, args) if known == id => args,
                    _ => Rc::new([]),
                };
                self.held(&id, &args, &format!("{under}{}", parts[2]), projected)?.unwrap_or(Ty::Unknown)
            }
            'i' => {
                let of = self.value(parts[0], row)?;
                self.element(&of, parts.get(1).unwrap_or(&""), row)?
            }
            'e' => {
                let of = self.value(inner, row)?;
                self.part(&of, "Item", None)?
            }
            'd' | 'r' => {
                // `*x` of a reference is x. References are not kept, so only what is written as a value goes on to what it dereferences to; for the others the method search does.
                let of = self.value(inner, row)?;
                if let Ty::Named(Id::Library("&"), args) = &of {
                    return Ok(if letter == 'r' { of } else { args[0].clone() });
                }
                match inner == "s()" || inner.starts_with("t(") && !inner.starts_with("t(&") || inner.starts_with("f(") && self.placed {
                    true => match self.part(&of, "Target", Some("Deref"))? {
                        Ty::Unknown => of,
                        inner => inner,
                    },
                    false => of,
                }
            }
            'q' => match self.value(inner, row)? {
                Ty::Named(Id::Library("Option" | "Result"), args) => args.first().cloned().unwrap_or(Ty::Unknown),
                _ => Ty::Unknown,
            },
            'w' => {
                let of = self.value(inner, row)?;
                self.part(&of, "Output", Some("Future"))?
            }
            'o' => {
                let of = self.value(inner, row)?;
                if let Ty::Fn(_, gives) = pointed(of) { (*gives).clone() } else { Ty::Unknown }
            }
            'b' => {
                let mut known = Ty::Unknown;
                for part in parts {
                    known = met(&known, &self.value(part, row)?);
                    if !open(&known) {
                        break;
                    }
                }
                known
            }
            'l' => Ty::Fn(Rc::new([]), Rc::new(self.value(parts.get(1).unwrap_or(&""), row)?)),
            'n' if parts.len() == 2 => self.asks(parts[0], parts[1].parse().unwrap_or(usize::MAX - 1), row)?,
            'j' if parts.len() == 2 => {
                let of = self.value(parts[0], row)?;
                match pointed(of) {
                    Ty::Fn(params, _) => parts[1].parse().ok().and_then(|at: usize| params.get(at).cloned()).unwrap_or(Ty::Unknown),
                    _ => Ty::Unknown,
                }
            }
            'p' if parts.len() == 3 => self.handed(parts[0], parts[1].parse().unwrap_or(usize::MAX - 1), parts[2].parse().unwrap_or(usize::MAX), row)?,
            _ => Ty::Unknown,
        })
    }

    fn element(&mut self, of: &Ty, by: &str, row: &Row) -> Read<Ty> {
        let mut of = of.clone();
        for _ in 0..4 {
            match &of {
                Ty::Named(Id::Library("[]" | "Vec" | "VecDeque"), args) => return Ok(args.first().cloned().unwrap_or(Ty::Unknown)),
                Ty::Named(Id::Library("HashMap" | "BTreeMap"), args) => return Ok(args.get(1).cloned().unwrap_or(Ty::Unknown)),
                Ty::Named(Id::Repo(..), _) => {
                    let mut found = self.part(&of, "Output", Some("Index"))?;
                    if found == Ty::Unknown && !by.is_empty() {
                        let by = self.value(by, row)?;
                        found = self.part_of(&of, "Output", Some("Index"), Some(&by))?;
                    }
                    if found != Ty::Unknown {
                        return Ok(found);
                    }
                }
                _ => {}
            }
            of = self.part(&of, "Target", Some("Deref"))?;
        }
        Ok(Ty::Unknown)
    }

    /// A constant, a static or a unit struct or variant. The reader names those of blocks and inline modules where they are known (`constants`).
    fn constant(&mut self, path: &str, row: &Row) -> Read<Ty> {
        let scope = self.scope(row)?;
        let local = path.rsplit_once("::").map(|(of, name)| format!("{of}.{name}"));
        let defined: Vec<(i64, String)> = self
            .db
            .prepare_cached("SELECT DISTINCT def_file, def_name FROM import WHERE file = ?1 AND local IN (?2, ?3) AND def_file IS NOT NULL UNION SELECT DISTINCT file, name FROM symbol WHERE file = ?1 AND name = ?2 AND container IS NULL AND substr(written, 1, 1) = 'C'")?
            .query_map(params![row.file, path, local], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        if let [(file, name)] = &defined[..] {
            if let Some(info) = self.info(&Id::Repo(*file, last(name).into()))?.filter(|info| info.kind == 'C') {
                let of = self.parse(&info.parts[0], &Scope { file: *file, vars: Vec::new(), this: None })?;
                return self.fill(&of, &Vec::new());
            }
        }
        if let Some((of, name)) = path.rsplit_once("::") {
            let of = self.parse(of, &scope)?;
            let declared = self.part(&of, &format!("const {name}"), None)?;
            if declared != Ty::Unknown {
                return Ok(declared);
            }
        }
        Ok(match self.variant(path, &scope)? {
            Some((id, _)) if self.info(&id)?.is_some_and(|info| info.kind == 'S') => Ty::Named(id, Rc::new([])),
            _ => Ty::Unknown,
        })
    }

    /// Parameter `nth` of the closure that is argument `at` of a call.
    fn handed(&mut self, call: &str, at: usize, nth: usize, row: &Row) -> Read<Ty> {
        let Some((row, choice)) = self.called(call, row)? else { return Ok(Ty::Unknown) };
        let written = choice.as_ref().and_then(|choice| Some((choice, choice.signature.params.get(at.checked_sub(usize::from(choice.signature.method && row.expr.starts_with("P(")))?)?)));
        let Some((choice, Ty::Fn(params, _))) = written else {
            // `Box::new(|x| ..)` where a `Box<dyn Fn(X)>` is asked for, or `Kind::Call(|x| ..)`.
            let of = self.asked(&row, choice.as_deref(), at)?;
            return Ok(if let Ty::Fn(params, _) = pointed(of) { params.get(nth).cloned().unwrap_or(Ty::Unknown) } else { Ty::Unknown });
        };
        let pieces = split(&row.expr, '|');
        let Some(param) = params.get(nth) else { return Ok(Ty::Unknown) };
        let mut filled = choice.filled.clone();
        fit(&choice.signature.this, &filled.iter().find(|(name, _)| **name == *"Self").map_or(Ty::Unknown, |(_, of)| of.clone()), &mut filled);
        if has_param(param) {
            let given: Vec<&str> = pieces[1 + usize::from(pieces.get(1).is_some_and(|piece| piece.starts_with('<')))..].to_vec();
            self.infer(&choice.signature, &given, &row, &mut filled, at)?;
        }
        self.fill(param, &filled)
    }

    /// The type of a local that its value leaves open (`Vec::new()`), filled by what the code after it says.
    fn local(&mut self, nth: &str, row: &Row) -> Read<Ty> {
        self.opened = true;
        let key = (row.file, nth.parse().unwrap_or(-1), self.round);
        if let Some(known) = self.opens.get(&key) {
            return Ok(known.clone());
        }
        let written: Option<String> = self.db.prepare_cached("SELECT type FROM typed WHERE file = ?1 AND holder = ?2 AND name = ?3")?.query_row(params![row.file, nth, LET], |row| row.get(0)).optional()?;
        let Some(written) = written else { return Ok(Ty::Unknown) };
        let parts = split(&written, '|');
        let mut of = self.value(parts[0], row)?;
        if self.round == 0 {
            return Ok(of);
        }
        let cut = std::mem::replace(&mut self.cut, usize::MAX);
        self.round -= 1;
        for says in &parts[1..] {
            if !open(&of) {
                break;
            }
            let told = match says.strip_prefix('=') {
                Some(expr) => self.value(expr, row)?,
                None => self.told(says, row)?,
            };
            of = refined(&of, &told);
            // `let (tx, rx) = channel();`: what one part says holds for the other.
            if let Some(call) = parts[0].strip_prefix("c(").and_then(|of| of.strip_suffix(')')).filter(|_| matches!(of, Ty::Tuple(_))) {
                if let Some((_, Some(choice))) = self.called(call, row)? {
                    let mut filled = Vec::new();
                    fit(&choice.signature.returns, &of, &mut filled);
                    of = met(&of, &self.fill(&choice.signature.returns, &filled)?);
                }
            }
        }
        self.round += 1;
        // The rounds below never come back to this one, so only `DEEPEST` can have stopped them.
        if self.cut > 0 {
            self.opens.insert(key, of.clone());
        }
        self.cut = if self.cut > 0 { cut } else { 0 };
        Ok(of)
    }

    /// What a call says about the open local it goes back to: `v.push(x)` that v holds what x is.
    fn told(&mut self, call: &str, row: &Row) -> Read<Ty> {
        let Some((made, Some(choice))) = self.called(call, row)? else { return Ok(Ty::Unknown) };
        let pieces = split(&made.expr, '|');
        let given: Vec<&str> = pieces[1 + usize::from(pieces.get(1).is_some_and(|piece| piece.starts_with('<')))..].to_vec();
        let mut filled = Vec::new();
        self.infer(&choice.signature, &given, &made, &mut filled, usize::MAX)?;
        let mut of = self.fill(&on(&choice), &filled)?;
        // From what the call is made on back to the local.
        let mut expr = pieces[0].to_string();
        for _ in 0..8 {
            if let Some(call) = expr.strip_prefix("c(").and_then(|of| of.strip_suffix(')')) {
                let Some((made, Some(choice))) = self.called(call, row)? else { break };
                let mut filled = Vec::new();
                fit(&choice.signature.returns, &of, &mut filled);
                of = self.fill(&on(&choice), &filled)?;
                expr = split(&made.expr, '|')[0].to_string();
            } else if let Some((inner, at)) = expr.strip_prefix("f(").and_then(|of| of.strip_suffix(')')?.rsplit_once(';')) {
                let Ok(at) = at.parse::<usize>() else { break };
                of = Ty::Tuple((0..=at).map(|nth| if nth == at { of.clone() } else { Ty::Unknown }).collect());
                expr = inner.to_string();
            } else {
                return Ok(if expr.starts_with("u(") { of } else { Ty::Unknown });
            }
        }
        Ok(Ty::Unknown)
    }

    /// What a call asks for as argument `at`.
    fn asks(&mut self, call: &str, at: usize, row: &Row) -> Read<Ty> {
        match self.called(call, row)? {
            Some((row, choice)) => self.asked(&row, choice.as_deref(), at),
            None => Ok(Ty::Unknown),
        }
    }

    fn asked(&mut self, row: &Row, choice: Option<&Choice>, at: usize) -> Read<Ty> {
        let Some(choice) = choice else {
            // A variant or a tuple struct has no function of its own.
            let path = split(&row.expr, '|')[0].strip_prefix("P(").and_then(|path| path.strip_suffix(')'));
            return path.map_or(Ok(Ty::Unknown), |path| self.value(&format!("v(;{path};{at})"), row));
        };
        let skip = usize::from(choice.signature.method && row.expr.starts_with("P("));
        let Some(param) = at.checked_sub(skip).and_then(|at| choice.signature.params.get(at)) else { return Ok(Ty::Unknown) };
        let mut filled = choice.filled.clone();
        fit(&choice.signature.this, &filled.iter().find(|(name, _)| **name == *"Self").map_or(Ty::Unknown, |(_, of)| of.clone()), &mut filled);
        let mut of = self.fill(param, &filled)?;
        if has_param(param) && open(&of) {
            let pieces = split(&row.expr, '|');
            let mut given: Vec<&str> = pieces[1 + usize::from(pieces.get(1).is_some_and(|piece| piece.starts_with('<')))..].to_vec();
            // An argument that is read by what this call asks for says nothing about it: `take(Default::default(), Default::default())`.
            for piece in &mut given {
                if let Some(nth) = piece.strip_prefix("c(").and_then(|of| of.strip_suffix(')')) {
                    let made = self.nth(row.file, nth)?;
                    if self.row(made)?.is_some_and(|made| split(&made.expr, '|').last().is_some_and(|piece| piece.starts_with(">n("))) {
                        *piece = "";
                    }
                }
            }
            self.infer(&choice.signature, &given, row, &mut filled, at)?;
            // What the place of the call asks for tells what it must be given.
            if let Some(asked) = pieces.last().and_then(|piece| piece.strip_prefix('>')) {
                let asked = self.value(asked, row)?;
                fit(&choice.signature.returns, &asked, &mut filled);
            }
            of = self.fill(param, &filled)?;
        }
        Ok(of)
    }

    /// A call that an expression names, with the function it chose.
    fn called(&mut self, call: &str, row: &Row) -> Read<Option<(Rc<Row>, Option<Rc<Choice>>)>> {
        let (row, choice) = match call.strip_prefix("m(").and_then(|call| call.strip_suffix(')')) {
            Some(inner) => {
                let row = Self::ruled(row, inner);
                let choice = self.chosen(&row)?;
                (Some(Rc::new(row)), choice)
            }
            None => {
                let call = self.nth(row.file, call)?;
                (self.row(call)?, self.choose(call)?)
            }
        };
        Ok(row.map(|row| (row, choice)))
    }
}

fn own_name(id: &Id) -> &'static str {
    if let Id::Library(name) = id { name } else { "str" }
}

impl Methods {
    fn is_empty(&self) -> bool {
        self.of_types.is_empty() && self.of_traits.is_empty()
    }
}
