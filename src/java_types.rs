//! Java: the method a call refers to, by the types the code writes (`Symbol::written`, `Call::expr`; `java.rs` says how they are written).
//!
//! `settle` answers the calls the other passes of `through_type` (query.rs) left unlinked. It reads the type of an expression as the Java Language Specification gives it, with type arguments:
//! a method's return type for the receiver's type arguments, type parameters inferred from the arguments and, for what a lambda takes, from what the call is made for (JLS 18), a lambda parameter from the functional interface it is made for.
//! - A generic call passed as an argument keeps the type arguments open that only its parameter decides (`Ty::Above`). Values are read downwards and what they are made for upwards, so neither waits for the other.
//! - Every relation between types is true, false or unknown. When an unknown one could change the answer, no method is chosen and the value has no known type.
//! - Types outside the repository are known when `rules/java-library.txt` lists them (the public API of the JDK and of some published libraries). Any other outside type has unknown members.
//! - Methods are chosen as JLS 15.12.2 does: strict, then loose, then variable arity; then the most specific.
//! - A link follows the user's rules in `inherited` (query.rs): no link when the class chain reaches a class nothing here knows, unless the class at its start declares the only method of that name.
//!   A class `rules/java-library.txt` lists is known: its public and protected methods are all there, and no others can be called.
//!
//! These read only rows `shape` (index.rs) covers, so the answer does not depend on which calls are judged together.
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use rusqlite::{Connection, OptionalExtension, params};

use crate::hierarchy::On;
use crate::lang::JAVA_BOXES;
use crate::properties::Held;

const LIBRARY: &str = include_str!("../rules/java-library.txt");
const KINDS: &str = "('class', 'interface', 'enum', 'record', 'annotation')";
/// Values nest only as deep as code does; the limit guards the stack.
const DEEPEST: usize = 48;

type Args = Rc<[Ty]>;

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Id {
    /// A type of the repository: (file, `Declared::key`), or (file, `#L.M:Type`) for an anonymous class.
    /// An intersection type is (file, `&key of the class around&A&B`), of file 0 when the list writes it. Its one type argument is its first part.
    Repo(i64, Rc<str>),
    /// A type of `LIBRARY`, by position.
    Library(usize),
    /// Any other type outside the repository, by the name known.
    Outside(Rc<str>),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Ty {
    Unknown,
    Null,
    Primitive(&'static str),
    /// No arguments: a type without type parameters, or a raw one.
    Class(Id, Args),
    Array(Rc<Ty>),
    /// A type variable in scope where the call stands: `%` or `^`, its name, its bound when read.
    Variable(char, Rc<str>, Option<Rc<Ty>>),
    /// A type parameter of the method being called.
    Infer(Rc<str>),
    /// A type parameter of a method compared with, which any type within its bound fits.
    Any(Option<Rc<Ty>>),
    /// `? extends` (`+`) or `? super` (`-`).
    Wild(char, Rc<Ty>),
    /// A type above all of these, any one when there are none: of `c ? a : b`, or a type argument that what a call is made for still decides (`List.of(a)`, JLS 15.12).
    Above(Rc<[Ty]>),
}

struct LibraryType {
    kind: &'static str,
    name: &'static str,
    vars: &'static str,
    above: &'static str,
    members: Vec<&'static str>,
}

struct Library {
    types: Vec<LibraryType>,
    by_name: HashMap<&'static str, usize>,
    packages: HashSet<&'static str>,
    object: usize,
}

fn library() -> &'static Library {
    static READ: OnceLock<Library> = OnceLock::new();
    READ.get_or_init(|| {
        let mut types: Vec<LibraryType> = Vec::new();
        for line in LIBRARY.lines() {
            match line.strip_prefix('#') {
                Some(head) => {
                    let mut parts = head.splitn(3, ' ');
                    let (kind, name, above) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                    let (name, vars) = name.find('<').map_or((name, ""), |at| (&name[..at], &name[at..]));
                    types.push(LibraryType { kind, name, vars, above, members: Vec::new() });
                }
                None => types.last_mut().into_iter().for_each(|of| of.members.push(line)),
            }
        }
        let by_name: HashMap<&str, usize> = types.iter().enumerate().map(|(at, of)| (of.name, at)).collect();
        let packages = types.iter().filter_map(|of| of.name.rsplit_once('.')).map(|(package, _)| package).collect();
        let object = by_name.get("java.lang.Object").copied().unwrap_or(0);
        Library { types, by_name, packages, object }
    })
}

/// Whether java.lang has a type of this name.
pub(crate) fn java_lang(name: &str) -> bool {
    library().by_name.contains_key(format!("java.lang.{name}").as_str())
}

fn listed(name: &str, args: Vec<Ty>) -> Ty {
    library().by_name.get(name).map_or(Ty::Unknown, |&at| Ty::Class(Id::Library(at), args.into()))
}

fn object() -> Ty {
    Ty::Class(Id::Library(library().object), Rc::new([]))
}

fn is_object(of: &Ty) -> bool {
    matches!(of, Ty::Class(Id::Library(at), _) if *at == library().object)
}

fn boxed(of: &str) -> Ty {
    JAVA_BOXES.iter().find(|(primitive, _)| *primitive == of).map_or(Ty::Unknown, |(_, name)| listed(name, Vec::new()))
}

fn unboxed(of: &Ty) -> Option<&'static str> {
    let Ty::Class(Id::Library(at), _) = of else { return None };
    JAVA_BOXES.iter().find(|(_, name)| *name == library().types[*at].name).map(|(primitive, _)| *primitive)
}

/// JLS 5.1.2 widening primitive conversion, which is also primitive subtyping (JLS 4.10.1).
fn widens(from: &str, to: &str) -> bool {
    let wider: &[&str] = match from {
        "byte" => &["short", "int", "long", "float", "double"],
        "short" | "char" => &["int", "long", "float", "double"],
        "int" => &["long", "float", "double"],
        "long" => &["float", "double"],
        "float" => &["double"],
        _ => &[],
    };
    from == to || wider.contains(&to)
}

/// Every package of the repository with its files.
fn packages(db: &Connection) -> rusqlite::Result<HashMap<String, Vec<i64>>> {
    let mut found: HashMap<String, Vec<i64>> = HashMap::new();
    for row in db.prepare_cached("SELECT local, file FROM export WHERE name = '' AND local IS NOT NULL")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
        let (package, file): (String, i64) = row?;
        found.entry(package).or_default().push(file);
    }
    Ok(found)
}

/// The files among `among` that declare top-level type `name`.
fn declaring(db: &Connection, among: &[i64], name: &str) -> rusqlite::Result<Vec<i64>> {
    // From the name: few files declare one type, a package may have hundreds.
    let mut found: Vec<i64> = db
        .prepare_cached(&format!("SELECT e.file FROM symbol s CROSS JOIN export e ON e.file = s.file AND e.name = s.name AND e.from_name IS NULL WHERE s.name = ?1 AND s.kind IN {KINDS} GROUP BY e.rowid"))?
        .query_map([name], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    found.retain(|file| among.contains(file));
    Ok(found)
}

/// Splits at `by` outside parentheses.
fn split(text: &str, by: char) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0, 0);
    for (at, c) in text.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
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

/// An expression's letter and what is in its parentheses.
fn opened(expr: &str) -> (char, &str) {
    let letter = expr.chars().next().unwrap_or('u');
    (letter, expr.get(2..expr.len().saturating_sub(1)).unwrap_or(""))
}

/// A type a file declares, or a method that declares local types: they are found from inside it as member types are from inside a class.
struct Declared {
    id: i64,
    /// Empty for a method.
    name: Rc<str>,
    /// Its name, or name@id for a method and for one of several types of that name.
    key: Rc<str>,
    /// The key of the innermost one around it.
    around: Option<Rc<str>>,
    /// Declared in a method or a block, so no other place names it.
    local: bool,
    lines: (i64, i64),
    /// No other type of its name shares a line with it, so lines tell whose a member is.
    apart: bool,
}

/// Where written names are resolved.
#[derive(Clone)]
enum Scope {
    /// In a file, inside a class (whose inherited member types come first).
    File(i64, Option<Rc<str>>),
    Library,
}

struct Info {
    kind: String,
    vars: Vec<(Rc<str>, Ty)>,
    superclass: Option<Ty>,
    interfaces: Vec<Ty>,
    /// Field name → (type as written, which component of a record it is).
    fields: HashMap<String, (String, Option<usize>)>,
    scope: Scope,
}

/// A type's ancestors, with type arguments in terms of its own type variables.
#[derive(Default)]
struct Lineage {
    chain: Vec<(Id, Args)>,
    interfaces: Vec<(Id, Args)>,
    /// The class of the chain that is outside the repository and not in `LIBRARY`: its position. It is the last one read.
    leaves: Option<usize>,
    /// An ancestor whose members are unknown: a class, an interface, one that may be in the repository.
    unread_class: bool,
    unread_interface: bool,
    unread_here: bool,
}

struct Method {
    id: Option<i64>,
    vars: Vec<(Rc<str>, Ty)>,
    params: Vec<Ty>,
    rest: bool,
    returns: Ty,
    fixed: bool,
    bare: bool,
    access: char,
    /// The parameter list was read.
    read: bool,
}

#[derive(Clone)]
struct Candidate {
    method: Rc<Method>,
    owner: Id,
    params: Vec<Ty>,
    returns: Ty,
    vars: Vec<(Rc<str>, Ty)>,
    in_chain: bool,
    /// Two unrelated interfaces declare it.
    doubled: bool,
}

struct Members {
    candidates: Vec<Candidate>,
    /// A type has a method of that name, whatever its count.
    named: bool,
    /// Members were not all read.
    unread: bool,
}

struct Choice {
    candidate: Candidate,
    link: Option<i64>,
}

struct Row {
    file: i64,
    name: String,
    target: Option<i64>,
    expr: Option<Rc<str>>,
    within: Option<Rc<str>>,
}

/// The written type a call makes.
fn made(row: &Row) -> Option<&str> {
    match opened(split(row.expr.as_deref()?, '|')[0]) {
        ('k', of) => Some(of),
        _ => None,
    }
}

enum Argument<'e> {
    Value(Ty),
    Lambda { kind: char, count: usize, typed: bool, values: Vec<&'e str> },
    Reference { of: &'e str, name: &'e str },
}

/// A lambda or a method reference passed for a parameter that mentions type parameters of the called method.
struct Function<'e> {
    piece: &'e str,
    of: Ty,
    /// What its functional interface takes and returns.
    function: Option<(Vec<Ty>, Ty)>,
    /// The type parameters that must be known to read it, and those it then says something about.
    needs: HashSet<Rc<str>>,
    gives: HashSet<Rc<str>>,
}

/// How an expression's value is read. A lambda's written body has a type only once its parameters have, and those may come from what the expression around it is made for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Reading {
    /// It is made for nothing: a call is made on it, or a `var` holds it.
    Alone,
    /// An argument, as far as it says itself. A lambda whose parameters what the argument is made for still decides is left out: Java leaves it out to choose the method (JLS 15.12.2.2).
    /// So choosing a method never asks for something that depends on the choice.
    Own,
    /// An argument, with those lambdas.
    Whole,
}

/// What `infer` is asked for.
enum Sought<'t> {
    /// The value of the call, made for `to` when that is given.
    Value(Reading, Option<&'t Ty>),
    /// What argument `.0` is made for: to be left open where that may still change (`.1`), or for the parameters of the lambda it is.
    Argument(usize, bool),
}

#[derive(Default)]
struct Bounds {
    equal: Vec<Ty>,
    lower: Vec<Ty>,
    upper: Vec<Ty>,
    unknown: bool,
    /// What the call is made for could say more, and was not read.
    left: bool,
}

type Solved = HashMap<Rc<str>, Bounds>;

pub(crate) struct Rules<'a> {
    db: &'a Connection,
    names: HashMap<(i64, Option<Rc<str>>, String), Option<Id>>,
    infos: HashMap<Id, Option<Rc<Info>>>,
    lineages: HashMap<Id, Rc<Lineage>>,
    methods: HashMap<(Id, String), Rc<Vec<Rc<Method>>>>,
    rows: HashMap<i64, Option<Rc<Row>>>,
    ordinals: HashMap<i64, Rc<Vec<i64>>>,
    choices: HashMap<i64, Option<Rc<Choice>>>,
    /// The type an unchosen call has all the same (`shared`): of the last `pick`, and by call.
    alike: Option<Ty>,
    undecided: HashMap<i64, Ty>,
    /// The flag says that a lambda was left out (`Reading::Own`).
    values: HashMap<(i64, Reading), (Ty, bool)>,
    /// What `wanted` found, by its call, argument and `open`.
    asked: HashMap<(i64, usize, bool), Ty>,
    packages: HashMap<i64, Option<String>>,
    /// Package name → its files.
    files: Option<HashMap<String, Vec<i64>>>,
    types: HashMap<i64, Rc<[Declared]>>,
    named: HashMap<String, bool>,
    declared: HashMap<String, bool>,
    depth: usize,
    /// `DEEPEST` stopped a reading: what comes of it is not kept.
    cut: bool,
    /// A lambda was left out of the value being read.
    apart: bool,
}

type Read<T> = rusqlite::Result<T>;

/// The lines and the type of `#L.M:Type` (java.rs).
fn declared_on(name: &str) -> Option<(Vec<i64>, &str)> {
    let (lines, of) = name.strip_prefix('#')?.split_once(':')?;
    Some((lines.split('.').map(str::parse).collect::<Result<_, _>>().ok()?, of))
}

fn holds(outer: (i64, i64), inner: (i64, i64)) -> bool {
    outer.0 <= inner.0 && inner.1 <= outer.1
}

/// The innermost of `types` around something at `lines` whose holder is named `container`. No type has that name when it is in an anonymous class: then it is the innermost of all.
fn innermost<'t>(types: &'t [Declared], container: &str, lines: (i64, i64)) -> Option<&'t Declared> {
    let around = || types.iter().rev().filter(|of| holds(of.lines, lines));
    around().find(|of| *of.name == *container).or_else(|| around().next())
}

fn all(each: impl IntoIterator<Item = Option<bool>>) -> Option<bool> {
    let mut known = Some(true);
    for one in each {
        match one {
            Some(false) => return Some(false),
            None => known = None,
            Some(true) => {}
        }
    }
    known
}

/// Replaces type variables. `with` gives a class variable (`%`) or a parameter of the called method (`^`) its type.
fn filled(of: &Ty, with: &dyn Fn(char, &str) -> Option<Ty>) -> Ty {
    match of {
        Ty::Variable('%', name, None) => with('%', name).unwrap_or_else(|| of.clone()),
        Ty::Infer(name) => with('^', name).unwrap_or_else(|| of.clone()),
        Ty::Class(id, args) if !args.is_empty() => Ty::Class(id.clone(), args.iter().map(|arg| filled(arg, with)).collect()),
        Ty::Array(inner) => match filled(inner, with) {
            Ty::Unknown => Ty::Unknown,
            Ty::Wild(_, inner) => Ty::Array(inner),
            inner => Ty::Array(Rc::new(inner)),
        },
        Ty::Wild(mark, inner) => match filled(inner, with) {
            Ty::Unknown => Ty::Unknown,
            // `? extends (? extends B)` is `? extends B`; the capture of a wildcard under the other kind stays nested and is only unwrapped.
            Ty::Wild(other, inner) if other == *mark => Ty::Wild(other, inner),
            inner => Ty::Wild(*mark, Rc::new(inner)),
        },
        _ => of.clone(),
    }
}

/// What a wildcard stands for as a value: its bound.
fn plain(of: &Ty) -> Ty {
    match of {
        Ty::Wild(_, inner) => plain(inner),
        _ => of.clone(),
    }
}

/// The type of a value whose type is `of`: a `? super` wildcard's value is only an Object.
fn upper(of: &Ty) -> Ty {
    match of {
        Ty::Wild('+', inner) => upper(inner),
        Ty::Wild(..) => object(),
        _ => of.clone(),
    }
}

fn mentions(of: &Ty) -> bool {
    match of {
        Ty::Infer(_) => true,
        Ty::Class(_, args) => args.iter().any(mentions),
        Ty::Array(inner) | Ty::Wild(_, inner) => mentions(inner),
        _ => false,
    }
}

/// The type parameters of the called method a type mentions.
fn named(of: &Ty, out: &mut HashSet<Rc<str>>) {
    match of {
        Ty::Infer(name) => drop(out.insert(name.clone())),
        Ty::Class(_, args) => args.iter().for_each(|arg| named(arg, out)),
        Ty::Array(inner) | Ty::Wild(_, inner) => named(inner, out),
        _ => {}
    }
}

/// Whether a type has a part that is not known or that what it is made for still decides.
fn unsettled(of: &Ty) -> bool {
    match of {
        Ty::Unknown | Ty::Above(_) => true,
        Ty::Class(_, args) => args.iter().any(unsettled),
        Ty::Array(inner) | Ty::Wild(_, inner) => unsettled(inner),
        _ => false,
    }
}

fn left(of: &Ty, solved: &mut Solved) {
    let mut names = HashSet::new();
    named(of, &mut names);
    names.into_iter().for_each(|name| solved.entry(name).or_default().left = true);
}

fn given(vars: &[(Rc<str>, Ty)], args: &Args) -> impl Fn(char, &str) -> Option<Ty> {
    let map: HashMap<Rc<str>, Ty> = vars
        .iter()
        .enumerate()
        .map(|(at, (name, bound))| {
            let of = match args.get(at) {
                Some(of) if args.len() == vars.len() => of.clone(),
                // Type arguments not written (`<*>`, one for all of them).
                _ if !args.is_empty() => Ty::Unknown,
                // Raw: the erasure of the bound.
                _ => match bound {
                    Ty::Class(id, _) => Ty::Class(id.clone(), Rc::new([])),
                    _ => Ty::Unknown,
                },
            };
            (name.clone(), of)
        })
        .collect();
    move |mark, name| if mark == '%' { map.get(name).cloned() } else { None }
}

impl<'a> Rules<'a> {
    pub(crate) fn new(db: &'a Connection) -> Self {
        Rules {
            db,
            names: HashMap::new(),
            infos: HashMap::new(),
            lineages: HashMap::new(),
            methods: HashMap::new(),
            rows: HashMap::new(),
            ordinals: HashMap::new(),
            choices: HashMap::new(),
            alike: None,
            undecided: HashMap::new(),
            values: HashMap::new(),
            asked: HashMap::new(),
            packages: HashMap::new(),
            files: None,
            types: HashMap::new(),
            named: HashMap::new(),
            declared: HashMap::new(),
            depth: 0,
            cut: false,
            apart: false,
        }
    }

    /// The definition call `call` refers to, when these rules decide it. `new T()` refers to T, whichever constructor it is.
    pub(crate) fn link(&mut self, call: i64) -> Read<Option<i64>> {
        let row = self.row(call)?;
        if let Some((row, of)) = row.as_ref().and_then(|row| Some((row, made(row)?))) {
            let Ty::Class(Id::Repo(file, key), _) = self.created(row, of)? else { return Ok(None) };
            return Ok(self.types(file)?.iter().find(|of| of.key == key).map(|of| of.id));
        }
        Ok(self.choose(call)?.and_then(|choice| choice.link))
    }

    /// The method call `call` runs, or one that overrides it: a link does not tell overloads apart.
    pub(crate) fn chosen(&mut self, call: i64) -> Read<Option<i64>> {
        Ok(self.choose(call)?.and_then(|choice| choice.candidate.method.id))
    }

    /// Whether call `call`, which `link` found nothing for, is of a method from outside the repository: the type it is made on has or may have the method there, and no type here that is on the way does.
    pub(crate) fn outside(&mut self, call: i64) -> Read<bool> {
        let before = std::mem::replace(&mut self.cut, false);
        let found = self.outside_read(call)?;
        Ok(!std::mem::replace(&mut self.cut, before) && found)
    }

    fn outside_read(&mut self, call: i64) -> Read<bool> {
        if let Some(choice) = self.choose(call)? {
            return Ok(matches!(choice.candidate.owner, Id::Library(_)));
        }
        let Some(row) = self.row(call)? else { return Ok(false) };
        let expr = row.expr.clone().unwrap_or_default();
        let on = split(&expr, '|')[0];
        if matches!(opened(on).0, 'b' | 'k') {
            return Ok(false);
        }
        let of = self.eval(&row, on, Reading::Alone)?.0;
        let Some((id, args)) = self.instance(&of) else { return Ok(false) };
        let lineage = self.lineage(&id)?;
        if lineage.unread_here {
            return Ok(false);
        }
        let candidates = self.members(&id, &args, &row.name, row.file)?.candidates;
        Ok(candidates.iter().all(|one| matches!(one.owner, Id::Library(_))) && (!candidates.is_empty() || lineage.unread_class || lineage.unread_interface))
    }

    /// What call `call` is made on.
    pub(crate) fn made_on(&mut self, call: i64) -> Read<On> {
        let Some(row) = self.row(call)? else { return Ok(On::Unknown) };
        let expr = row.expr.clone().unwrap_or_default();
        let on = split(&expr, '|')[0];
        let of = match opened(on) {
            ('x', _) => return Ok(On::Itself),
            // The innermost class around that has the method, as in `choose_bare`.
            ('b', levels) => {
                let mut found = None;
                for level in levels.split(';').filter_map(|level| level.strip_prefix("C:")) {
                    let of = self.parse(&Scope::File(row.file, row.within.clone()), &format!("{level}<@>"), false)?;
                    let Some((id, args)) = self.instance(&of) else { break };
                    if self.members(&id, &args, &row.name, row.file)?.named {
                        found = Some(id);
                        break;
                    }
                }
                found
            }
            _ => match self.eval(&row, on, Reading::Alone)? {
                (_, true) => return Ok(On::Itself),
                (of, _) => self.instance(&of).map(|of| of.0),
            },
        };
        let Some(Id::Repo(file, key)) = of else { return Ok(On::Unknown) };
        Ok(On::Types(self.types(file)?.iter().filter(|of| of.key == key).map(|of| of.id).collect()))
    }

    /// What declares the field or enum constant `name` at a place of `file`. `java.rs` says how a place is written.
    /// `hidden` has the file and the line of the name of each class that declares `name` as private (true) or without an access modifier (false).
    pub(crate) fn member(&mut self, file: i64, place: &str, name: &str, hidden: &[(i64, i64, bool)]) -> Read<Held> {
        self.cut = false;
        let at = place.find(['.', ':', '?']).unwrap_or(place.len());
        let (Ok(line), rest) = (place[..at].parse::<i64>(), place.get(at + 1..).unwrap_or("")) else { return Ok(Held::Unknown) };
        let within = self.types(file)?.iter().rev().find(|of| holds(of.lines, (line, line))).map(|of| of.key.clone());
        let row = Row { file, name: name.to_string(), target: None, expr: None, within };
        let (first, second) = rest.split_once(' ').unwrap_or((rest, ""));
        let found = match place[at..].chars().next() {
            Some('.') => {
                let mut of = self.eval(&row, first, Reading::Alone)?.0;
                if of == Ty::Unknown && !second.is_empty() {
                    of = self.eval(&row, second, Reading::Alone)?.0;
                }
                self.selected(&row, &of, name, hidden)?
            }
            Some('?') => match self.eval(&row, first, Reading::Alone)?.0 {
                Ty::Class(id, _) => match self.info(&id)? {
                    Some(info) if info.kind == "enum" => self.declares(&row, &id, name, hidden, true)?.unwrap_or(Held::Unknown),
                    // A string or a boxed number: the label is a constant like any other.
                    Some(_) => self.alone(&row, second, name, hidden)?,
                    // Only an enum outside has constants to switch on.
                    None if matches!(id, Id::Outside(_)) => Held::Outside,
                    None => Held::Unknown,
                },
                Ty::Primitive(_) => self.alone(&row, second, name, hidden)?,
                _ => Held::Unknown,
            },
            _ => self.alone(&row, rest, name, hidden)?,
        };
        Ok(if self.cut { Held::Unknown } else { found })
    }

    /// What declares field `name` of a value of type `of`, or of the type itself. What no type read has is a field of an ancestor outside the repository, if there is one: the code compiles.
    fn selected(&mut self, row: &Row, of: &Ty, name: &str, hidden: &[(i64, i64, bool)]) -> Read<Held> {
        if let (Ty::Array(_), "length") = (of, name) {
            return Ok(Held::Outside);
        }
        let Some((id, _)) = self.instance(of) else { return Ok(Held::Unknown) };
        if let Some(found) = self.declares(row, &id, name, hidden, true)? {
            return Ok(found);
        }
        let lineage = self.lineage(&id)?;
        Ok(if lineage.unread_here {
            Held::Unknown
        } else if lineage.unread_class || lineage.unread_interface {
            Held::Outside
        } else {
            Held::Not
        })
    }

    /// What declares field `name` of a type, for the code of `row`: itself or the first ancestor it inherits the field from. None when none that was read has it.
    /// A private field is not inherited, and one without an access modifier only where the code and every class down to the type are in its package (JLS 6.6.1, 8.2).
    /// `own` is false for a class without a name that extends the type.
    fn declares(&mut self, row: &Row, id: &Id, name: &str, hidden: &[(i64, i64, bool)], own: bool) -> Read<Option<Held>> {
        let lineage = self.lineage(id)?;
        let mut lost = false;
        for (nth, (at, _)) in lineage.chain.iter().chain(&lineage.interfaces).enumerate() {
            if !self.info(at)?.is_some_and(|of| of.fields.contains_key(name)) {
                continue;
            }
            // A field that is not inherited hides those above it. Which class brought an interface is not kept: it may be one above the field.
            if lost {
                return Ok(Some(Held::Unknown));
            }
            let Id::Repo(file, key) = at else { return Ok(Some(Held::Outside)) };
            let types = self.types(*file)?;
            let holder = |line: i64| types.iter().rev().find(|of| holds(of.lines, (line, line))).is_some_and(|of| of.key == *key);
            lost = match hidden.iter().find(|(there, line, _)| there == file && holder(*line)) {
                Some((.., true)) => nth > 0 || !own,
                Some(_) => {
                    let home = self.package(*file)?;
                    let mut apart = self.package(row.file)? != home;
                    for (between, _) in lineage.chain.iter().take(nth) {
                        apart |= !matches!(between, Id::Repo(file, _) if self.package(*file)? == home);
                    }
                    apart
                }
                None => false,
            };
            if !lost {
                return Ok(Some(types.iter().find(|of| of.key == *key).map_or(Held::Unknown, |of| Held::By(vec![of.id]))));
            }
        }
        Ok(None)
    }

    /// What declares field `name` where it is written alone and the classes around are `items`: the innermost of them that inherits or declares it, else what a static import brings.
    /// A class with an ancestor that was not read may inherit it: then it is not known, whatever a class further out has.
    fn alone(&mut self, row: &Row, items: &str, name: &str, hidden: &[(i64, i64, bool)]) -> Read<Held> {
        let scope = Scope::File(row.file, row.within.clone());
        for item in items.split(';').filter(|item| !item.is_empty()) {
            let of = match item.get(..2) {
                Some("C:") => self.parse(&scope, &format!("{}<@>", &item[2..]), false)?,
                Some("A:") => self.parse(&scope, &item[2..], false)?,
                // The class that declares it, by where its body starts, or a local.
                _ => return Ok(item.strip_prefix('@').and_then(|at| at.parse().ok()).map_or(Held::Not, Held::At)),
            };
            let Some((id, _)) = self.instance(&of) else { return Ok(Held::Unknown) };
            if let Some(found) = self.declares(row, &id, name, hidden, !item.starts_with("A:"))? {
                return Ok(found);
            }
            let lineage = self.lineage(&id)?;
            if lineage.unread_class || lineage.unread_interface || lineage.unread_here {
                return Ok(Held::Unknown);
            }
        }
        let imports: Vec<(String, bool)> = self
            .db
            .prepare_cached("SELECT spec, target IS NOT NULL FROM import WHERE file = ?1 AND spec LIKE 'static %' AND (name = ?2 OR name = '*') ORDER BY name = '*'")?
            .query_map(params![row.file, name], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        // A type that was not read may bring the name before a later import does.
        let mut unread = false;
        for (spec, linked) in &imports {
            let Some((holder, _)) = spec["static ".len()..].rsplit_once('.') else { continue };
            let Some(id) = self.imported(holder, *linked)? else {
                unread = true;
                continue;
            };
            if let Some(found) = self.declares(row, &id, name, hidden, true)? {
                return Ok(if unread { Held::Unknown } else { found });
            }
            let lineage = self.lineage(&id)?;
            unread |= lineage.unread_class || lineage.unread_interface || lineage.unread_here;
        }
        Ok(if unread { Held::Unknown } else { Held::Not })
    }

    /// Whether the repository has a type of this name: no other `new T()` can link.
    pub(crate) fn has_type(&mut self, name: &str) -> Read<bool> {
        self.anywhere(name)
    }

    /// Whether the repository has a method of this name: no other call can link.
    pub(crate) fn has_method(&mut self, name: &str) -> Read<bool> {
        if let Some(&known) = self.named.get(name) {
            return Ok(known);
        }
        let found = self.db.prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE name = ?1 AND kind = 'method' AND written IS NOT NULL)")?.query_row([name], |row| row.get(0))?;
        self.named.insert(name.to_string(), found);
        Ok(found)
    }

    // Names and types.

    /// Reads a written type. `infer`: `^T` is a parameter of the method being called.
    fn parse(&mut self, scope: &Scope, text: &str, infer: bool) -> Read<Ty> {
        if let (true, Scope::File(file, _)) = (text.starts_with('#'), scope) {
            return Ok(Ty::Class(Id::Repo(*file, text.into()), Rc::new([])));
        }
        let mut at = 0;
        self.parse_at(scope, text, &mut at, infer)
    }

    fn parse_at(&mut self, scope: &Scope, text: &str, at: &mut usize, infer: bool) -> Read<Ty> {
        let bytes = text.as_bytes();
        let name_end = |from: usize| text[from..].find(['<', '>', ',', '[', ']', '{', '}', ';', '|', '&', '(', ')', '.']).map_or(text.len(), |end| from + end);
        let mut of = match bytes.get(*at) {
            Some(b'?') => {
                *at += 1;
                match bytes.get(*at) {
                    Some(&mark @ (b'+' | b'-')) => {
                        *at += 1;
                        let inner = self.parse_at(scope, text, at, infer)?;
                        return Ok(if inner == Ty::Unknown { inner } else { Ty::Wild(mark as char, Rc::new(inner)) });
                    }
                    _ => return Ok(Ty::Wild('+', Rc::new(object()))),
                }
            }
            Some(&mark @ (b'%' | b'^')) => {
                let end = name_end(*at + 1);
                let name: Rc<str> = text[*at + 1..end].into();
                *at = end;
                if bytes.get(*at) == Some(&b'{') {
                    *at += 1;
                    let bound = if bytes.get(*at) == Some(&b'}') { object() } else { self.bound_at(scope, text, at, false)? };
                    *at += 1;
                    Ty::Variable(mark as char, name, Some(bound).filter(|bound| *bound != Ty::Unknown).map(Rc::new))
                } else if mark == b'^' && infer {
                    Ty::Infer(name)
                } else {
                    Ty::Variable(mark as char, name, None)
                }
            }
            _ => {
                let start = *at;
                *at = name_end(*at);
                while bytes.get(*at) == Some(&b'.') && bytes.get(*at + 1) != Some(&b'.') {
                    *at = name_end(*at + 1);
                }
                let name = &text[start..*at];
                let mut args: Vec<Ty> = Vec::new();
                let mut own = false;
                if bytes.get(*at) == Some(&b'<') {
                    loop {
                        *at += 1;
                        if bytes.get(*at) == Some(&b'@') {
                            own = true;
                            *at += 1;
                        } else {
                            args.push(self.parse_at(scope, text, at, infer)?);
                        }
                        if bytes.get(*at) != Some(&b',') {
                            break;
                        }
                    }
                    *at += 1;
                }
                if let Some((primitive, _)) = JAVA_BOXES.iter().find(|(primitive, _)| *primitive == name) {
                    Ty::Primitive(primitive)
                } else {
                    match name {
                        "void" => Ty::Primitive("void"),
                        "null" => Ty::Null,
                        "*" | "" => Ty::Unknown,
                        _ => match self.meant(scope, name, own)? {
                            None => Ty::Unknown,
                            Some(id) if own => {
                                let vars = self.info(&id)?.map(|info| info.vars.clone()).unwrap_or_default();
                                Ty::Class(id, vars.into_iter().map(|(name, bound)| Ty::Variable('%', name, Some(bound).filter(|bound| *bound != Ty::Unknown).map(Rc::new))).collect())
                            }
                            Some(id) => Ty::Class(id, args.into()),
                        },
                    }
                }
            }
        };
        while text[*at..].starts_with("[]") {
            *at += 2;
            of = if of == Ty::Unknown { of } else { Ty::Array(Rc::new(of)) };
        }
        Ok(of)
    }

    /// Reads a type parameter's bound, `A&B` included.
    fn bound_at(&mut self, scope: &Scope, text: &str, at: &mut usize, infer: bool) -> Read<Ty> {
        let start = *at;
        let first = self.parse_at(scope, text, at, infer)?;
        if !text[*at..].starts_with('&') {
            return Ok(first);
        }
        while text[*at..].starts_with('&') {
            *at += 1;
            self.parse_at(scope, text, at, infer)?;
        }
        let (file, within) = match scope {
            Scope::File(file, within) => (*file, within.as_deref().unwrap_or("")),
            Scope::Library => (0, ""),
        };
        Ok(Ty::Class(Id::Repo(file, format!("&{within}&{}", &text[start..*at]).into()), Rc::new([first])))
    }

    /// The superclass and interfaces of a class with these ancestors, whose first may be either.
    fn above(&mut self, mut parts: Vec<Ty>) -> Read<(Option<Ty>, Vec<Ty>)> {
        let implements = match parts.first() {
            Some(Ty::Class(up, _)) => self.info(up)?.is_some_and(|up| matches!(up.kind.as_str(), "interface" | "annotation")),
            _ => false,
        };
        let superclass = if implements { object() } else { parts.remove(0) };
        Ok((Some(superclass), parts))
    }

    /// The type a written name means, `own` when it names a class around (`C<@>`).
    fn meant(&mut self, scope: &Scope, name: &str, own: bool) -> Read<Option<Id>> {
        if let (true, Scope::File(file, within)) = (own, scope) {
            if let Some(found) = self.enclosing(*file, within, name)? {
                return Ok(Some(found));
            }
        }
        self.resolve(scope, name)
    }

    /// The type a written name means. None when it may be a type of the repository that is not known.
    fn resolve(&mut self, scope: &Scope, name: &str) -> Read<Option<Id>> {
        // `A~B~T`: T, seen in an anonymous class of A in one of B.
        if let Some((around, name)) = name.rsplit_once('~') {
            let (first, rest) = name.split_once('.').map_or((name, None), |(first, rest)| (first, Some(rest)));
            let mut next = Some(around);
            while let Some(at) = next {
                let (class, above) = at.split_once('~').map_or((at, None), |(class, above)| (class, Some(above)));
                let of = self.resolve(scope, &above.map_or(class.to_string(), |above| format!("{above}~{class}")))?;
                let mut found = match &of {
                    Some(of @ (Id::Repo(..) | Id::Library(_))) => self.nested(of, first)?,
                    _ => None,
                };
                if found.is_some() {
                    for inner in rest.into_iter().flat_map(|rest| rest.split('.')) {
                        found = match found {
                            Some(of) => self.nested(&of, inner)?,
                            None => None,
                        };
                    }
                    return Ok(found);
                }
                next = above;
            }
            return self.resolve(scope, name);
        }
        let Scope::File(file, within) = scope else {
            return Ok(Some(library().by_name.get(name).map_or_else(|| Id::Outside(name.into()), |&at| Id::Library(at))));
        };
        let key = (*file, within.clone(), name.to_string());
        if let Some(known) = self.names.get(&key) {
            return Ok(known.clone());
        }
        self.names.insert(key.clone(), None);
        let found = if name.contains('.') { self.dotted(*file, within, name)? } else { self.simple(*file, within, name)? };
        self.names.insert(key, found.clone());
        Ok(found)
    }

    fn dotted(&mut self, file: i64, within: &Option<Rc<str>>, name: &str) -> Read<Option<Id>> {
        let parts: Vec<&str> = name.split('.').collect();
        let (mut of, rest) = if parts[0].starts_with(|c: char| c.is_ascii_lowercase()) {
            match self.qualified(name)? {
                Some((id, from)) => (id, parts[from..].to_vec()),
                None => return Ok(None),
            }
        } else {
            match self.resolve(&Scope::File(file, within.clone()), parts[0])? {
                Some(id) => (id, parts[1..].to_vec()),
                None => return Ok(None),
            }
        };
        for inner in rest {
            of = match self.nested(&of, inner)? {
                Some(id) => id,
                None => return Ok(None),
            };
        }
        Ok(Some(of))
    }

    /// The type a package-qualified name starts with, and how many of its parts name it.
    fn qualified(&mut self, name: &str) -> Read<Option<(Id, usize)>> {
        let parts: Vec<&str> = name.split('.').collect();
        let mut known = false;
        for end in 1..parts.len() {
            let package = parts[..end].join(".");
            let db = self.db;
            let among = self.package_files(&package)?;
            let files = if among.is_empty() { Vec::new() } else { declaring(db, among, parts[end])? };
            let among = !among.is_empty();
            if let [only] = files[..] {
                let top = self.types(only)?.iter().find(|of| of.around.is_none() && *of.name == *parts[end]).map(|of| of.key.clone());
                return Ok(top.map(|key| (Id::Repo(only, key), end + 1)));
            }
            if let Some(&at) = library().by_name.get(parts[..=end].join(".").as_str()).filter(|_| files.is_empty()) {
                return Ok(Some((Id::Library(at), end + 1)));
            }
            known |= among && (!files.is_empty() || parts[end].starts_with(|c: char| c.is_ascii_uppercase()));
        }
        Ok((!known).then(|| (Id::Outside(name.into()), parts.len())))
    }

    fn package_files(&mut self, package: &str) -> Read<&[i64]> {
        if self.files.is_none() {
            self.files = Some(packages(self.db)?);
        }
        Ok(self.files.as_ref().and_then(|files| files.get(package)).map_or(&[], Vec::as_slice))
    }

    /// The type an import names. A type of the repository only when the import's row leads to its file (`linked`): a refresh finds this file by that row.
    fn imported(&mut self, spec: &str, linked: bool) -> Read<Option<Id>> {
        let Some((mut id, from)) = self.qualified(spec)? else { return Ok(None) };
        for inner in spec.split('.').skip(from) {
            match self.nested(&id, inner)? {
                Some(next) => id = next,
                None => return Ok(None),
            }
        }
        Ok(Some(id).filter(|id| linked || !matches!(id, Id::Repo(..))))
    }

    /// The member type `inner` of a type, its own or inherited.
    fn nested(&mut self, of: &Id, inner: &str) -> Read<Option<Id>> {
        if let Some(own) = self.own_nested(of, inner)? {
            return Ok(Some(own));
        }
        if let Id::Outside(name) = of {
            return Ok(Some(Id::Outside(format!("{name}.{inner}").into())));
        }
        let lineage = self.lineage(of)?;
        for (up, _) in lineage.chain.iter().chain(&lineage.interfaces).skip(1) {
            if let Some(found) = self.own_nested(up, inner)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }

    fn own_nested(&mut self, of: &Id, inner: &str) -> Read<Option<Id>> {
        Ok(match of {
            Id::Repo(file, key) => {
                let types = self.types(*file)?;
                let mut found = types.iter().filter(|of| !of.local && *of.name == *inner && of.around.as_ref() == Some(key));
                found.next().filter(|_| found.next().is_none()).map(|of| Id::Repo(*file, of.key.clone()))
            }
            Id::Library(at) => library().by_name.get(format!("{}.{inner}", library().types[*at].name).as_str()).map(|&at| Id::Library(at)),
            Id::Outside(_) => None,
        })
    }

    fn simple(&mut self, file: i64, within: &Option<Rc<str>>, name: &str) -> Read<Option<Id>> {
        let types = self.types(file)?;
        if types.iter().any(|of| *of.name == *name) {
            // Local to a method around, a member of a class around, its own or inherited, from the innermost out, else the top-level one (JLS 6.4.1).
            let mut around = within.clone();
            while let Some(at) = around {
                let mut own = types.iter().filter(|of| *of.name == *name && of.around.as_ref() == Some(&at));
                match (own.next(), own.next()) {
                    (Some(of), None) => return Ok(Some(Id::Repo(file, of.key.clone()))),
                    (Some(_), Some(_)) => return Ok(None),
                    _ => {}
                }
                if let Some(found) = self.nested(&Id::Repo(file, at.clone()), name)? {
                    return Ok(Some(found));
                }
                around = self.around(file, &at)?;
            }
            if let Some(of) = types.iter().find(|of| *of.name == *name && of.around.is_none()) {
                return Ok(Some(Id::Repo(file, of.key.clone())));
            }
        }
        // Rows are written for capitalized names only, so a refresh would not follow this one.
        if name.starts_with(|c: char| c.is_ascii_lowercase()) {
            return Ok(None);
        }
        // Member types the classes around inherit hide imports and the package's types (JLS 6.4.1).
        let mut around = within.clone();
        while let Some(class) = around {
            let id = Id::Repo(file, class.clone());
            let lineage = self.lineage(&id)?;
            for (up, _) in lineage.chain.iter().chain(&lineage.interfaces).skip(1) {
                if let Some(found) = self.own_nested(up, name)? {
                    return Ok(Some(found));
                }
            }
            around = self.around(file, &class)?;
        }
        let rows: Vec<(String, Option<i64>, Option<String>)> = self
            .db
            .prepare_cached(
                "SELECT i.spec, e.file, e.local FROM import i LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
                  WHERE i.file = ?1 AND i.local = ?2 AND i.name <> '*' AND i.spec NOT LIKE 'static %' ORDER BY i.spec = ''",
            )?
            .query_map(params![file, name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        match rows.first() {
            Some((spec, Some(at), Some(local))) => {
                let types = self.types(*at)?;
                let mut named = types.iter().filter(|of| *of.name == *local.as_str());
                return match (named.next(), named.next()) {
                    (Some(of), None) => Ok(Some(Id::Repo(*at, of.key.clone()))),
                    _ if spec.is_empty() => Ok(types.iter().find(|of| *of.name == *local.as_str() && of.around.is_none()).map(|of| Id::Repo(*at, of.key.clone()))),
                    _ => self.imported(spec, true),
                };
            }
            Some((spec, ..)) if !spec.is_empty() => return self.imported(spec, false),
            Some((_, Some(_), None)) => return Ok(None),
            _ => {}
        }
        // Types imported on demand: `import a.b.*`, `import a.b.C.*`, and static imports of member types.
        let stars: Vec<(String, bool)> = self
            .db
            .prepare_cached("SELECT spec, target IS NOT NULL FROM import WHERE file = ?1 AND (name = '*' OR name = ?2 AND spec LIKE 'static %')")?
            .query_map(params![file, name], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        for (spec, linked) in &stars {
            let of = spec.trim_start_matches("static ");
            let Some((of, _)) = of.rsplit_once('.') else { continue };
            if let Some(&at) = library().by_name.get(format!("{of}.{name}").as_str()) {
                return Ok(Some(Id::Library(at)));
            }
            if of.rsplit('.').next().is_some_and(|last| last.starts_with(|c: char| c.is_ascii_uppercase())) {
                if let Some(id) = self.imported(of, *linked)? {
                    if let Some(found) = self.own_nested(&id, name)? {
                        return Ok(Some(found));
                    }
                }
            }
        }
        if let Some(&at) = library().by_name.get(format!("java.lang.{name}").as_str()) {
            return Ok(Some(Id::Library(at)));
        }
        if self.anywhere(name)? {
            return Ok(None);
        }
        // With one package imported on demand that is neither the repository's nor listed, the type is that package's: the same name an import of the type alone gives.
        let mut from = Vec::new();
        for (spec, _) in stars.iter().filter(|(spec, _)| !spec.starts_with("static ")) {
            let package = spec.trim_end_matches(".*");
            if !library().packages.contains(package) && self.package_files(package)?.is_empty() {
                from.push(package);
            }
        }
        Ok(Some(Id::Outside(match from[..] {
            [package] => format!("{package}.{name}").into(),
            _ => name.into(),
        })))
    }

    /// Whether any file of the repository declares a type of this name. Then a name no row resolves is unread, as in `inherited` (query.rs).
    fn anywhere(&mut self, name: &str) -> Read<bool> {
        if let Some(&known) = self.declared.get(name) {
            return Ok(known);
        }
        let found = self.db.prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM symbol WHERE name = ?1 AND kind IN {KINDS})"))?.query_row([name], |row| row.get(0))?;
        self.declared.insert(name.to_string(), found);
        Ok(found)
    }

    /// The class around class `key` of a file.
    fn around(&mut self, file: i64, key: &str) -> Read<Option<Rc<str>>> {
        Ok(self.types(file)?.iter().find(|of| *of.key == *key).and_then(|of| of.around.clone()))
    }

    /// The types a file declares and the methods that declare local ones, outer ones first.
    fn types(&mut self, file: i64) -> Read<Rc<[Declared]>> {
        if let Some(known) = self.types.get(&file) {
            return Ok(known.clone());
        }
        type Line = (i64, String, Option<String>, bool, (i64, i64));
        let read = |kinds: &str| -> Read<Vec<Line>> {
            self.db
                .prepare_cached(&format!("SELECT id, name, container, container IS NOT NULL AND binding IS NULL, line, end_line FROM symbol WHERE file = ?1 AND kind IN {kinds}"))?
                .query_map([file], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, (row.get(4)?, row.get(5)?))))?
                .collect()
        };
        let mut rows = read(KINDS)?;
        if rows.iter().any(|row| row.3) {
            let methods = read("('method', 'constructor')")?;
            let around = |of: &Line| methods.iter().filter(|method| of.2.as_ref() == Some(&method.1) && holds(method.4, of.4)).max_by_key(|method| (method.4 .0, -method.4 .1));
            let found: HashSet<i64> = rows.iter().filter(|row| row.3).filter_map(|row| Some(around(row)?.0)).collect();
            rows.extend(methods.into_iter().filter(|method| found.contains(&method.0)).map(|method| (method.0, String::new(), method.2, false, method.4)));
        }
        rows.sort_by_key(|row| (row.4 .0, -row.4 .1, row.0));
        let mut out: Vec<Declared> = Vec::new();
        for (id, name, container, local, lines) in &rows {
            let twins = || rows.iter().filter(|other| other.1 == *name && other.0 != *id);
            let key = if name.is_empty() || twins().next().is_some() { format!("{name}@{id}") } else { name.clone() };
            let around = container.as_deref().and_then(|container| innermost(&out, container, *lines)).map(|up| up.key.clone());
            let apart = twins().all(|other| other.4 .1 < lines.0 || lines.1 < other.4 .0);
            out.push(Declared { id: *id, name: name.as_str().into(), key: key.into(), around, local: *local, lines: *lines, apart });
        }
        let found: Rc<[Declared]> = out.into();
        self.types.insert(file, found.clone());
        Ok(found)
    }

    /// The innermost of the classes around class `within`, itself first, named `name`.
    fn enclosing(&mut self, file: i64, within: &Option<Rc<str>>, name: &str) -> Read<Option<Id>> {
        let types = self.types(file)?;
        let mut at = within.clone();
        while let Some(of) = at.and_then(|key| types.iter().find(|of| of.key == key)) {
            if *of.name == *name {
                return Ok(Some(Id::Repo(file, of.key.clone())));
            }
            at = of.around.clone();
        }
        Ok(None)
    }

    fn vars(&mut self, scope: &Scope, text: &str, infer: bool) -> Read<Vec<(Rc<str>, Ty)>> {
        let mut out = Vec::new();
        let mut at = 1;
        while at < text.len() && !text[at..].starts_with('>') {
            let end = text[at..].find([':', ',', '>']).map_or(text.len(), |end| at + end);
            let name: Rc<str> = text[at..end].into();
            at = end;
            let mut bound = object();
            if text[at..].starts_with(':') {
                at += 1;
                bound = self.bound_at(scope, text, &mut at, infer)?;
            }
            if text[at..].starts_with(',') {
                at += 1;
            }
            out.push((name, bound));
        }
        Ok(out)
    }

    fn info(&mut self, id: &Id) -> Read<Option<Rc<Info>>> {
        if let Some(known) = self.infos.get(id) {
            return Ok(known.clone());
        }
        self.infos.insert(id.clone(), None);
        let found = self.info_read(id)?.map(Rc::new);
        self.infos.insert(id.clone(), found.clone());
        Ok(found)
    }

    fn info_read(&mut self, id: &Id) -> Read<Option<Info>> {
        match id {
            Id::Outside(_) => Ok(None),
            Id::Library(at) => {
                let of = &library().types[*at];
                let vars = self.vars(&Scope::Library, of.vars, false)?;
                let mut above = Vec::new();
                for up in of.above.split(';').filter(|up| !up.is_empty()) {
                    above.push(self.parse(&Scope::Library, up, false)?);
                }
                let class = !matches!(of.kind, "interface" | "annotation") && !above.is_empty();
                let superclass = class.then(|| above.remove(0));
                let fields = of.members.iter().filter_map(|line| line.strip_prefix('.')?.split_once(' ')).map(|(name, of)| (name.to_string(), (of.to_string(), None))).collect();
                Ok(Some(Info { kind: of.kind.to_string(), vars, superclass, interfaces: above, fields, scope: Scope::Library }))
            }
            Id::Repo(file, name) if name.starts_with('#') => {
                let Some((lines, of)) = declared_on(name) else { return Ok(None) };
                let within = self.types(*file)?.iter().rev().find(|of| holds(of.lines, (lines[0], lines[0]))).map(|of| of.key.clone());
                let scope = Scope::File(*file, within);
                let up = self.parse(&scope, of, false)?;
                let (superclass, interfaces) = self.above(vec![up])?;
                Ok(Some(Info { kind: "class".to_string(), vars: Vec::new(), superclass, interfaces, fields: HashMap::new(), scope }))
            }
            // It has the members of a class that is all of its parts (JLS 4.9).
            Id::Repo(file, name) if name.starts_with('&') => {
                let Some((within, text)) = name[1..].split_once('&') else { return Ok(None) };
                let scope = if *file == 0 { Scope::Library } else { Scope::File(*file, Some(within).filter(|within| !within.is_empty()).map(Rc::from)) };
                let (mut parts, mut at) = (Vec::new(), 0);
                while at < text.len() {
                    // What its type variables stand for is not known here.
                    parts.push(filled(&self.parse_at(&scope, text, &mut at, true)?, &|_, _| Some(Ty::Unknown)));
                    at += 1;
                }
                let (superclass, interfaces) = self.above(parts)?;
                Ok(Some(Info { kind: "class".to_string(), vars: vec![("".into(), object())], superclass, interfaces, fields: HashMap::new(), scope }))
            }
            Id::Repo(file, name) => {
                let types = self.types(*file)?;
                let Some(of) = types.iter().find(|of| of.key == *name && of.apart && !of.name.is_empty()) else { return Ok(None) };
                let (kind, written): (String, Option<String>) = self.db.prepare_cached("SELECT kind, written FROM symbol WHERE id = ?1")?.query_row([of.id], |row| Ok((row.get(0)?, row.get(1)?)))?;
                let Some(written) = written else { return Ok(None) };
                let outer = Scope::File(*file, of.around.clone());
                let mut parts = written.split('|');
                let head = parts.next().unwrap_or("");
                let mut depth = 0;
                let end = if head.starts_with('<') {
                    head.char_indices()
                        .find(|(_, c)| {
                            depth += i32::from(*c == '<') - i32::from(*c == '>');
                            depth == 0
                        })
                        .map_or(head.len(), |(at, _)| at + 1)
                } else {
                    0
                };
                let vars = self.vars(&outer, &head[..end], false)?;
                let (mut superclass, mut interfaces) = (None, Vec::new());
                for up in head[end..].split(';').filter(|up| !up.is_empty()) {
                    match up.strip_prefix('+') {
                        Some(up) => superclass = Some(self.parse(&outer, up, false)?),
                        None => interfaces.push(self.parse(&outer, up, false)?),
                    }
                }
                match kind.as_str() {
                    "enum" => superclass = Some(listed("java.lang.Enum", vec![Ty::Class(id.clone(), Rc::new([]))])),
                    "record" => superclass = Some(listed("java.lang.Record", Vec::new())),
                    "annotation" => interfaces.push(listed("java.lang.annotation.Annotation", Vec::new())),
                    "class" if superclass.is_none() => superclass = Some(object()),
                    _ => {}
                }
                let fields = parts
                    .filter_map(|field| field.split_once(' '))
                    .enumerate()
                    .map(|(at, (name, of))| match name.strip_prefix('*') {
                        // Components come first.
                        Some(component) => (component.to_string(), (of.to_string(), Some(at))),
                        None => (name.to_string(), (of.to_string(), None)),
                    })
                    .collect();
                Ok(Some(Info { kind: kind.clone(), vars, superclass, interfaces, fields, scope: Scope::File(*file, Some(name.clone())) }))
            }
        }
    }

    fn lineage(&mut self, id: &Id) -> Read<Rc<Lineage>> {
        if let Some(known) = self.lineages.get(id) {
            return Ok(known.clone());
        }
        let unknown = Lineage { chain: vec![(id.clone(), Rc::new([]))], unread_class: true, unread_here: !matches!(id, Id::Outside(_)), ..Lineage::default() };
        self.lineages.insert(id.clone(), Rc::new(unknown));
        let Some(info) = self.info(id)? else { return Ok(self.lineages[id].clone()) };
        let own: Args = info.vars.iter().map(|(name, _)| Ty::Variable('%', name.clone(), None)).collect();
        let mut out = Lineage { chain: vec![(id.clone(), own)], ..Lineage::default() };
        let mut seen: HashSet<Id> = HashSet::from([id.clone()]);
        loop {
            let (at, args) = out.chain[out.chain.len() - 1].clone();
            let Some(info) = self.info(&at)? else {
                out.unread_class = true;
                out.unread_here |= !matches!(at, Id::Outside(_));
                break;
            };
            let Some(up) = &info.superclass else { break };
            match filled(up, &given(&info.vars, &args)) {
                Ty::Class(up, args) if seen.insert(up.clone()) => {
                    if let Id::Outside(_) = up {
                        out.leaves = Some(out.chain.len());
                    }
                    out.chain.push((up, args));
                }
                Ty::Class(..) => break,
                _ => {
                    (out.unread_class, out.unread_here) = (true, true);
                    break;
                }
            }
        }
        let mut at = 0;
        while at < out.chain.len() + out.interfaces.len() {
            let (of, args) = if at < out.chain.len() { out.chain[at].clone() } else { out.interfaces[at - out.chain.len()].clone() };
            at += 1;
            let Some(info) = self.info(&of)? else {
                if at > out.chain.len() {
                    out.unread_interface = true;
                    out.unread_here |= !matches!(of, Id::Outside(_));
                }
                continue;
            };
            for up in &info.interfaces {
                match filled(up, &given(&info.vars, &args)) {
                    Ty::Class(up, args) => {
                        if seen.insert(up.clone()) {
                            out.interfaces.push((up, args));
                        }
                    }
                    _ => (out.unread_interface, out.unread_here) = (true, true),
                }
            }
        }
        let found = Rc::new(out);
        self.lineages.insert(id.clone(), found.clone());
        Ok(found)
    }

    // Relations between types.

    /// The type arguments with which class type `of` is a `to`. None when it is not one; the flag says whether every ancestor was read.
    fn seen_as(&mut self, of: &Id, args: &Args, to: &Id) -> Read<(Option<Args>, bool)> {
        if of == to {
            return Ok((Some(args.clone()), true));
        }
        let lineage = self.lineage(of)?;
        if let Some((_, up)) = lineage.chain.iter().chain(&lineage.interfaces).find(|(up, _)| up == to) {
            let vars = self.info(of)?.map(|info| info.vars.clone()).unwrap_or_default();
            if args.is_empty() && !vars.is_empty() {
                return Ok((Some(Rc::new([])), true));
            }
            let with = given(&vars, args);
            return Ok((Some(up.iter().map(|up| filled(up, &with)).collect()), true));
        }
        let whole = match to {
            // An ancestor outside the repository reaches no type of the repository.
            Id::Repo(..) => !lineage.unread_here,
            // The list holds every ancestor of a type it holds.
            Id::Outside(_) if matches!(of, Id::Library(_)) => true,
            _ => !(lineage.unread_class || lineage.unread_interface),
        };
        Ok((None, whole))
    }

    /// Whether a value of reference type `of` is a `to` (JLS 4.10), unchecked conversion included (JLS 5.1.9).
    fn sub(&mut self, of: &Ty, to: &Ty) -> Read<Option<bool>> {
        if of == to && *of != Ty::Unknown {
            return Ok(Some(true));
        }
        Ok(match (of, to) {
            (Ty::Primitive(_), _) | (_, Ty::Primitive(_)) => Some(false),
            (_, Ty::Any(None)) => Some(true),
            (_, Ty::Any(Some(bound))) => {
                let bound = bound.clone();
                self.sub(of, &bound)?
            }
            _ if is_object(to) => Some(true),
            (Ty::Null, _) => Some(true),
            (Ty::Unknown | Ty::Any(_) | Ty::Infer(_), _) | (_, Ty::Unknown | Ty::Infer(_) | Ty::Above(_)) => None,
            (Ty::Above(each), _) => {
                let mut every = Vec::new();
                for one in each.iter() {
                    every.push(self.sub(one, to)?);
                }
                all(every)
            }
            (Ty::Wild('+', inner), _) => {
                let inner = inner.clone();
                self.sub(&inner, to)?
            }
            (_, Ty::Wild(_, inner)) => {
                let inner = inner.clone();
                self.sub(of, &inner)?.filter(|is| *is)
            }
            (Ty::Wild(..), _) => None,
            (Ty::Variable(mark, name, bound), _) => match to {
                Ty::Variable(other, named, _) if mark == other && name == named => Some(true),
                _ => match bound.clone() {
                    Some(bound) => self.sub(&bound, to)?,
                    None => None,
                },
            },
            (_, Ty::Variable(..) | Ty::Null) => Some(false),
            (Ty::Array(one), Ty::Array(other)) => match (&**one, &**other) {
                (Ty::Primitive(one), Ty::Primitive(other)) => Some(one == other),
                (one, other) => self.sub(&one.clone(), &other.clone())?,
            },
            (Ty::Array(_), Ty::Class(Id::Library(at), _)) => Some(matches!(library().types[*at].name, "java.lang.Cloneable" | "java.io.Serializable")),
            (Ty::Array(_), _) | (_, Ty::Array(_)) => Some(false),
            (_, Ty::Class(other @ Id::Repo(_, name), _)) if name.starts_with('&') => {
                let Some(info) = self.info(other)? else { return Ok(None) };
                let mut each = Vec::new();
                for part in info.superclass.iter().chain(&info.interfaces) {
                    each.push(self.sub(of, part)?);
                }
                all(each)
            }
            (Ty::Class(one, args), Ty::Class(other, wanted)) => match self.seen_as(one, args, other)? {
                (Some(args), _) => self.contains(&args, wanted)?,
                (None, true) => Some(false),
                // A final class has no subtype but itself.
                (None, false) => match other {
                    Id::Library(at) if matches!(library().types[*at].kind, "final" | "enum" | "record") => Some(false),
                    _ => None,
                },
            },
        })
    }

    /// Whether the type arguments `args` are contained by `wanted` (JLS 4.5.1). A raw type fits (unchecked).
    fn contains(&mut self, args: &Args, wanted: &Args) -> Read<Option<bool>> {
        if args.is_empty() || wanted.is_empty() {
            return Ok(Some(true));
        }
        if args.len() != wanted.len() {
            return Ok(None);
        }
        let mut each = Vec::new();
        for (one, other) in args.iter().zip(wanted.iter()) {
            each.push(match (one, other) {
                (_, Ty::Wild('+', bound)) if is_object(bound) => Some(true),
                (_, Ty::Any(None)) => Some(true),
                (Ty::Unknown, _) | (_, Ty::Unknown) => None,
                (Ty::Above(_), Ty::Wild('-', _)) => Some(true),
                // What a wildcard stands for is also within the bound its type declares (JLS 5.1.10), which is not read here.
                (one @ Ty::Wild(..), Ty::Any(Some(bound))) => self.sub(&upper(one), &bound.clone())?.filter(|is| *is),
                (one, Ty::Any(Some(bound))) => self.sub(&upper(one), &bound.clone())?,
                (one @ Ty::Wild(..), Ty::Wild('+', bound)) => self.sub(&upper(one), &bound.clone())?.filter(|is| *is),
                (one, Ty::Wild('+', bound)) => self.sub(&upper(one), &bound.clone())?,
                (Ty::Wild('-', one), Ty::Wild(_, bound)) => self.sub(&bound.clone(), &one.clone())?,
                (Ty::Wild(..), Ty::Wild(..)) => None,
                (one, Ty::Wild(_, bound)) if matches!(**bound, Ty::Wild(..) | Ty::Any(_)) => {
                    let _ = one;
                    if matches!(**bound, Ty::Any(_)) { Some(true) } else { None }
                }
                (one, Ty::Wild(_, bound)) => self.sub(&bound.clone(), &one.clone())?,
                (Ty::Wild(..), _) => Some(false),
                (one, other) => self.same(&one.clone(), &other.clone())?,
            });
        }
        Ok(all(each))
    }

    fn same(&mut self, one: &Ty, other: &Ty) -> Read<Option<bool>> {
        Ok(match (one, other) {
            (Ty::Unknown, _) | (_, Ty::Unknown) | (Ty::Infer(_), _) | (_, Ty::Infer(_)) => None,
            (_, Ty::Any(_)) | (Ty::Any(_), _) => Some(true),
            (Ty::Above(_), _) => self.sub(one, other)?,
            (_, Ty::Above(_)) => None,
            (Ty::Class(one, args), Ty::Class(other, wanted)) if one == other => {
                if args.len() != wanted.len() { None } else { self.contains(args, wanted)? }
            }
            (Ty::Class(Id::Outside(_), _), Ty::Class(Id::Outside(_), _)) => None,
            (Ty::Array(one), Ty::Array(other)) => self.same(&one.clone(), &other.clone())?,
            (Ty::Variable(mark, name, _), Ty::Variable(also, named, _)) => Some(mark == also && name == named),
            _ => Some(one == other),
        })
    }

    fn erased(&self, of: &Ty, vars: &[(Rc<str>, Ty)], depth: usize) -> Ty {
        match of {
            // The erasure of an intersection is its first part's (JLS 4.6).
            Ty::Class(Id::Repo(_, name), args) if name.starts_with('&') => self.erased(&args[0], vars, depth),
            Ty::Class(id, _) => Ty::Class(id.clone(), Rc::new([])),
            Ty::Array(inner) => Ty::Array(Rc::new(self.erased(inner, vars, depth))),
            Ty::Variable(_, _, Some(bound)) if depth < 4 => self.erased(bound, vars, depth + 1),
            Ty::Infer(name) if depth < 4 => vars.iter().find(|(of, _)| of == name).map_or(Ty::Unknown, |(_, bound)| self.erased(bound, vars, depth + 1)),
            Ty::Wild(_, inner) => self.erased(inner, vars, depth),
            Ty::Primitive(_) | Ty::Null => of.clone(),
            _ => Ty::Unknown,
        }
    }

    // Members.

    fn of_type(&mut self, id: &Id, name: &str) -> Read<Rc<Vec<Rc<Method>>>> {
        let key = (id.clone(), name.to_string());
        if let Some(known) = self.methods.get(&key) {
            return Ok(known.clone());
        }
        let mut out = Vec::new();
        match id {
            Id::Library(at) => {
                for line in &library().types[*at].members {
                    if let Some(rest) = line.strip_prefix(name).and_then(|rest| rest.strip_prefix(' ')) {
                        let (flags, written) = rest.split_once(' ').unwrap_or(("", ""));
                        let mut method = self.method(&Scope::Library, written)?;
                        (method.fixed, method.bare, method.access) = (flags.contains('s'), flags.contains('a'), if flags.contains('p') { '#' } else { ' ' });
                        out.push(Rc::new(method));
                    }
                }
            }
            Id::Repo(file, class) => {
                type Row = (i64, Option<String>, Option<String>, Option<String>, i64);
                let read = |row: &rusqlite::Row| -> Read<Row> { Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)) };
                let (rows, scope): (Vec<Row>, Scope) = if let Some((lines, _)) = declared_on(class) {
                    let mut rows: Vec<Row> = self
                        .db
                        .prepare_cached("SELECT id, binding, access, written, line FROM symbol WHERE file = ?1 AND name = ?2 AND kind = 'method' AND binding IS NULL")?
                        .query_map(params![file, name], read)?
                        .filter(|row| row.as_ref().is_ok_and(|row| lines.contains(&row.4)))
                        .collect::<Result<_, _>>()?;
                    // Another anonymous class declares one on the same line: whose is whose is not known.
                    if rows.len() > lines.len() {
                        rows.iter_mut().for_each(|row| row.3 = None);
                    }
                    (rows, self.info(id)?.map_or(Scope::File(*file, None), |info| info.scope.clone()))
                } else {
                    let constructor = name == "new";
                    let types = self.types(*file)?;
                    let Some(of) = types.iter().find(|of| of.key == *class) else { return Ok(Rc::new(out)) };
                    let rows = self
                        .db
                        .prepare_cached("SELECT id, binding, access, written, line FROM symbol WHERE file = ?1 AND name = ?3 AND container = ?2 AND kind = ?4 AND binding IS NOT NULL AND (?5 OR line BETWEEN ?6 AND ?7)")?
                        .query_map(params![file, &*of.name, if constructor { &*of.name } else { name }, if constructor { "constructor" } else { "method" }, of.key == of.name, of.lines.0, of.lines.1], read)?
                        .collect::<Result<_, _>>()?;
                    (rows, Scope::File(*file, Some(class.clone())))
                };
                for (id, binding, access, written, _) in rows {
                    let mut method = match &written {
                        Some(written) => self.method(&scope, written)?,
                        None => Method { id: None, vars: Vec::new(), params: Vec::new(), rest: false, returns: Ty::Unknown, fixed: false, bare: false, access: ' ', read: false },
                    };
                    method.id = Some(id);
                    method.fixed = binding.as_deref() == Some("static");
                    method.access = access.and_then(|mark| mark.chars().next()).unwrap_or(' ');
                    out.push(Rc::new(method));
                }
                // A record's canonical constructor takes its components (JLS 8.10.4), written in short (without parameters) or not at all.
                if let Some(info) = self.info(id)?.filter(|info| name == "new" && info.kind == "record") {
                    let mut components: Vec<(usize, &str)> = info.fields.values().filter_map(|(of, at)| Some(((*at)?, of.as_str()))).collect();
                    components.sort();
                    let mut params = Vec::new();
                    for (_, of) in components {
                        params.push(self.parse(&info.scope.clone(), of, false)?);
                    }
                    out.retain(|one| one.read);
                    if !out.iter().any(|one| one.params == params) {
                        let read = !params.contains(&Ty::Unknown);
                        out.push(Rc::new(Method { id: None, vars: Vec::new(), params, rest: false, returns: Ty::Unknown, fixed: false, bare: false, access: ' ', read }));
                    }
                }
            }
            Id::Outside(_) => {}
        }
        let out = Rc::new(out);
        self.methods.insert(key, out.clone());
        Ok(out)
    }

    fn method(&mut self, scope: &Scope, written: &str) -> Read<Method> {
        let (bare, written) = written.strip_prefix('!').map_or((false, written), |written| (true, written));
        let mut at = 0;
        let mut vars = Vec::new();
        if written.starts_with('<') {
            let mut depth = 0;
            at = written
                .char_indices()
                .find(|(_, c)| {
                    depth += i32::from(*c == '<') - i32::from(*c == '>');
                    depth == 0
                })
                .map_or(written.len(), |(at, _)| at + 1);
            vars = self.vars(scope, &written[..at], true)?;
        }
        let (returns, list) = written[at..].split_once('(').unwrap_or((&written[at..], ")"));
        let returns = if returns.is_empty() { Ty::Unknown } else { self.parse(scope, returns, true)? };
        let list = list.strip_suffix(')').unwrap_or(list);
        let mut params = Vec::new();
        let mut rest = false;
        for one in list.split(';').filter(|one| !one.is_empty()) {
            rest = one.ends_with("...");
            let of = self.parse(scope, one.trim_end_matches("..."), true)?;
            params.push(if rest && of != Ty::Unknown { Ty::Array(Rc::new(of)) } else { of });
        }
        Ok(Method { id: None, vars, params, rest, returns, fixed: false, bare, access: ' ', read: written.contains('(') })
    }

    fn package(&mut self, file: i64) -> Read<Option<String>> {
        if let Some(known) = self.packages.get(&file) {
            return Ok(known.clone());
        }
        let found = self.db.prepare_cached("SELECT local FROM export WHERE file = ?1 AND name = ''")?.query_row([file], |row| row.get(0)).optional()?;
        self.packages.insert(file, found.clone());
        Ok(found)
    }

    /// The methods `name` of a type as a call in `file` sees them, each with the type's arguments filled in. An overridden method is left out.
    fn members(&mut self, id: &Id, args: &Args, name: &str, file: i64) -> Read<Members> {
        let lineage = self.lineage(id)?;
        let info = self.info(id)?;
        let mut out = Members { candidates: Vec::new(), named: false, unread: lineage.unread_class || lineage.unread_here };
        let Some(info) = info else { return Ok(out) };
        let own = given(&info.vars, args);
        let interface = matches!(info.kind.as_str(), "interface" | "annotation");
        let last = interface.then(|| (Id::Library(library().object), Rc::new([]) as Args));
        let package = self.package(file)?;
        let places = lineage.chain.iter().map(|at| (true, at)).chain(lineage.interfaces.iter().map(|at| (false, at))).chain(last.iter().map(|at| (false, at)));
        for (in_chain, (at, up)) in places {
            let methods = self.of_type(at, name)?;
            let of = self.info(at)?;
            let vars = of.as_ref().map(|of| of.vars.clone()).unwrap_or_default();
            let up: Args = up.iter().map(|up| filled(up, &own)).collect();
            let with = given(&vars, &up);
            let mut found: Vec<Rc<Method>> = methods.iter().cloned().collect();
            // What the compiler makes: a record's accessors, an enum's values() and valueOf(String).
            let made = |returns: Ty, params: Vec<Ty>, fixed: bool| Method { id: None, vars: Vec::new(), params, rest: false, returns, fixed, bare: false, access: ' ', read: true };
            if let (Some(of), Id::Repo(..)) = (&of, at) {
                match of.kind.as_str() {
                    "enum" if name == "values" => found.push(Rc::new(made(Ty::Array(Rc::new(Ty::Class(at.clone(), Rc::new([])))), Vec::new(), true))),
                    "enum" if name == "valueOf" => found.push(Rc::new(made(Ty::Class(at.clone(), Rc::new([])), vec![listed("java.lang.String", Vec::new())], true))),
                    "record" => {
                        if let Some((written, Some(_))) = of.fields.get(name) {
                            if !found.iter().any(|method| method.params.is_empty()) {
                                let of_type = self.parse(&of.scope.clone(), written, false)?;
                                found.push(Rc::new(made(of_type, Vec::new(), false)));
                            }
                        }
                    }
                    _ => {}
                }
            }
            for method in found {
                // Static methods of interfaces are not inherited (JLS 8.4.8).
                if method.fixed && at != id && of.as_ref().is_some_and(|of| of.kind == "interface") {
                    continue;
                }
                match (method.access, at) {
                    ('-', Id::Repo(there, _)) if *there != file => continue,
                    ('~', Id::Repo(there, _)) if self.package(*there)? != package => continue,
                    _ => {}
                }
                out.named = true;
                let params: Vec<Ty> = method.params.iter().map(|of| filled(of, &with)).collect();
                let bounds: Vec<(Rc<str>, Ty)> = method.vars.iter().map(|(name, bound)| (name.clone(), filled(bound, &with))).collect();
                let shape: Vec<Ty> = params.iter().map(|of| self.erased(of, &bounds, 0)).collect();
                let mut kept = true;
                let mut replaced = None;
                for (index, other) in out.candidates.iter_mut().enumerate() {
                    if !method.read || !other.method.read || other.params.len() != params.len() || other.owner == *at {
                        continue;
                    }
                    let theirs: Vec<Ty> = other.params.iter().map(|of| self.erased(of, &other.vars, 0)).collect();
                    // A subclass overrides by the same signature or by its erasure.
                    if theirs != shape && method.params.iter().map(|of| self.erased(of, &method.vars, 0)).collect::<Vec<_>>() != theirs {
                        continue;
                    }
                    kept = false;
                    if !other.in_chain && !in_chain && !matches!(at, Id::Library(at) if *at == library().object) {
                        let below = self.lineages.get(&other.owner).is_some_and(|line| line.interfaces.iter().any(|(up, _)| up == at));
                        if !below {
                            let above = match self.lineages.get(at) {
                                Some(line) => line.interfaces.iter().any(|(up, _)| *up == other.owner),
                                None => false,
                            };
                            match (above, &other.owner, at) {
                                (true, ..) => replaced = Some(index),
                                (_, Id::Library(_), Id::Repo(..)) => replaced = Some(index),
                                (_, Id::Repo(..), Id::Repo(..)) => other.doubled = true,
                                _ => {}
                            }
                        }
                    }
                    break;
                }
                let candidate = Candidate { returns: filled(&method.returns, &with), method, owner: at.clone(), params, vars: bounds, in_chain, doubled: false };
                match replaced {
                    Some(index) => out.candidates[index] = candidate,
                    None if kept => out.candidates.push(candidate),
                    None => {}
                }
            }
            // The lineages `below` and `above` read.
            if !in_chain && !out.candidates.is_empty() {
                self.lineage(at)?;
            }
        }
        Ok(out)
    }

    /// The type of field `name` of a type. The flag is false when an ancestor that may have it was not read.
    fn field(&mut self, id: &Id, args: &Args, name: &str) -> Read<(Option<Ty>, bool)> {
        let lineage = self.lineage(id)?;
        let Some(info) = self.info(id)? else { return Ok((None, false)) };
        let own = given(&info.vars, args);
        for (at, up) in lineage.chain.iter().chain(&lineage.interfaces) {
            let Some(of) = self.info(at)? else { continue };
            if let Some((written, _)) = of.fields.get(name) {
                let up: Args = up.iter().map(|up| filled(up, &own)).collect();
                let found = self.parse(&of.scope.clone(), written, false)?;
                return Ok((Some(upper(&filled(&found, &given(&of.vars, &up)))), true));
            }
        }
        Ok((None, !(lineage.unread_class || lineage.unread_interface || lineage.unread_here)))
    }

    /// The method a functional interface declares (JLS 9.8), for its type arguments (JLS 9.9): parameter types and return type. The flag: `of` is surely not a functional interface.
    fn function(&mut self, of: &Ty) -> Read<(Option<(Vec<Ty>, Ty)>, bool)> {
        let Ty::Class(id, args) = of else { return Ok((None, matches!(of, Ty::Primitive(_) | Ty::Array(_)))) };
        let Some(info) = self.info(id)? else { return Ok((None, false)) };
        if info.kind != "interface" {
            return Ok((None, true));
        }
        let lineage = self.lineage(id)?;
        if lineage.unread_interface || lineage.unread_class || lineage.unread_here {
            return Ok((None, false));
        }
        let args: Args = args.iter().map(plain).collect();
        let own = given(&info.vars, &args);
        let mut names: Vec<String> = Vec::new();
        for (at, _) in lineage.chain.iter().chain(&lineage.interfaces) {
            match at {
                Id::Library(at) => {
                    for line in &library().types[*at].members {
                        let mut parts = line.splitn(3, ' ');
                        if let (Some(name), Some(flags)) = (parts.next(), parts.next()) {
                            if !name.starts_with('.') && flags.contains('a') && !names.iter().any(|known| known == name) {
                                names.push(name.to_string());
                            }
                        }
                    }
                }
                Id::Repo(file, class) => {
                    let types = self.types(*file)?;
                    let Some(of) = types.iter().find(|of| of.key == *class) else { continue };
                    let found: Vec<String> = self
                        .db
                        .prepare_cached("SELECT DISTINCT name FROM symbol WHERE file = ?1 AND container = ?2 AND kind = 'method' AND (written IS NULL OR written LIKE '!%') AND (?3 OR line BETWEEN ?4 AND ?5)")?
                        .query_map(params![file, &*of.name, of.key == of.name, of.lines.0, of.lines.1], |row| row.get(0))?
                        .collect::<Result<_, _>>()?;
                    names.extend(found.into_iter().filter(|name| !names.contains(name)).collect::<Vec<_>>());
                }
                Id::Outside(_) => {}
            }
        }
        let file = if let Id::Repo(file, _) = id { *file } else { 0 };
        let mut found: Vec<Candidate> = Vec::new();
        for name in names {
            let members = self.members(id, &args, &name, file)?;
            found.extend(members.candidates.into_iter().filter(|one| one.method.bare || !one.method.read));
        }
        // Methods Object has do not count.
        found.retain(|one| !matches!((one.method.id, &one.owner), (_, Id::Library(at)) if *at == library().object));
        let mut kept = Vec::new();
        for one in found {
            let of_object = self.of_type(&Id::Library(library().object), "equals")?;
            let equals = one.params.len() == 1 && is_object(&one.params[0]) && one.returns == Ty::Primitive("boolean") && !of_object.is_empty();
            let plain_object = one.params.is_empty() && (one.returns == Ty::Primitive("int") || one.returns == listed("java.lang.String", Vec::new()));
            let named = |name: &str| match &one.owner {
                Id::Library(at) => library().types[*at].members.iter().any(|line| line.starts_with(name) && line.as_bytes().get(name.len()) == Some(&b' ')),
                _ => false,
            };
            if equals && named("equals") && matches!(&one.owner, Id::Library(at) if library().types[*at].name == "java.util.Comparator") || plain_object && (named("hashCode") || named("toString")) {
                continue;
            }
            kept.push(one);
        }
        let _ = own;
        Ok(match &kept[..] {
            [only] if only.method.read && only.vars.is_empty() => (Some((only.params.iter().map(plain).collect(), plain(&only.returns))), false),
            [_] => (None, false),
            _ => (None, true),
        })
    }

    // Expressions.

    fn row(&mut self, call: i64) -> Read<Option<Rc<Row>>> {
        if let Some(known) = self.rows.get(&call) {
            return Ok(known.clone());
        }
        type Asked = (i64, String, Option<i64>, Option<String>, Option<(i64, Option<String>, (i64, i64))>);
        let found: Option<Asked> = self
            .db
            .prepare_cached("SELECT c.file, c.name, c.target, c.expr, s.id, s.container, s.line, s.end_line FROM call c LEFT JOIN symbol s ON s.id = c.caller WHERE c.id = ?1")?
            .query_row([call], |row| {
                let caller = match row.get(4)? {
                    Some(id) => Some((id, row.get(5)?, (row.get(6)?, row.get(7)?))),
                    None => None,
                };
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, caller))
            })
            .optional()?;
        let found = match found {
            Some((file, name, target, expr, caller)) => {
                let types = self.types(file)?;
                let within = caller.and_then(|(id, container, lines)| types.iter().find(|of| of.id == id).or_else(|| innermost(&types, container.as_deref()?, lines))).map(|of| of.key.clone());
                Some(Rc::new(Row { file, name, target, expr: expr.map(Rc::from), within }))
            }
            None => None,
        };
        self.rows.insert(call, found.clone());
        Ok(found)
    }

    /// The id of the file's call at 0-based position `at`.
    fn ordinal(&mut self, file: i64, at: &str) -> Read<Option<i64>> {
        if !self.ordinals.contains_key(&file) {
            let ids: Vec<i64> = self.db.prepare_cached("SELECT id FROM call WHERE file = ?1 ORDER BY id")?.query_map([file], |row| row.get(0))?.collect::<Result<_, _>>()?;
            self.ordinals.insert(file, Rc::new(ids));
        }
        Ok(at.parse::<usize>().ok().and_then(|at| self.ordinals[&file].get(at).copied()))
    }

    /// The type of an expression in the row's file, and whether it names a type instead of a value.
    fn eval(&mut self, row: &Row, expr: &str, how: Reading) -> Read<(Ty, bool)> {
        if self.depth > DEEPEST {
            self.cut = true;
            return Ok((Ty::Unknown, false));
        }
        self.depth += 1;
        let found = self.eval_read(row, expr, how);
        self.depth -= 1;
        found
    }

    fn value(&mut self, row: &Row, expr: &str, how: Reading) -> Read<Ty> {
        Ok(match self.eval(row, expr, how)? {
            (of, false) => of,
            _ => Ty::Unknown,
        })
    }

    fn eval_read(&mut self, row: &Row, expr: &str, how: Reading) -> Read<(Ty, bool)> {
        let (letter, inner) = opened(expr);
        let scope = Scope::File(row.file, row.within.clone());
        let value = |of: Ty| Ok((of, false));
        let parts = split(inner, ';');
        match letter {
            't' => value(self.parse(&scope, inner, false)?),
            's' => match (self.parse(&scope, inner, false)?, inner.rsplit_once('.')) {
                // A qualified name's last part may be a field (JLS 6.5.2).
                (Ty::Unknown, Some((of, name))) if !inner.contains('<') => self.eval_read(row, &format!("f(s({of});{name})"), how),
                (of, _) => Ok((of, true)),
            },
            'c' => match self.ordinal(row.file, inner)? {
                Some(call) => value(self.call_value(call, how)?),
                None => value(Ty::Unknown),
            },
            'a' => value(match self.value(row, inner, Reading::Alone)? {
                Ty::Array(of) => (*of).clone(),
                _ => Ty::Unknown,
            }),
            'e' => value(match self.value(row, inner, Reading::Alone)? {
                Ty::Array(of) => (*of).clone(),
                of => {
                    let Some(&at) = library().by_name.get("java.lang.Iterable") else { return value(Ty::Unknown) };
                    match self.instance(&of) {
                        Some((id, args)) => match self.seen_as(&id, &args, &Id::Library(at))?.0.as_deref() {
                            Some([of]) => upper(of),
                            Some([]) => object(),
                            _ => Ty::Unknown,
                        },
                        None => Ty::Unknown,
                    }
                }
            }),
            'i' => value(self.created(row, expr)?),
            'x' if parts.len() == 2 => value(match (self.value(row, parts[0], Reading::Alone)?, self.value(row, parts[1], Reading::Alone)?) {
                (Ty::Class(id, args), Ty::Class(to, _)) => self.seen_as(&id, &args, &to)?.0.map_or(Ty::Unknown, |args| Ty::Class(to, args)),
                _ => Ty::Unknown,
            }),
            'x' => value(match self.value(row, inner, Reading::Alone)? {
                Ty::Class(id, args) => {
                    let vars = self.info(&id)?.map(|info| info.vars.clone()).unwrap_or_default();
                    match self.lineage(&id)?.chain.get(1) {
                        Some((up, over)) => {
                            let with = given(&vars, &args);
                            Ty::Class(up.clone(), over.iter().map(|of| filled(of, &with)).collect())
                        }
                        None => Ty::Unknown,
                    }
                }
                _ => Ty::Unknown,
            }),
            'f' => {
                let [of, name] = parts[..] else { return value(Ty::Unknown) };
                let (of, named) = self.eval(row, of, Reading::Alone)?;
                if let (Ty::Array(_), "length") = (&of, name) {
                    return value(Ty::Primitive("int"));
                }
                let Some((id, args)) = self.instance(&of) else { return value(Ty::Unknown) };
                match self.field(&id, &args, name)? {
                    (Some(of), _) => value(of),
                    (None, _) if named => Ok((self.nested(&id, name)?.map_or(Ty::Unknown, |id| Ty::Class(id, Rc::new([]))), true)),
                    _ => value(Ty::Unknown),
                }
            }
            'n' => self.name(row, &parts),
            'w' => value(self.value(row, inner, Reading::Alone)?),
            'q' => {
                let mut values = Vec::new();
                for part in &parts {
                    values.push(self.value(row, part, how)?);
                }
                value(self.any_of(values, how == Reading::Alone)?)
            }
            'o' => {
                let [operator, one, other] = parts[..] else { return value(Ty::Unknown) };
                let (one, other) = (self.value(row, one, Reading::Alone)?, self.value(row, other, Reading::Alone)?);
                let string = listed("java.lang.String", Vec::new());
                if operator == "+" && (one == string || other == string) {
                    return value(string);
                }
                let number = |of: &Ty| match of {
                    Ty::Primitive(of) => Some(*of),
                    _ => unboxed(of),
                };
                value(match (number(&one), number(&other)) {
                    (Some(one), Some(other)) if operator == "-" || one != "boolean" => Ty::Primitive(crate::java::promoted(one, other)),
                    _ => Ty::Unknown,
                })
            }
            'p' | 'z' | 'y' => {
                let (of, index) = match parts[..] {
                    [call, argument, index] => (self.wanted(row, call, argument, false)?, index),
                    [of, index] => (self.value(row, of, Reading::Alone)?, index),
                    [of] => (self.value(row, of, Reading::Alone)?, ""),
                    _ => return value(Ty::Unknown),
                };
                let Some((params, returns)) = self.function(&of)?.0 else { return value(Ty::Unknown) };
                if letter == 'y' {
                    return value(returns);
                }
                let of = index.parse().ok().and_then(|index: usize| params.get(index).cloned()).unwrap_or(Ty::Unknown);
                value(self.settled(&of)?)
            }
            'g' => {
                let [call, argument] = parts[..] else { return value(Ty::Unknown) };
                value(self.wanted(row, call, argument, true)?)
            }
            // What the one constructor of enum `of` with that many parameters takes.
            'h' => {
                let [of, count, index] = parts[..] else { return value(Ty::Unknown) };
                let (Ty::Class(id, _), Ok(count), Ok(index)) = (self.parse(&scope, &format!("{of}<@>"), false)?, count.parse(), index.parse()) else { return value(Ty::Unknown) };
                let methods = self.of_type(&id, "new")?;
                let candidates = methods.iter().map(|method| Candidate { params: method.params.clone(), returns: Ty::Unknown, vars: method.vars.clone(), method: method.clone(), owner: id.clone(), in_chain: true, doubled: false });
                let found: Vec<Candidate> = candidates.filter(|one| !one.method.read || fits(one, count)).collect();
                value(match &found[..] {
                    [only] if only.method.read => taken(only, index).filter(|of| !mentions(of)).unwrap_or(Ty::Unknown),
                    _ => Ty::Unknown,
                })
            }
            _ => value(Ty::Unknown),
        }
    }

    /// The type of a value that is one of these: of a conditional (JLS 15.25), a switch, or what a multi-catch caught.
    fn any_of(&mut self, mut values: Vec<Ty>, alone: bool) -> Read<Ty> {
        let null = values.contains(&Ty::Null);
        values.retain(|of| *of != Ty::Null);
        let Some(first) = values.first().cloned() else { return Ok(Ty::Null) };
        if values.contains(&Ty::Unknown) {
            return Ok(Ty::Unknown);
        }
        if values.iter().all(|of| *of == first) {
            return Ok(if let (Ty::Primitive(of), true) = (&first, null) { boxed(of) } else { first });
        }
        let number = |of: &Ty| if let Ty::Primitive(of) = of { Some(*of) } else { unboxed(of) };
        if let Some(numbers) = values.iter().map(number).collect::<Option<Vec<_>>>().filter(|_| !null) {
            let narrow = |of: &&str| matches!(*of, "byte" | "short" | "char");
            return Ok(match numbers[..] {
                [one, ref rest @ ..] if rest.iter().all(|of| *of == one) => Ty::Primitive(one),
                // An int constant takes the narrower type.
                _ if numbers.contains(&"boolean") || numbers.iter().any(narrow) => Ty::Unknown,
                [one, ref rest @ ..] => Ty::Primitive(rest.iter().fold(one, |one, other| crate::java::promoted(one, other))),
                [] => Ty::Unknown,
            });
        }
        let values: Vec<Ty> = values.into_iter().map(|of| if let Ty::Primitive(of) = of { boxed(of) } else { of }).collect();
        let found = self.joined(&values)?;
        // What it is made for takes each of them.
        Ok(if found == Ty::Unknown && !alone { Ty::Above(values.into()) } else { found })
    }

    /// The type wanted for an argument of the file's call `call`, a lambda or a call of its own: the parameter's, with what the other arguments and what the call itself is made for say about its type parameters.
    /// With `open`, for a call: a type parameter that may still become another is left open.
    fn wanted(&mut self, row: &Row, call: &str, argument: &str, open: bool) -> Read<Ty> {
        let (Some(call), Ok(argument)) = (self.ordinal(row.file, call)?, argument.parse::<usize>()) else { return Ok(Ty::Unknown) };
        if let Some(known) = self.asked.get(&(call, argument, open)) {
            return Ok(known.clone());
        }
        let (before, apart) = (std::mem::replace(&mut self.cut, false), self.apart);
        let mut found = Ty::Unknown;
        if let (Some(choice), Some(called)) = (self.choose(call)?, self.row(call)?) {
            let candidate = &choice.candidate;
            found = taken(candidate, argument).unwrap_or(Ty::Unknown);
            if mentions(&found) {
                let mut solved = Solved::new();
                self.infer(&called, candidate, Sought::Argument(argument, open), &mut solved)?;
                let answers = if open { self.still_open(candidate, &solved)? } else { self.answers(candidate, &solved, true)? };
                found = filled(&found, &|mark, name| (mark == '^').then(|| answers.get(name).map_or(Ty::Unknown, |(of, _)| of.clone())));
            }
        }
        if !self.cut {
            self.asked.insert((call, argument, open), found.clone());
        }
        self.cut |= before;
        self.apart = apart;
        Ok(found)
    }

    /// The class a member is looked up in for a value of type `of`.
    fn instance(&self, of: &Ty) -> Option<(Id, Args)> {
        match of {
            Ty::Class(id, args) => Some((id.clone(), args.clone())),
            Ty::Variable(_, name, Some(bound)) => {
                // `U extends Base<T, U>`: the inner U has the bound too.
                let (id, args) = self.instance(bound)?;
                let whole = |arg: &Ty| if matches!(arg, Ty::Variable(_, inner, None) if inner == name) { of.clone() } else { arg.clone() };
                Some((id, args.iter().map(whole).collect()))
            }
            Ty::Any(Some(bound)) => self.instance(bound),
            Ty::Wild('+', inner) => self.instance(inner),
            Ty::Array(_) => Some((Id::Library(library().object), Rc::new([]))),
            _ => None,
        }
    }

    /// A name no local scope declares: a field the classes around inherit, a field of this file, a statically imported field, or a type.
    fn name(&mut self, row: &Row, parts: &[&str]) -> Read<(Ty, bool)> {
        let scope = Scope::File(row.file, row.within.clone());
        let name = parts[0];
        // Read as extract.rs reads names: a capitalized name no class known here declares as a field is a type (a constant has no small letter), and a local stays the local.
        // So an ancestor outside the repository, whose fields are unknown, does not make either unknown.
        let local = parts.last().is_some_and(|last| parts.len() > 1 && !last.starts_with("C:") && !last.starts_with("A:"));
        let settled = local || name.starts_with(|c: char| c.is_ascii_uppercase()) && name.contains(|c: char| c.is_ascii_lowercase());
        for level in &parts[1..] {
            let of = match level.get(..2) {
                Some("C:") => self.parse(&Scope::File(row.file, row.within.clone()), &format!("{}<@>", &level[2..]), false)?,
                Some("A:") => self.parse(&scope, &level[2..], false)?,
                _ => return self.eval(row, level, Reading::Alone),
            };
            let found = match self.instance(&of) {
                Some((id, args)) => self.field(&id, &args, name)?,
                None => (None, false),
            };
            match found {
                (Some(of), _) => return Ok((of, false)),
                (None, whole) if whole || settled => {}
                _ => return Ok((Ty::Unknown, false)),
            }
        }
        let imports: Vec<(String, bool)> = self
            .db
            .prepare_cached("SELECT spec, target IS NOT NULL FROM import WHERE file = ?1 AND spec LIKE 'static %' AND (name = ?2 OR name = '*') ORDER BY name = '*'")?
            .query_map(params![row.file, name], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<_, _>>()?;
        let mut unread = false;
        for (spec, linked) in &imports {
            let Some((holder, _)) = spec["static ".len()..].rsplit_once('.') else { continue };
            let Some(id) = self.imported(holder, *linked)? else {
                unread = true;
                continue;
            };
            match self.field(&id, &(Rc::new([]) as Args), name)? {
                (Some(of), _) => return Ok((of, false)),
                (None, whole) => unread |= !whole,
            }
        }
        if unread && !settled {
            return Ok((Ty::Unknown, false));
        }
        Ok((self.resolve(&scope, name)?.map_or(Ty::Unknown, |id| Ty::Class(id, Rc::new([]))), true))
    }

    /// The type of the value a call returns.
    fn call_value(&mut self, call: i64, how: Reading) -> Read<Ty> {
        if let Some((known, apart)) = self.values.get(&(call, how)) {
            self.apart |= apart;
            return Ok(known.clone());
        }
        // `a().b().c()`: from the start of the chain, so its length does not nest.
        let mut chain = vec![call];
        while let Some(row) = self.row(chain[chain.len() - 1])? {
            let Some(before) = row.expr.as_deref().and_then(|expr| split(expr, '|')[0].strip_prefix("c(")?.strip_suffix(')')).map(str::to_string) else { break };
            match self.ordinal(row.file, &before)? {
                Some(before) if !self.values.contains_key(&(before, Reading::Alone)) && !chain.contains(&before) => chain.push(before),
                _ => break,
            }
        }
        while chain.len() > 1 {
            if let Some(before) = chain.pop() {
                self.call_value_kept(before, Reading::Alone)?;
            }
        }
        self.call_value_kept(call, how)
    }

    fn call_value_kept(&mut self, call: i64, how: Reading) -> Read<Ty> {
        let (before, apart) = (std::mem::replace(&mut self.cut, false), std::mem::replace(&mut self.apart, false));
        // `Whole` differs from `Own` only by the lambdas left out.
        let own = if how == Reading::Whole { Some(self.call_value(call, Reading::Own)?) } else { self.common(call)? };
        let found = match own.filter(|_| !self.apart) {
            Some(of) => of,
            None => {
                self.apart = false;
                self.call_value_for(call, how, None)?
            }
        };
        if !self.cut {
            self.values.insert((call, how), (found.clone(), self.apart));
        }
        self.cut |= before;
        self.apart |= apart;
        Ok(found)
    }

    /// The type of a call's value, made for `to` when that is given.
    fn call_value_for(&mut self, call: i64, how: Reading, to: Option<&Ty>) -> Read<Ty> {
        let Some(row) = self.row(call)? else { return Ok(Ty::Unknown) };
        let Some(choice) = self.choose(call)? else {
            return match (self.undecided.get(&call), made(&row)) {
                (Some(alike), _) => Ok(alike.clone()),
                (None, Some(of)) => self.created(&row, of),
                _ => Ok(Ty::Unknown),
            };
        };
        let candidate = &choice.candidate;
        if !mentions(&candidate.returns) {
            return Ok(upper(&candidate.returns));
        }
        let mut solved = Solved::new();
        self.infer(&row, candidate, Sought::Value(how, to), &mut solved)?;
        let mut answers = self.answers(candidate, &solved, how == Reading::Alone)?;
        if how != Reading::Alone {
            let open = self.still_open(candidate, &solved)?;
            // The value itself is what the arguments give, whatever it is made for. Inside type arguments that may change it (`List<Number> l = Arrays.asList(1)`).
            answers = match &candidate.returns {
                Ty::Infer(name) if answers.get(name).is_some_and(|(of, _)| *of != Ty::Unknown) => answers,
                _ => open,
            };
        }
        Ok(upper(&filled(&candidate.returns, &|mark, name| (mark == '^').then(|| answers.get(name).map_or(Ty::Unknown, |(of, _)| of.clone())))))
    }

    /// What a method every object has returns when called without arguments. No type can change it.
    fn common(&mut self, call: i64) -> Read<Option<Ty>> {
        let Some(row) = self.row(call)?.filter(|row| matches!(&*row.name, "toString" | "hashCode" | "getClass" | "clone")) else { return Ok(None) };
        let Some(expr) = row.expr.as_deref().filter(|expr| split(expr, '|').len() == 1) else { return Ok(None) };
        match &*row.name {
            "toString" => return Ok(Some(listed("java.lang.String", Vec::new()))),
            "hashCode" => return Ok(Some(Ty::Primitive("int"))),
            // The class around, whose level is written only when it may declare the name.
            "getClass" if opened(expr).0 == 'b' => {
                let mut at = row.within.clone();
                while let Some(method) = at.as_ref().filter(|key| key.starts_with('@')).cloned() {
                    at = self.around(row.file, &method)?;
                }
                let of = match opened(expr).1.split(';').next().and_then(|level| level.strip_prefix("A:")) {
                    Some(of) => self.parse(&Scope::File(row.file, row.within.clone()), of, false)?,
                    None => at.map_or(Ty::Unknown, |key| Ty::Class(Id::Repo(row.file, key), Rc::new([]))),
                };
                return Ok(Some(listed("java.lang.Class", vec![Ty::Wild('+', Rc::new(of))])));
            }
            _ if matches!(opened(expr).0, 'b' | 'k') => return Ok(None),
            _ => {}
        }
        let of = self.value(&row, expr, Reading::Alone)?;
        Ok(match (&*row.name, &of) {
            // JLS 4.3.2.
            ("getClass", Ty::Class(id, _)) => Some(listed("java.lang.Class", vec![Ty::Wild('+', Rc::new(Ty::Class(id.clone(), Rc::new([]))))])),
            // JLS 10.7.
            ("clone", Ty::Array(_)) => Some(of),
            _ => None,
        })
    }

    // Inference (JLS 18.2, 18.4, 18.5.2).

    /// Collects what the arguments, and what the call is made for, say about the method's type parameters.
    fn infer(&mut self, row: &Row, candidate: &Candidate, sought: Sought, solved: &mut Solved) -> Read<()> {
        let Some(expr) = row.expr.clone() else { return Ok(()) };
        let mut pieces = split(&expr, '|');
        pieces.remove(0);
        let target = pieces.last().and_then(|piece| piece.strip_prefix('>'));
        if target.is_some() {
            pieces.pop();
        }
        if let Some(types) = pieces.first().filter(|piece| piece.starts_with('<')).map(|piece| piece.to_string()) {
            pieces.remove(0);
            let scope = Scope::File(row.file, row.within.clone());
            let mut at = 1;
            for (name, _) in &candidate.vars {
                let of = self.parse_at(&scope, &types, &mut at, false)?;
                at += 1;
                solved.entry(name.clone()).or_default().equal.push(of);
            }
            return Ok(());
        }
        // The argument whose own type depends on what is found, and how the others are read.
        let (until, others) = match sought {
            Sought::Value(Reading::Own, _) => (None, Reading::Own),
            Sought::Value(..) => (None, Reading::Whole),
            Sought::Argument(index, _) => (Some(index), Reading::Own),
        };
        let mut functions: Vec<Function> = Vec::new();
        let mut calls: Vec<(i64, Ty)> = Vec::new();
        // The type parameters `until` needs, and those it then says something about.
        let (mut needed, mut given) = (HashSet::new(), HashSet::new());
        for (index, piece) in pieces.iter().enumerate() {
            let Some(mut of) = taken(candidate, index).filter(mentions) else { continue };
            let (letter, inner) = opened(piece);
            if matches!(letter, 'l' | 'm') {
                let (mut needs, mut gives) = (HashSet::new(), HashSet::new());
                let function = self.function(&of)?.0;
                match &function {
                    Some((params, returns)) => {
                        if letter == 'm' || split(inner, ';').get(2) == Some(&"i") {
                            params.iter().for_each(|of| named(of, &mut needs));
                        }
                        named(returns, &mut gives);
                        gives.retain(|name| !needs.contains(name));
                    }
                    None => named(&of, &mut needs),
                }
                if until == Some(index) {
                    (needed, given) = (needs, gives);
                } else {
                    functions.push(Function { piece, of, function, needs, gives });
                }
                continue;
            }
            if until == Some(index) {
                named(&of, &mut needed);
                continue;
            }
            let apart = std::mem::replace(&mut self.apart, false);
            let mut value = self.value(row, piece, others)?;
            // What a lambda left out would say about the parameter another needs is not known.
            if until.is_some() && self.apart {
                self.unknown(&of, solved);
            }
            self.apart |= apart;
            // An array passed for a varargs parameter is the parameter itself.
            if candidate.method.rest && index + 1 == candidate.params.len() && pieces.len() == index + 1 && matches!(value, Ty::Array(_)) {
                if let Some(last) = candidate.params.last() {
                    of = last.clone();
                }
            }
            if let Ty::Primitive(one) = value {
                value = boxed(one);
            }
            // A generic call whose type arguments its parameter's type still decides comes after the arguments that decide that.
            match self.ordinal(row.file, inner)?.filter(|_| letter == 'c' && unsettled(&value)) {
                Some(call) => calls.push((call, of)),
                None => self.bound(&of, &value, solved)?,
            }
        }
        // What the call is made for can still say something about these.
        let mut open = HashSet::new();
        named(&candidate.returns, &mut open);
        open.retain(|name| !solved.get(name).is_some_and(|bounds| bounds.equal.iter().any(|of| *of != Ty::Unknown)));
        match (&sought, target) {
            (Sought::Value(_, Some(to)), _) => self.meets(&candidate.returns, to, solved)?,
            (Sought::Argument(_, whole), Some(target)) if *whole || !needed.is_disjoint(&open) => {
                let to = self.value(row, target, Reading::Alone)?;
                self.meets(&candidate.returns, &to, solved)?;
            }
            _ => {}
        }
        for (call, of) in calls {
            let known = self.still_open(candidate, solved)?;
            let to = filled(&of, &|mark, name| (mark == '^').then(|| known.get(name).map_or(Ty::Unknown, |(of, _)| of.clone())));
            let mut value = self.call_value_for(call, others, Some(&to))?;
            if let Ty::Primitive(one) = value {
                value = boxed(one);
            }
            self.bound(&of, &value, solved)?;
        }
        // Each after those that say something about what it needs (JLS 18.5.2.2).
        while !functions.is_empty() {
            let waits = |needs: &HashSet<Rc<str>>| functions.iter().any(|one| !one.gives.is_disjoint(needs));
            let free = functions.iter().position(|one| !waits(&one.needs) && one.needs.is_disjoint(&given));
            if until.is_some() && (free.is_none() || !waits(&needed)) {
                break;
            }
            let Function { piece, of, function, needs, gives } = functions.remove(free.unwrap_or(0));
            let Some((params, returns)) = function else {
                self.unknown(&of, solved);
                continue;
            };
            if !mentions(&returns) {
                continue;
            }
            let (letter, inner) = opened(piece);
            let parts = split(inner, ';');
            if letter == 'l' {
                if others == Reading::Own && until.is_none() && (free.is_none() || !needs.is_disjoint(&open)) {
                    self.apart = true;
                    open.extend(gives);
                    continue;
                }
                for value in parts.iter().skip(3) {
                    let mut value = self.value(row, value, if until.is_some() { Reading::Whole } else { others })?;
                    if let Ty::Primitive(one) = value {
                        value = boxed(one);
                    }
                    self.bound(&returns, &value, solved)?;
                }
                continue;
            }
            let answers = self.answers(candidate, solved, false)?;
            let params: Vec<Ty> = params.iter().map(|of| filled(of, &|mark, name| (mark == '^').then(|| answers.get(name).map_or(Ty::Unknown, |(of, _)| of.clone())))).collect();
            let mut value = match parts[..] {
                [of, name] => self.referred(row, of, name, &params)?,
                _ => Ty::Unknown,
            };
            if let Ty::Primitive(one) = value {
                value = boxed(one);
            }
            self.bound(&returns, &value, solved)?;
        }
        Ok(())
    }

    /// The method's result is used where `to` is wanted (JLS 18.5.2.1).
    fn meets(&mut self, returns: &Ty, to: &Ty, solved: &mut Solved) -> Read<()> {
        match (returns, to) {
            _ if !mentions(returns) || is_object(to) || *to == Ty::Primitive("void") => {}
            (Ty::Infer(name), Ty::Primitive(of)) => solved.entry(name.clone()).or_default().equal.push(boxed(of)),
            (_, Ty::Any(Some(bound))) => self.meets(returns, bound, solved)?,
            (Ty::Infer(name), Ty::Class(..) | Ty::Array(_) | Ty::Variable(..)) => solved.entry(name.clone()).or_default().upper.push(to.clone()),
            (Ty::Array(mine), Ty::Array(theirs)) => self.meets(mine, theirs, solved)?,
            (Ty::Class(id, args), Ty::Class(wanted, theirs)) => match self.seen_as(id, args, wanted)?.0 {
                Some(args) if args.len() == theirs.len() => {
                    for (mine, theirs) in args.iter().zip(theirs.iter()) {
                        self.agrees(mine, theirs, solved)?;
                    }
                }
                // A raw type is made of any.
                Some(_) => {}
                None => left(returns, solved),
            },
            _ => left(returns, solved),
        }
        Ok(())
    }

    /// Type argument `mine` of a method's result is where `theirs` is wanted.
    fn agrees(&mut self, mine: &Ty, theirs: &Ty, solved: &mut Solved) -> Read<()> {
        match (mine, theirs) {
            _ if !mentions(mine) => {}
            (Ty::Infer(name), Ty::Above(each)) if !each.is_empty() => solved.entry(name.clone()).or_default().lower.extend(each.iter().cloned()),
            (_, Ty::Unknown | Ty::Any(_) | Ty::Above(_)) => left(mine, solved),
            (Ty::Infer(_) | Ty::Class(..) | Ty::Array(_), Ty::Wild('+', bound)) => self.meets(mine, bound, solved)?,
            (Ty::Infer(_) | Ty::Class(..) | Ty::Array(_), Ty::Wild(_, bound)) => self.bound(mine, bound, solved)?,
            (Ty::Infer(name), _) => solved.entry(name.clone()).or_default().equal.push(theirs.clone()),
            (Ty::Wild('+', mine), Ty::Wild('+', bound)) => self.meets(mine, bound, solved)?,
            (Ty::Wild('-', mine), Ty::Wild('-', bound)) => self.bound(mine, bound, solved)?,
            (Ty::Class(id, args), Ty::Class(other, wanted)) if id == other && args.len() == wanted.len() => {
                for (mine, theirs) in args.iter().zip(wanted.iter()) {
                    self.agrees(mine, theirs, solved)?;
                }
            }
            (Ty::Array(mine), Ty::Array(theirs)) => self.agrees(mine, theirs, solved)?,
            _ => left(mine, solved),
        }
        Ok(())
    }

    /// The type a method reference returns when it takes `params`.
    fn referred(&mut self, row: &Row, of: &str, name: &str, params: &[Ty]) -> Read<Ty> {
        let (of, named) = self.eval(row, of, Reading::Alone)?;
        if name == "new" {
            return Ok(match of {
                Ty::Class(id, args) if args.is_empty() && self.info(&id)?.is_none_or(|info| !info.vars.is_empty()) => Ty::Class(id, Rc::new([Ty::Unknown])),
                Ty::Array(_) => of,
                Ty::Class(..) => of,
                _ => Ty::Unknown,
            });
        }
        let Some((id, mut args)) = self.instance(&of) else { return Ok(Ty::Unknown) };
        // Type::method on a raw type: the first parameter gives the type arguments (JLS 15.13.1).
        if named && args.is_empty() {
            if let Some((first, given)) = params.first().and_then(|first| self.instance(first)) {
                if let Some(seen) = self.seen_as(&first, &given, &id)?.0 {
                    args = seen;
                }
            } else if params.first() == Some(&Ty::Unknown) && self.info(&id)?.is_some_and(|info| !info.vars.is_empty()) {
                return Ok(Ty::Unknown);
            }
        }
        let members = self.members(&id, &args, name, row.file)?;
        if members.unread {
            return Ok(Ty::Unknown);
        }
        let fits = |one: &&Candidate| {
            let taken = |count: usize| if one.method.rest { count + 1 >= one.params.len() } else { count == one.params.len() };
            if named && !one.method.fixed { !params.is_empty() && taken(params.len() - 1) } else { taken(params.len()) }
        };
        let mut found = Vec::new();
        for one in members.candidates.iter().filter(fits) {
            let mut returns = one.returns.clone();
            // A generic method's type parameters come from what it is given (JLS 15.13.1).
            if mentions(&returns) {
                let mut solved = Solved::new();
                for (index, given) in params.iter().skip(usize::from(named && !one.method.fixed)).enumerate() {
                    let given = if let Ty::Primitive(of) = given { boxed(of) } else { given.clone() };
                    self.bound(&taken(one, index).unwrap_or(Ty::Unknown), &given, &mut solved)?;
                }
                let answers = self.answers(one, &solved, false)?;
                returns = filled(&returns, &|mark, name| (mark == '^').then(|| answers.get(name).map_or(Ty::Unknown, |(of, _)| of.clone())));
            }
            found.push(upper(&returns));
        }
        let first = found.first().cloned().unwrap_or(Ty::Unknown);
        Ok(if found.iter().all(|other| *other == first) { first } else { Ty::Unknown })
    }

    fn unknown(&self, of: &Ty, solved: &mut Solved) {
        match of {
            Ty::Infer(name) => solved.entry(name.clone()).or_default().unknown = true,
            Ty::Class(_, args) => args.iter().for_each(|arg| self.unknown(arg, solved)),
            Ty::Array(inner) | Ty::Wild(_, inner) => self.unknown(inner, solved),
            _ => {}
        }
    }

    /// A value of type `value` is passed where `of` is wanted.
    fn bound(&mut self, of: &Ty, value: &Ty, solved: &mut Solved) -> Read<()> {
        if !mentions(of) || *value == Ty::Null {
            return Ok(());
        }
        if matches!(value, Ty::Unknown | Ty::Any(_)) {
            self.unknown(of, solved);
            return Ok(());
        }
        if let Ty::Above(each) = value {
            for one in each.iter() {
                self.bound(of, one, solved)?;
            }
            return Ok(());
        }
        match of {
            Ty::Infer(name) => solved.entry(name.clone()).or_default().lower.push(upper(value)),
            Ty::Array(inner) => match value {
                Ty::Array(value) => self.bound(inner, value, solved)?,
                _ => self.unknown(of, solved),
            },
            Ty::Wild(_, inner) => self.bound(inner, value, solved)?,
            Ty::Class(id, wanted) => {
                let seen = match self.instance(value) {
                    Some((from, args)) => self.seen_as(&from, &args, id)?.0,
                    None => None,
                };
                let Some(args) = seen.filter(|args| args.len() == wanted.len()) else {
                    self.unknown(of, solved);
                    return Ok(());
                };
                for (wanted, arg) in wanted.iter().zip(args.iter()) {
                    self.argument(wanted, arg, solved)?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// Type argument `arg` stands where `wanted` is written.
    fn argument(&mut self, wanted: &Ty, arg: &Ty, solved: &mut Solved) -> Read<()> {
        match (wanted, arg) {
            _ if !mentions(wanted) => {}
            (_, Ty::Unknown | Ty::Any(_)) => self.unknown(wanted, solved),
            (Ty::Wild('-', _), Ty::Above(_)) => {}
            (_, Ty::Above(_)) => self.bound(if let Ty::Wild(_, inner) = wanted { inner } else { wanted }, arg, solved)?,
            (Ty::Infer(name), Ty::Wild(..)) => solved.entry(name.clone()).or_default().lower.push(upper(arg)),
            (Ty::Infer(name), _) => solved.entry(name.clone()).or_default().equal.push(arg.clone()),
            (Ty::Wild('+', inner), _) => self.bound(inner, &upper(arg), solved)?,
            (Ty::Wild(_, inner), _) => match &**inner {
                Ty::Infer(name) => solved.entry(name.clone()).or_default().upper.push(plain(arg)),
                inner => self.bound(inner, &plain(arg), solved)?,
            },
            _ => self.bound(wanted, arg, solved)?,
        }
        Ok(())
    }

    /// Each type parameter's answer, and whether an equality gave it. `alone`: nothing else will say more, so one nothing says anything about is its bound, or Object.
    fn answers(&mut self, candidate: &Candidate, solved: &Solved, alone: bool) -> Read<HashMap<Rc<str>, (Ty, bool)>> {
        let mut out: HashMap<Rc<str>, (Ty, bool)> = HashMap::new();
        for (name, bound) in &candidate.vars {
            let none = Bounds::default();
            let bounds = solved.get(name).unwrap_or(&none);
            let found = if let Some(of) = bounds.equal.iter().find(|of| **of != Ty::Unknown) {
                (of.clone(), true)
            } else if bounds.unknown || !bounds.equal.is_empty() {
                (Ty::Unknown, false)
            } else if !bounds.lower.is_empty() {
                // The type parameters of a call passed as an argument are decided first (JLS 18.4).
                let mut lower = Vec::new();
                for of in &bounds.lower {
                    lower.push(self.settled(of)?);
                }
                (self.joined(&lower)?, false)
            } else if !bounds.upper.is_empty() {
                (self.lowest(&bounds.upper, bound)?, false)
            } else if alone && !bounds.left && !mentions(bound) {
                (bound.clone(), false)
            } else {
                (Ty::Unknown, false)
            };
            out.insert(name.clone(), if alone { (self.settled(&found.0)?, found.1) } else { found });
        }
        Ok(out)
    }

    /// A type whose type arguments nothing decides any more.
    fn settled(&mut self, of: &Ty) -> Read<Ty> {
        Ok(match of {
            _ if !unsettled(of) => of.clone(),
            Ty::Above(each) if each.is_empty() => object(),
            Ty::Above(each) => {
                let of = self.joined(each)?;
                self.settled(&of)?
            }
            Ty::Class(id, args) => {
                let mut settled = Vec::new();
                for arg in args.iter() {
                    settled.push(self.settled(arg)?);
                }
                Ty::Class(id.clone(), settled.into())
            }
            Ty::Array(inner) => match self.settled(inner)? {
                Ty::Unknown => Ty::Unknown,
                inner => Ty::Array(Rc::new(inner)),
            },
            Ty::Wild(mark, inner) => match self.settled(inner)? {
                Ty::Unknown => Ty::Unknown,
                inner => Ty::Wild(*mark, Rc::new(inner)),
            },
            _ => of.clone(),
        })
    }

    /// Each type parameter's answer as part of an argument's type: what the argument is passed for may still choose any type above the ones known.
    fn still_open(&mut self, candidate: &Candidate, solved: &Solved) -> Read<HashMap<Rc<str>, (Ty, bool)>> {
        let mut out = self.answers(candidate, solved, false)?;
        for (name, bound) in &candidate.vars {
            let none = Bounds::default();
            let bounds = solved.get(name).unwrap_or(&none);
            let Some(answer @ (_, false)) = out.get_mut(name) else { continue };
            let open = is_object(bound) && !bounds.unknown && bounds.equal.is_empty() && bounds.upper.is_empty() && !(bounds.left && bounds.lower.is_empty());
            answer.0 = if open { Ty::Above(bounds.lower.clone().into()) } else { Ty::Unknown };
        }
        Ok(out)
    }

    /// The one of `types`, and of a type parameter's bound, that is all the others.
    fn lowest(&mut self, types: &[Ty], bound: &Ty) -> Read<Ty> {
        for one in types.iter().chain([bound]) {
            let mut whole = true;
            for other in types.iter().chain([bound]).filter(|other| !mentions(other)) {
                whole &= self.sub(one, other)? == Some(true);
            }
            if whole {
                return Ok(one.clone());
            }
        }
        Ok(Ty::Unknown)
    }

    /// The least upper bound of `types` (JLS 4.10.4): the one of them every other is, or the lowest ancestor they share. Unknown when they share several that are not above each other.
    fn joined(&mut self, types: &[Ty]) -> Read<Ty> {
        self.joined_at(types, 0)
    }

    fn joined_at(&mut self, types: &[Ty], depth: usize) -> Read<Ty> {
        for one in types {
            let mut whole = true;
            for other in types {
                whole &= self.sub(other, one)? == Some(true);
            }
            if whole {
                return Ok(one.clone());
            }
        }
        // `Class<A>` and `Class<B>` where A is a Comparable<A> and B a Comparable<B>: the bound has no end.
        let Some(Ty::Class(id, args)) = types.first().filter(|_| depth < 2) else { return Ok(Ty::Unknown) };
        let lineage = self.lineage(id)?;
        if lineage.unread_class || lineage.unread_interface || lineage.unread_here {
            return Ok(Ty::Unknown);
        }
        let mut shared: Vec<(Id, Ty)> = Vec::new();
        'ancestors: for (up, _) in lineage.chain.iter().chain(&lineage.interfaces) {
            if is_object(&Ty::Class(up.clone(), Rc::new([]))) {
                continue;
            }
            let Some(mut mine) = self.seen_as(id, args, up)?.0 else { return Ok(Ty::Unknown) };
            for other in &types[1..] {
                let Ty::Class(other, others) = other else { return Ok(Ty::Unknown) };
                match self.seen_as(other, others, up)? {
                    (Some(theirs), _) => mine = self.shared_args(&mine, &theirs, depth)?,
                    (None, true) => continue 'ancestors,
                    (None, false) => return Ok(Ty::Unknown),
                }
            }
            let none = Rc::new([]) as Args;
            let mut below = false;
            for (found, _) in &shared {
                below |= self.seen_as(found, &none, up)?.0.is_some();
            }
            if below {
                continue;
            }
            let mut kept = Vec::new();
            for one in shared {
                if self.seen_as(up, &none, &one.0)?.0.is_none() {
                    kept.push(one);
                }
            }
            shared = kept;
            shared.push((up.clone(), Ty::Class(up.clone(), mine)));
        }
        Ok(match &shared[..] {
            [] => object(),
            [(_, only)] => only.clone(),
            _ => Ty::Unknown,
        })
    }

    /// Type arguments that contain both lists of one generic type's arguments.
    fn shared_args(&mut self, one: &Args, other: &Args, depth: usize) -> Read<Args> {
        if one.len() != other.len() {
            return Ok(Rc::new([]));
        }
        let mut out = Vec::new();
        for (one, other) in one.iter().zip(other.iter()) {
            out.push(match (one, other) {
                _ if one == other => one.clone(),
                (Ty::Wild('-', _), _) | (_, Ty::Wild('-', _)) => Ty::Unknown,
                _ => match self.joined_at(&[upper(one), upper(other)], depth + 1)? {
                    Ty::Unknown => Ty::Unknown,
                    of => Ty::Wild('+', Rc::new(of)),
                },
            });
        }
        Ok(out.into())
    }

    // Choosing a method.

    fn choose(&mut self, call: i64) -> Read<Option<Rc<Choice>>> {
        if let Some(known) = self.choices.get(&call) {
            return Ok(known.clone());
        }
        if self.depth > DEEPEST {
            self.cut = true;
            return Ok(None);
        }
        let (before, apart) = (std::mem::replace(&mut self.cut, false), self.apart);
        self.depth += 1;
        let found = self.choose_read(call);
        self.depth -= 1;
        let found = found?.map(Rc::new);
        let alike = self.alike.take().filter(|_| found.is_none());
        if !self.cut {
            self.choices.insert(call, found.clone());
        }
        self.undecided.extend(alike.map(|of| (call, of)));
        self.cut |= before;
        self.apart = apart;
        Ok(found)
    }

    fn choose_read(&mut self, call: i64) -> Read<Option<Choice>> {
        let Some(row) = self.row(call)? else { return Ok(None) };
        let Some(expr) = row.expr.clone() else { return Ok(None) };
        let pieces = split(&expr, '|');
        let (letter, inner) = opened(pieces[0]);
        let arguments: Vec<&str> = pieces[1..].iter().copied().filter(|piece| !piece.starts_with(['<', '>'])).collect();
        match letter {
            'b' => self.choose_bare(&row, inner, &arguments),
            'k' => {
                let Ty::Class(id, args) = self.created(&row, inner)? else { return Ok(None) };
                let methods = self.of_type(&id, "new")?;
                let own = self.info(&id)?.map(|info| info.vars.clone()).unwrap_or_default();
                // The class's type parameters of `new T<>()` are inferred as the constructor's own are (JLS 15.9.3).
                let diamond = inner.ends_with("<*>");
                let args = if diamond {
                    own.iter().map(|(name, _)| Ty::Infer(format!("%{name}").into())).collect()
                } else if args.is_empty() && !own.is_empty() {
                    Rc::new([Ty::Unknown]) as Args
                } else {
                    args
                };
                let with = given(&own, &args);
                let candidates = methods
                    .iter()
                    .map(|method| {
                        let inferred = own.iter().filter(|_| diamond).map(|(name, bound)| (Rc::from(format!("%{name}")), bound));
                        let vars = inferred.chain(method.vars.iter().map(|(name, bound)| (name.clone(), bound))).map(|(name, bound)| (name, filled(bound, &with))).collect();
                        let params = method.params.iter().map(|of| filled(of, &with)).collect();
                        Candidate { params, returns: Ty::Class(id.clone(), args.clone()), vars, method: method.clone(), owner: id.clone(), in_chain: true, doubled: false }
                    })
                    .collect();
                Ok(self.pick(&row, candidates, &arguments)?.map(|candidate| Choice { candidate, link: None }))
            }
            _ => {
                let (of, named) = self.eval(&row, pieces[0], Reading::Alone)?;
                let Some((id, args)) = self.instance(&of) else { return Ok(None) };
                let members = self.members(&id, &args, &row.name, row.file)?;
                self.choose_in(&row, &id, members, &arguments, named)
            }
        }
    }

    /// Chooses among the members of the type the lookup starts from, under the user's rules for class chains that leave the repository (`inherited` in query.rs).
    fn choose_in(&mut self, row: &Row, id: &Id, members: Members, arguments: &[&str], named: bool) -> Read<Option<Choice>> {
        if members.unread {
            // The one method of that name the class declares, when the class's own superclass is the one outside.
            let own: Vec<&Candidate> = members.candidates.iter().filter(|one| one.owner == *id).collect();
            if let ([only], Some(1)) = (&own[..], self.lineage(id)?.leaves) {
                if fits(only, arguments.len()) {
                    let candidate = (*only).clone();
                    let link = candidate.method.id;
                    return Ok(Some(Choice { candidate, link }));
                }
            }
            return Ok(None);
        }
        let Some(candidate) = self.pick(row, members.candidates, arguments)? else { return Ok(None) };
        let link = candidate.method.id.filter(|_| !candidate.doubled && (!named || candidate.method.fixed));
        Ok(Some(Choice { candidate, link }))
    }

    /// A bare call: the innermost class around that has a method of that name (JLS 15.12.1), then static imports.
    /// An anonymous class of a type from outside the repository may inherit the name. The user's "only one" exception applies past it: a link only to a method its class declares alone under that name.
    fn choose_bare(&mut self, row: &Row, levels: &str, arguments: &[&str]) -> Read<Option<Choice>> {
        let mut alone = false;
        for level in levels.split(';').filter(|level| !level.is_empty()) {
            let of = match level.get(..2) {
                Some("C:") => self.parse(&Scope::File(row.file, row.within.clone()), &format!("{}<@>", &level[2..]), false)?,
                Some("A:") => self.parse(&Scope::File(row.file, row.within.clone()), &level[2..], false)?,
                _ => return Ok(None),
            };
            let at = self.instance(&of);
            if level.starts_with("A:") && matches!(at, None | Some((Id::Outside(_), _))) && self.of_type(&Id::Library(library().object), &row.name)?.is_empty() {
                alone = true;
                continue;
            }
            let Some((id, args)) = at else { return Ok(None) };
            let members = self.members(&id, &args, &row.name, row.file)?;
            if members.named {
                if alone && !matches!(&self.of_type(&id, &row.name)?[..], [_]) {
                    return Ok(None);
                }
                return self.choose_in(row, &id, members, arguments, false);
            }
            // A class outside the repository on the way may have the name.
            if members.unread {
                return Ok(None);
            }
        }
        if alone {
            return Ok(None);
        }
        let imports: Vec<(String, String, bool)> = self
            .db
            .prepare_cached("SELECT spec, name, target IS NOT NULL FROM import WHERE file = ?1 AND spec LIKE 'static %' AND (name = ?2 OR name = '*')")?
            .query_map(params![row.file, row.name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        // A single static import hides the ones on demand (JLS 6.4.1).
        let single = imports.iter().any(|(_, name, _)| *name == row.name);
        let mut candidates: Vec<Candidate> = Vec::new();
        for (spec, name, linked) in &imports {
            if single && name == "*" {
                continue;
            }
            let Some((holder, _)) = spec["static ".len()..].rsplit_once('.') else { return Ok(None) };
            let Some(id) = self.imported(holder, *linked)? else { return Ok(None) };
            let members = self.members(&id, &(Rc::new([]) as Args), &row.name, row.file)?;
            if members.unread {
                return Ok(None);
            }
            for one in members.candidates {
                if one.method.fixed && !candidates.iter().any(|other| other.method.id.is_some() && other.method.id == one.method.id) {
                    candidates.push(one);
                }
            }
        }
        let Some(candidate) = self.pick(row, candidates, arguments)? else { return Ok(None) };
        let link = candidate.method.id;
        Ok(Some(Choice { candidate, link }))
    }

    /// JLS 15.12.2.
    fn pick(&mut self, row: &Row, mut candidates: Vec<Candidate>, arguments: &[&str]) -> Read<Option<Candidate>> {
        // The target of `new T()` is T, not a constructor.
        if let Some(target) = row.target.filter(|_| made(row).is_none()) {
            return Ok(candidates.into_iter().find(|one| one.method.id == Some(target)));
        }
        candidates.retain(|one| !one.method.read || fits(one, arguments.len()));
        if candidates.len() < 2 {
            return Ok(candidates.pop().filter(|one| one.method.read));
        }
        if candidates.iter().any(|one| !one.method.read) {
            self.alike = self.shared(candidates.iter())?;
            return Ok(None);
        }
        let mut read: Vec<Argument> = Vec::new();
        for one in arguments {
            let (letter, inner) = opened(one);
            let parts = split(inner, ';');
            read.push(match letter {
                'l' if parts.len() >= 3 => Argument::Lambda { kind: parts[0].chars().next().unwrap_or('b'), count: parts[1].parse().unwrap_or(0), typed: parts[2] == "x", values: parts[3..].to_vec() },
                'm' if parts.len() == 2 => Argument::Reference { of: parts[0], name: parts[1] },
                _ => Argument::Value(self.value(row, one, Reading::Own)?),
            });
        }
        // Per candidate and phase (strict, loose, variable arity): whether it applies.
        let mut applies: Vec<[Option<bool>; 3]> = Vec::new();
        for one in &candidates {
            let mut phases = [Some(false); 3];
            for (phase, slot) in phases.iter_mut().enumerate() {
                if phase < 2 && one.params.len() != arguments.len() || phase == 2 && !one.method.rest {
                    continue;
                }
                let mut each = Vec::new();
                for (index, argument) in read.iter().enumerate() {
                    let of = if phase < 2 { Some(one.params[index].clone()) } else { taken_apart(one, index) };
                    let of = of.map_or(Ty::Unknown, |of| self.open(&of, &one.vars, 0));
                    each.push(self.accepts(row, argument, &of, phase > 0)?);
                    if each.last() == Some(&Some(false)) {
                        break;
                    }
                }
                // A protected method of another package may not be accessible.
                if one.method.access == '#' && !matches!(&one.owner, Id::Repo(file, _) if self.package(*file)? == self.package(row.file)?) && !matches!(split(row.expr.as_deref().unwrap_or(""), '|')[0].chars().next(), Some('b' | 'x')) {
                    each.push(None);
                }
                *slot = all(each);
            }
            applies.push(phases);
        }
        let possible: Vec<usize> = (0..candidates.len()).filter(|&at| applies[at].iter().any(|applies| *applies != Some(false))).collect();
        if let [only] = possible[..] {
            return Ok(Some(candidates.swap_remove(only)));
        }
        for phase in 0..3 {
            let applicable: Vec<usize> = possible.iter().copied().filter(|&at| applies[at][phase] != Some(false)).collect();
            if applicable.is_empty() {
                continue;
            }
            let sure = applicable.iter().all(|&at| applies[at][phase] == Some(true));
            let mut best = Vec::new();
            for &one in &applicable {
                let mut surely = true;
                for &other in applicable.iter().filter(|&&other| other != one) {
                    surely = surely && self.specific(row, &candidates[one], &candidates[other], &read, phase == 2)? == Some(true);
                }
                if surely {
                    best.push(one);
                }
            }
            // An unknown one does not matter when the most specific of all surely applies, or does wherever any other does: one of them must.
            if let [only] = best[..] {
                let mut surely = sure || applies[only][phase] == Some(true);
                if !surely && possible == applicable {
                    surely = true;
                    for &other in applicable.iter().filter(|&&other| other != only) {
                        surely = surely && self.follows(row, &candidates[only], &candidates[other], &read, phase)?;
                    }
                }
                if surely {
                    return Ok(Some(candidates.swap_remove(only)));
                }
            }
            break;
        }
        // Several with one signature end here too: any abstract one (JLS 15.12.2.5).
        // None applies when a type was misread or the code does not compile.
        let possible = if possible.is_empty() { (0..candidates.len()).collect() } else { possible };
        self.alike = self.shared(possible.iter().map(|&at| &candidates[at]))?;
        Ok(None)
    }

    /// The type `new` makes: the one written, or for `outer.new T()` (`i(E;T)`) the member type T of outer's type (JLS 15.9.1). `super(...)` (`x(E)`) makes the superclass.
    fn created(&mut self, row: &Row, of: &str) -> Read<Ty> {
        if of.starts_with("x(") {
            return self.value(row, of, Reading::Alone);
        }
        let Some(inner) = of.strip_prefix("i(").and_then(|of| of.strip_suffix(')')) else { return self.parse(&Scope::File(row.file, row.within.clone()), of, false) };
        let [outer, name] = split(inner, ';')[..] else { return Ok(Ty::Unknown) };
        let outer = self.value(row, outer, Reading::Alone)?;
        let Some((outer, _)) = self.instance(&outer) else { return Ok(Ty::Unknown) };
        let Some(id) = self.nested(&outer, name.split('<').next().unwrap_or(name))? else { return Ok(Ty::Unknown) };
        let generic = self.info(&id)?.is_some_and(|info| !info.vars.is_empty());
        Ok(Ty::Class(id, if generic { Rc::new([Ty::Unknown]) as Args } else { Rc::new([]) }))
    }

    /// The class every one of these methods returns: the call's value is one, whichever is chosen. Its type arguments may differ.
    fn shared<'c>(&mut self, methods: impl Iterator<Item = &'c Candidate>) -> Read<Option<Ty>> {
        let mut classes: Vec<Ty> = methods.map(|one| self.erased(&one.returns, &one.vars, 0)).collect();
        classes.dedup();
        let [Ty::Class(id, _)] = &classes[..] else { return Ok(None) };
        let count = self.info(id)?.map_or(1, |info| info.vars.len());
        Ok(Some(Ty::Class(id.clone(), vec![Ty::Unknown; count].into())))
    }

    /// Parameter type `of` with the method's own type parameters open to any type within their bounds.
    fn open(&self, of: &Ty, vars: &[(Rc<str>, Ty)], depth: usize) -> Ty {
        filled(of, &|mark, name| {
            if mark != '^' {
                return None;
            }
            let bound = vars.iter().find(|(of, _)| &**of == name).map(|(_, bound)| bound.clone());
            Some(match bound {
                Some(bound) if is_object(&bound) || depth > 1 => Ty::Any(None),
                Some(bound) => Ty::Any(Some(Rc::new(self.open(&bound, vars, depth + 1)))),
                None => Ty::Unknown,
            })
        })
    }

    /// Whether an argument can be passed where `of` is wanted (JLS 15.12.2.2, 15.12.2.3, 5.3).
    fn accepts(&mut self, row: &Row, argument: &Argument, of: &Ty, loose: bool) -> Read<Option<bool>> {
        let (kind, count, typed, values) = match argument {
            Argument::Value(value) => return self.converts(value, of, loose),
            Argument::Lambda { kind, count, typed, values } => (*kind, *count, *typed || *count == 0, values.clone()),
            Argument::Reference { of: from, name } => return self.refers(row, from, name, of),
        };
        if matches!(of, Ty::Any(_)) {
            return Ok(Some(true));
        }
        let (params, returns) = match self.function(of)? {
            (Some(function), _) => function,
            (None, never) => return Ok(if never { Some(false) } else { None }),
        };
        if params.len() != count {
            return Ok(Some(false));
        }
        let nothing = returns == Ty::Primitive("void");
        if nothing {
            return Ok(Some(kind != 'r'));
        }
        if kind == 'v' {
            return Ok(Some(false));
        }
        // Only a lambda with written parameter types (or none to write) is read further here.
        if !typed {
            return Ok(Some(true));
        }
        let mut each = Vec::new();
        for value in values {
            let value = self.value(row, value, Reading::Own)?;
            each.push(match value {
                Ty::Primitive("void") => Some(false),
                Ty::Unknown if opened(split(row.expr.as_deref().unwrap_or(""), '|')[0]).0 == 'u' => None,
                Ty::Unknown => if kind == 'r' { Some(true) } else { None },
                value => match self.converts(&value, &returns, true)? {
                    Some(false) => Some(false),
                    _ => Some(true),
                },
            });
        }
        Ok(all(each))
    }

    /// Whether a method reference fits a functional interface: some method takes what the interface gives, and returns something when the interface does.
    fn refers(&mut self, row: &Row, from: &str, name: &str, of: &Ty) -> Read<Option<bool>> {
        if matches!(of, Ty::Any(_)) {
            return Ok(Some(true));
        }
        let (params, returns) = match self.function(of)? {
            (Some(function), _) => function,
            (None, never) => return Ok(if never { Some(false) } else { None }),
        };
        let (from, named) = self.eval(row, from, Reading::Alone)?;
        if name == "new" {
            return Ok(match &from {
                // T[]::new takes the length (JLS 15.13.1).
                Ty::Array(_) => Some(params.len() == 1),
                Ty::Class(id @ Id::Repo(..), _) => {
                    let methods = self.of_type(id, "new")?;
                    // Without a constructor a class has one that takes nothing.
                    let made = methods.is_empty() && params.is_empty();
                    Some(made || methods.iter().any(|one| !one.read || if one.rest { params.len() + 1 >= one.params.len() } else { params.len() == one.params.len() }))
                }
                _ => Some(true),
            });
        }
        let Some((id, args)) = self.instance(&from) else { return Ok(None) };
        let members = self.members(&id, &args, name, row.file)?;
        if members.unread || members.candidates.iter().any(|one| !one.method.read) {
            return Ok(None);
        }
        let count = params.len();
        let taken = |one: &Candidate, count: usize| if one.method.rest { count + 1 >= one.params.len() } else { count == one.params.len() };
        let fits: Vec<&Candidate> = members.candidates.iter().filter(|one| taken(one, count) || named && count > 0 && taken(one, count - 1)).collect();
        Ok(match (&fits[..], &members.candidates[..]) {
            ([], _) => Some(false),
            // An exact method reference (JLS 15.13.1).
            ([only], [_]) if only.returns == Ty::Primitive("void") && returns != Ty::Primitive("void") => Some(false),
            ([_], [_]) => Some(true),
            _ => Some(true),
        })
    }

    fn converts(&mut self, of: &Ty, to: &Ty, loose: bool) -> Read<Option<bool>> {
        Ok(match (of, to) {
            (Ty::Unknown, _) | (_, Ty::Unknown) => None,
            (Ty::Above(each), _) => {
                let mut every = Vec::new();
                for one in each.iter() {
                    every.push(self.converts(one, to, loose)?);
                }
                all(every)
            }
            (Ty::Primitive("void"), _) => Some(false),
            (Ty::Primitive(of), Ty::Primitive(to)) => Some(widens(of, to)),
            (Ty::Primitive(_), _) if !loose => Some(false),
            (Ty::Primitive(of), _) => self.sub(&boxed(of), to)?,
            (_, Ty::Primitive(to)) => match of {
                Ty::Null | Ty::Array(_) => Some(false),
                Ty::Class(..) => Some(loose && unboxed(of).is_some_and(|of| widens(of, to))),
                Ty::Variable(_, _, Some(bound)) => Some(loose && unboxed(bound).is_some_and(|of| widens(of, to))),
                _ => None,
            },
            _ => self.sub(of, to)?,
        })
    }

    /// Whether `one` takes every argument that `other` does, as far as the type arguments no one knows decide it.
    fn follows(&mut self, row: &Row, one: &Candidate, other: &Candidate, arguments: &[Argument], phase: usize) -> Read<bool> {
        let (one, other) = (alike(one, other), alike(other, one));
        for (index, argument) in arguments.iter().enumerate() {
            let of = |one: &Candidate| if phase < 2 { one.params.get(index).cloned() } else { taken_apart(one, index) };
            let (Some(mine), Some(theirs)) = (of(&one), of(&other)) else { return Ok(false) };
            let (mine, theirs) = (self.open(&mine, &one.vars, 0), self.open(&theirs, &other.vars, 0));
            if mine == theirs || self.accepts(row, argument, &mine, phase > 0)? == Some(true) {
                continue;
            }
            // A `mine` hands all its type arguments on to `theirs`, and the argument is some `mine`: it is a `theirs` with those arguments only as this `mine`.
            let (Argument::Value(Ty::Class(of, args)), Ty::Class(mine, with), Ty::Class(theirs, wanted)) = (argument, &mine, &theirs) else { return Ok(false) };
            let Some(info) = self.info(mine)? else { return Ok(false) };
            let vars: Args = info.vars.iter().map(|(name, _)| Ty::Variable('%', name.clone(), None)).collect();
            let handed = self.seen_as(mine, &vars, theirs)?.0;
            if self.seen_as(of, args, mine)?.0.is_none() || !handed.is_some_and(|handed| vars.iter().all(|var| handed.contains(var))) || self.seen_as(mine, with, theirs)?.0.as_ref() != Some(wanted) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether `one` is more specific than `other` for the arguments (JLS 15.12.2.5).
    fn specific(&mut self, row: &Row, one: &Candidate, other: &Candidate, arguments: &[Argument], rest: bool) -> Read<Option<bool>> {
        let found = self.specific_as(row, one, other, arguments, rest)?;
        if found.is_some() || one.owner != other.owner {
            return Ok(found);
        }
        // What holds for the class's own type variables holds for whatever they stand for.
        Ok(self.specific_as(row, &alike(one, other), &alike(other, one), arguments, rest)?.filter(|is| *is))
    }

    fn specific_as(&mut self, row: &Row, one: &Candidate, other: &Candidate, arguments: &[Argument], rest: bool) -> Read<Option<bool>> {
        let count = if rest { arguments.len().max(one.params.len()).max(other.params.len()) } else { arguments.len() };
        let mut each = Vec::new();
        for index in 0..count {
            let (mine, theirs) = if rest { (taken_apart(one, index), taken_apart(other, index)) } else { (one.params.get(index).cloned(), other.params.get(index).cloned()) };
            let (Some(mine), Some(theirs)) = (mine, theirs) else { return Ok(None) };
            // `one`'s own type parameters stand for themselves.
            let mine = filled(&mine, &|mark, name| {
                if mark != '^' {
                    return None;
                }
                let bound = one.vars.iter().find(|(of, _)| &**of == name).map(|(_, bound)| filled(bound, &|mark, name| (mark == '^').then(|| Ty::Variable('!', name.into(), None))));
                Some(Ty::Variable('!', name.into(), bound.filter(|bound| *bound != Ty::Unknown).map(Rc::new)))
            });
            let theirs = self.open(&theirs, &other.vars, 0);
            let mut found = match (&mine, &theirs) {
                (Ty::Unknown, _) | (_, Ty::Unknown) => None,
                (Ty::Primitive(mine), Ty::Primitive(theirs)) => Some(widens(mine, theirs)),
                (Ty::Primitive(_), _) | (_, Ty::Primitive(_)) => match arguments.get(index) {
                    // The type of the argument decides which of a primitive and a reference is closer.
                    Some(Argument::Value(Ty::Primitive(_))) => Some(matches!(mine, Ty::Primitive(_))),
                    Some(Argument::Value(Ty::Unknown | Ty::Above(_))) | None => None,
                    Some(_) => Some(!matches!(mine, Ty::Primitive(_))),
                },
                // `theirs` takes the argument, whose type is `mine`.
                _ if matches!(arguments.get(index), Some(Argument::Value(of)) if *of == mine) => Some(true),
                _ => self.sub(&mine, &theirs)?,
            };
            if let (Some(argument @ (Argument::Lambda { .. } | Argument::Reference { .. })), false) = (arguments.get(index), found == Some(true)) {
                found = if self.sub(&theirs, &mine)? == Some(true) { Some(false) } else { self.closer(row, argument, &mine, &theirs)? };
            }
            each.push(found);
        }
        Ok(all(each))
    }

    /// Whether functional interface `mine` is more specific than `theirs` for a lambda or method reference.
    fn closer(&mut self, row: &Row, argument: &Argument, mine: &Ty, theirs: &Ty) -> Read<Option<bool>> {
        let (Some((_, mine)), Some((_, theirs))) = (self.function(mine)?.0, self.function(theirs)?.0) else { return Ok(None) };
        let value = match argument {
            // Parameters without types: only a subtype is more specific.
            Argument::Lambda { typed: false, count, .. } if *count > 0 => return Ok(Some(false)),
            Argument::Lambda { values, .. } => match values.first() {
                Some(value) => Some(self.value(row, value, Reading::Own)?),
                None => None,
            },
            Argument::Reference { of, name } => {
                let (from, _) = self.eval(row, of, Reading::Alone)?;
                let Some((id, args)) = self.instance(&from) else { return Ok(None) };
                match &self.members(&id, &args, name, row.file)?.candidates[..] {
                    [only] => Some(only.returns.clone()),
                    // Not exact.
                    _ => return Ok(Some(false)),
                }
            }
            Argument::Value(_) => return Ok(None),
        };
        Ok(match (&mine, &theirs) {
            (_, Ty::Primitive("void")) => Some(true),
            (Ty::Primitive("void"), _) => Some(false),
            (Ty::Primitive(one), Ty::Primitive(other)) => Some(widens(one, other)),
            (Ty::Primitive(_), _) => value.filter(|value| *value != Ty::Unknown).map(|value| matches!(value, Ty::Primitive(_))),
            (_, Ty::Primitive(_)) => value.filter(|value| *value != Ty::Unknown).map(|value| !matches!(value, Ty::Primitive(_))),
            (Ty::Variable('!', ..), Ty::Any(None)) => Some(true),
            _ => self.sub(&mine, &theirs)?,
        })
    }
}

/// `one` with the parameter types as its class writes them, when `other` is of the same class: then a type variable is one type in both.
fn alike(one: &Candidate, other: &Candidate) -> Candidate {
    if one.owner == other.owner { Candidate { params: one.method.params.clone(), vars: one.method.vars.clone(), ..one.clone() } } else { one.clone() }
}

/// Whether a method takes this many arguments.
fn fits(one: &Candidate, count: usize) -> bool {
    if one.method.rest { count + 1 >= one.params.len() } else { count == one.params.len() }
}

/// The parameter type argument `index` meets. For a varargs parameter it is the element type.
fn taken(one: &Candidate, index: usize) -> Option<Ty> {
    if one.method.rest && index + 1 >= one.params.len() { taken_apart(one, index) } else { one.params.get(index).cloned() }
}

fn taken_apart(one: &Candidate, index: usize) -> Option<Ty> {
    if index + 1 < one.params.len() {
        return one.params.get(index).cloned();
    }
    match one.params.last() {
        Some(Ty::Array(of)) if one.method.rest => Some((**of).clone()),
        Some(of) if index < one.params.len() => Some(of.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        index::{Index, SHARE, Scan},
        query::confirmed,
    };
    use std::collections::HashMap;

    /// Types every test uses. A name says what a value of the type can do: only R has r(), only Q has q().
    const TYPES: &str = "package p;
import java.util.*;
import java.util.function.*;
class R { void r() {} Q toQ() { return null; } static Q ofR(R r) { return null; } }
class S extends R {}
class Q { void q() {} R toR() { return null; } }
class Box<T> { Box(T t) {} T get() { return null; } <U> Box<U> map(Function<? super T, ? extends U> by) { return null; } void each(Consumer<? super T> by) {} T item; }
class Boxed extends Box<R> { Boxed() { super(null); } }
class Both<A, B> { A a() { return null; } B b() { return null; } }
interface Mark {}
class M {
    static <T> T first(List<T> all) { return null; }
    static <T> T same(T one) { return null; }
    static <T> T either(T one, T other) { return null; }
    static <T extends R> T bounded() { return null; }
    static <T extends R & Mark> T crossed() { return null; }
    static <T extends Built & Has & Comparable<T>> T faces(T one) { return null; }
    static <T extends R & Mark> void only(T one) {}
    static <T extends Q> void only(T one) {}
    static <T> T call(Supplier<T> by) { return null; }
    static <T> T made(Class<T> of) { return null; }
    static <A, B> B through(A a, Function<A, B> by) { return null; }
}
class F {
    static void wide(long x) {}
    static void wide(Integer x) {}
    static void loose(Object x) {}
    static void loose(int... x) {}
    static void near(Object x) {}
    static void near(R x) {}
    static void near(S x) {}
    static void cross(R a, Object b) {}
    static void cross(Object a, R b) {}
    static void run(Runnable by) {}
    static <V> void run(java.util.concurrent.Callable<V> by) {}
    static void count(Consumer<R> by) {}
    static void count(BiConsumer<R, R> by) {}
    static void text(CharSequence x) {}
    static void text(Number x) {}
    static <T extends R> void bound(Limit<T> of, R r) {}
    static void bound(Limit<R> of, Q q) {}
    static R alike(R x) { return null; }
    static R alike(Q x) { return null; }
    static R apart(R x) { return null; }
    static Q apart(Q x) { return null; }
    static void away(String x) {}
    static void away(org.ext.A x) {}
    static void listed(List<R> all) {}
    static void listed(Collection<String> all) {}
    static void spread(int count, R... all) {}
    static void spread(int count, byte[]... all) {}
    static <T> void filled(T one, Function<Integer, T[]> by) {}
    static <T> void filled(T one, Supplier<T> by) {}
    static void kind(Class<?> of) {}
    static void kind(String of) {}
    static void timed(Runnable by) {}
    static <T> void timed(java.util.concurrent.Callable<T> by) {}
    static void caught(MainError e) {}
    static void caught(R r) {}
    void own() {}
}
class Far extends org.ext.Base { void only() {} void two() {} void two(int x) {} }
class Listed extends Thread { void two() {} void two(int x) {} void setName(R r) {} }
record Pair(R left, List<Q> right) {}
enum Kind { ONE; void k() {} }
interface Has { static void fixed() {} default void given() {} }
class Uses implements Has {}
class Limit<T extends R> {}
class Chain<U extends Chain<U>> { static <V extends Chain<V>> V start() { return null; } U next() { return null; } void end() {} }
class Link extends Chain<Link> {}
interface Built { void b(); }
class Near { void lone() {} void pair() {} void pair(int x) {} }
class Nest { static class In { In() {} In(int x) {} } class Held { void h() {} } static class Own { Own(Function<R, Q> by) {} void o() {} } interface Face {} }
interface Nested { class Held { void n() {} } }
class Holder<A, B> { Holder(A a, Function<A, B> by) {} A in() { return null; } B out() { return null; } }
class Other extends R {}
record Whole(R one, Function<R, Q> by) {}
record Short(Function<R, Q> by) { Short { by.apply(null); } Short(String name) { this(x -> null); } }
class MainError extends RuntimeException { void main() {} }
class OneError extends MainError {}
class OtherError extends MainError {}
class Kid extends Nest {}
interface Sub<T> { void on(T t); }
interface FastSub<T> extends Sub<T> {}
interface PairSub<T, U> extends Sub<T> {}
class Taken<T, U> implements FastSub<T>, PairSub<T, U> { Taken(T t, U u) {} public void on(T t) {} }
class Source<T> {
    void to(Sub<? super T> by) {}
    void to(FastSub<? super T> by) {}
    void to(Runnable by) {}
    void two(Sub<? super T> by) {}
    void two(PairSub<? super T, R> by) {}
    void made(Built by, Sub<T> of) {}
    void made(FastBuilt by, Sub<T> of) {}
    static void out(org.ext.A a, int x) {}
    static void out(org.ext.B b, int x) {}
}
interface FastBuilt extends Built {}
class Marked extends R implements Mark {}
class Rest { static R rest(@Deprecated Object x, final R @p.Mark ... all) { return all[0]; } static Q rest(Object x) { return null; } }
";

    /// Each case is a statement, a method it calls, and the line of `TYPES` that call must link to (its start), or "" for no link. An import's link has no line: the definition's name.
    fn check(what: &str, cases: &[(&str, &str, &str)]) {
        check_with("", what, cases);
    }

    /// `imports`: more imports of the calling file, on one line.
    fn check_with(imports: &str, what: &str, cases: &[(&str, &str, &str)]) {
        let body: String = cases.iter().map(|(statement, ..)| format!("        {{ {statement} }}\n")).collect();
        let head = "package p;\nimport java.util.*;IMPORTS\nclass Use {\n    void use(R r, S s, Q q, List<R> rs, List<? extends R> up, List<? super R> down, List raw, Box<R> box, Both<R, Q> both, Map<R, List<Q>> map, R[] array, int i, Integer boxed, boolean yes, Object o) {\n".replace("IMPORTS", imports);
        let links = links(what, &format!("{head}{body}    }}\n}}\n"));
        let types: Vec<&str> = TYPES.lines().map(str::trim).collect();
        for (at, (statement, name, want)) in cases.iter().enumerate() {
            let line = head.lines().count() + 1 + at;
            let got: Vec<&str> = links.iter().filter(|link| link.1 == line && link.2 == *name).map(|link| link.6.map_or(link.5.as_str(), |(from, _)| types[from - 1])).collect();
            match want.is_empty() {
                true => assert!(got.is_empty(), "{what}: {statement}: {name} must not link, got {got:?}"),
                false => assert!(got.len() == 1 && got[0].starts_with(want), "{what}: {statement}: {name} must link to {want}, got {got:?}"),
            }
        }
    }

    /// The links of p/Use.java with this text.
    fn links(what: &str, text: &str) -> Vec<crate::query::Confirmed> {
        let dir = std::env::temp_dir().join(format!("galpi-java-types-{}-{what}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("p")).unwrap();
        std::fs::write(dir.join("p/Types.java"), TYPES).unwrap();
        // In its own header, Outer's member Built is not in scope yet: the name is the package's interface.
        std::fs::write(dir.join("p/Outer.java"), "package p; abstract class Outer implements Built { Outer built() { return this; } static class Built {} }").unwrap();
        std::fs::write(dir.join("p/Use.java"), text).unwrap();
        let mut index = Index::open(&dir, &dir.join("index.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        while !index.settle(usize::MAX, SHARE).unwrap() {}
        // Whichever call is asked for first, each has the same link.
        let calls: Vec<i64> = index.db().prepare("SELECT id FROM call WHERE expr IS NOT NULL").unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
        let all = |first: Option<&i64>| {
            let mut rules = super::Rules::new(index.db());
            first.into_iter().chain(&calls).map(|&call| (call, rules.link(call).unwrap())).collect::<HashMap<_, _>>()
        };
        let whole = all(None);
        calls.iter().for_each(|call| assert_eq!(all(Some(call)), whole, "{what}: call {call} asked for first"));
        let links = confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 == "p/Use.java").collect();
        drop(index);
        let _ = std::fs::remove_dir_all(&dir);
        links
    }

    #[test]
    fn a_receivers_type_arguments_replace_the_classs_type_variables() {
        check(
            "receiver",
            &[
                ("box.get().r();", "r", "class R "),
                ("box.item.r();", "r", "class R "),
                ("new Boxed().get().r();", "r", "class R "),
                ("both.b().q();", "q", "class Q "),
                ("both.b().r();", "r", ""),
                ("map.get(r).get(0).q();", "q", "class Q "),
                ("map.entrySet().iterator().next().getKey().r();", "r", "class R "),
            ],
        );
    }

    #[test]
    fn a_wildcard_gives_its_upper_bound_and_a_raw_type_its_erasure() {
        check("wildcard", &[("up.get(0).r();", "r", "class R "), ("down.get(0).r();", "r", ""), ("raw.get(0).r();", "r", ""), ("F.near(raw.get(0));", "near", "static void near(Object x)")]);
    }

    #[test]
    fn a_type_argument_of_an_argument_fixes_a_type_parameter() {
        check("equal", &[("M.first(rs).r();", "r", "class R "), ("M.first(up).r();", "r", "class R "), ("M.first(raw).r();", "r", ""), ("Optional.of(r).get().r();", "r", "class R ")]);
    }

    #[test]
    fn an_arguments_type_bounds_a_type_parameter_from_below() {
        check(
            "lower",
            &[
                ("M.same(r).r();", "r", "class R "),
                ("M.either(s, r).r();", "r", "class R "),
                ("M.either(r, null).r();", "r", "class R "),
                // Their least upper bound is not one of the two.
                ("M.either(r, q).r();", "r", ""),
                ("M.either(r, q).q();", "q", ""),
                ("M.either(s, new Other()).r();", "r", "class R "),
                ("List.of(s, new Other()).forEach(x -> x.r());", "r", "class R "),
            ],
        );
    }

    #[test]
    fn written_type_arguments_and_bounds_give_a_type_parameter_nothing_else_fixes() {
        check(
            "bounds",
            &[
                ("M.<R>same(null).r();", "r", "class R "),
                ("M.bounded().r();", "r", "class R "),
                ("M.crossed().r();", "r", "class R "),
                ("M.faces(null).b();", "b", "interface Built "),
                ("M.only(new Marked());", "only", "static <T extends R & Mark>"),
                ("M.only(q);", "only", "static <T extends Q>"),
                ("M.only(r);", "only", ""),
            ],
        );
        let text = "package p;
class Use<T extends R & Mark> {
    T item;
    void go() {
        item.r(); //= r class R
        M.only(item); //= only static <T extends R & Mark>
    }
    <V extends Has & Comparable<V>> void with(V v) {
        v.given(); //= given interface Has
        M.only(v); //= only
    }
}
";
        check_marked("both-bounds", text);
    }

    #[test]
    fn a_lambdas_value_gives_the_return_type() {
        check(
            "lambda-value",
            &[
                ("M.call(() -> q).q();", "q", "class Q "),
                ("box.map(x -> x.toQ()).get().q();", "q", "class Q "),
                ("box.map(x -> { if (yes) return x.toQ(); return null; }).get().q();", "q", "class Q "),
                ("M.through(r, x -> x.toQ()).q();", "q", "class Q "),
                ("box.map(x -> o.unknown()).get().q();", "q", ""),
            ],
        );
    }

    #[test]
    fn a_lambda_parameter_comes_from_the_functional_interface() {
        check(
            "lambda-parameter",
            &[
                ("box.each(x -> x.r());", "r", "class R "),
                ("rs.forEach(x -> x.r());", "r", "class R "),
                ("rs.stream().filter(x -> x != null).map(x -> x.toQ()).forEach(y -> y.q());", "q", "class Q "),
                ("map.forEach((k, v) -> v.get(0).q());", "q", "class Q "),
                ("java.util.function.Consumer<R> by = x -> x.r();", "r", "class R "),
            ],
        );
    }

    #[test]
    fn a_method_reference_returns_what_the_method_it_names_returns() {
        check(
            "reference",
            &[
                ("box.map(R::toQ).get().q();", "q", "class Q "),
                ("box.map(R::ofR).get().q();", "q", "class Q "),
                ("M.call(q::toR).r();", "r", "class R "),
                ("M.call(R::new).r();", "r", "class R "),
                ("box.map(R::missing).get().q();", "q", ""),
                // A generic method's result follows what the reference is given.
                ("box.map(M::same).get().r();", "r", "class R "),
                ("rs.stream().map(List::of).forEach(x -> x.get(0).r());", "r", "class R "),
                ("box.map(M::bounded).get().r();", "r", ""),
            ],
        );
    }

    #[test]
    fn a_diamonds_type_arguments_come_from_its_arguments() {
        check(
            "diamond",
            &[
                ("new Box<>(r).get().r();", "r", "class R "),
                ("new Box<R>(r).get().r();", "r", "class R "),
                ("var made = new Box<>(q); made.get().q();", "q", "class Q "),
                ("new Box<>(o.unknown()).get().r();", "r", ""),
                ("new Holder<>(r, x -> x.toQ()).out().q();", "q", "class Q "),
                ("new Holder<>(r, x -> x.toQ()).in().r();", "r", "class R "),
            ],
        );
    }

    #[test]
    fn values_of_other_expressions_have_types() {
        check(
            "expressions",
            &[
                ("array[0].r();", "r", "class R "),
                ("for (var x : rs) { x.r(); }", "r", "class R "),
                ("var x = box.get(); x.r();", "r", "class R "),
                ("(yes ? s : r).r();", "r", "class R "),
                ("(yes ? q : r).r();", "r", ""),
                ("new Pair(r, null).right().get(0).q();", "q", "class Q "),
                ("Kind.values()[0].k();", "k", "enum Kind "),
                ("Kind.valueOf(null).k();", "k", "enum Kind "),
            ],
        );
    }

    #[test]
    fn overloads_are_tried_without_boxing_then_with_it_then_as_varargs() {
        check(
            "phases",
            &[
                ("F.wide(i);", "wide", "static void wide(long x)"),
                ("F.wide(boxed);", "wide", "static void wide(Integer x)"),
                ("F.loose(i);", "loose", "static void loose(Object x)"),
                ("F.loose(i, i);", "loose", "static void loose(int... x)"),
            ],
        );
    }

    #[test]
    fn the_most_specific_overload_is_chosen_and_none_when_there_is_no_one() {
        check(
            "specific",
            &[
                ("F.near(s);", "near", "static void near(S x)"),
                ("F.near(r);", "near", "static void near(R x)"),
                ("F.near(q);", "near", "static void near(Object x)"),
                ("F.near(o.unknown());", "near", ""),
                ("F.cross(r, q);", "cross", "static void cross(R a, Object b)"),
                ("F.cross(r, r);", "cross", ""),
                ("F.text(M.same(\"a\"));", "text", "static void text(CharSequence x)"),
            ],
        );
    }

    #[test]
    fn a_call_no_overload_is_chosen_for_still_has_the_class_all_of_them_return() {
        check("alike", &[("F.alike(o.unknown()).r();", "r", "class R "), ("F.alike(o.unknown());", "alike", ""), ("F.apart(o.unknown()).r();", "r", "")]);
    }

    #[test]
    fn methods_every_object_has_return_what_the_language_says() {
        check(
            "common",
            &[
                ("F.text(o.unknown().toString());", "text", "static void text(CharSequence x)"),
                ("F.wide(o.unknown().hashCode());", "wide", "static void wide(long x)"),
                ("M.made(r.getClass()).r();", "r", "class R "),
                ("array.clone()[0].r();", "r", "class R "),
            ],
        );
    }

    #[test]
    fn a_variable_bounded_by_itself_keeps_its_bound_along_a_chain() {
        check("self", &[("Chain.<Link>start().next().next().next().end();", "end", "class Chain<"), ("class In<U extends Chain<U>> { void in(U u) { u.next().next().next().end(); } }", "end", "class Chain<")]);
        check("header", &[("new Outer().built().b();", "b", "interface Built ")]);
    }

    #[test]
    fn a_qualified_super_is_the_superclass_of_a_class_around_or_an_interface_of_this_one() {
        check(
            "super",
            &[
                ("class In extends Box<R> implements Has { In() { super(null); } void in() { Runnable by = new Runnable() { public void run() { In.super.get().r(); } }; } }", "r", "class R "),
                ("class Of extends R implements Has { void given() {} void of() { Has.super.given(); } }", "given", "interface Has "),
            ],
        );
    }

    #[test]
    fn variable_arity_with_an_annotation_before_the_dots_is_read() {
        check("rest", &[("Rest.rest(o, r, r).r();", "r", "class R "), ("Rest.rest(o).q();", "q", "class Q ")]);
    }

    /// `check` wants one link per call, so a type two queries find (an import's, a holder's) must not be linked twice.
    #[test]
    fn a_constructor_call_links_to_its_type_once_however_the_type_is_named() {
        check_with(
            "import p.Nest.Own;",
            "made",
            &[
                ("new R();", "R", "R"),
                ("new Nest.In(1);", "In", "class Nest "),
                ("new Nest.Face() {};", "Face", "class Nest "),
                ("new Own(null);", "Own", "class Nest "),
                ("new Kid.In();", "In", "class Nest "),
                ("new Kid.Face() {};", "Face", "class Nest "),
                ("new Kid().new Held();", "Held", "class Nest "),
                ("Kid kid = null; kid.new Held().h();", "h", "class Nest "),
                ("class Held {} new Kid().new Held();", "Held", "class Nest "),
                ("new Own(x -> x.toQ()).hashCode();", "toQ", "class R "),
                ("new Kid.Gone();", "Gone", ""),
            ],
        );
    }

    #[test]
    fn types_of_one_name_in_a_file_are_told_apart_by_what_is_around_them() {
        let text = "package p;
class Use {
    static class A {
        static class In { R to() { return null; } In self() { return null; } }
        In in;
    }
    static class B {
        static class In { Q to() { return null; } }
        In in;
        void own() { mine(new In()); } //= mine void mine(In in)
        void mine(In in) {}
        void mine(A.In in) {}
    }
    static class C extends A {
        void inherited() { new In().to().r(); } //= r class R
    }
    void members(A a, B b, B.In c) {
        a.in.self().to(); //= to static class In { R
        b.in.to(); //= to static class In { Q
        c.to().q(); //= q class Q
        new A.In().to().r(); //= r class R
        new In().to(); //= to
    }
    void left() {
        class Local { R to() { return null; } }
        new Runnable() {
            public void run() {
                new Local().to(); //= to class Local { R
            }
        };
    }
    void right() {
        class Local { Q to() { return null; } }
        new Local().to(); //= to class Local { Q
    }
    void both() {
        { class Local { R to() { return null; } } }
        { class Local { Q to() { return null; } } }
        new Local().to(); //= to
    }
}
";
        check_marked("twins", text);
    }

    #[test]
    fn a_bare_get_class_and_a_field_of_a_qualified_type_have_types() {
        let text = "package p;
class Use {
    static R kept;
    class In {}
    void here() {
        class Local {}
        M.made(getClass()).here(); //= here void here() {
        p.Use.kept.r(); //= r class R
        p.Use.gone.r(); //= r
        new R() { void in() { M.made(getClass()).r(); } }; //= r class R
    }
}
";
        check_marked("own-class", text);
    }

    #[test]
    fn a_method_an_anonymous_class_declares_is_linked_under_the_rules_of_a_named_class() {
        let text = "package p;
enum Mode {
    ON {
        void start() { set(null); } //= set void set(R r) {}
        void set(R r) {}
        void set(int of) {}
    };
    void start() {}
}
class Use {
    Runnable field = new Runnable() {
        public void run() { step(); this.step(); } //= step private void step() {}
        private void step() {}
    };
    void near(R r) {}
    void go(R r, Q q) {
        new Near() {
            void lone() {}
            void pair(R r) {}
            void in() {
                lone(); //= lone void lone() {}
                pair(r); //= pair void pair(R r) {}
                pair(1); //= pair class Near {
                near(r); //= near void near(R r) {}
            }
        }.in(); //= in void in() {
        new org.ext.Task() {
            void one(R r) {}
            void two(R r) {}
            void two() {}
            void in() {
                one(r); //= one void one(R r) {}
                two(r); //= two
            }
        };
        new Box<R>(r) {
            R get() { return null; }
            void in() {
                get().r(); //= r class R
                new Box<Q>(q) { Q get() { return null; } void in() { get().q(); } }; //= q class Q
            }
        };
    }
}
";
        check_marked("anonymous", text);
    }

    /// A line's `//= name want`: the line its calls of that name must link to starts with `want`; without `want` they must not link.
    fn check_marked(what: &str, text: &str) {
        let links = links(what, text);
        let lines: Vec<&str> = text.lines().map(str::trim).collect();
        let types: Vec<&str> = TYPES.lines().map(str::trim).collect();
        for (at, line) in lines.iter().enumerate() {
            let Some((code, case)) = line.split_once("//= ") else { continue };
            let (name, want) = case.split_once(' ').unwrap_or((case, ""));
            let got: Vec<&str> = links.iter().filter(|link| link.1 == at + 1 && link.2 == name).filter_map(|link| Some(if link.4 == "p/Use.java" { lines[link.6?.0 - 1] } else { types[link.6?.0 - 1] })).collect();
            match want.is_empty() {
                true => assert!(got.is_empty(), "{line}: got {got:?}"),
                false => assert!(got.len() == code.matches(&format!("{name}(")).count() && got.iter().all(|got| got.starts_with(want)), "{line}: got {got:?}"),
            }
        }
    }

    /// A lambda's parameter may come from what the call it is passed to is made for (JLS 18.5.2).
    #[test]
    fn what_a_call_is_made_for_types_its_lambdas() {
        let text = "package p;
import java.util.*;
import java.util.function.*;
import java.util.stream.*;
enum Op {
    ONE(x -> x.r()), //= r class R
    TWO(\"two\", x -> x.toQ()) { //= toQ class R
        void more() {}
    };
    Op(Consumer<R> by) {}
    Op(String name, Function<R, Q> by) {}
}
class Use {
    Comparator<R> field = Comparator.comparing(x -> x.toQ().toString()); //= toQ class R
    Consumer<R>[] array = { x -> x.r() }; //= r class R
    Function<R, Function<Q, R>> nested = a -> b -> b.toR(); //= toR class Q
    Function<R, Supplier<Q>> later = a -> () -> a.toQ(); //= toQ class R
    Function<R, Optional<Q>> mapped = a -> Optional.of(a).map(b -> b.toQ()); //= toQ class R
    Use(Consumer<R> by) {}
    Use() {
        this(x -> x.r()); //= r class R
    }
    static Stream<BiConsumer<R, Q>> all() {
        return Stream.of((a, b) -> a.r(), //= r class R
            (a, b) -> b.q()); //= q class Q
    }
    static List<Map.Entry<String, Consumer<R>>> named() {
        return List.of(Map.entry(\"one\", x -> x.r())); //= r class R
    }
    static <T> void any(Consumer<T> by) {}
    static <T> List<T> both(T one, Consumer<T> by) { return null; }
    static <T> List<T> made(Function<T, Q> by) { return null; }
    static <T> T kept(Function<T, Q> by) { return null; }
    static void took(List<? extends R> all) {}
    static void took(int count) {}
    static void lent(List<? super R> all) {}
    static void plain(Object all) {}
    void go(List<R> rs, Q q, S s, Object o, boolean yes, int i) {
        rs.stream().collect(Collectors.groupingBy(x -> x.toQ())).get(q).get(0).r(); //= toQ class R
        rs.stream().collect(Collectors.groupingBy(x -> x.toQ(), Collectors.toList())).get(q).get(0).r(); //= r class R
        rs.stream().collect(Collectors.groupingBy(R::toQ, Collectors.mapping(y -> y.toQ(), Collectors.toList()))).get(q).get(0).q(); //= toQ class R
        rs.stream().collect(Collectors.toMap(x -> 1, x -> x.toQ(), (one, other) -> one.toR().toQ())); //= toR class Q
        rs.stream().sorted(Comparator.comparing(x -> x.toQ().toString())).forEach(x -> x.r()); //= toQ class R
        rs.sort(yes ? Comparator.comparing(x -> x.toQ().toString()) : null); //= toQ class R
        took(made(x -> x.toQ())); //= toQ class R
        lent(made(x -> x.toQ())); //= toQ class R
        R r = kept(x -> x.toQ()); //= toQ class R
        List<R> cast = (List<R>) made(x -> x.toQ()); //= toQ
        // Nothing says more than Object.
        any(x -> x.r()); //= r
        both(s, x -> x.r()); //= r class R
        // A target that cannot be read is taken to say no more than the arguments do.
        o.unknown(both(s, x -> x.r())); //= r class R
        o.unknown(any(x -> x.r())); //= r
        plain(made(x -> x.toQ())); //= toQ
        any(yes ? x -> x.r() : null); //= r
        Comparator<R> by = switch (i) { //= x
            case 0 -> Comparator.comparing(x -> x.toQ().toString()); //= toQ class R
            default -> { yield Comparator.comparing(x -> x.toQ().toString()); } //= toQ class R
        };
        unknown(made(x -> x.toQ())); //= toQ
    }
}
";
        check_marked("made-for", text);
    }

    /// A generic call passed as an argument has the type arguments what it is passed for wants, when what it is given allows them.
    #[test]
    fn a_generic_call_as_an_argument_chooses_an_overload_by_what_it_can_be() {
        check(
            "nested-generic",
            &[
                ("F.listed(List.of(r));", "listed", "static void listed(List<R> all)"),
                ("F.listed(List.of(s));", "listed", "static void listed(List<R> all)"),
                ("F.listed(List.of(\"a\"));", "listed", "static void listed(Collection<String> all)"),
                ("F.listed(List.of(o.unknown()));", "listed", ""),
                ("F.listed(new ArrayList<>(rs));", "listed", "static void listed(List<R> all)"),
                ("F.spread(1, rs.toArray(new R[0]));", "spread", "static void spread(int count, R... all)"),
                ("F.spread(1, rs.stream().toArray(R[]::new));", "spread", "static void spread(int count, R... all)"),
                ("F.near(yes ? s : new Other());", "near", "static void near(R x)"),
                ("F.near(yes ? q : new Other());", "near", "static void near(Object x)"),
                ("F.filled(r, R[]::new);", "filled", "static <T> void filled(T one, Function<Integer, T[]> by)"),
                ("F.filled(r, Marked::new);", "filled", "static <T> void filled(T one, Supplier<T> by)"),
                ("F.timed(() -> M.same(null));", "timed", "static <T> void timed(java.util.concurrent.Callable<T> by)"),
                ("Long l = null; F.wide(yes ? 0 : l);", "wide", "static void wide(long x)"),
                ("List.of(List.of(r), List.of(r, s)).forEach(x -> x.get(0).r());", "r", "class R "),
                ("java.util.stream.Stream.of(List.of(r), List.of(r, s)).flatMap(Collection::stream).toList().get(0).r();", "r", "class R "),
                // The overload is chosen without the lambda, whose parameter nothing outside `map` decides.
                ("F.near(box.map(x -> x.toQ().toR()));", "toR", "class Q "),
                ("F.near(box.map(x -> x.toQ().toR()));", "near", "static void near(Object x)"),
                // Class<S> and Class<Other> are both a Class<? extends R>, Class<S> and Class<Q> only a Class<?>.
                ("List.of(S.class, Other.class).forEach(x -> M.made(x).r());", "r", "class R "),
                ("List.of(S.class, Q.class).forEach(x -> F.kind(x));", "kind", "static void kind(Class<?> of)"),
                ("new Whole(r, x -> x.toQ());", "toQ", "class R "),
                ("new Short(x -> x.toQ());", "toQ", "class R "),
                // A variable's type is settled where it is declared.
                ("var few = List.of(s); var more = List.of(s, s); F.listed(few);", "listed", ""),
                ("var few = List.of(r); var more = List.of(r, r); F.listed(List.of(few, more).get(0));", "listed", "static void listed(List<R> all)"),
                // What a method reference takes is not known, so neither is what it returns.
                ("var all = java.util.stream.Stream.of(o.unknown()).flatMap(Collection::stream).toList(); F.near(all.get(0));", "near", ""),
            ],
        );
    }

    #[test]
    fn an_anonymous_class_sees_its_own_fields_and_the_member_types_it_inherits() {
        let text = "package p;
class Use {
    interface Kept { R kept(); }
    void go(boolean yes) {
        new Nested() {
            R d;
            public void take(Held held, Object d) {
                held.n(); //= n interface Nested
                this.d.r(); //= r class R
                new Kid() {
                    void two(Own own, Held held, Held.Gone gone) {
                        own.o(); //= o class Nest
                        held.h(); //= h class Nest
                    }
                };
            }
        };
        try {
            if (yes) return;
        } catch (OneError | OtherError e) {
            F.caught(e); //= caught static void caught(MainError e)
            e.main(); //= main class MainError
        }
    }
}
";
        check_marked("anonymous-members", text);
    }

    #[test]
    fn a_published_librarys_signatures_apply_where_its_type_is_imported() {
        let calls = [
            ("verify(r).r();", "r"),
            ("verify(r, times(2)).r();", "r"),
            ("inOrder(r).verify(r).r();", "r"),
            ("doThrow(new Error()).when(r).r();", "r"),
            ("mock(R.class).r();", "r"),
            ("ArgumentCaptor<R> kept = null; kept.getValue().r();", "r"),
        ];
        let with = |want| calls.map(|(statement, name)| (statement, name, want));
        check_with("import static org.mockito.Mockito.*;import org.mockito.*;", "published", &with("class R "));
        check_with("import static org.example.Mockito.*;import org.example.*;", "unlisted", &with(""));
        check("unimported", &with(""));
        check_with(
            "import static org.assertj.core.api.Assertions.*;import org.assertj.core.api.*;",
            "asserted",
            &[
                ("assertThat(rs).allSatisfy(x -> x.r());", "r", "class R "),
                ("assertThat(rs.stream()).map(x -> x.toQ()).first().satisfies(y -> y.q());", "q", "class Q "),
                ("new Condition<R>(x -> x.toQ() == null, \"no Q\");", "toQ", "class R "),
            ],
        );
        // What protoc writes: past the superclass, a bare call has the methods of the class around too.
        let written = |of: &str| format!("new Near() {{ void in() {{ new {of}() {{ void go() {{ pair(); }} }}; }} }};");
        check_with("import com.google.protobuf.*;", "generated", &[(&written("AbstractParser<Message>"), "pair", "class Near "), (&written("Unlisted"), "pair", "")]);
        // Assert's members are known, so its star import leaves `same` to M.
        check_with("import static org.junit.Assert.*;import static p.M.*;", "assert", &[("same(r).r();", "r", "class R "), ("assertThrows(Error.class, null).getMessage();", "assertThrows", "")]);
    }

    #[test]
    fn an_unknown_type_argument_does_not_hide_the_most_specific_method_when_it_cannot_decide() {
        check(
            "unsure",
            &[
                ("Source<R> source = null; source.to(new Taken<>(null, null));", "to", "void to(FastSub<"),
                ("new Source<>().to(new Taken<>(null, null));", "to", "void to(FastSub<"),
                // Only U tells whether the PairSub fits. Any U may be meant where nothing gives it.
                ("Source<R> source = null; source.two(new Taken<>(null, o.unknown()));", "two", ""),
                ("Source<R> source = null; source.two(new Taken<>(null, null));", "two", "void two(PairSub<"),
                ("Source<R> source = null; source.two(new Taken<>(null, q));", "two", "void two(Sub<"),
                ("Source<R> source = null; source.made(() -> {}, new Taken<>(null, null));", "made", "void made(FastBuilt"),
                ("org.ext.A a = null; Source.out(a, 1);", "out", "static void out(org.ext.A"),
                ("org.ext.C c = null; Source.out(c, 1);", "out", ""),
            ],
        );
    }

    #[test]
    fn past_an_anonymous_class_of_an_outside_type_only_a_method_declared_alone_is_linked() {
        let within = |of: &str| format!("new Near() {{ void in() {{ new {of}() {{ void go() {{ lone(); pair(); }} }}; }} }};");
        check("alone", &[(&within("org.ext.Task"), "lone", "class Near "), (&within("org.ext.Task"), "pair", ""), (&within("Runnable"), "pair", "class Near ")]);
    }

    #[test]
    fn a_wildcard_is_within_the_bound_its_type_declares() {
        check("within", &[("F.bound((Limit<?>) null, r);", "bound", "static <T extends R> void bound(Limit<T> of, R r)")]);
    }

    #[test]
    fn a_listed_type_is_not_a_type_from_outside_the_list() {
        check("listed", &[("F.away(\"a\");", "away", "static void away(String x)"), ("F.away(null);", "away", "")]);
    }

    #[test]
    fn a_lambda_chooses_an_overload_by_its_parameter_count_and_by_whether_it_gives_a_value() {
        check(
            "lambda-overload",
            &[
                ("F.run(() -> {});", "run", "static void run(Runnable by)"),
                ("F.run(() -> o);", "run", "static <V> void run("),
                ("F.count(x -> {});", "count", "static void count(Consumer<R> by)"),
                ("F.count((x, y) -> {});", "count", "static void count(BiConsumer<R, R> by)"),
            ],
        );
    }

    #[test]
    fn a_link_keeps_the_rules_for_classes_outside_the_repository_and_for_static_methods() {
        check(
            "rules",
            &[
                // The class chain reaches a class nothing knows: only the one method of that name the class declares.
                ("new Far().only();", "only", "class Far "),
                ("new Far().two();", "two", ""),
                // Every method of a class the library list has is known.
                ("new Listed().two();", "two", "class Listed "),
                ("new Listed().setName(r);", "setName", "class Listed "),
                ("new Listed().setName(\"a\");", "setName", ""),
                ("F.own();", "own", ""),
                ("new Uses().given();", "given", "interface Has "),
                ("Uses.fixed();", "fixed", ""),
                ("Has.fixed();", "fixed", "interface Has "),
            ],
        );
    }
}
