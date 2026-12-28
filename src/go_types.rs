//! Go: the type of what a call is made on, and the method it names, from what the files write (`go_read.rs`) and the signatures in `rules/go-library.txt`.
//!
//! A selector follows the language's rule: the one field or method at the shallowest depth of embedding, or none when that depth has two, or a type that is not read at that depth or above.
//! A type that is not read does not matter where it cannot have the name: a name of another package that does not start with an uppercase letter is another name,
//! and a method an interface has from two interfaces it embeds is one method.
//! A type from outside the repository that the list does not have is `Outside`: a call on it is of no definition here, and so is one on what it gives.
//! Nothing is taken from a name being the only one.
//! Names are looked up through the rows other queries use: a file's own package-level definitions, then its import rows without a path (`scope` in index.rs).
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use rusqlite::{params, Connection, OptionalExtension};

use crate::hierarchy::On;
use crate::go_read::PREDECLARED;
use crate::properties::Held;

const LIBRARY: &str = include_str!("../rules/go-library.txt");
/// The file of what the list has. No file of an index has this id.
const LISTED: i64 = 0;
/// The name of what says where a struct without a name is written, among its fields.
const WRITTEN: &str = "@";
/// How many readings may be inside one another. A type or value that goes deeper is not read, nor one that depends on itself.
const DEEPEST: usize = 200;

type Read<T> = rusqlite::Result<T>;
type Args = Rc<[Ty]>;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Id {
    /// File and symbol of a type of the repository.
    Repo(i64, i64),
    /// A line of the list.
    Library(usize),
    /// A type the index has no one definition of (generated code, a file left out of the build), in a file that declares methods on it: the file and the first of them.
    Missing(i64, i64),
}

#[derive(Clone, Debug)]
enum Ty {
    Unknown,
    Predeclared(&'static str),
    Named(Id, Args),
    Pointer(Rc<Ty>),
    /// Arrays too.
    Slice(Rc<Ty>),
    Map(Rc<(Ty, Ty)>),
    Channel(Rc<Ty>),
    Function(Rc<Signature>),
    Struct(Rc<Fields>, Rc<Scope>),
    Interface(Rc<Methods>, Rc<Scope>),
    /// `A|B`: no methods and no fields.
    Union,
    /// A type parameter of the function around, with its constraint.
    Open(Rc<Ty>),
    /// A type parameter of the function being called.
    Infer(usize),
    /// The values of a call that gives several.
    Several(Args),
    /// A function with type parameters not all given.
    Generic(Rc<Callee>),
    /// Something of a package outside the repository that the list does not have. What it gives is outside too: only its type arguments can bring a type of the repository back.
    /// True if they may.
    Outside(bool),
}

/// What a selected name is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Member {
    /// A method of the repository.
    Here(i64),
    /// A field, or a method no symbol stands for.
    Other,
    /// A method or field of something outside the repository.
    Outside,
}

#[derive(Debug)]
struct Signature {
    params: Vec<Ty>,
    /// The last parameter is variadic. Its type is the slice.
    spread: bool,
    results: Args,
}

#[derive(Debug)]
struct Callee {
    file: i64,
    constraints: Vec<Rc<str>>,
    /// From the parameter list on.
    text: Rc<str>,
    given: Args,
}

/// Where a written type stands: names mean what they mean in `file`, `%N` is `class[N]` and `^N` is `own[N]`.
#[derive(Clone, Debug)]
struct Scope {
    file: i64,
    class: Args,
    own: Args,
}

#[derive(Debug)]
struct Field {
    name: Rc<str>,
    of: Rc<str>,
    embedded: bool,
}

type Fields = Vec<Field>;

#[derive(Debug)]
struct Methods {
    /// The named type whose methods are definitions of their own.
    of: Option<Id>,
    /// Name, which definition of that name in the file, signature.
    own: Vec<(Rc<str>, i64, Rc<str>)>,
    embeds: Vec<Rc<str>>,
}

#[derive(Debug)]
enum Body {
    Struct(Rc<Fields>),
    Interface(Rc<Methods>),
    Other,
}

struct Info {
    file: i64,
    constraints: Vec<Rc<str>>,
    /// Another name for the type written.
    alias: bool,
    text: Rc<str>,
    body: Body,
}

/// What a name of a package is.
#[derive(Clone)]
enum Target {
    Type(Id),
    /// File and signature.
    Function(i64, Rc<str>),
    /// File, symbol and what it writes.
    Variable(i64, i64, Rc<str>),
    /// A name of a package outside the repository.
    Outside,
    None,
}

/// One file's definitions that names lead to.
#[derive(Default)]
struct File {
    names: HashMap<Rc<str>, (i64, bool)>,
    /// Holder → (name, symbol).
    members: HashMap<Rc<str>, Vec<(Rc<str>, i64)>>,
    written: HashMap<i64, Rc<str>>,
    types: HashSet<i64>,
}

/// What one type itself, without going into embedded structs, says of a name.
enum Own {
    /// The type of the field or method.
    Is(Member, Ty),
    /// The types it embeds.
    Lacks(Vec<Ty>),
    Twice,
    Unread,
    /// It is outside, or an interface that embeds one that is: it may have any name.
    Outside,
}

struct Library {
    at: HashMap<&'static str, usize>,
    /// Name and what it is.
    lines: Vec<(&'static str, &'static str)>,
    paths: HashSet<&'static str>,
}

fn library() -> &'static Library {
    static LISTED: OnceLock<Library> = OnceLock::new();
    LISTED.get_or_init(|| {
        let mut listed = Library { at: HashMap::new(), lines: Vec::new(), paths: HashSet::new() };
        for (name, text) in LIBRARY.lines().filter(|line| !line.starts_with('#')).filter_map(|line| line.split_once(' ')) {
            listed.at.insert(name, listed.lines.len());
            listed.lines.push((name, text));
            listed.paths.extend(name[name.rfind('/').unwrap_or(0)..].find('.').map(|dot| &name[..name.rfind('/').unwrap_or(0) + dot]));
        }
        listed
    })
}

/// Whether the list has this name of the package imported from `path`.
pub(crate) fn lists(path: &str, name: &str) -> bool {
    library().paths.contains(path) && library().at.contains_key(format!("{path}.{name}").as_str())
}

/// Splits at `by` outside brackets.
fn split(text: &str, by: char) -> Vec<&str> {
    let (mut parts, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (at, c) in text.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            _ if c == by && depth == 0 => {
                parts.push(&text[start..at]);
                start = at + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(&text[start..]);
    parts
}

/// `x(REST)` as the letter and the rest.
fn opened(expr: &str) -> (u8, &str) {
    match expr.as_bytes() {
        [head, b'(', ..] if expr.ends_with(')') => (*head, &expr[2..expr.len() - 1]),
        _ => (b'u', ""),
    }
}

/// The constraint list of a type or function, and what follows.
fn generic(text: &str) -> (Vec<Rc<str>>, &str) {
    if !text.starts_with('[') || text.starts_with("[]") {
        return (Vec::new(), text);
    }
    let mut cursor = Cursor { text, at: 1 };
    let inner = cursor.close();
    (split(inner, ',').into_iter().map(Rc::from).collect(), &text[cursor.at..])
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
        if found {
            self.at += what.len();
        }
        found
    }

    fn word(&mut self) -> &'s str {
        let rest = &self.text[self.at..];
        let end = rest.find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.' | '/' | '-' | '!'))).unwrap_or(rest.len());
        self.at += end;
        &rest[..end]
    }

    fn number(&mut self) -> usize {
        let rest = &self.text[self.at..];
        let end = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
        self.at += end;
        rest[..end].parse().unwrap_or(usize::MAX)
    }

    /// What is before the bracket that closes the one just read. Reads that bracket.
    fn close(&mut self) -> &'s str {
        let start = self.at;
        let mut depth = 1;
        for (at, byte) in self.text.bytes().enumerate().skip(start) {
            match byte {
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                self.at = at + 1;
                return &self.text[start..at];
            }
        }
        self.at = self.text.len();
        &self.text[start..]
    }
}

fn pieces(text: &str) -> impl Iterator<Item = &str> {
    split(text, ';').into_iter().filter(|part| !part.is_empty())
}

/// `struct{` … `}` and `interface{` … `}` taken apart.
fn body(text: &str, of: Option<Id>) -> Body {
    if let Some(list) = text.strip_prefix("struct{").and_then(|rest| rest.strip_suffix('}')) {
        let mut fields = Vec::new();
        for part in pieces(list) {
            match split(part, ' ')[..] {
                // Where the struct is written (`go_read.rs`): no field has this name.
                [at] if at.starts_with('@') => fields.push(Field { name: WRITTEN.into(), of: at[1..].into(), embedded: false }),
                [names, of] => fields.extend(names.split(',').map(|name| Field { name: name.into(), of: of.into(), embedded: false })),
                _ => {
                    let name = part.trim_start_matches('*').split('[').next().unwrap_or("");
                    fields.push(Field { name: name.rsplit('.').next().unwrap_or(name).into(), of: part.into(), embedded: true });
                }
            }
        }
        return Body::Struct(Rc::new(fields));
    }
    if let Some(list) = text.strip_prefix("interface{").and_then(|rest| rest.strip_suffix('}')) {
        let mut methods = Methods { of, own: Vec::new(), embeds: Vec::new() };
        for part in pieces(list) {
            match part.strip_prefix('.').and_then(|rest| rest.split_once('#')) {
                Some((name, rest)) => {
                    let start = rest.find('(').unwrap_or(rest.len());
                    methods.own.push((name.into(), rest[..start].parse().unwrap_or(-1), rest[start..].into()));
                }
                None => methods.embeds.push(part.into()),
            }
        }
        return Body::Interface(Rc::new(methods));
    }
    Body::Other
}

/// What something outside gives: a field, a result, an element.
fn given(of: &Ty) -> Ty {
    if let Ty::Outside(false) = of { Ty::Outside(false) } else { Ty::Unknown }
}

fn none() -> Args {
    Rc::new([])
}

pub(crate) struct Rules<'a> {
    db: &'a Connection,
    files: HashMap<i64, Rc<File>>,
    targets: HashMap<i64, HashMap<Box<str>, Target>>,
    infos: HashMap<Id, Option<Rc<Info>>>,
    methods: HashMap<Id, Rc<HashMap<Rc<str>, Vec<(i64, i64)>>>>,
    /// What another name for a type names. None while it is being read.
    aliases: HashMap<Id, Option<Ty>>,
    /// None while it is being read.
    variables: HashMap<i64, Option<Ty>>,
    values: HashMap<i64, HashMap<Box<str>, (Ty, bool)>>,
    depth: usize,
    /// A reading was stopped (`DEEPEST`): what comes of it is not kept, and not linked.
    cut: bool,
}

impl<'a> Rules<'a> {
    pub(crate) fn new(db: &'a Connection) -> Self {
        Rules {
            db,
            files: HashMap::new(),
            targets: HashMap::new(),
            infos: HashMap::new(),
            methods: HashMap::new(),
            aliases: HashMap::new(),
            variables: HashMap::new(),
            values: HashMap::new(),
            depth: 0,
            cut: false,
        }
    }

    /// The method that a call named `name`, made in `file` on `expr`, refers to. Some(None) if it is of something outside the repository.
    pub(crate) fn link(&mut self, file: i64, expr: &str, name: &str) -> Read<Option<Option<i64>>> {
        self.cut = false;
        let (of, _) = self.eval(file, expr)?;
        Ok(match self.select(&of, name)? {
            _ if self.cut => None,
            Some((Member::Here(symbol), _)) => Some(Some(symbol)),
            Some((Member::Outside, _)) => Some(None),
            _ => None,
        })
    }

    /// The type that declares the field `name` of what `expr` is in `file`.
    pub(crate) fn member(&mut self, file: i64, expr: &str, name: &str) -> Read<Held> {
        self.cut = false;
        let (mut of, _) = self.eval(file, expr)?;
        let found = self.select_at(&of, name)?;
        Ok(match found {
            _ if self.cut => Held::Unknown,
            Some((Member::Here(_), ..)) => Held::Not,
            Some((Member::Outside, ..)) => Held::Outside,
            // A struct without a name, written in the file itself.
            Some((Member::Other, _, Ty::Struct(fields, scope))) => {
                let at = fields.iter().find(|field| *field.name == *WRITTEN).filter(|_| scope.file == file).and_then(|field| field.of.parse().ok());
                at.map_or(Held::Unknown, Held::At)
            }
            Some((Member::Other, _, at)) => self.declares(at, name)?.map_or(Held::Unknown, |symbol| Held::By(vec![symbol])),
            None => {
                while let Ty::Pointer(inner) = of {
                    of = (*inner).clone();
                }
                // `map[string]int{name: 1}`: the key of a literal that is no struct is a value.
                match self.underlying(&of)? {
                    // A type of the list: its fields are not in it.
                    _ if matches!(of, Ty::Named(Id::Library(_), _)) => Held::Outside,
                    Ty::Map(_) | Ty::Slice(_) | Ty::Predeclared(_) | Ty::Channel(_) | Ty::Function(_) => Held::Not,
                    _ => Held::Unknown,
                }
            }
        })
    }

    /// The type of the repository whose own struct writes the field `name`, starting from the type that has it at its own depth: `type A B` has the fields B writes.
    fn declares(&mut self, mut of: Ty, name: &str) -> Read<Option<i64>> {
        for _ in 0..DEEPEST {
            let Ty::Named(id, args) = of else { break };
            let Some(info) = self.info(id)? else { break };
            match (&info.body, id) {
                (Body::Struct(fields), Id::Repo(_, symbol)) if fields.iter().any(|field| *field.name == *name) => return Ok(Some(symbol)),
                (Body::Other, _) => of = self.parse(&Scope { file: info.file, class: args, own: none() }, &info.text)?,
                _ => break,
            }
        }
        Ok(None)
    }

    /// What a call made in `file` on `expr` is made on.
    pub(crate) fn made_on(&mut self, file: i64, expr: &str) -> Read<On> {
        self.cut = false;
        let (mut of, _) = self.eval(file, expr)?;
        while let Ty::Pointer(inner) = of {
            of = (*inner).clone();
        }
        Ok(if let Ty::Named(Id::Repo(_, symbol), _) = of { On::Types(vec![symbol]) } else { On::Unknown })
    }

    // Names.

    fn file(&mut self, file: i64) -> Read<Rc<File>> {
        if let Some(known) = self.files.get(&file) {
            return Ok(known.clone());
        }
        let mut found = File::default();
        let mut read = self.db.prepare_cached("SELECT id, name, kind, container, binding, written FROM symbol WHERE file = ?1 AND binding IN ('module', 'member')")?;
        let mut rows = read.query([file])?;
        while let Some(row) = rows.next()? {
            let (id, name): (i64, Rc<str>) = (row.get(0)?, row.get::<_, String>(1)?.into());
            let kind: String = row.get(2)?;
            if let Some(written) = row.get::<_, Option<String>>(5)? {
                found.written.insert(id, written.into());
            }
            if row.get::<_, String>(4)? == "module" {
                if matches!(kind.as_str(), "type" | "interface") {
                    found.types.insert(id);
                }
                // A name declared twice in one file is neither.
                found.names.entry(name).and_modify(|(_, twice)| *twice = true).or_insert((id, false));
            } else if let Some(holder) = row.get::<_, Option<String>>(3)? {
                found.members.entry(holder.into()).or_default().push((name, id));
            }
        }
        let found = Rc::new(found);
        self.files.insert(file, found.clone());
        Ok(found)
    }

    /// What a name of the package `file` is in stands for when that file declares it.
    fn declared(&mut self, file: i64, name: &str) -> Read<Target> {
        let known = self.file(file)?;
        if let Some(&(id, twice)) = known.names.get(name) {
            let written = known.written.get(&id).cloned();
            return Ok(match written {
                _ if twice => Target::None,
                Some(_) if known.types.contains(&id) => Target::Type(Id::Repo(file, id)),
                Some(text) if text.starts_with('(') || !generic(&text).0.is_empty() => Target::Function(file, text),
                Some(text) => Target::Variable(file, id, text),
                None => Target::None,
            });
        }
        Ok(Target::None)
    }

    /// What `T`, `x` or `p.T` stands for in a file.
    fn target(&mut self, file: i64, name: &str) -> Read<Target> {
        if let Some(name) = name.strip_prefix('!').or((file == LISTED).then_some(name)) {
            return Ok(match library().at.get(name) {
                Some(&at) if generic(library().lines[at].1).1.starts_with('(') => Target::Function(LISTED, library().lines[at].1.into()),
                Some(&at) => Target::Type(Id::Library(at)),
                None => Target::None,
            });
        }
        if let Some(known) = self.targets.get(&file).and_then(|names| names.get(name)) {
            return Ok(known.clone());
        }
        let mut found = Target::None;
        if !name.contains('.') {
            found = self.declared(file, name)?;
        }
        if let Target::None = found {
            let row: Option<(Option<i64>, Option<String>)> =
                self.db.prepare_cached("SELECT def_file, def_name FROM import WHERE file = ?1 AND local = ?2 AND spec = ''")?.query_row(params![file, name], |row| Ok((row.get(0)?, row.get(1)?))).optional()?;
            match row {
                Some((Some(there), Some(name))) => found = self.declared(there, &name)?,
                Some((None, Some(_))) => found = Target::Outside,
                _ => {}
            }
            if let (Target::None, Some(methods)) = (&found, self.file(file)?.members.get(name)) {
                found = Target::Type(Id::Missing(file, methods[0].1));
            }
        }
        self.targets.entry(file).or_default().insert(name.into(), found.clone());
        Ok(found)
    }

    fn info(&mut self, id: Id) -> Read<Option<Rc<Info>>> {
        if let Some(known) = self.infos.get(&id) {
            return Ok(known.clone());
        }
        let (file, written): (i64, Option<Rc<str>>) = match id {
            Id::Repo(file, symbol) => (file, self.file(file)?.written.get(&symbol).cloned()),
            Id::Library(at) => (LISTED, Some(library().lines[at].1.into())),
            Id::Missing(file, _) => (file, None),
        };
        let found = written.map(|written| {
            let (constraints, rest) = generic(&written);
            let (alias, text) = rest.strip_prefix(':').map_or((false, rest), |of| (true, of));
            let own = (!alias).then_some(id).filter(|id| matches!(id, Id::Repo(..)));
            Rc::new(Info { file, constraints, alias, text: text.into(), body: body(text, own) })
        });
        self.infos.insert(id, found.clone());
        Ok(found)
    }

    /// A named type with type arguments: what another name for a type names.
    fn instance(&mut self, id: Id, args: Args) -> Read<Ty> {
        let Some(info) = self.info(id)?.filter(|info| info.alias) else { return Ok(Ty::Named(id, args)) };
        let plain = args.is_empty();
        match self.aliases.get(&id) {
            Some(Some(known)) if plain => return Ok(known.clone()),
            // It names itself.
            Some(None) => {
                self.cut = true;
                return Ok(Ty::Unknown);
            }
            _ => drop(self.aliases.insert(id, None)),
        }
        let found = self.parse(&Scope { file: info.file, class: args, own: none() }, &info.text)?;
        if plain && !self.cut {
            self.aliases.insert(id, Some(found.clone()));
        } else {
            self.aliases.remove(&id);
        }
        Ok(found)
    }

    // Types.

    fn deeper<T>(&mut self, or: T, read: impl FnOnce(&mut Self) -> Read<T>) -> Read<T> {
        if self.depth > DEEPEST {
            self.cut = true;
            return Ok(or);
        }
        self.depth += 1;
        let found = read(self);
        self.depth -= 1;
        found
    }

    fn parse(&mut self, scope: &Scope, text: &str) -> Read<Ty> {
        let mut cursor = Cursor { text, at: 0 };
        self.ty(scope, &mut cursor)
    }

    fn ty(&mut self, scope: &Scope, at: &mut Cursor) -> Read<Ty> {
        self.deeper(Ty::Unknown, |this| {
            let first = this.one(scope, at)?;
            if at.peek() != b'|' {
                return Ok(first);
            }
            while at.eat("|") {
                this.one(scope, at)?;
            }
            Ok(Ty::Union)
        })
    }

    fn one(&mut self, scope: &Scope, at: &mut Cursor) -> Read<Ty> {
        match at.peek() {
            b'*' => {
                at.at += 1;
                Ok(Ty::Pointer(Rc::new(self.ty(scope, at)?)))
            }
            b'[' if at.eat("[]") => Ok(Ty::Slice(Rc::new(self.ty(scope, at)?))),
            b'<' if at.eat("<-") => Ok(Ty::Channel(Rc::new(self.ty(scope, at)?))),
            b'&' => {
                at.at += 1;
                Ok(Ty::Slice(Rc::new(self.ty(scope, at)?)))
            }
            b'~' => {
                at.at += 1;
                self.ty(scope, at)
            }
            b'=' => {
                at.at += 1;
                let of = self.ty(scope, at)?;
                self.underlying(&of)
            }
            mark @ (b'%' | b'^') => {
                at.at += 1;
                let nth = at.number();
                if at.eat("{") {
                    let text = at.close();
                    let bound = match text.strip_prefix('@') {
                        Some(holder) => match self.target(scope.file, holder)? {
                            Target::Type(id) => self.open(id)?.get(nth).cloned().unwrap_or(Ty::Unknown),
                            _ => Ty::Unknown,
                        },
                        None => Ty::Open(Rc::new(self.parse(scope, text)?)),
                    };
                    return Ok(bound);
                }
                Ok(if mark == b'%' { &scope.class } else { &scope.own }.get(nth).cloned().unwrap_or(Ty::Unknown))
            }
            _ if at.eat("map[") => {
                let key = self.ty(scope, at)?;
                at.eat("]");
                Ok(Ty::Map(Rc::new((key, self.ty(scope, at)?))))
            }
            _ if at.eat("func(") => {
                at.at -= 1;
                Ok(Ty::Function(Rc::new(self.signature(scope, at)?)))
            }
            _ if at.text[at.at..].starts_with("struct{") || at.text[at.at..].starts_with("interface{") => {
                let start = at.at;
                at.at += at.text[start..].find('{').unwrap_or(0) + 1;
                at.close();
                Ok(match body(&at.text[start..at.at], None) {
                    Body::Struct(fields) => Ty::Struct(fields, Rc::new(scope.clone())),
                    Body::Interface(methods) => Ty::Interface(methods, Rc::new(scope.clone())),
                    Body::Other => Ty::Unknown,
                })
            }
            _ => {
                let name = at.word();
                if name.is_empty() {
                    // Not a type: go on after it.
                    at.at = (at.at + 1).min(at.text.len());
                    return Ok(Ty::Unknown);
                }
                let args: Args = if at.peek() == b'[' && !at.text[at.at..].starts_with("[]") {
                    at.at += 1;
                    let inner = at.close();
                    split(inner, ',').into_iter().map(|arg| self.parse(scope, arg)).collect::<Read<Vec<_>>>()?.into()
                } else {
                    none()
                };
                match self.target(scope.file, name)? {
                    Target::Type(id) => self.instance(id, args),
                    Target::Outside => Ok(Ty::Outside(self.brings(&args))),
                    _ => Ok(PREDECLARED.iter().find(|known| **known == name).map_or(Ty::Unknown, |known| Ty::Predeclared(known))),
                }
            }
        }
    }

    fn signature(&mut self, scope: &Scope, at: &mut Cursor) -> Read<Signature> {
        let (mut params, mut spread) = (Vec::new(), false);
        if at.eat("(") {
            while !at.eat(")") && at.at < at.text.len() {
                spread = at.peek() == b'&';
                params.push(self.ty(scope, at)?);
                at.eat(",");
            }
        }
        let mut results = Vec::new();
        if at.eat("(") {
            while !at.eat(")") && at.at < at.text.len() {
                results.push(self.ty(scope, at)?);
                at.eat(",");
            }
        } else if !matches!(at.peek(), 0 | b')' | b',' | b']' | b';' | b'}' | b'|') {
            results.push(self.ty(scope, at)?);
        }
        Ok(Signature { params, spread, results: results.into() })
    }

    /// The type parameters a type declares, as its own methods see them. A constraint sees the others with constraints that see none.
    fn open(&mut self, id: Id) -> Read<Args> {
        let Some(info) = self.info(id)? else { return Ok(none()) };
        let mut class = none();
        for _ in 0..2 {
            let scope = Scope { file: info.file, class, own: none() };
            class = info.constraints.iter().map(|text| Ok(Ty::Open(Rc::new(self.parse(&scope, text)?)))).collect::<Read<Vec<_>>>()?.into();
        }
        Ok(class)
    }

    fn callable(&mut self, scope: &Scope, written: &str) -> Read<Ty> {
        let (constraints, text) = generic(written);
        if !constraints.is_empty() {
            return Ok(Ty::Generic(Rc::new(Callee { file: scope.file, constraints, text: text.into(), given: none() })));
        }
        let mut at = Cursor { text, at: 0 };
        Ok(Ty::Function(Rc::new(self.signature(scope, &mut at)?)))
    }

    fn underlying(&mut self, of: &Ty) -> Read<Ty> {
        let (id, args) = match of {
            Ty::Named(id, args) => (*id, args.clone()),
            Ty::Open(bound) => return self.deeper(Ty::Unknown, |this| this.core(bound)),
            _ => return Ok(of.clone()),
        };
        let Some(info) = self.info(id)? else { return Ok(Ty::Unknown) };
        let scope = Scope { file: info.file, class: args, own: none() };
        match &info.body {
            Body::Struct(fields) => Ok(Ty::Struct(fields.clone(), Rc::new(scope))),
            Body::Interface(methods) => Ok(Ty::Interface(methods.clone(), Rc::new(scope))),
            Body::Other => self.deeper(Ty::Unknown, |this| {
                let of = this.parse(&scope, &info.text)?;
                this.underlying(&of)
            }),
        }
    }

    /// The one underlying type of every type a constraint allows.
    fn core(&mut self, bound: &Ty) -> Read<Ty> {
        match self.underlying(bound)? {
            Ty::Interface(methods, scope) => match &methods.embeds[..] {
                [one] => {
                    let of = self.parse(&scope, one)?;
                    self.deeper(Ty::Unknown, |this| this.core(&of))
                }
                _ => Ok(Ty::Unknown),
            },
            of => Ok(of),
        }
    }

    // Selectors.

    /// Every method declared on a type: name → (file, symbol). Methods may be in other files of the package, and under another name of the type.
    fn methods(&mut self, id: Id) -> Read<Rc<HashMap<Rc<str>, Vec<(i64, i64)>>>> {
        if let Some(known) = self.methods.get(&id) {
            return Ok(known.clone());
        }
        let mut found: HashMap<Rc<str>, Vec<(i64, i64)>> = HashMap::new();
        if let Id::Missing(file, first) = id {
            for (method, symbol) in self.file(file)?.members.values().find(|methods| methods[0].1 == first).into_iter().flatten() {
                found.entry(method.clone()).or_default().push((file, *symbol));
            }
        }
        if let Id::Repo(file, symbol) = id {
            let name = self.file(file)?.names.iter().find(|(_, (id, _))| *id == symbol).map(|(name, _)| name.clone());
            let mut todo: Vec<(i64, Rc<str>)> = name.into_iter().map(|name| (file, name)).collect();
            let mut seen: HashSet<(i64, Rc<str>)> = HashSet::new();
            while let Some((file, name)) = todo.pop() {
                let others: Vec<(i64, String)> = self
                    .db
                    .prepare_cached("SELECT DISTINCT file, local FROM import WHERE spec = '' AND def_file = ?1 AND def_name = ?2 AND instr(local, '.') = 0")?
                    .query_map(params![file, &*name], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                for (at, local) in std::iter::once((file, name.clone())).chain(others.into_iter().map(|(at, local)| (at, local.into()))) {
                    if !seen.insert((at, local.clone())) {
                        continue;
                    }
                    for (method, symbol) in self.file(at)?.members.get(&local).into_iter().flatten() {
                        found.entry(method.clone()).or_default().push((at, *symbol));
                    }
                    if local != name {
                        todo.push((at, local.clone()));
                        seen.remove(&(at, local));
                    }
                }
            }
            for list in found.values_mut() {
                list.sort_unstable();
                list.dedup();
            }
        }
        let found = Rc::new(found);
        self.methods.insert(id, found.clone());
        Ok(found)
    }

    /// Whether something outside the repository that is given these types may give one of the repository back.
    fn brings(&self, given: &[Ty]) -> bool {
        given.iter().any(|of| match of {
            Ty::Predeclared(_) => false,
            Ty::Named(Id::Library(_), args) => self.brings(args),
            Ty::Pointer(of) | Ty::Slice(of) | Ty::Channel(of) => self.brings(std::slice::from_ref(of)),
            Ty::Map(of) => self.brings(&[of.0.clone(), of.1.clone()]),
            Ty::Function(of) => self.brings(&of.params) || self.brings(&of.results),
            Ty::Outside(brings) => *brings,
            _ => true,
        })
    }

    /// The field or method `name` of a value, and its type. A name that nothing read has is of the type outside that is embedded, if there is one: the code compiles.
    fn select(&mut self, of: &Ty, name: &str) -> Read<Option<(Member, Ty)>> {
        Ok(self.select_at(of, name)?.map(|(member, of, _)| (member, of)))
    }

    /// What `select` gives, and the type at whose own depth it was found.
    fn select_at(&mut self, of: &Ty, name: &str) -> Read<Option<(Member, Ty, Ty)>> {
        // A pointer to an interface has no methods, and one to a pointer has nothing.
        let start = match of {
            Ty::Pointer(to) => match &**to {
                Ty::Pointer(_) | Ty::Open(_) | Ty::Interface(..) => return Ok(None),
                to => to.clone(),
            },
            of => of.clone(),
        };
        let mut seen: HashSet<Id> = HashSet::new();
        let mut level = vec![(start, false)];
        let mut outside = None;
        while !level.is_empty() {
            let (mut found, mut below): (Option<(Member, Ty, Ty)>, Vec<(Ty, bool)>) = (None, Vec::new());
            for (at, twice) in &level {
                match self.own(at, name, &mut HashSet::new())? {
                    Own::Outside => outside = Some((Member::Outside, given(at), at.clone())),
                    Own::Twice | Own::Unread => return Ok(None),
                    Own::Is(..) if *twice || found.is_some() => return Ok(None),
                    Own::Is(symbol, of) => found = Some((symbol, of, at.clone())),
                    Own::Lacks(embedded) => {
                        for of in embedded {
                            let of = if let Ty::Pointer(to) = &of { (**to).clone() } else { of };
                            let id = if let Ty::Named(id, _) = of { Some(id) } else { None };
                            let known = below.iter_mut().find(|(known, _)| id.is_some() && matches!(known, Ty::Named(known, _) if Some(*known) == id));
                            match known {
                                Some((_, twice)) => *twice = true,
                                None => below.push((of, *twice)),
                            }
                        }
                    }
                }
            }
            if found.is_some() {
                // Of the types at this depth none is unread: `own` would have said so. One outside, here or above, may have the name too.
                return Ok(found.filter(|_| outside.is_none()));
            }
            seen.extend(level.iter().filter_map(|(of, _)| if let Ty::Named(id, _) = of { Some(*id) } else { None }));
            below.retain(|(of, _)| !matches!(of, Ty::Named(id, _) if seen.contains(id)));
            level = below;
        }
        Ok(outside)
    }

    /// `seen` holds the interfaces looked through on the way: one that is embedded twice counts once.
    fn own(&mut self, of: &Ty, name: &str, seen: &mut HashSet<Id>) -> Read<Own> {
        self.deeper(Own::Unread, |this| this.own_read(of, name, seen))
    }

    fn own_read(&mut self, of: &Ty, name: &str, seen: &mut HashSet<Id>) -> Read<Own> {
        match of {
            Ty::Named(id, args) => {
                if let Id::Library(at) = id {
                    if let Some(&method) = library().at.get(format!("{}.{name}", library().lines[*at].0).as_str()) {
                        return Ok(Own::Is(Member::Outside, self.callable(&Scope { file: LISTED, class: args.clone(), own: none() }, library().lines[method].1)?));
                    }
                }
                match self.methods(*id)?.get(name).map(|list| &list[..]) {
                    Some(&[(file, symbol)]) => {
                        let written = self.file(file)?.written.get(&symbol).cloned();
                        let of = match written {
                            Some(written) => self.callable(&Scope { file, class: args.clone(), own: none() }, &written)?,
                            None => Ty::Function(Rc::new(Signature { params: Vec::new(), spread: false, results: none() })),
                        };
                        return Ok(Own::Is(Member::Here(symbol), of));
                    }
                    Some(_) => return Ok(Own::Twice),
                    None => {}
                }
                match self.underlying(of)? {
                    Ty::Unknown => Ok(Own::Unread),
                    under => self.own(&under, name, seen),
                }
            }
            Ty::Struct(fields, scope) => {
                let mut named = fields.iter().filter(|field| *field.name == *name);
                match (named.next(), named.next()) {
                    (Some(field), None) => Ok(Own::Is(if scope.file == LISTED { Member::Outside } else { Member::Other }, self.parse(scope, &field.of)?)),
                    (Some(_), Some(_)) => Ok(Own::Twice),
                    (None, _) => {
                        let exported = name.starts_with(char::is_uppercase);
                        let embedded = fields.iter().filter(|field| field.embedded && (exported || !field.of.split('[').next().is_some_and(|of| of.contains('.'))));
                        Ok(Own::Lacks(embedded.map(|field| self.parse(scope, &field.of)).collect::<Read<_>>()?))
                    }
                }
            }
            Ty::Interface(methods, scope) => {
                // Reached through a type declared as that interface.
                if let Some(id) = methods.of {
                    if self.methods(id)?.contains_key(name) {
                        return self.own(&Ty::Named(id, scope.class.clone()), name, seen);
                    }
                }
                if let Some((_, nth, text)) = methods.own.iter().find(|(own, ..)| **own == *name) {
                    let symbol: Option<i64> = self.db.prepare_cached("SELECT id FROM symbol WHERE file = ?1 AND name = ?2 ORDER BY id LIMIT 1 OFFSET ?3")?.query_row(params![scope.file, name, nth], |row| row.get(0)).optional()?;
                    let of = if scope.file == LISTED { Member::Outside } else { symbol.map_or(Member::Other, Member::Here) };
                    return Ok(Own::Is(of, self.callable(scope, text)?));
                }
                let (mut found, mut unread, mut outside): (Option<(Member, Ty)>, bool, bool) = (None, false, false);
                for embed in &methods.embeds {
                    let of = self.parse(scope, embed)?;
                    if matches!(of, Ty::Named(id, _) if !seen.insert(id)) {
                        continue;
                    }
                    match self.own(&of, name, seen)? {
                        Own::Is(symbol, of) => match &found {
                            Some((known, _)) if *known != symbol || !matches!(symbol, Member::Here(_)) => return Ok(Own::Twice),
                            _ => found = Some((symbol, of)),
                        },
                        Own::Lacks(_) => {}
                        Own::Twice => return Ok(Own::Twice),
                        Own::Unread => unread = true,
                        Own::Outside => outside = true,
                    }
                }
                Ok(match found {
                    Some((symbol, of)) => Own::Is(symbol, of),
                    None if unread => Own::Unread,
                    None if outside => Own::Outside,
                    None => Own::Lacks(Vec::new()),
                })
            }
            Ty::Open(bound) => self.own(bound, name, seen),
            Ty::Predeclared("error") if name == "Error" => Ok(Own::Is(Member::Outside, Ty::Function(Rc::new(Signature { params: Vec::new(), spread: false, results: Rc::new([Ty::Predeclared("string")]) })))),
            Ty::Outside(_) => Ok(Own::Outside),
            Ty::Unknown | Ty::Infer(_) | Ty::Several(_) => Ok(Own::Unread),
            _ => Ok(Own::Lacks(Vec::new())),
        }
    }

    // Expressions.

    /// The type of an expression in a file, and whether it names a type instead of a value.
    fn eval(&mut self, file: i64, expr: &str) -> Read<(Ty, bool)> {
        if let Some(known) = self.values.get(&file).and_then(|known| known.get(expr)) {
            return Ok(known.clone());
        }
        let before = std::mem::replace(&mut self.cut, false);
        let found = self.deeper((Ty::Unknown, false), |this| this.eval_read(file, expr))?;
        if !self.cut {
            self.values.entry(file).or_default().insert(expr.into(), found.clone());
        }
        self.cut |= before;
        Ok(found)
    }

    fn value(&mut self, file: i64, expr: &str) -> Read<Ty> {
        Ok(self.eval(file, expr)?.0)
    }

    fn eval_read(&mut self, file: i64, expr: &str) -> Read<(Ty, bool)> {
        let scope = Scope { file, class: none(), own: none() };
        let (head, rest) = opened(expr);
        let value = |of: Ty| Ok((of, false));
        match head {
            b't' => value(self.parse(&scope, rest)?),
            b'y' => Ok((self.parse(&scope, rest)?, true)),
            b'v' => {
                let of = self.target(file, rest)?;
                self.named(of)
            }
            b'g' => match self.target(file, rest)? {
                Target::None => {
                    let Some((first, name)) = rest.split_once('.') else { return value(Ty::Unknown) };
                    let of = self.value(file, &format!("v({first})"))?;
                    value(self.select(&of, name)?.map_or(Ty::Unknown, |(_, of)| of))
                }
                of => self.named(of),
            },
            b'f' | b'm' => {
                let [of, name] = split(rest, ';')[..] else { return value(Ty::Unknown) };
                let of = self.value(file, of)?;
                value(self.select(&of, name)?.map_or(Ty::Unknown, |(_, of)| of))
            }
            b'c' => {
                let parts = split(rest, ';');
                let (of, is_type) = self.eval(file, parts[0])?;
                if is_type {
                    return value(of);
                }
                if let Ty::Outside(mut brings) = of {
                    // A method has no type parameters of its own. A function of a package may: what it is given may come back.
                    if matches!(opened(parts[0]).0, b'g' | b'j') {
                        for arg in &parts[1..] {
                            let of = self.value(file, arg.trim_start_matches('~'))?;
                            brings |= self.brings(&[of]);
                        }
                    }
                    return value(given(&Ty::Outside(brings)));
                }
                value(self.called(file, &of, &parts[1..])?)
            }
            b'r' => {
                let [of, nth] = split(rest, ';')[..] else { return value(Ty::Unknown) };
                value(match self.value(file, of)? {
                    Ty::Several(list) => nth.parse::<usize>().ok().and_then(|nth| list.get(nth).cloned()).unwrap_or(Ty::Unknown),
                    of @ Ty::Outside(_) => given(&of),
                    _ => Ty::Unknown,
                })
            }
            b'j' => {
                let Some((of, args)) = split(rest, ';').split_first().map(|(of, args)| (*of, args.join(";"))) else { return value(Ty::Unknown) };
                let target = match opened(of) {
                    (b'v' | b'g', name) => self.target(file, name)?,
                    _ => Target::None,
                };
                let written = |this: &mut Self| -> Read<Args> { Ok(split(&args, ',').into_iter().map(|arg| this.parse(&scope, arg)).collect::<Read<Vec<_>>>()?.into()) };
                match target {
                    Target::Type(id) => {
                        let args = written(self)?;
                        Ok((self.instance(id, args)?, true))
                    }
                    Target::Function(at, text) => {
                        let (constraints, text) = generic(&text);
                        let given = written(self)?;
                        let callee = Callee { file: at, constraints, text: text.into(), given };
                        value(if callee.given.len() < callee.constraints.len() { Ty::Generic(Rc::new(callee)) } else { self.filled(&callee, &callee.given)? })
                    }
                    Target::Outside => {
                        let given = written(self)?;
                        value(Ty::Outside(self.brings(&given)))
                    }
                    _ => {
                        let of = self.value(file, of)?;
                        value(self.element(&of)?)
                    }
                }
            }
            b'e' => {
                let of = self.value(file, rest)?;
                value(self.element(&of)?)
            }
            b'k' | b'w' => {
                let of = self.value(file, rest)?;
                value(self.ranged(&of, head == b'k')?)
            }
            b's' => {
                let of = self.value(file, rest)?;
                value(match self.underlying(&of)? {
                    Ty::Channel(of) => (*of).clone(),
                    of @ Ty::Outside(_) => given(&of),
                    _ => Ty::Unknown,
                })
            }
            b'a' => value(Ty::Pointer(Rc::new(self.value(file, rest)?))),
            b'd' => {
                let (of, is_type) = self.eval(file, rest)?;
                if is_type {
                    return Ok((Ty::Pointer(Rc::new(of)), true));
                }
                value(match self.underlying(&of)? {
                    Ty::Pointer(of) => (*of).clone(),
                    of @ Ty::Outside(_) => given(&of),
                    _ => Ty::Unknown,
                })
            }
            b'o' => {
                let [left, right] = split(rest, ';')[..] else { return value(Ty::Unknown) };
                // A constant without a type takes the other one's. One from outside may be such a constant.
                let (left, right) = (self.value(file, left)?, self.value(file, right)?);
                value(match (left, right) {
                    (Ty::Unknown, Ty::Outside(_)) => Ty::Unknown,
                    (Ty::Unknown | Ty::Outside(_), of) => of,
                    (of, _) => of,
                })
            }
            _ => value(Ty::Unknown),
        }
    }

    fn named(&mut self, of: Target) -> Read<(Ty, bool)> {
        Ok(match of {
            Target::Type(id) => (self.instance(id, none())?, true),
            Target::Function(file, text) => (self.callable(&Scope { file, class: none(), own: none() }, &text)?, false),
            Target::Variable(file, symbol, text) => {
                match self.variables.get(&symbol) {
                    Some(Some(known)) => return Ok((known.clone(), false)),
                    // It depends on itself.
                    Some(None) => {
                        self.cut = true;
                        return Ok((Ty::Unknown, false));
                    }
                    None => drop(self.variables.insert(symbol, None)),
                }
                let found = match text.strip_prefix('=') {
                    Some(expr) => self.value(file, expr)?,
                    None => self.parse(&Scope { file, class: none(), own: none() }, &text)?,
                };
                if self.cut {
                    self.variables.remove(&symbol);
                } else {
                    self.variables.insert(symbol, Some(found.clone()));
                }
                (found, false)
            }
            Target::Outside => (Ty::Outside(false), false),
            Target::None => (Ty::Unknown, false),
        })
    }

    fn element(&mut self, of: &Ty) -> Read<Ty> {
        let mut of = self.underlying(of)?;
        if let Ty::Pointer(to) = &of {
            of = self.underlying(to)?;
        }
        Ok(match of {
            Ty::Slice(of) => (*of).clone(),
            Ty::Map(of) => of.1.clone(),
            of @ Ty::Outside(_) => given(&of),
            _ => Ty::Unknown,
        })
    }

    /// The first or second value of a range.
    fn ranged(&mut self, of: &Ty, first: bool) -> Read<Ty> {
        let mut of = self.underlying(of)?;
        if let Ty::Pointer(to) = &of {
            of = self.underlying(to)?;
        }
        Ok(match of {
            Ty::Slice(_) if first => Ty::Predeclared("int"),
            Ty::Slice(of) => (*of).clone(),
            Ty::Map(of) => if first { &of.0 } else { &of.1 }.clone(),
            Ty::Channel(of) if first => (*of).clone(),
            of @ Ty::Outside(_) => given(&of),
            // func(yield func(K, V) bool)
            Ty::Function(of) => match of.params.first().map(|given| self.underlying(given)).transpose()? {
                Some(Ty::Function(given)) => given.params.get(usize::from(!first)).cloned().unwrap_or(Ty::Unknown),
                _ => Ty::Unknown,
            },
            _ => Ty::Unknown,
        })
    }

    /// The value of calling a value of type `of`.
    fn called(&mut self, file: i64, of: &Ty, args: &[&str]) -> Read<Ty> {
        let of = match of {
            Ty::Generic(callee) => {
                let given = self.inferred(file, callee, args)?;
                self.filled(callee, &given)?
            }
            of => self.underlying(of)?,
        };
        Ok(match of {
            Ty::Function(of) => match &of.results[..] {
                [] => Ty::Unknown,
                [one] => one.clone(),
                _ => Ty::Several(of.results.clone()),
            },
            _ => Ty::Unknown,
        })
    }

    /// A function's signature with these type arguments.
    fn filled(&mut self, callee: &Callee, given: &Args) -> Read<Ty> {
        let mut at = Cursor { text: &callee.text, at: 0 };
        Ok(Ty::Function(Rc::new(self.signature(&Scope { file: callee.file, class: none(), own: given.clone() }, &mut at)?)))
    }

    /// The type arguments of a call: those written, then those its arguments give, then those the constraints give (`S ~[]E`).
    fn inferred(&mut self, file: i64, callee: &Callee, args: &[&str]) -> Read<Args> {
        let count = callee.constraints.len();
        let mut slots: Vec<Option<Ty>> = callee.given.iter().map(|of| Some(of.clone())).chain(std::iter::repeat(None)).take(count).collect();
        let scope = Scope { file: callee.file, class: none(), own: (0..count).map(Ty::Infer).collect() };
        let mut at = Cursor { text: &callee.text, at: 0 };
        let signature = self.signature(&scope, &mut at)?;
        for (nth, arg) in args.iter().enumerate() {
            let last = signature.params.len().saturating_sub(1);
            let Some(param) = signature.params.get(if signature.spread { nth.min(last) } else { nth }) else { break };
            let (whole, arg) = arg.strip_prefix('~').map_or((false, *arg), |arg| (true, arg));
            let of = self.value(file, arg)?;
            match param {
                Ty::Slice(each) if signature.spread && nth >= last && !whole => self.bind(each, &of, &mut slots)?,
                _ => self.bind(param, &of, &mut slots)?,
            }
        }
        for (nth, constraint) in callee.constraints.iter().enumerate() {
            if let Some(of) = slots[nth].clone() {
                let core = self.parse(&scope, constraint)?;
                if matches!(core, Ty::Slice(_) | Ty::Map(_) | Ty::Channel(_) | Ty::Pointer(_) | Ty::Function(_)) {
                    self.bind(&core, &of, &mut slots)?;
                }
            }
        }
        Ok(slots.into_iter().map(|of| of.unwrap_or(Ty::Unknown)).collect())
    }

    /// Matches a parameter's type with an argument's.
    fn bind(&mut self, of: &Ty, given: &Ty, slots: &mut [Option<Ty>]) -> Read<()> {
        self.deeper((), |this| {
            match (of, given) {
                (_, Ty::Unknown) => {}
                (Ty::Infer(nth), _) => {
                    let slot = &mut slots[*nth];
                    if slot.is_none() {
                        *slot = Some(given.clone());
                    }
                }
                (Ty::Pointer(of), Ty::Pointer(given)) | (Ty::Slice(of), Ty::Slice(given)) | (Ty::Channel(of), Ty::Channel(given)) => this.bind(of, given, slots)?,
                (Ty::Map(of), Ty::Map(given)) => {
                    this.bind(&of.0, &given.0, slots)?;
                    this.bind(&of.1, &given.1, slots)?;
                }
                (Ty::Function(of), Ty::Function(given)) => {
                    for (of, given) in of.params.iter().zip(&given.params).chain(of.results.iter().zip(given.results.iter())) {
                        this.bind(of, given, slots)?;
                    }
                }
                (Ty::Named(of, args), Ty::Named(given, values)) if of == given => {
                    for (of, given) in args.iter().zip(values.iter()) {
                        this.bind(of, given, slots)?;
                    }
                }
                // A named type goes where its underlying type is asked for, and the other way round.
                (Ty::Pointer(_) | Ty::Slice(_) | Ty::Map(_) | Ty::Channel(_) | Ty::Function(_), Ty::Named(..) | Ty::Open(_)) => {
                    let given = this.underlying(given)?;
                    if !matches!(given, Ty::Named(..) | Ty::Open(_)) {
                        this.bind(of, &given, slots)?;
                    }
                }
                (Ty::Named(_, args), Ty::Slice(_) | Ty::Map(_) | Ty::Channel(_) | Ty::Function(_)) if !args.is_empty() => {
                    let of = this.underlying(of)?;
                    if !matches!(of, Ty::Named(..)) {
                        this.bind(&of, given, slots)?;
                    }
                }
                _ => {}
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        index::{Index, SHARE, Scan},
        query::confirmed,
    };

    /// Types every test uses. A name says what a value of the type can do: only A has OnA(), only B has OnB().
    const TYPES: &str = "package p
import (\"iter\"; \"io\"; \"sync\"; \"ext.org/out\"; \"example.com/m/q\")
type A struct { In *B; List []*B; Set map[*A]*B; Fn func(int) (*B, error); Table []struct { key *A; make func() *B } }
func (a *A) OnA() {}
func (a *A) ToB() *B { return nil }
func (a *A) Two() (*A, *B) { return nil, nil }
type B struct{}
func (b *B) OnB() {}
func (b *B) ToA() *A { return nil }
type OverA A
func (o OverA) OnOver() {}
type OverI I
type I interface { OnI(); Embedded }
type Embedded interface { OnE() }
type Mode int
func (m Mode) OnMode() {}
const (
	One Mode = iota
	Next
)
const Made = Mode(3)
const Plain = 3
type Fn func(int) (*B, error)
func (f Fn) OnFn() {}
type As []*A
func (as As) OnAs() {}
type Box[T any] struct { Item T; Items []T; Under *Box[T] }
func (b *Box[T]) Get() T { return b.Item }
func (b *Box[U]) Pair() (U, *B) { return b.Item, nil }
func (b *Box[T]) All() iter.Seq2[int, T] { return nil }
func (b *Box[T]) Each(yield func(T) bool) {}
func (b *Box[T]) OnBox() {}
type Both[K comparable, V any] struct { Key K; Val V }
type BoxA struct { Box[*A] }
type ToBox[T any] = Box[T]
type AlsoA = A
type Again = AlsoA
type AlsoP = *A
type AlsoBox = (Box[*A])
func (a *AlsoA) OnAlso() {}
func NewBox[T any](item T) *Box[T] { return nil }
func First[S ~[]E, E any](list S) E { return list[0] }
func Keys[M ~map[K]V, K comparable, V any](m M) []K { return nil }
func Conv[T, U any](list []T, by func(T) U) []U { return nil }
func Last[T any](list ...T) T { return list[0] }
func Zero[T any]() T { var zero T; return zero }
func ToA() *A { return nil }
func Several() (*A, *B, error) { return nil, nil, nil }
func Count(yield func(*A, *B) bool) {}
var TheA = &A{}
var TheB = TheA.ToB()
var TheBox = NewBox(TheB)
var Lazy = sync.OnceValue(func() *A { return nil })
var Loop1 = Loop2.ToB()
var Loop2 = Loop1.ToA()
type Shallow struct { *B; Deep }
type Deep struct { Deeper }
type Deeper struct{}
func (d Deeper) OnB() {}
func (d Deeper) OnDeep() {}
type Twice struct { Deep1; Deep2 }
type Deep1 struct { *B }
type Deep2 struct { *B }
type Beside struct { io.Reader; *B; hidden }
type hidden struct{ low lowB }
type lowB struct{}
func (l lowB) onLow() {}
func (h hidden) low2() lowB { return lowB{} }
type BesideI interface { io.Reader; I }
type Fields struct { OnB int; *B }
type Outer struct { out.Thing; hidden2 }
type hidden2 struct { inner *A }
type Far struct { q.Q }
type Shadow struct{}
func (s Shadow) OnShadow() {}
type Ring interface { Ring; Rung; OnRing() }
type Rung interface { Ring; Rung; I }
type Knot struct { *Knot; *Loop; *Bow }
type Loop struct { *Knot; *Bow }
type Bow struct { *Knot; *Loop }
type Round = map[Trip]Trip
type Trip = map[Round]Round
";

    const OTHER: &str = "package q
type Q struct { Held *Q }
func (q *Q) OnQ() {}
func (q *Q) onlow() {}
var One = &Q{}
const Fixed Kind = 1
type Kind int
func (k Kind) OnKind() {}
func Make() (*Q, error) { return nil, nil }
";

    /// Each case is a statement, a method it calls, and the start of the line that call must link to, or "" for no link.
    fn check(what: &str, cases: &[(&str, &str, &str)]) {
        let dir = std::env::temp_dir().join(format!("galpi-go-types-{}-{what}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("p")).unwrap();
        std::fs::create_dir_all(dir.join("q")).unwrap();
        std::fs::write(dir.join("go.mod"), "module example.com/m\n").unwrap();
        std::fs::write(dir.join("p/types.go"), TYPES).unwrap();
        std::fs::write(dir.join("q/q.go"), OTHER).unwrap();
        let head = "package p
import (\"cmp\"; \"errors\"; \"example.com/m/q\"; xs \"example.org/x/slices\"; \"google.golang.org/grpc\"; \"maps\"; \"reflect\"; \"slices\"; \"sync/atomic\"; \"unique\")
func (g *Generated) OnGenerated() {}
func (g *Generated) ToA() *A { return nil }
type OverGenerated struct { *Generated }
func use[T I, L ~[]*A, P interface { *B; OnP() }, N any](t T, ts []T, list L, ptr P, none N, a *A, b *B, i I, bs []*B, set map[*A]*B, ch chan *A, box *Box[*A], both Both[*A, *B], f func() (*A, *B), over OverA, any1 any, shallow Shallow, yes bool, n int, many ...*A) {
";
        let body: String = cases.iter().map(|(statement, ..)| format!("\t{{ {statement} }}\n")).collect();
        let text = format!("{head}{body}}}\n");
        std::fs::write(dir.join("p/use.go"), &text).unwrap();
        let mut index = Index::open(&dir, &dir.join("index.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        while !index.settle(usize::MAX, SHARE).unwrap() {}
        let links = confirmed(index.db()).unwrap();
        drop(index);
        let _ = std::fs::remove_dir_all(&dir);
        for (at, (statement, name, want)) in cases.iter().enumerate() {
            let line = head.lines().count() + 1 + at;
            let source = |file: &str| match file {
                "p/types.go" => TYPES.lines().collect::<Vec<_>>(),
                "q/q.go" => OTHER.lines().collect(),
                _ => text.lines().collect(),
            };
            let got: Vec<&str> = links.iter().filter(|link| link.0 == "p/use.go" && link.1 == line && link.2 == *name).map(|link| link.6.map_or(link.5.as_str(), |(from, _)| source(&link.4)[from - 1].trim())).collect();
            match want.is_empty() {
                true => assert!(got.is_empty(), "{what}: {statement}: {name} must not link, got {got:?}"),
                false => assert!(got.len() == 1 && got[0].starts_with(want), "{what}: {statement}: {name} must link to {want}, got {got:?}"),
            }
        }
    }

    #[test]
    fn a_value_has_the_type_its_declaration_gives_it() {
        check(
            "declared",
            &[
                ("x, y := a.ToB(), b.ToA(); x.OnB(); y.OnA()", "OnB", "func (b *B) OnB"),
                ("x, y := a.ToB(), b.ToA(); x.OnB(); y.OnA()", "OnA", "func (a *A) OnA"),
                ("var x, y = bs[0], a; x.OnB(); y.OnA()", "OnA", "func (a *A) OnA"),
                ("_, y := a.Two(); y.OnB()", "OnB", "func (b *B) OnB"),
                ("_, y, _ := Several(); y.OnB()", "OnB", "func (b *B) OnB"),
                ("x := a; { x := b; x.OnB() }", "OnB", "func (b *B) OnB"),
                ("x := a; { x := b; _ = x }; x.OnA()", "OnA", "func (a *A) OnA"),
                ("x := b; if x := a; yes { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("x := b; if x := a; yes { _ = x } else { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("x := b; x, y := b, a; x.OnB(); _ = y", "OnB", "func (b *B) OnB"),
                ("x := x(); x.OnA()", "OnA", ""),
                ("a := a.ToB(); a.OnB()", "OnB", "func (b *B) OnB"),
                ("func(a *B) { a.OnB() }(nil)", "OnB", "func (b *B) OnB"),
                ("func() (r *B) { r.OnB(); return }()", "OnB", "func (b *B) OnB"),
                ("many[0].OnA()", "OnA", "func (a *A) OnA"),
                ("(*(&a)).OnA()", "OnA", "func (a *A) OnA"),
                ("for x := a; ; { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("L: for { x := a; x.OnA(); break L }", "OnA", "func (a *A) OnA"),
                // The grammar does not know `new` of a value.
                ("x := new(a.ToB()); (*x).OnB()", "ToB", "func (a *A) ToB"),
                ("x := i32{p: new(a.ToB()), q: new(b.ToA())}; _ = x", "ToA", "func (b *B) ToA"),
                ("var x I; x = a; x.OnI()", "OnI", "type I interface"),
                ("var x *B; for _, x = range bs {}; x.OnB()", "OnB", "func (b *B) OnB"),
                ("go func(a *B) { a, c := a.ToA().ToB(), 1; a.OnB(); _ = c }(b)", "OnB", "func (b *B) OnB"),
                ("var x Fn = func(int) (*B, error) { return nil, nil }; y, _ := x(1); y.OnB()", "OnB", "func (b *B) OnB"),
                ("var x interface { I; OnZ() }; x.OnI()", "OnI", "type I interface"),
                ("var x interface { OnZ() }; x.OnZ()", "OnZ", "{ var x interface { OnZ"),
                ("x := struct { f *A; g, h *B }{}; x.h.OnB()", "OnB", "func (b *B) OnB"),
                ("new(A).OnA()", "OnA", "func (a *A) OnA"),
                ("new(a.ToB()).OnB()", "OnB", ""),
            ],
        );
    }

    #[test]
    fn a_conversion_gives_its_type_and_a_type_over_another_has_only_its_fields() {
        check(
            "converted",
            &[
                ("(*OverA)(a).OnOver()", "OnOver", "func (o OverA) OnOver"),
                ("x := (*OverA)(a); x.OnOver()", "OnOver", "func (o OverA) OnOver"),
                ("over.OnA()", "OnA", ""),
                ("over.In.OnB()", "OnB", "func (b *B) OnB"),
                ("OverI(i).OnI()", "OnI", "type I interface"),
                ("Mode(3).OnMode()", "OnMode", "func (m Mode) OnMode"),
                ("As(nil).OnAs()", "OnAs", "func (as As) OnAs"),
                ("As(nil)[0].OnA()", "OnA", "func (a *A) OnA"),
                ("Fn(nil).OnFn()", "OnFn", "func (f Fn) OnFn"),
                ("x, _ := Fn(nil)(1); x.OnB()", "OnB", "func (b *B) OnB"),
                ("(*q.Q)(nil).OnQ()", "OnQ", "func (q *Q) OnQ"),
                ("any1.(*A).OnA()", "OnA", "func (a *A) OnA"),
                ("x, ok := any1.(*A); x.OnA(); _ = ok", "OnA", "func (a *A) OnA"),
                ("var x AlsoA; x.OnA()", "OnA", "func (a *A) OnA"),
                ("a.OnAlso()", "OnAlso", "func (a *AlsoA) OnAlso"),
                ("var x Again; x.OnAlso()", "OnAlso", "func (a *AlsoA) OnAlso"),
                ("var x AlsoP; x.OnA()", "OnA", "func (a *A) OnA"),
                ("var x AlsoBox; x.Get().OnA()", "OnA", "func (a *A) OnA"),
            ],
        );
    }

    #[test]
    fn a_constant_has_its_written_type() {
        check(
            "constants",
            &[
                ("One.OnMode()", "OnMode", "func (m Mode) OnMode"),
                ("Next.OnMode()", "OnMode", "func (m Mode) OnMode"),
                ("Made.OnMode()", "OnMode", "func (m Mode) OnMode"),
                ("(One + 1).OnMode()", "OnMode", "func (m Mode) OnMode"),
                ("(1 | One).OnMode()", "OnMode", "func (m Mode) OnMode"),
                ("Plain.OnMode()", "OnMode", ""),
                ("q.Fixed.OnKind()", "OnKind", "func (k Kind) OnKind"),
                ("x := q.Fixed; x.OnKind()", "OnKind", "func (k Kind) OnKind"),
                ("const c Mode = 1; c.OnMode()", "OnMode", "func (m Mode) OnMode"),
                ("const One = 1; One.OnMode()", "OnMode", ""),
            ],
        );
    }

    #[test]
    fn an_element_a_key_and_a_received_value_have_their_types() {
        check(
            "elements",
            &[
                ("for x := range set { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("for x, y := range set { _ = x; y.OnB() }", "OnB", "func (b *B) OnB"),
                ("for x := range a.Set { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("for x := range bs { x.OnB() }", "OnB", ""),
                ("for _, x := range bs[1:] { x.OnB() }", "OnB", "func (b *B) OnB"),
                ("for x := range ch { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("(<-ch).OnA()", "OnA", "func (a *A) OnA"),
                ("select { case x := <-ch: x.OnA() }", "OnA", "func (a *A) OnA"),
                ("x, ok := set[a]; x.OnB(); _ = ok", "OnB", "func (b *B) OnB"),
                ("for x, y := range Count { x.OnA(); y.OnB() }", "OnB", "func (b *B) OnB"),
                ("for x := range Count { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("for _, row := range a.Table { row.key.OnA() }", "OnA", "func (a *A) OnA"),
                ("for _, row := range a.Table { row.make().OnB() }", "OnB", "func (b *B) OnB"),
                ("append(bs, b)[0].OnB()", "OnB", "func (b *B) OnB"),
                ("tests := []struct { in *A; ok bool }{}; for _, test := range tests { test.in.OnA() }", "OnA", "func (a *A) OnA"),
                ("for x, _ := range set { x.OnB() }", "OnB", ""),
                ("var x []func() *A; x[0]().OnA()", "OnA", "func (a *A) OnA"),
                ("bs.OnB()", "OnB", ""),
                ("make(map[int]*A)[1].OnA()", "OnA", "func (a *A) OnA"),
                ("[...]*A{a}[0].OnA()", "OnA", "func (a *A) OnA"),
            ],
        );
    }

    #[test]
    fn calling_a_function_value_gives_its_results() {
        check(
            "functions",
            &[
                ("x, y := f(); x.OnA(); y.OnB()", "OnB", "func (b *B) OnB"),
                ("x, _ := a.Fn(1); x.OnB()", "OnB", "func (b *B) OnB"),
                ("g := a.ToB; g().OnB()", "OnB", "func (b *B) OnB"),
                ("g := ToA; g().OnA()", "OnA", "func (a *A) OnA"),
                ("g := func() *A { return a }; g().OnA()", "OnA", "func (a *A) OnA"),
                ("func() *A { return a }().OnA()", "OnA", "func (a *A) OnA"),
                ("fs := []func() *A{}; fs[0]().OnA()", "OnA", "func (a *A) OnA"),
                ("ToA().ToB().OnB()", "OnB", "func (b *B) OnB"),
                ("Lazy().OnA()", "OnA", "func (a *A) OnA"),
                ("TheB.OnB()", "OnB", "func (b *B) OnB"),
                ("TheBox.Get().OnB()", "OnB", "func (b *B) OnB"),
                ("Loop1.OnB(); Loop2.OnA()", "OnB", ""),
                ("q.One.Held.OnQ()", "OnQ", "func (q *Q) OnQ"),
                ("x, _ := q.Make(); x.OnQ()", "OnQ", "func (q *Q) OnQ"),
            ],
        );
    }

    #[test]
    fn type_arguments_replace_type_parameters() {
        check(
            "generic",
            &[
                ("box.Get().OnA()", "OnA", "func (a *A) OnA"),
                ("box.Item.OnA()", "OnA", "func (a *A) OnA"),
                ("box.Under.Items[0].OnA()", "OnA", "func (a *A) OnA"),
                ("x, _ := box.Pair(); x.OnA()", "OnA", "func (a *A) OnA"),
                ("for _, x := range box.All() { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("for x := range box.Each { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("both.Key.OnA(); both.Val.OnB()", "OnB", "func (b *B) OnB"),
                ("var x BoxA; x.Get().OnA()", "OnA", "func (a *A) OnA"),
                ("var x ToBox[*A]; x.Get().OnA()", "OnA", "func (a *A) OnA"),
                ("NewBox(a).Get().OnA()", "OnA", "func (a *A) OnA"),
                ("NewBox[*B](nil).Get().OnB()", "OnB", "func (b *B) OnB"),
                ("NewBox(a).OnBox()", "OnBox", "func (b *Box[T]) OnBox"),
                ("First(bs).OnB()", "OnB", "func (b *B) OnB"),
                ("First(As{}).OnA()", "OnA", "func (a *A) OnA"),
                ("Keys(set)[0].OnA()", "OnA", "func (a *A) OnA"),
                ("Conv(bs, func(x *B) *A { return nil })[0].OnA()", "OnA", "func (a *A) OnA"),
                ("Conv(bs, (*B).ToA)[0].OnA()", "OnA", "func (a *A) OnA"),
                ("Last(a, a).OnA()", "OnA", "func (a *A) OnA"),
                ("Last(many...).OnA()", "OnA", "func (a *A) OnA"),
                ("Zero[*A]().OnA()", "OnA", "func (a *A) OnA"),
                ("Zero[*q.Q]().OnQ()", "OnQ", "func (q *Q) OnQ"),
                ("Zero[Both[*A, *B]]().Val.OnB()", "OnB", "func (b *B) OnB"),
                ("NewBox(any1).Get().OnA()", "OnA", ""),
            ],
        );
    }

    #[test]
    fn a_selector_takes_the_only_one_at_the_shallowest_depth() {
        check(
            "selected",
            &[
                ("shallow.OnB()", "OnB", "func (b *B) OnB"),
                ("shallow.OnDeep()", "OnDeep", "func (d Deeper) OnDeep"),
                ("shallow.Deep.OnB()", "OnB", "func (d Deeper) OnB"),
                ("Twice{}.OnB()", "OnB", ""),
                ("Twice{}.Deep1.OnB()", "OnB", "func (b *B) OnB"),
                // io.Reader may have the name too.
                ("Beside{}.OnB()", "OnB", ""),
                // It cannot have this one: names that start with a lowercase letter differ between packages.
                ("Beside{}.low2().onLow()", "onLow", "func (l lowB) onLow"),
                ("Outer{}.inner.OnA()", "OnA", "func (a *A) OnA"),
                ("Far{}.OnQ()", "OnQ", "func (q *Q) OnQ"),
                ("Far{}.onlow()", "onlow", ""),
                ("i.OnE()", "OnE", "type Embedded interface"),
                ("var x BesideI; x.OnI()", "OnI", "type I interface"),
                ("Fields{}.OnB()", "OnB", ""),
            ],
        );
    }

    #[test]
    fn a_type_declared_in_a_function_hides_the_packages() {
        check(
            "local",
            &[
                ("type Shadow struct { f *A }; var x Shadow; x.OnShadow(); x.f.OnA()", "OnShadow", ""),
                ("type Shadow struct { f *A }; var x Shadow; x.OnShadow(); x.f.OnA()", "OnA", "func (a *A) OnA"),
                ("var x Shadow; type Shadow struct{}; x.OnShadow()", "OnShadow", "func (s Shadow) OnShadow"),
                ("type own interface { OnOwn() *A }; var x own; x.OnOwn().OnA()", "OnOwn", "{ type own interface { OnOwn"),
                ("type own interface { OnOwn() *A }; var x own; x.OnOwn().OnA()", "OnA", "func (a *A) OnA"),
                ("type own A; var x own; x.OnA()", "OnA", ""),
                ("type own A; var x own; x.In.OnB()", "OnB", "func (b *B) OnB"),
                ("type own = A; var x own; x.OnA()", "OnA", "func (a *A) OnA"),
                ("type own struct { next *own; a *A }; var x own; x.a.OnA()", "OnA", "func (a *A) OnA"),
            ],
        );
    }

    /// The first six do not compile, but a file may say so while it is being written.
    #[test]
    fn a_type_that_needs_itself_is_read_once() {
        check(
            "circles",
            &[
                ("var x Ring; x.OnRing()", "OnRing", "type Ring interface"),
                ("var x Rung; x.OnI()", "OnI", "type I interface"),
                ("var x Ring; x.OnA()", "OnA", ""),
                ("var x Round; x[nil].OnA()", "OnA", ""),
                ("Loop1.OnB()", "OnB", ""),
                ("var x self; x.OnA()", "OnA", ""),
                ("var x Knot; x.OnA()", "OnA", ""),
            ],
        );
    }

    /// Code nested deeper than the readers go is passed over, on the stack a thread has.
    #[test]
    fn code_nested_too_deep_is_not_read() {
        let deep = |times: usize| {
            let chain = format!("x := a{}; x.OnA()", ".ToB().ToA()".repeat(times));
            let list = format!("var x {}*A; x{}.OnA()", "[]".repeat(times), "[0]".repeat(times));
            let taken = format!("x := {}a{}; x.OnA()", "(".repeat(times), ")".repeat(times));
            let made = format!("x := {}a{}; x.OnA()", "Last(".repeat(times), ")".repeat(times));
            [chain, list, taken, made]
        };
        let (near, far) = (deep(20), deep(3000));
        let cases: Vec<(&str, &str, &str)> = near.iter().map(|text| (text.as_str(), "OnA", "func (a *A) OnA")).chain(far.iter().map(|text| (text.as_str(), "OnA", ""))).collect();
        check("deep", &cases);
    }

    /// A type that generated code defines, or a file left out of the build.
    #[test]
    fn a_type_without_a_definition_has_the_methods_written_beside_its_name() {
        check(
            "missing",
            &[
                ("var x *Generated; x.OnGenerated()", "OnGenerated", "func (g *Generated) OnGenerated"),
                ("var x *Generated; x.ToA().OnA()", "OnA", "func (a *A) OnA"),
                ("var x OverGenerated; x.OnGenerated()", "OnGenerated", "func (g *Generated) OnGenerated"),
                ("var x *Generated; x.OnA()", "OnA", ""),
                ("var x struct { *Generated; *A }; x.OnA()", "OnA", ""),
            ],
        );
    }

    #[test]
    fn a_type_switch_names_the_type_of_its_case() {
        check(
            "switched",
            &[
                ("switch x := any1.(type) { case *A: x.OnA(); case *B: x.OnB() }", "OnB", "func (b *B) OnB"),
                ("switch x := i.(type) { case nil: x.OnI() }", "OnI", "type I interface"),
                ("switch x := i.(type) { case *A, *B: x.OnI() }", "OnI", "type I interface"),
                ("switch x := i.(type) { case *A: _ = x; default: x.OnI() }", "OnI", "type I interface"),
                ("switch x := i.(type) { case *A /* one */, *B: x.OnI() }", "OnI", "type I interface"),
                ("switch x := any1.(type) { case *A /* one */: x.OnA() }", "OnA", "func (a *A) OnA"),
                ("switch x := any1.(type) { case interface { OnZ() }: x.OnZ() }", "OnZ", "{ switch x := any1.(type) { case interface { OnZ"),
                ("switch x := any1.(type) { case *A: if x := x.ToB(); x != nil { x.OnB() } }", "OnB", "func (b *B) OnB"),
                ("switch x := any1.(type) { case I: x, c := a, 1; x.OnI(); _ = c }", "OnI", "type I interface"),
            ],
        );
    }

    #[test]
    fn a_listed_function_gives_back_the_type_it_is_handed() {
        check(
            "library",
            &[
                ("for _, x := range slices.Backward(bs) { x.OnB() }", "OnB", "func (b *B) OnB"),
                ("for x := range maps.Keys(set) { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("slices.Collect(maps.Values(set))[0].OnB()", "OnB", "func (b *B) OnB"),
                ("slices.SortedFunc(maps.Keys(set), func(x, y *A) int { return cmp.Compare(1, 2) })[0].OnA()", "OnA", "func (a *A) OnA"),
                ("x, _ := errors.AsType[*A](nil); x.OnA()", "OnA", "func (a *A) OnA"),
                ("x, _ := reflect.TypeAssert[*A](reflect.ValueOf(1)); x.OnA()", "OnA", "func (a *A) OnA"),
                ("var x atomic.Pointer[A]; x.Load().OnA()", "OnA", "func (a *A) OnA"),
                ("unique.Make(*a).Value().OnA()", "OnA", "func (a *A) OnA"),
                ("cmp.Or(a, a).OnA()", "OnA", "func (a *A) OnA"),
                ("var x grpc.BidiStreamingClient[A, B]; y, _ := x.Recv(); y.OnB()", "OnB", "func (b *B) OnB"),
                // Another package of the same name.
                ("xs.Clone(bs)[0].OnB()", "OnB", ""),
            ],
        );
    }

    #[test]
    fn a_type_parameter_has_its_constraints_methods() {
        check(
            "constraint",
            &[
                ("t.OnI()", "OnI", "type I interface"),
                ("ts[0].OnI()", "OnI", "type I interface"),
                ("x := t; x.OnE()", "OnE", "type Embedded interface"),
                ("list[0].OnA()", "OnA", "func (a *A) OnA"),
                ("for _, x := range list { x.OnA() }", "OnA", "func (a *A) OnA"),
                ("ptr.OnP()", "OnP", "func use["),
                ("none.OnA()", "OnA", ""),
                ("NewBox(t).Get().OnI()", "OnI", "type I interface"),
                ("First(list).OnA()", "OnA", "func (a *A) OnA"),
                ("Zero[T]().OnI()", "OnI", "type I interface"),
            ],
        );
    }
}
