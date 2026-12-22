//! Reads from one file what goes into the graph. Other files are not looked at.
//!
//! Two parts split the reading.
//! - Definitions and calls: the parser (tree-sitter) and rule files. Language-specific rules live in rule files, not in Rust code.
//! - Imports and exports: for JavaScript and TypeScript, the module record `oxc_parser` gives; for Python and Go, import statements read by the rule files. For Go the package clause is read too.
// ponytail: JavaScript and TypeScript are parsed twice per file. If the first index is slow, read definitions and calls from oxc's syntax tree too.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    path::Path,
};

use oxc_allocator::Allocator;
use oxc_span::SourceType;
use oxc_syntax::module_record::{ExportExportName, ExportImportName, ExportLocalName, ImportImportName};
use tree_sitter::{CaptureQuantifier, Node, Parser, Query, QueryCursor, QueryPredicateArg, StreamingIterator};

use crate::lang::{self, Grammar, Imports, Lang};

#[derive(Debug, Default, PartialEq)]
pub struct Facts {
    /// There was a syntax error, so only part was read.
    pub unreadable: bool,
    pub symbols: Vec<Symbol>,
    pub calls: Vec<Call>,
    pub typed: Vec<Typed>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
}

/// One definition.
#[derive(Debug, PartialEq)]
pub struct Symbol {
    pub name: String,
    /// The kind the rule file gives: function, method, class, interface, module, type, enum, variable, constant
    pub kind: String,
    /// Name of the definition enclosing this one. For a method, the class name.
    pub container: Option<String>,
    /// Where the name is bound. None for definitions that cannot be reached by name, such as type declarations or properties of inner objects.
    pub binding: Option<Binding>,
    pub line: usize,
    pub end_line: usize,
    /// Name of the type a function or method returns. A return type written as one name, or, if none is written, the type read from the single return in the body.
    /// The name is as written. At query time it is followed through this file's imports to the defining file.
    pub returns: Option<String>,
    /// 1: returns the same type as its first argument (`add<T>(o: T): T`). The type of the argument value is that call's `Call::arg`.
    /// 2: returns its own first type parameter, so a call that writes a type argument (`make<X>()`) returns that; a call that writes none returns `returns`, if known. 3: the same for a later type parameter, whose argument is not read.
    /// 5: returns an instance of the class its first argument names (`get<T>(key: T): InstanceType<T>`). 6: a function whose returned object has properties holding an instance of the class
    /// the call's first argument names (rows of type '^'), or a type whose construct signature makes its first type parameter (row '^', '<0>'). 7: a class with properties holding an instance of the class given
    /// for its type parameter at position k (rows of type '^<k>').
    /// 4: as 2, only for calls giving as many arguments as `arity` accepts at least, since its overloads needing more return something else.
    pub passes: u8,
    /// Argument count a method takes, in languages that tell overloads apart by count (Java). With varargs it is the parameter count negated (accepts one fewer and up).
    /// None for a method whose parameter list could not be read, and for other definitions.
    pub arity: Option<i64>,
    /// Parameter types written on a method, for languages that tell overloads apart by parameter types (Java). Joined with commas as written, without whitespace; a varargs parameter gets a trailing `...`.
    /// When an ancestor and a descendant have a method of the same name, they override each other only if this text is equal (`inherited` in query.rs). None when the parameter list could not be read, and for every other definition.
    pub params: Option<String>,
    /// Parameter types as overload resolution by argument type compares them (Java, `overload.rs`), joined with `;`. Written as in `params`, except that a type variable is its first bound
    /// (or java.lang.Object), and type arguments that are all wildcards or type variables are dropped. A varargs parameter is T[] followed by `...`, a type not read `?`.
    /// A private method starts with `-`, a protected one with `#`, one of package access with `~`.
    /// None when the parameter list could not be read, and for every other definition.
    pub accepts: Option<String>,
    /// What a Rust type or function writes, with type parameters and type arguments (`rust_read.rs`). None for other languages.
    pub written: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Binding {
    /// The file's top level. Names here can be exported.
    Module,
    /// Inside a function or block.
    Local,
    /// A member called on instances of `container`. A class method.
    Member,
    /// A member called directly on the name `container`. A class's static method, or a function of an object held in a top-level variable.
    Static,
    /// A member called both on instances of `container` and on its name. A Python method.
    Shared,
    /// A type at the file's top level that is not a value (a TypeScript interface). Declarations of its name there are one type with it (APART in query.rs); no call links to it.
    Type,
}

/// One call.
#[derive(Debug, PartialEq)]
pub struct Call {
    pub name: String,
    pub line: usize,
    /// true for a bare call (`f()`). false for a call through an object like `a.f()`, whose target cannot be settled without a type.
    pub lexical: bool,
    /// The definition enclosing this call. An index into `Facts::symbols`.
    pub caller: Option<usize>,
    /// The definition settled within the same file. Bare calls are settled by scope rules, calls through an object by the object's members.
    /// A bare call with None is an imported name or a global name.
    pub target: Option<usize>,
    /// For a call through an object, the name when the object is a single name not bound in this file (ns in `ns.f()`). An imported name or a global name.
    /// Also a top-level class of this file whose static member is looked up in its ancestors (`Role::StaticInherited`): `C.f()` or `this.f()` in a static member when C lacks a static f.
    pub receiver: Option<String>,
    /// The object is an instance of the type written with this name (`x.f()` with `x: T`, `this.f()` inside class T). The member is looked up in that type and its ancestors at query time.
    pub via: Option<String>,
    /// The object is this property of an instance of `via` (x in `this.x.f()`).
    pub field: Option<String>,
    /// The object is the value this call in the same file returned (`f()` in `f().g()` and `const x = f(); x.g()`). An index into `Facts::calls`.
    /// The member is looked up in the return type (`Symbol::returns`) of the definition that call links to.
    pub value: Option<usize>,
    /// Type name of the first argument, when it is `new T()` or a name with a written type. As written; at query time it is followed through this file's imports.
    /// A call that writes type arguments has the first of them instead, as `<T>`, or `<>` when it is not one name.
    /// A call whose value is called on and whose first argument is an imported name or a class of this file has that name as `^C`: the class itself, if the name is one.
    pub arg: Option<String>,
    /// Argument count written in a method call, in languages that tell overloads apart by count (Java). None when the argument list could not be read, and for other calls.
    pub arity: Option<usize>,
    /// Argument types of a Java method call, joined with `;`, as `overload.rs` reads them: a literal's type (java.lang.String), the written T of new T() and (T) x, or the type a name's declaration wrote,
    /// type variables erased as in `Symbol::accepts`. `?` for an argument whose type is not read (a method call's value among them, until return types are read). None when the argument list could not be read, and for other calls.
    pub args: Option<String>,
    /// In a language that looks up a bare method name in the enclosing types (Java): no enclosing or outer type declares a method of that name.
    /// False when the walk over the enclosing types (`Seek::Outward`) stopped at a body that can hold members the engine does not read: a type that names an ancestor, a record,
    /// an annotation type, an anonymous class body or an enum constant body. Only these calls link to statically imported methods (STATIC_IMPORTED in query.rs).
    pub free: bool,
    /// A Java bare call whose `via` is the T of the anonymous class (new T() { }) around it: the name of the class whose body holds that anonymous class.
    /// When T and its ancestors lack the name, Java looks there next (`outward` in query.rs).
    pub outer: Option<String>,
    /// What a Rust call is made on and its arguments, as an expression (`rust_read.rs`). None for other languages.
    pub expr: Option<String>,
}

/// One type written in the source: the type name written on property `name` of class `holder` (fields, constructor parameter properties).
/// A property whose type is not written as one name has `of` "". If `name` is "", it is the name of an ancestor `holder` names with extends.
/// If `holder` is "", it is the type written on top-level variable `name`. Used when another file imports that variable and calls its members.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Typed {
    pub holder: String,
    pub name: String,
    pub of: String,
    /// The order in which the ancestor is named (from 1). Recorded only in languages where order matters (Python's class C(A, B)). Otherwise 0.
    /// An embedded ancestor records `NESTED` instead of an order.
    pub rank: u32,
}

/// The rank of an embedded ancestor: one level deeper than its holder (a type embedded in a Go struct). A member counts only if it is the single one at the shallowest depth (`shallowest` in `query.rs`).
/// Other ancestors (rows with a different rank) are at the same depth as the holder. An interface embedded in an interface is like that.
pub const NESTED: u32 = u32::MAX;
/// The rank of a row naming the same type as its holder. The holder is another name for that type (a Go alias `type A = T`). Depth equals the holder's, and walks climb that row like other ancestors.
/// If that type is a name in the same package, members written under the holder's name (`func (A) M()`) are members of that type. `package_facts` writes the row leading from that type back to the holder's name.
pub const SAME: u32 = u32::MAX - 1;
/// Rank of the superclass a class names with extends. Interfaces (implements, an interface's extends) have rank 0.
/// Used by languages that look up members in the class chain (class, superclass, ...) before interfaces (Java; `inherited` in query.rs).
pub const SUPERCLASS: u32 = u32::MAX - 2;
/// Rank of a row whose type is not a type but the name a call was written with: the top-level name `name` holds the value of that call (Go's package variable `var x = p.F()`).
/// The name is as written in this file and resolves through this file's definitions and imports. Walks that reach `name` from other files go on from the return type of the definition it links to (MADE_SEED in `query.rs`).
pub const MADE: u32 = u32::MAX - 3;
/// Rank of each type a type alias names as alternatives (`type A = B | C`, `Role::ExtendsEither`). The holder is one of them, not all: a member called on it is that definition only
/// if each of them finds that same one definition (`either` in query.rs).
pub const EITHER: u32 = u32::MAX - 4;

/// Rank of the row a class with a method answering for properties it lacks (`Role::FieldOther`) climbs last. Its type is the class's own name with "/*" after it.
pub const UNKNOWN: u32 = u32::MAX - 5;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Import {
    pub spec: String,
    /// The imported name. "" is an import that only loads the file, "*" an import of the whole module.
    pub name: String,
    /// The name used inside this file. "" if none.
    pub local: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Export {
    /// The exported name. "*" is export * from.
    pub name: String,
    /// If defined in this file, its name inside the file.
    pub local: Option<String>,
    /// If re-exported, (import string, name over there). A name "*" there means the whole module.
    pub from: Option<(String, String)>,
}

/// What each capture name in the rule files does.
#[derive(Clone, PartialEq)]
enum Role {
    Name,
    Definition(String),
    Call,
    Scope,
    /// A scope that does not show names bound inside it to inner scopes (a Python class body).
    ScopeOwn,
    /// Bound in the scope where the name is (parameters, variables).
    LocalDefinition,
    /// Bound in the scope enclosing the declaration (function declarations, class declarations).
    Declaration,
    /// A name bound by the same match becomes visible only after this node ends. Before it, the same name from the outer scope is visible (Go's := and var, const inside functions).
    LocalAfter,
    /// Names bound by the same match are new variables that hide earlier bindings of the same name in the same scope from where they become visible (Rust's `let` shadowing).
    /// Without it, a name bound several times in one scope is one variable, bound where it is first visible (Go's `a, err :=` then `b, err :=`).
    LocalShadows,
    /// A statement binding names again (Python's second `x = v`): from the next statement to the end of the block it is written in, the names mean this binding. Elsewhere, and in functions written inside, the earliest binding counts.
    /// Not if the name is first bound with a written type or by a definition (`f = decorate(f)` is still f).
    LocalHides,
    /// The same, for names bound for the length of the marked statement itself (`with f() as x:`).
    LocalHidesInside,
    /// A statement that may be left out of the build. The names it binds hide no earlier binding of the same name (Rust's `#[cfg(..)] let`)
    LocalOptional,
    /// The object of a call through an object (`a.b` in `a.b.f()`).
    Receiver,
    /// One step of the object chain: the node reading a property or element, the side being read, and the property name. Without a property name it is an element (`a[i]`).
    Hop,
    HopOf,
    HopKey,
    /// Start of the chain: this, super, a single name, the class name of an instance created on the spot, or the type name of a value cast to a type. `BaseAt` is the node standing in for that start.
    BaseThis,
    BaseSuper,
    BaseName,
    BaseNew,
    BaseType,
    /// `BaseType` written in quotes (`TypeQuoted`).
    BaseQuoted,
    /// `@base.from.<module>`: the chain start holds only where the file imports this name from that module, as another module may define a function of the same name (typing's `cast`).
    BaseFrom(String),
    BaseAt,
    /// A name that is a field of an enclosing class when it is not bound in this file (the x of Java's x.f()). Captured together with the chain start (`BaseName`).
    BaseField,
    /// A chain start that is not a receiver (the T of Java's T.super.f()). Nothing is written for it.
    BaseNotField,
    /// A bare call whose name is never looked up among scoped variables (Java keeps methods and variables in separate namespaces).
    LexicalApart,
    /// A call that returns an array as is, and that array (xs in `xs.slice()`).
    Keep,
    KeepOf,
    /// Name of a variable holding a value a function returned.
    Valued,
    /// A top-level variable (also `Valued`) whose value other files read through the call that made it (`export const s = manager.serializer()`).
    /// Its row is (holder '', the name, the path of that call): `T.p.m()` when the call's object is an instance of T (with property path p), `.x.p.m()` when it is the top-level or imported name x.
    /// The walk follows the path, calling method m where `()` ends a segment (query.rs). A call settled in the same file writes the type its definition returns instead.
    ValuedHeld,
    /// A name that is an element of a held value (x in `for (const x of xs)`).
    ValuedElement,
    /// A name on the left of a declaration taking several values from one call (Go's `a, b := f()`). It is the value at its position among those names (`NTH`) of the held value. The first name is the held value itself.
    ValuedNth,
    /// A name that is the value of calling a member of the held value. The rule file writes it as `valued.via.<member>` (Python's `with f() as x` is `f().__enter__()`).
    /// The text it holds is in the form written in a property path (`<member>()`).
    ValuedVia(String),
    /// The value held in that variable.
    Value,
    /// A function whose return type is written as one name. That name is `Type`.
    Returns,
    /// A method declared to return the receiver's concrete type (`@this`, e.g. Python `-> Self` or `self: _T -> _T`).
    ReturnsSelf,
    /// A `@overload`-decorated Python stub definition.
    Overload,
    /// A name whose `Returns` is read only if it names an imported module: not bound in this file, and this file imported a module of the same path under that name.
    ReturnsImported,
    /// A function with a written return type. Even if it is not a single name, the type is not taken from returns in the body.
    ReturnsWritten,
    /// The scope in which returns are counted: a function.
    ReturnsScope,
    /// One return. If the returned value is new T() it gets `Type`, a single name `Returned`, a call `ReturnedCall`.
    Return,
    Returned,
    ReturnedCall,
    /// The value one return gives, and a return that gives nothing to call members on (`return None`). In a language with these rules, a function whose returns all give the same value
    /// has that value's path (`path` in `structure`) as its return type when no type is written or read otherwise.
    ReturnValue,
    ReturnNone,
    /// A place that makes the function around it give its values one by one (yield), and such a value. The function's returns are not its call's value.
    Yields,
    Yielded,
    /// A function whose call gives an object that hands over the yielded value when its member is called. The rule file writes it as `returns.entered.<member>` (a Python function decorated with
    /// contextmanager is `__enter__`). With `Type`, the written type of that value.
    ReturnsEntered(String),
    /// A type written at one position of the list of values a function is written to return (the B of `-> Tuple[A, B]`). The type is `Type`.
    ReturnsNth,
    /// A value that is nothing (None). A name first bound to it has the value bound to it next.
    ValueNone,
    /// Values written in a row (`a, b = x, y`, `return x, y`). A name taking one of them by position (`SplitNth`) holds that value itself.
    ValueList,
    /// A name that a function binds at the file's top level instead of in itself (Python's `global x`).
    LocalOutermost,
    /// One property of an object a function returned (`HandedIn`). `Handed` if filled with just a name, `HandedOwn` if the property itself is a definition.
    Handed,
    HandedOwn,
    HandedIn,
    /// A value spread inside that object (`...rest`).
    HandedSpread,
    /// A call that produced a value (rules/javascript.scm): the call node and its name, the node equal to the inner value, and the value inside it.
    ChainCall,
    ChainName,
    ChainSame,
    ChainOf,
    /// A node whose value is its last child's (Rust's `{ let a = b(); a }`). Marking the child in the rule file would cost a match state per statement.
    ChainLast,
    /// A call node and its first argument: T of new T(), or a single name.
    Arg,
    ArgNew,
    ArgName,
    /// A function that returns the same type as its first argument. In Python, one whose written return type is also written on a parameter.
    Passes,
    /// A function held in a variable with a written function type: that type's name (`Context`), and the parameters without written types.
    Context,
    ContextParam,
    /// A destructured name, optional outer property hop (`o` in `{ o: { a } }`), the name of the property it points to (b in `b: c`), and the destructured value (a single name or this). For a parameter, `Type` replaces the destructured value.
    Split,
    SplitHop,
    SplitKey,
    SplitFrom,
    /// The element of a tuple pattern that holds the destructured name. Its position (`nth`) is the property name, so b in `let (a, b) = f()` is step "1" of the value f returned.
    SplitNth,
    /// A function type alias and one of its parameters. The parameter's type is `Type`.
    Parameters,
    Parameter,
    /// The name of a type parameter whose default type or bound (`Type`) is the type of a value returned as that parameter when nothing else sets it (`make<T extends B = D>(): T`).
    Spare,
    /// In a `Passes` match: the function returns an instance of the class its first argument is, not that argument's type.
    PassesInstance,
    /// The value of a property written in a returned object (`{ k: v }`, with `HandedOwn`).
    HandedValue,
    /// Marks an `ExtendsArg` that names a class itself (`typeof C`), not its instance type.
    ExtendsArgClass,
    /// A field holding an instance of the class that its own class's type parameter (`FieldInstanceOf`) stands for.
    FieldInstance,
    FieldInstanceOf,
    /// The type a type's construct signature makes. When it is that type's first type parameter, a class of that type makes its first type argument (row `^`, `<0>`).
    Makes,
    /// The only type argument written in a function's return type, and the function (row of the function, `^`).
    ReturnsMade,
    ReturnsMadeBy,
    /// A generic class's constructor and the written type of its first parameter.
    MadeWith,
    MadeFirst,
    /// The parameter list of a signature without a body, one overload of its name. `AritySkip` marks the parameters a call may leave out.
    Signature,
    /// The first type argument written in a call (`make<X>()`), and its name when it is one name.
    ArgWritten,
    ArgType,
    /// The name of a type declared at the file's top level that is not a value (`Binding::Type`).
    TopType,
    /// The name of a type parameter and the node that declares it.
    Generic,
    GenericScope,
    /// A type parameter's name and its one bound (T extends B).
    Bounded,
    Bound,
    /// Name of a written type.
    Type,
    /// A type written in quotes: the name before its arguments (`"T[int]"` is T). Text that is not a name is no type.
    TypeQuoted,
    /// The whole node of a type written as a container (slice, array, map, channel). Its written text stands in the type name slot.
    TypeHeld,
    /// A type written as a container, and the step that takes an element out of it (`EACH`, `SENT`). The element's type is `Type` or `TypeHeld`.
    TypeOf(&'static str),
    TypeKey,
    /// The name a call was written with (`p.F` in `var x = p.F()`), standing for that call's value. The name `Typed` marks at a file's top level gets a row of rank `MADE` with this text, not a written type.
    /// It is not the type of calls through that name in the same file; those follow the value as `Valued` does.
    TypeMade,
    /// One entry of a list of values taken by position (a Go function's results). The list is the `TypeOf` node, and the entry's position in it is the step (`NTH`).
    TypeNth,
    /// An element of a type written as a tuple (`(A, B)`): the container is its parent node, and the step that takes the element out is its position (`tuple_nth`). The element's type is `Type`.
    TypeTuple,
    /// One chain step that takes out an element. Its text stands in the property name slot (`xs[i]` is the value through `EACH` from xs).
    HopBy(&'static str),
    /// Name of a variable or parameter with a written type.
    Typed,
    /// Name of a variable assigned from an uppercase call (`x = T()`, `x = m.T()`).
    TypedConstructed,
    /// A name bound outside a scope is `Type` inside it (`case T:` of a Go type switch). `NarrowedAt` is the node inside that scope, and the name is bound again to that type there.
    Narrowed,
    NarrowedAt,
    /// Node of a type written in place without a name (Go's `interface{ M() }`). Definitions directly below are that type's members. A `Typed` or `Narrowed` name is a value of that type.
    TypeInline,
    /// Added alongside `LocalDefinition` or `Declaration` on names that bind types (type parameters, type declarations). If a written type name is bound there to such a name rather than to the file's top level, that type is not read.
    LocalType,
    /// Name of a class property with a written type.
    Field,
    /// Name of a property whose type was read from the held value (Python's `self.x = T()`). Not used if the same property has a written type somewhere. The written type is the property's type.
    FieldValued,
    /// A property written as an array, and its name. The element type is `Type`.
    Element,
    ElementTyped,
    /// A property written with a function type. The type that function returns is `Type`.
    FieldCall,
    /// The method that answers a call on a value of the class itself (Python's `__call__`). What it returns is `Type`, written as the call step from the class (`CALLED`). Not written if several of them (overloads) return different types.
    FieldCalled,
    /// The method that answers for every property the class does not have (Python's `__getattr__`). What it returns is `Type`. Written as the property '*', with an ancestor row `C/*` a walk climbs only when C lacks the member (`UNKNOWN`).
    FieldOther,
    /// A `__enter__`/`__aenter__` method returning the receiver's concrete type (`@this`).
    FieldCallSelf,
    /// Name of a call that did not link inside this file and is recorded as a member of the enclosing type that names ancestors (Java f(), this.f()), or of the superclass (super.f()).
    Inherits,
    InheritsSuper,
    /// The f of X.super.f(). X names an enclosing class or an interface the enclosing type implements.
    InheritsQualified,
    /// Name of the type T an anonymous class (new T() { }) extends or implements.
    Anonymous,
    /// A method's parameter list, the type of one parameter in it (`Param`), and a parameter whose type is varargs (`ParamRest`).
    Params,
    Param,
    ParamRest,
    /// A class or interface that names ancestors. `ExtendsOrdered` is for languages that look up members in the order written.
    /// `ExtendsNested` is an ancestor one level deeper than its holder (`NESTED`). Without the ancestor's name (`Type`) it is an unread ancestor.
    /// `ExtendsSame` is not an ancestor but the same type as the holder (`SAME`). `ExtendsClass` is the superclass (`SUPERCLASS`).
    Extends,
    ExtendsOrdered,
    ExtendsNested,
    ExtendsSame,
    ExtendsClass,
    /// A type argument written in the extends clause of a class, and the argument list holding it (`class C<T> extends B<X, T>`). Each argument is written as a row
    /// (C, '<k>', its type) for position k, its type being '<j>' when it is C's own type parameter at position j. In a language with these rules, a member returning a type parameter
    /// of its class returns '<j>' (`FILLED`) instead of nothing, and the walk fills it from those rows along the classes it climbed (query.rs).
    ExtendsArg,
    ExtendsArgs,
    /// The node listing the alternatives a type alias is (`type A = B | C | null`). Each alternative is a child; a child of the same kind as this node lists more of them.
    /// An alternative that is a type name is `Either` (the alternative) with `EitherType` (the name); one adding no type is `EitherNone` (null).
    /// Each name is written as a row (holder, '', name) of rank `EITHER`. If any alternative is neither, no row is written.
    ExtendsEither,
    Either,
    EitherType,
    EitherNone,
    /// Where this is defined anew.
    ThisScope,
    /// Where the type of this is written separately. this inside it is not the holder.
    ThisTyped,
    /// The parameter that receives this (self of a Python method). A chain starting with this name is a chain starting with this.
    ThisName,
    /// A node whose direct child definitions are members.
    Members,
    /// A node outside its parent definition's body whose direct children declare fields of that definition (a Java record's component list). No member is looked up in it.
    MembersFields,
    /// A node whose direct child definitions are members called both on instances and on the holder's name.
    MembersShared,
    /// A node wrapped one level more inside a member-holding node (a conditional in a class body). Definitions below it are members of the outer node too.
    MembersThrough,
    /// A node whose direct child definitions are members called directly on the holder's name.
    MembersStatic,
    /// A property written as a name alone in an object whose members are called on the holder's name (`{ asset }` in `const factory = { asset }`): the holder's member is what that name is.
    /// `MemberOver` is a value spread in that object, which may overwrite properties written before it, and `MemberFrom` its name when it is a single name (`...common`).
    /// Its row is (holder, ':asset', '.asset'), a property leading on at a top-level name of the file, and for a spread name (holder, '', name) as for an ancestor (STATIC_CLASS, NAMED_SELECT in query.rs).
    MemberNamed,
    MemberOver,
    /// An object written as the value of a property (`NestedKey`) of another object (`NestedPair`, key and value). Where a top-level variable holds the outermost one, its functions are members of the type named by its path (`factory.errors`).
    Nested,
    NestedKey,
    NestedPair,
    MemberFrom,
    /// A member called directly on the holder's name.
    Static,
    /// A class whose static members its subclasses also have. A call on its name, or on this inside its static member, that the class itself does not answer is looked up
    /// in its ancestors' static members (`receiver` on the call; the class must be at the file's top level).
    StaticInherited,
    /// The name of a definition's holder, for members written outside the holder's body (the receiver type of a Go method). If present, this name is the holder instead of the enclosing definition.
    /// Even without a member-holding node (`Members`), that definition is a member called on instances of the holder.
    MemberOf,
    /// Name of the package the file belongs to (Go's package clause).
    Package,
    /// A list whose length tells overloads apart: a definition's parameter list or a call's argument list. Named nodes other than comments are counted.
    Arity,
    /// In that list, a parameter taking any number of arguments (varargs), and a parameter that is not an argument and is not counted.
    ArityRest,
    AritySkip,
    /// How a call is linked to an enclosing type's definition (`Seek`).
    Seek(Seek),
    /// A member body whose type also gets members from ancestors the engine does not read.
    MembersOpen,
    /// A member body whose type has compiler-made members and constructors (Java records). Calls in it are not linked in the file: a call that would look in this type
    /// is recorded as a member of it (`Call::via`) for the query to decide, and calls to the type itself (this(...)) are not linked. Its fields are read as usual.
    MembersHidden,
    /// A place where a type name is written (Java): a type declaration name, T in `new T()`, or an object name that may be a variable (T in `T.f()`). Resolved in Java's order for type names.
    NamesType,
    /// A variable name (field, local, parameter; Java). An object with that name in the same file (a in `a.f()`) is not read as a type.
    Variable,
    /// An argument of a method call (Java), and what gives its type: a literal's type, a written type (new T(), a cast) of the argument, a name.
    Argument,
    ArgumentIs(String),
    ArgumentTyped,
    ArgumentType,
    ArgumentName,
    /// A name declared with a written type (the type is `DeclaredType`): in scope, a varargs parameter (its type is an array), a field.
    Declared,
    DeclaredRest,
    DeclaredField,
    DeclaredType,
    /// A type variable's name and its first bound.
    BoundOf,
    FirstBound,
    /// A method only its top-level class sees.
    /// A method's access: `-` private, `#` protected, `~` package (`Symbol::accepts`).
    Access(char),
    /// One import statement (rules/python.scm): the module imported whole, the module names are imported from, the imported name, the alias, and the import-everything mark.
    ImportModule,
    ImportFrom,
    ImportName,
    ImportAlias,
    ImportStar,
    /// TypeScript `export = x`, `export import a = ns.b`, and `namespace x { export ... }` members promoted by `export = x`.
    ExportEquals,
    ExportAlias,
    ExportFrom,
    ExportMember,
    ExportNs,
    ExportNsMember,
    Ignore,
}

/// How a call is linked through its enclosing types, in languages where methods are members of types rather than names in scope (Java).
/// An enclosing type is the holder of a member body around the call. Nothing is linked in a body whose holder is not a definition (anonymous class) or whose type gets members the engine does not read.
#[derive(Clone, Copy, PartialEq)]
enum Seek {
    /// A bare method call. The first type with a method of that name, from the innermost out, decides. Stops at a type that may have members it does not know.
    Outward,
    /// A method called through this. Looked up in the innermost type only.
    This,
    /// The innermost enclosing type itself (this(...)).
    Type,
}

/// A step that takes an element out of a container. Its text cannot be a property name, so it does not clash with properties. In paths it is one segment like a property (`f.[]`), and in written-type rows it is the container's property name.
/// `EACH` is an element taken by position (`xs[i]`, the second name of range) and `SENT` an element taken by receiving (`<-ch`, the name of a range over a channel).
/// Without telling them apart, the key of a single-name range over a map (`for k := range m`) would be read as an element.
const EACH: &str = "[]";
const SENT: &str = "<-";
/// A step that calls a value. The value of calling a name written with a function type (`f()`) is the value through this step from that function type.
const CALLED: &str = "()";
/// Name of the step to an instance of the class a value is (`new (mix())()`).
const INSTANCE: &str = "^";
/// Steps that take the value at one position out of a list of values: the results of a call that returns several (`a, b := f()`). `#1` is the second.
/// A function returning several values has the written result list as its return type, and one row per readable result takes it out by position. Positions past the last step are not read.
/// The first value has no step: the list's row for it has an empty name, the row of an ancestor, so the list is its first value wherever no later one is taken out (`x, err := f()`, and `f().m()` in code being edited).
const NTH: [&str; 16] = ["", "#1", "#2", "#3", "#4", "#5", "#6", "#7", "#8", "#9", "#10", "#11", "#12", "#13", "#14", "#15"];

/// The position step of `node` among the entries of `list`. Entries are the named children that are not comments; a child declaring several names (field `name`, as in `a, b T`) counts once per name.
/// `node` is an entry or one of those names. None when it is in neither place or past the last step.
fn nth(list: Node, node: Node) -> Option<&'static str> {
    let mut count = 0;
    let mut walker = list.walk();
    for entry in list.named_children(&mut walker).filter(|entry| !entry.is_extra()) {
        if entry.id() == node.id() {
            return NTH.get(count).copied();
        }
        let mut inner = entry.walk();
        let names: Vec<Node> = entry.children_by_field_name("name", &mut inner).collect();
        if let Some(at) = names.iter().position(|name| name.id() == node.id()) {
            return NTH.get(count + at).copied();
        }
        count += names.len().max(1);
    }
    None
}
/// What a member returning its class's type parameter at position k returns (`Role::ExtendsArg`). Not a type name, so no walk step takes it as one.
const FILLED: [&str; 8] = ["<0>", "<1>", "<2>", "<3>", "<4>", "<5>", "<6>", "<7>"];

/// The dotted name a type written in quotes starts with (`Role::TypeQuoted`).
fn quoted_name(text: &str) -> Option<&str> {
    let name = text.split('[').next().unwrap_or(text).trim();
    let plain = |part: &str| part.starts_with(|c: char| c.is_alphabetic() || c == '_') && part.chars().all(|c| c.is_alphanumeric() || c == '_');
    let whole = name.len() == text.trim().len() || text.trim().ends_with(']');
    (whole && name.split('.').all(plain)).then_some(name)
}

/// The position of a node among its siblings in a list written with commas (a tuple type or pattern): the number of `,` before it, as the step that takes it out ("0", "1", ...).
/// Like a tuple field read as `t.1`. None past the eighth.
fn tuple_nth(node: Node) -> Option<&'static str> {
    let commas = std::iter::successors(node.prev_sibling(), Node::prev_sibling).filter(|sibling| sibling.kind() == ",").count();
    POSITIONS.get(commas).copied()
}
const POSITIONS: [&str; 8] = ["0", "1", "2", "3", "4", "5", "6", "7"];

/// Capture names the engine does not read. Rules naming a capture that is neither here nor a role are not compiled, so a misspelled role name is not silently dropped.
/// Names used only in predicates (`#eq?` and the like) need not be listed here if they start with `_`.
const UNREAD: [&str; 7] = [
    // Names rules/typescript.scm uses only in predicates.
    "wrap",
    "passes.of",
    "passes.first",
    "passes.gives",
    // Names in the rules shipped with the grammar library. Rules with `local.reference` are turned off below.
    "local.reference",
    "doc",
    "reference.type",
];

/// Rules that read one grammar.
struct Rules {
    parser: Parser,
    query: Query,
    roles: Vec<Role>,
    /// Per pattern, the parent predicate the rule file wrote (`#has-parent? @capture "kind"`): a match counts only if the node directly above that capture's node is of that kind.
    /// The grammar library does not check this predicate. Patterns rooted at a file or block cost time for every node inside, so they start from the lower node and the parent is checked here.
    parents: Vec<Vec<(u32, Box<str>)>>,
}

impl Rules {
    fn new(grammar: &Grammar) -> Result<Rules, String> {
        let language = (grammar.language)();
        let sources: Vec<&str> = grammar.rules.iter().map(|(_, source)| *source).collect();
        let mut query = Query::new(&language, &sources.join("\n")).expect("rule file does not fit the grammar");
        // Rules that match every identifier are not used, so they are turned off. Left on, they are slow on large files.
        if let Some(reference) = query.capture_index_for_name("local.reference") {
            for pattern in 0..query.pattern_count() {
                if query.capture_quantifiers(pattern)[reference as usize] != CaptureQuantifier::Zero {
                    query.disable_pattern(pattern);
                }
            }
        }
        let roles: Vec<Role> = query
            .capture_names()
            .iter()
            .map(|name| match *name {
                name if name.starts_with("valued.via.") => Role::ValuedVia(format!("{}()", &name["valued.via.".len()..])),
                name if name.starts_with("base.from.") => Role::BaseFrom(name["base.from.".len()..].to_string()),
                name if name.starts_with("returns.entered.") => Role::ReturnsEntered(format!("{}()", &name["returns.entered.".len()..])),
                "returns.nth" => Role::ReturnsNth,
                "return.value" => Role::ReturnValue,
                "return.none" => Role::ReturnNone,
                "yields" => Role::Yields,
                "yielded" => Role::Yielded,
                "value.none" => Role::ValueNone,
                "value.list" => Role::ValueList,
                "local.outermost" => Role::LocalOutermost,
                "name" => Role::Name,
                "local.scope" => Role::Scope,
                "local.scope.own" => Role::ScopeOwn,
                "local.definition" => Role::LocalDefinition,
                "local.declaration" => Role::Declaration,
                "local.after" => Role::LocalAfter,
                "local.shadows" => Role::LocalShadows,
                "local.hides" => Role::LocalHides,
                "local.hides.inside" => Role::LocalHidesInside,
                "local.optional" => Role::LocalOptional,
                "local.type" => Role::LocalType,
                "receiver" => Role::Receiver,
                "hop" => Role::Hop,
                "hop.of" => Role::HopOf,
                "hop.key" => Role::HopKey,
                "base.this" => Role::BaseThis,
                "base.super" => Role::BaseSuper,
                "base.name" => Role::BaseName,
                "base.new" => Role::BaseNew,
                "base.type" => Role::BaseType,
                "base.quoted" => Role::BaseQuoted,
                "base.at" => Role::BaseAt,
                "base.field" => Role::BaseField,
                "base.field.not" => Role::BaseNotField,
                "lexical.apart" => Role::LexicalApart,
                "keep" => Role::Keep,
                "keep.of" => Role::KeepOf,
                "valued" => Role::Valued,
                "valued.held" => Role::ValuedHeld,
                "valued.element" => Role::ValuedElement,
                "valued.nth" => Role::ValuedNth,
                "valued.each" => Role::ValuedVia(EACH.to_string()),
                "valued.sent" => Role::ValuedVia(SENT.to_string()),
                "hop.each" => Role::HopBy(EACH),
                "hop.sent" => Role::HopBy(SENT),
                "hop.called" => Role::HopBy(CALLED),
                "hop.made" => Role::HopBy(INSTANCE),
                "makes" => Role::Makes,
                "returns.made" => Role::ReturnsMade,
                "returns.made.by" => Role::ReturnsMadeBy,
                "type.held" => Role::TypeHeld,
                "type.each" => Role::TypeOf(EACH),
                "type.sent" => Role::TypeOf(SENT),
                "type.called" => Role::TypeOf(CALLED),
                "type.part" => Role::TypeOf(""),
                "type.key" => Role::TypeKey,
                "type.nth" => Role::TypeNth,
                "type.tuple" => Role::TypeTuple,
                "type.made" => Role::TypeMade,
                "value" => Role::Value,
                "returns" => Role::Returns,
                "returns.self" => Role::ReturnsSelf,
                "overload" => Role::Overload,
                "returns.imported" => Role::ReturnsImported,
                "returns.written" => Role::ReturnsWritten,
                "returns.scope" => Role::ReturnsScope,
                "return" => Role::Return,
                "returned" => Role::Returned,
                "returned.call" => Role::ReturnedCall,
                "handed" => Role::Handed,
                "handed.own" => Role::HandedOwn,
                "handed.in" => Role::HandedIn,
                "handed.spread" => Role::HandedSpread,
                "chain.call" => Role::ChainCall,
                "chain.name" => Role::ChainName,
                "chain.same" => Role::ChainSame,
                "chain.of" => Role::ChainOf,
                "chain.last" => Role::ChainLast,
                "arg" => Role::Arg,
                "arg.new" => Role::ArgNew,
                "arg.name" => Role::ArgName,
                "passes" => Role::Passes,
                "context" => Role::Context,
                "context.param" => Role::ContextParam,
                "parameters" => Role::Parameters,
                "split" => Role::Split,
                "split.hop" => Role::SplitHop,
                "split.key" => Role::SplitKey,
                "split.from" => Role::SplitFrom,
                "split.nth" => Role::SplitNth,
                "parameter" => Role::Parameter,
                "spare" => Role::Spare,
                "passes.instance" => Role::PassesInstance,
                "handed.value" => Role::HandedValue,
                "extends.arg.class" => Role::ExtendsArgClass,
                "field.instance" => Role::FieldInstance,
                "field.instance.of" => Role::FieldInstanceOf,
                "made.with" => Role::MadeWith,
                "made.first" => Role::MadeFirst,
                "signature" => Role::Signature,
                "arg.written" => Role::ArgWritten,
                "arg.type" => Role::ArgType,
                "top.type" => Role::TopType,
                "generic" => Role::Generic,
                "generic.scope" => Role::GenericScope,
                "bounded" => Role::Bounded,
                "bound" => Role::Bound,
                "type" => Role::Type,
                "type.quoted" => Role::TypeQuoted,
                "typed" => Role::Typed,
                "typed.constructed" => Role::TypedConstructed,
                "narrowed" => Role::Narrowed,
                "narrowed.at" => Role::NarrowedAt,
                "type.inline" => Role::TypeInline,
                "field" => Role::Field,
                "field.valued" => Role::FieldValued,
                "element" => Role::Element,
                "field.call" => Role::FieldCall,
                "field.call.self" => Role::FieldCallSelf,
                "field.called" => Role::FieldCalled,
                "field.other" => Role::FieldOther,
                "element.typed" => Role::ElementTyped,
                "extends" => Role::Extends,
                "extends.ordered" => Role::ExtendsOrdered,
                "extends.nested" => Role::ExtendsNested,
                "extends.same" => Role::ExtendsSame,
                "extends.class" => Role::ExtendsClass,
                "extends.arg" => Role::ExtendsArg,
                "extends.args" => Role::ExtendsArgs,
                "extends.either" => Role::ExtendsEither,
                "either" => Role::Either,
                "either.type" => Role::EitherType,
                "either.none" => Role::EitherNone,
                "inherits" => Role::Inherits,
                "inherits.super" => Role::InheritsSuper,
                "inherits.qualified" => Role::InheritsQualified,
                "anonymous" => Role::Anonymous,
                "params" => Role::Params,
                "param" => Role::Param,
                "param.rest" => Role::ParamRest,
                "members.through" => Role::MembersThrough,
                "members.fields" => Role::MembersFields,
                "this.scope" => Role::ThisScope,
                "this.typed" => Role::ThisTyped,
                "this.name" => Role::ThisName,
                "members.shared" => Role::MembersShared,
                "import.module" => Role::ImportModule,
                "import.from" => Role::ImportFrom,
                "import.name" => Role::ImportName,
                "import.alias" => Role::ImportAlias,
                "import.star" => Role::ImportStar,
                "export.equals" => Role::ExportEquals,
                "export.alias" => Role::ExportAlias,
                "export.from" => Role::ExportFrom,
                "export.member" => Role::ExportMember,
                "export.ns" => Role::ExportNs,
                "export.ns.member" => Role::ExportNsMember,
                "members" => Role::Members,
                "members.static" => Role::MembersStatic,
                "member.named" => Role::MemberNamed,
                "member.over" => Role::MemberOver,
                "nested" => Role::Nested,
                "nested.key" => Role::NestedKey,
                "nested.pair" => Role::NestedPair,
                "member.from" => Role::MemberFrom,
                "static" => Role::Static,
                "static.inherited" => Role::StaticInherited,
                "member.of" => Role::MemberOf,
                "package" => Role::Package,
                "arity" => Role::Arity,
                "arity.rest" => Role::ArityRest,
                "arity.skip" => Role::AritySkip,
                "seek.outward" => Role::Seek(Seek::Outward),
                "seek.this" => Role::Seek(Seek::This),
                "seek.type" => Role::Seek(Seek::Type),
                "members.open" => Role::MembersOpen,
                "members.hidden" => Role::MembersHidden,
                "name.type" => Role::NamesType,
                "name.variable" => Role::Variable,
                "argument" => Role::Argument,
                "argument.typed" => Role::ArgumentTyped,
                "argument.type" => Role::ArgumentType,
                "argument.name" => Role::ArgumentName,
                "declared" => Role::Declared,
                "declared.rest" => Role::DeclaredRest,
                "declared.field" => Role::DeclaredField,
                "declared.type" => Role::DeclaredType,
                "bound.of" => Role::BoundOf,
                "bound.first" => Role::FirstBound,
                "access.private" => Role::Access('-'),
                "access.protected" => Role::Access('#'),
                "access.package" => Role::Access('~'),
                "reference.call" | "reference.class" => Role::Call,
                other if other.starts_with("argument.is.") => Role::ArgumentIs(other["argument.is.".len()..].to_string()),
                other => other.strip_prefix("definition.").map_or(Role::Ignore, |kind| Role::Definition(kind.to_string())),
            })
            .collect();
        let unread = |name: &str| name.starts_with('_') || UNREAD.contains(&name);
        if let Some((name, _)) = query.capture_names().iter().zip(&roles).find(|(name, role)| **role == Role::Ignore && !unread(name)) {
            let written = format!("@{name}");
            // If a name continues after it, it is another capture (@type and @typed).
            let writes = |source: &str| source.match_indices(&written).any(|(at, _)| !source[at + written.len()..].starts_with(|next: char| next.is_alphanumeric() || "_.-?!".contains(next)));
            let files: Vec<&str> = grammar.rules.iter().filter(|(_, source)| writes(source)).map(|(file, _)| *file).collect();
            return Err(format!("{}: capture names the engine does not read: {written}. Fix a misspelled role name; start a name used only in predicates with _", files.join(", ")));
        }
        let parents = (0..query.pattern_count())
            .map(|pattern| {
                // Other predicates in the rules shipped with the grammar library (#strip!, #select-adjacent!) are still not checked, as before.
                let read = |predicate: &tree_sitter::QueryPredicate| match &*predicate.args {
                    [QueryPredicateArg::Capture(capture), QueryPredicateArg::String(kind)] => Ok((*capture, kind.clone())),
                    _ => Err("#has-parent? takes one capture and one node kind".to_string()),
                };
                query.general_predicates(pattern).iter().filter(|predicate| &*predicate.operator == "has-parent?").map(read).collect()
            })
            .collect::<Result<_, _>>()?;
        let mut parser = Parser::new();
        parser.set_language(&language).expect("grammar version does not match");
        Ok(Rules { parser, query, roles, parents })
    }
}

/// Rules are compiled when a file of that grammar is first read. Compiling takes longer than reading a few files, so a refresh with no files to read does not compile.
#[derive(Default)]
pub struct Extractor {
    /// Compiled rules. One per grammar in the table (`lang::LANGS`).
    rules: Vec<(&'static Grammar, Rules)>,
}

fn compile(grammar: &Grammar) -> Rules {
    Rules::new(grammar).unwrap_or_else(|error| panic!("{error}"))
}

impl Extractor {
    /// Compiles these languages' rules all at once. Called ahead when many will be used, as on the first read of a repository, it finishes earlier than compiling them in turn.
    /// Pass only languages with files to read. Rules already compiled are not compiled again.
    pub fn warm(&mut self, langs: impl IntoIterator<Item = &'static Lang>) {
        let mut missing: Vec<&'static Grammar> = Vec::new();
        for grammar in langs.into_iter().flat_map(|lang| lang.grammars) {
            if !self.rules.iter().map(|(known, _)| *known).chain(missing.iter().copied()).any(|known| std::ptr::eq(known, grammar)) {
                missing.push(grammar);
            }
        }
        let compiled: Vec<Option<Rules>> = std::thread::scope(|scope| {
            let others: Vec<_> = missing.iter().skip(1).map(|&grammar| scope.spawn(move || compile(grammar))).collect();
            let first = missing.first().map(|&grammar| compile(grammar));
            first.into_iter().map(Some).chain(others.into_iter().map(|other| other.join().ok())).collect()
        });
        self.rules.extend(missing.into_iter().zip(compiled).filter_map(|(grammar, rules)| Some((grammar, rules?))));
    }

    pub fn extract(&mut self, path: &Path, source: &str) -> Facts {
        let name = path.to_string_lossy();
        let Some((lang, grammar)) = lang::of(&name).and_then(|lang| Some((lang, lang.grammar(&name)?))) else {
            return Facts { unreadable: true, ..Facts::default() };
        };
        let at = self.rules.iter().position(|(known, _)| std::ptr::eq(*known, grammar)).unwrap_or_else(|| {
            self.rules.push((grammar, compile(grammar)));
            self.rules.len() - 1
        });
        // Rust reads expression-position macro arguments as expressions (`rust::open_macros`).
        let parser = &mut self.rules[at].1.parser;
        let (opened, tree, macro_names) = match lang.imports {
            Imports::Rust => match crate::rust::open_macros(parser, source) {
                Some((opened, tree, names)) => (opened, Some(tree), names),
                None => (None, None, Vec::new()),
            },
            _ => (None, parser.parse(source, None), Vec::new()),
        };
        let (original, source) = (source, opened.as_deref().unwrap_or(source));
        let Some(tree) = tree else {
            return Facts { unreadable: true, ..Facts::default() };
        };
        let read = structure(&self.rules[at].1, &tree, source, lang.receiver_type, lang.implicit);
        let Structure { mut symbols, calls, typed, imports: ts_imports, export_equals, export_aliases, ns_exports, .. } = match lang.imports {
            Imports::Captures => return python_facts(read),
            Imports::Packages => {
                let file = path.file_name().and_then(|file| file.to_str()).unwrap_or_default();
                let aside = lang.build.as_ref().is_some_and(|build| build.excludes(file, source, read.imports.iter().map(|import| import.module.as_str())));
                return package_facts(read, aside);
            }
            Imports::Types => return type_facts(read),
            Imports::Rust => {
                let (mut calls, mut called) = (read.calls, read.called);
                crate::rust::drop_macro_names(&mut calls, &mut called, &macro_names);
                let facts = Facts {
                    unreadable: read.broken,
                    symbols: read.symbols,
                    calls,
                    typed: read.typed,
                    imports: Vec::new(),
                    exports: Vec::new(),
                };
                return crate::rust::enrich(facts, &called, &tree, source, original);
            }
            Imports::ModuleRecord => read,
        };
        let (unreadable, mut imports, mut exports) = modules(path, source);
        // Merge TypeScript `import x = require("./mod")` statements captured by rules/typescript.scm.
        for item in ts_imports {
            if let Some(local) = item.alias {
                imports.push(Import { spec: item.module.clone(), name: "default".to_string(), local: local.clone() });
                imports.push(Import { spec: item.module, name: "*".to_string(), local });
            }
        }
        // Merge `export import alias = ns.member` re-exports from namespace imports (`import * as ns from "./mod"`).
        // Replace any placeholder local export oxc emitted for `export import alias = ...` so resolution follows the re-export.
        for (alias, from_local, member) in export_aliases {
            if let Some(whole) = imports.iter().find(|import| import.name == "*" && import.local == from_local) {
                exports.retain(|export| !(export.name == alias && export.from.is_none()));
                exports.push(Export { name: alias, local: None, from: Some((whole.spec.clone(), member)) });
            }
        }
        // Merge `export = ident` (default export, plus top-level exported members of `namespace ident` when present).
        if !export_equals.is_empty() {
            for target in &export_equals {
                if let Some(import) = imports.iter().find(|import| import.local == *target) {
                    exports.push(Export { name: "default".to_string(), local: None, from: Some((import.spec.clone(), import.name.clone())) });
                } else {
                    exports.push(Export { name: "default".to_string(), local: Some(target.clone()), from: None });
                }
            }
            for (ns, sym_idx) in ns_exports {
                if export_equals.iter().any(|target| target == &ns) {
                    symbols[sym_idx].binding = Some(Binding::Module);
                    let name = symbols[sym_idx].name.clone();
                    exports.push(Export { name: name.clone(), local: Some(name), from: None });
                }
            }
            exports.sort();
            exports.dedup();
        }
        // A call through a whole-module import name (`ns.f()`) is recorded as importing f under the name `ns.f`. Then the import link follows through to the definition.
        let through: Vec<Import> = calls
            .iter()
            .filter_map(|call| {
                let receiver = call.receiver.as_ref()?;
                let whole = imports.iter().find(|import| import.name == "*" && import.local == *receiver)?;
                Some(Import { spec: whole.spec.clone(), name: call.name.clone(), local: format!("{receiver}.{}", call.name) })
            })
            .collect();
        if !through.is_empty() || !imports.is_empty() {
            imports.extend(through);
            imports.sort();
            imports.dedup();
        }
        if !exports.is_empty() {
            exports.sort();
            exports.dedup();
        }
        Facts { unreadable, symbols, calls, typed, imports, exports }
    }
}

/// A span: [start, end) in byte positions.
type Span = (usize, usize);

/// Among spans that either do not overlap or fully contain each other, finds "the innermost span enclosing this span".
struct Nest {
    /// Earlier start first; for equal starts, the longer first.
    spans: Vec<Span>,
    parent: Vec<Option<usize>>,
}

impl Nest {
    fn new(mut spans: Vec<Span>) -> Nest {
        spans.sort_by_key(|&(start, end)| (start, std::cmp::Reverse(end)));
        spans.dedup();
        let mut parent = Vec::with_capacity(spans.len());
        let mut open: Vec<usize> = Vec::new();
        for (index, &(start, _)) in spans.iter().enumerate() {
            while open.last().is_some_and(|&top| spans[top].1 <= start) {
                open.pop();
            }
            parent.push(open.last().copied());
            open.push(index);
        }
        Nest { spans, parent }
    }

    /// The innermost span that encloses `inner` and is not `inner` itself.
    fn around(&self, inner: Span) -> Option<usize> {
        let mut at = self.spans.partition_point(|&(start, _)| start <= inner.0).checked_sub(1);
        while let Some(index) = at {
            let (start, end) = self.spans[index];
            if start <= inner.0 && inner.1 <= end && (start, end) != inner {
                return Some(index);
            }
            at = self.parent[index];
        }
        None
    }
}

fn span(node: Node) -> Span {
    (node.start_byte(), node.end_byte())
}

/// Reads definitions, calls and written types, and links calls to definitions in the same file.
/// Bare calls are linked by scope rules, and calls through an object to members of the definition the object (this, a single name) points to.
/// If the object's type is written, that name is recorded on the call. Types and ancestors in other files are followed at query time.
/// What `structure` read from one file.
#[derive(Default)]
struct Structure {
    symbols: Vec<Symbol>,
    calls: Vec<Call>,
    /// Where the name of each call starts in the source.
    called: Vec<usize>,
    typed: Vec<Typed>,
    /// Import statements read by the rule file (Python, Go).
    imports: Vec<Imported>,
    /// Package name read by the rule file (Go).
    package: Option<String>,
    /// Type names this file uses but does not declare (Java). They are imported, or come from the same package or a star-imported package (`type_facts`).
    unbound: BTreeSet<String>,
    /// TypeScript `export = ident` targets, `export import alias = ns.member` entries, and `(ns, symbol_index)` pairs for `namespace ns { export ... }`.
    export_equals: Vec<String>,
    export_aliases: Vec<(String, String, String)>,
    ns_exports: Vec<(String, usize)>,
    /// There was a syntax error.
    broken: bool,
}

/// One import read by the rule file.
struct Imported {
    /// The module as written. A relative import has leading dots (`..pkg`).
    module: String,
    /// The imported name. None when a module is imported whole (`import a.b`), "*" when everything is imported (`from a import *`).
    name: Option<String>,
    alias: Option<String>,
    /// Imported at the file's top level. The name becomes the module's name and other files can import it again.
    top: bool,
}

fn structure<'a>(rules: &'a Rules, tree: &tree_sitter::Tree, source: &'a str, receiver_type: &str, implicit: &[(&str, &str, i64)]) -> Structure {
    struct Definition<'a> {
        name: &'a str,
        kind: &'a str,
        whole: Span,
        name_at: usize,
        lines: (usize, usize),
        above: Option<(Span, Span)>,
        /// The holder's name the rule file wrote.
        held: Option<&'a str>,
        /// Parameter list (`lists`).
        arity: Option<Span>,
    }
    /// Where the object chain starts. The number after it is the word's position.
    #[derive(Clone, Copy)]
    enum Base<'a> {
        This(usize),
        Super(&'a str, usize),
        /// The class name of an instance created on the spot.
        New(&'a str, usize),
        /// The type name of a value cast to a type (x as T).
        Type(&'a str),
        Name(&'a str, usize),
    }
    struct Reference<'a> {
        name: &'a str,
        at: usize,
        line: usize,
        lexical: bool,
        /// The node naming the object. What it is gets decided by following the chain after everything is read.
        receiver: Option<Span>,
        /// Argument list (`lists`) and how to link through the enclosing types.
        arity: Option<Span>,
        seek: Option<Seek>,
    }
    // (parent node, grandparent node). If the parent holds members, the definition in the grandparent's place is the holder.
    let above = |node: Node| {
        let parent = node.parent()?;
        Some((span(parent), span(parent.parent()?)))
    };

    let text = source.as_bytes();
    let mut definitions: Vec<Definition> = Vec::new();
    let mut references: Vec<Reference> = Vec::new();
    let mut package: Option<&str> = None;
    let mut scopes: Vec<Span> = Vec::new();
    // Scopes that do not show names bound inside them to inner scopes.
    let mut own_scopes: HashSet<Span> = HashSet::new();
    // Positions of parameters that receive this.
    let mut this_names: HashSet<usize> = HashSet::new();
    // Nodes holding members called both on instances and on the holder's name.
    let mut shared: HashSet<Span> = HashSet::new();
    // Classes holding such members.
    let mut shared_class: HashSet<Span> = HashSet::new();
    // Import statements: (statement span, module, imported name, alias, place of the bound name)
    let mut imported: Vec<(Span, &str, Option<&str>, Option<&str>, usize)> = Vec::new();
    // (name, name position, bound in the scope enclosing this span)
    let mut bindings: Vec<(&str, usize, Span)> = Vec::new();
    // Position of a bound name -> where that name starts being visible. If absent, it is visible anywhere in the scope.
    let mut visible_from: HashMap<usize, usize> = HashMap::new();
    // Positions of bound names that hide earlier bindings of the same name in their scope (`Role::LocalShadows`).
    let mut shadowing: HashMap<usize, usize> = HashMap::new();
    // Where the statements start that hide nothing (`Role::LocalOptional`).
    let mut optional: HashSet<usize> = HashSet::new();
    // Types written at the positions of a function's returned list (`Role::ReturnsNth`): type node, position, type.
    let mut nth_types: Vec<(Span, &str, &str)> = Vec::new();
    // Position of a name bound again -> from where to where it hides earlier bindings (`Role::LocalHides`).
    let mut hiding: HashMap<usize, (usize, usize)> = HashMap::new();
    let mut this_scopes: HashMap<Span, Option<(Span, Span)>> = HashMap::new();
    // Places where the type of this is written separately. If written as one name, that name.
    let mut this_typed: HashMap<Span, Option<&str>> = HashMap::new();
    let mut members: HashSet<Span> = HashSet::new();
    // Nodes of members called directly on the holder's name (static), and nodes holding only such members (objects held in variables).
    let mut statics: HashSet<Span> = HashSet::new();
    // Classes whose static members subclasses also have (`Role::StaticInherited`).
    let mut static_inherited: HashSet<Span> = HashSet::new();
    // Variables and parameters with written types: name position -> type name
    let mut typed_at: HashMap<usize, &str> = HashMap::new();
    // Name position → the name the call it holds the value of was written with (`TypeMade`). Only top-level names write rows from it.
    let mut made_at: HashMap<usize, &str> = HashMap::new();
    // Variables assigned from uppercase calls (`x = T()`, `x = m.T()`): name position -> written call target
    let mut constructed_at: HashMap<usize, &str> = HashMap::new();
    // Methods whose `__enter__`/`__aenter__` returns `@this` (overrides plain `call_fields` on the same name).
    let mut call_fields_self: HashSet<usize> = HashSet::new();
    // Functions/methods returning `@this` (overrides plain `written_returns` on the same span).
    let mut returns_self: HashSet<Span> = HashSet::new();
    // `@overload`-decorated Python definitions.
    let mut overload_stubs: HashSet<Span> = HashSet::new();
    // Positions of names that bind types.
    let mut type_names: HashSet<usize> = HashSet::new();
    // A type parameter's name position → its one bound.
    let mut bounds: HashMap<usize, &str> = HashMap::new();
    // Names whose values are of a type written without a name: name position -> that type's node
    let mut inline_at: HashMap<usize, Span> = HashMap::new();
    // Class properties: name position -> (name node, type name). "" if the type could not be read.
    let mut fields: HashMap<usize, (Node, &str)> = HashMap::new();
    // Places of properties whose type was read from the held value.
    let mut guessed: HashSet<usize> = HashSet::new();
    // Properties written as arrays: name position -> (name node, element type). Names written as arrays: name position -> element type.
    let mut element_fields: HashMap<usize, (Node, &str)> = HashMap::new();
    // Properties of objects functions returned: (object span, property name, that name's span, whether the property itself is a definition, its own value)
    let mut handed_over: Vec<(Span, &str, Span, bool, Option<Span>)> = Vec::new();
    // Object a function returned -> positions of values spread inside it
    let mut spread_in: HashMap<Span, Vec<usize>> = HashMap::new();
    // Properties written with function types: name position -> (name node, the type that function returns)
    let mut call_fields: HashMap<usize, (Node, &str)> = HashMap::new();
    // Methods answering for the value itself (`Role::FieldCalled`) or for properties the class lacks (`Role::FieldOther`): name node, the step they answer, written return type.
    let mut answering: Vec<(Node, &str, &str)> = Vec::new();
    let mut element_at: HashMap<usize, &str> = HashMap::new();
    // Types written as containers: written text -> (step that takes out an element, element type). The container text written whole in the type name slot.
    // Anonymous structs written as container elements are the same. The step is the field name, one per field.
    let mut inside: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
    let mut vessels: HashSet<&str> = HashSet::new();
    // Classes or interfaces that name ancestors: (span of that node, ancestor name)
    let mut bases: Vec<(Span, &str, bool, u32)> = Vec::new();
    // Calls looked up in the ancestors of the enclosing type: name position -> whether to look in the superclass (super.f())
    let mut inherits: HashMap<usize, bool> = HashMap::new();
    let mut qualified: HashMap<usize, &str> = HashMap::new();
    let mut anonymous: HashMap<Span, &str> = HashMap::new();
    // Method -> whether its parameter list has a syntax error. Method -> (parameter position, type piece position, node) list. Positions of varargs parameters.
    let mut param_lists: HashMap<Span, bool> = HashMap::new();
    let mut params_of: HashMap<Span, Vec<(usize, usize, Node)>> = HashMap::new();
    let mut rest_params: HashSet<usize> = HashSet::new();
    // Nodes wrapped one level more inside member-holding nodes.
    let mut through: Vec<Node> = Vec::new();
    // Variables and properties holding values: name position -> (span of the held value, whether it holds an element of that value)
    let mut valued_at: HashMap<usize, (Span, bool)> = HashMap::new();
    // Name that is the value of calling a member of the held value -> the form that member takes in a path.
    let mut entered_at: HashMap<usize, &'a str> = HashMap::new();
    let roles: &'a [Role] = &rules.roles;
    // Call node -> position of that call's name. Node equal to the inner value -> the inner value.
    let mut call_name: HashMap<Span, usize> = HashMap::new();
    let mut same: HashMap<Span, Span> = HashMap::new();
    // The object chain. Node reading a property or element -> (side being read, property name); an element has no name. Node that starts a chain -> that start.
    let mut hops: HashMap<Span, (Span, Option<&str>)> = HashMap::new();
    let mut starts: HashMap<Span, Base> = HashMap::new();
    // Chain starts that hold only if a name is imported from a module: node, name, module (`Role::BaseFrom`).
    let mut starts_from: Vec<(Span, &str, &str)> = Vec::new();
    // Call node that returns an array as is -> node naming that array
    let mut keeps: HashMap<Span, Span> = HashMap::new();
    // Function nodes: written return type, whether a return type is written, the node directly above. A definition node is a function node or a node holding a function (variable, property).
    let mut written_returns: HashMap<Span, &str> = HashMap::new();
    let mut returns_written: HashSet<Span> = HashSet::new();
    let mut function_parent: HashMap<Span, Span> = HashMap::new();
    // Return types read only if the name is an imported module: (node with the written return type, node of that name)
    let mut returns_imported: Vec<(Span, Node)> = Vec::new();
    // One return: its node -> (type created with new, returned name and its position, span of the returned call)
    let mut returned: HashMap<Span, (Option<&str>, Option<(&str, usize)>, Option<Span>)> = HashMap::new();
    // The value each return gives (`Role::ReturnValue`), returns that give nothing, places of yields, yielded values.
    let mut return_values: HashMap<Span, Span> = HashMap::new();
    let mut return_none: HashSet<Span> = HashSet::new();
    let (mut yields, mut yielded): (Vec<Span>, Vec<Span>) = (Vec::new(), Vec::new());
    // Functions whose value hands over what they yield: function -> (member, the written type of what it hands over).
    let mut entered: HashMap<Span, (&'a str, Option<&str>)> = HashMap::new();
    // Values that are nothing, values written in a row, and (name, place) of names a function binds at the top level.
    let mut nothing: HashSet<Span> = HashSet::new();
    let mut value_lists: HashMap<Span, Node> = HashMap::new();
    let mut outermost_names: Vec<(&str, Span)> = Vec::new();
    // Call node -> first argument (type created with new, name and its position). Function nodes that return the same type as their first argument.
    let mut call_arg: HashMap<Span, (Option<&str>, Option<(&str, usize)>)> = HashMap::new();
    let mut passing: HashSet<Span> = HashSet::new();
    // Parameters typed by a function type: name position -> (function type name, position). Parameters of function type aliases: (alias node, position, type).
    let mut contextual: HashMap<usize, (&str, usize)> = HashMap::new();
    let mut alias_params: Vec<(Span, usize, &str)> = Vec::new();
    // Position of a destructured name -> (property name, destructured value). The destructured value is a written type or the node with the value.
    #[derive(Clone, Copy)]
    enum From<'a> {
        Type(&'a str),
        Value(Span),
    }
    let mut split_at: HashMap<usize, (Option<&str>, &str, From)> = HashMap::new();
    let mut export_equals: Vec<&str> = Vec::new();
    let mut export_aliases: Vec<(&str, &str, &str)> = Vec::new();
    let mut ns_export_at: Vec<(&str, usize)> = Vec::new();
    // Parameter positions. For a name, counted from the parameter node holding it. Comments are not counted.
    let position = |node: Node| {
        let param = node.parent().filter(|parent| parent.kind().ends_with("_parameter")).unwrap_or(node);
        let mut walker = param.walk();
        param.parent().map_or(0, |list| list.named_children(&mut walker).filter(|n| n.kind() != "comment").take_while(|n| n.id() != param.id()).count())
    };
    // Type parameter name -> nodes that declare it
    let mut generics: HashMap<&str, Vec<Span>> = HashMap::new();
    // Names of top-level variables whose value's call other files follow (`Role::ValuedHeld`).
    let mut held_values: HashSet<usize> = HashSet::new();
    // Type parameters per declaring node, with where each is written: their order is their position.
    let mut generic_order: HashMap<Span, Vec<(usize, &str)>> = HashMap::new();
    // Type arguments written in extends clauses: (the argument list, the argument's name).
    let mut extends_args: Vec<(Node, Node, bool)> = Vec::new();
    // Alternatives of type aliases (`Role::ExtendsEither`): the lists, the alternatives that are type names (with the name), and those adding no type.
    let mut either_lists: Vec<Node> = Vec::new();
    let mut either_named: HashMap<Span, &str> = HashMap::new();
    let mut either_none: HashSet<Span> = HashSet::new();
    // Type parameters' default types or bounds (`Role::Spare`), by the position of the parameter's name. First type arguments calls write (`Role::ArgWritten`): call node -> its name, "" when it is not one name.
    let mut spares: HashMap<usize, &str> = HashMap::new();
    let mut args_written: HashMap<Span, &str> = HashMap::new();
    let mut top_types: HashSet<usize> = HashSet::new();
    // Functions returning an instance of the class their first argument is (`Role::PassesInstance`), fields of the class's own given class (`Role::FieldInstance`), and generic classes -> the type of their constructor's first parameter.
    let mut instancing: HashSet<Span> = HashSet::new();
    let mut instance_fields: Vec<(Node, &str)> = Vec::new();
    // Types construct signatures make (`Role::Makes`), and the type argument of functions' return types (`Role::ReturnsMade`).
    let mut makes: Vec<Node> = Vec::new();
    let mut making: Vec<(Span, &str)> = Vec::new();
    let mut made_firsts: HashMap<Span, &str> = HashMap::new();
    // Signatures (`Role::Signature`): the node -> its parameter list and how many parameters that holds.
    let mut overloads: HashMap<Span, (Span, usize)> = HashMap::new();
    // Names that are properties of an object held in a variable (`Role::MemberNamed`), or spread in it (`Role::MemberFrom`, true). Where each object starts -> where the values spread in it start.
    let mut member_names: Vec<(Node, bool)> = Vec::new();
    // Objects written in properties of objects, with the property's name and the property itself (`Role::Nested`).
    let mut nested: Vec<(Span, &str, Node)> = Vec::new();
    let mut member_over: HashMap<usize, BTreeSet<usize>> = HashMap::new();
    // Counted list → (count, has a syntax error). Lists with varargs, and per list the number of parameters not counted.
    let mut lists: HashMap<Span, (usize, bool)> = HashMap::new();
    // Argument types (Java, `Call::args`): argument list → its arguments; argument → a literal's type, a written type (new T(), a cast), a name.
    // A declared name's position → (written type, varargs); fields as (name, written type). (Type variable name, declaring node) → first bound. Private methods.
    let mut arguments: HashMap<Span, Vec<Node>> = HashMap::new();
    let (mut argument_is, mut argument_type, mut argument_name): (HashMap<Span, &str>, HashMap<Span, Node>, HashMap<Span, &str>) = Default::default();
    let mut declared_at: HashMap<usize, (Node, bool)> = HashMap::new();
    let mut declared_fields: Vec<(Node, Node)> = Vec::new();
    let mut first_bounds: HashMap<(&str, Span), Node> = HashMap::new();
    let mut access: HashMap<Span, char> = HashMap::new();
    let mut rest_in: HashSet<Span> = HashSet::new();
    let mut skip_in: HashMap<Span, usize> = HashMap::new();
    // Member body → the node above it (the holder's place). Bodies of types that get members the engine does not read.
    let mut body_of: HashMap<Span, Span> = HashMap::new();
    let mut open: HashSet<Span> = HashSet::new();
    let mut hidden: HashSet<Span> = HashSet::new();
    let mut field_lists: HashSet<Span> = HashSet::new();
    // Places where a type name is written (`Role::NamesType`) and variable names (`Role::Variable`).
    let mut type_sites: HashSet<usize> = HashSet::new();
    let mut variables: HashSet<&str> = HashSet::new();
    // Positions of names that are enclosing-class fields when unbound, and of bare calls not looked up in scope.
    let (mut fielded, mut unfielded, mut apart): (HashSet<usize>, HashSet<usize>, HashSet<usize>) = (HashSet::new(), HashSet::new(), HashSet::new());

    let mut cursor = QueryCursor::new();
    let mut matches = cursor.matches(&rules.query, tree.root_node(), text);
    while let Some(found) = matches.next() {
        if rules.parents[found.pattern_index].iter().any(|(capture, kind)| found.nodes_for_capture_index(*capture).any(|node| node.parent().is_none_or(|parent| parent.kind() != &**kind))) {
            continue;
        }
        let mut name: Option<Node> = None;
        let mut definition: Option<(Node, &str)> = None;
        let mut call: Option<Node> = None;
        let mut receiver: Option<Span> = None;
        let (mut hop, mut hop_of, mut hop_key, mut base, mut base_at) = (None, None, None, None, None);
        let mut base_from: Option<(&str, &str)> = None;
        let mut answers: Option<(Node, &str)> = None;
        let mut hides: Option<(usize, usize)> = None;
        let mut returned_nth: Option<Node> = None;
        let (mut keep, mut keep_of) = (None, None);
        let mut written: Option<&str> = None;
        let (mut typed, mut constructed, mut field, mut extends, mut ordered, mut fixed) = (None, None, None, None, false, 0);
        let (mut valued, mut value, mut returns, mut ret, mut gives, mut gives_call) = (None, None, None, None, None, None);
        let (mut return_value, mut enters): (Option<Node>, Option<(Node, &'a str)>) = (None, None);
        let (mut chain_call, mut chain_name, mut chain_same, mut chain_of, mut generic, mut generic_scope) = (None, None, None, None, None, None);
        let (mut arg, mut arg_new, mut arg_name) = (None, None, None);
        let (mut context, mut context_param, mut parameters, mut parameter) = (None, None, None, None);
        let (mut split, mut split_hop, mut split_key, mut split_from, mut this_typed_at) = (None, None, None, None, None);
        let (mut export_eq, mut export_alias, mut export_from, mut export_member, mut export_ns, mut export_ns_member) = (None, None, None, None, None, None);
        let (mut element, mut element_typed, mut field_call, mut field_call_self) = (None, None, None, None);
        let (mut wraps, mut part, mut nth_at, mut made): (Option<(Node, &str)>, Option<&str>, Option<Node>, bool) = (None, None, None, false);
        let (mut handed, mut handed_own, mut handed_in, mut handed_spread) = (None, None, None, None);
        let (mut import_module, mut import_name, mut import_alias) = (None, None, None);
        let mut member_of: Option<&str> = None;
        let (mut narrowed, mut narrowed_at, mut inline) = (None, None, None);
        let mut module_name: Option<Node> = None;
        let (mut arity, mut seek) = (None, None);
        let (mut bounded, mut bound): (Option<Node>, Option<&str>) = (None, None);
        let (mut extends_arg, mut extends_list, mut generic_at) = (None, None, None);
        let (mut either, mut either_type) = (None, None);
        let (mut spare, mut arg_written, mut arg_type) = (None, false, None);
        let (mut passes_node, mut instance, mut handed_value, mut arg_class) = (None, false, None, false);
        let (mut field_instance, mut instance_of, mut made_with, mut made_first) = (None, None, None, None);
        let (mut returns_made, mut returns_made_by) = (None, None);
        let (mut nested_object, mut nested_key, mut nested_pair) = (None, None, None);
        let (bound_before, mut after, mut shadows) = (bindings.len(), None, None);
        let (mut argument_typed, mut argument_written, mut declared, mut declared_type, mut bound_of, mut first_bound) = (None, None, None, None, None, None);
        for capture in found.captures() {
            let node = capture.node;
            match &roles[capture.index as usize] {
                Role::Name => name = Some(node),
                Role::Definition(kind) => definition = Some((node, kind)),
                Role::Call => call = Some(node),
                Role::Scope => scopes.push(span(node)),
                Role::ScopeOwn => drop((scopes.push(span(node)), own_scopes.insert(span(node)))),
                Role::LocalDefinition => bindings.push((crate::rust::strip_raw(node.utf8_text(text).unwrap_or("")), node.start_byte(), span(node))),
                Role::Declaration => {
                    let around = node.parent().map_or(span(node), span);
                    bindings.push((crate::rust::strip_raw(node.utf8_text(text).unwrap_or("")), node.start_byte(), around));
                }
                Role::LocalAfter => after = Some(node.end_byte()),
                Role::LocalShadows => shadows = Some(node.start_byte()),
                Role::LocalOptional => {
                    optional.insert(node.start_byte());
                }
                Role::LocalHides => hides = node.parent().map(|block| (node.end_byte(), block.end_byte())),
                Role::LocalHidesInside => hides = Some((0, node.end_byte())),
                Role::Receiver => receiver = Some(span(node)),
                Role::Hop => hop = Some(span(node)),
                Role::HopOf => hop_of = Some(span(node)),
                Role::HopKey => hop_key = node.utf8_text(text).ok().map(crate::rust::strip_raw),
                Role::BaseThis => base = Some((span(node), Base::This(node.start_byte()))),
                Role::BaseSuper => base = Some((span(node), Base::Super(node.utf8_text(text).unwrap_or("super"), node.start_byte()))),
                Role::BaseName => base = Some((span(node), Base::Name(crate::rust::strip_raw(node.utf8_text(text).unwrap_or("")), node.start_byte()))),
                Role::BaseNew => base = Some((span(node), Base::New(node.utf8_text(text).unwrap_or(""), node.start_byte()))),
                Role::BaseType => base = Some((span(node), Base::Type(node.utf8_text(text).unwrap_or("")))),
                Role::BaseQuoted => base = quoted_name(node.utf8_text(text).unwrap_or("")).map(|name| (span(node), Base::Type(name))),
                Role::BaseFrom(module) => base_from = Some((node.utf8_text(text).unwrap_or(""), module.as_str())),
                Role::BaseAt => base_at = Some(span(node)),
                Role::BaseField => drop(fielded.insert(node.start_byte())),
                Role::BaseNotField => drop(unfielded.insert(node.start_byte())),
                Role::LexicalApart => drop(apart.insert(node.start_byte())),
                Role::Keep => keep = Some(span(node)),
                Role::KeepOf => keep_of = Some(span(node)),
                Role::Valued => valued = Some((node, false)),
                Role::ValuedHeld => drop(held_values.insert(node.start_byte())),
                Role::ValuedElement => valued = Some((node, true)),
                Role::ValuedVia(member) => {
                    valued = Some((node, false));
                    entered_at.insert(node.start_byte(), member.as_str());
                }
                // The first name takes the value as is, the list being its first value.
                Role::ValuedNth => {
                    if let Some(at) = node.parent().and_then(|list| nth(list, node)) {
                        valued = Some((node, false));
                        entered_at.extend(Some((node.start_byte(), at)).filter(|_| !at.is_empty()));
                    }
                }
                Role::Value => value = Some(node),
                Role::Returns => returns = Some(node),
                Role::ReturnsSelf => {
                    written_returns.insert(span(node), "@this");
                    returns_self.insert(span(node));
                    node.parent().map(|parent| function_parent.insert(span(node), span(parent)));
                }
                Role::Overload => drop(overload_stubs.insert(span(node))),
                Role::ReturnsImported => module_name = Some(node),
                Role::ReturnsWritten => drop(returns_written.insert(span(node))),
                Role::ReturnsScope => drop(node.parent().map(|parent| function_parent.insert(span(node), span(parent)))),
                Role::Return => ret = Some(node),
                Role::Returned => gives = Some(node),
                Role::ReturnValue => return_value = Some(node),
                Role::ReturnNone => drop(return_none.insert(span(node))),
                Role::Yields => yields.push(span(node)),
                Role::Yielded => yielded.push(span(node)),
                Role::ReturnsEntered(member) => enters = Some((node, member.as_str())),
                Role::ReturnsNth => returned_nth = Some(node),
                Role::ValueNone => drop(nothing.insert(span(node))),
                Role::ValueList => drop(value_lists.insert(span(node), node)),
                Role::LocalOutermost => outermost_names.push((node.utf8_text(text).unwrap_or(""), span(node))),
                Role::ReturnedCall => gives_call = Some(node),
                Role::Handed => handed = Some(node),
                Role::HandedOwn => handed_own = Some(node),
                Role::HandedIn => handed_in = Some(node),
                Role::HandedSpread => handed_spread = Some(node),
                Role::ChainCall => chain_call = Some(node),
                Role::ChainName => chain_name = Some(node),
                Role::ChainSame => chain_same = Some(node),
                Role::ChainOf => chain_of = Some(node),
                Role::ChainLast => {
                    let last = (0..node.named_child_count()).rev().filter_map(|at| node.named_child(at as u32)).find(|child| !child.is_extra());
                    if let Some(last) = last {
                        same.insert(span(node), span(last));
                        // A name alone. A literal is no name in scope, so it starts nothing.
                        if last.named_child_count() == 0 {
                            starts.entry(span(last)).or_insert(Base::Name(crate::rust::strip_raw(last.utf8_text(text).unwrap_or("")), last.start_byte()));
                        }
                    }
                }
                Role::Arg => arg = Some(node),
                Role::ArgNew => arg_new = node.utf8_text(text).ok(),
                Role::ArgName => arg_name = Some(node),
                Role::Passes => passes_node = Some(span(node)),
                Role::PassesInstance => instance = true,
                Role::HandedValue => handed_value = Some(span(node)),
                Role::ExtendsArgClass => arg_class = true,
                Role::FieldInstance => field_instance = Some(node),
                Role::FieldInstanceOf => instance_of = node.utf8_text(text).ok(),
                Role::Makes => makes.push(node),
                Role::ReturnsMade => returns_made = node.utf8_text(text).ok(),
                Role::ReturnsMadeBy => returns_made_by = Some(span(node)),
                Role::MadeWith => made_with = Some(node),
                Role::MadeFirst => made_first = node.utf8_text(text).ok(),
                Role::Context => context = node.utf8_text(text).ok(),
                Role::ContextParam => context_param = Some(node),
                Role::Parameters => parameters = Some(node),
                Role::Split => split = Some(node),
                Role::SplitHop => split_hop = node.utf8_text(text).ok(),
                Role::SplitKey => split_key = node.utf8_text(text).ok(),
                Role::SplitNth => split_key = tuple_nth(node),
                Role::SplitFrom => split_from = Some(node),
                Role::Parameter => parameter = Some(node),
                Role::Generic => (generic, generic_at) = (node.utf8_text(text).ok(), Some(node.start_byte())),
                Role::ExtendsArg => extends_arg = Some(node),
                Role::ExtendsArgs => extends_list = Some(node),
                Role::ExtendsEither => either_lists.push(node),
                Role::Either => either = Some(node),
                Role::EitherType => either_type = node.utf8_text(text).ok(),
                Role::EitherNone => drop(either_none.insert(span(node))),
                Role::Spare => spare = Some(node.start_byte()),
                Role::Signature => {
                    let mut walker = node.walk();
                    let count = node.named_children(&mut walker).filter(|n| !n.is_extra()).count();
                    overloads.extend(node.parent().map(|signature| (span(signature), (span(node), count))));
                }
                Role::ArgWritten => arg_written = true,
                Role::ArgType => arg_type = node.utf8_text(text).ok(),
                Role::TopType => drop(top_types.insert(node.start_byte())),
                Role::Nested => nested_object = Some(span(node)),
                Role::NestedPair => nested_pair = Some(node),
                Role::NestedKey => nested_key = node.utf8_text(text).ok(),
                Role::MemberNamed => member_names.push((node, false)),
                Role::MemberFrom => member_names.push((node, true)),
                Role::MemberOver => drop(member_over.entry(node.parent().map_or(0, |object| object.start_byte())).or_default().insert(node.start_byte())),
                Role::GenericScope => generic_scope = Some(node),
                Role::Bounded => bounded = Some(node),
                Role::Bound => bound = node.utf8_text(text).ok(),
                Role::Type => written = node.utf8_text(text).ok(),
                Role::TypeQuoted => written = node.utf8_text(text).ok().and_then(quoted_name),
                Role::TypeHeld => {
                    written = node.utf8_text(text).ok();
                    vessels.extend(written);
                }
                Role::TypeOf(step) => wraps = Some((node, *step)),
                Role::TypeKey => part = node.utf8_text(text).ok(),
                Role::TypeNth => nth_at = Some(node),
                Role::TypeMade => (written, made) = (node.utf8_text(text).ok(), true),
                Role::TypeTuple => wraps = node.parent().zip(tuple_nth(node)),
                Role::HopBy(key) => (hop, hop_key) = (Some(span(node)), Some(*key)),
                Role::Typed => typed = Some(node),
                Role::TypedConstructed => constructed = Some(node),
                Role::Narrowed => narrowed = Some(node),
                Role::NarrowedAt => narrowed_at = Some(node),
                Role::TypeInline => inline = Some(span(node)),
                Role::LocalType => drop(type_names.insert(node.start_byte())),
                Role::Field => field = Some(node),
                Role::FieldValued => {
                    field = Some(node);
                    guessed.insert(node.start_byte());
                }
                Role::Element => element = Some(node),
                Role::FieldCall => field_call = Some(node),
                Role::FieldCallSelf => field_call_self = Some(node),
                Role::FieldCalled => answers = Some((node, CALLED)),
                Role::FieldOther => answers = Some((node, "*")),
                Role::ElementTyped => element_typed = Some(node),
                Role::Extends => extends = Some(node),
                Role::ExtendsOrdered => (extends, ordered) = (Some(node), true),
                Role::ExtendsNested => (extends, fixed) = (Some(node), NESTED),
                Role::ExtendsSame => (extends, fixed) = (Some(node), SAME),
                Role::ExtendsClass => (extends, fixed) = (Some(node), SUPERCLASS),
                Role::Inherits => drop(inherits.insert(node.start_byte(), false)),
                Role::InheritsSuper => drop(inherits.insert(node.start_byte(), true)),
                Role::InheritsQualified => drop(node.parent().and_then(|call| call.child_by_field_name("object")?.utf8_text(text).ok()).map(|of| qualified.insert(node.start_byte(), of))),
                Role::Anonymous => drop(node.parent().map(|up| if up.kind() == "generic_type" { up.parent() } else { Some(up) }).flatten().zip(node.utf8_text(text).ok()).map(|(made, of)| anonymous.insert(span(made), of))),
                Role::Params => drop(node.parent().map(|method| param_lists.insert(span(method), node.has_error()))),
                Role::Param => drop(node.parent().map(|param| params_of.entry(param.parent().and_then(|list| list.parent()).map_or((0, 0), span)).or_default().push((param.start_byte(), node.start_byte(), node)))),
                Role::ParamRest => drop(rest_params.insert(node.start_byte())),
                Role::MembersThrough => through.push(node),
                Role::MembersFields => drop(field_lists.insert(span(node))),
                Role::ThisScope => drop(this_scopes.insert(span(node), above(node))),
                Role::ThisTyped => this_typed_at = Some(node),
                Role::ThisName => drop(this_names.insert(node.start_byte())),
                Role::MembersShared => drop((members.insert(span(node)), shared.insert(span(node)), node.parent().map(|class| shared_class.insert(span(class))))),
                Role::ImportModule | Role::ImportFrom => import_module = Some(node),
                Role::ImportName => import_name = Some((node.utf8_text(text).unwrap_or(""), node.start_byte())),
                Role::ImportStar => import_name = Some(("*", node.start_byte())),
                Role::ImportAlias => import_alias = Some((node.utf8_text(text).unwrap_or(""), node.start_byte())),
                Role::Members => drop((members.insert(span(node)), node.parent().map(|holder| body_of.insert(span(node), span(holder))))),
                Role::MembersStatic => drop((members.insert(span(node)), statics.insert(span(node)))),
                Role::Static => drop(statics.insert(span(node))),
                Role::StaticInherited => drop(static_inherited.insert(span(node))),
                Role::MemberOf => member_of = node.utf8_text(text).ok(),
                Role::Package => package = node.utf8_text(text).ok(),
                Role::Arity => {
                    let mut walker = node.walk();
                    lists.insert(span(node), (node.named_children(&mut walker).filter(|n| !n.is_extra()).count(), node.has_error()));
                    arity = Some(span(node));
                }
                Role::ArityRest => drop(node.parent().map(|list| rest_in.insert(span(list)))),
                Role::AritySkip => drop(node.parent().map(|list| *skip_in.entry(span(list)).or_default() += 1)),
                Role::Seek(how) => seek = Some(*how),
                Role::MembersOpen => drop(open.insert(span(node))),
                Role::MembersHidden => drop(hidden.insert(span(node))),
                Role::NamesType => drop(type_sites.insert(node.start_byte())),
                Role::Variable => drop(variables.insert(node.utf8_text(text).unwrap_or(""))),
                Role::Argument => drop(node.parent().filter(|_| !node.is_extra()).map(|list| arguments.entry(span(list)).or_default().push(node))),
                Role::ArgumentIs(of) => drop(argument_is.insert(span(node), of.as_str())),
                Role::ArgumentTyped => argument_typed = Some(node),
                Role::ArgumentType => argument_written = Some(node),
                Role::ArgumentName => drop(argument_name.insert(span(node), node.utf8_text(text).unwrap_or(""))),
                Role::Declared => declared = Some((node, false, false)),
                Role::DeclaredRest => declared = Some((node, true, false)),
                Role::DeclaredField => declared = Some((node, false, true)),
                Role::DeclaredType => declared_type = Some(node),
                Role::BoundOf => bound_of = Some(node),
                Role::FirstBound => first_bound = Some(node),
                Role::Access(mark) => drop(access.insert(span(node), *mark)),
                Role::ExportEquals => export_eq = node.utf8_text(text).ok(),
                Role::ExportAlias => export_alias = node.utf8_text(text).ok(),
                Role::ExportFrom => export_from = node.utf8_text(text).ok(),
                Role::ExportMember => export_member = node.utf8_text(text).ok(),
                Role::ExportNs => export_ns = node.utf8_text(text).ok(),
                Role::ExportNsMember => export_ns_member = Some(node.start_byte()),
                Role::Ignore => {}
            }
        }
        if let (Some(argument), Some(of)) = (argument_typed, argument_written) {
            argument_type.insert(span(argument), of);
        }
        match (declared, declared_type) {
            (Some((name, _, true)), Some(of)) => declared_fields.push((name, of)),
            (Some((name, rest, false)), Some(of)) => drop(declared_at.insert(name.start_byte(), (of, rest))),
            _ => {}
        }
        // type_identifier → type_parameter → type_parameters → the declaration (the type variable's scope, as `generic.scope`).
        if let (Some(name), Some(of)) = (bound_of, first_bound) {
            if let (Some(scope), Ok(name)) = (name.parent().and_then(|node| node.parent()?.parent()), name.utf8_text(text)) {
                first_bounds.insert((name, span(scope)), of);
            }
        }
        if let Some(after) = after {
            visible_from.extend(bindings[bound_before..].iter().map(|&(_, name_at, _)| (name_at, after)));
        }
        if let Some(statement) = shadows {
            shadowing.extend(bindings[bound_before..].iter().map(|&(_, name_at, _)| (name_at, statement)));
        }
        if let Some((from, until)) = hides {
            hiding.extend(bindings[bound_before..].iter().map(|&(_, name_at, _)| (name_at, (from.max(name_at), until))));
        }
        if let Some(module) = import_module {
            // The statement is the first one met going up from the module node. An import with an alias (a.b as m) is one level deeper.
            let statement = std::iter::successors(module.parent(), |node| node.parent()).find(|node| node.kind().ends_with("_statement")).unwrap_or(module);
            let at = import_alias.or(import_name).map_or(module.start_byte(), |(_, at)| at);
            imported.push((span(statement), module.utf8_text(text).unwrap_or(""), import_name.map(|(name, _)| name), import_alias.map(|(name, _)| name), at));
        }
        if let (Some(inside), Some(node)) = (handed_in, handed.or(handed_own)) {
            if let Ok(key) = node.utf8_text(text) {
                handed_over.push((span(inside), key, span(node), handed_own.is_some(), handed_value));
            }
        }
        if let (Some(inside), Some(node)) = (handed_in, handed_spread) {
            spread_in.entry(span(inside)).or_default().push(node.start_byte());
        }
        if let Some(node) = field_call_self {
            call_fields_self.insert(node.start_byte());
            call_fields.insert(node.start_byte(), (node, "@this"));
        }
        answering.extend(answers.zip(written).map(|((node, step), of)| (node, step, of)));
        if let (Some(node), Some(of)) = (field_call, written) {
            if !call_fields_self.contains(&node.start_byte()) {
                call_fields.insert(node.start_byte(), (node, of));
            }
        }
        if let (Some(node), Some(of)) = (element, written) {
            element_fields.insert(node.start_byte(), (node, of));
        }
        if let (Some(node), Some(of)) = (element_typed, written) {
            element_at.insert(node.start_byte(), of);
        }
        // An entry past the last position step is not read. Without a step it would read as the list's ancestor row.
        if let Some(entry) = nth_at {
            match wraps.and_then(|(list, _)| nth(list, entry)) {
                Some(at) => part = Some(at),
                None => wraps = None,
            }
        }
        if let (Some((node, step)), Some(of)) = (wraps, written) {
            let steps = inside.entry(node.utf8_text(text).unwrap_or("")).or_default();
            if !steps.contains(&(part.unwrap_or(step), of)) {
                steps.push((part.unwrap_or(step), of));
            }
        }
        if let Some(node) = this_typed_at {
            let known = this_typed.entry(span(node)).or_insert(None);
            *known = known.or(written);
        }
        if let Some(node) = field {
            let known = fields.entry(node.start_byte()).or_insert((node, ""));
            known.1 = written.unwrap_or(known.1);
        }
        if let Some(of) = written {
            match made {
                true => typed.map(|node| made_at.insert(node.start_byte(), of)),
                false => typed.map(|node| typed_at.insert(node.start_byte(), of)),
            };
            constructed.map(|node| constructed_at.insert(node.start_byte(), of));
        }
        if let (Some(name), Some(here)) = (narrowed, narrowed_at) {
            bindings.push((name.utf8_text(text).unwrap_or(""), here.start_byte(), span(here)));
            written.map(|of| typed_at.insert(here.start_byte(), of));
            inline.map(|body| inline_at.insert(here.start_byte(), body));
        }
        if let (Some(node), Some(body)) = (typed, inline) {
            inline_at.insert(node.start_byte(), body);
        }
        bases.extend(extends.map(|node| (span(node), written.unwrap_or(""), ordered, fixed)));
        if let (Some((name, element)), Some(node)) = (valued, value) {
            valued_at.insert(name.start_byte(), (span(node), element));
        }
        if let (Some(call), Some(name)) = (chain_call, chain_name) {
            call_name.insert(span(call), name.start_byte());
        }
        if let (Some(outer), Some(inner)) = (chain_same, chain_of) {
            same.insert(span(outer), span(inner));
        }
        if let Some(node) = split {
            let from = split_from.map(|from| From::Value(span(from))).or(written.map(From::Type));
            if let (Some(property), Some(from)) = (split_key.or(node.utf8_text(text).ok()), from) {
                split_at.insert(node.start_byte(), (split_hop, property, from));
            }
        }
        if let Some(target) = export_eq {
            export_equals.push(target);
        }
        if let (Some(alias), Some(from_local), Some(member)) = (export_alias, export_from, export_member) {
            export_aliases.push((alias, from_local, member));
        }
        if let (Some(ns), Some(at)) = (export_ns, export_ns_member) {
            ns_export_at.push((ns, at));
        }
        if let (Some(of), Some(node)) = (context, context_param) {
            contextual.insert(node.start_byte(), (of, position(node)));
        }
        if let (Some(alias), Some(node), Some(of)) = (parameters, parameter, written) {
            alias_params.push((span(alias), position(node), of));
        }
        if let Some(function) = passes_node {
            if instance { &mut instancing } else { &mut passing }.insert(function);
        }
        if let (Some(object), Some(key), Some(pair)) = (nested_object, nested_key, nested_pair) {
            nested.push((object, key, pair));
        }
        if let (Some(function), Some(of)) = (returns_made_by, returns_made) {
            making.push((function, of));
        }
        if let (Some(field), Some(of)) = (field_instance, instance_of) {
            instance_fields.push((field, of));
        }
        if let (Some(class), Some(of)) = (made_with.and_then(|node| node.parent()?.parent()), made_first) {
            made_firsts.insert(span(class), of);
        }
        if let (Some(at), Some(of)) = (spare, written) {
            spares.insert(at, of);
        }
        if let Some(node) = arg.filter(|_| arg_written || arg_type.is_some()) {
            let known = args_written.entry(span(node)).or_default();
            *known = arg_type.unwrap_or(*known);
        } else if let Some(node) = arg {
            let known = call_arg.entry(span(node)).or_insert((None, None));
            known.0 = known.0.or(arg_new);
            known.1 = known.1.or(arg_name.and_then(|name| Some((name.utf8_text(text).ok()?, name.start_byte()))));
        }
        if let (Some(name), Some(scope)) = (generic, generic_scope) {
            generics.entry(name).or_default().push(span(scope));
            generic_order.entry(span(scope)).or_default().extend(generic_at.map(|at| (at, name)));
        }
        if let (Some(arg), Some(list)) = (extends_arg, extends_list) {
            extends_args.push((list, arg, arg_class));
        }
        if let (Some(node), Some(name)) = (either, either_type) {
            either_named.insert(span(node), name);
        }
        if let (Some(name), Some(of)) = (bounded, bound) {
            bounds.insert(name.start_byte(), of);
        }
        returns_imported.extend(returns.map(span).zip(module_name));
        if let (Some(node), Some(of)) = (returns, written) {
            if !returns_self.contains(&span(node)) {
                written_returns.insert(span(node), of);
            }
            node.parent().map(|parent| function_parent.insert(span(node), span(parent)));
        }
        nth_types.extend(returned_nth.zip(written).and_then(|(node, of)| Some((span(node), tuple_nth(node)?, of))));
        if let Some((node, member)) = enters {
            let known = entered.entry(span(node)).or_insert((member, None));
            known.1 = known.1.or(written);
        }
        if let (Some(node), Some(value)) = (ret, return_value) {
            return_values.insert(span(node), span(value));
        }
        if let Some(node) = ret {
            let known = returned.entry(span(node)).or_insert((None, None, None));
            known.0 = known.0.or(written);
            known.1 = known.1.or(gives.and_then(|name| Some((name.utf8_text(text).ok()?, name.start_byte()))));
            known.2 = known.2.or(gives_call.map(span));
        }
        if let (Some(node), Some(of)) = (hop, hop_of) {
            hops.insert(node, (of, hop_key));
        }
        if let Some((node, start)) = base {
            starts.insert(base_at.unwrap_or(node), start);
            starts_from.extend(base_from.map(|(name, module)| (base_at.unwrap_or(node), name, module)));
        }
        if let (Some(node), Some(of)) = (keep, keep_of) {
            keeps.insert(node, of);
        }
        let Some(name) = name else { continue };
        let Ok(written) = name.utf8_text(text) else { continue };
        let written = crate::rust::strip_raw(written);
        if let Some((node, kind)) = definition {
            definitions.push(Definition {
                name: written,
                kind,
                whole: span(node),
                name_at: name.start_byte(),
                lines: (node.start_position().row + 1, node.end_position().row + 1),
                above: above(node),
                held: member_of,
                arity,
            });
        } else if let Some(node) = call {
            // If the name is the single word directly under the call, it is a bare call.
            let lexical = name.child_count() == 0 && name.parent().is_some_and(|parent| parent.id() == node.id());
            // `new a.B()` keeps only the last name. Other expressions are not names.
            let last = crate::rust::strip_raw(written.rsplit('.').next().unwrap_or(""));
            if !last.is_empty() && last.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                references.push(Reference { name: last, at: name.start_byte(), line: name.start_position().row + 1, lexical, receiver, arity, seek });
            }
        }
    }
    // Definitions under a node wrapped one level more inside a member-holding node are members of the outer node. The parents are replaced with the outer node and its parent.
    let outer: HashMap<Span, (Span, Span)> = through
        .iter()
        .filter_map(|&node| {
            let body = std::iter::successors(node.parent(), |node| node.parent()).find(|node| members.contains(&span(*node)))?;
            Some((span(node), (span(body), span(body.parent()?))))
        })
        .collect();
    if !outer.is_empty() {
        let lift = |above: &mut Option<(Span, Span)>| *above = above.map(|(body, holder)| outer.get(&body).copied().unwrap_or((body, holder)));
        definitions.iter_mut().for_each(|d| lift(&mut d.above));
        this_scopes.values_mut().for_each(lift);
    }
    // If two rules match the same place, keep one: a variable holding a function as the function, a definition with a written holder as the written one, a call that read its object as the one that read it.
    definitions.sort_by_key(|d| (d.whole.0, std::cmp::Reverse(d.whole.1), d.name_at, d.kind == "variable", d.held.is_none()));
    definitions.dedup_by_key(|d| (d.whole, d.name_at));
    references.sort_by_key(|r| (r.at, !r.lexical, r.receiver.is_none()));
    // Bare calls: where the name is -> name
    let lexical_at: HashMap<usize, &str> = references.iter().filter(|r| r.lexical).map(|r| (r.at, r.name)).collect();
    references.dedup_by_key(|r| r.at);

    // Which scope a name is bound in. Scope id None is the file's top level.
    let scopes = Nest::new(scopes);
    // A name imported inside a function is visible only inside that function, but imported names are recorded once per file.
    // If imports under the same name differ by scope, the one inside a function is not recorded. Calls of that name inside that function then call an unknown name.
    // Two imports under the same name in one scope (one in try, another in except) are both recorded if other scopes imported the same way.
    let binds = |module: &'a str, name: Option<&'a str>, alias: Option<&'a str>| alias.or(name).unwrap_or_else(|| module.split('.').next().unwrap_or(module));
    let mut brought: HashMap<&str, HashMap<Option<usize>, BTreeSet<(&str, Option<&str>)>>> = HashMap::new();
    for &(statement, module, name, alias, _) in &imported {
        let local = binds(module, name, alias);
        brought.entry(local).or_default().entry(scopes.around(statement)).or_default().insert(if name.is_none() && alias.is_none() { (local, None) } else { (module, name) });
    }
    for (node, name, module) in starts_from {
        if !brought.get(name).is_some_and(|scopes| scopes.values().flatten().all(|&(from, _)| from == module)) {
            starts.remove(&node);
        }
    }
    let differs = |local: &str| brought[local].values().any(|there| Some(there) != brought[local].values().next());
    // Places of names imported inside a function and recorded as the file's. Such names follow imports like names not bound in this file.
    let mut carried: HashSet<usize> = HashSet::new();
    let mut imports: Vec<Imported> = Vec::new();
    for (statement, module, name, alias, at) in imported {
        let top = scopes.around(statement).is_none();
        if !top && name != Some("*") {
            let local = binds(module, name, alias);
            bindings.push((local, at, (at, at + 1)));
            if differs(local) {
                continue;
            }
            carried.insert(at);
        }
        imports.push(Imported { module: module.split_whitespace().collect(), name: name.map(str::to_string), alias: alias.map(str::to_string), top });
    }
    // (scope, name) -> (where it starts being visible, position of the bound name). If one scope binds the same name several times, the one visible earliest, and among equals the one read first.
    let mut bound: HashMap<(Option<usize>, &str), (usize, usize)> = HashMap::new();
    let mut scope_of: HashMap<usize, Option<usize>> = HashMap::new();
    // Only allocated when a name is bound more than once in the same scope (used to verify all assignments agree before inferring return type from a local variable).
    let mut multi_bound: HashMap<(Option<usize>, &str), Vec<usize>> = HashMap::new();
    // (scope, name) -> (where it starts being visible, position of the bound name) of bindings that hide earlier ones. At a place, the one visible latest wins.
    let mut shadowed_by: HashMap<(Option<usize>, &str), Vec<(usize, usize)>> = HashMap::new();
    // The same for bindings that hide earlier ones only up to a place, and only in the scope they are written in: (from, until, position).
    let mut hidden_by: HashMap<(Option<usize>, &str), Vec<(usize, usize, usize)>> = HashMap::new();
    // Only an assignment moves out: an import or a definition in the function stays visible where it is written.
    let outermost_names: HashSet<(Option<usize>, &str)> = outermost_names.into_iter().map(|(name, at)| (scopes.around(at), name)).collect();
    for (name, name_at, around) in bindings {
        let assigned = |at: &usize| valued_at.contains_key(at) || split_at.contains_key(at);
        let scope = scopes.around(around).filter(|scope| outermost_names.is_empty() || !outermost_names.contains(&(Some(*scope), name)) || !assigned(&name_at));
        let from = visible_from.get(&name_at).copied().unwrap_or(0);
        if shadowing.get(&name_at).is_some_and(|statement| !optional.contains(statement)) {
            shadowed_by.entry((scope, name)).or_default().push((from, name_at));
        }
        if let Some(&(from, until)) = hiding.get(&name_at) {
            hidden_by.entry((scope, name)).or_default().push((from, until, name_at));
        }
        match bound.entry((scope, name)) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert((from, name_at));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                let first = slot.get().1;
                multi_bound.entry((scope, name)).or_insert_with(|| vec![first]).push(name_at);
                if from < slot.get().0 {
                    *slot.get_mut() = (from, name_at);
                }
            }
        }
        scope_of.insert(name_at, scope);
    }
    let defined: HashSet<usize> = definitions.iter().filter(|d| d.kind != "variable").map(|d| d.name_at).collect();
    hidden_by.retain(|key, _| multi_bound.get(key).is_some_and(|places| !places.iter().any(|at| defined.contains(at))) && bound.get(key).is_none_or(|(_, first)| !typed_at.contains_key(first)));
    // Uppercase constructor assignments (`x = T()`, `x = m.T()`) go directly into `typed_at` for fast 1-hop `via` lookup
    // (factory functions like `def Table() -> schema.Table` are still followed by `THROUGH_TYPE`'s seed), except when `T` is a duplicate local class
    // (kept out of `typed_at` so `valued_at` resolves `x.m()` directly against the exact visible local class definition).
    let mut dup_type_names: HashSet<&str> = HashSet::new();
    if !constructed_at.is_empty() {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for d in &definitions {
            if matches!(d.kind, "class" | "interface" | "record" | "annotation") {
                *counts.entry(d.name).or_default() += 1;
            }
        }
        dup_type_names.extend(counts.into_iter().filter(|&(_, n)| n > 1).map(|(name, _)| name));
    }
    for (&at, &of) in &constructed_at {
        if !typed_at.contains_key(&at) && !dup_type_names.contains(of) {
            typed_at.insert(at, of);
        }
    }

    // Whether a value is nothing (`Role::ValueNone`), looking through nodes that equal the value inside (`x = y = None`).
    let empty_value = |mut at: Span| loop {
        if nothing.contains(&at) {
            break true;
        }
        match same.get(&at) {
            Some(&inner) => at = inner,
            None => break false,
        }
    };
    // A name first bound to nothing (`x = None`) and then to a value has that value.
    for places in multi_bound.values().filter(|_| !nothing.is_empty()) {
        let empty = |at: &usize| valued_at.get(at).is_some_and(|&(value, _)| empty_value(value)) && !typed_at.contains_key(at);
        let Some(first) = places.first().copied().filter(empty) else { continue };
        let Some(next) = places.iter().copied().find(|at| !empty(at)) else { continue };
        valued_at.remove(&first);
        typed_at.get(&next).copied().map(|of| typed_at.insert(first, of));
        valued_at.get(&next).copied().map(|value| valued_at.insert(first, value));
        split_at.get(&next).copied().map(|from| split_at.insert(first, from));
        entered_at.get(&next).copied().map(|member| entered_at.insert(first, member));
    }

    let nest = Nest::new(definitions.iter().map(|d| d.whole).collect());
    // If two definitions have the same span (differing only in name position), the first is taken.
    let first_at: HashMap<Span, usize> = definitions.iter().enumerate().rev().map(|(index, d)| (d.whole, index)).collect();
    let owner = |inner: Span| nest.around(inner).map(|index| first_at[&nest.spans[index]]);
    let symbol_at: HashMap<usize, usize> = definitions.iter().enumerate().map(|(index, d)| (d.name_at, index)).collect();
    // Members of types written without a name: (that type's node, name) -> definition. Built only in files that have names whose values are of such types.
    let inline_member: HashMap<(Span, &str), usize> = definitions.iter().enumerate().filter(|_| !inline_at.is_empty()).filter_map(|(index, d)| Some(((d.above?.0, d.name), index))).collect();
    // The holder of a member: when it lies directly under a member-holding node (class body, object) and that node is a definition's body or value.
    // Returns (holder, whether it is a member called directly on the holder's name).
    let held_by = |whole: Span, above: Option<(Span, Span)>| {
        let (body, holder) = above.filter(|(body, _)| members.contains(body))?;
        Some((*first_at.get(&holder)?, statics.contains(&whole) || statics.contains(&body)))
    };
    // Whether it is a member called both on instances and on the holder's name.
    let is_shared = |above: Option<(Span, Span)>| above.is_some_and(|(body, _)| shared.contains(&body));
    let mut member: HashMap<(usize, bool, &str), usize> = HashMap::new();
    for (index, d) in definitions.iter().enumerate() {
        if let Some((holder, direct)) = held_by(d.whole, d.above) {
            member.entry((holder, direct, d.name)).or_insert(index);
            if is_shared(d.above) {
                member.entry((holder, !direct, d.name)).or_insert(index);
            }
        }
    }
    // What this points to: the holder, when the place that defines this is a member. Inside a method, an instance of that class; inside a static method, the class.
    for &scope in this_typed.keys() {
        this_scopes.insert(scope, None);
    }
    let this_nest = Nest::new(this_scopes.keys().copied().collect());
    let this_holder = |at: usize| {
        let scope = this_nest.spans[this_nest.around((at, at + 1))?];
        held_by(scope, this_scopes[&scope])
    };
    // For this inside a place where its type is written, that type.
    let this_written = |at: usize| this_typed.get(&this_nest.spans[this_nest.around((at, at + 1))?]).copied().flatten();
    // The parameter that receives this is an instance of that class. The return type of a method returning that name (return self) is read here.
    for &at in &this_names {
        if let Some((holder, false)) = this_holder(at) {
            typed_at.insert(at, definitions[holder].name);
        }
    }

    // Argument count each method takes (`Symbol::arity`). Unknown when the parameter list has a syntax error.
    let arities: Vec<Option<i64>> = definitions
        .iter()
        .map(|d| {
            let list = d.arity?;
            let (count, broken) = lists[&list];
            let count = count.saturating_sub(skip_in.get(&list).copied().unwrap_or(0)) as i64;
            (!broken).then(|| if rest_in.contains(&list) { -count } else { count })
        })
        .collect();
    let mut symbols: Vec<Symbol> = definitions
        .iter()
        .zip(&arities)
        .map(|(d, &arity)| Symbol {
            name: d.name.to_string(),
            kind: d.kind.to_string(),
            container: d.held.or_else(|| owner(d.whole).map(|index| definitions[index].name)).map(str::to_string),
            binding: match held_by(d.whole, d.above) {
                Some(_) if is_shared(d.above) => Some(Binding::Shared),
                Some((_, direct)) => Some(if direct { Binding::Static } else { Binding::Member }),
                // A definition whose holder the rule file wrote is a member even outside the holder's body.
                None if d.held.is_some() => Some(if is_shared(d.above) {
                    Binding::Shared
                } else if statics.contains(&d.whole) {
                    Binding::Static
                } else {
                    Binding::Member
                }),
                None => scope_of.get(&d.name_at).map(|scope| if scope.is_none() { Binding::Module } else { Binding::Local }).or_else(|| top_types.contains(&d.name_at).then_some(Binding::Type)),
            },
            line: d.lines.0,
            end_line: d.lines.1,
            returns: None,
            passes: 0,
            arity,
            accepts: None,
            written: None,
            // Join each parameter's type pieces in written order (array dimensions written after the name make two pieces). Unknown when the list has a syntax error.
            params: param_lists.get(&d.whole).filter(|broken| !**broken).map(|_| {
                let mut pieces = params_of.get(&d.whole).cloned().unwrap_or_default();
                pieces.sort_by_key(|&(param, at, _)| (param, at));
                let mut joined = String::new();
                for (index, &(param, _, node)) in pieces.iter().enumerate() {
                    if index > 0 && pieces[index - 1].0 != param {
                        joined.push(',');
                    }
                    joined.extend(node.utf8_text(text).unwrap_or("").chars().filter(|c| !c.is_whitespace()));
                    if rest_params.contains(&param) && pieces.get(index + 1).is_none_or(|next| next.0 != param) {
                        joined.push_str("...");
                    }
                }
                joined
            }),
        })
        .collect();

    // Finds where a name is bound, going from the inner scope outward. Returns the position of the bound name. Names not yet visible are skipped and outer scopes looked at.
    let bound_at = |name: &str, here: Span| {
        let mut scope = scopes.around(here);
        // A scope that hides its names from inner scopes is checked only when looking up in that very scope.
        let mut inner = true;
        loop {
            if inner || !scope.is_some_and(|scope| own_scopes.contains(&scopes.spans[scope])) {
                if let Some(&(_, name_at)) = bound.get(&(scope, name)).filter(|&&(from, _)| from <= here.0) {
                    let latest = shadowed_by.get(&(scope, name)).and_then(|hiding| hiding.iter().filter(|&&(from, _)| from <= here.0).max_by_key(|&&(from, at)| (from, at)));
                    let again = hidden_by.get(&(scope, name)).filter(|_| inner).and_then(|hiding| hiding.iter().filter(|&&(from, until, _)| from <= here.0 && here.0 < until).max());
                    break Some(again.map(|&(.., at)| at).or(latest.map(|&(_, at)| at)).unwrap_or(name_at)).filter(|at| !carried.contains(at));
                }
            }
            scope = scopes.parent[scope?];
            inner = false;
        }
    };
    // Properties written as names alone (`Role::MemberNamed`) of objects held in variables: (holder, name, whether it is a spread name). In this file the property is the definition of that name.
    // One written before a spread value may be overwritten by it. Of the spread names, only an object's single spread is read.
    let mut named_members: Vec<(usize, &str, bool)> = Vec::new();
    for &(node, from) in &member_names {
        let object = std::iter::successors(node.parent(), |node| node.parent()).take(2).find(|node| members.contains(&span(*node)));
        let Some((object, holder)) = object.and_then(|object| Some((object, *first_at.get(&span(object.parent()?))?))) else { continue };
        let over = member_over.get(&object.start_byte());
        let kept = if from { over.is_some_and(|over| over.len() == 1) } else { over.is_none_or(|over| over.iter().all(|&at| at < node.start_byte())) };
        let Some(name) = node.utf8_text(text).ok().filter(|_| kept) else { continue };
        let at = bound_at(name, span(node));
        if let Some(&definition) = at.and_then(|at| symbol_at.get(&at)).filter(|_| !from) {
            member.entry((holder, true, name)).or_insert(definition);
        }
        // Other files read the name at this file's top level, so it is the one bound there or not bound in this file (imported).
        if scope_of.get(&definitions[holder].name_at) == Some(&None) && at.is_none_or(|at| scope_of.get(&at) == Some(&None)) {
            named_members.push((holder, name, from));
        }
    }
    // Objects in properties of an object a top-level variable holds: the object -> its path. Each is a type of its own, whose functions are its members, and a property row leads to it from the object around it.
    // shortcut: calls in the variable's own file stay unlinked, as every path of properties from such a variable there; when such calls matter, record that path like an imported name's.
    let mut nested_rows: Vec<(String, String, String)> = Vec::new();
    let mut paths: HashMap<Span, String> = HashMap::new();
    nested.sort_by_key(|&(object, ..)| object);
    for (object, key, pair) in nested {
        let Some(outer) = pair.parent().filter(|_| !statics.is_empty()) else { continue };
        // A value spread after the property may overwrite it.
        if member_over.get(&outer.start_byte()).is_some_and(|over| over.iter().any(|&at| at > object.0)) {
            continue;
        }
        let top = || first_at.get(&span(Some(outer).filter(|outer| statics.contains(&span(*outer)))?.parent()?)).filter(|&&holder| scope_of.get(&definitions[holder].name_at) == Some(&None));
        let (around, name) = match (paths.get(&span(outer)), top()) {
            (Some(path), _) => (path.clone(), key.to_string()),
            (None, Some(&holder)) => (definitions[holder].name.to_string(), format!(":{key}")),
            _ => continue,
        };
        let path = format!("{around}.{key}");
        nested_rows.push((around, name, path.clone()));
        paths.insert(object, path);
    }
    for (symbol, d) in symbols.iter_mut().zip(&definitions).filter(|_| !paths.is_empty()) {
        let Some((body, path)) = d.above.and_then(|(body, _)| Some((body, paths.get(&body)?))) else { continue };
        if member_over.get(&body.0).is_none_or(|over| over.iter().all(|&at| at < d.whole.0)) {
            (symbol.container, symbol.binding) = (Some(path.clone()), Some(Binding::Member));
        }
    }
    // T in func f[T I](x T) is not the package's T. If a type name is bound there to a type name of an inner scope, that type is not read.
    // Does nothing in languages whose rule files do not mark names that bind types.
    // A type written as a container is judged by the name reached by following its elements. Containers whose elements cannot be read are not read (`[]byte`, `[]func()`).
    // Anonymous structs are followed per field. An unreadable field only means that field cannot be read, so the struct is not filtered out.
    let shadowed = |of: &str, at: usize| {
        let mut open = vec![(of, false)];
        while let Some((of, part)) = open.pop() {
            match inside.get(of) {
                Some(steps) => open.extend(steps.iter().map(|&(step, inner)| (inner, part || ![EACH, SENT, CALLED].contains(&step)))),
                None if vessels.contains(of) && part => {}
                None if vessels.contains(of) || bound_at(of, (at, at)).is_some_and(|name_at| type_names.contains(&name_at) && scope_of.get(&name_at) != Some(&None)) => return true,
                None => {}
            }
        }
        false
    };
    // A field typed by a type parameter T with one bound B: its name's position → (T, B, where T is declared). Read only where that T is in scope (`bound_field`).
    let mut field_bounds: HashMap<usize, (&str, &str, usize)> = HashMap::new();
    if !type_names.is_empty() || !vessels.is_empty() {
        // A variable typed by a type parameter T with one bound B has B's members (JLS 4.4, 4.9), so a parameter or local typed T is read as B.
        // Not a field's row: code outside the generic class reads it through a parameterized type (Base<Sub>), and Sub may override B's method.
        for (&at, &(_, of)) in &fields {
            if let Some((param, &to)) = bound_at(of, (at, at)).and_then(|param| Some((param, bounds.get(&param)?))).filter(|(_, to)| !shadowed(to, at)) {
                field_bounds.insert(at, (of, to, param));
            }
        }
        for (&at, of) in typed_at.iter_mut() {
            if let Some(&to) = bound_at(of, (at, at)).and_then(|name_at| bounds.get(&name_at)).filter(|to| !shadowed(to, at)) {
                *of = to;
            }
        }
        typed_at.retain(|&at, &mut of| !shadowed(of, at));
        // The same goes for types written on properties. The row stays and only the type is removed. The row must exist so walks stop at that name.
        fields.values_mut().filter(|(node, of)| shadowed(of, node.start_byte())).for_each(|field| field.1 = "");
        // The same goes for the type a property with a function type returns. That row records only the returned type, so the whole row is dropped.
        call_fields.retain(|_, (node, of)| !shadowed(of, node.start_byte()));
        // Ancestor names are looked up where bound at the end of the type's body. Type parameters declared on the type are visible there.
        bases.retain(|&(class, of, ..)| !shadowed(of, class.1 - 1));
        // The same goes for the type names of values created on the spot and values cast to a type (T{}.m(), x.(T).m()). Looked up where bound at the end of that expression.
        starts.retain(|&(_, end), start| !matches!(*start, Base::New(of, _) | Base::Type(of) if shadowed(of, end - 1)));
    }
    // A chain starting with the parameter that receives this is a chain starting with this. The place of this is that parameter's place.
    let as_this = |start: Option<Base<'a>>| match start {
        Some(Base::Name(name, at)) => match bound_at(name, (at, at + name.len())) {
            Some(name_at) if this_names.contains(&name_at) => Some(Base::This(name_at)),
            _ => start,
        },
        _ => start,
    };
    // The type a function returns. A written return type comes first. If none is written and the body has a single return, the type of that value.
    // A return belongs to the innermost function enclosing it. Functions that return a type parameter are left out, since the type differs at each call.
    let functions = Nest::new(function_parent.keys().copied().collect());
    // Resolves what a local variable assignment (`valued_at` / `constructed_at`) yields when returned: either a concrete type name (`of`) or a producing call span (`call`).
    let var_return = |name_at: usize| -> (Option<&str>, Option<Span>) {
        if let Some(&of) = typed_at.get(&name_at) {
            return (Some(of), None);
        }
        if let Some(&of) = constructed_at.get(&name_at) {
            return (Some(of), None);
        }
        if let Some(&(val, false)) = valued_at.get(&name_at) {
            if matches!(as_this(starts.get(&val).copied()), Some(Base::This(_))) {
                return (Some("@this"), None);
            }
            return (None, Some(val));
        }
        (None, None)
    };
    let mut counted: HashMap<Span, (usize, Option<&str>, Option<Span>, Vec<Span>)> = HashMap::new();
    for (&at, &(made, name, call)) in &returned {
        let Some(index) = functions.around(at) else { continue };
        let (of, call, extra_calls) = if let Some(of) = made {
            (Some(of), None, Vec::new())
        } else if let Some((name, at)) = name {
            if let Some(name_at) = bound_at(name, (at, at + name.len())) {
                let scope = scope_of.get(&name_at).copied().flatten();
                let all_at = multi_bound.get(&(scope, name)).map(Vec::as_slice).unwrap_or(&[]);
                if let Some(&of) = typed_at.get(&name_at) {
                    (Some(of), None, Vec::new())
                } else if all_at.is_empty() {
                    let (of, c) = var_return(name_at);
                    (of, c, Vec::new())
                } else {
                    // Several assignments to the same local name in this scope (e.g. `if ...: obj = self else: obj = self._clone()`).
                    // Accept only when every assignment gives the same known type, or a mix of `@this` and producing calls that all propagate `@this`.
                    let mut ofs: HashSet<&str> = HashSet::new();
                    let mut calls_v: Vec<Span> = Vec::new();
                    let mut unknown = false;
                    for &pos in all_at {
                        match var_return(pos) {
                            (Some(of), _) => drop(ofs.insert(of)),
                            (None, Some(c)) => calls_v.push(c),
                            (None, None) => unknown = true,
                        }
                    }
                    if !unknown && calls_v.is_empty() && ofs.len() == 1 {
                        (ofs.into_iter().next(), None, Vec::new())
                    } else if !unknown && ofs.len() <= 1 && !calls_v.is_empty() {
                        (ofs.into_iter().next(), None, calls_v)
                    } else {
                        (None, None, Vec::new())
                    }
                }
            } else {
                (None, None, Vec::new())
            }
        } else if let Some(call) = call {
            if matches!(as_this(starts.get(&call).copied()), Some(Base::This(_))) {
                (Some("@this"), None, Vec::new())
            } else {
                (None, Some(call), Vec::new())
            }
        } else {
            (None, None, Vec::new())
        };
        let known = counted.entry(functions.spans[index]).or_insert((0, None, None, Vec::new()));
        *known = (known.0 + 1, of, call, extra_calls);
    }
    let mut gives = written_returns;
    for (function, name) in returns_imported {
        let word = name.utf8_text(text).unwrap_or("");
        let brought = imports.iter().any(|import| import.module == word && import.name.is_none() && import.alias.as_deref().is_none_or(|alias| alias == word));
        if !brought || bound_at(word, span(name)).is_some() {
            gives.remove(&function);
        }
    }
    // Function whose body returns the value of a single other call (or a local variable assigned across branches that must all agree on one return type).
    let mut passes: Vec<(Span, Option<&str>, Vec<Span>)> = Vec::new();
    for (function, (count, of, call, extra_calls)) in counted {
        if count != 1 || returns_written.contains(&function) {
            continue;
        }
        match (of, call, extra_calls.is_empty()) {
            (Some(of), None, true) => drop(gives.entry(function).or_insert(of)),
            (None, Some(call), true) => passes.push((function, None, vec![call])),
            (of, None, false) => passes.push((function, of, extra_calls)),
            _ => {}
        }
    }
    // CRTP fluent self-return (Java): in `class C<..., U extends C<...>>`, an instance method returning `U` returns the receiver's concrete type (`@this`),
    // preserving subclass types (`Bootstrap`, `TestSubscriber`) across chained calls.
    for (function, of) in &mut gives {
        if let Some(holder) = owner(*function) {
            let class_name = definitions[holder].name;
            if let Some(scopes) = generics.get(*of) {
                let is_crtp = scopes.iter().any(|&scope| {
                    scope == definitions[holder].whole
                        && first_bounds.get(&(*of, scope)).and_then(|node| node.utf8_text(text).ok()).is_some_and(|bound| {
                            bound.split('<').next().unwrap_or(bound).trim() == class_name
                        })
                });
                if is_crtp && first_at.get(function).is_some_and(|&idx| symbols[idx].binding == Some(Binding::Member)) {
                    *of = "@this";
                }
            }
        }
    }
    // The position of type parameter `name` among those the node at `scope` declares.
    let position_in = |scope: Span, name: &str| {
        let mut names = generic_order.get(&scope)?.clone();
        names.sort_unstable();
        names.dedup();
        names.iter().position(|&(_, known)| known == name)
    };
    // A member returning a type parameter of its class (`get(): T` in `class Store<T>`) returns that parameter's position, which subclasses fill (`Role::ExtendsArg`).
    let filled = roles.contains(&Role::ExtendsArg);
    if filled {
        for (function, of) in &mut gives {
            let Some(scopes) = generics.get(*of) else { continue };
            let Some(&definition) = first_at.get(function).or_else(|| first_at.get(function_parent.get(function)?)) else { continue };
            let Some(class) = owner(definitions[definition].whole).filter(|_| symbols[definition].binding == Some(Binding::Member)) else { continue };
            let whole = definitions[class].whole;
            // The class's own parameter: the method or a function around it does not declare one of that name.
            let innermost = scopes.iter().filter(|&&(start, end)| start <= function.0 && function.1 <= end).min_by_key(|&&(start, end)| end - start);
            if let Some(&position) = innermost.filter(|&&scope| scope == whole).and_then(|_| position_in(whole, of)).as_ref().filter(|&&position| position < FILLED.len()) {
                *of = FILLED[position];
            }
        }
    }
    // A function returning its own type parameter (`Symbol::passes` 2, 3) returns the parameter's default type or bound when the caller writes no type argument and no parameter's type names it, so that no argument sets it.
    let mut chosen: HashMap<Span, u8> = HashMap::new();
    for (function, of) in gives.iter_mut().filter(|_| roles.contains(&Role::Spare)) {
        let Some(position) = generics.get(*of).filter(|scopes| scopes.contains(function)).and_then(|_| position_in(*function, of)) else { continue };
        chosen.insert(*function, if position == 0 { 2 } else { 3 });
        let spare = generic_order[function].iter().find(|(_, name)| name == of).and_then(|(at, _)| spares.get(at));
        let list = tree.root_node().descendant_for_byte_range(function.0, function.1).and_then(|node| node.child_by_field_name("parameters")).and_then(|list| list.utf8_text(text).ok());
        if let (Some(&spare), Some(list)) = (spare, list) {
            if !list.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).any(|word| word == *of) {
                *of = spare;
            }
        }
    }
    gives.retain(|function, of| !generics.get(of).is_some_and(|scopes| scopes.iter().any(|&(start, end)| start <= function.0 && function.1 <= end)));
    // In languages that mark names binding types, return types are filtered by the same rule. T in func f[T any]() T is a different type at each call.
    if !type_names.is_empty() || !vessels.is_empty() {
        gives.retain(|function, of| !shadowed(of, function.0));
    }
    // A definition node is a function node or a node holding a function as its value (variable, property).
    let by_parent: HashMap<Span, &str> = gives.iter().filter_map(|(function, of)| Some((*function_parent.get(function)?, *of))).collect();
    // Returning this means the class only for instance members. this in a static member is the class itself, so linking to instance members would be wrong.
    // `@this` from `-> Self` / `self: _T -> _T` applies only to class methods (not top-level functions).
    // Calling a variable holding a non-function value goes through the type written on that variable. If it is a function type alias, go to the type that alias returns (@extends in rules).
    let returns: Vec<Option<String>> = definitions
        .iter()
        .zip(&symbols)
        .map(|(d, symbol)| match gives.get(&d.whole).or_else(|| by_parent.get(&d.whole)).or_else(|| typed_at.get(&d.name_at).filter(|_| d.kind == "variable")).copied() {
            Some("@this") if symbol.container.is_none() => None,
            Some(of) if of == receiver_type => {
                symbol.container.clone().filter(|_| matches!(symbol.binding, Some(Binding::Member | Binding::Shared)) || (receiver_type == "Self" && symbol.binding == Some(Binding::Static)))
            }
            of => of.map(str::to_string),
        })
        .collect();
    // If overloads return different types, the arguments decide which one. Not followed, except for Python `@overload` sets where every `@overload` stub
    // names a non-builtin type (`query.rs` then verifies all types resolve to in-repo classes and drops calls reaching conflicting containers).
    // Overloads with return types not readable as one name (`T[]`) are not compared. The rules read `T | null` as T.
    const PY_BUILTIN_RET: &[&str] = &["Any", "object", "str", "int", "float", "bool", "bytes", "list", "dict", "set", "tuple", "type", "Callable", "Iterator", "Iterable", "Sequence", "Mapping", "Union"];
    let mut kinds: HashMap<(Option<&str>, &str, Option<Binding>), (usize, HashSet<&str>, usize, usize, bool)> = HashMap::new();
    for ((d, symbol), of) in definitions.iter().zip(&symbols).zip(&returns) {
        let known = kinds.entry((symbol.container.as_deref(), &symbol.name, symbol.binding)).or_default();
        known.0 += 1;
        known.1.extend(of.as_deref());
        if overload_stubs.contains(&d.whole) {
            known.2 += 1;
            if let Some(ret) = of.as_deref() {
                known.3 += 1;
                let tail = ret.rsplit('.').next().unwrap_or(ret);
                if PY_BUILTIN_RET.contains(&tail) {
                    known.4 = true;
                }
            }
        }
    }
    let shape: Vec<(bool, bool, bool)> = symbols
        .iter()
        .map(|symbol| {
            let &(count, ref of, ov_count, ov_typed, ov_builtin) = &kinds[&(symbol.container.as_deref(), symbol.name.as_str(), symbol.binding)];
            let py_multi = ov_count >= 2 && ov_typed == ov_count && !ov_builtin;
            (of.len() == 1, count > 1, py_multi)
        })
        .collect();
    // A method with written parameter types (Java) keeps its own: the query picks one overload by argument count and follows only that one's type (`through_type` in query.rs).
    for ((symbol, of), &(single, _, py_multi)) in symbols.iter_mut().zip(returns).zip(&shape) {
        symbol.returns = of.filter(|_| single || py_multi || symbol.params.is_some());
    }
    // Functions returning their first argument's type. Overloads are left out, since which one is called is unknown.
    // So is one whose return type is also written on a parameter (`Role::Passes`): the walk tells whether that name is a type variable.
    let passing_parent: HashSet<Span> = passing.iter().filter_map(|function| function_parent.get(function).copied()).collect();
    let instancing_parent: HashSet<Span> = instancing.iter().filter_map(|function| function_parent.get(function).copied()).collect();
    for ((symbol, d), &(_, overloaded, _)) in symbols.iter_mut().zip(&definitions).zip(&shape) {
        symbol.passes = u8::from(!overloaded && (passing.contains(&d.whole) || passing_parent.contains(&d.whole)));
        if !overloaded && (instancing.contains(&d.whole) || instancing_parent.contains(&d.whole)) {
            // What it returns is not the type written, but an instance of the class the first argument names.
            (symbol.passes, symbol.returns) = (5, None);
        }
    }
    // Of overloads, every one must return a type parameter of its own.
    if !chosen.is_empty() {
        let chosen_parent: HashMap<Span, u8> = chosen.iter().filter_map(|(function, &how)| Some((*function_parent.get(function)?, how))).collect();
        let how: Vec<u8> = definitions.iter().map(|d| chosen.get(&d.whole).or_else(|| chosen_parent.get(&d.whole)).copied().unwrap_or(0)).collect();
        let mut agreed: HashMap<(Option<&str>, &str), (u8, u8)> = HashMap::new();
        for (index, d) in definitions.iter().enumerate() {
            let known = agreed.entry((owner(d.whole).map(|holder| definitions[holder].name), d.name)).or_insert((how[index], how[index]));
            *known = (known.0.min(how[index]), known.1.max(how[index]));
        }
        for (index, d) in definitions.iter().enumerate().filter(|&(index, _)| how[index] != 0) {
            let (least, most) = agreed[&(owner(d.whole).map(|holder| definitions[holder].name), d.name)];
            if least != 0 && symbols[index].passes == 0 {
                symbols[index].passes = most;
            }
        }
        // Of overloads that differ, a call giving the fewest arguments any of them needs means one that needs no more. If those return the same type, such a call returns it.
        let mut sets: HashMap<(Option<&str>, &str), Vec<usize>> = HashMap::new();
        for (index, d) in definitions.iter().enumerate() {
            sets.entry((owner(d.whole).map(|holder| definitions[holder].name), d.name)).or_default().push(index);
        }
        for set in sets.into_values().filter(|set| set.iter().any(|&index| how[index] != 0)) {
            if set.iter().any(|&index| symbols[index].returns.is_some()) {
                continue;
            }
            let needs: Vec<(usize, usize)> =
                set.iter().filter_map(|&index| overloads.get(&definitions[index].whole).map(|(list, count)| (index, count.saturating_sub(skip_in.get(list).copied().unwrap_or(0))))).collect();
            let Some(fewest) = needs.iter().map(|&(_, need)| need).min().filter(|_| set.len() <= needs.len() + 1) else { continue };
            let mut open = needs.iter().filter(|&&(_, need)| need == fewest).map(|&(index, _)| gives.get(&definitions[index].whole).copied().filter(|_| how[index] == 2));
            let Some(of) = open.next().flatten().filter(|of| open.all(|other| other == Some(*of))) else { continue };
            for index in set {
                (symbols[index].passes, symbols[index].returns, symbols[index].arity) = (4, Some(of.to_string()), Some(-(fewest as i64) - 1));
            }
        }
    }

    // Written types are recorded under the holder's name. A property's holder is the holder of the first member node met going up from the property node.
    // Static properties are not instance properties, so they are left out.
    let mut base_of: HashMap<usize, &str> = HashMap::new();
    let mut typed: Vec<Typed> = Vec::new();
    let mut write = |holder: &str, name: &str, of: &str, rank: u32| typed.push(Typed { holder: holder.to_string(), name: name.to_string(), of: of.to_string(), rank });
    // Properties of objects functions returned: (function definition, property name) -> (where the name held in that property is bound, position of that name in the object).
    // If each return holds something different, none is picked. Functions with written return types are left out; members of their returned values are members of that type.
    let mut hands: HashMap<(usize, &str), Option<(usize, usize)>> = HashMap::new();
    // Properties whose own value is not a definition: position of the property's name -> the value.
    let mut hand_values: HashMap<usize, Span> = HashMap::new();
    for &(inside, key, at, own, value) in &handed_over {
        let function = functions.around(inside).map(|index| functions.spans[index]).filter(|function| !returns_written.contains(function));
        let made = function.and_then(|function| first_at.get(&function).or_else(|| first_at.get(function_parent.get(&function)?)));
        let Some(&made) = made else { continue };
        // A property with its own value is a definition when that value is a function, and otherwise followed as that value. A property holding something unknown is recorded so that nothing is picked.
        // A value spread after it may overwrite this property.
        let covered = spread_in.get(&inside).is_some_and(|spreads| spreads.iter().any(|&spread| spread > at.0));
        if let Some(value) = value.filter(|_| !symbol_at.contains_key(&at.0)) {
            hand_values.insert(at.0, value);
        }
        match if own { Some(at.0).filter(|at| symbol_at.contains_key(at) || hand_values.contains_key(at)) } else { bound_at(key, at) }.filter(|_| !covered) {
            Some(name_at) => drop(hands.entry((made, key)).and_modify(|known| *known = known.filter(|&(known, _)| known == name_at)).or_insert(Some((name_at, at.0)))),
            None => drop(hands.insert((made, key), None)),
        }
    }
    let mut ranks: HashMap<usize, u32> = HashMap::new();
    // Per class definition index, the ancestor names it writes in order.
    let mut bases_of: HashMap<usize, Vec<&str>> = HashMap::new();
    // In languages that name the superclass separately (Java), super is the superclass. It never goes to an interface.
    let classed = roles.contains(&Role::ExtendsClass);
    let ordered_bases = roles.contains(&Role::ExtendsOrdered);
    // Types that name ancestors.
    let mut based: HashSet<usize> = HashSet::new();
    for (class, of, ordered, fixed) in bases {
        if let Some(&holder) = first_at.get(&class) {
            based.insert(holder);
            if !of.is_empty() {
                bases_of.entry(holder).or_default().push(of);
            }
            if !classed || fixed == SUPERCLASS {
                base_of.entry(holder).or_insert(of);
            }
            let rank = ranks.entry(holder).or_default();
            *rank += u32::from(ordered);
            write(definitions[holder].name, "", of, if fixed != 0 { fixed } else { *rank });
        }
    }
    // Type arguments a class passes to the class it extends (`Role::ExtendsArg`): (class, '<k>', the argument's type, or '<j>' for the class's own parameter j).
    for &(list, arg, class_itself) in &extends_args {
        let Some(class) = std::iter::successors(list.parent(), |node| node.parent()).find_map(|node| first_at.get(&span(node)).copied()) else { continue };
        let mut cursor = list.walk();
        let inside = |child: &Node| child.start_byte() <= arg.start_byte() && arg.end_byte() <= child.end_byte();
        let (Some(position), Ok(name)) = (list.named_children(&mut cursor).filter(|child| !child.is_extra()).position(|child| inside(&child)), arg.utf8_text(text)) else { continue };
        let whole = definitions[class].whole;
        let own = generics.get(name).filter(|scopes| scopes.contains(&whole) && !class_itself).and_then(|_| position_in(whole, name));
        write(definitions[class].name, &format!("<{position}>"), &own.map_or_else(|| if class_itself { format!("^{name}") } else { name.to_string() }, |own| format!("<{own}>")), 0);
    }
    // The alternatives a type alias is (`Role::ExtendsEither`), one row each. A list with an alternative not read gives none.
    for &list in &either_lists {
        let Some(alias) = std::iter::successors(list.parent(), |node| node.parent()).find_map(|node| first_at.get(&span(node)).copied()) else { continue };
        let (mut names, mut lists, mut whole) = (Vec::new(), vec![list], true);
        while let Some(node) = lists.pop() {
            let mut cursor = node.walk();
            for child in node.named_children(&mut cursor).filter(|child| !child.is_extra()) {
                match either_named.get(&span(child)) {
                    _ if child.kind_id() == list.kind_id() => lists.push(child),
                    Some(&name) => names.push(name),
                    None => whole &= either_none.contains(&span(child)),
                }
            }
        }
        for name in names.into_iter().filter(|_| whole) {
            write(definitions[alias].name, "", name, EITHER);
        }
    }
    for (around, name, path) in &nested_rows {
        write(around, name, path, 0);
    }
    for &(holder, name, from) in &named_members {
        match from {
            true => write(definitions[holder].name, "", name, 0),
            false => write(definitions[holder].name, &format!(":{name}"), &format!(".{name}"), 0),
        }
    }
    // Local class/interface definitions that share their name with another class/interface in this file (rejected by APART at query time).
    // Resolving direct calls on such local classes by climbing single-base local chains within the file restores visibility without changing schema.
    let mut type_name_counts: HashMap<&str, usize> = HashMap::new();
    for d in &definitions {
        if matches!(d.kind, "class" | "interface" | "record" | "annotation") {
            *type_name_counts.entry(d.name).or_default() += 1;
        }
    }
    let duplicate_local: HashSet<usize> = definitions
        .iter()
        .enumerate()
        .filter(|&(idx, d)| {
            matches!(d.kind, "class" | "interface" | "record" | "annotation")
                && !matches!(symbols[idx].binding, Some(Binding::Module | Binding::Type))
                && type_name_counts.get(d.name).copied().unwrap_or(0) > 1
        })
        .map(|(idx, _)| idx)
        .collect();
    for (alias, at, of) in alias_params {
        if let Some(&holder) = first_at.get(&alias) {
            write(definitions[holder].name, &at.to_string(), of, 0);
        }
    }
    // Types written on top-level variables, and the called names whose values top-level variables hold (`MADE`).
    for d in definitions.iter().filter(|d| scope_of.get(&d.name_at) == Some(&None)) {
        if let Some(of) = typed_at.get(&d.name_at) {
            write("", d.name, of, 0);
        } else if let Some(of) = made_at.get(&d.name_at) {
            write("", d.name, of, MADE);
        }
    }
    // Properties whose type could not be read: (holder, name) -> name position. this.x.f() in the same class finds the value held in x.
    // Properties whose type was read follow the written type. If the same name appears twice, the first decides.
    let mut field_at: HashMap<(usize, &str), Option<usize>> = HashMap::new();
    // Every place that writes a property, in source order.
    let mut field_places: HashMap<(usize, &str), Vec<usize>> = HashMap::new();
    // Looked at in source order. If a class has two properties of the same name, the first is used. Following hash table order would change the answer at every index.
    // A property itself is written by name, array elements as the name followed by [], and the value of calling a function-typed property as the name followed by ().
    let mut found: Vec<_> = fields
        .into_values()
        .map(|(node, of)| (node, of, ""))
        .chain(element_fields.into_values().map(|(node, of)| (node, of, "[]")))
        .chain(call_fields.into_values().map(|(node, of)| (node, of, "()")))
        .collect();
    found.sort_by_key(|&(node, _, part)| (node.start_byte(), part));
    let held = |node: Node| {
        let mut at = node;
        loop {
            let parent = at.parent()?;
            if members.contains(&span(parent)) || field_lists.contains(&span(parent)) {
                break parent.parent().and_then(|holder| first_at.get(&span(holder))).filter(|_| !statics.contains(&span(at)));
            }
            at = parent;
        }
    };
    // Properties with written types. Types read from held values are not used for such properties.
    let declared: HashSet<(usize, &str)> = found
        .iter()
        .filter(|(node, of, part)| part.is_empty() && !of.is_empty() && !guessed.contains(&node.start_byte()))
        .filter_map(|&(node, ..)| Some((*held(node)?, node.utf8_text(text).ok()?)))
        .collect();
    // A static property (`Role::Static`) is the class's, not its instances': its row is written with the name after ':' (`C.p.f()`, STATIC_CLASS in query.rs), and this.p in the class does not read it.
    let held_static = |node: Node| {
        let mut at = node;
        loop {
            let parent = at.parent()?;
            if members.contains(&span(parent)) {
                break parent.parent().and_then(|holder| first_at.get(&span(holder))).filter(|_| statics.contains(&span(at)));
            }
            at = parent;
        }
    };
    let mut answers: BTreeMap<(usize, &str), BTreeSet<&str>> = BTreeMap::new();
    for (node, step, of) in answering {
        if let Some(&holder) = held(node) {
            answers.entry((holder, step)).or_default().insert(of);
        }
    }
    for ((holder, step), of) in answers {
        let (name, Some(only)) = (definitions[holder].name, of.first().filter(|_| of.len() == 1)) else { continue };
        write(name, step, only, 0);
        if step == "*" {
            write(name, "", &format!("{name}/*"), UNKNOWN);
        }
    }
    for (node, of, part) in found {
        match (held(node), node.utf8_text(text), part) {
            (Some(&holder), Ok(name), "") if guessed.contains(&node.start_byte()) && declared.contains(&(holder, name)) => {}
            (Some(&holder), Ok(name), "") => {
                write(definitions[holder].name, name, of, 0);
                field_at.entry((holder, name)).or_insert(of.is_empty().then_some(node.start_byte()));
                field_places.entry((holder, name)).or_default().push(node.start_byte());
            }
            (Some(&holder), Ok(name), part) => write(definitions[holder].name, &format!("{name}{part}"), of, 0),
            (None, Ok(name), part) if !guessed.contains(&node.start_byte()) => {
                if let Some(&holder) = held_static(node) {
                    write(definitions[holder].name, &format!(":{name}{part}"), of, 0);
                }
            }
            _ => {}
        }
    }
    typed.sort();
    typed.dedup();
    // Written types of fields: (holder, name) → the type node. The first declaration of a name wins, as in `field_at`.
    let mut field_types: HashMap<(usize, &str), Node> = HashMap::new();
    for &(name, of) in &declared_fields {
        if let (Some(&holder), Ok(name)) = (held(name), name.utf8_text(text)) {
            field_types.entry((holder, name)).or_insert(of);
        }
    }

    // The class name when this is an instance.
    let instance = |at: usize| this_holder(at).filter(|&(_, direct)| !direct).map(|(holder, _)| holder);
    // The name of a top-level class whose static members subclasses also have (`Role::StaticInherited`). A call on it that the class does not answer is recorded with that name
    // as its receiver, like an imported class, and the walk looks in the ancestors' static members (`STATIC_CLASS` in query.rs).
    let climbs = |holder: usize| {
        let d = &definitions[holder];
        Some(d.name.to_string()).filter(|_| static_inherited.contains(&d.whole) && scope_of.get(&d.name_at) == Some(&None))
    };
    // Goes from the node with the value to the position of the name of the call that produced it. await and parentheses are skipped.
    let source = |mut at: Span| loop {
        if let Some(&name) = call_name.get(&at) {
            break Some(name);
        }
        at = *same.get(&at)?;
    };
    // Goes down from the node with the value to the start of the chain: (start, position of the name of the call that produced the start if it is a value a function returned, properties passed through).
    // Properties passed through are listed nearest the start first; elements are None. await, parentheses and ! are skipped.
    // `element` says whether this reads an element of the value. Then calls that return an array as is (xs.slice()) are skipped too.
    let chain = |mut at: Option<Span>, mut element: bool| {
        let mut steps: Vec<Option<&str>> = Vec::new();
        let (mut start, mut held) = (None, None);
        while let Some(here) = at {
            if let Some(&base) = starts.get(&here) {
                start = Some(base);
                break;
            }
            if let Some(&inner) = same.get(&here).or_else(|| keeps.get(&here).filter(|_| element)) {
                at = Some(inner);
                continue;
            }
            if let Some(&name) = call_name.get(&here) {
                // If the name called by a call the rules mark with a call step is not a definition (a parameter, a variable), the value is the one through the call step from that name.
                // Such calls are not kept, so they cannot be followed as producing calls. Calls of definitions follow those definitions' return types.
                let stepped = matches!(hops.get(&here), Some((_, Some(CALLED))));
                match lexical_at.get(&name).filter(|word| stepped && bound_at(word, (name, name + word.len())).is_some_and(|name_at| !symbol_at.contains_key(&name_at))) {
                    Some(word) => {
                        steps.push(Some(CALLED));
                        start = Some(Base::Name(word, name));
                    }
                    None => held = Some(name),
                }
                break;
            }
            at = hops.get(&here).map(|&(of, key)| {
                steps.push(key);
                element = key.is_none();
                of
            });
        }
        steps.reverse();
        (start, held, steps)
    };
    // If a name holds a value, it is read as that value's chain instead. x in const x = a.b is a.b, and b in const { b } = a is a.b too.
    // x in for (const x of xs) is an element of xs. The same goes when a property written in the same class holds a value (x in this.x). Ancestors' properties are looked up at query time.
    // If the value is not a chain (a computed value, an object, a function), there is no start and it ends unread.
    // ponytail: followed at most eight times, to stop on names holding each other (let a = b, b = a). Longer chains are not read.
    // `called` is the name called through this chain. Absent when reading a chain that is not a call's object.
    let settle = |mut start: Option<Base<'a>>, mut held: Option<usize>, mut steps: Vec<Option<&'a str>>, called: Option<&str>| {
        for _ in 0..8 {
            start = as_this(start);
            // If it is a property of an object a function in the same file returned, read it as the name held in that object. a in const { a } = make() is the a make put in with return { a }.
            if let (None, Some(call), Some(&Some(property))) = (start, held, steps.first()) {
                let made = lexical_at.get(&call).and_then(|name| bound_at(name, (call, call + name.len())));
                // A property that is itself a definition (k() {}, k: () => {}) is not a name there. Only properties filled with a name or another value are read through.
                let Some(&Some((name_at, word))) = made.and_then(|name_at| hands.get(&(*symbol_at.get(&name_at)?, property))) else { break };
                if let Some(&value) = hand_values.get(&name_at) {
                    let (inner_start, inner_held, mut inner) = chain(Some(value), steps.get(1) == Some(&None));
                    inner.extend_from_slice(&steps[1..]);
                    (start, held, steps) = (inner_start, inner_held, inner);
                    continue;
                }
                if name_at == word {
                    break;
                }
                (start, held) = (Some(Base::Name(property, word)), None);
                steps.remove(0);
                continue;
            }
            let (mut value, hop, mut key, element, skip) = match start {
                Some(Base::Name(name, at)) => {
                    let Some(name_at) = bound_at(name, (at, at + name.len())) else { break };
                    // Names with written types, elements of names written as arrays, and members called directly on such names are not followed further.
                    let settled = typed_at.contains_key(&name_at)
                        || contextual.contains_key(&name_at)
                        || (steps.first() == Some(&None) && element_at.contains_key(&name_at))
                        || (steps.is_empty() && symbol_at.get(&name_at).is_some_and(|&holder| called.is_some_and(|called| member.contains_key(&(holder, true, called)))));
                    match (settled, valued_at.get(&name_at), split_at.get(&name_at)) {
                        (false, Some(&(value, element)), _) => (value, None, entered_at.get(&name_at).copied(), element, 0),
                        (false, None, Some(&(hop, property, From::Value(value)))) => (value, hop, Some(property), false, 0),
                        _ => break,
                    }
                }
                Some(Base::This(at)) => {
                    let Some(&Some(property)) = steps.first() else { break };
                    let Some(&(value, element)) = instance(at).and_then(|holder| valued_at.get(&(*field_at.get(&(holder, property))?)?)) else { break };
                    (value, None, None, element, 1)
                }
                _ => break,
            };
            // One of several values written in a row is that value itself.
            if let (Some(list), None) = (value_lists.get(&value), hop) {
                let mut walker = list.walk();
                let one = list.named_children(&mut walker).find(|one| key.is_some() && tuple_nth(*one) == key && !one.is_extra());
                let Some(one) = one else { break };
                (value, key) = (span(one), None);
            }
            // An element taken through `EACH` (Rust's `for x in xs.iter()`) skips calls that return the container as is, like an element read with `[]`.
            let (inner_start, inner_held, mut inner) = chain(Some(value), element || key == Some(EACH) || (hop.is_none() && key.is_none() && steps.get(skip) == Some(&None)));
            inner.extend(element.then_some(None));
            inner.extend(hop.map(Some));
            inner.extend(key.map(Some));
            inner.extend_from_slice(&steps[skip..]);
            (start, held, steps) = (inner_start, inner_held, inner);
        }
        (as_this(start), held, steps)
    };
    // So that other files can follow too: if the type of a name held in a property of an object a function returned is known, record the function name as the holder and record that the function returns the type of its own name.
    // The holder name is looked up in the same place as type names. If the file has another definition of the same name (an interface, an overload, a function inside another function), the holder cannot be told and nothing is recorded.
    // Methods are neither counted nor recorded. Every class has the same names, and the holder is that class.
    let mut same_name: HashMap<&str, usize> = HashMap::new();
    for d in definitions.iter().filter(|d| held_by(d.whole, d.above).is_none()) {
        *same_name.entry(d.name).or_default() += 1;
    }
    let mut named: HashSet<usize> = HashSet::new();
    let mut giving: Vec<usize> = Vec::new();
    // Fields holding an instance of a class given to their class (`Role::FieldInstance`): (class, field) -> the class's type parameter.
    let mut given_fields: HashMap<(usize, &str), &str> = HashMap::new();
    for &(field, of) in &instance_fields {
        let (Some(&holder), Ok(name)) = (held(field), field.utf8_text(text)) else { continue };
        let whole = definitions[holder].whole;
        if let Some(position) = generics.get(of).filter(|scopes| scopes.contains(&whole)).and_then(|_| position_in(whole, of)) {
            typed.push(Typed { holder: definitions[holder].name.to_string(), name: name.to_string(), of: format!("^<{position}>"), rank: 0 });
            given_fields.insert((holder, name), of);
        }
    }
    // `^` when `field` of what `new C(first, ..)` (`creation`) makes inside function `made` is an instance of the class the first argument of a call of `made` names: the field is C's given class, which C's constructor takes first
    // (`constructor(made: S)`), and `first` is the function's own first parameter, typed by its own type parameter. shortcut: C is a class of this file, when factories away from their class matter write it as a path.
    let given = |made: usize, creation: Span, field: &str| -> Option<&str> {
        let creation = tree.root_node().descendant_for_byte_range(creation.0, creation.1)?;
        let class = creation.child_by_field_name("constructor")?;
        let &holder = symbol_at.get(&bound_at(class.utf8_text(text).ok()?, span(class))?)?;
        given_fields.get(&(holder, field)).filter(|&of| made_firsts.get(&definitions[holder].whole) == Some(of))?;
        let first = creation.child_by_field_name("arguments")?.named_child(0)?;
        let function = std::iter::successors(creation.parent(), |node| node.parent()).find(|node| node.child_by_field_name("parameters").is_some())?;
        let parameter = function.child_by_field_name("parameters")?.named_child(0)?;
        let of = parameter.child_by_field_name("type")?.named_child(0)?.utf8_text(text).ok()?;
        let whole = span(function);
        let own = first_at.get(&whole).or_else(|| first_at.get(function_parent.get(&whole)?)) == Some(&made) && generics.get(of).is_some_and(|scopes| scopes.contains(&whole));
        (own && bound_at(first.utf8_text(text).ok()?, span(first)) == Some(parameter.start_byte())).then_some("^")
    };
    for (&(made, key), found) in &hands {
        let (d, Some((name_at, word))) = (&definitions[made], *found) else { continue };
        if held_by(d.whole, d.above).is_some() || same_name.get(d.name) != Some(&1) || symbols[made].returns.is_some() {
            continue;
        }
        // A property that is itself a definition is not a name to follow types through. It is a member of the returned object, unless the function is held in a variable with a written type, which comes first.
        let value = hand_values.get(&name_at);
        if name_at == word && value.is_none() {
            if let Some(&own) = symbol_at.get(&name_at).filter(|&&own| symbols[own].container.as_deref() == Some(d.name) && !typed_at.contains_key(&d.name_at)) {
                symbols[own].binding = Some(Binding::Member);
                named.insert(made);
            }
            continue;
        }
        let (start, held, steps) = value.map_or((Some(Base::Name(key, word)), None, Vec::new()), |&value| chain(Some(value), false));
        let of = match settle(start, held, steps, None) {
            // A property of a name holding what the function made (`const c = new C(first); return { k: c.field }`).
            (Some(Base::Name(name, at)), None, steps) if steps.len() == 1 => {
                bound_at(name, (at, at + name.len())).and_then(|name_at| valued_at.get(&name_at)).filter(|(_, element)| !element).zip(steps[0]).and_then(|(&(value, _), field)| given(made, value, field))
            }
            (Some(Base::New(name, at)), None, steps) if steps.is_empty() => Some(name).filter(|_| bound_at(name, (at, at + name.len())).is_none_or(|name_at| symbol_at.contains_key(&name_at))),
            (Some(Base::Name(name, at)), None, steps) if steps.is_empty() => bound_at(name, (at, at + name.len())).and_then(|name_at| typed_at.get(&name_at).copied()),
            (Some(Base::Type(name)), None, steps) if steps.is_empty() => Some(name),
            _ => None,
        };
        if let Some(of) = of {
            typed.push(Typed { holder: d.name.to_string(), name: key.to_string(), of: of.to_string(), rank: 0 });
            named.insert(made);
            giving.extend((of == "^").then_some(made));
        }
    }
    for node in makes {
        let (Some(&holder), Ok(of)) = (held(node), node.utf8_text(text)) else { continue };
        if position_in(definitions[holder].whole, of) == Some(0) {
            typed.push(Typed { holder: definitions[holder].name.to_string(), name: INSTANCE.to_string(), of: "<0>".to_string(), rank: 0 });
            giving.push(holder);
        }
    }
    for (function, of) in making {
        let Some(&made) = first_at.get(&function).or_else(|| first_at.get(function_parent.get(&function)?)) else { continue };
        let d = &definitions[made];
        // Rows are found by name, so only the file's top level, where a name is one function. Not overloads, whose body's return type is not what a call gives.
        if scope_of.get(&d.name_at) == Some(&None) && !multi_bound.contains_key(&(None, d.name)) && generics.get(of).is_none_or(|scopes| !scopes.contains(&function)) {
            typed.push(Typed { holder: d.name.to_string(), name: INSTANCE.to_string(), of: of.to_string(), rank: 0 });
        }
    }
    for made in named {
        symbols[made].returns = Some(definitions[made].name.to_string());
    }
    for holder in giving {
        symbols[holder].passes = 6;
    }
    for (holder, _) in given_fields.into_keys() {
        symbols[holder].passes = 7;
    }
    typed.sort();
    typed.dedup();
    // Name position -> that call's index. A producing call may come after the call using its value (when used inside a function written earlier). Linked after everything is read.
    let mut call_index: HashMap<usize, usize> = HashMap::new();
    let mut called = Vec::new();
    let mut values: Vec<Option<usize>> = Vec::new();
    // Name position -> type of the first argument. What is created from a name bound again in an inner scope is an instance of something unknown.
    let arg_at: HashMap<usize, &str> = call_arg
        .iter()
        .filter_map(|(call, &(made, name))| {
            let of = match (made, name) {
                (Some(made), _) => Some(made).filter(|_| bound_at(made, (call.0, call.0)).is_none_or(|name_at| symbol_at.contains_key(&name_at))),
                (None, Some((name, at))) => typed_at.get(&bound_at(name, (at, at + name.len()))?).copied(),
                _ => None,
            };
            Some((*call_name.get(call)?, of?))
        })
        .collect();
    let args_at: HashMap<usize, &str> = args_written.iter().filter_map(|(call, &of)| Some((*call_name.get(call)?, of))).collect();
    // Calls linked through enclosing types (`Seek`) and through type names (`static_of`). (body, name) → methods written directly in that body; a definition with a parameter list is a method.
    let seeking = references.iter().any(|r| r.seek.is_some());
    let mut methods: HashMap<(Span, &str), Vec<usize>> = HashMap::new();
    for (index, d) in definitions.iter().enumerate().filter(|_| seeking || !type_sites.is_empty()) {
        if let (Some(_), Some((body, _))) = (d.arity, d.above) {
            methods.entry((body, d.name)).or_default().push(index);
        }
    }
    let bodies = Nest::new(if seeking || !inherits.is_empty() || !qualified.is_empty() || !fielded.is_empty() { body_of.keys().copied().collect() } else { Vec::new() });
    // Where an unbound name that starts a receiver (x.f(), x.y) is a field (Java, `Role::BaseField`). Some(Some(class)): the innermost enclosing class that declares it,
    // or that names ancestors (an inherited field). Some(None): the search stopped at a body whose fields are not read (anonymous class, enum constant body).
    // None: no enclosing class has it, so it is a type name or a static import.
    // ponytail: a name starting uppercase is a type by Java naming convention when the search would stop without a declared field (`T.f()` in a subclass or anonymous body).
    //   An inherited field named like a type is then read as a type and not linked through.
    // The bound B of field `name` of class `holder` when its written type T is, at position `here`, the same type parameter as at the field (code inside the generic class): there it has B's members.
    let bound_field = |holder: usize, name: &str, here: usize| -> Option<&str> {
        let (of, to, param) = field_bounds.get(&(*field_at.get(&(holder, name))?)?)?;
        (bound_at(of, (here, here)) == Some(*param)).then_some(*to)
    };
    let field_of = |at: usize, name: &str| -> Option<Option<usize>> {
        let typelike = name.starts_with(|c: char| c.is_ascii_uppercase());
        let mut body = bodies.around((at, at + name.len()));
        while let Some(index) = body {
            let span = bodies.spans[index];
            let Some(&holder) = body_of.get(&span).and_then(|holder| first_at.get(holder)) else {
                return if typelike { None } else { Some(None) };
            };
            if field_at.contains_key(&(holder, name)) {
                return Some(Some(holder));
            }
            if open.contains(&span) {
                return if typelike { None } else { Some(Some(holder)) };
            }
            body = bodies.parent[index];
        }
        None
    };
    // With a syntax error outside definitions' parameter lists, no call in this file is linked through enclosing types: the error may hide a method of that name.
    // An error inside a parameter list (tree-sitter-java cannot read `T @A... x`) makes that method accept any count.
    let clean = !tree.root_node().has_error() || !broken_outside(tree.root_node(), &definitions.iter().filter_map(|d| d.arity).collect::<HashSet<Span>>());
    // The overload gate (user decision: overloads are told apart by argument count). Looks up a name among the methods written in body and those type `holder` has without writing them.
    // None when there is no method of that name; otherwise Some of the one written method that fits the count, if exactly one does.
    // Methods a type has without writing them (Object's and Enum's, `Lang::implicit`) also count as methods of that name, and if one fits nothing is linked. A written 0-parameter method overrides an implicit 0-parameter one.
    let choose = |body: Span, holder: usize, name: &str, given: Option<usize>| -> Option<Option<usize>> {
        let written = methods.get(&(body, name)).map_or(&[][..], Vec::as_slice);
        let kind = definitions[holder].kind;
        let made: Vec<i64> = implicit
            .iter()
            .filter(|&&(of, called, arity)| (of.is_empty() || of == kind) && called == name && (arity != 0 || !written.iter().any(|&at| arities[at] == Some(0))))
            .map(|&(_, _, arity)| arity)
            .collect();
        if written.is_empty() && made.is_empty() {
            return None;
        }
        let mut fit = written.iter().copied().filter(|&at| fits(arities[at], given));
        let one = fit.next().filter(|_| fit.next().is_none());
        Some(one.filter(|_| !made.iter().any(|&arity| fits(Some(arity), given))))
    };
    // Looks up a name in one enclosing body (`choose`). A holder that is not a definition (anonymous class, enum constant body) or a type with members the engine does not read gives Some(None):
    // the name may be there, so the walk stops.
    let seek_in = |body: Span, name: &str, given: Option<usize>| -> Option<Option<usize>> {
        let holder = body_of.get(&body).and_then(|holder| first_at.get(holder)).copied().filter(|_| !open.contains(&body) && !hidden.contains(&body));
        let Some(holder) = holder else { return Some(None) };
        choose(body, holder, name, given)
    };
    // The type that a call looked up in the enclosing type's ancestors (`Inherits`) is recorded as a member of. Walks bodies from the innermost out. Stops at anonymous class and enum constant bodies, whose owner is not a definition.
    // - super.f() is the superclass of the directly enclosing class.
    // - A type that names ancestors is the answer; the query looks in that type and its ancestors (`inherited` in query.rs). So is a record, which has a compiler-made method per component.
    // - A bare call stops at a type without ancestors that declares or has (Object and Enum methods) a method of that name, which is the answer, else goes to the outer type. this.f() looks only at the directly enclosing type.
    // Not recorded in a file with a syntax error outside parameter lists (`clean`): an error that hides a method would read as absent and link to a same-named ancestor method.
    let methods_in: HashSet<(Span, &str)> = definitions.iter().filter(|d| d.kind == "method").filter_map(|d| Some((d.above?.0, d.name))).collect();
    // The second item is `Call::outer`: the levels Java looks in after the anonymous class body that gave T.
    let holder_of = |here: Span, name: &str, lexical: bool, to_super: bool| -> Option<(&str, Option<String>)> {
        let mut at = bodies.around(here);
        while let Some(index) = at {
            let body = bodies.spans[index];
            let owner = body_of.get(&body)?;
            // An anonymous class (new T() { }) has T as its superclass or interface. Stop when its body declares a method of that name; that method may override T's.
            // A name not found in T does not go to the outer type. Whether T and all its ancestors were read is known only at query time.
            let Some(&holder) = first_at.get(owner) else {
                let of = anonymous.get(owner).copied()?;
                // Anonymous class bodies further out that do not declare the name give their T, then the class around them ends the list. Any other body on the way: no list.
                let (mut outer, mut up) = (Vec::new(), bodies.parent[index].filter(|_| lexical && !to_super));
                let outer = loop {
                    let Some(owner) = up.and_then(|up| body_of.get(&bodies.spans[up])) else { break None };
                    match (first_at.get(owner), anonymous.get(owner)) {
                        (Some(&holder), _) if definitions[holder].kind != "annotation" => {
                            outer.push(definitions[holder].name);
                            break Some(outer.join(" "));
                        }
                        (None, Some(&of)) if up.is_some_and(|up| !methods_in.contains(&(bodies.spans[up], name))) => outer.push(of),
                        _ => break None,
                    }
                    up = up.and_then(|up| bodies.parent[up]);
                };
                return (to_super || !methods_in.contains(&(body, name))).then_some((of, outer));
            };
            let d = &definitions[holder];
            if to_super {
                return base_of.get(&holder).map(|&of| (of, None));
            }
            // A type with methods the engine does not read (a record's accessors) is the answer: the query links only what it declares.
            if hidden.contains(&body) {
                return Some((d.name, None));
            }
            if based.contains(&holder) {
                return Some((d.name, None));
            }
            // An annotation type has java.lang.annotation.Annotation's methods, which are not read.
            if open.contains(&body) {
                return None;
            }
            // A type without ancestors that has a method of that name answers too: the walk found no one method that fits the count there (`choose`),
            // and the query may choose one by argument type (`overload.rs`).
            let made = implicit.iter().any(|&(of, called, _)| called == name && (of.is_empty() || of == d.kind));
            if made || methods_in.contains(&(body, name)) {
                return Some((d.name, None));
            }
            if !lexical {
                return None;
            }
            at = bodies.parent[index];
        }
        None
    };
    // Types visible by simple name (Java): per name, (region where it is in scope, definition); a type parameter has no definition.
    // Top-level type: the whole file. Member type: the holder's body. Type in an anonymous class body: that body. Local class: its declaration to the end of the block (JLS 6.3).
    // Inherited member types live in other files and are not seen here.
    let mut types_named: HashMap<&str, Vec<(Span, Option<usize>)>> = HashMap::new();
    if !type_sites.is_empty() {
        for (index, d) in definitions.iter().enumerate().filter(|(_, d)| type_sites.contains(&d.name_at)) {
            let seen = match (d.above, held_by(d.whole, d.above), owner(d.whole)) {
                (_, None, None) => (0, text.len()),
                (Some((body, _)), Some(_), _) => body,
                (Some((body, _)), None, Some(_)) if members.contains(&body) => body,
                (Some((block, _)), None, Some(_)) => (d.whole.0, block.1),
                (None, ..) => continue,
            };
            types_named.entry(d.name).or_default().push((seen, Some(index)));
        }
        for (&name, scopes) in &generics {
            types_named.entry(name).or_default().extend(scopes.iter().map(|&scope| (scope, None)));
        }
    }
    // The type of this file that name means at position at. The innermost enclosing region shadows outer ones (JLS 6.4.1).
    // None: no type of this file is visible by that name. Some(None): a type parameter.
    let type_at = |name: &str, at: usize| -> Option<Option<usize>> {
        let seen = types_named.get(name)?.iter().filter(|((start, end), _)| *start <= at && at < *end);
        seen.min_by_key(|((start, end), _)| end - start).map(|&(_, found)| found)
    };
    // T.f() with T a type of this file: the one method of T named f that fits the argument count (`choose`), if it is static.
    // Only T's own methods are read; a same-named static method T inherits from an ancestor is not (the same as THROUGH_HOLDER_ONLY in query.rs).
    let body_for: HashMap<usize, Span> = body_of.iter().filter_map(|(body, holder)| Some((*first_at.get(holder)?, *body))).collect();
    let static_of = |t: usize, name: &str, given: Option<usize>| {
        let at = choose(*body_for.get(&t)?, t, name, given)??;
        held_by(definitions[at].whole, definitions[at].above).filter(|&(_, fixed)| fixed).map(|_| at)
    };
    // The type named name written directly in type t's body, only if there is exactly one.
    let member_type = |t: usize, name: &str| {
        let mut found = (0..definitions.len()).filter(|&index| {
            let d = &definitions[index];
            d.name == name && type_sites.contains(&d.name_at) && held_by(d.whole, d.above).is_some_and(|(holder, _)| holder == t)
        });
        match (found.next(), found.next()) {
            (Some(index), None) => Some(index),
            _ => None,
        }
    };
    // Type names not found in this file. A name declared as a type anywhere in this file is not kept.
    // Kept names become empty-spec import rows. Since no member of this file has such a name as its holder, SIBLING in query.rs (Go methods in other files) never reads them.
    let mut unbound: BTreeSet<String> = BTreeSet::new();
    let mut wanted = |name: &str| {
        if !types_named.get(name).is_some_and(|found| found.iter().any(|(_, d)| d.is_some())) {
            unbound.insert(name.to_string());
        }
    };
    // Whether a name written at `at` is a type variable (Java): None if not; else its first bound as written, if it has one, and whether a method or constructor declares it (`erased`).
    let callables: HashSet<Span> = definitions.iter().filter(|d| matches!(d.kind, "method" | "constructor")).map(|d| d.whole).collect();
    let variable = |at: usize| {
        let (generics, first_bounds, type_at, callables) = (&generics, &first_bounds, &type_at, &callables);
        move |name: &str| -> Option<(Option<String>, bool)> {
            if !matches!(type_at(name, at), Some(None)) {
                return None;
            }
            let scope = generics.get(name)?.iter().filter(|(start, end)| *start <= at && at < *end).min_by_key(|(start, end)| end - start)?;
            Some((first_bounds.get(&(name, *scope)).and_then(|node| node.utf8_text(text).ok()).map(str::to_string), callables.contains(scope)))
        }
    };
    // Parameter types for overload resolution by argument type (`Symbol::accepts`). Their type names are kept for the same package (`unbound`), like other written types.
    let mut wanted_types: Vec<String> = Vec::new();
    for (index, d) in definitions.iter().enumerate() {
        if symbols[index].params.is_none() {
            continue;
        }
        let mut pieces = params_of.get(&d.whole).cloned().unwrap_or_default();
        pieces.sort_by_key(|&(param, at, _)| (param, at));
        let mut accepts: Vec<String> = Vec::new();
        for (index, &(param, _, node)) in pieces.iter().enumerate() {
            if index > 0 && pieces[index - 1].0 == param {
                continue;
            }
            let written: String = pieces.iter().filter(|piece| piece.0 == param).map(|piece| piece.2.utf8_text(text).unwrap_or("")).collect();
            let mut one = erased(&written, &variable(node.start_byte()), 0, true).unwrap_or_else(|| "?".to_string());
            if rest_params.contains(&param) {
                one.push_str("[]...");
            }
            wanted_types.push(one.clone());
            accepts.push(one);
        }
        symbols[index].accepts = Some(format!("{}{}", access.get(&d.whole).map_or(String::new(), char::to_string), accepts.join(";")));
    }
    // The type of one argument (`Call::args`), or "" when it is not read. Unwraps parentheses and evaluates JLS-determined Java expressions recursively.
    let mut argument = {
        fn numeric_rank(t: &str) -> Option<u8> {
            match t {
                "byte" | "short" | "char" | "int" => Some(0),
                "long" => Some(1),
                "float" => Some(2),
                "double" => Some(3),
                _ => None,
            }
        }
        fn promote_binary(a: &str, b: &str) -> Option<&'static str> {
            match numeric_rank(a)?.max(numeric_rank(b)?) {
                3 => Some("double"),
                2 => Some("float"),
                1 => Some("long"),
                _ => Some("int"),
            }
        }
        fn promote_unary(a: &str) -> Option<&'static str> {
            match a {
                "byte" | "short" | "char" | "int" => Some("int"),
                "long" => Some("long"),
                "float" => Some("float"),
                "double" => Some("double"),
                _ => None,
            }
        }
        let own_string = types_named.contains_key("String");
        let is_string = move |t: &str| t == "java.lang.String" || (t == "String" && !own_string);
        let types_named_ref = &types_named;
        move |node: Node| -> String {
            fn eval<'a, 't>(
                node: Node<'t>,
                depth: usize,
                text: &'a [u8],
                argument_is: &HashMap<Span, &'a str>,
                argument_type: &HashMap<Span, Node<'t>>,
                argument_name: &HashMap<Span, &'a str>,
                bound_at: &dyn Fn(&str, Span) -> Option<usize>,
                declared_at: &HashMap<usize, (Node<'t>, bool)>,
                field_of: &dyn Fn(usize, &str) -> Option<Option<usize>>,
                field_types: &HashMap<(usize, &'a str), Node<'t>>,
                this_written: &dyn Fn(usize) -> Option<&'a str>,
                var_lookup: &dyn Fn(usize, &str) -> Option<(Option<String>, bool)>,
                is_string: &dyn Fn(&str) -> bool,
                types_named: &HashMap<&'a str, Vec<(Span, Option<usize>)>>,
            ) -> String {
                if depth > 16 {
                    return String::new();
                }
                if let Some(of) = argument_is.get(&span(node)) {
                    return of.to_string();
                }
                if let Some(&of) = argument_type.get(&span(node)) {
                    let at = of.start_byte();
                    return of.utf8_text(text).ok().and_then(|s| erased(s, &|n| var_lookup(at, n), 0, false)).unwrap_or_default();
                }
                if let Some(&name) = argument_name.get(&span(node)) {
                    let written: Option<(Node, bool)> = match bound_at(name, span(node)) {
                        Some(name_at) => declared_at.get(&name_at).copied(),
                        None => match field_of(node.start_byte(), name) {
                            Some(Some(holder)) => field_types.get(&(holder, name)).map(|&of| (of, false)),
                            _ => None,
                        },
                    };
                    return written
                        .and_then(|(of, rest)| {
                            let at = of.start_byte();
                            Some(erased(of.utf8_text(text).ok()?, &|n| var_lookup(at, n), 0, false)? + if rest { "[]" } else { "" })
                        })
                        .unwrap_or_default();
                }
                match node.kind() {
                    "parenthesized_expression" => node
                        .named_child(0)
                        .map(|inner| eval(inner, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named))
                        .unwrap_or_default(),
                    "decimal_integer_literal" | "hex_integer_literal" | "octal_integer_literal" | "binary_integer_literal" => {
                        let s = node.utf8_text(text).unwrap_or("");
                        if s.ends_with(['l', 'L']) { "long" } else { "int" }.to_string()
                    }
                    "decimal_floating_point_literal" | "hex_floating_point_literal" => {
                        let s = node.utf8_text(text).unwrap_or("");
                        if s.ends_with(['f', 'F']) { "float" } else { "double" }.to_string()
                    }
                    "true" | "false" | "instanceof_expression" => "boolean".to_string(),
                    "character_literal" => "char".to_string(),
                    "string_literal" => "java.lang.String".to_string(),
                    "class_literal" => "java.lang.Class".to_string(),
                    "null_literal" => "null".to_string(),
                    "lambda_expression" | "method_reference" => "_func".to_string(),
                    "this" => this_written(node.start_byte()).unwrap_or("").to_string(),
                    "object_creation_expression" | "cast_expression" => node
                        .child_by_field_name("type")
                        .and_then(|of| {
                            let at = of.start_byte();
                            erased(of.utf8_text(text).ok()?, &|n| var_lookup(at, n), 0, false)
                        })
                        .unwrap_or_default(),
                    "array_creation_expression" => {
                        let Some(of) = node.child_by_field_name("type") else { return String::new() };
                        let mut dims = 0usize;
                        let mut w = node.walk();
                        for child in node.named_children(&mut w) {
                            match child.kind() {
                                "dimensions_expr" => dims += 1,
                                "dimensions" => dims += child.utf8_text(text).unwrap_or("").matches('[').count(),
                                _ => {}
                            }
                        }
                        if dims == 0 {
                            return String::new();
                        }
                        let at = of.start_byte();
                        of.utf8_text(text)
                            .ok()
                            .and_then(|s| erased(s, &|n| var_lookup(at, n), 0, false))
                            .map(|base| format!("{base}{}", "[]".repeat(dims)))
                            .unwrap_or_default()
                    }
                    "identifier" => {
                        let Ok(name) = node.utf8_text(text) else { return String::new() };
                        let written: Option<(Node, bool)> = match bound_at(name, span(node)) {
                            Some(name_at) => declared_at.get(&name_at).copied(),
                            None => match field_of(node.start_byte(), name) {
                                Some(Some(holder)) => field_types.get(&(holder, name)).map(|&of| (of, false)),
                                _ => None,
                            },
                        };
                        written
                            .and_then(|(of, rest)| {
                                let at = of.start_byte();
                                Some(erased(of.utf8_text(text).ok()?, &|n| var_lookup(at, n), 0, false)? + if rest { "[]" } else { "" })
                            })
                            .unwrap_or_default()
                    }
                    "field_access" => {
                        let (Some(obj), Some(fld)) = (node.child_by_field_name("object"), node.child_by_field_name("field")) else { return String::new() };
                        if fld.kind() == "this" && obj.kind() == "identifier" {
                            let at = obj.start_byte();
                            return obj.utf8_text(text).ok().and_then(|s| erased(s, &|n| var_lookup(at, n), 0, false)).unwrap_or_default();
                        }
                        if obj.kind() == "this" && fld.kind() == "identifier" {
                            let Ok(name) = fld.utf8_text(text) else { return String::new() };
                            return match field_of(fld.start_byte(), name) {
                                Some(Some(holder)) => field_types
                                    .get(&(holder, name))
                                    .and_then(|&of| {
                                        let at = of.start_byte();
                                        erased(of.utf8_text(text).ok()?, &|n| var_lookup(at, n), 0, false)
                                    })
                                    .unwrap_or_default(),
                                _ => String::new(),
                            };
                        }
                        if fld.utf8_text(text).ok() == Some("length") {
                            let obj_type = eval(obj, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                            if obj_type.ends_with("[]") {
                                return "int".to_string();
                            }
                        }
                        if obj.kind() == "identifier" && fld.kind() == "identifier" {
                            if let (Ok(tname), Ok(fname)) = (obj.utf8_text(text), fld.utf8_text(text)) {
                                if tname.starts_with(|c: char| c.is_ascii_uppercase()) && bound_at(tname, span(obj)).is_none() && field_of(obj.start_byte(), tname).is_none() {
                                    if fname == "TYPE"
                                        && matches!(tname, "Boolean" | "Byte" | "Character" | "Short" | "Integer" | "Long" | "Float" | "Double" | "Void")
                                        && !types_named.contains_key(tname)
                                    {
                                        return "java.lang.Class".to_string();
                                    }
                                    return format!("&{tname}.{fname}");
                                }
                            }
                        }
                        String::new()
                    }
                    "array_access" => {
                        let Some(arr) = node.child_by_field_name("array") else { return String::new() };
                        let arr_type = eval(arr, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                        arr_type.strip_suffix("[]").unwrap_or("").to_string()
                    }
                    "update_expression" => node
                        .named_child(0)
                        .map(|inner| eval(inner, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named))
                        .filter(|t| numeric_rank(t).is_some())
                        .unwrap_or_default(),
                    "unary_expression" => {
                        let (Some(op), Some(operand)) = (node.child_by_field_name("operator"), node.child_by_field_name("operand")) else { return String::new() };
                        match op.utf8_text(text).unwrap_or("") {
                            "!" => "boolean".to_string(),
                            "+" | "-" => {
                                let t = eval(operand, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                promote_unary(&t).unwrap_or("").to_string()
                            }
                            "~" => {
                                let t = eval(operand, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                match t.as_str() {
                                    "byte" | "short" | "char" | "int" => "int".to_string(),
                                    "long" => "long".to_string(),
                                    _ => String::new(),
                                }
                            }
                            _ => String::new(),
                        }
                    }
                    "binary_expression" => {
                        let (Some(op), Some(left), Some(right)) = (node.child_by_field_name("operator"), node.child_by_field_name("left"), node.child_by_field_name("right")) else {
                            return String::new();
                        };
                        match op.utf8_text(text).unwrap_or("") {
                            "<" | "<=" | ">" | ">=" | "==" | "!=" | "&&" | "||" => "boolean".to_string(),
                            "+" => {
                                let lt = eval(left, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                let rt = eval(right, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                if is_string(&lt) || is_string(&rt) {
                                    "java.lang.String".to_string()
                                } else {
                                    promote_binary(&lt, &rt).unwrap_or("").to_string()
                                }
                            }
                            "-" | "*" | "/" | "%" => {
                                let lt = eval(left, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                let rt = eval(right, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                promote_binary(&lt, &rt).unwrap_or("").to_string()
                            }
                            "<<" | ">>" | ">>>" => {
                                let lt = eval(left, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                match lt.as_str() {
                                    "byte" | "short" | "char" | "int" => "int".to_string(),
                                    "long" => "long".to_string(),
                                    _ => String::new(),
                                }
                            }
                            "&" | "|" | "^" => {
                                let lt = eval(left, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                let rt = eval(right, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                                if lt == "boolean" && rt == "boolean" {
                                    "boolean".to_string()
                                } else if matches!(numeric_rank(&lt), Some(0 | 1)) && matches!(numeric_rank(&rt), Some(0 | 1)) {
                                    if lt == "long" || rt == "long" { "long".to_string() } else { "int".to_string() }
                                } else {
                                    String::new()
                                }
                            }
                            _ => String::new(),
                        }
                    }
                    "ternary_expression" => {
                        let (Some(a), Some(b)) = (node.child_by_field_name("consequence"), node.child_by_field_name("alternative")) else { return String::new() };
                        let ta = eval(a, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                        if ta.is_empty() || ta == "null" || ta == "_func" {
                            return String::new();
                        }
                        let tb = eval(b, depth + 1, text, argument_is, argument_type, argument_name, bound_at, declared_at, field_of, field_types, this_written, var_lookup, is_string, types_named);
                        if ta == tb { ta } else { String::new() }
                    }
                    "method_invocation" => {
                        // Object's universal 0-arg methods whose return type cannot be narrowed or changed in any Java subclass (JLS 4.3.2 / String is final, getClass is final, hashCode is int).
                        if node.child_by_field_name("object").is_some() {
                            if let (Some(nm), Some(al)) = (node.child_by_field_name("name"), node.child_by_field_name("arguments")) {
                                let mut w = al.walk();
                                let argc = al.named_children(&mut w).filter(|n| !n.is_extra()).count();
                                if argc == 0 {
                                    match nm.utf8_text(text).unwrap_or("") {
                                        "toString" => return "java.lang.String".to_string(),
                                        "hashCode" => return "int".to_string(),
                                        "getClass" => return "java.lang.Class".to_string(),
                                        _ => {}
                                    }
                                }
                            }
                        }
                        String::new()
                    }
                    _ => String::new(),
                }
            }
            let var_lookup = |at: usize, name: &str| variable(at)(name);
            eval(node, 0, text, &argument_is, &argument_type, &argument_name, &bound_at, &declared_at, &field_of, &field_types, &this_written, &var_lookup, &is_string, types_named_ref)
        }
    };
    // Calls by name position: (name, bare, the node naming the object). Read by `path`.
    let paths = roles.contains(&Role::ReturnValue);
    let written_at: HashMap<usize, (&str, bool, Option<Span>)> = references.iter().filter(|_| paths).map(|r| (r.at, (r.name, r.lexical, r.receiver))).collect();
    let mut calls = Vec::new();
    // A method call's arguments that are method calls: (the call's name position, argument position, the argument call's name position). Their types are filled below.
    let mut valued_args: Vec<(usize, usize, usize)> = Vec::new();
    for reference in references {
        let here = (reference.at, reference.at + reference.name.len());
        let given = reference.arity.and_then(|list| Some(lists[&list]).filter(|&(_, broken)| !broken).map(|(count, _)| count));
        // A Java method call's argument types, in written order. Unread when the arguments found are not as many as counted.
        let args = given.zip(reference.arity).map(|(count, list)| {
            let mut nodes = arguments.get(&list).cloned().unwrap_or_default();
            nodes.sort_by_key(|node| node.start_byte());
            nodes.dedup_by_key(|node| node.start_byte());
            if nodes.len() == count {
                valued_args.extend(nodes.iter().enumerate().filter_map(|(position, node)| {
                    let mut cur = *node;
                    while cur.kind() == "parenthesized_expression" {
                        cur = cur.named_child(0)?;
                    }
                    (cur.kind() == "method_invocation").then(|| Some((reference.at, position, cur.child_by_field_name("name")?.start_byte()))).flatten()
                }));
            }
            let types: Vec<String> = if nodes.len() == count { nodes.into_iter().map(&mut argument).collect() } else { vec![String::new(); count] };
            wanted_types.extend(types.iter().cloned());
            types.iter().map(|one| if one.is_empty() { "?" } else { one.as_str() }).collect::<Vec<_>>().join(";")
        });
        let inner = bodies.around(here);
        // A bare call that no enclosing type answers, with no stop on the way, is free: only a static import can supply the name (`Call::free`).
        let mut free = false;
        let mut target = match reference.seek.filter(|_| clean) {
            None => None,
            Some(Seek::Outward) => {
                let found = std::iter::successors(inner, |&index| bodies.parent[index]).find_map(|index| seek_in(bodies.spans[index], reference.name, given));
                free = found.is_none();
                found.flatten()
            }
            Some(Seek::This) => inner.and_then(|index| seek_in(bodies.spans[index], reference.name, given)).flatten(),
            Some(Seek::Type) => inner.map(|index| bodies.spans[index]).filter(|body| !hidden.contains(body)).and_then(|body| first_at.get(body_of.get(&body)?).copied()),
        };
        let mut receiver = None;
        let mut via: Option<&str> = None;
        let mut outer = None;
        let mut field = None;
        let mut value = None;
        // The node naming the object. Calling a destructured name under its property name (const { f } = x; f()) calls member f of x, and the object is x.
        let mut through = reference.receiver;
        let mut split = false;
        let mut split_hop: Option<&str> = None;
        if reference.lexical && !apart.contains(&reference.at) {
            match bound_at(reference.name, here).map(|name_at| (symbol_at.get(&name_at), split_at.get(&name_at).copied().filter(|&(_, property, _)| property == reference.name))) {
                Some((Some(&symbol), _)) => target = Some(symbol),
                Some((None, Some((hop, _, From::Value(from))))) => (through, split, split_hop) = (Some(from), true, hop),
                Some((None, Some((hop, _, From::Type(of))))) => (via, field) = (Some(of), hop.map(str::to_string)),
                // It calls a value held in some other parameter or variable. Which definition is unknown, so it is not kept.
                Some((None, None)) => continue,
                None => {}
            }
        }
        if !reference.lexical || through.is_some() {
            let own = |(holder, direct): (usize, bool)| member.get(&(holder, direct, reference.name)).copied();
            let (start, held, mut steps) = chain(through, false);
            if let Some(hop) = split_hop {
                steps.push(Some(hop));
            }
            let (start, held, steps) = settle(start, held, steps, Some(reference.name));
            // Calling a value through a field (f := s.x; f().m()) is not read. Whether x is a field or a method is unknown from this file alone.
            // If a method value were read as a field, walks would find a same-named field in an embedded type and go to the value of calling that type.
            // A position step (`a, f := g(); f()`) is never a method, so calling the value it takes is read.
            let unsure = steps.windows(2).any(|pair| pair[1] == Some(CALLED) && pair[0].is_some_and(|key| ![EACH, SENT, CALLED].contains(&key) && !NTH.contains(&key)));
            let (start, held) = if unsure { (None, None) } else { (start, held) };
            value = held;
            let mut rest = &steps[..];
            // Properties the name resolved itself: properties of a destructured name from a value with a written type, and parameter positions set by a function type.
            let mut first: Option<String> = None;
            let class_of = |at: usize| instance(at).map(|holder| definitions[holder].name).or_else(|| this_written(at));
            // Climbs a duplicate local class's single-base chain within this file (D25). Returns (Some(target), None) if found on a same-file ancestor,
            // or (None, Some(external_base)) when the chain exits to a non-duplicate class name.
            let climb_local = |mut cur: usize, direct: bool, skip_self: bool| -> (Option<usize>, Option<&str>) {
                let mut visited: HashSet<usize> = HashSet::new();
                let mut first_step = true;
                while visited.insert(cur) {
                    if !(skip_self && first_step) {
                        if let Some(def) = own((cur, direct)) {
                            return (Some(def), None);
                        }
                        if field_at.contains_key(&(cur, reference.name)) {
                            return (None, None);
                        }
                    }
                    first_step = false;
                    let Some(parent_names) = bases_of.get(&cur) else { return (None, None) };
                    let [base_name] = parent_names.as_slice() else { return (None, None) };
                    // Resolve base_name in the enclosing scope of `cur` (a local class cannot inherit from itself).
                    let at = definitions[cur].whole;
                    if let Some(&next) = bound_at(base_name, at).and_then(|name_at| symbol_at.get(&name_at)).filter(|&&idx| idx != cur && matches!(definitions[idx].kind, "class" | "interface")) {
                        if duplicate_local.contains(&next) {
                            cur = next;
                            continue;
                        }
                        if let Some(def) = own((next, direct)) {
                            return (Some(def), None);
                        }
                        if !field_at.contains_key(&(next, reference.name)) {
                            return (None, Some(definitions[next].name));
                        }
                        return (None, None);
                    }
                    return (None, Some(*base_name));
                }
                (None, None)
            };
            match start {
                None => {}
                Some(Base::This(at)) if rest.is_empty() => {
                    target = this_holder(at).and_then(own);
                    // A member not in this class may be an ancestor's.
                    if target.is_none() {
                        if let Some(holder) = instance(at) {
                            if duplicate_local.contains(&holder) {
                                (target, via) = climb_local(holder, false, true);
                            } else {
                                via = Some(definitions[holder].name);
                            }
                        } else {
                            via = this_written(at);
                            // this inside a static member is the class itself: an ancestor's static member.
                            receiver = this_holder(at).filter(|_| via.is_none()).and_then(|(holder, direct)| climbs(holder).filter(|_| direct));
                        }
                    }
                }
                Some(Base::This(at)) => {
                    via = class_of(at);
                    // this is the innermost enclosing class (a Java class body when `class_of` read a written type).
                    let holder = bodies.around((at, at + 1)).and_then(|body| body_of.get(&bodies.spans[body])).and_then(|holder| first_at.get(holder)).copied().filter(|_| via.is_some());
                    if let Some(to) = holder.zip(rest.first().copied().flatten()).and_then(|(holder, name)| bound_field(holder, name, at)) {
                        (via, rest) = (Some(to), &rest[1..]);
                    }
                }
                Some(Base::Super(cls, at)) if rest.is_empty() => {
                    if ordered_bases {
                        // Python `super()` (cls == "super") climbs the enclosing class's ancestors in C3 order; `super(Cls, obj)` starts after `Cls`.
                        let holder = if cls == "super" {
                            instance(at)
                        } else {
                            bound_at(cls, (at, at + cls.len())).and_then(|name_at| symbol_at.get(&name_at).copied()).filter(|&idx| definitions[idx].kind == "class")
                        };
                        if let Some(holder) = holder {
                            if duplicate_local.contains(&holder) {
                                (target, via) = climb_local(holder, false, true);
                            } else if based.contains(&holder) {
                                via = Some(definitions[holder].name);
                                outer = Some("super".to_string());
                            }
                        } else if cls != "super" && bound_at(cls, (at, at + cls.len())).is_none() {
                            via = Some(cls);
                            outer = Some("super".to_string());
                        }
                    } else {
                        via = instance(at).and_then(|holder| base_of.get(&holder).copied());
                    }
                }
                Some(Base::Super(..)) => {}
                // What is created from a name bound again in an inner scope (a parameter, a variable) is an instance of something unknown.
                // For an anonymous class (`new T() { ... }.f()`), skip when the anonymous body itself declares the directly called method `f`.
                Some(Base::New(name, at)) => {
                    let overridden = rest.is_empty()
                        && through.is_some_and(|expr| {
                            body_of.iter().any(|(body, owner)| *owner == expr && methods_in.contains(&(*body, reference.name)))
                        });
                    via = Some(name).filter(|_| !overridden && bound_at(name, (at, at + name.len())).is_none_or(|name_at| symbol_at.contains_key(&name_at)));
                }
                Some(Base::Type(name)) => via = Some(name),
                Some(Base::Name(name, at)) => match bound_at(name, (at, at + name.len())) {
                    // An element of a name written as an array (xs[i]) has the element type.
                    Some(name_at) if rest.first() == Some(&None) && element_at.contains_key(&name_at) => {
                        via = element_at.get(&name_at).copied();
                        rest = &rest[1..];
                    }
                    // If the name is a definition (a class, a variable holding an object), it is a member called directly on that name.
                    // A parameter or variable is not a definition. If it has a written type, it is a member of that type.
                    Some(name_at) => {
                        target = symbol_at.get(&name_at).filter(|_| rest.is_empty()).and_then(|&holder| own((holder, true)));
                        // A value of a type written without a name has members written directly on that type.
                        target = target.or_else(|| inline_member.get(&(*inline_at.get(&name_at).filter(|_| rest.is_empty())?, reference.name)).copied());
                        via = typed_at.get(&name_at).copied().filter(|_| target.is_none());
                        // Elements taken out of names written as containers are resolved here. The element type is written on that container. The container itself has no members.
                        loop {
                            while let (Some(steps), Some(&Some(key))) = (via.and_then(|of| inside.get(of)), rest.first()) {
                                let Some(&(_, inner)) = steps.iter().find(|step| step.0 == key) else { break };
                                (via, rest) = (Some(inner), &rest[1..]);
                            }
                            // A list of values is its first value unless a later one is taken out by position.
                            let first = via.and_then(|of| inside.get(of)).and_then(|steps| steps.iter().find(|step| step.0.is_empty()));
                            match first {
                                Some(&(_, of)) if !rest.first().is_some_and(|key| key.is_some_and(|key| NTH.contains(&key))) => via = Some(of),
                                _ => break,
                            }
                        }
                        via = via.filter(|of| !vessels.contains(of) && !inside.contains_key(of));
                        // For a class in a language that calls instance members on the class name too (Python's C.f()), members not in this class are ancestors'.
                        if target.is_none() && via.is_none() {
                            if let Some(&holder) = symbol_at.get(&name_at).filter(|&&holder| shared_class.contains(&definitions[holder].whole)) {
                                if duplicate_local.contains(&holder) && rest.is_empty() {
                                    (target, via) = climb_local(holder, true, true);
                                } else {
                                    via = Some(definitions[holder].name);
                                }
                            }
                        }
                        // A parameter set by a function type is the parameter at the same position of that function type.
                        if let Some(&(of, at)) = contextual.get(&name_at).filter(|_| target.is_none() && via.is_none()) {
                            via = Some(of);
                            first = Some(at.to_string());
                        }
                        // A destructured name from a value with a written type is that type's property (or one nested property deeper).
                        if let Some(&(hop, property, From::Type(of))) = split_at.get(&name_at).filter(|_| target.is_none() && via.is_none()) {
                            via = Some(of);
                            first = Some(match hop {
                                Some(hop) => format!("{hop}.{property}"),
                                None => property.to_string(),
                            });
                        }
                        // A static member the class itself does not have may be an ancestor's.
                        if target.is_none() && via.is_none() && first.is_none() && rest.is_empty() {
                            receiver = symbol_at.get(&name_at).and_then(|&holder| climbs(holder));
                        }
                    }
                    // A name that may be an enclosing-class field (Java) is looked up from the innermost class outwards (`field_of`). Found: a field of that class, or of its ancestors.
                    // Stopped unread: nothing is written. Not found: a type name or a static import, read like any unbound name below.
                    None if fielded.contains(&at) && field_of(at, name).is_some() => {
                        if let Some(Some(holder)) = field_of(at, name) {
                            via = Some(definitions[holder].name);
                            first = Some(name.to_string());
                            if let Some(to) = bound_field(holder, name, at) {
                                (via, first) = (Some(to), None);
                            }
                        }
                    }
                    // A name not bound in this file is an imported or global name. Through a property, it is a property of an imported variable.
                    // Then it is recorded so walks follow from that variable name under the holder "" meaning the file's top level (src/query.rs).
                    None if rest.is_empty() => receiver = Some(name.to_string()),
                    // In Java no enclosing class has the name (`field_of`), so a name starting uppercase before a field is a type by the naming convention `field_of` uses (T.FIELD.f()).
                    // The walk starts at that type with the field, as for a variable typed T.
                    None if fielded.contains(&at) && name.starts_with(|c: char| c.is_ascii_uppercase()) && rest.first().is_some_and(Option::is_some) => via = Some(name),
                    None if rest.first() != Some(&None) => {
                        via = Some("");
                        first = Some(name.to_string());
                    }
                    None => {}
                },
            }
            // Properties passed through are recorded as a path: b, c is "b.c", and an element is the preceding property followed by [], "b[]". A path starting with an element is unread.
            let mut trail = first;
            let mut readable = via.is_some() || value.is_some();
            for step in rest {
                match (step, &mut trail) {
                    (Some(key), Some(trail)) => {
                        trail.push('.');
                        trail.push_str(key);
                    }
                    (Some(key), trail) => *trail = Some(key.to_string()),
                    (None, Some(trail)) => trail.push_str("[]"),
                    _ => readable = false,
                }
            }
            if readable {
                field = trail;
            } else if !rest.is_empty() {
                (via, value) = (None, None);
            }
        }
        if let Some(&to_super) = inherits.get(&reference.at).filter(|_| clean && target.is_none() && via.is_none() && receiver.is_none() && value.is_none()) {
            (via, outer) = holder_of(here, reference.name, reference.lexical, to_super).map_or((None, None), |(of, outer)| (Some(of), outer));
            // super(...) is a superclass constructor. Constructors are overloads, so it links to the class. A class declared in this file links here.
            // It is the one type of that name visible here; with two or more, no link. If this file declares no type of that name, it is in another file (`type_facts`).
            if reference.name == "super" && reference.lexical {
                let seen = |d: &&Definition| d.above.is_none_or(|(body, _)| body.0 <= here.0 && here.1 <= body.1);
                let named: Vec<usize> = via.into_iter().flat_map(|of| definitions.iter().enumerate().filter(move |(_, d)| d.name == of && !matches!(d.kind, "method" | "constructor"))).filter(|(_, d)| seen(d)).map(|(index, _)| index).collect();
                let elsewhere = via.is_some_and(|of| !definitions.iter().any(|d| d.name == of && !matches!(d.kind, "method" | "constructor")));
                (target, via) = match named[..] {
                    [only] => (Some(only), None),
                    _ => (None, via.filter(|_| elsewhere)),
                };
            }
        }
        // X.super.f() is f of the superclass of X when X is an enclosing class, else f of the interface X the enclosing type implements (JLS 15.12.1). The receiver X is not a value.
        if let Some(&of) = qualified.get(&reference.at).filter(|_| clean && target.is_none() && via.is_none() && value.is_none()) {
            let mut at = bodies.around(here);
            let mut class = None;
            while let Some(index) = at {
                class = body_of.get(&bodies.spans[index]).and_then(|owner| first_at.get(owner)).copied().filter(|&holder| definitions[holder].name == of && definitions[holder].kind == "class");
                if class.is_some() {
                    break;
                }
                at = bodies.parent[index];
            }
            via = match class {
                Some(holder) => base_of.get(&holder).copied(),
                None => Some(of),
            };
            receiver = None;
        }
        // Type-name places (Java). new T() links to the type visible in this file; T.f() to that type's static method.
        // A name not visible in this file is left for imports and the same package. An object named like a variable is not a type.
        if reference.lexical && target.is_none() && type_sites.contains(&reference.at) {
            match type_at(reference.name, reference.at) {
                Some(found) => target = found,
                None => wanted(reference.name),
            }
        }
        // In new Outer.Inner() the name (Inner) is a type-name place too. The qualifier cannot be a variable, and Inner is a type written directly in Outer's body.
        if let Some(at) = reference.receiver.map(|(at, _)| at).filter(|at| type_sites.contains(at)) {
            let created = type_sites.contains(&reference.at);
            if let Some(base) = receiver.clone() {
                match (!created && variables.contains(base.as_str()), type_at(&base, at)) {
                    (true, _) => receiver = None,
                    (false, Some(found)) if created => (receiver, target) = (None, found.and_then(|t| member_type(t, reference.name))),
                    (false, Some(found)) => (receiver, target) = (None, found.and_then(|t| static_of(t, reference.name, given))),
                    (false, None) => wanted(&base),
                }
            }
        }
        // A destructured name whose value could not be read is not kept. Kept, it would look like a call of an imported name of the same name and link to that definition.
        if split && target.is_none() && receiver.is_none() && via.is_none() && value.is_none() {
            continue;
        }
        values.push(value);
        call_index.insert(reference.at, calls.len());
        called.push(reference.at);
        calls.push(Call {
            name: reference.name.to_string(),
            line: reference.line,
            lexical: reference.lexical,
            caller: owner(here),
            target,
            receiver,
            via: via.map(str::to_string),
            field,
            value: None,
            arg: args_at.get(&reference.at).map(|of| format!("<{of}>")).or_else(|| arg_at.get(&reference.at).map(|of| of.to_string())),
            arity: given,
            args,
            free,
            outer: outer.filter(|_| via.is_some() && target.is_none()),
            expr: None,
        });
    }
    for (call, value) in calls.iter_mut().zip(values) {
        call.value = value.and_then(|name| call_index.get(&name).copied());
    }
    // D25 for local instances: `x = Local(); x.m()` where `Local` is a duplicate local class in this file.
    // `calls[val].target` already points to the exact visible `Local` class definition, so resolve `x.m()` directly against it.
    if !duplicate_local.is_empty() {
        for index in 0..calls.len() {
            if calls[index].target.is_some() || calls[index].via.is_some() || calls[index].field.is_some() {
                continue;
            }
            let Some(val_idx) = calls[index].value else { continue };
            let Some(holder) = calls[val_idx].target.filter(|holder| duplicate_local.contains(holder)) else { continue };
            let called_name = calls[index].name.clone();
            let mut cur = holder;
            let mut visited: HashSet<usize> = HashSet::new();
            while visited.insert(cur) {
                if let Some(&def) = member.get(&(cur, false, called_name.as_str())) {
                    calls[index].target = Some(def);
                    calls[index].value = None;
                    break;
                }
                if field_at.contains_key(&(cur, called_name.as_str())) {
                    break;
                }
                let Some([base_name]) = bases_of.get(&cur).map(Vec::as_slice) else { break };
                let at = definitions[cur].whole;
                if let Some(&next) = bound_at(base_name, at).and_then(|name_at| symbol_at.get(&name_at)).filter(|&&idx| idx != cur && matches!(definitions[idx].kind, "class" | "interface")) {
                    if duplicate_local.contains(&next) {
                        cur = next;
                        continue;
                    }
                    if let Some(&def) = member.get(&(next, false, called_name.as_str())) {
                        calls[index].target = Some(def);
                        calls[index].value = None;
                    } else if !field_at.contains_key(&(next, called_name.as_str())) {
                        calls[index].via = Some(definitions[next].name.to_string());
                        calls[index].value = None;
                    }
                    break;
                }
                calls[index].via = Some((*base_name).to_string());
                calls[index].value = None;
                break;
            }
        }
    }
    // An argument that is a call linked to a method of this file has the exact return type written on that method (primitives, arrays, and parameterized types included),
    // unless that return type mentions a type variable (whose instantiation depends on the call or receiver).
    // An unlinked call argument (`target.is_none()`) records `@<ordinal>` (its 0-based index in `calls`) so `overload.rs` can read its cross-file return type without ROWID dependence.
    for (at, position, inner) in valued_args {
        let (Some(&call), Some(&inner_idx)) = (call_index.get(&at), call_index.get(&inner)) else { continue };
        let Some(args) = &calls[call].args else { continue };
        let mut types: Vec<String> = args.split(';').map(str::to_string).collect();
        if types.get(position).map(String::as_str) != Some("?") {
            continue;
        }
        if let Some(target) = calls[inner_idx].target {
            let whole = definitions[target].whole;
            let Some(ret_node) = tree.root_node().descendant_for_byte_range(whole.0, whole.1).and_then(|node| node.child_by_field_name("type")) else { continue };
            if ret_node.kind() == "void_type" {
                continue;
            }
            let check_var = variable(ret_node.start_byte());
            let has_type_var = |s: &str| {
                s.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).any(|tok| !tok.is_empty() && check_var(tok).is_some())
            };
            let Some(ret_text) = ret_node.utf8_text(text).ok().filter(|s| !has_type_var(s)) else { continue };
            let Some(of) = erased(ret_text, &|_| None, 0, false) else { continue };
            wanted_types.push(of.clone());
            types[position] = of;
            calls[call].args = Some(types.join(";"));
        } else {
            types[position] = format!("@{inner_idx}");
            calls[call].args = Some(types.join(";"));
        }
    }
    // If a property of an object a function returned is a definition, calls in the same file of that property through that value link straight to the definition.
    // Producing calls can get linked this way too, so it repeats until nothing changes.
    let mut changed = !hands.is_empty();
    while changed {
        changed = false;
        for index in 0..calls.len() {
            let call = &calls[index];
            if call.target.is_some() || call.field.is_some() {
                continue;
            }
            let made = call.value.and_then(|value| calls[value].target);
            let handed = made.and_then(|made| hands.get(&(made, call.name.as_str())).copied().flatten());
            if let Some(&symbol) = handed.and_then(|(name_at, _)| symbol_at.get(&name_at)) {
                (calls[index].target, calls[index].value) = (Some(symbol), None);
                changed = true;
            }
        }
    }
    // A function returning another call's value (or a local variable assigned from calls across branches) returns the return type of those definitions when they agree.
    // Only calls settled in the same file count. Overloads are skipped. Chains can be long, so it repeats until nothing changes.
    let passes: Vec<(usize, Option<&str>, Vec<usize>)> = passes
        .into_iter()
        .filter_map(|(function, fixed_of, values)| {
            let definition = *first_at.get(&function).or_else(|| first_at.get(function_parent.get(&function)?))?;
            if shape[definition].1 {
                return None;
            }
            let call_ids: Option<Vec<usize>> = values.into_iter().map(|value| call_index.get(&source(value)?).copied()).collect();
            Some((definition, fixed_of, call_ids?))
        })
        .collect();
    // A call on an instance of a class of this file (`new C().m()`, `via` C) is that class's own m. The class is the file's only type of that name, at its top level.
    // So is a call on the value of such a call (`new C().m().n()`), when m returns an instance of a class of this file. ponytail: eight deep, like `settle`.
    let own_member = |of: &str, name: &str| -> Option<usize> {
        let mut named = definitions.iter().enumerate().filter(|(_, d)| d.name == of && matches!(d.kind, "class" | "interface" | "type"));
        let (holder, d) = named.next().filter(|_| named.next().is_none())?;
        member.get(&(holder, false, name)).copied().filter(|_| scope_of.get(&d.name_at) == Some(&None))
    };
    let called_by = |call: usize| -> Option<usize> {
        let mut line = vec![call];
        while let Some(value) = calls[line[line.len() - 1]].value.filter(|_| line.len() < 8) {
            line.push(value);
        }
        let mut found: Option<(usize, usize)> = None;
        for index in line.into_iter().rev() {
            let call = &calls[index];
            let of = found.map_or(call.via.as_deref(), |(made, target)| value_type(&symbols, &calls[made], target));
            found = call.target.or_else(|| own_member(of.filter(|_| call.field.is_none())?, &call.name)).map(|target| (index, target));
        }
        found.map(|(_, target)| target)
    };
    let made_by: HashMap<usize, usize> = passes.iter().flat_map(|(_, _, calls)| calls).filter_map(|&call| Some((call, called_by(call)?))).collect();
    let mut changed = true;
    while changed {
        changed = false;
        for (definition, fixed_of, call_ids) in &passes {
            if symbols[*definition].returns.is_none() {
                let mut agreed: Option<&str> = *fixed_of;
                let mut ok = true;
                for &call in call_ids {
                    // A class's type parameter (`FILLED`) means the same only in a member of that class.
                    let same_class = |target: usize| symbols[target].container == symbols[*definition].container && symbols[*definition].binding == Some(Binding::Member);
                    let returned = |target: usize| value_type(&symbols, &calls[call], target).filter(|of| !filled || !of.starts_with('<') || same_class(target));
                    let Some(of) = made_by.get(&call).copied().and_then(returned) else {
                        ok = false;
                        break;
                    };
                    match agreed {
                        None => agreed = Some(of),
                        Some(prev) if prev == of => {}
                        _ => {
                            ok = false;
                            break;
                        }
                    }
                }
                if ok {
                    if let Some(of) = agreed {
                        symbols[*definition].returns = Some(of.to_string());
                        changed = true;
                    }
                }
            }
        }
    }
    // The value of a function in this file that only returns the value of a call whose type is not known here (an imported function, a member of an imported class) is that call's value: `make().f()` with
    // `make = () => made()` goes on from `made()` (query.rs follows it like any producing call).
    let relayed: HashMap<usize, usize> = passes.iter().filter(|(definition, fixed_of, calls)| symbols[*definition].returns.is_none() && fixed_of.is_none() && calls.len() == 1).map(|(definition, _, calls)| (*definition, calls[0])).collect();
    if !relayed.is_empty() {
        for index in 0..calls.len() {
            // Functions returning each other's calls would go round. ponytail: eight deep, like `settle`.
            for _ in 0..8 {
                let Some(&inner) = calls[index].value.and_then(|value| calls[value].target).and_then(|target| relayed.get(&target)) else { break };
                calls[index].value = Some(inner);
            }
        }
    }
    // Argument counts of the calls whose value is called on, for overloads in other files (`Symbol::passes` 4).
    if roles.contains(&Role::Signature) {
        let producing: HashSet<usize> = calls.iter().filter_map(|call| call.value).collect();
        for (&at, &index) in call_index.iter().filter(|(_, index)| producing.contains(index)) {
            let mut around = tree.root_node().descendant_for_byte_range(at, at + calls[index].name.len());
            let list = loop {
                let Some(node) = around else { break None };
                match node.child_by_field_name("arguments") {
                    Some(list) => break Some(list).filter(|list| list.start_byte() > at),
                    None => around = node.parent(),
                }
            };
            let Some(list) = list.filter(|list| !list.has_error() && !rest_in.contains(&span(*list))) else { continue };
            let mut walker = list.walk();
            calls[index].arity = Some(list.named_children(&mut walker).filter(|node| !node.is_extra()).count());
        }
        for (call, &(_, name)) in &call_arg {
            let Some(&index) = call_name.get(call).and_then(|name| call_index.get(name)).filter(|index| producing.contains(index) && calls[**index].arg.is_none()) else { continue };
            let Some((name, at)) = name else { continue };
            // An imported name, which the query checks to be a class, or a class at the top level of this file.
            let class = bound_at(name, (at, at + name.len())).is_none_or(|name_at| scope_of.get(&name_at) == Some(&None) && symbol_at.get(&name_at).is_some_and(|&named| definitions[named].kind == "class"));
            calls[index].arg = Some(format!("^{name}")).filter(|_| class);
        }
    }
    // If the first value held in a property whose type could not be read is a name with a written type (self.repo = repo) or a value a function in the same file returned (self.x = self.make()),
    // the property has that type. Used when another file calls through that property.
    for (&(holder, name), &at) in &field_at {
        if declared.contains(&(holder, name)) {
            continue;
        }
        let Some(&(value, false)) = at.and_then(|at| valued_at.get(&at)) else { continue };
        let written = std::str::from_utf8(&text[value.0..value.1]).unwrap_or("");
        let of = if !written.is_empty() && written.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
            bound_at(written, value).and_then(|name_at| typed_at.get(&name_at).or_else(|| constructed_at.get(&name_at))).map(|of| of.to_string())
        } else {
            // A value from calling what a property of the same class holds (self.x = self.maker()) has the type of the value of calling that property.
            let call = source(value).and_then(|name| call_index.get(&name)).map(|&call| &calls[call]);
            let called = call.filter(|call| call.via.as_deref() == Some(definitions[holder].name) && call.field.is_none()).map(|call| format!("{}()", call.name));
            call.and_then(|call| value_type(&symbols, call, call.target?)).map(str::to_string).or_else(|| {
                let called = called?;
                typed.iter().find(|row| row.holder == definitions[holder].name && row.name == called).map(|row| row.of.clone())
            })
        };
        let row = typed.iter_mut().find(|row| row.holder == definitions[holder].name && row.name == name && row.of.is_empty());
        if let (Some(row), Some(of)) = (row, of) {
            row.of = of;
        }
    }
    if paths {
        // The path of the value at a node: where it starts, '/', and the steps from there joined with dots. Other files follow it, each step resolved where it leads (HELD_VALUE in query.rs).
        // It starts at `@this` (an instance of the class of the member it is written in), at a written type (`T/x.m()`), or at a top-level or imported name (`/f().x`). `m()` is calling member m.
        // Without steps, a start that is a type is written as that type.
        // A name this file neither binds at its top level nor imports (a builtin) leads nowhere.
        let known = |name: &str| bound.contains_key(&(None, name)) || brought.contains_key(name) || brought.contains_key("*");
        let path = |at: Span| -> Option<String> {
            let (start, held, steps) = chain(Some(at), false);
            let (mut start, mut held, mut steps) = settle(start, held, steps, None);
            let mut parts: Vec<Vec<String>> = Vec::new();
            for _ in 0..32 {
                let mut part: Vec<String> = Vec::new();
                let mut called = None;
                if let Some(call) = held {
                    let &(name, lexical, receiver) = written_at.get(&call)?;
                    part.push(format!("{name}()"));
                    called = Some((name, call, lexical, receiver));
                }
                for step in &steps {
                    match step {
                        Some(key) => part.push(key.to_string()),
                        None => part.last_mut()?.push_str("[]"),
                    }
                }
                parts.push(part);
                match called {
                    Some((name, call, true, _)) => {
                        // Calling a name bound in a function is not followed.
                        if bound_at(name, (call, call + name.len())).is_some_and(|name_at| scope_of.get(&name_at) != Some(&None)) || !known(name) {
                            return None;
                        }
                        break;
                    }
                    Some((_, _, false, receiver)) => {
                        let read = chain(receiver, false);
                        (start, held, steps) = settle(read.0, read.1, read.2, None);
                        continue;
                    }
                    None => break,
                }
            }
            let steps = parts.into_iter().rev().flatten().collect::<Vec<_>>().join(".");
            if held.is_some() {
                return Some(format!("/{steps}"));
            }
            let of = match start? {
                Base::This(at) => instance(at).map(|_| "@this")?,
                Base::Name(name, at) => match bound_at(name, (at, at + name.len())) {
                    Some(name_at) if scope_of.get(&name_at) != Some(&None) => *typed_at.get(&name_at)?,
                    _ if !known(name) => return None,
                    _ if steps.is_empty() => return Some(format!("/{name}")),
                    _ => return Some(format!("/{name}.{steps}")),
                },
                _ => return None,
            };
            Some(if steps.is_empty() { of.to_string() } else { format!("{of}/{steps}") })
        };
        // The one path of values given in several places. Values that are nothing do not count. None if any is unread or two differ.
        let agreed = |values: &[Span]| -> Option<String> {
            let mut one: Option<String> = None;
            for value in values.iter().filter(|value| !empty_value(**value)) {
                let path = path(*value)?;
                if one.as_ref().is_some_and(|one| *one != path) {
                    return None;
                }
                one = Some(path);
            }
            one
        };
        // The values each function returns and yields.
        let mut given: HashMap<usize, (Vec<Span>, Vec<Span>, bool)> = HashMap::new();
        for (&at, &value) in return_values.iter().filter(|(at, _)| !return_none.contains(*at)) {
            functions.around(at).map(|function| given.entry(function).or_default().0.push(value));
        }
        for &at in &yields {
            functions.around(at).map(|function| given.entry(function).or_default().2 = true);
        }
        for &(start, _) in entered.keys() {
            functions.around((start, start + 1)).map(|function| given.entry(function).or_default());
        }
        for &value in &yielded {
            functions.around(value).map(|function| given.entry(function).or_default().1.push(value));
        }
        let mut written_lists: HashMap<usize, Vec<(&str, &str)>> = HashMap::new();
        for (at, position, of) in nth_types {
            if let Some(function) = functions.around(at) {
                given.entry(function).or_default();
                written_lists.entry(function).or_default().push((position, of));
            }
        }
        // A function's own list of values: the holder of the rows taking them out one by one, named by the function and ending with '/'.
        let own = |definition: usize| format!("{}.{}/", symbols[definition].container.as_deref().unwrap_or(""), symbols[definition].name);
        let mut made: Vec<(usize, String)> = Vec::new();
        for (function, (mut returned, mut yielded, generates)) in given {
            let positions = written_lists.remove(&function);
            let function = functions.spans[function];
            let Some(&definition) = first_at.get(&function).or_else(|| first_at.get(function_parent.get(&function)?)) else { continue };
            if shape[definition].1 {
                continue;
            }
            returned.sort_unstable();
            yielded.sort_unstable();
            if let Some(&(member, of)) = entered.get(&function) {
                if let Some(of) = of.map(str::to_string).or_else(|| agreed(&yielded)) {
                    typed.push(Typed { holder: own(definition), name: member.to_string(), of, rank: 0 });
                    made.push((definition, own(definition)));
                }
                continue;
            }
            if let Some(positions) = positions {
                typed.extend(positions.into_iter().map(|(position, of)| Typed { holder: own(definition), name: position.to_string(), of: of.to_string(), rank: 0 }));
                made.push((definition, own(definition)));
                continue;
            }
            if generates || returns_written.contains(&function) || symbols[definition].returns.is_some() {
                continue;
            }
            let lists: Vec<Vec<Span>> = returned
                .iter()
                .filter_map(|value| {
                    let list = value_lists.get(value)?;
                    let mut walker = list.walk();
                    Some(list.named_children(&mut walker).filter(|one| !one.is_extra()).map(span).collect())
                })
                .collect();
            if lists.is_empty() {
                made.extend(agreed(&returned).map(|of| (definition, of)));
            } else if lists.len() == returned.len() && lists.iter().all(|list| list.len() == lists[0].len()) {
                for (position, name) in POSITIONS.iter().enumerate().take(lists[0].len()) {
                    let of = agreed(&lists.iter().map(|list| list[position]).collect::<Vec<_>>());
                    typed.extend(of.map(|of| Typed { holder: own(definition), name: name.to_string(), of, rank: 0 }));
                }
                made.push((definition, own(definition)));
            }
        }
        for (definition, of) in made {
            symbols[definition].returns = Some(of);
        }
        // The value a name holds: what is assigned to it, or the value at its position in a list of values. A value read from the name itself (`self.x = self.x.next`, the path `itself`) says nothing.
        let held = |places: &[usize], itself: &str| -> Option<String> {
            let mut one: Option<String> = None;
            for at in places {
                let (value, position) = match (valued_at.get(at), split_at.get(at)) {
                    (Some(&(value, false)), _) if !entered_at.contains_key(at) => (value, None),
                    (None, Some(&(None, position, From::Value(value)))) => (value, Some(position)),
                    _ => continue,
                };
                let list = value_lists.get(&value).filter(|_| position.is_some());
                let taken = list.and_then(|list| {
                    let mut walker = list.walk();
                    let one = list.named_children(&mut walker).find(|one| tuple_nth(*one) == position && !one.is_extra());
                    one.map(span)
                });
                let (value, position) = if list.is_some() { (taken?, None) } else { (value, position) };
                if empty_value(value) {
                    continue;
                }
                let Some(of) = path(value).filter(|of| !of.strip_prefix(itself).is_some_and(|rest| rest.is_empty() || rest.starts_with(['.', '[']))) else { continue };
                let of = match position {
                    None => of,
                    Some(position) if of.contains('/') => format!("{of}.{position}"),
                    Some(position) => format!("{of}/{position}"),
                };
                if one.as_ref().is_some_and(|one| *one != of) {
                    return None;
                }
                one = Some(of);
            }
            one
        };
        // A property written in the class body is left out: its value may be a descriptor (`x = relationship()`), and reading the property gives what that hands out.
        for (&(holder, name), places) in &field_places {
            let places: Vec<usize> = places.iter().copied().filter(|at| !scope_of.contains_key(at)).collect();
            let known = |row: &Typed| row.holder == definitions[holder].name && row.name == name;
            if typed.iter().any(|row| known(row) && !row.of.is_empty()) {
                continue;
            }
            if let (Some(of), Some(row)) = (held(&places, &format!("@this/{name}")), typed.iter_mut().find(|row| known(row))) {
                row.of = of;
            }
        }
        for d in definitions.iter().filter(|d| d.kind == "variable" && bound.get(&(None, d.name)).is_some_and(|&(_, name_at)| name_at == d.name_at) && !typed_at.contains_key(&d.name_at)) {
            let places = multi_bound.get(&(None, d.name)).cloned().unwrap_or_else(|| vec![d.name_at]);
            typed.extend(held(&places, &format!("/{}", d.name)).map(|of| Typed { holder: String::new(), name: d.name.to_string(), of, rank: 0 }));
        }
    }
    // Top-level variables holding a call's value (`Role::ValuedHeld`), written only one way and without a written type.
    for d in definitions.iter().filter(|d| held_values.contains(&d.name_at) && !typed_at.contains_key(&d.name_at) && !multi_bound.contains_key(&(None, d.name))) {
        let Some(&(value, false)) = valued_at.get(&d.name_at) else { continue };
        let Some(call) = source(value).and_then(|name| call_index.get(&name)).map(|&call| &calls[call]) else { continue };
        let path = |start: &str| format!("{start}.{}{}()", call.field.as_deref().map_or(String::new(), |field| format!("{field}.")), call.name);
        let of = match (call.target, call.value, call.via.as_deref(), call.receiver.as_deref()) {
            (Some(target), ..) => value_type(&symbols, call, target).filter(|of| !of.starts_with(['<', '@'])).map(str::to_string),
            (None, None, Some(""), None) => call.field.as_ref().map(|field| format!(".{field}.{}()", call.name)),
            (None, None, Some(via), None) => Some(path(via)),
            (None, None, None, Some(receiver)) if !call.lexical && call.field.is_none() => Some(format!(".{receiver}.{}()", call.name)),
            _ => None,
        };
        if let Some(of) = of {
            typed.push(Typed { holder: String::new(), name: d.name.to_string(), of, rank: 0 });
        }
    }
    // For each container written in rows other files read (properties, ancestors, top-level variables, return types), write a row that takes out its element. The holder is the container's text and the name is the step.
    // Containers used only inside functions are not written. Their elements were resolved when calls were read, and writing them would make a body-only edit change rows other files read.
    let mut open: Vec<&str> = typed.iter().map(|row| row.of.as_str()).chain(symbols.iter().filter_map(|symbol| symbol.returns.as_deref())).filter_map(|of| Some(*inside.get_key_value(of)?.0)).collect();
    while let Some(of) = open.pop() {
        // Fields holding unreadable containers are not written.
        for &(step, inner) in inside[of].iter().filter(|step| inside.contains_key(step.1) || !vessels.contains(step.1)) {
            typed.push(Typed { holder: of.to_string(), name: step.to_string(), of: inner.to_string(), rank: 0 });
            open.extend(inside.get_key_value(inner).map(|(&inner, _)| inner));
        }
    }
    typed.sort();
    typed.dedup();
    // Type names written in parameter and argument types are resolved through the same package like other type names (`unbound`).
    for written in &wanted_types {
        let base = written.trim_start_matches(['-', '^', '&']).split(['<', '[', '.']).next().unwrap_or("");
        if base.starts_with(|c: char| c.is_ascii_uppercase()) && !types_named.get(base).is_some_and(|found| found.iter().any(|(_, d)| d.is_some())) {
            unbound.insert(base.to_string());
        }
    }
    let ns_exports: Vec<(String, usize)> = ns_export_at.into_iter().filter_map(|(ns, at)| Some((ns.to_string(), *symbol_at.get(&at)?))).collect();
    Structure {
        called,
        symbols,
        calls,
        typed,
        imports,
        package: package.map(str::to_string),
        unbound,
        export_equals: export_equals.into_iter().map(str::to_string).collect(),
        export_aliases: export_aliases.into_iter().map(|(a, f, m)| (a.to_string(), f.to_string(), m.to_string())).collect(),
        ns_exports,
        broken: tree.root_node().has_error(),
    }
}

/// The type of the value `call` returned when it calls definition `target` of the same file: the type argument it writes if that is what the definition returns, or the definition's return type.
fn value_type<'a>(symbols: &'a [Symbol], call: &'a Call, target: usize) -> Option<&'a str> {
    let symbol = &symbols[target];
    // Which overload the call means, and whether its first argument is a class, are left to the query.
    if matches!(symbol.passes, 4 | 5) {
        return None;
    }
    match call.arg.as_deref().and_then(|arg| arg.strip_prefix('<')).filter(|_| matches!(symbol.passes, 2 | 3)) {
        Some(written) => Some(written.trim_end_matches('>')).filter(|of| symbol.passes == 2 && !of.is_empty()),
        None => symbol.returns.as_deref(),
    }
}

/// A written Java type as overload resolution by argument type compares it (`Symbol::accepts` with `param`, `Call::args` without). Whitespace and type annotations are dropped.
/// A type variable (`variable` gives Some, with its first bound if it has one) is that bound, erased once more, or java.lang.Object (JLS 4.6).
/// In a parameter type:
/// - Type arguments that are all `?`, or type variables the method declares without a bound (bare, or after `? extends`/`? super`), are dropped: inference fits any parameterization to them.
/// - A type variable of an enclosing type, or a bounded one in the type arguments, makes the type start with `^` and its arguments dropped:
///   what it accepts depends on the receiver's type arguments or the bound, which are not read, so `overload.rs` reads only what its erasure rules out.
/// Other type arguments are kept as written; `overload.rs` then requires the same text. None for what is not read: an annotation with arguments, an intersection, a broken text.
pub(crate) fn erased(written: &str, variable: &dyn Fn(&str) -> Option<(Option<String>, bool)>, depth: usize, param: bool) -> Option<String> {
    let mut plain = String::new();
    let mut chars = written.chars().filter(|c| !c.is_whitespace()).peekable();
    while let Some(c) = chars.next() {
        if c == '@' {
            while chars.next_if(|c| c.is_alphanumeric() || "_$.".contains(*c)).is_some() {}
            if chars.peek() == Some(&'(') {
                return None;
            }
            continue;
        }
        plain.push(c);
    }
    let core = plain.trim_end_matches("[]");
    let dims = &plain[core.len()..];
    if core.is_empty() || core.contains('&') {
        return None;
    }
    let (base, args) = match core.find('<') {
        Some(at) if core.ends_with('>') => (&core[..at], &core[at + 1..core.len() - 1]),
        Some(_) => return None,
        None => (core, ""),
    };
    if let Some((bound, own)) = variable(base) {
        let bound = match bound {
            Some(bound) if depth == 0 => erased(&bound, variable, 1, param)?,
            _ => "java.lang.Object".to_string(),
        };
        let mark = if param && !own && !bound.starts_with('^') { "^" } else { "" };
        return Some(format!("{mark}{bound}{dims}"));
    }
    if !param {
        return Some(plain);
    }
    let (mut depth, mut start, mut free) = (0, 0, true);
    for (at, c) in args.char_indices().chain([(args.len(), ',')]) {
        match c {
            '<' => depth += 1,
            '>' => depth -= 1,
            ',' if depth == 0 => {
                let arg = &args[start..at];
                let of = arg.strip_prefix("?extends").or_else(|| arg.strip_prefix("?super")).unwrap_or(arg);
                free &= arg == "?" || variable(of) == Some((None, true));
                start = at + 1;
            }
            _ => {}
        }
    }
    // Whitespace is gone, so `? extends T` reads `?extendsT`.
    let words = args.replace("?extends", "?,").replace("?super", "?,");
    let open = words.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')).any(|word| variable(word).is_some());
    Some(if args.is_empty() || free { format!("{base}{dims}") } else if open { format!("^{base}{dims}") } else { format!("{base}<{args}>{dims}") })
}

/// Whether a method taking `arity` (`Symbol::arity`) accepts a call with `given` arguments. Unknown on either side accepts.
pub(crate) fn fits(arity: Option<i64>, given: Option<usize>) -> bool {
    match (arity, given.map(|given| given as i64)) {
        (Some(arity), Some(given)) if arity >= 0 => arity == given,
        (Some(arity), Some(given)) => given >= -arity - 1,
        _ => true,
    }
}

/// Whether a syntax error lies outside the spans in `allowed`. Descends only into nodes that contain an error.
fn broken_outside(node: Node, allowed: &HashSet<Span>) -> bool {
    if allowed.contains(&span(node)) {
        return false;
    }
    if node.is_error() || node.is_missing() {
        return true;
    }
    let mut walker = node.walk();
    let children: Vec<Node> = node.children(&mut walker).filter(|child| child.has_error()).collect();
    children.into_iter().any(|child| broken_outside(child, allowed))
}

/// Turns what was read from one Python file into the form that goes into the graph.
/// - A module exports every name bound at the file's top level. Names imported at the top level are the module's names too and are recorded as re-exports.
/// - `import a.b.c` is recorded as importing a, a.b and a.b.c whole. The name used is the dotted name as is (`a.b.c.f()`).
/// - A call through an imported name (`m.f()`, `a.b.f()`) is recorded as importing f under the name `m.f`. Then the import link follows through to the definition.
///   If m was imported with `from p import m`, it may be submodule p.m. It is recorded as f of that module. If it is not a module, it does not resolve and there is no link.
fn python_facts(read: Structure) -> Facts {
    let Structure { mut symbols, mut calls, mut typed, imports: read, broken, .. } = read;
    let mut imports: Vec<Import> = Vec::new();
    let mut exports: Vec<Export> = Vec::new();
    // Name used inside this file -> import string of the module it points to. For an imported name, the string as if that name were a submodule.
    let mut modules: HashMap<String, String> = HashMap::new();
    let below = |module: &str, name: &str| if module.ends_with('.') { format!("{module}{name}") } else { format!("{module}.{name}") };
    let again = |name: &str, spec: &str, there: &str| Export { name: name.to_string(), local: None, from: Some((spec.to_string(), there.to_string())) };
    for import in read {
        let Imported { module, name, alias, top } = import;
        match (name.as_deref(), alias) {
            (None, Some(alias)) => {
                exports.extend(top.then(|| again(&alias, &module, "*")));
                modules.insert(alias.clone(), module.clone());
                imports.push(Import { spec: module, name: "*".to_string(), local: alias });
            }
            (None, None) => {
                // The bound name is the first word. The modules after it are read as properties of that name.
                let mut spec = String::new();
                for part in module.split('.') {
                    spec = if spec.is_empty() { part.to_string() } else { format!("{spec}.{part}") };
                    exports.extend((top && !spec.contains('.')).then(|| again(&spec, &spec, "*")));
                    modules.insert(spec.clone(), spec.clone());
                    imports.push(Import { spec: spec.clone(), name: "*".to_string(), local: spec.clone() });
                }
            }
            (Some("*"), _) => {
                exports.extend(top.then(|| again("*", &module, "*")));
                imports.push(Import { spec: module, name: "*".to_string(), local: String::new() });
            }
            (Some(name), alias) => {
                let local = alias.unwrap_or_else(|| name.to_string());
                exports.extend(top.then(|| again(&local, &module, name)));
                modules.insert(local.clone(), below(&module, name));
                imports.push(Import { spec: module, name: name.to_string(), local });
            }
        }
    }
    exports.extend(outermost(&symbols));
    // In a dotted name (`a.b.f`), find the longest matching imported name, read the remaining words as submodules, and record the last word as imported from that module under its name.
    let mut dotted: BTreeSet<String> = BTreeSet::new();
    for call in &mut calls {
        // A call through properties of an unbound name (`a.b.f()`) records the object as a dotted name. Queries follow it both as properties of an imported variable and as a module.
        if call.via.as_deref() == Some("") && call.target.is_none() && call.value.is_none() && call.field.as_ref().is_some_and(|field| !field.contains(['[', '('])) {
            (call.receiver, call.via) = (call.field.take(), None);
        }
        dotted.extend(call.receiver.iter().map(|receiver| format!("{receiver}.{}", call.name)));
        // Types written with dots (`x: m.T`) are resolved the same way.
        dotted.extend(call.via.iter().chain(&call.arg).filter(|name| name.contains('.')).cloned());
    }
    dotted.extend(typed.iter().map(|typed| &typed.of).chain(symbols.iter().filter_map(|symbol| symbol.returns.as_ref())).filter(|name| name.contains('.')).cloned());
    // A written type reached through more than an imported module (`util.registry.dml.Insert` with `from .. import util`) is followed name by name, as the path of a value is: the names between may be imports or variables of other files.
    let beyond = |of: &str| {
        let module = of.rmatch_indices('.').find_map(|(at, _)| modules.contains_key(&of[..at]).then_some(at));
        !of.contains(['/', '[', '(']) && module.is_some_and(|at| of[at + 1..].contains('.'))
    };
    typed.iter_mut().map(|typed| &mut typed.of).chain(symbols.iter_mut().filter_map(|symbol| symbol.returns.as_mut())).filter(|of| beyond(of)).for_each(|of| of.insert(0, '/'));
    // Of a value's path (`T/x.m()`) only the type it starts at is a name; an own list of values is none.
    let dotted: BTreeSet<String> = dotted.into_iter().filter_map(|name| name.split_once('/').map_or(Some(name.clone()), |(start, rest)| Some(start.to_string()).filter(|start| !rest.is_empty() && start.contains('.')))).collect();
    for name in dotted {
        let found = name.rmatch_indices('.').map(|(at, _)| at).find_map(|at| Some((modules.get(&name[..at])?, at)));
        if let Some((module, at)) = found {
            let (rest, last) = name[at..].rsplit_once('.').unwrap_or(("", ""));
            imports.push(Import { spec: format!("{module}{rest}"), name: last.to_string(), local: name.clone() });
        }
    }
    imports.sort();
    imports.dedup();
    exports.sort();
    exports.dedup();
    Facts { unreadable: broken, symbols, calls, typed, imports, exports }
}

/// One export row per definition bound at the file's top level.
fn outermost(symbols: &[Symbol]) -> impl Iterator<Item = Export> + '_ {
    symbols.iter().filter(|symbol| symbol.binding == Some(Binding::Module)).map(|symbol| Export { name: symbol.name.clone(), local: Some(symbol.name.clone()), from: None })
}

/// Turns what was read from one file of a language where one import brings in a whole package (Go) into the form that goes into the graph.
/// - The imported name is always "*". The name used inside this file is recorded as written only when written (an alias, `.`, `_`).
///   When not written, it is the name the imported package chose for itself, which this file alone cannot tell.
/// - The package the file belongs to is written as one export row. Its name is empty and its in-file name is the package name.
/// - Top-level definitions of the package are exported whether or not they start with an uppercase letter. Other files of the same package use them without importing.
/// - A bare call of a name not bound in this file is recorded as importing that name with an empty-path import. One row per name, placed after the whole-package rows.
///   That name was defined by another file of the same package, brought in by a dot import, or is predeclared. The index tells which by looking at the package's files (`scope` in `index.rs`).
/// - A call through a single name not bound in this file (`p.X()`) is also recorded as an empty-path import. The imported name is X and the name used inside this file is `p.X`.
///   Which import's package p is cannot be told from this file alone. An import without an alias needs the `package` clause of the imported folder. The index sorts that out too.
/// - Written type names (`T`, `p.T`) and the holders of methods attached to types this file does not define are recorded in the same kind of row. Walks that follow types find the defining file through that row.
/// - The name x of a call through a name not bound in this file (`x.M()`, `x.f.M()`) is recorded in the same kind of row. If it is a variable another file of the same package declares, walks find the declaring file through that row.
///   Names that look like the names of packages this file imports are not recorded. Code that also declares such a name at the package top level does not compile.
///   97% of unbound object names were such names (16,292 of 16,846 across six repositories). Recording them would only add rows that never resolve.
///   ponytail: the name of an import without an alias is guessed from the last path segment. If the imported package's `package` clause names something else (yaml for `go-yaml`), one more row under that name is written, and that row does not resolve.
/// - A file the build the index reads leaves out (`aside`) writes only its package row and does not export its top-level definitions. In that build other files do not see those names.
///   If files defining the same name are split by build constraints (`x_linux`, `x_windows`), links go to the one file left in that build.
///   Empty-path imports are not written either. In the build that includes that file (windows), the name may belong to another file (`x_windows`), but writing it would link to the file left in the build the index reads (`x_linux`).
///   Definitions and calls, whole-package rows, and links to definitions in the same file are written as is.
fn package_facts(read: Structure, aside: bool) -> Facts {
    let Structure { mut symbols, mut calls, typed, imports: read, package, broken, .. } = read;
    // The type written on a variable is not the type of the value of calling that variable. The value of calling a variable of a named function type (type F func() *T) is T, not F.
    // What is left on variables without written types was read separately by the rules as the type of the called value, so it stays (@returns.imported in rules).
    // A row of rank MADE is not a written type: the value of calling a variable declared from a call is still read (sync.OnceValue).
    let annotated: HashSet<&str> = typed.iter().filter(|row| row.holder.is_empty() && row.rank != MADE).map(|row| row.name.as_str()).collect();
    symbols.iter_mut().filter(|symbol| symbol.kind == "variable" && annotated.contains(symbol.name.as_str())).for_each(|symbol| symbol.returns = None);
    // Names that look like names of packages this file imports: the alias, or without one, the last path segment. If the last segment is a version (v2), the segment before it.
    let named: HashSet<String> = read
        .iter()
        .map(|import| {
            let mut parts = import.module.rsplit('/');
            let last = parts.next().unwrap_or_default();
            let version = last.len() > 1 && last.starts_with('v') && last[1..].bytes().all(|digit| digit.is_ascii_digit());
            import.alias.clone().unwrap_or_else(|| if version { parts.next().unwrap_or(last) } else { last }.to_string())
        })
        .collect();
    // A call through a variable of another package (`p.X.M()`) has an empty holder and a path starting with `p.X`. If p looks like an imported package's name, `p.X` is moved to via like another package's type name.
    // Walks find that name through the same row as type names and climb to the variable's type, recorded as the variable's ancestor (@extends in rules).
    for call in calls.iter_mut().filter(|call| call.via.as_deref() == Some("")) {
        let Some(path) = call.field.take() else { continue };
        let mut parts = path.splitn(3, '.');
        match (parts.next(), parts.next(), parts.next()) {
            // Indexing right after an imported name (p.X[i]) has the same text as a type with type arguments (p.F[T]). Which it is cannot be told here, so it is not read.
            (Some(package), Some(_), Some(rest)) if named.contains(package) && rest.split('.').next() == Some(EACH) => call.via = None,
            (Some(package), Some(name), rest) if named.contains(package) => (call.via, call.field) = (Some(format!("{package}.{name}")), rest.map(str::to_string)),
            _ => call.field = Some(path),
        }
    }
    let mut imports: Vec<Import> = read.into_iter().map(|import| Import { spec: import.module, name: "*".to_string(), local: import.alias.unwrap_or_default() }).collect();
    imports.sort();
    imports.dedup();
    let mut asked: BTreeSet<Import> = BTreeSet::new();
    for call in calls.iter().filter(|_| !aside) {
        // That name of a call through an unbound name. Through a field, the first segment of the path (via with an empty holder).
        let through = call.receiver.as_deref().or_else(|| call.field.as_deref().filter(|_| call.via.as_deref() == Some("")).and_then(|field| field.split('.').next()));
        if let Some(name) = through.filter(|name| !named.contains(*name)) {
            asked.insert(Import { spec: String::new(), name: name.to_string(), local: name.to_string() });
        }
        let local = match &call.receiver {
            Some(receiver) => format!("{receiver}.{}", call.name),
            None if call.lexical && call.target.is_none() => call.name.clone(),
            None => continue,
        };
        asked.insert(Import { spec: String::new(), name: call.name.clone(), local });
    }
    // Written type names and holders of methods attached to types this file does not define are also looked up in the package. For another package's type (p.T) the imported name is T.
    // The holder's row is the path from the file defining that type back to this file's methods (SIBLING in `query.rs`). So it is written even for files that use the type name nowhere else.
    // ponytail: holders of methods attached to a type with the same name as one defined inside a function are not written. This is to filter out methods written on interfaces inside functions. Such methods are not linked from other files.
    let defined = |name: &str, inner: bool| symbols.iter().any(|symbol| symbol.name == name && (symbol.binding == Some(Binding::Module) || (inner && symbol.binding == Some(Binding::Local))));
    let written = calls.iter().flat_map(|call| call.via.iter().chain(&call.arg)).chain(typed.iter().map(|typed| &typed.of)).chain(symbols.iter().filter_map(|symbol| symbol.returns.as_ref()));
    let held = symbols.iter().filter(|symbol| symbol.binding == Some(Binding::Member)).filter_map(|symbol| symbol.container.as_ref());
    for name in written.filter(|name| !defined(name, false)).chain(held.filter(|name| !defined(name, true))).filter(|name| !aside && !name.is_empty()) {
        asked.insert(Import { spec: String::new(), name: name.rsplit('.').next().unwrap_or(name).to_string(), local: name.clone() });
    }
    // Types written as containers, anonymous structs or lists of results are not names to look up in the package. The row recording the element type gives that name.
    // Another name given to a type of the same package (`type A = T`) is also written as a row importing T under the name A. It is the path from the file defining T back to methods written on A (SIBLING, RENAMED in `query.rs`).
    // Types written as A inside this file also resolve to T through that row. Names given to another package's type (`= p.T`) cannot have methods, so they are not written.
    asked.extend(typed.iter().filter(|typed| typed.rank == SAME && !aside && !typed.of.contains('.')).map(|typed| Import { spec: String::new(), name: typed.of.clone(), local: typed.holder.clone() }));
    asked.retain(|import| !import.local.contains(['[', '{', '(', ' ']));
    imports.extend(asked);
    let mut exports: Vec<Export> = package.map(|package| Export { name: String::new(), local: Some(package), from: None }).into_iter().chain(outermost(&symbols).filter(|_| !aside)).collect();
    exports.sort();
    exports.dedup();
    Facts { unreadable: broken, symbols, calls, typed, imports, exports }
}

/// Turns what was read from one file of a language where one import brings in one type or one package (Java) into the form that goes into the graph.
/// - The import row's path (spec) is the written name as is. If static, `static ` is prepended; if a `*` ends it, `.*` is appended (`static a.b.C.m`, `a.b.*`).
/// - Without a trailing `*`, the imported name and the in-file name are the last segment (C of `import a.b.C`, m of `import static a.b.C.m`). With one, the imported name is "*" and the in-file name is empty.
/// - The package the file belongs to is written as one export row. Its name is empty and its in-file name is the package name. A file without a package clause (the unnamed package) has no such row.
/// - Top-level types (definitions with no enclosing definition that are not methods or constructors) are exported and bound at the file's top level. Other files' imports find the file by that name.
///   In importing files, `new T()` and `T.f()` link like calls of an imported name and of an imported class's static member (IMPORTED, THROUGH_HOLDER in query.rs).
///   `new T()` in the same file is linked while reading the file (`structure`). There is no file-scope binding rule, so a method call `T()` does not link to the type.
/// - Type names this file uses but does not declare (return types included) become import rows with an empty spec, name and local being the name. They are looked up in the same package and star-imported packages (`java_scope` in index.rs).
///   Not written when a single import (static included) names it, since that import comes first (JLS 6.4.1), nor for files without a package line.
///   The lookup reads this file's star import rows, so these rows come after them.
/// - A call whose object is a name from a single static import (`X.f()`) loses its object: the name may be a field, and a field obscures a type of the same name (JLS 6.5.2).
fn type_facts(read: Structure) -> Facts {
    let Structure { mut symbols, mut calls, typed, imports: read, package, unbound, broken, .. } = read;
    let mut imports: Vec<Import> = read
        .into_iter()
        .map(|import| {
            let fixed = if import.alias.as_deref() == Some("static") { "static " } else { "" };
            match import.name.as_deref() {
                Some("*") => Import { spec: format!("{fixed}{}.*", import.module), name: "*".to_string(), local: String::new() },
                _ => {
                    let last = import.module.rsplit('.').next().unwrap_or_default().to_string();
                    Import { spec: format!("{fixed}{}", import.module), name: last.clone(), local: last }
                }
            }
        })
        .collect();
    imports.sort();
    imports.dedup();
    let fields: HashSet<&str> = imports.iter().filter(|import| import.spec.starts_with("static ") && import.name != "*").map(|import| import.local.as_str()).collect();
    for call in calls.iter_mut().filter(|call| call.receiver.as_deref().is_some_and(|receiver| fields.contains(receiver))) {
        call.receiver = None;
    }
    // Type names this file uses but does not declare (`unbound`), ancestor and field types, and types to look members up in (via, T of an anonymous class) that this file neither declares nor imports by a single-type import
    // get an import row with an empty spec, resolved in the same package and in packages imported with * (`java_scope` in index.rs).
    // For ancestors and via a dotted name (Outer.Inner) gets a row for its first segment; a first segment starting lowercase is a package and gets no row (`inherited` in query.rs looks it up by package name).
    // Unresolved names are outside the repository (java.lang, libraries; `inherited` in query.rs). Resolution reads this file's * import rows, so these rows go after them.
    if package.is_some() {
        let types: HashSet<&str> = symbols.iter().filter(|symbol| !matches!(symbol.kind.as_str(), "method" | "constructor")).map(|symbol| symbol.name.as_str()).collect();
        let named: HashSet<&str> = imports.iter().map(|import| import.local.as_str()).collect();
        let mut unbound = unbound;
        unbound.extend(
            typed
                .iter()
                .map(|row| &row.of)
                .chain(calls.iter().filter_map(|call| call.via.as_ref()))
                .chain(symbols.iter().filter_map(|symbol| symbol.returns.as_ref()))
                .map(|of| of.split('.').next().unwrap_or_default())
                .filter(|of| of.starts_with(|c: char| !c.is_ascii_lowercase()) && !types.contains(of))
                .map(str::to_string),
        );
        let unnamed: Vec<Import> = unbound.into_iter().filter(|name| !named.contains(name.as_str())).map(|name| Import { spec: String::new(), name: name.clone(), local: name }).collect();
        imports.extend(unnamed);
    }
    // super(...) building a superclass from another file links through a row importing that superclass under the name `super` (IMPORTED in query.rs). Its spec is the single-type import of that name if there is one, else empty.
    // A file may build several superclasses, so there is a row per superclass and the call keeps the superclass's name in `via`; IMPORTED_ONLY matches the two. Dotted names (a.b.C, Outer.Inner) are not linked.
    let mut supers: Vec<Import> = Vec::new();
    for call in calls.iter_mut().filter(|call| call.name == "super" && call.lexical && call.target.is_none()) {
        let Some(of) = call.via.take().filter(|of| !of.contains('.')) else { continue };
        let imported = imports.iter().find(|import| import.local == of && import.name != "*" && !import.spec.starts_with("static ")).map(|import| import.spec.clone());
        if imported.is_some() || package.is_some() {
            supers.push(Import { spec: imported.unwrap_or_default(), name: of.clone(), local: "super".to_string() });
            call.via = Some(of);
        }
    }
    supers.sort_by(|a, b| a.name.cmp(&b.name));
    supers.dedup_by(|a, b| a.name == b.name);
    imports.extend(supers);
    let package = package.map(|package| package.split_whitespace().collect::<String>());
    let outermost = |symbol: &Symbol| symbol.container.is_none() && !matches!(symbol.kind.as_str(), "method" | "constructor");
    symbols.iter_mut().filter(|symbol| outermost(symbol)).for_each(|symbol| symbol.binding = Some(Binding::Module));
    let outer = symbols.iter().filter(|symbol| outermost(symbol));
    let outer = outer.map(|symbol| Export { name: symbol.name.clone(), local: Some(symbol.name.clone()), from: None });
    // A member type is exported under its path from the top-level type (`Outer.Inner`) with its simple name as local. A nested single-type import names that row (`member` in index.rs),
    // and the walk stands on it as on a top-level type. Only a type whose simple name no other type in this file has gets a row, so (file, local) is that type alone.
    // A type inside a method or an anonymous class has no path: each holder up to the top-level type must be a member type.
    let is_type = |symbol: &&Symbol| !matches!(symbol.kind.as_str(), "method" | "constructor");
    let holder = |symbol: &Symbol| -> Option<&Symbol> {
        let container = symbol.container.as_deref()?;
        let around = symbols.iter().filter(is_type).filter(|h| h.name == container && !std::ptr::eq(*h, symbol) && h.line <= symbol.line && symbol.end_line <= h.end_line);
        around.min_by_key(|h| h.end_line - h.line)
    };
    let path = |symbol: &Symbol| -> Option<String> {
        let (mut at, mut path) = (symbol, symbol.name.clone());
        while !outermost(at) {
            if !matches!(at.binding, Some(Binding::Member | Binding::Static)) {
                return None;
            }
            at = holder(at)?;
            path = format!("{}.{path}", at.name);
        }
        Some(path)
    };
    let alone = |symbol: &Symbol| symbols.iter().filter(is_type).filter(|other| other.name == symbol.name).count() == 1;
    let members = symbols.iter().filter(is_type).filter(|symbol| !outermost(symbol) && alone(symbol));
    let members = members.filter_map(|symbol| Some(Export { name: path(symbol)?, local: Some(symbol.name.clone()), from: None }));
    let mut exports: Vec<Export> = package.map(|package| Export { name: String::new(), local: Some(package), from: None }).into_iter().chain(outer).chain(members).collect();
    exports.sort();
    exports.dedup();
    Facts { unreadable: broken, symbols, calls, typed, imports, exports }
}

/// Reads imports and exports. Returns (whether there was a syntax error, imports, exports).
fn modules(path: &Path, source: &str) -> (bool, Vec<Import>, Vec<Export>) {
    let Ok(source_type) = SourceType::from_path(path) else { return (true, Vec::new(), Vec::new()) };
    let allocator = Allocator::default();
    let parsed = oxc_parser::Parser::new(&allocator, source, source_type).parse();
    let record = &parsed.module_record;

    let mut imports: Vec<Import> = record
        .import_entries
        .iter()
        .map(|entry| {
            let name = match &entry.import_name {
                ImportImportName::Name(name) => name.name.as_str(),
                ImportImportName::Default(_) => "default",
                _ => "*",
            };
            Import { spec: entry.module_request.name.to_string(), name: name.to_string(), local: entry.local_name.name.to_string() }
        })
        .collect();
    let file_only = |spec: &str, name: &str| Import { spec: spec.to_string(), name: name.to_string(), local: String::new() };
    for (spec, requests) in &record.requested_modules {
        if requests.iter().any(|request| request.is_import) && !imports.iter().any(|import| import.spec == spec.as_str()) {
            imports.push(file_only(spec.as_str(), ""));
        }
    }
    // ponytail: only import("text") is looked at. require() and import() given a variable are not.
    for dynamic in &record.dynamic_imports {
        let written = dynamic.module_request.source_text(source);
        if let Some(spec) = written.strip_prefix(['\'', '"']).and_then(|rest| rest.strip_suffix(['\'', '"'])) {
            imports.push(file_only(spec, "*"));
        }
    }

    let exported = |name: &ExportExportName| match name {
        ExportExportName::Name(name) => Some(name.name.to_string()),
        ExportExportName::Default(_) => Some("default".to_string()),
        ExportExportName::Null => None,
    };
    let mut exports = Vec::new();
    for entry in &record.local_export_entries {
        let local = match &entry.local_name {
            ExportLocalName::Name(name) | ExportLocalName::Default(name) => Some(name.name.to_string()),
            ExportLocalName::Null => None,
        };
        let Some(name) = exported(&entry.export_name) else { continue };
        // Exporting an imported name as is (import F from './f'; export default F) re-exports from the source file.
        let again = local.as_ref().and_then(|local| record.import_entries.iter().find(|import| import.local_name.name == local.as_str()));
        exports.push(match again {
            Some(import) => {
                let there = match &import.import_name {
                    ImportImportName::Name(name) => name.name.to_string(),
                    ImportImportName::Default(_) => "default".to_string(),
                    _ => "*".to_string(),
                };
                Export { name, local: None, from: Some((import.module_request.name.to_string(), there)) }
            }
            // A value written without a name after export default is a definition named default (rules/javascript.scm).
            None if local.is_none() && name == "default" => Export { name, local: Some("default".to_string()), from: None },
            None => Export { name, local, from: None },
        });
    }
    for entry in &record.indirect_export_entries {
        let (Some(name), Some(request)) = (exported(&entry.export_name), &entry.module_request) else { continue };
        let there = match &entry.import_name {
            ExportImportName::Name(name) => name.name.to_string(),
            _ => "*".to_string(),
        };
        exports.push(Export { name, local: None, from: Some((request.name.to_string(), there)) });
    }
    for entry in &record.star_export_entries {
        if let Some(request) = &entry.module_request {
            exports.push(Export { name: "*".to_string(), local: None, from: Some((request.name.to_string(), "*".to_string())) });
        }
    }
    imports.sort();
    imports.dedup();
    exports.sort();
    exports.dedup();
    (!parsed.diagnostics.is_empty(), imports, exports)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(name: &str, source: &str) -> Facts {
        Extractor::default().extract(Path::new(name), source)
    }

    /// (call name, enclosing definition, line of the linked definition)
    fn calls(facts: &Facts) -> Vec<(&str, Option<&str>, Option<usize>, bool)> {
        let name = |index: usize| facts.symbols[index].name.as_str();
        facts.calls.iter().map(|c| (c.name.as_str(), c.caller.map(name), c.target.map(|t| facts.symbols[t].line), c.lexical)).collect()
    }

    #[test]
    fn bare_calls_link_by_scope_rules() {
        let facts = read(
            "a.ts",
            "import { far } from './far';\n\
             export function top() { helper(); far(); obj.method(); }\n\
             const helper = () => 1;\n\
             function shadow(far: () => void) { far(); }\n\
             function nested() { const helper = () => 2; helper(); }\n\
             class Box { method() { top(); } }\n",
        );
        assert_eq!(
            calls(&facts),
            vec![
                ("helper", Some("top"), Some(3), true),
                // An imported name. Not a definition in the same file.
                ("far", Some("top"), None, true),
                ("method", Some("top"), None, false),
                // A call of the parameter far is not kept.
                ("helper", Some("nested"), Some(5), true),
                ("top", Some("method"), Some(2), true),
            ]
        );
    }

    #[test]
    fn names_bound_again_inside_do_not_link_to_outer_definitions() {
        // Each line binds far again another way. far() inside is not the imported far, so it is not kept.
        let facts = read(
            "a.ts",
            "import { far } from './far';\n\
             function a({ far }: Props) { far(); }\n\
             function b() { const { far } = use(); far(); }\n\
             function c(list: Fn[]) { list.forEach(far => far()); }\n\
             function d(...far: Fn[]) { far(); }\n\
             function e() { try { go(); } catch (far) { far(); } }\n\
             function f(list: Fn[]) { for (const far of list) far(); }\n\
             function g({ far = fallback }: Props) { far(); }\n\
             type Fn = (far: number) => void;\n\
             interface Props { run(far: number): void }\n\
             export function top() { far(); }\n",
        );
        // Calls of destructured names (lines 2 and 3) are kept with the destructured value as their object. A call with an object is not linked as an imported name (src/query.rs).
        let kept: Vec<_> = facts.calls.iter().filter(|call| call.name == "far").map(|call| (call.line, call.via.is_some() || call.value.is_some())).collect();
        assert_eq!(kept, vec![(2, true), (3, true), (11, false)], "only far called at the outermost level is the imported far");

        // Calling a named function expression's name inside it calls itself.
        let facts = read("a.ts", "import { walk } from './walk';\n(function walk(n: number) { if (n) walk(n - 1); })(3);\nwalk();\n");
        assert_eq!(calls(&facts), vec![("walk", Some("walk"), Some(2), true), ("walk", None, None, true)]);
    }

    #[test]
    fn reads_definition_kinds_and_bindings() {
        let facts = read(
            "a.ts",
            "export function f(a: string): void;\n\
             export function f(a: any) {}\n\
             export class C { m() {} static m(): void; static m() {} }\n\
             interface I { go(): void }\n\
             type T = string;\n\
             enum E { A }\n\
             function outer() { function inner() {} }\n\
             const o = { key: () => 1 };\n\
             class D { save = async () => {}; count = 1; }\n",
        );
        let got: Vec<_> =
            facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.container.as_deref(), s.binding, s.line)).collect();
        assert_eq!(
            got,
            vec![
                ("f", "function", None, Some(Binding::Module), 1),
                ("f", "function", None, Some(Binding::Module), 2),
                ("C", "class", None, Some(Binding::Module), 3),
                ("m", "method", Some("C"), Some(Binding::Member), 3),
                // static: even a declaration that writes overloads is called on the class name.
                ("m", "method", Some("C"), Some(Binding::Static), 3),
                ("m", "method", Some("C"), Some(Binding::Static), 3),
                ("I", "interface", None, Some(Binding::Type), 4),
                // A method written on an interface is a member of that interface.
                ("go", "method", Some("I"), Some(Binding::Member), 4),
                ("T", "type", None, None, 5),
                ("E", "enum", None, None, 6),
                ("outer", "function", None, Some(Binding::Module), 7),
                ("inner", "function", Some("outer"), Some(Binding::Local), 7),
                // A top-level variable is a definition. Functions of the object held there are members of that variable.
                ("o", "variable", None, Some(Binding::Module), 8),
                ("key", "function", Some("o"), Some(Binding::Static), 8),
                ("D", "class", None, Some(Binding::Module), 9),
                // A function held in a class property is a method. A non-function property is not a definition.
                ("save", "method", Some("D"), Some(Binding::Member), 9),
            ]
        );
        // Variables inside functions are not definitions. A function held in an object inside an object is a member of the type named by the path to that object.
        let facts = read("a.ts", "function f() { const local = wrap(g); }\nexport const o = { deep: { key: () => 1 } };\nlet later;\n");
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.container.as_deref(), s.binding)).collect();
        assert_eq!(
            got,
            vec![
                ("f", "function", None, Some(Binding::Module)),
                ("o", "variable", None, Some(Binding::Module)),
                ("key", "function", Some("o.deep"), Some(Binding::Member)),
                ("later", "variable", None, Some(Binding::Module)),
            ]
        );
        let facts = read("a.js", "class D { save = () => {}; count = 1; }\n");
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.container.as_deref())).collect();
        assert_eq!(got, vec![("D", "class", None), ("save", "method", Some("D"))]);
    }

    #[test]
    fn calls_of_variables_holding_values_link_only_for_top_level_variables() {
        let facts = read(
            "a.tsx",
            "import { memo } from 'react';\n\
             const Card = memo(() => { helper(); return null; });\n\
             function helper() {}\n\
             export const Page = () => { const inner = wrap(helper); inner(); Card(); return <Card />; };\n",
        );
        assert_eq!(
            calls(&facts),
            vec![
                // A call inside a variable's value is a call inside that variable.
                ("memo", Some("Card"), None, true),
                ("helper", Some("Card"), Some(3), true),
                ("wrap", Some("Page"), None, true),
                // A call of the variable inner inside a function is not kept.
                ("Card", Some("Page"), Some(2), true),
                ("Card", Some("Page"), Some(2), true),
            ]
        );
    }

    #[test]
    fn calls_through_an_object_link_to_members_of_the_definition_it_points_to() {
        let facts = read(
            "a.ts",
            "import * as ns from './ns';\nimport { Far } from './far';\n\
             export class Box {\n\
               open() { this.close(); this.missing(); [1].map(() => this.close()); }\n\
               close() { function loose(this: any) { this.close(); } }\n\
               static make() { this.open(); return new Box(); }\n\
               later = () => this.open();\n\
               static open() { Box.open(); }\n\
               static borrowed(this: Other) { this.open(); }\n\
             }\n\
             export const tools = { cut() { this.paste(); }, paste: () => 1 };\n\
             export function use(box: Box, ns2: any) {\n\
               Box.make(); tools.cut(); tools.missing(); box.open(); ns.far(); Far.build(); new ns.Thing();\n\
               function shadow(ns: any, tools: any) { ns.far(); tools.cut(); }\n\
             }\n",
        );
        let found: Vec<_> = facts
            .calls
            .iter()
            .filter(|call| !call.lexical)
            .map(|call| (call.line, call.name.as_str(), call.target.map(|t| facts.symbols[t].line), call.receiver.as_deref()))
            .collect();
        assert_eq!(
            found,
            vec![
                // this is the method's class, inside arrow functions too. Members not in that class are not linked.
                (4, "close", Some(5), None),
                (4, "missing", None, None),
                (4, "map", None, None),
                (4, "close", Some(5), None),
                // A function defines this anew. What it is is unknown.
                (5, "close", None, None),
                // this and the class name inside a static method are the class. Linked to the static method (line 8), not the same-named instance method (line 4).
                (6, "open", Some(8), None),
                (7, "open", Some(4), None),
                (8, "open", Some(8), None),
                // If the type of this is written as a parameter, this is that type. Not linked to the class's members.
                (9, "open", None, None),
                // Inside an object's method, this is that object.
                (11, "paste", Some(11), None),
                // Classes and objects in the same file link to members called directly on their names. The parameter box is unknown without a type.
                (13, "make", Some(6), None),
                (13, "cut", Some(11), None),
                (13, "missing", None, None),
                (13, "open", None, None),
                // Names not bound in this file are recorded as objects. If imported, they are linked through imports.
                (13, "far", None, Some("ns")),
                (13, "build", None, Some("Far")),
                (13, "Thing", None, Some("ns")),
                // A name bound again in an inner scope is not an imported name.
                (14, "far", None, None),
                (14, "cut", None, None),
            ]
        );
        // A member called through a whole-module import name is recorded as importing that name.
        let through: Vec<_> = facts.imports.iter().filter(|import| import.local.contains('.')).map(|i| (i.spec.as_str(), i.name.as_str(), i.local.as_str())).collect();
        assert_eq!(through, vec![("./ns", "Thing", "ns.Thing"), ("./ns", "far", "ns.far")]);

        // If a variable has a written type, that type decides its members. Not linked to functions held in the object.
        let facts = read("a.ts", "const typed: Shape = { run() {} };\nconst plain = { run() {} };\ntyped.run();\nplain.run();\n");
        let found: Vec<_> = facts.calls.iter().map(|call| (call.line, call.target.map(|t| facts.symbols[t].line))).collect();
        assert_eq!(found, vec![(3, None), (4, Some(2))]);
    }

    #[test]
    fn types_written_on_objects_are_recorded_on_calls() {
        let facts = read(
            "a.ts",
            "import { Repo } from './repo';\nimport { client } from './client';\n\
             class Base { shared() {} }\n\
             export class Service extends Base {\n\
               private cache: Cache<string>;\n  static pool: Pool;\n  log = noop;\n\
               constructor(private readonly repo: Repo, plain: Repo) { super(); plain.find(); }\n\
               run(input: Request, other?: Repo) {\n\
                 this.shared(); this.run(); this.repo.find(); this.cache.get(); super.shared();\n\
                 input.parse(); other.find(); new Repo().find(); client.send();\n\
                 const made = new Repo(); made.find(); let later: Base; later.shared();\n\
                 function inner(input: Repo, Made: any) { input.find(); new Made().find(); }\n\
               }\n\
               static build() { this.shared(); this.pool.take(); }\n\
             }\n\
             const top = new Service(); top.run();\nexport default new Service();\n\
             interface Port extends Wide, Other<string> { send(): void }\n",
        );
        let found: Vec<_> = facts
            .calls
            .iter()
            .filter(|call| !call.lexical)
            .map(|call| (call.line, call.name.as_str(), call.target.is_some(), call.via.as_deref(), call.field.as_deref(), call.receiver.as_deref()))
            .collect();
        assert_eq!(
            found,
            vec![
                // A parameter with a written type.
                (8, "find", false, Some("Repo"), None, None),
                // If the member of this is not in this class, it is recorded as an instance of this class. If it is, it is linked right away.
                (10, "shared", false, Some("Service"), None, None),
                (10, "run", true, None, None, None),
                // A property of this. The property's type is looked up at query time. super is the name written in extends.
                (10, "find", false, Some("Service"), Some("repo"), None),
                (10, "get", false, Some("Service"), Some("cache"), None),
                (10, "shared", false, Some("Base"), None, None),
                // A parameter with a written type (?: too), an instance created on the spot. Unbound names are recorded as objects.
                (11, "parse", false, Some("Request"), None, None),
                (11, "find", false, Some("Repo"), None, None),
                (11, "find", false, Some("Repo"), None, None),
                (11, "send", false, None, None, Some("client")),
                // Variables inside functions: a value held via new, a written type.
                (12, "find", false, Some("Repo"), None, None),
                (12, "shared", false, Some("Base"), None, None),
                // A name bound again in an inner scope follows the inner type. What is created from a class held in a parameter is not recorded.
                (13, "find", false, Some("Repo"), None, None),
                (13, "find", false, None, None, None),
                // this inside a static method is not an instance. It is the class, and a static member it lacks is looked up in its ancestors from the class name.
                (15, "shared", false, None, None, Some("Service")),
                (15, "take", false, None, None, None),
                // Top-level variables.
                (17, "run", false, Some("Service"), None, None),
            ]
        );
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(
            typed,
            vec![
                // Top-level variables and export default new T().
                ("", "default", "Service"),
                ("", "top", "Service"),
                // An interface can name several ancestors.
                ("Port", "", "Other"),
                ("Port", "", "Wide"),
                // Ancestors and properties of a class. A property whose type is not written as one name (log) records only its name.
                // A static property (pool) is the class's, written after ':' so instances do not read it.
                ("Service", "", "Base"),
                ("Service", ":pool", "Pool"),
                ("Service", "cache", "Cache"),
                ("Service", "log", ""),
                ("Service", "repo", "Repo"),
            ]
        );

        // JavaScript has no place to write types. Only values held via new and extends are read.
        let facts = read("a.js", "class A extends B { x = new C(); y = 1; m() { this.x.f(); } }\nconst top = new A();\n");
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(typed, vec![("", "top", "A"), ("A", "", "B"), ("A", "x", "C"), ("A", "y", "")]);
        let call = facts.calls.iter().find(|call| call.name == "f").unwrap();
        assert_eq!((call.via.as_deref(), call.field.as_deref()), (Some("A"), Some("x")));
    }

    #[test]
    fn object_type_aliases_are_read_like_interface_bodies() {
        let facts = read(
            "a.ts",
            "type Props = { doc: Doc; docs: Doc[]; page: () => Page; loose: any; get(name: string): string; nested: { inner: Inner } };\n\
             type Pair = [Doc, Doc];\n\
             function view({ doc }: Props, props: Props) { doc.save(); props.doc.save(); props.get('a'); }\n",
        );
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        // Properties directly in the object type are the alias's; a property of an object type nested inside (inner) is not.
        assert_eq!(
            typed,
            vec![("Props", "doc", "Doc"), ("Props", "docs", ""), ("Props", "docs[]", "Doc"), ("Props", "loose", ""), ("Props", "nested", ""), ("Props", "page", ""), ("Props", "page()", "Page")]
        );
        // A method written in the alias is its member.
        let get = facts.symbols.iter().find(|symbol| symbol.name == "get").unwrap();
        assert_eq!((get.container.as_deref(), get.binding), (Some("Props"), Some(Binding::Member)));
        let found: Vec<_> = facts.calls.iter().map(|call| (call.name.as_str(), call.via.as_deref(), call.field.as_deref())).collect();
        assert_eq!(found, vec![("save", Some("Props"), Some("doc")), ("save", Some("Props"), Some("doc")), ("get", Some("Props"), None)]);
    }

    #[test]
    fn utility_types_on_parameters_and_variables_read_as_their_first_type_argument() {
        let facts = read(
            "a.ts",
            "function f({ docs }: Pick<Store, 'docs'>, part?: Partial<Repo>, plain: Repo, other: Map<string, Repo>) {\n\
               docs.get(); part.find(); plain.find(); other.get(); const kept: Readonly<Repo> = plain; kept.find();\n\
             }\n",
        );
        let found: Vec<_> = facts.calls.iter().map(|call| (call.name.as_str(), call.via.as_deref(), call.field.as_deref())).collect();
        // Map<K, V> has its own members, so it stays Map.
        assert_eq!(
            found,
            vec![("get", Some("Store"), Some("docs")), ("find", Some("Repo"), None), ("find", Some("Repo"), None), ("get", Some("Map"), None), ("find", Some("Repo"), None)]
        );
    }

    #[test]
    fn names_destructured_from_a_type_written_in_place_have_that_property_type() {
        let facts = read(
            "a.ts",
            "const f = ({ doc, n }: { doc: Doc; n: number }) => { doc.save(); };\n\
             function g({ doc: d }: { doc: Doc | null }, { x }: { y: Doc }, { z }: { z: { inner: Doc } }) { d.save(); x.save(); z.save(); }\n",
        );
        let found: Vec<_> = facts.calls.iter().map(|call| (call.line, call.name.as_str(), call.via.as_deref())).collect();
        // A name matches the property of the same key; one with no such property (x) or with a type not written as a name (z) is not read.
        assert_eq!(found, vec![(1, "save", Some("Doc")), (2, "save", Some("Doc")), (2, "save", None), (2, "save", None)]);
    }

    #[test]
    fn type_aliases_naming_several_types_write_each_as_one_of_them() {
        let facts = read(
            "a.ts",
            "type Any = Ext | Mark<any> | Node | null;\ntype Lead =\n  | A\n  | B;\ntype Mixed = A | string;\ntype Shaped = A | { b: B };\nfunction f(x: A | B) {}\n",
        );
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str(), t.rank)).collect();
        // null adds no type. An alias with an alternative not read (string, an object type) writes none, and a union written in place is not read.
        assert_eq!(typed, vec![("Any", "", "Ext", EITHER), ("Any", "", "Mark", EITHER), ("Any", "", "Node", EITHER), ("Lead", "", "A", EITHER), ("Lead", "", "B", EITHER)]);
    }

    #[test]
    fn a_conditional_with_null_or_undefined_in_one_branch_is_the_value_of_the_other() {
        for file in ["a.ts", "a.js"] {
            let facts = read(
                file,
                "function use(flag, other) {\n\
                 const a = flag ? make() : null; a.find();\n\
                 const b = flag ? undefined : await load(); b.find();\n\
                 const c = flag ? make() : other(); c.find();\n\
                 }\n",
            );
            let name = |index: usize| facts.calls[index].name.as_str();
            let found: Vec<_> = facts.calls.iter().filter(|call| call.name == "find").map(|call| (call.line, call.value.map(name))).collect();
            // Two branches that are both values are not one value.
            assert_eq!(found, vec![(2, Some("make")), (3, Some("load")), (4, None)], "{file}");
        }
    }

    #[test]
    fn top_level_variables_made_by_a_call_record_that_calls_path() {
        let facts = read(
            "a.ts",
            "import { client, Api } from './api';\n\
             class Maker { make(): Doc { return new Doc(); } }\nfunction build(): Doc { return new Doc(); }\n\
             const maker = new Maker();\nconst api: Api = client;\n\
             export const made = maker.make();\nexport const deep = api.inner.list();\nexport const remote = client.fetch();\n\
             export const built = build();\nexport const awaited = await client.fetch();\nexport const typed: Doc = maker.make();\n\
             export const chained = maker.make().copy();\nexport const plain = 1;\nfunction f() { const local = maker.make(); }\n",
        );
        let typed: Vec<_> = facts.typed.iter().filter(|t| t.holder.is_empty()).map(|t| (t.name.as_str(), t.of.as_str())).collect();
        // The type the call was made on with its property path, an imported or top-level name, or the type a call settled in the file returns.
        // A variable with a written type keeps it. A call on another call's value, a value not made by a call and a variable inside a function are not written.
        assert_eq!(
            typed,
            vec![("api", "Api"), ("awaited", ".client.fetch()"), ("built", "Doc"), ("deep", "Api.inner.list()"), ("made", "Maker.make()"), ("maker", "Maker"), ("remote", ".client.fetch()"), ("typed", "Doc")]
        );
    }

    #[test]
    fn class_type_parameters_returned_by_members_are_positions_that_extends_arguments_fill() {
        let facts = read(
            "a.ts",
            "class Store<T, K> { get(): T { return this.x; } key(): K | null { return null; } own<T>(): T { return this.y; } wrap() { return this.get(); } static make(): T { return 1 as any; } }\n\
             class Sub<V> extends Store<Doc<V>, V> { first() { return this.get(); } }\n\
             function loose<T>(): T { return undefined as any; }\n",
        );
        let returns: Vec<_> = facts.symbols.iter().filter(|s| s.returns.is_some()).map(|s| (s.name.as_str(), s.returns.as_deref().unwrap())).collect();
        // Members return the position of their class's parameter; a member returning one only through another member of the class too.
        // A method's own type parameter, a static member and a function's type parameter differ at each call. A subclass's member does not take its ancestor's position.
        assert_eq!(returns, vec![("get", "<0>"), ("key", "<1>"), ("wrap", "<0>")]);
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        // The arguments Sub passes: a type written there, and Sub's own parameter at position 0.
        assert_eq!(typed, vec![("Sub", "", "Store"), ("Sub", "<0>", "Doc"), ("Sub", "<1>", "<0>")]);
    }

    #[test]
    fn reads_return_types_of_functions_returning_this_or_another_call() {
        let facts = read(
            "a.ts",
            "function far() { return next(); }\n\
             function next() { return start(); }\n\
             function start() { return new Builder(); }\n\
             function lost() { return other(); }\n\
             function loose() { return this; }\n\
             class Builder {\n\
               add(x: number) { this.items.push(x); return this; }\n\
               done(): this { return this; }\n\
               static make() { return this; }\n\
               push(x: number) { return this.add(x); }\n\
               twice() { return this.push(1); }\n\
               pick(a: string): Builder; pick(a: number): Other; pick(a: any) { return this.add(a); }\n\
               via() { return this.pick(1); }\n\
             }\n",
        );
        let returns: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.returns.as_deref())).collect();
        assert_eq!(
            returns,
            vec![
                // Returning the value of a single other call means the return type of the definition that call links to. Definitions written later are followed too.
                ("far", Some("Builder")),
                ("next", Some("Builder")),
                ("start", Some("Builder")),
                // Calls not settled in the same file are not followed.
                ("lost", None),
                // this is the class only for instance members. this of a static method is the class itself.
                ("loose", None),
                ("Builder", None),
                ("add", Some("Builder")),
                ("done", Some("Builder")),
                ("make", None),
                ("push", Some("Builder")),
                ("twice", Some("Builder")),
                // The value of calling an overload is not followed, since the arguments decide its type.
                ("pick", None),
                ("pick", None),
                ("pick", None),
                ("via", None),
            ]
        );
    }

    #[test]
    fn links_even_when_the_producing_call_comes_later() {
        let facts = read("a.ts", "function make(): Repo { return new Repo(); }\nfunction late() { setTimeout(() => { d.close(); }); const d = make(); }\n");
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> = facts.calls.iter().map(|call| (call.name.as_str(), call.value.map(name))).collect();
        // A function written earlier calls a variable assigned later.
        assert_eq!(found, vec![("Repo", None), ("setTimeout", None), ("close", Some("make")), ("make", None)]);
    }

    #[test]
    fn reads_parameters_and_variables_typed_by_function_types() {
        let facts = read(
            "a.ts",
            "export type Transform = (node: Node, /* 둘째 */ context: Context, extra?: Extra) => void;\n\
             export type MakeApp = (root: Root) => App<Element>;\n\
             export const t: Transform = (node, context, extra: Other) => { context.helper(); extra.go(); node.kind(); };\n\
             export const one: Transform = node => { node.kind(); };\n\
             export const make = ((root) => build(root)) as MakeApp;\n",
        );
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        // Alias parameters record their position as the name. A function type alias records its returned type like an ancestor (void is not a name).
        // A variable assigned with as has that type.
        assert_eq!(
            typed,
            vec![
                ("", "make", "MakeApp"),
                ("", "one", "Transform"),
                ("", "t", "Transform"),
                ("MakeApp", "", "App"),
                ("MakeApp", "0", "Root"),
                ("Transform", "0", "Node"),
                ("Transform", "1", "Context"),
                ("Transform", "2", "Extra"),
            ]
        );
        let found: Vec<_> = facts.calls.iter().filter(|c| !c.lexical).map(|c| (c.name.as_str(), c.via.as_deref(), c.field.as_deref())).collect();
        // Parameters with written types follow the written type.
        assert_eq!(found, vec![("helper", Some("Transform"), Some("1")), ("go", Some("Other"), None), ("kind", Some("Transform"), Some("0")), ("kind", Some("Transform"), Some("0"))]);
        let make = facts.symbols.iter().find(|s| s.name == "make").unwrap();
        assert_eq!(make.returns.as_deref(), Some("MakeApp"));
    }

    #[test]
    fn reads_this_types_variables_holding_properties_and_array_elements() {
        let facts = read(
            "a.ts",
            "class Item { go() {} }\n\
             class Box {\n\
               items: Item[] = []\n\
               get(this: Host) { this.run(); this.part.go(); }\n\
               all(list: readonly Item[], n: Node) { this.items[0].go(); list[1].go(); this.items.push(); const p = n.parent!; p.go(); const q = this.items; q.go(); ok && p!.go(); }\n\
             }\n",
        );
        let found: Vec<_> = facts.calls.iter().filter(|c| !c.lexical).map(|c| (c.name.as_str(), c.via.as_deref(), c.field.as_deref())).collect();
        // this inside a function whose this type is written as one name is that type. Arrays follow their element type, and the array's own members (push) are not linked.
        // const x = a.b is the same as const { b: x } = a. a && b!.f() goes through b even though the grammar library reads it as (a && b)!.f().
        assert_eq!(
            found,
            vec![
                ("run", Some("Host"), None),
                ("go", Some("Host"), Some("part")),
                ("go", Some("Box"), Some("items[]")),
                ("go", Some("Item"), None),
                ("push", Some("Box"), Some("items")),
                ("go", Some("Node"), Some("parent")),
                ("go", Some("Box"), Some("items")),
                ("go", Some("Node"), Some("parent")),
            ]
        );
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert!(typed.contains(&("Box", "items[]", "Item")));
    }

    #[test]
    fn reads_object_chains_as_property_paths() {
        let facts = read(
            "a.ts",
            "import { shared } from './b'\n\
             class View {\n\
               private host: Host\n\
               private made = make()\n\
               run(p: Part, xs: Part[]) {\n\
                 p.owner.go(); p.owner!.root.go(); p?.owner.list[0].go();\n\
                 this.host.part.go(); this.made.part.go(); this.host.list[1].owner.go();\n\
                 make().part.go(); (await load()).part.owner.go(); new Part().owner.go();\n\
                 xs[0].owner.go(); shared.part.go(); shared.go(); xs[0][1].go(); this[0].go(); (p.a + p.b).go();\n\
               }\n\
             }\n",
        );
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> = facts
            .calls
            .iter()
            .filter(|c| c.name == "go")
            .map(|c| (c.receiver.as_deref(), c.via.as_deref(), c.field.as_deref(), c.value.map(name)))
            .collect();
        assert_eq!(
            found,
            vec![
                // Through properties of a name with a written type. ! and ?. do not change the value, and an element appends [] to the preceding property.
                (None, Some("Part"), Some("owner"), None),
                (None, Some("Part"), Some("owner.root"), None),
                (None, Some("Part"), Some("owner.list[]"), None),
                // Through several properties of this. If the first property holds a value a function returned, the rest go through that value.
                (None, Some("View"), Some("host.part"), None),
                (None, None, Some("part"), Some("make")),
                (None, Some("View"), Some("host.list[].owner"), None),
                // Through properties of a value a function returned, an awaited value, and an instance created on the spot.
                (None, None, Some("part"), Some("make")),
                (None, None, Some("part.owner"), Some("load")),
                (None, Some("Part"), Some("owner"), None),
                // Through properties of an element of a name written as an array.
                (None, Some("Part"), Some("owner"), None),
                // Properties of an imported variable are followed from that variable name at the file's top level (""). Without properties, only the name is recorded.
                (None, Some(""), Some("shared.part"), None),
                (Some("shared"), None, None, None),
                // Elements of elements, elements of this, and computed values are not read.
                (None, None, None, None),
                (None, None, None, None),
                (None, None, None, None),
            ]
        );
    }

    #[test]
    fn variables_declared_without_values_are_top_level_variables_too() {
        let facts = read("a.tsx", "declare const Button: Kind\nexport declare const Other: Kind\nfunction f() { declare const inner: Kind; return [<Button />, Other(), inner()] }\n");
        let found: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str())).collect();
        assert_eq!(found, vec![("Button", "variable"), ("Other", "variable"), ("f", "function")]);
        let linked: Vec<_> = facts.calls.iter().map(|c| (c.name.as_str(), c.target.map(|at| facts.symbols[at].name.as_str()))).collect();
        assert_eq!(linked, vec![("Button", Some("Button")), ("Other", Some("Other"))]);
    }

    #[test]
    fn values_cast_to_a_type_have_that_type() {
        let facts = read(
            "a.ts",
            "class Item { go() {} static make() {} }\n\
             function run(p: unknown, k: unknown) {\n\
               (p as Item).go(); (p as unknown as Box<Item>).items[0].go(); (k as typeof Item).make(); (k as typeof Far).make();\n\
               const c = (p as Wide).part; c.go(); (p as string | Item).go(); (p as const).go();\n\
             }\n",
        );
        let found: Vec<_> = facts
            .calls
            .iter()
            .map(|c| (c.name.as_str(), c.target.map(|at| facts.symbols[at].name.as_str()), c.receiver.as_deref(), c.via.as_deref(), c.field.as_deref()))
            .collect();
        assert_eq!(
            found,
            vec![
                ("go", None, None, Some("Item"), None),
                ("go", None, None, Some("Box"), Some("items[]")),
                // typeof C is C itself. For a class in this file it is a member called directly on that name; otherwise an imported name.
                ("make", Some("make"), None, None, None),
                ("make", None, Some("Far"), None, None),
                ("go", None, None, Some("Wide"), Some("part")),
                // Types not written as one name are not read.
                ("go", None, None, None, None),
                ("go", None, None, None, None),
            ]
        );
    }

    #[test]
    fn reads_calls_of_destructured_names_and_function_typed_properties() {
        let facts = read(
            "a.ts",
            "interface Utils { page: () => Page; reset(): void; later: () => Page | null; plain: Page; }\n\
             function setup(): Utils { return null! }\n\
             const { page, reset: r } = setup();\n\
             class Box { run() { const { open } = this; open(); } open() {} }\n\
             function f({ go, stop: s }: Port, q: Port) { page(); r(); go(); s(); q(); page().evaluate(); }\n",
        );
        let typed: Vec<_> = facts.typed.iter().filter(|t| t.holder == "Utils").map(|t| (t.name.as_str(), t.of.as_str())).collect();
        // A property written with a function type records only its name (the type could not be read as one name), and the type of the called value is recorded under the name followed by ().
        assert_eq!(typed, vec![("later", ""), ("later()", "Page"), ("page", ""), ("page()", "Page"), ("plain", "Page")]);
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> = facts
            .calls
            .iter()
            .map(|c| (c.name.as_str(), c.lexical, c.target.map(|at| facts.symbols[at].name.as_str()), c.via.as_deref(), c.value.map(name)))
            .collect();
        assert_eq!(
            found,
            vec![
                ("setup", true, Some("setup"), None, None),
                // Calling a name destructured from this is a member of that class.
                ("open", true, Some("open"), None, None),
                // Calling a destructured name under its property name calls a member of the destructured value. Names held under another name (r, s) or not destructured (q) are not kept.
                ("page", true, None, None, Some("setup")),
                ("go", true, None, Some("Port"), None),
                ("page", true, None, None, Some("setup")),
                ("evaluate", false, None, None, Some("page")),
            ]
        );
    }

    #[test]
    fn links_calls_through_returned_object_to_property_definitions() {
        let facts = read(
            "a.ts",
            "function start() {\n\
               const stop = () => {};\n\
               function wait() {}\n\
               const plain = 1;\n\
               return { stop, hold: wait, plain, again() {}, later: () => {} };\n\
             }\n\
             const make = () => ({ start });\n\
             function either(flag: boolean) { if (flag) { const run = () => {}; return { run }; } const run = () => {}; return { run }; }\n\
             async function use() {\n\
               const { stop, hold, plain, again, later, wait } = start();\n\
               stop(); hold(); plain(); again(); later(); wait();\n\
               start().stop(); const h = start(); h.hold();\n\
               make().start(); either(true).run();\n\
               const { stop: end } = start(); end();\n\
               typed().stop();\n\
             }\n\
             interface Port { stop(): void }\n\
             function typed(): Port { const stop = () => {}; return { stop }; }\n\
             function mixed(flag: boolean) { const a = () => {}; if (flag) return { run: () => {} }; return { run: a }; }\n\
             function last() { mixed(true).run(); }\n",
        );
        let found: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str(), c.target.map(|at| (facts.symbols[at].name.as_str(), facts.symbols[at].line)))).collect();
        assert_eq!(
            found,
            vec![
                (10, "start", Some(("start", 1))),
                // A definition held by just its name, and two functions written directly on properties. Things held under another name (hold), non-definition values (plain) and names not returned (wait) are not linked.
                (11, "stop", Some(("stop", 2))),
                (11, "hold", None),
                (11, "plain", None),
                (11, "again", Some(("again", 5))),
                (11, "later", Some(("later", 5))),
                (11, "wait", None),
                (12, "start", Some(("start", 1))),
                (12, "stop", Some(("stop", 2))),
                (12, "start", Some(("start", 1))),
                (12, "hold", None),
                // The same when an arrow function's body is a single object. If each return holds a different definition, none is picked.
                (13, "make", Some(("make", 7))),
                (13, "start", Some(("start", 1))),
                (13, "either", Some(("either", 8))),
                (13, "run", None),
                (14, "start", Some(("start", 1))),
                // Members of a value returned by a function with a written return type are members of that type. Not linked to the object in the body.
                (15, "typed", Some(("typed", 18))),
                (15, "stop", None),
                // If any return holds a non-definition value (run: a), that property is not linked.
                (20, "mixed", Some(("mixed", 19))),
                (20, "run", None),
            ]
        );
    }

    #[test]
    fn reads_calls_with_type_arguments_even_when_parsed_as_comparisons() {
        let facts = read(
            "a.tsx",
            "function load<T>(x: unknown): T { return x as T }\n\
             async function f(a: any, b: number, c: number) {\n\
               const one = await load<Kind>(a);\n\
               const two = a.visible && !load<boolean>(a.visible, a);\n\
               const three = load<Kind>(a);\n\
               const four = await this.load<Kind>(a); const five = (await a)(b); const six = !a(b);\n\
               return b < c;\n\
             }\n",
        );
        let found: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str(), c.lexical, c.target.map(|at| facts.symbols[at].name.as_str()))).collect();
        // (await a)(b) without type arguments does not call a. !a(b), calling the parameter a, is not kept.
        assert_eq!(found, vec![(3, "load", true, Some("load")), (4, "load", true, Some("load")), (5, "load", true, Some("load")), (6, "load", false, None)]);
    }

    #[test]
    fn follows_types_of_names_held_in_returned_object_properties() {
        let facts = read(
            "a.ts",
            "import { outer } from './b';\n\
             class Ctx { go() {} }\n\
             const make = () => { const ctx = new Ctx(); const n = 1; return { ctx, n, sut: ctx.go() }; };\n\
             const setup = () => { const { ctx } = make(); const { far } = outer(); return { ctx, far }; };\n\
             function typed(): Port { const ctx = new Ctx(); return { ctx }; }\n\
             class Box { make() { const ctx = new Ctx(); return { ctx }; } }\n\
             function run() {\n\
               const { ctx, far } = setup(); ctx.go(); far.go();\n\
               make().ctx.go(); typed().ctx.go();\n\
             }\n",
        );
        // Only properties holding names with known types record the function name as holder. Functions and methods with written return types are not recorded.
        let typed: Vec<_> = facts.typed.iter().filter(|t| t.holder != "Box").map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(typed, vec![("make", "ctx", "Ctx"), ("setup", "ctx", "Ctx")]);
        let returns: Vec<_> = facts.symbols.iter().filter_map(|s| Some((s.name.as_str(), s.returns.as_deref()?))).collect();
        assert_eq!(returns, vec![("make", "make"), ("setup", "setup"), ("typed", "Port")]);
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> =
            facts.calls.iter().filter(|c| c.line >= 8 && !c.lexical).map(|c| (c.name.as_str(), c.via.as_deref(), c.field.as_deref(), c.value.map(name))).collect();
        assert_eq!(
            found,
            vec![
                // The ctx setup holds is make()'s ctx, and that ctx is new Ctx(). Being in the same file, it is read through to Ctx.
                ("go", Some("Ctx"), None, None),
                // The far setup holds is the far of the value outer() in another file returned. The producing call and property are recorded and followed at query time.
                ("go", None, Some("far"), Some("outer")),
                ("go", Some("Ctx"), None, None),
                // The value returned by a function with a written return type is read as that type.
                ("go", None, Some("ctx"), Some("typed")),
            ]
        );
    }

    #[test]
    fn drops_calls_of_destructured_names_whose_value_cannot_be_read() {
        let facts = read(
            "a.js",
            "import { dispatch, send } from './store';\n\
             export function Button(props, flag, a, b) {\n\
               const { dispatch } = props;\n\
               dispatch({});\n\
               const { send } = flag ? a : b;\n\
               send();\n\
             }\n\
             export function plain() { dispatch({}); }\n",
        );
        // Kept, it would look like a call of the imported dispatch and link to the definition in './store'. Only line 8, calling the imported name directly, is kept.
        let kept: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str())).collect();
        assert_eq!(kept, vec![(8, "dispatch")]);
    }

    #[test]
    fn does_not_follow_returned_object_properties_that_cannot_be_told() {
        let facts = read(
            "a.ts",
            "class Emitter { fire() {} }\n\
             class Ctx { go() {} }\n\
             const onClick = new Emitter();\n\
             function mk() { return { onClick() {} }; }\n\
             interface Api { get(): void }\n\
             function Api() { const ctx = new Ctx(); return { ctx }; }\n\
             function over(extra: object) { const f = () => {}; const ctx = new Ctx(); return { f, ctx, ...extra }; }\n\
             function under(extra: object) { const g = () => {}; return { ...extra, g }; }\n\
             function run() {\n\
               mk().onClick.fire();\n\
               over({}).f();\n\
               over({}).ctx.go();\n\
               under({}).g();\n\
             }\n",
        );
        // A function that has an interface of the same name (Api), and properties followed by a spread value (f and ctx of over), are not recorded as holders. A method written in the returned object (onClick of mk) is that object's own member, so mk returns the type of its own name, but no row follows onClick further.
        assert_eq!(facts.typed.iter().filter(|t| ["Api", "over", "under", "mk"].contains(&t.holder.as_str()) && t.name != "get").count(), 0);
        let returns: Vec<_> = facts.symbols.iter().filter(|s| s.kind == "function").filter_map(|s| Some((s.name.as_str(), s.returns.as_deref()?))).collect();
        assert_eq!(returns, vec![("mk", "mk")]);
        let name = |index: usize| facts.calls[index].name.as_str();
        let target = |index: usize| facts.symbols[index].name.as_str();
        let found: Vec<_> = facts.calls.iter().filter(|c| c.line >= 10 && !c.lexical).map(|c| (c.line, c.name.as_str(), c.target.map(target), c.via.as_deref(), c.value.map(name))).collect();
        assert_eq!(
            found,
            vec![
                // onClick, a property that is itself a definition, is not a name. It is not read as the outer variable of the same name (new Emitter()).
                // Only the producing call and property are recorded. mk and over do not write their return types, so nothing links at query time.
                (10, "fire", None, None, Some("mk")),
                // A spread value after them may overwrite f and ctx.
                (11, "f", None, None, Some("over")),
                (12, "go", None, None, Some("over")),
                // With the spread value before, g written after wins.
                (13, "g", Some("g"), None, None),
            ]
        );
    }

    #[test]
    fn reads_names_holding_names_as_the_held_value_chain() {
        let facts = read(
            "a.ts",
            "class Item { go() {} }\n\
             class Box {\n\
               items: Item[] = []\n\
               held = this.items\n\
               run(xs: Item[], p: Part, set: Set<Item>) {\n\
                 for (const x of xs) x.go(); for (const y of this.items) y.go(); for (const e of p.list) e.owner.go();\n\
                 xs.forEach(z => z.go()); this.items.map(w => w.go()); xs.filter((t: Other) => t.go());\n\
                 const first = xs[0]; first.go(); this.held[0].go();\n\
                 const a = p.owner; const b = a.root; b.go(); const { owner } = p; const { root: r } = owner; r.go();\n\
                 const made = make(); const part = made.part; part.go();\n\
                 let m = n; let n = m; m.go(); const sum = p.a + p.b; sum.go(); for (const s of set) s.go(); xs.reduce(u => u.go());\n\
                 const copy = this.items.slice(); copy[0].go(); this.items.toSorted(f).forEach(v => v.go()); for (const q of (xs.slice()).reverse()) q.go(); xs.slice().go();\n\
                 this.items.filter(f).forEach(k => k.go());\n\
               }\n\
             }\n",
        );
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> = facts.calls.iter().filter(|c| c.name == "go").map(|c| (c.via.as_deref(), c.field.as_deref(), c.value.map(name))).collect();
        assert_eq!(
            found,
            vec![
                // The name in for-of is an element of the iterated value: a name written as an array, an array property of this, a property of a name with a written type.
                (Some("Item"), None, None),
                (Some("Box"), Some("items[]"), None),
                (Some("Part"), Some("list[].owner"), None),
                // The first parameter of a function passed to a built-in method that receives array elements is an element too. If its type is written, it is that type.
                (Some("Item"), None, None),
                (Some("Box"), Some("items[]"), None),
                (Some("Other"), None, None),
                // A name holding an element, and an element of a property holding a value.
                (Some("Item"), None, None),
                (Some("Box"), Some("items[]"), None),
                // Names held by names are followed repeatedly. Destructured names too.
                (Some("Part"), Some("owner.root"), None),
                (Some("Part"), Some("owner.root"), None),
                // A name holding a property of a name holding a value a function returned.
                (None, Some("part"), Some("make")),
                // Names holding each other, computed values, elements of things not written as arrays (Set), and methods that do not take the element as the first parameter are not read.
                (None, None, None),
                (None, None, None),
                (None, None, None),
                (None, None, None),
                // Built-in methods that return the array as is are skipped where elements are read. If no element is read, it is the value that call returned.
                (Some("Box"), Some("items[]"), None),
                (Some("Box"), Some("items[]"), None),
                (Some("Item"), None, None),
                (None, None, Some("slice")),
                // A function passed to filter can narrow the type. Its element is not read.
                (None, None, None),
            ]
        );
    }

    #[test]
    fn reads_calls_through_properties_holding_returned_values() {
        let facts = read(
            "a.ts",
            "class A {\n  run() { this.r.find(); this.t.find(); this.u.find(); }\n  private r = make();\n  t: Repo = make();\n  u = new Repo();\n  set(o: { r: boolean; t: Other }) {}\n}\n",
        );
        // Properties of object types written on parameter types are not class properties.
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(typed, vec![("A", "r", ""), ("A", "t", "Repo"), ("A", "u", "Repo")]);
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> = facts.calls.iter().map(|call| (call.name.as_str(), call.value.map(name), call.via.as_deref(), call.field.as_deref())).collect();
        // Properties with written types or assigned via new follow the written type.
        assert_eq!(
            found,
            vec![
                ("find", Some("make"), None, None),
                ("find", None, Some("A"), Some("t")),
                ("find", None, Some("A"), Some("u")),
                ("make", None, None, None),
                ("make", None, None, None),
                ("Repo", None, None, None),
            ]
        );
    }

    #[test]
    fn reads_function_return_types_and_calls_through_their_values() {
        let facts = read(
            "a.ts",
            "export function make(): Repo { return build(); }\n\
             export async function load(): Promise<Repo> { return make(); }\n\
             function plain() { const r = new Repo(); return r; }\n\
             function many(flag: boolean) { if (flag) return new Repo(); return new Other(); }\n\
             function loose(): Repo | Other { return new Repo(); } function maybe(): Repo | null | undefined { return null; }\n\
             function same<T>(x: T): T { return x; }\n\
             const arrow = () => new Repo(); function part(): Pick<Repo, 'find'> { return new Repo(); }\n\
             export class Box<K> { open(): Box<K> { return this; } key(): K { return this.k; } static of() { return new Box(); } }\n\
             async function use(box: Box<string>, cb: () => Repo) {\n\
               make().find(); (await load()).find(); make()!.find();\n\
               const a = make(); a.find(); const b = await box.open(); b.key(); const c: Repo = make(); c.find();\n\
               Box.of().open().key(); cb().find();\n\
             }\n\
             class Pick { static by(a: string): Repo; static by(a: number): Other; static by(a: any) { return a; } one(a: string): Repo; one(a: any): Repo { return a; } find(a: string): Repo; find(a: number): Repo[]; }\n",
        );
        let returns: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.returns.as_deref())).collect();
        assert_eq!(
            returns,
            vec![
                // A written return type comes first. Promise<T> is read as T.
                ("make", Some("Repo")),
                ("load", Some("Repo")),
                // If none is written, the single return in the body: a variable with a known type, new T().
                ("plain", Some("Repo")),
                // Two returns are not read. If a return type that is not a single name is written, the body is not looked at.
                // T | null and T | undefined are read as T.
                ("many", None),
                ("loose", None),
                ("maybe", Some("Repo")),
                // Type parameters differ at each call. One declared on the class (K) is its position, which subclasses fill (`FILLED`).
                ("same", None),
                ("arrow", Some("Repo")),
                // Built-in types that take their members from the first type argument are read as that argument.
                ("part", Some("Repo")),
                ("Box", None),
                ("open", Some("Box")),
                ("key", Some("<0>")),
                ("of", Some("Box")),
                ("use", None),
                // If overloads return different types, the arguments decide which one. If all the same, it is that type.
                ("Pick", None),
                ("by", None),
                ("by", None),
                ("by", None),
                ("one", Some("Repo")),
                ("one", Some("Repo")),
                // Overloads returning a type not readable as one name (`T[]`) are not compared.
                ("find", Some("Repo")),
                ("find", None),
            ]
        );
        // (line, called name, name of the call that produced the object value)
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> = facts.calls.iter().filter(|call| (10..14).contains(&call.line)).map(|call| (call.line, call.name.as_str(), call.value.map(name))).collect();
        assert_eq!(
            found,
            vec![
                // f().g(), (await f()).g(), f()!.g()
                (10, "make", None),
                (10, "find", Some("make")),
                (10, "load", None),
                (10, "find", Some("load")),
                (10, "make", None),
                (10, "find", Some("make")),
                // A variable holding a value a function returned. An awaited value too. Variables with written types follow the written type.
                (11, "make", None),
                (11, "find", Some("make")),
                (11, "open", None),
                (11, "key", Some("open")),
                (11, "make", None),
                (11, "find", None),
                // Chained calls. A call of a function held in a parameter (cb()) is not kept, so calls through its value are not recorded either.
                (12, "of", None),
                (12, "open", Some("of")),
                (12, "key", Some("open")),
                (12, "find", None),
            ]
        );
        let c = facts.calls.iter().find(|call| call.line == 11 && call.name == "find" && call.value.is_none()).unwrap();
        assert_eq!(c.via.as_deref(), Some("Repo"));
    }

    #[test]
    fn jsx_components_are_calls() {
        let facts = read("a.tsx", "import { Card } from './card';\nexport const Page = () => <div><Card /><Local></Local></div>;\nfunction Local() { return null; }\n");
        assert_eq!(calls(&facts), vec![("Card", Some("Page"), None, true), ("Local", Some("Page"), Some(3), true)]);
        let facts = read("a.jsx", "const A = () => <B/>;\n");
        assert_eq!(calls(&facts), vec![("B", Some("A"), None, true)]);
    }

    #[test]
    fn reads_imports_and_exports() {
        let facts = read(
            "a.ts",
            "import d, { a as b, type T } from './x';\nimport * as ns from './y';\nimport './z';\n\
             export { b as c };\nexport default function main() {}\nexport * from './w';\nexport { p as q } from './v';\n\
             const lazy = () => import('./lazy');\n",
        );
        let import = |spec: &str, name: &str, local: &str| Import { spec: spec.into(), name: name.into(), local: local.into() };
        assert_eq!(
            facts.imports,
            vec![
                import("./lazy", "*", ""),
                import("./x", "T", "T"),
                import("./x", "a", "b"),
                import("./x", "default", "d"),
                import("./y", "*", "ns"),
                import("./z", "", ""),
            ]
        );
        let export = |name: &str, local: Option<&str>, from: Option<(&str, &str)>| Export {
            name: name.into(),
            local: local.map(Into::into),
            from: from.map(|(spec, name)| (spec.into(), name.into())),
        };
        assert_eq!(
            facts.exports,
            vec![
                export("*", None, Some(("./w", "*"))),
                // Re-exporting an imported name is recorded as re-exporting from the source file.
                export("c", None, Some(("./x", "a"))),
                export("default", Some("main"), None),
                export("q", None, Some(("./v", "p"))),
            ]
        );
        assert!(!facts.unreadable);
        assert!(read("a.ts", "export function (").unreadable);

        // Exporting an imported name as default re-exports from the source file.
        let facts = read("a.ts", "import F, { g as h } from './f';\nexport default F;\nexport { h };\n");
        assert_eq!(facts.exports, vec![export("default", None, Some(("./f", "default"))), export("h", None, Some(("./f", "g")))]);
        // A value written without a name after export default is a definition named default.
        let facts = read("a.ts", "function Page() {}\nexport default observer(Page);\n");
        assert_eq!(facts.exports, vec![export("default", Some("default"), None)]);
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.binding, s.line)).collect();
        assert_eq!(got, vec![("Page", "function", Some(Binding::Module), 1), ("default", "variable", Some(Binding::Module), 2)]);
        let facts = read("a.ts", "export default function () {}\n");
        assert_eq!(facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str())).collect::<Vec<_>>(), vec![("default", "function")]);

        // Destructured exported variables record each exported binding at its own line with Binding::Module.
        let facts = read(
            "a.ts",
            "const src = make();\nexport const {\n  can,\n  orig: alias,\n  fallback = 1,\n} = src;\nexport const [first, second = 2] = arr;\n",
        );
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.binding, s.line, s.end_line)).collect();
        assert_eq!(
            got,
            vec![
                ("src", "variable", Some(Binding::Module), 1, 1),
                ("can", "variable", Some(Binding::Module), 3, 3),
                ("alias", "variable", Some(Binding::Module), 4, 4),
                ("fallback", "variable", Some(Binding::Module), 5, 5),
                ("first", "variable", Some(Binding::Module), 7, 7),
                ("second", "variable", Some(Binding::Module), 7, 7),
            ]
        );

        // Anonymous export default of tagged template literals and `as` / `satisfies` expressions.
        for code in [
            "export default styled<Props>`color: red;`;\n",
            "let C: any;\nexport default C as typeof Route;\n",
            "export default ({ a: 1 }) satisfies Config;\n",
        ] {
            let facts = read("a.ts", code);
            assert!(facts.exports.contains(&export("default", Some("default"), None)), "{code}: {:?}", facts.exports);
            assert!(facts.symbols.iter().any(|s| s.name == "default" && s.binding == Some(Binding::Module)), "{code}: {:?}", facts.symbols);
        }

        // TypeScript `export import alias = ns.member`, `import x = require(...)`, and `namespace x { export ... } export = x`.
        let facts = read("re.ts", "import * as base from './base';\nexport import flaky = base.flaky;\n");
        assert_eq!(facts.exports, vec![export("flaky", None, Some(("./base", "flaky")))]);

        let facts = read("cjs.ts", "import dep = require('./dep');\nnamespace ns {\n  export class Tool {}\n  export function run() {}\n}\nexport = ns;\n");
        assert!(facts.imports.contains(&import("./dep", "default", "dep")), "{:?}", facts.imports);
        assert!(facts.imports.contains(&import("./dep", "*", "dep")), "{:?}", facts.imports);
        assert!(facts.exports.contains(&export("default", Some("ns"), None)), "{:?}", facts.exports);
        assert!(facts.exports.contains(&export("Tool", Some("Tool"), None)), "{:?}", facts.exports);
        assert!(facts.exports.contains(&export("run", Some("run"), None)), "{:?}", facts.exports);
        assert!(facts.symbols.iter().any(|s| s.name == "Tool" && s.binding == Some(Binding::Module)), "{:?}", facts.symbols);
        assert!(facts.symbols.iter().any(|s| s.name == "run" && s.binding == Some(Binding::Module)), "{:?}", facts.symbols);

        // 2-level nested destructuring on typed parameters and values records the outer property hop.
        let facts = read(
            "nest.ts",
            "function move({ o: { insert } }: Internals) {\n  insert();\n}\nfunction local(x: Internals) {\n  const { o: { remove } } = x;\n  remove();\n}\n",
        );
        let ins = facts.calls.iter().find(|c| c.name == "insert").unwrap();
        assert_eq!((ins.via.as_deref(), ins.field.as_deref()), (Some("Internals"), Some("o")));
        let rem = facts.calls.iter().find(|c| c.name == "remove").unwrap();
        assert_eq!((rem.via.as_deref(), rem.field.as_deref()), (Some("Internals"), Some("o")));
    }

    const PY: &str = "\
import os.path
import pkg.app as app
from . import sibling
from .mod import one, two as second
from pkg import *

class Base:
    def run(self): ...

class Child(Base, Other):
    limit: int = 3
    def run(self, repo: Repo, maybe: Optional[pkg.app.Flask]):
        super().run()
        self.repo = repo
        self.made = make()
        repo.save()
        maybe.serve()
    if FLAG:
        def late(self) -> 'Child': ...
    @classmethod
    def build(cls):
        cls.shared = Base()

def make() -> Base:
    return Base()

def top(child: Child):
    from .lazy import helper
    helper()
    one()
    app.Flask()
    os.path.join()
    child.repo.save()
    child.made.run()
    with make() as held:
        held.run()
";

    #[test]
    fn reads_python_quoted_types_type_variables_and_casts() {
        const BODY: &str = "T = TypeVar(\"T\", bound=\"m.Base[int]\")\ndef f(q: \"Box[int]\", c: Type[Kind], odd: \"not a type\"):\n    q.a()\n    c.b()\n    odd.c()\n    cast(\"Box[int]\", q).d()\ndef opened() -> AbstractContextManager[Box]: ...\n";
        let typed = read("a.py", &format!("from typing import cast\n{BODY}"));
        let via = |facts: &Facts, name: &str| facts.calls.iter().find(|c| c.name == name).unwrap().via.clone();
        assert_eq!(["a", "b", "c", "d"].map(|name| via(&typed, name)), [Some("Box".to_string()), Some("Kind".to_string()), None, Some("Box".to_string())]);
        assert!(typed.typed.iter().any(|t| (t.holder.as_str(), t.of.as_str(), t.rank) == ("T", "m.Base", 1)));
        assert!(typed.typed.iter().any(|t| (t.name.as_str(), t.of.as_str()) == ("__enter__()", "Box")));
        // Another module's cast is not typing's: its first argument is a value.
        assert_eq!(via(&read("a.py", &format!("from lib.sql import cast\n{BODY}")), "d"), None);
    }

    #[test]
    fn reads_python_generic_unions_and_self_factories() {
        let facts = read(
            "a.py",
            "class M:\n    def __init__(self, out: Cap[str] | None):\n        self.out: Cap[str] | None = out\n    def go(self):\n        self.out.start()\n    def Make(self) -> Cap:\n        ...\n    def use(self, x: None | m.Cap[int]):\n        x.start()\n        made = self.Make()\n        made.start()\n",
        );
        let call = |line: usize, name: &str| facts.calls.iter().find(|c| c.line == line && c.name == name).unwrap();
        // T[...] | None and None | T[...] read as T, like T | None and T[...].
        assert_eq!((call(5, "start").via.as_deref(), call(5, "start").field.as_deref()), (Some("M"), Some("out")));
        assert!(facts.typed.iter().any(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str()) == ("M", "out", "Cap")));
        assert_eq!(call(9, "start").via.as_deref(), Some("m.Cap"));
        // self.Make() is a method call, not an instance of a type named self.Make: the value goes through the method's return type.
        let made = call(11, "start");
        assert_eq!((made.via.as_deref(), made.value.map(|value| facts.calls[value].name.as_str())), (None, Some("Make")));
    }

    #[test]
    fn reads_python_files() {
        let facts = read("pkg/a.py", PY);
        assert!(!facts.unreadable);
        // Functions in a class body are methods. One written inside a conditional (late) is a member of that class too. They can be called on instances and on the class name, so their binding is Shared.
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.container.as_deref(), s.binding, s.returns.as_deref())).collect();
        assert_eq!(
            got,
            vec![
                ("Base", "class", None, Some(Binding::Module), Some("Base")),
                ("run", "method", Some("Base"), Some(Binding::Shared), None),
                ("Child", "class", None, Some(Binding::Module), Some("Child")),
                ("run", "method", Some("Child"), Some(Binding::Shared), None),
                ("late", "method", Some("Child"), Some(Binding::Shared), Some("Child")),
                ("build", "method", Some("Child"), Some(Binding::Shared), None),
                ("make", "function", None, Some(Binding::Module), Some("Base")),
                ("top", "function", None, Some(Binding::Module), None),
            ]
        );
        // Parents record their written order. Property types are read from the written type (limit), the type of the first name assigned (repo), the type the first call assigned returns (made), and the value held in cls (shared).
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str(), t.rank)).collect();
        assert_eq!(
            typed,
            vec![("Child", "", "Base", 1), ("Child", "", "Other", 2), ("Child", "limit", "int", 0), ("Child", "made", "Base", 0), ("Child", "repo", "Repo", 0), ("Child", "shared", "Base", 0)]
        );
        let call = |line: usize, name: &str| facts.calls.iter().find(|c| c.line == line && c.name == name).unwrap();
        // super() records its enclosing class in `via` with `outer = "super"` so C3 MRO is searched after `Child`. Optional[T] is T, and dotted types stay as written.
        assert_eq!((call(13, "run").via.as_deref(), call(13, "run").outer.as_deref()), (Some("Child"), Some("super")));
        assert_eq!(call(16, "save").via.as_deref(), Some("Repo"));
        assert_eq!(call(17, "serve").via.as_deref(), Some("pkg.app.Flask"));
        // A name imported inside a function is also an imported name. It is not settled in this file.
        assert_eq!((call(29, "helper").lexical, call(29, "helper").target), (true, None));
        // In a.b.f() after import a.b, the object is a.b.
        assert_eq!(call(31, "Flask").receiver.as_deref(), Some("app"));
        assert_eq!(call(32, "join").receiver.as_deref(), Some("os.path"));
        assert_eq!((call(33, "save").via.as_deref(), call(33, "save").field.as_deref()), (Some("Child"), Some("repo")));
        // x in with f() as x is the value __enter__() returns on the value f() returned.
        let held = call(36, "run");
        assert_eq!((held.value.map(|value| facts.calls[value].name.as_str()), held.field.as_deref()), (Some("make"), Some("__enter__()")));

        let import = |spec: &str, name: &str, local: &str| Import { spec: spec.into(), name: name.into(), local: local.into() };
        assert_eq!(
            facts.imports,
            vec![
                import(".", "sibling", "sibling"),
                import(".lazy", "helper", "helper"),
                import(".mod", "one", "one"),
                import(".mod", "two", "second"),
                // import os.path binds os. To follow os.path.join(), os.path and join in it are added as imported.
                import("os", "*", "os"),
                import("os.path", "*", "os.path"),
                import("os.path", "join", "os.path.join"),
                import("pkg", "*", ""),
                import("pkg.app", "*", "app"),
                import("pkg.app", "Flask", "app.Flask"),
            ]
        );
        // Every name written in a module is exported. Imported names too. Names imported inside a function (helper) are not.
        let exported: Vec<_> = facts.exports.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(exported, vec!["*", "Base", "Child", "app", "make", "one", "os", "second", "sibling", "top"]);
        assert!(read("a.py", "def broken(:\n").unreadable);

        // Properties with written types follow the written type. The type of the held value is not used. If none is written, one is recorded per held value.
        let facts = read("a.py", "class A:\n    def __init__(self):\n        self.x: Base = B()\n        self.y = B()\n    def swap(self):\n        self.x = C()\n        self.y = C()\n");
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(typed, vec![("A", "x", "Base"), ("A", "y", "B"), ("A", "y", "C")]);
    }

    const GO: &str = "\
package p

import (
	\"fmt\"
	sh \"example.com/shape\"
	. \"example.com/dot\"
	_ \"example.com/blank\"
)

type Box[T any] struct{ v T }

type (
	Reader interface {
		Read() int
	}
	Alias = Box[int]
)

var table = map[string]func(){}
var run, stop = func() {}, 1
var walk = func() {}

func (b *Box[T]) Get() T { return b.v }
func (b Box[T]) Len() int { return len(b.items) }
func (Alias) String() string { return fmt.Sprint() }

func work(f func(), fs []func()) {
	defer sh.Close()
	go f()
	(f)()
	(sh.Open)(1)
	fs[0]()
	func() {}()
	pick()()
	_ = []byte(name())
	first[int]()
	sh.Map[int](1)
	handlers[c.index](c)
	inner := func() {}
	a, b := func() {}, func() {}
	sh.
		Open(2).
		Close()
	sh.Close(); sh.Close()
	var local = 1
	type point struct{}
}

var _ Reader = nil
var _, kept = func() {}, 1
func _() { name() }
type _ struct{}

func more(c *Box[int], i int) {
	c.handlers[i]()
	c.handlers[i](c)
	sh.Map[int]()
}
";

    #[test]
    fn reads_go_files() {
        let facts = read("pkg/a.go", GO);
        assert!(!facts.unreadable);
        // A method's holder is the name of the type written on its receiver. Pointers and type arguments are stripped. The holder of a method written on an interface is that interface.
        // An unparenthesized declaration starts at the keyword's line; a parenthesized one is each line inside. Inside functions, only variables holding a function literal directly are definitions.
        // A variable holding just one function literal is a function (walk), one holding it as one of several values is a variable (run).
        // Bindings are package top level (module), inside functions (local), and members of a holder (member). Methods and methods written on named interfaces are members.
        // Something written as a single underscore is not a definition. Calls inside it remain call sites.
        let (module, local, member) = (Some(Binding::Module), Some(Binding::Local), Some(Binding::Member));
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.container.as_deref(), s.binding, s.line, s.end_line)).collect();
        assert_eq!(
            got,
            vec![
                ("Box", "type", None, module, 10, 10),
                ("Reader", "interface", None, module, 13, 15),
                ("Read", "method", Some("Reader"), member, 14, 14),
                ("Alias", "type", None, module, 16, 16),
                ("table", "variable", None, module, 19, 19),
                ("run", "variable", None, module, 20, 20),
                ("stop", "variable", None, module, 20, 20),
                ("walk", "function", None, module, 21, 21),
                ("Get", "method", Some("Box"), member, 23, 23),
                ("Len", "method", Some("Box"), member, 24, 24),
                ("String", "method", Some("Alias"), member, 25, 25),
                ("work", "function", None, module, 27, 47),
                ("inner", "function", Some("work"), local, 39, 39),
                ("a", "function", Some("work"), local, 40, 40),
                ("b", "function", Some("work"), local, 40, 40),
                ("point", "type", Some("work"), local, 46, 46),
                ("kept", "variable", None, module, 50, 50),
                ("more", "function", None, module, 54, 58),
            ]
        );
        // The return types are predeclared names (int, string) and type parameters (T of Get), so none are read. Only package top-level types return their own name. Aliases and types inside functions do not.
        assert_eq!(facts.symbols.iter().filter_map(|s| Some((s.name.as_str(), s.returns.as_deref()?))).collect::<Vec<_>>(), [("Box", "Box"), ("Reader", "Reader")]);
        // The key of a call site is (line of the last name, name, whether bare). Calls after defer, parenthesized selector expressions and calls with type arguments are call sites.
        // Calls of elements (fs[0](), handlers[c.index](c), c.handlers[i]()), function literals called on the spot, calls of values a call returned, and conversions to unnamed types are not call sites.
        // The two calls of the parameter f (go f() on line 29, (f)() on line 30) cannot be tied to a definition, so they are not kept.
        let sites: BTreeSet<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str(), c.lexical)).collect();
        let want = [
            (24, "len", true),
            (25, "Sprint", false),
            (28, "Close", false),
            (31, "Open", false),
            (34, "pick", true),
            (35, "name", true),
            (36, "first", true),
            (37, "Map", false),
            (42, "Open", false),
            (43, "Close", false),
            (44, "Close", false),
            (51, "name", true),
            (57, "Map", false),
        ];
        assert_eq!(sites, BTreeSet::from(want));
        // Nothing calls this file's definitions by bare name, so no calls are linked. If the object is a single name not bound in this file, it is recorded as written. Whether it is a package is not decided.
        // If the object is a call (Close on line 43 through the value sh.Open(2) on line 42 returned), that call is recorded as the producing call.
        assert!(facts.calls.iter().all(|c| c.target.is_none() && c.via.is_none()));
        let valued: Vec<_> = facts.calls.iter().filter_map(|c| Some((c.line, c.name.as_str(), facts.calls[c.value?].line, facts.calls[c.value?].name.as_str()))).collect();
        assert_eq!(valued, [(43, "Close", 42, "Open")]);
        let receiver = |line: usize, name: &str| facts.calls.iter().find(|c| c.line == line && c.name == name).unwrap().receiver.as_deref();
        assert_eq!((receiver(28, "Close"), receiver(31, "Open"), receiver(37, "Map"), receiver(42, "Open"), receiver(43, "Close")), (Some("sh"), None, Some("sh"), Some("sh"), None));
        let caller = |line: usize, name: &str| facts.calls.iter().find(|c| c.line == line && c.name == name).unwrap().caller.map(|at| facts.symbols[at].name.as_str());
        assert_eq!((caller(24, "len"), caller(34, "pick"), caller(51, "name")), (Some("Len"), Some("work"), None));

        // An import is its path and, if written, its name. It is not resolved.
        // Empty-path rows follow. One per name of a bare call of a name not bound in this file; name, called twice, is also one row.
        // Calls through a single unbound name (fmt.Sprint, sh.Close, sh.Open, sh.Map) are one per pair of object and name. sh.Close, called three times, is one row too.
        // Calls whose object is not a single name (Close on line 43) and parenthesized selector expressions (Open on line 31) do not read their object, so there is no row.
        let import = |spec: &str, local: &str| Import { spec: spec.into(), name: "*".into(), local: local.into() };
        let whole = [import("example.com/blank", "_"), import("example.com/dot", "."), import("example.com/shape", "sh"), import("fmt", "")];
        // An alias of a type in the same package (Alias = Box) writes a row importing that type under the alias name.
        let through = [("Box", "Alias"), ("Close", "sh.Close"), ("Map", "sh.Map"), ("Open", "sh.Open"), ("Sprint", "fmt.Sprint")];
        let asked = through.into_iter().chain(["first", "len", "name", "pick"].map(|name| (name, name))).map(|(name, local)| Import { spec: String::new(), name: name.into(), local: local.into() });
        assert_eq!(facts.imports, whole.into_iter().chain(asked).collect::<Vec<_>>());
        // Exported names are one package row (empty name, value is the package clause's name) and one row per package top-level definition. Lowercase names are recorded too.
        // Methods, definitions inside functions and underscore names are not recorded.
        let exports: Vec<_> = facts.exports.iter().map(|e| (e.name.as_str(), e.local.as_deref(), e.from.is_some())).collect();
        let named = ["Alias", "Box", "Reader", "kept", "more", "run", "stop", "table", "walk", "work"];
        assert_eq!(exports, [("", Some("p"), false)].into_iter().chain(named.map(|name| (name, Some(name), false))).collect::<Vec<_>>());
        // Written types are one row, field v of Box. It is written with a type parameter, so its type is empty. Alias Alias has one row for an ancestor whose name was not read, and one row naming the type it points to, Box.
        assert_eq!(go_typed(GO), [("Alias".to_string(), String::new(), String::new(), 0), ("Alias".to_string(), String::new(), "Box".to_string(), SAME), ("Box".to_string(), "v".to_string(), String::new(), 0)]);

        // new(expression), which the grammar does not know, reads as an error, but calls inside it are read.
        let facts = read("a.go", "package p\n\nvar a = &E{A: new(uint64(1)), B: new(x.Get()), C: new(uint64(i)), D: new(pkg.T(1))}\n");
        let sites: BTreeSet<_> = facts.calls.iter().map(|c| (c.name.as_str(), c.lexical)).collect();
        assert_eq!(sites, BTreeSet::from([("Get", false), ("T", false), ("new", true), ("uint64", true)]));
        assert_eq!(facts.calls.iter().filter(|c| c.name == "new").count(), 4);
    }

    /// One per binding form. Each form binds a name equal to the package function target and calls target and keep in that scope.
    /// Calls of the bound target are not kept, and calls of keep link to the package function keep.
    #[test]
    fn go_names_bind_by_scope_rules() {
        let forms = [
            ("parameter", "func a(target func()) { target(); keep() }"),
            ("variadic parameter", "func a(i int, target ...func()) { target[i](); keep() }"),
            ("receiver", "func (target T) m() { target(); keep() }"),
            ("named result", "func a() (target func()) { target(); keep(); return }"),
            ("type parameter", "func a[target any](x int) { _ = target(x); keep() }"),
            ("type argument on the receiver", "func (b *Box[target]) m(x int) { _ = target(x); keep() }"),
            ("short declaration", "func a() { target := keep; target(); keep() }"),
            ("short declaration in if", "func a() { if target := keep; true { target() } else { target(); keep() } }"),
            ("short declaration in for", "func a() { for target := keep; ; { target(); keep() } }"),
            ("short declaration in switch", "func a() { switch target := keep; { default: target(); keep() } }"),
            ("var", "func a() { var target = keep; target(); keep() }"),
            // Go rejects code that calls a constant. Only whether the rules bind the name is checked.
            ("const", "func a() { const target = 1; target(); keep() }"),
            ("range", "func a(fs []func()) { for _, target := range fs { target(); keep() } }"),
            ("type switch", "func a(x any) { switch target := x.(type) { case func(): target(); keep() } }"),
            ("receive statement", "func a(ch chan func()) { select { case target := <-ch: target(); keep() } }"),
            ("function literal parameter", "var a = func(target func()) { target(); keep() }"),
        ];
        let linked = |facts: &Facts| -> Vec<(String, usize, Option<usize>)> { facts.calls.iter().map(|c| (c.name.clone(), c.line, c.target.map(|t| facts.symbols[t].line))).collect() };
        for (form, written) in forms {
            let facts = read("a.go", &format!("package p\n\nfunc target() {{}}\nfunc keep() {{}}\ntype T func()\ntype Box[K any] struct{{}}\n{written}\n"));
            assert!(!facts.unreadable, "{form}");
            assert_eq!(linked(&facts), [("keep".to_string(), 7, Some(4))], "{form}");
            // Names bound in this file (target bound inside, keep defined by this file) are not looked up in the package.
            assert_eq!(facts.imports, [], "{form}");
        }

        // Forms that do not bind. A range written with = and a receive statement assign to existing variables.
        // Parameter names written on function types and interfaces, and type parameters of type declarations, are not visible outside that declaration.
        let facts = read(
            "a.go",
            "package p\n\nvar target func()\ntype Fn func(target int)\ntype I interface{ M(target int) }\ntype Box[target any] struct{}\nvar cb func(target int)\n\
             func a(fs []func(), ch chan func(), g func(target int)) {\n\tfor _, target = range fs {\n\t\ttarget()\n\t}\n\tselect {\n\tcase target = <-ch:\n\t\ttarget()\n\t}\n\ttarget()\n}\n",
        );
        assert!(!facts.unreadable);
        assert_eq!(linked(&facts), [10, 14, 16].map(|line| ("target".to_string(), line, Some(3))));

        // A name bound again inside hides the package function only within that scope. Local variables holding function literals and types written inside functions are definitions, so calls link to them.
        let facts = read(
            "a.go",
            "package p\n\nfunc target() {}\nfunc a() {\n\t{\n\t\ttarget := 1\n\t\ttarget()\n\t}\n\ttarget()\n\tf := func(target func()) {\n\t\ttarget()\n\t}\n\tf(target)\n\
             \ttwice := func() {}\n\ttwice()\n\ttype celsius float64\n\t_ = celsius(1)\n}\nfunc b() { target(); twice() }\n",
        );
        assert!(!facts.unreadable);
        let want = [("target", 9, Some(3)), ("f", 13, Some(10)), ("twice", 15, Some(14)), ("celsius", 17, Some(16)), ("target", 19, Some(3)), ("twice", 19, None)];
        assert_eq!(linked(&facts), want.map(|(name, line, to)| (name.to_string(), line, to)));
        // twice on line 19 is where a's variable is not visible, so it was not bound. Only that name is looked up in the package. twice on line 15 was bound, but there is one row per name, so there is one row.
        assert_eq!(facts.imports, [Import { spec: String::new(), name: "twice".into(), local: "twice".into() }]);

        // A variable declared inside a function is visible after its declaration ends. The same name called inside the declaration or before it is the package function; called after, it is the variable and is not kept.
        // Line 5 is before the declaration, lines 6 and 19 on its right side, line 10 inside the function literal it holds, line 14 on the right side of range, line 29 in a type assertion, line 34 on the right side of a receive statement.
        // A declaration in an if is visible in the condition and the body (what remains on line 23 is the one on its right side) and not after the if ends (line 26).
        let facts = read(
            "a.go",
            "package p\n\nfunc x() int { return 0 }\nfunc a() {\n\tx()\n\tx := x()\n\tx()\n}\nfunc b() {\n\tx := func() { x() }\n\tx()\n}\n\
             func c() {\n\tfor _, x := range x() {\n\t\tx()\n\t}\n}\nfunc d() {\n\tvar x = x()\n\tx()\n}\nfunc e() {\n\tif x := x(); x() {\n\t\tx()\n\t}\n\tx()\n}\n\
             func f() {\n\tswitch x := x().(type) {\n\tcase func():\n\t\tx()\n\t}\n\tselect {\n\tcase x := <-x():\n\t\tx()\n\t}\n}\nfunc g() {\n\tlog := log.New()\n\tlog.Print()\n}\n",
        );
        assert!(!facts.unreadable);
        let outer = [5, 6, 10, 14, 19, 23, 26, 29, 34].map(|line| ("x".to_string(), line, Some(3)));
        let mut want: Vec<_> = outer.into_iter().chain([("x".to_string(), 11, Some(10)), ("New".to_string(), 39, None), ("Print".to_string(), 40, None)]).collect();
        want.sort_by_key(|&(_, line, _)| line);
        assert_eq!(linked(&facts), want);
        // An object on the right side of a declaration (log := log.New()) is a name not yet bound, so it is recorded. An object after the declaration is that variable and is not recorded.
        let receivers: Vec<_> = facts.calls.iter().filter(|c| !c.lexical).map(|c| (c.line, c.receiver.as_deref())).collect();
        assert_eq!(receivers, [(39, Some("log")), (40, None)]);
        // Only calls through an unbound object (log.New) are recorded to be looked up in that object's package. log.Print after the declaration is a method of the variable log and is not recorded.
        // That object's name (log) is recorded too. It is not the name of a package this file imports, so it may be a variable another file of the same package declares.
        let through = |name: &str, local: &str| Import { spec: String::new(), name: name.into(), local: local.into() };
        assert_eq!(facts.imports, [through("New", "log.New"), through("log", "log")]);

        // If the object is a name bound in this file (receiver, parameter), the object's name is not recorded. Imported package names are not bound, so they are recorded.
        let facts = read("a.go", "package p\n\nimport \"fmt\"\n\ntype Box struct{}\n\nfunc (b *Box) Get(c *Box) { b.Get(c); c.Get(b); fmt.Print() }\n");
        let receivers: Vec<_> = facts.calls.iter().map(|c| (c.name.as_str(), c.receiver.as_deref(), c.target)).collect();
        assert_eq!(receivers, [("Get", None, None), ("Get", None, None), ("Print", Some("fmt"), None)]);
        assert_eq!(facts.imports, [Import { spec: "fmt".into(), name: "*".into(), local: String::new() }, through("Print", "fmt.Print")]);

        // A p.X row is written only when the object is a name bound nowhere in this file. Imported packages (q, alias) and names this file does not know (far) are like that. What far is, the index decides.
        // Calls through the receiver (recv), a parameter (param), a top-level variable of this file (held), local variables (local, v) and range variables (each) have no row.
        // q.I after q is declared in a block is a method of that variable too, so no row. q.A, called twice, is one row.
        // The type T written on the receiver and parameters is not defined by this file, so it is looked up in the package, because there are calls through those names (recv.D, param.E).
        let facts = read(
            "a.go",
            "package p\n\nimport (\n\t\"example.com/q\"\n\talias \"example.com/r\"\n)\n\nvar held T\n\nfunc (recv T) m(param T, xs []T) {\n\tq.A()\n\tq.A()\n\talias.B()\n\tfar.C()\n\trecv.D()\n\tparam.E()\n\theld.F()\n\
             \tlocal := q.G()\n\tlocal.H()\n\tq := 1\n\tq.I()\n\tvar v T\n\tv.J()\n\tfor _, each := range xs {\n\t\teach.K()\n\t}\n}\n",
        );
        assert!(!facts.unreadable);
        assert_eq!(facts.calls.iter().map(|c| c.name.as_str()).collect::<String>(), "AABCDEFGHIJK");
        let asked: Vec<_> = facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| (import.name.as_str(), import.local.as_str())).collect();
        // An object name this file does not know (far) is looked up in the package too. It may be a variable another file of the same package declares. Imported package names (q, alias) are not looked up.
        assert_eq!(asked, [("A", "q.A"), ("B", "alias.B"), ("C", "far.C"), ("G", "q.G"), ("T", "T"), ("far", "far")]);

        // Methods written on a named interface are members of that type. Interfaces written inside functions too. Methods of unnamed interfaces cannot be reached by name.
        let facts = read("a.go", "package p\n\ntype R interface{ Read() }\ntype S struct{ r interface{ Skip() } }\nfunc a(w interface{ Write() }) {\n\ttype L interface{ Len() }\n}\n");
        let methods: Vec<_> = facts.symbols.iter().filter(|s| s.kind == "method").map(|s| (s.name.as_str(), s.container.as_deref(), s.binding)).collect();
        assert_eq!(methods, [("Read", Some("R"), Some(Binding::Member)), ("Skip", Some("S"), None), ("Write", Some("a"), None), ("Len", Some("L"), Some(Binding::Member))]);
    }

    /// Types written on receivers and parameters are the via of calls through those names. Type names this file does not define are written as empty-path imports to be looked up in the package.
    #[test]
    fn go_reads_types_written_on_receivers_and_parameters() {
        // (call name, via), and (imported name, in-file name) of empty-path imports.
        let seen = |name: &str, source: &str| {
            let facts = read(name, source);
            assert!(!facts.unreadable, "{source}");
            let vias: Vec<(String, Option<String>)> = facts.calls.iter().map(|call| (call.name.clone(), call.via.clone())).collect();
            let asked: Vec<(String, String)> = facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| (import.name.clone(), import.local.clone())).collect();
            (vias, asked)
        };
        let pair = |name: &str, local: &str| (name.to_string(), local.to_string());
        let via = |name: &str, of: Option<&str>| (name.to_string(), of.map(str::to_string));
        // Each form once on a receiver and once on a parameter. One pointer level and type arguments are stripped, and another package's type stays as written.
        // Slices, arrays, maps, channels, function types, pointers to pointers and variadic parameter values do not have T's methods.
        let forms = [
            ("T", Some("T")),
            ("*T", Some("T")),
            ("q.T", Some("q.T")),
            ("*q.T", Some("q.T")),
            ("T[int]", Some("T")),
            ("*T[int]", Some("T")),
            ("q.T[int]", Some("q.T")),
            ("[]T", None),
            ("[2]T", None),
            ("map[string]T", None),
            ("chan T", None),
            ("func() T", None),
            ("**T", None),
            ("*[]T", None),
        ];
        for (written, read_as) in forms {
            let want = read_as.map(|of| pair(of.rsplit('.').next().unwrap(), of));
            for source in [format!("package p\n\nfunc f(x {written}) {{ x.Do() }}\n"), format!("package p\n\nfunc (x {written}) m() {{ x.Do() }}\n")] {
                assert_eq!(seen("a.go", &source), (vec![via("Do", read_as)], want.clone().into_iter().collect()), "{source}");
            }
            // Types this file defines are not looked up in the package. Another package's type is looked up even if this file has the same name.
            let source = format!("package p\n\ntype T struct{{}}\n\nfunc (x {written}) m(y {written}) {{ x.Do(); y.Do() }}\n");
            assert_eq!(seen("a.go", &source), (vec![via("Do", read_as); 2], want.into_iter().filter(|(_, local)| local.contains('.')).collect()), "{source}");
        }
        assert_eq!(seen("a.go", "package p\n\nfunc f(i int, xs ...T) { xs.Do() }\n"), (vec![via("Do", None)], vec![]));

        // Names written together (a, b T) each have that type. Named results are the same node as parameters. Function literal parameters are read too.
        // A type name row is written only when there is a call through that name (V has none). A method's holder is written even without calls (W).
        let (vias, asked) = seen(
            "a.go",
            "package p\n\nfunc f(a, b T, c *U, d V) (r q.R) {\n\ta.A()\n\tb.B()\n\tc.C()\n\tr.D()\n\tg := func(e T) { e.E() }\n\tg(a)\n\treturn\n}\nfunc (w *W) m() {}\n",
        );
        assert_eq!(vias, [via("A", Some("T")), via("B", Some("T")), via("C", Some("U")), via("D", Some("q.R")), via("E", Some("T")), via("g", None)]);
        assert_eq!(asked, [pair("R", "q.R"), pair("T", "T"), pair("U", "U"), pair("W", "W")]);

        // Type parameters and types declared inside functions hide the same package names. Types written with those names are not read.
        // Type arguments written on the receiver's type (T of Box[T]) are type parameters of that method too. Where nothing hides them (h's parameters) they are read.
        for defined in ["", "type T struct{}\nfunc (T) String() string { return \"\" }\n"] {
            let (vias, asked) = seen(
                "a.go",
                &format!(
                    "package p\n\n{defined}type Box[K any] struct{{}}\n\nfunc f[T Stringer](x T) {{ x.String() }}\nfunc (b *Box[T]) m(x T) {{ x.String(); b.Len() }}\n\
                     func g() {{\n\ttype T struct{{}}\n\tk := func(x T) {{ x.String() }}\n\tk(T{{}})\n}}\nfunc h(x T) {{ x.String() }}\n"
                ),
            );
            let read_at_h = [via("String", None), via("String", None), via("Len", Some("Box")), via("String", None), via("k", None), via("String", Some("T"))];
            assert_eq!(vias, read_at_h, "{defined}");
            // T{} inside a function is not a call. If this file does not define T, only the T written on h's parameter is looked up in the package.
            assert_eq!(asked, if defined.is_empty() { vec![pair("T", "T")] } else { vec![] }, "{defined}");
        }

        // Even if a parameter or receiver name equals a type name, the type is read. That name in a type position is the package's type, not the value.
        let (vias, asked) = seen("a.go", "package p\n\ntype kv struct{}\n\nfunc (kv *kv) put(client client) {\n\tkv.Do()\n\tclient.Get()\n}\n");
        assert_eq!(vias, [via("Do", Some("kv")), via("Get", Some("client"))]);
        assert_eq!(asked, [pair("client", "client")]);

        // A parameter written again on the left of := at the body's top level is that parameter, not a new variable. Its type stays as written on the parameter.
        // One declared with the same name in an inner block or if is a new variable, and after that scope ends it is the parameter again.
        let (vias, _) = seen("a.go", "package p\n\nfunc f(x T) {\n\tx.A()\n\tx, err := x.B()\n\tx.C()\n\t{\n\t\tvar x = 1\n\t\tx.D()\n\t}\n\tif x := 1; x > 0 {\n\t\tx.E()\n\t}\n\tx.F()\n}\n");
        assert_eq!(vias, [via("A", Some("T")), via("B", Some("T")), via("C", Some("T")), via("D", None), via("E", None), via("F", Some("T"))]);

        // A method's holder is looked up in the package only when this file does not define that type. Holders of methods written on interfaces declared inside functions are not looked up.
        let methods = "package p\n\ntype Here struct{}\n\nfunc (h Here) A() {}\nfunc (t *There) B() {}\nfunc (t There) C() {}\nfunc (g Gen[K]) D() {}\nfunc f() {\n\ttype L interface{ Len() }\n}\n";
        assert_eq!(seen("pkg/x.go", methods).1, [pair("Gen", "Gen"), pair("There", "There")]);
        // A file the build the index reads leaves out looks up neither type names nor method holders. There is no path back to that file's methods, so other files' calls do not link to them.
        let used = "package p\n\nfunc (t *There) B(u U) { u.Do(); t.B(u) }\n";
        assert_eq!(seen("pkg/x_linux.go", used), (vec![via("Do", Some("U")), via("B", Some("There"))], vec![pair("There", "There"), pair("U", "U")]));
        assert_eq!(seen("pkg/x_windows.go", used), (vec![via("Do", Some("U")), via("B", Some("There"))], vec![]));
    }

    /// Reads, from one Go file, (name, via, name of the producing call) per call, and the in-file names of empty-path imports.
    #[allow(clippy::type_complexity)]
    fn go_calls(source: &str) -> (Vec<(String, Option<String>, Option<String>)>, Vec<String>) {
        let facts = read("a.go", source);
        assert!(!facts.unreadable, "{source}");
        let calls = facts.calls.iter().map(|call| (call.name.clone(), call.via.clone(), call.value.map(|value| facts.calls[value].name.clone()))).collect();
        (calls, facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| import.local.clone()).collect())
    }

    /// Types written on variables declared inside functions are the via of calls through those names. Reads the types written in `var x T`, literals assigned with :=, literals with their address taken, new, and type assertions.
    #[test]
    fn go_reads_types_written_on_variables_declared_in_functions() {
        // (name, via) per call.
        let vias = |source: &str| go_calls(source).0.into_iter().filter(|call| call.0 != "new").map(|(name, via, _)| (name, via)).collect::<Vec<_>>();
        let via = |name: &str, of: Option<&str>| (name.to_string(), of.map(str::to_string));
        let body = |written: &str| format!("package p\n\nfunc f(y any) {{\n\t{written}\n\tx.Do()\n}}\n");
        // The name read per form that writes a type. One pointer level and type arguments are stripped, and another package's type stays as written.
        let named = [("T", "T"), ("q.T", "q.T"), ("T[int]", "T"), ("q.T[int]", "q.T")];
        let pointed = [("*T", "T"), ("*q.T", "q.T"), ("*T[int]", "T")];
        for (written, of) in named.into_iter().chain(pointed) {
            // For var, it is the written type even with a value, in parentheses, or with several names on a line. For a type assertion, the first name has that type even if there is a second.
            let forms = [format!("var x {written}"), format!("var x {written} = make()"), format!("var (\n\t\tw int\n\t\tx {written}\n\t)"), format!("var w, x {written}"), format!("x := y.({written})"), format!("x, ok := y.({written})")];
            for form in forms {
                assert_eq!(vias(&body(&form)).last(), Some(&via("Do", Some(of))), "{form}");
                // Type names this file does not define are written to be looked up in the package.
                assert!(go_calls(&body(&form)).1.contains(&of.to_string()), "{form}");
            }
        }
        for (written, of) in named {
            // Values assigned while declaring with var are the same, in parentheses too.
            let declared = [format!("var x = {written}{{}}"), format!("var x = &{written}{{A: 1}}"), format!("var x = new({written})"), format!("var (\n\t\tw = 1\n\t\tx = &{written}{{}}\n\t)")];
            for form in [format!("x := {written}{{}}"), format!("x := {written}{{A: 1}}"), format!("x := &{written}{{}}"), format!("x := new({written})")].into_iter().chain(declared) {
                assert_eq!(vias(&body(&form)).last(), Some(&via("Do", Some(of))), "{form}");
                assert!(go_calls(&body(&form)).1.contains(&of.to_string()), "{form}");
            }
        }
        // Forms not read: literals of slices, arrays, maps and anonymous structs, make, conversions, new(*T), pointers to pointers, two values on one line, cases with several types, and var without a written type.
        let unread = [
            "x := []T{}", "x := [2]T{}", "x := [...]T{}", "x := map[string]T{}", "x := struct{}{}", "x := &[]T{}", "x := make([]T, 1)", "x := T(y)", "x := new(*T)", "x := new([]T)",
            "var x **T", "var x []T", "var x func() T", "x := y.([]T)", "x := y.(**T)", "x, w := T{}, T{}", "w, x := T{}, T{}", "var x = 1", "x := *y.(*T)",
            "var x = []T{}", "var x = &[]T{}", "var x = new(*T)", "var x, w = T{}, T{}", "var w, x = T{}, T{}", "var x = y.(T)",
        ];
        for form in unread {
            assert_eq!(vias(&body(form)).last(), Some(&via("Do", None)), "{form}");
        }
        // A copy of a name (x := y) is that name, with the type written on it.
        assert_eq!(vias(&body("x := y")).last(), Some(&via("Do", Some("any"))));
        assert_eq!(vias("package p\n\nfunc f(y any) {\n\tswitch x := y.(type) {\n\tcase T, U:\n\t\tx.Do()\n\t}\n}\n"), [via("Do", None)]);
        // A case with a comment between types also has several types. Forms with a colon after a comment are left unread.
        for written in ["case T /* c */, U:", "case T, /* c */ U:", "case T /* c */ :", "case /* c */ T, U:", "case interface{ Do() } /* c */, U:"] {
            assert_eq!(vias(&format!("package p\n\nfunc f(y any) {{\n\tswitch x := y.(type) {{\n\t{written}\n\t\tx.Do()\n\t}}\n}}\n")), [via("Do", None)], "{written}");
            assert_eq!(read("a.go", &format!("package p\n\nfunc f(y any) {{\n\tswitch x := y.(type) {{\n\t{written}\n\t\tx.Do()\n\t}}\n}}\n")).calls.pop().and_then(|call| call.target), None, "{written}");
        }

        // The type is set only by the declaration. Assigning another value later leaves it. A name written again on the left of := in the same scope is not a new variable either.
        assert_eq!(vias(&body("var x I\n\tx = T{}\n\tx = new(T)")), [via("Do", Some("I"))]);
        assert_eq!(vias(&body("x := T{}\n\tx, ok := y.(*U)")), [via("Do", Some("T"))]);
        // A name declared again in an inner scope is the inner one from that declaration to the end of the scope. Before it and outside the scope it is the outer one.
        let nested = "package p\n\nfunc f(y any) {\n\tx := T{}\n\tx.A()\n\t{\n\t\tx.B()\n\t\tx := &U{}\n\t\tx.C()\n\t}\n\tx.D()\n\tif x, ok := y.(*V); ok {\n\t\tx.E()\n\t} else {\n\t\tx.F()\n\t}\n\tx.G()\n\tgo func() {\n\t\tx.H()\n\t\tvar x W\n\t\tx.I()\n\t}()\n}\n";
        let want = [("A", "T"), ("B", "T"), ("C", "U"), ("D", "T"), ("E", "V"), ("F", "V"), ("G", "T"), ("H", "T"), ("I", "W")];
        assert_eq!(vias(nested), want.map(|(name, of)| via(name, Some(of))));
        // Type parameters and types declared inside functions hide the same package names. Types written with those names are neither read nor looked up in the package.
        for hidden in ["func f[T any](y any) {", "func (b *Box[T]) f(y any) {", "func f(y any) {\n\ttype T struct{}"] {
            for form in ["var x T", "var x *T", "x := T{}", "x := &T{}", "x := new(T)", "x := y.(T)", "x, ok := y.(*T)"] {
                let (calls, asked) = go_calls(&format!("package p\n\n{hidden}\n\t{form}\n\tx.Do()\n}}\n"));
                assert_eq!(calls.last().map(|call| call.1.as_deref()), Some(None), "{hidden} {form}");
                assert!(!asked.contains(&"T".to_string()), "{hidden} {form}");
            }
        }
        // Even if a variable name equals a type name, the type is read. A name written on the right side of the declaration is not that variable yet. Afterwards it is (x := &client).
        assert_eq!(vias(&body("client := client{}\n\tclient.Get()\n\tx := &client")), [via("Get", Some("client")), via("Do", Some("client"))]);
    }

    /// Records on definitions the type of the value functions, methods and methods written on interfaces return. Several results return the list's text, and rows take each result out by position.
    /// Type names this file does not define are written to be looked up in the package.
    #[test]
    fn go_reads_result_types_of_functions_and_methods() {
        // (name, return type) per definition, and the in-file names of empty-path imports.
        let seen = |name: &str, source: &str| {
            let facts = read(name, source);
            assert!(!facts.unreadable, "{source}");
            let returns: Vec<(String, Option<String>)> = facts.symbols.iter().filter(|symbol| symbol.kind != "type" && symbol.kind != "interface").map(|symbol| (symbol.name.clone(), symbol.returns.clone())).collect();
            (returns, facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| import.local.clone()).collect::<Vec<_>>())
        };
        let gives = |name: &str, of: Option<&str>| (name.to_string(), of.map(str::to_string));
        // The name read per form that writes results. One pointer level and type arguments are stripped, and another package's type stays as written. Forms not read are the same as for parameters.
        // Predeclared type names are not read.
        let forms = [
            ("T", Some("T")), ("*T", Some("T")), ("q.T", Some("q.T")), ("*q.T", Some("q.T")), ("T[int]", Some("T")), ("*T[int]", Some("T")), ("q.T[int]", Some("q.T")),
            ("func() T", None), ("**T", None), ("*[]T", None), ("error", None), ("string", None), ("*int", None), ("any", None),
            // Containers are their written text as is. What is looked up in the package is the element's name.
            ("[]T", Some("[]T")), ("[2]T", Some("[2]T")), ("map[string]T", Some("map[string]T")), ("chan T", Some("chan T")),
        ];
        for (written, read_as) in forms {
            // A single result, alone or in parentheses, then several results: first, named, written with grouped names, and second. Once each on a function, a method, and a method written on an interface.
            // Several results return the list's text when one of them is read. A function type is read as a result in a list: the row of its text gives the value of calling it.
            let in_list = read_as.or(Some(written).filter(|written| written.starts_with("func")));
            // The first result's row has an empty name: the list is its first value.
            let lists = [(format!("({written}, error)"), vec![""]), (format!("(x {written}, err error)"), vec![""]), (format!("(a, b {written})"), vec!["", "#1"]), (format!("(error, {written})"), vec!["#1"])];
            let results = [(written.to_string(), read_as, vec![]), (format!("({written})"), read_as, vec![])].into_iter().chain(lists.into_iter().map(|(list, at)| (list, in_list, at)));
            for (result, of, at) in results {
                let source = format!("package p\n\nfunc f() {result} {{ return }}\nfunc (r R) m(i int) {result} {{ return }}\ntype I interface {{\n\tn() {result}\n}}\n");
                let returned = of.map(|of| if at.is_empty() { of } else { result.as_str() });
                let (returns, asked) = seen("a.go", &source);
                assert_eq!(returns, [gives("f", returned), gives("m", returned), gives("n", returned)], "{result}");
                let rows: Vec<_> = go_typed(&source).into_iter().filter(|row| row.0 == result && (row.1.is_empty() || row.1.starts_with('#'))).map(|row| (row.1, row.2)).collect();
                assert_eq!(rows, at.iter().map(|at| (at.to_string(), of.unwrap_or_default().to_string())).filter(|_| of.is_some()).collect::<Vec<_>>(), "{result}");
                // The return type name and the method's holder are looked up in the package, never the list's text. Files dropped from the build do not look them up.
                assert_eq!(asked, [Some("R"), of.and_then(|of| of.rsplit([']', ' ']).next())].into_iter().flatten().collect::<Vec<_>>(), "{result}");
                assert_eq!(seen("a_windows.go", &source), (returns, vec![]), "{result}");
            }
        }
        // Functions without results and results of function types written on parameters are not the definition's return type. A function literal held in one name reads its first written result. Types this file defines are not looked up in the package.
        let source = "package p\n\ntype T struct{}\ntype F func() *T\n\nfunc f() {}\nfunc g() *T { return nil }\nvar h = func() *T { return nil }\nfunc k(cb func() *T) {\n\tl := func() *T { return nil }\n\tl()\n}\n";
        assert_eq!(seen("a.go", source), (vec![gives("f", None), gives("g", Some("T")), gives("h", Some("T")), gives("k", None), gives("l", Some("T"))], vec![]));
        // Type parameters and types declared inside functions hide the same package names. Return types written with those names are neither read nor looked up in the package.
        // The same goes for type arguments written on the receiver's type and type parameters of type declarations. Where nothing hides them (plain) they are read.
        let hidden = "package p\n\ntype Box[K any] struct{}\ntype Seq[T any] interface {\n\tAt() T\n\tSelf() Seq[T]\n}\n\
            func a[T any]() (z T) { return }\nfunc b[T any]() (*T, error) { return nil, nil }\nfunc (x *Box[T]) Get() (z T) { return }\nfunc (x *Box[T]) Own() *Box[T] { return x }\n\
            func local() T {\n\ttype T struct{}\n\treturn T{}\n}\nfunc plain() T { return T{} }\n";
        let want = [("At", None), ("Self", Some("Seq")), ("a", None), ("b", None), ("Get", None), ("Own", Some("Box")), ("local", None), ("plain", Some("T"))];
        assert_eq!(seen("a.go", hidden), (want.map(|(name, of)| gives(name, of)).to_vec(), vec!["T".to_string()]));
    }

    /// A variable declared from one call, and a call directly through the value a call returned, record the producing call. The type comes at query time from the return type of the definition that call links to.
    /// With several names on the left, each later name is the result at its position (`#1`, `#2`), the step that takes it out of the definition's list of results. The first name is the list, which is its first result.
    #[test]
    fn go_variables_declared_from_a_call_are_its_results() {
        // (name, via, name of the producing call) of the last call.
        let last = |written: &str| go_calls(&format!("package p\n\nfunc h(y T, cb func() *T, s struct{{ f func() *T }}) {{\n\t{written}\n}}\n")).0.pop().unwrap();
        let call = |name: &str, via: Option<&str>, value: Option<&str>| (name.to_string(), via.map(str::to_string), value.map(str::to_string));
        // A name on the left is the value the call returned at its position. Bare calls, calls through a package name, calls of a value's method and calls with type arguments produce values.
        let valued = [
            ("x := f()\n\tx.Do()", "f"), ("x, err := f()\n\tx.Do()", "f"), ("var x = f()\n\tx.Do()", "f"), ("var x, err = f()\n\tx.Do()", "f"), ("var (\n\t\tx = f()\n\t)\n\tx.Do()", "f"),
            ("x := q.F()\n\tx.Do()", "F"), ("x, _ := y.M(1)\n\tx.Do()", "M"), ("x := f[int, string]()\n\tx.Do()", "f"), ("if x, err := f(); err == nil {\n\t\tx.Do()\n\t}", "f"),
            ("_, x := f()\n\tx.Do()", "f"), ("a, x := f()\n\tx.Do()", "f"), ("var a, x = f()\n\tx.Do()", "f"), ("a, x := f[int, string](1)\n\tx.Do()", "f"),
            // A call directly through the value a call returned. In a chain each call produces a value in turn, from the first.
            ("f().Do()", "f"), ("q.F().Do()", "F"), ("y.M().Do()", "M"), ("f().M().Do()", "M"), ("x := f().M()\n\tx.Do()", "M"), ("x := s.f()\n\tx.Do()", "f"),
        ];
        for (written, from) in valued {
            assert_eq!(last(written), call("Do", None, Some(from)), "{written}");
        }
        // If the producing call is a method of a value, the object's type is recorded on that call. A middle call of a chain records the previous call as its value.
        let (calls, asked) = go_calls("package p\n\nfunc h(y T) {\n\tx := y.M()\n\tx.N().Do()\n\tq.F().Do()\n\tg().Do()\n}\n");
        assert_eq!(calls, [call("M", Some("T"), None), call("N", None, Some("M")), call("Do", None, Some("N")), call("F", None, None), call("Do", None, Some("F")), call("g", None, None), call("Do", None, Some("g"))]);
        // Calls through values do not write rows to look up in the package. There are only rows for the producing calls (q.F, g), the type name (T), and the object name not imported (q).
        assert_eq!(asked, ["q.F", "T", "g", "q"]);
        // The step after the producing call is the name's position. A single name and the first name take the value as is.
        let field = |written: &str| read("a.go", &format!("package p\n\nfunc h() {{\n\t{written}\n\tx.Do()\n}}\n")).calls.pop().and_then(|call| call.field);
        let at = |step: &str| Some(step.to_string());
        assert_eq!([field("x := f()"), field("x, err := f()"), field("a, x := f()"), field("var a, b, x = f()"), field("a, x := f[K, V](1)")], [None, None, at("#1"), at("#2"), at("#1")]);
        // A parenthesized call, what a returned pointer points to, and the address of a field of the value are that value.
        for written in ["x := (f())", "x := *f()", "x := &f().v"] {
            assert_eq!(last(&format!("{written}\n\tx.Do()")), call("Do", None, Some("f")), "{written}");
        }
        // Forms not read: a declaration with two values and the value of calling a function a call returned.
        let unread = ["x, a := f(), g()", "x := f()()"];
        for written in unread {
            assert_eq!(last(&format!("{written}\n\tx.Do()")), call("Do", None, None), "{written}");
        }
        assert_eq!((last("(f()).Do()"), last("(*f()).Do()"), last("f()().Do()")), (call("Do", None, None), call("Do", None, None), call("Do", None, None)));
        // The type is set only by the declaration. A declaration with a written type has that type even with a value, and assigning a call's value later leaves it.
        for written in ["var x I = f()", "var x I\n\tx = f()", "var x I\n\tx, err = f()", "x := I{}\n\tx = f()"] {
            assert_eq!(last(&format!("{written}\n\tx.Do()")), call("Do", Some("I"), None), "{written}");
        }
        assert_eq!(last("var x []T = f()\n\tx.Do()"), call("Do", None, None), "a declaration with an unread written type does not take the call's value either");
        // Assigning a value in an inner scope is not a declaration either. Inside that scope it is still the variable declared outside.
        let inner = go_calls("package p\n\nfunc h() {\n\tvar x I\n\ty := g()\n\tif true {\n\t\tx = f()\n\t\ty = f()\n\t\tx.A()\n\t\ty.B()\n\t}\n}\n").0;
        assert_eq!(inner[inner.len() - 2..], [call("A", Some("I"), None), call("B", None, Some("g"))]);
        assert_eq!(last("var x any\n\tx = f()\n\tx.Do()"), call("Do", Some("any"), None));
        // The value of calling a function held in a parameter, local variable or function-typed field is not the value the same-named package function produces.
        // Calls of parameters and local variables are not kept, so there is no producing call. Calls of fields are kept but are not bare calls, so they do not link to package functions.
        // The value of calling a parameter with a written function type is the first result written on that type. Values of calling variables holding fields or methods are not read.
        for (param, written, via) in [("cb", "x := cb()", Some("T")), ("fn", "cb := y.Get\n\tx := cb()", None), ("fn", "var cb = y.Get\n\tx, err := cb()", None)] {
            let (calls, asked) = go_calls(&format!("package p\n\nfunc cb() *U {{ return nil }}\nfunc h(y T, {param} func() *T) {{\n\t{written}\n\tx.Do()\n}}\n"));
            assert_eq!((calls.last(), asked.contains(&"cb".to_string())), (Some(&call("Do", via, None)), false), "{written}");
        }
        let (calls, asked) = go_calls("package p\n\nfunc f() *T { return nil }\nfunc h(s struct{ f func() *U }) {\n\tx := s.f()\n\tx.Do()\n}\n");
        assert_eq!((calls, asked), (vec![call("f", None, None), call("Do", None, Some("f"))], vec!["T".to_string()]));
        let field = read("a.go", "package p\n\nfunc f() *T { return nil }\nfunc h(s struct{ f func() *U }) {\n\tx := s.f()\n\tx.Do()\n}\n");
        assert!(field.calls.iter().all(|c| !c.lexical && c.target.is_none() && c.receiver.is_none()), "a call of a field is neither a bare call nor a call through an unbound name");
        // The value of calling a local variable holding a function literal links to that definition and has the type of the first result written on that literal. The same if the variable has a named function type written on it. The called value is not that function type.
        let named = read("a.go", "package p\n\ntype Handler func() *U\n\nfunc (h Handler) M() {}\n\nfunc h() {\n\tvar cb Handler = func() *U { return nil }\n\tx := cb()\n\tx.M()\n}\n");
        assert_eq!(named.symbols.iter().filter_map(|symbol| Some((symbol.name.as_str(), symbol.returns.as_deref()?))).collect::<Vec<_>>(), [("Handler", "Handler"), ("cb", "U")]);
        assert_eq!(named.calls.iter().map(|c| (c.name.as_str(), c.via.as_deref(), c.target.map(|at| named.symbols[at].name.as_str()))).collect::<Vec<_>>(), [("cb", None, Some("cb")), ("M", None, None)]);
        let literal = read("a.go", "package p\n\nfunc h() {\n\tmk := func() *T { return nil }\n\tx := mk()\n\tx.Do()\n}\n");
        assert_eq!(literal.calls.iter().map(|c| (c.name.as_str(), c.target.map(|at| (literal.symbols[at].name.as_str(), literal.symbols[at].returns.clone())))).collect::<Vec<_>>(), [("mk", Some(("mk", Some("T".to_string())))), ("Do", None)]);

        // A name declared again in an inner scope is the inner one from that declaration to the end of the scope. Before it and outside the scope it is the outer one.
        // A name written again on the left of := in the same scope is not a new variable. It keeps the value first declared.
        let nested = "package p\n\nfunc h() {\n\tx, a := f()\n\tx.A()\n\t{\n\t\tx.B()\n\t\tx := g()\n\t\tx.C()\n\t}\n\tx.D()\n\tx, b := g()\n\tx.E()\n\tfor x := k(); ; {\n\t\tx.F()\n\t}\n\tx.G()\n}\n";
        let values: Vec<_> = go_calls(nested).0.into_iter().filter(|c| c.0.len() == 1 && c.0 <= "G".to_string() && c.0 >= "A".to_string()).map(|c| (c.0, c.2)).collect();
        let want = [("A", "f"), ("B", "f"), ("C", "g"), ("D", "f"), ("E", "f"), ("F", "k"), ("G", "f")];
        assert_eq!(values, want.map(|(name, from)| (name.to_string(), Some(from.to_string()))));
        // Parameters and named results written again on the left of := at the body's top level are not new variables. They keep their written types.
        let (calls, _) = go_calls("package p\n\nfunc h(x I) (r *R) {\n\tx, err := f()\n\tx.A()\n\tr, ok := g()\n\tr.B()\n\tgo func(r I) {\n\t\tr, err := f()\n\t\tr.C()\n\t}(x)\n}\n");
        assert_eq!(calls.into_iter().filter(|c| c.0.len() == 1 && c.0 != "f" && c.0 != "g").collect::<Vec<_>>(), [call("A", Some("I"), None), call("B", Some("R"), None), call("C", Some("I"), None)]);
    }

    /// Reads forms where the object's type is written at or next to the call: calls directly through type assertions and literals, type switch cases, unnamed interfaces, calls with type arguments, and conversions to named types.
    #[test]
    fn go_reads_types_written_at_the_call() {
        // (name, via, field passed through) of the last call.
        let last = |source: &str| read("a.go", source).calls.pop().map(|call| (call.name, call.via, call.field)).unwrap();
        let via = |of: Option<&str>| ("Do".to_string(), of.map(str::to_string), None);
        let body = |written: &str| format!("package p\n\nfunc f(y any) {{\n\t{written}\n}}\n");
        // Calls directly through type assertions and literals. The forms read are the same as those assigned with :=. One pointer level and type arguments are stripped, and one level of parentheses and & are skipped.
        let read_as = [
            ("y.(T).Do()", "T"), ("y.(*T).Do()", "T"), ("y.(q.T).Do()", "q.T"), ("y.(*q.T).Do()", "q.T"), ("y.(T[int]).Do()", "T"), ("y.(*T[int]).Do()", "T"),
            ("T{}.Do()", "T"), ("T{A: 1}.Do()", "T"), ("(T{}).Do()", "T"), ("(&T{}).Do()", "T"), ("q.T{}.Do()", "q.T"), ("(&q.T{}).Do()", "q.T"), ("T[int]{}.Do()", "T"),
        ];
        for (written, of) in read_as {
            assert_eq!(last(&body(written)), via(Some(of)), "{written}");
            assert!(go_calls(&body(written)).1.contains(&of.to_string()), "{written}");
        }
        assert_eq!(last(&body("y.(*T).f.g.Do()")), ("Do".to_string(), Some("T".to_string()), Some("f.g".to_string())));
        // Forms not read. Those values do not have T's methods. Parenthesized type assertions and dereferenced ones are not read either.
        for written in ["y.([]T).Do()", "y.(**T).Do()", "y.(map[string]T).Do()", "y.(func() T).Do()", "(y.(T)).Do()", "(*y.(*T)).Do()", "[]T{}.Do()", "map[string]T{}.Do()", "struct{}{}.Do()", "(&[]T{}).Do()", "(*T{}).Do()"] {
            assert_eq!(last(&body(written)), via(None), "{written}");
        }
        // The name a type switch binds has that type inside a case with a single type. In a case with several types, default, and case nil, it keeps y's type, so it is not read.
        let switched = "package p\n\nfunc f(y any) {\n\tswitch x := y.(type) {\n\tcase T:\n\t\tx.A()\n\tcase *q.U:\n\t\t// 주석\n\t\tx.B()\n\t\tx, err := g()\n\t\tx.C()\n\t\tif x := h(); x != nil {\n\t\t\tx.D()\n\t\t}\n\t\tfunc() { x.E() }()\n\
            \tcase V, W:\n\t\tx.F()\n\tcase nil:\n\t\tx.G()\n\tcase []T:\n\t\tx.H()\n\tdefault:\n\t\tx.I()\n\t}\n\tswitch y.(type) {\n\tcase T:\n\t\tx.J()\n\t}\n}\n";
        let seen: Vec<_> = go_calls(switched).0.into_iter().filter(|call| call.0.len() == 1 && call.0 != "g" && call.0 != "h").map(|(name, via, value)| (name, via.or(value))).collect();
        // A name written again on the left of := in the same case is not a new variable, and a name declared in an inner block belongs to that block.
        let want = [("A", Some("T")), ("B", Some("q.U")), ("C", Some("q.U")), ("D", Some("h")), ("E", Some("q.U")), ("F", None), ("G", None), ("H", None), ("I", None), ("J", None)];
        assert_eq!(seen, want.map(|(name, of)| (name.to_string(), of.map(str::to_string))));
        // Type parameters and types declared inside functions hide the same package names. Types written with those names are neither read nor looked up in the package.
        for hidden in ["func f[T any](y any) {", "func (b *Box[T]) f(y any) {", "func f(y any) {\n\ttype T struct{ U }"] {
            for written in ["y.(T).Do()", "y.(*T).Do()", "T{}.Do()", "(&T{}).Do()", "switch x := y.(type) {\n\tcase T:\n\t\tx.Do()\n\t}", "x := T(y)\n\tx.Do()", "T(y).Do()"] {
                let (calls, asked) = go_calls(&format!("package p\n\ntype T struct{{}}\nfunc (T) Do() {{}}\n\n{hidden}\n\t{written}\n}}\n"));
                let read = read("a.go", &format!("package p\n\ntype T struct{{}}\nfunc (T) Do() {{}}\n\n{hidden}\n\t{written}\n}}\n"));
                assert_eq!(calls.last().map(|call| (call.0.as_str(), call.1.as_deref())), Some(("Do", None)), "{hidden} {written}");
                // The call T(y) read as a conversion calls the hidden name. It links to the type inside the function, and that type is not recorded as returning its own name.
                assert!(read.calls.iter().all(|call| call.value.and_then(|value| read.calls[value].target).is_none_or(|target| read.symbols[target].returns.is_none())), "{hidden} {written}");
                assert!(!asked.contains(&"T".to_string()), "{hidden} {written}");
            }
        }

        // A call through a name typed with an unnamed interface links to the method written directly on that interface. (call name, line of the linked definition).
        let targets = |source: &str| {
            let facts = read("a.go", source);
            assert!(!facts.unreadable, "{source}");
            facts.calls.iter().map(|call| (call.name.clone(), call.target.map(|at| facts.symbols[at].line))).collect::<Vec<_>>()
        };
        let line = |name: &str, at: Option<usize>| (name.to_string(), at);
        let inline = "package p\n\ntype I interface{ Close() }\n\nfunc f(y any, z interface {\n\tDo()\n}) {\n\tz.Do()\n\tif x, ok := y.(interface{ Do(); Len() int }); ok {\n\t\tx.Do()\n\t\tx.Len()\n\t\tx.Close()\n\t}\n\
            \tw := y.(interface {\n\t\tI\n\t\tDo()\n\t})\n\tw.Do()\n\tw.Close()\n\tvar v interface{ Do() }\n\tv.Do()\n\tswitch u := y.(type) {\n\tcase interface{ Do() }:\n\t\tu.Do()\n\tcase interface{ Len() int }, I:\n\t\tu.Len()\n\t}\n}\n";
        // Methods not on that interface (ones of embedded interfaces) and cases with several types are not linked.
        let want = [("Do", Some(6)), ("Do", Some(9)), ("Len", Some(9)), ("Close", None), ("Do", Some(16)), ("Close", None), ("Do", Some(20)), ("Do", Some(23)), ("Len", None)];
        assert_eq!(targets(inline), want.map(|(name, at)| line(name, at)));
        // A name declared earlier in the same scope and written again on the left of := is not a new variable. It keeps the type declared first.
        assert_eq!(targets("package p\n\nfunc f(y any) {\n\tx := T{}\n\tx, ok := y.(interface{ Do() })\n\tx.Do()\n}\n"), [line("Do", None)]);

        // Calls with type arguments produce values too. These are forms the grammar reads as index expressions or conversions. (name, via, name of the producing call) of the last call.
        let valued = |written: &str| go_calls(&body(written)).0.pop().unwrap();
        let from = |name: &str| ("Do".to_string(), None, Some(name.to_string()));
        for (written, name) in [
            ("x := g[int]()\n\tx.Do()", "g"), ("x := g[int](y)\n\tx.Do()", "g"), ("x, err := g[int, string](y)\n\tx.Do()", "g"), ("var x = g[int](y)\n\tx.Do()", "g"), ("x := q.G[int](y)\n\tx.Do()", "G"),
            ("x := q.G[int](y, y)\n\tx.Do()", "G"), ("g[int]().Do()", "g"), ("g[int](y).Do()", "g"), ("q.G[int](y).Do()", "G"),
            // Conversions have the same form. If the called name links to a type definition, that type returns its own name.
            ("x := T(y)\n\tx.Do()", "T"), ("T(y).Do()", "T"), ("q.T(y).Do()", "T"), ("x := T[int](y)\n\tx.Do()", "T"),
        ] {
            assert_eq!(valued(written), from(name), "{written}");
        }
        // Conversions to unnamed types and to pointer types are not read. (*T)(y) has the same syntax as calling a function through a pointer.
        for written in ["x := (*T)(y)\n\tx.Do()", "(*q.T)(y).Do()", "x := []T(y)\n\tx.Do()", "x := (T)(y)\n\tx.Do()"] {
            assert_eq!(valued(written), ("Do".to_string(), None, None), "{written}");
        }
        // Package top-level types are recorded as returning their own name. Aliases and types declared inside functions are not. Variables do not record the type of their called value.
        let kinds = read("a.go", "package p\n\ntype T struct{}\ntype (\n\tI interface{ M() }\n\tF func() *T\n)\ntype A = T\ntype G[K any] struct{}\n\nvar fs = map[string]F{}\n\nfunc f() {\n\ttype L struct{}\n}\n");
        let returns: Vec<_> = kinds.symbols.iter().map(|symbol| (symbol.name.as_str(), symbol.returns.as_deref())).collect();
        assert_eq!(returns, [("T", Some("T")), ("I", Some("I")), ("M", None), ("F", Some("F")), ("A", None), ("G", Some("G")), ("fs", None), ("f", None), ("L", None)]);
    }

    /// Written-type rows (holder, name, type, order).
    fn go_typed(source: &str) -> Vec<(String, String, String, u32)> {
        let facts = read("a.go", source);
        assert!(!facts.unreadable, "{source}");
        facts.typed.iter().map(|typed| (typed.holder.clone(), typed.name.clone(), typed.of.clone(), typed.rank)).collect()
    }

    /// Records holder, name and written type for each field of a named struct. Calls through fields record the type of the first name and the path of fields passed through.
    #[test]
    fn go_reads_struct_field_types_and_calls_through_fields() {
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        let asked = |source: &str| read("a.go", source).imports.into_iter().filter(|import| import.spec.is_empty()).map(|import| import.local).collect::<Vec<_>>();
        // The names read per form that writes a type are the same as for parameters. Unread forms and predeclared type names give rows with an empty type. There is one row per field regardless of form.
        let forms = [
            ("T", "T"), ("*T", "T"), ("q.T", "q.T"), ("*q.T", "q.T"), ("T[int]", "T"), ("*T[int]", "T"), ("q.T[int]", "q.T"),
            ("**T", ""), ("*[]T", ""), ("struct{ t T }", ""), ("interface{ Do() }", ""),
            ("string", ""), ("error", ""), ("*int", ""), ("any", ""),
        ];
        for (written, of) in forms {
            // Unparenthesized and parenthesized declarations, and fields with tags.
            for source in [format!("package p\n\ntype S struct {{\n\tf {written}\n}}\n"), format!("package p\n\ntype (\n\tS struct {{\n\t\tf {written} `json:\"f\"`\n\t}}\n)\n")] {
                assert_eq!(go_typed(&source), [row("S", "f", of)], "{source}");
                // Type names this file does not define are written to be looked up in the package. Unread fields are not written.
                assert_eq!(asked(&source), if of.is_empty() { vec![] } else { vec![of.to_string()] }, "{source}");
            }
        }
        // For a field written as a container, the container's text is the type, and a row with that text as holder records the step that takes out an element and the element type. What is looked up in the package is the element's name.
        for (written, step) in [("[]T", "[]"), ("[2]T", "[]"), ("map[string]T", "[]"), ("chan T", "<-")] {
            let source = format!("package p\n\ntype S struct {{\n\tf {written}\n}}\n");
            assert_eq!(go_typed(&source), [row("S", "f", written), row(written, step, "T")], "{source}");
            assert_eq!(asked(&source), ["T"], "{source}");
        }
        // Names written together (a, b T) get one row each. A field written with a type parameter is not that package name, so its row has an empty type.
        // Fields inside an anonymous struct used as a field type (deep) and fields of structs declared inside functions (t) are not recorded.
        let source = "package p\n\ntype T struct{}\n\ntype S struct {\n\ta, b T\n\tin   struct{ deep T }\n\tM    func()\n}\n\ntype Box[T any] struct {\n\tv T\n\tw *S\n}\n\nfunc f() {\n\ttype L struct{ t T }\n}\n";
        assert_eq!(go_typed(source), [row("Box", "v", ""), row("Box", "w", "S"), row("S", "M", ""), row("S", "a", "T"), row("S", "b", "T"), row("S", "in", "")]);
        assert_eq!(asked(source), Vec::<String>::new());

        // (name, via, path of fields passed through, name of the producing call) per call.
        let last = |written: &str| {
            let facts = read("a.go", &format!("package p\n\nfunc h(s *S, xs []S) {{\n\t{written}\n}}\n"));
            assert!(!facts.unreadable, "{written}");
            let call = facts.calls.last().unwrap();
            (call.name.clone(), call.via.clone(), call.field.clone(), call.value.map(|value| facts.calls[value].name.clone()), call.receiver.clone())
        };
        let call = |via: Option<&str>, field: Option<&str>, value: Option<&str>| ("Do".to_string(), via.map(str::to_string), field.map(str::to_string), value.map(str::to_string), None);
        // The type written on the first name is via and the fields passed through are the path. A variable declared holding one field is that field.
        let through = [
            ("s.a.Do()", "a"), ("s.a.b.Do()", "a.b"), ("x := s.a\n\tx.Do()", "a"), ("var x = s.a\n\tx.Do()", "a"), ("var (\n\t\tx = s.a.b\n\t)\n\tx.Do()", "a.b"),
            ("x := s.a\n\ty := x.b\n\ty.Do()", "a.b"), ("x := s.a\n\tx.b.Do()", "a.b"),
            // A copy, an address, what a pointer points to and a parenthesized value are the value itself.
            ("x := &s.a\n\tx.Do()", "a"), ("x := *s.a\n\tx.Do()", "a"), ("x := (s.a)\n\tx.Do()", "a"), ("y := s\n\tx := &y.a\n\tx.Do()", "a"), ("var y = *s\n\ty.a.Do()", "a"),
        ];
        for (written, path) in through {
            assert_eq!(last(written), call(Some("S"), Some(path), None), "{written}");
        }
        // A field of the value a call returned records that call as the value and the field as the path.
        for written in ["f().a.Do()", "x := f().a\n\tx.Do()", "x := f()\n\tx.a.Do()"] {
            assert_eq!(last(written), call(None, Some("a"), Some("f")), "{written}");
        }
        // A path starting with a name not bound in this file is recorded from that name. The holder name is empty. It may be a package name or a variable another file of the same package declares.
        assert_eq!(last("q.V.Do()"), call(Some(""), Some("q.V"), None));
        assert_eq!(last("q.V.a.Do()"), call(Some(""), Some("q.V.a"), None));
        // An element taken from a field has the taking step as one segment of the path. Elements of parameters written as containers are resolved here, and the element type is via.
        assert_eq!((last("s.fs[0].Do()"), last("s.fs[0].a.Do()")), (call(Some("S"), Some("fs.[]"), None), call(Some("S"), Some("fs.[].a"), None)));
        assert_eq!((last("xs[0].Do()"), last("xs[0].a.Do()")), (call(Some("S"), None, None), call(Some("S"), Some("a"), None)));
        // A copy of a container keeps its elements, and so does a slice of it.
        for written in ["ys := xs\n\tys[0].Do()", "ys := xs[1:]\n\tys[0].Do()", "y := &xs[0]\n\ty.Do()"] {
            assert_eq!(last(written), call(Some("S"), None, None), "{written}");
        }
        // Forms not read: calls written directly on a parenthesized value, paths starting directly from a container, and two values on one line.
        for written in ["(s.a).Do()", "xs.a.Do()", "x, y := s.a, s.b\n\tx.Do()"] {
            assert_eq!(last(written), call(None, None, None), "{written}");
        }
        // Calls through fields do not write rows under field names to look up in the package. Only the first name's type (S) is looked up.
        assert_eq!(asked("package p\n\nfunc h(s *S) {\n\ts.a.b.Do()\n}\n"), ["S"]);
    }

    /// Calls through elements taken out of containers (slices, arrays, maps, channels) are read by the element type. Elements of containers written inside functions are resolved when read,
    /// and containers in places other files read (fields, return types, named containers, top-level variables) record the taking step as one path segment. `[]` is by position, `<-` by receiving.
    #[test]
    fn go_reads_calls_through_container_elements() {
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        // (via, path passed through, name of the producing call) of the last Do call.
        let last = |written: &str| {
            let facts = read("a.go", &format!("package p\n\nimport \"example.com/q\"\n\nfunc h[K any](s *S, xs []*T, m map[string]T, ch chan T, n int, ts Ts, ks []K, vs ...*T) {{\n\t{written}\n}}\n"));
            assert!(!facts.unreadable, "{written}");
            let call = facts.calls.iter().rfind(|call| call.name == "Do").unwrap();
            (call.via.clone(), call.field.clone(), call.value.map(|value| facts.calls[value].name.clone()))
        };
        let call = |via: Option<&str>, field: Option<&str>, value: Option<&str>| (via.map(str::to_string), field.map(str::to_string), value.map(str::to_string));
        // Containers written inside functions: taken by position, the second name of range, a name declared holding one element, a value received from a channel, and the name of a single-name range over a channel.
        // The same goes for literals and make, variadic parameters, nested containers, sliced containers, a range directly over a container literal, and fields of anonymous structs written as elements.
        let local = [
            "xs[0].Do()", "for _, x := range xs {\n\t\tx.Do()\n\t}", "x := xs[0]\n\tx.Do()", "m[\"k\"].Do()", "x, ok := m[\"k\"]\n\tx.Do()", "for _, x := range m {\n\t\tx.Do()\n\t}",
            "x := <-ch\n\tx.Do()", "x, ok := <-ch\n\tx.Do()", "for x := range ch {\n\t\tx.Do()\n\t}", "select {\n\tcase x := <-ch:\n\t\tx.Do()\n\t}",
            "var ys [2]T\n\tys[0].Do()", "ys := []*T{}\n\tys[0].Do()", "ys := map[int]T{}\n\tys[0].Do()", "ys := make([]T, 2)\n\tys[0].Do()", "ys := make(chan *T)\n\ty := <-ys\n\ty.Do()", "vs[0].Do()",
            "var g [][]T\n\tg[0][1].Do()", "var g map[string][]T\n\tfor _, row := range g {\n\t\tfor _, x := range row {\n\t\t\tx.Do()\n\t\t}\n\t}",
            "xs[1:][0].Do()", "for _, x := range xs[1:] {\n\t\tx.Do()\n\t}", "for _, x := range []T{} {\n\t\tx.Do()\n\t}",
            "tests := []struct{ in T }{}\n\tfor _, tc := range tests {\n\t\ttc.in.Do()\n\t}", "for _, tc := range []struct {\n\t\tname string\n\t\tin   *T\n\t}{} {\n\t\ttc.in.Do()\n\t}",
        ];
        for written in local {
            assert_eq!(last(written), call(Some("T"), None, None), "{written}");
        }
        // Containers in places other files read. The walk goes from the container text written there to the element type.
        let far = [
            ("s.fs[0].Do()", call(Some("S"), Some("fs.[]"), None)),
            ("for _, x := range s.fs {\n\t\tx.a.Do()\n\t}", call(Some("S"), Some("fs.[].a"), None)),
            ("x := <-s.ch\n\tx.Do()", call(Some("S"), Some("ch.<-"), None)),
            ("for x := range s.ch {\n\t\tx.Do()\n\t}", call(Some("S"), Some("ch.<-"), None)),
            ("ts[0].Do()", call(Some("Ts"), Some("[]"), None)),
            ("f()[0].Do()", call(None, Some("[]"), Some("f"))),
            ("for _, x := range s.All() {\n\t\tx.Do()\n\t}", call(None, Some("[]"), Some("All"))),
            ("x := <-f()\n\tx.Do()", call(None, Some("<-"), Some("f"))),
            ("all[0].Do()", call(Some(""), Some("all.[]"), None)),
        ];
        for (written, read_as) in far {
            assert_eq!(last(written), read_as, "{written}");
        }
        // Forms not read. Single-name ranges over slices, maps and integers (index, key, count) are receiving steps, so they do not continue in containers without that row.
        assert_eq!((last("for x := range s.fs {\n\t\tx.Do()\n\t}"), last("for x, _ := range s.fs {\n\t\tx.Do()\n\t}")), (call(Some("S"), Some("fs.<-"), None), call(None, None, None)));
        // The container itself, sliced containers, mismatched steps, ranges that do not declare (=), parenthesized receives, containers whose elements cannot be read, containers whose element is a type parameter, and unread fields of element structs.
        // Indexing right after an imported name (q.All[0]) has the same text as a type with type arguments (q.F[T]), so it is not read. A range over that name takes the same path and drops out too.
        let unread = [
            "for x := range xs {\n\t\tx.Do()\n\t}", "for x := range m {\n\t\tx.Do()\n\t}", "for x, _ := range m {\n\t\tx.Do()\n\t}", "xs.Do()", "xs[1:].Do()", "ch[0].Do()", "x := <-xs\n\tx.Do()",
            "var x U\n\tfor _, x = range xs {\n\t}\n\tx.Do()", "(<-ch).Do()", "var bs []byte\n\tbs[0].Do()", "var fs []func() T\n\tfs[0].Do()", "ks[0].Do()", "for _, x := range []K{} {\n\t\tx.Do()\n\t}",
            "tests := []struct{ name string; f func() T; T }{}\n\ttests[0].name.Do()\n\ttests[0].f.Do()\n\ttests[0].Do()", "tests := []struct{ in K }{}\n\ttests[0].in.Do()", "q.All[0].Do()", "q.F[int].Do()", "for _, x := range q.All {\n\t\tx.Do()\n\t}",
        ];
        for written in unread {
            let read_as = if written.starts_with("var x U") { call(Some("U"), None, None) } else { call(None, None, None) };
            assert_eq!(last(written), read_as, "{written}");
        }
        // One row per container level. The holder is the container's text and the name is the taking step. For named containers and top-level variables, the container is the ancestor. Types taking type parameters are not recorded.
        // Containers used only inside functions ([]*U) write no rows. What is looked up in the package is the element's name.
        let source = "package p\n\ntype Ts []*T\ntype Gs[K any] []*T\n\ntype S struct {\n\tg  map[string][]T\n\tch <-chan T\n\tbs []byte\n\trs []struct {\n\t\tin *R\n\t\tn  int\n\t}\n}\n\nvar all = []T{}\n\nfunc f() [2]T { return [2]T{} }\n\nfunc h(us []*U) {\n\tus[0].Do()\n}\n";
        let rs = "struct {\n\t\tin *R\n\t\tn  int\n\t}";
        let want = [
            row("", "all", "[]T"), row("<-chan T", "<-", "T"), row("S", "bs", ""), row("S", "ch", "<-chan T"), row("S", "g", "map[string][]T"), row("S", "rs", &format!("[]{rs}")), row("Ts", "", "[]*T"),
            row("[2]T", "[]", "T"), row("[]*T", "[]", "T"), row("[]T", "[]", "T"), row(&format!("[]{rs}"), "[]", rs), row("all", "", "[]T"), row("map[string][]T", "[]", "[]T"), row(rs, "in", "R"),
        ];
        assert_eq!(go_typed(source), want);
        let facts = read("a.go", source);
        assert_eq!(facts.symbols.iter().find(|symbol| symbol.name == "f").and_then(|symbol| symbol.returns.as_deref()), Some("[2]T"));
        assert_eq!(facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| import.local.as_str()).collect::<Vec<_>>(), ["R", "T", "U"]);
    }

    /// An embedded type is a field called by the type's last name, and an ancestor one level deeper than the struct (rank `NESTED`). With several embedded, all are ancestors.
    /// An interface embedded in an interface is an ancestor at the same depth (rank 0). Names given to types that are neither struct nor interface, and aliases, write one row for an ancestor whose name was not read.
    /// The extra rows an alias pointing to a single name writes are checked by `go_aliases_are_the_same_type_as_their_target`.
    #[test]
    fn go_embedded_types_are_fields_and_ancestors() {
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        let nested = |holder: &str, of: &str| (holder.to_string(), String::new(), of.to_string(), NESTED);
        let asked = |source: &str| read("a.go", source).imports.into_iter().filter(|import| import.spec.is_empty()).map(|import| import.local).collect::<Vec<_>>();
        // (field name, type) per embedding form. Pointers and type arguments are stripped, and for another package's type the field name is the last name. Predeclared names are recorded too.
        let forms = [("T", "T", "T"), ("*T", "T", "T"), ("q.T", "T", "q.T"), ("*q.T", "T", "q.T"), ("T[int]", "T", "T"), ("*T[int]", "T", "T"), ("q.T[int]", "T", "q.T"), ("error", "error", "error")];
        for (written, name, of) in forms {
            // Unparenthesized and parenthesized declarations, and ones with tags. Named fields alongside do not change the ancestors.
            for source in [format!("package p\n\ntype S struct {{\n\t{written}\n\tn []int\n}}\n"), format!("package p\n\ntype (\n\tS struct {{\n\t\tn []int\n\t\t{written} `json:\"-\"`\n\t}}\n)\n")] {
                assert_eq!(go_typed(&source), [nested("S", of), row("S", name, of), row("S", "n", "")], "{source}");
                // Type names this file does not define are written to be looked up in the package.
                assert_eq!(asked(&source), [of], "{source}");
            }
            // Even with two or more embedded, each is recorded as a field and an ancestor. Types outside the repository and predeclared names that are embedded are recorded too.
            for (other, other_of) in [("Other", "Other"), ("*q.Other", "q.Other"), ("error", "error")].into_iter().filter(|other| other.0 != written) {
                let source = format!("package p\n\ntype S struct {{\n\t{written}\n\t{other}\n}}\n");
                let mut rows = vec![nested("S", of), nested("S", other_of), row("S", name, of), row("S", other_of.rsplit('.').next().unwrap(), other_of)];
                rows.sort();
                assert_eq!(go_typed(&source), rows, "{source}");
            }
        }
        // An embedded type parameter is not that package name. It is recorded only as a field with an empty type. Structs declared inside functions are not recorded.
        assert_eq!(go_typed("package p\n\ntype T struct{}\n\ntype Box[T any] struct {\n\tT\n\tv T\n}\n\nfunc f() {\n\ttype L struct{ T }\n}\n"), [row("Box", "T", ""), row("Box", "v", "")]);

        // For interfaces, every embedded one is an ancestor, not a field. Predeclared names (error) are recorded too. Unions of several types and ~T are not.
        let source = "package p\n\ntype I interface {\n\tJ\n\tq.K\n\tGen[int]\n\terror\n\tcomparable\n\t~int | ~string\n\tA | B\n\tM()\n}\n\ntype (\n\tJ interface {\n\t\tL\n\t}\n)\n";
        assert_eq!(go_typed(source), [row("I", "", "Gen"), row("I", "", "J"), row("I", "", "comparable"), row("I", "", "error"), row("I", "", "q.K"), row("J", "", "L")]);
        assert_eq!(asked(source), ["Gen", "q.K", "L", "comparable", "error"]);
        // Interfaces declared inside functions and interfaces written directly as parameter types are not recorded.
        assert_eq!(go_typed("package p\n\nfunc f(x interface{ J }) {\n\ttype I interface{ J }\n}\n"), []);

        // Names given to types that are neither struct nor interface, and aliases, keep the underlying type's fields and embedded types. Those are not read, so an ancestor whose name was not read (a row with an empty type) is written.
        // Predeclared names are recorded too, since a package may declare them again. No row to look up in the package is written.
        for written in ["Y", "q.Y", "Y[int]", "(Y)", "int", "= struct{ Y }", "= []Y"] {
            for source in [format!("package p\n\ntype X {written}\n"), format!("package p\n\ntype (\n\tX {written}\n)\n")] {
                assert_eq!(go_typed(&source), [row("X", "", "")], "{source}");
                assert_eq!(asked(&source), Vec::<String>::new(), "{source}");
            }
        }
        // Forms that can only have methods, and structs and interfaces whose bodies are read, do not write that row. Names given inside functions are not written either.
        // Names given to containers and function types record that text as the ancestor. They are not ancestors whose name was not read.
        for written in ["*Y", "[]Y", "[2]Y", "map[string]Y", "chan Y", "<-chan Y", "func() Y", "struct{}", "interface{}", "interface{ M() }"] {
            for source in [format!("package p\n\ntype X {written}\n"), format!("package p\n\ntype (\n\tX {written}\n)\n")] {
                let held = matches!(written.as_bytes()[0], b'[' | b'm' | b'c' | b'<' | b'f');
                let rows = go_typed(&source);
                assert_eq!(rows.iter().filter(|row| row.0 == "X").cloned().collect::<Vec<_>>(), if held { vec![row("X", "", written)] } else { vec![] }, "{source}");
                assert!(held || rows.is_empty(), "{source}");
            }
        }
        assert_eq!(go_typed("package p\n\nfunc f() {\n\ttype X Y\n\ttype Z = Y\n}\n"), []);
    }

    /// An alias pointing to a single name (`type X = Y`) is the same type as that type. Besides the unread-ancestor row, it writes a row naming that type (rank `SAME`).
    /// If the type is in the same package, it also writes a row importing that type under the alias name. That is the path to find, from that type, methods written under the alias name (`func (X) M()`).
    #[test]
    fn go_aliases_are_the_same_type_as_their_target() {
        let rows = |of: &str| vec![("X".to_string(), String::new(), String::new(), 0), ("X".to_string(), String::new(), of.to_string(), SAME)];
        let asked = |name: &str, source: &str| read(name, source).imports.into_iter().filter(|import| import.spec.is_empty()).map(|import| (import.name, import.local)).collect::<Vec<_>>();
        let pair = |name: &str, local: &str| (name.to_string(), local.to_string());
        // Pointers, parentheses and type arguments are stripped. Values of a name given to a pointer also call that type's methods.
        for (written, of) in [("Y", "Y"), ("*Y", "Y"), ("(Y)", "Y"), ("(*Y)", "Y"), ("Y[int]", "Y"), ("*Y[int]", "Y"), ("q.Y", "q.Y"), ("*q.Y", "q.Y"), ("q.Y[int]", "q.Y")] {
            for source in [format!("package p\n\ntype X = {written}\n"), format!("package p\n\ntype (\n\tX = {written}\n)\n")] {
                assert_eq!(go_typed(&source), rows(of), "{source}");
                // The row whose imported name is that type and whose in-file name is the alias is the path back. Another package's type cannot have methods, so there is no such row.
                assert_eq!(asked("a.go", &source), if of == "Y" { vec![pair("Y", "X"), pair("Y", "Y")] } else { vec![pair("Y", "q.Y")] }, "{source}");
                // A file left out of the build writes no rows.
                assert_eq!(asked("a_windows.go", &source), [], "{source}");
            }
        }
        // An alias of a type this file defines also writes the path back. So does an alias of an alias.
        assert_eq!(asked("a.go", "package p\n\ntype Y struct{}\n\ntype X = Y\n\ntype Z = X\n\nfunc (X) M() {}\n"), [pair("X", "Z"), pair("Y", "X")]);
        // Aliases taking type parameters, aliases of types that are not a single name, and declarations that are not aliases write only the unread-ancestor row. Aliases inside functions are not recorded.
        for written in ["X[K any] = Y", "X[K any] = Y[K]", "X = struct{ Y }", "X = []Y", "X = func() Y", "X = **Y", "X = *(Y)", "X = ((Y))", "X Y", "X *q.Y"] {
            for source in [format!("package p\n\ntype {written}\n"), format!("package p\n\ntype (\n\t{written}\n)\n")] {
                assert!(go_typed(&source).iter().all(|row| row.3 != SAME), "{source}");
                assert!(asked("a.go", &source).iter().all(|(name, local)| name == local), "{source}");
            }
        }
        assert_eq!(go_typed("package p\n\nfunc f() {\n\ttype X = Y\n}\n"), []);
    }

    /// The type written on a package top-level variable is the via of calls through that name in the same file. Two rows are written so other files can follow.
    /// The row with an empty holder is read by other files of the same package, and the ancestor row with the variable name as holder by other packages.
    #[test]
    fn go_reads_package_variable_types_and_calls_through_them() {
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        let asked = |name: &str, source: &str| read(name, source).imports.into_iter().filter(|import| import.spec.is_empty()).map(|import| import.local).collect::<Vec<_>>();
        let via = |source: &str| read("a.go", source).calls.iter().find(|call| call.name == "Do").map(|call| (call.via.clone(), call.field.clone(), call.receiver.clone())).unwrap();
        let named = [("T", "T"), ("q.T", "q.T"), ("T[int]", "T"), ("q.T[int]", "q.T")];
        let pointed = [("*T", "T"), ("*q.T", "q.T"), ("*T[int]", "T")];
        let user = "\n\nfunc f() {\n\tx.Do()\n}\n";
        // Declarations with a written type, and declarations whose value has a written type (a literal, a literal with its address taken, new). The same in parentheses.
        let mut forms: Vec<(String, &str)> = Vec::new();
        for (written, of) in named.into_iter().chain(pointed) {
            forms.extend([(format!("var x {written}"), of), (format!("var x {written} = make()"), of), (format!("var (\n\tw int\n\tx {written}\n)"), of)]);
        }
        for (written, of) in named {
            forms.extend([(format!("var x = {written}{{}}"), of), (format!("var x = &{written}{{A: 1}}"), of), (format!("var x = new({written})"), of), (format!("var (\n\tx = &{written}{{}}\n)"), of)]);
        }
        for (form, of) in forms {
            let source = format!("package p\n\n{form}{user}");
            assert_eq!(go_typed(&source), [row("", "x", of), row("x", "", of)], "{form}");
            assert_eq!(via(&source), (Some(of.to_string()), None, None), "{form}");
            assert!(asked("a.go", &source).contains(&of.to_string()), "{form}");
        }
        // With several names on one line, the type is recorded per name, and the ancestor row only for the first name.
        assert_eq!(go_typed("package p\n\nvar w, x T\n"), [row("", "w", "T"), row("", "x", "T"), row("w", "", "T")]);
        // Forms not read: predeclared types, function types, pointers to pointers, values without a written type, two values on one line, and constants.
        let unread = ["var x int", "var x error", "var x func() T", "var x **T", "var x = new(*T)", "var x = 1", "var x, y = T{}, T{}", "var y, x = T{}, T{}", "var x = y", "const x = 1"];
        for form in unread {
            let source = format!("package p\n\n{form}{user}");
            assert_eq!((go_typed(&source), via(&source)), (vec![], (None, None, None)), "{form}");
        }
        // A variable declared from one call is, in the same file, the value that call returned. For other files, a row of rank MADE records the name the call was written with.
        // Only for a single name and a call of a name or a package's name without type arguments.
        let made = |of: &str| vec![("".to_string(), "x".to_string(), of.to_string(), MADE)];
        for (form, rows) in [("var x = mk()", made("mk")), ("var (\n\tx = q.Mk()\n)", made("q.Mk")), ("var x = mk(y.f())", made("mk")), ("var x, err = mk()", vec![]), ("var x = mk[int]()", vec![]), ("var x = a.b.Mk()", vec![])] {
            let (calls, _) = go_calls(&format!("package p\n\n{form}{user}"));
            assert_eq!(calls.last().map(|call| (call.1.clone(), call.2.is_some())), Some((None, true)), "{form}");
            assert_eq!(go_typed(&format!("package p\n\n{form}{user}")), rows, "{form}");
        }
        // Not in functions, and not for new and make, whose argument is a type.
        assert_eq!(go_typed(&format!("package p\n\nfunc g() {{\n\tvar x = mk()\n\tx.Do()\n}}\n")), []);
        assert_eq!(go_typed("package p\n\nvar x = make(T)\n"), []);
        // The type written on a variable is not the type of the value of calling that variable. Values of calling variables of named function types are not followed.
        let called = read("a.go", "package p\n\ntype F func() *T\n\nfunc (F) Do() {}\n\nvar cb F\nvar mk = F(nil)\n\nfunc f() {\n\tcb().Do()\n\tx := cb()\n\tx.Do()\n}\n");
        assert!(called.symbols.iter().all(|symbol| symbol.returns.is_none() || symbol.name == "F"));
        // A path through fields starts at the type written on the variable.
        assert_eq!(via("package p\n\nvar x *T\n\nfunc f() {\n\tx.a.b.Do()\n}\n"), (Some("T".to_string()), Some("a.b".to_string()), None));
        // If the same name is declared again inside a function, after that declaration it is the inner one.
        assert_eq!(via("package p\n\nvar x T\n\nfunc f() {\n\tx := 1\n\tx.Do()\n}\n"), (None, None, None));

        // Calls through a name not bound in this file write a row to look up that name in the package. It may be a variable another file of the same package declares.
        // Through fields, it is the first name of the path. The pair of object and name (x.Do) is recorded as before.
        assert_eq!(asked("a.go", "package p\n\nfunc f() {\n\tx.Do()\n\ty.a.b.Do()\n}\n"), ["x.Do", "x", "y"]);
        assert_eq!(via("package p\n\nfunc f() {\n\ty.a.b.Do()\n}\n"), (Some(String::new()), Some("y.a.b".to_string()), None));
        // Names this file binds are not looked up in the package: parameters, local variables, and names that look like imported package names.
        // An imported package's name is its alias or the last path segment. If the last segment is a version, the segment before it.
        assert_eq!(asked("a.go", "package p\n\nfunc f(x T) {\n\ty := T{}\n\tx.Do()\n\ty.Do()\n}\n"), ["T"]);
        for (import, name) in [("\"example.com/q\"", "q"), ("r \"example.com/q\"", "r"), ("\"example.com/q/v2\"", "q"), ("\"q\"", "q")] {
            let source = format!("package p\n\nimport {import}\n\nfunc f() {{\n\t{name}.Open()\n\t{name}.V.Do()\n\t{name}.V.a.b.Do()\n}}\n");
            assert_eq!(asked("a.go", &source), [format!("{name}.Open"), format!("{name}.V")], "{import}");
            // A call through another package's variable records `p.X` as via like another package's type name. The rest of the path is fields.
            let facts = read("a.go", &source);
            let calls: Vec<_> = facts.calls.iter().map(|call| (call.name.as_str(), call.via.as_deref(), call.field.as_deref(), call.receiver.as_deref())).collect();
            let through = format!("{name}.V");
            assert_eq!(calls, [("Open", None, None, Some(name)), ("Do", Some(through.as_str()), None, None), ("Do", Some(through.as_str()), Some("a.b"), None)], "{import}");
        }
        // A name different from the last path segment cannot be told to be a package from this file alone. A row to look it up in the package is written and the path is left as is.
        let source = "package p\n\nimport \"gopkg.in/yaml.v3\"\n\nfunc f() {\n\tyaml.V.Do()\n}\n";
        assert_eq!((asked("a.go", source), via(source)), (vec!["yaml".to_string()], (Some(String::new()), Some("yaml.V".to_string()), None)));
        // A file the build the index reads leaves out does not write that row either.
        assert_eq!(asked("a_windows.go", "package p\n\nfunc f() {\n\tx.Do()\n\ty.a.Do()\n}\n"), Vec::<String>::new());
    }

    /// Whether the build the index reads (linux/amd64, cgo off) leaves this file out. To cover files with no top-level definitions too, one function is appended and read, and whether its name is exported is checked.
    fn aside(name: &str, source: &str) -> bool {
        !read(name, &format!("{source}\nfunc probe_() {{}}\n")).exports.iter().any(|export| export.name == "probe_")
    }

    /// A Go file the build the index reads leaves out exports only its package row and writes no rows to look up in the package (empty-path imports).
    /// Whole-package rows, definitions, bindings, calls and links to definitions in the same file are the same as for a file left in the build.
    #[test]
    fn go_files_left_out_of_the_build_export_no_top_level_names() {
        const BODY: &str = "package p\n\nimport \"example.com/q\"\n\ntype T struct{}\n\nfunc (t T) M() {}\nfunc Open() {\n\thelper()\n\tq.Close()\n\town()\n}\nfunc own() {}\nvar hook = func() {}\n";
        let lined = |tag: &str| format!("//go:build {tag}\n\n{BODY}");
        let importing = |path: &str| BODY.replace("import \"example.com/q\"", &format!("import (\n\t\"example.com/q\"\n\t\"{path}\"\n)"));
        // (file left in the build, file with the same line count left out of the build). Left out by file name, build line, and importing C.
        for (kept, out) in [
            (("pkg/x_linux.go", BODY.to_string()), ("pkg/x_windows.go", BODY.to_string())),
            (("pkg/x.go", lined("linux")), ("pkg/x.go", lined("ignore"))),
            (("pkg/x.go", importing("D")), ("pkg/x.go", importing("C"))),
        ] {
            let (kept, out) = (read(kept.0, &kept.1), read(out.0, &out.1));
            let names = |facts: &Facts| facts.exports.iter().map(|export| (export.name.clone(), export.local.clone(), export.from.is_some())).collect::<Vec<_>>();
            let package = ("".to_string(), Some("p".to_string()), false);
            assert_eq!(names(&out), [package.clone()]);
            assert_eq!(names(&kept), [package].into_iter().chain(["Open", "T", "hook", "own"].map(|name| (name.to_string(), Some(name.to_string()), false))).collect::<Vec<_>>());
            // Rows to look up in the package: only the file left in the build writes helper and q.Close, which are unbound in this file.
            let asked = |facts: &Facts| facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| import.local.clone()).collect::<Vec<_>>();
            assert_eq!((asked(&out), asked(&kept)), (Vec::new(), vec!["q.Close".to_string(), "helper".to_string()]));
            // Whole-package rows are the same. The third pair differs only in one imported path (C, D).
            let whole = |facts: &Facts| facts.imports.iter().filter(|import| !import.spec.is_empty()).map(|import| (import.spec.replace('D', "C"), import.name.clone(), import.local.clone())).collect::<Vec<_>>();
            assert!(whole(&out) == whole(&kept) && whole(&out).iter().any(|(spec, name, _)| spec == "example.com/q" && name == "*"));
            assert!(!out.unreadable && out.symbols == kept.symbols && out.calls == kept.calls && out.typed == kept.typed);
            let bound: Vec<_> = out.symbols.iter().map(|symbol| (symbol.name.as_str(), symbol.binding)).collect();
            let (module, member) = (Some(Binding::Module), Some(Binding::Member));
            assert_eq!(bound, [("T", module), ("M", member), ("Open", module), ("own", module), ("hook", module)]);
            // Calls of own, defined by this file, link to that definition.
            let linked: Vec<_> = out.calls.iter().map(|call| (call.name.as_str(), call.target.map(|at| out.symbols[at].name.as_str()))).collect();
            assert_eq!(linked, [("helper", None), ("Close", None), ("own", Some("own"))]);
        }
        // For each file of the hand-written fixture, only the files the truth tool marked as not read are left out.
        // The fixture has expression build lines, old build lines (`// +build`), lines that are not build lines because no blank line follows, build lines after the `package` clause, files importing C, and names starting with an underscore or a dot.
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("measure/truth-go/fixture");
        let (mut left, mut read_by_truth) = (Vec::new(), 0);
        for line in std::fs::read_to_string(fixture.join("expected.files.jsonl")).unwrap().lines() {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let (file, why) = (row["file"].as_str().unwrap(), row["why"].as_str().unwrap());
            assert!(matches!(why, "" | "build constraint" | "go:build ignore" | "cgo" | "ignored file"), "{file}: reason the truth did not read it: {why}");
            assert_eq!(aside(file, &std::fs::read_to_string(fixture.join(file)).unwrap()), !why.is_empty(), "{file}");
            left.extend((!why.is_empty()).then_some(file.to_string()));
            read_by_truth += why.is_empty() as usize;
        }
        assert_eq!((left, read_by_truth), (["app/gen.go", "shape/.hidden.go", "shape/_skip.go", "shape/area_windows.go", "shape/native.go", "shape/tagged.go"].map(String::from).to_vec(), 13));
    }

    /// Checks, on a downloaded Go repository, that the files the build the index reads leaves out are the files the truth tool did not read (why in `<name>.files.jsonl` is "build constraint", "go:build ignore", "cgo", "ignored file").
    /// Files the truth skipped for other reasons (`vendor`, `testdata`, outside the module) are not compared. The engine does not tell those reasons apart.
    /// Run with `GALPI_REPO=<repository folder> GALPI_TRUTH=<name>.files.jsonl cargo test --release --lib downloaded -- --ignored --nocapture`.
    /// The truth must be made with the linux/amd64 build with cgo off (`measure/truth-go.sh`). Links the engine does not follow are not compared.
    #[test]
    #[ignore]
    fn downloaded_go_repo_build_excluded_files_match_truth() {
        let repo = Path::new(&std::env::var("GALPI_REPO").expect("set GALPI_REPO to the repository folder")).to_path_buf();
        let truth = std::fs::read_to_string(std::env::var("GALPI_TRUTH").expect("set GALPI_TRUTH to the truth's file list")).unwrap();
        let (mut compared, mut left, mut differing) = (0, 0, Vec::new());
        for line in truth.lines() {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let (file, why) = (row["file"].as_str().unwrap(), row["why"].as_str().unwrap());
            let path = repo.join(file);
            let by_build = matches!(why, "build constraint" | "go:build ignore" | "cgo" | "ignored file");
            if !(why.is_empty() || by_build) || !std::fs::symlink_metadata(&path).is_ok_and(|found| found.is_file()) {
                continue;
            }
            let source = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
            let out = aside(file, &source);
            compared += 1;
            left += out as usize;
            if out != by_build {
                let lines: Vec<&str> = source.lines().take_while(|line| !line.starts_with("package ")).filter(|line| line.contains("build")).collect();
                differing.push(format!("{file}: engine {}, truth {why:?}, build lines {lines:?}", if out { "left out" } else { "kept" }));
            }
            if out {
                println!("{file}");
            }
        }
        eprintln!("{}: files compared {compared}, files left out of the build {left}, files differing from the truth {}", repo.display(), differing.len());
        assert!(differing.is_empty(), "files differing from the truth:\n{}", differing.join("\n"));
    }

    /// Compares with the hand-written Go truth (`measure/truth-go/fixture`). For each file the truth read, the set of call-site keys is the same, and the definitions the truth points to are recorded with the same name and line.
    /// Of the truth's sites, calls of parameters, local values and type parameters are not kept. Bare calls link to a definition only when the truth points to a definition in the same file.
    #[test]
    fn go_call_sites_and_definitions_match_hand_written_truth() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("measure/truth-go/fixture");
        let rows = |name: &str| -> Vec<serde_json::Value> {
            let text = std::fs::read_to_string(fixture.join(name)).unwrap();
            text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
        };
        let expected = rows("expected.jsonl");
        let read_by_truth: Vec<String> = rows("expected.files.jsonl").iter().filter(|row| row["why"] == "").map(|row| row["file"].as_str().unwrap().to_string()).collect();
        assert_eq!((expected.len(), read_by_truth.len()), (53, 13), "the truth changed");
        let facts: HashMap<&str, Facts> = read_by_truth.iter().map(|file| (file.as_str(), read(file, &std::fs::read_to_string(fixture.join(file)).unwrap()))).collect();
        // Folders defining types: (folder, type name)
        let folder = |file: &str| file.rsplit_once('/').map_or("", |(folder, _)| folder).to_string();
        let types: HashSet<(String, &str)> =
            facts.iter().flat_map(|(file, facts)| facts.symbols.iter().filter(|s| matches!(s.kind.as_str(), "type" | "interface")).map(|s| (folder(file), s.name.as_str()))).collect();
        let (mut pointed, mut held, mut linked) = (0, 0, 0);
        let mut packages: BTreeSet<(String, &str)> = BTreeSet::new();
        // Sites whose declarations are all parameters or local values (Local, not definitions) or type parameters.
        let value = |row: &serde_json::Value| {
            let declared = row["d"].as_array().unwrap();
            row["x"] == 1 && !declared.is_empty() && declared.iter().all(|d| (d[3] == "Local" && d[4] == false) || d[3] == "TypeParam")
        };
        for (file, facts) in &facts {
            assert!(!facts.unreadable, "{file}");
            let got: BTreeSet<(u64, &str, bool)> = facts.calls.iter().map(|c| (c.line as u64, c.name.as_str(), c.lexical)).collect();
            let rows: Vec<&serde_json::Value> = expected.iter().filter(|row| row["f"] == *file).collect();
            let want: BTreeSet<(u64, &str, bool)> = rows.iter().filter(|row| !value(row)).map(|row| (row["l"].as_u64().unwrap(), row["n"].as_str().unwrap(), row["x"] == 1)).collect();
            assert_eq!(got, want, "call sites of {file}");
            held += rows.iter().filter(|row| value(row)).count();
            for call in &facts.calls {
                let row = rows.iter().find(|row| row["l"] == call.line && row["n"] == call.name.as_str() && (row["x"] == 1) == call.lexical).unwrap();
                // Among the truth's declarations, this file's definitions or top-level variables.
                let here = row["d"].as_array().unwrap().iter().find(|d| d[0] == *file && (d[4] == true || d[7] == 1)).filter(|_| call.lexical);
                let want = here.map(|d| (d[1].as_str().unwrap(), d[5].as_u64().unwrap() as usize, d[6].as_u64().unwrap() as usize));
                let got = call.target.map(|at| &facts.symbols[at]).map(|symbol| (symbol.name.as_str(), symbol.line, symbol.end_line));
                assert_eq!(got, want, "{file}:{} definition {} links to", call.line, call.name);
                linked += got.is_some() as usize;
            }
            let clauses: Vec<&str> = facts.exports.iter().filter(|export| export.name.is_empty()).filter_map(|export| export.local.as_deref()).collect();
            assert_eq!(clauses.len(), 1, "package row of {file}");
            packages.insert((folder(file), clauses[0]));
        }
        assert_eq!((held, linked), (3, 9), "sites not kept, and calls linked to definitions in the same file");
        // A folder can hold two packages (shape and its test package shape_test).
        let want = [("app", "main"), ("shape", "shape"), ("shape", "shape_test"), ("shape/testdata/unit", "unit")];
        assert_eq!(packages, want.map(|(folder, clause)| (folder.to_string(), clause)).into_iter().collect());
        // Among the declarations the truth points to, definitions (functions, methods, methods written on interfaces, types, variables holding function literals) and package top-level variables.
        for d in expected.iter().flat_map(|row| row["d"].as_array().unwrap()) {
            if d[4] != true && d[7] != 1 {
                continue;
            }
            pointed += 1;
            let (file, name, kind) = (d[0].as_str().unwrap(), d[1].as_str().unwrap(), d[3].as_str().unwrap());
            let lines = (d[5].as_u64().unwrap() as usize, d[6].as_u64().unwrap() as usize);
            let symbol = facts[file].symbols.iter().find(|s| s.name == name && (s.line, s.end_line) == lines);
            let Some(symbol) = symbol else { panic!("{file}: {kind} {name} {lines:?} is missing") };
            assert_eq!(d[2].as_u64().unwrap() as usize, symbol.line, "{file}: line where the name {name} is written");
            if matches!(kind, "Method" | "InterfaceMethod") {
                let holder = symbol.container.as_deref().unwrap_or_else(|| panic!("{file}: method {name} has no holder"));
                assert!(symbol.kind == "method" && types.contains(&(folder(file), holder)), "{file}: holder {holder} of method {name} is a type in the same folder");
            }
        }
        assert!(pointed > 20, "the truth points to only {pointed} definitions");
    }

    #[test]
    fn rule_files_naming_unread_captures_are_not_compiled() {
        const GOOD: lang::Rule = ("rules/good.scm", "(function_definition name: (identifier) @name) @definition.function");
        const TYPO: lang::Rule = ("rules/typo.scm", "(class_definition name: (identifier) @name) @definiton.class");
        // Names used only in predicates just need to start with `_`.
        const ONLY: lang::Rule = ("rules/only.scm", "((identifier) @_which (#eq? @_which \"x\"))");
        let python = |rules| Grammar { extensions: &[], language: || tree_sitter_python::LANGUAGE.into(), rules };
        let error = Rules::new(&python(&[GOOD, TYPO])).err().expect("a misspelled role name was accepted");
        assert!(error.starts_with("rules/typo.scm: ") && error.contains("@definiton.class"), "reports only the wrong name and its file: {error}");
        assert!(Rules::new(&python(&[GOOD, ONLY])).is_ok());
        for grammar in lang::LANGS.iter().flat_map(|lang| lang.grammars) {
            if let Err(error) = Rules::new(grammar) {
                panic!("{error}");
            }
        }
    }
    /// The value of calling a function value is the first result written on that function type. Parameters and local variables with written function types are resolved in this file by the call step,
    /// fields with written function types are recorded as the holder's `name()` row, and named function types as ancestor rows, to be followed at query time.
    #[test]
    fn go_calling_a_function_value_gives_its_types_first_result() {
        const HEAD: &str = "package p\n\nimport \"sync\"\n\ntype F func() *K\ntype S struct {\n\tf func() *T\n\tn F\n\tg func() (q.T, error)\n\th func() []T\n}\n";
        // (via, field, name of the producing call, return type of the definition that call links to) of the last call.
        let last = |body: &str| {
            let facts = read("a.go", &format!("{HEAD}{body}\n"));
            assert!(!facts.unreadable, "{body}");
            let call = facts.calls.last().unwrap();
            let value = call.value.map(|value| &facts.calls[value]);
            (call.via.clone(), call.field.clone(), value.map(|value| value.name.clone()), value.and_then(|value| value.target).and_then(|target| facts.symbols[target].returns.clone()))
        };
        let got = |via: Option<&str>, field: Option<&str>, from: Option<&str>, returns: Option<&str>| (via.map(str::to_string), field.map(str::to_string), from.map(str::to_string), returns.map(str::to_string));
        // Values of calling parameters and local variables with written function types. With several results, the one at the name's position.
        let called = [
            ("func a(f func() *T) {\n\tf().Do()\n}", "T"), ("func a(f func() (*T, error)) {\n\tx, _ := f()\n\tx.Do()\n}", "T"), ("func a(f func(int) q.T) {\n\tf(1).Do()\n}", "q.T"),
            ("func a() {\n\tvar f func() *T\n\tf().Do()\n}", "T"), ("func a(f func() *T) {\n\tx := f()\n\tx.Do()\n}", "T"), ("func a(f func() (error, T)) {\n\t_, x := f()\n\tx.Do()\n}", "T"),
        ];
        for (body, of) in called {
            assert_eq!(last(body), got(Some(of), None, None, None), "{body}");
        }
        // A value of a named function type has that type (n.Do), and the called value goes through the call step from that type (n().Do). Calling the type name (F(n)) is a conversion and keeps that type.
        assert_eq!(last("func a(n F) {\n\tn.Do()\n}"), got(Some("F"), None, None, None));
        assert_eq!(last("func a(n F) {\n\tn().Do()\n}"), got(Some("F"), Some("()"), None, None));
        assert_eq!(last("func a(n F) {\n\tF(n).Do()\n}"), got(None, None, Some("F"), Some("F")));
        // The value of calling a field records the producing call, and its type comes from the holder's `name()` row. A named function type records its text as the ancestor, and the row with that text as holder records the call step and the result.
        assert_eq!(last("func a(s S) {\n\ts.f().Do()\n}"), got(None, None, Some("f"), None));
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        let rows = [row("(q.T, error)", "", "q.T"), row("F", "", "func() *K"), row("S", "f", ""), row("S", "f()", "T"), row("S", "g", ""), row("S", "g()", "(q.T, error)"), row("S", "h", ""), row("S", "n", "F"), row("func() *K", "()", "K")];
        assert_eq!(go_typed(HEAD), rows);
        // Fields whose result is a type parameter do not write a row for the called value.
        assert_eq!(go_typed("package p\n\ntype B[T any] struct {\n\tf func() T\n}\n"), [row("B", "f", "")]);
        // Forms not read: function types returning containers or functions, results that are type parameters or types declared inside functions, predeclared types, functions taken from containers,
        // names declared again as something else inside, literals called on the spot, and fields written with named function types.
        let unread = [
            "func a(f func() []T) {\n\tf().Do()\n}", "func a(f func() func() *T) {\n\tf()().Do()\n}", "func a[T any](f func() T) {\n\tf().Do()\n}",
            "func a(f func() *T) {\n\ttype T struct{}\n\tf().Do()\n}", "func a(f func() string) {\n\tf().Do()\n}", "func a(fs []func() *T) {\n\tfs[0]().Do()\n}",
            "func a(f func() *T) {\n\t{\n\t\tf := 1\n\t\tf().Do()\n\t}\n}", "func a() {\n\tfunc() *T { return nil }().Do()\n}",
        ];
        for body in unread {
            assert_eq!(last(body), got(None, None, None, None), "{body}");
        }
        assert_eq!(last("func a(s S) {\n\ts.n().Do()\n}"), got(None, None, Some("n"), None));
        // Values of calling variables holding fields or methods are not read either. Reading a method value (m.Get) as a field would go to the value of calling a same-named field of an embedded type.
        assert_eq!(last("func a(s S) {\n\tg := s.f\n\tg().Do()\n}"), got(None, None, None, None));
        assert_eq!(last("type EV struct{ Get F }\ntype MV struct{ EV }\n\nfunc (MV) Get() *U { return nil }\n\nfunc a(m MV) {\n\tg := m.Get\n\tg().Do()\n}"), got(None, None, None, None));
        // Names holding two function literals at once and literals whose result is a type parameter do not read return types.
        let literals = read("a.go", "package p\n\nfunc a[E any]() {\n\tx, y := func() *T { return nil }, func() *U { return nil }\n\tz := func() E { return *new(E) }\n\tw := func() *T { return nil }\n}\n");
        assert_eq!(literals.symbols.iter().filter_map(|symbol| Some((symbol.name.as_str(), symbol.returns.as_deref()?))).collect::<Vec<_>>(), [("w", "T")]);

        // For a single package top-level variable declared by passing a literal to sync.OnceValue or sync.OnceValues, the called value is that literal's result, a list of results for OnceValues. Other variables have no called-value type.
        let once = "package p\n\nimport (\n\t\"sync\"\n\ts \"sync\"\n\tx \"example.com/sync\"\n)\n\nvar a T\nvar b F\nvar c = T{}\nvar d = &T{}\nvar e = g()\nvar i, j T\nvar k []T\nvar l func() *T\n\
            var m = sync.OnceValue(func() *T { return nil })\nvar (\n\tn = sync.OnceValues(func() (*U, error) { return nil, nil })\n\to = sync.OnceValue(g)\n\tp = sync.OnceFunc(func() {})\n\
            \tq = s.OnceValue(func() *T { return nil })\n\tr = x.OnceValue(func() *T { return nil })\n\tt F = sync.OnceValue(func() *T { return nil })\n\tu = sync.OnceValue(func() []T { return nil })\n\
            \tv, w = sync.OnceValue(func() *T { return nil }), 1\n\ty = sync.Once(func() *T { return nil })\n)\n\nfunc g() *T {\n\tz := sync.OnceValue(func() *T { return nil })\n\tz()\n\treturn nil\n}\n";
        let facts = read("a.go", once);
        assert_eq!(facts.symbols.iter().filter(|symbol| symbol.kind == "variable").filter_map(|symbol| Some((symbol.name.as_str(), symbol.returns.as_deref()?))).collect::<Vec<_>>(), [("m", "T"), ("n", "(*U, error)")]);
        // sync must be this file's import of the "sync" path under that name. With another alias, another path, or a dot import, it is not read.
        for (imports, read_as) in [("\"sync\"", Some("T")), ("sync \"sync\"", Some("T")), ("s \"sync\"", None), ("\"example.com/sync\"", None), ("sync \"example.com/x\"", None), (". \"sync\"", None), ("\"sync/atomic\"", None)] {
            let facts = read("a.go", &format!("package p\n\nimport {imports}\n\nvar m = sync.OnceValue(func() *T {{ return nil }})\n"));
            assert_eq!(facts.symbols.iter().map(|symbol| symbol.returns.as_deref()).collect::<Vec<_>>(), [read_as], "{imports}");
        }
    }

    const JAVA: &str = "\
package p;

import java.util.List;

/** 문서 주석은 정의에 들지 않는다. */
@Deprecated
public class Outer<T> extends Base {
    private final Runnable later = () -> go();
    Outer() { this(1); }
    Outer(int n) { super(n); }
    @Override
    public
    static <A> void make(A a, Outer<A> outer) {
        new Outer<>();
        new Outer();
        new p.Outer(); new p.
            Outer.Inner<String>();
        outer.<A>pick(a);
        Outer.super.hashCode();
        outer.new Inner();
        new @Tag Outer();
        a
            .go();
        Runnable m = Outer::make;
        Runnable n = Outer::new;
        int[] xs = new int[3];
        String[] ys = new String[] { name() };
        new Runnable() {
            public void run() { go(); }
        }.run();
    }
    class Inner<B> {
        Inner() { outer.super(); }
    }
    static class Nested {}
    interface Api {
        void call();
        static Api of() { return null; }
        default void twice() { call(); }
        class Kept {}
    }
    enum Color {
        RED(\"r\"),
        BLUE(\"b\") {
            void paint() { mix(); }
        };
        Color(String s) {}
        void mix() {}
        static Color pick() { return valueOf(\"RED\"); }
    }
    record Point(int x, int y) {
        Point { check(x); }
        int sum() { return x() + y; }
    }
    @interface Tag {
        String value() default \"\";
    }
}
";

    /// Java definitions and call sites. Keys and definition lines follow the contract of the truth tool (measure/truth-java/Truth.java).
    /// With this source as one repository, the truth tool gives the same keys for the 22 call sites and the same first and last lines of the definitions they point to as written here (2026-12-18).
    #[test]
    fn reads_java_files() {
        let facts = read("src/p/Outer.java", JAVA);
        assert!(!facts.unreadable);
        // Definitions are types, methods, constructors and annotation type elements. The first line is the line of annotations and modifiers; doc comments are not included.
        // The holder is the enclosing definition. Things directly in a type body are members; those declared static, nested interfaces, enums, records and annotation types, classes inside interfaces, and constructors are members called through the type name.
        // Methods written in anonymous class bodies and enum constant bodies have the enclosing definition (method, enum) as holder and are not members. Record components, enum constants and fields are not definitions.
        // Top-level types are bound at the file's top level. Exported names are the package row and top-level types. Member types are exported too, under their path (`type_facts`).
        let (member, of_type) = (Some(Binding::Member), Some(Binding::Static));
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.container.as_deref(), s.binding, s.line, s.end_line)).collect();
        assert_eq!(
            got,
            vec![
                ("Outer", "class", None, Some(Binding::Module), 6, 58),
                ("Outer", "constructor", Some("Outer"), of_type, 9, 9),
                ("Outer", "constructor", Some("Outer"), of_type, 10, 10),
                ("make", "method", Some("Outer"), of_type, 11, 31),
                ("run", "method", Some("make"), None, 29, 29),
                ("Inner", "class", Some("Outer"), member, 32, 34),
                ("Inner", "constructor", Some("Inner"), of_type, 33, 33),
                ("Nested", "class", Some("Outer"), of_type, 35, 35),
                ("Api", "interface", Some("Outer"), of_type, 36, 41),
                ("call", "method", Some("Api"), member, 37, 37),
                ("of", "method", Some("Api"), of_type, 38, 38),
                ("twice", "method", Some("Api"), member, 39, 39),
                ("Kept", "class", Some("Api"), of_type, 40, 40),
                ("Color", "enum", Some("Outer"), of_type, 42, 50),
                ("paint", "method", Some("Color"), None, 45, 45),
                ("Color", "constructor", Some("Color"), of_type, 47, 47),
                ("mix", "method", Some("Color"), member, 48, 48),
                ("pick", "method", Some("Color"), of_type, 49, 49),
                ("Point", "record", Some("Outer"), of_type, 51, 54),
                ("Point", "constructor", Some("Point"), of_type, 52, 52),
                ("sum", "method", Some("Point"), member, 53, 53),
                ("Tag", "annotation", Some("Outer"), of_type, 55, 57),
                ("value", "method", Some("Tag"), member, 56, 56),
            ]
        );
        let imports: Vec<_> = facts.imports.iter().map(|import| (import.spec.as_str(), import.name.as_str(), import.local.as_str())).collect();
        // Ancestors and types to look members up in that this file does not declare (Base, Runnable, and String that Tag.value returns) get empty-spec rows;
        // super(...) building a superclass from another file gets a row named super.
        assert_eq!(imports, [("java.util.List", "List", "List"), ("", "Base", "Base"), ("", "Runnable", "Runnable"), ("", "String", "String"), ("", "p", "p"), ("", "Base", "super")]);
        let exports: Vec<_> = facts.exports.iter().map(|export| (export.name.as_str(), export.local.as_deref())).collect();
        // The package row, the top-level type, and each member type under its path from the top-level type.
        let members = [("Outer.Api", Some("Api")), ("Outer.Api.Kept", Some("Kept")), ("Outer.Color", Some("Color")), ("Outer.Inner", Some("Inner")), ("Outer.Nested", Some("Nested"))];
        let members = members.into_iter().chain([("Outer.Point", Some("Point")), ("Outer.Tag", Some("Tag"))]);
        assert_eq!(exports, [("", Some("p")), ("Outer", Some("Outer"))].into_iter().chain(members).collect::<Vec<_>>());
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str(), t.rank)).collect();
        // Record components are fields (x, y), here of types that are not read.
        assert_eq!(typed, [("Outer", "", "Base", SUPERCLASS), ("Outer", "later", "Runnable", 0), ("Point", "x", "", 0), ("Point", "y", "", 0)]);
        // The key of a call site is (line of the name, name, whether bare). this(...), super(...) and new of a type written as one name are bare calls.
        // Calls through an object, new of a dotted type, and new and super(...) through an enclosing object are not. A call spanning several lines is on the name's line.
        // Method references, array creation, enum constants with arguments and annotations are not call sites. Calls in lambda bodies and anonymous classes are.
        let sites: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str(), c.lexical, c.caller.map(|at| facts.symbols[at].name.as_str()))).collect();
        assert_eq!(
            sites,
            vec![
                (8, "go", true, Some("Outer")),
                (9, "this", true, Some("Outer")),
                (10, "super", true, Some("Outer")),
                (14, "Outer", true, Some("make")),
                (15, "Outer", true, Some("make")),
                (16, "Outer", false, Some("make")),
                (17, "Inner", false, Some("make")),
                (18, "pick", false, Some("make")),
                (19, "hashCode", false, Some("make")),
                (20, "Inner", false, Some("make")),
                (21, "Outer", true, Some("make")),
                (23, "go", false, Some("make")),
                (27, "name", true, Some("make")),
                (28, "Runnable", true, Some("make")),
                (29, "go", true, Some("run")),
                (30, "run", false, Some("make")),
                (33, "super", false, Some("Inner")),
                (39, "call", true, Some("twice")),
                (45, "mix", true, Some("paint")),
                (49, "valueOf", true, Some("pick")),
                (52, "check", true, Some("Point")),
                (53, "x", true, Some("sum")),
            ]
        );
        // (line, name, line of the same-file target, receiver kept, via, field) of every call that reads something.
        let read: Vec<_> = facts
            .calls
            .iter()
            .filter(|c| c.target.is_some() || c.receiver.is_some() || c.via.is_some() || c.field.is_some())
            .map(|c| (c.line, c.name.as_str(), c.target.map(|at| facts.symbols[at].line), c.receiver.as_deref(), c.via.as_deref(), c.field.as_deref()))
            .collect();
        assert_eq!(
            read,
            [
                (8, "go", None, None, Some("Outer"), None),
                (9, "this", Some(6), None, None, None),
                (10, "super", None, None, Some("Base"), None),
                (14, "Outer", Some(6), None, None, None),
                (15, "Outer", Some(6), None, None, None),
                (16, "Outer", None, Some("p"), None, None),
                (18, "pick", None, None, Some("Outer"), None),
                (19, "hashCode", None, None, Some("Base"), None),
                (21, "Outer", Some(6), None, None, None),
                (27, "name", None, None, Some("Outer"), None),
                (29, "go", None, None, Some("Runnable"), None),
                (39, "call", Some(37), None, None, None),
                // valueOf is an enum's own method (`Lang::implicit`): the enum answers, and the query looks there.
                (49, "valueOf", None, None, Some("Color"), None),
                // In a record the record answers (check, and the accessor x), and the query looks only at what it declares.
                (52, "check", None, None, Some("Point"), None),
                (53, "x", None, None, Some("Point"), None),
            ]
        );
        assert!(facts.calls.iter().all(|c| c.value.is_none() && c.arg.is_none()));
    }

    /// Java bare method calls (f()), this.f() and this(...) link to the enclosing types in the same file (`Seek`). The trailing comment on each line is the expectation.
    /// A call links only when, in the innermost type with a method of that name, exactly one method fits the count and no Object or Enum method does.
    /// Types naming an ancestor, anonymous classes, enum constant bodies and records may have methods the engine does not read, so the walk stops there.
    #[test]
    fn java_methods_are_picked_in_enclosing_types_by_argument_count() {
        let source = "\
package p;
class Top {
    void one(int a) {}
    void one(int a, int b) {}
    void rest(String... xs) {}
    void mixed(int a, String... xs) {}
    void mixed(int a) {}
    public int hashCode() { return 0; }
    boolean equals(Top other) { return false; }
    void self(Top this, int a) {}
    void run() {
        one(1); // one 3
        one(1, 2); // one 4
        one(); // -
        rest(); // rest 5
        rest(\"a\", \"b\"); // rest 5
        mixed(1); // -
        mixed(1, \"a\"); // mixed 6
        hashCode(); // hashCode 8
        toString(); // -
        equals(this); // -
        self(1); // self 10
        this.one(1, 2); // one 4
        this.helper(); // helper 35
        this.missing(); // -
        Runnable r = () -> one(1); // one 3
        new Runnable() { public void run() { one(1); } }; // - -
        class Local {
            void two() {}
            void go() { two(); one(1); } // two 29 one 3
        }
    }
    Top() { this(1); } // this 2
    Top(int n) {}
    void helper() {}
    class Inner {
        void one() {}
        void go() { one(); one(1); } // one 37 -
    }
    class Child extends Top {
        void go() { one(1); helper(); } // - -
    }
    interface Api {
        void call();
        default void twice() { call(); } // call 44
    }
    enum Kind {
        A, B { void f() { pick(); } }; // -
        Kind() { this(0); } // this 47
        Kind(int n) {}
        static Kind pick() { return null; }
        void use() { pick(); name(); values(); } // pick 51 - -
    }
    record Point(int x) {
        Point() { this(0); } // -
        int sum() { return x() + other(); } // - -
        int other() { return 0; }
    }
}
";
        let facts = read("p/Top.java", source);
        assert!(!facts.unreadable);
        let lines: Vec<&str> = source.lines().collect();
        for (line, text) in lines.iter().enumerate().map(|(at, text)| (at + 1, text)) {
            let Some((_, want)) = text.split_once(" // ") else { continue };
            let got: Vec<String> = facts
                .calls
                .iter()
                .filter(|c| c.line == line)
                .map(|c| c.target.map_or("-".to_string(), |at| format!("{} {}", c.name, facts.symbols[at].line)))
                .collect();
            assert_eq!(got.join(" "), want, "{line}: {text}");
        }
        let arity: Vec<_> = facts.symbols.iter().filter(|s| s.kind == "method").map(|s| (s.name.as_str(), s.arity)).take(8).collect();
        assert_eq!(arity, [("one", Some(1)), ("one", Some(2)), ("rest", Some(-1)), ("mixed", Some(-2)), ("mixed", Some(1)), ("hashCode", Some(0)), ("equals", Some(1)), ("self", Some(1))]);
        let given: Vec<_> = facts.calls.iter().filter(|c| c.line == 12 || c.line == 14 || c.line == 33).map(|c| (c.name.as_str(), c.arity)).collect();
        assert_eq!(given, [("one", Some(1)), ("one", Some(0)), ("this", None)], "argument counts are recorded only on method calls");

        // A method whose parameter list could not be read (`T @A... x`) accepts any count. With errors only inside parameter lists, the file's calls are still linked.
        let odd = read("p/Odd.java", "class Odd {\n    void odd(String @Tag ... xs) {}\n    void odd(int a, int b) {}\n    void go() { odd(\"a\"); odd(1, 2); }\n}\n");
        assert!(odd.unreadable);
        assert_eq!(odd.symbols.iter().filter(|s| s.name == "odd").map(|s| s.arity).collect::<Vec<_>>(), [None, Some(2)]);
        assert_eq!(odd.calls.iter().map(|c| c.target.map(|at| odd.symbols[at].line)).collect::<Vec<_>>(), [Some(2), None]);
        // An error elsewhere may have dropped a method, so nothing in that file is linked.
        let broken = read("p/Broken.java", "class Broken {\n    void f() {}\n    void g() { f(); int x = ; }\n}\n");
        assert!(broken.unreadable);
        assert_eq!(broken.calls.iter().map(|c| (c.name.as_str(), c.target)).collect::<Vec<_>>(), [("f", None)]);

    }

    /// Java shapes recorded as calls looked up in ancestors, and look-alikes that are not.
    #[test]
    fn java_reads_ancestors_and_calls_to_look_up_in_them() {
        let facts = read(
            "src/q/Child.java",
            "\
package q;

import a.b.Base;

class Child extends Base<String> implements Api, a.b.Outer.Hook, java.io.Serializable {
    Child() { super(1); }
    void run(String s, int[] xs, java.util.Map<String, Integer> m, String... rest) {
        go();
        this.go();
        super.go();
        Child.super.go();
        Api.super.go();
        Child.this.go();
        own();
        this.own();
        equals(s);
        new Base() { void own() {} void in() { own(); go(); super.go(); } };
        new Api() { };
        Runnable r = super::go;
    }
    void own() {}
    void own(String name, int ys[]) {}
    class Inner {
        void in() { go(); }
    }
    static class Plain {
        void in() { go(); }
        void go() {}
    }
}
interface Api extends Root { default void go() {} }
enum E implements Api { A { void x() { go(); } }; void y() { go(); } }
record R(int v) implements Api { void z() { go(); } }
",
        );
        assert!(!facts.unreadable);
        // Ancestor rows. The superclass has rank SUPERCLASS, interfaces 0. Type arguments are stripped; dotted names stay as written. A record component is a field (v, of an unread type).
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str(), t.rank)).collect();
        assert_eq!(
            typed,
            [
                ("Api", "", "Root", 0),
                ("Child", "", "Api", 0),
                ("Child", "", "Base", SUPERCLASS),
                ("Child", "", "a.b.Outer.Hook", 0),
                ("Child", "", "java.io.Serializable", 0),
                ("E", "", "Api", 0),
                ("R", "", "Api", 0),
                ("R", "v", "", 0),
            ]
        );
        // Parameter types are joined as written without whitespace. Array dimensions after the name are part of the type; varargs get .... Constructors and types have none.
        let params: Vec<_> = facts.symbols.iter().filter(|s| s.params.is_some()).map(|s| (s.name.as_str(), s.line, s.params.as_deref().unwrap())).collect();
        assert_eq!(
            params,
            [
                ("run", 7, "String,int[],java.util.Map<String,Integer>,String..."),
                ("own", 17, ""),
                ("in", 17, ""),
                ("own", 21, ""),
                ("own", 22, "String,int[]"),
                ("in", 24, ""),
                ("in", 27, ""),
                ("go", 28, ""),
                ("go", 31, ""),
                ("x", 32, ""),
                ("y", 32, ""),
                ("z", 33, ""),
            ]
        );
        let got: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str(), c.via.as_deref(), c.target.map(|at| facts.symbols[at].line), c.receiver.as_deref())).collect();
        // f() and this.f() become members of the enclosing type that names ancestors (Child), even when that type declares the name (own): an ancestor's same-named method may be an overload.
        // super.f() and X.super.f() naming an enclosing class go to the superclass (Base); X.super.f() naming an interface goes to that interface (Api). The receiver names (Child, Api) are not kept.
        // Calls in an anonymous class body become members of T (Base), unless the body declares the name (own). An inner class without ancestors (Inner) goes on to the outer type.
        // A call in a record body becomes a member of the record (R), which has accessors the engine does not read.
        // Look-alikes not recorded: Child.this.go(), a class without ancestors that declares the name (Plain, whose go() links in this file instead), enum constant bodies,
        // method references (super::go is not a call site). new Api() { } links to the interface declared in this file.
        let (child, base, api) = (Some("Child"), Some("Base"), Some("Api"));
        assert_eq!(
            got,
            [
                (6, "super", base, None, None),
                (8, "go", child, None, None),
                (9, "go", child, None, None),
                (10, "go", base, None, None),
                (11, "go", base, None, None),
                (12, "go", api, None, None),
                (13, "go", child, None, None),
                (14, "own", child, None, None),
                (15, "own", child, None, None),
                (16, "equals", child, None, None),
                (17, "Base", None, None, None),
                (17, "own", None, None, None),
                (17, "go", base, None, None),
                (17, "go", base, None, None),
                (18, "Api", None, Some(31), None),
                (24, "go", child, None, None),
                (27, "go", None, Some(28), None),
                (32, "go", None, None, None),
                (32, "go", Some("E"), None, None),
                (33, "go", Some("R"), None, None),
            ]
        );
        // super(...) building a superclass from another file links through a row importing that class as super. An ancestor this file neither declares nor imports (Root) gets an empty-spec row.
        // Names written with their package (a.b.Outer.Hook, java.io.Serializable) get no row. A parameter type (String) gets one too, for choosing overloads by argument type (`overload.rs`).
        let imports: Vec<_> = facts.imports.iter().map(|import| (import.spec.as_str(), import.name.as_str(), import.local.as_str())).collect();
        assert_eq!(imports, [("a.b.Base", "Base", "Base"), ("", "Root", "Root"), ("", "String", "String"), ("a.b.Base", "Base", "super")]);
        // A file building two superclasses gets a row for each, and each super(...) keeps the name of the one it builds.
        let facts = read("src/q/Two.java", "package q;\nclass B extends A {\n    B() { super(); }\n    static class D extends C {\n        D() { super(1); }\n    }\n}\n");
        let imports: Vec<_> = facts.imports.iter().filter(|import| import.local == "super").map(|import| (import.spec.as_str(), import.name.as_str())).collect();
        assert_eq!(imports, [("", "A"), ("", "C")]);
        let got: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str(), c.via.as_deref())).collect();
        assert_eq!(got, [(3, "super", Some("A")), (5, "super", Some("C"))]);

        // super(...) building a superclass in the same file links to that class. A file with a syntax error records no calls looked up in ancestors.
        let facts = read("src/q/Two.java", "package q;\nclass A {}\nclass B extends A {\n    B() { super(); }\n    void f() { g(); }\n}\n");
        let got: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str(), c.via.as_deref(), c.target.map(|at| facts.symbols[at].name.as_str()))).collect();
        assert_eq!(got, [(4, "super", None, Some("A")), (5, "g", Some("B"), None)]);
        // The error is outside any parameter list. An error only inside one (`void h( {}`) hides no method, and such a file is read as clean (`broken_outside`).
        let facts = read("src/q/Two.java", "package q;\nclass A {}\nclass B extends A {\n    B() { super(); }\n    void f() { g(); }\n    void h() { int x = ; }\n}\n");
        assert!(facts.calls.iter().all(|c| c.via.is_none() && c.target.is_none()));
    }

    /// A bare call in an anonymous class body gets `outer`: the T of each further anonymous class around, then the class around the outermost one, where Java looks next.
    /// A local class without ancestors inside the anonymous body is passed on the way, as before. Not recorded: super.f(), a body that declares the name (no `via`),
    /// a further anonymous body that declares the name, and an anonymous class in an enum constant body.
    #[test]
    fn java_bare_calls_in_anonymous_classes_record_the_next_class_to_search() {
        let facts = read(
            "src/q/Use.java",
            "package q;
class Use {
    void go() {
        new A() { void a() { f(); super.f(); own(); } void own() {} };
        new A() { void a() { new B<String>() { void b() { f(); } }; } void f() {} };
        new A() { void a() { new B() { void b() { f(); } }; } };
        new A() { void a() { class L { void l() { f(); } } } };
    }
}
enum E { X { void x() { new A() { void a() { f(); } }; } } }
",
        );
        let got: Vec<_> = facts.calls.iter().filter(|c| c.lexical).map(|c| (c.line, c.name.as_str(), c.via.as_deref(), c.outer.as_deref())).collect();
        assert_eq!(
            got,
            [
                (4, "A", None, None),
                (4, "f", Some("A"), Some("Use")),
                (4, "own", None, None),
                (5, "A", None, None),
                (5, "B", None, None),
                (5, "f", Some("B"), None),
                (6, "A", None, None),
                (6, "B", None, None),
                (6, "f", Some("B"), Some("A Use")),
                (7, "A", None, None),
                (7, "f", Some("A"), Some("Use")),
                (10, "A", None, None),
                (10, "f", Some("A"), None),
            ]
        );
        let sup: Vec<_> = facts.calls.iter().filter(|c| !c.lexical).map(|c| (c.line, c.name.as_str(), c.via.as_deref(), c.outer.as_deref())).collect();
        assert_eq!(sup, [(4, "f", Some("A"), None)]);
    }

    /// Calls through Java type names. Types visible in this file link in Java's order (type parameters, local classes, member types, same file).
    /// Names not visible here keep their object or become empty-spec import rows, to be found in other files.
    /// Not linked: type parameters, objects that are variables or static-imported names, overloads the argument count does not tell apart, instance methods, package-qualified new.
    #[test]
    fn java_calls_through_type_names_link_in_lookup_order() {
        let source = "package p;

import q.Thread;
import static q.Util.helper;

class Top {
    static Top make() { return null; }
    static void twice() {}
    static void twice(int n) {}
    void inst() {}
    static class Box {}
}

class User<T> {
    Top Named = null;
    void run(Top param) {
        class Thread {}
        new Thread();
        new Top();
        new T();
        Top.make();
        Top.twice();
        Top.inst();
        param.make();
        helper.make();
        Named.make();
        new Gone();
        Gone.call();
        new Top.Box();
        new Runnable() {};
        new q.Top();
    }
    <Top> void generic() { new Top(); }
    class Named {}
}
";
        let facts = read("src/p/User.java", source);
        // (line, name, line of the linked definition, object kept)
        let got: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str(), c.target.map(|t| facts.symbols[t].line), c.receiver.as_deref())).collect();
        assert_eq!(
            got,
            [
                (18, "Thread", Some(17), None),
                (19, "Top", Some(6), None),
                (20, "T", None, None),
                (21, "make", Some(7), None),
                (22, "twice", Some(8), None),
                (23, "inst", None, None),
                (24, "make", None, None),
                (25, "make", None, None),
                (26, "make", None, None),
                (27, "Gone", None, None),
                (28, "call", None, Some("Gone")),
                (29, "Box", Some(11), None),
                (30, "Runnable", None, None),
                // The qualifier of a package-qualified new is a package unless it is a type. Not found here, so it is kept.
                (31, "Top", None, Some("q")),
                (33, "Top", None, None),
            ]
        );
        let unnamed: Vec<_> = facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| (import.name.as_str(), import.local.as_str())).collect();
        // q in new q.Top() is a type if the same package has one by that name, else a package (JLS 6.5.4.1). So it is written.
        assert_eq!(unnamed, [("Gone", "Gone"), ("Runnable", "Runnable"), ("q", "q")], "only type names not declared here; Thread has a single-type import, which comes first");
        let module: Vec<_> = facts.symbols.iter().filter(|s| s.binding == Some(Binding::Module)).map(|s| s.name.as_str()).collect();
        assert_eq!(module, ["Top", "User"], "top-level types are bound at file scope");
    }

    /// Picks the Java bare method calls whose enclosing and outer types lack the name (`Call::free`). The trailing comment on each line is the expectation.
    /// Not free when any enclosing body defines the name directly, the name is an Object or Enum method, or the body can hold unread members:
    /// a type that names an ancestor, a record, an annotation type, an anonymous class body, an enum constant body. Lambdas and local classes do not change scope.
    #[test]
    fn java_checks_whether_bare_method_names_are_missing_from_enclosing_types() {
        let source = "\
package p;
class Top {
    void own() {}
    void run() {
        free(); // free
        own(); // -
        toString(); // -
        this.free(); // -
        Runnable r = () -> free(); // free
        new Runnable() { public void run() { free(); } }; // -
        class Local {
            void go() { free(); local(); } // free -
            void local() {}
        }
    }
    static class Nested {
        void go() { free(); own(); } // free -
    }
    class Child extends Base {
        void go() { free(); } // -
    }
    interface Api extends Other {
        default void go() { free(); } // -
    }
    interface Plain {
        default void go() { free(); hashCode(); } // free -
    }
    enum Kind {
        A, B { void f() { free(); } }; // -
        void go() { free(); name(); } // free -
    }
    enum Shown implements Api {
        X;
        void go() { free(); } // -
    }
    record Point(int x) {
        void go() { free(); } // -
    }
    @interface Tag {
        String value() default \"\";
    }
}
";
        let facts = read("p/Top.java", source);
        assert!(!facts.unreadable);
        for (line, text) in source.lines().enumerate().map(|(at, text)| (at + 1, text)) {
            let Some((_, want)) = text.split_once(" // ") else { continue };
            let got: Vec<&str> = facts.calls.iter().filter(|c| c.line == line && c.name != "Runnable").map(|c| if c.free { c.name.as_str() } else { "-" }).collect();
            assert_eq!(got.join(" "), want, "{line}: {text}");
        }
        // Nothing is free in a file with a syntax error: the error may hide a method of that name.
        let broken = read("p/Broken.java", "class Broken {\n    void g() { free(); int x = ; }\n}\n");
        assert!(broken.unreadable);
        assert!(broken.calls.iter().all(|c| !c.free));
    }

    /// Compares with the hand-written Java truth (`measure/truth-java/fixture`). For each file the truth read, the set of call-site keys is the same,
    /// and the definitions the truth points to (methods, constructors, types) are recorded with the same name, kind, first line and last line. The holder of methods and constructors is the type enclosing them.
    #[test]
    fn java_call_sites_and_definitions_match_hand_written_truth() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("measure/truth-java/fixture");
        let rows = |name: &str| -> Vec<serde_json::Value> {
            let text = std::fs::read_to_string(fixture.join(name)).unwrap();
            text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
        };
        let expected = rows("expected.jsonl");
        let read_by_truth: Vec<String> = rows("expected.files.jsonl").iter().filter(|row| row["why"] == "").map(|row| row["file"].as_str().unwrap().to_string()).collect();
        assert_eq!((expected.len(), read_by_truth.len()), (113, 13), "the truth changed");
        let facts: HashMap<&str, Facts> = read_by_truth.iter().map(|file| (file.as_str(), read(file, &std::fs::read_to_string(fixture.join(file)).unwrap()))).collect();
        for (file, facts) in &facts {
            assert!(!facts.unreadable, "{file}");
            let got: BTreeSet<(u64, &str, bool)> = facts.calls.iter().map(|c| (c.line as u64, c.name.as_str(), c.lexical)).collect();
            let want: BTreeSet<(u64, &str, bool)> = expected.iter().filter(|row| row["f"] == *file).map(|row| (row["l"].as_u64().unwrap(), row["n"].as_str().unwrap(), row["x"] == 1)).collect();
            assert_eq!(got, want, "call sites of {file}");
            // A same-file link points at the definition the truth names. A link to a type is right when the truth's constructor lies inside it (the scorer's rule in measure/calls-compare.mjs).
            for call in facts.calls.iter().filter(|c| c.target.is_some()) {
                let to = &facts.symbols[call.target.unwrap()];
                let row = expected.iter().find(|row| row["f"] == *file && row["l"] == call.line as u64 && row["n"] == call.name.as_str() && (row["x"] == 1) == call.lexical).unwrap();
                let pointed = row["d"].as_array().unwrap().iter().any(|d| d[0] == *file && d[1] == to.name.as_str() && (to.line..=to.end_line).contains(&(d[2].as_u64().unwrap() as usize)));
                assert!(pointed, "{file}:{} {} linked to {} {}, which is not in the truth", call.line, call.name, to.kind, to.line);
            }
        }
        let mut pointed = BTreeSet::new();
        for d in expected.iter().flat_map(|row| row["d"].as_array().unwrap()).filter(|d| d[4] == true) {
            let (file, name, kind) = (d[0].as_str().unwrap(), d[1].as_str().unwrap(), d[3].as_str().unwrap());
            let lines = (d[5].as_u64().unwrap() as usize, d[6].as_u64().unwrap() as usize);
            let symbols = &facts[file].symbols;
            let Some(symbol) = symbols.iter().find(|s| s.name == name && (s.line, s.end_line) == lines) else { panic!("{file}: {kind} {name} {lines:?} is missing") };
            assert_eq!(symbol.kind, kind.to_lowercase(), "{file}: kind of {name}");
            if matches!(kind, "Method" | "Constructor") {
                // The innermost enclosing definition. Methods of an anonymous class are enclosed by the method that creates it.
                let around = symbols.iter().filter(|s| s.line <= symbol.line && symbol.end_line <= s.end_line && !std::ptr::eq(*s, symbol)).min_by_key(|s| s.end_line - s.line).unwrap();
                assert_eq!(symbol.container.as_deref(), Some(around.name.as_str()), "{file}: holder of {name}");
            }
            pointed.insert((file, name, lines));
        }
        assert_eq!(pointed.len(), 38, "number of definitions the truth points to");
    }

    /// Reads the type written for x in Java calls through a receiver (x.f()). One (name, via, field) per call; every call has its own name.
    #[test]
    fn java_reads_types_written_on_objects() {
        let source = "\
package p;
class C {
    Bar x;
    Foo y;
    Foo UP;
    class In { void m() { y.outer(); } }
    void m(Foo p, java.util.List<Foo> xs, Object o) {
        p.param();
        xs.generic();
        x.beforeLocal();
        Foo x = null;
        x.local();
        y.field();
        this.y.thisField();
        y.z.chain();
        y //
            ./* note */ commented();
        ((Foo) o).cast();
        for (Foo f : xs) { f.each(); }
        try { } catch (E e) { e.caught(); } catch (A | B u) { u.union(); }
        if (o instanceof Foo t && t.pattern()) { t.patternBody(); }
        switch (o) { case Foo s -> s.switched(); default -> { } }
        java.util.function.Function<Foo, Foo> typed = (Foo q) -> q.lambdaTyped();
        java.util.function.Function<Foo, Foo> untyped = r -> r.lambdaUntyped();
        var made = new Foo<>();
        made.varNew();
        var called = make();
        called.varCall();
        var anon = new Foo() { };
        anon.varAnon();
        Foo[] arr = null;
        Foo arr2[] = null;
        arr2.array();
        boolean b = o instanceof Foo t2 && t2.patternOutside();
        C.super.toString();
        new Base() { void n() { y.inAnonymous(); } };
        int size = 0;
        size();
        Foo.FIELD.statics();
        UP.z.upperField();
        low.er.lowerChain();
    }
    <T> void g(T tp) { tp.typeVariable(); }
    <B extends Foo> void h(B bp) { bp.bounded(); B bl = bp; bl.boundedLocal(); }
    <M extends Foo & Bar> void k(M mp) { mp.twoBounds(); }
}
class H<E extends java.util.List<Foo>> {
    E he;
    void m(E pe) { he.boundField(); this.he.thisBoundField(); pe.boundParam(); }
    <E> void n(E ne) { ne.shadowedBound(); he.shadowedField(); }
    class HI { void i() { he.innerBound(); } }
}
class S extends H<Foo> {
    void s() { he.subclassField(); }
}
class D extends Base {
    void m() { w.inherited(); }
}
class G<T> {
    T gt;
    void m() { gt.classVariable(); }
}
";
        let facts = read("p/C.java", source);
        assert!(!facts.unreadable);
        let got: std::collections::BTreeMap<&str, (Option<&str>, Option<&str>)> = facts.calls.iter().map(|c| (c.name.as_str(), (c.via.as_deref(), c.field.as_deref()))).collect();
        let want: std::collections::BTreeMap<&str, (Option<&str>, Option<&str>)> = [
            // The enclosing class In neither declares y nor names ancestors, so y is the outer class C's field.
            ("outer", (Some("C"), Some("y"))),
            ("param", (Some("Foo"), None)),
            // Type arguments are erased.
            ("generic", (Some("java.util.List"), None)),
            // A local is visible only after its declaration. x before it is the field.
            ("beforeLocal", (Some("C"), Some("x"))),
            ("local", (Some("Foo"), None)),
            ("field", (Some("C"), Some("y"))),
            ("thisField", (Some("C"), Some("y"))),
            ("chain", (Some("C"), Some("y.z"))),
            ("commented", (Some("C"), Some("y"))),
            ("cast", (Some("Foo"), None)),
            ("each", (Some("Foo"), None)),
            ("caught", (Some("E"), None)),
            ("pattern", (Some("Foo"), None)),
            ("patternBody", (Some("Foo"), None)),
            ("switched", (Some("Foo"), None)),
            ("lambdaTyped", (Some("Foo"), None)),
            ("varNew", (Some("Foo"), None)),
            // In a class that names ancestors, an undeclared field may be inherited. The walk starts from that class.
            ("inherited", (Some("D"), Some("w"))),
            // A field typed by a type parameter gets an empty type, so the walk stops there (typed below).
            ("classVariable", (Some("G"), Some("gt"))),
            // Not read: a union catch, an untyped lambda parameter, var from a call, var holding an anonymous class, an array with dimensions after the name,
            // a pattern variable outside an if condition, T.super.f(), a bare name inside an anonymous class (it may be a field of that class's ancestor), and a name typed by a type parameter.
            ("union", (None, None)),
            ("lambdaUntyped", (None, None)),
            ("make", (None, None)),
            ("varCall", (None, None)),
            ("varAnon", (None, None)),
            ("array", (None, None)),
            ("patternOutside", (None, None)),
            ("toString", (None, None)),
            ("inAnonymous", (None, None)),
            ("typeVariable", (None, None)),
            // A parameter or local typed by a type parameter with one bound is read as the bound (type arguments erased). Two bounds, and a type parameter
            // without a bound that hides one with a bound, are not read.
            ("bounded", (Some("Foo"), None)),
            ("boundedLocal", (Some("Foo"), None)),
            ("twoBounds", (None, None)),
            ("boundParam", (Some("java.util.List"), None)),
            ("shadowedBound", (None, None)),
            // A field typed that way is read as the bound only where its type parameter is in scope: in the generic class and its inner classes.
            // Its row keeps no type, so a subclass (H<Foo>) and a method hiding E stop at the field.
            ("boundField", (Some("java.util.List"), None)),
            ("thisBoundField", (Some("java.util.List"), None)),
            ("innerBound", (Some("java.util.List"), None)),
            ("shadowedField", (Some("H"), Some("he"))),
            ("subclassField", (Some("S"), Some("he"))),
            // A bare method call stays a call even when a local of the same name exists. Methods and variables have separate namespaces.
            ("size", (None, None)),
            // A name no enclosing class declares, starting uppercase and followed by a field, is a type: the walk starts at its static field.
            // An uppercase field of an enclosing class stays a field, and a lowercase name stays a variable from the file's top level ("").
            ("statics", (Some("Foo"), Some("FIELD"))),
            ("upperField", (Some("C"), Some("UP.z"))),
            ("lowerChain", (Some(""), Some("low.er"))),
            ("Foo", (None, None)),
            ("Base", (None, None)),
        ]
        .into_iter()
        .collect();
        assert_eq!(got, want);
        let typed: Vec<_> = facts.typed.iter().map(|row| (row.holder.as_str(), row.name.as_str(), row.of.as_str())).collect();
        assert_eq!(typed, [("C", "UP", "Foo"), ("C", "x", "Bar"), ("C", "y", "Foo"), ("D", "", "Base"), ("G", "gt", ""), ("H", "he", ""), ("S", "", "H")]);
    }

    #[test]
    fn java_reads_return_types_and_producing_calls() {
        let source = "\
package p;
class C<T> {
    Foo make() { return null; }
    Foo make(int a) { return null; }
    Bar two() { return null; }
    Baz two(int a) { return null; }
    T held() { return null; }
    <U> U gen() { return null; }
    Foo[] arr() { return null; }
    Foo old()[] { return null; }
    java.util.List<Foo> list() { return null; }
    q.Out.In dotted() { return null; }
    void v() {}
    int n() { return 0; }
    Ret ret() { return null; }
    C() {}
    void m(Foo f) {
        make().a();
        f.next().b();
        new Foo<>().c();
        new Foo() { }.d();
        new Foo() { void d() {} }.d();
        var x = make();
        x.e();
        (make()).g();
        make().h.i();
        two().j();
        f.<Foo>next().k();
    }
}
";
        let facts = read("p/C.java", source);
        assert!(!facts.unreadable);
        // Each method keeps its own type, also when same-named ones return different types (two): the query follows the one it picks. Type parameters, arrays and void are not read; a primitive is (`n`).
        let returns: Vec<_> = facts.symbols.iter().filter(|s| s.kind == "method").map(|s| (s.name.as_str(), s.returns.as_deref())).collect();
        assert_eq!(
            returns,
            [
                ("make", Some("Foo")),
                ("make", Some("Foo")),
                ("two", Some("Bar")),
                ("two", Some("Baz")),
                ("held", None),
                ("gen", None),
                ("arr", None),
                ("old", None),
                ("list", Some("java.util.List")),
                ("dotted", Some("q.Out.In")),
                ("v", None),
                ("n", Some("int")),
                ("ret", Some("Ret")),
                ("m", None),
                ("d", None)
            ]
        );
        let name = |at: usize| facts.calls[at].name.as_str();
        let got: Vec<_> = facts.calls.iter().filter(|c| !c.lexical).map(|c| (c.name.as_str(), c.via.as_deref(), c.field.as_deref(), c.value.map(name))).collect();
        assert_eq!(
            got,
            [
                ("a", None, None, Some("make")),
                ("next", Some("Foo"), None, None),
                ("b", None, None, Some("next")),
                // new T() is a T; an anonymous class is a T too unless its body declares the called method.
                ("c", Some("Foo"), None, None),
                ("d", Some("Foo"), None, None),
                ("d", None, None, None),
                ("e", None, None, Some("make")),
                ("g", None, None, Some("make")),
                ("i", None, Some("h"), Some("make")),
                ("j", None, None, Some("two")),
                ("next", Some("Foo"), None, None),
                ("k", None, None, Some("next")),
            ]
        );
        // Return types this file does not declare are looked up in the package like other written types (Ret). Dotted ones starting lowercase are packages.
        let asked: Vec<_> = facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| import.name.as_str()).collect();
        assert_eq!(asked, ["Bar", "Baz", "Foo", "Ret"]);
    }

    #[test]
    fn java_import_rows_record_name_static_and_star() {
        let facts = read(
            "a/p/A.java",
            "@Deprecated\npackage  a . p ;\n\nimport a.b.C;\nimport a.b.C.D;\nimport static a.b.C.m;\nimport static a.b.C.*;\nimport a.b.*;\nimport a.b.C;\n\npublic class A {}\ninterface B {}\nenum E { X }\nrecord R(int x) {}\n@interface N {}\n",
        );
        let imports: Vec<_> = facts.imports.iter().map(|import| (import.spec.as_str(), import.name.as_str(), import.local.as_str())).collect();
        assert_eq!(
            imports,
            [("a.b.*", "*", ""), ("a.b.C", "C", "C"), ("a.b.C.D", "D", "D"), ("static a.b.C.*", "*", ""), ("static a.b.C.m", "m", "m")],
            "the same import written twice is one row"
        );
        let exports: Vec<_> = facts.exports.iter().map(|export| (export.name.as_str(), export.local.as_deref())).collect();
        assert_eq!(exports, [("", Some("a.p")), ("A", Some("A")), ("B", Some("B")), ("E", Some("E")), ("N", Some("N")), ("R", Some("R"))], "the package row and one row per top-level type");
        let none = read("Top.java", "class Top { class Inner {} void f() { class Local { class Deep {} } } }\n");
        assert_eq!(none.exports.iter().map(|export| export.name.as_str()).collect::<Vec<_>>(), ["Top", "Top.Inner"], "no package clause, no package row");
        // A type inside a method has no path, nor do its member types. Two types of one simple name in a file get no row.
        let twice = read("Top.java", "class Top { class Inner {} static class Other { class Inner {} } }\n");
        assert_eq!(twice.exports.iter().map(|export| export.name.as_str()).collect::<Vec<_>>(), ["Top", "Top.Other"]);
    }

    /// Argument types (`Call::args`) and parameter types (`Symbol::accepts`) read for choosing overloads by argument type (`overload.rs`).
    /// Read: literals, declared names (parameters, locals, fields, `var x = new T()`), new T(), casts, lambdas (`_func`), `this`, array indexing, `this.field`, and primitive/boolean/string expressions.
    #[test]
    fn java_reads_argument_and_parameter_types() {
        let source = "package p;\n\nclass A<T> {\n    String name;\n    private void f(int x) {}\n    protected void f(T x, java.util.List<? extends T> xs) {}\n    <U> void g(U u, java.util.List<U> us, Class<?> c, String... rest) {}\n    public void h(java.util.List<String> xs, Map<String, ?> m) {}\n    void run(long n, String[] words, T t) {\n        var made = new StringBuilder();\n        int local = 1;\n        f(1, 2L, 3.0f, 4.0, 'c', true, \"s\", A.class, null, -1, 0x1F);\n        f(name, n, words, t, local, made, new A<String>(), (Object) name);\n        f(made.toString(), x -> x, this, words[0], this.name);\n        f(1 < 2, !true, \"a\" + local, new int[]{1}, words.length, local + 1, local - n);\n    }\n}\n";
        let facts = read("src/p/A.java", source);
        let accepts: Vec<_> = facts.symbols.iter().filter_map(|s| Some((s.name.as_str(), s.accepts.as_deref()?))).collect();
        assert_eq!(
            accepts,
            [
                ("f", "-int"),
                // T is the class's: what it accepts depends on the receiver (`^`).
                ("f", "#^java.lang.Object;^java.util.List"),
                // U is the method's own: inference fits it to any argument.
                ("g", "~java.lang.Object;java.util.List;Class;String[]..."),
                ("h", "java.util.List<String>;Map<String,?>"),
                ("run", "~long;String[];^java.lang.Object"),
            ]
        );
        let args: Vec<_> = facts.calls.iter().filter(|c| c.name == "f").map(|c| c.args.as_deref().unwrap_or("")).collect();
        assert_eq!(
            args,
            [
                "int;long;float;double;char;boolean;java.lang.String;java.lang.Class;null;int;int",
                "String;long;String[];java.lang.Object;int;StringBuilder;A<String>;Object",
                "java.lang.String;_func;A;String;String",
                "boolean;boolean;java.lang.String;int[];int;int;long",
            ]
        );
    }

    /// A method-call argument whose call links to a method of the same file has the exact return type that method writes (including parameterized types).
    /// A type variable stays unread (`?`), and an unlinked cross-file call records `@<ordinal>` so overload resolution can read its return type.
    #[test]
    fn java_arguments_returned_by_same_file_methods_take_their_return_type() {
        let source = "package p;\n\nclass A<T> {\n    Foo make() { return null; }\n    java.util.List<Foo> list() { return null; }\n    T held() { return null; }\n    Bar two() { return null; }\n    Bar two(int a) { return null; }\n    int count() { return 0; }\n    void run(Other o) {\n        f(make(), list(), held(), o.other(), two(1), this.make(), count());\n    }\n}\n";
        let facts = read("src/p/A.java", source);
        let other_idx = facts.calls.iter().position(|c| c.name == "other").unwrap();
        let args: Vec<_> = facts.calls.iter().filter(|c| c.name == "f").map(|c| c.args.as_deref().unwrap_or("")).collect();
        assert_eq!(args, [format!("Foo;java.util.List<Foo>;?;@{other_idx};Bar;Foo;int")]);
    }
}
