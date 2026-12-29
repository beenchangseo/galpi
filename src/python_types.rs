//! Python: the definitions a call refers to, by the values the code writes (`Symbol::written`, `Call::expr`; `python_read.rs` says how they are written).
//!
//! `Rules::link` gives the value a member is called on its type and looks the member up as the language does: in the class, then in its ancestors in their order (C3).
//! Types come from annotations, or else from what the code assigns and returns. Type arguments are followed through generic classes and functions, decorators, context managers, iteration and overloads.
//! - A value that may be of several types links the member of each. Parts nothing is known of are left out.
//! - A member is looked for in the ancestors that are known. What it is worth is unknown where one that is not known comes first.
//! - What is outside the repository is known when `rules/python-library.txt` lists it, in the form of a stub file read by the same reader. Anything else is unknown.
//!
//! These read only rows `shape` (index.rs) covers, so the answer does not depend on which calls are judged together. A value that depends on itself is read without that part;
//! what was read that way is kept only where the same would be read again (`Rules::kept`).
use std::cell::{OnceCell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use rusqlite::{Connection, OptionalExtension, params};

use crate::hierarchy::On;
use crate::properties::Held;
use crate::python_read::{self, enclosed, split};
use crate::{index, lang};

const LIBRARY: &str = include_str!("../rules/python-library.txt");
/// Values that wait for each other nest no deeper; the limit guards the stack.
const DEEPEST: usize = 90;
/// Steps one call may take. Only code that builds its types in loops gets there.
const MOST: usize = 300_000;
/// More types than this in one value tell nothing.
const WIDEST: usize = 24;

type Read<T> = rusqlite::Result<T>;
type Name = Rc<str>;
/// File (negative: a module of `LIBRARY`) and place in `File::defs`.
type Class = (i64, u32);
type Filled = Vec<(Rc<Var>, Ty)>;

#[derive(Clone, PartialEq, Debug)]
enum Ty {
    /// Nothing is known of it.
    Unknown,
    /// Written as Any.
    Any,
    /// No value: what never returns, and a value that depends on itself.
    Never,
    None,
    /// An instance of a class. No arguments: none are known.
    Inst(Class, Rc<[Ty]>),
    /// The class or type itself.
    Type(Rc<Ty>),
    /// A tuple whose elements are known one by one.
    Tuple(Rc<[Ty]>),
    Module(i64),
    /// A folder of modules without `__init__.py`.
    Space(Name),
    Func(Rc<Func>),
    Callable(Rc<Params>, Rc<Ty>),
    Var(Rc<Var>),
    Union(Rc<[Ty]>),
    /// An instance of all of these at once (`isinstance` with a class not related to the known one).
    Both(Rc<[Ty]>),
    Str(Name),
    Int(i64),
    Bool(bool),
    Lambda(Rc<Lambda>),
    /// `super()`: what follows the second class in the order of ancestors of the first. Of an instance, or of the class.
    Super(Class, Class, bool),
    Property(Rc<Ty>),
    /// `x.setter`, which gives the property back.
    Setter(Rc<Ty>),
    /// One of the names of `typing` with a meaning of its own (`Optional`).
    Form(Name),
}

#[derive(Debug)]
struct Var {
    name: Name,
    /// Where its bound and default are written.
    file: i64,
    bound: Name,
    /// What it is where nothing says.
    unsaid: Name,
    /// `Self` of this class.
    this: Option<Class>,
}

impl PartialEq for Var {
    fn eq(&self, other: &Var) -> bool {
        self.name == other.name && self.this == other.this
    }
}

#[derive(Clone, PartialEq, Debug)]
struct Params {
    /// None: any arguments.
    list: Option<Rc<[Ty]>>,
    /// The rest is what this ParamSpec stands for.
    rest: Option<Rc<Var>>,
}

/// A function or method.
#[derive(Clone, PartialEq, Debug)]
struct Func {
    file: i64,
    def: u32,
    overloads: Rc<[u32]>,
    /// The instance it was reached from, or an instance of the class it was reached from.
    this: Option<Ty>,
    /// Its first parameter is given.
    bound: bool,
    /// The type arguments of the class it was found in.
    filled: Filled,
    /// `c` a class method, `s` a static method.
    kind: char,
}

#[derive(Clone, PartialEq, Debug)]
struct Lambda {
    count: usize,
    text: Name,
    at: At,
}

/// Where a text is written: what its names and numbers mean.
#[derive(Clone, Debug)]
struct At {
    file: i64,
    /// The definition whose text it is. None: a call of the file.
    owner: Option<u32>,
    /// The values `#0`, `#1` name.
    calls: Rc<[Name]>,
    /// Values of the owner's parameters at one call.
    given: Option<Rc<Site>>,
}

#[derive(Debug)]
struct Site {
    names: Vec<(Name, Ty)>,
    /// Calls read there.
    known: RefCell<HashMap<u32, Ty>>,
}

impl PartialEq for At {
    fn eq(&self, other: &At) -> bool {
        self.file == other.file && self.owner == other.owner
    }
}

pub(crate) struct Def {
    /// Its row. 0 in `LIBRARY`.
    id: i64,
    pub name: Name,
    /// `C` class, `F` function, `V` top-level variable.
    pub kind: char,
    /// The class or function around it.
    pub above: Option<u32>,
    pub written: Name,
}

impl Def {
    /// Whether it has a written type or is one.
    fn says(&self) -> bool {
        self.kind != 'V' || split(&self.written, ';').get(2).is_some_and(|of| !of.is_empty())
    }

    fn flagged(&self, flag: char) -> bool {
        split(&self.written, ';').get(1).is_some_and(|flags| flags.contains(flag))
    }
}

/// The definitions of a file of the repository that write something, in their order.
pub(crate) fn defs(db: &Connection, file: i64) -> Read<Vec<Def>> {
    let mut rows = db.prepare_cached("SELECT id, name, line, end_line, written FROM symbol WHERE file = ?1 AND written IS NOT NULL ORDER BY line, end_line DESC, id")?;
    let mut rows = rows.query([file])?;
    let mut defs: Vec<Def> = Vec::new();
    let mut around: Vec<(usize, u32)> = Vec::new();
    while let Some(row) = rows.next()? {
        let (line, end): (usize, usize) = (row.get(2)?, row.get(3)?);
        while around.last().is_some_and(|(last, _)| *last < line) {
            around.pop();
        }
        let written: String = row.get(4)?;
        let kind = written.chars().next().unwrap_or('V');
        let above = around.last().map(|(_, at)| *at).filter(|_| kind != 'V');
        if kind != 'V' {
            around.push((end, defs.len() as u32));
        }
        defs.push(Def { id: row.get(0)?, name: row.get::<_, String>(1)?.into(), kind, above, written: written.into() });
    }
    Ok(defs)
}

/// The members protocols of `LIBRARY` ask for.
pub(crate) fn asked_outside() -> impl Iterator<Item = &'static str> {
    library().values().flat_map(|(file, _)| {
        let defs = &library_read(*file).defs;
        let protocol = move |above: usize| split(&defs[above].written, ';').get(3).is_some_and(|bases| bases.contains("Protocol"));
        defs.iter().filter(move |def| def.above.is_some_and(protocol)).map(|def| def.name.as_str())
    })
}

struct File {
    defs: Vec<Def>,
    /// Definitions by what is around them (0: nothing, else its place + 1).
    inside: HashMap<u32, HashMap<Name, Vec<u32>>>,
    /// Classes and functions by name, in the order they are written.
    named: HashMap<Name, Vec<u32>>,
    /// What functions set names they declare global to.
    set: HashMap<Name, Vec<(u32, Name)>>,
    calls: OnceCell<Rc<[Name]>>,
}

/// What a name of a file means.
#[derive(Clone, Debug)]
enum Place {
    Defs(i64, Rc<[u32]>),
    /// Only functions of the file set it, to these values.
    Set(i64, Rc<[(u32, Name)]>),
    Module(i64),
    Space(Name),
    /// Something of a module outside the repository that is not listed, or the module.
    Outside,
}

struct Info {
    params: Vec<Rc<Var>>,
    /// The class and its ancestors in the order members are looked up, with arguments in terms of `params`. None: an ancestor nothing is known of.
    order: Vec<Option<(Class, Rc<[Ty]>)>>,
    fields: HashMap<Name, Field>,
    meta: Option<Ty>,
    /// Anything with its members is one of it.
    protocol: bool,
    calls: Rc<[Name]>,
}

#[derive(Default)]
struct Field {
    declared: Option<Name>,
    values: Vec<Name>,
    /// Set in the class body, not only on instances.
    shared: bool,
}

struct Param {
    name: Name,
    /// 0, 1 (`*args`) or 2 (`**kwargs`).
    stars: u8,
    of: Option<Name>,
    value: Option<Name>,
    /// Given only by keyword.
    named: bool,
}

struct Signature {
    flags: Name,
    params: Vec<Param>,
    returned: Name,
    decorators: Vec<Name>,
    returns: Vec<Name>,
    yields: Vec<Name>,
    calls: Rc<[Name]>,
}

/// Where a class has a member.
#[derive(Clone)]
enum Slot {
    Absent,
    /// An ancestor nothing is known of comes first.
    Unknown,
    /// In class `of`, whose arguments are in terms of the type parameters of the class asked: these definitions, or else a field.
    At { of: Class, args: Rc<[Ty]>, defs: Rc<[u32]>, near: Option<(Class, Rc<[Ty]>)> },
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Key {
    /// A call: file, owner (0: the file, else its place + 1), number.
    Call(i64, u32, u32),
    Def(i64, u32),
    Returned(i64, u32),
    Param(i64, u32, u32),
    Field(i64, u32, Name),
    Written(i64, u32, Name),
}

struct Kept {
    ty: Ty,
    /// The values it is one of a circle with. Read again while one of them is being read.
    around: Option<HashSet<Key>>,
}

/// One argument of a call.
struct Arg<'t> {
    name: Option<&'t str>,
    stars: u8,
    text: &'t str,
    ty: Option<Ty>,
}

struct Given<'t> {
    at: &'t At,
    args: Vec<Arg<'t>>,
}

pub(crate) struct Rules<'a> {
    db: &'a Connection,
    files: HashMap<i64, Rc<File>>,
    places: HashMap<i64, HashMap<Name, Option<Place>>>,
    /// Names being looked up, and whether one led back to another.
    followed: Vec<(i64, Name)>,
    circled: bool,
    infos: HashMap<Class, Option<Rc<Info>>>,
    /// The bases of each class read.
    direct: HashMap<Class, Vec<Class>>,
    signatures: HashMap<(i64, u32), Rc<Signature>>,
    slots: HashMap<Class, HashMap<Name, Slot>>,
    /// Modules imported by a dotted name, by file.
    dotted: HashMap<i64, Rc<[(Name, Place)]>>,
    /// The fixtures a file defines at its top level, and the files whose fixtures its tests see.
    fixtures: HashMap<i64, Rc<HashMap<Name, u32>>>,
    seen: HashMap<i64, Rc<[i64]>>,
    kept: HashMap<Key, Kept>,
    /// Values being read.
    open: Vec<Key>,
    /// Those of them that count as unknown where they are needed again, not as nothing.
    blank: Vec<Key>,
    /// The outermost of them that was needed again.
    lowest: usize,
    /// Values read while one they depend on was open, with the outermost such.
    loops: Vec<Key>,
    parts: HashMap<Key, (Ty, usize)>,
    steps: usize,
    /// Calls being read with what they are given.
    sites: usize,
}

fn library() -> &'static HashMap<&'static str, (i64, &'static str)> {
    static READ: OnceLock<HashMap<&'static str, (i64, &'static str)>> = OnceLock::new();
    READ.get_or_init(|| {
        let parts = LIBRARY.split("\n# module ").skip(1).enumerate();
        parts.filter_map(|(at, part)| part.split_once('\n').map(|(name, text)| (name.trim(), (-(at as i64) - 1, text)))).collect()
    })
}

/// A module of `LIBRARY`, read once.
fn library_read(file: i64) -> &'static python_read::Read {
    static READ: OnceLock<Vec<OnceLock<python_read::Read>>> = OnceLock::new();
    let every = READ.get_or_init(|| (0..library().len()).map(|_| OnceLock::new()).collect());
    every[(-file - 1) as usize].get_or_init(|| {
        let text = library().values().find(|(at, _)| *at == file).map_or("", |(_, text)| text);
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&tree_sitter_python::LANGUAGE.into()).expect("the grammar loads");
        parser.parse(text, None).map(|tree| python_read::read(tree.root_node(), text, &HashMap::new(), None)).unwrap_or_default()
    })
}

fn none() -> Rc<[Ty]> {
    Rc::from([])
}

/// How long the name at the start of `text` is.
fn word(text: &str) -> usize {
    text.find(|c: char| !(c.is_alphanumeric() || c == '_')).unwrap_or(text.len())
}

/// How long the bracketed part at the start of `text` is.
fn group(text: &str) -> usize {
    let (mut depth, mut quoted) = (0, false);
    for (at, c) in text.bytes().enumerate() {
        match c {
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => {
                depth -= 1;
                if depth == 0 {
                    return at + 1;
                }
            }
            _ => {}
        }
    }
    text.len()
}

/// The parts of a list, none for an empty one.
fn list(text: &str) -> Vec<&str> {
    if text.is_empty() { Vec::new() } else { split(text, ',') }
}

/// What a call is made on and its arguments: `f;a,b` or `f(a,b)`.
fn halves(text: &str) -> (&str, &str) {
    let (mut depth, mut quoted, mut last) = (0, false, None);
    for (at, c) in text.bytes().enumerate() {
        match c {
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b';' if depth == 0 => return (&text[..at], &text[at + 1..]),
            b'(' | b'[' | b'{' => {
                if depth == 0 && c == b'(' {
                    last = Some(at);
                }
                depth += 1;
            }
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
    }
    match last {
        Some(at) if text.ends_with(')') => (&text[..at], &text[at + 1..text.len() - 1]),
        _ => (text, ""),
    }
}

/// A value of any of these types.
fn union(parts: impl IntoIterator<Item = Ty>) -> Ty {
    let mut every: Vec<Ty> = Vec::new();
    let mut add = |part: Ty| {
        if part != Ty::Never && !every.contains(&part) {
            every.push(part);
        }
    };
    for part in parts {
        match part {
            Ty::Union(inner) => inner.iter().cloned().for_each(&mut add),
            part => add(part),
        }
    }
    match every.len() {
        0 => Ty::Never,
        1 => every.remove(0),
        _ if every.len() > WIDEST => Ty::Unknown,
        _ => Ty::Union(every.into()),
    }
}

/// The types a value may be of.
fn each(of: &Ty) -> Vec<Ty> {
    match of {
        Ty::Union(parts) => parts.to_vec(),
        Ty::Never => Vec::new(),
        of => vec![of.clone()],
    }
}

/// Whether part of it is unknown.
fn partly_unknown(of: &Ty) -> bool {
    holds(of, &Ty::Unknown)
}

/// Whether `what` is part of it.
fn holds(of: &Ty, what: &Ty) -> bool {
    let within = |part: &Ty| holds(part, what);
    of == what
        || match of {
            Ty::Inst(_, args) | Ty::Tuple(args) | Ty::Union(args) | Ty::Both(args) => args.iter().any(within),
            Ty::Type(inner) | Ty::Property(inner) => within(inner),
            Ty::Callable(params, returned) => within(returned) || params.list.iter().flat_map(|list| list.iter()).any(within),
            _ => false,
        }
}

fn has_vars(of: &Ty) -> bool {
    match of {
        Ty::Var(_) => true,
        Ty::Inst(_, args) | Ty::Tuple(args) | Ty::Union(args) | Ty::Both(args) => args.iter().any(has_vars),
        Ty::Type(inner) | Ty::Property(inner) | Ty::Setter(inner) => has_vars(inner),
        Ty::Callable(params, returned) => params.rest.is_some() || has_vars(returned) || params.list.iter().flat_map(|list| list.iter()).any(has_vars),
        Ty::Func(func) => func.this.as_ref().is_some_and(has_vars) || func.filled.iter().any(|(_, of)| has_vars(of)),
        _ => false,
    }
}

/// Puts types in place of type parameters.
struct Fill<'f> {
    vars: &'f [(Rc<Var>, Ty)],
    this: Option<&'f Ty>,
    /// Type parameters not listed stay. Otherwise nothing is known of them.
    open: bool,
}

impl Fill<'_> {
    fn list(&self, of: &Rc<[Ty]>) -> Rc<[Ty]> {
        if of.iter().any(has_vars) { of.iter().map(|one| self.of(one)).collect() } else { of.clone() }
    }

    fn of(&self, of: &Ty) -> Ty {
        if !has_vars(of) {
            return of.clone();
        }
        match of {
            Ty::Var(var) if var.this.is_some() => self.this.cloned().unwrap_or_else(|| of.clone()),
            Ty::Var(var) => match self.vars.iter().find(|(known, _)| known == var) {
                Some((_, known)) => known.clone(),
                None if self.open => of.clone(),
                None => Ty::Unknown,
            },
            Ty::Inst(class, args) => Ty::Inst(*class, self.list(args)),
            Ty::Tuple(args) => Ty::Tuple(self.list(args)),
            Ty::Both(args) => Ty::Both(self.list(args)),
            Ty::Union(args) => union(args.iter().map(|one| self.of(one))),
            Ty::Type(inner) => self.type_of(inner),
            Ty::Property(inner) => Ty::Property(self.of(inner).into()),
            Ty::Setter(inner) => Ty::Setter(self.of(inner).into()),
            Ty::Callable(params, returned) => {
                let mut list: Option<Vec<Ty>> = params.list.as_ref().map(|list| list.iter().map(|one| self.of(one)).collect());
                let mut rest = params.rest.clone();
                if let Some(var) = &params.rest {
                    match self.vars.iter().find(|(known, _)| known == var) {
                        Some((_, Ty::Callable(known, _))) => {
                            rest = known.rest.clone();
                            list = match (list, &known.list) {
                                (Some(mut list), Some(more)) => {
                                    list.extend(more.iter().cloned());
                                    Some(list)
                                }
                                _ => None,
                            };
                        }
                        Some((_, Ty::Var(other))) => rest = Some(other.clone()),
                        Some(_) => (rest, list) = (None, None),
                        None if self.open => {}
                        None => (rest, list) = (None, None),
                    }
                }
                Ty::Callable(Params { list: list.map(Into::into), rest }.into(), self.of(returned).into())
            }
            Ty::Func(func) => {
                let mut func = (**func).clone();
                func.this = func.this.map(|this| self.of(&this));
                func.filled.iter_mut().for_each(|(_, of)| *of = self.of(of));
                Ty::Func(func.into())
            }
            of => of.clone(),
        }
    }

    /// The class of an instance type.
    fn type_of(&self, inner: &Ty) -> Ty {
        match self.of(inner) {
            Ty::Union(parts) => union(parts.iter().map(|one| Ty::Type(one.clone().into()))),
            Ty::Unknown => Ty::Unknown,
            inner => Ty::Type(inner.into()),
        }
    }
}

/// Where nothing is written: calls made with values already read.
fn nowhere() -> At {
    At { file: 0, owner: None, calls: Rc::from([]), given: None }
}

/// An argument already read.
fn plain<'t>(ty: Ty) -> Arg<'t> {
    Arg { name: None, stars: 0, text: "", ty: Some(ty) }
}

fn callable(list: Option<Vec<Ty>>, returned: Ty) -> Ty {
    Ty::Callable(Params { list: list.map(Into::into), rest: None }.into(), returned.into())
}

impl<'a> Rules<'a> {
    pub(crate) fn new(db: &'a Connection) -> Self {
        Rules {
            db,
            files: HashMap::new(),
            places: HashMap::new(),
            followed: Vec::new(),
            circled: false,
            infos: HashMap::new(),
            direct: HashMap::new(),
            signatures: HashMap::new(),
            slots: HashMap::new(),
            dotted: HashMap::new(),
            fixtures: HashMap::new(),
            seen: HashMap::new(),
            kept: HashMap::new(),
            open: Vec::new(),
            blank: Vec::new(),
            lowest: usize::MAX,
            loops: Vec::new(),
            parts: HashMap::new(),
            steps: 0,
            sites: 0,
        }
    }

    /// The definitions call `call` of `name` refers to. With none, whether it is of something outside the repository.
    pub(crate) fn link(&mut self, call: i64, name: &str) -> Read<(Vec<i64>, bool)> {
        let row: Option<(i64, Option<String>, Option<String>)> = self
            .db
            .prepare_cached("SELECT file, expr, CASE WHEN lexical THEN COALESCE(receiver, name) END FROM call WHERE id = ?1")?
            .query_row([call], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .optional()?;
        let Some((file, Some(expr), refers)) = row else { return Ok(Default::default()) };
        let at = self.outside(file)?;
        self.steps = 0;
        let (of, _) = halves(&expr);
        let (mut out, mut outside) = (Vec::new(), false);
        match of.strip_suffix(name).and_then(|rest| rest.strip_suffix('.')) {
            Some(of) => {
                let value = self.value(of, &at)?;
                self.targets(&value, name, &mut out)?;
                if out.is_empty() && (matches!(value, Ty::Func(_)) || self.member_of(&value, name)?.is_none()) {
                    if let Some(module) = self.hidden_module(file, of)? {
                        self.targets(&module, name, &mut out)?;
                    }
                }
                outside = out.is_empty() && (self.is_outside(&value, name)? || value == Ty::Unknown && self.names_outside(of, &at)?);
            }
            None => self.named_targets(refers.as_deref().filter(|refers| !refers.is_empty()).unwrap_or(of), name, &at, &mut out)?,
        }
        out.sort();
        out.dedup();
        Ok((out, outside))
    }

    /// Whether member `name` of a value is one a class or module of `LIBRARY` has, whatever the value may be.
    fn is_outside(&mut self, of: &Ty, name: &str) -> Read<bool> {
        let slot = match of {
            Ty::Str(_) | Ty::Int(_) | Ty::Bool(_) => {
                let of = self.wide(of)?;
                return self.is_outside(&of, name);
            }
            Ty::Tuple(_) => {
                let of = self.builtin("tuple", Vec::new())?;
                return self.is_outside(&of, name);
            }
            Ty::Var(var) => {
                let of = self.bound(var)?;
                return self.is_outside(&of, name);
            }
            Ty::Union(parts) => {
                let mut any = false;
                for part in parts.iter().filter(|part| **part != Ty::None) {
                    if !self.is_outside(part, name)? {
                        return Ok(false);
                    }
                    any = true;
                }
                return Ok(any);
            }
            Ty::Module(file) => return Ok(*file < 0),
            Ty::Inst(class, _) => self.slot(*class, name, None)?,
            Ty::Super(class, after, _) => self.slot(*class, name, Some(*after))?,
            Ty::Type(inner) => match &**inner {
                Ty::Inst(class, _) => self.slot(*class, name, None)?,
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        Ok(matches!(slot, Slot::At { of, near, .. } if of.0 < 0 && near.as_ref().is_none_or(|(near, _)| near.0 < 0)))
    }

    /// Whether `text` names something of a module outside the repository that is not listed, or the module: `np.linalg` after `import numpy as np`.
    fn names_outside(&mut self, text: &str, at: &At) -> Read<bool> {
        let path = |rest: &str| rest.chars().all(|c| c == '.' || c == '_' || c.is_alphanumeric());
        let place = match text.strip_prefix('&').and_then(|text| text.split_once(':')) {
            Some((spec, rest)) => {
                let end = if rest.starts_with('*') { 1 } else { word(rest) };
                if !path(&rest[end..]) {
                    return Ok(false);
                }
                self.local_import(at.file, spec, &rest[..end])?
            }
            None => {
                let end = word(text);
                if end == 0 || !path(&text[end..]) {
                    return Ok(false);
                }
                match self.whole(at.file, &text[..end], &text[end..])? {
                    Some((place, _)) => Some(place),
                    None => self.place(at.file, &text[..end])?,
                }
            }
        };
        Ok(matches!(place, Some(Place::Outside)))
    }

    /// What call `call` of the method `name` is made on.
    pub(crate) fn made_on(&mut self, call: i64, name: &str) -> Read<On> {
        let row: Option<(i64, Option<String>)> = self.db.prepare_cached("SELECT file, expr FROM call WHERE id = ?1")?.query_row([call], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        let Some((file, Some(expr))) = row else { return Ok(On::Unknown) };
        let Some(of) = halves(&expr).0.strip_suffix(name).and_then(|rest| rest.strip_suffix('.')) else { return Ok(On::Unknown) };
        let at = self.outside(file)?;
        self.steps = 0;
        // `A().f()`
        if let Some(made) = of.strip_prefix('#').and_then(|number| at.calls.get(number.parse::<usize>().ok()?).cloned()) {
            if self.names_class(halves(&made).0, &at)? {
                return Ok(On::Itself);
            }
        }
        let value = self.value(of, &at)?;
        if matches!(value, Ty::Super(..)) || self.names_class(of, &at)? {
            return Ok(On::Itself);
        }
        let mut types = Vec::new();
        let mut parts = vec![value];
        while let Some(part) = parts.pop() {
            match part {
                Ty::Inst((file, def), _) => types.push(self.file(file)?.defs[def as usize].id),
                Ty::Union(of) => parts.extend(of.iter().cloned()),
                Ty::Var(var) => parts.push(self.bound(&var)?),
                Ty::Type(of) => parts.push((*of).clone()),
                Ty::None => {}
                _ => return Ok(On::Unknown),
            }
        }
        Ok(On::Types(types))
    }

    /// The class that declares attribute `name` of what `expr` is in `file`, as type checkers name it:
    /// the first in the order of ancestors that writes a type for it, or else the first that gives it a value.
    pub(crate) fn attribute(&mut self, file: i64, expr: &str, name: &str) -> Read<Held> {
        let at = self.outside(file)?;
        self.steps = 0;
        let of = self.value(expr, &at)?;
        self.held(&of, name)
    }

    fn held(&mut self, of: &Ty, name: &str) -> Read<Held> {
        let slot = match of {
            // A value of several types has the attribute of each. Parts nothing is known of are left out, and None has no attributes.
            Ty::Union(parts) => {
                let mut all = None;
                for part in parts.iter().filter(|part| **part != Ty::None) {
                    all = Some(match (all, self.held(part, name)?) {
                        (Some(Held::By(mut by)), Held::By(more)) => {
                            by.extend(more);
                            Held::By(by)
                        }
                        (Some(Held::By(by)), _) | (_, Held::By(by)) => Held::By(by),
                        (Some(Held::Outside), _) | (_, Held::Outside) => Held::Outside,
                        (Some(Held::Not) | None, Held::Not) => Held::Not,
                        _ => Held::Unknown,
                    });
                }
                return Ok(all.unwrap_or(Held::Unknown));
            }
            Ty::Inst(class, _) => {
                let slot = self.slot(*class, name, None)?;
                // A name in `__slots__` declares the attribute for its class, where no class writes a type for it and none nearer gives it a value.
                // shortcut: the names are read from the value the class row keeps, and only a tuple or one string is whole there (a list keeps four); write them down as fields when the rows are written anew.
                let until = match &slot {
                    Slot::At { of, defs, .. } if defs.is_empty() && self.info(*of)?.is_some_and(|info| info.fields.get(name).is_some_and(|field| field.declared.is_none())) => Some(Some(*of)),
                    Slot::Absent => Some(None),
                    _ => None,
                };
                let listed = format!("\"{name}\"");
                let info = self.info(*class)?;
                for (of, _) in info.iter().flat_map(|info| info.order.iter().flatten()).take_while(|(of, _)| until.is_some_and(|until| until != Some(*of))) {
                    let above = self.info(*of)?;
                    let Some(slots) = above.as_ref().and_then(|info| info.fields.get("__slots__")) else { continue };
                    if slots.values.iter().any(|value| value.starts_with(['(', '[', '"']) && value.contains(&listed)) {
                        return Ok(if of.0 < 0 { Held::Outside } else { Held::By(vec![self.file(of.0)?.defs[of.1 as usize].id]) });
                    }
                    // What may name it and is not read whole leaves it not known.
                    if slots.values.iter().any(|value| !value.starts_with(['(', '"'])) {
                        return Ok(Held::Unknown);
                    }
                }
                slot
            }
            Ty::Super(class, after, _) => self.slot(*class, name, Some(*after))?,
            // A class has what its instances have.
            Ty::Type(inner) => return self.held(inner, name),
            Ty::Var(var) => {
                let of = self.bound(var)?;
                return self.held(&of, name);
            }
            Ty::Str(_) | Ty::Int(_) | Ty::Bool(_) => {
                let of = self.wide(of)?;
                return self.held(&of, name);
            }
            Ty::Both(parts) => match self.holder(parts, name)? {
                Some(part) => return self.held(&part, name),
                None => return Ok(Held::Unknown),
            },
            Ty::Module(_) | Ty::Space(_) => return Ok(Held::Not),
            Ty::Tuple(_) | Ty::Func(_) | Ty::Callable(..) | Ty::Lambda(_) => return Ok(Held::Outside),
            _ => return Ok(Held::Unknown),
        };
        Ok(match slot {
            // A method, a property or a class inside.
            Slot::At { defs, .. } if !defs.is_empty() => Held::Not,
            Slot::At { of, .. } if of.0 < 0 => Held::Outside,
            Slot::At { of, .. } => Held::By(vec![self.file(of.0)?.defs[of.1 as usize].id]),
            Slot::Absent | Slot::Unknown => Held::Unknown,
        })
    }

    /// Whether the class a file calls `name` may have `member`: not if it is one of the library that is listed without it.
    pub(crate) fn may_have(&mut self, file: i64, name: &str, member: &str) -> Read<bool> {
        let at = self.outside(file)?;
        self.steps = 0;
        Ok(match self.value(name, &at)? {
            Ty::Form(_) => false,
            Ty::Type(of) => match &*of {
                Ty::Inst(class, _) => !matches!(self.slot(*class, member, None)?, Slot::Absent),
                _ => true,
            },
            _ => true,
        })
    }

    /// Whether `text` is the name of a class. What an attribute or a variable holds may be a class below the one it is known to be.
    fn names_class(&mut self, text: &str, at: &At) -> Read<bool> {
        let Ty::Type(of) = self.value(text, at)? else { return Ok(false) };
        let Ty::Inst(class, _) = &*of else { return Ok(false) };
        let text = text.split('[').next().unwrap_or(text);
        let last = text.rsplit(['.', '/']).next().unwrap_or(text);
        Ok(*last == *self.name(*class)? || matches!(self.place(at.file, text)?, Some(Place::Defs(file, defs)) if file == class.0 && defs.contains(&class.1)))
    }

    /// `from . import x` brings module x as long as the package has not given x another value. A member that value does not have is the module's.
    fn hidden_module(&mut self, mut file: i64, of: &str) -> Read<Option<Ty>> {
        const BROUGHT: &str = "SELECT target, name FROM import WHERE file = ?1 AND (local = ?2 OR '&' || spec || ':' || name = ?2) AND name <> '*' AND target IS NOT NULL";
        let mut of = of.to_string();
        // The package may have the name from another one.
        for _ in 0..4 {
            let Some((package, name)) = self.db.prepare_cached(BROUGHT)?.query_row(params![file, of], |row| Ok((row.get(0)?, row.get::<_, String>(1)?))).optional()? else { break };
            if let Some(module) = self.beside(package, &name)? {
                return Ok(Some(self.placed(&module)?));
            }
            (file, of) = (package, name);
        }
        Ok(None)
    }

    // Files, names and definitions.

    fn outside(&mut self, file: i64) -> Read<At> {
        Ok(At { file, owner: None, calls: self.calls(file)?, given: None })
    }

    /// The calls of a file, in the order of their numbers.
    fn calls(&mut self, id: i64) -> Read<Rc<[Name]>> {
        let file = self.file(id)?;
        if let Some(calls) = file.calls.get() {
            return Ok(calls.clone());
        }
        let calls: Vec<Name> = match id {
            ..=0 => Vec::new(),
            _ => self
                .db
                .prepare_cached("SELECT expr FROM call WHERE file = ?1 ORDER BY id")?
                .query_map([id], |row| Ok(row.get::<_, Option<String>>(0)?.map_or("?".into(), Name::from)))?
                .collect::<Result<_, _>>()?,
        };
        Ok(file.calls.get_or_init(|| calls.into()).clone())
    }

    fn file(&mut self, id: i64) -> Read<Rc<File>> {
        if let Some(file) = self.files.get(&id) {
            return Ok(file.clone());
        }
        let defs = match id {
            ..0 => library_read(id).defs.iter().map(|def| Def { id: 0, name: def.name.as_str().into(), kind: def.kind, above: def.above.map(|above| above as u32), written: def.written.as_str().into() }).collect(),
            _ => defs(self.db, id)?,
        };
        let mut file = File { defs, inside: HashMap::new(), named: HashMap::new(), set: HashMap::new(), calls: OnceCell::new() };
        for (at, def) in file.defs.iter().enumerate() {
            file.inside.entry(def.above.map_or(0, |above| above + 1)).or_default().entry(def.name.clone()).or_default().push(at as u32);
            if def.kind != 'V' {
                file.named.entry(def.name.clone()).or_default().push(at as u32);
            }
            if def.kind == 'F' {
                for (name, value) in list(split(&def.written, ';').get(8).copied().unwrap_or("")).into_iter().filter_map(|one| one.split_once('=')) {
                    file.set.entry(name.into()).or_default().push((at as u32, value.into()));
                }
            }
        }
        let file = Rc::new(file);
        self.files.insert(id, file.clone());
        Ok(file)
    }

    /// Definitions of a name directly inside `above` that type checkers read, and those in branches they skip.
    fn both(&mut self, file: i64, above: Option<u32>, name: &str) -> Read<(Vec<u32>, Vec<u32>)> {
        let file = self.file(file)?;
        let Some(every) = file.inside.get(&above.map_or(0, |above| above + 1)).and_then(|names| names.get(name)) else { return Ok(Default::default()) };
        Ok(every.iter().partition(|&&at| !file.defs[at as usize].flagged('d')))
    }

    /// The definitions of a name of a class, or of a file's top level, where skipped ones count when there are no others.
    fn inside(&mut self, file: i64, above: Option<u32>, name: &str) -> Read<Vec<u32>> {
        let (read, skipped) = self.both(file, above, name)?;
        Ok(if read.is_empty() && above.is_none() { skipped } else { read })
    }

    /// What a name of `file`'s top level means.
    fn place(&mut self, file: i64, name: &str) -> Read<Option<Place>> {
        if let Some(known) = self.places.get(&file).and_then(|names| names.get(name)) {
            return Ok(known.clone());
        }
        // A name that leads back to itself means nothing, and what was found on the way there is not kept.
        if self.followed.iter().any(|(at, known)| *at == file && **known == *name) {
            self.circled = true;
            return Ok(None);
        }
        if self.followed.is_empty() {
            self.circled = false;
        }
        self.followed.push((file, name.into()));
        let found = if file < 0 { self.library_place(file, name) } else { self.repository_place(file, name) };
        self.followed.pop();
        let found = found?;
        if !self.circled {
            self.places.entry(file).or_default().insert(name.into(), found.clone());
        }
        Ok(found)
    }

    fn library_place(&mut self, file: i64, name: &str) -> Read<Option<Place>> {
        let defs = self.inside(file, None, name)?;
        if !defs.is_empty() {
            return Ok(Some(Place::Defs(file, defs.into())));
        }
        let read = library_read(file);
        for (spec, from, local, _) in &read.imports {
            let found = match (from.as_str(), local.as_str()) {
                ("*", "") => self.outer(spec, name)?,
                (_, local) if local == name => self.outer(spec, from)?,
                _ => None,
            };
            if found.is_some() {
                return Ok(found);
            }
        }
        Ok(None)
    }

    /// `name` of module `spec` outside the repository. `*`: the module.
    fn outer(&mut self, spec: &str, name: &str) -> Read<Option<Place>> {
        let module = library().get(spec).map(|(at, _)| *at);
        if name == "*" {
            return Ok(module.map(Place::Module));
        }
        if let Some(found) = module.map(|module| self.place(module, name)).transpose()?.flatten() {
            return Ok(Some(found));
        }
        Ok(library().get(format!("{spec}.{name}").as_str()).map(|(at, _)| Place::Module(*at)))
    }

    fn repository_place(&mut self, file: i64, name: &str) -> Read<Option<Place>> {
        type Row = (Option<String>, Option<String>, Option<i64>, Option<String>, Option<String>);
        const ROW: &str = "SELECT local, from_spec, from_file, from_other, from_name FROM export WHERE file = ?1 AND name = ?2 ORDER BY local IS NULL AND from_file IS NULL AND from_other IS NULL, (SELECT path FROM file WHERE id = from_file), rowid";
        let read = |row: &rusqlite::Row| -> rusqlite::Result<Row> { Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)) };
        let row = self.db.prepare_cached(ROW)?.query_row(params![file, name], read).optional()?;
        match row {
            Some((Some(local), ..)) => return self.own_place(file, &local),
            Some((None, Some(_), Some(from), _, Some(there))) if from == file && there == name => return self.beside(file, name),
            Some((None, Some(spec), from, other, Some(there))) => return self.brought(file, &spec, from, other.as_deref(), &there),
            _ => {}
        }
        if let Some(own) = self.own_place(file, name)? {
            return Ok(Some(own));
        }
        if !name.starts_with('_') {
            let stars: Vec<Row> = self.db.prepare_cached(ROW)?.query_map(params![file, "*"], read)?.collect::<Result<_, _>>()?;
            for (_, spec, from, ..) in stars {
                let found = match (from, spec) {
                    (Some(from), _) => self.place(from, name)?,
                    (None, Some(spec)) => self.outer(&spec, name)?,
                    _ => None,
                };
                if found.as_ref().is_some_and(|found| !matches!(found, Place::Outside)) {
                    return Ok(found);
                }
            }
        }
        Ok(self.file(file)?.set.get(name).map(|set| Place::Set(file, set.clone().into())))
    }

    /// What the file defines under a name. A class or function says what the name is, even one a function that declares it global defines.
    fn own_place(&mut self, id: i64, name: &str) -> Read<Option<Place>> {
        let defs = self.inside(id, None, name)?;
        let file = self.file(id)?;
        if !defs.iter().any(|&def| file.defs[def as usize].says()) {
            let late: Vec<_> = file.set.get(name).into_iter().flatten().filter(|(_, value)| value.starts_with('@')).cloned().collect();
            if !late.is_empty() {
                return Ok(Some(Place::Set(id, late.into())));
            }
        }
        Ok((!defs.is_empty()).then(|| Place::Defs(id, defs.into())))
    }

    /// What `from spec import name` brings, `spec` leading to a file, a folder or outside the repository.
    fn brought(&mut self, by: i64, spec: &str, file: Option<i64>, folder: Option<&str>, name: &str) -> Read<Option<Place>> {
        const OUTSIDE: &str = "SELECT EXISTS (SELECT 1 FROM import WHERE file = ?1 AND +spec = ?2 AND target IS NULL AND def_file IS NULL AND def_name IS NOT NULL)";
        match (file, folder) {
            (Some(file), _) if name == "*" || name.is_empty() => Ok(Some(Place::Module(file))),
            (Some(file), _) => match self.place(file, name)? {
                Some(Place::Outside) => Ok(self.beside(file, name)?.or(Some(Place::Outside))),
                Some(found) => Ok(Some(found)),
                None => self.beside(file, name),
            },
            (None, Some(folder)) if name == "*" || name.is_empty() => Ok(Some(Place::Space(folder.into()))),
            (None, Some(folder)) => self.below(folder, name),
            (None, None) => match self.outer(spec, name)? {
                None if self.db.prepare_cached(OUTSIDE)?.query_row(params![by, spec], |row| row.get(0))? => Ok(Some(Place::Outside)),
                found => Ok(found),
            },
        }
    }

    /// Module `name` in the folder of package file `file`.
    fn beside(&mut self, file: i64, name: &str) -> Read<Option<Place>> {
        let path: Option<String> = self.db.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([file], |row| row.get(0)).optional()?;
        let Some((path, lang)) = path.and_then(|path| lang::of(&path).map(|lang| (path, lang))) else { return Ok(None) };
        Ok(index::package_member(self.db, lang, &path, name)?.map(|(file, _)| Place::Module(file)))
    }

    fn below(&mut self, folder: &str, name: &str) -> Read<Option<Place>> {
        Ok(index::submodule(self.db, folder, name)?.map(|(file, _)| Place::Module(file)))
    }

    /// The value of a name of the file.
    fn global(&mut self, file: i64, name: &str) -> Read<Ty> {
        match self.place(file, name)? {
            Some(Place::Defs(there, defs)) if there == file => return self.symbol(file, &defs),
            Some(place) => return self.placed(&place),
            None => {}
        }
        match library().get("builtins") {
            Some(&(builtins, _)) if builtins != file => match self.place(builtins, name)? {
                Some(place) => self.placed(&place),
                None => Ok(Ty::Unknown),
            },
            _ => Ok(Ty::Unknown),
        }
    }

    fn placed(&mut self, place: &Place) -> Read<Ty> {
        match place {
            Place::Defs(file, defs) => self.exported(*file, defs),
            Place::Set(file, set) => {
                let mut every = Vec::new();
                for (def, value) in set.iter() {
                    let at = self.at(*file, *def)?;
                    every.push(self.any_of(&[value], &at)?);
                }
                Ok(union(every))
            }
            Place::Module(file) => Ok(Ty::Module(*file)),
            Place::Space(folder) => Ok(Ty::Space(folder.clone())),
            Place::Outside => Ok(Ty::Unknown),
        }
    }

    /// A class of `LIBRARY`.
    fn listed(&mut self, module: &str, name: &str) -> Read<Option<Class>> {
        let Some(&(file, _)) = library().get(module) else { return Ok(None) };
        Ok(self.inside(file, None, name)?.last().map(|&def| (file, def)))
    }

    /// An instance of a builtin class.
    fn builtin(&mut self, name: &str, args: Vec<Ty>) -> Read<Ty> {
        Ok(self.listed("builtins", name)?.map_or(Ty::Unknown, |class| Ty::Inst(class, args.into())))
    }

    fn typing(&mut self, name: &str, args: Vec<Ty>) -> Read<Ty> {
        Ok(self.listed("typing", name)?.map_or(Ty::Unknown, |class| Ty::Inst(class, args.into())))
    }

    fn is_listed(&mut self, class: Class, module: &str, name: &str) -> Read<bool> {
        Ok(class.0 < 0 && self.listed(module, name)? == Some(class))
    }

    fn name(&mut self, class: Class) -> Read<Name> {
        Ok(self.file(class.0)?.defs[class.1 as usize].name.clone())
    }

    fn is_overload(&mut self, file: i64, def: u32) -> Read<bool> {
        Ok(self.signature(file, def)?.decorators.iter().any(|decorator| decorator.rsplit('.').next() == Some("overload")))
    }

    /// The value of a name with these definitions: the last class or function, or else the variable.
    fn symbol(&mut self, id: i64, defs: &[u32]) -> Read<Ty> {
        // The last that says its type counts, or else every value.
        if let Some(def) = self.saying(id, defs)? {
            return self.defined(id, def);
        }
        let every: Vec<Ty> = defs.iter().map(|&def| self.defined(id, def)).collect::<Read<_>>()?;
        Ok(if every.is_empty() { Ty::Unknown } else { union(every) })
    }

    /// The last definition that says its type, one outside an `except` first.
    fn saying(&mut self, id: i64, defs: &[u32]) -> Read<Option<u32>> {
        let file = self.file(id)?;
        let mut found = None;
        for &def in defs.iter().rev() {
            if file.defs[def as usize].says() {
                if !file.defs[def as usize].flagged('h') {
                    return Ok(Some(def));
                }
                found = found.or(Some(def));
            }
        }
        Ok(found)
    }

    /// What another file sees of a name: the last value it is given.
    fn exported(&mut self, id: i64, defs: &[u32]) -> Read<Ty> {
        if let Some(def) = self.saying(id, defs)? {
            return self.defined(id, def);
        }
        self.last(id, defs)?.map_or(Ok(Ty::Unknown), |def| self.defined(id, def))
    }

    /// The definition other files see: the last one, if possible not of an `except`.
    fn last(&mut self, id: i64, defs: &[u32]) -> Read<Option<u32>> {
        let file = self.file(id)?;
        Ok(defs.iter().rev().find(|&&def| !file.defs[def as usize].flagged('h')).or(defs.last()).copied())
    }

    /// The value of a definition after its decorators.
    fn defined(&mut self, file: i64, def: u32) -> Read<Ty> {
        match self.file(file)?.defs[def as usize].kind {
            'C' => Ok(Ty::Type(Ty::Inst((file, def), none()).into())),
            'F' => self.keep(Key::Def(file, def), |this| this.decorated(file, def)),
            _ => self.keep(Key::Def(file, def), |this| this.variable(file, def)),
        }
    }

    fn signature(&mut self, file: i64, def: u32) -> Read<Rc<Signature>> {
        if let Some(known) = self.signatures.get(&(file, def)) {
            return Ok(known.clone());
        }
        let written = self.file(file)?.defs[def as usize].written.clone();
        let pieces = split(&written, ';');
        let piece = |at: usize| pieces.get(at).copied().unwrap_or("");
        let (mut params, mut named) = (Vec::new(), false);
        for one in list(piece(3)) {
            match one {
                "*" => named = true,
                "/" => {}
                _ => {
                    let stars = one.len() - one.trim_start_matches('*').len();
                    let end = stars + word(&one[stars..]);
                    let rest = &one[end..];
                    let value = split(rest, '=');
                    params.push(Param {
                        name: one[stars..end].into(),
                        stars: stars as u8,
                        of: value[0].strip_prefix(':').map(Name::from),
                        value: (value.len() > 1).then(|| rest[value[0].len() + 1..].into()),
                        named,
                    });
                    named |= stars == 1;
                }
            }
        }
        let signature = Rc::new(Signature {
            flags: piece(1).into(),
            params,
            returned: piece(4).into(),
            decorators: list(piece(5)).into_iter().map(Name::from).collect(),
            returns: list(piece(6)).into_iter().map(Name::from).collect(),
            yields: list(piece(7)).into_iter().map(Name::from).collect(),
            calls: pieces.get(9..).unwrap_or_default().iter().copied().map(Name::from).collect(),
        });
        self.signatures.insert((file, def), signature.clone());
        Ok(signature)
    }

    fn at(&mut self, file: i64, def: u32) -> Read<At> {
        Ok(At { file, owner: Some(def), calls: self.signature(file, def)?.calls.clone(), given: None })
    }

    /// Reads a value once. `make` reads it.
    fn keep(&mut self, key: Key, make: impl Fn(&mut Self) -> Read<Ty>) -> Read<Ty> {
        if let Some(kept) = self.kept.get(&key) {
            if kept.around.as_ref().is_none_or(|around| !self.open.iter().any(|open| around.contains(open))) {
                return Ok(kept.ty.clone());
            }
        }
        if let Some(at) = self.open.iter().position(|open| *open == key) {
            self.lowest = self.lowest.min(at);
            return Ok(if self.blank.contains(&key) { Ty::Unknown } else { Ty::Never });
        }
        if let Some((ty, lowest)) = self.parts.get(&key) {
            self.lowest = self.lowest.min(*lowest);
            return Ok(ty.clone());
        }
        let at = self.open.len();
        if at >= DEEPEST {
            self.lowest = 0;
            return Ok(Ty::Unknown);
        }
        self.open.push(key.clone());
        let before = std::mem::replace(&mut self.lowest, usize::MAX);
        let mark = self.loops.len();
        let mut made = make(self);
        let mut since = self.since(mark, at);
        // What only leads back to itself is read again as if it were unknown there.
        if self.lowest == at && matches!(made, Ok(Ty::Never)) {
            self.blank.push(key.clone());
            made = make(self);
            self.blank.pop();
            since = self.since(mark, at);
        }
        self.open.pop();
        let lowest = std::mem::replace(&mut self.lowest, before);
        let ty = made?;
        if lowest >= at {
            self.loops.truncate(mark);
            self.kept.insert(key, Kept { ty: ty.clone(), around: (lowest == at || !since.is_empty()).then(|| since.into_iter().collect()) });
        } else {
            self.lowest = self.lowest.min(lowest);
            self.loops.push(key.clone());
            self.parts.insert(key, (ty.clone(), lowest));
        }
        Ok(ty)
    }

    /// What was read since `mark` on the way back to the value at `at`. It is read again when that value is known.
    fn since(&mut self, mark: usize, at: usize) -> Vec<Key> {
        let since: Vec<Key> = self.loops[mark..].to_vec();
        for key in &since {
            if self.parts.get(key).is_some_and(|(_, lowest)| *lowest >= at) {
                self.parts.remove(key);
            }
        }
        since
    }

    /// A function after its decorators, from the innermost out.
    fn decorated(&mut self, file: i64, def: u32) -> Read<Ty> {
        let of = self.file(file)?;
        let name = of.defs[def as usize].name.clone();
        let above = of.defs[def as usize].above;
        let mut overloads = Vec::new();
        for other in self.inside(file, above, &name)? {
            if other != def && of.defs[other as usize].kind == 'F' && self.is_overload(file, other)? {
                overloads.push(other);
            }
        }
        if self.is_overload(file, def)? {
            overloads.push(def);
        }
        let in_class = above.is_some_and(|above| of.defs[above as usize].kind == 'C');
        let kind = match &*name {
            "__new__" if in_class => 's',
            "__init_subclass__" | "__class_getitem__" if in_class => 'c',
            _ => 'f',
        };
        // Calls see the overloads, whatever the function they stand for is made into.
        let shown = overloads.first().copied().unwrap_or(def);
        let signature = self.signature(file, shown)?;
        let at = self.at(file, shown)?;
        let mut ty = Ty::Func(Func { file, def, overloads: overloads.into(), this: None, bound: false, filled: Vec::new(), kind }.into());
        for decorator in signature.decorators.iter().rev() {
            let by = self.value(decorator, &at)?;
            let next = self.decorate(&by, &ty)?;
            // One that does not say what it gives leaves the function as it is.
            if next != Ty::Never && !each(&next).contains(&Ty::Unknown) && !self.keeps(&by, &next)? {
                ty = next;
            }
        }
        Ok(ty)
    }

    /// Whether a decorator is taken to give the function back: it gives one that takes anything, or nothing about it is written and what it gives is not known in full.
    fn keeps(&mut self, by: &Ty, next: &Ty) -> Read<bool> {
        if let Ty::Func(func) = next {
            let signature = self.signature(func.file, func.def)?;
            if signature.returned.is_empty() && signature.params.iter().all(|param| param.stars > 0 && param.of.is_none()) {
                return Ok(true);
            }
        }
        let Ty::Func(func) = by else { return Ok(false) };
        let signature = self.signature(func.file, func.def)?;
        if !signature.returned.is_empty() || signature.params.iter().any(|param| param.of.is_some()) {
            return Ok(false);
        }
        if partly_unknown(next) {
            return Ok(true);
        }
        for part in each(next) {
            if let Ty::Func(func) = &part {
                if self.signature(func.file, func.def)?.params.iter().any(|param| param.of.is_none()) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn decorate(&mut self, by: &Ty, of: &Ty) -> Read<Ty> {
        match by {
            Ty::Setter(property) => return Ok(Ty::Property(property.clone())),
            Ty::Unknown | Ty::Never => return Ok(Ty::Unknown),
            _ => {}
        }
        let at = nowhere();
        self.call(by, &mut Given { at: &at, args: vec![plain(of.clone())] })
    }

    /// A top-level variable: its written type, or any value it is given.
    fn variable(&mut self, file: i64, def: u32) -> Read<Ty> {
        let of = self.file(file)?.defs[def as usize].written.clone();
        let pieces = split(&of, ';');
        let piece = |at: usize| pieces.get(at).copied().unwrap_or("");
        let at = At { file, owner: Some(def), calls: pieces.get(4..).unwrap_or_default().iter().copied().map(Name::from).collect(), given: None };
        let (written, values) = (piece(2), piece(3));
        if written == "_Form" {
            return Ok(Ty::Form(self.file(file)?.defs[def as usize].name.clone()));
        }
        if !written.is_empty() && values.is_empty() {
            return self.written(written, &at);
        }
        let of = self.any_of(&list(values), &at)?;
        let there = self.file(file)?;
        match there.set.get(&there.defs[def as usize].name).filter(|_| written.is_empty()) {
            Some(set) => {
                let set = self.placed(&Place::Set(file, set.clone().into()))?;
                Ok(if values.is_empty() { set } else { union([of, set]) })
            }
            None => Ok(of),
        }
    }

    /// Any of the values given to one variable. Literals count as their classes.
    fn any_of(&mut self, values: &[&str], at: &At) -> Read<Ty> {
        let mut every = Vec::new();
        for value in values {
            let of = self.value(value, at)?;
            every.push(self.wide(&of)?);
        }
        Ok(if every.is_empty() { Ty::Unknown } else { union(every) })
    }

    /// A literal as an instance of its class.
    fn wide(&mut self, of: &Ty) -> Read<Ty> {
        Ok(match of {
            Ty::Str(_) => self.builtin("str", Vec::new())?,
            Ty::Int(_) => self.builtin("int", Vec::new())?,
            Ty::Bool(_) => self.builtin("bool", Vec::new())?,
            Ty::Union(parts) => {
                let parts: Vec<Ty> = parts.iter().map(|part| self.wide(part)).collect::<Read<_>>()?;
                union(parts)
            }
            Ty::Tuple(parts) => Ty::Tuple(parts.iter().map(|part| self.wide(part)).collect::<Read<_>>()?),
            of => of.clone(),
        })
    }
}

/// `name[args]` as its two parts.
fn opened(text: &str) -> (&str, Option<&str>) {
    let (mut depth, mut quoted, mut last) = (0, false, None);
    for (at, c) in text.bytes().enumerate() {
        match c {
            b'"' => quoted = !quoted,
            _ if quoted => {}
            b'(' | b'[' | b'{' => {
                if depth == 0 {
                    last = Some(at).filter(|_| c == b'[');
                }
                depth += 1;
            }
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
    }
    match last {
        Some(at) if at > 0 && text.ends_with(']') => (&text[..at], Some(&text[at + 1..text.len() - 1])),
        _ => (text, None),
    }
}

/// `name=value` of a keyword argument or a class keyword.
fn keyword(text: &str) -> Option<(&str, &str)> {
    let end = word(text);
    let value = text[end..].strip_prefix('=')?;
    (end > 0).then_some((&text[..end], value))
}

fn given<'t>(text: &'t str, at: &'t At) -> Given<'t> {
    let args = list(text)
        .into_iter()
        .map(|one| {
            let stars = one.len() - one.trim_start_matches('*').len();
            match keyword(one) {
                Some((name, value)) => Arg { name: Some(name), stars: 0, text: value, ty: None },
                None => Arg { name: None, stars: stars as u8, text: &one[stars..], ty: None },
            }
        })
        .collect();
    Given { at, args }
}

/// The type parameters in a type, in the order they stand.
fn vars_of(of: &Ty, out: &mut Vec<Rc<Var>>) {
    match of {
        Ty::Var(var) if var.this.is_none() => {
            if !out.contains(var) {
                out.push(var.clone());
            }
        }
        Ty::Inst(_, args) | Ty::Tuple(args) | Ty::Union(args) | Ty::Both(args) => args.iter().for_each(|one| vars_of(one, out)),
        Ty::Type(inner) => vars_of(inner, out),
        Ty::Callable(params, returned) => {
            params.list.iter().flat_map(|list| list.iter()).for_each(|one| vars_of(one, out));
            if let Some(rest) = params.rest.as_ref().filter(|rest| !out.contains(rest)) {
                out.push(rest.clone());
            }
            vars_of(returned, out);
        }
        _ => {}
    }
}

// Written types.
impl Rules<'_> {
    /// The class around a definition, itself included.
    fn class_around(&mut self, file: i64, def: Option<u32>) -> Read<Option<u32>> {
        let file = self.file(file)?;
        let mut at = def;
        while let Some(def) = at {
            if file.defs[def as usize].kind == 'C' {
                return Ok(Some(def));
            }
            at = file.defs[def as usize].above;
        }
        Ok(None)
    }

    /// The type an annotation writes.
    fn written(&mut self, text: &str, at: &At) -> Read<Ty> {
        let owner = match (text.contains('#'), text.contains("Self")) {
            (true, _) => at.owner.map_or(0, |owner| owner + 1),
            (_, true) => self.class_around(at.file, at.owner)?.map_or(0, |class| class + 1),
            _ => 0,
        };
        self.keep(Key::Written(at.file, owner, text.into()), |this| this.typed(text, at))
    }

    fn typed(&mut self, text: &str, at: &At) -> Read<Ty> {
        let every = split(text, '|');
        if every.len() > 1 {
            let every: Vec<Ty> = every.into_iter().map(|one| self.typed(one, at)).collect::<Read<_>>()?;
            return Ok(union(every));
        }
        if let Some(inner) = enclosed(text, "!b") {
            if let ["|", one, other] = split(inner, ',')[..] {
                let (one, other) = (self.typed(one, at)?, self.typed(other, at)?);
                return Ok(union([one, other]));
            }
        }
        match text.as_bytes() {
            [] => return Ok(Ty::Unknown),
            [b'\'', b'e', ..] => return Ok(callable(None, Ty::Unknown)),
            [b'[', ..] => {
                let every: Vec<Ty> = list(&text[1..text.len() - 1]).into_iter().map(|one| self.typed(one, at)).collect::<Read<_>>()?;
                return Ok(callable(Some(every), Ty::Unknown));
            }
            [b'"', .., b'"'] if text.len() > 2 => {
                let inner: String = text[1..text.len() - 1].chars().filter(|c| *c != ' ').collect();
                return if inner.contains('"') { Ok(Ty::Unknown) } else { self.typed(&inner, at) };
            }
            b"None" => return Ok(Ty::None),
            _ => {}
        }
        let (head, args) = opened(text);
        let of = self.value(head, at)?;
        self.as_type(&of, args, at)
    }

    /// The type a value stands for in an annotation, with the type arguments written after it.
    fn as_type(&mut self, of: &Ty, args: Option<&str>, at: &At) -> Read<Ty> {
        let listed = |this: &mut Self| -> Read<Vec<Ty>> { args.map(list).unwrap_or_default().into_iter().map(|one| this.typed(one, at)).collect() };
        match of {
            Ty::Form(name) => self.special(&name.clone(), args, at),
            Ty::Type(inner) => match &**inner {
                Ty::Inst(class, known) if known.is_empty() => {
                    let class = *class;
                    if self.is_listed(class, "builtins", "type")? {
                        let of = listed(self)?.into_iter().next().unwrap_or(Ty::Unknown);
                        return Ok(Fill { vars: &[], this: None, open: true }.type_of(&of)).map(|of| if of == Ty::Unknown { Ty::Type(Ty::Unknown.into()) } else { of });
                    }
                    if self.is_listed(class, "builtins", "tuple")? {
                        return match args.map(list) {
                            None => self.builtin("tuple", vec![Ty::Unknown]),
                            Some(parts) if parts.last() == Some(&"'e") => {
                                let of = self.typed(parts[0], at)?;
                                self.builtin("tuple", vec![of])
                            }
                            Some(parts) if parts[..] == ["()"] => Ok(Ty::Tuple(none())),
                            Some(_) => Ok(Ty::Tuple(listed(self)?.into())),
                        };
                    }
                    Ok(Ty::Inst(class, listed(self)?.into()))
                }
                // A generic alias: its type parameters are given in the order they stand in it.
                inner => {
                    let mut vars = Vec::new();
                    vars_of(inner, &mut vars);
                    let args = listed(self)?;
                    let vars: Filled = vars.into_iter().enumerate().map(|(nth, var)| (var, args.get(nth).cloned().unwrap_or(Ty::Unknown))).collect();
                    Ok(Fill { vars: &vars, this: None, open: false }.of(inner))
                }
            },
            // An alias given one of several ways.
            Ty::Union(parts) => {
                let parts: Vec<Ty> = parts.iter().map(|part| self.as_type(part, args, at)).collect::<Read<_>>()?;
                Ok(union(parts))
            }
            Ty::Var(_) | Ty::None | Ty::Any => Ok(of.clone()),
            _ => Ok(Ty::Unknown),
        }
    }

    fn special(&mut self, name: &str, args: Option<&str>, at: &At) -> Read<Ty> {
        let parts = args.map(list).unwrap_or_default();
        let first = |this: &mut Self| parts.first().map_or(Ok(Ty::Unknown), |one| this.typed(one, at));
        Ok(match name {
            "Any" => Ty::Any,
            "Optional" => union([first(self)?, Ty::None]),
            "Union" => {
                let parts: Vec<Ty> = parts.iter().map(|one| self.typed(one, at)).collect::<Read<_>>()?;
                union(parts)
            }
            "Annotated" | "Final" | "ClassVar" | "Required" | "NotRequired" | "ReadOnly" | "InitVar" | "Unpack" => first(self)?,
            "NoReturn" | "Never" => Ty::Never,
            "TypeGuard" | "TypeIs" => self.builtin("bool", Vec::new())?,
            "LiteralString" => self.builtin("str", Vec::new())?,
            "Self" => match self.class_around(at.file, at.owner)? {
                Some(class) => self.itself((at.file, class)),
                None => Ty::Unknown,
            },
            "Literal" => {
                let parts: Vec<Ty> = parts.iter().map(|one| self.value(one, at)).collect::<Read<_>>()?;
                union(parts)
            }
            "Concatenate" => {
                let mut list: Vec<Ty> = parts.iter().map(|one| self.typed(one, at)).collect::<Read<_>>()?;
                let rest = match list.pop() {
                    Some(Ty::Var(rest)) => Some(rest),
                    _ => return Ok(callable(None, Ty::Unknown)),
                };
                Ty::Callable(Params { list: Some(list.into()), rest }.into(), Ty::Unknown.into())
            }
            "Callable" => {
                let returned = parts.get(1).map_or(Ok(Ty::Unknown), |one| self.typed(one, at))?;
                match first(self)? {
                    Ty::Callable(params, _) => Ty::Callable(params, returned.into()),
                    Ty::Var(rest) => Ty::Callable(Params { list: Some(none()), rest: Some(rest) }.into(), returned.into()),
                    _ => callable(None, returned),
                }
            }
            _ => Ty::Unknown,
        })
    }

    /// An instance of the class whose methods are read: whatever subclass it is of.
    fn itself(&self, class: Class) -> Ty {
        Ty::Var(Var { name: "Self".into(), file: class.0, bound: "".into(), unsaid: "".into(), this: Some(class) }.into())
    }

    /// What a type parameter is at least.
    fn bound(&mut self, var: &Var) -> Read<Ty> {
        if let Some(class) = var.this {
            let params = self.info(class)?.map_or(Vec::new(), |info| info.params.clone());
            return Ok(Ty::Inst(class, params.into_iter().map(Ty::Var).collect()));
        }
        if var.bound.is_empty() {
            return Ok(Ty::Unknown);
        }
        let at = At { file: var.file, owner: None, calls: Rc::from([]), given: None };
        let every: Vec<Ty> = list(&var.bound).into_iter().map(|one| self.written(one, &at)).collect::<Read<_>>()?;
        Ok(union(every))
    }

    fn unsaid(&mut self, var: &Var) -> Read<Ty> {
        if var.unsaid.is_empty() {
            return Ok(Ty::Unknown);
        }
        self.written(&var.unsaid, &At { file: var.file, owner: None, calls: Rc::from([]), given: None })
    }

    /// Type parameters with what stands for them.
    fn filled(&mut self, params: &[Rc<Var>], args: &[Ty]) -> Read<Filled> {
        params
            .iter()
            .enumerate()
            .map(|(nth, var)| {
                Ok((
                    var.clone(),
                    match args.get(nth) {
                        Some(of) => of.clone(),
                        None => self.unsaid(var)?,
                    },
                ))
            })
            .collect()
    }

    // Classes.

    fn info(&mut self, class: Class) -> Read<Option<Rc<Info>>> {
        if let Some(known) = self.infos.get(&class) {
            return Ok(known.clone());
        }
        // Only a class below itself asks for this (`order`).
        self.infos.insert(class, None);
        let info = Rc::new(self.read_class(class)?);
        self.infos.insert(class, Some(info.clone()));
        Ok(Some(info))
    }

    fn read_class(&mut self, class: Class) -> Read<Info> {
        let written = self.file(class.0)?.defs[class.1 as usize].written.clone();
        let pieces = split(&written, ';');
        let piece = |at: usize| pieces.get(at).copied().unwrap_or("");
        let at = At { file: class.0, owner: Some(class.1), calls: pieces.get(6..).unwrap_or_default().iter().copied().map(Name::from).collect(), given: None };
        let mut params: Vec<Rc<Var>> = Vec::new();
        for one in list(piece(2)) {
            if let Ty::Var(var) = self.value(one, &at)? {
                params.push(var);
            }
        }
        let (mut bases, mut meta): (Vec<Option<(Class, Rc<[Ty]>)>>, Option<Ty>) = (Vec::new(), None);
        let (mut within, mut protocol) = (Vec::new(), false);
        for one in list(piece(3)) {
            if let Some((name, value)) = keyword(one) {
                if name == "metaclass" {
                    meta = Some(self.value(value, &at)?);
                }
                continue;
            }
            let (head, args) = opened(one);
            let of = self.value(head, &at)?;
            if let Ty::Form(name) = &of {
                if matches!(&**name, "Generic" | "Protocol") {
                    protocol |= &**name == "Protocol";
                    for one in args.map(list).unwrap_or_default() {
                        if let Ty::Var(var) = self.typed(one, &at)? {
                            params.push(var);
                        }
                    }
                    continue;
                }
            }
            // As a written type, `type` would be any class.
            if let Ty::Type(inner) = &of {
                if let Ty::Inst(of, _) = &**inner {
                    if self.is_listed(*of, "builtins", "type")? {
                        bases.push(Some((*of, none())));
                        continue;
                    }
                }
            }
            match self.as_type(&of, args, &at)? {
                Ty::Inst(of, args) => {
                    args.iter().for_each(|one| vars_of(one, &mut within));
                    bases.push(Some((of, args)));
                }
                Ty::Tuple(args) => {
                    let tuple = self.builtin("tuple", vec![union(args.iter().cloned())])?;
                    if let Ty::Inst(of, args) = tuple {
                        bases.push(Some((of, args)));
                    }
                }
                _ => bases.push(None),
            }
        }
        if params.is_empty() {
            params = within;
        }
        let mut fields: HashMap<Name, Field> = HashMap::new();
        for one in list(piece(5)) {
            let own = one.starts_with('.');
            let one = one.trim_start_matches('.');
            let end = word(one);
            let field = fields.entry(one[..end].into()).or_default();
            let rest = &one[end..];
            let (declared, value) = match rest.strip_prefix(':') {
                Some(rest) => {
                    let of = split(rest, '=')[0];
                    (Some(of), rest[of.len()..].strip_prefix('='))
                }
                None => (None, rest.strip_prefix('=')),
            };
            match (declared, value) {
                (_, Some(value)) => field.values.push(value.into()),
                (Some(of), None) => field.declared = field.declared.take().or(Some(of.into())),
                _ => {}
            }
            field.shared |= !own;
        }
        // Parameters of `__init__` without written types stand for what each instance is made with.
        if params.is_empty() {
            if let [init] = self.inside(class.0, Some(class.1), "__init__")?[..] {
                let signature = self.signature(class.0, init)?;
                if signature.params.iter().all(|param| param.of.is_none()) {
                    let made = signature.params.iter().skip(1).filter(|param| param.stars == 0 && param.value.is_none());
                    params = made.map(|param| Var { name: format!("^{}", param.name).into(), file: class.0, bound: "".into(), unsaid: "".into(), this: None }.into()).collect();
                }
            }
        }
        self.direct.insert(class, bases.iter().flatten().map(|(of, _)| *of).collect());
        let order = self.order(class, &params, bases)?;
        if meta.is_none() {
            for (above, _) in order[1..].iter().flatten() {
                let above = *above;
                if let Some(known) = self.info(above)?.and_then(|info| info.meta.clone()) {
                    meta = Some(known);
                    break;
                }
            }
        }
        Ok(Info { params, order, fields, meta, protocol, calls: at.calls })
    }

    /// The order members are looked up in (C3): the next class is the first head no other list still has behind its head.
    fn order(&mut self, class: Class, params: &[Rc<Var>], bases: Vec<Option<(Class, Rc<[Ty]>)>>) -> Read<Vec<Option<(Class, Rc<[Ty]>)>>> {
        let mut order = vec![Some((class, params.iter().cloned().map(Ty::Var).collect()))];
        let mut lists: Vec<Vec<Option<(Class, Rc<[Ty]>)>>> = Vec::new();
        for base in &bases {
            lists.push(match base {
                Some((of, args)) => match self.info(*of)? {
                    Some(info) => {
                        let vars = self.filled(&info.params, args)?;
                        let fill = Fill { vars: &vars, this: None, open: false };
                        info.order.iter().map(|one| one.as_ref().map(|(of, args)| (*of, fill.list(args)))).collect()
                    }
                    None => vec![None],
                },
                None => vec![None],
            });
        }
        // Of a class below itself no ancestor is known, whichever class of the circle is asked for first.
        if lists.iter().any(|list| list.contains(&None)) && self.circular(class) {
            order.push(None);
            return Ok(order);
        }
        if let Some(object) = self.listed("builtins", "object")?.filter(|object| *object != class) {
            lists.push(vec![Some((object, none()))]);
        }
        lists.push(bases);
        loop {
            lists.retain(|list| !list.is_empty());
            if lists.is_empty() {
                return Ok(order);
            }
            let behind = |of: Class| lists.iter().any(|list| list[1..].iter().flatten().any(|(known, _)| *known == of));
            let next = lists.iter().position(|list| list[0].as_ref().is_none_or(|(of, _)| !behind(*of))).unwrap_or(0);
            match lists[next][0].clone() {
                Some((of, args)) => {
                    lists.iter_mut().for_each(|list| list.retain(|one| one.as_ref().is_none_or(|(known, _)| *known != of)));
                    order.push(Some((of, args)));
                }
                None => {
                    lists[next].remove(0);
                    // The same unknown ancestor stands in the list of the bases too.
                    if order.last() != Some(&None) {
                        order.push(None);
                    }
                }
            }
        }
    }

    fn circular(&self, class: Class) -> bool {
        let (mut seen, mut todo) = (HashSet::new(), vec![class]);
        while let Some(of) = todo.pop() {
            for &base in self.direct.get(&of).into_iter().flatten() {
                if base == class {
                    return true;
                }
                if seen.insert(base) {
                    todo.push(base);
                }
            }
        }
        false
    }

    /// Where `class` has member `name`, looked for after ancestor `after` if given.
    fn slot(&mut self, class: Class, name: &str, after: Option<Class>) -> Read<Slot> {
        if after.is_none() {
            if let Some(known) = self.slots.get(&class).and_then(|names| names.get(name)) {
                return Ok(known.clone());
            }
        }
        let Some(info) = self.info(class)? else { return Ok(Slot::Unknown) };
        let mut found = Slot::Absent;
        let mut passed = after.is_none();
        for one in &info.order {
            let Some((of, args)) = one else {
                if passed && matches!(found, Slot::Absent) {
                    found = Slot::Unknown;
                }
                if passed { break } else { continue }
            };
            if !passed {
                passed = after == Some(*of);
                continue;
            }
            let defs = self.inside(of.0, Some(of.1), name)?;
            let here = self.info(*of)?;
            let field = here.as_ref().and_then(|info| info.fields.get(name));
            let slot = |near| Slot::At { of: *of, args: args.clone(), defs: defs.clone().into(), near };
            // A written type or a definition says more than values given nearer.
            if !defs.is_empty() || field.is_some_and(|field| field.declared.is_some()) {
                found = slot(match found {
                    Slot::At { of, args, .. } => Some((of, args)),
                    _ => None,
                });
                break;
            }
            if field.is_some() && matches!(found, Slot::Absent) {
                found = slot(None);
            }
        }
        if after.is_none() {
            self.slots.entry(class).or_default().insert(name.into(), found.clone());
        }
        Ok(found)
    }

    /// Whether `class` is `of` or below it. None: an ancestor is unknown.
    fn below_class(&mut self, class: Class, of: Class) -> Read<Option<bool>> {
        let Some(info) = self.info(class)? else { return Ok(None) };
        if info.order.iter().flatten().any(|(known, _)| *known == of) {
            return Ok(Some(true));
        }
        Ok(if info.order.iter().any(Option::is_none) { None } else { Some(false) })
    }

    fn is_enum(&mut self, class: Class) -> Read<bool> {
        match self.listed("enum", "Enum")? {
            Some(of) => Ok(class != of && self.below_class(class, of)? == Some(true)),
            None => Ok(false),
        }
    }

    // Links.

    /// The definitions `name` called on `of` refers to.
    fn targets(&mut self, of: &Ty, name: &str, out: &mut Vec<i64>) -> Read<()> {
        match of {
            Ty::Union(parts) => {
                for part in parts.iter() {
                    self.targets(part, name, out)?;
                }
            }
            Ty::Both(parts) => {
                let before = out.len();
                for part in self.holder(parts, name)?.iter().chain(parts.iter()) {
                    self.targets(part, name, out)?;
                    if out.len() > before {
                        break;
                    }
                }
            }
            Ty::Inst(class, _) => drop(self.declared(*class, name, None, out)?),
            Ty::Var(var) => {
                let of = self.bound(var)?;
                self.targets(&of, name, out)?;
            }
            Ty::Type(inner) => match &**inner {
                Ty::Inst(class, _) => {
                    if !self.declared(*class, name, None, out)? {
                        let meta = self.info(*class)?.and_then(|info| info.meta.clone());
                        if let Some(Ty::Type(meta)) = meta {
                            self.targets(&meta, name, out)?;
                        }
                    }
                }
                Ty::Var(var) => {
                    let of = Ty::Type(self.bound(var)?.into());
                    self.targets(&of, name, out)?;
                }
                Ty::Union(parts) => {
                    for part in parts.iter() {
                        self.targets(&Ty::Type(part.clone().into()), name, out)?;
                    }
                }
                Ty::Both(parts) => {
                    let parts: Vec<Ty> = parts.iter().map(|part| Ty::Type(part.clone().into())).collect();
                    self.targets(&Ty::Both(parts.into()), name, out)?;
                }
                _ => {}
            },
            Ty::Super(class, after, _) => drop(self.declared(*class, name, Some(*after), out)?),
            Ty::Module(id) => {
                let file = self.file(*id)?;
                let mut defs = self.both(*id, None, name)?.0;
                // Definitions that say their type count, or else every value and import, and last those in branches type checkers skip.
                if defs.iter().any(|&def| file.defs[def as usize].says()) {
                    defs.retain(|&def| file.defs[def as usize].says());
                } else {
                    match self.place(*id, name)? {
                        Some(Place::Defs(there, others)) => {
                            let there = self.file(there)?;
                            out.extend(others.iter().map(|&def| there.defs[def as usize].id).filter(|id| *id > 0));
                        }
                        Some(Place::Set(there, set)) => {
                            self.set_targets(there, &set, name, out)?;
                            defs.clear();
                        }
                        _ => {}
                    }
                }
                out.extend(defs.iter().map(|&def| file.defs[def as usize].id).filter(|id| *id > 0));
            }
            _ => {}
        }
        Ok(())
    }

    /// Adds the definitions of member `name`. Returns whether the member is written anywhere, as a definition or with a type.
    fn declared(&mut self, class: Class, name: &str, after: Option<Class>, out: &mut Vec<i64>) -> Read<bool> {
        let Some(info) = self.info(class)? else { return Ok(false) };
        // `super()` right before an ancestor nothing is known of can mean a member of that one.
        if after.is_some_and(|after| info.order.iter().skip_while(|one| one.as_ref().is_none_or(|(of, _)| *of != after)).nth(1).is_some_and(Option::is_none)) {
            return Ok(false);
        }
        for skipped in [false, true] {
            let mut passed = after.is_none();
            for (of, _) in info.order.iter().flatten() {
                if !passed {
                    passed = after == Some(*of);
                    continue;
                }
                let both = self.both(of.0, Some(of.1), name)?;
                let defs = if skipped { both.1 } else { both.0 };
                if !defs.is_empty() {
                    let file = self.file(of.0)?;
                    out.extend(defs.iter().map(|&def| file.defs[def as usize].id).filter(|id| *id > 0));
                    return Ok(true);
                }
                if self.info(*of)?.is_some_and(|info| info.fields.get(name).is_some_and(|field| field.declared.is_some())) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// The part of an intersection that has the member a class below all of them inherits: the first with it, unless a later one has it from a class further down.
    fn holder(&mut self, parts: &[Ty], name: &str) -> Read<Option<Ty>> {
        let mut found: Option<(&Ty, Class)> = None;
        for part in parts {
            let of = if let Ty::Type(inner) = part { inner } else { part };
            let Ty::Inst(class, _) = of else { continue };
            let Slot::At { of, .. } = self.slot(*class, name, None)? else { continue };
            if match found {
                Some((_, known)) => of != known && self.below_class(of, known)? == Some(true),
                None => true,
            } {
                found = Some((part, of));
            }
        }
        Ok(found.map(|(part, _)| part.clone()))
    }

    /// The definitions a call of plain name `name` refers to, written as `of`.
    fn named_targets(&mut self, of: &str, name: &str, at: &At, out: &mut Vec<i64>) -> Read<()> {
        // Bound in several ways: each that is a definition or an import. What another value stands for is not what the name refers to.
        if let Some(parts) = of.strip_prefix("!u(").and_then(|rest| rest.strip_suffix(')')) {
            for part in split(parts, ',').into_iter().filter(|part| part.starts_with(['@', '&'])) {
                self.named_targets(part, name, at, out)?;
            }
            return Ok(());
        }
        // A name that was checked (`if callable(f): f()`) is the same name.
        if let Some(checked) = of.strip_prefix("!n(").or_else(|| of.strip_prefix("!p(")) {
            return split(checked, ',').get(1).map_or(Ok(()), |of| self.named_targets(of, name, at, out));
        }
        // `x = f; x()` calls f, but x does not refer to it.
        let own = |tag: &str, name: &str| tag.split('~').next() == Some(name);
        let import = of.strip_prefix('&').and_then(|of| of.split_once(':'));
        let found = match of.as_bytes() {
            [b'@', ..] if own(&of[1..], name) => self.tagged(at.file, &of[1..])?.map(|def| Place::Defs(at.file, [def].into())),
            [b'&', ..] => match import {
                Some((spec, name)) => self.local_import(at.file, spec, name)?,
                None => None,
            },
            [first, ..] if first.is_ascii_alphabetic() || *first == b'_' => match self.place(at.file, of)? {
                // An import of what is not here leaves what the file has for it.
                None | Some(Place::Outside) => Some(Place::Defs(at.file, self.inside(at.file, None, of)?.into())),
                found => found,
            },
            _ => None,
        };
        match found {
            Some(Place::Defs(file, defs)) => {
                let last = if import.is_some() { self.last(file, &defs)? } else { None };
                let file = self.file(file)?;
                out.extend(defs.iter().filter(|&&def| last.is_none_or(|last| last == def)).map(|&def| file.defs[def as usize].id).filter(|id| *id > 0));
            }
            Some(Place::Set(file, set)) => self.set_targets(file, &set, import.map_or(name, |(_, name)| name), out)?,
            _ => {}
        }
        Ok(())
    }

    /// The definitions functions of a file give a name they declare global.
    fn set_targets(&mut self, file: i64, set: &[(u32, Name)], name: &str, out: &mut Vec<i64>) -> Read<()> {
        for tag in set.iter().filter_map(|(_, value)| value.strip_prefix('@')).filter(|tag| tag.split('~').next() == Some(name)) {
            let def = self.tagged(file, tag)?;
            out.extend(def.map(|def| self.file(file).map(|file| file.defs[def as usize].id)).transpose()?);
        }
        Ok(())
    }

    /// Class or function `name~2` of a file.
    fn tagged(&mut self, file: i64, tag: &str) -> Read<Option<u32>> {
        let (name, nth) = tag.split_once('~').map_or((tag, 1), |(name, nth)| (name, nth.parse().unwrap_or(1)));
        Ok(self.file(file)?.named.get(name).and_then(|defs| defs.get(nth - 1)).copied())
    }

    /// What an import inside a function brings.
    fn local_import(&mut self, file: i64, spec: &str, name: &str) -> Read<Option<Place>> {
        if file < 0 {
            return self.outer(spec, name);
        }
        let row: Option<(Option<i64>, Option<String>)> =
            // The `+` keeps SQLite from preparing this again for every value, to see whether the index of empty specs fits.
            self.db.prepare_cached("SELECT target, other FROM import WHERE file = ?1 AND +spec = ?2 AND name = ?3")?.query_row(params![file, spec, name], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
        match row {
            Some((target, other)) => self.brought(file, spec, target, other.as_deref(), name),
            None => self.outer(spec, name),
        }
    }
}

/// What a call of an overloaded function comes to.
enum Picked {
    No,
    One(u32),
    /// Several could be meant, and each gives this.
    Of(Ty),
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Fit {
    No,
    Maybe,
    Yes,
}

/// The method an operator calls, without the underscores.
fn method_of(op: &str) -> Option<&'static str> {
    Some(match op {
        "+" => "add",
        "-" => "sub",
        "*" => "mul",
        "/" => "truediv",
        "//" => "floordiv",
        "%" => "mod",
        "**" => "pow",
        "@" => "matmul",
        "&" => "and",
        "|" => "or",
        "^" => "xor",
        "<<" => "lshift",
        ">>" => "rshift",
        "==" => "eq",
        "!=" => "ne",
        "<" => "lt",
        "<=" => "le",
        ">" => "gt",
        ">=" => "ge",
        _ => return None,
    })
}

// Values.
impl Rules<'_> {
    /// The type of a value.
    fn value(&mut self, text: &str, at: &At) -> Read<Ty> {
        self.steps += 1;
        if self.steps > MOST {
            self.lowest = 0;
            return Ok(Ty::Unknown);
        }
        let (mut of, mut rest) = self.first(text, at)?;
        while let Some(next) = rest.bytes().next() {
            let end = match next {
                b'.' => {
                    let end = 1 + word(&rest[1..]);
                    of = self.member(&of, &rest[1..end])?;
                    end
                }
                b'[' => {
                    let end = group(rest);
                    of = self.subscript(&of, &rest[1..end - 1], at)?;
                    end
                }
                b'(' => {
                    let end = group(rest);
                    of = self.call(&of, &mut given(&rest[1..end - 1], at))?;
                    end
                }
                _ => return Ok(Ty::Unknown),
            };
            rest = &rest[end..];
        }
        Ok(of)
    }

    /// The value a text starts with, and what follows it.
    fn first<'t>(&mut self, text: &'t str, at: &At) -> Read<(Ty, &'t str)> {
        let Some(head) = text.bytes().next() else { return Ok((Ty::Unknown, "")) };
        let tagged = |text: &str| {
            let end = word(text);
            end + if text[end..].starts_with('~') { 1 + word(&text[end + 1..]) } else { 0 }
        };
        Ok(match head {
            b'\'' => {
                let of = match text.as_bytes().get(1) {
                    Some(b'n') => Ty::None,
                    Some(b't') => Ty::Bool(true),
                    Some(b'f') => Ty::Bool(false),
                    Some(b'o') => self.builtin("bool", Vec::new())?,
                    Some(b'i') => self.builtin("int", Vec::new())?,
                    Some(b'd') => self.builtin("float", Vec::new())?,
                    Some(b'j') => self.builtin("complex", Vec::new())?,
                    Some(b's') => self.builtin("str", Vec::new())?,
                    Some(b'b') => self.builtin("bytes", Vec::new())?,
                    Some(b':') => self.builtin("slice", Vec::new())?,
                    _ => Ty::Unknown,
                };
                (of, text.get(2..).unwrap_or(""))
            }
            b'"' => {
                let end = text[1..].find('"').map_or(text.len(), |end| end + 2);
                (Ty::Str(text[1..end - 1].into()), &text[end..])
            }
            b'0'..=b'9' | b'-' => {
                let end = 1 + text[1..].find(|c: char| !c.is_ascii_digit()).unwrap_or(text.len() - 1);
                (text[..end].parse().map_or(Ty::Unknown, Ty::Int), &text[end..])
            }
            b'(' | b'[' | b'{' => {
                let end = group(text);
                (self.display(head, &text[1..end - 1], at)?, &text[end..])
            }
            b'#' => {
                let end = 1 + word(&text[1..]);
                let number = text[1..end].parse().unwrap_or(u32::MAX);
                (self.numbered(number, at)?, &text[end..])
            }
            b'$' | b'%' => {
                let end = 1 + tagged(&text[1..]);
                let of = self.tagged(at.file, &text[1..end])?.map_or(Ty::Unknown, |class| self.itself((at.file, class)));
                (if head == b'%' { Ty::Type(of.into()) } else { of }, &text[end..])
            }
            b'@' => {
                let end = 1 + tagged(&text[1..]);
                let of = self.tagged(at.file, &text[1..end])?;
                (of.map_or(Ok(Ty::Unknown), |def| self.defined(at.file, def))?, &text[end..])
            }
            b'^' => {
                let Some(slash) = text.find('/') else { return Ok((Ty::Unknown, "")) };
                let end = slash + 1 + word(&text[slash + 1..]);
                (self.parameter(&text[1..slash], &text[slash + 1..end], at)?, &text[end..])
            }
            b'&' => {
                let Some(colon) = text.find(':') else { return Ok((Ty::Unknown, "")) };
                let end = colon + 1 + if text[colon + 1..].starts_with('*') { 1 } else { word(&text[colon + 1..]) };
                if let Some((place, used)) = self.whole(at.file, &text[1..colon], &text[end..])?.filter(|_| text[colon + 1..].starts_with('*')) {
                    return Ok((self.placed(&place)?, &text[end + used..]));
                }
                let place = self.local_import(at.file, &text[1..colon], &text[colon + 1..end])?;
                (place.map_or(Ok(Ty::Unknown), |place| self.placed(&place))?, &text[end..])
            }
            b'!' => {
                let Some(open) = text.find('(') else { return Ok((Ty::Unknown, "")) };
                let end = open + group(&text[open..]);
                (self.operation(&text[1..open], &text[open + 1..end - 1], at)?, &text[end..])
            }
            _ => {
                let end = word(text);
                if end == 0 {
                    return Ok((Ty::Unknown, text.get(1..).unwrap_or("")));
                }
                if let Some((place, used)) = self.whole(at.file, &text[..end], &text[end..])? {
                    return Ok((self.placed(&place)?, &text[end + used..]));
                }
                (self.global(at.file, &text[..end])?, &text[end..])
            }
        })
    }

    /// `import a.b` makes a.b a module by its whole name: the longest such name `first` with `rest` starts with, and how much of `rest` that takes.
    fn whole(&mut self, file: i64, first: &str, rest: &str) -> Read<Option<(Place, usize)>> {
        if !rest.starts_with('.') {
            return Ok(None);
        }
        let every = self.dotted(file)?;
        let named = every.iter().filter_map(|(name, place)| {
            let more = name.strip_prefix(first).filter(|more| more.starts_with('.'))?;
            rest.strip_prefix(more).filter(|rest| word(rest) == 0).map(|_| (place, more.len()))
        });
        Ok(named.max_by_key(|(_, used)| *used).map(|(place, used)| (place.clone(), used)))
    }

    fn dotted(&mut self, file: i64) -> Read<Rc<[(Name, Place)]>> {
        if let Some(known) = self.dotted.get(&file) {
            return Ok(known.clone());
        }
        let mut out: Vec<(Name, Place)> = Vec::new();
        if file < 0 {
            for (spec, _, local, _) in library_read(file).imports.iter().filter(|(_, name, local, _)| name == "*" && local.contains('.')) {
                out.extend(self.outer(spec, "*")?.map(|place| (local.as_str().into(), place)));
            }
        } else {
            type Row = (String, String, Option<i64>, Option<String>);
            let rows: Vec<Row> = self
                .db
                .prepare_cached("SELECT local, spec, target, other FROM import WHERE file = ?1 AND name = '*' AND instr(local, '.') > 0")?
                .query_map([file], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
                .collect::<Result<_, _>>()?;
            for (local, spec, target, other) in rows {
                out.extend(self.brought(file, &spec, target, other.as_deref(), "*")?.map(|place| (local.into(), place)));
            }
        }
        let out: Rc<[(Name, Place)]> = out.into();
        self.dotted.insert(file, out.clone());
        Ok(out)
    }

    /// Call `#number`.
    fn numbered(&mut self, number: u32, at: &At) -> Read<Ty> {
        let Some(text) = at.calls.get(number as usize).cloned() else { return Ok(Ty::Unknown) };
        let make = |this: &mut Self| {
            let (of, args) = halves(&text);
            let of = this.value(of, at)?;
            this.call(&of, &mut given(args, at))
        };
        let Some(site) = &at.given else {
            return self.keep(Key::Call(at.file, at.owner.map_or(0, |owner| owner + 1), number), make);
        };
        if let Some(known) = site.known.borrow().get(&number) {
            return Ok(known.clone());
        }
        site.known.borrow_mut().insert(number, Ty::Never);
        let of = make(self)?;
        site.known.borrow_mut().insert(number, of.clone());
        Ok(of)
    }

    /// A tuple, list, set or dict written out.
    fn display(&mut self, open: u8, inner: &str, at: &At) -> Read<Ty> {
        if open == b'(' {
            let mut every = Vec::new();
            let mut known = true;
            for one in list(inner) {
                match one.strip_prefix('*') {
                    Some(more) => match self.value(more, at)? {
                        Ty::Tuple(parts) => every.extend(parts.iter().cloned()),
                        of => {
                            known = false;
                            every.push(self.element(&of, false)?);
                        }
                    },
                    None => every.push(self.value(one, at)?),
                }
            }
            return if known { Ok(Ty::Tuple(every.into())) } else { self.builtin("tuple", vec![union(every)]) };
        }
        if let Some(pair) = inner.strip_prefix(':') {
            let mut args = Vec::new();
            for one in list(pair) {
                args.push(self.contained(one, at)?);
            }
            return self.builtin("dict", if args.is_empty() { vec![Ty::Unknown, Ty::Unknown] } else { args });
        }
        let of = self.contained(inner, at)?;
        self.builtin(if open == b'[' { "list" } else { "set" }, vec![of])
    }

    /// The one type the elements written in a container have. Type checkers do not say more of elements that differ.
    fn contained(&mut self, text: &str, at: &At) -> Read<Ty> {
        let every = enclosed(text, "!j").map_or_else(|| vec![text], list);
        let mut one: Option<Ty> = None;
        for text in every {
            let of = match text.strip_prefix('*') {
                Some(more) => {
                    let more = self.value(more, at)?;
                    self.element(&more, false)?
                }
                None => self.value(text, at)?,
            };
            let of = self.wide(&of)?;
            match &one {
                Some(known) if *known != of => return Ok(Ty::Unknown),
                _ => one = Some(of),
            }
        }
        Ok(one.unwrap_or(Ty::Unknown))
    }

    fn operation(&mut self, name: &str, inner: &str, at: &At) -> Read<Ty> {
        let parts = list(inner);
        let part = |nth: usize| parts.get(nth).copied().unwrap_or("");
        match name {
            "u" | "j" => {
                let every: Vec<Ty> = parts.iter().map(|one| self.value(one, at)).collect::<Read<_>>()?;
                Ok(union(every))
            }
            "e" | "E" => {
                let of = self.value(inner, at)?;
                self.element(&of, name == "E")
            }
            "g" => {
                let of = self.value(inner, at)?;
                self.typing("Generator", vec![of, Ty::None, Ty::None])
            }
            "w" => {
                let of = self.value(inner, at)?;
                self.awaited(&of)
            }
            "c" | "C" => {
                let of = self.value(inner, at)?;
                let mut every = Vec::new();
                for part in each(&of) {
                    let of = self.called(&part, if name == "c" { "__enter__" } else { "__aenter__" }, Vec::new())?.unwrap_or(Ty::Unknown);
                    every.push(if name == "c" { of } else { self.awaited(&of)? });
                }
                Ok(union(every))
            }
            "x" => {
                let of = self.value(inner, at)?;
                let mut every = Vec::new();
                for part in each(&of) {
                    match part {
                        Ty::Tuple(parts) => every.extend(parts.iter().map(instance)),
                        part => every.push(instance(&part)),
                    }
                }
                Ok(union(every))
            }
            "v" => {
                let of = self.value(part(1), at)?;
                self.unpacked(part(0), &of)
            }
            "b" => self.binary(part(0), part(1), part(2), at),
            "o" => {
                let of = self.value(part(1), at)?;
                if let (Ty::Int(known), "-") = (&of, part(0)) {
                    return Ok(Ty::Int(-known));
                }
                let method = match part(0) {
                    "-" => "__neg__",
                    "+" => "__pos__",
                    _ => "__invert__",
                };
                self.each_called(&of, method)
            }
            "a" => {
                let of = self.value(part(1), at)?;
                let display = part(1).starts_with(['[', '{']);
                let any = matches!(of, Ty::Inst(..) | Ty::Union(_)) && holds(&of, &Ty::Any);
                if display || any || partly_unknown(&of) || of == Ty::Never {
                    let declared = self.value(part(0), at)?;
                    if declared == Ty::Unknown || !partly_unknown(&of) && (partly_unknown(&declared) || !display && holds(&declared, &Ty::Any)) {
                        return Ok(of);
                    }
                    // Where only its arguments are unknown, it is one of the declared types it fits.
                    let mut every = Vec::new();
                    for one in each(&of) {
                        let Ty::Inst(class, _) = one else { return Ok(declared) };
                        for to in each(&declared) {
                            if self.fits(&to, &one, 0)? != Fit::No {
                                every.push(match to {
                                    Ty::Inst(above, _) if above != class && self.below_class(class, above)? == Some(true) => self.narrower(&to, class, above)?,
                                    to => to,
                                });
                            }
                        }
                    }
                    return Ok(if every.is_empty() { declared } else { union(every) });
                }
                // What does not fit the declared type is taken as that type.
                let mut every = Vec::new();
                let mut declared = None;
                for part in each(&of) {
                    let to = match &declared {
                        Some(to) => to,
                        None => declared.insert(self.value(split(inner, ',')[0], at)?),
                    };
                    every.push(if !matches!(to, Ty::Unknown | Ty::Any) && matches!(part, Ty::Any) || self.fits(&to.clone(), &part, 0)? == Fit::No { to.clone() } else { part });
                }
                Ok(union(every))
            }
            "t" => self.written(inner, at),
            "n" => {
                let of = self.value(part(1), at)?;
                self.narrowed(part(0), &of, part(2), at)
            }
            // After both ways of a check: what is known, and what the check adds to it.
            "p" => {
                let of = self.value(part(1), at)?;
                let checked = self.narrowed(part(0), &of, part(2), at)?;
                Ok(union([checked, of]))
            }
            "l" => {
                let (count, text) = inner.split_once(',').unwrap_or(("0", inner));
                Ok(Ty::Lambda(Lambda { count: count.parse().unwrap_or(0), text: text.into(), at: at.clone() }.into()))
            }
            "h" => self.handed(at, part(0), part(1), part(2).parse().unwrap_or(0)),
            "s" => Ok(self.tagged(at.file, part(0))?.map_or(Ty::Unknown, |class| Ty::Super((at.file, class), (at.file, class), part(1) == "i"))),
            "S" => {
                let (after, this) = (self.value(part(0), at)?, self.value(part(1), at)?);
                let class = |of: &Ty| match of {
                    Ty::Inst(class, _) => Some(*class),
                    Ty::Var(var) => var.this,
                    _ => None,
                };
                let (of, instance) = match &this {
                    Ty::Type(inner) => (class(inner), false),
                    this => (class(this), true),
                };
                let Some(after) = (if let Ty::Type(inner) = &after { class(inner) } else { None }) else { return Ok(Ty::Unknown) };
                let known = of.map(|of| self.below_class(of, after)).transpose()?.flatten() == Some(true);
                Ok(Ty::Super(of.filter(|_| known).unwrap_or(after), after, instance))
            }
            "T" => {
                let (name, bound) = inner.split_once(',').unwrap_or((inner, ""));
                let bound = bound.strip_prefix('(').and_then(|bound| bound.strip_suffix(')')).unwrap_or(bound);
                Ok(Ty::Var(Var { name: name.into(), file: at.file, bound: bound.into(), unsaid: "".into(), this: None }.into()))
            }
            _ => Ok(Ty::Unknown),
        }
    }

    /// Parameter `name` of the function `owner` names, as its body sees it.
    fn parameter(&mut self, owner: &str, name: &str, at: &At) -> Read<Ty> {
        let def = if owner.is_empty() {
            at.owner
        } else if let Some(method) = owner.strip_prefix('.') {
            let (method, nth) = method.split_once('~').map_or((method, 1), |(method, nth)| (method, nth.parse().unwrap_or(1)));
            let file = self.file(at.file)?;
            file.inside.get(&at.owner.map_or(0, |class| class + 1)).and_then(|names| names.get(method)).and_then(|defs| defs.get(nth - 1)).copied()
        } else {
            self.tagged(at.file, owner)?
        };
        let Some(def) = def else { return Ok(Ty::Unknown) };
        if let Some(site) = at.given.as_ref().filter(|_| at.owner == Some(def)) {
            if let Some((_, known)) = site.names.iter().find(|(known, _)| **known == *name) {
                return Ok(known.clone());
            }
        }
        if self.file(at.file)?.defs[def as usize].kind != 'F' {
            return Ok(Ty::Unknown);
        }
        let signature = self.signature(at.file, def)?;
        let Some(nth) = signature.params.iter().position(|param| *param.name == *name) else { return Ok(Ty::Unknown) };
        let file = at.file;
        self.keep(Key::Param(file, def, nth as u32), |this| this.received(file, def, nth))
    }

    fn received(&mut self, file: i64, def: u32, nth: usize) -> Read<Ty> {
        let signature = self.signature(file, def)?;
        let param = &signature.params[nth];
        let at = self.at(file, def)?;
        let of = match &param.of {
            Some(of) => self.written(of, &at)?,
            None => self.inferred_parameter(file, def, nth, &at)?,
        };
        match param.stars {
            0 => Ok(of),
            1 => self.builtin("tuple", vec![of]),
            _ => {
                let name = self.builtin("str", Vec::new())?;
                self.builtin("dict", vec![name, of])
            }
        }
    }

    /// A parameter without a written type: as the same method of an ancestor writes it, or else of the type of its default.
    fn inferred_parameter(&mut self, file: i64, def: u32, nth: usize, at: &At) -> Read<Ty> {
        let signature = self.signature(file, def)?;
        let param = &signature.params[nth];
        if param.stars == 0 && param.value.is_none() {
            if let Some(of) = self.from_fixture(file, def, &param.name)? {
                return Ok(of);
            }
        }
        let of = self.file(file)?;
        let (name, above) = (of.defs[def as usize].name.clone(), of.defs[def as usize].above);
        if let Some(class) = above.filter(|above| of.defs[*above as usize].kind == 'C') {
            if &*name == "__init__" && param.stars == 0 && param.value.is_none() {
                let own: Name = format!("^{}", param.name).into();
                if let Some(var) = self.info((file, class))?.and_then(|info| info.params.iter().find(|var| var.name == own).cloned()) {
                    return Ok(Ty::Var(var));
                }
            }
            if let Slot::At { of, args, defs, .. } = self.slot((file, class), &name, Some((file, class)))? {
                let last = match defs.last() {
                    Some(&last) if self.file(of.0)?.defs[last as usize].kind == 'F' => last,
                    _ => return self.of_default(param, at),
                };
                let there = self.signature(of.0, last)?;
                let same = there.params.len() == signature.params.len() && there.params[nth].name == param.name && there.params[nth].stars == param.stars;
                if let Some(written) = there.params.get(nth).and_then(|param| param.of.as_ref()).filter(|_| same) {
                    let there = self.at(of.0, last)?;
                    let written = self.written(written, &there)?;
                    let params = self.info(of)?.map_or(Vec::new(), |info| info.params.clone());
                    return Ok(Fill { vars: &self.filled(&params, &args)?, this: None, open: true }.of(&written));
                }
            }
        }
        self.of_default(param, at)
    }

    /// What pytest gives a parameter of a test or a fixture: the value of the fixture of that name, looked for in the class, in the file, and in the conftest.py of its folder and of those above.
    /// shortcut: fixtures of the modules `pytest_plugins` names are not looked for; follow the names if a repository needs them.
    fn from_fixture(&mut self, id: i64, def: u32, name: &str) -> Read<Option<Ty>> {
        let file = self.file(id)?;
        let mut around = file.defs[def as usize].above;
        if !file.defs[def as usize].name.starts_with("test") && self.fixture_name(id, def)?.is_none() || self.parametrized(id, def, name)? {
            return Ok(None);
        }
        while let Some(class) = around {
            if file.defs[class as usize].kind != 'C' || self.parametrized(id, class, name)? {
                return Ok(None);
            }
            match self.slot((id, class), name, None)? {
                Slot::Absent => {}
                Slot::Unknown => return Ok(Some(Ty::Unknown)),
                Slot::At { of, args, defs, .. } => {
                    if let Some(&found) = defs.last().filter(|found| (of.0, **found) != (id, def)) {
                        if self.fixture_name(of.0, found)?.is_some_and(|known| *known == *name) {
                            let params = self.info(of)?.map_or(Vec::new(), |info| info.params.clone());
                            let (vars, this) = (self.filled(&params, &args)?, self.itself((id, class)));
                            let of = self.fixture_value(of.0, found)?;
                            return Ok(Some(Fill { vars: &vars, this: Some(&this), open: true }.of(&of)));
                        }
                    }
                }
            }
            around = file.defs[class as usize].above;
        }
        for &there in self.fixture_files(id)?.iter() {
            let own = self.fixtures(there)?.get(name).copied();
            if let Some(found) = own.filter(|found| (there, *found) != (id, def)) {
                return self.fixture_value(there, found).map(Some);
            }
            // One it imports.
            if let Some(Place::Defs(from, defs)) = if own.is_none() { self.place(there, name)? } else { None } {
                if let Some(&found) = defs.last().filter(|_| from > 0 && from != there) {
                    if self.fixture_name(from, found)?.is_some() {
                        return self.fixture_value(from, found).map(Some);
                    }
                }
            }
        }
        Ok(None)
    }

    /// The calls or names a class or function is decorated with, each with its arguments.
    fn decorators(&mut self, file: i64, def: u32) -> Read<Vec<(String, String)>> {
        let file = self.file(file)?;
        let def = &file.defs[def as usize];
        let pieces = split(&def.written, ';');
        let (decorators, calls) = match def.kind {
            'C' => (4, 6),
            'F' => (5, 9),
            _ => return Ok(Vec::new()),
        };
        let calls = pieces.get(calls..).unwrap_or_default();
        let decorators = list(pieces.get(decorators).copied().unwrap_or("")).into_iter();
        Ok(decorators.map(|one| halves(one.strip_prefix('#').and_then(|call| calls.get(call.parse::<usize>().ok()?).copied()).unwrap_or(one))).map(|(of, args)| (of.to_string(), args.to_string())).collect())
    }

    /// The name a function is a fixture under. What makes one is called `fixture`, pytest's own or one around it.
    fn fixture_name(&mut self, file: i64, def: u32) -> Read<Option<Name>> {
        const IMPORTED: &str = "SELECT name FROM import WHERE file = ?1 AND local = ?2";
        for (by, args) in self.decorators(file, def)? {
            let mut called = by.rsplit(['.', ':']).next().unwrap_or("").to_string();
            if called == by && called != "fixture" {
                called = self.db.prepare_cached(IMPORTED)?.query_row(params![file, by], |row| row.get(0)).optional()?.unwrap_or(called);
            }
            if called == "fixture" || called == "yield_fixture" {
                let named = list(&args).into_iter().filter_map(keyword).find(|(name, _)| *name == "name").map(|(_, value)| value.trim_matches('"').into());
                return Ok(Some(named.unwrap_or(self.file(file)?.defs[def as usize].name.clone())));
            }
        }
        Ok(None)
    }

    /// Whether `pytest.mark.parametrize` gives the parameter its values. Not where it hands them to the fixture of that name.
    fn parametrized(&mut self, file: i64, def: u32, name: &str) -> Read<bool> {
        Ok(self.decorators(file, def)?.iter().any(|(by, args)| {
            let args = list(args);
            let names = args.iter().find_map(|one| one.strip_prefix("argnames=")).or(args.first().copied()).unwrap_or("");
            by.ends_with("parametrize")
                && !args.iter().any(|one| one.starts_with("indirect="))
                && names.split('"').skip(1).step_by(2).any(|names| names.split(',').any(|one| one.trim() == name))
        }))
    }

    /// The fixtures at the top level of a file by their names.
    fn fixtures(&mut self, id: i64) -> Read<Rc<HashMap<Name, u32>>> {
        if let Some(known) = self.fixtures.get(&id) {
            return Ok(known.clone());
        }
        let file = self.file(id)?;
        let mut found = HashMap::new();
        for (at, _) in file.defs.iter().enumerate().filter(|(_, def)| def.kind == 'F' && def.above.is_none()) {
            if let Some(name) = self.fixture_name(id, at as u32)? {
                found.insert(name, at as u32);
            }
        }
        let found = Rc::new(found);
        self.fixtures.insert(id, found.clone());
        Ok(found)
    }

    /// The files whose fixtures the tests of a file see, the nearest first.
    fn fixture_files(&mut self, id: i64) -> Read<Rc<[i64]>> {
        if let Some(known) = self.seen.get(&id) {
            return Ok(known.clone());
        }
        let path: String = self.db.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([id], |row| row.get(0))?;
        let mut files = vec![id];
        let mut folder = &path[..path.rfind('/').map_or(0, |end| end + 1)];
        loop {
            files.extend(index::file_id(self.db, &format!("{folder}{}", lang::CONFTEST))?.filter(|there| *there != id));
            let Some(inner) = folder.strip_suffix('/') else { break };
            folder = &inner[..inner.rfind('/').map_or(0, |end| end + 1)];
        }
        let files: Rc<[i64]> = files.into();
        self.seen.insert(id, files.clone());
        Ok(files)
    }

    /// What a fixture gives those that ask for it: what it yields or returns.
    fn fixture_value(&mut self, file: i64, def: u32) -> Read<Ty> {
        let flags = self.signature(file, def)?.flags.clone();
        let of = self.returned(file, def)?;
        match (flags.contains('y'), flags.contains('a')) {
            (true, asynchronous) => self.element(&of, asynchronous),
            (false, true) => self.awaited(&of),
            _ => Ok(of),
        }
    }

    fn of_default(&mut self, param: &Param, at: &At) -> Read<Ty> {
        let Some(value) = &param.value else { return Ok(Ty::Unknown) };
        let of = self.value(value, at)?;
        Ok(match self.wide(&of)? {
            Ty::None => union([Ty::Unknown, Ty::None]),
            Ty::Func(_) | Ty::Callable(..) | Ty::Lambda(_) | Ty::Tuple(_) => Ty::Unknown,
            Ty::Inst(class, _) if class.0 < 0 && matches!(&*self.name(class)?, "tuple" | "list" | "set" | "dict") => Ty::Unknown,
            of => of,
        })
    }

    // Members.

    /// The value of `of.name`.
    fn member(&mut self, of: &Ty, name: &str) -> Read<Ty> {
        let mut every = Vec::new();
        for part in each(of) {
            every.extend(self.member_of(&part, name)?);
        }
        Ok(match every.is_empty() {
            true if *of == Ty::Never => Ty::Never,
            true => Ty::Unknown,
            false => union(every),
        })
    }

    /// The value of a member of one type. None if it has no such member.
    fn member_of(&mut self, of: &Ty, name: &str) -> Read<Option<Ty>> {
        Ok(match of {
            Ty::Unknown | Ty::Any | Ty::Never => Some(of.clone()),
            Ty::Inst(class, args) => self.of_class(*class, args, of, name, true, None)?,
            Ty::Str(_) | Ty::Int(_) | Ty::Bool(_) => {
                let of = self.wide(of)?;
                self.member_of(&of, name)?
            }
            Ty::Tuple(parts) => match self.builtin("tuple", vec![union(parts.iter().cloned())])? {
                Ty::Inst(class, args) => self.of_class(class, &args, of, name, true, None)?,
                _ => Some(Ty::Unknown),
            },
            Ty::Var(var) => match self.bound(var)? {
                Ty::Inst(class, args) => self.of_class(class, &args, of, name, true, None)?,
                Ty::Unknown => Some(Ty::Unknown),
                bound => Some(self.member(&bound, name)?),
            },
            Ty::Type(inner) => match &**inner {
                Ty::Inst(class, args) => self.of_class(*class, args, inner, name, false, None)?,
                Ty::Var(var) => match self.bound(var)? {
                    Ty::Inst(class, args) => self.of_class(class, &args, inner, name, false, None)?,
                    Ty::Unknown => Some(Ty::Unknown),
                    bound => Some(self.member(&Fill { vars: &[], this: None, open: true }.type_of(&bound), name)?),
                },
                Ty::Unknown => Some(Ty::Unknown),
                Ty::Both(parts) => {
                    let parts: Vec<Ty> = parts.iter().map(|part| Ty::Type(part.clone().into())).collect();
                    self.member_of(&Ty::Both(parts.into()), name)?
                }
                _ => None,
            },
            Ty::Both(parts) => {
                for part in self.holder(parts, name)?.iter().chain(parts.iter()) {
                    let found = self.member_of(part, name)?;
                    if found.as_ref().is_some_and(|found| *found != Ty::Unknown) {
                        return Ok(found);
                    }
                }
                Some(Ty::Unknown)
            }
            Ty::Super(class, after, instance) => {
                let this = self.itself(*class);
                match self.bound_args(*class)? {
                    Some(args) => self.of_class(*class, &args, &this, name, *instance, Some(*after))?,
                    None => Some(Ty::Unknown),
                }
            }
            Ty::Module(file) => {
                let found = match self.place(*file, name)? {
                    Some(Place::Outside) => self.beside(*file, name)?.or(Some(Place::Outside)),
                    Some(found) => Some(found),
                    None if *file > 0 => self.beside(*file, name)?,
                    None => {
                        let spec = library().iter().find(|(_, (at, _))| at == file).map(|(spec, _)| *spec);
                        spec.and_then(|spec| library().get(format!("{spec}.{name}").as_str())).map(|(at, _)| Place::Module(*at))
                    }
                };
                match found {
                    Some(found) => Some(self.placed(&found)?),
                    None => None,
                }
            }
            Ty::Space(_) => None,
            Ty::Property(getter) => match name {
                "setter" | "getter" | "deleter" => Some(Ty::Setter(getter.clone())),
                _ => Some(Ty::Unknown),
            },
            Ty::None => None,
            _ => Some(Ty::Unknown),
        })
    }

    /// The type parameters of a class as its own methods see them.
    fn bound_args(&mut self, class: Class) -> Read<Option<Rc<[Ty]>>> {
        Ok(self.info(class)?.map(|info| info.params.iter().cloned().map(Ty::Var).collect()))
    }

    /// Member `name` of an instance of `class` (or of the class itself), found from `this`.
    fn of_class(&mut self, class: Class, args: &Rc<[Ty]>, this: &Ty, name: &str, instance: bool, after: Option<Class>) -> Read<Option<Ty>> {
        let (mut of, mut pattern, mut defs, near) = match self.slot(class, name, after)? {
            Slot::Unknown => return Ok(Some(Ty::Unknown)),
            Slot::Absent if !instance => {
                return match self.meta(class)? {
                    Some(meta) => self.of_class(meta, &none(), &Ty::Type(this.clone().into()), name, true, None),
                    None => Ok(Some(Ty::Unknown)),
                };
            }
            Slot::Absent if name.starts_with("__") => return Ok(None),
            Slot::Absent => {
                let Slot::At { .. } = self.slot(class, "__getattr__", after)? else { return Ok(None) };
                let Some(getter) = self.of_class(class, args, this, "__getattr__", true, after)? else { return Ok(None) };
                let name = Ty::Str(name.into());
                return Ok(Some(self.call(&getter, &mut Given { at: &nowhere(), args: vec![plain(name)] })?));
            }
            Slot::At { of, args, defs, near } => (of, args, defs, near),
        };
        if let Some((nearer, args)) = near {
            let declared = if defs.is_empty() { self.field(of, name)? } else { self.symbol(of.0, &defs)? };
            if matches!(declared, Ty::Unknown | Ty::Any) {
                (of, pattern, defs) = (nearer, args, Rc::from([]));
            }
        }
        let (Some(info), Some(found)) = (self.info(class)?, self.info(of)?) else { return Ok(Some(Ty::Unknown)) };
        let pattern = Fill { vars: &self.filled(&info.params, args)?, this: None, open: false }.list(&pattern);
        let vars = self.filled(&found.params, &pattern)?;
        let (raw, shared) = match defs.is_empty() {
            false => (self.symbol(of.0, &defs)?, true),
            true => {
                let field = &found.fields[name];
                if field.shared && field.declared.is_none() && !name.starts_with('_') && self.is_enum(of)? {
                    return Ok(Some(Ty::Inst(of, none())));
                }
                (self.field(of, name)?, field.shared)
            }
        };
        let mut every = Vec::new();
        for part in each(&raw) {
            every.push(self.reached(&part, &vars, this, instance, shared, !defs.is_empty())?);
        }
        Ok(Some(union(every)))
    }

    fn meta(&mut self, class: Class) -> Read<Option<Class>> {
        let Some(info) = self.info(class)? else { return Ok(None) };
        Ok(match &info.meta {
            None => self.listed("builtins", "type")?,
            Some(Ty::Type(meta)) => match &**meta {
                Ty::Inst(meta, _) => Some(*meta),
                _ => None,
            },
            Some(_) => None,
        })
    }

    /// The written type of a field, or any value it is given.
    fn field(&mut self, class: Class, name: &str) -> Read<Ty> {
        let Some(info) = self.info(class)? else { return Ok(Ty::Unknown) };
        let field = &info.fields[name];
        let at = At { file: class.0, owner: Some(class.1), calls: info.calls.clone(), given: None };
        match &field.declared {
            Some(of) => self.written(of, &at),
            None => self.keep(Key::Field(class.0, class.1, name.into()), |this| {
                let values: Vec<&str> = field.values.iter().map(|value| &**value).collect();
                this.any_of(&values, &at)
            }),
        }
    }

    /// What reading a member gives: functions of a class are bound to what they are read from, properties and other descriptors give what they compute.
    fn reached(&mut self, raw: &Ty, vars: &Filled, this: &Ty, instance: bool, shared: bool, defined: bool) -> Read<Ty> {
        let fill = Fill { vars, this: Some(this), open: false };
        match raw {
            Ty::Func(func) if shared && !func.bound => {
                let mut func = (**func).clone();
                func.bound = func.kind == 'c' || func.kind == 'f' && instance;
                func.this = Some(this.clone());
                func.filled = vars.clone();
                Ok(Ty::Func(func.into()))
            }
            Ty::Property(getter) if instance => {
                let getter = self.reached(getter, vars, this, true, true, true)?;
                self.call(&getter, &mut Given { at: &nowhere(), args: Vec::new() })
            }
            Ty::Callable(..) if defined && instance => Ok(match fill.of(raw) {
                Ty::Callable(params, returned) => {
                    let list = params.list.as_ref().map(|list| list.iter().skip(1).cloned().collect());
                    Ty::Callable(Params { list, rest: params.rest.clone() }.into(), returned)
                }
                of => of,
            }),
            Ty::Inst(class, _) if shared && matches!(self.slot(*class, "__get__", None)?, Slot::At { .. }) => {
                let of = fill.of(raw);
                let args = vec![if instance { this.clone() } else { Ty::None }, Ty::Type(this.clone().into())];
                Ok(self.called(&of, "__get__", args)?.unwrap_or(Ty::Unknown))
            }
            _ => Ok(fill.of(raw)),
        }
    }

    /// What method `name` of a value gives. None without such a method.
    fn called(&mut self, of: &Ty, name: &str, args: Vec<Ty>) -> Read<Option<Ty>> {
        // Operators on a class are its metaclass's.
        let method = match of {
            Ty::Type(inner) => {
                let class = match &**inner {
                    Ty::Inst(class, _) => Some(*class),
                    Ty::Var(var) => match self.bound(var)? {
                        Ty::Inst(class, _) => Some(class),
                        _ => None,
                    },
                    _ => None,
                };
                match class.map(|class| self.meta(class)).transpose()?.flatten() {
                    Some(meta) => self.of_class(meta, &none(), of, name, true, None)?,
                    None => Some(Ty::Unknown),
                }
            }
            _ => self.member_of(of, name)?,
        };
        match method {
            Some(method) => Ok(Some(self.call(&method, &mut Given { at: &nowhere(), args: args.into_iter().map(plain).collect() })?)),
            None => Ok(None),
        }
    }

    fn each_called(&mut self, of: &Ty, name: &str) -> Read<Ty> {
        let mut every = Vec::new();
        for part in each(of) {
            every.push(self.called(&part, name, Vec::new())?.unwrap_or(Ty::Unknown));
        }
        Ok(union(every))
    }

    /// What iterating over a value gives.
    fn element(&mut self, of: &Ty, asynchronous: bool) -> Read<Ty> {
        let mut every = Vec::new();
        for part in each(of) {
            every.push(match &part {
                Ty::Unknown | Ty::Any => part.clone(),
                Ty::None => continue,
                Ty::Tuple(parts) => union(parts.iter().cloned()),
                _ if asynchronous => {
                    let from = self.called(&part, "__aiter__", Vec::new())?.unwrap_or(Ty::Unknown);
                    let next = self.each_called(&from, "__anext__")?;
                    self.awaited(&next)?
                }
                _ => match self.called(&part, "__iter__", Vec::new())? {
                    Some(from) => self.each_called(&from, "__next__")?,
                    None => {
                        let nth = self.builtin("int", Vec::new())?;
                        self.called(&part, "__getitem__", vec![nth])?.unwrap_or(Ty::Unknown)
                    }
                },
            });
        }
        Ok(union(every))
    }

    fn awaited(&mut self, of: &Ty) -> Read<Ty> {
        let mut every = Vec::new();
        for part in each(of) {
            let waited = self.called(&part, "__await__", Vec::new())?.unwrap_or(Ty::Unknown);
            every.push(self.generated(&waited, 2)?);
        }
        Ok(union(every))
    }

    /// What a generator is sent (`nth` 1) or returns when it ends (2).
    fn generated(&mut self, of: &Ty, nth: usize) -> Read<Ty> {
        let mut every = Vec::new();
        for part in each(of) {
            let mut found = Ty::Unknown;
            for class in ["Generator", "AsyncGenerator"] {
                let Some(class) = self.listed("typing", class)? else { continue };
                if let Some(Some(args)) = self.upcast(&part, class)? {
                    found = args.get(nth).cloned().unwrap_or(Ty::Unknown);
                }
            }
            every.push(found);
        }
        Ok(union(every))
    }

    /// Part of a value taken apart: `1/3` the second of three, `-1/3` the last, `k` and `v` the keys and values of a mapping, `s` and `r` what a generator is sent and returns.
    fn unpacked(&mut self, which: &str, of: &Ty) -> Read<Ty> {
        if let "s" | "r" = which {
            return self.generated(of, 1 + usize::from(which == "r"));
        }
        let Some((nth, count)) = which.split_once('/') else {
            let Some(mapping) = self.listed("typing", "Mapping")? else { return Ok(Ty::Unknown) };
            return Ok(match self.upcast(of, mapping)? {
                Some(Some(args)) => args.get(usize::from(which == "v")).cloned().unwrap_or(Ty::Unknown),
                _ => Ty::Unknown,
            });
        };
        let (nth, count): (i64, usize) = (nth.parse().unwrap_or(0), count.parse().unwrap_or(0));
        let mut every = Vec::new();
        for part in each(of) {
            let parts = match &part {
                Ty::Tuple(parts) => Some(parts.clone()),
                part => self.fields_of(part)?,
            };
            every.push(match parts {
                Some(parts) => {
                    let at = if nth < 0 { parts.len() as i64 + nth } else { nth };
                    // Of a tuple of another length, nothing is known.
                    let fits = nth < 0 || parts.len() == count || parts.len() > nth as usize;
                    parts.get(at as usize).filter(|_| fits).cloned().unwrap_or(Ty::Unknown)
                }
                None => self.element(&part, false)?,
            });
        }
        Ok(union(every))
    }

    /// The fields of a named tuple in their order.
    fn fields_of(&mut self, of: &Ty) -> Read<Option<Rc<[Ty]>>> {
        let (Ty::Inst(class, _), Some(named)) = (of, self.listed("typing", "NamedTuple")?) else { return Ok(None) };
        if class.0 < 0 || self.below_class(*class, named)? != Some(true) {
            return Ok(None);
        }
        let Some(info) = self.info(*class)? else { return Ok(None) };
        for (above, _) in info.order.iter().flatten() {
            let written = self.file(above.0)?.defs[above.1 as usize].written.clone();
            let names: Vec<&str> = split(&written, ';').get(5).map(|fields| list(fields)).unwrap_or_default().into_iter().filter(|one| !one.starts_with('.') && one[word(one)..].starts_with(':')).map(|one| &one[..word(one)]).collect();
            if !names.is_empty() {
                let every: Vec<Ty> = names.into_iter().map(|name| self.member(of, name)).collect::<Read<_>>()?;
                return Ok(Some(every.into()));
            }
        }
        Ok(None)
    }

    /// Whether a value counts as false or as true: (can be false, can be true).
    fn truth(&mut self, of: &Ty) -> Read<(bool, bool)> {
        Ok(match of {
            Ty::None => (true, false),
            Ty::Bool(known) => (!known, *known),
            Ty::Str(text) => (text.is_empty(), !text.is_empty()),
            Ty::Int(known) => (*known == 0, *known != 0),
            Ty::Tuple(parts) => (parts.is_empty(), !parts.is_empty()),
            Ty::Type(_) | Ty::Func(_) | Ty::Module(_) | Ty::Lambda(_) | Ty::Callable(..) => (false, true),
            Ty::Inst(class, _) => {
                let decides = |slot: &Slot| !matches!(slot, Slot::Absent);
                let (length, truth) = (self.slot(*class, "__len__", None)?, self.slot(*class, "__bool__", None)?);
                (decides(&length) || decides(&truth), true)
            }
            Ty::Var(var) if var.this.is_some() => {
                let of = self.bound(var)?;
                self.truth(&of)?
            }
            _ => (true, true),
        })
    }

    fn binary(&mut self, op: &str, left: &str, right: &str, at: &At) -> Read<Ty> {
        let one = self.value(left, at)?;
        if matches!(op, "or" | "and") {
            let mut every = Vec::new();
            let mut goes_on = false;
            for part in each(&one) {
                let (no, yes) = self.truth(&part)?;
                let (stays, passes) = if op == "or" { (yes, no) } else { (no, yes) };
                goes_on |= passes;
                if stays {
                    every.push(part);
                }
            }
            if goes_on || one == Ty::Never {
                every.push(self.value(right, at)?);
            }
            return Ok(union(every));
        }
        let other = self.value(right, at)?;
        let base = op.strip_suffix('=').filter(|base| method_of(base).is_some() && !matches!(op, "==" | "!=" | "<=" | ">="));
        let Some(method) = method_of(base.unwrap_or(op)) else { return self.builtin("bool", Vec::new()) };
        // Types written with | outside annotations.
        let is_type = |of: &Ty| matches!(of, Ty::Type(_) | Ty::None | Ty::Form(_)) || matches!(of, Ty::Var(var) if var.this.is_none());
        if op == "|" && is_type(&one) && is_type(&other) {
            let (one, other) = (self.typed(left, at)?, self.typed(right, at)?);
            return Ok(Ty::Type(union([one, other]).into()));
        }
        let back = match method {
            "eq" | "ne" => method.to_string(),
            "lt" => "gt".to_string(),
            "gt" => "lt".to_string(),
            "le" => "ge".to_string(),
            "ge" => "le".to_string(),
            _ => format!("r{method}"),
        };
        let mut every = Vec::new();
        for left in each(&one) {
            for right in each(&other) {
                if let Some(unknown) = [&left, &right].into_iter().find(|side| matches!(side, Ty::Unknown | Ty::Any)) {
                    every.push(unknown.clone());
                    continue;
                }
                let mut found = None;
                if base.is_some() {
                    found = self.accepted(&left, &format!("__i{method}__"), &right)?;
                }
                if found.is_none() {
                    found = self.accepted(&left, &format!("__{method}__"), &right)?;
                }
                if found.is_none() {
                    found = self.accepted(&right, &format!("__{back}__"), &left)?;
                }
                every.push(found.unwrap_or(Ty::Unknown));
            }
        }
        Ok(union(every))
    }

    /// What a method gives for one argument. None if it does not take it.
    fn accepted(&mut self, of: &Ty, name: &str, with: &Ty) -> Read<Option<Ty>> {
        if matches!(of, Ty::Unknown | Ty::Any | Ty::None) {
            return Ok(None);
        }
        let Some(method) = self.member_of(of, name)? else { return Ok(None) };
        if let Ty::Func(func) = &method {
            let every = if func.overloads.is_empty() { Rc::from([func.def]) } else { func.overloads.clone() };
            let mut takes = false;
            for &def in every.iter() {
                let signature = self.signature(func.file, def)?;
                let Some(param) = signature.params.get(usize::from(func.bound)) else { continue };
                let Some(of) = &param.of else {
                    takes = true;
                    break;
                };
                let there = self.at(func.file, def)?;
                let of = self.written(of, &there)?;
                let of = Fill { vars: &func.filled, this: func.this.as_ref(), open: true }.of(&of);
                if self.fits(&of, with, 0)? != Fit::No {
                    takes = true;
                    break;
                }
            }
            if !takes {
                return Ok(None);
            }
        }
        Ok(Some(self.call(&method, &mut Given { at: &nowhere(), args: vec![plain(with.clone())] })?))
    }

    fn subscript(&mut self, of: &Ty, index: &str, at: &At) -> Read<Ty> {
        let mut every = Vec::new();
        for part in each(of) {
            every.push(match &part {
                Ty::Unknown | Ty::Any => part.clone(),
                Ty::None => continue,
                Ty::Type(inner) => {
                    let class = match &**inner {
                        Ty::Inst(class, _) => Some(*class),
                        _ => None,
                    };
                    let meta = match class {
                        Some(class) => self.meta(class)?,
                        None => None,
                    };
                    // `Color["RED"]`: the metaclass answers.
                    match meta.map(|meta| self.slot(meta, "__getitem__", None)).transpose()? {
                        Some(Slot::At { .. }) => {
                            let index = self.value(index, at)?;
                            self.called(&part, "__getitem__", vec![index])?.unwrap_or(Ty::Unknown)
                        }
                        _ => Ty::Type(self.as_type(&part, Some(index), at)?.into()),
                    }
                }
                Ty::Form(_) => Ty::Type(self.as_type(&part, Some(index), at)?.into()),
                Ty::Tuple(parts) => match self.value(index, at)? {
                    Ty::Int(nth) => {
                        let nth = if nth < 0 { parts.len() as i64 + nth } else { nth };
                        parts.get(nth as usize).cloned().unwrap_or(Ty::Unknown)
                    }
                    Ty::Inst(class, _) if self.is_listed(class, "builtins", "slice")? => self.builtin("tuple", vec![union(parts.iter().cloned())])?,
                    _ => union(parts.iter().cloned()),
                },
                _ => {
                    let index = if list(index).len() > 1 { self.display(b'(', index, at)? } else { self.value(index, at)? };
                    if let (Ty::Inst(class, _), Ty::Str(name)) = (&part, &index) {
                        if let Some(typed) = self.listed("typing", "TypedDict")? {
                            if class.0 > 0 && self.below_class(*class, typed)? == Some(true) {
                                every.push(self.member_of(&part, &name.clone())?.unwrap_or(Ty::Unknown));
                                continue;
                            }
                        }
                    }
                    if let (Some(fields), Ty::Int(nth)) = (self.fields_of(&part)?, &index) {
                        let nth = if *nth < 0 { fields.len() as i64 + nth } else { *nth };
                        every.push(fields.get(nth as usize).cloned().unwrap_or(Ty::Unknown));
                        continue;
                    }
                    self.called(&part, "__getitem__", vec![index])?.unwrap_or(Ty::Unknown)
                }
            });
        }
        Ok(union(every))
    }

    // Checks.

    /// The types a class argument of `isinstance` names. None if one is not known.
    fn checked(&mut self, of: &Ty) -> Read<Option<Vec<Ty>>> {
        let mut every = Vec::new();
        for part in each(of) {
            match &part {
                Ty::Type(inner) => every.extend(each(inner)),
                Ty::None => every.push(Ty::None),
                Ty::Tuple(parts) => {
                    for part in parts.iter() {
                        let Some(more) = self.checked(part)? else { return Ok(None) };
                        every.extend(more);
                    }
                }
                Ty::Inst(class, args) if self.is_listed(*class, "builtins", "tuple")? && !args.is_empty() => {
                    let Some(more) = self.checked(&args[0].clone())? else { return Ok(None) };
                    every.extend(more);
                }
                _ => return Ok(None),
            }
        }
        Ok(Some(every).filter(|every| !every.is_empty() && !every.contains(&Ty::Unknown)))
    }

    fn narrowed(&mut self, how: &str, of: &Ty, by: &str, at: &At) -> Read<Ty> {
        match how {
            "c" | "C" => {
                let mut every = Vec::new();
                for part in each(of) {
                    let calls = match &part {
                        Ty::Inst(class, _) => matches!(self.slot(*class, "__call__", None)?, Slot::At { .. }),
                        Ty::None | Ty::Str(_) | Ty::Int(_) | Ty::Bool(_) | Ty::Tuple(_) | Ty::Module(_) => false,
                        Ty::Unknown | Ty::Any => {
                            every.push(part);
                            continue;
                        }
                        _ => true,
                    };
                    if calls == (how == "c") {
                        every.push(part);
                    }
                }
                Ok(union(every))
            }
            "g" | "G" => {
                let guard = self.value(by, at)?;
                let Ty::Func(func) = &guard else { return Ok(of.clone()) };
                let def = match func.overloads.is_empty() {
                    true => Picked::One(func.def),
                    false => self.chosen(func, &mut Given { at: &nowhere(), args: vec![plain(of.clone())] })?,
                };
                let Picked::One(def) = def else { return Ok(of.clone()) };
                let signature = self.signature(func.file, def)?;
                let (head, inner) = opened(&signature.returned);
                let Some(inner) = inner.filter(|_| head.ends_with("TypeGuard") || head.ends_with("TypeIs")) else { return Ok(of.clone()) };
                let there = self.at(func.file, def)?;
                let written = self.written(inner, &there)?;
                let vars = self.solve(func, def, &mut Given { at: &nowhere(), args: vec![plain(of.clone())] })?.unwrap_or_default();
                let written = Fill { vars: &vars, this: func.this.as_ref(), open: false }.of(&written);
                if head.ends_with("TypeGuard") {
                    return Ok(if how == "g" { written } else { of.clone() });
                }
                self.kept_by(of, &each(&written), how == "g")
            }
            "I" | "X" => {
                let by = self.value(by, at)?;
                let Some(classes) = self.checked(&by)? else { return Ok(of.clone()) };
                let (mut made, mut every) = (Vec::new(), Vec::new());
                for part in each(of) {
                    match &part {
                        Ty::Type(inner) => made.push((**inner).clone()),
                        Ty::Unknown | Ty::Any if how == "I" => every.extend(classes.iter().map(|one| Ty::Type(one.clone().into()))),
                        _ => every.push(part),
                    }
                }
                let kept = self.kept_by(&union(made), &classes, how == "I")?;
                every.extend(each(&kept).into_iter().map(|one| Ty::Type(one.into())));
                Ok(union(every))
            }
            _ => {
                let by = self.value(by, at)?;
                let Some(classes) = self.checked(&by)? else { return Ok(of.clone()) };
                self.kept_by(of, &classes, how == "i")
            }
        }
    }

    /// What is left of a value known to be (`yes`), or not to be, an instance of one of `classes`.
    fn kept_by(&mut self, of: &Ty, classes: &[Ty], yes: bool) -> Read<Ty> {
        let (mut every, mut mixed) = (Vec::new(), Vec::new());
        for part in each(of) {
            if matches!(part, Ty::Unknown | Ty::Any) {
                if yes { every.extend(classes.iter().cloned()) } else { every.push(part) }
                continue;
            }
            let (mut above, mut below, mut beside) = (false, Vec::new(), Vec::new());
            for class in classes {
                if part == Ty::None || *class == Ty::None {
                    above |= part == *class;
                    continue;
                }
                let Ty::Inst(id, _) = class else {
                    // A class object is an instance of `type`, a function of what can be called.
                    above |= matches!((class, &part), (Ty::Type(_), Ty::Type(_)) | (Ty::Callable(..), Ty::Func(_) | Ty::Callable(..) | Ty::Lambda(_)));
                    continue;
                };
                match self.upcast(&part, *id)? {
                    Some(_) => above = true,
                    None => {
                        let known = match &part {
                            Ty::Inst(known, _) => Some(*known),
                            Ty::Var(var) => match self.bound(var)? {
                                Ty::Inst(known, _) => Some(known),
                                _ => None,
                            },
                            _ => None,
                        };
                        match known {
                            Some(known) if self.below_class(*id, known)? == Some(true) => below.push(self.narrower(&part, *id, known)?),
                            Some(_) => beside.push(Ty::Both([part.clone(), class.clone()].into())),
                            None if matches!(part, Ty::Var(_)) => below.push(class.clone()),
                            None => {}
                        }
                    }
                }
            }
            match (yes, above) {
                (true, true) | (false, false) => every.push(part),
                (true, false) if !below.is_empty() => every.extend(below),
                (true, false) => mixed.extend(beside),
                (false, true) => {}
            }
        }
        // It is of a class below two unrelated ones only if it can be nothing else.
        Ok(union(if every.is_empty() { mixed } else { every }))
    }

    /// An instance of `class`, a class below the known one, with the type arguments the known one gives it.
    fn narrower(&mut self, of: &Ty, class: Class, above: Class) -> Read<Ty> {
        let (Ty::Inst(_, args), Some(info)) = (of, self.info(class)?) else { return Ok(Ty::Inst(class, none())) };
        let pattern = info.order.iter().flatten().find(|(known, _)| *known == above).map(|(_, args)| args.clone());
        let mut vars = Vec::new();
        for (pattern, arg) in pattern.iter().flat_map(|pattern| pattern.iter()).zip(args.iter()) {
            self.fit(pattern, arg, &mut vars, 0)?;
        }
        if vars.is_empty() {
            return Ok(Ty::Inst(class, none()));
        }
        let args: Vec<Ty> = info
            .params
            .iter()
            .map(|var| match vars.iter().find(|(known, _)| known == var) {
                Some((_, of)) => Ok(of.clone()),
                None => self.unsaid(var),
            })
            .collect::<Read<_>>()?;
        Ok(Ty::Inst(class, args.into()))
    }
}

/// An instance of a class given as a value.
fn instance(of: &Ty) -> Ty {
    match of {
        Ty::Type(inner) => (**inner).clone(),
        _ => Ty::Unknown,
    }
}

// Calls.
impl Rules<'_> {
    /// The value of an argument.
    fn arg(&mut self, given: &mut Given, nth: usize) -> Read<Ty> {
        if let Some(known) = &given.args[nth].ty {
            return Ok(known.clone());
        }
        let of = self.value(given.args[nth].text, given.at)?;
        let of = if given.args[nth].stars == 1 { self.element(&of, false)? } else { of };
        given.args[nth].ty = Some(of.clone());
        Ok(of)
    }

    fn call(&mut self, of: &Ty, given: &mut Given) -> Read<Ty> {
        let mut every = Vec::new();
        for part in each(of) {
            every.push(match &part {
                Ty::Unknown | Ty::Any => part.clone(),
                Ty::None => continue,
                Ty::Func(func) => self.invoke(func, given)?,
                Ty::Type(inner) => self.construct(inner, given)?,
                Ty::Callable(params, returned) => {
                    let mut vars = Vec::new();
                    for (nth, pattern) in params.list.iter().flat_map(|list| list.iter()).enumerate() {
                        if has_vars(pattern) && given.args.get(nth).is_some_and(|arg| arg.name.is_none() && arg.stars == 0) {
                            let of = self.arg(given, nth)?;
                            self.fit(pattern, &of, &mut vars, 0)?;
                        }
                    }
                    Fill { vars: &vars, this: None, open: true }.of(returned)
                }
                Ty::Lambda(lambda) => self.value(&lambda.text.clone(), &lambda.at.clone())?,
                Ty::Setter(property) => Ty::Property(property.clone()),
                Ty::Form(name) => self.formed(&name.clone(), given)?,
                Ty::Module(_) | Ty::Space(_) | Ty::Property(_) | Ty::Super(..) => Ty::Unknown,
                _ => match self.member_of(&part, "__call__")? {
                    Some(method) if method != part => self.call(&method, given)?,
                    _ => Ty::Unknown,
                },
            });
        }
        Ok(match every.is_empty() {
            true if *of == Ty::Never => Ty::Never,
            true => Ty::Unknown,
            false => union(every),
        })
    }

    /// A call of one of the names of `typing` with a meaning of its own.
    fn formed(&mut self, name: &str, given: &mut Given) -> Read<Ty> {
        let text = |nth: usize| given.args.get(nth).filter(|arg| arg.stars == 0).map(|arg| arg.text);
        Ok(match name {
            "cast" => match text(0) {
                Some(of) => self.written(of, given.at)?,
                None => Ty::Unknown,
            },
            "TypeVar" | "ParamSpec" | "TypeVarTuple" => {
                let Some(name) = text(0).and_then(|name| name.strip_prefix('"')).and_then(|name| name.strip_suffix('"')) else { return Ok(Ty::Unknown) };
                let bound = given.args.iter().find(|arg| arg.name == Some("bound")).map(|arg| arg.text.to_string());
                let bound = bound.unwrap_or_else(|| given.args[1..].iter().filter(|arg| arg.name.is_none()).map(|arg| arg.text).collect::<Vec<_>>().join(","));
                // A bound that is no plain written type is not known.
                let bound = if bound.contains('#') { String::new() } else { bound };
                let unsaid = given.args.iter().find(|arg| arg.name == Some("default") && !arg.text.contains('#')).map_or("", |arg| arg.text);
                Ty::Var(Var { name: name.into(), file: given.at.file, bound: bound.into(), unsaid: unsaid.into(), this: None }.into())
            }
            "NewType" => match text(1) {
                Some(of) => Ty::Type(self.written(of, given.at)?.into()),
                None => Ty::Unknown,
            },
            _ => Ty::Unknown,
        })
    }

    /// Which argument each parameter takes: (parameter, argument). None if they do not fit together.
    fn matched(signature: &Signature, bound: bool, given: &Given) -> Option<Vec<(usize, usize)>> {
        let params = &signature.params;
        let mut taken = vec![false; params.len()];
        let (mut pairs, mut next, mut loose) = (Vec::new(), 0, false);
        if bound {
            let first = params.first()?;
            if first.stars == 0 {
                taken[0] = true;
                next = 1;
            }
        }
        for (at, arg) in given.args.iter().enumerate() {
            match (arg.stars, arg.name) {
                (2, _) => loose = true,
                (1, _) => {
                    loose = true;
                    let rest = params.iter().position(|param| param.stars == 1).or(Some(next).filter(|&next| next < params.len()));
                    pairs.extend(rest.map(|param| (param, at)));
                }
                (_, None) => match params.get(next) {
                    Some(param) if param.stars == 1 => pairs.push((next, at)),
                    Some(param) if param.stars == 0 && !param.named => {
                        taken[next] = true;
                        pairs.push((next, at));
                        next += 1;
                    }
                    _ if loose => {}
                    _ => return None,
                },
                (_, Some(name)) => match params.iter().position(|param| param.stars == 0 && *param.name == *name) {
                    Some(param) if taken[param] => return None,
                    Some(param) => {
                        taken[param] = true;
                        pairs.push((param, at));
                    }
                    None => pairs.push((params.iter().position(|param| param.stars == 2)?, at)),
                },
            }
        }
        let missing = params.iter().zip(&taken).any(|(param, taken)| !taken && param.stars == 0 && param.value.is_none());
        (loose || !missing).then_some(pairs)
    }

    /// The type parameters a call settles. None if the arguments do not fit the parameters.
    fn solve(&mut self, func: &Func, def: u32, given: &mut Given) -> Read<Option<Filled>> {
        let signature = self.signature(func.file, def)?;
        let Some(pairs) = Self::matched(&signature, func.bound, given) else { return Ok(None) };
        let at = self.at(func.file, def)?;
        let fill = Fill { vars: &func.filled, this: func.this.as_ref(), open: true };
        let mut out = Vec::new();
        if let (true, Some(this), Some(of)) = (func.bound, &func.this, signature.params.first().and_then(|param| param.of.as_ref())) {
            let pattern = self.written(of, &at)?;
            let this = if func.kind == 'c' { Ty::Type(this.clone().into()) } else { this.clone() };
            self.fit(&pattern, &this, &mut out, 0)?;
        }
        let mut later = Vec::new();
        for (param, arg) in pairs {
            let Some(of) = &signature.params[param].of else { continue };
            let pattern = self.written(of, &at)?;
            if !has_vars(&pattern) {
                continue;
            }
            let pattern = fill.of(&pattern);
            // What a lambda gives depends on what the other arguments settle.
            if given.args[arg].text.starts_with("!l(") {
                later.push((pattern, arg));
                continue;
            }
            let of = self.arg(given, arg)?;
            self.fit(&pattern, &of, &mut out, 0)?;
        }
        for (pattern, arg) in later {
            let of = self.arg(given, arg)?;
            self.fit(&pattern, &of, &mut out, 0)?;
        }
        Ok(Some(out))
    }

    /// The overload a call takes. None if what is not known of the arguments leaves several that give different things.
    fn chosen(&mut self, func: &Func, given: &mut Given) -> Read<Picked> {
        let mut unknown = Vec::new();
        for arg in 0..given.args.len() {
            if !given.args[arg].text.starts_with("!l(") && each(&self.arg(given, arg)?).iter().all(|part| matches!(part, Ty::Unknown | Ty::Any)) {
                unknown.push(arg);
            }
        }
        // Each overload that takes the arguments, with the types it writes for the unknown ones.
        let mut taking: Vec<(u32, Vec<Ty>)> = Vec::new();
        'overloads: for &def in func.overloads.iter() {
            let signature = self.signature(func.file, def)?;
            let Some(pairs) = Self::matched(&signature, func.bound, given) else { continue };
            let at = self.at(func.file, def)?;
            let fill = Fill { vars: &func.filled, this: func.this.as_ref(), open: true };
            if let (true, Some(this), Some(of)) = (func.bound, &func.this, signature.params.first().and_then(|param| param.of.as_ref())) {
                let pattern = self.written(of, &at)?;
                let this = if func.kind == 'c' { Ty::Type(this.clone().into()) } else { this.clone() };
                if self.fits(&pattern, &this, 0)? == Fit::No {
                    continue;
                }
            }
            let mut asked = Vec::new();
            for (param, arg) in pairs {
                let Some(of) = &signature.params[param].of else { continue };
                let pattern = self.written(of, &at)?;
                let pattern = fill.of(&pattern);
                let takes = match given.args[arg].text.starts_with("!l(") {
                    true => each(&pattern).iter().any(|part| matches!(part, Ty::Callable(..) | Ty::Var(_) | Ty::Any | Ty::Unknown)),
                    false => {
                        let of = self.arg(given, arg)?;
                        self.fits(&pattern, &of, 0)? != Fit::No
                    }
                };
                if !takes {
                    continue 'overloads;
                }
                if unknown.contains(&arg) {
                    asked.push(pattern);
                }
            }
            if unknown.is_empty() {
                return Ok(Picked::One(def));
            }
            taking.push((def, asked));
        }
        let Some((first, asked)) = taking.first() else { return Ok(Picked::No) };
        if taking.iter().all(|(_, other)| other == asked) {
            return Ok(Picked::One(*first));
        }
        // Results one of which takes the others are that one.
        let mut left: Vec<(u32, Ty)> = Vec::new();
        for (def, _) in taking {
            let of = self.result(func, def, given)?;
            let mut held = false;
            for at in 0..left.len() {
                let known = left[at].1.clone();
                if self.fits(&known, &of, 0)? != Fit::No {
                    held = !matches!(known, Ty::Any | Ty::Unknown);
                    break;
                }
                if self.fits(&of, &known, 0)? != Fit::No {
                    left.remove(at);
                    break;
                }
            }
            if !held {
                left.push((def, of));
            }
        }
        if let [(def, _)] = left[..] {
            return Ok(Picked::One(def));
        }
        // Whichever is meant, it is of this class.
        let mut same: Option<(Class, Vec<Ty>)> = None;
        for (_, of) in left {
            let Ty::Inst(class, args) = of else { return Ok(Picked::Of(Ty::Unknown)) };
            match &mut same {
                None => same = Some((class, args.to_vec())),
                Some((known, held)) if *known == class => {
                    held.truncate(args.len());
                    held.iter_mut().zip(args.iter()).filter(|(held, of)| *held != *of).for_each(|(held, _)| *held = Ty::Unknown);
                }
                Some(_) => return Ok(Picked::Of(Ty::Unknown)),
            }
        }
        Ok(Picked::Of(same.map_or(Ty::Unknown, |(class, args)| Ty::Inst(class, args.into()))))
    }

    /// What an overloaded function gives. An argument of several types may need an overload for each.
    fn picked(&mut self, func: &Func, given: &mut Given, from: usize) -> Read<Option<Ty>> {
        match self.chosen(func, given)? {
            Picked::One(def) => return Ok(Some(self.result(func, def, given)?)),
            Picked::Of(of) => return Ok(Some(of)),
            Picked::No if given.args.len() > 6 => return Ok(None),
            Picked::No => {}
        }
        for at in from..given.args.len() {
            if given.args[at].text.starts_with("!l(") {
                continue;
            }
            let whole = self.arg(given, at)?;
            let either = self.builtin("bool", Vec::new())?;
            let parts: Vec<Ty> = each(&whole).into_iter().flat_map(|part| if part == either { vec![Ty::Bool(true), Ty::Bool(false)] } else { vec![part] }).collect();
            if parts.len() < 2 {
                continue;
            }
            let mut every = Some(Vec::new());
            for part in parts {
                given.args[at].ty = Some(part.clone());
                match (self.picked(func, given, at + 1)?, &mut every) {
                    (Some(of), Some(every)) => every.push(of),
                    // Checks for None are not written down: it may be ruled out here.
                    (None, _) if part == Ty::None => {}
                    _ => {
                        every = None;
                        break;
                    }
                }
            }
            given.args[at].ty = Some(whole);
            if let Some(every) = every.filter(|every| !every.is_empty()) {
                return Ok(Some(union(every)));
            }
        }
        Ok(None)
    }

    fn invoke(&mut self, func: &Func, given: &mut Given) -> Read<Ty> {
        // `object.__new__(cls)` makes what it is given the class of.
        if func.kind == 's' && !func.bound && !given.args.is_empty() && &*self.name((func.file, func.def))? == "__new__" {
            if let Ty::Type(inner) = self.arg(given, 0)? {
                return self.invoke(&Func { kind: 'n', this: Some((*inner).clone()), ..func.clone() }, given);
            }
        }
        if func.overloads.is_empty() {
            return self.result(func, func.def, given);
        }
        Ok(self.picked(func, given, 0)?.unwrap_or(Ty::Unknown))
    }

    /// What a call of `def` gives.
    fn result(&mut self, func: &Func, def: u32, given: &mut Given) -> Read<Ty> {
        let Some(mut vars) = self.solve(func, def, given)? else { return Ok(Ty::Unknown) };
        vars.extend(func.filled.iter().cloned());
        let raw = self.returned(func.file, def)?;
        let of = Fill { vars: &vars, this: func.this.as_ref(), open: false }.of(&raw);
        let signature = self.signature(func.file, def)?;
        if !signature.returned.is_empty() || !partly_unknown(&of) || func.file < 0 || self.sites >= 3 || given.args.len() > 6 {
            return Ok(of);
        }
        // What it returns may follow from what it is given.
        let Some(pairs) = Self::matched(&signature, func.bound, given) else { return Ok(of) };
        let at = self.at(func.file, def)?;
        let mut names: Vec<(Name, Ty)> = Vec::new();
        let mut told = false;
        for (nth, param) in signature.params.iter().enumerate().skip(usize::from(func.bound)) {
            if param.stars > 0 {
                continue;
            }
            let known = match pairs.iter().find(|(known, _)| *known == nth) {
                Some(&(_, arg)) => {
                    let of = self.arg(given, arg)?;
                    self.wide(&of)?
                }
                None => match &param.value {
                    Some(value) => {
                        let of = self.value(value, &at)?;
                        self.wide(&of)?
                    }
                    None => Ty::Unknown,
                },
            };
            told |= known != Ty::Unknown;
            names.push((param.name.clone(), known));
        }
        if !told {
            return Ok(of);
        }
        self.sites += 1;
        let again = self.inferred(func.file, def, &At { given: Some(Site { names, known: RefCell::default() }.into()), ..at });
        self.sites -= 1;
        let again = Fill { vars: &vars, this: func.this.as_ref(), open: false }.of(&again?);
        Ok(if again == Ty::Never { of } else { again })
    }

    /// What a function returns, in terms of its type parameters and those of its class.
    fn returned(&mut self, file: i64, def: u32) -> Read<Ty> {
        self.keep(Key::Returned(file, def), |this| {
            let signature = this.signature(file, def)?;
            let at = this.at(file, def)?;
            if signature.returned.is_empty() {
                return this.inferred(file, def, &at);
            }
            let of = this.written(&signature.returned, &at)?;
            if signature.flags.contains('a') && !signature.flags.contains('y') { this.typing("Coroutine", vec![Ty::Any, Ty::Any, of]) } else { Ok(of) }
        })
    }

    fn inferred(&mut self, file: i64, def: u32, at: &At) -> Read<Ty> {
        let signature = self.signature(file, def)?;
        let has = |flag: char| signature.flags.contains(flag);
        let is = |name: &str| signature.decorators.iter().any(|decorator| decorator.rsplit('.').next() == Some(name));
        if file < 0 || has('x') || is("abstractmethod") || is("overload") {
            return Ok(Ty::Unknown);
        }
        let mut every = Vec::new();
        for value in &signature.returns {
            every.push(self.value(value, at)?);
        }
        if has('e') {
            every.push(Ty::None);
        }
        let returned = union(every);
        if has('y') {
            let mut every = Vec::new();
            for value in &signature.yields {
                every.push(self.value(value, at)?);
            }
            let of = union(every);
            return if has('a') { self.typing("AsyncGenerator", vec![of, Ty::Any]) } else { self.typing("Generator", vec![of, Ty::Any, returned]) };
        }
        if has('a') { self.typing("Coroutine", vec![Ty::Any, Ty::Any, returned]) } else { Ok(returned) }
    }

    /// An instance of a class called with these arguments.
    fn construct(&mut self, inner: &Ty, given: &mut Given) -> Read<Ty> {
        let (class, args) = match inner {
            Ty::Inst(class, args) => (*class, args.clone()),
            Ty::Union(parts) => {
                let mut every = Vec::new();
                for part in parts.iter() {
                    every.push(self.construct(part, given)?);
                }
                return Ok(union(every));
            }
            _ => return Ok(inner.clone()),
        };
        if class.0 < 0 {
            let name = self.name(class)?;
            if self.is_listed(class, "builtins", &name)? {
                match &*name {
                    "type" => return self.type_called(given),
                    "property" => return Ok(if given.args.is_empty() { Ty::Unknown } else { Ty::Property(self.arg(given, 0)?.into()) }),
                    "classmethod" | "staticmethod" if !given.args.is_empty() => {
                        let of = self.arg(given, 0)?;
                        return Ok(match &of {
                            Ty::Func(func) => Ty::Func(Func { kind: if &*name == "classmethod" { 'c' } else { 's' }, ..(**func).clone() }.into()),
                            _ => of,
                        });
                    }
                    _ => {}
                }
            }
        }
        let Some(info) = self.info(class)? else { return Ok(Ty::Unknown) };
        // A metaclass makes a class.
        if given.args.len() > 1 {
            let kind = self.listed("builtins", "type")?;
            if kind.map(|kind| self.below_class(class, kind)).transpose()?.flatten() == Some(true) {
                let made = self.type_called(given)?;
                if made != Ty::Unknown {
                    return Ok(made);
                }
            }
        }
        let this = Ty::Inst(class, info.params.iter().cloned().map(Ty::Var).collect());
        // `__new__` may give something else.
        if let Slot::At { of, .. } = self.slot(class, "__new__", None)? {
            if !self.is_listed(of, "builtins", "object")? {
                let Ty::Inst(_, own) = &this else { return Ok(Ty::Unknown) };
                if let Some(Ty::Func(func)) = self.of_class(class, own, &this, "__new__", false, None)? {
                    let made = self.invoke(&Func { bound: true, kind: 'c', ..(*func).clone() }, given)?;
                    match &made {
                        Ty::Inst(known, known_args) if *known == class => {
                            if !known_args.is_empty() && !known_args.iter().any(|one| *one == Ty::Unknown || has_vars(one)) {
                                return Ok(made);
                            }
                        }
                        Ty::Unknown | Ty::Never => {}
                        _ if partly_unknown(&made) => {}
                        _ => return Ok(made),
                    }
                }
            }
        }
        if info.params.is_empty() || !args.is_empty() {
            return Ok(inner.clone());
        }
        let Ty::Inst(_, own) = &this else { return Ok(Ty::Unknown) };
        let mut vars = Vec::new();
        if let Slot::At { of, .. } = self.slot(class, "__init__", None)? {
            if !self.is_listed(of, "builtins", "object")? {
                if let Some(Ty::Func(func)) = self.init(class, own, &this)? {
                    let def = if func.overloads.is_empty() { Picked::One(func.def) } else { self.chosen(&func, given)? };
                    if let Picked::One(def) = def {
                        vars = self.solve(&func, def, given)?.unwrap_or_default();
                        // What `self: C[int]` says of the class.
                        let signature = self.signature(func.file, def)?;
                        if let Some(of) = signature.params.first().and_then(|param| param.of.as_ref()) {
                            let at = self.at(func.file, def)?;
                            let of = self.written(of, &at)?;
                            let of = Fill { vars: &vars, this: None, open: true }.of(&of);
                            let mut said = Vec::new();
                            self.fit(&this, &of, &mut said, 0)?;
                            vars.splice(0..0, said.into_iter().filter(|(_, of)| !has_vars(of)));
                        }
                        // Parameters without written types stand for what they are given.
                        if let Some(pairs) = Self::matched(&signature, true, given).filter(|_| info.params.iter().any(|var| var.name.starts_with('^'))) {
                            for (param, arg) in pairs {
                                let name = format!("^{}", signature.params[param].name);
                                if let Some(var) = info.params.iter().find(|var| *var.name == *name) {
                                    let of = self.arg(given, arg)?;
                                    vars.push((var.clone(), self.wide(&of)?));
                                }
                            }
                        }
                    }
                }
            }
        }
        let args: Vec<Ty> = info
            .params
            .iter()
            .map(|var| match vars.iter().find(|(known, _)| known == var) {
                Some((_, of)) => Ok(of.clone()),
                None => self.unsaid(var),
            })
            .collect::<Read<_>>()?;
        Ok(Ty::Inst(class, args.into()))
    }

    /// `__init__` of a class with its own type parameters still open.
    fn init(&mut self, class: Class, own: &Rc<[Ty]>, this: &Ty) -> Read<Option<Ty>> {
        let Slot::At { of, args, defs, .. } = self.slot(class, "__init__", None)? else { return Ok(None) };
        if defs.is_empty() {
            return Ok(None);
        }
        let (Some(info), Some(found)) = (self.info(class)?, self.info(of)?) else { return Ok(None) };
        let pattern = Fill { vars: &self.filled(&info.params, own)?, this: None, open: true }.list(&args);
        let raw = self.symbol(of.0, &defs)?;
        let mut vars = self.filled(&found.params, &pattern)?;
        // The class's own type parameters are what the call settles.
        vars.retain(|(var, of)| *of != Ty::Var(var.clone()));
        Ok(match raw {
            Ty::Func(func) => Some(Ty::Func(Func { bound: true, this: Some(this.clone()), filled: vars, ..(*func).clone() }.into())),
            _ => None,
        })
    }

    /// `type(x)`, or a class made with `type(name, bases, members)`.
    fn type_called(&mut self, given: &mut Given) -> Read<Ty> {
        // `type(name, bases, members)`
        if given.args.len() > 1 {
            let Ty::Tuple(bases) = self.arg(given, 1)? else { return Ok(Ty::Unknown) };
            let bases: Vec<Ty> = bases.iter().map(|base| if let Ty::Type(of) = base { (**of).clone() } else { Ty::Unknown }).collect();
            return Ok(match &bases[..] {
                _ if bases.iter().all(|base| *base == Ty::Unknown) => Ty::Unknown,
                [base] => Ty::Type(base.clone().into()),
                _ => Ty::Type(Ty::Both(bases.into()).into()),
            });
        }
        if given.args.is_empty() {
            return Ok(Ty::Unknown);
        }
        let mut every = Vec::new();
        for part in each(&self.arg(given, 0)?) {
            every.push(match &part {
                Ty::Unknown | Ty::Any => Ty::Unknown,
                Ty::Type(inner) => match &**inner {
                    Ty::Inst(class, _) => self.meta(*class)?.map_or(Ty::Unknown, |meta| Ty::Type(Ty::Inst(meta, none()).into())),
                    _ => Ty::Unknown,
                },
                _ => Ty::Type(self.wide(&part)?.into()),
            });
        }
        Ok(union(every))
    }

    /// What can be called as its parameters and what it gives, with its type parameters open.
    fn as_callable(&mut self, of: &Ty) -> Read<Option<(Rc<Params>, Ty)>> {
        Ok(match of {
            Ty::Callable(params, returned) => Some((params.clone(), (**returned).clone())),
            Ty::Func(func) => {
                let def = func.overloads.first().copied().unwrap_or(func.def);
                let signature = self.signature(func.file, def)?;
                let at = self.at(func.file, def)?;
                let fill = Fill { vars: &func.filled, this: func.this.as_ref(), open: true };
                let mut list: Option<Vec<Ty>> = Some(Vec::new());
                let mut rest = None;
                for param in signature.params.iter().skip(usize::from(func.bound)) {
                    if param.stars > 0 {
                        // `*args: P.args` passes on what P stands for.
                        match param.of.as_ref().and_then(|of| of.strip_suffix(".args")) {
                            Some(of) => {
                                if let Ty::Var(var) = self.written(of, &at)? {
                                    rest = Some(var);
                                }
                            }
                            None if rest.is_none() => list = None,
                            None => {}
                        }
                        continue;
                    }
                    if param.named && param.value.is_some() {
                        continue;
                    }
                    let of = match &param.of {
                        Some(of) => fill.of(&self.written(of, &at)?),
                        None => Ty::Unknown,
                    };
                    if let Some(list) = &mut list {
                        list.push(of);
                    }
                }
                let returned = self.returned(func.file, def)?;
                Some((Params { list: list.map(Into::into), rest }.into(), fill.of(&returned)))
            }
            Ty::Lambda(lambda) => {
                let returned = self.value(&lambda.text.clone(), &lambda.at.clone())?;
                Some((Params { list: None, rest: None }.into(), returned))
            }
            Ty::Type(inner) => match &**inner {
                Ty::Unknown => None,
                inner => Some((Params { list: None, rest: None }.into(), inner.clone())),
            },
            Ty::Inst(..) => match self.member_of(of, "__call__")? {
                Some(method) if method != *of && method != Ty::Unknown => self.as_callable(&method)?,
                _ => None,
            },
            Ty::Union(parts) => {
                for part in parts.iter() {
                    if let Some(found) = self.as_callable(part)? {
                        return Ok(Some(found));
                    }
                }
                None
            }
            _ => None,
        })
    }

    /// The type arguments `of` gives ancestor `class`. None: `class` is not above it. Some(None): that is not known.
    fn upcast(&mut self, of: &Ty, class: Class) -> Read<Option<Option<Rc<[Ty]>>>> {
        let (from, args) = match of {
            Ty::Inst(from, args) => (*from, args.clone()),
            Ty::Str(_) | Ty::Int(_) | Ty::Bool(_) => {
                let of = self.wide(of)?;
                return self.upcast(&of, class);
            }
            Ty::Tuple(parts) => {
                let of = self.builtin("tuple", vec![union(parts.iter().cloned())])?;
                return self.upcast(&of, class);
            }
            Ty::Var(var) => match self.bound(var)? {
                Ty::Inst(from, args) => (from, args),
                _ => return Ok(None),
            },
            Ty::Type(inner) => {
                let meta = match &**inner {
                    Ty::Inst(class, _) => self.meta(*class)?,
                    _ => self.listed("builtins", "type")?,
                };
                match meta {
                    Some(meta) => (meta, none()),
                    None => return Ok(Some(None)),
                }
            }
            Ty::Both(parts) => {
                for part in parts.iter() {
                    if let Some(found) = self.upcast(part, class)? {
                        return Ok(Some(found));
                    }
                }
                return Ok(None);
            }
            Ty::Unknown | Ty::Any => return Ok(Some(None)),
            _ => return Ok(None),
        };
        if from == class {
            return Ok(Some(Some(args)));
        }
        let Some(info) = self.info(from)? else { return Ok(Some(None)) };
        if let Some((_, pattern)) = info.order.iter().flatten().find(|(known, _)| *known == class) {
            return Ok(Some(Some(Fill { vars: &self.filled(&info.params, &args)?, this: None, open: false }.list(pattern))));
        }
        Ok(if info.order.iter().any(Option::is_none) { Some(None) } else { None })
    }

    /// The members a protocol asks for.
    fn asked(&mut self, class: Class) -> Read<Vec<Name>> {
        let Some(info) = self.info(class)? else { return Ok(Vec::new()) };
        let mut names = Vec::new();
        for (of, _) in info.order.iter().flatten() {
            if self.is_listed(*of, "builtins", "object")? {
                continue;
            }
            let file = self.file(of.0)?;
            names.extend(file.inside.get(&(of.1 + 1)).into_iter().flat_map(|names| names.keys().cloned()));
            names.extend(self.info(*of)?.iter().flat_map(|info| info.fields.keys().cloned().collect::<Vec<_>>()));
        }
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn is_protocol(&mut self, class: Class) -> Read<bool> {
        Ok(self.info(class)?.is_some_and(|info| info.protocol))
    }

    /// Settles the type parameters in `pattern` by a value of type `of`.
    fn fit(&mut self, pattern: &Ty, of: &Ty, out: &mut Filled, depth: usize) -> Read<()> {
        if !has_vars(pattern) || depth > 6 {
            return Ok(());
        }
        match (pattern, of) {
            (Ty::Var(var), _) => {
                if var.this.is_some() || *of == *pattern {
                    return Ok(());
                }
                let of = self.wide(of)?;
                match out.iter().position(|(known, _)| known == var) {
                    None => out.push((var.clone(), of)),
                    Some(at) => {
                        let known = out[at].1.clone();
                        if known == Ty::Unknown {
                            out[at].1 = of;
                        } else if of != Ty::Unknown && self.fits(&known, &of, 1)? != Fit::Yes {
                            out[at].1 = if self.fits(&of, &known, 1)? == Fit::Yes { of } else { union([known, of]) };
                        }
                    }
                }
            }
            (Ty::Union(parts), _) => {
                // What the other parts take is not the type parameter's.
                let mut left = Vec::new();
                for one in each(of) {
                    let mut taken = false;
                    for part in parts.iter().filter(|part| !matches!(part, Ty::Var(_))) {
                        if one != Ty::Unknown && one != Ty::Any && self.fits(part, &one, depth + 1)? == Fit::Yes {
                            self.fit(part, &one, out, depth + 1)?;
                            taken = true;
                            break;
                        }
                    }
                    if !taken {
                        left.push(one);
                    }
                }
                if !left.is_empty() {
                    let left = union(left);
                    let mut vars = parts.iter().filter(|part| matches!(part, Ty::Var(_))).peekable();
                    if vars.peek().is_none() {
                        for part in parts.iter() {
                            self.fit(part, &left, out, depth + 1)?;
                        }
                    }
                    for part in vars {
                        self.fit(part, &left, out, depth + 1)?;
                    }
                }
            }
            (_, Ty::Union(every)) => {
                for one in every.iter() {
                    self.fit(pattern, one, out, depth + 1)?;
                }
            }
            (Ty::Type(pattern), Ty::Type(of)) => self.fit(pattern, of, out, depth + 1)?,
            (Ty::Tuple(patterns), Ty::Tuple(every)) if patterns.len() == every.len() => {
                for (pattern, one) in patterns.iter().zip(every.iter()) {
                    self.fit(pattern, one, out, depth + 1)?;
                }
            }
            (Ty::Callable(params, returned), _) => {
                let Some((known, gives)) = self.as_callable(of)? else { return Ok(()) };
                if let (Some(patterns), Some(every)) = (&params.list, &known.list) {
                    for (pattern, one) in patterns.iter().zip(every.iter()).filter(|(_, one)| **one != Ty::Unknown) {
                        self.fit(pattern, one, out, depth + 1)?;
                    }
                }
                if let Some(rest) = params.rest.as_ref().filter(|rest| !out.iter().any(|(var, _)| var == *rest)) {
                    let taken = params.list.as_ref().map_or(0, |list| list.len());
                    let list = known.list.as_ref().map(|list| list.iter().skip(taken).cloned().collect());
                    out.push((rest.clone(), Ty::Callable(Params { list, rest: known.rest.clone() }.into(), Ty::Unknown.into())));
                }
                self.fit(returned, &gives, out, depth + 1)?;
            }
            (Ty::Inst(class, args), _) => {
                if let Some(found) = self.upcast(of, *class)? {
                    if let Some(found) = found {
                        for (pattern, one) in args.iter().zip(found.iter()) {
                            self.fit(pattern, one, out, depth + 1)?;
                        }
                    }
                } else if self.is_protocol(*class)? {
                    for name in self.asked(*class)? {
                        let (Some(pattern), Some(one)) = (self.member_of(pattern, &name)?, self.member_of(of, &name)?) else { continue };
                        match (self.as_callable(&pattern)?, self.as_callable(&one)?) {
                            (Some((_, pattern)), Some((_, one))) => self.fit(&pattern, &one, out, depth + 1)?,
                            (None, _) => self.fit(&pattern, &one, out, depth + 1)?,
                            _ => {}
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Whether a value of type `of` can be given where `to` is asked for.
    fn fits(&mut self, to: &Ty, of: &Ty, depth: usize) -> Read<Fit> {
        if depth > 6 {
            return Ok(Fit::Maybe);
        }
        if to == of {
            return Ok(Fit::Yes);
        }
        Ok(match (to, of) {
            (Ty::Unknown | Ty::Any, _) | (_, Ty::Never) => Fit::Yes,
            (_, Ty::Unknown | Ty::Any) => Fit::Maybe,
            (_, Ty::Union(every)) => {
                let mut worst = Fit::Yes;
                for one in every.iter() {
                    worst = worst.min(self.fits(to, one, depth + 1)?);
                }
                worst
            }
            (Ty::Union(every), _) => {
                let mut best = Fit::No;
                for one in every.iter() {
                    best = best.max(self.fits(one, of, depth + 1)?);
                }
                best
            }
            (Ty::Var(var), _) => match self.bound(var)? {
                Ty::Unknown => Fit::Yes,
                bound => self.fits(&bound, of, depth + 1)?,
            },
            (Ty::Inst(class, _), _) if self.is_listed(*class, "builtins", "object")? => Fit::Yes,
            (_, Ty::Var(var)) => match self.bound(var)? {
                Ty::Unknown => Fit::No,
                bound => self.fits(to, &bound, depth + 1)?,
            },
            (Ty::Type(to), Ty::Type(of)) => self.fits(to, of, depth + 1)?,
            (Ty::Tuple(asked), Ty::Tuple(every)) => {
                let mut worst = if asked.len() == every.len() { Fit::Yes } else { Fit::No };
                for (to, of) in asked.iter().zip(every.iter()) {
                    worst = worst.min(self.fits(to, of, depth + 1)?);
                }
                worst
            }
            (Ty::Callable(params, returned), _) => match self.as_callable(of)? {
                Some((known, gives)) => {
                    // A function that needs more arguments, or takes fewer, is not what is asked for.
                    let count = match (&params.list, &known.list, of) {
                        (Some(asked), Some(list), Ty::Func(_)) if params.rest.is_none() && known.rest.is_none() => asked.len() >= list.len(),
                        _ => true,
                    };
                    if !count { Fit::No } else { self.fits(returned, &gives, depth + 1)?.max(Fit::Maybe) }
                }
                None => match of {
                    Ty::Inst(class, _) if self.info(*class)?.is_none_or(|info| info.order.iter().any(Option::is_none)) => Fit::Maybe,
                    _ => Fit::No,
                },
            },
            (Ty::Inst(class, args), _) => match self.upcast(of, *class)? {
                Some(Some(found)) => {
                    let mut worst = Fit::Yes;
                    for (to, of) in args.iter().zip(found.iter()) {
                        worst = worst.min(self.fits(to, of, depth + 1)?);
                    }
                    worst
                }
                Some(None) => Fit::Maybe,
                None if self.is_listed(*class, "builtins", "float")? || self.is_listed(*class, "builtins", "complex")? => {
                    let int = self.listed("builtins", "int")?;
                    let float = self.listed("builtins", "float")?;
                    let mut found = Fit::No;
                    for number in [int, float].into_iter().flatten() {
                        if self.upcast(of, number)?.is_some() {
                            found = Fit::Yes;
                        }
                    }
                    found
                }
                None if self.is_protocol(*class)? => {
                    for name in self.asked(*class)? {
                        if self.member_of(of, &name)?.is_none() {
                            return Ok(Fit::No);
                        }
                    }
                    Fit::Yes
                }
                None => Fit::No,
            },
            _ => Fit::No,
        })
    }

    /// Parameter `nth` of what argument `argument` of call `call` is for.
    fn handed(&mut self, at: &At, call: &str, argument: &str, nth: usize) -> Read<Ty> {
        let Some(text) = call.parse::<usize>().ok().and_then(|call| at.calls.get(call)).cloned() else { return Ok(Ty::Unknown) };
        let (of, args) = halves(&text);
        let of = self.value(of, at)?;
        let mut given = given(args, at);
        let place = match argument.parse::<usize>() {
            Ok(place) => Some(place),
            Err(_) => given.args.iter().position(|arg| arg.name == Some(argument)),
        };
        let Some(place) = place.filter(|&place| place < given.args.len()) else { return Ok(Ty::Unknown) };
        let func = match &of {
            Ty::Func(func) => func.clone(),
            Ty::Type(inner) => {
                let Ty::Inst(class, _) = &**inner else { return Ok(Ty::Unknown) };
                let Some(own) = self.bound_args(*class)? else { return Ok(Ty::Unknown) };
                match self.init(*class, &own, &Ty::Inst(*class, own.clone()))? {
                    Some(Ty::Func(func)) => func,
                    _ => return Ok(Ty::Unknown),
                }
            }
            Ty::Callable(params, _) => {
                let expected = params.list.as_ref().and_then(|list| list.get(place)).cloned().unwrap_or(Ty::Unknown);
                return Ok(self.nth_parameter(&expected, nth));
            }
            Ty::Inst(..) | Ty::Var(_) => match self.member_of(&of, "__call__")? {
                Some(Ty::Func(func)) => func,
                _ => return Ok(Ty::Unknown),
            },
            _ => return Ok(Ty::Unknown),
        };
        let defs = if func.overloads.is_empty() { Rc::from([func.def]) } else { func.overloads.clone() };
        for &def in defs.iter() {
            let signature = self.signature(func.file, def)?;
            let Some(pairs) = Self::matched(&signature, func.bound, &given) else { continue };
            let Some(&(param, _)) = pairs.iter().find(|(_, arg)| *arg == place) else { continue };
            let Some(of) = &signature.params[param].of else { continue };
            let there = self.at(func.file, def)?;
            let of = self.written(of, &there)?;
            let mut vars = Vec::new();
            let fill = Fill { vars: &func.filled, this: func.this.as_ref(), open: true };
            for &(param, arg) in &pairs {
                let Some(of) = signature.params[param].of.as_ref().filter(|_| arg != place && !given.args[arg].text.starts_with("!l(")) else { continue };
                let pattern = fill.of(&self.written(of, &there)?);
                let of = self.arg(&mut given, arg)?;
                self.fit(&pattern, &of, &mut vars, 0)?;
            }
            vars.extend(func.filled.iter().cloned());
            let fill = Fill { vars: &vars, this: func.this.as_ref(), open: false };
            // What stands before an unknown ParamSpec (`Concatenate[A, P]`) is lost once the whole is filled in.
            return Ok(match self.nth_parameter(&of, nth) {
                Ty::Unknown => self.nth_parameter(&fill.of(&of), nth),
                written => fill.of(&written),
            });
        }
        Ok(Ty::Unknown)
    }

    fn nth_parameter(&self, of: &Ty, nth: usize) -> Ty {
        let every = each(of);
        let list = every.iter().find_map(|part| match part {
            Ty::Callable(params, _) => params.list.clone(),
            _ => None,
        });
        list.and_then(|list| list.get(nth).cloned()).unwrap_or(Ty::Unknown)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A slip in the library would show only as links that are missing.
    #[test]
    fn the_library_reads_without_errors_and_knows_every_name_it_writes() {
        let db = Connection::open_in_memory().unwrap();
        let mut rules = Rules::new(&db);
        let builtins = library()["builtins"].0;
        let mut unknown = Vec::new();
        for (module, (file, source)) in library() {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&tree_sitter_python::LANGUAGE.into()).unwrap();
            assert!(!parser.parse(source, None).unwrap().root_node().has_error(), "{module}");
            let defs = &library_read(*file).defs;
            for def in defs {
                let written = split(&def.written, ';')[2..].join(";");
                for name in crate::python_refresh::plain_names(&written) {
                    // A class gives members other names (`write = feed`).
                    let member = ["self", "cls", "metacls", "_Form"].contains(&name) || defs.iter().any(|def| def.above.is_some() && def.name == name);
                    if !member && rules.place(*file, name).unwrap().is_none() && rules.place(builtins, name).unwrap().is_none() {
                        unknown.push(format!("{module}.{}: {name}", def.name));
                    }
                }
            }
        }
        unknown.sort();
        assert_eq!(unknown, [] as [String; 0]);
    }
}
