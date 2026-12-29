//! TypeScript and JavaScript: the definitions a call through an object refers to, by the types and values the code writes (`ts_read.rs` says how they are kept).
//!
//! `link` evaluates what a call is made on to a type and looks its name up there. It follows the TypeScript specification and compiler where they decide what a type is: generic classes, functions and aliases, inference of type
//! arguments, types callbacks get from what they are passed to, overloads, conditional, mapped and indexed types, narrowing by checks.
//! - A type is known only when the code determines it. Anything read from outside the repository, except the standard library in `rules/typescript-library.txt`, is `DARK`: not known. A call on it links nowhere.
//! - The definitions are those the compiler gives for the name: every overload, every member of a union.
//! - Types are kept once (`ty`), so equal ones have equal numbers. A written type is evaluated when it is looked into (`shown`), with the values of its type parameters (`Env`).
//!
//! The answer to a call must not depend on what was asked before it, because a refreshed index asks fewer calls than a new one:
//! - Every step is kept (`keep`). Steps that wait for each other are not known, all of them, whichever was asked first.
//! - How high steps stack and what they cost is counted as if none had been kept. Past `HIGHEST` or `COSTLIEST` the call links nowhere.
//!
//! These read only the rows of `typing` that `shape` (index.rs) covers, import rows of the files that write the names, and direct exports.
use crate::hierarchy::On;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;

use rusqlite::{Connection, OptionalExtension, params};

const LIBRARY: &str = include_str!("../rules/typescript-library.txt");
const OUTSIDE: &str = include_str!("../rules/typescript-outside.txt");
/// The file number of `LIBRARY`.
const GLOBAL: i64 = 0;
const HIGHEST: u32 = 2_500;
const COSTLIEST: u32 = 4_000_000;
/// A type nested deeper than this is not known. A type that grows as it is expanded ends there.
const DEEPEST: u8 = 14;
/// A union of more types than this is not known.
const WIDEST: usize = 400;
/// How far properties are compared when types are not declared from one another.
const COMPARED: u8 = 4;
const STACK: usize = 512 << 20;
/// Among more alternatives than this none is left out as a kind of another.
const REDUCED: usize = 40;
/// Kept types and steps are dropped between calls past this many.
const KEPT: usize = 3_000_000;

type Ty = u32;
type Env = u32;
type Var = u32;
type Name = u32;
/// Places in the lists of what was read.
type NodeId = u32;
type ValueId = u32;
type SigId = u32;
type BlockId = u32;
type DeclId = u32;

pub(crate) enum Stop {
    Sql(rusqlite::Error),
    /// A step waits for itself. `Rules::head` is where it stands in the stack.
    Cycle,
    /// Past `HIGHEST` or `COSTLIEST`.
    Deep,
}

impl From<rusqlite::Error> for Stop {
    fn from(error: rusqlite::Error) -> Self {
        Stop::Sql(error)
    }
}

type Read<T> = Result<T, Stop>;

const DARK: Ty = 0;
const ANY: Ty = 1;
const UNKNOWN: Ty = 2;
const NEVER: Ty = 3;
/// Null, undefined and void.
const UNDEFINED: Ty = 4;
const STRING: Ty = 5;
const NUMBER: Ty = 6;
const BOOLEAN: Ty = 7;
const SYMBOL: Ty = 8;
const BIGINT: Ty = 9;
/// Whatever is not one of the primitive types.
const OBJECT: Ty = 10;
const TRUE: Ty = 11;
const FALSE: Ty = 12;
/// `Type::Var(THIS_VAR)`: in what `raw` gives, the type the member was looked up on.
const THIS: Ty = 13;
const THIS_VAR: Var = 0;
/// From outside the repository: its members are not known, but none is defined here, and what they give is from outside too.
const AWAY: Ty = 14;

const BASIC: [Type; 13] = [Type::Dark, Type::Any, Type::Unknown, Type::Never, Type::Undefined, Type::String, Type::Number, Type::Boolean, Type::Symbol, Type::BigInt, Type::Object, Type::True, Type::False];

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Type {
    Dark,
    Away,
    /// From outside too, but given these types (`Box<Own>`, `far(own)`): it, and what its members give, may have members of them.
    Lent(Rc<[Ty]>),
    Any,
    Unknown,
    Never,
    Undefined,
    String,
    Number,
    Boolean,
    Symbol,
    BigInt,
    Object,
    True,
    False,
    Text(Name),
    Digits(Name),
    /// A written type not looked into yet.
    Written(NodeId, Env),
    Alias(DeclId, Rc<[Ty]>),
    /// Of a class or interface.
    Instance(DeclId, Rc<[Ty]>),
    /// A class itself.
    Side(DeclId),
    Enum(DeclId),
    EnumSide(DeclId),
    Case(DeclId, Name),
    Space(DeclId),
    Module(i64),
    /// An object type.
    Shape(NodeId, Env),
    Mapped(NodeId, Env),
    /// keyof
    Keys(Ty),
    /// T[K]
    At(Ty, Ty),
    Awaited(Ty),
    Fn(Rc<[SigId]>, Env),
    /// What `new` makes.
    New(Rc<[SigId]>, Env),
    /// A declared function, with its overloads and what a namespace of its name adds.
    Function(DeclId),
    /// An object literal.
    Made(ValueId, Env),
    Tuple(Rc<[(Slot, Ty)]>),
    /// A list written in place, with the type of each item. A tuple where one is wanted, else an array.
    Listed(Rc<[(Slot, Ty)]>),
    Union(Rc<[Ty]>),
    Both(Rc<[Ty]>),
    Var(Var),
    /// An object without some of its properties.
    Rest(Ty, Rc<[Name]>),
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Slot {
    One,
    Maybe,
    Many,
}

/// What is known of a type without looking into it.
#[derive(Clone)]
struct Facts {
    depth: u8,
    /// Type parameters it names.
    vars: Rc<[Var]>,
    /// Blocks whose type parameters its values may name.
    blocks: Rc<[BlockId]>,
}

#[derive(Clone)]
enum Node {
    Known(Ty),
    Var(Var),
    Named(i64, Name, Rc<[NodeId]>),
    Union(Rc<[NodeId]>),
    Both(Rc<[NodeId]>),
    Tuple(Rc<[(Slot, NodeId)]>),
    Object(Rc<[Member]>),
    Fn(SigId),
    New(SigId),
    TypeOf(ValueId),
    KeyOf(NodeId),
    At(NodeId, NodeId),
    When(Rc<When>),
    Mapped(Rc<Mapped>),
}

struct When {
    left: NodeId,
    right: NodeId,
    yes: NodeId,
    no: NodeId,
    infers: Vec<Var>,
}

struct Mapped {
    var: Var,
    keys: NodeId,
    renamed: Option<NodeId>,
    /// `?` or `-?`: whether its members are optional. None: as they were.
    optional: Option<bool>,
    ty: NodeId,
}

#[derive(Clone)]
struct Member {
    name: Name,
    optional: bool,
    what: What,
    def: Option<Def>,
}

#[derive(Clone, Copy)]
enum What {
    Typed(NodeId),
    Value(ValueId),
    Method(SigId),
    Get(SigId),
    /// An implementation whose overloads are written.
    Body,
}

#[derive(Clone)]
enum Value {
    Unread,
    Typed(NodeId),
    Name(Name),
    Piece(u32),
    Prop(Name, ValueId),
    Index(ValueId, ValueId),
    Nth(u32, ValueId),
    Without(Rc<[Name]>, ValueId),
    From(u32, ValueId),
    Call(Rc<Call>),
    Object(Rc<[Held]>),
    List(Rc<[(bool, ValueId)]>),
    Func(SigId),
    Param(u32, u32),
    Either(Rc<[ValueId]>),
    Or(ValueId, ValueId),
    And(ValueId, ValueId),
    Sum(ValueId, ValueId),
    /// `V as const`
    Fixed(ValueId),
    Await(ValueId),
    Each(ValueId),
    Class(Name),
    This(Name),
    ThisOf(u32),
    Super(Name, bool),
    Module(Name),
    Checked(Rc<[Guard]>, ValueId),
}

struct Call {
    callee: ValueId,
    new: bool,
    types: Vec<NodeId>,
    given: Vec<(bool, ValueId)>,
}

struct Held {
    how: u8,
    name: Name,
    nth: Option<u32>,
    value: ValueId,
}

struct Guard {
    holds: bool,
    what: Check,
}

enum Check {
    Instance(ValueId),
    TypeOf(Name),
    Told(u32, i32),
    /// A property, or the value itself when None, is one of these.
    Same(Option<Name>, Vec<ValueId>),
    Has(Name),
    True(Name),
    /// It was given this value.
    Given(ValueId),
    /// What one of these lists says holds.
    Any(Vec<Vec<Guard>>),
}

#[derive(Clone)]
enum Wanted {
    Nothing,
    Argument(u32, u32),
    Member(Name, Rc<Wanted>),
    Element(u32, Rc<Wanted>),
    ReturnOf(u32),
    Type(NodeId),
    Like(ValueId),
    Attribute(Name, ValueId),
}

struct Sig {
    block: BlockId,
    vars: Rc<[Var]>,
    params: Vec<Param>,
    returns: Returns,
    /// What a function value is written for.
    wanted: Wanted,
    /// Type parameters it names beside its own.
    free: Rc<[Var]>,
    /// Its types come from values, which may name any type parameter of its block.
    open: bool,
    /// It is written as a method, not as a function a property holds.
    method: bool,
}

struct Param {
    optional: bool,
    rest: bool,
    ty: Option<NodeId>,
    default: Option<ValueId>,
}

enum Returns {
    Dark,
    Written(NodeId),
    Tells(i32, bool, Option<NodeId>),
    /// `tells`: a parameter, and what it is when the only result is true and when it is false.
    Values { asynchronous: bool, generator: bool, values: Vec<ValueId>, tells: Vec<(i32, ValueId, ValueId)> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Home {
    Block(BlockId),
    Decl(DeclId),
}

struct VarInfo {
    home: Option<Home>,
    bound: Option<NodeId>,
    default: Option<NodeId>,
    /// The type `this` of a declaration.
    this_of: Option<DeclId>,
}

/// A text with the values it shares.
struct Block {
    file: i64,
    decl: Option<DeclId>,
    vars: HashMap<u32, Var>,
    text: Rc<str>,
    /// Where each piece starts and ends. The first is the one meant.
    pieces: Vec<(u32, u32)>,
    read: Vec<Option<ValueId>>,
}

struct Decl {
    file: i64,
    name: Name,
    this: Var,
    parts: Rc<[Part]>,
}

struct Part {
    kind: Kind,
    vars: Rc<[Var]>,
    nth: Option<u32>,
}

enum Kind {
    Class { base: Base, faces: Vec<NodeId>, lines: HashMap<(bool, Name), Vec<usize>>, order: Vec<(bool, Name)> },
    Interface { faces: Vec<NodeId>, body: Rc<[Member]> },
    Alias(NodeId),
    Enum(Rc<[Name]>),
    Function(Option<SigId>),
    /// `made` is what it gets where a type is written (`ts_read.rs`).
    Variable { ty: Option<NodeId>, value: Option<ValueId>, made: Option<ValueId> },
    Space,
}

#[derive(Clone, Copy)]
enum Base {
    None,
    Type(NodeId),
    Value(ValueId),
}

/// A member of a class, read when it is asked for.
struct Line {
    text: Rc<str>,
    at: (u32, u32),
    decl: DeclId,
    vars: Rc<[Var]>,
    read: Option<Member>,
}

/// What a name is in a type looked into.
struct Found {
    /// None when not known.
    there: Option<bool>,
    ty: Ty,
    defs: Vec<Def>,
    optional: bool,
    by: By,
}

/// Where a type gets a member from. What it declares by name goes first, wherever it is inherited from.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum By {
    Name,
    /// Every object or function has it.
    All,
    /// An index signature.
    Index,
    /// A type from outside the repository, of which it is not known what it has.
    Away,
}

/// The nth definition of a name in a file.
type Def = (i64, Name, u32);

/// Something a value is made of (`Rules::sources`).
#[derive(PartialEq)]
enum Source {
    /// What the file gives this name, maybe a dotted one.
    Named(Name),
    /// A function written there, if it has a name.
    Function(Option<Def>),
    /// A class written there, by its row.
    Class(Name),
    /// Of ``styled.div`…` `` or ``styled(F)`…` ``. What a plain name makes of a template is mostly text (``css`…` ``).
    Template,
}

/// None where a name leads back to itself or too far.
fn settled<T>(read: Read<T>) -> rusqlite::Result<Option<T>> {
    match read {
        Ok(found) => Ok(Some(found)),
        Err(Stop::Sql(error)) => Err(error),
        Err(Stop::Cycle | Stop::Deep) => Ok(None),
    }
}

/// One way to call something.
#[derive(Clone)]
struct Form {
    sig: Option<SigId>,
    env: Env,
    /// What `new` of a class makes. None: what the signature returns.
    made: Option<Ty>,
    /// Type parameters the call gives values.
    vars: Rc<[Var]>,
    /// Its parameters are not known: a constructor from outside the repository.
    dark: bool,
}

enum Choice {
    Dark,
    Any,
    One(Form),
    /// Of a union, one choice each.
    Each(Vec<Choice>),
    /// One of these, and it is not known which. What all of them say is known.
    Among(Vec<Form>),
}

#[derive(Clone, PartialEq, Eq)]
enum Seen {
    Yes(Rc<[Ty]>),
    No,
    Dark,
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Shown(Ty),
    Piece(BlockId, u32),
    Member(ValueId),
    Returns(SigId),
    Param(SigId, u32),
    Argument(ValueId, u32),
    Choice(ValueId),
    /// The way to call by which a function argument gets the types of its parameters, before what it tells of them is asked.
    First(ValueId),
    Tells(ValueId, i32),
    Told(SigId, u32),
    Inferred(ValueId, Var, Env, u32),
    Declared(DeclId),
    Find(Ty, Name),
    Raw(Ty, Name),
    Side(DeclId, Name),
    Fits(Ty, Ty, u8),
    Names(Ty),
    Seen(Ty, DeclId),
    Item(Ty),
}

#[derive(Clone)]
enum Answer {
    Ty(Ty),
    Found(Rc<Found>),
    Choice(Rc<Choice>),
    Fits(Option<bool>),
    Names(Option<Rc<[Name]>>),
    Seen(Seen),
}

/// What a step gives.
trait Given: Sized {
    /// When steps wait for each other.
    fn dark() -> Self;
    fn wrap(&self) -> Answer;
    fn open(answer: &Answer) -> Self;
}

impl Given for Ty {
    fn dark() -> Self {
        DARK
    }
    fn wrap(&self) -> Answer {
        Answer::Ty(*self)
    }
    fn open(answer: &Answer) -> Self {
        if let Answer::Ty(ty) = answer { *ty } else { DARK }
    }
}

impl Given for Rc<Found> {
    fn dark() -> Self {
        Rc::new(Found { there: None, ty: DARK, defs: Vec::new(), optional: false, by: By::Name })
    }
    fn wrap(&self) -> Answer {
        Answer::Found(self.clone())
    }
    fn open(answer: &Answer) -> Self {
        if let Answer::Found(found) = answer { found.clone() } else { Self::dark() }
    }
}

impl Given for Rc<Choice> {
    fn dark() -> Self {
        Rc::new(Choice::Dark)
    }
    fn wrap(&self) -> Answer {
        Answer::Choice(self.clone())
    }
    fn open(answer: &Answer) -> Self {
        if let Answer::Choice(choice) = answer { choice.clone() } else { Self::dark() }
    }
}

impl Given for Option<bool> {
    fn dark() -> Self {
        None
    }
    fn wrap(&self) -> Answer {
        Answer::Fits(*self)
    }
    fn open(answer: &Answer) -> Self {
        if let Answer::Fits(fits) = answer { *fits } else { None }
    }
}

impl Given for Option<Rc<[Name]>> {
    fn dark() -> Self {
        None
    }
    fn wrap(&self) -> Answer {
        Answer::Names(self.clone())
    }
    fn open(answer: &Answer) -> Self {
        if let Answer::Names(names) = answer { names.clone() } else { None }
    }
}

impl Given for Seen {
    fn dark() -> Self {
        Seen::Dark
    }
    fn wrap(&self) -> Answer {
        Answer::Seen(self.clone())
    }
    fn open(answer: &Answer) -> Self {
        if let Answer::Seen(seen) = answer { seen.clone() } else { Seen::Dark }
    }
}

enum Kept {
    /// On the stack, at this place.
    Busy(u32),
    Done(Answer, u32, u32),
}

/// What an import gives a name.
#[derive(Clone, Copy)]
struct Import {
    /// The file and exported name of the definition.
    def: Option<(i64, Name)>,
    whole: Option<i64>,
    /// It was resolved to nothing in the repository.
    away: bool,
}

/// What a written name means.
#[derive(Clone, Copy)]
enum Thing {
    Decl(DeclId),
    Case(DeclId, Name),
    Whole(i64),
}

struct Common {
    call: Name,
    new: Name,
    /// What an index signature gives any name, and what one of numbers gives a number.
    index: Name,
    numbers: Name,
    constructor: Name,
    prototype: Name,
    iterator: Name,
    async_iterator: Name,
    default: Name,
    bind: Name,
    apply: Name,
    direct: Name,
}

pub(crate) struct Rules<'a> {
    db: &'a Connection,
    names: Vec<Rc<str>>,
    name_at: HashMap<Rc<str>, Name>,
    common: Common,
    decls: Vec<Decl>,
    decl_at: HashMap<(i64, Name), Option<DeclId>>,
    bodies: HashMap<i64, Option<BlockId>>,
    exports: HashMap<(i64, Name), Option<Name>>,
    imports: HashMap<(i64, Name), Option<Import>>,
    things: HashMap<(i64, Name, bool), Option<Thing>>,
    blocks: Vec<Block>,
    lines: Vec<Line>,
    nodes: Vec<Node>,
    free: Vec<Rc<[Var]>>,
    values: Vec<Value>,
    value_block: Vec<BlockId>,
    sigs: Vec<Rc<Sig>>,
    /// Functions written in values with a name of their own: that name and which of the file's definitions of it.
    named: HashMap<SigId, (Name, u32)>,
    vars: Vec<VarInfo>,
    /// Names given by `infer` in the text being read.
    infers: Vec<Var>,
    types: Vec<Type>,
    facts: Vec<Facts>,
    type_at: HashMap<Type, Ty>,
    envs: Vec<Rc<[(Var, Ty)]>>,
    env_at: HashMap<Rc<[(Var, Ty)]>, Env>,
    replaced: HashMap<(Ty, Env), Ty>,
    kept: HashMap<Key, Kept>,
    symbols: HashMap<Def, Option<i64>>,
    /// Names every file has from outside.
    outside: HashSet<&'static str>,
    /// Rows read again for a property (`properties.rs`), in the place of those the index has.
    again: HashMap<i64, HashMap<String, String>>,
    depth: u32,
    cost: u32,
    height: u32,
    head: u32,
    empty: Rc<[Var]>,
}

/// Names every file has from outside the repository (`rules/typescript-outside.txt`).
pub(crate) fn names_from_outside() -> impl Iterator<Item = &'static str> {
    OUTSIDE.lines().filter(|line| !line.starts_with('#')).flat_map(str::split_whitespace)
}

/// Those of them the repository gives every file itself, as the index has written them down (`sync`): at the top level of a script, which is a file without import and export, or in a `declare global`.
pub(crate) fn own_globals(db: &Connection) -> rusqlite::Result<String> {
    Ok(db.prepare_cached("SELECT value FROM meta WHERE key = 'globals'")?.query_row([], |row| row.get(0)).optional()?.unwrap_or_default())
}

/// What the calls these rules decide refer to: definitions, or none when it is something outside the repository. `calls` are (call, its file, its name, what it is made on).
pub(crate) fn links(db: &Connection, calls: &[(i64, i64, String, String)]) -> rusqlite::Result<Vec<(i64, Vec<i64>)>> {
    if calls.is_empty() {
        return Ok(Vec::new());
    }
    on_a_large_stack(db, |db| {
        let mut rules = Rules::new(db);
        let mut out = Vec::new();
        for (call, file, name, expr) in calls {
            out.extend(rules.link(*file, name, expr)?.map(|found| (*call, found)));
        }
        Ok(out)
    })
}

/// `HIGHEST` steps need more stack than a thread has by default. Only what is used is taken from memory.
fn on_a_large_stack<T: Send>(db: &Connection, work: impl FnOnce(&Connection) -> T + Send) -> T {
    struct Lent<'a>(&'a Connection);
    // SAFETY: the thread that lends the connection waits until the other is done, so one uses it at a time.
    unsafe impl Send for Lent<'_> {}
    let lent = Lent(db);
    std::thread::scope(|scope| {
        let work = move || {
            let lent = lent;
            work(lent.0)
        };
        std::thread::Builder::new().stack_size(STACK).spawn_scoped(scope, work).expect("a thread can start").join().expect("no step panics")
    })
}

/// A file read again for a property (`ts_read::read`): its number, its rows and where the property is written.
pub(crate) struct Again {
    pub file: i64,
    pub rows: Vec<(String, String)>,
    pub places: Vec<(usize, String)>,
}

/// Which property is written at a place.
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum Property {
    /// One of these declarations: (file, which of the file's declarations of that name).
    Of(Vec<(i64, u32)>),
    /// Of an object literal that is written for no type: the literal declares it.
    Own,
    /// Of something outside the repository.
    Outside,
    Unknown,
}

/// Which declarations of the property `name` the places of these files are of, in the order given. Every file that has the name must be among them: only they number its declarations.
pub(crate) fn properties(db: &Connection, name: &str, files: Vec<Again>) -> rusqlite::Result<Vec<Vec<Property>>> {
    on_a_large_stack(db, move |db| {
        let mut rules = Rules::new(db);
        let mut places = Vec::with_capacity(files.len());
        for file in files {
            rules.again.insert(file.file, file.rows.into_iter().collect());
            places.push((file.file, file.places));
        }
        places.into_iter().map(|(file, places)| places.into_iter().map(|(_, of)| rules.property(file, name, &of)).collect()).collect()
    })
}

/// The rows of `LIBRARY`, by name.
fn library() -> &'static HashMap<String, String> {
    static ROWS: OnceLock<HashMap<String, String>> = OnceLock::new();
    ROWS.get_or_init(|| {
        let mut parser = tree_sitter::Parser::new();
        parser.set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()).expect("the grammar's version");
        let tree = parser.parse(LIBRARY, None).expect("a language is set");
        crate::ts_read::read(tree.root_node(), LIBRARY, &[], &HashMap::new(), &HashMap::new(), &|_| false, None).rows.into_iter().collect()
    })
}

/// A text being read. What does not fit the notation is read as unknown.
struct Cursor<'t> {
    text: &'t str,
    at: usize,
}

impl<'t> Cursor<'t> {
    fn peek(&self) -> u8 {
        self.text.as_bytes().get(self.at).copied().unwrap_or(0)
    }

    fn next(&mut self) -> u8 {
        let byte = self.peek();
        self.at += 1;
        byte
    }

    fn eat(&mut self, byte: u8) -> bool {
        let there = self.at < self.text.len() && self.peek() == byte;
        self.at += usize::from(there);
        there
    }

    fn done(&self) -> bool {
        self.at >= self.text.len()
    }

    /// The text up to one of `ends`, which is left.
    fn before(&mut self, ends: &[u8]) -> &'t str {
        let start = self.at.min(self.text.len());
        let len = self.text.as_bytes()[start..].iter().position(|byte| ends.contains(byte)).unwrap_or(self.text.len() - start);
        self.at = start + len;
        &self.text[start..start + len]
    }

    fn until(&mut self, end: u8) -> &'t str {
        let text = self.before(&[end]);
        self.at += 1;
        text
    }

    fn number(&mut self) -> u32 {
        self.until(b';').parse().unwrap_or(0)
    }

    /// `_` where a type may stand: none is written.
    fn none(&mut self) -> bool {
        let next = self.text.as_bytes().get(self.at + 1).copied().unwrap_or(0);
        let none = self.peek() == b'_' && !(next.is_ascii_alphanumeric() || matches!(next, b'_' | b'$' | b';' | b'<' | b'.' | b'~') || next >= 0x80);
        self.at += usize::from(none);
        none
    }
}

impl<'a> Rules<'a> {
    pub(crate) fn new(db: &'a Connection) -> Self {
        let empty: Rc<[Var]> = Rc::from([]);
        let mut rules = Rules {
            db,
            names: Vec::new(),
            name_at: HashMap::new(),
            common: Common { call: 0, new: 0, index: 0, numbers: 0, constructor: 0, prototype: 0, iterator: 0, async_iterator: 0, default: 0, bind: 0, apply: 0, direct: 0 },
            decls: Vec::new(),
            decl_at: HashMap::new(),
            bodies: HashMap::new(),
            exports: HashMap::new(),
            imports: HashMap::new(),
            things: HashMap::new(),
            blocks: Vec::new(),
            lines: Vec::new(),
            nodes: Vec::new(),
            free: Vec::new(),
            values: Vec::new(),
            value_block: Vec::new(),
            sigs: Vec::new(),
            named: HashMap::new(),
            vars: vec![VarInfo { home: None, bound: None, default: None, this_of: None }],
            infers: Vec::new(),
            types: Vec::new(),
            facts: Vec::new(),
            type_at: HashMap::new(),
            envs: vec![Rc::from([])],
            env_at: HashMap::from([(Rc::from([]), 0)]),
            replaced: HashMap::new(),
            kept: HashMap::new(),
            symbols: HashMap::new(),
            outside: names_from_outside().collect(),
            again: HashMap::new(),
            depth: 0,
            cost: 0,
            height: 0,
            head: 0,
            empty,
        };
        for own in own_globals(db).unwrap_or_default().split(' ') {
            rules.outside.remove(own);
        }
        for basic in BASIC.into_iter().chain([Type::Var(THIS_VAR), Type::Away]) {
            rules.ty(basic);
        }
        rules.common = Common {
            call: rules.name("()"),
            new: rules.name("new()"),
            index: rules.name("[]"),
            numbers: rules.name("[#]"),
            constructor: rules.name("constructor"),
            prototype: rules.name("prototype"),
            iterator: rules.name("[Symbol.iterator]"),
            async_iterator: rules.name("[Symbol.asyncIterator]"),
            default: rules.name("default"),
            bind: rules.name("bind"),
            apply: rules.name("apply"),
            direct: rules.name("call"),
        };
        rules
    }

    /// The definitions the call named `name`, made on `expr` in `file`, refers to. None when that is not known, an empty list when it is something outside the repository.
    pub(crate) fn link(&mut self, file: i64, name: &str, expr: &str) -> rusqlite::Result<Option<Vec<i64>>> {
        if self.types.len() + self.kept.len() > KEPT {
            *self = Rules::new(self.db);
        }
        (self.depth, self.cost, self.height) = (0, 0, 0);
        match self.link_read(file, name, expr) {
            Ok(found) => Ok(found),
            Err(Stop::Sql(error)) => Err(error),
            Err(Stop::Cycle | Stop::Deep) => Ok(None),
        }
    }

    /// What the call written as `expr` in `file` is made on.
    pub(crate) fn made_on(&mut self, file: i64, expr: &str) -> rusqlite::Result<On> {
        (self.depth, self.cost, self.height) = (0, 0, 0);
        Ok(settled(self.made_on_read(file, expr))?.unwrap_or(On::Unknown))
    }

    fn made_on_read(&mut self, file: i64, expr: &str) -> Read<On> {
        let Some(block) = self.body(file)? else { return Ok(On::Unknown) };
        let property = expr.starts_with('=');
        let read = self.read_value(block, &mut Cursor { text: expr, at: usize::from(property) });
        let mut value = self.itself(read);
        if let (true, Value::Prop(_, of)) = (property, &self.values[value as usize]) {
            value = self.itself(*of);
        }
        let of = self.value(value)?;
        let shown = self.shown(of)?;
        // `C.f()` is of the class C itself; in `this.f()` the class may be one below.
        let class = match &self.values[value as usize] {
            Value::Super(..) => return Ok(On::Itself),
            // `new A()`, and not `new (made())()`, which may make one of a class below.
            Value::Call(call) if call.new => {
                let callee = self.itself(call.callee);
                let of = self.value(callee)?;
                matches!(self.values[callee as usize], Value::Name(_)).then_some(of)
            }
            Value::Name(_) => Some(shown),
            _ => None,
        };
        if let Some(class) = class {
            let class = self.shown(class)?;
            if matches!(self.types[class as usize], Type::Side(_)) {
                return Ok(On::Itself);
            }
        }
        let mut types = Vec::new();
        for one in self.members_of(shown).into_iter().filter(|one| *one != UNDEFINED) {
            let one = self.bound(one)?;
            let one = self.shown(one)?;
            let (Type::Instance(decl, _) | Type::Side(decl)) = self.types[one as usize] else { return Ok(On::Unknown) };
            for def in self.defs_of(decl) {
                types.extend(self.symbol(def)?);
            }
        }
        Ok(On::Types(types))
    }

    /// The declarations of the property `name` written at a place of `file` (`Written::places`).
    fn property(&mut self, file: i64, name: &str, of: &str) -> rusqlite::Result<Property> {
        if self.types.len() + self.kept.len() > KEPT {
            let again = std::mem::take(&mut self.again);
            *self = Rules::new(self.db);
            self.again = again;
        }
        (self.depth, self.cost, self.height) = (0, 0, 0);
        Ok(settled(self.property_read(file, name, of))?.unwrap_or(Property::Unknown))
    }

    fn property_read(&mut self, file: i64, name: &str, of: &str) -> Read<Property> {
        let Some(block) = self.body(file)? else { return Ok(Property::Unknown) };
        let name = self.name(name);
        let mut at = Cursor { text: of, at: 1 };
        let ty = match of.as_bytes().first() {
            None => return Ok(Property::Unknown),
            Some(b'=') => {
                let value = self.read_value(block, &mut at);
                let found = self.taken(value, name)?;
                if found.there == Some(true) && !found.defs.is_empty() {
                    return Ok(Self::declared_as(name, &found.defs));
                }
                self.value(value)?
            }
            Some(b':') => {
                let wanted = self.read_wanted(block, &mut at);
                match self.wanted(block, &wanted)? {
                    Some(ty) => ty,
                    None => return Ok(Property::Own),
                }
            }
            _ => {
                let component = self.read_value(block, &mut at);
                match self.props(component)? {
                    Some(ty) => ty,
                    None => {
                        let of = self.value(component)?;
                        let shown = self.shown(of)?;
                        return Ok(if self.is_away(shown) { Property::Outside } else { Property::Unknown });
                    }
                }
            }
        };
        // A literal is written for what of a union has the property.
        let shown = self.shown(ty)?;
        let mut defs = Vec::new();
        for one in self.members_of(shown) {
            let found = self.find(one, name)?;
            defs.extend(found.defs.iter().filter(|_| found.there == Some(true)).copied());
        }
        if !defs.is_empty() {
            return Ok(Self::declared_as(name, &defs));
        }
        Ok(match shown {
            // An object literal given to a type parameter, or to any, is written for nothing.
            ANY | UNKNOWN | OBJECT if of.starts_with(':') => Property::Own,
            _ if self.foreign(shown, name)? => Property::Outside,
            _ => Property::Unknown,
        })
    }

    fn declared_as(name: Name, defs: &[Def]) -> Property {
        let mut of: Vec<(i64, u32)> = defs.iter().filter(|def| def.1 == name).map(|def| (def.0, def.2)).collect();
        of.sort_unstable();
        of.dedup();
        if of.is_empty() { Property::Unknown } else { Property::Of(of) }
    }

    /// What a component takes its attributes as.
    fn props(&mut self, component: ValueId) -> Read<Option<Ty>> {
        let of = self.value(component)?;
        if let Some(forms) = self.forms(of, false)?
            && let [form] = &forms[..]
            && let Some(sig) = form.sig
        {
            return self.param(sig, form.env, 0);
        }
        Ok(None)
    }

    /// Whether calling the variable `name` of `file` runs what `file` calls `given`: its value is another name of it, or what a call makes of it (`memo(F)`, `connect(a)(F)`).
    pub(crate) fn stands_for(&mut self, file: i64, name: &str, given: &str) -> rusqlite::Result<bool> {
        let given = self.name(given);
        Ok(self.sources(file, name)?.iter().any(|(source, _)| *source == Source::Named(given)))
    }

    /// The functions and classes written in that value: `memo(function F() {})`.
    pub(crate) fn written_in(&mut self, file: i64, name: &str) -> rusqlite::Result<Vec<i64>> {
        let mut found = Vec::new();
        for (source, _) in self.sources(file, name)? {
            let defs = match source {
                Source::Function(def) => def.into_iter().collect(),
                Source::Class(row) => settled(self.decl(file, row))?.flatten().map(|decl| self.defs_of(decl)).unwrap_or_default(),
                _ => Vec::new(),
            };
            for def in defs {
                found.extend(settled(self.symbol(def))?.flatten());
            }
        }
        Ok(found)
    }

    /// Whether that value shows that the variable can be called: a function or class is in it, or what is made by a template (``styled.div`…` ``).
    pub(crate) fn runs(&mut self, file: i64, name: &str) -> rusqlite::Result<bool> {
        let name = self.name(name);
        let (mut next, mut seen) = (vec![(file, name)], HashSet::new());
        while let Some((file, name)) = next.pop() {
            let Some(Thing::Decl(decl)) = settled(self.thing(file, name, false))?.flatten() else { continue };
            if !seen.insert(decl) {
                continue;
            }
            let Decl { file, name, .. } = self.decls[decl as usize];
            if self.decls[decl as usize].parts.iter().any(|part| matches!(part.kind, Kind::Class { .. } | Kind::Function(_))) {
                return Ok(true);
            }
            let name = self.text(name);
            for (source, _) in self.sources(file, &name)?.into_iter().filter(|(_, wrapped)| *wrapped) {
                let Source::Named(name) = source else { return Ok(true) };
                next.push((file, name));
            }
        }
        Ok(false)
    }

    /// Whether what a call of `callee` gives is likely to run the functions it is given: not when they are given to a method of a value (`list.map(f)`, `z.object(o).refine(f)`).
    fn wraps(&mut self, file: i64, callee: ValueId) -> rusqlite::Result<bool> {
        let Value::Prop(_, of) = self.values[callee as usize] else { return Ok(true) };
        let Value::Name(name) = self.values[of as usize] else { return Ok(false) };
        Ok(match settled(self.thing(file, name, false))?.flatten() {
            Some(Thing::Decl(decl)) => self.decls[decl as usize].parts.iter().any(|part| matches!(part.kind, Kind::Class { .. })),
            Some(_) => true,
            None => settled(self.import(file, name))?.flatten().is_some(),
        })
    }

    /// What the variable `name` of `file` is made of, as its value is written, and for each whether it is so by calls that wrap (`wraps`).
    fn sources(&mut self, file: i64, name: &str) -> rusqlite::Result<Vec<(Source, bool)>> {
        let name = self.name(name);
        let Some(decl) = settled(self.decl(file, name))?.flatten() else { return Ok(Vec::new()) };
        let parts = self.decls[decl as usize].parts.clone();
        // `itself` is whether a value counts alone, not only what a call makes of it.
        let mut next: Vec<(ValueId, bool, bool)> = parts.iter().filter_map(|part| if let Kind::Variable { value, made, .. } = part.kind { made.or(value) } else { None }).map(|value| (value, true, true)).collect();
        let (mut seen, mut found) = (HashSet::new(), Vec::new());
        while let Some(at @ (value, itself, wrapped)) = next.pop() {
            if !seen.insert(at) {
                continue;
            }
            match self.values[value as usize].clone() {
                Value::Piece(n) => next.push((self.piece(self.value_block[value as usize], n), itself, wrapped)),
                Value::Checked(_, of) => next.push((of, itself, wrapped)),
                Value::Either(list) => next.extend(list.iter().map(|one| (*one, itself, wrapped))),
                Value::Or(one, other) => next.extend([(one, itself, wrapped), (other, itself, wrapped)]),
                Value::And(_, other) => next.push((other, itself, wrapped)),
                Value::Name(name) if itself => found.push((Source::Named(name), wrapped)),
                Value::Func(sig) if itself => found.push((Source::Function(self.named.get(&sig).map(|&(name, nth)| (file, name, nth))), wrapped)),
                Value::Class(row) if itself => found.push((Source::Class(row), wrapped)),
                Value::Prop(member, of) => {
                    if let (Value::Name(whole), true) = (&self.values[of as usize], itself) {
                        let name = format!("{}.{}", self.text(*whole), self.text(member));
                        found.push((Source::Named(self.name(&name)), wrapped));
                    }
                    next.push((of, false, wrapped));
                }
                Value::Call(call) if !call.new => {
                    if !matches!(self.values[call.callee as usize], Value::Name(_)) && matches!(call.given[..], [(true, given)] if matches!(self.values[given as usize], Value::Unread)) {
                        found.push((Source::Template, wrapped));
                    }
                    let wrapped = wrapped && self.wraps(file, call.callee)?;
                    next.push((call.callee, false, wrapped));
                    next.extend(call.given.iter().map(|&(_, of)| (of, true, wrapped)));
                }
                _ => {}
            }
        }
        Ok(found)
    }

    fn link_read(&mut self, file: i64, name: &str, expr: &str) -> Read<Option<Vec<i64>>> {
        let Some(block) = self.body(file)? else { return Ok(None) };
        let property = expr.starts_with('=');
        let value = self.read_value(block, &mut Cursor { text: expr, at: usize::from(property) });
        let (value, name) = match self.values[value as usize] {
            Value::Prop(name, of) if property => (of, name),
            _ => (value, self.name(name)),
        };
        let found = self.taken(value, name)?;
        let mut out = Vec::new();
        for def in found.defs.iter().filter(|_| found.there == Some(true)) {
            out.extend(self.symbol(*def)?);
        }
        if out.is_empty() {
            let of = self.value(value)?;
            return Ok(self.foreign(of, name)?.then(Vec::new));
        }
        out.sort_unstable();
        out.dedup();
        Ok(Some(out))
    }

    /// Whether the member `name` of a value of type `of`, for which no definition here was found, is one of a type from outside the repository.
    fn foreign(&mut self, of: Ty, name: Name) -> Read<bool> {
        let shown = self.shown(of)?;
        match self.types[shown as usize].clone() {
            Type::Away | Type::String | Type::Text(_) | Type::Number | Type::Digits(_) | Type::Boolean | Type::True | Type::False | Type::Symbol | Type::BigInt | Type::Tuple(_) | Type::Listed(_) => Ok(true),
            Type::Lent(given) => Ok(!self.lend(&given, name)?),
            Type::Instance(decl, _) | Type::Side(decl) | Type::Space(decl) | Type::Function(decl) | Type::EnumSide(decl) if self.decls[decl as usize].file == GLOBAL => Ok(true),
            Type::Union(list) => {
                let mut every = false;
                for one in list.iter().filter(|one| **one != UNDEFINED) {
                    every = self.foreign(*one, name)?;
                    if !every {
                        break;
                    }
                }
                Ok(every)
            }
            Type::Var(_) | Type::At(..) | Type::Keys(_) | Type::Awaited(_) => {
                let bound = self.bound(shown)?;
                Ok(bound != shown && self.foreign(bound, name)?)
            }
            Type::Rest(of, _) => self.foreign(of, name),
            _ => {
                let found = self.find(shown, name)?;
                Ok(found.there == Some(true) && (found.by == By::All || found.by == By::Away && self.unlent(found.ty, name)?))
            }
        }
    }

    /// Whether something from outside gives a member `name` of this type and nothing it was given has one: the type of a member from outside holds what its owner was given.
    fn unlent(&mut self, of: Ty, name: Name) -> Read<bool> {
        match self.types[of as usize].clone() {
            Type::Away | Type::Undefined => Ok(true),
            Type::Lent(given) => Ok(!self.lend(&given, name)?),
            Type::Union(list) | Type::Both(list) => {
                for one in list.iter() {
                    if !self.unlent(*one, name)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Whether something from outside that was given these types may have a member `name` of the repository by them: one of them has it, or holds, gives or makes what has it. So it may if one is not known, or if there is no end to them.
    fn lend(&mut self, given: &[Ty], name: Name) -> Read<bool> {
        let mut all = given.to_vec();
        let mut at = 0;
        while let Some(&one) = all.get(at) {
            at += 1;
            let shown = self.shown(one)?;
            let (kept, has): (Vec<Ty>, bool) = match self.types[shown as usize].clone() {
                _ if at > 100 => return Ok(true),
                Type::Dark | Type::Any | Type::Unknown | Type::Var(_) | Type::At(..) | Type::Keys(_) | Type::Awaited(_) | Type::Written(..) | Type::Alias(..) => return Ok(true),
                Type::Away | Type::Never | Type::Undefined | Type::Object | Type::Symbol | Type::BigInt | Type::String | Type::Text(_) | Type::Number | Type::Digits(_) | Type::Boolean | Type::True | Type::False | Type::Enum(_) | Type::Case(..) => continue,
                Type::Lent(list) | Type::Union(list) | Type::Both(list) => (list.to_vec(), false),
                Type::Tuple(slots) | Type::Listed(slots) => (slots.iter().map(|(_, one)| *one).collect(), false),
                Type::Instance(decl, args) => (args.to_vec(), self.decls[decl as usize].file != GLOBAL && self.gives_member(shown, name)?),
                Type::Fn(..) | Type::Function(_) => (vec![self.given_by(shown)?], self.gives_member(shown, name)?),
                Type::New(..) | Type::Side(_) => (vec![self.made_by(shown)?], self.gives_member(shown, name)?),
                Type::Rest(of, _) => (vec![of], false),
                Type::Shape(..) | Type::Made(..) | Type::Mapped(..) | Type::Space(_) | Type::EnumSide(_) | Type::Module(_) => (Vec::new(), self.gives_member(shown, name)?),
            };
            if has {
                return Ok(true);
            }
            for one in kept {
                if !all.contains(&one) {
                    all.push(one);
                }
            }
        }
        Ok(false)
    }

    /// Whether a type has a member that may be of the repository.
    fn gives_member(&mut self, of: Ty, name: Name) -> Read<bool> {
        let found = self.find(of, name)?;
        Ok(match found.there {
            Some(there) => there && !matches!(found.by, By::All | By::Away),
            None => true,
        })
    }

    /// Something from outside given these types.
    fn lent(&mut self, given: Vec<Ty>) -> Ty {
        let mut all: Vec<Ty> = Vec::new();
        for one in given {
            match &self.types[one as usize] {
                Type::Away => {}
                Type::Lent(list) => all.extend(list.iter()),
                _ if self.is_simple(one) => {}
                _ => all.push(one),
            }
        }
        all.sort_unstable();
        all.dedup();
        match all.len() {
            0 => AWAY,
            1..=16 => self.ty(Type::Lent(Rc::from(all))),
            _ => self.ty(Type::Lent(Rc::from([DARK]))),
        }
    }

    fn is_away(&self, of: Ty) -> bool {
        matches!(self.types[of as usize], Type::Away | Type::Lent(_))
    }

    /// The row of the definition `def`.
    fn symbol(&mut self, def: Def) -> Read<Option<i64>> {
        if let Some(&known) = self.symbols.get(&def) {
            return Ok(known);
        }
        let name = self.names[def.1 as usize].clone();
        let found = self.db.prepare_cached("SELECT id FROM symbol WHERE file = ?1 AND name = ?2 ORDER BY id LIMIT 1 OFFSET ?3")?.query_row(params![def.0, &*name, def.2], |row| row.get(0)).optional()?;
        self.symbols.insert(def, found);
        Ok(found)
    }

    // --- what was read ---

    fn name(&mut self, text: &str) -> Name {
        if let Some(&known) = self.name_at.get(text) {
            return known;
        }
        let text: Rc<str> = Rc::from(text);
        self.names.push(text.clone());
        self.name_at.insert(text, self.names.len() as Name - 1);
        self.names.len() as Name - 1
    }

    fn text(&self, name: Name) -> Rc<str> {
        self.names[name as usize].clone()
    }

    fn row(&self, file: i64, name: &str) -> Read<Option<Rc<str>>> {
        if file == GLOBAL {
            return Ok(library().get(name).map(|text| Rc::from(text.as_str())));
        }
        if let Some(rows) = self.again.get(&file) {
            return Ok(rows.get(name).map(|text| Rc::from(text.as_str())));
        }
        Ok(self.db.prepare_cached("SELECT text FROM typing WHERE file = ?1 AND name = ?2")?.query_row(params![file, name], |row| row.get::<_, String>(0)).optional()?.map(Rc::from))
    }

    /// A block for `text[from..to]`, whose pieces tabs separate.
    fn block(&mut self, file: i64, decl: Option<DeclId>, text: &Rc<str>, (from, to): (u32, u32), vars: &[Var]) -> BlockId {
        let mut pieces = Vec::new();
        let mut start = from;
        for piece in text[from as usize..to as usize].split('\t') {
            pieces.push((start, start + piece.len() as u32));
            start += piece.len() as u32 + 1;
        }
        let read = vec![None; pieces.len()];
        let vars = vars.iter().enumerate().map(|(at, &var)| (at as u32 + 1, var)).collect();
        self.blocks.push(Block { file, decl, vars, text: text.clone(), pieces, read });
        self.blocks.len() as BlockId - 1
    }

    /// The block of a file's own code.
    fn body(&mut self, file: i64) -> Read<Option<BlockId>> {
        if let Some(&known) = self.bodies.get(&file) {
            return Ok(known);
        }
        let text = self.row(file, "")?.unwrap_or_else(|| Rc::from(""));
        let block = self.block(file, None, &text, (0, text.len() as u32), &[]);
        self.bodies.insert(file, Some(block));
        // `%n;=Row;k;,` is the k-th type parameter of a class, `%n;:Bound,` one of a function.
        let mut at = Cursor { text: &text[..self.blocks[block as usize].pieces[0].1 as usize], at: 0 };
        while at.eat(b'%') {
            let number = at.number();
            if at.eat(b'=') {
                let (row, nth) = (at.until(b';'), at.number());
                let row = self.name(row);
                if let Some(decl) = self.decl(file, row)?
                    && let Some(&var) = self.own_vars(decl).get(nth as usize)
                {
                    self.blocks[block as usize].vars.insert(number, var);
                }
            } else {
                let var = self.numbered(block, number);
                if at.eat(b':') {
                    let bound = self.read_node(block, &mut at);
                    self.vars[var as usize].bound = Some(bound);
                }
            }
            if !at.eat(b',') {
                break;
            }
        }
        Ok(Some(block))
    }

    /// The type parameter a text of the block writes as `%number;`.
    fn numbered(&mut self, block: BlockId, number: u32) -> Var {
        if let Some(&var) = self.blocks[block as usize].vars.get(&number) {
            return var;
        }
        self.vars.push(VarInfo { home: Some(Home::Block(block)), bound: None, default: None, this_of: None });
        let var = self.vars.len() as Var - 1;
        self.blocks[block as usize].vars.insert(number, var);
        var
    }

    /// Piece `n` of a block.
    fn piece(&mut self, block: BlockId, n: u32) -> ValueId {
        let Some(&(from, to)) = self.blocks[block as usize].pieces.get(n as usize) else { return self.put_value(block, Value::Unread) };
        if let Some(read) = self.blocks[block as usize].read[n as usize] {
            return read;
        }
        let text = self.blocks[block as usize].text.clone();
        let read = self.read_value(block, &mut Cursor { text: &text[from as usize..to as usize], at: 0 });
        self.blocks[block as usize].read[n as usize] = Some(read);
        read
    }

    fn put_value(&mut self, block: BlockId, value: Value) -> ValueId {
        self.values.push(value);
        self.value_block.push(block);
        self.values.len() as ValueId - 1
    }

    fn put_node(&mut self, node: Node) -> NodeId {
        let free = self.names_in(&node);
        self.nodes.push(node);
        self.free.push(free);
        self.nodes.len() as NodeId - 1
    }

    /// Type parameters a written type names and does not bind itself.
    fn names_in(&self, node: &Node) -> Rc<[Var]> {
        let mut out: Vec<Var> = Vec::new();
        let mut inner: Vec<NodeId> = Vec::new();
        match node {
            Node::Known(_) => {}
            Node::Var(var) => out.push(*var),
            Node::Named(_, _, of) | Node::Union(of) | Node::Both(of) => inner.extend(of.iter()),
            Node::Tuple(of) => inner.extend(of.iter().map(|(_, of)| *of)),
            Node::Object(members) => {
                for member in members.iter() {
                    match member.what {
                        What::Typed(ty) => inner.push(ty),
                        What::Method(sig) | What::Get(sig) => out.extend(self.sigs[sig as usize].free.iter()),
                        What::Value(_) | What::Body => {}
                    }
                }
            }
            Node::Fn(sig) | Node::New(sig) => out.extend(self.sigs[*sig as usize].free.iter()),
            Node::TypeOf(value) => out.extend(self.blocks[self.value_block[*value as usize] as usize].vars.values()),
            Node::KeyOf(of) => inner.push(*of),
            Node::At(of, by) => inner.extend([*of, *by]),
            Node::When(when) => inner.extend([when.left, when.right, when.yes, when.no]),
            Node::Mapped(mapped) => inner.extend([Some(mapped.keys), mapped.renamed, Some(mapped.ty)].into_iter().flatten()),
        }
        for of in inner {
            out.extend(self.free[of as usize].iter());
        }
        match node {
            Node::When(when) => out.retain(|var| !when.infers.contains(var)),
            Node::Mapped(mapped) => out.retain(|var| *var != mapped.var),
            _ => {}
        }
        self.sorted(out)
    }

    fn sorted(&self, mut vars: Vec<Var>) -> Rc<[Var]> {
        if vars.is_empty() {
            return self.empty.clone();
        }
        vars.sort_unstable();
        vars.dedup();
        Rc::from(vars)
    }

    /// Type nodes separated by commas up to `end`.
    fn read_list(&mut self, block: BlockId, at: &mut Cursor, end: u8) -> Vec<NodeId> {
        let mut out = Vec::new();
        while !at.done() && !at.eat(end) {
            out.push(self.read_node(block, at));
            at.eat(b',');
        }
        out
    }

    fn read_node(&mut self, block: BlockId, at: &mut Cursor) -> NodeId {
        let node = match at.peek() {
            b'%' => {
                at.next();
                let number = at.number();
                Node::Var(self.numbered(block, number))
            }
            b'"' => {
                at.next();
                let text = self.name(at.until(b'"'));
                Node::Known(self.ty(Type::Text(text)))
            }
            b'#' => {
                at.next();
                let text = self.name(at.until(b';'));
                Node::Known(self.ty(Type::Digits(text)))
            }
            b'!' => {
                at.next();
                Node::Known(if at.next() == b't' { TRUE } else { FALSE })
            }
            b'=' => {
                at.next();
                match at.next() {
                    b's' => Node::Known(STRING),
                    b'n' => Node::Known(NUMBER),
                    b'b' => Node::Known(BOOLEAN),
                    b'u' => Node::Known(UNDEFINED),
                    b'k' => Node::Known(UNKNOWN),
                    b'x' => Node::Known(NEVER),
                    b'y' => Node::Known(SYMBOL),
                    b'o' => Node::Known(OBJECT),
                    b'i' => Node::Known(BIGINT),
                    b'a' => Node::Known(ANY),
                    b't' => match self.blocks[block as usize].decl {
                        Some(decl) => Node::Var(self.this_var(decl)),
                        None => Node::Known(DARK),
                    },
                    _ => Node::Known(DARK),
                }
            }
            b'|' | b'&' => {
                let union = at.next() == b'|';
                at.next();
                let list = Rc::from(self.read_list(block, at, b')'));
                if union { Node::Union(list) } else { Node::Both(list) }
            }
            b'[' => {
                at.next();
                let mut slots = Vec::new();
                while !at.done() && !at.eat(b']') {
                    let slot = if at.eat(b'-') {
                        Slot::Maybe
                    } else if at.eat(b'*') {
                        Slot::Many
                    } else {
                        Slot::One
                    };
                    slots.push((slot, self.read_node(block, at)));
                    at.eat(b',');
                }
                Node::Tuple(Rc::from(slots))
            }
            b'{' => Node::Object(self.read_object(block, at)),
            b'(' | b'<' => Node::Fn(self.read_sig(block, at, Wanted::Nothing)),
            b'\'' => {
                at.next();
                Node::New(self.read_sig(block, at, Wanted::Nothing))
            }
            b'@' => {
                at.next();
                Node::TypeOf(self.read_value(block, at))
            }
            b'^' => {
                at.next();
                Node::KeyOf(self.read_node(block, at))
            }
            b':' => {
                at.at += 2;
                let list = self.read_list(block, at, b')');
                match list[..] {
                    [of, by] => Node::At(of, by),
                    _ => Node::Known(DARK),
                }
            }
            b'?' => {
                at.at += 2;
                let left = self.read_node(block, at);
                at.eat(b',');
                let start = self.infers.len();
                let right = self.read_node(block, at);
                let infers = self.infers.split_off(start);
                at.eat(b',');
                let rest = self.read_list(block, at, b')');
                match rest[..] {
                    [yes, no] => Node::When(Rc::new(When { left, right, yes, no, infers })),
                    _ => Node::Known(DARK),
                }
            }
            b'+' => {
                at.at += 2;
                let number = at.number();
                let var = self.numbered(block, number);
                if at.eat(b':') {
                    let bound = self.read_node(block, at);
                    self.vars[var as usize].bound = Some(bound);
                }
                if !self.infers.contains(&var) {
                    self.infers.push(var);
                }
                Node::Var(var)
            }
            b'~' => {
                at.at += 3;
                let number = at.number();
                let var = self.numbered(block, number);
                at.eat(b',');
                let keys = self.read_node(block, at);
                at.eat(b',');
                let renamed = if at.none() { None } else { Some(self.read_node(block, at)) };
                at.eat(b',');
                let optional = match at.until(b',') {
                    "+" => Some(true),
                    "-" => Some(false),
                    _ => None,
                };
                let ty = self.read_node(block, at);
                at.eat(b')');
                self.vars[var as usize].bound = Some(keys);
                Node::Mapped(Rc::new(Mapped { var, keys, renamed, optional, ty }))
            }
            b'`' => {
                at.next();
                Node::Known(STRING)
            }
            _ => {
                let name = self.name(at.before(b"<;"));
                let given = if at.next() == b'<' { self.read_list(block, at, b'>') } else { Vec::new() };
                Node::Named(self.blocks[block as usize].file, name, Rc::from(given))
            }
        };
        self.put_node(node)
    }

    fn nth(at: &mut Cursor) -> Option<u32> {
        at.eat(b'#').then(|| at.number())
    }

    fn read_object(&mut self, block: BlockId, at: &mut Cursor) -> Rc<[Member]> {
        at.next();
        let file = self.blocks[block as usize].file;
        let mut members = Vec::new();
        while !at.done() && !at.eat(b'}') {
            let optional = at.eat(b'-');
            let mut name = self.name(at.until(b';'));
            if name == self.common.index {
                let key = self.read_node(block, at);
                if matches!(self.nodes[key as usize], Node::Known(NUMBER)) {
                    name = self.common.numbers;
                }
            }
            let what = if at.eat(b':') { What::Typed(self.read_node(block, at)) } else { What::Method(self.read_method(block, at)) };
            let def = Self::nth(at).filter(|_| file != GLOBAL).map(|nth| (file, name, nth));
            members.push(Member { name, optional, what, def });
            at.eat(b',');
        }
        Rc::from(members)
    }

    /// `<%n;:Bound=Default,..>`
    fn read_vars(&mut self, block: BlockId, at: &mut Cursor) -> Vec<Var> {
        let mut vars = Vec::new();
        if !at.eat(b'<') {
            return vars;
        }
        while !at.done() && !at.eat(b'>') {
            at.next();
            let number = at.number();
            let var = self.numbered(block, number);
            if at.eat(b':') {
                let bound = self.read_node(block, at);
                self.vars[var as usize].bound = Some(bound);
            }
            if at.eat(b'=') {
                let default = self.read_node(block, at);
                self.vars[var as usize].default = Some(default);
            }
            vars.push(var);
            at.eat(b',');
        }
        vars
    }

    fn read_sig(&mut self, block: BlockId, at: &mut Cursor, wanted: Wanted) -> SigId {
        let vars = self.read_vars(block, at);
        at.eat(b'(');
        let mut params = Vec::new();
        let mut open = false;
        while !at.done() && !at.eat(b')') {
            let (optional, rest) = (at.eat(b'-'), at.eat(b'*'));
            let ty = if at.none() { None } else { Some(self.read_node(block, at)) };
            let default = if at.eat(b'/') { Some(self.read_value(block, at)) } else { None };
            open |= ty.is_none();
            params.push(Param { optional, rest, ty, default });
            at.eat(b',');
        }
        let returns = match at.next() {
            b':' => Returns::Written(self.read_node(block, at)),
            b'\\' => {
                let asserts = at.eat(b'!');
                let nth = at.until(b';').parse().unwrap_or(-2);
                Returns::Tells(nth, asserts, if at.none() { None } else { Some(self.read_node(block, at)) })
            }
            b'>' => {
                let (asynchronous, generator) = (at.eat(b'a'), at.eat(b'g'));
                open = true;
                let mut tells = Vec::new();
                while at.eat(b'?') {
                    let place = at.number() as i32;
                    tells.push((place, self.read_value(block, at), self.read_value(block, at)));
                }
                Returns::Values { asynchronous, generator, values: self.read_values(block, at), tells }
            }
            _ => Returns::Dark,
        };
        let mut free: Vec<Var> = Vec::new();
        let nodes = params.iter().filter_map(|param| param.ty).chain(match returns {
            Returns::Written(ty) | Returns::Tells(_, _, Some(ty)) => Some(ty),
            _ => None,
        });
        for node in nodes.chain(vars.iter().flat_map(|var| [self.vars[*var as usize].bound, self.vars[*var as usize].default].into_iter().flatten())) {
            free.extend(self.free[node as usize].iter());
        }
        free.retain(|var| !vars.contains(var));
        let free = self.sorted(free);
        self.sigs.push(Rc::new(Sig { block, vars: Rc::from(vars), params, returns, wanted, free, open, method: false }));
        self.sigs.len() as SigId - 1
    }

    fn read_method(&mut self, block: BlockId, at: &mut Cursor) -> SigId {
        let sig = self.read_sig(block, at, Wanted::Nothing);
        if let Some(read) = Rc::get_mut(&mut self.sigs[sig as usize]) {
            read.method = true;
        }
        sig
    }

    fn read_values(&mut self, block: BlockId, at: &mut Cursor) -> Vec<ValueId> {
        let mut values = Vec::new();
        while !at.done() && !at.eat(b')') {
            values.push(self.read_value(block, at));
        }
        values
    }

    /// Values up to `)`, each with whether it is spread.
    fn read_spread(&mut self, block: BlockId, at: &mut Cursor) -> Vec<(bool, ValueId)> {
        let mut values = Vec::new();
        while !at.done() && !at.eat(b')') {
            values.push((at.eat(b'*'), self.read_value(block, at)));
        }
        values
    }

    fn read_value(&mut self, block: BlockId, at: &mut Cursor) -> ValueId {
        let value = match at.next() {
            b':' => Value::Typed(self.read_node(block, at)),
            b'N' => Value::Name(self.name(at.until(b';'))),
            b'L' => Value::Piece(at.number()),
            b'.' => {
                let name = self.name(at.until(b';'));
                Value::Prop(name, self.read_value(block, at))
            }
            b'[' => {
                let of = self.read_value(block, at);
                Value::Index(of, self.read_value(block, at))
            }
            b'n' => {
                let nth = at.number();
                Value::Nth(nth, self.read_value(block, at))
            }
            b'r' => {
                let names: Vec<Name> = at.until(b';').split(',').map(|name| self.name(name)).collect();
                Value::Without(Rc::from(names), self.read_value(block, at))
            }
            b'R' => {
                let nth = at.number();
                Value::From(nth, self.read_value(block, at))
            }
            how @ (b'(' | b'w') => {
                let callee = self.read_value(block, at);
                let types = if at.eat(b'<') { self.read_list(block, at, b'>') } else { Vec::new() };
                let given = if at.eat(b'A') { self.read_spread(block, at) } else { Vec::new() };
                at.eat(b')');
                Value::Call(Rc::new(Call { callee, new: how == b'w', types, given }))
            }
            b'{' => {
                let mut members = Vec::new();
                while !at.done() && !at.eat(b'}') {
                    let how = at.next();
                    let name = if how == b'*' { 0 } else { self.name(at.until(b';')) };
                    let nth = Self::nth(at);
                    members.push(Held { how, name, nth, value: self.read_value(block, at) });
                }
                Value::Object(Rc::from(members))
            }
            b'a' => Value::List(Rc::from(self.read_spread(block, at))),
            b'f' => {
                let wanted = self.read_wanted(block, at);
                let named = Self::nth(at).map(|nth| (self.name(at.until(b';')), nth));
                let sig = self.read_sig(block, at, wanted);
                self.named.extend(named.map(|named| (sig, named)));
                Value::Func(sig)
            }
            b'P' => {
                let of = at.number();
                Value::Param(of, at.number())
            }
            b'|' => Value::Either(Rc::from(self.read_values(block, at))),
            how @ (b'o' | b'y' | b'+') => {
                let one = self.read_value(block, at);
                let other = self.read_value(block, at);
                match how {
                    b'o' => Value::Or(one, other),
                    b'y' => Value::And(one, other),
                    _ => Value::Sum(one, other),
                }
            }
            b'!' => Value::Await(self.read_value(block, at)),
            b'c' => Value::Fixed(self.read_value(block, at)),
            b'e' => Value::Each(self.read_value(block, at)),
            b'K' => Value::Class(self.name(at.until(b';'))),
            b'$' => Value::This(self.name(at.until(b';'))),
            b'T' => Value::ThisOf(at.number()),
            how @ (b'S' | b's') => Value::Super(self.name(at.until(b';')), how == b's'),
            b'i' => Value::Module(self.name(at.until(b';'))),
            b'G' => {
                let mut guards = Vec::new();
                while !at.done() && !at.eat(b')') {
                    guards.push(self.read_guard(block, at));
                }
                Value::Checked(Rc::from(guards), self.read_value(block, at))
            }
            b'_' => Value::Unread,
            _ => {
                at.at = at.text.len();
                Value::Unread
            }
        };
        self.put_value(block, value)
    }

    fn read_guard(&mut self, block: BlockId, at: &mut Cursor) -> Guard {
        let kind = at.next();
        let holds = at.next() == b'+';
        let what = match kind {
            b'i' => Check::Instance(self.read_value(block, at)),
            b't' => Check::TypeOf(self.name(at.until(b';'))),
            b'c' => {
                let call = at.number();
                Check::Told(call, at.until(b';').parse().unwrap_or(-2))
            }
            b'=' => {
                let name = at.until(b';');
                let name = if name.is_empty() { None } else { Some(self.name(name)) };
                Check::Same(name, self.read_values(block, at))
            }
            b'h' => Check::Has(self.name(at.until(b';'))),
            b'b' => Check::True(self.name(at.until(b';'))),
            b'a' => Check::Given(self.read_value(block, at)),
            b'|' => {
                let mut lists = Vec::new();
                while !at.done() && !at.eat(b')') {
                    let mut list = Vec::new();
                    while !at.done() && !at.eat(b')') {
                        list.push(self.read_guard(block, at));
                    }
                    lists.push(list);
                }
                Check::Any(lists)
            }
            _ => {
                at.at = at.text.len();
                Check::Told(0, -2)
            }
        };
        Guard { holds, what }
    }

    fn read_wanted(&mut self, block: BlockId, at: &mut Cursor) -> Wanted {
        match at.next() {
            b'1' => {
                let call = at.number();
                Wanted::Argument(call, at.number())
            }
            b'2' => {
                let name = self.name(at.until(b';'));
                Wanted::Member(name, Rc::new(self.read_wanted(block, at)))
            }
            b'3' => {
                let nth = at.number();
                Wanted::Element(nth, Rc::new(self.read_wanted(block, at)))
            }
            b'4' => Wanted::ReturnOf(at.number()),
            b'5' => Wanted::Type(self.read_node(block, at)),
            b'6' => Wanted::Like(self.read_value(block, at)),
            b'7' => {
                let name = self.name(at.until(b';'));
                Wanted::Attribute(name, self.read_value(block, at))
            }
            _ => Wanted::Nothing,
        }
    }

    // --- declarations ---

    fn this_var(&self, decl: DeclId) -> Var {
        self.decls[decl as usize].this
    }

    /// What a file declares under a name. None when it declares nothing there.
    fn decl(&mut self, file: i64, name: Name) -> Read<Option<DeclId>> {
        if let Some(&known) = self.decl_at.get(&(file, name)) {
            return Ok(known);
        }
        let Some(text) = self.row(file, &self.text(name))? else {
            // `namespace x { export class C } export = x`: the file exports C too.
            let space = if file == GLOBAL || name == self.common.default { None } else { self.exported(file, self.common.default)? };
            let mut found = None;
            if let Some(space) = space.filter(|_| !self.text(name).contains(['.', '~', ' '])) {
                let full = format!("{}.{}", self.text(space), self.text(name));
                let full = self.name(&full);
                found = self.decl(file, full)?;
            }
            self.decl_at.insert((file, name), found);
            return Ok(found);
        };
        let id = self.decls.len() as DeclId;
        self.vars.push(VarInfo { home: Some(Home::Decl(id)), bound: None, default: None, this_of: Some(id) });
        self.decls.push(Decl { file, name, this: self.vars.len() as Var - 1, parts: Rc::from([]) });
        self.decl_at.insert((file, name), Some(id));
        let mut parts = Vec::new();
        let mut start = 0;
        for part in text.split('\r') {
            parts.push(self.part(id, &text, start, part));
            start += part.len() as u32 + 1;
        }
        self.decls[id as usize].parts = Rc::from(parts);
        Ok(Some(id))
    }

    fn part(&mut self, decl: DeclId, text: &Rc<str>, start: u32, part: &str) -> Part {
        let file = self.decls[decl as usize].file;
        let head = part.find('\n').unwrap_or(part.len()) as u32;
        let block = self.block(file, Some(decl), text, (start, start + head), &[]);
        let first = self.blocks[block as usize].pieces[0];
        let mut at = Cursor { text: &text[first.0 as usize..first.1 as usize], at: 1 };
        let kind = part.as_bytes().first().copied().unwrap_or(b'N');
        let mut vars = Vec::new();
        if matches!(kind, b'C' | b'I' | b'A') {
            vars = self.read_vars(block, &mut at);
            for &var in &vars {
                self.vars[var as usize].home = Some(Home::Decl(decl));
            }
        }
        let vars: Rc<[Var]> = Rc::from(vars);
        let mut nth = None;
        let kind = match kind {
            b'C' => {
                nth = Self::nth(&mut at);
                let base = match at.peek() {
                    b'^' => {
                        at.next();
                        Base::Type(self.read_node(block, &mut at))
                    }
                    b'=' => {
                        at.next();
                        Base::Value(self.read_value(block, &mut at))
                    }
                    _ => Base::None,
                };
                let mut faces = Vec::new();
                while at.eat(b'|') {
                    faces.push(self.read_node(block, &mut at));
                }
                let (mut lines, mut order): (HashMap<(bool, Name), Vec<usize>>, Vec<(bool, Name)>) = Default::default();
                let mut from = head as usize + 1;
                while from < part.len() {
                    let to = part[from..].find('\n').map_or(part.len(), |len| from + len);
                    let mut line = Cursor { text: &part[from..to], at: 0 };
                    let fixed = line.next() == b':';
                    line.eat(b'-');
                    let key = (fixed, self.name(line.until(b';')));
                    self.lines.push(Line { text: text.clone(), at: (start + from as u32, start + to as u32), decl, vars: vars.clone(), read: None });
                    let known = lines.entry(key).or_default();
                    if known.is_empty() {
                        order.push(key);
                    }
                    known.push(self.lines.len() - 1);
                    from = to + 1;
                }
                Kind::Class { base, faces, lines, order }
            }
            b'I' => {
                let mut faces = Vec::new();
                while at.eat(b'^') {
                    faces.push(self.read_node(block, &mut at));
                }
                let body = if at.peek() == b'{' { self.read_object(block, &mut at) } else { Rc::from([]) };
                Kind::Interface { faces, body }
            }
            b'A' => {
                at.eat(b'=');
                Kind::Alias(self.read_node(block, &mut at))
            }
            b'E' => Kind::Enum(
                at.text[1..]
                    .split_terminator(';')
                    .map(|name| match name.split_once('#') {
                        // The property asked for (`Rules::asked`): its place among the declarations of that name.
                        Some((name, place)) => {
                            nth = place.parse().ok();
                            self.name(name)
                        }
                        None => self.name(name),
                    })
                    .collect(),
            ),
            b'F' => {
                let sig = (!at.done() && at.peek() != b'#').then(|| self.read_sig(block, &mut at, Wanted::Nothing));
                nth = Self::nth(&mut at);
                Kind::Function(sig)
            }
            b'V' => {
                let (mut ty, mut value) = (None, None);
                if at.next() == b':' {
                    ty = Some(self.read_node(block, &mut at));
                } else {
                    value = Some(self.read_value(block, &mut at));
                }
                let made = at.eat(b'=').then(|| self.read_value(block, &mut at));
                nth = Self::nth(&mut at);
                Kind::Variable { ty, value, made }
            }
            _ => Kind::Space,
        };
        Part { kind, vars, nth }
    }

    /// A member of a class.
    fn line(&mut self, line: usize) -> Member {
        if let Some(read) = &self.lines[line].read {
            return read.clone();
        }
        let Line { text, at, decl, vars, .. } = &self.lines[line];
        let (text, at, decl, vars) = (text.clone(), *at, *decl, vars.clone());
        let block = self.block(self.decls[decl as usize].file, Some(decl), &text, at, &vars);
        let first = self.blocks[block as usize].pieces[0];
        let mut at = Cursor { text: &text[first.0 as usize..first.1 as usize], at: 1 };
        let optional = at.eat(b'-');
        let name = self.name(at.until(b';'));
        let what = match at.peek() {
            b':' => {
                at.next();
                What::Typed(self.read_node(block, &mut at))
            }
            b'=' => {
                at.next();
                What::Value(self.read_value(block, &mut at))
            }
            b'&' => {
                at.next();
                What::Get(self.read_sig(block, &mut at, Wanted::Nothing))
            }
            b'(' | b'<' => What::Method(self.read_method(block, &mut at)),
            _ => What::Body,
        };
        let file = self.decls[decl as usize].file;
        let def = Self::nth(&mut at).filter(|_| file != GLOBAL).map(|nth| (file, name, nth));
        let member = Member { name, optional, what, def };
        self.lines[line].read = Some(member.clone());
        member
    }

    /// The type parameters of a class, interface or alias.
    fn own_vars(&self, decl: DeclId) -> Rc<[Var]> {
        self.decls[decl as usize].parts.iter().find(|part| !part.vars.is_empty()).map_or_else(|| self.empty.clone(), |part| part.vars.clone())
    }

    fn is_type(&self, decl: DeclId) -> bool {
        self.decls[decl as usize].parts.iter().any(|part| matches!(part.kind, Kind::Class { .. } | Kind::Interface { .. } | Kind::Alias(_) | Kind::Enum(_)))
    }

    fn is_value(&self, decl: DeclId) -> bool {
        self.decls[decl as usize].parts.iter().any(|part| !matches!(part.kind, Kind::Interface { .. } | Kind::Alias(_)))
    }

    // --- names ---

    fn import(&mut self, file: i64, local: Name) -> Read<Option<Import>> {
        if let Some(&known) = self.imports.get(&(file, local)) {
            return Ok(known);
        }
        let text = self.text(local);
        let row: Option<(String, Option<i64>, Option<i64>, Option<String>, Option<String>)> = self
            .db
            .prepare_cached("SELECT name, target, def_file, def_name, CASE WHEN target IS NULL AND other IS NULL THEN spec END FROM import WHERE file = ?1 AND local = ?2 ORDER BY def_file IS NULL, spec, name LIMIT 1")?
            .query_row(params![file, &*text], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
            .optional()?;
        // A few packages have types of their own in `LIBRARY`.
        let listed = row.as_ref().and_then(|(name, _, _, _, spec)| Some(format!("{}${name}", spec.as_ref()?))).filter(|name| library().contains_key(name));
        let found = row.map(|(name, target, def_file, def_name, spec)| Import {
            def: def_file.zip(def_name).or(listed.as_ref().map(|name| (GLOBAL, name.clone()))).map(|(file, name)| (file, self.name(&name))),
            whole: target.filter(|_| name == "*"),
            // A path that leads nowhere may be to a file here, by an alias no config file writes.
            away: def_file.is_none() && listed.is_none() && spec.is_some_and(|spec| spec.starts_with(|first: char| first.is_ascii_alphanumeric() || first == '@') && !spec.starts_with("@/")),
        });
        self.imports.insert((file, local), found);
        Ok(found)
    }

    /// The name a file declares what it exports under `name` by.
    fn exported(&mut self, file: i64, name: Name) -> Read<Option<Name>> {
        if let Some(&known) = self.exports.get(&(file, name)) {
            return Ok(known);
        }
        let text = self.text(name);
        let local: Option<String> =
            self.db.prepare_cached("SELECT local FROM export WHERE file = ?1 AND name = ?2 AND from_name IS NULL AND local IS NOT NULL ORDER BY local LIMIT 1")?.query_row(params![file, &*text], |row| row.get(0)).optional()?;
        let local = local.map(|local| self.name(&local));
        self.exports.insert((file, name), local);
        Ok(local)
    }

    /// What `text` (maybe dotted) means where `file` writes it, as a type or as a value.
    fn thing(&mut self, file: i64, text: Name, as_type: bool) -> Read<Option<Thing>> {
        if let Some(&known) = self.things.get(&(file, text, as_type)) {
            return Ok(known);
        }
        let mut found = self.thing_read(file, text, as_type)?;
        if found.is_none() && file != GLOBAL && !self.away(file, text)? {
            found = self.declared(GLOBAL, text, as_type)?;
        }
        self.things.insert((file, text, as_type), found);
        Ok(found)
    }

    /// What a name the repository does not declare is: from outside when it is imported from a package, or a name every file has from outside.
    fn outside(&mut self, file: i64, text: Name) -> Read<Ty> {
        let whole = self.text(text);
        let first = self.name(whole.split('.').next().unwrap_or(""));
        if file == GLOBAL || self.decl(file, first)?.is_some() {
            return Ok(DARK);
        }
        // Another name may be one a script of the repository gives every file.
        Ok(match self.import(file, first)? {
            Some(import) if import.away => AWAY,
            None if self.outside.contains(&*self.text(first)) => AWAY,
            _ => DARK,
        })
    }

    /// Whether a file's name (or the first of dotted ones) comes from outside the repository, or is its own.
    fn away(&mut self, file: i64, text: Name) -> Read<bool> {
        let text = self.text(text);
        let first = self.name(text.split('.').next().unwrap_or(""));
        Ok(self.import(file, first)?.is_some())
    }

    /// A name `file` itself declares: `Foo`, `NS.f`, or a member of an enum.
    fn declared(&mut self, file: i64, text: Name, as_type: bool) -> Read<Option<Thing>> {
        if let Some(decl) = self.decl(file, text)?
            && (if as_type { self.is_type(decl) } else { self.is_value(decl) })
        {
            return Ok(Some(Thing::Decl(decl)));
        }
        let whole = self.text(text);
        if let Some((of, member)) = whole.rsplit_once('.') {
            let (of, member) = (self.name(of), self.name(member));
            if let Some(decl) = self.decl(file, of)?
                && self.decls[decl as usize].parts.iter().any(|part| matches!(&part.kind, Kind::Enum(names) if names.contains(&member)))
            {
                return Ok(Some(Thing::Case(decl, member)));
            }
        }
        Ok(None)
    }

    fn thing_read(&mut self, file: i64, text: Name, as_type: bool) -> Read<Option<Thing>> {
        if let Some(found) = self.declared(file, text, as_type)? {
            return Ok(Some(found));
        }
        if file == GLOBAL {
            return Ok(None);
        }
        let whole = self.text(text);
        let mut parts = whole.split('.');
        let first = self.name(parts.next().unwrap_or(""));
        let Some(import) = self.import(file, first)? else { return Ok(None) };
        let mut rest: Vec<&str> = parts.collect();
        let def = match (import.def, import.whole) {
            (_, Some(module)) => {
                if rest.is_empty() {
                    return Ok(Some(Thing::Whole(module)));
                }
                // The file has a row for each member it reads of a whole module.
                let member = self.name(&format!("{}.{}", self.text(first), rest.remove(0)));
                self.import(file, member)?.and_then(|import| import.def)
            }
            (def, None) => def,
        };
        let Some((file, name)) = def else { return Ok(None) };
        let Some(local) = (if file == GLOBAL { Some(name) } else { self.exported(file, name)? }) else { return Ok(None) };
        let full = if rest.is_empty() { local } else { self.name(&format!("{}.{}", self.text(local), rest.join("."))) };
        self.declared(file, full, as_type)
    }

    // --- types ---

    /// The number of a type.
    fn ty(&mut self, of: Type) -> Ty {
        if let Some(&known) = self.type_at.get(&of) {
            return known;
        }
        let facts = self.measure(&of);
        if facts.depth > DEEPEST {
            return DARK;
        }
        self.types.push(of.clone());
        self.facts.push(facts);
        self.type_at.insert(of, self.types.len() as Ty - 1);
        self.types.len() as Ty - 1
    }

    fn measure(&self, of: &Type) -> Facts {
        let (mut depth, mut vars, mut blocks): (u8, Vec<Var>, Vec<BlockId>) = (0, Vec::new(), Vec::new());
        let mut one: Option<&Facts> = None;
        {
            let mut add = |of: Ty| {
                let facts = &self.facts[of as usize];
                depth = depth.max(facts.depth);
                vars.extend(facts.vars.iter());
                blocks.extend(facts.blocks.iter());
                one = Some(facts);
            };
            let mut env = |env: Env| self.envs[env as usize].iter().for_each(|(_, ty)| add(*ty));
            match of {
                Type::Written(_, own) | Type::Shape(_, own) | Type::Mapped(_, own) | Type::Fn(_, own) | Type::New(_, own) | Type::Made(_, own) => env(*own),
                Type::Alias(_, args) | Type::Instance(_, args) | Type::Union(args) | Type::Both(args) | Type::Lent(args) => args.iter().for_each(|of| add(*of)),
                Type::Keys(of) | Type::Awaited(of) | Type::Rest(of, _) => add(*of),
                Type::At(of, by) => {
                    add(*of);
                    add(*by);
                }
                Type::Tuple(slots) | Type::Listed(slots) => slots.iter().for_each(|(_, of)| add(*of)),
                _ => {}
            }
        }
        let bound = |env: Env, var: &Var| self.envs[env as usize].iter().any(|(of, _)| of == var);
        let nested = match of {
            Type::Var(var) => {
                vars.push(*var);
                false
            }
            Type::Written(node, own) | Type::Shape(node, own) | Type::Mapped(node, own) => {
                vars.extend(self.free[*node as usize].iter().filter(|var| !bound(*own, var)));
                true
            }
            Type::Fn(sigs, own) | Type::New(sigs, own) => {
                for sig in sigs.iter() {
                    let sig = &self.sigs[*sig as usize];
                    vars.extend(sig.free.iter().filter(|var| !bound(*own, var)));
                    if sig.open {
                        blocks.push(sig.block);
                    }
                }
                true
            }
            Type::Made(value, _) => {
                blocks.push(self.value_block[*value as usize]);
                true
            }
            Type::Alias(..) | Type::Instance(..) | Type::Lent(_) | Type::Keys(_) | Type::Awaited(_) | Type::Rest(..) | Type::At(..) | Type::Tuple(_) | Type::Listed(_) => true,
            _ => false,
        };
        let blocks = if blocks.is_empty() {
            self.empty.clone()
        } else {
            blocks.sort_unstable();
            blocks.dedup();
            Rc::from(blocks)
        };
        Facts { depth: depth + u8::from(nested), vars: self.sorted(vars), blocks }
    }

    fn env(&mut self, mut pairs: Vec<(Var, Ty)>) -> Env {
        if pairs.is_empty() {
            return 0;
        }
        pairs.sort_by_key(|(var, _)| *var);
        pairs.dedup_by_key(|(var, _)| *var);
        pairs.retain(|&(var, ty)| self.types[ty as usize] != Type::Var(var));
        let pairs: Rc<[(Var, Ty)]> = Rc::from(pairs);
        if let Some(&known) = self.env_at.get(&pairs) {
            return known;
        }
        self.envs.push(pairs.clone());
        self.env_at.insert(pairs, self.envs.len() as Env - 1);
        self.envs.len() as Env - 1
    }

    fn value_of(&self, env: Env, var: Var) -> Option<Ty> {
        let pairs = &self.envs[env as usize];
        pairs.binary_search_by_key(&var, |(var, _)| *var).ok().map(|at| pairs[at].1)
    }

    /// Whether a text of the block may name a type parameter.
    fn reaches(&self, block: BlockId, var: Var) -> bool {
        match self.vars[var as usize].home {
            Some(Home::Block(home)) => home == block,
            Some(Home::Decl(decl)) => self.blocks[block as usize].decl == Some(decl),
            None => false,
        }
    }

    fn touches(&self, of: Ty, env: Env) -> bool {
        let facts = &self.facts[of as usize];
        if facts.vars.is_empty() && facts.blocks.is_empty() {
            return false;
        }
        self.envs[env as usize].iter().any(|(var, _)| facts.vars.binary_search(var).is_ok() || facts.blocks.iter().any(|block| self.reaches(*block, *var)))
    }

    fn mentions(&self, of: Ty, var: Var) -> bool {
        let facts = &self.facts[of as usize];
        facts.vars.binary_search(&var).is_ok() || facts.blocks.iter().any(|block| self.reaches(*block, var))
    }

    /// `own` with its values and what it leaves free replaced by `env`.
    fn composed(&mut self, own: Env, env: Env, free: &[Var], blocks: &[BlockId]) -> Env {
        let mut pairs: Vec<(Var, Ty)> = Vec::new();
        for (var, ty) in self.envs[own as usize].clone().iter() {
            pairs.push((*var, self.replace(*ty, env)));
        }
        for &(var, ty) in self.envs[env as usize].clone().iter() {
            if self.value_of(own, var).is_none() && (free.contains(&var) || blocks.iter().any(|block| self.reaches(*block, var))) {
                pairs.push((var, ty));
            }
        }
        self.env(pairs)
    }

    /// A type with type parameters replaced.
    fn replace(&mut self, of: Ty, env: Env) -> Ty {
        if env == 0 || !self.touches(of, env) {
            return of;
        }
        if let Some(&known) = self.replaced.get(&(of, env)) {
            return known;
        }
        let made = match self.types[of as usize].clone() {
            Type::Var(var) => self.value_of(env, var).unwrap_or(of),
            Type::Written(node, own) => {
                let own = self.composed(own, env, &self.free[node as usize].clone(), &[]);
                self.close(node, own)
            }
            Type::Shape(node, own) => {
                let own = self.composed(own, env, &self.free[node as usize].clone(), &[]);
                self.ty(Type::Shape(node, own))
            }
            Type::Mapped(node, own) => {
                // Over a list it becomes a list: look at it again.
                let own = self.composed(own, env, &self.free[node as usize].clone(), &[]);
                self.ty(Type::Written(node, own))
            }
            Type::Fn(sigs, own) => {
                let own = self.composed_sigs(&sigs, own, env);
                self.ty(Type::Fn(sigs, own))
            }
            Type::New(sigs, own) => {
                let own = self.composed_sigs(&sigs, own, env);
                self.ty(Type::New(sigs, own))
            }
            Type::Made(value, own) => {
                let own = self.composed(own, env, &[], &[self.value_block[value as usize]]);
                self.ty(Type::Made(value, own))
            }
            Type::Alias(decl, args) => {
                let args = args.iter().map(|arg| self.replace(*arg, env)).collect();
                self.ty(Type::Alias(decl, args))
            }
            Type::Instance(decl, args) => {
                let args = args.iter().map(|arg| self.replace(*arg, env)).collect();
                self.ty(Type::Instance(decl, args))
            }
            Type::Union(list) => {
                let list = list.iter().map(|one| self.replace(*one, env)).collect();
                self.unite(list)
            }
            Type::Both(list) => {
                let list = list.iter().map(|one| self.replace(*one, env)).collect();
                self.ty(Type::Both(list))
            }
            Type::Lent(given) => {
                let given = given.iter().map(|one| self.replace(*one, env)).collect();
                self.lent(given)
            }
            Type::Tuple(slots) => {
                let slots = slots.iter().map(|(slot, one)| (*slot, self.replace(*one, env))).collect();
                self.ty(Type::Tuple(slots))
            }
            Type::Listed(slots) => {
                let slots = slots.iter().map(|(slot, one)| (*slot, self.replace(*one, env))).collect();
                self.ty(Type::Listed(slots))
            }
            Type::Keys(one) => {
                let one = self.replace(one, env);
                self.ty(Type::Keys(one))
            }
            Type::Awaited(one) => {
                let one = self.replace(one, env);
                self.ty(Type::Awaited(one))
            }
            Type::At(one, by) => {
                let (one, by) = (self.replace(one, env), self.replace(by, env));
                self.ty(Type::At(one, by))
            }
            Type::Rest(one, names) => {
                let one = self.replace(one, env);
                self.ty(Type::Rest(one, names))
            }
            _ => of,
        };
        self.replaced.insert((of, env), made);
        made
    }

    fn composed_sigs(&mut self, sigs: &[SigId], own: Env, env: Env) -> Env {
        let (mut free, mut blocks) = (Vec::new(), Vec::new());
        for &sig in sigs {
            let sig = &self.sigs[sig as usize];
            free.extend(sig.free.iter().copied());
            if sig.open {
                blocks.push(sig.block);
            }
        }
        self.composed(own, env, &free, &blocks)
    }

    /// One of these. It is flat only after `shown`.
    fn unite(&mut self, list: Vec<Ty>) -> Ty {
        let mut out: Vec<Ty> = Vec::with_capacity(list.len());
        for one in list {
            match &self.types[one as usize] {
                Type::Any => return ANY,
                Type::Never => {}
                Type::Union(more) => {
                    for more in more.iter() {
                        if !out.contains(more) {
                            out.push(*more);
                        }
                    }
                }
                _ if out.contains(&one) => {}
                _ => out.push(one),
            }
        }
        match out[..] {
            [] => NEVER,
            [one] => one,
            _ if out.len() > WIDEST => DARK,
            _ => self.ty(Type::Union(Rc::from(out))),
        }
    }

    /// The type a node writes, without looking into it. Names it cannot find are not known.
    fn close(&mut self, node: NodeId, env: Env) -> Ty {
        match self.closed(node, env) {
            Ok(ty) => ty,
            // A name is found by reading rows. An error of the database comes back from the next one.
            Err(_) => DARK,
        }
    }

    fn closed(&mut self, node: NodeId, env: Env) -> Read<Ty> {
        Ok(match self.nodes[node as usize].clone() {
            Node::Known(ty) => ty,
            Node::Var(var) => match self.value_of(env, var) {
                Some(ty) => ty,
                None => self.ty(Type::Var(var)),
            },
            Node::Named(file, name, given) => match self.thing(file, name, true)? {
                Some(Thing::Decl(decl)) => {
                    let args: Vec<Ty> = given.iter().map(|one| self.closed(*one, env)).collect::<Read<_>>()?;
                    self.applied(decl, args)
                }
                Some(Thing::Case(decl, name)) => self.ty(Type::Case(decl, name)),
                _ => {
                    let away = self.outside(file, name)?;
                    if away == AWAY && !given.is_empty() {
                        let given = given.iter().map(|one| self.closed(*one, env)).collect::<Read<Vec<Ty>>>()?;
                        self.lent(given)
                    } else {
                        away
                    }
                }
            },
            Node::KeyOf(of) => {
                let of = self.closed(of, env)?;
                self.ty(Type::Keys(of))
            }
            Node::At(of, by) => {
                let (of, by) = (self.closed(of, env)?, self.closed(by, env)?);
                self.ty(Type::At(of, by))
            }
            Node::Fn(sig) => {
                let own = self.kept_in(env, &self.sigs[sig as usize].free.clone());
                self.ty(Type::Fn(Rc::from([sig]), own))
            }
            Node::New(sig) => {
                let own = self.kept_in(env, &self.sigs[sig as usize].free.clone());
                self.ty(Type::New(Rc::from([sig]), own))
            }
            Node::Object(_) => {
                let own = self.kept_in(env, &self.free[node as usize].clone());
                self.ty(Type::Shape(node, own))
            }
            _ => {
                let own = self.kept_in(env, &self.free[node as usize].clone());
                self.ty(Type::Written(node, own))
            }
        })
    }

    /// The part of an environment a text needs.
    fn kept_in(&mut self, env: Env, free: &[Var]) -> Env {
        if env == 0 || free.is_empty() {
            return 0;
        }
        let pairs: Vec<(Var, Ty)> = self.envs[env as usize].iter().filter(|(var, _)| free.binary_search(var).is_ok()).copied().collect();
        self.env(pairs)
    }

    /// A declared type with type arguments. Those not given are the defaults, or anything.
    fn applied(&mut self, decl: DeclId, mut args: Vec<Ty>) -> Ty {
        let vars = self.own_vars(decl);
        args.truncate(vars.len());
        while args.len() < vars.len() {
            let given = match self.vars[vars[args.len()] as usize].default {
                Some(default) => {
                    let env = self.env(vars.iter().copied().zip(args.iter().copied()).collect());
                    match self.nodes[default as usize] {
                        Node::Known(ty) => ty,
                        Node::Var(var) => self.value_of(env, var).unwrap_or(ANY),
                        _ => {
                            let own = self.kept_in(env, &self.free[default as usize].clone());
                            self.ty(Type::Written(default, own))
                        }
                    }
                }
                None => ANY,
            };
            args.push(given);
        }
        let (mut alias, mut is_enum) = (false, false);
        for part in self.decls[decl as usize].parts.iter() {
            alias |= matches!(part.kind, Kind::Alias(_));
            is_enum |= matches!(part.kind, Kind::Enum(_));
        }
        if is_enum {
            return self.ty(Type::Enum(decl));
        }
        if alias && self.decls[decl as usize].file == GLOBAL && &*self.text(self.decls[decl as usize].name) == "Awaited" {
            return self.ty(Type::Awaited(args[0]));
        }
        let args = Rc::from(args);
        self.ty(if alias { Type::Alias(decl, args) } else { Type::Instance(decl, args) })
    }

    /// A type of the standard library.
    fn global(&mut self, name: &str, args: Vec<Ty>) -> Read<Ty> {
        let name = self.name(name);
        Ok(match self.decl(GLOBAL, name)? {
            Some(decl) => self.applied(decl, args),
            None => DARK,
        })
    }

    fn is_global(&self, decl: DeclId, name: &str) -> bool {
        let decl = &self.decls[decl as usize];
        decl.file == GLOBAL && &*self.names[decl.name as usize] == name
    }

    // --- steps ---

    /// Runs a step once and keeps what it gives. A step that waits for itself gives `dark`, and so do all steps between.
    /// What values share counts as one for each that uses it, whether it is known already or not: chains of them would double their cost at each link.
    fn keep<T: Given>(&mut self, key: Key, work: impl FnOnce(&mut Self) -> Read<T>) -> Read<T> {
        let shared = matches!(key, Key::Piece(..) | Key::Tells(..));
        match self.kept.get(&key) {
            Some(Kept::Done(answer, cost, height)) => {
                let answer = T::open(answer);
                self.cost = self.cost.saturating_add(*cost);
                self.height = self.height.max(self.depth + height);
                return if self.cost > COSTLIEST || self.height > HIGHEST { Err(Stop::Deep) } else { Ok(answer) };
            }
            Some(Kept::Busy(at)) => {
                self.head = *at;
                return Err(Stop::Cycle);
            }
            None => {}
        }
        if self.depth >= HIGHEST || self.cost >= COSTLIEST {
            return Err(Stop::Deep);
        }
        let at = self.depth;
        self.kept.insert(key.clone(), Kept::Busy(at));
        let (cost, height) = (self.cost, self.height);
        if shared {
            self.cost = 0;
        }
        // Counted on from what the steps around cost, so that `COSTLIEST` ends the question. The step's own is the difference.
        self.depth += 1;
        self.height = self.depth;
        let given = work(self);
        self.depth = at;
        let (own_cost, own_height) = (if shared { 1 } else { self.cost - cost + 1 }, self.height - at);
        self.cost = cost.saturating_add(own_cost);
        self.height = self.height.max(height);
        match given {
            Ok(given) => {
                self.kept.insert(key, Kept::Done(given.wrap(), own_cost, own_height));
                Ok(given)
            }
            Err(Stop::Cycle) => {
                self.kept.insert(key, Kept::Done(T::dark().wrap(), 1, 1));
                if self.head == at {
                    (self.cost, self.height) = (cost.saturating_add(1), height.max(at + 1));
                    Ok(T::dark())
                } else {
                    Err(Stop::Cycle)
                }
            }
            Err(stop) => {
                self.kept.remove(&key);
                Err(stop)
            }
        }
    }

    /// A type looked into: an alias opened, a condition decided, a union made flat.
    fn shown(&mut self, of: Ty) -> Read<Ty> {
        match self.types[of as usize] {
            Type::Written(..) | Type::Alias(..) | Type::Union(_) | Type::Both(_) | Type::Keys(_) | Type::At(..) | Type::Awaited(_) => self.keep(Key::Shown(of), |rules| rules.show(of)),
            _ => Ok(of),
        }
    }

    fn show(&mut self, of: Ty) -> Read<Ty> {
        match self.types[of as usize].clone() {
            Type::Written(node, env) => self.expand(node, env),
            Type::Alias(decl, args) => {
                let body = self.opened(decl, &args)?;
                self.shown(body)
            }
            Type::Union(list) => {
                let mut out: Vec<Ty> = Vec::new();
                for one in list.iter() {
                    let one = self.shown(*one)?;
                    match self.types[one as usize].clone() {
                        Type::Any => return Ok(ANY),
                        Type::Never => {}
                        Type::Union(more) => more.iter().for_each(|more| if !out.contains(more) { out.push(*more) }),
                        _ if out.contains(&one) => {}
                        _ => out.push(one),
                    }
                }
                Ok(match out[..] {
                    [] => NEVER,
                    [one] => one,
                    _ if out.len() > WIDEST => DARK,
                    _ => self.ty(Type::Union(Rc::from(out))),
                })
            }
            Type::Both(list) => self.both(&list),
            Type::Keys(of) => self.keys(of),
            Type::At(of, by) => self.at(of, by),
            Type::Awaited(of) => self.awaited(of),
            _ => Ok(of),
        }
    }

    /// What an alias stands for.
    fn opened(&mut self, decl: DeclId, args: &[Ty]) -> Read<Ty> {
        let decl = &self.decls[decl as usize];
        let Some((node, vars)) = decl.parts.iter().find_map(|part| if let Kind::Alias(of) = part.kind { Some((of, part.vars.clone())) } else { None }) else { return Ok(DARK) };
        let env = self.env(vars.iter().copied().zip(args.iter().copied()).collect());
        self.closed(node, env)
    }

    fn expand(&mut self, node: NodeId, env: Env) -> Read<Ty> {
        match self.nodes[node as usize].clone() {
            Node::Union(list) => {
                let list = list.iter().map(|one| self.closed(*one, env)).collect::<Read<Vec<Ty>>>()?;
                let whole = self.unite(list);
                self.shown(whole)
            }
            Node::Both(list) => {
                let list = list.iter().map(|one| self.closed(*one, env)).collect::<Read<Vec<Ty>>>()?;
                self.both(&list)
            }
            Node::Tuple(slots) => {
                let mut out: Vec<(Slot, Ty)> = Vec::new();
                for (slot, one) in slots.iter() {
                    let one = self.closed(*one, env)?;
                    if *slot == Slot::Many {
                        self.spread(one, &mut out)?;
                    } else {
                        out.push((*slot, one));
                    }
                }
                Ok(if out.len() > WIDEST { DARK } else { self.ty(Type::Tuple(Rc::from(out))) })
            }
            Node::TypeOf(value) => {
                let ty = self.value(value)?;
                let ty = self.replace(ty, env);
                self.shown(ty)
            }
            Node::When(when) => self.when(&when, env),
            Node::Mapped(mapped) => self.mapped(node, &mapped, env),
            _ => {
                let ty = self.closed(node, env)?;
                self.shown(ty)
            }
        }
    }

    /// The items a spread list adds to a tuple.
    fn spread(&mut self, of: Ty, out: &mut Vec<(Slot, Ty)>) -> Read<()> {
        let shown = self.shown(of)?;
        match self.types[shown as usize].clone() {
            Type::Tuple(slots) | Type::Listed(slots) => out.extend(slots.iter().copied()),
            // Each stands for any number of T.
            Type::Var(_) => out.push((Slot::Many, self.ty(Type::At(shown, NUMBER)))),
            _ => {
                let each = self.each(shown)?;
                out.push((Slot::Many, each));
            }
        }
        Ok(())
    }

    /// An intersection.
    fn both(&mut self, list: &[Ty]) -> Read<Ty> {
        let mut out: Vec<Ty> = Vec::new();
        for (at, one) in list.iter().enumerate() {
            let one = self.shown(*one)?;
            match self.types[one as usize].clone() {
                Type::Never => return Ok(NEVER),
                Type::Any => return Ok(ANY),
                Type::Unknown => {}
                Type::Both(more) => more.iter().for_each(|more| if !out.contains(more) { out.push(*more) }),
                Type::Union(of) => {
                    // (A | B) & C is (A & C) | (B & C).
                    if of.len() * list.len() > WIDEST {
                        return Ok(DARK);
                    }
                    let rest: Vec<Ty> = out.iter().copied().chain(list[at + 1..].iter().copied()).collect();
                    let mut each = Vec::new();
                    for one in of.iter() {
                        let one: Vec<Ty> = [*one].into_iter().chain(rest.iter().copied()).collect();
                        each.push(self.both(&one)?);
                    }
                    let whole = self.unite(each);
                    return self.shown(whole);
                }
                _ if out.contains(&one) => {}
                _ => out.push(one),
            }
        }
        // Null and undefined are nothing else.
        if out.len() > 1 && out.contains(&UNDEFINED) {
            return Ok(NEVER);
        }
        // `string & {}` is string.
        if out.len() > 1 {
            let simple = out.iter().any(|one| self.is_simple(*one));
            if simple {
                out.retain(|one| !matches!(&self.types[*one as usize], Type::Shape(node, _) if matches!(&self.nodes[*node as usize], Node::Object(members) if members.is_empty())));
            }
        }
        Ok(match out[..] {
            [] => UNKNOWN,
            [one] => one,
            _ => self.ty(Type::Both(Rc::from(out))),
        })
    }

    /// Of a primitive type.
    fn is_simple(&self, of: Ty) -> bool {
        matches!(
            self.types[of as usize],
            Type::String | Type::Number | Type::Boolean | Type::Symbol | Type::BigInt | Type::True | Type::False | Type::Text(_) | Type::Digits(_) | Type::Undefined | Type::Enum(_) | Type::Case(..)
        )
    }

    /// keyof
    fn keys(&mut self, of: Ty) -> Read<Ty> {
        let shown = self.shown(of)?;
        match self.types[shown as usize] {
            Type::Any | Type::Never => return Ok(STRING),
            Type::Dark | Type::Away | Type::Lent(_) => return Ok(DARK),
            Type::Unknown => return Ok(NEVER),
            Type::Var(_) => return Ok(self.ty(Type::Keys(shown))),
            Type::Tuple(_) | Type::Listed(_) => return Ok(NUMBER),
            _ => {}
        }
        let Some(names) = self.names_of(shown)? else { return Ok(DARK) };
        let mut list: Vec<Ty> = Vec::new();
        for name in names.iter() {
            list.push(if *name == self.common.index {
                STRING
            } else if *name == self.common.numbers {
                NUMBER
            } else {
                self.ty(if self.is_number(*name) { Type::Digits(*name) } else { Type::Text(*name) })
            });
        }
        if list.len() > WIDEST {
            return Ok(DARK);
        }
        let whole = self.unite(list);
        self.shown(whole)
    }

    /// T[K]
    fn at(&mut self, of: Ty, by: Ty) -> Read<Ty> {
        let key = self.shown(by)?;
        match self.types[key as usize].clone() {
            Type::Text(name) | Type::Digits(name) => {
                let found = self.find(of, name)?;
                match found.there {
                    Some(true) => self.shown(found.ty),
                    _ if self.is_open(of)? => Ok(self.ty(Type::At(of, key))),
                    Some(false) if matches!(self.types[key as usize], Type::Digits(_)) => self.item(of),
                    _ => Ok(DARK),
                }
            }
            Type::Union(list) => {
                let mut each = Vec::new();
                for one in list.iter() {
                    each.push(self.ty(Type::At(of, *one)));
                }
                let whole = self.unite(each);
                self.shown(whole)
            }
            Type::Number => {
                if self.is_open(of)? {
                    return Ok(self.ty(Type::At(of, key)));
                }
                self.item(of)
            }
            Type::String => {
                let found = self.find(of, self.common.index)?;
                if found.there == Some(true) { self.shown(found.ty) } else { Ok(DARK) }
            }
            Type::Case(decl, case) => {
                let name = self.case_key(decl, case);
                let found = self.find(of, name)?;
                match found.there {
                    Some(true) => self.shown(found.ty),
                    _ if self.is_open(of)? => Ok(self.ty(Type::At(of, key))),
                    _ => Ok(DARK),
                }
            }
            Type::Enum(decl) => {
                let cases: Vec<Name> = self.decls[decl as usize].parts.iter().filter_map(|part| if let Kind::Enum(cases) = &part.kind { Some(cases.to_vec()) } else { None }).flatten().collect();
                let mut each = Vec::new();
                for case in cases {
                    let case = self.ty(Type::Case(decl, case));
                    each.push(self.ty(Type::At(of, case)));
                }
                let whole = self.unite(each);
                self.shown(whole)
            }
            Type::Var(_) | Type::Keys(_) | Type::At(..) => Ok(self.ty(Type::At(of, key))),
            Type::Any if self.is_open(of)? => Ok(ANY),
            Type::Any => {
                for index in [self.common.index, self.common.numbers] {
                    let found = self.find(of, index)?;
                    if found.there == Some(true) {
                        return self.shown(found.ty);
                    }
                }
                Ok(ANY)
            }
            Type::Never => Ok(NEVER),
            _ => Ok(DARK),
        }
    }

    /// Whether a type still waits for the value of a type parameter.
    /// The name a member has that is written for a case of an enum: `{ [Kind.A]: .. }`.
    fn case_key(&mut self, decl: DeclId, case: Name) -> Name {
        let text = format!("[{}.{}]", self.text(self.decls[decl as usize].name), self.text(case));
        self.name(&text)
    }

    fn is_open(&mut self, of: Ty) -> Read<bool> {
        let shown = self.shown(of)?;
        Ok(matches!(self.types[shown as usize], Type::Var(_) | Type::At(..) | Type::Keys(_) | Type::Awaited(_)))
    }

    /// What `await` gives.
    fn awaited(&mut self, of: Ty) -> Read<Ty> {
        self.awaited_in(of, false)
    }

    /// `promised`: a promise gives it. A promise never gives another promise, so then a class is none when it is not known to be one.
    fn awaited_in(&mut self, of: Ty, promised: bool) -> Read<Ty> {
        let shown = self.shown(of)?;
        match self.types[shown as usize].clone() {
            Type::Var(_) | Type::At(..) => Ok(self.ty(Type::Awaited(shown))),
            Type::Union(list) => {
                let mut each = Vec::new();
                for one in list.iter() {
                    each.push(self.awaited_in(*one, promised)?);
                }
                let whole = self.unite(each);
                self.shown(whole)
            }
            Type::Instance(..) | Type::Both(_) => {
                let name = self.name("PromiseLike");
                let Some(like) = self.decl(GLOBAL, name)? else { return Ok(DARK) };
                match self.seen_as(shown, like)? {
                    Seen::Yes(args) => self.awaited_in(args[0], true),
                    Seen::No => Ok(shown),
                    Seen::Dark => Ok(if promised { shown } else { DARK }),
                }
            }
            _ => Ok(shown),
        }
    }

    /// `left extends right ? yes : no`
    fn when(&mut self, when: &When, env: Env) -> Read<Ty> {
        let left = self.closed(when.left, env)?;
        // Over a type parameter it holds for each member of a union.
        if let Node::Var(var) = self.nodes[when.left as usize] {
            let shown = self.shown(left)?;
            let each = match self.types[shown as usize].clone() {
                Type::Union(list) => Some(list),
                Type::Boolean => Some(Rc::from([TRUE, FALSE])),
                Type::Never => return Ok(NEVER),
                _ => None,
            };
            if let Some(each) = each {
                let mut out = Vec::new();
                for one in each.iter() {
                    let pairs: Vec<(Var, Ty)> = self.envs[env as usize].iter().filter(|(of, _)| *of != var).copied().chain([(var, *one)]).collect();
                    let env = self.env(pairs);
                    out.push(self.when_one(when, *one, env)?);
                }
                let whole = self.unite(out);
                return self.shown(whole);
            }
        }
        self.when_one(when, left, env)
    }

    fn when_one(&mut self, when: &When, left: Ty, env: Env) -> Read<Ty> {
        let shown = self.shown(left)?;
        if shown == ANY {
            let list = vec![self.closed(when.yes, env)?, self.closed(when.no, env)?];
            let whole = self.unite(list);
            // What `infer` names is anything.
            let any = self.env(when.infers.iter().map(|var| (*var, ANY)).collect());
            let whole = self.replace(whole, any);
            return self.shown(whole);
        }
        let mut pairs = self.envs[env as usize].to_vec();
        if !when.infers.is_empty() {
            let target = self.closed(when.right, env)?;
            for &var in &when.infers {
                let mut found = Inferred::default();
                self.infer(target, shown, var, &mut found, false, 0)?;
                let given = match self.settled(&found)? {
                    Some(given) => given,
                    None => match self.vars[var as usize].bound {
                        Some(bound) => self.closed(bound, env)?,
                        None => UNKNOWN,
                    },
                };
                pairs.push((var, given));
            }
        }
        let full = self.env(pairs);
        let target = self.closed(when.right, full)?;
        let (yes, no) = (self.closed(when.yes, full)?, self.closed(when.no, env)?);
        if yes == no {
            return self.shown(yes);
        }
        match self.fits(shown, target, 0)? {
            Some(true) => self.shown(yes),
            Some(false) => self.shown(no),
            None => Ok(DARK),
        }
    }

    /// The type a mapped type takes its properties' declarations from: T of `[P in keyof T]`.
    fn origin(&mut self, mapped: &Mapped, env: Env) -> Read<Option<Ty>> {
        let mut keys = mapped.keys;
        if let Node::Var(var) = self.nodes[keys as usize]
            && let Some(bound) = self.vars[var as usize].bound
        {
            keys = bound;
        }
        if let Node::KeyOf(of) = self.nodes[keys as usize] {
            return Ok(Some(self.closed(of, env)?));
        }
        Ok(None)
    }

    fn mapped(&mut self, node: NodeId, mapped: &Mapped, env: Env) -> Read<Ty> {
        // Of a list it is a list.
        if mapped.renamed.is_none()
            && let Node::KeyOf(of) = self.nodes[mapped.keys as usize]
        {
            let of = self.closed(of, env)?;
            let shown = self.shown(of)?;
            match self.types[shown as usize].clone() {
                Type::Tuple(slots) => {
                    let mut out = Vec::new();
                    for (at, (slot, _)) in slots.iter().enumerate() {
                        let key = self.name(&at.to_string());
                        let key = if *slot == Slot::Many { NUMBER } else { self.ty(Type::Digits(key)) };
                        out.push((*slot, self.mapped_at(mapped, env, key)?));
                    }
                    return Ok(self.ty(Type::Tuple(Rc::from(out))));
                }
                Type::Instance(decl, _) if self.is_global(decl, "Array") || self.is_global(decl, "ReadonlyArray") => {
                    let one = self.mapped_at(mapped, env, NUMBER)?;
                    return Ok(self.ty(Type::Instance(decl, Rc::from([one]))));
                }
                Type::Away | Type::Lent(_) => return Ok(shown),
                Type::Any | Type::Dark | Type::Never => return Ok(shown),
                Type::Union(list) => {
                    // Over a union it holds for each member.
                    if let Node::KeyOf(inner) = self.nodes[mapped.keys as usize]
                        && let Node::Var(var) = self.nodes[inner as usize]
                    {
                        let mut out = Vec::new();
                        for one in list.iter() {
                            if self.is_simple(*one) {
                                out.push(*one);
                                continue;
                            }
                            let pairs: Vec<(Var, Ty)> = self.envs[env as usize].iter().filter(|(of, _)| *of != var).copied().chain([(var, *one)]).collect();
                            let env = self.env(pairs);
                            out.push(self.ty(Type::Mapped(node, env)));
                        }
                        let whole = self.unite(out);
                        return self.shown(whole);
                    }
                }
                _ => {}
            }
        }
        let own = self.kept_in(env, &self.free[node as usize].clone());
        Ok(self.ty(Type::Mapped(node, own)))
    }

    /// The type a mapped type gives a key.
    fn mapped_at(&mut self, mapped: &Mapped, env: Env, key: Ty) -> Read<Ty> {
        let pairs: Vec<(Var, Ty)> = self.envs[env as usize].iter().copied().chain([(mapped.var, key)]).collect();
        let env = self.env(pairs);
        self.closed(mapped.ty, env)
    }

    // --- members ---

    /// The member `name` of a type.
    fn find(&mut self, of: Ty, name: Name) -> Read<Rc<Found>> {
        self.keep(Key::Find(of, name), |rules| {
            let shown = rules.shown(of)?;
            if shown != of { rules.find(shown, name) } else { rules.find_in(shown, name) }
        })
    }

    fn there(ty: Ty) -> Rc<Found> {
        Self::there_by(By::Name, ty)
    }

    fn there_by(by: By, ty: Ty) -> Rc<Found> {
        Rc::new(Found { there: Some(true), ty, defs: Vec::new(), optional: false, by })
    }

    fn absent() -> Rc<Found> {
        Rc::new(Found { there: Some(false), ty: DARK, defs: Vec::new(), optional: false, by: By::Name })
    }

    /// What every function has.
    fn in_function(&mut self, name: Name) -> Read<Rc<Found>> {
        let found = self.in_global("Function", Vec::new(), name)?;
        Ok(if found.there == Some(true) { Self::there_by(By::All, found.ty) } else { found })
    }

    /// What `raw` gives, with the type it was looked up on in the place of `this`.
    fn on(&mut self, found: Rc<Found>, this: Ty) -> Rc<Found> {
        if !self.mentions(found.ty, THIS_VAR) {
            return found;
        }
        let env = self.env(vec![(THIS_VAR, this)]);
        let ty = self.replace(found.ty, env);
        Rc::new(Found { there: found.there, ty, defs: found.defs.clone(), optional: found.optional, by: found.by })
    }

    fn in_global(&mut self, of: &str, args: Vec<Ty>, name: Name) -> Read<Rc<Found>> {
        let of = self.global(of, args)?;
        self.find(of, name)
    }

    fn find_in(&mut self, of: Ty, name: Name) -> Read<Rc<Found>> {
        match self.types[of as usize].clone() {
            Type::Dark | Type::Written(..) | Type::Alias(..) => Ok(Given::dark()),
            Type::Away => Ok(Self::there_by(By::Away, AWAY)),
            Type::Lent(given) => {
                let mut all = given.to_vec();
                for one in given.iter() {
                    let found = self.find(*one, name)?;
                    match found.there {
                        Some(true) => all.push(found.ty),
                        Some(false) => {}
                        None => all.push(DARK),
                    }
                }
                let ty = self.lent(all);
                Ok(Self::there_by(By::Away, ty))
            }
            Type::Any => Ok(Self::there(ANY)),
            Type::Unknown | Type::Never | Type::Undefined => Ok(Self::absent()),
            Type::String | Type::Text(_) => self.in_global("String", Vec::new(), name),
            Type::Number | Type::Digits(_) => self.in_global("Number", Vec::new(), name),
            Type::Boolean | Type::True | Type::False => self.in_global("Boolean", Vec::new(), name),
            Type::Symbol => self.in_global("Symbol", Vec::new(), name),
            Type::BigInt => self.in_global("BigInt", Vec::new(), name),
            Type::Object => self.in_global("Object", Vec::new(), name),
            Type::Enum(_) | Type::Case(..) => {
                let found = self.in_global("String", Vec::new(), name)?;
                if found.there == Some(true) { Ok(found) } else { self.in_global("Number", Vec::new(), name) }
            }
            Type::Instance(..) => {
                let found = self.raw(of, name)?;
                Ok(self.on(found, of))
            }
            Type::Side(decl) => self.keep(Key::Side(decl, name), |rules| rules.side(decl, name)),
            Type::EnumSide(decl) => {
                let of = &self.decls[decl as usize];
                if let Some(part) = of.parts.iter().find(|part| matches!(&part.kind, Kind::Enum(names) if names.contains(&name))) {
                    let defs = part.nth.map(|nth| (of.file, name, nth)).into_iter().collect();
                    let ty = self.ty(Type::Case(decl, name));
                    return Ok(Rc::new(Found { there: Some(true), ty, defs, optional: false, by: By::Name }));
                }
                self.in_space(decl, name)
            }
            Type::Space(decl) => self.in_space(decl, name),
            Type::Module(file) => match self.exported(file, name)? {
                Some(local) => match self.decl(file, local)? {
                    Some(decl) => self.found_decl(decl),
                    None => Ok(Given::dark()),
                },
                None => Ok(Given::dark()),
            },
            Type::Shape(node, env) => {
                let Node::Object(members) = self.nodes[node as usize].clone() else { return Ok(Given::dark()) };
                let named = self.named(&members, name, env);
                if !named.is_empty() {
                    return self.gathered(&named);
                }
                if let Some(found) = self.indexed(&members, name, env)? {
                    return Ok(found);
                }
                self.in_object(name)
            }
            Type::Mapped(node, env) => self.in_mapped(node, env, name),
            Type::Fn(..) | Type::New(..) => self.in_function(name),
            Type::Function(decl) => {
                let found = self.in_space(decl, name)?;
                if found.there == Some(true) { Ok(found) } else { self.in_function(name) }
            }
            Type::Made(value, env) => self.in_made(value, env, name),
            Type::Tuple(slots) => {
                if let Ok(at) = self.text(name).parse::<u32>() {
                    let ty = self.slot(&slots, at);
                    return Ok(Self::there(ty));
                }
                let each = self.unite(slots.iter().map(|(_, one)| *one).collect());
                self.in_global("Array", vec![each], name)
            }
            Type::Listed(_) => {
                let list = self.arrayed(of)?;
                self.find(list, name)
            }
            Type::Union(list) => {
                let (mut types, mut defs, mut optional, mut by) = (Vec::new(), Vec::new(), false, By::Away);
                for one in list.iter().filter(|one| **one != UNDEFINED) {
                    let found = self.find(*one, name)?;
                    match found.there {
                        Some(true) => {
                            types.push(found.ty);
                            defs.extend(found.defs.iter().filter(|def| !defs.contains(*def)).copied().collect::<Vec<_>>());
                            optional |= found.optional;
                            by = by.min(found.by);
                        }
                        // The compiler adds what an object literal lacks as undefined.
                        Some(false) if matches!(self.types[*one as usize], Type::Made(..)) => optional = true,
                        Some(false) => return Ok(Self::absent()),
                        None => return Ok(Given::dark()),
                    }
                }
                if types.is_empty() {
                    return Ok(Self::absent());
                }
                let ty = self.unite(types);
                Ok(Rc::new(Found { there: Some(true), ty, defs, optional, by }))
            }
            Type::Both(list) => {
                let (mut types, mut defs, mut optional, mut dark, mut by) = (Vec::new(), Vec::new(), true, false, By::Away);
                for one in list.iter() {
                    let found = match self.types[*one as usize] {
                        Type::Instance(..) => {
                            let found = self.raw(*one, name)?;
                            self.on(found, of)
                        }
                        _ => self.find(*one, name)?,
                    };
                    match found.there {
                        // One of them declares it.
                        Some(true) if found.by < by => {
                            (types, defs, optional, by) = (vec![found.ty], found.defs.clone(), found.optional, found.by);
                        }
                        Some(true) if found.by == by && !types.contains(&found.ty) => {
                            types.push(found.ty);
                            optional &= found.optional;
                            defs.extend(found.defs.iter().copied());
                        }
                        None => dark = true,
                        _ => {}
                    }
                }
                Ok(match types[..] {
                    [] if dark => Given::dark(),
                    // Which of them it is, is not known (`unsure`).
                    [_, _, ..] if dark => Given::dark(),
                    [] => Self::absent(),
                    [ty] => Rc::new(Found { there: Some(true), ty, defs, optional, by }),
                    _ => Rc::new(Found { there: Some(true), ty: self.ty(Type::Both(Rc::from(types))), defs, optional, by }),
                })
            }
            Type::Var(_) | Type::At(..) | Type::Keys(_) | Type::Awaited(_) => {
                let bound = self.bound(of)?;
                if bound == of {
                    return Ok(Given::dark());
                }
                let shown = self.shown(bound)?;
                match self.types[shown as usize] {
                    Type::Instance(..) => {
                        let found = self.raw(shown, name)?;
                        Ok(self.on(found, of))
                    }
                    _ => self.find(shown, name),
                }
            }
            Type::Rest(of, names) => {
                if names.contains(&name) {
                    return Ok(Self::absent());
                }
                self.find(of, name)
            }
        }
    }

    /// The type a type parameter, or a type that waits for one, is within.
    fn bound(&mut self, of: Ty) -> Read<Ty> {
        Ok(match self.types[of as usize].clone() {
            Type::Var(var) => {
                let info = &self.vars[var as usize];
                match (info.this_of, info.bound) {
                    (Some(decl), _) => {
                        let own: Vec<Ty> = self.own_vars(decl).iter().map(|var| self.ty(Type::Var(*var))).collect();
                        self.ty(Type::Instance(decl, Rc::from(own)))
                    }
                    (None, Some(bound)) => self.closed(bound, 0)?,
                    (None, None) => UNKNOWN,
                }
            }
            Type::At(one, by) => {
                let one = if self.is_open(one)? { self.bound(one)? } else { one };
                let by = if self.is_open(by)? { self.bound(by)? } else { by };
                self.ty(Type::At(one, by))
            }
            Type::Keys(one) => {
                let one = self.bound(one)?;
                self.ty(Type::Keys(one))
            }
            Type::Awaited(one) => {
                let one = self.bound(one)?;
                self.ty(Type::Awaited(one))
            }
            _ => of,
        })
    }

    /// Members every object has.
    fn in_object(&mut self, name: Name) -> Read<Rc<Found>> {
        if name == self.common.call || name == self.common.new || self.is_index(name) {
            return Ok(Self::absent());
        }
        let of = self.global("Object", Vec::new())?;
        let found = self.raw(of, name)?;
        Ok(if found.there == Some(true) { Self::there_by(By::All, found.ty) } else { Self::absent() })
    }

    fn named(&self, members: &[Member], name: Name, env: Env) -> Vec<(Member, Env)> {
        members.iter().filter(|member| member.name == name).map(|member| (member.clone(), env)).collect()
    }

    /// The index signatures that hold for a name, the one that goes first first.
    fn indexes(&self, name: Name) -> Vec<Name> {
        if name == self.common.call || name == self.common.new || self.text(name).starts_with('[') {
            return Vec::new();
        }
        if self.is_number(name) { vec![self.common.numbers, self.common.index] } else { vec![self.common.index] }
    }

    fn is_number(&self, name: Name) -> bool {
        let text = self.text(name);
        !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
    }

    fn is_index(&self, name: Name) -> bool {
        name == self.common.index || name == self.common.numbers
    }

    /// What an index signature gives a name.
    fn indexed(&mut self, members: &[Member], name: Name, env: Env) -> Read<Option<Rc<Found>>> {
        for index in self.indexes(name) {
            if let Some(ty) = members.iter().find_map(|member| if member.name == index && let What::Typed(ty) = member.what { Some(ty) } else { None }) {
                let ty = self.closed(ty, env)?;
                return Ok(Some(Self::there_by(By::Index, ty)));
            }
        }
        Ok(None)
    }

    /// Declarations of one member together: its overloads, or its type.
    fn gathered(&mut self, members: &[(Member, Env)]) -> Read<Rc<Found>> {
        let (mut sigs, mut pairs, mut ty, mut defs) = (Vec::new(), Vec::new(), None, Vec::new());
        for (member, env) in members {
            defs.extend(member.def);
            match member.what {
                What::Method(sig) => {
                    sigs.push(sig);
                    pairs.extend(self.envs[*env as usize].iter().copied());
                }
                _ if ty.is_some() => {}
                What::Typed(node) => ty = Some(self.closed(node, *env)?),
                What::Value(value) => {
                    let own = self.keep(Key::Member(value), |rules| rules.value(value))?;
                    ty = Some(self.replace(own, *env));
                }
                What::Get(sig) => ty = Some(self.returns(sig, *env)?),
                What::Body => {}
            }
        }
        let ty = match ty {
            Some(ty) => ty,
            None if sigs.is_empty() => DARK,
            None => {
                let env = self.env(pairs);
                let own = self.composed_sigs(&sigs, 0, env);
                self.ty(Type::Fn(Rc::from(sigs), own))
            }
        };
        Ok(Rc::new(Found { there: Some(true), ty, defs, optional: members.iter().all(|(member, _)| member.optional), by: By::Name }))
    }

    /// The values a declaration's type parameters have in an instance.
    fn part_env(&mut self, decl: DeclId, part: usize, args: &[Ty]) -> Env {
        let pairs = self.decls[decl as usize].parts[part].vars.iter().copied().zip(args.iter().copied()).chain([(self.this_var(decl), THIS)]).collect();
        self.env(pairs)
    }

    /// A member of a class or interface instance. In what it gives `THIS` stands for the type it is looked up on.
    fn raw(&mut self, of: Ty, name: Name) -> Read<Rc<Found>> {
        self.keep(Key::Raw(of, name), |rules| rules.raw_read(of, name))
    }

    fn raw_read(&mut self, of: Ty, name: Name) -> Read<Rc<Found>> {
        let Type::Instance(decl, args) = self.types[of as usize].clone() else { return self.find(of, name) };
        let parts = self.decls[decl as usize].parts.clone();
        let mut own: Vec<(Member, Env)> = Vec::new();
        for (at, part) in parts.iter().enumerate() {
            match &part.kind {
                Kind::Class { lines, .. } if name != self.common.constructor => {
                    let Some(lines) = lines.get(&(false, name)) else { continue };
                    let env = self.part_env(decl, at, &args);
                    for &line in lines {
                        own.push((self.line(line), env));
                    }
                }
                Kind::Interface { body, .. } => {
                    if body.iter().any(|member| member.name == name) {
                        let env = self.part_env(decl, at, &args);
                        own.extend(self.named(body, name, env));
                    }
                }
                _ => {}
            }
        }
        if !own.is_empty() {
            return self.gathered(&own);
        }
        let (mut dark, mut inherited) = (false, None);
        for (at, part) in parts.iter().enumerate() {
            let bases: Vec<Base> = match &part.kind {
                Kind::Class { base, .. } => vec![*base],
                Kind::Interface { faces, .. } => faces.iter().map(|face| Base::Type(*face)).collect(),
                _ => Vec::new(),
            };
            for base in bases {
                let base = match base {
                    Base::None => continue,
                    _ => {
                        let env = self.part_env(decl, at, &args);
                        self.base(base, env)?
                    }
                };
                let found = match self.types[base as usize] {
                    Type::Instance(..) => self.raw(base, name)?,
                    _ => self.find(base, name)?,
                };
                match found.there {
                    Some(true) if found.by == By::Name => return Ok(found),
                    Some(true) if found.by >= By::Index => inherited = inherited.or(Some(found)),
                    // It may have the member.
                    None => {
                        dark = true;
                        break;
                    }
                    Some(_) => {}
                }
            }
        }
        if dark {
            return Ok(Given::dark());
        }
        if !self.is_global(decl, "Object") {
            let found = self.in_object(name)?;
            if found.there == Some(true) {
                return Ok(found);
            }
        }
        for (at, part) in parts.iter().enumerate() {
            let found = match &part.kind {
                Kind::Interface { body, .. } => {
                    let env = self.part_env(decl, at, &args);
                    self.indexed(body, name, env)?
                }
                Kind::Class { lines, .. } => match self.indexes(name).iter().find_map(|index| lines.get(&(false, *index))) {
                    Some(lines) => {
                        let (env, line) = (self.part_env(decl, at, &args), self.line(lines[0]));
                        let found = self.gathered(&[(line, env)])?;
                        Some(Self::there_by(By::Index, found.ty))
                    }
                    None => None,
                },
                _ => None,
            };
            if let Some(found) = found {
                return Ok(found);
            }
        }
        Ok(inherited.unwrap_or_else(Self::absent))
    }

    /// The type an instance gets from a base.
    fn base(&mut self, base: Base, env: Env) -> Read<Ty> {
        match base {
            Base::None => Ok(UNKNOWN),
            Base::Type(node) => {
                let ty = self.closed(node, env)?;
                let shown = self.shown(ty)?;
                if shown != DARK {
                    return Ok(shown);
                }
                // `const Base = mixin(A); class B extends Base`: the name is a value.
                let Node::Named(file, name, _) = self.nodes[node as usize].clone() else { return Ok(DARK) };
                match self.thing(file, name, false)? {
                    Some(Thing::Decl(decl)) => {
                        let value = self.declared_value(decl)?;
                        self.made_by(value)
                    }
                    _ => Ok(DARK),
                }
            }
            Base::Value(value) => {
                let ty = self.value(value)?;
                let made = self.made_by(ty)?;
                Ok(self.replace(made, env))
            }
        }
    }

    /// What `new` of a value makes.
    fn made_by(&mut self, of: Ty) -> Read<Ty> {
        let shown = self.shown(of)?;
        if shown == ANY || self.is_away(shown) {
            return Ok(shown);
        }
        let Some(forms) = self.forms(shown, true)? else { return Ok(DARK) };
        let mut out = Vec::new();
        for form in &forms {
            let ty = self.gives(form)?;
            let any = self.env(form.vars.iter().map(|var| (*var, ANY)).collect());
            out.push(self.replace(ty, any));
        }
        out.dedup();
        match out[..] {
            [one] => self.shown(one),
            _ => Ok(DARK),
        }
    }

    /// A static member of a class.
    fn side(&mut self, decl: DeclId, name: Name) -> Read<Rc<Found>> {
        let parts = self.decls[decl as usize].parts.clone();
        if name == self.common.prototype {
            let of = self.applied(decl, Vec::new());
            return Ok(Self::there(of));
        }
        for part in parts.iter() {
            let Kind::Class { lines, base, .. } = &part.kind else { continue };
            if let Some(lines) = lines.get(&(true, name)) {
                let own: Vec<(Member, Env)> = lines.iter().map(|line| (self.line(*line), 0)).collect();
                return self.gathered(&own);
            }
            let found = self.in_space(decl, name)?;
            if found.there == Some(true) {
                return Ok(found);
            }
            let base = match base {
                Base::None => break,
                Base::Type(node) => {
                    let Node::Named(file, name, _) = self.nodes[*node as usize].clone() else { return Ok(Given::dark()) };
                    match self.thing(file, name, false)? {
                        Some(Thing::Decl(decl)) => self.declared_value(decl)?,
                        _ => DARK,
                    }
                }
                Base::Value(value) => self.value(*value)?,
            };
            return self.find(base, name);
        }
        self.in_global("Function", Vec::new(), name)
    }

    /// What a namespace declares.
    fn in_space(&mut self, decl: DeclId, name: Name) -> Read<Rc<Found>> {
        let Decl { file, name: of, .. } = self.decls[decl as usize];
        let full = self.name(&format!("{}.{}", self.text(of), self.text(name)));
        match self.decl(file, full)? {
            Some(decl) if self.is_value(decl) => self.found_decl(decl),
            _ => Ok(Self::absent()),
        }
    }

    fn found_decl(&mut self, decl: DeclId) -> Read<Rc<Found>> {
        let ty = self.declared_value(decl)?;
        Ok(Rc::new(Found { there: Some(true), ty, defs: self.defs_of(decl), optional: false, by: By::Name }))
    }

    /// The definitions of a declared name.
    fn defs_of(&mut self, decl: DeclId) -> Vec<Def> {
        let Decl { file, name, .. } = self.decls[decl as usize];
        if file == GLOBAL {
            return Vec::new();
        }
        let text = self.text(name);
        let last = text.rsplit('.').next().unwrap_or("");
        let last = self.name(last.split('~').next().unwrap_or(""));
        self.decls[decl as usize].parts.iter().filter_map(|part| part.nth).map(|nth| (file, last, nth)).collect()
    }

    /// The type of a declared name used as a value.
    fn declared_value(&mut self, decl: DeclId) -> Read<Ty> {
        self.keep(Key::Declared(decl), |rules| {
            let parts = rules.decls[decl as usize].parts.clone();
            let mut space = false;
            for part in parts.iter() {
                match part.kind {
                    Kind::Class { .. } => return Ok(rules.ty(Type::Side(decl))),
                    Kind::Function(_) => return Ok(rules.ty(Type::Function(decl))),
                    Kind::Enum(_) => return Ok(rules.ty(Type::EnumSide(decl))),
                    Kind::Variable { ty: Some(ty), .. } => return rules.closed(ty, 0),
                    Kind::Variable { value: Some(value), .. } => return rules.value(value),
                    Kind::Space => space = true,
                    _ => {}
                }
            }
            Ok(if space { rules.ty(Type::Space(decl)) } else { DARK })
        })
    }

    fn in_mapped(&mut self, node: NodeId, env: Env, name: Name) -> Read<Rc<Found>> {
        let Node::Mapped(mapped) = self.nodes[node as usize].clone() else { return Ok(Given::dark()) };
        let keys = self.closed(mapped.keys, env)?;
        if name == self.common.call || name == self.common.new {
            return Ok(Self::absent());
        }
        if self.is_index(name) {
            let shown = self.shown(keys)?;
            let kind = if name == self.common.index { STRING } else { NUMBER };
            let all = match &self.types[shown as usize] {
                Type::Union(list) => list.contains(&kind),
                _ => shown == kind,
            };
            if !all {
                return Ok(Self::absent());
            }
            let ty = self.mapped_at(&mapped, env, kind)?;
            return Ok(Self::there(ty));
        }
        let key = self.ty(Type::Text(name));
        match self.has_key(keys, name, 0)? {
            None => return Ok(Given::dark()),
            Some(false) => return self.in_object(name),
            Some(true) => {}
        }
        if let Some(renamed) = mapped.renamed {
            let pairs: Vec<(Var, Ty)> = self.envs[env as usize].iter().copied().chain([(mapped.var, key)]).collect();
            let env = self.env(pairs);
            let renamed = self.closed(renamed, env)?;
            let shown = self.shown(renamed)?;
            if shown == NEVER {
                return Ok(Self::absent());
            }
            if shown != key {
                return Ok(Given::dark());
            }
        }
        let ty = self.mapped_at(&mapped, env, key)?;
        // The property is declared where the type mapped over declares it, unless keys are renamed.
        let (mut defs, mut optional) = (Vec::new(), false);
        let by = if self.is_any_key(keys, name)? { By::Index } else { By::Name };
        if mapped.renamed.is_none()
            && let Some(of) = self.origin(&mapped, env)?
        {
            let found = self.find(of, name)?;
            (defs, optional) = (found.defs.clone(), found.optional);
        }
        let shown = self.shown(ty)?;
        let ty = match &self.types[shown as usize] {
            // `-?` takes undefined away.
            Type::Union(list) if mapped.optional == Some(false) && list.contains(&UNDEFINED) => {
                let rest = list.iter().copied().filter(|one| *one != UNDEFINED).collect();
                self.unite(rest)
            }
            _ => ty,
        };
        Ok(Rc::new(Found { there: Some(true), ty, defs, optional: mapped.optional.unwrap_or(optional), by }))
    }

    /// Whether a type of keys has `name`.
    /// Whether keys have a name only because they have all of them.
    fn is_any_key(&mut self, keys: Ty, name: Name) -> Read<bool> {
        if let Type::Keys(of) = self.types[keys as usize] {
            return Ok(self.find(of, name)?.by == By::Index);
        }
        let shown = self.shown(keys)?;
        Ok(match &self.types[shown as usize] {
            Type::Union(list) => list.contains(&STRING) || list.contains(&NUMBER),
            _ => matches!(shown, STRING | NUMBER | ANY),
        })
    }

    fn has_key(&mut self, keys: Ty, name: Name, depth: u8) -> Read<Option<bool>> {
        match self.types[keys as usize].clone() {
            Type::Keys(of) => {
                let shown = self.shown(of)?;
                if matches!(self.types[shown as usize], Type::Any) {
                    return Ok(Some(true));
                }
                return Ok(self.find(shown, name)?.there);
            }
            Type::Alias(decl, args) if depth < 8 => {
                if self.is_global(decl, "Exclude") || self.is_global(decl, "Extract") {
                    let (all, some) = (self.has_key(args[0], name, depth + 1)?, self.has_key(args[1], name, depth + 1)?);
                    let some = if self.is_global(decl, "Exclude") { some.map(|some| !some) } else { some };
                    return Ok(match (all, some) {
                        (Some(false), _) | (_, Some(false)) => Some(false),
                        (Some(true), Some(true)) => Some(true),
                        _ => None,
                    });
                }
                let body = self.opened(decl, &args)?;
                return self.has_key(body, name, depth + 1);
            }
            _ => {}
        }
        let shown = self.shown(keys)?;
        Ok(match self.types[shown as usize].clone() {
            Type::Text(one) | Type::Digits(one) => Some(one == name),
            Type::String | Type::Any => Some(true),
            Type::Number => Some(self.is_number(name)),
            Type::Never => Some(false),
            Type::Union(list) => {
                let mut dark = false;
                for one in list.iter() {
                    match self.has_key(*one, name, depth + 1)? {
                        Some(true) => return Ok(Some(true)),
                        Some(false) => {}
                        None => dark = true,
                    }
                }
                if dark { None } else { Some(false) }
            }
            Type::Case(decl, case) => Some(self.case_key(decl, case) == name),
            Type::Enum(decl) => {
                let text = self.text(name);
                let case = text.strip_prefix(&format!("[{}.", self.text(self.decls[decl as usize].name))).and_then(|rest| rest.strip_suffix(']'));
                Some(case.is_some_and(|case| self.decls[decl as usize].parts.iter().any(|part| matches!(&part.kind, Kind::Enum(cases) if cases.iter().any(|one| &*self.names[*one as usize] == case)))))
            }
            Type::Symbol => Some(false),
            _ => None,
        })
    }

    /// A property of an object literal. A later one of the same name replaces an earlier one.
    fn in_made(&mut self, value: ValueId, env: Env, name: Name) -> Read<Rc<Found>> {
        let Value::Object(members) = self.values[value as usize].clone() else { return Ok(Given::dark()) };
        let file = self.blocks[self.value_block[value as usize] as usize].file;
        let mut maybe: Vec<Rc<Found>> = Vec::new();
        let mut away: Option<Rc<Found>> = None;
        for held in members.iter().rev() {
            if held.how == b'*' {
                let of = self.value(held.value)?;
                let of = self.replace(of, env);
                if of == UNDEFINED {
                    continue;
                }
                let found = self.find(of, name)?;
                match found.there {
                    // Whether it has the name is not known: what is written before may still be the one.
                    Some(true) if found.by == By::Away => away = away.or(Some(found)),
                    Some(true) if away.is_some() => return Ok(Given::dark()),
                    Some(true) if found.optional => maybe.push(found),
                    Some(true) if maybe.is_empty() => return Ok(found),
                    Some(true) => {
                        maybe.push(found);
                        break;
                    }
                    Some(false) => {}
                    None => return Ok(Given::dark()),
                }
                continue;
            }
            if held.name != name {
                continue;
            }
            if away.is_some() {
                return Ok(Given::dark());
            }
            let ty = self.value(held.value)?;
            let ty = match (held.how, &self.types[ty as usize]) {
                (b'&', Type::Fn(sigs, own)) => {
                    let (sig, own) = (sigs[0], *own);
                    self.returns(sig, own)?
                }
                _ => ty,
            };
            let ty = self.replace(ty, env);
            let mut defs: Vec<Def> = held.nth.map(|nth| (file, name, nth)).into_iter().collect();
            if held.how == b'~'
                && defs.is_empty()
                && let Value::Name(of) = self.values[held.value as usize]
                && let Some(Thing::Decl(decl)) = self.thing(file, of, false)?
            {
                defs = self.defs_of(decl);
            }
            // `const { f } = made(); return { f };` gives the f that `made` gave.
            let mut taken = held.value;
            while let Value::Piece(n) = self.values[taken as usize] {
                taken = self.piece(self.value_block[taken as usize], n);
            }
            if held.how == b'~'
                && defs.is_empty()
                && let Value::Prop(member, of) = self.values[taken as usize]
            {
                defs = self.taken(of, member)?.defs.clone();
            }
            let found = Rc::new(Found { there: Some(true), ty, defs, optional: false, by: By::Name });
            if maybe.is_empty() {
                return Ok(found);
            }
            maybe.push(found);
            break;
        }
        if let Some(away) = away {
            return Ok(if maybe.is_empty() { away } else { Given::dark() });
        }
        if maybe.is_empty() {
            return self.in_object(name);
        }
        let ty = self.unite(maybe.iter().map(|found| found.ty).collect());
        Ok(Rc::new(Found { there: Some(true), ty, defs: maybe.iter().flat_map(|found| found.defs.iter().copied()).collect(), optional: maybe.iter().all(|found| found.optional), by: By::Name }))
    }

    /// Names of all properties. None when some are not known.
    fn names_of(&mut self, of: Ty) -> Read<Option<Rc<[Name]>>> {
        self.keep(Key::Names(of), |rules| {
            let mut out = Vec::new();
            Ok(if rules.collect_names(of, &mut out)? {
                let mut seen = std::collections::HashSet::new();
                out.retain(|name| seen.insert(*name) && *name != rules.common.call && *name != rules.common.new && *name != rules.common.constructor);
                Some(Rc::from(out))
            } else {
                None
            })
        })
    }

    fn collect_names(&mut self, of: Ty, out: &mut Vec<Name>) -> Read<bool> {
        let shown = self.shown(of)?;
        match self.types[shown as usize].clone() {
            Type::Instance(decl, args) => {
                let parts = self.decls[decl as usize].parts.clone();
                for (at, part) in parts.iter().enumerate() {
                    let bases = match &part.kind {
                        Kind::Class { base, order, .. } => {
                            out.extend(order.iter().filter(|(fixed, _)| !fixed).map(|(_, name)| *name));
                            vec![*base]
                        }
                        Kind::Interface { faces, body } => {
                            out.extend(body.iter().map(|member| member.name));
                            faces.iter().map(|face| Base::Type(*face)).collect()
                        }
                        _ => Vec::new(),
                    };
                    for base in bases.into_iter().filter(|base| !matches!(base, Base::None)) {
                        let env = self.part_env(decl, at, &args);
                        let base = self.base(base, env)?;
                        let Some(names) = self.names_of(base)? else { return Ok(false) };
                        out.extend(names.iter());
                    }
                }
                Ok(true)
            }
            Type::Shape(node, _) => {
                if let Node::Object(members) = &self.nodes[node as usize] {
                    out.extend(members.iter().map(|member| member.name));
                }
                Ok(true)
            }
            Type::Made(value, env) => {
                let Value::Object(members) = self.values[value as usize].clone() else { return Ok(false) };
                for held in members.iter() {
                    if held.how != b'*' {
                        out.push(held.name);
                        continue;
                    }
                    let of = self.value(held.value)?;
                    let of = self.replace(of, env);
                    if !self.collect_names(of, out)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Type::Mapped(node, env) => {
                let Node::Mapped(mapped) = self.nodes[node as usize].clone() else { return Ok(false) };
                if mapped.renamed.is_some() {
                    return Ok(false);
                }
                let keys = self.closed(mapped.keys, env)?;
                let keys = self.shown(keys)?;
                let list = match self.types[keys as usize].clone() {
                    Type::Union(list) => list,
                    _ => Rc::from([keys]),
                };
                for one in list.iter() {
                    match self.types[*one as usize] {
                        Type::Text(name) | Type::Digits(name) => out.push(name),
                        Type::String => out.push(self.common.index),
                        Type::Number => out.push(self.common.numbers),
                        Type::Never => {}
                        _ => return Ok(false),
                    }
                }
                Ok(true)
            }
            Type::Both(list) => {
                for one in list.iter() {
                    if !self.is_simple(*one) && !self.collect_names(*one, out)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            }
            Type::Union(list) => {
                // Properties all of them have.
                let mut common: Option<Vec<Name>> = None;
                for one in list.iter().filter(|one| **one != UNDEFINED) {
                    let Some(names) = self.names_of(*one)? else { return Ok(false) };
                    common = Some(match common {
                        None => names.to_vec(),
                        Some(common) => common.into_iter().filter(|name| names.contains(name)).collect(),
                    });
                }
                out.extend(common.unwrap_or_default());
                Ok(true)
            }
            Type::Rest(of, without) => {
                let Some(names) = self.names_of(of)? else { return Ok(false) };
                out.extend(names.iter().filter(|name| !without.contains(name)));
                Ok(true)
            }
            Type::Side(decl) => {
                for part in self.decls[decl as usize].parts.iter() {
                    if let Kind::Class { order, .. } = &part.kind {
                        out.extend(order.iter().filter(|(fixed, _)| *fixed).map(|(_, name)| *name));
                    }
                }
                Ok(true)
            }
            Type::EnumSide(decl) => {
                for part in self.decls[decl as usize].parts.iter() {
                    if let Kind::Enum(names) = &part.kind {
                        out.extend(names.iter());
                    }
                }
                Ok(true)
            }
            Type::Fn(..) | Type::New(..) | Type::Function(_) | Type::Object | Type::Undefined => Ok(true),
            Type::Var(_) => {
                let bound = self.bound(shown)?;
                self.collect_names(bound, out)
            }
            _ => Ok(self.is_simple(shown)),
        }
    }

    // --- lists ---

    fn slot(&mut self, slots: &[(Slot, Ty)], at: u32) -> Ty {
        let mut index = 0;
        for (place, (slot, one)) in slots.iter().enumerate() {
            if *slot == Slot::Many {
                // Any item from here on may be at that place.
                return self.unite(slots[place..].iter().map(|(_, one)| *one).collect());
            }
            if index == at {
                return *one;
            }
            index += 1;
        }
        UNDEFINED
    }

    /// The array a list written in place is.
    fn arrayed(&mut self, of: Ty) -> Read<Ty> {
        let Type::Listed(slots) = self.types[of as usize].clone() else { return Ok(of) };
        let each = self.keep(Key::Item(of), |rules| rules.reduced(slots.iter().map(|(_, one)| *one).collect()))?;
        self.global("Array", vec![each])
    }

    /// The type of what may be any of these. One that is a kind of another is left out, as the compiler does for values that meet.
    fn reduced(&mut self, list: Vec<Ty>) -> Read<Ty> {
        let whole = self.unite(list);
        let Type::Union(list) = self.types[whole as usize].clone() else { return Ok(whole) };
        if list.len() > REDUCED {
            return Ok(whole);
        }
        let mut left = list.to_vec();
        for at in (0..left.len()).rev() {
            for other in 0..left.len() {
                if other != at && self.is_kind(left[at], left[other])? {
                    left.remove(at);
                    break;
                }
            }
        }
        Ok(if left.len() == list.len() { whole } else { self.unite(left) })
    }

    fn is_kind(&mut self, one: Ty, other: Ty) -> Read<bool> {
        let (a, b) = (self.shown(one)?, self.shown(other)?);
        if a == b {
            return Ok(true);
        }
        if a == UNDEFINED || self.is_unit(a) && self.is_unit(b) || matches!(a, DARK | ANY | UNKNOWN) || matches!(b, DARK | UNDEFINED | UNKNOWN | OBJECT) || self.is_away(a) || self.is_away(b) {
            return Ok(false);
        }
        if let (Type::Instance(from, _), Type::Instance(to, _)) = (self.types[a as usize].clone(), self.types[b as usize].clone())
            && self.is_class(from)
            && self.is_class(to)
            && !matches!(self.seen_as(a, to)?, Seen::Yes(_))
        {
            return Ok(false);
        }
        if let Type::Made(value, _) = self.types[b as usize]
            && matches!(&self.values[value as usize], Value::Object(members) if members.is_empty())
        {
            return Ok(false);
        }
        if self.fits(a, b, 0)? != Some(true) {
            return Ok(false);
        }
        if matches!(self.types[a as usize], Type::Made(..)) || self.is_simple(a) {
            return Ok(true);
        }
        // What `b` may have and `a` never says keeps both.
        let Some(names) = self.names_of(b)? else { return Ok(true) };
        for name in names.iter() {
            if self.find(b, *name)?.optional && self.find(a, *name)?.there != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn is_class(&self, decl: DeclId) -> bool {
        self.decls[decl as usize].parts.iter().any(|part| matches!(part.kind, Kind::Class { .. }))
    }

    /// Item `at` of a list.
    fn nth_of(&mut self, of: Ty, at: u32) -> Read<Ty> {
        let shown = self.shown(of)?;
        match self.types[shown as usize].clone() {
            Type::Tuple(slots) => Ok(self.slot(&slots, at)),
            Type::Union(list) => {
                let mut each = Vec::new();
                for one in list.iter().filter(|one| **one != UNDEFINED) {
                    each.push(self.nth_of(*one, at)?);
                }
                Ok(self.unite(each))
            }
            Type::Var(_) => {
                let bound = self.bound(shown)?;
                self.nth_of(bound, at)
            }
            _ => self.each(shown),
        }
    }

    /// What `list[number]` gives.
    fn item(&mut self, of: Ty) -> Read<Ty> {
        let shown = self.shown(of)?;
        match self.types[shown as usize].clone() {
            Type::Tuple(slots) => Ok(self.unite(slots.iter().map(|(_, one)| *one).collect())),
            Type::Listed(_) => self.each(shown),
            Type::Union(list) => {
                let mut each = Vec::new();
                for one in list.iter().filter(|one| **one != UNDEFINED) {
                    each.push(self.item(*one)?);
                }
                Ok(self.unite(each))
            }
            Type::Any => Ok(ANY),
            Type::String | Type::Text(_) => Ok(STRING),
            Type::Dark => Ok(DARK),
            _ => {
                for index in [self.common.numbers, self.common.index] {
                    let found = self.find(shown, index)?;
                    if found.there == Some(true) {
                        return Ok(found.ty);
                    }
                }
                Ok(DARK)
            }
        }
    }

    /// A list `as const` is a tuple.
    fn fixed(&mut self, of: Ty) -> Read<Ty> {
        let shown = self.shown(of)?;
        let Type::Listed(slots) = self.types[shown as usize].clone() else { return Ok(of) };
        let mut out = Vec::new();
        for (slot, one) in slots.iter() {
            out.push((*slot, self.fixed(*one)?));
        }
        Ok(self.ty(Type::Tuple(Rc::from(out))))
    }

    /// What going through a value gives each time.
    fn each(&mut self, of: Ty) -> Read<Ty> {
        let shown = self.shown(of)?;
        match self.types[shown as usize].clone() {
            Type::Any => return Ok(ANY),
            Type::Away | Type::Lent(_) => return Ok(shown),
            Type::Dark => return Ok(DARK),
            Type::String | Type::Text(_) => return Ok(STRING),
            Type::Tuple(slots) => return Ok(self.unite(slots.iter().map(|(_, one)| *one).collect())),
            Type::Listed(_) => {
                let list = self.arrayed(shown)?;
                return Ok(if let Type::Instance(_, args) = &self.types[list as usize] { args[0] } else { DARK });
            }
            Type::Union(list) => {
                let mut each = Vec::new();
                for one in list.iter().filter(|one| **one != UNDEFINED) {
                    each.push(self.each(*one)?);
                }
                return Ok(self.unite(each));
            }
            _ => {}
        }
        for name in ["Iterable", "AsyncIterable"] {
            let name = self.name(name);
            let Some(iterable) = self.decl(GLOBAL, name)? else { continue };
            match self.seen_as(shown, iterable)? {
                Seen::Yes(args) => return Ok(args[0]),
                Seen::Dark => return Ok(DARK),
                Seen::No => {}
            }
        }
        // A class with its own [Symbol.iterator]().
        for name in [self.common.iterator, self.common.async_iterator] {
            let found = self.find(shown, name)?;
            if found.there != Some(true) {
                continue;
            }
            let given = self.given_by(found.ty)?;
            for name in ["Iterator", "AsyncIterator"] {
                let name = self.name(name);
                let Some(iterator) = self.decl(GLOBAL, name)? else { continue };
                if let Seen::Yes(args) = self.seen_as(given, iterator)? {
                    return Ok(args[0]);
                }
            }
        }
        Ok(DARK)
    }

    /// What calling a function without type parameters gives, when all its overloads give the same.
    fn given_by(&mut self, of: Ty) -> Read<Ty> {
        let Some(forms) = self.forms(of, false)? else { return Ok(DARK) };
        let mut out = Vec::new();
        for form in &forms {
            out.push(self.gives(form)?);
        }
        out.dedup();
        Ok(if let [one] = out[..] { one } else { DARK })
    }

    /// The type arguments `decl` has among the types a type is declared from.
    fn seen_as(&mut self, of: Ty, decl: DeclId) -> Read<Seen> {
        let shown = self.shown(of)?;
        match self.types[shown as usize] {
            Type::Dark => return Ok(Seen::Dark),
            // It may be made from what the language has, not from what is declared here.
            Type::Away | Type::Lent(_) => return Ok(if self.decls[decl as usize].file == GLOBAL { Seen::Dark } else { Seen::No }),
            Type::Instance(own, ref args) if own == decl => return Ok(Seen::Yes(args.clone())),
            _ => {}
        }
        self.keep(Key::Seen(shown, decl), |rules| rules.seen_read(shown, decl))
    }

    fn seen_read(&mut self, of: Ty, decl: DeclId) -> Read<Seen> {
        match self.types[of as usize].clone() {
            Type::Instance(own, args) => {
                let parts = self.decls[own as usize].parts.clone();
                let mut dark = false;
                for (at, part) in parts.iter().enumerate() {
                    let bases: Vec<Base> = match &part.kind {
                        Kind::Class { base, .. } => vec![*base],
                        Kind::Interface { faces, .. } => faces.iter().map(|face| Base::Type(*face)).collect(),
                        _ => Vec::new(),
                    };
                    for base in bases.into_iter().filter(|base| !matches!(base, Base::None)) {
                        let env = self.part_env(own, at, &args);
                        let base = self.base(base, env)?;
                        match self.seen_as(base, decl)? {
                            Seen::Yes(args) => {
                                let env = self.env(vec![(THIS_VAR, of)]);
                                return Ok(Seen::Yes(args.iter().map(|arg| self.replace(*arg, env)).collect()));
                            }
                            Seen::Dark => dark = true,
                            Seen::No => {}
                        }
                    }
                }
                Ok(if dark { Seen::Dark } else { Seen::No })
            }
            Type::Tuple(slots) => {
                let each = self.unite(slots.iter().map(|(_, one)| *one).collect());
                let list = self.global("Array", vec![each])?;
                self.seen_as(list, decl)
            }
            Type::Listed(_) => {
                let list = self.arrayed(of)?;
                self.seen_as(list, decl)
            }
            Type::String | Type::Text(_) => {
                let text = self.global("String", Vec::new())?;
                self.seen_as(text, decl)
            }
            Type::Both(list) => {
                let mut dark = false;
                for one in list.iter() {
                    match self.seen_as(*one, decl)? {
                        Seen::Yes(args) => return Ok(Seen::Yes(args)),
                        Seen::Dark => dark = true,
                        Seen::No => {}
                    }
                }
                Ok(if dark { Seen::Dark } else { Seen::No })
            }
            Type::Var(_) | Type::At(..) | Type::Awaited(_) => {
                let bound = self.bound(of)?;
                if bound == of { Ok(Seen::Dark) } else { self.seen_as(bound, decl) }
            }
            Type::Rest(..) => Ok(Seen::No),
            _ => Ok(Seen::No),
        }
    }

    // --- calls ---

    /// The ways to call a value, or to use `new` on it. None when not known.
    fn forms(&mut self, of: Ty, new: bool) -> Read<Option<Vec<Form>>> {
        let shown = self.shown(of)?;
        let plain = |rules: &Self, sigs: &[SigId], env: Env| sigs.iter().map(|&sig| Form { sig: Some(sig), env, made: None, vars: rules.sigs[sig as usize].vars.clone(), dark: false }).collect::<Vec<_>>();
        Ok(match self.types[shown as usize].clone() {
            Type::Dark | Type::Away | Type::Lent(_) | Type::Any => None,
            Type::Fn(sigs, env) if !new => Some(plain(self, &sigs, env)),
            Type::New(sigs, env) if new => Some(plain(self, &sigs, env)),
            Type::Function(decl) => {
                let sigs: Vec<SigId> = self.decls[decl as usize].parts.iter().filter_map(|part| if let Kind::Function(sig) = part.kind { sig } else { None }).collect();
                Some(if new { Vec::new() } else { plain(self, &sigs, 0) })
            }
            Type::Side(decl) if new => {
                let vars = self.own_vars(decl);
                let own: Vec<Ty> = vars.iter().map(|var| self.ty(Type::Var(*var))).collect();
                let made = self.ty(Type::Instance(decl, Rc::from(own.clone())));
                let Some(makers) = self.makers(decl, &own, 0)? else {
                    // Whatever it takes, it makes an instance of the class.
                    let made = self.ty(Type::Instance(decl, Rc::from(vec![DARK; own.len()])));
                    return Ok(Some(vec![Form { sig: None, env: 0, made: Some(made), vars: self.empty.clone(), dark: true }]));
                };
                Some(makers.into_iter().map(|(sig, env)| Form { sig, env, made: Some(made), vars: vars.clone(), dark: false }).collect())
            }
            Type::Both(list) => {
                let mut out = Vec::new();
                for one in list.iter() {
                    match self.forms(*one, new)? {
                        Some(forms) => out.extend(forms),
                        None => return Ok(None),
                    }
                }
                Some(out)
            }
            Type::Var(_) | Type::At(..) | Type::Awaited(_) => {
                let bound = self.bound(shown)?;
                if bound == shown { None } else { self.forms(bound, new)? }
            }
            Type::Instance(..) | Type::Shape(..) => {
                let found = self.find(shown, if new { self.common.new } else { self.common.call })?;
                match (found.there, self.types[found.ty as usize].clone()) {
                    (Some(true), Type::Fn(sigs, env)) => Some(plain(self, &sigs, env)),
                    (Some(false), _) => Some(Vec::new()),
                    _ => None,
                }
            }
            _ => Some(Vec::new()),
        })
    }

    /// Constructors of a class, its own or those of its base. None when the base is not known.
    fn makers(&mut self, decl: DeclId, args: &[Ty], depth: u8) -> Read<Option<Vec<(Option<SigId>, Env)>>> {
        let parts = self.decls[decl as usize].parts.clone();
        for (at, part) in parts.iter().enumerate() {
            let Kind::Class { lines, base, .. } = &part.kind else { continue };
            let env = self.part_env(decl, at, args);
            if let Some(lines) = lines.get(&(false, self.common.constructor)) {
                let mut sigs = Vec::new();
                for &line in lines {
                    if let What::Method(sig) = self.line(line).what {
                        let own = self.composed_sigs(&[sig], 0, env);
                        sigs.push((Some(sig), own));
                    }
                }
                return Ok(Some(sigs));
            }
            if matches!(base, Base::None) || depth > 20 {
                break;
            }
            let base = self.base(*base, env)?;
            return match self.types[base as usize].clone() {
                Type::Instance(decl, args) => self.makers(decl, &args, depth + 1),
                _ => Ok(None),
            };
        }
        Ok(Some(vec![(None, 0)]))
    }

    /// What a way to call gives, with its type parameters open.
    fn gives(&mut self, form: &Form) -> Read<Ty> {
        match (form.made, form.sig) {
            (Some(made), _) => Ok(made),
            (None, Some(sig)) => self.returns(sig, form.env),
            (None, None) => Ok(DARK),
        }
    }

    fn returns(&mut self, sig: SigId, env: Env) -> Read<Ty> {
        let of = self.sigs[sig as usize].clone();
        match &of.returns {
            Returns::Dark => Ok(DARK),
            Returns::Written(ty) => self.closed(*ty, env),
            Returns::Tells(_, asserts, _) => Ok(if *asserts { UNDEFINED } else { BOOLEAN }),
            Returns::Values { asynchronous, generator, values, .. } => {
                let own = self.keep(Key::Returns(sig), |rules| {
                    let mut each = Vec::new();
                    for value in values {
                        each.push(rules.value(*value)?);
                    }
                    let whole = if each.is_empty() { UNDEFINED } else { rules.reduced(each)? };
                    match (asynchronous, generator) {
                        (_, true) => rules.global(if *asynchronous { "AsyncGenerator" } else { "Generator" }, vec![whole, ANY, ANY]),
                        (true, _) => {
                            let whole = rules.awaited(whole)?;
                            rules.global("Promise", vec![whole])
                        }
                        _ => Ok(whole),
                    }
                })?;
                Ok(self.replace(own, env))
            }
        }
    }

    /// The type of parameter `at` of a signature. None when it takes no such argument.
    fn param(&mut self, sig: SigId, env: Env, at: usize) -> Read<Option<Ty>> {
        let of = self.sigs[sig as usize].clone();
        let rest = of.params.last().is_some_and(|last| last.rest);
        if at + usize::from(rest) < of.params.len() || (at < of.params.len() && !rest) {
            let own = self.param_own(sig, at, env)?;
            return Ok(Some(own));
        }
        if !rest {
            return Ok(None);
        }
        let first = of.params.len() - 1;
        let list = self.param_own(sig, first, env)?;
        if self.is_open(list)? {
            return Ok(Some(self.ty(Type::At(list, NUMBER))));
        }
        self.nth_of(list, (at - first) as u32).map(Some)
    }

    /// The type written on a parameter, or the one it gets from what the function is written for.
    fn param_own(&mut self, sig: SigId, at: usize, env: Env) -> Read<Ty> {
        let of = self.sigs[sig as usize].clone();
        match of.params[at].ty {
            Some(ty) => self.closed(ty, env),
            None => {
                let own = self.keep(Key::Param(sig, at as u32), |rules| rules.param_read(sig, at))?;
                Ok(self.replace(own, env))
            }
        }
    }

    fn param_read(&mut self, sig: SigId, at: usize) -> Read<Ty> {
        let of = self.sigs[sig as usize].clone();
        let given = match self.wanted(of.block, &of.wanted)? {
            Some(wanted) => self.taken_from(wanted, &of, at)?,
            None => None,
        };
        match (given, of.params[at].default) {
            (Some(given), _) => Ok(given),
            (None, Some(default)) => self.value(default),
            (None, None) => Ok(ANY),
        }
    }

    /// Parameter `at` of a function value, from the type it is written for.
    fn taken_from(&mut self, wanted: Ty, of: &Sig, at: usize) -> Read<Option<Ty>> {
        let shown = self.shown(wanted)?;
        let list: Vec<Ty> = match self.types[shown as usize].clone() {
            Type::Union(list) => list.to_vec(),
            Type::Away | Type::Lent(_) => return Ok(Some(shown)),
            Type::Dark => return Ok(Some(DARK)),
            _ => vec![shown],
        };
        let needed = of.params.iter().filter(|param| !param.optional && !param.rest).count();
        let mut out: Vec<Ty> = Vec::new();
        let mut dark = false;
        for one in list.into_iter().filter(|one| *one != UNDEFINED) {
            let Some(forms) = self.forms(one, false)? else {
                dark |= one != ANY;
                continue;
            };
            for form in forms {
                let Some(sig) = form.sig.filter(|sig| self.most(*sig).is_none_or(|most| most >= needed)) else { continue };
                let ty = if of.params[at].rest {
                    let mut slots = Vec::new();
                    let count = self.sigs[sig as usize].params.len();
                    for place in at..count {
                        let many = self.sigs[sig as usize].params[place].rest;
                        if let Some(ty) = self.param(sig, form.env, place)? {
                            slots.push((if many { Slot::Many } else { Slot::One }, ty));
                        }
                    }
                    self.ty(Type::Tuple(Rc::from(slots)))
                } else {
                    // One it is not given is undefined.
                    self.param(sig, form.env, at)?.unwrap_or(UNDEFINED)
                };
                // A type parameter of the function type itself is within its bound.
                if !out.contains(&ty) {
                    out.push(ty);
                }
            }
        }
        Ok(match out[..] {
            [] if dark => Some(DARK),
            [] => None,
            [one] => Some(one),
            // Overloads give the parameter what each of them gives.
            _ => Some(self.unite(out)),
        })
    }

    /// The most arguments a signature takes. None: any number.
    fn most(&self, sig: SigId) -> Option<usize> {
        let params = &self.sigs[sig as usize].params;
        if params.last().is_some_and(|last| last.rest) { None } else { Some(params.len()) }
    }

    /// The type something is written for. None when nothing says.
    fn wanted(&mut self, block: BlockId, wanted: &Wanted) -> Read<Option<Ty>> {
        Ok(match wanted {
            Wanted::Nothing => None,
            Wanted::Argument(call, at) => {
                let call = self.piece(block, *call);
                Some(self.argument(call, *at)?)
            }
            Wanted::Member(name, of) => {
                let Some(of) = self.wanted(block, of)? else { return Ok(None) };
                let shown = self.shown(of)?;
                let list: Vec<Ty> = match self.types[shown as usize].clone() {
                    Type::Union(list) => list.to_vec(),
                    _ => vec![shown],
                };
                let (mut out, mut dark) = (Vec::new(), false);
                for one in list {
                    if self.is_simple(one) {
                        continue;
                    }
                    let found = self.find(one, *name)?;
                    match found.there {
                        Some(true) => out.push(found.ty),
                        Some(false) => {}
                        None => dark = true,
                    }
                }
                match (out.is_empty(), dark) {
                    (true, true) => Some(DARK),
                    (true, false) => None,
                    _ => Some(self.unite(out)),
                }
            }
            Wanted::Element(at, of) => {
                let Some(of) = self.wanted(block, of)? else { return Ok(None) };
                let shown = self.shown(of)?;
                let list: Vec<Ty> = match self.types[shown as usize].clone() {
                    Type::Union(list) => list.iter().copied().filter(|one| !self.is_simple(*one)).collect(),
                    _ => vec![shown],
                };
                let mut out = Vec::new();
                for one in list {
                    let one = if let Type::Tuple(_) = self.types[one as usize] { self.nth_of(one, *at)? } else { self.each(one)? };
                    out.push(one);
                }
                if out.is_empty() { None } else { Some(self.unite(out)) }
            }
            Wanted::ReturnOf(func) => {
                let func = self.piece(block, *func);
                let Value::Func(sig) = self.values[func as usize] else { return Ok(None) };
                let of = self.sigs[sig as usize].clone();
                let Some(wanted) = self.wanted(block, &of.wanted)? else { return Ok(None) };
                let shown = self.shown(wanted)?;
                if shown == DARK {
                    return Ok(Some(DARK));
                }
                let list: Vec<Ty> = match self.types[shown as usize].clone() {
                    Type::Union(list) => list.to_vec(),
                    _ => vec![shown],
                };
                let mut out = Vec::new();
                for one in list.into_iter().filter(|one| *one != UNDEFINED) {
                    for form in self.forms(one, false)?.unwrap_or_default() {
                        let ty = self.gives(&form)?;
                        out.push(if matches!(of.returns, Returns::Values { asynchronous: true, .. }) { self.awaited(ty)? } else { ty });
                    }
                }
                if out.is_empty() { None } else { Some(self.unite(out)) }
            }
            Wanted::Type(ty) => Some(self.closed(*ty, 0)?),
            Wanted::Like(value) => Some(self.value(*value)?),
            Wanted::Attribute(name, component) => {
                match self.props(*component)? {
                    Some(props) => {
                        let found = self.find(props, *name)?;
                        if found.there == Some(true) { Some(found.ty) } else { Some(DARK) }
                    }
                    None => Some(DARK),
                }
            }
        })
    }

    /// The type argument `at` of a call is written for.
    fn argument(&mut self, call: ValueId, at: u32) -> Read<Ty> {
        self.keep(Key::Argument(call, at), |rules| {
            // What a function tells of its parameters is known only once they have their types.
            let given = rules.call_of(call).given.get(at as usize).map(|(_, given)| rules.itself(*given));
            let tells = given.is_some_and(|given| matches!(rules.values[given as usize], Value::Func(sig) if rules.may_tell(sig)));
            let choice = rules.choice_by(call, !tells)?;
            rules.argument_in(call, &choice, at)
        })
    }

    /// The value a piece stands for.
    fn itself(&mut self, value: ValueId) -> ValueId {
        let mut value = value;
        while let Value::Piece(n) = self.values[value as usize] {
            value = self.piece(self.value_block[value as usize], n);
        }
        value
    }

    fn may_tell(&self, sig: SigId) -> bool {
        matches!(&self.sigs[sig as usize].returns, Returns::Values { tells, .. } if !tells.is_empty())
    }

    /// What a function whose result has no written type says of a parameter when it is true, as the compiler finds it: only then is the parameter that. DARK: not known.
    fn told(&mut self, sig: SigId) -> Read<Option<(i32, Ty)>> {
        let of = self.sigs[sig as usize].clone();
        let Returns::Values { values, tells, .. } = &of.returns else { return Ok(None) };
        for (nth, &(at, yes, no)) in tells.iter().enumerate() {
            let told = self.keep(Key::Told(sig, nth as u32), |rules| rules.told_by(of.block, values[0], yes, no))?;
            if told != NEVER {
                return Ok(Some((at, told)));
            }
        }
        Ok(None)
    }

    fn told_by(&mut self, block: BlockId, result: ValueId, yes: ValueId, no: ValueId) -> Read<Ty> {
        let (Value::Checked(_, param), Value::Checked(guards, _)) = (self.values[yes as usize].clone(), self.values[no as usize].clone()) else { return Ok(NEVER) };
        let own = self.value(param)?;
        let own = self.shown(own)?;
        let is_test = self.is_test(result, 0)?;
        if own == BOOLEAN || is_test == Some(false) {
            return Ok(NEVER);
        }
        let told = self.value(yes)?;
        let told = self.shown(told)?;
        if told == own && own != DARK {
            return Ok(NEVER);
        }
        // When the result is false, nothing of that may be left.
        let mut left = told;
        for guard in guards.iter() {
            left = self.narrowed(block, left, guard, true)?;
        }
        Ok(match self.shown(left)? {
            _ if own == DARK || told == DARK || is_test.is_none() => DARK,
            NEVER => told,
            DARK => DARK,
            _ => NEVER,
        })
    }

    /// Whether a value is a boolean, whatever its parts are.
    fn is_test(&mut self, value: ValueId, depth: u8) -> Read<Option<bool>> {
        let value = self.itself(value);
        Ok(match self.values[value as usize].clone() {
            Value::And(one, other) if depth < 20 => {
                let ty = self.value(one)?;
                let ty = self.shown(ty)?;
                // Of a value that is always true nothing is left on the way that it is not.
                let first = if self.members_of(ty).iter().all(|one| self.truth(*one) == Some(true)) { Some(true) } else { self.is_test(one, depth + 1)? };
                if first == Some(true) { self.is_test(other, depth + 1)? } else { first }
            }
            Value::Or(one, other) if depth < 20 => {
                let first = self.is_test(one, depth + 1)?;
                if first == Some(true) { self.is_test(other, depth + 1)? } else { first }
            }
            _ => {
                let ty = self.value(value)?;
                let ty = self.shown(ty)?;
                if ty == DARK { None } else { Some(self.members_of(ty).iter().all(|one| matches!(*one, TRUE | FALSE))) }
            }
        })
    }

    fn argument_of(&mut self, call: ValueId, form: &Form, at: u32) -> Read<Ty> {
        let Some(sig) = form.sig else { return Ok(if form.dark { DARK } else { ANY }) };
        Ok(self.param_filled(call, form, sig, at as usize, at)?.unwrap_or(ANY))
    }

    /// What argument `at` must be, with what the arguments say of the type parameters (`filled`).
    fn param_filled(&mut self, call: ValueId, form: &Form, sig: SigId, at: usize, stage: u32) -> Read<Option<Ty>> {
        let params = &self.sigs[sig as usize].params;
        let first = params.len().saturating_sub(1);
        if at >= first && params.last().is_some_and(|last| last.rest) {
            let list = self.param_own(sig, first, form.env)?;
            if form.vars.iter().any(|var| self.mentions(list, *var)) {
                // Which item of the list it is shows only once they are known.
                let list = self.filled(call, form, list, stage)?;
                return self.nth_of(list, (at - first) as u32).map(Some);
            }
        }
        match self.param(sig, form.env, at)? {
            Some(ty) => self.filled(call, form, ty, stage).map(Some),
            None => Ok(None),
        }
    }

    fn argument_in(&mut self, call: ValueId, choice: &Choice, at: u32) -> Read<Ty> {
        match choice {
            Choice::Dark => Ok(DARK),
            Choice::Any => Ok(ANY),
            Choice::One(form) => self.argument_of(call, form, at),
            Choice::Among(forms) => {
                let mut each = Vec::new();
                for form in forms {
                    each.push(self.argument_of(call, form, at)?);
                }
                self.agreed(&each)
            }
            Choice::Each(list) => {
                let mut out = Vec::new();
                for one in list {
                    let ty = self.argument_in(call, one, at)?;
                    if !out.contains(&ty) {
                        out.push(ty);
                    }
                }
                // It must be right for each of them: a function in it takes what any of them gives.
                Ok(match out[..] {
                    [one] => one,
                    _ if out.is_empty() || out.contains(&DARK) => DARK,
                    _ => self.ty(Type::Both(Rc::from(out))),
                })
            }
        }
    }

    /// A type with the type parameters of a call replaced by what its arguments say. Those written for the parameter types themselves count only before argument `stage`.
    fn filled(&mut self, call: ValueId, form: &Form, ty: Ty, stage: u32) -> Read<Ty> {
        let mut pairs = Vec::new();
        for &var in form.vars.iter() {
            if self.mentions(ty, var) {
                pairs.push((var, self.inferred(call, form, var, stage)?));
            }
        }
        let env = self.env(pairs);
        Ok(self.replace(ty, env))
    }

    fn call_of(&self, call: ValueId) -> Rc<Call> {
        match &self.values[call as usize] {
            Value::Call(of) => of.clone(),
            _ => Rc::new(Call { callee: call, new: false, types: Vec::new(), given: Vec::new() }),
        }
    }

    /// The value a call gives type parameter `var` of one way to call.
    fn inferred(&mut self, call: ValueId, form: &Form, var: Var, stage: u32) -> Read<Ty> {
        self.keep(Key::Inferred(call, var, form.env, stage), |rules| rules.inferred_read(call, form, var, stage))
    }

    fn inferred_read(&mut self, call: ValueId, form: &Form, var: Var, stage: u32) -> Read<Ty> {
        let of = self.call_of(call);
        let place = form.vars.iter().position(|one| *one == var).unwrap_or(0);
        if let Some(given) = of.types.get(place) {
            return self.closed(*given, 0);
        }
        if of.types.is_empty()
            && let Some(sig) = form.sig
        {
            let mut found = Inferred::default();
            // Arguments whose own type waits for this call come after the others.
            for waiting in [false, true] {
                for (at, (spread, given)) in of.given.iter().enumerate() {
                    if waiting && at as u32 >= stage {
                        break;
                    }
                    let rest = self.sigs[sig as usize].params.last().is_some_and(|last| last.rest);
                    let first = self.sigs[sig as usize].params.len() - usize::from(rest);
                    if rest && at >= first {
                        // The arguments from here on are one list.
                        let list = self.param_own(sig, first, form.env)?;
                        if at > first && self.is_whole(list)? {
                            break;
                        }
                        if self.is_whole(list)? {
                            if !self.mentions(list, var) {
                                break;
                            }
                            let mut slots = Vec::new();
                            for (at, (spread, given)) in of.given.iter().enumerate().skip(first) {
                                if self.waits(*given, call, 0) && (!waiting || at as u32 >= stage) {
                                    slots.push((Slot::One, DARK));
                                    continue;
                                }
                                let ty = self.value(*given)?;
                                if *spread { self.spread(ty, &mut slots)? } else { slots.push((Slot::One, ty)) }
                            }
                            let list_given = self.ty(Type::Tuple(Rc::from(slots)));
                            self.infer(list, list_given, var, &mut found, false, 0)?;
                            break;
                        }
                    }
                    if self.waits(*given, call, 0) != waiting {
                        continue;
                    }
                    let Some(param) = self.param(sig, form.env, at)? else { break };
                    if !self.mentions(param, var) {
                        continue;
                    }
                    let ty = self.value(*given)?;
                    let ty = if *spread { self.each(ty)? } else { ty };
                    self.infer(param, ty, var, &mut found, false, 0)?;
                }
            }
            if let Some(given) = self.settled(&found)? {
                return Ok(given);
            }
        }
        // Nothing says: its default, or what it is within.
        let info = &self.vars[var as usize];
        match (info.default, info.bound) {
            (Some(default), _) => {
                let ty = self.closed(default, form.env)?;
                self.filled_others(call, form, ty, var, stage)
            }
            (None, Some(bound)) => {
                let ty = self.closed(bound, form.env)?;
                self.filled_others(call, form, ty, var, stage)
            }
            (None, None) => Ok(UNKNOWN),
        }
    }

    fn filled_others(&mut self, call: ValueId, form: &Form, ty: Ty, var: Var, stage: u32) -> Read<Ty> {
        // A bound may name the type parameter itself.
        let env = self.env(vec![(var, ANY)]);
        let ty = self.replace(ty, env);
        self.filled(call, form, ty, stage)
    }

    /// Whether a rest parameter's type is a type parameter or depends on one as a whole, not a list of items.
    fn is_whole(&mut self, list: Ty) -> Read<bool> {
        if self.is_open(list)? {
            return Ok(true);
        }
        let shown = self.shown(list)?;
        Ok(shown == DARK && !self.facts[list as usize].vars.is_empty())
    }

    /// Whether the type of an argument waits for what the call wants: a function in it has parameters without types.
    fn waits(&mut self, value: ValueId, call: ValueId, depth: u8) -> bool {
        if depth > 8 {
            return false;
        }
        let block = self.value_block[value as usize];
        match self.values[value as usize].clone() {
            Value::Piece(n) => {
                let piece = self.piece(block, n);
                self.waits(piece, call, depth + 1)
            }
            Value::Func(sig) => {
                let of = self.sigs[sig as usize].clone();
                if !self.rooted(block, &of.wanted, call, 0) {
                    return false;
                }
                of.params.iter().any(|param| param.ty.is_none()) || matches!(&of.returns, Returns::Values { values, .. } if values.iter().any(|value| self.waits(*value, call, depth + 1)))
            }
            Value::Object(members) => members.iter().any(|held| self.waits(held.value, call, depth + 1)),
            Value::List(items) => items.iter().any(|(_, item)| self.waits(*item, call, depth + 1)),
            Value::Either(list) => list.iter().any(|one| self.waits(*one, call, depth + 1)),
            Value::Or(one, other) | Value::And(one, other) => self.waits(one, call, depth + 1) || self.waits(other, call, depth + 1),
            Value::Fixed(of) => self.waits(of, call, depth + 1),
            _ => false,
        }
    }

    /// Whether what something is written for comes from this call.
    fn rooted(&mut self, block: BlockId, wanted: &Wanted, call: ValueId, depth: u8) -> bool {
        match wanted {
            Wanted::Argument(of, _) => self.piece(block, *of) == call,
            Wanted::Member(_, of) | Wanted::Element(_, of) => self.rooted(block, of, call, depth),
            Wanted::ReturnOf(func) if depth < 8 => {
                let func = self.piece(block, *func);
                match self.values[func as usize] {
                    Value::Func(sig) => {
                        let of = self.sigs[sig as usize].clone();
                        self.rooted(block, &of.wanted, call, depth + 1)
                    }
                    _ => false,
                }
            }
            _ => false,
        }
    }

    /// The overload a call uses.
    fn choice(&mut self, call: ValueId) -> Read<Rc<Choice>> {
        self.choice_by(call, true)
    }

    /// `told`: by what function arguments tell of their parameters, too.
    fn choice_by(&mut self, call: ValueId, told: bool) -> Read<Rc<Choice>> {
        self.keep(if told { Key::Choice(call) } else { Key::First(call) }, |rules| {
            let of = rules.call_of(call);
            let callee = rules.value(of.callee)?;
            Ok(Rc::new(rules.choose(call, &of, callee, told)?))
        })
    }

    fn choose(&mut self, call: ValueId, of: &Call, callee: Ty, told: bool) -> Read<Choice> {
        let shown = self.shown(callee)?;
        if let Type::Union(list) = self.types[shown as usize].clone() {
            let mut each = Vec::new();
            for one in list.iter().filter(|one| **one != UNDEFINED) {
                each.push(self.choose(call, of, *one, told)?);
            }
            return Ok(if each.len() == 1 { each.remove(0) } else { Choice::Each(each) });
        }
        if shown == ANY {
            return Ok(Choice::Any);
        }
        let Some(forms) = self.forms(shown, of.new)? else { return Ok(Choice::Dark) };
        let count = of.given.len();
        let spread = of.given.iter().position(|(spread, _)| *spread);
        let mut fitting: Vec<Form> = Vec::new();
        for form in forms {
            if !of.types.is_empty() && (of.types.len() > form.vars.len() || form.vars[of.types.len()..].iter().any(|var| self.vars[*var as usize].default.is_none())) {
                continue;
            }
            if let Some(sig) = form.sig {
                let own = self.sigs[sig as usize].clone();
                let needed = own.params.iter().filter(|param| !param.optional && !param.rest).count();
                let enough = count >= needed || spread.is_some() || self.fills(&own, count, form.env)?;
                if !enough || self.most(sig).is_some_and(|most| spread.unwrap_or(count) > most) {
                    continue;
                }
            }
            fitting.push(form);
        }
        if let [_] = fitting[..] {
            return Ok(Choice::One(fitting.remove(0)));
        }
        // The first whose parameters take the arguments. One not known before it may be the one: then all must give the same.
        let mut left: Vec<Form> = Vec::new();
        for form in fitting {
            match self.takes(call, of, &form, told)? {
                Some(true) => {
                    left.push(form);
                    break;
                }
                None => left.push(form),
                Some(false) => {}
            }
        }
        Ok(match left.len() {
            0 => Choice::Dark,
            1 => Choice::One(left.remove(0)),
            _ => Choice::Among(left),
        })
    }

    /// The one type these are, but for undefined.
    fn agreed(&mut self, list: &[Ty]) -> Read<Ty> {
        let mut same = None;
        for &one in list {
            let full = self.filled_type(one, 0)?;
            if full == DARK || same.is_some_and(|same| same != full) {
                return Ok(DARK);
            }
            same = Some(full);
        }
        Ok(if same.is_some() { list[0] } else { DARK })
    }

    /// A type without undefined, also in what it is made of.
    fn filled_type(&mut self, of: Ty, depth: u8) -> Read<Ty> {
        let shown = self.shown(of)?;
        Ok(match self.types[shown as usize].clone() {
            Type::Union(list) => {
                let mut out = Vec::new();
                for one in list.iter().filter(|one| **one != UNDEFINED) {
                    out.push(self.filled_type(*one, depth)?);
                }
                self.unite(out)
            }
            Type::Instance(decl, args) if depth < COMPARED => {
                let mut out = Vec::new();
                for arg in args.iter() {
                    out.push(self.filled_type(*arg, depth + 1)?);
                }
                self.ty(Type::Instance(decl, Rc::from(out)))
            }
            _ => shown,
        })
    }

    /// Whether the parameters a call leaves out may be left out: their types allow undefined.
    fn fills(&mut self, of: &Sig, count: usize, env: Env) -> Read<bool> {
        for param in of.params[count.min(of.params.len())..].iter().filter(|param| !param.optional && !param.rest) {
            let Some(ty) = param.ty else { return Ok(false) };
            let ty = self.closed(ty, env)?;
            let shown = self.shown(ty)?;
            let empty = match &self.types[shown as usize] {
                Type::Undefined | Type::Any | Type::Unknown => true,
                Type::Union(list) => list.contains(&UNDEFINED),
                _ => false,
            };
            if !empty {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether the parameters of an overload take the arguments of a call.
    fn takes(&mut self, call: ValueId, of: &Call, form: &Form, told: bool) -> Read<Option<bool>> {
        let Some(sig) = form.sig else { return Ok(if form.dark { None } else { Some(true) }) };
        let mut whole = Some(true);
        // The type parameters as the arguments say, within their bounds.
        for &var in form.vars.iter() {
            let Some(bound) = self.vars[var as usize].bound else { continue };
            let given = self.inferred(call, form, var, 0)?;
            let bound = self.closed(bound, form.env)?;
            let bound = self.filled_others(call, form, bound, var, 0)?;
            if self.fits(given, bound, 0)? == Some(false) {
                return Ok(Some(false));
            }
        }
        for (at, (spread, given)) in of.given.iter().enumerate() {
            if *spread {
                whole = None;
                break;
            }
            let Some(param) = self.param_filled(call, form, sig, at, 0)? else { return Ok(Some(false)) };
            let fits = if self.waits(*given, call, 0) { self.takes_function(*given, param, told)? } else {
                let ty = self.value(*given)?;
                self.fits(ty, param, 0)?
            };
            match fits {
                Some(true) => {}
                Some(false) => return Ok(Some(false)),
                None => whole = None,
            }
        }
        Ok(whole)
    }

    /// Whether a parameter may take a function whose own types wait for it: by how many parameters it has.
    fn takes_function(&mut self, given: ValueId, param: Ty, told: bool) -> Read<Option<bool>> {
        let value = self.itself(given);
        let shown = self.shown(param)?;
        if matches!(shown, ANY | UNKNOWN) {
            return Ok(Some(true));
        }
        let list: Vec<Ty> = match self.types[shown as usize].clone() {
            Type::Union(list) => list.to_vec(),
            _ => vec![shown],
        };
        let Value::Func(sig) = self.values[value as usize] else {
            // An object or list with functions in it: not a function or a simple value.
            let taken = list.iter().any(|one| !self.is_simple(*one) && !matches!(self.types[*one as usize], Type::Fn(..) | Type::New(..)));
            return Ok(if taken { None } else { Some(false) });
        };
        let needed = self.sigs[sig as usize].params.iter().filter(|param| !param.optional && !param.rest).count();
        let tells = matches!(self.sigs[sig as usize].returns, Returns::Tells(..));
        let mut dark = false;
        for one in list {
            let Some(forms) = self.forms(one, false)? else {
                dark = true;
                continue;
            };
            for form in forms {
                let Some(target) = form.sig else { continue };
                // A function that does not say what its argument is cannot stand for one that does.
                if let Returns::Tells(at, ..) = self.sigs[target as usize].returns
                    && !tells
                    && (told || !self.may_tell(sig))
                {
                    match self.told(sig)? {
                        Some((_, DARK)) => {
                            dark = true;
                            continue;
                        }
                        Some((own, _)) if own == at => {}
                        _ => continue,
                    }
                }
                if self.most(target).is_none_or(|most| most >= needed) {
                    return Ok(Some(true));
                }
            }
            if self.types[one as usize] == Type::Object || matches!(self.types[one as usize], Type::Instance(decl, _) if self.is_global(decl, "Function") || self.is_global(decl, "Object")) {
                return Ok(Some(true));
            }
        }
        Ok(if dark { None } else { Some(false) })
    }

    /// The type a call gives.
    fn called(&mut self, call: ValueId) -> Read<Ty> {
        let of = self.call_of(call);
        let callee = self.value(of.callee)?;
        if self.is_away(callee) {
            // Only what it is given can bring something of the repository into it.
            let mut given = vec![callee];
            for node in &of.types {
                given.push(self.closed(*node, 0)?);
            }
            for (_, value) in &of.given {
                let ty = self.value(*value)?;
                // A path may be to a file of the repository: `jest.requireActual('./own')`.
                given.push(if matches!(self.types[ty as usize], Type::Text(path) if self.text(path).starts_with('.')) { DARK } else { ty });
            }
            return Ok(self.lent(given));
        }
        if let Some(ty) = self.called_through(&of)? {
            return Ok(ty);
        }
        let choice = self.choice(call)?;
        self.result(call, &choice)
    }

    /// `f.bind(x)`, `f.call(x, ..)` and `f.apply(x, ..)` of a function.
    fn called_through(&mut self, of: &Call) -> Read<Option<Ty>> {
        let Value::Prop(name, func) = self.values[of.callee as usize] else { return Ok(None) };
        let bind = name == self.common.bind;
        if !(bind || name == self.common.direct || name == self.common.apply) || of.new {
            return Ok(None);
        }
        let ty = self.value(func)?;
        let shown = self.shown(ty)?;
        if !matches!(self.types[shown as usize], Type::Fn(..) | Type::Function(_)) || self.taken(func, name)?.defs.first().is_some() {
            return Ok(None);
        }
        if bind && of.given.len() < 2 {
            return Ok(Some(shown));
        }
        // Of several overloads the last is what is known.
        let Some(form) = self.forms(shown, false)?.and_then(|mut forms| forms.pop()).filter(|form| form.vars.is_empty()) else { return Ok(Some(DARK)) };
        let gives = self.gives(&form)?;
        Ok(Some(if bind { self.global("$Bound", vec![gives])? } else { gives }))
    }

    fn result(&mut self, call: ValueId, choice: &Choice) -> Read<Ty> {
        match choice {
            Choice::Dark => {
                // Whichever constructor `new` uses, it makes an instance of the class.
                let of = self.call_of(call);
                let shown = if of.new { self.value(of.callee)? } else { DARK };
                let shown = self.shown(shown)?;
                let Type::Side(decl) = self.types[shown as usize] else { return Ok(DARK) };
                let mut args = vec![DARK; self.own_vars(decl).len()];
                for (arg, ty) in args.iter_mut().zip(&of.types) {
                    *arg = self.close(*ty, 0);
                }
                Ok(self.ty(Type::Instance(decl, Rc::from(args))))
            }
            Choice::Any => Ok(ANY),
            Choice::One(form) => {
                let ty = self.gives(form)?;
                self.filled(call, form, ty, u32::MAX)
            }
            Choice::Among(forms) => {
                let mut each = Vec::new();
                for form in forms {
                    let ty = self.gives(form)?;
                    each.push(self.filled(call, form, ty, u32::MAX)?);
                }
                match self.agreed(&each)? {
                    DARK => self.result(call, &Choice::Dark),
                    ty => Ok(ty),
                }
            }
            Choice::Each(list) => {
                let mut out = Vec::new();
                for one in list {
                    out.push(self.result(call, one)?);
                }
                Ok(self.unite(out))
            }
        }
    }

    // --- inference ---

    /// The type an inference comes to. None when nothing was found.
    fn settled(&mut self, found: &Inferred) -> Read<Option<Ty>> {
        let Some(best) = found.given.iter().map(|(rank, ..)| *rank).min() else { return Ok(None) };
        let of = |against: bool| found.given.iter().filter(|(rank, other, _)| *rank == best && *other == against).map(|(_, _, ty)| *ty).collect::<Vec<Ty>>();
        let (from, against) = (of(false), of(true));
        let list = if from.is_empty() { against.clone() } else { from.clone() };
        if list.contains(&DARK) {
            return Ok(Some(DARK));
        }
        let mut one = list[0];
        for &other in &list[1..] {
            if one == other || other == UNDEFINED {
                continue;
            }
            if one == UNDEFINED {
                one = other;
                continue;
            }
            if self.is_unit(one) && self.is_unit(other) || self.is_simple(one) && self.is_simple(other) {
                one = self.unite(vec![one, other]);
                continue;
            }
            // The one the others are kinds of.
            let fits = if from.is_empty() { self.fits(other, one, 0)? } else { self.fits(one, other, 0)? };
            match fits {
                Some(true) => one = other,
                Some(false) => {}
                None => return Ok(Some(DARK)),
            }
        }
        Ok(Some(one))
    }

    /// A type of one value.
    fn is_unit(&self, of: Ty) -> bool {
        matches!(self.types[of as usize], Type::Text(_) | Type::Digits(_) | Type::True | Type::False | Type::Case(..) | Type::Undefined)
    }

    /// Looks for what `var` is where `target` must take `source`. `against`: the place takes the type instead of giving it, as a function's parameter does.
    fn infer(&mut self, target: Ty, source: Ty, var: Var, found: &mut Inferred, against: bool, depth: u8) -> Read<()> {
        if depth > 12 || !self.mentions(target, var) {
            return Ok(());
        }
        if self.types[target as usize] == Type::Var(var) {
            let source = self.taken_as(var, source)?;
            found.given.push((found.rank, against, source));
            return Ok(());
        }
        let shown_source = self.shown(source)?;
        if matches!(shown_source, DARK | ANY) {
            found.given.push((found.rank, against, shown_source));
            return Ok(());
        }
        // Two uses of one alias give their type arguments.
        if let (Type::Alias(one, args), Type::Alias(other, given)) = (self.types[target as usize].clone(), self.types[source as usize].clone())
            && one == other
        {
            for (arg, given) in args.iter().zip(given.iter()) {
                self.infer(*arg, *given, var, found, against, depth + 1)?;
            }
            return Ok(());
        }
        if let Type::Written(node, env) = self.types[target as usize].clone()
            && let Node::When(when) = self.nodes[node as usize].clone()
        {
            // One of the two it may be.
            for branch in [when.yes, when.no] {
                let branch = self.closed(branch, env)?;
                self.infer(branch, shown_source, var, found, against, depth + 1)?;
            }
            return Ok(());
        }
        let shown = self.shown(target)?;
        let source = shown_source;
        match self.types[shown as usize].clone() {
            Type::Var(one) if one == var => {
                let source = self.taken_as(var, source)?;
                found.given.push((found.rank, against, source));
            }
            Type::Awaited(inner) => self.infer(inner, source, var, found, against, depth + 1)?,
            Type::Union(list) => self.infer_union(&list, source, var, found, against, depth)?,
            Type::Both(list) => {
                for one in list.iter() {
                    self.infer(*one, source, var, found, against, depth + 1)?;
                }
            }
            Type::Instance(..) | Type::Shape(..) | Type::Fn(..) | Type::New(..) | Type::Tuple(_) if let Type::Union(sources) = self.types[source as usize].clone() => {
                for one in sources.iter().filter(|one| **one != UNDEFINED) {
                    self.infer(shown, *one, var, found, against, depth + 1)?;
                }
            }
            Type::Instance(decl, args) => match self.seen_as(source, decl)? {
                Seen::Yes(_) if self.narrows(source, decl, shown, var)? => self.infer_members(shown, source, var, found, against, depth)?,
                Seen::Yes(given) => {
                    for (arg, given) in args.iter().zip(given.iter()) {
                        self.infer(*arg, *given, var, found, against, depth + 1)?;
                    }
                }
                Seen::Dark => found.given.push((found.rank, against, DARK)),
                Seen::No => self.infer_members(shown, source, var, found, against, depth)?,
            },
            Type::Shape(..) => self.infer_members(shown, source, var, found, against, depth)?,
            Type::Fn(..) | Type::New(..) => self.infer_calls(shown, source, var, found, against, depth)?,
            Type::Tuple(slots) => match self.types[source as usize].clone() {
                Type::Tuple(given) | Type::Listed(given) => {
                    let first = slots.iter().position(|(slot, _)| *slot == Slot::Many).unwrap_or(slots.len());
                    for (at, (slot, one)) in slots.iter().enumerate() {
                        match slot {
                            Slot::Many => {
                                // `...T` takes the rest as one list, T[] each of them. What stands after it takes the last ones.
                                let count = (given.len() + 1).saturating_sub(slots.len());
                                let rest: Vec<(Slot, Ty)> = given.iter().skip(at).take(count).copied().collect();
                                if let Type::At(whole, NUMBER) = self.types[*one as usize]
                                    && self.types[whole as usize] == Type::Var(var)
                                {
                                    let rest = self.ty(Type::Tuple(Rc::from(rest)));
                                    found.given.push((found.rank, against, rest));
                                    break;
                                }
                                for (_, given) in rest {
                                    self.infer(*one, given, var, found, against, depth + 1)?;
                                }
                            }
                            _ => {
                                let place = if at > first { (given.len() + at).checked_sub(slots.len()) } else { Some(at) };
                                if let Some((_, given)) = place.and_then(|place| given.get(place)) {
                                    self.infer(*one, *given, var, found, against, depth + 1)?;
                                }
                            }
                        }
                    }
                }
                _ => {
                    let each = self.each(source)?;
                    for (_, one) in slots.iter() {
                        self.infer(*one, each, var, found, against, depth + 1)?;
                    }
                }
            },
            Type::Mapped(node, env) => {
                let Node::Mapped(mapped) = self.nodes[node as usize].clone() else { return Ok(()) };
                let keys = self.closed(mapped.keys, env)?;
                match self.types[keys as usize].clone() {
                    Type::Keys(of) if self.types[of as usize] == Type::Var(var) => {
                        // Partial<T>, Readonly<T>: T itself. Another template would have to be undone.
                        let same = matches!(self.nodes[mapped.ty as usize], Node::At(_, by) if matches!(self.nodes[by as usize], Node::Var(by) if by == mapped.var));
                        let rank = found.rank;
                        found.rank += 2;
                        if same {
                            found.given.push((found.rank, against, source));
                        } else {
                            found.given.push((found.rank, against, DARK));
                        }
                        found.rank = rank;
                    }
                    _ => {
                        // Record<K, T>
                        let shown_keys = self.shown(keys)?;
                        if self.types[shown_keys as usize] == Type::Var(var) {
                            let given = self.ty(Type::Keys(source));
                            found.given.push((found.rank, against, given));
                        }
                        let Some(names) = self.names_of(source)? else {
                            found.given.push((found.rank, against, DARK));
                            return Ok(());
                        };
                        for name in names.iter().take(COMPARED as usize * 8) {
                            let given = self.find(source, *name)?.ty;
                            let key = self.ty(Type::Text(*name));
                            let wanted = self.mapped_at(&mapped, env, key)?;
                            self.infer(wanted, given, var, found, against, depth + 1)?;
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// A list written in place is a tuple only for a type parameter within one: `T extends unknown[] | []`.
    fn taken_as(&mut self, var: Var, source: Ty) -> Read<Ty> {
        let Type::Listed(slots) = self.types[source as usize].clone() else { return Ok(source) };
        if let Some(bound) = self.vars[var as usize].bound {
            let bound = self.closed(bound, 0)?;
            let shown = self.shown(bound)?;
            if self.members_of(shown).iter().any(|one| matches!(self.types[*one as usize], Type::Tuple(_))) {
                return Ok(self.ty(Type::Tuple(slots)));
            }
        }
        // It stays a list of these items: what it is given to may take it for a tuple.
        Ok(source)
    }

    fn infer_union(&mut self, list: &[Ty], source: Ty, var: Var, found: &mut Inferred, against: bool, depth: u8) -> Read<()> {
        let sources: Vec<Ty> = match self.types[source as usize].clone() {
            Type::Union(list) => list.to_vec(),
            _ => vec![source],
        };
        // What both have says nothing.
        let sources: Vec<Ty> = sources.into_iter().filter(|one| !list.contains(one)).collect();
        let naked: Vec<Ty> = list.iter().copied().filter(|one| self.types[*one as usize] == Type::Var(var)).collect();
        let mut left = Vec::new();
        for source in sources {
            let before = found.given.len();
            for one in list.iter().filter(|one| !naked.contains(one)) {
                self.infer(*one, source, var, found, against, depth + 1)?;
            }
            if found.given.len() == before {
                left.push(source);
            }
        }
        if !naked.is_empty() && !left.is_empty() {
            let left = self.unite(left);
            let left = self.taken_as(var, left)?;
            // T | Foo: less certain than what a whole parameter says.
            found.given.push((found.rank + 1, against, left));
        }
        Ok(())
    }

    /// Whether a class writes the type of a property again that `target`, the class `decl` it extends, gives by `var`. The compiler goes by the members then, not by what the class passes to its base.
    fn narrows(&mut self, source: Ty, decl: DeclId, target: Ty, var: Var) -> Read<bool> {
        let mut at = source;
        while let Type::Instance(own, args) = self.types[at as usize].clone()
            && own != decl
        {
            let parts = self.decls[own as usize].parts.clone();
            let class = parts.iter().enumerate().find_map(|(part, of)| if let Kind::Class { lines, base, order, .. } = &of.kind { Some((part, lines, *base, order)) } else { None });
            let Some((part, lines, base, order)) = class else { return Ok(false) };
            for &(fixed, name) in order {
                if !fixed && lines[&(fixed, name)].iter().any(|line| matches!(self.line(*line).what, What::Typed(_))) {
                    let wanted = self.find(target, name)?.ty;
                    if self.mentions(wanted, var) {
                        return Ok(true);
                    }
                }
            }
            let env = self.part_env(own, part, &args);
            at = self.base(base, env)?;
        }
        Ok(false)
    }

    /// By the members both have.
    fn infer_members(&mut self, target: Ty, source: Ty, var: Var, found: &mut Inferred, against: bool, depth: u8) -> Read<()> {
        if self.is_simple(source) {
            return Ok(());
        }
        let Some(names) = self.names_of(target)? else { return Ok(()) };
        for name in names.iter() {
            let wanted = self.find(target, *name)?.ty;
            if self.is_index(*name) && self.mentions(wanted, var) {
                match self.index_of(source, *name)? {
                    Some(NEVER) => {}
                    Some(given) => self.infer(wanted, given, var, found, against, depth + 1)?,
                    None => found.given.push((found.rank, against, DARK)),
                }
                continue;
            }
            if !self.mentions(wanted, var) {
                continue;
            }
            let given = self.find(source, *name)?;
            match given.there {
                Some(true) if given.by != By::Index => self.infer(wanted, given.ty, var, found, against, depth + 1)?,
                Some(_) => {}
                None => found.given.push((found.rank, against, DARK)),
            }
        }
        self.infer_calls(target, source, var, found, against, depth)
    }

    /// What a type gives for an index signature: by its own one, or by the members of a type written in place. Nothing: never.
    fn index_of(&mut self, of: Ty, index: Name) -> Read<Option<Ty>> {
        let mut given = Vec::new();
        for own in [index, self.common.index] {
            let found = self.find(of, own)?;
            match found.there {
                Some(true) => {
                    given.push(found.ty);
                    break;
                }
                Some(false) => {}
                None => return Ok(None),
            }
        }
        if self.is_written(of)? {
            let Some(names) = self.names_of(of)? else { return Ok(None) };
            for name in names.iter() {
                if !self.is_index(*name) && (index == self.common.index || self.is_number(*name)) {
                    given.push(self.find(of, *name)?.ty);
                }
            }
        }
        Ok(Some(self.unite(given)))
    }

    /// Whether a type is an object's as it is written, not a class or an interface: only of those the members make up for an index signature.
    fn is_written(&mut self, of: Ty) -> Read<bool> {
        let shown = self.shown(of)?;
        Ok(match self.types[shown as usize].clone() {
            Type::Shape(..) | Type::Made(..) | Type::Mapped(..) | Type::EnumSide(_) | Type::Module(_) | Type::Space(_) => true,
            Type::Rest(of, _) => self.is_written(of)?,
            Type::Both(list) => {
                for one in list.iter() {
                    if !self.is_written(*one)? {
                        return Ok(false);
                    }
                }
                true
            }
            _ => false,
        })
    }

    /// By what both take and give when called, or when `new` makes one.
    fn infer_calls(&mut self, target: Ty, source: Ty, var: Var, found: &mut Inferred, against: bool, depth: u8) -> Read<()> {
        for new in [false, true] {
            let Some(targets) = self.forms(target, new)? else { continue };
            if targets.is_empty() {
                continue;
            }
            let Some(sources) = self.forms(source, new)? else {
                found.given.push((found.rank, against, DARK));
                continue;
            };
            // Overloads are matched from the last on.
            for (one, other) in targets.iter().rev().zip(sources.iter().rev()) {
                let any = self.env(other.vars.iter().map(|var| (*var, UNKNOWN)).collect());
                if let (Some(sig), Some(from)) = (one.sig, other.sig) {
                    let own = self.sigs[sig as usize].clone();
                    for at in 0..own.params.len() {
                        if own.params[at].rest {
                            let list = self.param_own(sig, at, one.env)?;
                            if !self.mentions(list, var) {
                                continue;
                            }
                            let mut slots = Vec::new();
                            let theirs = self.sigs[from as usize].clone();
                            for place in at..theirs.params.len() {
                                let ty = self.param_own(from, place, other.env)?;
                                let ty = self.replace(ty, any);
                                if theirs.params[place].rest { self.spread(ty, &mut slots)? } else { slots.push((if theirs.params[place].optional { Slot::Maybe } else { Slot::One }, ty)) }
                            }
                            let given = self.ty(Type::Tuple(Rc::from(slots)));
                            self.infer(list, given, var, found, !against, depth + 1)?;
                            continue;
                        }
                        let Some(wanted) = self.param(sig, one.env, at)? else { continue };
                        if !self.mentions(wanted, var) {
                            continue;
                        }
                        // A parameter that has no type of its own says nothing.
                        if self.sigs[from as usize].params.get(at).is_some_and(|param| param.ty.is_none()) {
                            continue;
                        }
                        let Some(given) = self.param(from, other.env, at)? else { continue };
                        let given = self.replace(given, any);
                        self.infer(wanted, given, var, found, !against, depth + 1)?;
                    }
                    // `x is T`
                    if let Returns::Tells(_, _, Some(wanted)) = own.returns {
                        let given = match self.sigs[from as usize].returns {
                            Returns::Tells(_, _, Some(given)) => Some(self.closed(given, other.env)?),
                            _ => self.told(from)?.map(|(_, given)| self.replace(given, other.env)),
                        };
                        if let Some(given) = given {
                            let wanted = self.closed(wanted, one.env)?;
                            self.infer(wanted, given, var, found, against, depth + 1)?;
                        }
                    }
                }
                let wanted = self.gives(one)?;
                if self.mentions(wanted, var) {
                    let given = self.gives(other)?;
                    let given = self.replace(given, any);
                    self.infer(wanted, given, var, found, against, depth + 1)?;
                }
            }
        }
        Ok(())
    }

    // --- values ---

    /// The type of a value.
    fn value(&mut self, value: ValueId) -> Read<Ty> {
        let block = self.value_block[value as usize];
        let file = self.blocks[block as usize].file;
        match self.values[value as usize].clone() {
            Value::Unread => Ok(DARK),
            Value::Typed(ty) => self.closed(ty, 0),
            Value::Name(name) => match self.thing(file, name, false)? {
                Some(Thing::Decl(decl)) => self.declared_value(decl),
                Some(Thing::Case(decl, name)) => Ok(self.ty(Type::Case(decl, name))),
                Some(Thing::Whole(file)) => Ok(self.ty(Type::Module(file))),
                None => self.outside(file, name),
            },
            Value::Piece(n) => self.keep(Key::Piece(block, n), |rules| {
                let piece = rules.piece(block, n);
                rules.value(piece)
            }),
            Value::Prop(name, of) => {
                let found = self.taken(of, name)?;
                Ok(if found.there == Some(true) { found.ty } else { DARK })
            }
            Value::Index(of, by) => {
                let (of, by) = (self.value(of)?, self.value(by)?);
                let by = if by == DARK { NUMBER } else { by };
                let ty = self.ty(Type::At(of, by));
                Ok(ty)
            }
            Value::Nth(at, of) => {
                // An item of a list written there is that item.
                let mut list = of;
                if let Value::Piece(n) = self.values[of as usize] {
                    list = self.piece(block, n);
                }
                if let Value::List(items) = self.values[list as usize].clone()
                    && items.iter().take(at as usize + 1).all(|(spread, _)| !spread)
                    && let Some((_, item)) = items.get(at as usize)
                {
                    return self.value(*item);
                }
                let of = self.value(of)?;
                self.nth_of(of, at)
            }
            Value::Without(names, of) => {
                let of = self.value(of)?;
                Ok(if matches!(of, DARK | ANY) { of } else { self.ty(Type::Rest(of, names)) })
            }
            Value::From(at, of) => {
                let of = self.value(of)?;
                let shown = self.shown(of)?;
                if let Type::Tuple(slots) | Type::Listed(slots) = self.types[shown as usize].clone() {
                    let rest: Vec<(Slot, Ty)> = slots.iter().enumerate().filter(|(place, (slot, _))| *place >= at as usize || *slot == Slot::Many).map(|(_, slot)| *slot).collect();
                    return Ok(self.ty(Type::Tuple(Rc::from(rest))));
                }
                let each = self.each(shown)?;
                self.global("Array", vec![each])
            }
            Value::Call(_) => self.called(value),
            Value::Object(_) => Ok(self.ty(Type::Made(value, 0))),
            Value::List(items) => {
                let mut slots = Vec::new();
                for (spread, item) in items.iter() {
                    let ty = self.value(*item)?;
                    if *spread { self.spread(ty, &mut slots)? } else { slots.push((Slot::One, ty)) }
                }
                Ok(self.ty(Type::Listed(Rc::from(slots))))
            }
            Value::Func(sig) => Ok(self.ty(Type::Fn(Rc::from([sig]), 0))),
            Value::Param(func, at) => {
                let func = self.piece(block, func);
                match self.values[func as usize] {
                    Value::Func(sig) if (at as usize) < self.sigs[sig as usize].params.len() => self.param_own(sig, at as usize, 0),
                    _ => Ok(DARK),
                }
            }
            Value::Either(list) => {
                let mut each = Vec::new();
                for one in list.iter() {
                    each.push(self.value(*one)?);
                }
                self.reduced(each)
            }
            Value::Or(one, other) => {
                let one = self.value(one)?;
                let one = self.narrowed_true(one, true)?;
                let other = self.value(other)?;
                self.reduced(vec![one, other])
            }
            Value::And(_, other) => self.value(other),
            Value::Sum(one, other) => {
                let mut numbers = true;
                for side in [one, other] {
                    let side = self.value(side)?;
                    match self.shown(side)? {
                        STRING => return Ok(STRING),
                        side => match &self.types[side as usize] {
                            Type::Text(_) => return Ok(STRING),
                            Type::Number | Type::Digits(_) => {}
                            _ => numbers = false,
                        },
                    }
                }
                Ok(if numbers { NUMBER } else { DARK })
            }
            Value::Fixed(of) => {
                let of = self.value(of)?;
                self.fixed(of)
            }
            Value::Await(of) => {
                if let Value::Module(spec) = self.values[of as usize] {
                    let local = self.name(&format!("import {}", self.text(spec)));
                    return Ok(match self.import(file, local)?.and_then(|import| import.whole) {
                        Some(file) => self.ty(Type::Module(file)),
                        None => DARK,
                    });
                }
                let of = self.value(of)?;
                Ok(self.ty(Type::Awaited(of)))
            }
            Value::Each(of) => {
                let of = self.value(of)?;
                self.each(of)
            }
            Value::Class(name) => Ok(match self.decl(file, name)? {
                Some(decl) => self.ty(Type::Side(decl)),
                None => DARK,
            }),
            Value::This(name) => Ok(match self.decl(file, name)? {
                Some(decl) => self.ty(Type::Var(self.this_var(decl))),
                None => DARK,
            }),
            Value::ThisOf(object) => {
                let object = self.piece(block, object);
                self.value(object)
            }
            Value::Super(name, fixed) => {
                let Some(decl) = self.decl(file, name)? else { return Ok(DARK) };
                let parts = self.decls[decl as usize].parts.clone();
                let Some((at, base)) = parts.iter().enumerate().find_map(|(at, part)| if let Kind::Class { base, .. } = part.kind { Some((at, base)) } else { None }) else { return Ok(DARK) };
                if fixed {
                    return match base {
                        Base::Type(node) => {
                            let Node::Named(file, name, _) = self.nodes[node as usize].clone() else { return Ok(DARK) };
                            match self.thing(file, name, false)? {
                                Some(Thing::Decl(decl)) => self.declared_value(decl),
                                _ => Ok(DARK),
                            }
                        }
                        Base::Value(value) => self.value(value),
                        Base::None => Ok(DARK),
                    };
                }
                let own: Vec<Ty> = self.own_vars(decl).iter().map(|var| self.ty(Type::Var(*var))).collect();
                let env = self.part_env(decl, at, &own);
                let base = self.base(base, env)?;
                let this = self.ty(Type::Var(self.this_var(decl)));
                let env = self.env(vec![(THIS_VAR, this)]);
                Ok(self.replace(base, env))
            }
            Value::Module(_) => Ok(DARK),
            Value::Checked(guards, of) => {
                let mut ty = self.value(of)?;
                for guard in guards.iter() {
                    ty = self.narrowed(block, ty, guard, false)?;
                }
                Ok(ty)
            }
        }
    }

    /// The member `name` of a value. A member of a whole module is found by the row the file has for it, which it has when it writes `module.name`.
    fn taken(&mut self, of: ValueId, name: Name) -> Read<Rc<Found>> {
        let block = self.value_block[of as usize];
        let file = self.blocks[block as usize].file;
        let mut value = of;
        while let Value::Piece(n) = self.values[value as usize] {
            let piece = self.piece(block, n);
            // A local that only names a module, or a value made elsewhere.
            if !matches!(self.values[piece as usize], Value::Name(_) | Value::Await(_) | Value::Piece(_)) {
                break;
            }
            value = piece;
        }
        let local = match self.values[value as usize].clone() {
            Value::Name(whole) if matches!(self.thing(file, whole, false)?, Some(Thing::Whole(_))) => Some(format!("{}.{}", self.text(whole), self.text(name))),
            Value::Await(inner) => match self.values[inner as usize] {
                Value::Module(spec) => Some(format!("import {}.{}", self.text(spec), self.text(name))),
                _ => None,
            },
            _ => None,
        };
        let local = local.map(|local| self.name(&local));
        if let Some(local) = local
            && let Some(import) = self.import(file, local)?
        {
            let Some((file, name)) = import.def else { return Ok(Given::dark()) };
            let Some(local) = self.exported(file, name)? else { return Ok(Given::dark()) };
            return match self.decl(file, local)? {
                Some(decl) => self.found_decl(decl),
                None => Ok(Given::dark()),
            };
        }
        let ty = self.value(of)?;
        self.find(ty, name)
    }

    // --- narrowing ---

    fn members_of(&self, shown: Ty) -> Vec<Ty> {
        match &self.types[shown as usize] {
            Type::Union(list) => list.to_vec(),
            Type::Boolean => vec![TRUE, FALSE],
            _ => vec![shown],
        }
    }

    /// Whether an overload of what is called says what its argument `at` is. Most say nothing, and then the arguments need no look.
    fn tells(&mut self, call: ValueId, at: i32) -> Read<bool> {
        let told = self.keep(Key::Tells(call, at), |rules| {
            let callee = rules.call_of(call).callee;
            let callee = rules.value(callee)?;
            let shown = rules.shown(callee)?;
            for one in rules.members_of(shown) {
                for form in rules.forms(one, false)?.unwrap_or_default() {
                    if form.sig.is_some_and(|sig| match &rules.sigs[sig as usize].returns {
                        Returns::Tells(nth, _, Some(_)) => *nth == at,
                        Returns::Values { tells, .. } => tells.iter().any(|(nth, ..)| *nth == at),
                        _ => false,
                    }) {
                        return Ok(Some(true));
                    }
                }
            }
            Ok(Some(false))
        })?;
        Ok(told == Some(true))
    }

    /// Whether a value of a type counts as true. None: it may or may not.
    fn truth(&self, of: Ty) -> Option<bool> {
        match self.types[of as usize] {
            Type::Undefined | Type::False => Some(false),
            Type::Text(name) => Some(!self.names[name as usize].is_empty()),
            Type::Digits(name) => Some(&*self.names[name as usize] != "0"),
            Type::True | Type::Instance(..) | Type::Shape(..) | Type::Made(..) | Type::Fn(..) | Type::New(..) | Type::Function(_) | Type::Side(_) | Type::Tuple(_) | Type::Listed(_) | Type::Object | Type::Mapped(..) => Some(true),
            _ => None,
        }
    }

    fn narrowed_true(&mut self, of: Ty, holds: bool) -> Read<Ty> {
        let shown = self.shown(of)?;
        if !matches!(self.types[shown as usize], Type::Union(_)) {
            return Ok(if shown == UNDEFINED && holds { NEVER } else { of });
        }
        let left: Vec<Ty> = self.members_of(shown).into_iter().filter(|one| self.truth(*one) != Some(!holds)).collect();
        Ok(self.unite(left))
    }

    /// A type as a check leaves it.
    /// `sure`: nothing may be left of it. Otherwise a type of which nothing is left stays, as something about it is not known.
    fn narrowed(&mut self, block: BlockId, of: Ty, guard: &Guard, sure: bool) -> Read<Ty> {
        match &guard.what {
            Check::Instance(class) => {
                let class = self.value(*class)?;
                let shown = self.shown(class)?;
                let to = match self.types[shown as usize] {
                    Type::Side(decl) => self.applied(decl, Vec::new()),
                    _ => match self.made_by(shown)? {
                        away if self.is_away(away) => away,
                        DARK | ANY => {
                            let found = self.find(shown, self.common.prototype)?;
                            if found.there == Some(true) && found.ty != ANY { found.ty } else { return Ok(if guard.holds { DARK } else { of }) }
                        }
                        made => made,
                    },
                };
                self.kinds(of, to, guard.holds, true)
            }
            Check::TypeOf(name) => self.narrowed_typeof(of, *name, guard.holds),
            Check::Given(value) => {
                let shown = self.shown(of)?;
                if !matches!(self.types[shown as usize], Type::Union(_)) {
                    return Ok(of);
                }
                let given = self.value(*value)?;
                let given = self.shown(given)?;
                let given: Vec<Ty> = self.members_of(given).into_iter().filter(|one| *one != UNDEFINED).collect();
                let mut left = Vec::new();
                for one in self.members_of(shown) {
                    let mut stays = false;
                    for given in &given {
                        stays |= matches!(*given, DARK | ANY) || self.is_away(*given) || self.fits(*given, one, 0)? != Some(false);
                    }
                    if stays {
                        left.push(one);
                    }
                }
                Ok(if left.is_empty() { of } else { self.unite(left) })
            }
            Check::Any(lists) => {
                let mut each = Vec::new();
                for list in lists {
                    let mut one = of;
                    for guard in list {
                        one = self.narrowed(block, one, guard, sure)?;
                    }
                    each.push(one);
                }
                Ok(self.unite(each))
            }
            Check::Told(call, at) => {
                let call = self.piece(block, *call);
                if !self.tells(call, *at)? {
                    return Ok(of);
                }
                let choice = self.choice(call)?;
                let Choice::One(form) = &*choice else { return Ok(of) };
                let Some(sig) = form.sig else { return Ok(of) };
                let to = match self.sigs[sig as usize].returns {
                    Returns::Tells(nth, asserts, Some(ty)) if nth == *at && (!asserts || guard.holds) => self.closed(ty, form.env)?,
                    Returns::Values { .. } => match self.told(sig)? {
                        Some((nth, ty)) if nth == *at => self.replace(ty, form.env),
                        _ => return Ok(of),
                    },
                    _ => return Ok(of),
                };
                let to = self.filled(call, form, to, u32::MAX)?;
                self.kinds(of, to, guard.holds, false)
            }
            Check::Same(None, values) => {
                let shown = self.shown(of)?;
                if !sure && !matches!(self.types[shown as usize], Type::Union(_) | Type::Boolean | Type::Unknown) {
                    return Ok(of);
                }
                let mut same = Vec::new();
                for value in values {
                    let ty = self.value(*value)?;
                    let ty = self.shown(ty)?;
                    same.extend(self.members_of(ty));
                }
                if !guard.holds {
                    let left: Vec<Ty> = self.members_of(shown).into_iter().filter(|one| !(self.is_unit(*one) && same.contains(one))).collect();
                    return Ok(self.unite(left));
                }
                if same.iter().any(|one| *one == DARK || !self.is_unit(*one)) || shown == UNKNOWN {
                    return Ok(of);
                }
                let mut left = Vec::new();
                for one in self.members_of(shown) {
                    if self.overlaps(one, &same)? {
                        left.push(one);
                    }
                }
                Ok(if left.is_empty() && !sure { of } else { self.unite(left) })
            }
            Check::Same(Some(name), values) => {
                let shown = self.shown(of)?;
                if !sure && !matches!(self.types[shown as usize], Type::Union(_)) {
                    return Ok(of);
                }
                let mut same = Vec::new();
                for value in values {
                    let ty = self.value(*value)?;
                    let ty = self.shown(ty)?;
                    same.extend(self.members_of(ty));
                }
                let mut left = Vec::new();
                for one in self.members_of(shown) {
                    let found = self.find(one, *name)?;
                    let stays = match found.there {
                        None => true,
                        Some(false) => (one != UNDEFINED && same.contains(&UNDEFINED)) != guard.holds || (guard.holds && same.contains(&UNDEFINED) && one != UNDEFINED),
                        Some(true) => {
                            let ty = self.shown(found.ty)?;
                            if guard.holds { self.overlaps(ty, &same)? } else { !self.members_of(ty).iter().all(|one| self.is_unit(*one) && same.contains(one)) }
                        }
                    };
                    if stays && one != UNDEFINED {
                        left.push(one);
                    }
                }
                Ok(if left.is_empty() && !sure { of } else { self.unite(left) })
            }
            Check::Has(name) => {
                let shown = self.shown(of)?;
                if !sure && !matches!(self.types[shown as usize], Type::Union(_)) {
                    return Ok(of);
                }
                let mut left = Vec::new();
                for one in self.members_of(shown) {
                    let found = self.find(one, *name)?;
                    if match found.there {
                        None => true,
                        Some(there) => (there == guard.holds || (there && found.optional)) && one != UNDEFINED,
                    } {
                        left.push(one);
                    }
                }
                Ok(if left.is_empty() && !sure { of } else { self.unite(left) })
            }
            // The value itself.
            Check::True(name) if self.names[*name as usize].is_empty() => {
                let shown = self.shown(of)?;
                let left: Vec<Ty> = self.members_of(shown).into_iter().filter(|one| self.truth(*one) != Some(!guard.holds)).collect();
                Ok(if left.is_empty() && !sure { of } else { self.unite(left) })
            }
            Check::True(name) => {
                let shown = self.shown(of)?;
                if !sure && !matches!(self.types[shown as usize], Type::Union(_)) {
                    return Ok(of);
                }
                let mut left = Vec::new();
                for one in self.members_of(shown) {
                    let found = self.find(one, *name)?;
                    let stays = match found.there {
                        None => true,
                        Some(false) => !guard.holds && one != UNDEFINED,
                        Some(true) => {
                            let ty = self.shown(found.ty)?;
                            (found.optional && !guard.holds) || self.members_of(ty).iter().any(|one| self.truth(*one) != Some(!guard.holds))
                        }
                    };
                    if stays {
                        left.push(one);
                    }
                }
                Ok(if left.is_empty() && !sure { of } else { self.unite(left) })
            }
        }
    }

    /// Whether a type may be one of these single values.
    fn overlaps(&mut self, of: Ty, same: &[Ty]) -> Read<bool> {
        for one in self.members_of(of) {
            for other in same {
                if one == *other || matches!(one, DARK | ANY | UNKNOWN) || matches!(*other, DARK | ANY | UNKNOWN) {
                    return Ok(true);
                }
                if self.is_unit(one) && self.is_unit(*other) {
                    continue;
                }
                if self.fits(*other, one, 0)? != Some(false) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// The part of a type that is a `to`, or the part that is not. `derived`: as `instanceof` tells, by what classes extend.
    fn kinds(&mut self, of: Ty, to: Ty, holds: bool, derived: bool) -> Read<Ty> {
        let shown = self.shown(of)?;
        let to_shown = self.shown(to)?;
        if to_shown == DARK {
            return Ok(if holds { DARK } else { of });
        }
        if matches!(shown, DARK | ANY | UNKNOWN) {
            return Ok(if holds { to } else { of });
        }
        // Per alternative, what it is when the check holds: itself, `to`, not known which of them, or None when it is neither.
        let (mut kept, mut rest) = (Vec::new(), Vec::new());
        let mut whole = true;
        for one in self.members_of(shown) {
            let is = if one == to_shown {
                Some(one)
            } else if one == DARK {
                Some(to)
            } else if derived {
                match (self.is_from(one, to_shown)?, self.is_from(to_shown, one)?) {
                    (Some(true), _) => Some(one),
                    (_, Some(true)) => Some(to),
                    (Some(false), Some(false)) => None,
                    _ => Some(self.unsure(one, to)),
                }
            } else {
                match (self.is_part(one, to_shown)?, self.is_part(to_shown, one)?) {
                    (Some(true), _) => Some(one),
                    (_, Some(true)) => Some(to),
                    (Some(false), Some(false)) => None,
                    _ => Some(self.unsure(one, to)),
                }
            };
            whole &= is.is_none();
            kept.extend(is);
            if is != Some(one) {
                rest.push(one);
            }
        }
        if !holds {
            return Ok(self.unite(rest));
        }
        if whole {
            // None is. The value is the one of the two that may be given for the other, or else both.
            let list = self.members_of(shown);
            let (mut all, mut any) = (Some(true), Some(false));
            for &one in &list {
                let (given, taken) = if one == UNDEFINED { (Some(to_shown == UNDEFINED), Some(false)) } else { (self.fits(one, to_shown, 0)?, self.fits(to_shown, one, 0)?) };
                all = if all == Some(false) || given == Some(false) { Some(false) } else { all.and(given) };
                any = if any == Some(true) || taken == Some(true) { Some(true) } else { any.and(taken) };
            }
            match (all, any) {
                (Some(true), _) => return Ok(of),
                (Some(false), Some(true)) => return Ok(to),
                _ => {}
            }
            for one in list.into_iter().filter(|one| *one != UNDEFINED) {
                kept.push(if (all, any) == (Some(false), Some(false)) { self.ty(Type::Both(Rc::from([one, to]))) } else { self.unsure(one, to) });
            }
        }
        Ok(self.unite(kept))
    }

    /// A value that is a `one` and a `to`, when it is not known which of them the compiler takes it for.
    fn unsure(&mut self, one: Ty, to: Ty) -> Ty {
        self.ty(Type::Both(Rc::from([one, to, DARK])))
    }

    /// Whether a class or interface is, or extends, another.
    fn is_from(&mut self, one: Ty, other: Ty) -> Read<Option<bool>> {
        match self.types[other as usize] {
            Type::Instance(decl, _) if self.is_global(decl, "Function") && matches!(self.types[one as usize], Type::Fn(..) | Type::New(..) | Type::Function(_) | Type::Side(_)) => Ok(Some(true)),
            Type::Instance(decl, _) => Ok(match self.seen_as(one, decl)? {
                Seen::Yes(_) => Some(true),
                Seen::No => Some(false),
                Seen::Dark => None,
            }),
            Type::Away | Type::Lent(_) => Ok(if self.is_simple(one) { Some(false) } else { None }),
            _ => Ok(if self.is_simple(one) || self.is_simple(other) { Some(false) } else { self.fits(one, other, 0)? }),
        }
    }

    /// Whether every value of `one` is an `other`, undefined counted: what `fits` leaves out. None when not known.
    fn is_part(&mut self, one: Ty, other: Ty) -> Read<Option<bool>> {
        if one == UNDEFINED {
            return Ok(Some(other == UNDEFINED));
        }
        let sure = if self.extends(one, other)? || self.promises(one, other, 0)? { Some(true) } else { self.fits(one, other, 0)? };
        if sure == Some(false) {
            return Ok(sure);
        }
        // What `other` always has and `one` may not. Only an object or list written in place may do without what `other` may have.
        let Some(names) = self.names_of(other)? else { return Ok(sure) };
        let written = matches!(self.types[one as usize], Type::Made(..) | Type::Tuple(_) | Type::Listed(_));
        for name in names.iter() {
            let wanted = self.find(other, *name)?;
            if wanted.there != Some(true) || wanted.optional && (written || self.is_index(*name)) {
                continue;
            }
            let given = self.find(one, *name)?;
            if wanted.optional {
                if given.there == Some(false) {
                    return Ok(Some(false));
                }
                continue;
            }
            if given.defs == wanted.defs && given.ty == wanted.ty || given.there != Some(true) {
                continue;
            }
            if (given.optional || self.may_be_empty(given.ty)? == Some(true)) && self.may_be_empty(wanted.ty)? == Some(false) {
                return Ok(Some(false));
            }
        }
        Ok(sure)
    }

    /// Whether a value, or what a function gives, may be undefined.
    fn may_be_empty(&mut self, of: Ty) -> Read<Option<bool>> {
        let of = match self.types[of as usize] {
            Type::Fn(..) => match self.forms(of, false)?.and_then(|mut forms| forms.pop()) {
                Some(form) => self.gives(&form)?,
                None => return Ok(None),
            },
            _ => of,
        };
        let shown = self.shown(of)?;
        Ok(match &self.types[shown as usize] {
            Type::Dark | Type::Away | Type::Lent(_) => None,
            Type::Any | Type::Unknown | Type::Undefined => Some(true),
            Type::Union(list) => Some(list.contains(&UNDEFINED)),
            _ => Some(false),
        })
    }

    /// Whether a class or interface is declared as a kind of another.
    fn extends(&mut self, one: Ty, other: Ty) -> Read<bool> {
        let (Type::Instance(..), Type::Instance(decl, wanted)) = (self.types[one as usize].clone(), self.types[other as usize].clone()) else { return Ok(false) };
        let Seen::Yes(given) = self.seen_as(one, decl)? else { return Ok(false) };
        for (given, wanted) in given.iter().zip(wanted.iter()) {
            if self.fits(*given, *wanted, 1)? != Some(true) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn narrowed_typeof(&mut self, of: Ty, name: Name, holds: bool) -> Read<Ty> {
        let shown = self.shown(of)?;
        let text = self.text(name);
        if matches!(shown, DARK | ANY | UNKNOWN) {
            return Ok(match (&*text, holds) {
                ("string", true) => STRING,
                ("number", true) => NUMBER,
                ("boolean", true) => BOOLEAN,
                ("undefined", true) => UNDEFINED,
                ("symbol", true) => SYMBOL,
                ("bigint", true) => BIGINT,
                _ => of,
            });
        }
        let mut out = Vec::new();
        for one in self.members_of(shown) {
            let kind = match &self.types[one as usize] {
                Type::String | Type::Text(_) => Some("string"),
                Type::Number | Type::Digits(_) => Some("number"),
                Type::Boolean | Type::True | Type::False => Some("boolean"),
                Type::Undefined => Some("undefined"),
                Type::Symbol => Some("symbol"),
                Type::BigInt => Some("bigint"),
                Type::Fn(..) | Type::New(..) | Type::Function(_) | Type::Side(_) => Some("function"),
                Type::Made(..) | Type::Tuple(_) | Type::Listed(_) => Some("object"),
                Type::Instance(..) | Type::Shape(..) => {
                    let (call, new) = (self.find(one, self.common.call)?.there, self.find(one, self.common.new)?.there);
                    match (call, new) {
                        (Some(true), _) | (_, Some(true)) => Some("function"),
                        (Some(false), Some(false)) => Some("object"),
                        _ => None,
                    }
                }
                _ => None,
            };
            // `typeof null` is "object" too: null and undefined are one here.
            if kind.is_none_or(|kind| (kind == &*text) == holds) {
                out.push(one);
            }
        }
        Ok(self.unite(out))
    }

    // --- relations ---

    /// Whether a value of type `one` may be given where `other` is wanted. None when not known.
    fn fits(&mut self, one: Ty, other: Ty, depth: u8) -> Read<Option<bool>> {
        if one == other || matches!(other, ANY | UNKNOWN) || matches!(one, NEVER) {
            return Ok(Some(true));
        }
        if depth > COMPARED {
            return Ok(None);
        }
        self.keep(Key::Fits(one, other, depth), |rules| rules.fits_read(one, other, depth))
    }

    fn fits_read(&mut self, one: Ty, other: Ty, depth: u8) -> Read<Option<bool>> {
        let (a, b) = (self.shown(one)?, self.shown(other)?);
        let b = self.arrayed(b)?;
        if (a, b) != (one, other) {
            return self.fits(a, b, depth);
        }
        if a == ANY {
            return Ok(Some(b != NEVER));
        }
        if a == DARK || b == DARK || self.is_away(a) || self.is_away(b) {
            return Ok(None);
        }
        let (left, right) = (self.types[a as usize].clone(), self.types[b as usize].clone());
        // A union must fit whole. Undefined is left out: whether a check removed it is not always known.
        if let Type::Union(list) = &left {
            let mut whole = Some(true);
            for one in list.iter().filter(|one| **one != UNDEFINED) {
                match self.fits(*one, b, depth)? {
                    Some(true) => {}
                    Some(false) => return Ok(Some(false)),
                    None => whole = None,
                }
            }
            return Ok(whole);
        }
        if let Type::Union(list) = &right {
            if left == Type::Boolean && list.contains(&TRUE) && list.contains(&FALSE) {
                return Ok(Some(true));
            }
            let mut any = Some(false);
            for one in list.iter() {
                match self.fits(a, *one, depth)? {
                    Some(true) => return Ok(Some(true)),
                    Some(false) => {}
                    None => any = None,
                }
            }
            return Ok(any);
        }
        if let Type::Both(list) = &right {
            let (mut whole, mut apart) = (Some(true), 0);
            for one in list.iter() {
                match self.fits(a, *one, depth)? {
                    Some(true) => {}
                    // One that asks for nothing may be left to the others.
                    Some(false) if self.is_apart(a, *one)? => apart += 1,
                    Some(false) => return Ok(Some(false)),
                    None => whole = None,
                }
            }
            return Ok(if apart == list.len() { Some(false) } else { whole });
        }
        match (&left, &right) {
            (Type::Undefined, _) => return Ok(if matches!(right, Type::Undefined) { Some(true) } else { None }),
            (_, Type::Never | Type::Undefined) => return Ok(Some(false)),
            (Type::Unknown, _) => return Ok(Some(false)),
            (Type::Var(_) | Type::At(..) | Type::Keys(_) | Type::Awaited(_), _) => {
                let bound = self.bound(a)?;
                if bound == a {
                    return Ok(None);
                }
                return self.fits(bound, b, depth);
            }
            // A type parameter of the code around may be anything within its bound.
            (_, Type::Var(_)) => return Ok(Some(false)),
            (_, Type::At(..) | Type::Keys(_) | Type::Awaited(_)) => return Ok(None),
            (Type::Text(_), Type::String) | (Type::Digits(_), Type::Number) | (Type::True | Type::False, Type::Boolean) => return Ok(Some(true)),
            (Type::Case(decl, _), Type::Enum(of)) if decl == of => return Ok(Some(true)),
            (Type::Case(..) | Type::Enum(_), Type::String | Type::Number) => return Ok(None),
            (Type::Digits(_) | Type::Number, Type::Enum(_) | Type::Case(..)) => return Ok(None),
            (Type::Both(list), _) => {
                let mut any = None;
                let mut simple = false;
                for one in list.iter() {
                    simple |= self.is_simple(*one);
                    if self.fits(*one, b, depth)? == Some(true) {
                        any = Some(true);
                        break;
                    }
                }
                if any.is_some() || simple {
                    return Ok(any);
                }
            }
            _ => {}
        }
        let (simple, simple_other) = (self.is_simple(a), self.is_simple(b));
        if simple_other {
            return Ok(Some(false));
        }
        if right == Type::Object {
            return Ok(Some(!simple));
        }
        // What `{}` and Object take is everything.
        if let Type::Shape(node, _) = right
            && let Node::Object(members) = &self.nodes[node as usize]
            && members.is_empty()
        {
            return Ok(Some(true));
        }
        if let Type::Instance(decl, _) = right {
            if self.is_global(decl, "Object") {
                return Ok(Some(true));
            }
            if self.is_global(decl, "Function") {
                return Ok(Some(matches!(left, Type::Fn(..) | Type::New(..) | Type::Function(_) | Type::Side(_))));
            }
        }
        if left == Type::Object {
            return Ok(Some(false));
        }
        if let (Type::Side(one), Type::Side(other)) = (&left, &right) {
            return Ok(if one == other { Some(true) } else { None });
        }
        if let (Type::Tuple(slots) | Type::Listed(slots), Type::Tuple(wanted)) = (&left, &right) {
            let needed = wanted.iter().filter(|(slot, _)| *slot == Slot::One).count();
            let many = slots.iter().any(|(slot, _)| *slot == Slot::Many);
            let open = wanted.iter().any(|(slot, _)| *slot == Slot::Many);
            if !many && (slots.len() < needed || (!open && slots.len() > wanted.len())) {
                return Ok(Some(false));
            }
            let mut whole = if many { None } else { Some(true) };
            for (at, (_, one)) in slots.iter().enumerate() {
                // What stands after `...` is what the last ones must be.
                let last = wanted.len() - wanted.iter().position(|(slot, _)| *slot == Slot::Many).map_or(wanted.len(), |first| first + 1);
                let wanted = match (at + last).checked_sub(slots.len()) {
                    Some(at) if !many => wanted[wanted.len() - last + at].1,
                    _ => self.slot(&wanted[..wanted.len() - last], at as u32),
                };
                match self.fits(*one, wanted, depth + 1)? {
                    Some(true) => {}
                    Some(false) => return Ok(Some(false)),
                    None => whole = None,
                }
            }
            return Ok(whole);
        }
        if let Type::Tuple(_) = right {
            return Ok(match left {
                Type::Instance(..) => None,
                _ => Some(false),
            });
        }
        if let Type::Instance(decl, wanted) = &right {
            match self.seen_as(a, *decl)? {
                Seen::Yes(given) => {
                    let mut whole = Some(true);
                    for (at, (given, wanted)) in given.iter().zip(wanted.iter()).enumerate() {
                        let mut fits = self.fits(*given, *wanted, depth + 1)?;
                        if fits != Some(true)
                            && let Some(again) = self.fits_again(a, b, *decl, at, depth)?
                        {
                            fits = again;
                        }
                        match fits {
                            Some(true) => {}
                            Some(false) => {
                                // Type arguments of functions go the other way.
                                match self.fits(*wanted, *given, depth + 1)? {
                                    Some(false) => return Ok(Some(false)),
                                    _ => whole = None,
                                }
                            }
                            None => whole = None,
                        }
                    }
                    return Ok(whole);
                }
                Seen::Dark => return Ok(None),
                Seen::No => {}
            }
            if self.promises(a, b, 0)? {
                return Ok(Some(true));
            }
            // Types with private members are only what they are declared as.
            if self.is_closed(*decl) {
                return Ok(Some(false));
            }
        }
        if simple && matches!(right, Type::Fn(..) | Type::New(..)) {
            return Ok(Some(false));
        }
        self.fits_members(a, b, depth)
    }

    /// Whether a class fits what it extends in type parameter `at` of that by the members that use it. Nothing when it writes none of them again: then its type argument tells.
    fn fits_again(&mut self, one: Ty, other: Ty, decl: DeclId, at: usize, depth: u8) -> Read<Option<Option<bool>>> {
        let vars = self.own_vars(decl);
        let own: Vec<Ty> = vars.iter().map(|var| self.ty(Type::Var(*var))).collect();
        let own = self.ty(Type::Instance(decl, Rc::from(own)));
        let Some(&var) = vars.get(at) else { return Ok(None) };
        if !self.narrows(one, decl, own, var)? {
            return Ok(None);
        }
        let Some(names) = self.names_of(own)? else { return Ok(None) };
        let mut whole = Some(true);
        for name in names.iter() {
            let written = self.find(own, *name)?.ty;
            if !self.mentions(written, var) {
                continue;
            }
            let (given, wanted) = (self.find(one, *name)?.ty, self.find(other, *name)?.ty);
            match self.fits(given, wanted, depth + 1)? {
                Some(true) => {}
                Some(false) => return Ok(Some(Some(false))),
                None => whole = None,
            }
        }
        Ok(Some(whole))
    }

    /// Whether a class, or one it extends, is declared to implement an interface. The compiler has checked that it does.
    fn promises(&mut self, one: Ty, other: Ty, depth: u8) -> Read<bool> {
        let Type::Instance(own, args) = self.types[one as usize].clone() else { return Ok(false) };
        let parts = self.decls[own as usize].parts.clone();
        for (at, part) in parts.iter().enumerate() {
            let Kind::Class { base, faces, .. } = &part.kind else { continue };
            let env = self.part_env(own, at, &args);
            for &face in faces {
                let face = self.closed(face, env)?;
                let face = self.shown(face)?;
                if face == other || self.extends(face, other)? {
                    return Ok(true);
                }
            }
            if !matches!(base, Base::None) && depth < 20 {
                let base = self.base(*base, env)?;
                return self.promises(base, other, depth + 1);
            }
        }
        Ok(false)
    }

    /// Whether a class has private or protected members written with `#`.
    fn is_closed(&self, decl: DeclId) -> bool {
        self.decls[decl as usize].parts.iter().any(|part| matches!(&part.kind, Kind::Class { order, .. } if order.iter().any(|(_, name)| self.names[*name as usize].starts_with('#'))))
    }

    /// By the members the wanted type needs.
    fn fits_members(&mut self, one: Ty, other: Ty, depth: u8) -> Read<Option<bool>> {
        let mut whole = Some(true);
        for new in [false, true] {
            let Some(wanted) = self.forms(other, new)? else {
                whole = None;
                continue;
            };
            if wanted.is_empty() {
                continue;
            }
            let Some(given) = self.forms(one, new)? else {
                whole = None;
                continue;
            };
            if given.is_empty() {
                return Ok(Some(false));
            }
            for wanted in &wanted {
                let mut any = Some(false);
                for given in &given {
                    match self.fits_form(given, wanted, depth)? {
                        Some(true) => {
                            any = Some(true);
                            break;
                        }
                        Some(false) => {}
                        None => any = None,
                    }
                }
                match any {
                    Some(true) => {}
                    Some(false) => return Ok(Some(false)),
                    None => whole = None,
                }
            }
        }
        let Some(names) = self.names_of(other)? else { return Ok(if whole == Some(false) { Some(false) } else { None }) };
        if names.len() > 60 {
            // Which of its many members it lacks tells enough.
            for name in names.iter() {
                let wanted = self.find(other, *name)?;
                if self.is_index(*name) || wanted.optional {
                    continue;
                }
                let given = self.find(one, *name)?;
                if given.there == Some(false) || given.by == By::Index {
                    return Ok(Some(false));
                }
            }
            return Ok(None);
        }
        let mut shared = names.is_empty();
        for name in names.iter() {
            let wanted = self.find(other, *name)?;
            if self.is_index(*name) {
                shared = true;
                let fits = match self.index_of(one, *name)? {
                    _ if wanted.ty == ANY => Some(true),
                    Some(NEVER) => Some(self.is_written(one)?),
                    Some(given) => self.fits(given, wanted.ty, depth + 1)?,
                    None => None,
                };
                match fits {
                    Some(true) => {}
                    Some(false) => return Ok(Some(false)),
                    None => whole = None,
                }
                continue;
            }
            let given = self.find(one, *name)?;
            // An index signature does not make up for a member.
            match given.there.map(|there| there && given.by != By::Index) {
                Some(true) if given.optional && !wanted.optional => return Ok(Some(false)),
                Some(true) => {
                    shared = true;
                    match self.fits(given.ty, wanted.ty, depth + 1)? {
                        Some(true) => {}
                        Some(false) => return Ok(Some(false)),
                        None => whole = None,
                    }
                }
                Some(false) if wanted.optional => {}
                Some(false) => return Ok(Some(false)),
                None => {
                    shared = true;
                    whole = None;
                }
            }
        }
        if shared {
            return Ok(whole);
        }
        // Of a type whose members are all optional a value has one, unless it has none at all.
        Ok(match self.names_of(one)? {
            _ if self.is_simple(one) => Some(false),
            Some(own) if own.is_empty() => whole,
            Some(_) => Some(false),
            None => None,
        })
    }

    /// Whether all members of the second type are optional, and the first has none of them.
    fn is_apart(&mut self, one: Ty, other: Ty) -> Read<bool> {
        for new in [false, true] {
            if self.forms(other, new)?.is_none_or(|forms| !forms.is_empty()) {
                return Ok(false);
            }
        }
        let Some(names) = self.names_of(other)? else { return Ok(false) };
        for name in names.iter() {
            if self.is_index(*name) || !self.find(other, *name)?.optional || self.find(one, *name)?.there != Some(false) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether a way to call is `(...args: any)`.
    fn takes_all(&mut self, form: &Form) -> Read<bool> {
        let Some(sig) = form.sig.filter(|sig| matches!(self.sigs[*sig as usize].params[..], [Param { rest: true, .. }])) else { return Ok(false) };
        let list = self.param_own(sig, 0, form.env)?;
        Ok(match self.shown(list)? {
            ANY => true,
            list => self.each(list)? == ANY,
        })
    }

    fn fits_form(&mut self, given: &Form, wanted: &Form, depth: u8) -> Read<Option<bool>> {
        let any = self.env(given.vars.iter().chain(wanted.vars.iter()).map(|var| (*var, ANY)).collect());
        let mut whole = if given.dark && !self.takes_all(wanted)? || wanted.dark { None } else { Some(true) };
        if let (Some(own), Some(sig)) = (given.sig, wanted.sig) {
            let needed = self.sigs[own as usize].params.iter().filter(|param| !param.optional && !param.rest).count();
            if self.most(sig).is_some_and(|most| most < needed) {
                return Ok(Some(false));
            }
            if let (Returns::Tells(at, _, to), false) = (&self.sigs[sig as usize].clone().returns, matches!(self.sigs[own as usize].returns, Returns::Tells(..) | Returns::Dark)) {
                match self.told(own)? {
                    Some((_, DARK)) => whole = None,
                    Some((nth, told)) if nth == *at => {
                        if let Some(to) = to {
                            let to = self.closed(*to, wanted.env)?;
                            let (told, to) = (self.replace(told, given.env), self.replace(to, any));
                            match self.fits(told, to, depth + 1)? {
                                Some(true) => {}
                                Some(false) => return Ok(Some(false)),
                                None => whole = None,
                            }
                        }
                    }
                    _ => return Ok(Some(false)),
                }
            }
            let count = self.sigs[own as usize].params.len().min(self.sigs[sig as usize].params.len());
            for at in 0..count {
                if self.sigs[own as usize].params[at].ty.is_none() {
                    continue;
                }
                let (Some(mine), Some(theirs)) = (self.param(own, given.env, at)?, self.param(sig, wanted.env, at)?) else { continue };
                let (mine, theirs) = (self.replace(mine, any), self.replace(theirs, any));
                let fits = self.fits(theirs, mine, depth + 1)?;
                let method = self.sigs[sig as usize].method;
                if fits == Some(true) || (fits.is_none() && !method) {
                    whole = whole.filter(|_| fits.is_some());
                    continue;
                }
                // What a method takes may also be a kind of what is wanted.
                match self.fits(mine, theirs, depth + 1)? {
                    Some(true) if method => {}
                    Some(false) if fits == Some(false) => return Ok(Some(false)),
                    _ => whole = None,
                }
            }
        }
        let theirs = self.gives(wanted)?;
        let theirs = self.replace(theirs, any);
        if matches!(self.shown(theirs)?, UNDEFINED | ANY | UNKNOWN) {
            return Ok(whole);
        }
        let mine = self.gives(given)?;
        let mine = self.replace(mine, any);
        Ok(match self.fits(mine, theirs, depth + 1)? {
            Some(true) => whole,
            Some(false) => Some(false),
            None => None,
        })
    }
}

/// What the places of a type parameter say it is.
#[derive(Default)]
struct Inferred {
    /// How certain (0 most), whether the place takes the type instead of giving it, the type.
    given: Vec<(u8, bool, Ty)>,
    rank: u8,
}

#[cfg(test)]
mod tests {
    use crate::{
        index::{Index, SHARE, Scan},
        query::confirmed,
    };

    /// Types every test uses. A name says what a value of the type can do: only R has r(), only Q has q().
    const TYPES: &str = "
export class R {
    r() {}
    toQ(): Q { return null!; }
    self(): this { return this; }
    static of(): R { return null!; }
}
export class S extends R {
    s() {}
}
export class Q {
    q() {}
    toR(): R { return null!; }
}
export interface Face { face(): void; kind: 'face'; }
export interface Other { other(): void; kind: 'other'; }
export interface Third { third(): void; kind: 'third'; }
export type Any3 = Face | Other | Third;
export class Box<T> {
    constructor(readonly item: T) {}
    get(): T { return this.item; }
    map<U>(by: (one: T) => U): Box<U> { return null!; }
    each(by: (one: T, at: number) => void): void {}
    static make<V>(of: V): Box<V> { return null!; }
}
export class Boxed extends Box<R> {}
export interface Id<T> { (...args: any[]): void; type?: T; mark: string; }
export interface Accessor { get<T>(id: Id<T>): T; }
export interface Maker { new (): Q; make(): R; }
export type Event<T> = (listener: (e: T) => unknown, self?: unknown) => R;
export class Emitter<T> {
    event!: Event<T>;
    fire(one: T) {}
}
export function same<T>(one: T): T { return one; }
export function either<T>(one: T, other: T): T { return one; }
export function first<T>(all: readonly T[]): T | undefined { return all[0]; }
export function made<T>(of: new (...args: any[]) => T): T { return null!; }
export function call<T>(by: () => T): T { return by(); }
export function through<A, B>(one: A, by: (one: A) => B): B { return by(one); }
export function pick<T, K extends keyof T>(of: T, key: K): T[K] { return of[key]; }
export function isR(one: unknown): one is R { return true; }
export function assertQ(one: unknown): asserts one is Q {}
export function over(one: string): R;
export function over(one: number): Q;
export function over(one: any): any { return null; }
export function handled(by: { on: (one: R) => void; off?(one: Q): void }) {}
export async function later() { return new R(); }
export function* some() { yield new R(); }
export function bare() { return new R(); }
export function pair() { return [new R(), new Q()] as [R, Q]; }
export function parted() { return { left: new R(), right: new Q() }; }
export interface Shape { r: R; q: Q; maybe?: R; nested: { deep: Q }; list: R[]; act(): void; }
export const ids = { one: new R(), two: { three: new Q() } };
export enum Kind { A, B }
export type Tagged = { tag: Kind.A; value: R } | { tag: Kind.B; value: Q };
export type ByKind = { [Kind.A]: R; [Kind.B]: { q: Q } };
export type Plug<K extends Kind = Kind> = { kind: K; value: ByKind[K] };
export function plugs<K extends Kind>(of: K): Plug<K>[] { return []; }
export const each: Record<Kind, Q> = null!;
export type Partly<T> = { [P in keyof T]?: T[P] };
export type Turned<T> = { [P in keyof T]: Box<T[P]> };
export type Given<T> = T extends Box<infer U> ? U : never;
export const lazy = <T,>(by: () => T) => ({ get value(): T { return by(); } });
export namespace Space { export class In { r2() {} } export function open() { return shut(); } function shut(): In { return null!; } }
export const stored = { getItem(key: string) { return null; } };
import { Outside } from 'outside';
export class Away<T extends Outside = Outside> extends Outside<T> { r() {} }
export async function away(): Promise<Away> { return null!; }
export function parsed(one: string): R;
export function parsed(one: number): R | undefined;
export function parsed(one: any): any {}
export function owned<T>(by: string, of: T): Box<T>;
export function owned<T>(by: object, of: T): Box<T>;
export function owned<T>(by: any, of: T): Box<T> { return null!; }
export class Holder {
    readonly early = owned(this, new R());
    readonly late;
    readonly last;
    private other: Q | undefined;
    constructor(q: Q) {
        this.late = owned(this, q);
        if (q) { this.last = q; } else { this.last = new R(); }
    }
    pass(by: number): R { return null!; }
}
export interface Shut { getOne(): R | null; isOpen(): this is Open; }
export interface Open extends Shut {
    getOne(): R;
}
export class Faced implements Face {
    kind = 'face' as const;
    face() {}
    #own = 1;
}
export class Model { text: R | null = null; isResolved(): this is Resolved { return true; } close() {} #own = 1; }
export interface Resolved { readonly text: R; }
export type Reader = { type: 'r'; r(): void };
export type Writer = { type: 'w'; w(): void };
export type Closer = { type: 'c'; c(): void };
interface Loose { [key: string]: any }
interface Known { one?: R; toString(): string }
interface Mixed extends Loose, Known {}
export declare const mixed: Mixed;
export declare const told: Record<string, Q> & { one: R };
export declare const listed: { [n: number]: R };
export declare function firstOf<T>(of: { [n: number]: T }): T;
export declare function someOf(of: Partial<{ one: R; two: Q }>): R;
export declare function someOf(of: any): Q;
export declare function bothOf(of: { one?: R } & { two: Q }): R;
export declare function bothOf(of: any): Q;
export declare function allOf(of: Required<{ one?: R; two: Q }>): R;
export declare function allOf(of: any): Q;
export declare function indexOf(of: { [key: string]: R }): R;
export declare function indexOf(of: any): Q;
export class Sum {
    with(r: R): Sum { return this; }
    sum() {}
}
export declare function onlyRead(of: readonly R[] | undefined): R;
export declare function onlyRead(of: any): Q;
export function tellsR(of: R | Q) { return of instanceof R; }
export function isIt<T>(of: T | undefined): of is T { return of !== undefined; }
export interface Plain {
    take(of: R): void;
}
export interface Wide {
    take(of: S, other?: R): void; wide: true;
}
export function isWide(of: unknown): of is Wide { return true; }
export interface Store { read?(): R; write?(): R; }
export interface Saves extends Store { write(): R; save?(): R; }
export interface Reads extends Store { read(): R; write(): R; }
export interface Opens extends Store { open(): R; }
export function saves(of: Store): of is Saves { return true; }
export declare function reading(of: { read(): R }): R;
export declare function reading(of: any): Q;
export type Lead<T extends any[]> = T extends [] ? [] : T extends [...infer F, Q] ? Lead<F> : T;
export type Last<T extends any[]> = T extends [...any[], infer L] ? L : never;
export type Middle<T extends any[]> = T extends [any, ...infer M, any] ? M : never;
export class Needs {
    constructor(by: (one: R) => void, more: { on(one: Q): void } | undefined, q: Q, other: Q) {}
    needs() {}
}
export declare function create<C extends new (...args: any[]) => unknown, I extends InstanceType<C>>(of: C, ...args: Lead<ConstructorParameters<C>>): I;
";

    const HEAD: &str = "import { R, S, Q, Box, Boxed, Id, Accessor, Maker, Emitter, Event, Shape, Any3, Face, Other, Tagged, Kind, Partly, Turned, Given, Shut, Reader, Writer, Closer } from './types';
import { same, either, first, made, call, through, pick, isR, assertQ, over, handled, later, some, bare, pair, parted, ids, lazy, Space, Holder, Faced, stored, Away, parsed, owned, Model, away, plugs, each, mixed, told, listed, firstOf, someOf, bothOf, allOf, indexOf, Sum, onlyRead, tellsR, isIt, isWide, Plain, Lead, Last, Middle, Needs, create, Store, Reads, Opens, saves, reading } from './types';
import * as all from './types';
export async function use(r: R, s: S, q: Q, rs: R[], box: Box<R>, map: Map<string, Q>, id: Id<Q>, access: Accessor, maker: Maker, shape: Shape, one: Any3, emitter: Emitter<R>, on: Event<Q>, tagged: Tagged, u: unknown, a: any, maybe: R | undefined, yes: boolean, rq: R | Q, text: string, holder: Holder, shut: Shut, rwc: Reader | Writer | Closer) {
";

    /// Each case is a statement, a method it calls, and the line of `TYPES` the call must link to (its start), or \"\" for no link.
    fn check(what: &str, cases: &[(&str, &str, &str)]) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!("galpi-ts-types-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("types.ts"), TYPES).unwrap();
        // What one says of a value must not hold for the next.
        let body: String = cases.iter().map(|(statement, ..)| format!("    if (yes) {{ {statement} }}\n")).collect();
        std::fs::write(dir.join("use.ts"), format!("{HEAD}{body}}}\n")).unwrap();
        let mut index = Index::open(&dir, &dir.join("index.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        while !index.settle(usize::MAX, SHARE).unwrap() {}
        let links = confirmed(index.db()).unwrap();
        let types: Vec<&str> = TYPES.lines().map(str::trim).collect();
        let mut wrong = Vec::new();
        for (at, (statement, name, want)) in cases.iter().enumerate() {
            let line = HEAD.lines().count() + 1 + at;
            let mut got: Vec<String> = links.iter().filter(|link| link.0 == "use.ts" && link.1 == line && link.2 == *name).filter_map(|link| link.6.map(|(from, _)| types[from - 1].to_string())).collect();
            got.dedup();
            let wanted: Vec<&str> = want.split(" + ").filter(|want| !want.is_empty()).collect();
            if got.len() != wanted.len() || !got.iter().all(|got| wanted.iter().any(|want| got.starts_with(want))) {
                wrong.push(format!("{statement}: {name} must link to {wanted:?}, got {got:?}"));
            }
        }
        drop(index);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(wrong.is_empty(), "{what}:\n{}", wrong.join("\n"));
    }

    #[test]
    fn declared_types_say_what_a_value_is() {
        check(
            "declared",
            &[
                ("r.toQ().toR().r();", "r", "r() {}"),
                ("const x: R = a; x.r();", "r", "r() {}"),
                ("shape.nested.deep.q();", "q", "q() {}"),
                ("shape.maybe?.r();", "r", "r() {}"),
                ("shape['r'].r();", "r", "r() {}"),
                ("shape.list[0].r();", "r", "r() {}"),
                ("shape.act();", "act", "export interface Shape"),
                ("shape.q.r();", "r", ""),
                ("a.r();", "r", ""),
                ("s.self().s();", "s", "s() {}"),
                ("ids.two.three.q();", "q", "q() {}"),
                ("all.ids.one.r();", "r", "r() {}"),
                ("Space.open().r2();", "r2", "export namespace Space"),
                ("Space.open();", "open", "export namespace Space"),
                ("Space.shut();", "shut", ""),
                ("(a as R).r();", "r", "r() {}"),
                ("(<Q>a).q();", "q", "q() {}"),
                ("(a satisfies R).r();", "r", ""),
                ("maybe!.r();", "r", "r() {}"),
                ("R.of().r();", "r", "r() {}"),
            ],
        );
    }

    #[test]
    fn type_arguments_replace_type_parameters() {
        check(
            "arguments",
            &[
                ("box.get().r();", "r", "r() {}"),
                ("box.item.r();", "r", "r() {}"),
                ("new Boxed(a).get().r();", "r", "r() {}"),
                ("new Box(q).get().q();", "q", "q() {}"),
                ("Box.make(q).item.q();", "q", "q() {}"),
                ("holder.early.get().r();", "r", "r() {}"),
                ("owned(localStorage, r).get().r();", "r", "r() {}"),
                ("holder.late.get().q();", "q", "q() {}"),
                ("const x = holder.last; if (x instanceof Q) x.q();", "q", "q() {}"),
                ("box.map(x => x.toQ()).get().q();", "q", "q() {}"),
                ("box.map(x => x.toQ()).get().r();", "r", ""),
                ("map.get('a')!.q();", "q", "q() {}"),
                ("[...map.values()][0].q();", "q", "q() {}"),
                ("access.get(id).q();", "q", "q() {}"),
                ("new maker().q();", "q", "q() {}"),
                ("maker.make().r();", "r", "r() {}"),
                ("same(r).r();", "r", "r() {}"),
                ("same<Q>(a).q();", "q", "q() {}"),
                ("either(s, r).r();", "r", "r() {}"),
                ("first(rs)!.r();", "r", "r() {}"),
                ("made(Q).q();", "q", "q() {}"),
                ("call(() => q).q();", "q", "q() {}"),
                ("through(r, x => x.toQ()).q();", "q", "q() {}"),
                ("pick(shape, 'q').q();", "q", "q() {}"),
                ("pick(shape, 'q').r();", "r", ""),
            ],
        );
    }

    #[test]
    fn a_functions_parameters_get_what_it_is_written_for() {
        check(
            "wanted",
            &[
                ("rs.forEach(x => x.r());", "r", "r() {}"),
                ("rs.map(x => x.toQ()).forEach(x => x.q());", "q", "q() {}"),
                ("box.each(function (x) { x.r(); });", "r", "r() {}"),
                ("emitter.event(e => e.r());", "r", "r() {}"),
                ("on(e => { e.q(); });", "q", "q() {}"),
                ("handled({ on: x => x.r() });", "r", "r() {}"),
                ("handled({ on() {}, off(x) { x.q(); } });", "q", "q() {}"),
                ("const by: (x: Q) => void = x => x.q();", "q", "q() {}"),
                ("later().then(x => x.r());", "r", "r() {}"),
                ("Promise.all([later(), q]).then(([x, y]) => { y.q(); });", "q", "q() {}"),
                ("rs.reduce((all, x) => { x.r(); return all; }, 0);", "r", "r() {}"),
                ("rs.filter(x => x).sort((x, y) => { y.r(); return 0; });", "r", "r() {}"),
                ("Object.entries({ k: q }).forEach(([k, v]) => v.q());", "q", "q() {}"),
            ],
        );
    }

    #[test]
    fn what_a_function_returns_is_read_from_its_body() {
        check(
            "returned",
            &[
                ("bare().r();", "r", "r() {}"),
                ("(await later()).r();", "r", "r() {}"),
                ("for (const x of some()) x.r();", "r", "r() {}"),
                ("const [x, y] = pair(); y.q();", "q", "q() {}"),
                ("const { left, right: z } = parted(); z.q();", "q", "q() {}"),
                ("const { nested: { deep } } = shape; deep.q();", "q", "q() {}"),
                ("const { r: x, ...rest } = shape; rest.q.q();", "q", "q() {}"),
                ("const { act } = shape; act();", "act", "export interface Shape"),
                ("const { act: go } = shape; go();", "act", "export interface Shape"),
                ("const f = ({ act = () => {} }: Shape) => act();", "act", "export interface Shape"),
                ("new Away(a).r();", "r", "export class Away"),
                ("(await away()).r();", "r", "export class Away"),
                ("const x: InstanceType<typeof Away> = a; x.r();", "r", "export class Away"),
                ("parsed(a).r();", "r", "r() {}"),
                ("lazy(() => q).value.q();", "q", "q() {}"),
                ("const f = () => yes ? r : s; f().r();", "r", "r() {}"),
                ("const f = () => yes ? r : q; f().r();", "r", ""),
                ("const f = holder.pass.bind(holder); f(1).r();", "r", "r() {}"),
                ("const f = holder.pass.bind(holder, 1); f().r();", "r", "r() {}"),
                ("holder.pass.call(holder, 1).r();", "r", "r() {}"),
                ("over('a').r();", "r", "r() {}"),
                ("over(1).q();", "q", "q() {}"),
                ("over(a).q();", "q", ""),
            ],
        );
    }

    #[test]
    fn checks_narrow_a_union() {
        check(
            "narrowed",
            &[
                ("if (rq instanceof Q) rq.q();", "q", "q() {}"),
                ("if (!(rq instanceof Q)) rq.r();", "r", "r() {}"),
                ("if (rq instanceof Q) return; rq.r();", "r", "r() {}"),
                ("if (isR(u)) u.r();", "r", "r() {}"),
                ("assertQ(u); u.q();", "q", "q() {}"),
                ("if (one.kind === 'other') one.other();", "other", "export interface Other"),
                ("if (one.kind !== 'other' && one.kind !== 'face') one.third();", "third", "export interface Third"),
                ("switch (one.kind) { case 'face': one.face(); break; case 'other': break; default: one.third(); }", "third", "export interface Third"),
                ("if ('face' in one) one.face();", "face", "export interface Face"),
                ("if (tagged.tag === Kind.B) tagged.value.q();", "q", "q() {}"),
                ("u instanceof R && u.r();", "r", "r() {}"),
                ("if (!shut.isOpen()) return; shut.getOne();", "getOne", "getOne(): R;"),
                ("shut.getOne();", "getOne", "export interface Shut"),
                ("if (one instanceof Faced) one.face();", "face", "face() {}"),
                ("if (rwc.type === 'r' || rwc.type === 'w') { if (rwc.type !== 'w') rwc.r(); }", "r", "export type Reader"),
                ("if (rwc.type !== 'r' && rwc.type !== 'w') return; if (rwc.type !== 'r') rwc.w();", "w", "export type Writer"),
                ("if (!isR(rq) && !(rq instanceof S)) rq.q();", "q", "q() {}"),
                ("const x: R | Q = new Q(); x.q();", "q", "q() {}"),
                ("let x: Reader | Writer = a; if (x.type === 'r') { x = a; if (x.type === 'r') return; x.w(); }", "w", "export type Writer"),
                ("const x = maybe ?? q; if (x instanceof R) x.r();", "r", "r() {}"),
                ("const m = new Model(); if (!m.isResolved()) m.close();", "close", "export class Model"),
                ("const m = new Model(); if (m.isResolved()) m.text.r();", "r", "r() {}"),
                ("const m = new Model(); if (m.isResolved()) m.close();", "close", "export class Model"),
                ("const f: Shape | (() => R) = a; (f instanceof Function ? shape : f).act();", "act", "export interface Shape"),
                ("const x: R[] | 'a' = a; if (Array.isArray(x)) x[0].r();", "r", "r() {}"),
                ("const x: Plain | undefined = a; if (isWide(x)) x.take(a);", "take", "take(of: S, other?: R): void; wide"),
                ("const x: Plain | R = a; if (isWide(x)) x.take(a);", "take", "take(of: S, other?: R): void; wide"),
                ("const x: Reads | Opens = a; if (saves(x)) x.save?.();", "save", "export interface Saves"),
                ("const x: Reads = a; if (saves(x)) x.save?.();", "save", ""),
                ("const x: Store = a; if (saves(x)) x.save?.();", "save", "export interface Saves"),
                ("const x: R | 'a' | 'b' = a; if (typeof x === 'string') { return x === 'a' ? 1 : 2; } x.r();", "r", "r() {}"),
                ("const x: R | 'a' | 'b' = a; if (typeof x === 'string') { if (text) x.at(1); return; } try { if (text) return; } finally { x.r(); }", "r", "r() {}"),
                ("const x: R | 'a' | 'b' = a; const y = typeof x === 'string' ? (yes ? 1 : 2) : x.r();", "r", "r() {}"),
            ],
        );
    }

    #[test]
    fn arguments_get_their_types_from_what_is_called() {
        check(
            "wanted",
            &[
                ("create(Needs, x => x.r());", "r", "r() {}"),
                ("create(Needs, x => x.r()).needs();", "needs", "needs() {}"),
                ("create(Needs, x => x.r(), { on: x => x.q() });", "q", "q() {}"),
                ("const x: Last<[R, S, Q]> = a; x.q();", "q", "q() {}"),
                ("const x: Middle<[R, S, Q]> = a; x[0].s();", "s", "s() {}"),
                ("const x: Lead<[R, Q]> = a; x[0].r();", "r", "r() {}"),
                ("const x: Lead<[Q, R]> = a; x[0].q();", "q", "q() {}"),
                ("const x: R[] | Q[] = a; x.map(x => x instanceof R && x.r());", "r", "r() {}"),
                ("const x: Face[] | Other[] = a; x.forEach(x => x.kind === 'face' ? x.face() : x.other());", "other", "export interface Other"),
                ("const x: Map<string, R[]> | Map<string, Q[]> = a; x.forEach(x => x.forEach(x => x instanceof Q && x.q()));", "q", "q() {}"),
                ("new Map([['a', new R()], ['b', new R()]]).get('a')?.r();", "r", "r() {}"),
                ("const x: Store = a; reading(x).q();", "q", "q() {}"),
                ("const x: Reads = a; reading(x).r();", "r", "r() {}"),
            ],
        );
    }

    #[test]
    fn a_function_tells_of_its_parameter_without_saying_so() {
        check(
            "told",
            &[
                ("[one].filter(x => x.kind === 'face')[0].face();", "face", "export interface Face"),
                ("const x: Face[] | Other[] = a; x.filter(x => x.kind === 'face')[0].face();", "face", "export interface Face"),
                ("[one].filter(x => x.kind !== 'face' && x.kind !== 'other')[0].third();", "third", "export interface Third"),
                ("[one].filter((x) => { return (x.kind === 'face'); })[0].face();", "face", "export interface Face"),
                ("[one].filter(function (x) { const y = 1; return x.kind === 'face'; })[0].face();", "face", "export interface Face"),
                ("[one].filter(x => { if (yes) return false; return x.kind === 'face'; })[0].face();", "face", ""),
                ("[one].filter(x => x.kind === 'face' && yes)[0].face();", "face", ""),
                ("[one].filter(x => x.kind === 'face' || x.kind === 'other').filter(x => x.kind !== 'face')[0].other();", "other", "export interface Other"),
                ("[one].filter(x => typeof x === 'object' && x.kind === 'face')[0].face();", "face", "export interface Face"),
                ("[one].filter(x => !!x && x.kind === 'face')[0].face();", "face", "export interface Face"),
                ("[one].filter(x => x && x.kind === 'face')[0].face();", "face", "export interface Face"),
                ("[one, undefined].filter(x => x && x.kind === 'face')[0].face();", "face", ""),
                ("[one, undefined].filter(x => !!x && x.kind === 'face')[0].face();", "face", "export interface Face"),
                ("[one].filter((x, at) => at > 1 && x.kind === 'face')[0].face();", "face", ""),
                ("[one].filter(({ kind }) => kind === 'face')[0].face();", "face", ""),
                ("[one].find(x => x.kind === 'face')?.face();", "face", "export interface Face"),
                ("[one].filter((x): boolean => x.kind === 'face')[0].face();", "face", ""),
                ("[one].filter(async x => x.kind === 'face')[0].face();", "face", ""),
                ("[one].filter(x => x instanceof Faced)[0].face();", "face", "face() {}"),
                ("[rq].filter(x => x instanceof R)[0].r();", "r", "r() {}"),
                ("[rq].filter(x => isR(x))[0].r();", "r", "r() {}"),
                ("[rq].filter(x => isIt(x) && x instanceof R)[0].r();", "r", "r() {}"),
                ("[u].filter(x => x instanceof R)[0].r();", "r", "r() {}"),
                ("[rs].filter(x => x.length > 0)[0][0].r();", "r", "r() {}"),
                ("if (tellsR(rq)) rq.r();", "r", "r() {}"),
                ("if (!tellsR(rq)) rq.q();", "q", "q() {}"),
                ("[rq].filter(tellsR)[0].r();", "r", "r() {}"),
                ("const tells = (x: Any3) => x.kind === 'face'; if (tells(one)) one.face();", "face", "export interface Face"),
                ("const tells = (x: Any3) => x.kind === 'face'; [one].filter(tells)[0].face();", "face", "export interface Face"),
                ("const tells = (x: Any3) => { x = one; return x.kind === 'face'; }; [one].filter(tells)[0].face();", "face", ""),
            ],
        );
    }

    #[test]
    fn types_made_from_types() {
        check(
            "made",
            &[
                ("plugs(Kind.A)[0].value.r();", "r", "r() {}"),
                ("plugs(Kind.B)[0].value.q.q();", "q", "q() {}"),
                ("each[Kind.A].q();", "q", "q() {}"),
                ("each[yes ? Kind.A : Kind.B].q();", "q", "q() {}"),
                ("const x: Record<string, Q> = a; x[a].q();", "q", "q() {}"),
                ("const x: Partly<Shape> = a; x.r!.r();", "r", "r() {}"),
                ("const x: Partly<Shape> = a; x.act?.();", "act", "export interface Shape"),
                ("const x: Turned<Shape> = a; x.q.get().q();", "q", "q() {}"),
                ("const x: Given<Box<Q>> = a; x.q();", "q", "q() {}"),
                ("const x: Omit<Shape, 'q'> = a; x.r.r();", "r", "r() {}"),
                ("const x: Omit<Shape, 'q'> = a; x.act();", "act", "export interface Shape"),
                ("const x: Pick<Shape, 'act'> = a; x.act();", "act", "export interface Shape"),
                ("const x: ReturnType<typeof bare> = a; x.r();", "r", "r() {}"),
                ("const x: InstanceType<typeof Q> = a; x.q();", "q", "q() {}"),
                ("const x: Record<string, R> = a; x.k.r();", "r", "r() {}"),
                ("const x: Awaited<ReturnType<typeof later>> = a; x.r();", "r", "r() {}"),
                ("const x: NonNullable<Shape['maybe']> = a; x.r();", "r", "r() {}"),
                ("const x: Parameters<typeof handled>[0] = a; x.on(r);", "on", ""),
                ("const x: Extract<Any3, { kind: 'face' }> = a; x.face();", "face", "export interface Face"),
            ],
        );
    }

    #[test]
    fn values_that_meet_are_one_of_their_types() {
        check(
            "meet",
            &[
                ("for (const { run } of [{ run: () => r }, { run: () => r }]) run().r();", "r", "r() {}"),
                ("[r, s][0].r();", "r", "r() {}"),
                ("[r, q][0].r();", "r", ""),
                ("let x; if (yes) x = r; else x = s; x.r();", "r", "r() {}"),
                ("(maybe || s).r();", "r", "r() {}"),
                ("(yes && r || s).r();", "r", "r() {}"),
                ("(yes ? localStorage : stored).getItem('a');", "getItem", "export const stored"),
            ],
        );
    }

    #[test]
    fn a_name_is_what_it_was_given_last() {
        check(
            "given",
            &[
                ("let x; if (yes) { x = r; x.r(); } x = q; x.q();", "r", "r() {}"),
                ("let x; if (yes) { x = r; x.r(); } x = q; x.q();", "q", "q() {}"),
                ("let x; if (yes) x = r; x?.r(); x = q;", "r", "r() {}"),
                ("let x; for (const y of rs) { x?.r(); x = y; }", "r", "r() {}"),
                ("let x; try { x = r; } finally { yes; } x.r(); x = q;", "r", "r() {}"),
                ("let x: R | Q = a; x = r; x.r();", "r", "r() {}"),
                ("let x: R | Q = a; if (yes) { x = r; } else { x = new R(); } x.r();", "r", "r() {}"),
                ("let x: R | Q = a; if (yes) { x = r; } x.r();", "r", ""),
                ("let x: R | Q = q; if (yes) { x = r; } else { return; } x.r();", "r", "r() {}"),
                ("let x: R | Q = r; while (yes) { x.r(); x = q; }", "r", ""),
                ("let x: R | Q = q; while (yes) { x = r; x.r(); }", "r", "r() {}"),
                ("let x: R | Q = r; if (yes) { x = q; } else { x.r(); }", "r", "r() {}"),
                ("let x: R | Q = a; switch (text) { case 'a': x = r; break; case 'b': { x = new R(); break; } default: return; } x.r();", "r", "r() {}"),
                ("let x: R | Q = a; switch (text) { case 'a': x = r; break; case 'b': if (yes) { x = q; break; } x = r; break; default: return; } x.r();", "r", ""),
                ("let x: R | Q = q; switch (text) { case 'a': x = r; default: x.r(); }", "r", ""),
                ("let x: R | Q = r; switch (text) { case 'a': x = q; break; } x.r();", "r", ""),
                ("let x: R | Q = r; try { x = q; } catch { return; } x.q();", "q", "q() {}"),
                ("let x: R | Q = r; try { x = q; } catch { yes; } x.q();", "q", ""),
                ("let x: R | Q = q; yes && (x = r); x.q();", "q", ""),
                ("let x: R | Q = q; x = yes ? r : new R(); x.r();", "r", "r() {}"),
                ("let x: R | Q = r; [x] = [q]; x.q();", "q", "q() {}"),
                ("class C { one: R | Q = a; f() { this.one = new R(); this.one.r(); } }", "r", "r() {}"),
                ("class C { one: R | Q = a; f(c: C) { this.one = new R(); c.one.r(); } }", "r", ""),
            ],
        );
    }

    #[test]
    fn a_namespace_a_file_exports_whole_gives_its_names() {
        let dir = std::env::temp_dir().join(format!("galpi-ts-types-{}-whole", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("whole.ts"), "namespace all {\n  export class C {\n    c() {}\n  }\n}\nexport = all;\n").unwrap();
        std::fs::write(dir.join("use.ts"), "import all, { C } from './whole';\nexport function use(one: C, two: all.C) {\n  one.c();\n  two.c();\n  new C().c();\n}\n").unwrap();
        let mut index = Index::open(&dir, &dir.join("index.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        while !index.settle(usize::MAX, SHARE).unwrap() {}
        let found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|link| link.2 == "c").map(|link| (link.1, link.6.unwrap().0)).collect();
        drop(index);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(found, [(3, 3), (4, 3), (5, 3)]);
    }

    #[test]
    fn operators_and_declarations_the_grammar_groups_otherwise() {
        check(
            "grouped",
            &[
                ("const x = !!same<R>(r).r();", "r", "r() {}"),
                ("const x = 1 + same<R>(r).r();", "r", "r() {}"),
                ("const x = await same<R>(r); x.r();", "r", "r() {}"),
                ("const x = await same<R>(r).toQ(); x.q();", "q", "q() {}"),
                ("using x = r; x.r();", "r", "r() {}"),
                ("await using x = r; x.r();", "r", "r() {}"),
                ("let i = 0; rs[i + 1].r();", "r", "r() {}"),
                ("let i = 0; i += 1; rs[i].r();", "r", "r() {}"),
                ("const [x, y] = [r, q] as const; y.q();", "q", "q() {}"),
                ("const two = () => [r, q] as const; const [, y] = two(); y.q();", "q", "q() {}"),
                ("const two = () => [r, q]; const [, y] = two(); y.q();", "q", ""),
                ("const two = () => [r, [q]] as const; two()[1][0].q();", "q", "q() {}"),
                ("const x = !shape.maybe!.self().toQ();", "self", "self(): this { return this; }"),
                ("const x = 1 < shape.maybe!.toQ().q();", "q", "q() {}"),
                ("const x = await same(r)!.toQ(); x.q();", "q", "q() {}"),
                ("const x = shape.maybe && shape.maybe!.toQ(); x.q();", "q", "q() {}"),
                ("if (!isR!(rq)) { rq.q(); }", "q", "q() {}"),
                ("if (yes && isR!(rq)) { rq.r(); }", "r", "r() {}"),
                ("const x = isR(rq) && rq!.toQ().q();", "q", "q() {}"),
                ("let x: readonly R[] | undefined; onlyRead(x).r();", "r", "r() {}"),
                ("Object.fromEntries(Object.entries({ a: r }).map(([id, x]) => [id, same(x)])).a.r();", "r", "r() {}"),
                ("Object.values(rs).reduce((all, x) => all.with(x), new Sum()).sum();", "sum", "sum() {}"),
            ],
        );
    }

    #[test]
    fn a_member_declared_by_name_goes_before_an_index_signature() {
        check(
            "names",
            &[
                ("mixed.one.r();", "r", "r() {}"),
                ("mixed.other.r();", "r", ""),
                ("mixed.toString().r();", "r", ""),
                ("told.one.r();", "r", "r() {}"),
                ("told.more.q();", "q", "q() {}"),
                ("listed[0].r();", "r", "r() {}"),
                ("listed.none.r();", "r", ""),
                ("firstOf(listed).r();", "r", "r() {}"),
                ("firstOf(told).q();", "q", "q() {}"),
                ("Object.values(listed)[0].r();", "r", "r() {}"),
                ("Object.values({ a: r, b: r })[0].r();", "r", "r() {}"),
                ("Object.values(rs)[0].r();", "r", "r() {}"),
                ("someOf({ one: r }).r();", "r", "r() {}"),
                ("someOf({ none: r }).q();", "q", "q() {}"),
                ("someOf({}).r();", "r", "r() {}"),
                ("bothOf({ one: r, two: q }).r();", "r", "r() {}"),
                ("bothOf({ two: q }).r();", "r", "r() {}"),
                ("bothOf({ one: r }).q();", "q", "q() {}"),
                ("allOf({ one: r }).q();", "q", "q() {}"),
                ("allOf({ one: r, two: q }).r();", "r", "r() {}"),
                ("indexOf({ a: r, b: r }).r();", "r", "r() {}"),
                ("indexOf({ a: r, b: q }).q();", "q", "q() {}"),
                ("indexOf(box).q();", "q", "q() {}"),
            ],
        );
    }

    /// Whole files. A line's comment `//=` names what its calls link to, each with the line (`file:line` in another file). A line without one links nothing.
    const FILES: [(&str, &str); 4] = [
        (
            "a.ts",
            "import { sent, made } from './b';
class Item { go() {} next() { return this; } static make() { return new Item(); } } //= Item 2
class Host { part!: Item; run() {} }
class Base { kept() {} static shared() {} }
interface Port { stop(): void; page: () => Item; later: () => Item | null }
type Props = { doc: Item; docs: Item[]; get(name: string): string; nested: { inner: Item } };
type Handler = (one: Item, two: Host, three?: Port) => void;
type Make = (host: Host) => Item;
declare const outside: any;
class Box extends Base {
    items: Item[] = [];
    held = this.items;
    made = Item.make(); //= make 2
    kind?: Item;
    private static pool: Host;
    constructor(private readonly one: Item, plain: Item) {
        super();
        plain.go(); //= go 2
        this.one.go(); //= go 2
    }
    typed(this: Host) {
        this.run(); //= run 3
        this.part.go(); //= go 2
    }
    all(list: readonly Item[]) {
        this.items[0].go(); //= go 2
        list[1].next().go(); //= next 2, go 2
        this.held[0].go(); //= go 2
        this.made.go(); //= go 2
        this.kind!.go(); //= go 2
        this.items.push(this.one);
        this.kept(); //= kept 4
        super.kept(); //= kept 4
        [1].forEach(() => this.all([])); //= all 25
        (function (this: any) { this.all(); })();
        const { kept } = this;
        kept(); //= kept 4
        for (const x of list) x.go(); //= go 2
        for (const x of this.items) x.go(); //= go 2
        list.forEach(x => x.go()); //= go 2
        list.filter((x: Item) => x.go()); //= go 2
        const copy = this.items.slice(); copy[0].go(); //= go 2
        for (const x of (list.slice()).reverse()) x.go(); //= go 2
        this.items.filter(x => x).forEach(x => x.go()); //= go 2
    }
    static build() {
        this.shared(); //= shared 4
        this.pool.run(); //= run 3
        Box.shared(); //= shared 4
    }
}
function start() {
    const stop = () => {};
    const plain = outside;
    return { stop, hold: wait, plain, again() {}, later: () => {}, wait };
    function wait() {}
}
const make = () => ({ start });
function either(flag: boolean) {
    if (flag) { const run = () => {}; return { run }; }
    const run = () => {}; return { run };
}
function over(extra: { more: number }) { const f = () => {}; return { f, ...extra }; }
function built() { const item = new Item(); return { item, n: 1 }; } //= Item 2
const passed = () => { const { item } = built(); return { item }; }; //= built 64
function written(): Port { return null!; }
async function loaded(): Promise<Item> { return null!; }
const cast = ((x: Host) => x.part) as Make;
const handler: Handler = (one, two, three) => {
    one.go(); //= go 2
    two.run(); //= run 3
    three!.stop(); //= stop 5
};
async function use({ doc, docs }: Props, { doc: other }: { doc: Item | null }, { nested: { inner } }: Props, p: Props, part: Pick<Props, 'doc'>, flag: boolean) {
    doc.go(); //= go 2
    docs[0].go(); //= go 2
    other!.go(); //= go 2
    inner.go(); //= go 2
    p.get('a'); //= get 6
    part.doc.go(); //= go 2
    const { stop, hold, plain, again, later, wait } = start(); //= start 52
    stop(); //= stop 53
    hold();
    plain();
    again(); //= again 55
    later(); //= later 55
    wait(); //= wait 56
    start().stop(); //= start 52, stop 53
    const h = start(); h.hold(); //= start 52
    make().start(); //= make 58, start 52
    either(true).run(); //= either 59, run 60
    over({ more: 1 }).f(); //= over 63, f 63
    const { stop: end } = start(); //= start 52
    end(); //= stop 53
    written().stop(); //= written 66, stop 5
    written().page().go(); //= written 66, go 2
    written().later()!.go(); //= written 66, go 2
    const { page, stop: last } = written(); //= written 66
    page().go(); //= go 2
    last(); //= stop 5
    const { item } = passed(); //= passed 65
    item.go(); //= go 2
    cast(null!).go(); //= cast 68, go 2
    const some = flag ? start() : null; some!.stop(); //= start 52, stop 53
    const none = flag ? undefined : await loaded(); none!.go(); //= loaded 67, go 2
    (outside as Item).go(); //= go 2
    (outside as typeof Item).make(); //= make 2
    const sum = p.docs.length + 1; sum.toFixed();
    (await loaded()).go(); //= loaded 67, go 2
    setTimeout(() => { late.go(); }); const late = built().item; //= built 64, go 2
    sent.inner.act(); //= act b.ts:1
    made.act(); //= act b.ts:1
    outside.go();
    far().go(); //= far 117, go 2
    lost().go(); //= lost 120
}
function far() { return next(); } //= next 118
function next() { return begin(); } //= begin 119
function begin() { return new Item(); } //= Item 2
function lost() { return outside(); } //= outside 9
import * as whole from './b';
const kept = whole;
kept.made.act(); //= act b.ts:1
",
        ),
        (
            "b.ts",
            "class Doc { act() {} copy() { return new Doc(); } } //= Doc 1
export const sent = { inner: new Doc() }; //= Doc 1
const doc = new Doc(); //= Doc 1
export const made = doc.copy(); //= copy 1
",
        ),
        (
            "c.js",
            "import { made, sent } from './b';
class C { f() {} }
class B { b() {} }
class A extends B {
    x = new C(); //= C 2
    m() {
        this.x.f(); //= f 2
        this.b(); //= b 3
    }
}
const top = new A(); //= A 4
top.m(); //= m 6
export function button(props, flag, a, b) {
    const { made } = props;
    made.act();
    const { sent } = flag ? a : b;
    sent.inner.act();
}
export function plain() { made.act(); } //= act b.ts:1
",
        ),
        // A subclass that writes the type of a property again says what is inferred from it, not what it passes to its base.
        (
            "d.ts",
            "export interface Plain { listen(): void }
export interface Narrow extends Plain { listen(): void; more(): void }
export class Base<A = any, T = Plain> { kind: T; use(a: A) {} }
export class Sub extends Base<string> { kind: Narrow; }
export class Low extends Sub {}
type From<B extends Base> = B extends Base<any, infer T> ? T : Plain;
export function make<B extends Base, T extends Plain = From<B>>(of: B): T { return null!; }
make(new Sub()).listen(); //= make 7, Sub 4, listen 2
make(new Low()).listen(); //= make 7, Low 5, listen 2
make(new Low()).more(); //= make 7, Low 5, more 2
make(new Base()).listen(); //= make 7, Base 3, listen 1
",
        ),
    ];

    #[test]
    fn whole_files_link_to_what_their_values_and_types_say() {
        let dir = std::env::temp_dir().join(format!("galpi-ts-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (file, text) in FILES {
            std::fs::write(dir.join(file), text).unwrap();
        }
        let mut index = Index::open(&dir, &dir.join("index.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        while !index.settle(usize::MAX, SHARE).unwrap() {}
        let mut links: std::collections::BTreeSet<(String, usize, String)> = std::collections::BTreeSet::new();
        for (file, line, name, _, to, _, lines) in confirmed(index.db()).unwrap() {
            let from = lines.map_or(0, |(from, _)| from);
            links.insert((file.clone(), line, if to == file { format!("{name} {from}") } else { format!("{name} {to}:{from}") }));
        }
        let mut wanted = std::collections::BTreeSet::new();
        for (file, text) in FILES {
            for (at, line) in text.lines().enumerate() {
                let Some((_, list)) = line.split_once("//= ") else { continue };
                wanted.extend(list.split(", ").map(|link| (file.to_string(), at + 1, link.to_string())));
            }
        }
        drop(index);
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(links.difference(&wanted).collect::<Vec<_>>(), Vec::<&(String, usize, String)>::new(), "links nobody asked for");
        assert_eq!(wanted.difference(&links).collect::<Vec<_>>(), Vec::<&(String, usize, String)>::new(), "links that are missing");
    }

    /// Calls of `act` on what is from outside are not left open, unless it was given something of this repository that has an `act`: then it may be that one.
    #[test]
    fn calls_on_values_from_outside_are_not_left_open() {
        const OWN: &str = "export class Own { act() {} each() {} }\nexport class Bare { other() {} own: Own }\nexport class Held extends Far { own() {} }\nimport { Far } from 'far';\n";
        const USE: &str = "import { far, Far, Box, type Kit } from 'far';
import * as all from 'far/all';
import { lost } from '@app/lost';
import { near } from './near';
import { Own, Held, Bare } from './own';
declare const bare: Bare, boxed: Box<Bare>, box: Box<Own>, kit: Kit, own: Own, held: Held, both: Kit | string, half: Kit | Own;
declare const kept: { far: Far, list: string[] }, faced: Box<Kit>;
export function all_of(any, text: string, typed: Kit, item: Kit['deep'], T: Far) {
    far.act();
    far.deep.er.act();
    all.act();
    all.deep.act();
    new Far().act();
    typed.act();
    typed.deep.act();
    kept.far.act();
    kept.list.act();
    text.act();
    [1, 2].act();
    both.act();
    held.act();
    faced.act();
    document.act();
    ({ ...far, other: 1 }).act();
    window.act(); //= open
    undeclared.act(); //= open
    ({ act: own.act, ...far }).act(); //= open
    const list = ['x'], more = far.make({ list, one: far.one(2) });
    more.act();
    for (const one of more.items) one.act();
    lost.act(); //= open
    near.act(); //= open
    any.act(); //= open
    far().act();
    far.make(1, { deep: ['x'] }).deep[0].act();
    boxed.act();
    boxed.item.act();
    far(bare).act();
    far(bare).deep(1).er.act();
    new Box(bare).item.act();
    far(() => bare)().act();
    (await far.make(boxed, [bare])).act();
    box.act(); //= open
    boxed.own.act(); //= open
    far(() => own)().act(); //= open
    far([own]).deep(1).er.act(); //= open
    far(Own).act(); //= open
    far(any).act(); //= open
    far.actual('./own').act(); //= open
    box.item.act(); //= open
    new Box(own).item.act(); //= open
    far(own).act(); //= open
    far<Own>().act(); //= open
    (await box).act(); //= open
    half.act();
    [far(own)].map(one => one.act()); //= open
}
";
        let dir = std::env::temp_dir().join(format!("galpi-ts-outside-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tsconfig.json"), "{ \"compilerOptions\": { \"paths\": { \"@app/*\": [\"./*\"] } } }").unwrap();
        std::fs::write(dir.join("own.ts"), OWN).unwrap();
        std::fs::write(dir.join("use.ts"), USE).unwrap();
        let mut index = Index::open(&dir, &dir.join("index.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        while !index.settle(usize::MAX, SHARE).unwrap() {}
        let db = index.db();
        let open: Vec<usize> = db.prepare("SELECT c.line FROM loose l JOIN call c ON c.id = l.call WHERE l.name = 'act' ORDER BY 1").unwrap().query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
        let lines: Vec<&str> = USE.lines().collect();
        let wanted: Vec<&str> = lines.iter().copied().filter(|line| line.ends_with("//= open")).collect();
        assert_eq!(open.iter().map(|line| lines[line - 1]).collect::<Vec<_>>(), wanted);
        drop(index);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Shows how a call of an index is worked out. DB is the index, AT its file:line, NAME the called name, DEPTH how deep to go (12).
    /// DB=x.sqlite AT=a.ts:3 NAME=run cargo test --lib explain -- --ignored --nocapture
    #[test]
    #[ignore = "a tool for looking into one call"]
    fn explain() {
        let get = |name: &str| std::env::var(name).unwrap_or_default();
        if let Ok(text) = std::fs::read_to_string(get("TREE")) {
            let mut parser = tree_sitter::Parser::new();
            parser.set_language(&tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into()).unwrap();
            let tree = parser.parse(&text, None).unwrap();
            let mut walk = tree.walk();
            tree.root_node().named_children(&mut walk).for_each(|node| println!("{}\n    {}", &text[node.byte_range()], node.to_sexp()));
            return;
        }
        // LIST names a file with a call a line instead: `path:line name`.
        let list = std::fs::read_to_string(get("LIST")).unwrap_or_else(|_| format!("{} {}", get("AT"), get("NAME")));
        let db = crate::index::reader(std::path::Path::new(&get("DB"))).unwrap();
        let work = || {
          let mut rules = super::Rules::new(&db);
          for (at, name) in list.lines().filter_map(|line| line.rsplit_once(' ')) {
            let (path, line) = at.rsplit_once(':').unwrap();
            let mut calls = db.prepare("SELECT c.file, c.expr FROM call c JOIN file f ON f.id = c.file WHERE f.path = ?1 AND c.line = ?2 AND c.name = ?3").unwrap();
            let calls: Vec<(i64, Option<String>)> = calls.query_map(rusqlite::params![path, line.parse::<i64>().unwrap(), name], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().map(Result::unwrap).collect();
            for (file, expr) in calls {
                let expr = expr.unwrap_or_default();
                println!("{at} {name}: {expr}");
                let Ok(Some(block)) = rules.body(file) else { continue };
                let value = rules.read_value(block, &mut super::Cursor { text: &expr, at: usize::from(expr.starts_with('=')) });
                rules.explain(value, 1, get("DEPTH").parse().unwrap_or(12));
                if get("TYPE") == "1" {
                    let ty = rules.value(value).unwrap_or(super::DARK);
                    rules.explain_type(ty, 1, 12);
                }
                println!("links {:?}, cost {}, height {}", rules.link(file, name, &expr).unwrap(), rules.cost, rules.height);
            }
          }
        };
        struct Lent<T>(T);
        // SAFETY: this thread waits for the other.
        unsafe impl<T> Send for Lent<T> {}
        let work = Lent(work);
        std::thread::scope(|scope| {
            std::thread::Builder::new()
                .stack_size(super::STACK)
                .spawn_scoped(scope, move || {
                    let work = work;
                    (work.0)()
                })
                .unwrap();
        });
    }
}

#[cfg(test)]
impl Rules<'_> {
    /// Why a type is not known, or how its conditions were decided.
    fn explain_type(&mut self, of: Ty, indent: usize, depth: usize) {
        let pad = "  ".repeat(indent);
        let shown = self.shown(of).unwrap_or(DARK);
        println!("{pad}type {} = {}", self.say(of, 3), self.say(shown, 3));
        if depth == 0 {
            return;
        }
        match self.types[of as usize].clone() {
            Type::Alias(decl, args) => {
                if let Ok(body) = self.opened(decl, &args) {
                    self.explain_type(body, indent + 1, depth - 1);
                }
            }
            Type::Union(list) | Type::Both(list) => list.iter().for_each(|one| self.explain_type(*one, indent + 1, depth - 1)),
            Type::At(of, by) => {
                self.explain_type(of, indent + 1, depth - 1);
                self.explain_type(by, indent + 1, depth - 1);
            }
            Type::Awaited(of) | Type::Keys(of) => self.explain_type(of, indent + 1, depth - 1),
            Type::Written(node, env) => match self.nodes[node as usize].clone() {
                Node::When(when) => {
                    let left = self.close(when.left, env);
                    let left = self.shown(left).unwrap_or(DARK);
                    let right = self.close(when.right, env);
                    let right_shown = self.shown(right).unwrap_or(DARK);
                    println!("{pad}  if {} extends {} = {}", self.say(left, 3), self.say(right, 3), self.say(right_shown, 2));
                    let is = self.fits(left, right, 0).unwrap_or(None);
                    match is {
                        None => self.explain_fits(left, right, 0, indent + 2),
                        Some(yes) => {
                            println!("{pad}  {}", if yes { "it does" } else { "it does not" });
                            let next = self.close(if yes { when.yes } else { when.no }, env);
                            self.explain_type(next, indent + 1, depth - 1);
                        }
                    }
                }
                Node::Union(list) | Node::Both(list) => {
                    for one in list.iter() {
                        let one = self.close(*one, env);
                        self.explain_type(one, indent + 1, depth - 1);
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }

    /// Which overloads take the arguments, and why the others do not.
    fn explain_overloads(&mut self, call: ValueId, indent: usize) {
        let pad = "  ".repeat(indent);
        let Value::Call(of) = self.values[call as usize].clone() else { return };
        let callee = self.value(of.callee).unwrap_or(DARK);
        let shown = self.shown(callee).unwrap_or(DARK);
        let Ok(Some(forms)) = self.forms(shown, of.new) else { return println!("{pad}how to call {} is not known", self.say(shown, 2)) };
        for form in forms {
            let takes = self.takes(call, &of, &form, true);
            println!("{pad}overload {}: {:?}", self.say_choice(&Choice::One(form.clone())), takes.as_ref().ok());
            let Some(sig) = form.sig.filter(|_| !matches!(takes, Ok(Some(true)))) else { continue };
            for &var in form.vars.iter() {
                let Some(bound) = self.vars[var as usize].bound else { continue };
                let Ok(given) = self.inferred(call, &form, var, 0) else { continue };
                let Ok(bound) = self.closed(bound, form.env).and_then(|bound| self.filled_others(call, &form, bound, var, 0)) else { continue };
                if self.fits(given, bound, 0).unwrap_or(None) != Some(true) {
                    println!("{pad}  type parameter T{var} is {}, bound {}", self.say(given, 2), self.say(bound, 2));
                    self.explain_fits(given, bound, 0, indent + 2);
                }
            }
            for (at, (_, given)) in of.given.iter().enumerate() {
                let Ok(Some(param)) = self.param(sig, form.env, at) else {
                    println!("{pad}  no parameter {at}");
                    continue;
                };
                let param = self.filled(call, &form, param, 0).unwrap_or(DARK);
                if self.waits(*given, call, 0) {
                    println!("{pad}  argument {at}, a function: {:?}", self.takes_function(*given, param, true).ok());
                    continue;
                }
                let ty = self.value(*given).unwrap_or(DARK);
                if self.fits(ty, param, 0).unwrap_or(None) != Some(true) {
                    println!("{pad}  argument {at}: {} for {}", self.say(ty, 2), self.say(param, 2));
                    self.explain_fits(ty, param, 0, indent + 2);
                }
            }
        }
    }

    /// What makes it not known whether one type fits another.
    fn explain_fits(&mut self, one: Ty, other: Ty, depth: u8, indent: usize) {
        let pad = "  ".repeat(indent);
        let is = self.fits(one, other, depth).unwrap_or(None);
        let (a, b) = (self.shown(one).unwrap_or(DARK), self.shown(other).unwrap_or(DARK));
        println!("{pad}{} fits {}: {is:?}", self.say(a, 2), self.say(b, 2));
        if is == Some(true) || depth > COMPARED || indent > 40 {
            return;
        }
        if is == Some(false) {
            if let Type::Both(list) = self.types[b as usize].clone() {
                return list.iter().for_each(|one| if self.fits(a, *one, depth).unwrap_or(None) == Some(false) { self.explain_fits(a, *one, depth, indent + 1) });
            }
            let Ok(Some(names)) = self.names_of(b) else { return };
            for name in names.iter() {
                let (Ok(wanted), Ok(given)) = (self.find(b, *name), self.find(a, *name)) else { continue };
                if given.there == Some(false) && !wanted.optional {
                    println!("{pad}  it has no {}", self.text(*name));
                } else if given.there == Some(true) && self.fits(given.ty, wanted.ty, depth + 1).unwrap_or(None) == Some(false) {
                    println!("{pad}  .{}", self.text(*name));
                    self.explain_fits(given.ty, wanted.ty, depth + 1, indent + 2);
                }
            }
            return;
        }
        if let Type::Union(list) = self.types[a as usize].clone() {
            return list.iter().for_each(|one| if self.fits(*one, b, depth).unwrap_or(None).is_none() { self.explain_fits(*one, b, depth, indent + 1) });
        }
        if let Type::Union(list) | Type::Both(list) = self.types[b as usize].clone() {
            return list.iter().for_each(|one| if self.fits(a, *one, depth).unwrap_or(None).is_none() { self.explain_fits(a, *one, depth, indent + 1) });
        }
        if let (Type::Instance(_, given), Type::Instance(_, wanted)) = (self.types[a as usize].clone(), self.types[b as usize].clone())
            && given.len() == wanted.len()
            && !given.is_empty()
        {
            given.iter().zip(wanted.iter()).for_each(|(one, other)| if self.fits(*one, *other, depth + 1).unwrap_or(None).is_none() { self.explain_fits(*one, *other, depth + 1, indent + 1) });
        }
        for new in [false, true] {
            let (given, wanted) = (self.forms(a, new).unwrap_or(None), self.forms(b, new).unwrap_or(None));
            match (given, wanted) {
                (_, None) => println!("{pad}  how to call the wanted (new {new}) is not known"),
                (None, Some(wanted)) if !wanted.is_empty() => println!("{pad}  how to call the given (new {new}) is not known"),
                (Some(given), Some(wanted)) if !given.is_empty() && !wanted.is_empty() => {
                    let (mine, theirs) = (self.gives(&given[0]).unwrap_or(DARK), self.gives(&wanted[0]).unwrap_or(DARK));
                    self.explain_fits(mine, theirs, depth + 1, indent + 1);
                }
                _ => {}
            }
        }
        let Ok(Some(names)) = self.names_of(b) else { return println!("{pad}  names of the wanted are not known") };
        for name in names.iter() {
            let (Ok(wanted), Ok(given)) = (self.find(b, *name), self.find(a, *name)) else { continue };
            match given.there {
                None => println!("{pad}  whether it has {} is not known", self.text(*name)),
                Some(true) if self.fits(given.ty, wanted.ty, depth + 1).unwrap_or(None).is_none() => {
                    println!("{pad}  .{}", self.text(*name));
                    self.explain_fits(given.ty, wanted.ty, depth + 1, indent + 2);
                }
                _ => {}
            }
        }
    }

    fn explain(&mut self, value: ValueId, indent: usize, depth: usize) {
        let block = self.value_block[value as usize];
        let pad = "  ".repeat(indent);
        (self.depth, self.cost, self.height) = (0, 0, 0);
        let ty = match self.value(value) {
            Ok(ty) => {
                let shown = self.shown(ty).unwrap_or(DARK);
                if shown == ty { self.say(ty, 3) } else { format!("{}  =  {}", self.say(ty, 2), self.say(shown, 3)) }
            }
            Err(Stop::Cycle) => "stopped: cycle".into(),
            Err(_) => "stopped: too deep".into(),
        };
        let inner: Vec<(String, ValueId)> = match self.values[value as usize].clone() {
            Value::Piece(n) => vec![(format!("L{n}"), self.piece(block, n))],
            Value::Prop(name, of) => vec![(format!(".{}", self.text(name)), of)],
            Value::Index(of, by) => vec![("[of".into(), of), ("by".into(), by)],
            Value::Nth(at, of) => vec![(format!("item {at} of"), of)],
            Value::Without(_, of) | Value::From(_, of) => vec![("rest of".into(), of)],
            Value::Fixed(of) => vec![("as const".into(), of)],
            Value::Await(of) => vec![("await".into(), of)],
            Value::Each(of) => vec![("each of".into(), of)],
            Value::Or(one, other) => vec![("or".into(), one), ("".into(), other)],
            Value::And(_, other) => vec![("and".into(), other)],
            Value::Sum(one, other) => vec![("plus".into(), one), ("".into(), other)],
            Value::Either(list) => list.iter().map(|one| ("either".into(), *one)).collect(),
            Value::Checked(guards, of) => vec![(format!("checked by {}", guards.len()), of)],
            Value::Call(of) => std::iter::once(("callee".to_string(), of.callee)).chain(of.given.iter().map(|(_, given)| ("given".into(), *given))).collect(),
            Value::ThisOf(n) => vec![("this of".into(), self.piece(block, n))],
            Value::List(items) => items.iter().take(4).map(|(_, item)| ("item".into(), *item)).collect(),
            _ => Vec::new(),
        };
        let kind = match &self.values[value as usize] {
            Value::Unread => "unread".to_string(),
            Value::Typed(_) => "typed".into(),
            Value::Name(name) => format!("name {}", self.text(*name)),
            Value::Object(members) => format!("object of {}", members.len()),
            Value::Func(_) => "function".into(),
            Value::Class(name) => format!("class {}", self.text(*name)),
            Value::This(name) => format!("this of {}", self.text(*name)),
            Value::Super(name, _) => format!("super of {}", self.text(*name)),
            Value::Module(name) => format!("module {}", self.text(*name)),
            Value::Call(of) => (if of.new { "new" } else { "call" }).into(),
            Value::Param(_, at) => format!("parameter {at}"),
            _ => String::new(),
        };
        println!("{pad}{kind}: {ty}");
        if depth == 0 {
            return;
        }
        if let (Value::Checked(..), Ok(ty), true) = (self.values[value as usize].clone(), self.value(value), std::env::var("TYPE").is_ok()) {
            let shown = self.shown(ty).unwrap_or(DARK);
            for one in self.members_of(shown) {
                if let Type::Both(list) = self.types[one as usize].clone()
                    && list.len() == 3
                    && list[2] == DARK
                {
                    println!("{pad}  is it both?");
                    self.explain_fits(list[0], list[1], 0, indent + 2);
                    self.explain_fits(list[1], list[0], 0, indent + 2);
                }
            }
        }
        if let Value::Call(_) = self.values[value as usize] {
            let choice = match self.choice(value) {
                Ok(choice) => self.say_choice(&choice),
                Err(_) => "stopped".into(),
            };
            println!("{pad}  uses {choice}");
            if choice.starts_with("an unknown") || choice.contains(" or ") || choice.starts_with("among") {
                self.explain_overloads(value, indent + 2);
            }
        }
        if let Value::Param(func, _) = self.values[value as usize]
            && let func = self.piece(block, func)
            && let Value::Func(sig) = self.values[func as usize]
        {
            let of = self.sigs[sig as usize].clone();
            let wanted = match self.wanted(of.block, &of.wanted) {
                Ok(Some(wanted)) => {
                    let shown = self.shown(wanted).unwrap_or(DARK);
                    format!("{}  =  {}", self.say(wanted, 2), self.say(shown, 3))
                }
                Ok(None) => "nothing".into(),
                Err(_) => "stopped".into(),
            };
            println!("{pad}  written for {}: {wanted}", self.say_wanted(&of.wanted));
            let mut place = &of.wanted;
            while let Wanted::Member(_, of) | Wanted::Element(_, of) = place {
                place = of;
            }
            if let Wanted::Argument(call, _) | Wanted::ReturnOf(call) = place {
                let call = self.piece(of.block, *call);
                self.explain(call, indent + 2, depth - 1);
            }
        }
        if let Value::Prop(name, of) = self.values[value as usize]
            && self.value(value).is_ok_and(|ty| matches!(ty, DARK | ANY) || self.is_away(ty))
        {
            let of = self.value(of).unwrap_or(DARK);
            let of = self.shown(of).unwrap_or(DARK);
            let of = self.bound(of).unwrap_or(DARK);
            self.explain_member(of, name, indent, depth);
        }
        for (what, inner) in inner {
            println!("{pad}  {what}");
            self.explain(inner, indent + 2, depth - 1);
        }
    }

    /// How a member's type is written, and how it is worked out when it is a value.
    fn explain_member(&mut self, of: Ty, name: Name, indent: usize, depth: usize) {
        let pad = "  ".repeat(indent);
        match self.types[of as usize].clone() {
            Type::Instance(decl, _) => {
                let parts = self.decls[decl as usize].parts.clone();
                for part in parts.iter() {
                    let whats: Vec<Member> = match &part.kind {
                        Kind::Class { lines, .. } => lines.get(&(false, name)).into_iter().flatten().copied().collect::<Vec<_>>().into_iter().map(|line| self.line(line)).collect(),
                        Kind::Interface { body, .. } => body.iter().filter(|member| member.name == name).cloned().collect(),
                        _ => Vec::new(),
                    };
                    for member in whats {
                        match member.what {
                            What::Value(value) => {
                                println!("{pad}  declared {} by the value", self.text(name));
                                self.explain(value, indent + 2, depth - 1);
                            }
                            What::Typed(node) => println!("{pad}  declared {}: {}", self.text(name), self.say_node(node, 4)),
                            _ => println!("{pad}  declared {} by a method", self.text(name)),
                        }
                    }
                }
            }
            Type::Made(value, _) => {
                if let Value::Object(members) = self.values[value as usize].clone() {
                    for held in members.iter().filter(|held| held.name == name) {
                        println!("{pad}  held {}", self.text(name));
                        self.explain(held.value, indent + 2, depth - 1);
                    }
                }
            }
            Type::Both(list) | Type::Union(list) => list.iter().for_each(|one| self.explain_member(*one, name, indent, depth)),
            _ => {}
        }
    }

    fn say_wanted(&self, of: &Wanted) -> String {
        match of {
            Wanted::Nothing => "nothing".into(),
            Wanted::Argument(_, at) => format!("argument {at}"),
            Wanted::Member(name, of) => format!("member {} of {}", self.text(*name), self.say_wanted(of)),
            Wanted::Element(at, of) => format!("item {at} of {}", self.say_wanted(of)),
            Wanted::ReturnOf(_) => "what a function returns".into(),
            Wanted::Type(_) => "a type".into(),
            Wanted::Like(_) => "a value".into(),
            Wanted::Attribute(name, _) => format!("attribute {}", self.text(*name)),
        }
    }

    fn say_choice(&mut self, choice: &Choice) -> String {
        match choice {
            Choice::Dark => "an unknown overload".into(),
            Choice::Any => "any".into(),
            Choice::One(form) => {
                let gives = self.gives(form).unwrap_or(DARK);
                let params: Vec<String> = form.sig.map_or(Vec::new(), |sig| {
                    (0..self.sigs[sig as usize].params.len()).map(|at| self.param_own(sig, at, form.env).unwrap_or(DARK)).collect::<Vec<_>>().into_iter().map(|ty| self.say(ty, 2)).collect()
                });
                format!("({}) => {} with {} type parameters", params.join(", "), self.say(gives, 2), form.vars.len())
            }
            Choice::Each(list) => list.iter().map(|one| self.say_choice(one)).collect::<Vec<_>>().join(" and "),
            Choice::Among(forms) => forms.iter().map(|form| self.say_choice(&Choice::One(form.clone()))).collect::<Vec<_>>().join(" or "),
        }
    }

    fn say_node(&self, node: NodeId, depth: u8) -> String {
        let list = |of: &[NodeId]| of.iter().map(|one| self.say_node(*one, depth - 1)).collect::<Vec<_>>().join(", ");
        if depth == 0 {
            return "..".into();
        }
        match &self.nodes[node as usize] {
            Node::Known(ty) => self.say(*ty, depth - 1),
            Node::Var(var) => format!("T{var}"),
            Node::Named(_, name, given) => format!("{}<{}>", self.text(*name), list(given)),
            Node::Union(of) => format!("({})", list(of).replace(", ", " | ")),
            Node::Both(of) => format!("({})", list(of).replace(", ", " & ")),
            Node::Tuple(of) => format!("[{}]", list(&of.iter().map(|(_, of)| *of).collect::<Vec<_>>())),
            Node::Object(members) => format!("{{{}}}", members.iter().take(6).map(|member| self.text(member.name).to_string()).collect::<Vec<_>>().join(", ")),
            Node::Fn(_) => "function type".into(),
            Node::New(_) => "new type".into(),
            Node::TypeOf(_) => "typeof ..".into(),
            Node::KeyOf(of) => format!("keyof {}", self.say_node(*of, depth - 1)),
            Node::At(of, by) => format!("{}[{}]", self.say_node(*of, depth - 1), self.say_node(*by, depth - 1)),
            Node::When(when) => format!("({} extends {} ? {} : {})", self.say_node(when.left, depth - 1), self.say_node(when.right, depth - 1), self.say_node(when.yes, depth - 1), self.say_node(when.no, depth - 1)),
            Node::Mapped(mapped) => format!("{{[T{} in {}]: {}}}", mapped.var, self.say_node(mapped.keys, depth - 1), self.say_node(mapped.ty, depth - 1)),
        }
    }

    fn say(&self, ty: Ty, depth: u8) -> String {
        if depth == 0 {
            return "..".into();
        }
        let list = |of: &[Ty], by: &str| of.iter().take(12).map(|one| self.say(*one, depth - 1)).collect::<Vec<_>>().join(by);
        let named = |decl: &DeclId| self.text(self.decls[*decl as usize].name).to_string();
        let env = |of: Env| self.envs[of as usize].iter().map(|(var, ty)| format!("T{var}={}", self.say(*ty, depth - 1))).collect::<Vec<_>>().join(", ");
        match &self.types[ty as usize] {
            Type::Dark => "DARK".into(),
            Type::Away => "AWAY".into(),
            Type::Lent(given) => format!("LENT<{}>", list(&given, ", ")),
            Type::Any => "any".into(),
            Type::Unknown => "unknown".into(),
            Type::Never => "never".into(),
            Type::Undefined => "undefined".into(),
            Type::String => "string".into(),
            Type::Number => "number".into(),
            Type::Boolean => "boolean".into(),
            Type::Symbol => "symbol".into(),
            Type::BigInt => "bigint".into(),
            Type::Object => "object".into(),
            Type::True => "true".into(),
            Type::False => "false".into(),
            Type::Text(name) => format!("'{}'", self.text(*name)),
            Type::Digits(name) => self.text(*name).to_string(),
            Type::Written(node, own) => format!("[{} with {}]", self.say_node(*node, depth), env(*own)),
            Type::Alias(decl, args) | Type::Instance(decl, args) => format!("{}<{}>", named(decl), list(args, ", ")),
            Type::Side(decl) => format!("class {}", named(decl)),
            Type::Enum(decl) | Type::EnumSide(decl) => format!("enum {}", named(decl)),
            Type::Case(decl, name) => format!("{}.{}", named(decl), self.text(*name)),
            Type::Space(decl) => format!("namespace {}", named(decl)),
            Type::Module(file) => format!("module {file}"),
            Type::Shape(node, own) => format!("{}({})", self.say_node(*node, depth), env(*own)),
            Type::Mapped(node, own) => format!("{}({})", self.say_node(*node, depth), env(*own)),
            Type::Keys(of) => format!("keyof {}", self.say(*of, depth - 1)),
            Type::At(of, by) => format!("{}[{}]", self.say(*of, depth - 1), self.say(*by, depth - 1)),
            Type::Awaited(of) => format!("awaited {}", self.say(*of, depth - 1)),
            Type::Fn(sigs, own) => format!("function x{}({})", sigs.len(), env(*own)),
            Type::New(sigs, own) => format!("new x{}({})", sigs.len(), env(*own)),
            Type::Function(decl) => format!("function {}", named(decl)),
            Type::Made(value, _) => match &self.values[*value as usize] {
                Value::Object(members) => format!("made {{{}}}", members.iter().take(8).map(|held| self.text(held.name).to_string()).collect::<Vec<_>>().join(", ")),
                _ => "made".into(),
            },
            Type::Tuple(slots) => format!("[{}]", list(&slots.iter().map(|(_, ty)| *ty).collect::<Vec<_>>(), ", ")),
            Type::Listed(slots) => format!("list[{}]", list(&slots.iter().map(|(_, ty)| *ty).collect::<Vec<_>>(), ", ")),
            Type::Union(of) => format!("({})", list(of, " | ")),
            Type::Both(of) => format!("({})", list(of, " & ")),
            Type::Var(var) => format!("T{var}"),
            Type::Rest(of, _) => format!("part of {}", self.say(*of, depth - 1)),
        }
    }
}
