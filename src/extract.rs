//! 파일 하나에서 그래프에 넣을 것을 읽어 낸다. 다른 파일은 보지 않는다.
//!
//! 두 부품이 나눠 읽는다.
//! - 정의와 호출: 문법 분석기(tree-sitter)와 규칙 파일. 언어별 규칙은 Rust 코드가 아니라 규칙 파일에 있다.
//! - 가져오기와 내보내기: JavaScript 와 TypeScript 는 `oxc_parser` 가 주는 모듈 기록, Python 과 Go 는 규칙 파일이 읽은 import 문. Go 는 package 문도 읽는다.
// ponytail: JavaScript 와 TypeScript 는 파일마다 문법 분석을 두 번 한다. 처음 색인이 느리면 정의와 호출도 oxc 의 구문 트리에서 읽는다.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
};

use oxc_allocator::Allocator;
use oxc_span::SourceType;
use oxc_syntax::module_record::{ExportExportName, ExportImportName, ExportLocalName, ImportImportName};
use tree_sitter::{CaptureQuantifier, Node, Parser, Query, QueryCursor, QueryPredicateArg, StreamingIterator};

use crate::lang::{self, Grammar, Imports, Lang};

#[derive(Debug, Default, PartialEq)]
pub struct Facts {
    /// 문법 오류가 있어 일부만 읽었다.
    pub unreadable: bool,
    pub symbols: Vec<Symbol>,
    pub calls: Vec<Call>,
    pub typed: Vec<Typed>,
    pub imports: Vec<Import>,
    pub exports: Vec<Export>,
}

/// 정의 하나.
#[derive(Debug, PartialEq)]
pub struct Symbol {
    pub name: String,
    /// 규칙 파일이 붙인 종류: function, method, class, interface, module, type, enum, variable, constant
    pub kind: String,
    /// 이 정의를 감싼 정의의 이름. 메서드라면 클래스 이름이다.
    pub container: Option<String>,
    /// 이름이 묶인 곳. 타입 선언이나 안쪽 객체의 속성처럼 이름으로 찾아갈 수 없는 정의는 None.
    pub binding: Option<Binding>,
    pub line: usize,
    pub end_line: usize,
    /// 함수와 메서드가 돌려주는 타입의 이름. 이름 하나로 적힌 반환 타입이거나, 적지 않았으면 몸통의 return 하나에서 읽은 타입이다.
    /// 이름은 적힌 그대로다. 질의할 때 이 파일의 import 를 따라 정의한 파일까지 간다.
    pub returns: Option<String>,
    /// 첫 인자와 같은 타입을 돌려준다(`add<T>(o: T): T`). 부른 값의 타입은 그 호출의 `Call::arg` 다.
    pub passes: bool,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Binding {
    /// 파일의 가장 바깥. 내보낼 수 있는 이름이다.
    Module,
    /// 함수나 블록 안.
    Local,
    /// `container` 의 인스턴스에서 부르는 멤버. 클래스의 메서드다.
    Member,
    /// `container` 이름에서 바로 부르는 멤버. 클래스의 static 메서드, 파일 맨 바깥의 변수에 담은 객체의 함수다.
    Static,
    /// `container` 의 인스턴스에서도, 그 이름에서도 부르는 멤버. Python 의 메서드다.
    Shared,
}

/// 호출 하나.
#[derive(Debug, PartialEq)]
pub struct Call {
    pub name: String,
    pub line: usize,
    /// 이름만으로 부른 호출(`f()`)이면 true. `a.f()` 처럼 대상을 거친 호출은 false 이고 타입 없이는 대상을 확정할 수 없다.
    pub lexical: bool,
    /// 이 호출을 감싼 정의. `Facts::symbols` 의 자리 번호다.
    pub caller: Option<usize>,
    /// 같은 파일 안에서 정해진 정의. 이름만으로 부른 호출은 범위 규칙으로, 대상을 거친 호출은 대상의 멤버로 정한다.
    /// 이름만으로 부른 호출이 None 이면 가져온 이름이거나 전역 이름이다.
    pub target: Option<usize>,
    /// 대상을 거친 호출의 대상이 이 파일에서 묶이지 않은 이름 하나일 때 그 이름(`ns.f()` 의 ns). 가져온 이름이거나 전역 이름이다.
    pub receiver: Option<String>,
    /// 대상이 이 이름으로 적힌 타입의 인스턴스다(`x: T` 의 `x.f()`, 클래스 T 안의 `this.f()`). 멤버는 질의할 때 그 타입과 조상에서 찾는다.
    pub via: Option<String>,
    /// 대상이 `via` 의 인스턴스의 이 속성이다(`this.x.f()` 의 x).
    pub field: Option<String>,
    /// 대상이 같은 파일의 이 호출이 돌려준 값이다(`f().g()`, `const x = f(); x.g()` 의 `f()`). `Facts::calls` 의 자리 번호다.
    /// 그 호출이 이어진 정의의 반환 타입(`Symbol::returns`)에서 멤버를 찾는다.
    pub value: Option<usize>,
    /// 첫 인자의 타입 이름. `new T()` 이거나 타입을 적은 이름일 때다. 적힌 그대로이고 질의할 때 이 파일의 import 를 따라 간다.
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
}

/// 소스에 적힌 타입 하나. 클래스 `holder` 의 속성 `name` 에 적힌 타입 이름이다(필드, 생성자 매개변수 속성).
/// 타입을 이름 하나로 적지 않은 속성은 `of` 가 "" 이다. `name` 이 "" 이면 `holder` 가 extends 로 적은 조상의 이름이다.
/// `holder` 가 "" 이면 파일 맨 바깥의 변수 `name` 에 적힌 타입이다. 다른 파일이 그 변수를 가져와 멤버를 부를 때 쓴다.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Typed {
    pub holder: String,
    pub name: String,
    pub of: String,
    /// 조상을 적은 차례(1부터). 차례가 뜻이 있는 언어에서만 적는다(Python 의 class C(A, B)). 그 밖에는 0 이다.
    /// 끼워 넣은 조상은 차례 대신 `NESTED` 를 적는다.
    pub rank: u32,
}

/// 끼워 넣은 조상의 rank. 주인보다 한 겹 깊은 조상이다(Go 의 구조체에 끼워 넣은 타입). 멤버는 가장 얕은 곳에 꼭 하나 있을 때만 그것이다(`query.rs` 의 `shallowest`).
/// 그 밖의 조상(rank 가 이것이 아닌 줄)은 주인과 같은 깊이다. 인터페이스에 끼워 넣은 인터페이스가 그렇다.
pub const NESTED: u32 = u32::MAX;
/// 주인과 같은 타입을 적은 줄의 rank. 주인은 그 타입에 붙인 다른 이름이다(Go 의 별칭 `type A = T`). 깊이는 주인과 같고, 걸음은 다른 조상처럼 그 줄로 올라간다.
/// 그 타입이 같은 패키지의 이름이면 주인 이름으로 적은 멤버(`func (A) M()`)는 그 타입의 멤버다. 그 타입에서 주인 이름으로 돌아오는 줄을 `package_facts` 가 적는다.
pub const SAME: u32 = u32::MAX - 1;
/// Rank of the superclass a class names with extends. Interfaces (implements, an interface's extends) have rank 0.
/// Used by languages that look up members in the class chain (class, superclass, ...) before interfaces (Java; `inherited` in query.rs).
pub const SUPERCLASS: u32 = u32::MAX - 2;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Import {
    pub spec: String,
    /// 가져오는 이름. "" 은 파일만 불러오는 import, "*" 는 통째로 가져오는 import.
    pub name: String,
    /// 이 파일 안에서 부르는 이름. 없으면 "".
    pub local: String,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Export {
    /// 내보내는 이름. "*" 는 export * from.
    pub name: String,
    /// 이 파일에서 정의한 것이면 파일 안에서의 이름.
    pub local: Option<String>,
    /// 다시 내보내는 것이면 (import 문자열, 그쪽 이름). 그쪽 이름 "*" 는 통째로.
    pub from: Option<(String, String)>,
}

/// 규칙 파일의 캡처 이름이 하는 일.
#[derive(Clone, PartialEq)]
enum Role {
    Name,
    Definition(String),
    Call,
    Scope,
    /// 자기 안에서 묶은 이름을 안쪽 범위에 보여 주지 않는 범위(Python 의 클래스 몸통).
    ScopeOwn,
    /// 이름이 있는 범위에 묶인다(매개변수, 변수).
    LocalDefinition,
    /// 선언을 감싼 범위에 묶인다(함수 선언, 클래스 선언).
    Declaration,
    /// 같은 걸림에서 묶은 이름은 이 마디가 끝난 뒤부터 보인다. 그 앞에서는 바깥 범위의 같은 이름이 보인다(Go 의 := 와 함수 안의 var, const).
    LocalAfter,
    /// 대상을 거친 호출의 대상(`a.b.f()` 의 `a.b`).
    Receiver,
    /// 대상의 사슬 한 걸음: 속성이나 원소를 읽는 마디, 읽히는 쪽, 속성 이름. 속성 이름이 없으면 원소다(`a[i]`).
    Hop,
    HopOf,
    HopKey,
    /// 사슬의 처음: this, super, 이름 하나, 바로 만든 인스턴스의 클래스 이름, 타입을 적어 바꾼 값의 타입 이름. `BaseAt` 은 그 처음을 대신하는 마디다.
    BaseThis,
    BaseSuper,
    BaseName,
    BaseNew,
    BaseType,
    BaseAt,
    /// A name that is a field of an enclosing class when it is not bound in this file (the x of Java's x.f()). Captured together with the chain start (`BaseName`).
    BaseField,
    /// A chain start that is not a receiver (the T of Java's T.super.f()). Nothing is written for it.
    BaseNotField,
    /// A bare call whose name is never looked up among scoped variables (Java keeps methods and variables in separate namespaces).
    LexicalApart,
    /// 배열을 그대로 돌려주는 호출과 그 배열(`xs.slice()` 의 xs).
    Keep,
    KeepOf,
    /// 함수가 돌려준 값을 담은 변수의 이름.
    Valued,
    /// 담은 값의 원소인 이름(`for (const x of xs)` 의 x).
    ValuedElement,
    /// 담은 값의 멤버를 부른 값인 이름. 규칙 파일이 `valued.via.<멤버>` 로 적는다(Python 의 `with f() as x` 는 `f().__enter__()` 다).
    /// 든 글자는 속성의 길에 적는 꼴(`<멤버>()`)이다.
    ValuedVia(String),
    /// 그 변수에 담은 값.
    Value,
    /// 반환 타입을 이름 하나로 적은 함수. 그 이름은 `Type` 이다.
    Returns,
    /// 가져온 모듈의 이름이어야 그 `Returns` 를 읽는 이름. 이 파일에서 묶이지 않았고, 이 파일이 그 이름과 같은 경로의 모듈을 그 이름으로 가져왔을 때다.
    ReturnsImported,
    /// 반환 타입을 적은 함수. 이름 하나가 아니어도 몸통의 return 으로 타입을 정하지 않는다.
    ReturnsWritten,
    /// return 을 세는 범위. 함수다.
    ReturnsScope,
    /// return 하나. 돌려주는 값이 new T() 면 `Type`, 이름 하나면 `Returned`, 호출이면 `ReturnedCall` 이 붙는다.
    Return,
    Returned,
    ReturnedCall,
    /// 함수가 돌려준 객체(`HandedIn`)의 속성 하나. 이름만 적어 채웠으면 `Handed`, 속성이 곧 정의면 `HandedOwn` 이다.
    Handed,
    HandedOwn,
    HandedIn,
    /// 그 객체 안에 펼친 값(`...rest`).
    HandedSpread,
    /// 값을 낸 호출(rules/javascript.scm): 호출 마디와 그 이름, 안의 값과 같은 마디와 그 안의 값.
    ChainCall,
    ChainName,
    ChainSame,
    ChainOf,
    /// 호출 마디와 그 첫 인자: new T() 의 T, 이름 하나.
    Arg,
    ArgNew,
    ArgName,
    /// 첫 인자와 같은 타입을 돌려주는 함수.
    Passes,
    /// 함수 타입을 적은 변수에 담은 함수: 그 타입의 이름(`Context`)과, 타입을 적지 않은 매개변수.
    Context,
    ContextParam,
    /// 값을 나눠 담은 이름, 그것이 가리키는 속성의 이름(`b: c` 의 b), 나눈 값(이름 하나나 this). 매개변수면 나눈 값 대신 `Type` 이 붙는다.
    Split,
    SplitKey,
    SplitFrom,
    /// 함수 타입 별칭과 그 매개변수 하나. 매개변수의 타입은 `Type` 이다.
    Parameters,
    Parameter,
    /// 타입 매개변수의 이름과, 그것을 적은 마디.
    Generic,
    GenericScope,
    /// A type parameter's name and its one bound (T extends B).
    Bounded,
    Bound,
    /// 적힌 타입의 이름.
    Type,
    /// 그릇으로 적힌 타입(슬라이스, 배열, 맵, 채널)을 통째로 적은 마디. 적힌 글자 그대로 타입의 이름 자리에 선다.
    TypeHeld,
    /// 그릇으로 적힌 타입과, 거기서 원소를 꺼내는 걸음(`EACH`, `SENT`). 원소의 타입은 `Type` 이나 `TypeHeld` 다.
    TypeOf(&'static str),
    TypeKey,
    /// 원소를 꺼내는 사슬 한 걸음. 든 글자가 속성 이름 자리에 선다(`xs[i]` 는 xs 에서 `EACH` 를 거친 값이다).
    HopBy(&'static str),
    /// 타입이 적힌 변수나 매개변수의 이름.
    Typed,
    /// 범위 밖에서 묶인 이름이 그 범위 안에서는 `Type` 이다(Go 타입 스위치의 `case T:`). `NarrowedAt` 은 그 범위 안의 마디고, 이름을 그 자리에서 그 타입으로 다시 묶는다.
    Narrowed,
    NarrowedAt,
    /// 이름 없이 그 자리에 적은 타입의 마디(Go 의 `interface{ M() }`). 바로 아래의 정의가 그 타입의 멤버다. `Typed` 나 `Narrowed` 의 이름이 그 타입의 값이다.
    TypeInline,
    /// 타입을 묶는 이름(타입 매개변수, 타입 선언)에 `LocalDefinition` 이나 `Declaration` 과 같이 붙인다. 적힌 타입 이름이 그 자리에서 파일 맨 바깥의 것이 아닌 이런 이름에 묶였으면 그 타입은 읽지 않는다.
    LocalType,
    /// 타입이 적힌 클래스 속성의 이름.
    Field,
    /// 담은 값에서 타입을 읽은 속성의 이름(Python 의 `self.x = T()`). 같은 속성에 타입을 적은 곳이 있으면 쓰지 않는다. 적은 타입이 그 속성의 타입이다.
    FieldValued,
    /// 배열로 적은 속성과 이름. 원소의 타입은 `Type` 이다.
    Element,
    ElementTyped,
    /// 함수 타입으로 적은 속성. 그 함수가 돌려주는 타입은 `Type` 이다.
    FieldCall,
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
    /// 조상을 적은 클래스나 인터페이스. `ExtendsOrdered` 는 적은 차례대로 멤버를 찾는 언어의 것이다.
    /// `ExtendsNested` 는 주인보다 한 겹 깊은 조상이다(`NESTED`). 조상의 이름(`Type`)이 없으면 읽지 못한 조상이다.
    /// `ExtendsSame` is not an ancestor but the same type as the holder (`SAME`). `ExtendsClass` is the superclass (`SUPERCLASS`).
    Extends,
    ExtendsOrdered,
    ExtendsNested,
    ExtendsSame,
    ExtendsClass,
    /// this 가 새로 정해지는 자리.
    ThisScope,
    /// this 의 타입을 따로 적은 자리. 그 안의 this 는 주인이 아니다.
    ThisTyped,
    /// this 를 받는 매개변수(Python 메서드의 self). 이 이름으로 시작하는 사슬은 this 로 시작하는 사슬이다.
    ThisName,
    /// 바로 아래의 정의가 멤버인 마디.
    Members,
    /// 바로 아래의 정의가 인스턴스에서도 주인 이름에서도 부르는 멤버인 마디.
    MembersShared,
    /// 멤버를 담는 마디 안에서 한 겹 더 감싼 마디(클래스 몸통의 조건문). 그 아래의 정의도 바깥 마디의 멤버다.
    MembersThrough,
    /// 바로 아래의 정의가 주인 이름에서 바로 부르는 멤버인 마디.
    MembersStatic,
    /// 주인 이름에서 바로 부르는 멤버.
    Static,
    /// 정의의 주인을 적은 이름. 주인의 몸통 밖에 적는 멤버의 것이다(Go 메서드의 리시버 타입). 있으면 감싼 정의 대신 이 이름이 주인이다.
    /// 멤버를 담는 마디(`Members`)가 없어도 그 정의는 주인의 인스턴스에서 부르는 멤버다.
    MemberOf,
    /// 파일이 속한 패키지의 이름(Go 의 package 문).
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
    /// A member body whose type has compiler-made members and constructors (Java records). Treated like an open body, and calls are not linked to the type itself either.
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
    /// import 문 하나(rules/python.scm): 통째로 가져오는 모듈, 이름을 가져오는 모듈, 가져오는 이름, 붙인 이름, 전부 가져오는 표시.
    ImportModule,
    ImportFrom,
    ImportName,
    ImportAlias,
    ImportStar,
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

/// 그릇에서 원소를 꺼내는 걸음. 속성 이름이 될 수 없는 글자라 속성과 겹치지 않는다. 길에서는 속성처럼 한 마디고(`f.[]`), 적힌 타입의 줄에서는 그릇의 속성 이름이다.
/// `EACH` 는 자리로 꺼낸 원소(`xs[i]`, range 의 둘째 이름)고 `SENT` 는 받아서 꺼낸 원소(`<-ch`, 채널을 도는 range 의 이름)다.
/// 둘을 가르지 않으면 이름 하나로 맵을 돈 range(`for k := range m`)의 열쇠를 원소로 읽는다.
const EACH: &str = "[]";
const SENT: &str = "<-";
/// 값을 부르는 걸음. 함수 타입으로 적힌 이름을 부른 값(`f()`)은 그 함수 타입에서 이 걸음을 거친 값이다.
const CALLED: &str = "()";

/// 엔진이 읽지 않는 캡처 이름. 여기에도 역할에도 없는 이름을 적은 규칙은 엮지 않는다. 잘못 적은 역할 이름이 조용히 버려지지 않게 하려는 것이다.
/// 조건(`#eq?` 따위)에만 쓰는 이름은 `_` 로 시작하게 적으면 여기 넣지 않아도 된다.
const UNREAD: [&str; 7] = [
    // rules/typescript.scm 이 조건에만 쓰는 이름.
    "wrap",
    "passes.of",
    "passes.first",
    "passes.gives",
    // 문법 라이브러리가 싣고 있는 규칙의 이름. `local.reference` 가 붙은 규칙은 아래에서 끈다.
    "local.reference",
    "doc",
    "reference.type",
];

/// 문법 하나를 읽는 규칙.
struct Rules {
    parser: Parser,
    query: Query,
    roles: Vec<Role>,
    /// 패턴마다 규칙 파일이 적은 부모 조건(`#has-parent? @캡처 "종류"`): 그 캡처의 마디 바로 위가 그 종류일 때만 맞은 것이다.
    /// 문법 라이브러리는 이 조건을 보지 않는다. 뿌리를 파일이나 블록에 둔 패턴은 그 안의 마디마다 값이 들어서, 아래 마디에서 시작하고 위를 여기서 본다.
    parents: Vec<Vec<(u32, Box<str>)>>,
}

impl Rules {
    fn new(grammar: &Grammar) -> Result<Rules, String> {
        let language = (grammar.language)();
        let sources: Vec<&str> = grammar.rules.iter().map(|(_, source)| *source).collect();
        let mut query = Query::new(&language, &sources.join("\n")).expect("규칙 파일이 문법과 맞지 않음");
        // 모든 식별자에 걸리는 규칙은 쓰지 않으므로 끈다. 켜 두면 큰 파일에서 느리다.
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
                "name" => Role::Name,
                "local.scope" => Role::Scope,
                "local.scope.own" => Role::ScopeOwn,
                "local.definition" => Role::LocalDefinition,
                "local.declaration" => Role::Declaration,
                "local.after" => Role::LocalAfter,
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
                "base.at" => Role::BaseAt,
                "base.field" => Role::BaseField,
                "base.field.not" => Role::BaseNotField,
                "lexical.apart" => Role::LexicalApart,
                "keep" => Role::Keep,
                "keep.of" => Role::KeepOf,
                "valued" => Role::Valued,
                "valued.element" => Role::ValuedElement,
                "valued.each" => Role::ValuedVia(EACH.to_string()),
                "valued.sent" => Role::ValuedVia(SENT.to_string()),
                "hop.each" => Role::HopBy(EACH),
                "hop.sent" => Role::HopBy(SENT),
                "hop.called" => Role::HopBy(CALLED),
                "type.held" => Role::TypeHeld,
                "type.each" => Role::TypeOf(EACH),
                "type.sent" => Role::TypeOf(SENT),
                "type.called" => Role::TypeOf(CALLED),
                "type.part" => Role::TypeOf(""),
                "type.key" => Role::TypeKey,
                "value" => Role::Value,
                "returns" => Role::Returns,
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
                "arg" => Role::Arg,
                "arg.new" => Role::ArgNew,
                "arg.name" => Role::ArgName,
                "passes" => Role::Passes,
                "context" => Role::Context,
                "context.param" => Role::ContextParam,
                "parameters" => Role::Parameters,
                "split" => Role::Split,
                "split.key" => Role::SplitKey,
                "split.from" => Role::SplitFrom,
                "parameter" => Role::Parameter,
                "generic" => Role::Generic,
                "generic.scope" => Role::GenericScope,
                "bounded" => Role::Bounded,
                "bound" => Role::Bound,
                "type" => Role::Type,
                "typed" => Role::Typed,
                "narrowed" => Role::Narrowed,
                "narrowed.at" => Role::NarrowedAt,
                "type.inline" => Role::TypeInline,
                "field" => Role::Field,
                "field.valued" => Role::FieldValued,
                "element" => Role::Element,
                "field.call" => Role::FieldCall,
                "element.typed" => Role::ElementTyped,
                "extends" => Role::Extends,
                "extends.ordered" => Role::ExtendsOrdered,
                "extends.nested" => Role::ExtendsNested,
                "extends.same" => Role::ExtendsSame,
                "extends.class" => Role::ExtendsClass,
                "inherits" => Role::Inherits,
                "inherits.super" => Role::InheritsSuper,
                "inherits.qualified" => Role::InheritsQualified,
                "anonymous" => Role::Anonymous,
                "params" => Role::Params,
                "param" => Role::Param,
                "param.rest" => Role::ParamRest,
                "members.through" => Role::MembersThrough,
                "this.scope" => Role::ThisScope,
                "this.typed" => Role::ThisTyped,
                "this.name" => Role::ThisName,
                "members.shared" => Role::MembersShared,
                "import.module" => Role::ImportModule,
                "import.from" => Role::ImportFrom,
                "import.name" => Role::ImportName,
                "import.alias" => Role::ImportAlias,
                "import.star" => Role::ImportStar,
                "members" => Role::Members,
                "members.static" => Role::MembersStatic,
                "static" => Role::Static,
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
            // 뒤가 이름으로 이어지면 다른 캡처다(@type 과 @typed).
            let writes = |source: &str| source.match_indices(&written).any(|(at, _)| !source[at + written.len()..].starts_with(|next: char| next.is_alphanumeric() || "_.-?!".contains(next)));
            let files: Vec<&str> = grammar.rules.iter().filter(|(_, source)| writes(source)).map(|(file, _)| *file).collect();
            return Err(format!("{}: 엔진이 읽지 않는 캡처 이름 {written}. 역할 이름을 잘못 적었으면 고치고, 조건에만 쓰는 이름이면 _ 로 시작하게 적는다", files.join(", ")));
        }
        let parents = (0..query.pattern_count())
            .map(|pattern| {
                // 문법 라이브러리가 싣고 있는 규칙의 다른 조건(#strip!, #select-adjacent!)은 전처럼 보지 않는다.
                let read = |predicate: &tree_sitter::QueryPredicate| match &*predicate.args {
                    [QueryPredicateArg::Capture(capture), QueryPredicateArg::String(kind)] => Ok((*capture, kind.clone())),
                    _ => Err("#has-parent? 는 캡처 하나와 마디 종류 하나를 받는다".to_string()),
                };
                query.general_predicates(pattern).iter().filter(|predicate| &*predicate.operator == "has-parent?").map(read).collect()
            })
            .collect::<Result<_, _>>()?;
        let mut parser = Parser::new();
        parser.set_language(&language).expect("문법 판이 맞지 않음");
        Ok(Rules { parser, query, roles, parents })
    }
}

/// 규칙은 그 문법의 파일을 처음 읽을 때 엮는다. 엮는 시간이 파일 몇 개를 읽는 시간보다 길어서, 읽을 파일이 없는 갱신은 엮지 않는다.
#[derive(Default)]
pub struct Extractor {
    /// 엮어 둔 규칙. 표(`lang::LANGS`)의 문법마다 하나다.
    rules: Vec<(&'static Grammar, Rules)>,
}

fn compile(grammar: &Grammar) -> Rules {
    Rules::new(grammar).unwrap_or_else(|error| panic!("{error}"))
}

impl Extractor {
    /// 이 언어들의 규칙을 한꺼번에 엮는다. 저장소를 처음 읽을 때처럼 여럿을 다 쓸 때 미리 부르면 차례로 엮는 것보다 일찍 끝난다.
    /// 읽을 파일이 있는 언어만 준다. 이미 엮은 규칙은 다시 엮지 않는다.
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
        let read = structure(&mut self.rules[at].1, source, lang.receiver_type, lang.implicit);
        let Structure { symbols, calls, typed, .. } = match lang.imports {
            Imports::Captures => return python_facts(read),
            Imports::Packages => {
                let file = path.file_name().and_then(|file| file.to_str()).unwrap_or_default();
                let aside = lang.build.as_ref().is_some_and(|build| build.excludes(file, source, read.imports.iter().map(|import| import.module.as_str())));
                return package_facts(read, aside);
            }
            Imports::Types => return type_facts(read),
            Imports::ModuleRecord => read,
        };
        let (unreadable, mut imports, exports) = modules(path, source);
        // 통째로 가져온 이름을 거친 호출(`ns.f()`)은 f 를 `ns.f` 라는 이름으로 가져온 것으로 적는다. 그러면 import 연결이 정의까지 따라간다.
        let through: Vec<Import> = calls
            .iter()
            .filter_map(|call| {
                let receiver = call.receiver.as_ref()?;
                let whole = imports.iter().find(|import| import.name == "*" && import.local == *receiver)?;
                Some(Import { spec: whole.spec.clone(), name: call.name.clone(), local: format!("{receiver}.{}", call.name) })
            })
            .collect();
        if !through.is_empty() {
            imports.extend(through);
            imports.sort();
            imports.dedup();
        }
        Facts { unreadable, symbols, calls, typed, imports, exports }
    }
}

/// 구간. 바이트 위치의 [시작, 끝)이다.
type Span = (usize, usize);

/// 서로 겹치지 않거나 완전히 감싸는 구간들에서 "이 구간을 감싼 가장 안쪽 구간"을 찾는다.
struct Nest {
    /// 시작이 빠른 순, 같으면 긴 것 먼저.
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

    /// `inner` 를 감싸면서 `inner` 자신은 아닌 가장 안쪽 구간.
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

/// 정의, 호출, 적힌 타입을 읽고, 호출을 같은 파일의 정의에 잇는다.
/// 이름만으로 부른 호출은 범위 규칙으로 잇고, 대상을 거친 호출은 대상(this, 이름 하나)이 가리키는 정의의 멤버로 잇는다.
/// 대상의 타입이 적혀 있으면 그 이름을 호출에 적어 둔다. 다른 파일의 타입과 조상은 질의할 때 따라간다.
/// `structure` 가 파일 하나에서 읽은 것.
#[derive(Default)]
struct Structure {
    symbols: Vec<Symbol>,
    calls: Vec<Call>,
    typed: Vec<Typed>,
    /// 규칙 파일이 읽은 import 문(Python, Go).
    imports: Vec<Imported>,
    /// 규칙 파일이 읽은 패키지 이름(Go).
    package: Option<String>,
    /// Type names this file uses but does not declare (Java). They are imported, or come from the same package or a star-imported package (`type_facts`).
    unbound: BTreeSet<String>,
    /// 문법 오류가 있었다.
    broken: bool,
}

/// 규칙 파일이 읽은 import 하나.
struct Imported {
    /// 모듈을 적은 글자. 상대 import 면 앞에 점이 붙는다(`..pkg`).
    module: String,
    /// 가져오는 이름. 모듈을 통째로 가져오면(`import a.b`) None, 전부 가져오면(`from a import *`) "*" 다.
    name: Option<String>,
    alias: Option<String>,
    /// 파일의 가장 바깥에서 가져왔다. 그 이름은 모듈의 이름이 되어 다른 파일이 다시 가져갈 수 있다.
    top: bool,
}

fn structure<'a>(rules: &'a mut Rules, source: &'a str, receiver_type: &str, implicit: &[(&str, &str, i64)]) -> Structure {
    struct Definition<'a> {
        name: &'a str,
        kind: &'a str,
        whole: Span,
        name_at: usize,
        lines: (usize, usize),
        above: Option<(Span, Span)>,
        /// 규칙 파일이 적은 주인의 이름.
        held: Option<&'a str>,
        /// Parameter list (`lists`).
        arity: Option<Span>,
    }
    /// 대상의 사슬이 시작하는 곳. 뒤의 수는 그 낱말의 위치다.
    #[derive(Clone, Copy)]
    enum Base<'a> {
        This(usize),
        Super(usize),
        /// 바로 만든 인스턴스의 클래스 이름.
        New(&'a str, usize),
        /// 타입을 적어 바꾼 값(x as T)의 타입 이름.
        Type(&'a str),
        Name(&'a str, usize),
    }
    struct Reference<'a> {
        name: &'a str,
        at: usize,
        line: usize,
        lexical: bool,
        /// 대상을 적은 마디. 무엇인지는 다 읽은 뒤에 사슬을 따라가 정한다.
        receiver: Option<Span>,
        /// Argument list (`lists`) and how to link through the enclosing types.
        arity: Option<Span>,
        seek: Option<Seek>,
    }
    // (부모 마디, 조부모 마디). 부모가 멤버를 담는 마디면 조부모 자리의 정의가 주인이다.
    let above = |node: Node| {
        let parent = node.parent()?;
        Some((span(parent), span(parent.parent()?)))
    };

    let Some(tree) = rules.parser.parse(source, None) else { return Structure { broken: true, ..Structure::default() } };
    let text = source.as_bytes();
    let mut definitions: Vec<Definition> = Vec::new();
    let mut references: Vec<Reference> = Vec::new();
    let mut package: Option<&str> = None;
    let mut scopes: Vec<Span> = Vec::new();
    // 자기 안에서 묶은 이름을 안쪽 범위에 보여 주지 않는 범위.
    let mut own_scopes: HashSet<Span> = HashSet::new();
    // this 를 받는 매개변수의 위치.
    let mut this_names: HashSet<usize> = HashSet::new();
    // 인스턴스에서도 주인 이름에서도 부르는 멤버를 담는 마디.
    let mut shared: HashSet<Span> = HashSet::new();
    // 그런 멤버를 담는 클래스.
    let mut shared_class: HashSet<Span> = HashSet::new();
    // import 문: (문의 구간, 모듈, 가져오는 이름, 붙인 이름, 묶이는 이름의 자리)
    let mut imported: Vec<(Span, &str, Option<&str>, Option<&str>, usize)> = Vec::new();
    // (이름, 이름의 위치, 이 구간을 감싼 범위에 묶인다)
    let mut bindings: Vec<(&str, usize, Span)> = Vec::new();
    // 묶인 이름의 위치 → 그 이름이 보이기 시작하는 자리. 없으면 범위 어디서나 보인다.
    let mut visible_from: HashMap<usize, usize> = HashMap::new();
    let mut this_scopes: HashMap<Span, Option<(Span, Span)>> = HashMap::new();
    // this 의 타입을 따로 적은 자리. 이름 하나로 적었으면 그 이름이다.
    let mut this_typed: HashMap<Span, Option<&str>> = HashMap::new();
    let mut members: HashSet<Span> = HashSet::new();
    // 주인 이름에서 바로 부르는 멤버(static)의 마디와, 그런 멤버만 담는 마디(변수에 담은 객체).
    let mut statics: HashSet<Span> = HashSet::new();
    // 타입이 적힌 변수와 매개변수: 이름의 위치 → 타입 이름
    let mut typed_at: HashMap<usize, &str> = HashMap::new();
    // 타입을 묶는 이름의 위치.
    let mut type_names: HashSet<usize> = HashSet::new();
    // A type parameter's name position → its one bound.
    let mut bounds: HashMap<usize, &str> = HashMap::new();
    // 이름 없이 적은 타입의 값인 이름: 이름의 위치 → 그 타입의 마디
    let mut inline_at: HashMap<usize, Span> = HashMap::new();
    // 클래스 속성: 이름의 위치 → (이름의 마디, 타입 이름). 타입을 읽지 못했으면 "" 이다.
    let mut fields: HashMap<usize, (Node, &str)> = HashMap::new();
    // 담은 값에서 타입을 읽은 속성의 자리.
    let mut guessed: HashSet<usize> = HashSet::new();
    // 배열로 적은 속성: 이름의 위치 → (이름의 마디, 원소의 타입). 배열로 적은 이름: 이름의 위치 → 원소의 타입.
    let mut element_fields: HashMap<usize, (Node, &str)> = HashMap::new();
    // 함수가 돌려준 객체의 속성: (객체의 구간, 속성 이름, 그 이름의 구간, 속성이 곧 정의인가)
    let mut handed_over: Vec<(Span, &str, Span, bool)> = Vec::new();
    // 함수가 돌려준 객체 → 그 안에 펼친 값의 위치
    let mut spread_in: HashMap<Span, Vec<usize>> = HashMap::new();
    // 함수 타입으로 적은 속성: 이름의 위치 → (이름의 마디, 그 함수가 돌려주는 타입)
    let mut call_fields: HashMap<usize, (Node, &str)> = HashMap::new();
    let mut element_at: HashMap<usize, &str> = HashMap::new();
    // 그릇으로 적힌 타입: 적힌 글자 → (원소를 꺼내는 걸음, 원소의 타입). 타입의 이름 자리에 통째로 적힌 그릇의 글자.
    // 그릇의 원소로 적힌 이름 없는 구조체도 같다. 걸음이 필드의 이름이고 필드마다 하나씩 있다.
    let mut inside: HashMap<&str, Vec<(&str, &str)>> = HashMap::new();
    let mut vessels: HashSet<&str> = HashSet::new();
    // 조상을 적은 클래스나 인터페이스: (그 마디의 구간, 조상의 이름)
    let mut bases: Vec<(Span, &str, bool, u32)> = Vec::new();
    // Calls looked up in the ancestors of the enclosing type: name position -> whether to look in the superclass (super.f())
    let mut inherits: HashMap<usize, bool> = HashMap::new();
    let mut qualified: HashMap<usize, &str> = HashMap::new();
    let mut anonymous: HashMap<Span, &str> = HashMap::new();
    // Method -> whether its parameter list has a syntax error. Method -> (parameter position, type piece position, node) list. Positions of varargs parameters.
    let mut param_lists: HashMap<Span, bool> = HashMap::new();
    let mut params_of: HashMap<Span, Vec<(usize, usize, Node)>> = HashMap::new();
    let mut rest_params: HashSet<usize> = HashSet::new();
    // 멤버를 담는 마디 안에서 한 겹 더 감싼 마디.
    let mut through: Vec<Node> = Vec::new();
    // 값을 담은 변수와 속성: 이름의 위치 → (담은 값의 구간, 그 값의 원소를 담았나)
    let mut valued_at: HashMap<usize, (Span, bool)> = HashMap::new();
    // 담은 값의 멤버를 부른 값인 이름 → 그 멤버를 길에 적는 꼴.
    let mut entered_at: HashMap<usize, &'a str> = HashMap::new();
    let roles: &'a [Role] = &rules.roles;
    // 호출 마디 → 그 호출의 이름의 위치. 안의 값과 같은 마디 → 안의 값.
    let mut call_name: HashMap<Span, usize> = HashMap::new();
    let mut same: HashMap<Span, Span> = HashMap::new();
    // 대상의 사슬. 속성이나 원소를 읽는 마디 → (읽히는 쪽, 속성 이름). 원소면 이름이 없다. 사슬의 처음이 되는 마디 → 그 처음.
    let mut hops: HashMap<Span, (Span, Option<&str>)> = HashMap::new();
    let mut starts: HashMap<Span, Base> = HashMap::new();
    // 배열을 그대로 돌려주는 호출 마디 → 그 배열을 적은 마디
    let mut keeps: HashMap<Span, Span> = HashMap::new();
    // 함수 마디: 적힌 반환 타입, 반환 타입을 적었나, 바로 위 마디. 정의 마디가 함수 마디이거나 함수를 담은 마디(변수, 속성)다.
    let mut written_returns: HashMap<Span, &str> = HashMap::new();
    let mut returns_written: HashSet<Span> = HashSet::new();
    let mut function_parent: HashMap<Span, Span> = HashMap::new();
    // 가져온 모듈의 이름이어야 읽는 반환 타입: (반환 타입을 적은 마디, 그 이름의 마디)
    let mut returns_imported: Vec<(Span, Node)> = Vec::new();
    // return 하나: 그 마디 → (new 로 만든 타입, 돌려주는 이름과 그 위치, 돌려주는 호출의 구간)
    let mut returned: HashMap<Span, (Option<&str>, Option<(&str, usize)>, Option<Span>)> = HashMap::new();
    // 호출 마디 → 첫 인자(new 로 만든 타입, 이름과 그 위치). 첫 인자와 같은 타입을 돌려주는 함수 마디.
    let mut call_arg: HashMap<Span, (Option<&str>, Option<(&str, usize)>)> = HashMap::new();
    let mut passing: HashSet<Span> = HashSet::new();
    // 함수 타입으로 정해지는 매개변수: 이름의 위치 → (함수 타입의 이름, 자리). 함수 타입 별칭의 매개변수: (별칭 마디, 자리, 타입).
    let mut contextual: HashMap<usize, (&str, usize)> = HashMap::new();
    let mut alias_params: Vec<(Span, usize, &str)> = Vec::new();
    // 나눠 담은 이름의 위치 → (속성 이름, 나눈 값). 나눈 값은 적힌 타입이거나 값을 적은 마디다.
    #[derive(Clone, Copy)]
    enum From<'a> {
        Type(&'a str),
        Value(Span),
    }
    let mut split_at: HashMap<usize, (&str, From)> = HashMap::new();
    // 매개변수의 자리. 이름이면 그것을 담은 매개변수 마디에서 센다. 주석은 세지 않는다.
    let position = |node: Node| {
        let param = node.parent().filter(|parent| parent.kind().ends_with("_parameter")).unwrap_or(node);
        let mut walker = param.walk();
        param.parent().map_or(0, |list| list.named_children(&mut walker).filter(|n| n.kind() != "comment").take_while(|n| n.id() != param.id()).count())
    };
    // 타입 매개변수의 이름 → 그것을 적은 마디들
    let mut generics: HashMap<&str, Vec<Span>> = HashMap::new();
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
        let (mut keep, mut keep_of) = (None, None);
        let mut written: Option<&str> = None;
        let (mut typed, mut field, mut extends, mut ordered, mut fixed) = (None, None, None, false, 0);
        let (mut valued, mut value, mut returns, mut ret, mut gives, mut gives_call) = (None, None, None, None, None, None);
        let (mut chain_call, mut chain_name, mut chain_same, mut chain_of, mut generic, mut generic_scope) = (None, None, None, None, None, None);
        let (mut arg, mut arg_new, mut arg_name) = (None, None, None);
        let (mut context, mut context_param, mut parameters, mut parameter) = (None, None, None, None);
        let (mut split, mut split_key, mut split_from, mut this_typed_at) = (None, None, None, None);
        let (mut element, mut element_typed, mut field_call) = (None, None, None);
        let (mut wraps, mut part): (Option<(Node, &str)>, Option<&str>) = (None, None);
        let (mut handed, mut handed_own, mut handed_in, mut handed_spread) = (None, None, None, None);
        let (mut import_module, mut import_name, mut import_alias) = (None, None, None);
        let mut member_of: Option<&str> = None;
        let (mut narrowed, mut narrowed_at, mut inline) = (None, None, None);
        let mut module_name: Option<Node> = None;
        let (mut arity, mut seek) = (None, None);
        let (mut bounded, mut bound): (Option<Node>, Option<&str>) = (None, None);
        let (bound_before, mut after) = (bindings.len(), None);
        let (mut argument_typed, mut argument_written, mut declared, mut declared_type, mut bound_of, mut first_bound) = (None, None, None, None, None, None);
        for capture in found.captures() {
            let node = capture.node;
            match &roles[capture.index as usize] {
                Role::Name => name = Some(node),
                Role::Definition(kind) => definition = Some((node, kind)),
                Role::Call => call = Some(node),
                Role::Scope => scopes.push(span(node)),
                Role::ScopeOwn => drop((scopes.push(span(node)), own_scopes.insert(span(node)))),
                Role::LocalDefinition => bindings.push((node.utf8_text(text).unwrap_or(""), node.start_byte(), span(node))),
                Role::Declaration => {
                    let around = node.parent().map_or(span(node), span);
                    bindings.push((node.utf8_text(text).unwrap_or(""), node.start_byte(), around));
                }
                Role::LocalAfter => after = Some(node.end_byte()),
                Role::Receiver => receiver = Some(span(node)),
                Role::Hop => hop = Some(span(node)),
                Role::HopOf => hop_of = Some(span(node)),
                Role::HopKey => hop_key = node.utf8_text(text).ok(),
                Role::BaseThis => base = Some((span(node), Base::This(node.start_byte()))),
                Role::BaseSuper => base = Some((span(node), Base::Super(node.start_byte()))),
                Role::BaseName => base = Some((span(node), Base::Name(node.utf8_text(text).unwrap_or(""), node.start_byte()))),
                Role::BaseNew => base = Some((span(node), Base::New(node.utf8_text(text).unwrap_or(""), node.start_byte()))),
                Role::BaseType => base = Some((span(node), Base::Type(node.utf8_text(text).unwrap_or("")))),
                Role::BaseAt => base_at = Some(span(node)),
                Role::BaseField => drop(fielded.insert(node.start_byte())),
                Role::BaseNotField => drop(unfielded.insert(node.start_byte())),
                Role::LexicalApart => drop(apart.insert(node.start_byte())),
                Role::Keep => keep = Some(span(node)),
                Role::KeepOf => keep_of = Some(span(node)),
                Role::Valued => valued = Some((node, false)),
                Role::ValuedElement => valued = Some((node, true)),
                Role::ValuedVia(member) => {
                    valued = Some((node, false));
                    entered_at.insert(node.start_byte(), member.as_str());
                }
                Role::Value => value = Some(node),
                Role::Returns => returns = Some(node),
                Role::ReturnsImported => module_name = Some(node),
                Role::ReturnsWritten => drop(returns_written.insert(span(node))),
                Role::ReturnsScope => drop(node.parent().map(|parent| function_parent.insert(span(node), span(parent)))),
                Role::Return => ret = Some(node),
                Role::Returned => gives = Some(node),
                Role::ReturnedCall => gives_call = Some(node),
                Role::Handed => handed = Some(node),
                Role::HandedOwn => handed_own = Some(node),
                Role::HandedIn => handed_in = Some(node),
                Role::HandedSpread => handed_spread = Some(node),
                Role::ChainCall => chain_call = Some(node),
                Role::ChainName => chain_name = Some(node),
                Role::ChainSame => chain_same = Some(node),
                Role::ChainOf => chain_of = Some(node),
                Role::Arg => arg = Some(node),
                Role::ArgNew => arg_new = node.utf8_text(text).ok(),
                Role::ArgName => arg_name = Some(node),
                Role::Passes => drop(passing.insert(span(node))),
                Role::Context => context = node.utf8_text(text).ok(),
                Role::ContextParam => context_param = Some(node),
                Role::Parameters => parameters = Some(node),
                Role::Split => split = Some(node),
                Role::SplitKey => split_key = node.utf8_text(text).ok(),
                Role::SplitFrom => split_from = Some(node),
                Role::Parameter => parameter = Some(node),
                Role::Generic => generic = node.utf8_text(text).ok(),
                Role::GenericScope => generic_scope = Some(node),
                Role::Bounded => bounded = Some(node),
                Role::Bound => bound = node.utf8_text(text).ok(),
                Role::Type => written = node.utf8_text(text).ok(),
                Role::TypeHeld => {
                    written = node.utf8_text(text).ok();
                    vessels.extend(written);
                }
                Role::TypeOf(step) => wraps = Some((node, *step)),
                Role::TypeKey => part = node.utf8_text(text).ok(),
                Role::HopBy(key) => (hop, hop_key) = (Some(span(node)), Some(*key)),
                Role::Typed => typed = Some(node),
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
        if let Some(module) = import_module {
            // 문은 모듈을 적은 마디에서 올라가다 만나는 첫 문이다. 이름을 붙인 import(a.b as m)는 한 겹 더 안에 있다.
            let statement = std::iter::successors(module.parent(), |node| node.parent()).find(|node| node.kind().ends_with("_statement")).unwrap_or(module);
            let at = import_alias.or(import_name).map_or(module.start_byte(), |(_, at)| at);
            imported.push((span(statement), module.utf8_text(text).unwrap_or(""), import_name.map(|(name, _)| name), import_alias.map(|(name, _)| name), at));
        }
        if let (Some(inside), Some(node)) = (handed_in, handed.or(handed_own)) {
            if let Ok(key) = node.utf8_text(text) {
                handed_over.push((span(inside), key, span(node), handed_own.is_some()));
            }
        }
        if let (Some(inside), Some(node)) = (handed_in, handed_spread) {
            spread_in.entry(span(inside)).or_default().push(node.start_byte());
        }
        if let (Some(node), Some(of)) = (field_call, written) {
            call_fields.insert(node.start_byte(), (node, of));
        }
        if let (Some(node), Some(of)) = (element, written) {
            element_fields.insert(node.start_byte(), (node, of));
        }
        if let (Some(node), Some(of)) = (element_typed, written) {
            element_at.insert(node.start_byte(), of);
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
            typed.map(|node| typed_at.insert(node.start_byte(), of));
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
                split_at.insert(node.start_byte(), (property, from));
            }
        }
        if let (Some(of), Some(node)) = (context, context_param) {
            contextual.insert(node.start_byte(), (of, position(node)));
        }
        if let (Some(alias), Some(node), Some(of)) = (parameters, parameter, written) {
            alias_params.push((span(alias), position(node), of));
        }
        if let Some(node) = arg {
            let known = call_arg.entry(span(node)).or_insert((None, None));
            known.0 = known.0.or(arg_new);
            known.1 = known.1.or(arg_name.and_then(|name| Some((name.utf8_text(text).ok()?, name.start_byte()))));
        }
        if let (Some(name), Some(scope)) = (generic, generic_scope) {
            generics.entry(name).or_default().push(span(scope));
        }
        if let (Some(name), Some(of)) = (bounded, bound) {
            bounds.insert(name.start_byte(), of);
        }
        returns_imported.extend(returns.map(span).zip(module_name));
        if let (Some(node), Some(of)) = (returns, written) {
            written_returns.insert(span(node), of);
            node.parent().map(|parent| function_parent.insert(span(node), span(parent)));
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
        }
        if let (Some(node), Some(of)) = (keep, keep_of) {
            keeps.insert(node, of);
        }
        let Some(name) = name else { continue };
        let Ok(written) = name.utf8_text(text) else { continue };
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
            // 이름이 호출 바로 아래의 낱말 하나면 이름만으로 부른 호출이다.
            let lexical = name.child_count() == 0 && name.parent().is_some_and(|parent| parent.id() == node.id());
            // `new a.B()` 는 끝 이름만 남긴다. 그 밖의 식은 이름이 아니다.
            let last = written.rsplit('.').next().unwrap_or("");
            if !last.is_empty() && last.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
                references.push(Reference { name: last, at: name.start_byte(), line: name.start_position().row + 1, lexical, receiver, arity, seek });
            }
        }
    }
    // 멤버를 담는 마디 안에서 한 겹 더 감싼 마디 아래의 정의는 바깥 마디의 멤버다. 위쪽을 바깥 마디와 그 부모로 바꿔 둔다.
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
    // 규칙 둘이 같은 자리에 걸리면 하나만 남긴다. 함수를 담은 변수는 함수로, 주인을 적은 정의는 적은 쪽으로, 대상을 읽은 호출은 읽은 쪽으로 남긴다.
    definitions.sort_by_key(|d| (d.whole.0, std::cmp::Reverse(d.whole.1), d.name_at, d.kind == "variable", d.held.is_none()));
    definitions.dedup_by_key(|d| (d.whole, d.name_at));
    references.sort_by_key(|r| (r.at, !r.lexical, r.receiver.is_none()));
    // 이름만으로 부른 호출: 이름이 있는 곳 → 이름
    let lexical_at: HashMap<usize, &str> = references.iter().filter(|r| r.lexical).map(|r| (r.at, r.name)).collect();
    references.dedup_by_key(|r| r.at);

    // 이름이 어느 범위에 묶이는지. 범위 번호 None 은 파일의 가장 바깥이다.
    let scopes = Nest::new(scopes);
    // 함수 안에서 가져온 이름은 그 함수 안에서만 보인다. 그런데 가져온 이름은 파일 하나에 한 벌로 적는다.
    // 같은 이름으로 가져온 것이 범위마다 다르면 함수 안의 것은 적지 않는다. 그 이름을 그 함수 안에서 부른 호출은 무엇인지 모르는 이름을 부른 것이 된다.
    // 한 범위에서 같은 이름으로 둘을 가져온 것(try 에서 하나, except 에서 다른 하나)은 다른 범위가 그와 같게 가져왔으면 둘 다 적는다.
    let binds = |module: &'a str, name: Option<&'a str>, alias: Option<&'a str>| alias.or(name).unwrap_or_else(|| module.split('.').next().unwrap_or(module));
    let mut brought: HashMap<&str, HashMap<Option<usize>, BTreeSet<(&str, Option<&str>)>>> = HashMap::new();
    for &(statement, module, name, alias, _) in &imported {
        let local = binds(module, name, alias);
        brought.entry(local).or_default().entry(scopes.around(statement)).or_default().insert(if name.is_none() && alias.is_none() { (local, None) } else { (module, name) });
    }
    let differs = |local: &str| brought[local].values().any(|there| Some(there) != brought[local].values().next());
    // 함수 안에서 가져와 파일의 것으로 적은 이름의 자리. 이 이름은 이 파일에서 묶이지 않은 이름처럼 import 를 따라간다.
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
    // (범위, 이름) → (보이기 시작하는 자리, 묶인 이름의 위치). 한 범위에서 같은 이름을 여러 번 묶었으면 가장 먼저 보이는 것, 그것도 같으면 먼저 읽은 것이다.
    let mut bound: HashMap<(Option<usize>, &str), (usize, usize)> = HashMap::new();
    let mut scope_of: HashMap<usize, Option<usize>> = HashMap::new();
    for (name, name_at, around) in bindings {
        let scope = scopes.around(around);
        let from = visible_from.get(&name_at).copied().unwrap_or(0);
        let known = bound.entry((scope, name)).or_insert((from, name_at));
        if from < known.0 {
            *known = (from, name_at);
        }
        scope_of.insert(name_at, scope);
    }

    let nest = Nest::new(definitions.iter().map(|d| d.whole).collect());
    // 정의 구간이 같은 것이 둘이면(이름 위치만 다름) 앞의 것으로 본다.
    let first_at: HashMap<Span, usize> = definitions.iter().enumerate().rev().map(|(index, d)| (d.whole, index)).collect();
    let owner = |inner: Span| nest.around(inner).map(|index| first_at[&nest.spans[index]]);
    let symbol_at: HashMap<usize, usize> = definitions.iter().enumerate().map(|(index, d)| (d.name_at, index)).collect();
    // 이름 없이 적은 타입의 멤버: (그 타입의 마디, 이름) → 정의. 그런 타입의 값인 이름이 있는 파일에서만 만든다.
    let inline_member: HashMap<(Span, &str), usize> = definitions.iter().enumerate().filter(|_| !inline_at.is_empty()).filter_map(|(index, d)| Some(((d.above?.0, d.name), index))).collect();
    // 멤버의 주인. 멤버를 담는 마디(클래스 몸통, 객체) 바로 아래에 있고 그 마디가 정의의 몸통이나 값일 때다.
    // 돌려주는 것은 (주인, 주인 이름에서 바로 부르는 멤버인가)다.
    let held_by = |whole: Span, above: Option<(Span, Span)>| {
        let (body, holder) = above.filter(|(body, _)| members.contains(body))?;
        Some((*first_at.get(&holder)?, statics.contains(&whole) || statics.contains(&body)))
    };
    // 인스턴스에서도 주인 이름에서도 부르는 멤버인가.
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
    // this 가 가리키는 것. this 를 정한 자리가 멤버일 때 그 주인이다. 메서드 안이면 그 클래스의 인스턴스, static 메서드 안이면 클래스다.
    for &scope in this_typed.keys() {
        this_scopes.insert(scope, None);
    }
    let this_nest = Nest::new(this_scopes.keys().copied().collect());
    let this_holder = |at: usize| {
        let scope = this_nest.spans[this_nest.around((at, at + 1))?];
        held_by(scope, this_scopes[&scope])
    };
    // this 의 타입을 적은 자리 안의 this 면 그 타입.
    let this_written = |at: usize| this_typed.get(&this_nest.spans[this_nest.around((at, at + 1))?]).copied().flatten();
    // this 를 받는 매개변수는 그 클래스의 인스턴스다. 그 이름을 돌려주는 메서드(return self)의 반환 타입을 여기서 읽는다.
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
                // 규칙 파일이 주인을 적은 정의는 주인의 몸통 밖에 있어도 멤버다.
                None if d.held.is_some() => Some(Binding::Member),
                None => scope_of.get(&d.name_at).map(|scope| if scope.is_none() { Binding::Module } else { Binding::Local }),
            },
            line: d.lines.0,
            end_line: d.lines.1,
            returns: None,
            passes: false,
            arity,
            accepts: None,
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

    // 안쪽 범위부터 바깥으로 나가며 이름이 묶인 곳을 찾는다. 돌려주는 것은 묶인 이름의 위치다. 아직 보이지 않는 이름은 건너뛰고 더 바깥을 본다.
    let bound_at = |name: &str, here: Span| {
        let mut scope = scopes.around(here);
        // 자기 이름을 안쪽에 보여 주지 않는 범위는 바로 그 범위에서 찾을 때만 본다.
        let mut inner = true;
        loop {
            if inner || !scope.is_some_and(|scope| own_scopes.contains(&scopes.spans[scope])) {
                if let Some(&(_, name_at)) = bound.get(&(scope, name)).filter(|&&(from, _)| from <= here.0) {
                    break Some(name_at).filter(|at| !carried.contains(at));
                }
            }
            scope = scopes.parent[scope?];
            inner = false;
        }
    };
    // func f[T I](x T) 의 T 는 패키지의 T 가 아니다. 타입 이름이 그 자리에서 안쪽 범위의 타입 이름에 묶였으면 그 타입을 읽지 않는다.
    // 타입을 묶는 이름을 규칙 파일이 적지 않은 언어에서는 하는 일이 없다.
    // 그릇으로 적힌 타입은 원소를 따라가 닿는 이름으로 가린다. 원소를 읽지 못한 그릇은 읽지 않는다(`[]byte`, `[]func()`).
    // 이름 없는 구조체는 필드마다 따라간다. 읽지 못한 필드는 그 필드만 못 읽는 것이라 구조체를 가리지 않는다.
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
        // 속성에 적은 타입도 같다. 줄은 남기고 타입만 지운다. 줄이 있어야 걸음이 그 이름에서 멈춘다.
        fields.values_mut().filter(|(node, of)| shadowed(of, node.start_byte())).for_each(|field| field.1 = "");
        // 함수 타입으로 적은 속성이 돌려주는 타입도 같다. 그 줄은 돌려주는 타입만 적은 것이라 줄째 뺀다.
        call_fields.retain(|_, (node, of)| !shadowed(of, node.start_byte()));
        // 조상의 이름은 그 타입의 몸통 끝에서 묶인 곳을 본다. 타입 선언에 적은 타입 매개변수가 거기서 보인다.
        bases.retain(|&(class, of, ..)| !shadowed(of, class.1 - 1));
        // 바로 만든 값과 타입을 적어 바꾼 값의 타입 이름도 같다(T{}.m(), x.(T).m()). 그 식의 끝에서 묶인 곳을 본다.
        starts.retain(|&(_, end), start| !matches!(*start, Base::New(of, _) | Base::Type(of) if shadowed(of, end - 1)));
    }
    // this 를 받는 매개변수로 시작하는 사슬은 this 로 시작하는 사슬이다. this 의 자리는 그 매개변수의 자리다.
    let as_this = |start: Option<Base<'a>>| match start {
        Some(Base::Name(name, at)) => match bound_at(name, (at, at + name.len())) {
            Some(name_at) if this_names.contains(&name_at) => Some(Base::This(name_at)),
            _ => start,
        },
        _ => start,
    };
    // 함수가 돌려주는 타입. 적힌 반환 타입이 먼저다. 적지 않았으면 몸통의 return 이 하나일 때 그 값의 타입이다.
    // return 은 그것을 감싼 가장 안쪽 함수의 것이다. 타입 매개변수를 돌려주는 함수는 부른 곳마다 타입이 다르므로 뺀다.
    let functions = Nest::new(function_parent.keys().copied().collect());
    let mut counted: HashMap<Span, (usize, Option<&str>, Option<Span>)> = HashMap::new();
    for (&at, &(made, name, call)) in &returned {
        let Some(index) = functions.around(at) else { continue };
        let of = made.or_else(|| {
            let (name, at) = name?;
            typed_at.get(&bound_at(name, (at, at + name.len()))?).copied()
        });
        let known = counted.entry(functions.spans[index]).or_insert((0, None, None));
        *known = (known.0 + 1, of, call);
    }
    let mut gives = written_returns;
    for (function, name) in returns_imported {
        let word = name.utf8_text(text).unwrap_or("");
        let brought = imports.iter().any(|import| import.module == word && import.name.is_none() && import.alias.as_deref().is_none_or(|alias| alias == word));
        if !brought || bound_at(word, span(name)).is_some() {
            gives.remove(&function);
        }
    }
    // 몸통이 다른 호출의 값 하나를 돌려주는 함수 → 그 호출의 구간. 호출이 정해진 뒤에 반환 타입을 옮긴다.
    let mut passes: Vec<(Span, Span)> = Vec::new();
    for (function, (count, of, call)) in counted {
        if count != 1 || returns_written.contains(&function) {
            continue;
        }
        match (of, call) {
            (Some(of), _) => drop(gives.entry(function).or_insert(of)),
            (None, Some(call)) => passes.push((function, call)),
            _ => {}
        }
    }
    gives.retain(|function, of| !generics.get(of).is_some_and(|scopes| scopes.iter().any(|&(start, end)| start <= function.0 && function.1 <= end)));
    // 타입을 묶는 이름을 적는 언어에서는 반환 타입도 같은 규칙으로 가린다. func f[T any]() T 의 T 는 부른 곳마다 다른 타입이다.
    if !type_names.is_empty() || !vessels.is_empty() {
        gives.retain(|function, of| !shadowed(of, function.0));
    }
    // 정의 마디는 함수 마디이거나, 함수를 값으로 담은 마디(변수, 속성)다.
    let by_parent: HashMap<Span, &str> = gives.iter().filter_map(|(function, of)| Some((*function_parent.get(function)?, *of))).collect();
    // this 를 돌려주는 것은 인스턴스 멤버일 때 그 클래스다. static 멤버의 this 는 클래스 자체라 인스턴스의 멤버로 이으면 틀린다.
    // 함수가 아닌 값을 담은 변수를 부르면 그 변수에 적힌 타입을 거친다. 함수 타입 별칭이면 그 별칭이 돌려주는 타입으로 간다(rules 의 @extends).
    let returns: Vec<Option<String>> = definitions
        .iter()
        .zip(&symbols)
        .map(|(d, symbol)| match gives.get(&d.whole).or_else(|| by_parent.get(&d.whole)).or_else(|| typed_at.get(&d.name_at).filter(|_| d.kind == "variable")).copied() {
            Some(of) if of == receiver_type => symbol.container.clone().filter(|_| symbol.binding == Some(Binding::Member)),
            of => of.map(str::to_string),
        })
        .collect();
    // 오버로드가 서로 다른 타입을 돌려주면 어느 것인지는 인자가 정한다. 따라가지 않는다.
    // 이름 하나로 읽지 못한 반환 타입(`T[]`)을 적은 오버로드는 견주지 않는다. `T | null` 은 규칙이 T 로 읽는다.
    let mut kinds: HashMap<(Option<&str>, &str, Option<Binding>), (usize, HashSet<&str>)> = HashMap::new();
    for (symbol, of) in symbols.iter().zip(&returns) {
        let known = kinds.entry((symbol.container.as_deref(), &symbol.name, symbol.binding)).or_default();
        known.0 += 1;
        known.1.extend(of.as_deref());
    }
    let shape: Vec<(bool, bool)> = symbols
        .iter()
        .map(|symbol| {
            let (count, of) = &kinds[&(symbol.container.as_deref(), symbol.name.as_str(), symbol.binding)];
            (of.len() == 1, *count > 1)
        })
        .collect();
    // A method with written parameter types (Java) keeps its own: the query picks one overload by argument count and follows only that one's type (`through_type` in query.rs).
    for ((symbol, of), &(single, _)) in symbols.iter_mut().zip(returns).zip(&shape) {
        symbol.returns = of.filter(|_| single || symbol.params.is_some());
    }
    // 첫 인자의 타입을 돌려주는 함수. 오버로드면 어느 것을 부르는지 모르므로 뺀다.
    let passing_parent: HashSet<Span> = passing.iter().filter_map(|function| function_parent.get(function).copied()).collect();
    for ((symbol, d), &(_, overloaded)) in symbols.iter_mut().zip(&definitions).zip(&shape) {
        symbol.passes = !overloaded && (passing.contains(&d.whole) || passing_parent.contains(&d.whole));
    }

    // 적힌 타입을 주인의 이름으로 적는다. 속성의 주인은 속성 마디에서 올라가다 처음 만나는 멤버 마디의 주인이다.
    // static 속성은 인스턴스의 속성이 아니므로 뺀다.
    let mut base_of: HashMap<usize, &str> = HashMap::new();
    let mut typed: Vec<Typed> = Vec::new();
    let mut write = |holder: &str, name: &str, of: &str, rank: u32| typed.push(Typed { holder: holder.to_string(), name: name.to_string(), of: of.to_string(), rank });
    // 함수가 돌려준 객체의 속성: (함수의 정의, 속성 이름) → (그 속성에 담은 이름이 묶인 곳, 객체에 적은 그 이름의 위치).
    // return 마다 다른 것을 담았으면 고르지 않는다. 반환 타입을 적은 함수는 뺀다. 돌려준 값의 멤버는 그 타입의 멤버다.
    let mut hands: HashMap<(usize, &str), Option<(usize, usize)>> = HashMap::new();
    for &(inside, key, at, own) in &handed_over {
        let function = functions.around(inside).map(|index| functions.spans[index]).filter(|function| !returns_written.contains(function));
        let made = function.and_then(|function| first_at.get(&function).or_else(|| first_at.get(function_parent.get(&function)?)));
        let Some(&made) = made else { continue };
        // 값을 따로 적은 속성은 그 값이 함수여서 속성이 곧 정의일 때만 읽는다. 무엇을 담았는지 모르는 속성은 고르지 않는 쪽으로 적는다.
        // 뒤에 펼친 값이 있으면 그 값이 이 속성을 덮어쓸 수 있다.
        let covered = spread_in.get(&inside).is_some_and(|spreads| spreads.iter().any(|&spread| spread > at.0));
        match if own { Some(at.0).filter(|at| symbol_at.contains_key(at)) } else { bound_at(key, at) }.filter(|_| !covered) {
            Some(name_at) => drop(hands.entry((made, key)).and_modify(|known| *known = known.filter(|&(known, _)| known == name_at)).or_insert(Some((name_at, at.0)))),
            None => drop(hands.insert((made, key), None)),
        }
    }
    let mut ranks: HashMap<usize, u32> = HashMap::new();
    // In languages that name the superclass separately (Java), super is the superclass. It never goes to an interface.
    let classed = roles.contains(&Role::ExtendsClass);
    // Types that name ancestors.
    let mut based: HashSet<usize> = HashSet::new();
    for (class, of, ordered, fixed) in bases {
        if let Some(&holder) = first_at.get(&class) {
            based.insert(holder);
            if !classed || fixed == SUPERCLASS {
                base_of.entry(holder).or_insert(of);
            }
            let rank = ranks.entry(holder).or_default();
            *rank += u32::from(ordered);
            write(definitions[holder].name, "", of, if fixed != 0 { fixed } else { *rank });
        }
    }
    for (alias, at, of) in alias_params {
        if let Some(&holder) = first_at.get(&alias) {
            write(definitions[holder].name, &at.to_string(), of, 0);
        }
    }
    // 파일 맨 바깥의 변수에 적힌 타입.
    for d in definitions.iter().filter(|d| scope_of.get(&d.name_at) == Some(&None)) {
        if let Some(of) = typed_at.get(&d.name_at) {
            write("", d.name, of, 0);
        }
    }
    // 타입을 읽지 못한 속성: (주인, 이름) → 이름의 위치. 같은 클래스 안의 this.x.f() 가 x 에 담은 값을 찾는다.
    // 타입을 읽은 속성은 적힌 타입을 따른다. 같은 이름이 둘이면 앞의 것이 정한다.
    let mut field_at: HashMap<(usize, &str), Option<usize>> = HashMap::new();
    // 소스 순서로 본다. 같은 클래스에 같은 이름의 속성이 둘이면 앞의 것을 쓴다. 해시 표의 순서를 따르면 색인할 때마다 답이 달라진다.
    // 속성 자체는 이름 그대로, 배열의 원소는 이름 뒤에 [], 함수 타입 속성을 부른 값은 이름 뒤에 () 를 붙여 적는다.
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
            if members.contains(&span(parent)) {
                break parent.parent().and_then(|holder| first_at.get(&span(holder))).filter(|_| !statics.contains(&span(at)));
            }
            at = parent;
        }
    };
    // 타입을 적은 속성. 담은 값에서 읽은 타입은 이런 속성에는 쓰지 않는다.
    let declared: HashSet<(usize, &str)> = found
        .iter()
        .filter(|(node, of, part)| part.is_empty() && !of.is_empty() && !guessed.contains(&node.start_byte()))
        .filter_map(|&(node, ..)| Some((*held(node)?, node.utf8_text(text).ok()?)))
        .collect();
    for (node, of, part) in found {
        match (held(node), node.utf8_text(text), part) {
            (Some(&holder), Ok(name), "") if guessed.contains(&node.start_byte()) && declared.contains(&(holder, name)) => {}
            (Some(&holder), Ok(name), "") => {
                write(definitions[holder].name, name, of, 0);
                field_at.entry((holder, name)).or_insert(of.is_empty().then_some(node.start_byte()));
            }
            (Some(&holder), Ok(name), part) => write(definitions[holder].name, &format!("{name}{part}"), of, 0),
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

    // this 가 인스턴스일 때 그 클래스의 이름.
    let instance = |at: usize| this_holder(at).filter(|&(_, direct)| !direct).map(|(holder, _)| holder);
    // 값을 적은 마디에서 그 값을 낸 호출의 이름의 위치로 간다. await 와 괄호는 건너뛴다.
    let source = |mut at: Span| loop {
        if let Some(&name) = call_name.get(&at) {
            break Some(name);
        }
        at = *same.get(&at)?;
    };
    // 값을 적은 마디에서 사슬의 처음까지 내려간다: (처음, 처음이 함수가 돌려준 값이면 그 값을 낸 호출의 이름의 위치, 거친 속성).
    // 거친 속성은 처음에서 가까운 것부터 적고, 원소는 None 이다. await, 괄호, ! 는 건너뛴다.
    // `element` 는 이 값의 원소를 읽는 자리인가다. 그때는 배열을 그대로 돌려주는 호출(xs.slice())도 건너뛴다.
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
                // 규칙이 부르는 걸음을 적은 호출에서 부른 이름이 정의가 아니면(매개변수, 변수) 그 이름에서 부르는 걸음을 거친 값이다.
                // 그런 호출은 남지 않아서 값을 낸 호출로는 따라갈 수 없다. 정의를 부른 호출은 그 정의의 반환 타입을 따른다.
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
    // 이름이 값을 담았으면 그 값의 사슬로 바꿔 읽는다. const x = a.b 의 x 는 a.b 이고, const { b } = a 의 b 도 a.b 다.
    // for (const x of xs) 의 x 는 xs 의 원소다. 같은 클래스에 적은 속성이 값을 담았을 때(this.x 의 x)도 같다. 조상의 속성은 질의할 때 찾는다.
    // 값이 사슬이 아니면(계산한 값, 객체, 함수) 처음이 없어 읽지 못한 것으로 끝난다.
    // ponytail: 여덟 번까지만 따라간다. 서로를 담은 이름(let a = b, b = a)에서 멈추려는 것이다. 그보다 긴 사슬은 읽지 않는다.
    // `called` 는 이 사슬을 거쳐 부른 이름이다. 호출의 대상이 아닌 사슬을 읽을 때는 없다.
    let settle = |mut start: Option<Base<'a>>, mut held: Option<usize>, mut steps: Vec<Option<&'a str>>, called: Option<&str>| {
        for _ in 0..8 {
            start = as_this(start);
            // 같은 파일의 함수가 돌려준 객체의 속성이면 그 객체에 담은 이름으로 바꿔 읽는다. const { a } = make() 의 a 는 make 가 return { a } 로 담은 a 다.
            if let (None, Some(call), Some(&Some(property))) = (start, held, steps.first()) {
                let made = lexical_at.get(&call).and_then(|name| bound_at(name, (call, call + name.len())));
                // 속성이 곧 정의인 것(k() {}, k: () => {})은 그 자리가 이름이 아니다. 이름만 적어 채운 속성만 바꿔 읽는다.
                let Some(&Some((_, word))) = made.and_then(|name_at| hands.get(&(*symbol_at.get(&name_at)?, property))).filter(|found| found.is_some_and(|(name_at, word)| name_at != word)) else { break };
                (start, held) = (Some(Base::Name(property, word)), None);
                steps.remove(0);
                continue;
            }
            let (value, key, element, skip) = match start {
                Some(Base::Name(name, at)) => {
                    let Some(name_at) = bound_at(name, (at, at + name.len())) else { break };
                    // 타입을 적은 이름, 배열로 적은 이름의 원소, 그 이름에서 바로 부르는 멤버는 더 따라가지 않는다.
                    let settled = typed_at.contains_key(&name_at)
                        || contextual.contains_key(&name_at)
                        || (steps.first() == Some(&None) && element_at.contains_key(&name_at))
                        || (steps.is_empty() && symbol_at.get(&name_at).is_some_and(|&holder| called.is_some_and(|called| member.contains_key(&(holder, true, called)))));
                    match (settled, valued_at.get(&name_at), split_at.get(&name_at)) {
                        (false, Some(&(value, element)), _) => (value, entered_at.get(&name_at).copied(), element, 0),
                        (false, None, Some(&(property, From::Value(value)))) => (value, Some(property), false, 0),
                        _ => break,
                    }
                }
                Some(Base::This(at)) => {
                    let Some(&Some(property)) = steps.first() else { break };
                    let Some(&(value, element)) = instance(at).and_then(|holder| valued_at.get(&(*field_at.get(&(holder, property))?)?)) else { break };
                    (value, None, element, 1)
                }
                _ => break,
            };
            let (inner_start, inner_held, mut inner) = chain(Some(value), element || (key.is_none() && steps.get(skip) == Some(&None)));
            inner.extend(element.then_some(None));
            inner.extend(key.map(Some));
            inner.extend_from_slice(&steps[skip..]);
            (start, held, steps) = (inner_start, inner_held, inner);
        }
        (as_this(start), held, steps)
    };
    // 다른 파일에서도 따라가게, 함수가 돌려준 객체의 속성에 담은 이름의 타입을 알면 함수 이름을 주인으로 적고 그 함수가 자기 이름의 타입을 돌려준다고 적는다.
    // 주인 이름은 타입 이름과 같은 자리에서 찾는다. 그 파일에 같은 이름의 정의가 또 있으면(인터페이스, 오버로드, 다른 함수 안의 함수) 주인을 가릴 수 없어 적지 않는다.
    // 메서드는 세지 않고 적지도 않는다. 클래스마다 같은 이름이 있고, 주인이 그 클래스다.
    let mut same_name: HashMap<&str, usize> = HashMap::new();
    for d in definitions.iter().filter(|d| held_by(d.whole, d.above).is_none()) {
        *same_name.entry(d.name).or_default() += 1;
    }
    let mut named: HashSet<usize> = HashSet::new();
    for (&(made, key), found) in &hands {
        let (d, Some((name_at, word))) = (&definitions[made], *found) else { continue };
        // 속성이 곧 정의인 것은 타입을 따라갈 이름이 아니다.
        if name_at == word || held_by(d.whole, d.above).is_some() || same_name.get(d.name) != Some(&1) || symbols[made].returns.is_some() {
            continue;
        }
        let of = match settle(Some(Base::Name(key, word)), None, Vec::new(), None) {
            (Some(Base::New(name, at)), None, steps) if steps.is_empty() => Some(name).filter(|_| bound_at(name, (at, at + name.len())).is_none_or(|name_at| symbol_at.contains_key(&name_at))),
            (Some(Base::Name(name, at)), None, steps) if steps.is_empty() => bound_at(name, (at, at + name.len())).and_then(|name_at| typed_at.get(&name_at).copied()),
            (Some(Base::Type(name)), None, steps) if steps.is_empty() => Some(name),
            _ => None,
        };
        if let Some(of) = of {
            typed.push(Typed { holder: d.name.to_string(), name: key.to_string(), of: of.to_string(), rank: 0 });
            named.insert(made);
        }
    }
    for made in named {
        symbols[made].returns = Some(definitions[made].name.to_string());
    }
    typed.sort();
    typed.dedup();
    // 이름의 위치 → 그 호출의 자리 번호. 값을 낸 호출은 그 값을 쓰는 호출보다 뒤에 있을 수 있다(먼저 적은 함수 안에서 쓸 때). 다 읽은 뒤에 잇는다.
    let mut call_index: HashMap<usize, usize> = HashMap::new();
    let mut values: Vec<Option<usize>> = Vec::new();
    // 이름의 위치 → 첫 인자의 타입. 안쪽에서 다시 묶은 이름으로 만든 것은 무엇의 인스턴스인지 알 수 없다.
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
    // or that names ancestors (an inherited field). Some(None): the search stopped at a body whose fields are not read (anonymous class, enum constant body, record).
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
            let Some(&holder) = body_of.get(&span).and_then(|holder| first_at.get(holder)).filter(|_| !hidden.contains(&span)) else {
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
    // - A type that names ancestors is the answer; the query looks in that type and its ancestors (`inherited` in query.rs). A record stops the walk because it has a compiler-made method per component.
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
            if d.kind == "record" {
                return None;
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
    // The type of one argument (`Call::args`), or "" when it is not read.
    let argument = |node: Node| -> String {
        if let Some(of) = argument_is.get(&span(node)) {
            return of.to_string();
        }
        let written: Option<(Node, bool)> = if let Some(&of) = argument_type.get(&span(node)) {
            Some((of, false))
        } else if let Some(&name) = argument_name.get(&span(node)) {
            match bound_at(name, span(node)) {
                Some(name_at) => declared_at.get(&name_at).copied(),
                None => match field_of(node.start_byte(), name) {
                    Some(Some(holder)) => field_types.get(&(holder, name)).map(|&of| (of, false)),
                    _ => None,
                },
            }
        } else {
            None
        };
        written
            .and_then(|(of, rest)| Some(erased(of.utf8_text(text).ok()?, &variable(of.start_byte()), 0, false)? + if rest { "[]" } else { "" }))
            .unwrap_or_default()
    };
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
                valued_args.extend(nodes.iter().enumerate().filter(|(_, node)| node.kind() == "method_invocation").filter_map(|(position, node)| Some((reference.at, position, node.child_by_field_name("name")?.start_byte()))));
            }
            let types: Vec<String> = if nodes.len() == count { nodes.into_iter().map(argument).collect() } else { vec![String::new(); count] };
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
        // 대상을 적은 마디. 나눠 담은 이름을 그 속성 이름 그대로 부르면(const { f } = x; f()) x 의 멤버 f 를 부른 것이고, 대상은 x 다.
        let mut through = reference.receiver;
        let mut split = false;
        if reference.lexical && !apart.contains(&reference.at) {
            match bound_at(reference.name, here).map(|name_at| (symbol_at.get(&name_at), split_at.get(&name_at).copied().filter(|&(property, _)| property == reference.name))) {
                Some((Some(&symbol), _)) => target = Some(symbol),
                Some((None, Some((_, From::Value(from))))) => (through, split) = (Some(from), true),
                Some((None, Some((_, From::Type(of))))) => via = Some(of),
                // 그 밖의 매개변수나 변수에 든 값을 부른 것이다. 어느 정의인지 알 수 없으니 남기지 않는다.
                Some((None, None)) => continue,
                None => {}
            }
        }
        if !reference.lexical || through.is_some() {
            let own = |(holder, direct): (usize, bool)| member.get(&(holder, direct, reference.name)).copied();
            let (start, held, steps) = chain(through, false);
            let (start, held, steps) = settle(start, held, steps, Some(reference.name));
            // 필드를 거친 값을 부른 것(f := s.x; f().m())은 읽지 않는다. x 가 필드인지 메서드인지는 이 파일만으로 모른다.
            // 메서드 값인데 필드로 읽으면 걸음이 끼워 넣은 타입에서 같은 이름의 필드를 찾아 그 타입을 부른 값으로 간다.
            let unsure = steps.windows(2).any(|pair| pair[1] == Some(CALLED) && pair[0].is_some_and(|key| ![EACH, SENT, CALLED].contains(&key)));
            let (start, held) = if unsure { (None, None) } else { (start, held) };
            value = held;
            let mut rest = &steps[..];
            // 이름이 스스로 푼 속성: 타입을 적은 값을 나눠 담은 이름의 속성, 함수 타입이 정한 매개변수의 자리.
            let mut first: Option<String> = None;
            let class_of = |at: usize| instance(at).map(|holder| definitions[holder].name).or_else(|| this_written(at));
            match start {
                None => {}
                Some(Base::This(at)) if rest.is_empty() => {
                    target = this_holder(at).and_then(own);
                    // 이 클래스에 없는 멤버는 조상의 것일 수 있다.
                    via = instance(at).filter(|_| target.is_none()).map(|holder| definitions[holder].name).or_else(|| this_written(at));
                }
                Some(Base::This(at)) => {
                    via = class_of(at);
                    // this is the innermost enclosing class (a Java class body when `class_of` read a written type).
                    let holder = bodies.around((at, at + 1)).and_then(|body| body_of.get(&bodies.spans[body])).and_then(|holder| first_at.get(holder)).copied().filter(|_| via.is_some());
                    if let Some(to) = holder.zip(rest.first().copied().flatten()).and_then(|(holder, name)| bound_field(holder, name, at)) {
                        (via, rest) = (Some(to), &rest[1..]);
                    }
                }
                Some(Base::Super(at)) => via = instance(at).filter(|_| rest.is_empty()).and_then(|holder| base_of.get(&holder).copied()),
                // 안쪽에서 다시 묶은 이름(매개변수, 변수)으로 만든 것은 무엇의 인스턴스인지 알 수 없다.
                Some(Base::New(name, at)) => via = Some(name).filter(|_| bound_at(name, (at, at + name.len())).is_none_or(|name_at| symbol_at.contains_key(&name_at))),
                Some(Base::Type(name)) => via = Some(name),
                Some(Base::Name(name, at)) => match bound_at(name, (at, at + name.len())) {
                    // 배열로 적은 이름의 원소(xs[i])는 원소의 타입이다.
                    Some(name_at) if rest.first() == Some(&None) && element_at.contains_key(&name_at) => {
                        via = element_at.get(&name_at).copied();
                        rest = &rest[1..];
                    }
                    // 이름이 정의(클래스, 객체를 담은 변수)면 그 이름에서 바로 부르는 멤버다.
                    // 매개변수나 변수면 정의가 아니다. 타입을 적었으면 그 타입의 멤버다.
                    Some(name_at) => {
                        target = symbol_at.get(&name_at).filter(|_| rest.is_empty()).and_then(|&holder| own((holder, true)));
                        // 이름 없이 적은 타입의 값이면 그 타입에 바로 적힌 멤버다.
                        target = target.or_else(|| inline_member.get(&(*inline_at.get(&name_at).filter(|_| rest.is_empty())?, reference.name)).copied());
                        via = typed_at.get(&name_at).copied().filter(|_| target.is_none());
                        // 그릇으로 적힌 이름에서 꺼낸 원소는 여기서 푼다. 원소의 타입이 그 그릇에 적혀 있다. 그릇 자체에는 멤버가 없다.
                        while let (Some(steps), Some(&Some(key))) = (via.and_then(|of| inside.get(of)), rest.first()) {
                            let Some(&(_, inner)) = steps.iter().find(|step| step.0 == key) else { break };
                            (via, rest) = (Some(inner), &rest[1..]);
                        }
                        via = via.filter(|of| !vessels.contains(of) && !inside.contains_key(of));
                        // 클래스 이름에서도 인스턴스의 멤버를 부르는 언어의 클래스면(Python 의 C.f()) 이 클래스에 없는 멤버는 조상의 것이다.
                        if target.is_none() && via.is_none() {
                            via = symbol_at.get(&name_at).filter(|&&holder| shared_class.contains(&definitions[holder].whole)).map(|&holder| definitions[holder].name);
                        }
                        // 함수 타입이 정한 매개변수면 그 함수 타입의 같은 자리 매개변수다.
                        if let Some(&(of, at)) = contextual.get(&name_at).filter(|_| target.is_none() && via.is_none()) {
                            via = Some(of);
                            first = Some(at.to_string());
                        }
                        // 타입을 적은 값을 나눠 담은 이름이면 그 타입의 같은 이름 속성이다.
                        if let Some(&(property, From::Type(of))) = split_at.get(&name_at).filter(|_| target.is_none() && via.is_none()) {
                            via = Some(of);
                            first = Some(property.to_string());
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
                    // 이 파일에서 묶이지 않은 이름은 가져온 이름이거나 전역 이름이다. 속성을 거쳤으면 가져온 변수의 속성이다.
                    // 그때는 파일 맨 바깥을 뜻하는 주인 "" 에서 그 변수 이름부터 따라가게 적는다(src/query.rs).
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
            // 거친 속성을 길로 적는다: b, c 는 "b.c", 원소는 앞 속성에 [] 를 붙여 "b[]". 원소로 시작하는 길은 읽지 못한 것이다.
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
        // 나눠 담은 이름인데 그 값이 무엇인지 읽지 못했으면 남기지 않는다. 남기면 같은 이름을 가져온 호출과 꼴이 같아 그 정의로 이어진다.
        if split && target.is_none() && receiver.is_none() && via.is_none() && value.is_none() {
            continue;
        }
        values.push(value);
        call_index.insert(reference.at, calls.len());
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
            arg: arg_at.get(&reference.at).map(|of| of.to_string()),
            arity: given,
            args,
            free,
            outer: outer.filter(|_| via.is_some() && target.is_none()),
        });
    }
    for (call, value) in calls.iter_mut().zip(values) {
        call.value = value.and_then(|name| call_index.get(&name).copied());
    }
    // An argument that is a call linked to a method of this file has the type that method returns (`Symbol::returns`), named as this file names it.
    // Not when the written return type has type arguments: `returns` erases them, and an argument type keeps them (`erased`), so List<Foo> would read as a raw List.
    for (at, position, inner) in valued_args {
        let (Some(&call), Some(target)) = (call_index.get(&at), call_index.get(&inner).and_then(|&inner| calls[inner].target)) else { continue };
        let Some(of) = symbols[target].returns.as_deref() else { continue };
        let whole = definitions[target].whole;
        if tree.root_node().descendant_for_byte_range(whole.0, whole.1).and_then(|node| node.child_by_field_name("type")).is_none_or(|node| node.kind() == "generic_type") {
            continue;
        }
        let Some(args) = &calls[call].args else { continue };
        let mut types: Vec<&str> = args.split(';').collect();
        if types.get(position) == Some(&"?") {
            types[position] = of;
            calls[call].args = Some(types.join(";"));
        }
    }
    // 함수가 돌려준 객체의 속성이 정의면, 그 값을 거쳐 그 속성을 부른 같은 파일의 호출을 그 정의로 바로 잇는다.
    // 값을 낸 호출이 이렇게 이어지기도 해서 더 바뀌지 않을 때까지 되풀이한다.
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
    // 다른 호출의 값을 돌려주는 함수는 그 호출이 이어진 정의의 반환 타입을 돌려준다(return this.push(x)).
    // 같은 파일에서 정해진 호출만 본다. 오버로드는 건너뛴다. 사슬이 길 수 있어 더 바뀌지 않을 때까지 되풀이한다.
    let passes: Vec<(usize, usize)> = passes
        .into_iter()
        .filter_map(|(function, value)| {
            let definition = *first_at.get(&function).or_else(|| first_at.get(function_parent.get(&function)?))?;
            Some((definition, *call_index.get(&source(value)?)?)).filter(|_| !shape[definition].1)
        })
        .collect();
    let mut changed = true;
    while changed {
        changed = false;
        for &(definition, call) in &passes {
            if symbols[definition].returns.is_none() {
                if let Some(of) = calls[call].target.and_then(|target| symbols[target].returns.clone()) {
                    symbols[definition].returns = Some(of);
                    changed = true;
                }
            }
        }
    }
    // 타입을 읽지 못한 속성에 처음 담은 값이 타입을 적은 이름이거나(self.repo = repo) 같은 파일의 함수가 돌려준 값이면(self.x = self.make())
    // 그 타입의 속성이다. 다른 파일이 그 속성을 거쳐 부를 때 쓴다.
    for (&(holder, name), &at) in &field_at {
        if declared.contains(&(holder, name)) {
            continue;
        }
        let Some(&(value, false)) = at.and_then(|at| valued_at.get(&at)) else { continue };
        let written = std::str::from_utf8(&text[value.0..value.1]).unwrap_or("");
        let of = if !written.is_empty() && written.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$') {
            bound_at(written, value).and_then(|name_at| typed_at.get(&name_at)).map(|of| of.to_string())
        } else {
            // 같은 클래스의 속성에 든 것을 부른 값이면(self.x = self.maker()) 그 속성을 부른 값의 타입이다.
            let call = source(value).and_then(|name| call_index.get(&name)).map(|&call| &calls[call]);
            let called = call.filter(|call| call.via.as_deref() == Some(definitions[holder].name) && call.field.is_none()).map(|call| format!("{}()", call.name));
            call.and_then(|call| call.target).and_then(|target| symbols[target].returns.clone()).or_else(|| {
                let called = called?;
                typed.iter().find(|row| row.holder == definitions[holder].name && row.name == called).map(|row| row.of.clone())
            })
        };
        let row = typed.iter_mut().find(|row| row.holder == definitions[holder].name && row.name == name && row.of.is_empty());
        if let (Some(row), Some(of)) = (row, of) {
            row.of = of;
        }
    }
    // 다른 파일이 읽는 줄(속성, 조상, 맨 바깥 변수, 반환 타입)에 적힌 그릇마다 원소를 꺼내는 줄을 적는다. 주인이 그릇을 적은 글자고 이름이 꺼내는 걸음이다.
    // 함수 안에서만 쓴 그릇은 적지 않는다. 그 원소는 호출을 읽을 때 풀었고, 적으면 본문만 고친 수정이 다른 파일이 읽는 줄을 바꾼 것이 된다.
    let mut open: Vec<&str> = typed.iter().map(|row| row.of.as_str()).chain(symbols.iter().filter_map(|symbol| symbol.returns.as_deref())).filter_map(|of| Some(*inside.get_key_value(of)?.0)).collect();
    while let Some(of) = open.pop() {
        // 읽지 못한 그릇을 담은 필드는 적지 않는다.
        for &(step, inner) in inside[of].iter().filter(|step| inside.contains_key(step.1) || !vessels.contains(step.1)) {
            typed.push(Typed { holder: of.to_string(), name: step.to_string(), of: inner.to_string(), rank: 0 });
            open.extend(inside.get_key_value(inner).map(|(&inner, _)| inner));
        }
    }
    typed.sort();
    typed.dedup();
    // Type names written in parameter and argument types are resolved through the same package like other type names (`unbound`).
    for written in &wanted_types {
        let base = written.trim_start_matches('-').split(['<', '[', '.']).next().unwrap_or("");
        if base.starts_with(|c: char| c.is_ascii_uppercase()) && !types_named.get(base).is_some_and(|found| found.iter().any(|(_, d)| d.is_some())) {
            unbound.insert(base.to_string());
        }
    }
    Structure { symbols, calls, typed, imports, package: package.map(str::to_string), unbound, broken: tree.root_node().has_error() }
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

/// Python 파일 하나에서 읽은 것을 그래프에 넣을 꼴로 바꾼다.
/// - 모듈이 내보내는 이름은 파일 맨 바깥에 묶인 이름 전부다. 맨 바깥에서 가져온 이름도 그 모듈의 이름이라 다시 내보내는 것으로 적는다.
/// - `import a.b.c` 는 a, a.b, a.b.c 를 통째로 가져온 것으로 적는다. 부르는 이름은 점으로 이은 그대로다(`a.b.c.f()`).
/// - 가져온 이름을 거쳐 부른 호출(`m.f()`, `a.b.f()`)은 f 를 `m.f` 라는 이름으로 가져온 것으로 적는다. 그러면 import 연결이 정의까지 따라간다.
///   m 이 `from p import m` 으로 가져온 이름이면 하위 모듈 p.m 일 수 있다. 그 모듈의 f 로 적는다. 모듈이 아니면 풀리지 않아 연결이 없다.
fn python_facts(read: Structure) -> Facts {
    let Structure { symbols, mut calls, typed, imports: read, broken, .. } = read;
    let mut imports: Vec<Import> = Vec::new();
    let mut exports: Vec<Export> = Vec::new();
    // 이 파일 안에서 부르는 이름 → 그 이름이 가리키는 모듈의 import 문자열. 이름을 가져온 것이면 그 이름이 하위 모듈일 때의 문자열이다.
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
                // 묶이는 이름은 첫 낱말이다. 그 뒤의 모듈은 그 이름의 속성으로 읽는다.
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
    // 점으로 이은 이름(`a.b.f`)에서 가장 길게 맞는 가져온 이름을 찾아, 남은 낱말을 하위 모듈로 읽고 마지막 낱말을 그 모듈의 이름으로 가져온 것으로 적는다.
    let mut dotted: BTreeSet<String> = BTreeSet::new();
    for call in &mut calls {
        // 묶이지 않은 이름에서 속성을 거쳐 부른 호출(`a.b.f()`)은 대상을 점으로 이은 이름으로 적는다. 질의는 가져온 변수의 속성으로도, 모듈로도 따라간다.
        if call.via.as_deref() == Some("") && call.target.is_none() && call.value.is_none() && call.field.as_ref().is_some_and(|field| !field.contains(['[', '('])) {
            (call.receiver, call.via) = (call.field.take(), None);
        }
        dotted.extend(call.receiver.iter().map(|receiver| format!("{receiver}.{}", call.name)));
        // 타입을 점으로 이어 적은 것(`x: m.T`)도 같은 길로 푼다.
        dotted.extend(call.via.iter().chain(&call.arg).filter(|name| name.contains('.')).cloned());
    }
    dotted.extend(typed.iter().map(|typed| &typed.of).chain(symbols.iter().filter_map(|symbol| symbol.returns.as_ref())).filter(|name| name.contains('.')).cloned());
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

/// 파일 맨 바깥에 묶인 정의마다 내보내는 이름 한 줄.
fn outermost(symbols: &[Symbol]) -> impl Iterator<Item = Export> + '_ {
    symbols.iter().filter(|symbol| symbol.binding == Some(Binding::Module)).map(|symbol| Export { name: symbol.name.clone(), local: Some(symbol.name.clone()), from: None })
}

/// import 하나가 패키지 하나를 통째로 가져오는 언어(Go)의 파일 하나에서 읽은 것을 그래프에 넣을 꼴로 바꾼다.
/// - 가져오는 이름은 언제나 "*" 다. 이 파일 안에서 부르는 이름은 적었을 때만 적힌 그대로 적는다(붙인 이름, `.`, `_`).
///   적지 않았으면 가져온 패키지가 스스로 정한 이름이라 이 파일만으로는 모른다.
/// - 파일이 속한 패키지는 내보내는 이름 한 줄로 적는다. 이름이 빈 글자고 파일 안에서의 이름이 패키지 이름이다.
/// - 패키지 맨 바깥의 정의는 대문자로 시작하든 아니든 내보내는 이름이다. 같은 패키지의 다른 파일이 가져오지 않고 쓴다.
/// - 이 파일에서 묶이지 않은 이름을 이름만으로 부른 호출은, 그 이름을 경로가 빈 글자인 import 로 가져온 것으로 적는다. 이름마다 한 줄이고 통째로 가져온 줄들 뒤에 둔다.
///   그 이름은 같은 패키지의 다른 파일이 정의했거나, 점 import 로 들여왔거나, 미리 선언된 이름이다. 어느 쪽인지는 색인이 패키지의 파일들을 보고 가린다(`index.rs` 의 `scope`).
/// - 이 파일에서 묶이지 않은 이름 하나를 거친 호출(`p.X()`)도 경로가 빈 글자인 import 로 적는다. 가져오는 이름이 X 고 이 파일 안에서 부르는 이름이 `p.X` 다.
///   p 가 어느 import 의 패키지인지는 이 파일만으로는 모른다. 이름을 붙이지 않은 import 는 가져온 폴더의 `package` 문을 봐야 한다. 그것도 색인이 가린다.
/// - 적힌 타입 이름(`T`, `p.T`)과 이 파일이 정의하지 않은 타입에 단 메서드의 주인도 같은 줄로 적는다. 타입을 따라가는 걸음이 그 줄로 타입을 정의한 파일을 찾는다.
/// - 이 파일에서 묶이지 않은 이름을 거친 호출(`x.M()`, `x.f.M()`)의 그 이름 x 도 같은 줄로 적는다. 같은 패키지의 다른 파일이 선언한 변수면 걸음이 그 줄로 선언한 파일을 찾는다.
///   이 파일이 가져온 패키지의 이름으로 보이는 것은 적지 않는다. 그런 이름을 패키지 맨 바깥에서 또 선언한 코드는 엮이지 않는다.
///   묶이지 않은 대상 이름의 97%가 그런 이름이었다(여섯 저장소의 16,846개 가운데 16,292개). 적으면 풀리지 않을 줄만 는다.
///   ponytail: 붙이지 않은 import 의 이름은 경로의 마지막 마디로 짐작한다. 가져온 패키지의 `package` 문이 다른 이름을 적었으면(`go-yaml` 의 yaml) 그 이름의 줄 하나를 더 적고, 그 줄은 풀리지 않는다.
/// - 색인이 읽는 빌드가 엮지 않는 파일(`aside`)은 패키지 줄만 적고 맨 바깥의 정의를 내보내는 이름으로 적지 않는다. 그 빌드에서는 다른 파일이 그 이름을 보지 못한다.
///   같은 이름을 정의한 파일이 빌드 조건으로 갈려 있으면(`x_linux`, `x_windows`) 그 빌드에 남는 한 파일로 이어진다.
///   경로가 빈 import 도 적지 않는다. 그 파일을 엮는 빌드(windows)에서는 그 이름이 다른 파일(`x_windows`)의 것일 수 있는데, 적으면 색인이 읽는 빌드에 남는 파일(`x_linux`)로 잇는다.
///   정의와 호출, 통째로 가져온 줄, 같은 파일의 정의로 이은 것은 그대로 적는다.
fn package_facts(read: Structure, aside: bool) -> Facts {
    let Structure { mut symbols, mut calls, typed, imports: read, package, broken, .. } = read;
    // 변수에 적힌 타입은 그 변수를 부른 값의 타입이 아니다. 함수 타입에 이름을 붙인 타입(type F func() *T)의 변수를 부른 값은 F 가 아니라 T 다.
    // 타입이 적히지 않은 변수에 남은 것은 규칙이 부른 값의 타입으로 따로 읽은 것이라 둔다(rules 의 @returns.imported).
    let annotated: HashSet<&str> = typed.iter().filter(|row| row.holder.is_empty()).map(|row| row.name.as_str()).collect();
    symbols.iter_mut().filter(|symbol| symbol.kind == "variable" && annotated.contains(symbol.name.as_str())).for_each(|symbol| symbol.returns = None);
    // 이 파일이 가져온 패키지의 이름으로 보이는 것. 붙인 이름이거나, 붙이지 않았으면 경로의 마지막 마디다. 마지막 마디가 판 번호(v2)면 그 앞 마디다.
    let named: HashSet<String> = read
        .iter()
        .map(|import| {
            let mut parts = import.module.rsplit('/');
            let last = parts.next().unwrap_or_default();
            let version = last.len() > 1 && last.starts_with('v') && last[1..].bytes().all(|digit| digit.is_ascii_digit());
            import.alias.clone().unwrap_or_else(|| if version { parts.next().unwrap_or(last) } else { last }.to_string())
        })
        .collect();
    // 다른 패키지의 변수를 거친 호출(`p.X.M()`)은 주인이 빈 글자고 길이 `p.X` 로 시작한다. p 가 가져온 패키지의 이름으로 보이면 `p.X` 를 다른 패키지의 타입 이름처럼 via 로 옮긴다.
    // 걸음은 그 이름을 타입 이름과 같은 줄로 찾아가, 변수의 조상으로 적어 둔 그 변수의 타입으로 올라간다(rules 의 @extends).
    for call in calls.iter_mut().filter(|call| call.via.as_deref() == Some("")) {
        let Some(path) = call.field.take() else { continue };
        let mut parts = path.splitn(3, '.');
        match (parts.next(), parts.next(), parts.next()) {
            // 가져온 이름 바로 뒤에서 자리로 꺼낸 것(p.X[i])은 타입 인자를 적은 타입(p.F[T])과 글자가 같다. 어느 쪽인지 여기서는 모르므로 읽지 않는다.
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
        // 묶이지 않은 이름을 거친 호출의 그 이름. 필드를 거쳤으면 길의 맨 앞이다(주인이 빈 글자인 via).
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
    // 적힌 타입 이름과, 이 파일이 정의하지 않은 타입에 단 메서드의 주인도 패키지에서 찾는다. 다른 패키지의 타입(p.T)은 가져오는 이름이 T 다.
    // 주인의 줄은 그 타입을 정의한 파일에서 이 파일의 메서드로 돌아오는 길이다(`query.rs` 의 SIBLING). 그래서 타입 이름을 달리 쓰지 않는 파일도 적는다.
    // ponytail: 함수 안에서 정의한 이름과 같은 타입에 단 메서드의 주인은 적지 않는다. 함수 안의 인터페이스에 적힌 메서드를 가려내려는 것이다. 그런 메서드는 다른 파일에서 이어지지 않는다.
    let defined = |name: &str, inner: bool| symbols.iter().any(|symbol| symbol.name == name && (symbol.binding == Some(Binding::Module) || (inner && symbol.binding == Some(Binding::Local))));
    let written = calls.iter().flat_map(|call| call.via.iter().chain(&call.arg)).chain(typed.iter().map(|typed| &typed.of)).chain(symbols.iter().filter_map(|symbol| symbol.returns.as_ref()));
    let held = symbols.iter().filter(|symbol| symbol.binding == Some(Binding::Member)).filter_map(|symbol| symbol.container.as_ref());
    for name in written.filter(|name| !defined(name, false)).chain(held.filter(|name| !defined(name, true))).filter(|name| !aside && !name.is_empty()) {
        asked.insert(Import { spec: String::new(), name: name.rsplit('.').next().unwrap_or(name).to_string(), local: name.clone() });
    }
    // 그릇이나 이름 없는 구조체로 적힌 타입은 패키지에서 찾을 이름이 아니다. 원소의 타입을 적은 줄이 그 이름을 낸다.
    // 같은 패키지의 타입에 붙인 다른 이름(`type A = T`)은 T 를 A 라는 이름으로 가져온 줄로도 적는다. T 를 정의한 파일에서 A 로 적은 메서드로 돌아오는 길이다(`query.rs` 의 SIBLING, RENAMED).
    // 이 파일 안에서 A 로 적은 타입도 그 줄을 따라 T 로 풀린다. 다른 패키지의 타입에 붙인 이름(`= p.T`)에는 메서드를 달 수 없어 적지 않는다.
    asked.extend(typed.iter().filter(|typed| typed.rank == SAME && !aside && !typed.of.contains('.')).map(|typed| Import { spec: String::new(), name: typed.of.clone(), local: typed.holder.clone() }));
    asked.retain(|import| !import.local.contains(['[', '{', ' ']));
    imports.extend(asked);
    let mut exports: Vec<Export> = package.map(|package| Export { name: String::new(), local: Some(package), from: None }).into_iter().chain(outermost(&symbols).filter(|_| !aside)).collect();
    exports.sort();
    exports.dedup();
    Facts { unreadable: broken, symbols, calls, typed, imports, exports }
}

/// import 하나가 타입 하나나 패키지 하나를 가져오는 언어(Java)의 파일 하나에서 읽은 것을 그래프에 넣을 꼴로 바꾼다.
/// - import 줄의 경로(spec)는 적힌 이름 그대로다. static 이면 앞에 `static ` 을, 끝에 `*` 를 적었으면 뒤에 `.*` 를 붙인다(`static a.b.C.m`, `a.b.*`).
/// - 끝에 `*` 가 없으면 가져오는 이름과 이 파일 안에서 부르는 이름이 마지막 마디다(`import a.b.C` 의 C, `import static a.b.C.m` 의 m). 있으면 가져오는 이름이 "*" 고 부르는 이름이 빈 글자다.
/// - 파일이 속한 패키지는 내보내는 이름 한 줄로 적는다. 이름이 빈 글자고 파일 안에서의 이름이 패키지 이름이다. package 문이 없는 파일(이름 없는 패키지)은 그 줄이 없다.
/// - 맨 바깥 타입(감싼 정의가 없는 정의 가운데 메서드와 생성자가 아닌 것)은 내보내는 이름이고 파일 맨 바깥에 묶인다. 다른 파일의 import 가 그 이름으로 그 파일을 찾는다.
///   In importing files, `new T()` and `T.f()` link like calls of an imported name and of an imported class's static member (IMPORTED, THROUGH_HOLDER in query.rs).
///   `new T()` in the same file is linked while reading the file (`structure`). There is no file-scope binding rule, so a method call `T()` does not link to the type.
/// - Type names this file uses but does not declare (return types included) become import rows with an empty spec, name and local being the name. They are looked up in the same package and star-imported packages (`java_scope` in index.rs).
///   Not written when a single import (static included) names it, since that import comes first (JLS 6.4.1), nor for files without a package line.
///   The lookup reads this file's star import rows, so these rows come after them.
/// - A call whose object is a name from a single static import (`X.f()`) loses its object: the name may be a field, and a field obscures a type of the same name (JLS 6.5.2).
fn type_facts(read: Structure) -> Facts {
    let Structure { mut symbols, mut calls, typed, imports: read, package, unbound, broken } = read;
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

/// 가져오기와 내보내기를 읽는다. 돌려주는 것은 (문법 오류가 있었나, 가져오기, 내보내기)다.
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
    // ponytail: import("글자") 만 본다. require() 와 변수로 넘긴 import() 는 보지 않는다.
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
        // 가져온 이름을 그대로 내보내면(import F from './f'; export default F) 출처 파일에서 다시 내보내는 것이다.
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
            // export default 뒤에 이름 없이 적은 값은 default 라는 이름의 정의다(rules/javascript.scm).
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

    /// (호출 이름, 감싼 정의, 이어진 정의의 줄)
    fn calls(facts: &Facts) -> Vec<(&str, Option<&str>, Option<usize>, bool)> {
        let name = |index: usize| facts.symbols[index].name.as_str();
        facts.calls.iter().map(|c| (c.name.as_str(), c.caller.map(name), c.target.map(|t| facts.symbols[t].line), c.lexical)).collect()
    }

    #[test]
    fn 이름만으로_부른_호출은_범위_규칙으로_잇는다() {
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
                // 가져온 이름이다. 같은 파일 안의 정의가 아니다.
                ("far", Some("top"), None, true),
                ("method", Some("top"), None, false),
                // 매개변수 far 를 부른 호출은 남기지 않는다.
                ("helper", Some("nested"), Some(5), true),
                ("top", Some("method"), Some(2), true),
            ]
        );
    }

    #[test]
    fn 안쪽에서_다시_묶은_이름은_바깥의_정의로_잇지_않는다() {
        // 줄마다 far 를 다른 방법으로 다시 묶는다. 그 안의 far() 는 가져온 far 가 아니므로 남기지 않는다.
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
        // 나눠 담은 이름을 부른 호출(2, 3번째 줄)은 나눈 값을 대상으로 적어 남긴다. 대상이 있으면 가져온 이름으로 잇지 않는다(src/query.rs).
        let kept: Vec<_> = facts.calls.iter().filter(|call| call.name == "far").map(|call| (call.line, call.via.is_some() || call.value.is_some())).collect();
        assert_eq!(kept, vec![(2, true), (3, true), (11, false)], "가장 바깥에서 부른 far 만 가져온 far 다");

        // 이름 붙은 함수식 안에서 그 이름을 부르면 자기 자신이다.
        let facts = read("a.ts", "import { walk } from './walk';\n(function walk(n: number) { if (n) walk(n - 1); })(3);\nwalk();\n");
        assert_eq!(calls(&facts), vec![("walk", Some("walk"), Some(2), true), ("walk", None, None, true)]);
    }

    #[test]
    fn 정의의_종류와_묶이는_범위를_읽는다() {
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
                // static 은 오버로드를 적은 선언도 클래스 이름에서 부른다.
                ("m", "method", Some("C"), Some(Binding::Static), 3),
                ("m", "method", Some("C"), Some(Binding::Static), 3),
                ("I", "interface", None, None, 4),
                // 인터페이스에 적은 메서드는 그 인터페이스의 멤버다.
                ("go", "method", Some("I"), Some(Binding::Member), 4),
                ("T", "type", None, None, 5),
                ("E", "enum", None, None, 6),
                ("outer", "function", None, Some(Binding::Module), 7),
                ("inner", "function", Some("outer"), Some(Binding::Local), 7),
                // 파일 맨 바깥의 변수는 정의다. 거기 담은 객체의 함수는 그 변수의 멤버다.
                ("o", "variable", None, Some(Binding::Module), 8),
                ("key", "function", Some("o"), Some(Binding::Static), 8),
                ("D", "class", None, Some(Binding::Module), 9),
                // 클래스 속성에 담은 함수는 메서드다. 함수가 아닌 속성은 정의가 아니다.
                ("save", "method", Some("D"), Some(Binding::Member), 9),
            ]
        );
        // 함수 안의 변수는 정의가 아니다. 객체 안의 객체에 담은 함수는 멤버가 아니다.
        let facts = read("a.ts", "function f() { const local = wrap(g); }\nexport const o = { deep: { key: () => 1 } };\nlet later;\n");
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.container.as_deref(), s.binding)).collect();
        assert_eq!(
            got,
            vec![
                ("f", "function", None, Some(Binding::Module)),
                ("o", "variable", None, Some(Binding::Module)),
                ("key", "function", Some("o"), None),
                ("later", "variable", None, Some(Binding::Module)),
            ]
        );
        let facts = read("a.js", "class D { save = () => {}; count = 1; }\n");
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.container.as_deref())).collect();
        assert_eq!(got, vec![("D", "class", None), ("save", "method", Some("D"))]);
    }

    #[test]
    fn 값을_담은_변수를_부른_호출은_파일_맨_바깥의_변수일_때만_잇는다() {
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
                // 변수의 값 안에서 부른 호출은 그 변수 안의 호출이다.
                ("memo", Some("Card"), None, true),
                ("helper", Some("Card"), Some(3), true),
                ("wrap", Some("Page"), None, true),
                // 함수 안의 변수 inner 를 부른 호출은 남기지 않는다.
                ("Card", Some("Page"), Some(2), true),
                ("Card", Some("Page"), Some(2), true),
            ]
        );
    }

    #[test]
    fn 대상을_거친_호출은_대상이_가리키는_정의의_멤버로_잇는다() {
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
                // this 는 그 메서드의 클래스다. 화살표 함수 안에서도 같다. 그 클래스에 없는 멤버는 잇지 않는다.
                (4, "close", Some(5), None),
                (4, "missing", None, None),
                (4, "map", None, None),
                (4, "close", Some(5), None),
                // 함수는 this 를 새로 정한다. 무엇인지 알 수 없다.
                (5, "close", None, None),
                // static 메서드 안의 this 와 클래스 이름은 클래스다. 같은 이름의 인스턴스 메서드(4줄)가 아니라 static 메서드(8줄)로 잇는다.
                (6, "open", Some(8), None),
                (7, "open", Some(4), None),
                (8, "open", Some(8), None),
                // this 의 타입을 매개변수로 적었으면 this 는 그 타입이다. 클래스의 멤버로 잇지 않는다.
                (9, "open", None, None),
                // 객체의 메서드 안에서 this 는 그 객체다.
                (11, "paste", Some(11), None),
                // 같은 파일의 클래스와 객체는 그 이름에서 바로 부르는 멤버로 잇는다. 매개변수 box 는 타입 없이는 알 수 없다.
                (13, "make", Some(6), None),
                (13, "cut", Some(11), None),
                (13, "missing", None, None),
                (13, "open", None, None),
                // 이 파일에서 묶이지 않은 이름은 대상으로 적어 둔다. 가져온 이름이면 import 를 따라 잇는다.
                (13, "far", None, Some("ns")),
                (13, "build", None, Some("Far")),
                (13, "Thing", None, Some("ns")),
                // 안쪽에서 다시 묶은 이름은 가져온 이름이 아니다.
                (14, "far", None, None),
                (14, "cut", None, None),
            ]
        );
        // 통째로 가져온 이름을 거쳐 부른 멤버는 그 이름을 가져온 것으로 적는다.
        let through: Vec<_> = facts.imports.iter().filter(|import| import.local.contains('.')).map(|i| (i.spec.as_str(), i.name.as_str(), i.local.as_str())).collect();
        assert_eq!(through, vec![("./ns", "Thing", "ns.Thing"), ("./ns", "far", "ns.far")]);

        // 변수에 타입을 적었으면 멤버는 그 타입이 정한다. 객체에 담은 함수로 잇지 않는다.
        let facts = read("a.ts", "const typed: Shape = { run() {} };\nconst plain = { run() {} };\ntyped.run();\nplain.run();\n");
        let found: Vec<_> = facts.calls.iter().map(|call| (call.line, call.target.map(|t| facts.symbols[t].line))).collect();
        assert_eq!(found, vec![(3, None), (4, Some(2))]);
    }

    #[test]
    fn 대상에_적힌_타입은_호출에_적어_둔다() {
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
                // 타입을 적은 매개변수.
                (8, "find", false, Some("Repo"), None, None),
                // this 의 멤버가 이 클래스에 없으면 이 클래스의 인스턴스라고 적어 둔다. 있으면 바로 잇는다.
                (10, "shared", false, Some("Service"), None, None),
                (10, "run", true, None, None, None),
                // this 의 속성. 속성의 타입은 질의할 때 찾는다. super 는 extends 에 적은 이름이다.
                (10, "find", false, Some("Service"), Some("repo"), None),
                (10, "get", false, Some("Service"), Some("cache"), None),
                (10, "shared", false, Some("Base"), None, None),
                // 타입을 적은 매개변수(?: 도 같다), 바로 만든 인스턴스. 묶이지 않은 이름은 대상으로 적는다.
                (11, "parse", false, Some("Request"), None, None),
                (11, "find", false, Some("Repo"), None, None),
                (11, "find", false, Some("Repo"), None, None),
                (11, "send", false, None, None, Some("client")),
                // 함수 안의 변수: new 로 담은 값, 적은 타입.
                (12, "find", false, Some("Repo"), None, None),
                (12, "shared", false, Some("Base"), None, None),
                // 안쪽에서 다시 묶은 이름은 안쪽의 타입을 따른다. 매개변수에 든 클래스로 만든 것은 적지 않는다.
                (13, "find", false, Some("Repo"), None, None),
                (13, "find", false, None, None, None),
                // static 메서드 안의 this 는 인스턴스가 아니다.
                (15, "shared", false, None, None, None),
                (15, "take", false, None, None, None),
                // 파일 맨 바깥의 변수.
                (17, "run", false, Some("Service"), None, None),
            ]
        );
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(
            typed,
            vec![
                // 파일 맨 바깥의 변수와 export default new T().
                ("", "default", "Service"),
                ("", "top", "Service"),
                // 인터페이스는 조상을 여럿 적을 수 있다.
                ("Port", "", "Other"),
                ("Port", "", "Wide"),
                // 클래스의 조상과 속성. 타입을 이름 하나로 적지 않은 속성(log)은 이름만 적는다. static 속성(pool)은 적지 않는다.
                ("Service", "", "Base"),
                ("Service", "cache", "Cache"),
                ("Service", "log", ""),
                ("Service", "repo", "Repo"),
            ]
        );

        // JavaScript 에는 타입을 적는 자리가 없다. new 로 담은 값과 extends 만 읽는다.
        let facts = read("a.js", "class A extends B { x = new C(); y = 1; m() { this.x.f(); } }\nconst top = new A();\n");
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(typed, vec![("", "top", "A"), ("A", "", "B"), ("A", "x", "C"), ("A", "y", "")]);
        let call = facts.calls.iter().find(|call| call.name == "f").unwrap();
        assert_eq!((call.via.as_deref(), call.field.as_deref()), (Some("A"), Some("x")));
    }

    #[test]
    fn this_와_다른_호출을_돌려주는_함수의_반환_타입을_읽는다() {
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
                // 다른 호출의 값 하나를 돌려주면 그 호출이 이어진 정의의 반환 타입이다. 뒤에 적은 정의도 따라간다.
                ("far", Some("Builder")),
                ("next", Some("Builder")),
                ("start", Some("Builder")),
                // 같은 파일에서 정하지 못한 호출은 따라가지 않는다.
                ("lost", None),
                // this 는 인스턴스 멤버일 때만 그 클래스다. static 메서드의 this 는 클래스 자체다.
                ("loose", None),
                ("Builder", None),
                ("add", Some("Builder")),
                ("done", Some("Builder")),
                ("make", None),
                ("push", Some("Builder")),
                ("twice", Some("Builder")),
                // 오버로드를 부른 값은 인자가 타입을 정하므로 따라가지 않는다.
                ("pick", None),
                ("pick", None),
                ("pick", None),
                ("via", None),
            ]
        );
    }

    #[test]
    fn 값을_낸_호출이_뒤에_있어도_잇는다() {
        let facts = read("a.ts", "function make(): Repo { return new Repo(); }\nfunction late() { setTimeout(() => { d.close(); }); const d = make(); }\n");
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> = facts.calls.iter().map(|call| (call.name.as_str(), call.value.map(name))).collect();
        // 먼저 적은 함수 안에서 나중에 담은 변수를 부른다.
        assert_eq!(found, vec![("Repo", None), ("setTimeout", None), ("close", Some("make")), ("make", None)]);
    }

    #[test]
    fn 함수_타입이_정한_매개변수와_변수를_읽는다() {
        let facts = read(
            "a.ts",
            "export type Transform = (node: Node, /* 둘째 */ context: Context, extra?: Extra) => void;\n\
             export type MakeApp = (root: Root) => App<Element>;\n\
             export const t: Transform = (node, context, extra: Other) => { context.helper(); extra.go(); node.kind(); };\n\
             export const one: Transform = node => { node.kind(); };\n\
             export const make = ((root) => build(root)) as MakeApp;\n",
        );
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        // 별칭의 매개변수는 자리 번호를 이름으로 적는다. 함수 타입 별칭은 돌려주는 타입을 조상처럼 적는다(void 는 이름이 아니다).
        // as 로 담은 변수는 그 타입이다.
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
        // 타입을 적은 매개변수는 적은 타입을 따른다.
        assert_eq!(found, vec![("helper", Some("Transform"), Some("1")), ("go", Some("Other"), None), ("kind", Some("Transform"), Some("0")), ("kind", Some("Transform"), Some("0"))]);
        let make = facts.symbols.iter().find(|s| s.name == "make").unwrap();
        assert_eq!(make.returns.as_deref(), Some("MakeApp"));
    }

    #[test]
    fn this_의_타입과_속성을_담은_변수와_배열의_원소를_읽는다() {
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
        // this 의 타입을 이름 하나로 적은 함수 안의 this 는 그 타입이다. 배열은 원소의 타입을 따르고, 배열 자체의 멤버(push)는 잇지 않는다.
        // const x = a.b 는 const { b: x } = a 와 같다. a && b!.f() 는 문법 라이브러리가 (a && b)!.f() 로 읽어도 b 를 거친다.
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
    fn 대상의_사슬을_속성_길로_읽는다() {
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
                // 타입을 적은 이름에서 속성을 거친다. ! 와 ?. 는 값을 바꾸지 않고, 원소는 앞 속성에 [] 를 붙인다.
                (None, Some("Part"), Some("owner"), None),
                (None, Some("Part"), Some("owner.root"), None),
                (None, Some("Part"), Some("owner.list[]"), None),
                // this 에서 속성을 여럿 거친다. 처음 속성이 함수가 돌려준 값을 담았으면 그 값에서 나머지를 거친다.
                (None, Some("View"), Some("host.part"), None),
                (None, None, Some("part"), Some("make")),
                (None, Some("View"), Some("host.list[].owner"), None),
                // 함수가 돌려준 값, await 한 값, 바로 만든 인스턴스에서 속성을 거친다.
                (None, None, Some("part"), Some("make")),
                (None, None, Some("part.owner"), Some("load")),
                (None, Some("Part"), Some("owner"), None),
                // 배열로 적은 이름의 원소에서 속성을 거친다.
                (None, Some("Part"), Some("owner"), None),
                // 가져온 변수의 속성은 파일 맨 바깥("")에서 그 변수 이름부터 따라간다. 속성을 거치지 않으면 이름만 적는다.
                (None, Some(""), Some("shared.part"), None),
                (Some("shared"), None, None, None),
                // 원소의 원소, this 의 원소, 계산한 값은 읽지 않는다.
                (None, None, None, None),
                (None, None, None, None),
                (None, None, None, None),
            ]
        );
    }

    #[test]
    fn 값_없이_선언만_한_변수도_파일_맨_바깥의_변수다() {
        let facts = read("a.tsx", "declare const Button: Kind\nexport declare const Other: Kind\nfunction f() { declare const inner: Kind; return [<Button />, Other(), inner()] }\n");
        let found: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str())).collect();
        assert_eq!(found, vec![("Button", "variable"), ("Other", "variable"), ("f", "function")]);
        let linked: Vec<_> = facts.calls.iter().map(|c| (c.name.as_str(), c.target.map(|at| facts.symbols[at].name.as_str()))).collect();
        assert_eq!(linked, vec![("Button", Some("Button")), ("Other", Some("Other"))]);
    }

    #[test]
    fn 타입을_적어_바꾼_값은_그_타입이다() {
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
                // typeof C 는 C 자체다. 이 파일의 클래스면 그 이름에서 바로 부르는 멤버고, 아니면 가져온 이름이다.
                ("make", Some("make"), None, None, None),
                ("make", None, Some("Far"), None, None),
                ("go", None, None, Some("Wide"), Some("part")),
                // 이름 하나로 적지 않은 타입은 읽지 않는다.
                ("go", None, None, None, None),
                ("go", None, None, None, None),
            ]
        );
    }

    #[test]
    fn 나눠_담은_이름을_부른_호출과_함수_타입_속성을_읽는다() {
        let facts = read(
            "a.ts",
            "interface Utils { page: () => Page; reset(): void; later: () => Page | null; plain: Page; }\n\
             function setup(): Utils { return null! }\n\
             const { page, reset: r } = setup();\n\
             class Box { run() { const { open } = this; open(); } open() {} }\n\
             function f({ go, stop: s }: Port, q: Port) { page(); r(); go(); s(); q(); page().evaluate(); }\n",
        );
        let typed: Vec<_> = facts.typed.iter().filter(|t| t.holder == "Utils").map(|t| (t.name.as_str(), t.of.as_str())).collect();
        // 함수 타입으로 적은 속성은 이름만 적고(타입을 이름 하나로 읽지 못했다), 부른 값의 타입은 이름 뒤에 () 를 붙여 적는다.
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
                // this 를 나눠 담은 이름을 부르면 그 클래스의 멤버다.
                ("open", true, Some("open"), None, None),
                // 나눠 담은 이름을 속성 이름 그대로 부르면 나눈 값의 멤버를 부른 것이다. 다른 이름으로 담았거나(r, s) 나눠 담지 않은 이름(q)은 남기지 않는다.
                ("page", true, None, None, Some("setup")),
                ("go", true, None, Some("Port"), None),
                ("page", true, None, None, Some("setup")),
                ("evaluate", false, None, None, Some("page")),
            ]
        );
    }

    #[test]
    fn 함수가_돌려준_객체의_속성인_정의를_그_값을_거친_호출에_잇는다() {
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
                // 이름만 적어 담은 정의와 속성에 바로 적은 함수 둘. 다른 이름으로 담은 것(hold), 정의가 아닌 값(plain), 돌려주지 않은 이름(wait)은 잇지 않는다.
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
                // 화살표 함수의 몸통이 객체 하나일 때도 같다. return 마다 다른 정의를 담았으면 고르지 않는다.
                (13, "make", Some(("make", 7))),
                (13, "start", Some(("start", 1))),
                (13, "either", Some(("either", 8))),
                (13, "run", None),
                (14, "start", Some(("start", 1))),
                // 반환 타입을 적은 함수가 돌려준 값의 멤버는 그 타입의 멤버다. 몸통의 객체로 잇지 않는다.
                (15, "typed", Some(("typed", 18))),
                (15, "stop", None),
                // 정의가 아닌 값(run: a)을 담은 return 이 있으면 그 속성은 잇지 않는다.
                (20, "mixed", Some(("mixed", 19))),
                (20, "run", None),
            ]
        );
    }

    #[test]
    fn 타입_인자를_적어_부른_호출을_비교로_읽힌_꼴에서도_읽는다() {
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
        // 타입 인자가 없는 (await a)(b) 는 a 를 부른 것이 아니다. 매개변수 a 를 부른 !a(b) 는 남기지 않는다.
        assert_eq!(found, vec![(3, "load", true, Some("load")), (4, "load", true, Some("load")), (5, "load", true, Some("load")), (6, "load", false, None)]);
    }

    #[test]
    fn 함수가_돌려준_객체의_속성에_담은_이름의_타입을_따라간다() {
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
        // 타입을 아는 이름을 담은 속성만 함수 이름을 주인으로 적는다. 반환 타입을 적은 함수와 메서드는 적지 않는다.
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
                // setup 이 담은 ctx 는 make() 의 ctx 이고, 그 ctx 는 new Ctx() 다. 같은 파일 안이라 Ctx 까지 읽는다.
                ("go", Some("Ctx"), None, None),
                // setup 이 담은 far 는 다른 파일의 outer() 가 돌려준 값의 far 다. 그 값을 낸 호출과 속성을 적어 질의할 때 따라간다.
                ("go", None, Some("far"), Some("outer")),
                ("go", Some("Ctx"), None, None),
                // 반환 타입을 적은 함수가 돌려준 값은 그 타입으로 읽는다.
                ("go", None, Some("ctx"), Some("typed")),
            ]
        );
    }

    #[test]
    fn 값을_읽지_못한_나눠_담은_이름을_부른_호출은_남기지_않는다() {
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
        // 남기면 가져온 dispatch 를 부른 호출과 꼴이 같아 './store' 의 정의로 이어진다. 가져온 이름을 그대로 부른 8번 줄만 남는다.
        let kept: Vec<_> = facts.calls.iter().map(|c| (c.line, c.name.as_str())).collect();
        assert_eq!(kept, vec![(8, "dispatch")]);
    }

    #[test]
    fn 함수가_돌려준_객체의_속성을_가릴_수_없으면_따라가지_않는다() {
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
        // 같은 이름의 인터페이스가 있는 함수(Api)와 뒤에 펼친 값이 있는 속성(over 의 f, ctx)은 주인으로 적지 않는다.
        assert_eq!(facts.typed.iter().filter(|t| ["Api", "over", "under", "mk"].contains(&t.holder.as_str()) && t.name != "get").count(), 0);
        let returns: Vec<_> = facts.symbols.iter().filter(|s| s.kind == "function").filter_map(|s| Some((s.name.as_str(), s.returns.as_deref()?))).collect();
        assert_eq!(returns, vec![]);
        let name = |index: usize| facts.calls[index].name.as_str();
        let target = |index: usize| facts.symbols[index].name.as_str();
        let found: Vec<_> = facts.calls.iter().filter(|c| c.line >= 10 && !c.lexical).map(|c| (c.line, c.name.as_str(), c.target.map(target), c.via.as_deref(), c.value.map(name))).collect();
        assert_eq!(
            found,
            vec![
                // 속성이 곧 정의인 onClick 은 이름이 아니다. 바깥의 같은 이름 변수(new Emitter())로 읽지 않는다.
                // 값을 낸 호출과 속성만 적어 둔다. mk 와 over 가 돌려주는 타입을 적지 않았으니 질의할 때 이어지지 않는다.
                (10, "fire", None, None, Some("mk")),
                // 뒤에 펼친 값이 f 와 ctx 를 덮어쓸 수 있다.
                (11, "f", None, None, Some("over")),
                (12, "go", None, None, Some("over")),
                // 펼친 값이 앞에 있으면 뒤에 적은 g 가 이긴다.
                (13, "g", Some("g"), None, None),
            ]
        );
    }

    #[test]
    fn 값을_담은_이름을_담은_값의_사슬로_읽는다() {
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
                // for-of 의 이름은 돈 값의 원소다. 배열로 적은 이름, this 의 배열 속성, 타입을 적은 이름의 속성.
                (Some("Item"), None, None),
                (Some("Box"), Some("items[]"), None),
                (Some("Part"), Some("list[].owner"), None),
                // 배열의 원소를 받는 내장 메서드에 넘긴 함수의 첫 매개변수도 원소다. 타입을 적었으면 그 타입이다.
                (Some("Item"), None, None),
                (Some("Box"), Some("items[]"), None),
                (Some("Other"), None, None),
                // 원소를 담은 이름, 값을 담은 속성의 원소.
                (Some("Item"), None, None),
                (Some("Box"), Some("items[]"), None),
                // 이름이 담은 이름을 거듭 따라간다. 나눠 담은 이름도 같다.
                (Some("Part"), Some("owner.root"), None),
                (Some("Part"), Some("owner.root"), None),
                // 함수가 돌려준 값을 담은 이름의 속성을 담은 이름.
                (None, Some("part"), Some("make")),
                // 서로를 담은 이름, 계산한 값, 배열로 적지 않은 것(Set)의 원소, 원소를 첫 매개변수로 받지 않는 메서드는 읽지 않는다.
                (None, None, None),
                (None, None, None),
                (None, None, None),
                (None, None, None),
                // 배열을 그대로 돌려주는 내장 메서드는 원소를 읽는 자리에서 건너뛴다. 원소를 읽지 않으면 그 호출이 돌려준 값이다.
                (Some("Box"), Some("items[]"), None),
                (Some("Box"), Some("items[]"), None),
                (Some("Item"), None, None),
                (None, None, Some("slice")),
                // filter 에 넘긴 함수는 타입을 좁힐 수 있다. 그 원소는 읽지 않는다.
                (None, None, None),
            ]
        );
    }

    #[test]
    fn 함수가_돌려준_값을_담은_속성을_거친_호출을_읽는다() {
        let facts = read(
            "a.ts",
            "class A {\n  run() { this.r.find(); this.t.find(); this.u.find(); }\n  private r = make();\n  t: Repo = make();\n  u = new Repo();\n  set(o: { r: boolean; t: Other }) {}\n}\n",
        );
        // 매개변수의 타입에 적은 객체 타입의 속성은 클래스의 속성이 아니다.
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str())).collect();
        assert_eq!(typed, vec![("A", "r", ""), ("A", "t", "Repo"), ("A", "u", "Repo")]);
        let name = |index: usize| facts.calls[index].name.as_str();
        let found: Vec<_> = facts.calls.iter().map(|call| (call.name.as_str(), call.value.map(name), call.via.as_deref(), call.field.as_deref())).collect();
        // 타입을 적었거나 new 로 담은 속성은 적힌 타입을 따른다.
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
    fn 함수가_돌려주는_타입과_그_값을_거친_호출을_읽는다() {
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
                // 적힌 반환 타입이 먼저다. Promise<T> 는 T 로 읽는다.
                ("make", Some("Repo")),
                ("load", Some("Repo")),
                // 적지 않았으면 몸통의 return 하나: 타입을 아는 변수, new T().
                ("plain", Some("Repo")),
                // return 이 둘이면 읽지 않는다. 이름 하나가 아닌 반환 타입을 적었으면 몸통을 보지 않는다.
                // T | null, T | undefined 는 T 로 읽는다.
                ("many", None),
                ("loose", None),
                ("maybe", Some("Repo")),
                // 타입 매개변수는 부른 곳마다 다르다. 클래스에 적은 것(K)도 같다.
                ("same", None),
                ("arrow", Some("Repo")),
                // 멤버를 첫 타입 인자에서 가져오는 내장 타입은 그 인자로 읽는다.
                ("part", Some("Repo")),
                ("Box", None),
                ("open", Some("Box")),
                ("key", None),
                ("of", Some("Box")),
                ("use", None),
                // 오버로드가 서로 다른 타입을 돌려주면 어느 것인지는 인자가 정한다. 모두 같으면 그 타입이다.
                ("Pick", None),
                ("by", None),
                ("by", None),
                ("by", None),
                ("one", Some("Repo")),
                ("one", Some("Repo")),
                // 이름 하나로 읽지 못한 타입(`T[]`)을 돌려주는 오버로드는 견주지 않는다.
                ("find", Some("Repo")),
                ("find", None),
            ]
        );
        // (줄, 부른 이름, 대상인 값을 낸 호출의 이름)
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
                // 함수가 돌려준 값을 담은 변수. await 한 값도 같다. 타입을 적은 변수는 적은 타입을 따른다.
                (11, "make", None),
                (11, "find", Some("make")),
                (11, "open", None),
                (11, "key", Some("open")),
                (11, "make", None),
                (11, "find", None),
                // 이어 부른 호출. 매개변수에 든 함수를 부른 호출(cb())은 남기지 않으므로 그 값을 거친 호출도 적지 않는다.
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
    fn jsx_에서_쓴_컴포넌트는_호출이다() {
        let facts = read("a.tsx", "import { Card } from './card';\nexport const Page = () => <div><Card /><Local></Local></div>;\nfunction Local() { return null; }\n");
        assert_eq!(calls(&facts), vec![("Card", Some("Page"), None, true), ("Local", Some("Page"), Some(3), true)]);
        let facts = read("a.jsx", "const A = () => <B/>;\n");
        assert_eq!(calls(&facts), vec![("B", Some("A"), None, true)]);
    }

    #[test]
    fn 가져오기와_내보내기를_읽는다() {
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
                // 가져온 이름을 다시 내보내면 출처 파일에서 다시 내보내는 것으로 기록된다.
                export("c", None, Some(("./x", "a"))),
                export("default", Some("main"), None),
                export("q", None, Some(("./v", "p"))),
            ]
        );
        assert!(!facts.unreadable);
        assert!(read("a.ts", "export function (").unreadable);

        // 가져온 이름을 default 로 내보내면 출처 파일에서 다시 내보내는 것이다.
        let facts = read("a.ts", "import F, { g as h } from './f';\nexport default F;\nexport { h };\n");
        assert_eq!(facts.exports, vec![export("default", None, Some(("./f", "default"))), export("h", None, Some(("./f", "g")))]);
        // export default 뒤에 이름 없이 적은 값은 default 라는 이름의 정의다.
        let facts = read("a.ts", "function Page() {}\nexport default observer(Page);\n");
        assert_eq!(facts.exports, vec![export("default", Some("default"), None)]);
        let got: Vec<_> = facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str(), s.binding, s.line)).collect();
        assert_eq!(got, vec![("Page", "function", Some(Binding::Module), 1), ("default", "variable", Some(Binding::Module), 2)]);
        let facts = read("a.ts", "export default function () {}\n");
        assert_eq!(facts.symbols.iter().map(|s| (s.name.as_str(), s.kind.as_str())).collect::<Vec<_>>(), vec![("default", "function")]);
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
    fn 파이썬_파일을_읽는다() {
        let facts = read("pkg/a.py", PY);
        assert!(!facts.unreadable);
        // 클래스 몸통의 함수는 메서드다. 조건문 안에 적은 것(late)도 그 클래스의 멤버다. 인스턴스로도 클래스 이름으로도 부를 수 있어 묶인 곳이 Shared 다.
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
        // 부모는 적은 차례를 함께 적는다. 속성의 타입은 적은 타입(limit), 처음 담은 이름의 타입(repo), 처음 담은 호출이 돌려주는 타입(made), cls 에 담은 값(shared)에서 읽는다.
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str(), t.rank)).collect();
        assert_eq!(
            typed,
            vec![("Child", "", "Base", 1), ("Child", "", "Other", 2), ("Child", "limit", "int", 0), ("Child", "made", "Base", 0), ("Child", "repo", "Repo", 0), ("Child", "shared", "Base", 0)]
        );
        let call = |line: usize, name: &str| facts.calls.iter().find(|c| c.line == line && c.name == name).unwrap();
        // super() 는 첫 부모다. Optional[T] 는 T 이고 점으로 적은 타입은 적힌 그대로 둔다.
        assert_eq!(call(13, "run").via.as_deref(), Some("Base"));
        assert_eq!(call(16, "save").via.as_deref(), Some("Repo"));
        assert_eq!(call(17, "serve").via.as_deref(), Some("pkg.app.Flask"));
        // 함수 안에서 가져온 이름도 가져온 이름이다. 이 파일에서 정해지지 않는다.
        assert_eq!((call(29, "helper").lexical, call(29, "helper").target), (true, None));
        // import a.b 뒤의 a.b.f() 는 대상이 a.b 다.
        assert_eq!(call(31, "Flask").receiver.as_deref(), Some("app"));
        assert_eq!(call(32, "join").receiver.as_deref(), Some("os.path"));
        assert_eq!((call(33, "save").via.as_deref(), call(33, "save").field.as_deref()), (Some("Child"), Some("repo")));
        // with f() as x 의 x 는 f() 가 돌려준 값의 __enter__() 가 돌려준 값이다.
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
                // import os.path 는 os 를 묶는다. os.path.join() 을 따라가려고 os.path 와 그 안의 join 을 가져온 것으로 덧붙인다.
                import("os", "*", "os"),
                import("os.path", "*", "os.path"),
                import("os.path", "join", "os.path.join"),
                import("pkg", "*", ""),
                import("pkg.app", "*", "app"),
                import("pkg.app", "Flask", "app.Flask"),
            ]
        );
        // 모듈에 적은 이름은 모두 내보내는 이름이다. 가져온 이름도 그렇다. 함수 안에서 가져온 이름(helper)은 아니다.
        let exported: Vec<_> = facts.exports.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(exported, vec!["*", "Base", "Child", "app", "make", "one", "os", "second", "sibling", "top"]);
        assert!(read("a.py", "def broken(:\n").unreadable);

        // 타입을 적은 속성은 적은 타입을 따른다. 담은 값의 타입은 쓰지 않는다. 적은 곳이 없으면 담은 값마다 적는다.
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
    fn go_파일을_읽는다() {
        let facts = read("pkg/a.go", GO);
        assert!(!facts.unreadable);
        // 메서드의 주인은 리시버에 적은 타입의 이름이다. 포인터와 타입 인자는 벗긴다. 인터페이스에 적힌 메서드의 주인은 그 인터페이스다.
        // 괄호로 묶지 않은 선언은 키워드가 선 줄부터고, 묶은 선언은 그 안의 한 줄씩이다. 함수 안의 변수는 함수 리터럴을 바로 담은 것만 정의다.
        // 함수 리터럴 하나만 담은 변수는 함수고(walk), 여럿 가운데 하나로 담은 변수는 변수다(run).
        // 묶인 곳은 패키지 맨 바깥(module), 함수 안(local), 주인의 멤버(member)다. 메서드와 이름 붙인 인터페이스에 적힌 메서드가 멤버다.
        // 밑줄 하나로 적은 것은 정의가 아니다. 그 안의 호출은 호출하는 곳으로 남는다.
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
        // 반환 타입은 미리 선언된 이름(int, string)과 타입 매개변수(Get 의 T)라서 하나도 읽지 않는다. 패키지 맨 바깥의 타입만 자기 이름을 돌려준다. 별칭과 함수 안의 타입은 아니다.
        assert_eq!(facts.symbols.iter().filter_map(|s| Some((s.name.as_str(), s.returns.as_deref()?))).collect::<Vec<_>>(), [("Box", "Box"), ("Reader", "Reader")]);
        // 호출하는 곳의 열쇠는 (마지막 이름이 적힌 줄, 이름, 이름만으로 불렀나)다. defer 뒤의 호출, 괄호로 싼 선택 식, 타입 인자를 적은 호출이 자리다.
        // 원소를 부른 호출(fs[0](), handlers[c.index](c), c.handlers[i]()), 그 자리에서 부른 함수 리터럴, 호출이 돌려준 값을 부른 호출, 이름 없는 타입으로의 변환은 자리가 아니다.
        // 매개변수 f 를 부른 두 곳(29줄의 go f(), 30줄의 (f)())은 어느 정의인지 알 수 없어 남기지 않는다.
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
        // 이 파일의 정의를 이름만으로 부른 곳이 없어 이어진 호출도 없다. 대상이 이 파일에서 묶이지 않은 이름 하나면 적힌 그대로 적어 둔다. 패키지인지는 가리지 않는다.
        // 대상이 호출이면(42줄의 sh.Open(2) 가 돌려준 값을 거친 43줄의 Close) 그 호출을 값을 낸 호출로 적는다.
        assert!(facts.calls.iter().all(|c| c.target.is_none() && c.via.is_none()));
        let valued: Vec<_> = facts.calls.iter().filter_map(|c| Some((c.line, c.name.as_str(), facts.calls[c.value?].line, facts.calls[c.value?].name.as_str()))).collect();
        assert_eq!(valued, [(43, "Close", 42, "Open")]);
        let receiver = |line: usize, name: &str| facts.calls.iter().find(|c| c.line == line && c.name == name).unwrap().receiver.as_deref();
        assert_eq!((receiver(28, "Close"), receiver(31, "Open"), receiver(37, "Map"), receiver(42, "Open"), receiver(43, "Close")), (Some("sh"), None, Some("sh"), Some("sh"), None));
        let caller = |line: usize, name: &str| facts.calls.iter().find(|c| c.line == line && c.name == name).unwrap().caller.map(|at| facts.symbols[at].name.as_str());
        assert_eq!((caller(24, "len"), caller(34, "pick"), caller(51, "name")), (Some("Len"), Some("work"), None));

        // import 는 경로와, 적었을 때의 이름이다. 풀지 않는다.
        // 그 뒤에 경로가 빈 줄이 온다. 이 파일에서 묶이지 않은 이름을 이름만으로 부른 호출의 이름마다 하나고, 두 번 부른 name 도 한 줄이다.
        // 묶이지 않은 이름 하나를 거친 호출(fmt.Sprint, sh.Close, sh.Open, sh.Map)은 대상과 이름의 짝마다 하나다. 세 번 부른 sh.Close 도 한 줄이다.
        // 대상이 이름 하나가 아닌 호출(43줄의 Close)과 괄호로 싼 선택 식(31줄의 Open)은 대상을 읽지 않으므로 줄이 없다.
        let import = |spec: &str, local: &str| Import { spec: spec.into(), name: "*".into(), local: local.into() };
        let whole = [import("example.com/blank", "_"), import("example.com/dot", "."), import("example.com/shape", "sh"), import("fmt", "")];
        // 같은 패키지의 타입에 붙인 별칭(Alias = Box)은 그 타입을 별칭 이름으로 가져온 줄을 적는다.
        let through = [("Box", "Alias"), ("Close", "sh.Close"), ("Map", "sh.Map"), ("Open", "sh.Open"), ("Sprint", "fmt.Sprint")];
        let asked = through.into_iter().chain(["first", "len", "name", "pick"].map(|name| (name, name))).map(|(name, local)| Import { spec: String::new(), name: name.into(), local: local.into() });
        assert_eq!(facts.imports, whole.into_iter().chain(asked).collect::<Vec<_>>());
        // 내보내는 이름은 패키지 줄 하나(이름이 빈 글자고 값이 package 문의 이름)와, 패키지 맨 바깥의 정의마다 한 줄이다. 소문자로 시작해도 적는다.
        // 메서드, 함수 안의 정의, 밑줄 이름은 적지 않는다.
        let exports: Vec<_> = facts.exports.iter().map(|e| (e.name.as_str(), e.local.as_deref(), e.from.is_some())).collect();
        let named = ["Alias", "Box", "Reader", "kept", "more", "run", "stop", "table", "walk", "work"];
        assert_eq!(exports, [("", Some("p"), false)].into_iter().chain(named.map(|name| (name, Some(name), false))).collect::<Vec<_>>());
        // 적힌 타입은 Box 의 필드 v 한 줄이다. 타입 매개변수로 적어서 타입이 빈 글자다. 별칭 Alias 는 이름을 읽지 못한 조상 한 줄과, 가리키는 타입 Box 를 적은 줄이다.
        assert_eq!(go_typed(GO), [("Alias".to_string(), String::new(), String::new(), 0), ("Alias".to_string(), String::new(), "Box".to_string(), SAME), ("Box".to_string(), "v".to_string(), String::new(), 0)]);

        // 문법이 모르는 new(식)은 오류로 읽히지만 그 안의 호출은 읽는다.
        let facts = read("a.go", "package p\n\nvar a = &E{A: new(uint64(1)), B: new(x.Get()), C: new(uint64(i)), D: new(pkg.T(1))}\n");
        let sites: BTreeSet<_> = facts.calls.iter().map(|c| (c.name.as_str(), c.lexical)).collect();
        assert_eq!(sites, BTreeSet::from([("Get", false), ("T", false), ("new", true), ("uint64", true)]));
        assert_eq!(facts.calls.iter().filter(|c| c.name == "new").count(), 4);
    }

    /// 묶는 꼴마다 하나씩이다. 꼴마다 패키지의 함수 target 과 이름이 같은 것을 묶고, 그 범위에서 target 과 keep 을 부른다.
    /// 묶인 target 을 부른 곳은 남기지 않고, keep 을 부른 곳은 패키지의 함수 keep 으로 잇는다.
    #[test]
    fn go_의_이름은_범위_규칙으로_묶는다() {
        let forms = [
            ("매개변수", "func a(target func()) { target(); keep() }"),
            ("가변 매개변수", "func a(i int, target ...func()) { target[i](); keep() }"),
            ("리시버", "func (target T) m() { target(); keep() }"),
            ("이름 붙인 결과", "func a() (target func()) { target(); keep(); return }"),
            ("타입 매개변수", "func a[target any](x int) { _ = target(x); keep() }"),
            ("리시버에 적은 타입 인자", "func (b *Box[target]) m(x int) { _ = target(x); keep() }"),
            ("짧은 선언", "func a() { target := keep; target(); keep() }"),
            ("if 에 적은 짧은 선언", "func a() { if target := keep; true { target() } else { target(); keep() } }"),
            ("for 에 적은 짧은 선언", "func a() { for target := keep; ; { target(); keep() } }"),
            ("switch 에 적은 짧은 선언", "func a() { switch target := keep; { default: target(); keep() } }"),
            ("var", "func a() { var target = keep; target(); keep() }"),
            // Go 는 상수를 부르는 코드를 받지 않는다. 규칙이 이름을 묶는지만 본다.
            ("const", "func a() { const target = 1; target(); keep() }"),
            ("range", "func a(fs []func()) { for _, target := range fs { target(); keep() } }"),
            ("타입 스위치", "func a(x any) { switch target := x.(type) { case func(): target(); keep() } }"),
            ("받는 문", "func a(ch chan func()) { select { case target := <-ch: target(); keep() } }"),
            ("함수 리터럴의 매개변수", "var a = func(target func()) { target(); keep() }"),
        ];
        let linked = |facts: &Facts| -> Vec<(String, usize, Option<usize>)> { facts.calls.iter().map(|c| (c.name.clone(), c.line, c.target.map(|t| facts.symbols[t].line))).collect() };
        for (form, written) in forms {
            let facts = read("a.go", &format!("package p\n\nfunc target() {{}}\nfunc keep() {{}}\ntype T func()\ntype Box[K any] struct{{}}\n{written}\n"));
            assert!(!facts.unreadable, "{form}");
            assert_eq!(linked(&facts), [("keep".to_string(), 7, Some(4))], "{form}");
            // 이 파일에서 묶인 이름(안쪽에서 묶은 target, 이 파일이 정의한 keep)은 패키지에서 찾지 않는다.
            assert_eq!(facts.imports, [], "{form}");
        }

        // 묶지 않는 꼴. = 로 적은 range 와 받는 문은 이미 있는 변수에 담는다.
        // 함수 타입과 인터페이스에 적은 매개변수 이름, 타입 선언의 타입 매개변수는 그 선언 밖에서 보이지 않는다.
        let facts = read(
            "a.go",
            "package p\n\nvar target func()\ntype Fn func(target int)\ntype I interface{ M(target int) }\ntype Box[target any] struct{}\nvar cb func(target int)\n\
             func a(fs []func(), ch chan func(), g func(target int)) {\n\tfor _, target = range fs {\n\t\ttarget()\n\t}\n\tselect {\n\tcase target = <-ch:\n\t\ttarget()\n\t}\n\ttarget()\n}\n",
        );
        assert!(!facts.unreadable);
        assert_eq!(linked(&facts), [10, 14, 16].map(|line| ("target".to_string(), line, Some(3))));

        // 안쪽에서 다시 묶은 이름은 그 범위 안에서만 패키지의 함수를 가린다. 함수 리터럴을 담은 지역 변수와 함수 안에 적은 타입은 정의라서 그 정의로 잇는다.
        let facts = read(
            "a.go",
            "package p\n\nfunc target() {}\nfunc a() {\n\t{\n\t\ttarget := 1\n\t\ttarget()\n\t}\n\ttarget()\n\tf := func(target func()) {\n\t\ttarget()\n\t}\n\tf(target)\n\
             \ttwice := func() {}\n\ttwice()\n\ttype celsius float64\n\t_ = celsius(1)\n}\nfunc b() { target(); twice() }\n",
        );
        assert!(!facts.unreadable);
        let want = [("target", 9, Some(3)), ("f", 13, Some(10)), ("twice", 15, Some(14)), ("celsius", 17, Some(16)), ("target", 19, Some(3)), ("twice", 19, None)];
        assert_eq!(linked(&facts), want.map(|(name, line, to)| (name.to_string(), line, to)));
        // 19줄의 twice 는 a 안의 변수가 보이지 않는 자리라 묶이지 않았다. 그 이름만 패키지에서 찾는다. 15줄의 twice 는 묶였지만 이름마다 한 줄이라 줄은 하나다.
        assert_eq!(facts.imports, [Import { spec: String::new(), name: "twice".into(), local: "twice".into() }]);

        // 함수 안에서 선언한 변수는 그 선언이 끝난 뒤부터 보인다. 선언 안이나 그 앞에서 부른 같은 이름은 패키지의 함수고, 뒤에서 부른 것은 그 변수라 남지 않는다.
        // 5줄은 선언 앞, 6줄과 19줄은 선언의 오른쪽, 10줄은 선언에 담은 함수 리터럴 안, 14줄은 range 의 오른쪽, 29줄은 타입을 묻는 식, 34줄은 받는 문의 오른쪽이다.
        // if 에 적은 선언은 조건과 몸통에서 보이고(23줄에 남는 것은 선언의 오른쪽 하나다) if 가 끝나면 보이지 않는다(26줄).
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
        // 선언의 오른쪽에 적은 대상(log := log.New())은 아직 묶이지 않은 이름이라 적는다. 선언 뒤의 대상은 그 변수라 적지 않는다.
        let receivers: Vec<_> = facts.calls.iter().filter(|c| !c.lexical).map(|c| (c.line, c.receiver.as_deref())).collect();
        assert_eq!(receivers, [(39, Some("log")), (40, None)]);
        // 묶이지 않은 대상을 거친 호출(log.New)만 그 대상의 패키지에서 찾으라고 적는다. 선언 뒤의 log.Print 는 변수 log 의 메서드라 적지 않는다.
        // 그 대상의 이름(log)도 적는다. 이 파일이 가져온 패키지의 이름이 아니라서 같은 패키지의 다른 파일이 선언한 변수일 수 있다.
        let through = |name: &str, local: &str| Import { spec: String::new(), name: name.into(), local: local.into() };
        assert_eq!(facts.imports, [through("New", "log.New"), through("log", "log")]);

        // 대상이 이 파일에서 묶인 이름이면(리시버, 매개변수) 대상의 이름을 적지 않는다. 가져온 패키지의 이름은 묶이지 않으므로 적는다.
        let facts = read("a.go", "package p\n\nimport \"fmt\"\n\ntype Box struct{}\n\nfunc (b *Box) Get(c *Box) { b.Get(c); c.Get(b); fmt.Print() }\n");
        let receivers: Vec<_> = facts.calls.iter().map(|c| (c.name.as_str(), c.receiver.as_deref(), c.target)).collect();
        assert_eq!(receivers, [("Get", None, None), ("Get", None, None), ("Print", Some("fmt"), None)]);
        assert_eq!(facts.imports, [Import { spec: "fmt".into(), name: "*".into(), local: String::new() }, through("Print", "fmt.Print")]);

        // p.X 줄은 대상이 이 파일 어디에도 묶이지 않은 이름일 때만 적는다. 가져온 패키지(q, alias)와 이 파일이 모르는 이름(far)이 그렇다. far 가 무엇인지는 색인이 가린다.
        // 리시버(recv), 매개변수(param), 이 파일 맨 바깥의 변수(held), 지역 변수(local, v), range 변수(each)를 거친 호출에는 줄이 없다.
        // 블록에서 q 를 선언한 뒤의 q.I 도 그 변수의 메서드라 줄이 없다. 두 번 부른 q.A 는 한 줄이다.
        // 리시버와 매개변수에 적은 타입 T 는 이 파일이 정의하지 않아 패키지에서 찾는다. 그 이름을 거친 호출(recv.D, param.E)이 있어서다.
        let facts = read(
            "a.go",
            "package p\n\nimport (\n\t\"example.com/q\"\n\talias \"example.com/r\"\n)\n\nvar held T\n\nfunc (recv T) m(param T, xs []T) {\n\tq.A()\n\tq.A()\n\talias.B()\n\tfar.C()\n\trecv.D()\n\tparam.E()\n\theld.F()\n\
             \tlocal := q.G()\n\tlocal.H()\n\tq := 1\n\tq.I()\n\tvar v T\n\tv.J()\n\tfor _, each := range xs {\n\t\teach.K()\n\t}\n}\n",
        );
        assert!(!facts.unreadable);
        assert_eq!(facts.calls.iter().map(|c| c.name.as_str()).collect::<String>(), "AABCDEFGHIJK");
        let asked: Vec<_> = facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| (import.name.as_str(), import.local.as_str())).collect();
        // 이 파일이 모르는 대상 이름(far)은 그 이름도 패키지에서 찾는다. 같은 패키지의 다른 파일이 선언한 변수일 수 있다. 가져온 패키지의 이름(q, alias)은 찾지 않는다.
        assert_eq!(asked, [("A", "q.A"), ("B", "alias.B"), ("C", "far.C"), ("G", "q.G"), ("T", "T"), ("far", "far")]);

        // 이름 붙인 인터페이스에 적힌 메서드는 그 타입의 멤버다. 함수 안에 적은 인터페이스도 같다. 이름 없는 인터페이스의 메서드는 이름으로 찾아갈 수 없다.
        let facts = read("a.go", "package p\n\ntype R interface{ Read() }\ntype S struct{ r interface{ Skip() } }\nfunc a(w interface{ Write() }) {\n\ttype L interface{ Len() }\n}\n");
        let methods: Vec<_> = facts.symbols.iter().filter(|s| s.kind == "method").map(|s| (s.name.as_str(), s.container.as_deref(), s.binding)).collect();
        assert_eq!(methods, [("Read", Some("R"), Some(Binding::Member)), ("Skip", Some("S"), None), ("Write", Some("a"), None), ("Len", Some("L"), Some(Binding::Member))]);
    }

    /// 리시버와 매개변수에 적힌 타입은 그 이름을 거친 호출의 via 다. 이 파일이 정의하지 않은 타입 이름은 패키지에서 찾으라고 경로가 빈 import 로 적는다.
    #[test]
    fn go_의_리시버와_매개변수에_적힌_타입을_읽는다() {
        // (호출 이름, via) 와 경로가 빈 import 의 (가져오는 이름, 이 파일 안의 이름).
        let seen = |name: &str, source: &str| {
            let facts = read(name, source);
            assert!(!facts.unreadable, "{source}");
            let vias: Vec<(String, Option<String>)> = facts.calls.iter().map(|call| (call.name.clone(), call.via.clone())).collect();
            let asked: Vec<(String, String)> = facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| (import.name.clone(), import.local.clone())).collect();
            (vias, asked)
        };
        let pair = |name: &str, local: &str| (name.to_string(), local.to_string());
        let via = |name: &str, of: Option<&str>| (name.to_string(), of.map(str::to_string));
        // 적은 꼴마다 리시버와 매개변수에 한 번씩이다. 포인터 한 겹과 타입 인자는 벗기고, 다른 패키지의 타입은 적힌 그대로다.
        // 슬라이스, 배열, 맵, 채널, 함수 타입, 포인터의 포인터, 가변 매개변수의 값에는 T 의 메서드가 없다.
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
            // 이 파일이 정의한 타입은 패키지에서 찾지 않는다. 다른 패키지의 타입은 이 파일에 같은 이름이 있어도 찾는다.
            let source = format!("package p\n\ntype T struct{{}}\n\nfunc (x {written}) m(y {written}) {{ x.Do(); y.Do() }}\n");
            assert_eq!(seen("a.go", &source), (vec![via("Do", read_as); 2], want.into_iter().filter(|(_, local)| local.contains('.')).collect()), "{source}");
        }
        assert_eq!(seen("a.go", "package p\n\nfunc f(i int, xs ...T) { xs.Do() }\n"), (vec![via("Do", None)], vec![]));

        // 묶어 적은 이름(a, b T)은 저마다 그 타입이다. 이름 붙인 결과도 매개변수와 같은 마디다. 함수 리터럴의 매개변수도 읽는다.
        // 타입 이름의 줄은 그 이름을 거친 호출이 있을 때만 적는다(V 는 없다). 메서드의 주인은 호출이 없어도 적는다(W).
        let (vias, asked) = seen(
            "a.go",
            "package p\n\nfunc f(a, b T, c *U, d V) (r q.R) {\n\ta.A()\n\tb.B()\n\tc.C()\n\tr.D()\n\tg := func(e T) { e.E() }\n\tg(a)\n\treturn\n}\nfunc (w *W) m() {}\n",
        );
        assert_eq!(vias, [via("A", Some("T")), via("B", Some("T")), via("C", Some("U")), via("D", Some("q.R")), via("E", Some("T")), via("g", None)]);
        assert_eq!(asked, [pair("R", "q.R"), pair("T", "T"), pair("U", "U"), pair("W", "W")]);

        // 타입 매개변수와 함수 안에서 선언한 타입은 패키지의 같은 이름을 가린다. 그 이름으로 적은 타입은 읽지 않는다.
        // 리시버의 타입에 적은 타입 인자(Box[T] 의 T)도 그 메서드의 타입 매개변수다. 가리지 않는 자리(h 의 매개변수)에서는 읽는다.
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
            // 함수 안에서 부른 T{} 는 호출이 아니다. T 를 이 파일이 정의하지 않았으면 h 의 매개변수에 적은 T 만 패키지에서 찾는다.
            assert_eq!(asked, if defined.is_empty() { vec![pair("T", "T")] } else { vec![] }, "{defined}");
        }

        // 매개변수나 리시버의 이름이 타입 이름과 같아도 그 타입을 읽는다. 타입을 적는 자리의 그 이름은 값이 아니라 패키지의 타입이다.
        let (vias, asked) = seen("a.go", "package p\n\ntype kv struct{}\n\nfunc (kv *kv) put(client client) {\n\tkv.Do()\n\tclient.Get()\n}\n");
        assert_eq!(vias, [via("Do", Some("kv")), via("Get", Some("client"))]);
        assert_eq!(asked, [pair("client", "client")]);

        // 몸통 맨 바깥에서 := 의 왼쪽에 다시 적은 매개변수는 새 변수가 아니라 그 매개변수다. 타입도 매개변수에 적힌 그대로다.
        // 안쪽 블록이나 if 에서 같은 이름으로 선언한 것은 새 변수고, 그 범위가 끝나면 다시 매개변수다.
        let (vias, _) = seen("a.go", "package p\n\nfunc f(x T) {\n\tx.A()\n\tx, err := x.B()\n\tx.C()\n\t{\n\t\tvar x = 1\n\t\tx.D()\n\t}\n\tif x := 1; x > 0 {\n\t\tx.E()\n\t}\n\tx.F()\n}\n");
        assert_eq!(vias, [via("A", Some("T")), via("B", Some("T")), via("C", Some("T")), via("D", None), via("E", None), via("F", Some("T"))]);

        // 메서드의 주인은 이 파일이 그 타입을 정의하지 않았을 때만 패키지에서 찾는다. 함수 안에서 선언한 인터페이스에 적힌 메서드의 주인은 찾지 않는다.
        let methods = "package p\n\ntype Here struct{}\n\nfunc (h Here) A() {}\nfunc (t *There) B() {}\nfunc (t There) C() {}\nfunc (g Gen[K]) D() {}\nfunc f() {\n\ttype L interface{ Len() }\n}\n";
        assert_eq!(seen("pkg/x.go", methods).1, [pair("Gen", "Gen"), pair("There", "There")]);
        // 색인이 읽는 빌드가 엮지 않는 파일은 타입 이름도 메서드의 주인도 찾지 않는다. 그 파일의 메서드로 돌아오는 길이 없어 다른 파일의 호출이 그 메서드로 이어지지 않는다.
        let used = "package p\n\nfunc (t *There) B(u U) { u.Do(); t.B(u) }\n";
        assert_eq!(seen("pkg/x_linux.go", used), (vec![via("Do", Some("U")), via("B", Some("There"))], vec![pair("There", "There"), pair("U", "U")]));
        assert_eq!(seen("pkg/x_windows.go", used), (vec![via("Do", Some("U")), via("B", Some("There"))], vec![]));
    }

    /// Go 파일 하나에서 호출마다 (이름, via, 대상인 값을 낸 호출의 이름)과, 경로가 빈 import 의 이 파일 안의 이름을 읽는다.
    #[allow(clippy::type_complexity)]
    fn go_calls(source: &str) -> (Vec<(String, Option<String>, Option<String>)>, Vec<String>) {
        let facts = read("a.go", source);
        assert!(!facts.unreadable, "{source}");
        let calls = facts.calls.iter().map(|call| (call.name.clone(), call.via.clone(), call.value.map(|value| facts.calls[value].name.clone()))).collect();
        (calls, facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| import.local.clone()).collect())
    }

    /// 함수 안에서 선언한 변수에 적힌 타입은 그 이름을 거친 호출의 via 다. `var x T` 와, := 로 담은 리터럴, 주소를 뗀 리터럴, new, 타입 단언에 적힌 타입을 읽는다.
    #[test]
    fn go_의_함수_안에서_선언한_변수에_적힌_타입을_읽는다() {
        // 호출마다 (이름, via).
        let vias = |source: &str| go_calls(source).0.into_iter().filter(|call| call.0 != "new").map(|(name, via, _)| (name, via)).collect::<Vec<_>>();
        let via = |name: &str, of: Option<&str>| (name.to_string(), of.map(str::to_string));
        let body = |written: &str| format!("package p\n\nfunc f(y any) {{\n\t{written}\n\tx.Do()\n}}\n");
        // 타입을 적는 꼴마다 읽는 이름. 포인터 한 겹과 타입 인자는 벗기고, 다른 패키지의 타입은 적힌 그대로다.
        let named = [("T", "T"), ("q.T", "q.T"), ("T[int]", "T"), ("q.T[int]", "q.T")];
        let pointed = [("*T", "T"), ("*q.T", "q.T"), ("*T[int]", "T")];
        for (written, of) in named.into_iter().chain(pointed) {
            // var 는 값을 같이 적어도, 괄호로 묶어도, 한 줄에 이름이 여럿이어도 적힌 타입이다. 타입 단언은 둘째 이름이 있어도 첫 이름이 그 타입이다.
            let forms = [format!("var x {written}"), format!("var x {written} = make()"), format!("var (\n\t\tw int\n\t\tx {written}\n\t)"), format!("var w, x {written}"), format!("x := y.({written})"), format!("x, ok := y.({written})")];
            for form in forms {
                assert_eq!(vias(&body(&form)).last(), Some(&via("Do", Some(of))), "{form}");
                // 이 파일이 정의하지 않은 타입 이름은 패키지에서 찾으라고 적는다.
                assert!(go_calls(&body(&form)).1.contains(&of.to_string()), "{form}");
            }
        }
        for (written, of) in named {
            // var 로 선언하며 담은 값도 같다. 괄호로 묶어도 같다.
            let declared = [format!("var x = {written}{{}}"), format!("var x = &{written}{{A: 1}}"), format!("var x = new({written})"), format!("var (\n\t\tw = 1\n\t\tx = &{written}{{}}\n\t)")];
            for form in [format!("x := {written}{{}}"), format!("x := {written}{{A: 1}}"), format!("x := &{written}{{}}"), format!("x := new({written})")].into_iter().chain(declared) {
                assert_eq!(vias(&body(&form)).last(), Some(&via("Do", Some(of))), "{form}");
                assert!(go_calls(&body(&form)).1.contains(&of.to_string()), "{form}");
            }
        }
        // 읽지 않는 꼴. 슬라이스, 배열, 맵, 이름 없는 구조체의 리터럴, make, 변환, new(*T), 포인터의 포인터, 값 둘을 한 줄에 담은 것, 타입을 여럿 적은 case, 타입을 적지 않은 var 다.
        let unread = [
            "x := []T{}", "x := [2]T{}", "x := [...]T{}", "x := map[string]T{}", "x := struct{}{}", "x := &[]T{}", "x := make([]T, 1)", "x := T(y)", "x := new(*T)", "x := new([]T)",
            "var x **T", "var x []T", "var x func() T", "x := y.([]T)", "x := y.(**T)", "x, w := T{}, T{}", "w, x := T{}, T{}", "var x = 1", "x := y", "x := *y.(*T)",
            "var x = []T{}", "var x = &[]T{}", "var x = new(*T)", "var x, w = T{}, T{}", "var w, x = T{}, T{}", "var x = y.(T)",
        ];
        for form in unread {
            assert_eq!(vias(&body(form)).last(), Some(&via("Do", None)), "{form}");
        }
        assert_eq!(vias("package p\n\nfunc f(y any) {\n\tswitch x := y.(type) {\n\tcase T, U:\n\t\tx.Do()\n\t}\n}\n"), [via("Do", None)]);
        // 타입 사이에 주석이 낀 case 도 타입을 여럿 적은 것이다. 주석 뒤에 쌍점이 오는 꼴은 읽지 않고 둔다.
        for written in ["case T /* c */, U:", "case T, /* c */ U:", "case T /* c */ :", "case /* c */ T, U:", "case interface{ Do() } /* c */, U:"] {
            assert_eq!(vias(&format!("package p\n\nfunc f(y any) {{\n\tswitch x := y.(type) {{\n\t{written}\n\t\tx.Do()\n\t}}\n}}\n")), [via("Do", None)], "{written}");
            assert_eq!(read("a.go", &format!("package p\n\nfunc f(y any) {{\n\tswitch x := y.(type) {{\n\t{written}\n\t\tx.Do()\n\t}}\n}}\n")).calls.pop().and_then(|call| call.target), None, "{written}");
        }

        // 타입은 선언에서만 정해진다. 뒤에 다른 값을 담아도 그대로다. 같은 범위에서 := 의 왼쪽에 다시 적은 이름도 새 변수가 아니다.
        assert_eq!(vias(&body("var x I\n\tx = T{}\n\tx = new(T)")), [via("Do", Some("I"))]);
        assert_eq!(vias(&body("x := T{}\n\tx, ok := y.(*U)")), [via("Do", Some("T"))]);
        // 안쪽 범위에서 다시 선언한 이름은 그 선언 뒤부터 그 범위 끝까지 안쪽의 것이다. 그 앞과 범위 밖에서는 바깥의 것이다.
        let nested = "package p\n\nfunc f(y any) {\n\tx := T{}\n\tx.A()\n\t{\n\t\tx.B()\n\t\tx := &U{}\n\t\tx.C()\n\t}\n\tx.D()\n\tif x, ok := y.(*V); ok {\n\t\tx.E()\n\t} else {\n\t\tx.F()\n\t}\n\tx.G()\n\tgo func() {\n\t\tx.H()\n\t\tvar x W\n\t\tx.I()\n\t}()\n}\n";
        let want = [("A", "T"), ("B", "T"), ("C", "U"), ("D", "T"), ("E", "V"), ("F", "V"), ("G", "T"), ("H", "T"), ("I", "W")];
        assert_eq!(vias(nested), want.map(|(name, of)| via(name, Some(of))));
        // 타입 매개변수와 함수 안에서 선언한 타입은 패키지의 같은 이름을 가린다. 그 이름으로 적은 타입은 읽지 않고 패키지에서 찾지도 않는다.
        for hidden in ["func f[T any](y any) {", "func (b *Box[T]) f(y any) {", "func f(y any) {\n\ttype T struct{}"] {
            for form in ["var x T", "var x *T", "x := T{}", "x := &T{}", "x := new(T)", "x := y.(T)", "x, ok := y.(*T)"] {
                let (calls, asked) = go_calls(&format!("package p\n\n{hidden}\n\t{form}\n\tx.Do()\n}}\n"));
                assert_eq!(calls.last().map(|call| call.1.as_deref()), Some(None), "{hidden} {form}");
                assert!(!asked.contains(&"T".to_string()), "{hidden} {form}");
            }
        }
        // 변수 이름이 타입 이름과 같아도 그 타입을 읽는다. 선언의 오른쪽에 적은 이름은 아직 그 변수가 아니다.
        assert_eq!(vias(&body("client := client{}\n\tclient.Get()\n\tx := &client")), [via("Get", Some("client")), via("Do", None)]);
    }

    /// 함수, 메서드, 인터페이스에 적힌 메서드가 돌려주는 첫 값의 타입을 정의에 적는다. 이 파일이 정의하지 않은 타입 이름은 패키지에서 찾으라고 적는다.
    #[test]
    fn go_의_함수와_메서드가_돌려주는_첫_값의_타입을_읽는다() {
        // 정의마다 (이름, 반환 타입)과, 경로가 빈 import 의 이 파일 안의 이름.
        let seen = |name: &str, source: &str| {
            let facts = read(name, source);
            assert!(!facts.unreadable, "{source}");
            let returns: Vec<(String, Option<String>)> = facts.symbols.iter().filter(|symbol| symbol.kind != "type" && symbol.kind != "interface").map(|symbol| (symbol.name.clone(), symbol.returns.clone())).collect();
            (returns, facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| import.local.clone()).collect::<Vec<_>>())
        };
        let gives = |name: &str, of: Option<&str>| (name.to_string(), of.map(str::to_string));
        // 결과를 적는 꼴마다 읽는 이름. 포인터 한 겹과 타입 인자는 벗기고, 다른 패키지의 타입은 적힌 그대로다. 읽지 않는 꼴은 매개변수와 같다.
        // 미리 선언된 타입 이름은 읽지 않는다.
        let forms = [
            ("T", Some("T")), ("*T", Some("T")), ("q.T", Some("q.T")), ("*q.T", Some("q.T")), ("T[int]", Some("T")), ("*T[int]", Some("T")), ("q.T[int]", Some("q.T")),
            ("func() T", None), ("**T", None), ("*[]T", None), ("error", None), ("string", None), ("*int", None), ("any", None),
            // 그릇은 적힌 글자 그대로다. 패키지에서 찾는 것은 원소의 이름이다.
            ("[]T", Some("[]T")), ("[2]T", Some("[2]T")), ("map[string]T", Some("map[string]T")), ("chan T", Some("chan T")),
        ];
        for (written, read_as) in forms {
            // 결과가 하나일 때, 여럿일 때의 첫 결과, 이름 붙인 결과, 이름을 묶어 적은 결과다. 함수, 메서드, 인터페이스에 적힌 메서드에 한 번씩이다.
            for result in [written.to_string(), format!("({written}, error)"), format!("(x {written}, err error)"), format!("(a, b {written})"), format!("({written})")] {
                let source = format!("package p\n\nfunc f() {result} {{ return }}\nfunc (r R) m(i int) {result} {{ return }}\ntype I interface {{\n\tn() {result}\n}}\n");
                let (returns, asked) = seen("a.go", &source);
                assert_eq!(returns, [gives("f", read_as), gives("m", read_as), gives("n", read_as)], "{result}");
                // 반환 타입의 이름과 메서드의 주인을 패키지에서 찾는다. 빌드에서 빠지는 파일은 찾지 않는다.
                assert_eq!(asked, [Some("R"), read_as.and_then(|of| of.rsplit([']', ' ']).next())].into_iter().flatten().collect::<Vec<_>>(), "{result}");
                assert_eq!(seen("a_windows.go", &source), (returns, vec![]), "{result}");
            }
            // 둘째 결과는 읽지 않는다.
            assert_eq!(seen("a.go", &format!("package p\n\nfunc f() (error, {written}) {{ return }}\n")), (vec![gives("f", None)], vec![]), "{written}");
        }
        // 결과가 없는 함수와 매개변수에 적은 함수 타입의 결과는 그 정의의 반환 타입이 아니다. 이름 하나에 담은 함수 리터럴은 적힌 첫 결과를 읽는다. 이 파일이 정의한 타입은 패키지에서 찾지 않는다.
        let source = "package p\n\ntype T struct{}\ntype F func() *T\n\nfunc f() {}\nfunc g() *T { return nil }\nvar h = func() *T { return nil }\nfunc k(cb func() *T) {\n\tl := func() *T { return nil }\n\tl()\n}\n";
        assert_eq!(seen("a.go", source), (vec![gives("f", None), gives("g", Some("T")), gives("h", Some("T")), gives("k", None), gives("l", Some("T"))], vec![]));
        // 타입 매개변수와 함수 안에서 선언한 타입은 패키지의 같은 이름을 가린다. 그 이름으로 적은 반환 타입은 읽지 않고 패키지에서 찾지도 않는다.
        // 리시버의 타입에 적은 타입 인자와 타입 선언의 타입 매개변수도 같다. 가리지 않는 자리(plain)에서는 읽는다.
        let hidden = "package p\n\ntype Box[K any] struct{}\ntype Seq[T any] interface {\n\tAt() T\n\tSelf() Seq[T]\n}\n\
            func a[T any]() (z T) { return }\nfunc b[T any]() (*T, error) { return nil, nil }\nfunc (x *Box[T]) Get() (z T) { return }\nfunc (x *Box[T]) Own() *Box[T] { return x }\n\
            func local() T {\n\ttype T struct{}\n\treturn T{}\n}\nfunc plain() T { return T{} }\n";
        let want = [("At", None), ("Self", Some("Seq")), ("a", None), ("b", None), ("Get", None), ("Own", Some("Box")), ("local", None), ("plain", Some("T"))];
        assert_eq!(seen("a.go", hidden), (want.map(|(name, of)| gives(name, of)).to_vec(), vec!["T".to_string()]));
    }

    /// 호출 하나로 선언한 변수와 호출이 돌려준 값을 바로 거친 호출은, 그 값을 낸 호출을 적어 둔다. 타입은 질의할 때 그 호출이 이어진 정의의 반환 타입에서 온다.
    #[test]
    fn go_의_호출로_선언한_변수는_그_호출이_돌려준_첫_값이다() {
        // 마지막 호출의 (이름, via, 값을 낸 호출의 이름).
        let last = |written: &str| go_calls(&format!("package p\n\nfunc h(y T, cb func() *T, s struct{{ f func() *T }}) {{\n\t{written}\n}}\n")).0.pop().unwrap();
        let call = |name: &str, via: Option<&str>, value: Option<&str>| (name.to_string(), via.map(str::to_string), value.map(str::to_string));
        // 왼쪽의 첫 이름이 호출이 돌려준 첫 값이다. 이름만으로 부른 호출, 패키지 이름을 거친 호출, 값의 메서드를 부른 호출, 타입 인자를 적은 호출이 값을 낸다.
        let valued = [
            ("x := f()\n\tx.Do()", "f"), ("x, err := f()\n\tx.Do()", "f"), ("var x = f()\n\tx.Do()", "f"), ("var x, err = f()\n\tx.Do()", "f"), ("var (\n\t\tx = f()\n\t)\n\tx.Do()", "f"),
            ("x := q.F()\n\tx.Do()", "F"), ("x, _ := y.M(1)\n\tx.Do()", "M"), ("x := f[int, string]()\n\tx.Do()", "f"), ("if x, err := f(); err == nil {\n\t\tx.Do()\n\t}", "f"),
            // 호출이 돌려준 값을 바로 거친 호출. 사슬은 앞의 호출부터 차례로 값을 낸다.
            ("f().Do()", "f"), ("q.F().Do()", "F"), ("y.M().Do()", "M"), ("f().M().Do()", "M"), ("x := f().M()\n\tx.Do()", "M"), ("x := s.f()\n\tx.Do()", "f"),
        ];
        for (written, from) in valued {
            assert_eq!(last(written), call("Do", None, Some(from)), "{written}");
        }
        // 값을 낸 호출이 값의 메서드면 그 호출에 대상의 타입이 적혀 있다. 사슬의 가운데 호출은 앞 호출을 값으로 적는다.
        let (calls, asked) = go_calls("package p\n\nfunc h(y T) {\n\tx := y.M()\n\tx.N().Do()\n\tq.F().Do()\n\tg().Do()\n}\n");
        assert_eq!(calls, [call("M", Some("T"), None), call("N", None, Some("M")), call("Do", None, Some("N")), call("F", None, None), call("Do", None, Some("F")), call("g", None, None), call("Do", None, Some("g"))]);
        // 값을 거친 호출은 패키지에서 찾으라는 줄을 적지 않는다. 값을 낸 호출(q.F, g), 타입 이름(T), 가져오지 않은 대상 이름(q)의 줄만 있다.
        assert_eq!(asked, ["q.F", "T", "g", "q"]);
        // 읽지 않는 꼴. 둘째 이름, 값을 둘 적은 선언, 괄호로 싼 호출, 주소를 따라간 호출, 호출이 돌려준 함수를 부른 값이다.
        let unread = ["_, x := f()", "a, x := f()", "var a, x = f()", "x, a := f(), g()", "x := (f())", "x := *f()", "x := f()()", "x := &f().v"];
        for written in unread {
            assert_eq!(last(&format!("{written}\n\tx.Do()")), call("Do", None, None), "{written}");
        }
        assert_eq!((last("(f()).Do()"), last("(*f()).Do()"), last("f()().Do()")), (call("Do", None, None), call("Do", None, None), call("Do", None, None)));
        // 타입은 선언에서만 정해진다. 타입을 적은 선언은 값을 같이 적어도 적힌 타입이고, 뒤에 호출의 값을 담아도 그대로다.
        for written in ["var x I = f()", "var x I\n\tx = f()", "var x I\n\tx, err = f()", "x := I{}\n\tx = f()"] {
            assert_eq!(last(&format!("{written}\n\tx.Do()")), call("Do", Some("I"), None), "{written}");
        }
        assert_eq!(last("var x []T = f()\n\tx.Do()"), call("Do", None, None), "읽지 못한 타입을 적은 선언도 호출의 값을 따르지 않는다");
        // 안쪽 범위에서 값을 담는 것도 선언이 아니다. 그 범위 안에서도 바깥에서 선언한 변수 그대로다.
        let inner = go_calls("package p\n\nfunc h() {\n\tvar x I\n\ty := g()\n\tif true {\n\t\tx = f()\n\t\ty = f()\n\t\tx.A()\n\t\ty.B()\n\t}\n}\n").0;
        assert_eq!(inner[inner.len() - 2..], [call("A", Some("I"), None), call("B", None, Some("g"))]);
        assert_eq!(last("var x any\n\tx = f()\n\tx.Do()"), call("Do", Some("any"), None));
        // 매개변수, 지역 변수, 함수 타입 필드에 든 함수를 부른 값은 패키지의 같은 이름 함수가 낸 값이 아니다.
        // 매개변수와 지역 변수를 부른 호출은 남지 않아 값을 낸 호출이 없다. 필드를 부른 호출은 남지만 이름만으로 부른 호출이 아니라서 패키지의 함수로 이어지지 않는다.
        // 함수 타입을 적은 매개변수를 부른 값은 그 타입에 적힌 첫 결과다. 필드나 메서드를 담은 변수를 부른 값은 읽지 않는다.
        for (param, written, via) in [("cb", "x := cb()", Some("T")), ("fn", "cb := y.Get\n\tx := cb()", None), ("fn", "var cb = y.Get\n\tx, err := cb()", None)] {
            let (calls, asked) = go_calls(&format!("package p\n\nfunc cb() *U {{ return nil }}\nfunc h(y T, {param} func() *T) {{\n\t{written}\n\tx.Do()\n}}\n"));
            assert_eq!((calls.last(), asked.contains(&"cb".to_string())), (Some(&call("Do", via, None)), false), "{written}");
        }
        let (calls, asked) = go_calls("package p\n\nfunc f() *T { return nil }\nfunc h(s struct{ f func() *U }) {\n\tx := s.f()\n\tx.Do()\n}\n");
        assert_eq!((calls, asked), (vec![call("f", None, None), call("Do", None, Some("f"))], vec!["T".to_string()]));
        let field = read("a.go", "package p\n\nfunc f() *T { return nil }\nfunc h(s struct{ f func() *U }) {\n\tx := s.f()\n\tx.Do()\n}\n");
        assert!(field.calls.iter().all(|c| !c.lexical && c.target.is_none() && c.receiver.is_none()), "필드를 부른 호출은 이름만으로 부른 호출도, 묶이지 않은 이름을 거친 호출도 아니다");
        // 함수 리터럴을 담은 지역 변수를 부른 값은 그 정의로 이어지고, 그 리터럴에 적힌 첫 결과의 타입이다. 그 변수에 함수 타입의 이름을 적어도 같다. 부른 값은 그 함수 타입이 아니다.
        let named = read("a.go", "package p\n\ntype Handler func() *U\n\nfunc (h Handler) M() {}\n\nfunc h() {\n\tvar cb Handler = func() *U { return nil }\n\tx := cb()\n\tx.M()\n}\n");
        assert_eq!(named.symbols.iter().filter_map(|symbol| Some((symbol.name.as_str(), symbol.returns.as_deref()?))).collect::<Vec<_>>(), [("Handler", "Handler"), ("cb", "U")]);
        assert_eq!(named.calls.iter().map(|c| (c.name.as_str(), c.via.as_deref(), c.target.map(|at| named.symbols[at].name.as_str()))).collect::<Vec<_>>(), [("cb", None, Some("cb")), ("M", None, None)]);
        let literal = read("a.go", "package p\n\nfunc h() {\n\tmk := func() *T { return nil }\n\tx := mk()\n\tx.Do()\n}\n");
        assert_eq!(literal.calls.iter().map(|c| (c.name.as_str(), c.target.map(|at| (literal.symbols[at].name.as_str(), literal.symbols[at].returns.clone())))).collect::<Vec<_>>(), [("mk", Some(("mk", Some("T".to_string())))), ("Do", None)]);

        // 안쪽 범위에서 다시 선언한 이름은 그 선언 뒤부터 그 범위 끝까지 안쪽의 것이다. 그 앞과 범위 밖에서는 바깥의 것이다.
        // 같은 범위에서 := 의 왼쪽에 다시 적은 이름은 새 변수가 아니다. 처음 선언한 값 그대로다.
        let nested = "package p\n\nfunc h() {\n\tx, a := f()\n\tx.A()\n\t{\n\t\tx.B()\n\t\tx := g()\n\t\tx.C()\n\t}\n\tx.D()\n\tx, b := g()\n\tx.E()\n\tfor x := k(); ; {\n\t\tx.F()\n\t}\n\tx.G()\n}\n";
        let values: Vec<_> = go_calls(nested).0.into_iter().filter(|c| c.0.len() == 1 && c.0 <= "G".to_string() && c.0 >= "A".to_string()).map(|c| (c.0, c.2)).collect();
        let want = [("A", "f"), ("B", "f"), ("C", "g"), ("D", "f"), ("E", "f"), ("F", "k"), ("G", "f")];
        assert_eq!(values, want.map(|(name, from)| (name.to_string(), Some(from.to_string()))));
        // 몸통 맨 바깥에서 := 의 왼쪽에 다시 적은 매개변수와 이름 붙인 결과는 새 변수가 아니다. 적힌 타입 그대로다.
        let (calls, _) = go_calls("package p\n\nfunc h(x I) (r *R) {\n\tx, err := f()\n\tx.A()\n\tr, ok := g()\n\tr.B()\n\tgo func(r I) {\n\t\tr, err := f()\n\t\tr.C()\n\t}(x)\n}\n");
        assert_eq!(calls.into_iter().filter(|c| c.0.len() == 1 && c.0 != "f" && c.0 != "g").collect::<Vec<_>>(), [call("A", Some("I"), None), call("B", Some("R"), None), call("C", Some("I"), None)]);
    }

    /// 대상의 타입이 호출한 자리나 그 옆에 적힌 꼴을 읽는다. 타입 단언과 리터럴을 바로 거친 호출, 타입 스위치의 case, 이름 없는 인터페이스, 타입 인자를 적은 호출, 이름 붙인 타입으로의 변환이다.
    #[test]
    fn go_의_호출한_자리에_적힌_타입을_읽는다() {
        // 마지막 호출의 (이름, via, 거친 필드).
        let last = |source: &str| read("a.go", source).calls.pop().map(|call| (call.name, call.via, call.field)).unwrap();
        let via = |of: Option<&str>| ("Do".to_string(), of.map(str::to_string), None);
        let body = |written: &str| format!("package p\n\nfunc f(y any) {{\n\t{written}\n}}\n");
        // 타입 단언과 리터럴을 바로 거친 호출. 읽는 꼴은 := 로 받은 것과 같다. 포인터 한 겹과 타입 인자는 벗기고 괄호 한 겹과 & 는 건너뛴다.
        let read_as = [
            ("y.(T).Do()", "T"), ("y.(*T).Do()", "T"), ("y.(q.T).Do()", "q.T"), ("y.(*q.T).Do()", "q.T"), ("y.(T[int]).Do()", "T"), ("y.(*T[int]).Do()", "T"),
            ("T{}.Do()", "T"), ("T{A: 1}.Do()", "T"), ("(T{}).Do()", "T"), ("(&T{}).Do()", "T"), ("q.T{}.Do()", "q.T"), ("(&q.T{}).Do()", "q.T"), ("T[int]{}.Do()", "T"),
        ];
        for (written, of) in read_as {
            assert_eq!(last(&body(written)), via(Some(of)), "{written}");
            assert!(go_calls(&body(written)).1.contains(&of.to_string()), "{written}");
        }
        assert_eq!(last(&body("y.(*T).f.g.Do()")), ("Do".to_string(), Some("T".to_string()), Some("f.g".to_string())));
        // 읽지 않는 꼴. 그 값에는 T 의 메서드가 없다. 괄호로 싼 타입 단언과 주소를 따라간 것도 읽지 않는다.
        for written in ["y.([]T).Do()", "y.(**T).Do()", "y.(map[string]T).Do()", "y.(func() T).Do()", "(y.(T)).Do()", "(*y.(*T)).Do()", "[]T{}.Do()", "map[string]T{}.Do()", "struct{}{}.Do()", "(&[]T{}).Do()", "(*T{}).Do()"] {
            assert_eq!(last(&body(written)), via(None), "{written}");
        }
        // 타입 스위치가 받는 이름은 타입을 하나만 적은 case 안에서 그 타입이다. 타입을 여럿 적은 case, default, case nil 에서는 y 의 타입 그대로라 읽지 않는다.
        let switched = "package p\n\nfunc f(y any) {\n\tswitch x := y.(type) {\n\tcase T:\n\t\tx.A()\n\tcase *q.U:\n\t\t// 주석\n\t\tx.B()\n\t\tx, err := g()\n\t\tx.C()\n\t\tif x := h(); x != nil {\n\t\t\tx.D()\n\t\t}\n\t\tfunc() { x.E() }()\n\
            \tcase V, W:\n\t\tx.F()\n\tcase nil:\n\t\tx.G()\n\tcase []T:\n\t\tx.H()\n\tdefault:\n\t\tx.I()\n\t}\n\tswitch y.(type) {\n\tcase T:\n\t\tx.J()\n\t}\n}\n";
        let seen: Vec<_> = go_calls(switched).0.into_iter().filter(|call| call.0.len() == 1 && call.0 != "g" && call.0 != "h").map(|(name, via, value)| (name, via.or(value))).collect();
        // 같은 case 에서 := 의 왼쪽에 다시 적은 이름은 새 변수가 아니고, 안쪽 블록에서 선언한 이름은 그 블록의 것이다.
        let want = [("A", Some("T")), ("B", Some("q.U")), ("C", Some("q.U")), ("D", Some("h")), ("E", Some("q.U")), ("F", None), ("G", None), ("H", None), ("I", None), ("J", None)];
        assert_eq!(seen, want.map(|(name, of)| (name.to_string(), of.map(str::to_string))));
        // 타입 매개변수와 함수 안에서 선언한 타입은 패키지의 같은 이름을 가린다. 그 이름으로 적은 타입은 읽지 않고 패키지에서 찾지도 않는다.
        for hidden in ["func f[T any](y any) {", "func (b *Box[T]) f(y any) {", "func f(y any) {\n\ttype T struct{ U }"] {
            for written in ["y.(T).Do()", "y.(*T).Do()", "T{}.Do()", "(&T{}).Do()", "switch x := y.(type) {\n\tcase T:\n\t\tx.Do()\n\t}", "x := T(y)\n\tx.Do()", "T(y).Do()"] {
                let (calls, asked) = go_calls(&format!("package p\n\ntype T struct{{}}\nfunc (T) Do() {{}}\n\n{hidden}\n\t{written}\n}}\n"));
                let read = read("a.go", &format!("package p\n\ntype T struct{{}}\nfunc (T) Do() {{}}\n\n{hidden}\n\t{written}\n}}\n"));
                assert_eq!(calls.last().map(|call| (call.0.as_str(), call.1.as_deref())), Some(("Do", None)), "{hidden} {written}");
                // 변환으로 읽힌 호출 T(y) 는 가린 이름을 부른 것이다. 함수 안의 타입으로 이어지고, 그 타입은 자기 이름을 돌려준다고 적지 않는다.
                assert!(read.calls.iter().all(|call| call.value.and_then(|value| read.calls[value].target).is_none_or(|target| read.symbols[target].returns.is_none())), "{hidden} {written}");
                assert!(!asked.contains(&"T".to_string()), "{hidden} {written}");
            }
        }

        // 이름 없는 인터페이스를 타입으로 적은 이름을 거친 호출은 그 인터페이스에 바로 적힌 메서드로 잇는다. (호출 이름, 이어진 정의의 줄).
        let targets = |source: &str| {
            let facts = read("a.go", source);
            assert!(!facts.unreadable, "{source}");
            facts.calls.iter().map(|call| (call.name.clone(), call.target.map(|at| facts.symbols[at].line))).collect::<Vec<_>>()
        };
        let line = |name: &str, at: Option<usize>| (name.to_string(), at);
        let inline = "package p\n\ntype I interface{ Close() }\n\nfunc f(y any, z interface {\n\tDo()\n}) {\n\tz.Do()\n\tif x, ok := y.(interface{ Do(); Len() int }); ok {\n\t\tx.Do()\n\t\tx.Len()\n\t\tx.Close()\n\t}\n\
            \tw := y.(interface {\n\t\tI\n\t\tDo()\n\t})\n\tw.Do()\n\tw.Close()\n\tvar v interface{ Do() }\n\tv.Do()\n\tswitch u := y.(type) {\n\tcase interface{ Do() }:\n\t\tu.Do()\n\tcase interface{ Len() int }, I:\n\t\tu.Len()\n\t}\n}\n";
        // 그 인터페이스에 없는 메서드(끼워 넣은 인터페이스의 것)와 타입을 여럿 적은 case 는 잇지 않는다.
        let want = [("Do", Some(6)), ("Do", Some(9)), ("Len", Some(9)), ("Close", None), ("Do", Some(16)), ("Close", None), ("Do", Some(20)), ("Do", Some(23)), ("Len", None)];
        assert_eq!(targets(inline), want.map(|(name, at)| line(name, at)));
        // 같은 범위에서 먼저 선언한 이름을 := 의 왼쪽에 다시 적은 것은 새 변수가 아니다. 먼저 선언한 타입 그대로다.
        assert_eq!(targets("package p\n\nfunc f(y any) {\n\tx := T{}\n\tx, ok := y.(interface{ Do() })\n\tx.Do()\n}\n"), [line("Do", None)]);

        // 타입 인자를 적은 호출도 값을 낸다. 문법이 원소를 읽는 식이나 변환으로 읽은 꼴이다. 마지막 호출의 (이름, via, 값을 낸 호출의 이름).
        let valued = |written: &str| go_calls(&body(written)).0.pop().unwrap();
        let from = |name: &str| ("Do".to_string(), None, Some(name.to_string()));
        for (written, name) in [
            ("x := g[int]()\n\tx.Do()", "g"), ("x := g[int](y)\n\tx.Do()", "g"), ("x, err := g[int, string](y)\n\tx.Do()", "g"), ("var x = g[int](y)\n\tx.Do()", "g"), ("x := q.G[int](y)\n\tx.Do()", "G"),
            ("x := q.G[int](y, y)\n\tx.Do()", "G"), ("g[int]().Do()", "g"), ("g[int](y).Do()", "g"), ("q.G[int](y).Do()", "G"),
            // 변환도 같은 꼴이다. 부른 이름이 타입의 정의로 이어지면 그 타입이 자기 이름을 돌려준다.
            ("x := T(y)\n\tx.Do()", "T"), ("T(y).Do()", "T"), ("q.T(y).Do()", "T"), ("x := T[int](y)\n\tx.Do()", "T"),
        ] {
            assert_eq!(valued(written), from(name), "{written}");
        }
        // 이름 없는 타입으로의 변환과 포인터 타입으로의 변환은 읽지 않는다. (*T)(y) 는 주소를 따라가 부른 함수와 문법이 같다.
        for written in ["x := (*T)(y)\n\tx.Do()", "(*q.T)(y).Do()", "x := []T(y)\n\tx.Do()", "x := (T)(y)\n\tx.Do()"] {
            assert_eq!(valued(written), ("Do".to_string(), None, None), "{written}");
        }
        // 패키지 맨 바깥의 타입은 자기 이름을 돌려준다고 적는다. 별칭, 함수 안에서 선언한 타입은 적지 않는다. 변수는 부른 값의 타입을 적지 않는다.
        let kinds = read("a.go", "package p\n\ntype T struct{}\ntype (\n\tI interface{ M() }\n\tF func() *T\n)\ntype A = T\ntype G[K any] struct{}\n\nvar fs = map[string]F{}\n\nfunc f() {\n\ttype L struct{}\n}\n");
        let returns: Vec<_> = kinds.symbols.iter().map(|symbol| (symbol.name.as_str(), symbol.returns.as_deref())).collect();
        assert_eq!(returns, [("T", Some("T")), ("I", Some("I")), ("M", None), ("F", Some("F")), ("A", None), ("G", Some("G")), ("fs", None), ("f", None), ("L", None)]);
    }

    /// 적힌 타입의 줄 (주인, 이름, 타입, 차례).
    fn go_typed(source: &str) -> Vec<(String, String, String, u32)> {
        let facts = read("a.go", source);
        assert!(!facts.unreadable, "{source}");
        facts.typed.iter().map(|typed| (typed.holder.clone(), typed.name.clone(), typed.of.clone(), typed.rank)).collect()
    }

    /// 이름 붙인 구조체의 필드마다 주인, 이름, 적힌 타입을 적는다. 필드를 거친 호출은 맨 앞 이름의 타입과 거친 필드의 길을 적는다.
    #[test]
    fn go_의_구조체_필드에_적힌_타입과_필드를_거친_호출을_읽는다() {
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        let asked = |source: &str| read("a.go", source).imports.into_iter().filter(|import| import.spec.is_empty()).map(|import| import.local).collect::<Vec<_>>();
        // 타입을 적는 꼴마다 읽는 이름은 매개변수와 같다. 읽지 못한 꼴과 미리 선언된 타입 이름은 타입이 빈 줄이다. 줄은 꼴과 상관없이 필드마다 하나다.
        let forms = [
            ("T", "T"), ("*T", "T"), ("q.T", "q.T"), ("*q.T", "q.T"), ("T[int]", "T"), ("*T[int]", "T"), ("q.T[int]", "q.T"),
            ("**T", ""), ("*[]T", ""), ("struct{ t T }", ""), ("interface{ Do() }", ""),
            ("string", ""), ("error", ""), ("*int", ""), ("any", ""),
        ];
        for (written, of) in forms {
            // 괄호로 묶지 않은 선언과 묶은 선언, 태그를 단 필드다.
            for source in [format!("package p\n\ntype S struct {{\n\tf {written}\n}}\n"), format!("package p\n\ntype (\n\tS struct {{\n\t\tf {written} `json:\"f\"`\n\t}}\n)\n")] {
                assert_eq!(go_typed(&source), [row("S", "f", of)], "{source}");
                // 이 파일이 정의하지 않은 타입 이름은 패키지에서 찾으라고 적는다. 읽지 못한 필드는 적지 않는다.
                assert_eq!(asked(&source), if of.is_empty() { vec![] } else { vec![of.to_string()] }, "{source}");
            }
        }
        // 그릇으로 적은 필드는 그릇의 글자가 타입이고, 그 글자가 주인인 줄이 원소를 꺼내는 걸음과 원소의 타입을 적는다. 패키지에서 찾는 것은 원소의 이름이다.
        for (written, step) in [("[]T", "[]"), ("[2]T", "[]"), ("map[string]T", "[]"), ("chan T", "<-")] {
            let source = format!("package p\n\ntype S struct {{\n\tf {written}\n}}\n");
            assert_eq!(go_typed(&source), [row("S", "f", written), row(written, step, "T")], "{source}");
            assert_eq!(asked(&source), ["T"], "{source}");
        }
        // 묶어 적은 이름(a, b T)은 저마다 한 줄이다. 타입 매개변수로 적은 필드는 패키지의 그 이름이 아니라서 타입이 빈 줄이다.
        // 필드의 타입으로 적은 이름 없는 구조체 안의 필드(deep)와 함수 안에서 선언한 구조체의 필드(t)는 적지 않는다.
        let source = "package p\n\ntype T struct{}\n\ntype S struct {\n\ta, b T\n\tin   struct{ deep T }\n\tM    func()\n}\n\ntype Box[T any] struct {\n\tv T\n\tw *S\n}\n\nfunc f() {\n\ttype L struct{ t T }\n}\n";
        assert_eq!(go_typed(source), [row("Box", "v", ""), row("Box", "w", "S"), row("S", "M", ""), row("S", "a", "T"), row("S", "b", "T"), row("S", "in", "")]);
        assert_eq!(asked(source), Vec::<String>::new());

        // 호출마다 (이름, via, 거친 필드의 길, 값을 낸 호출의 이름).
        let last = |written: &str| {
            let facts = read("a.go", &format!("package p\n\nfunc h(s *S, xs []S) {{\n\t{written}\n}}\n"));
            assert!(!facts.unreadable, "{written}");
            let call = facts.calls.last().unwrap();
            (call.name.clone(), call.via.clone(), call.field.clone(), call.value.map(|value| facts.calls[value].name.clone()), call.receiver.clone())
        };
        let call = |via: Option<&str>, field: Option<&str>, value: Option<&str>| ("Do".to_string(), via.map(str::to_string), field.map(str::to_string), value.map(str::to_string), None);
        // 맨 앞 이름에 적힌 타입이 via 고 거친 필드가 길이다. 필드 하나를 담아 선언한 변수는 그 필드다.
        let through = [
            ("s.a.Do()", "a"), ("s.a.b.Do()", "a.b"), ("x := s.a\n\tx.Do()", "a"), ("var x = s.a\n\tx.Do()", "a"), ("var (\n\t\tx = s.a.b\n\t)\n\tx.Do()", "a.b"),
            ("x := s.a\n\ty := x.b\n\ty.Do()", "a.b"), ("x := s.a\n\tx.b.Do()", "a.b"),
        ];
        for (written, path) in through {
            assert_eq!(last(written), call(Some("S"), Some(path), None), "{written}");
        }
        // 호출이 돌려준 값의 필드는 그 호출을 값으로 적고 필드를 길로 적는다.
        for written in ["f().a.Do()", "x := f().a\n\tx.Do()", "x := f()\n\tx.a.Do()"] {
            assert_eq!(last(written), call(None, Some("a"), Some("f")), "{written}");
        }
        // 이 파일에서 묶이지 않은 이름으로 시작한 길은 그 이름부터 적는다. 주인 이름은 빈 글자다. 패키지 이름일 수도, 같은 패키지의 다른 파일이 선언한 변수일 수도 있다.
        assert_eq!(last("q.V.Do()"), call(Some(""), Some("q.V"), None));
        assert_eq!(last("q.V.a.Do()"), call(Some(""), Some("q.V.a"), None));
        // 필드에서 꺼낸 원소는 꺼내는 걸음이 길의 한 마디다. 그릇으로 적은 매개변수의 원소는 여기서 풀어 원소의 타입이 via 다.
        assert_eq!((last("s.fs[0].Do()"), last("s.fs[0].a.Do()")), (call(Some("S"), Some("fs.[]"), None), call(Some("S"), Some("fs.[].a"), None)));
        assert_eq!((last("xs[0].Do()"), last("xs[0].a.Do()")), (call(Some("S"), None, None), call(Some("S"), Some("a"), None)));
        // 읽지 않는 꼴. 괄호로 싼 것, 주소를 뗀 것, 주소를 따라간 것, 그릇에서 바로 시작한 길이다.
        for written in ["(s.a).Do()", "x := &s.a\n\tx.Do()", "x := *s.a\n\tx.Do()", "x := (s.a)\n\tx.Do()", "xs.a.Do()", "x, y := s.a, s.b\n\tx.Do()"] {
            assert_eq!(last(written), call(None, None, None), "{written}");
        }
        // 필드를 거친 호출은 패키지에서 찾으라는 줄을 필드 이름으로 적지 않는다. 맨 앞 이름의 타입(S)만 찾는다.
        assert_eq!(asked("package p\n\nfunc h(s *S) {\n\ts.a.b.Do()\n}\n"), ["S"]);
    }

    /// 그릇(슬라이스, 배열, 맵, 채널)에서 꺼낸 원소를 거친 호출은 원소의 타입으로 읽는다. 함수 안에 적힌 그릇의 원소는 읽을 때 풀고,
    /// 다른 파일이 읽는 자리(필드, 반환 타입, 이름 붙인 그릇, 맨 바깥의 변수)의 그릇은 꺼내는 걸음을 길의 한 마디로 적는다. `[]` 는 자리로, `<-` 는 받아서 꺼낸 것이다.
    #[test]
    fn go_의_그릇에서_꺼낸_원소를_거친_호출을_읽는다() {
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        // 마지막 Do 호출의 (via, 거친 길, 값을 낸 호출의 이름).
        let last = |written: &str| {
            let facts = read("a.go", &format!("package p\n\nimport \"example.com/q\"\n\nfunc h[K any](s *S, xs []*T, m map[string]T, ch chan T, n int, ts Ts, ks []K, vs ...*T) {{\n\t{written}\n}}\n"));
            assert!(!facts.unreadable, "{written}");
            let call = facts.calls.iter().rfind(|call| call.name == "Do").unwrap();
            (call.via.clone(), call.field.clone(), call.value.map(|value| facts.calls[value].name.clone()))
        };
        let call = |via: Option<&str>, field: Option<&str>, value: Option<&str>| (via.map(str::to_string), field.map(str::to_string), value.map(str::to_string));
        // 함수 안에 적힌 그릇. 자리로 꺼낸 것, range 의 둘째 이름, 원소 하나를 담아 선언한 이름, 채널에서 받은 값과 이름 하나로 채널을 돈 이름이다.
        // 리터럴과 make, 가변 매개변수, 겹친 그릇, 자른 그릇, 그릇의 리터럴을 바로 돈 range, 원소로 적은 이름 없는 구조체의 필드도 같다.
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
        // 다른 파일이 읽는 자리의 그릇. 걸음이 그 자리에 적힌 그릇의 글자에서 원소의 타입으로 간다.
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
        // 읽지 않는 꼴. 이름 하나로 돈 슬라이스와 맵과 정수(자리, 열쇠, 수)는 받아서 꺼내는 걸음이라 그 줄이 없는 그릇에서는 이어지지 않는다.
        assert_eq!((last("for x := range s.fs {\n\t\tx.Do()\n\t}"), last("for x, _ := range s.fs {\n\t\tx.Do()\n\t}")), (call(Some("S"), Some("fs.<-"), None), call(None, None, None)));
        // 그릇 자체, 자른 그릇, 맞지 않는 걸음, 선언하지 않는 range(=), 괄호로 싼 받기, 원소를 읽지 못한 그릇, 타입 매개변수가 원소인 그릇, 원소인 구조체의 읽지 못한 필드다.
        // 가져온 이름 바로 뒤에서 자리로 꺼낸 것(q.All[0])은 타입 인자를 적은 타입(q.F[T])과 글자가 같아 읽지 않는다. 그 이름을 돈 range 도 같은 길이라 함께 빠진다.
        let unread = [
            "for x := range xs {\n\t\tx.Do()\n\t}", "for x := range m {\n\t\tx.Do()\n\t}", "for x, _ := range m {\n\t\tx.Do()\n\t}", "xs.Do()", "xs[1:].Do()", "ch[0].Do()", "x := <-xs\n\tx.Do()",
            "var x U\n\tfor _, x = range xs {\n\t}\n\tx.Do()", "(<-ch).Do()", "var bs []byte\n\tbs[0].Do()", "var fs []func() T\n\tfs[0].Do()", "ks[0].Do()", "for _, x := range []K{} {\n\t\tx.Do()\n\t}",
            "tests := []struct{ name string; f func() T; T }{}\n\ttests[0].name.Do()\n\ttests[0].f.Do()\n\ttests[0].Do()", "tests := []struct{ in K }{}\n\ttests[0].in.Do()", "q.All[0].Do()", "q.F[int].Do()", "for _, x := range q.All {\n\t\tx.Do()\n\t}",
        ];
        for written in unread {
            let read_as = if written.starts_with("var x U") { call(Some("U"), None, None) } else { call(None, None, None) };
            assert_eq!(last(written), read_as, "{written}");
        }
        // 그릇의 겹마다 줄 하나다. 주인이 그릇을 적은 글자고 이름이 꺼내는 걸음이다. 이름 붙인 그릇과 맨 바깥의 변수는 그 그릇이 조상이다. 타입 매개변수를 받는 타입은 적지 않는다.
        // 함수 안에서만 쓴 그릇([]*U)은 줄을 적지 않는다. 패키지에서 찾는 것은 원소의 이름이다.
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

    /// 끼워 넣은 타입은 그 타입의 마지막 이름으로 부르는 필드고, 구조체보다 한 겹 깊은 조상이다(rank 가 `NESTED`). 여럿을 끼워 넣어도 모두 조상이다.
    /// 인터페이스에 끼워 넣은 인터페이스는 같은 깊이의 조상이다(rank 0). 구조체도 인터페이스도 아닌 타입에 붙인 이름과 별칭은 이름을 읽지 못한 조상 한 줄을 적는다.
    /// 이름 하나를 가리키는 별칭이 더 적는 줄은 `go_의_별칭은_가리키는_타입과_같은_타입이다` 가 본다.
    #[test]
    fn go_의_끼워_넣은_타입은_필드이면서_조상이다() {
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        let nested = |holder: &str, of: &str| (holder.to_string(), String::new(), of.to_string(), NESTED);
        let asked = |source: &str| read("a.go", source).imports.into_iter().filter(|import| import.spec.is_empty()).map(|import| import.local).collect::<Vec<_>>();
        // 끼워 넣는 꼴마다 (필드 이름, 타입). 포인터와 타입 인자는 벗기고, 다른 패키지의 타입은 필드 이름이 마지막 이름이다. 미리 선언된 이름도 적는다.
        let forms = [("T", "T", "T"), ("*T", "T", "T"), ("q.T", "T", "q.T"), ("*q.T", "T", "q.T"), ("T[int]", "T", "T"), ("*T[int]", "T", "T"), ("q.T[int]", "T", "q.T"), ("error", "error", "error")];
        for (written, name, of) in forms {
            // 괄호로 묶지 않은 선언과 묶은 선언, 태그를 단 것이다. 이름을 적은 필드가 같이 있어도 조상은 그대로다.
            for source in [format!("package p\n\ntype S struct {{\n\t{written}\n\tn []int\n}}\n"), format!("package p\n\ntype (\n\tS struct {{\n\t\tn []int\n\t\t{written} `json:\"-\"`\n\t}}\n)\n")] {
                assert_eq!(go_typed(&source), [nested("S", of), row("S", name, of), row("S", "n", "")], "{source}");
                // 이 파일이 정의하지 않은 타입 이름은 패키지에서 찾으라고 적는다.
                assert_eq!(asked(&source), [of], "{source}");
            }
            // 끼워 넣은 것이 둘 이상이어도 저마다 필드와 조상으로 적는다. 저장소 밖의 타입이나 미리 선언된 이름을 끼워 넣은 것도 적는다.
            for (other, other_of) in [("Other", "Other"), ("*q.Other", "q.Other"), ("error", "error")].into_iter().filter(|other| other.0 != written) {
                let source = format!("package p\n\ntype S struct {{\n\t{written}\n\t{other}\n}}\n");
                let mut rows = vec![nested("S", of), nested("S", other_of), row("S", name, of), row("S", other_of.rsplit('.').next().unwrap(), other_of)];
                rows.sort();
                assert_eq!(go_typed(&source), rows, "{source}");
            }
        }
        // 타입 매개변수를 끼워 넣은 것은 패키지의 그 이름이 아니다. 타입이 빈 필드로만 적는다. 함수 안에서 선언한 구조체는 적지 않는다.
        assert_eq!(go_typed("package p\n\ntype T struct{}\n\ntype Box[T any] struct {\n\tT\n\tv T\n}\n\nfunc f() {\n\ttype L struct{ T }\n}\n"), [row("Box", "T", ""), row("Box", "v", "")]);

        // 인터페이스는 끼워 넣은 것마다 조상이다. 필드는 아니다. 미리 선언된 이름(error)도 적는다. 타입을 여럿 이은 것과 ~T 는 적지 않는다.
        let source = "package p\n\ntype I interface {\n\tJ\n\tq.K\n\tGen[int]\n\terror\n\tcomparable\n\t~int | ~string\n\tA | B\n\tM()\n}\n\ntype (\n\tJ interface {\n\t\tL\n\t}\n)\n";
        assert_eq!(go_typed(source), [row("I", "", "Gen"), row("I", "", "J"), row("I", "", "comparable"), row("I", "", "error"), row("I", "", "q.K"), row("J", "", "L")]);
        assert_eq!(asked(source), ["Gen", "q.K", "L", "comparable", "error"]);
        // 함수 안에서 선언한 인터페이스와 매개변수의 타입으로 바로 적은 인터페이스는 적지 않는다.
        assert_eq!(go_typed("package p\n\nfunc f(x interface{ J }) {\n\ttype I interface{ J }\n}\n"), []);

        // 구조체도 인터페이스도 아닌 타입에 붙인 이름과 별칭은 밑 타입의 필드와 끼워 넣은 타입을 그대로 가진다. 그것을 읽지 않으므로 이름을 읽지 못한 조상(타입이 빈 줄)을 적는다.
        // 미리 선언된 이름도 패키지가 다시 선언할 수 있어 적는다. 패키지에서 찾으라는 줄은 적지 않는다.
        for written in ["Y", "q.Y", "Y[int]", "(Y)", "int", "= struct{ Y }", "= []Y"] {
            for source in [format!("package p\n\ntype X {written}\n"), format!("package p\n\ntype (\n\tX {written}\n)\n")] {
                assert_eq!(go_typed(&source), [row("X", "", "")], "{source}");
                assert_eq!(asked(&source), Vec::<String>::new(), "{source}");
            }
        }
        // 메서드밖에 가질 수 없는 꼴과, 몸통을 읽는 구조체와 인터페이스는 그 줄을 적지 않는다. 함수 안에서 붙인 이름도 적지 않는다.
        // 그릇과 함수 타입에 붙인 이름은 그 글자를 조상으로 적는다. 이름을 읽지 못한 조상은 아니다.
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

    /// 이름 하나를 가리키는 별칭(`type X = Y`)은 그 타입과 같은 타입이다. 읽지 못한 조상 줄에 더해 그 타입을 적은 줄(rank 가 `SAME`)을 적는다.
    /// 같은 패키지의 타입이면 그 타입을 별칭 이름으로 가져온 줄도 적는다. 별칭 이름으로 적은 메서드(`func (X) M()`)를 그 타입에서 찾아가는 길이다.
    #[test]
    fn go_의_별칭은_가리키는_타입과_같은_타입이다() {
        let rows = |of: &str| vec![("X".to_string(), String::new(), String::new(), 0), ("X".to_string(), String::new(), of.to_string(), SAME)];
        let asked = |name: &str, source: &str| read(name, source).imports.into_iter().filter(|import| import.spec.is_empty()).map(|import| (import.name, import.local)).collect::<Vec<_>>();
        let pair = |name: &str, local: &str| (name.to_string(), local.to_string());
        // 포인터, 괄호, 타입 인자는 벗긴다. 포인터에 붙인 이름의 값도 그 타입의 메서드를 부른다.
        for (written, of) in [("Y", "Y"), ("*Y", "Y"), ("(Y)", "Y"), ("(*Y)", "Y"), ("Y[int]", "Y"), ("*Y[int]", "Y"), ("q.Y", "q.Y"), ("*q.Y", "q.Y"), ("q.Y[int]", "q.Y")] {
            for source in [format!("package p\n\ntype X = {written}\n"), format!("package p\n\ntype (\n\tX = {written}\n)\n")] {
                assert_eq!(go_typed(&source), rows(of), "{source}");
                // 가져오는 이름이 그 타입이고 부르는 이름이 별칭인 줄이 돌아오는 길이다. 다른 패키지의 타입에는 메서드를 달 수 없어 그 줄이 없다.
                assert_eq!(asked("a.go", &source), if of == "Y" { vec![pair("Y", "X"), pair("Y", "Y")] } else { vec![pair("Y", "q.Y")] }, "{source}");
                // 빌드에서 빠지는 파일은 어느 줄도 적지 않는다.
                assert_eq!(asked("a_windows.go", &source), [], "{source}");
            }
        }
        // 이 파일이 정의한 타입에 붙인 별칭도 돌아오는 길을 적는다. 별칭에 붙인 별칭도 같다.
        assert_eq!(asked("a.go", "package p\n\ntype Y struct{}\n\ntype X = Y\n\ntype Z = X\n\nfunc (X) M() {}\n"), [pair("X", "Z"), pair("Y", "X")]);
        // 타입 매개변수를 받는 별칭, 이름 하나가 아닌 타입에 붙인 별칭, 별칭이 아닌 선언은 읽지 못한 조상 줄만 적는다. 함수 안의 별칭은 적지 않는다.
        for written in ["X[K any] = Y", "X[K any] = Y[K]", "X = struct{ Y }", "X = []Y", "X = func() Y", "X = **Y", "X = *(Y)", "X = ((Y))", "X Y", "X *q.Y"] {
            for source in [format!("package p\n\ntype {written}\n"), format!("package p\n\ntype (\n\t{written}\n)\n")] {
                assert!(go_typed(&source).iter().all(|row| row.3 != SAME), "{source}");
                assert!(asked("a.go", &source).iter().all(|(name, local)| name == local), "{source}");
            }
        }
        assert_eq!(go_typed("package p\n\nfunc f() {\n\ttype X = Y\n}\n"), []);
    }

    /// 패키지 맨 바깥의 변수에 적힌 타입은 같은 파일에서 그 이름을 거친 호출의 via 다. 다른 파일이 따라오게 두 줄로 적는다.
    /// 주인이 빈 글자인 줄은 같은 패키지의 다른 파일이, 변수 이름이 주인인 조상 줄은 다른 패키지가 읽는다.
    #[test]
    fn go_의_패키지_맨_바깥의_변수에_적힌_타입과_그_변수를_거친_호출을_읽는다() {
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        let asked = |name: &str, source: &str| read(name, source).imports.into_iter().filter(|import| import.spec.is_empty()).map(|import| import.local).collect::<Vec<_>>();
        let via = |source: &str| read("a.go", source).calls.iter().find(|call| call.name == "Do").map(|call| (call.via.clone(), call.field.clone(), call.receiver.clone())).unwrap();
        let named = [("T", "T"), ("q.T", "q.T"), ("T[int]", "T"), ("q.T[int]", "q.T")];
        let pointed = [("*T", "T"), ("*q.T", "q.T"), ("*T[int]", "T")];
        let user = "\n\nfunc f() {\n\tx.Do()\n}\n";
        // 타입을 적은 선언과, 값에 타입이 적힌 선언(리터럴, 주소를 뗀 리터럴, new)이다. 괄호로 묶어도 같다.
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
        // 한 줄에 이름이 여럿이면 이름마다 타입을 적고, 조상 줄은 첫 이름만 적는다.
        assert_eq!(go_typed("package p\n\nvar w, x T\n"), [row("", "w", "T"), row("", "x", "T"), row("w", "", "T")]);
        // 읽지 않는 꼴. 미리 선언된 타입, 함수 타입, 포인터의 포인터, 타입을 적지 않은 값, 값 둘을 한 줄에 담은 것, 상수다.
        let unread = ["var x int", "var x error", "var x func() T", "var x **T", "var x = new(*T)", "var x = 1", "var x, y = T{}, T{}", "var y, x = T{}, T{}", "var x = y", "const x = 1"];
        for form in unread {
            let source = format!("package p\n\n{form}{user}");
            assert_eq!((go_typed(&source), via(&source)), (vec![], (None, None, None)), "{form}");
        }
        // 호출 하나로 선언한 변수는 같은 파일에서 그 호출이 돌려준 값이다. 타입을 줄로 적지 않아 다른 파일에서는 따라가지 못한다.
        for form in ["var x = mk()", "var x, err = mk()", "var (\n\tx = q.Mk()\n)"] {
            let (calls, _) = go_calls(&format!("package p\n\n{form}{user}"));
            assert_eq!(calls.last().map(|call| (call.1.clone(), call.2.is_some())), Some((None, true)), "{form}");
            assert_eq!(go_typed(&format!("package p\n\n{form}{user}")), [], "{form}");
        }
        // 변수에 적힌 타입은 그 변수를 부른 값의 타입이 아니다. 함수 타입에 이름을 붙인 타입의 변수를 부른 값은 따라가지 않는다.
        let called = read("a.go", "package p\n\ntype F func() *T\n\nfunc (F) Do() {}\n\nvar cb F\nvar mk = F(nil)\n\nfunc f() {\n\tcb().Do()\n\tx := cb()\n\tx.Do()\n}\n");
        assert!(called.symbols.iter().all(|symbol| symbol.returns.is_none() || symbol.name == "F"));
        // 필드를 거친 길은 변수에 적힌 타입에서 시작한다.
        assert_eq!(via("package p\n\nvar x *T\n\nfunc f() {\n\tx.a.b.Do()\n}\n"), (Some("T".to_string()), Some("a.b".to_string()), None));
        // 함수 안에서 같은 이름을 다시 선언했으면 그 선언 뒤로는 안쪽의 것이다.
        assert_eq!(via("package p\n\nvar x T\n\nfunc f() {\n\tx := 1\n\tx.Do()\n}\n"), (None, None, None));

        // 이 파일에서 묶이지 않은 이름을 거친 호출은 그 이름을 패키지에서 찾으라고 적는다. 같은 패키지의 다른 파일이 선언한 변수일 수 있다.
        // 필드를 거쳤으면 길의 맨 앞 이름이다. 대상과 이름의 짝(x.Do)은 전과 같이 적는다.
        assert_eq!(asked("a.go", "package p\n\nfunc f() {\n\tx.Do()\n\ty.a.b.Do()\n}\n"), ["x.Do", "x", "y"]);
        assert_eq!(via("package p\n\nfunc f() {\n\ty.a.b.Do()\n}\n"), (Some(String::new()), Some("y.a.b".to_string()), None));
        // 이 파일이 묶은 이름은 패키지에서 찾지 않는다. 매개변수, 지역 변수, 그리고 가져온 패키지의 이름으로 보이는 것이다.
        // 가져온 패키지의 이름은 붙인 이름이거나 경로의 마지막 마디다. 마지막 마디가 판 번호면 그 앞 마디다.
        assert_eq!(asked("a.go", "package p\n\nfunc f(x T) {\n\ty := T{}\n\tx.Do()\n\ty.Do()\n}\n"), ["T"]);
        for (import, name) in [("\"example.com/q\"", "q"), ("r \"example.com/q\"", "r"), ("\"example.com/q/v2\"", "q"), ("\"q\"", "q")] {
            let source = format!("package p\n\nimport {import}\n\nfunc f() {{\n\t{name}.Open()\n\t{name}.V.Do()\n\t{name}.V.a.b.Do()\n}}\n");
            assert_eq!(asked("a.go", &source), [format!("{name}.Open"), format!("{name}.V")], "{import}");
            // 다른 패키지의 변수를 거친 호출은 `p.X` 를 다른 패키지의 타입 이름처럼 via 로 적는다. 남은 길이 필드다.
            let facts = read("a.go", &source);
            let calls: Vec<_> = facts.calls.iter().map(|call| (call.name.as_str(), call.via.as_deref(), call.field.as_deref(), call.receiver.as_deref())).collect();
            let through = format!("{name}.V");
            assert_eq!(calls, [("Open", None, None, Some(name)), ("Do", Some(through.as_str()), None, None), ("Do", Some(through.as_str()), Some("a.b"), None)], "{import}");
        }
        // 경로의 마지막 마디와 다른 이름은 이 파일만으로는 패키지인지 모른다. 패키지에서 찾으라고 적고 길을 그대로 둔다.
        let source = "package p\n\nimport \"gopkg.in/yaml.v3\"\n\nfunc f() {\n\tyaml.V.Do()\n}\n";
        assert_eq!((asked("a.go", source), via(source)), (vec!["yaml".to_string()], (Some(String::new()), Some("yaml.V".to_string()), None)));
        // 색인이 읽는 빌드가 엮지 않는 파일은 그 줄도 적지 않는다.
        assert_eq!(asked("a_windows.go", "package p\n\nfunc f() {\n\tx.Do()\n\ty.a.Do()\n}\n"), Vec::<String>::new());
    }

    /// 색인이 읽는 빌드(linux/amd64, cgo 끔)가 이 파일을 엮지 않는가. 맨 바깥의 정의가 없는 파일도 가리려고 끝에 함수 하나를 붙여 읽고 그 이름을 내보내는지 본다.
    fn aside(name: &str, source: &str) -> bool {
        !read(name, &format!("{source}\nfunc probe_() {{}}\n")).exports.iter().any(|export| export.name == "probe_")
    }

    /// 색인이 읽는 빌드가 엮지 않는 Go 파일은 패키지 줄만 내보내고, 패키지에서 찾으라는 줄(경로가 빈 import)을 하나도 적지 않는다.
    /// 통째로 가져온 줄, 정의, 묶인 곳, 호출, 같은 파일의 정의로 이은 것은 빌드에 남는 파일과 같다.
    #[test]
    fn go_의_빌드에서_빠지는_파일은_맨_바깥의_이름을_내보내지_않는다() {
        const BODY: &str = "package p\n\nimport \"example.com/q\"\n\ntype T struct{}\n\nfunc (t T) M() {}\nfunc Open() {\n\thelper()\n\tq.Close()\n\town()\n}\nfunc own() {}\nvar hook = func() {}\n";
        let lined = |tag: &str| format!("//go:build {tag}\n\n{BODY}");
        let importing = |path: &str| BODY.replace("import \"example.com/q\"", &format!("import (\n\t\"example.com/q\"\n\t\"{path}\"\n)"));
        // (빌드에 남는 파일, 줄 수가 같고 빌드에서 빠지는 파일). 파일 이름, 빌드 줄, C 를 가져온 것으로 빠진다.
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
            // 패키지에서 찾으라는 줄: 빌드에 남는 파일만 이 파일에서 묶이지 않은 helper 와 q.Close 를 적는다.
            let asked = |facts: &Facts| facts.imports.iter().filter(|import| import.spec.is_empty()).map(|import| import.local.clone()).collect::<Vec<_>>();
            assert_eq!((asked(&out), asked(&kept)), (Vec::new(), vec!["q.Close".to_string(), "helper".to_string()]));
            // 통째로 가져온 줄은 같다. 셋째 짝은 가져온 경로 하나(C, D)만 다르다.
            let whole = |facts: &Facts| facts.imports.iter().filter(|import| !import.spec.is_empty()).map(|import| (import.spec.replace('D', "C"), import.name.clone(), import.local.clone())).collect::<Vec<_>>();
            assert!(whole(&out) == whole(&kept) && whole(&out).iter().any(|(spec, name, _)| spec == "example.com/q" && name == "*"));
            assert!(!out.unreadable && out.symbols == kept.symbols && out.calls == kept.calls && out.typed == kept.typed);
            let bound: Vec<_> = out.symbols.iter().map(|symbol| (symbol.name.as_str(), symbol.binding)).collect();
            let (module, member) = (Some(Binding::Module), Some(Binding::Member));
            assert_eq!(bound, [("T", module), ("M", member), ("Open", module), ("own", module), ("hook", module)]);
            // 이 파일이 정의한 own 을 부른 호출은 그 정의로 이어져 있다.
            let linked: Vec<_> = out.calls.iter().map(|call| (call.name.as_str(), call.target.map(|at| out.symbols[at].name.as_str()))).collect();
            assert_eq!(linked, [("helper", None), ("Close", None), ("own", Some("own"))]);
        }
        // 손으로 적은 본보기의 파일마다, 정답 도구가 읽지 않았다고 적은 파일만 빠진다.
        // 본보기에는 식을 적은 빌드 줄, 옛 빌드 줄(`// +build`), 빈 줄이 없어 빌드 줄이 아닌 것, `package` 문 뒤의 빌드 줄, C 를 가져온 파일, 밑줄과 점으로 시작하는 이름이 든다.
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("measure/truth-go/fixture");
        let (mut left, mut read_by_truth) = (Vec::new(), 0);
        for line in std::fs::read_to_string(fixture.join("expected.files.jsonl")).unwrap().lines() {
            let row: serde_json::Value = serde_json::from_str(line).unwrap();
            let (file, why) = (row["file"].as_str().unwrap(), row["why"].as_str().unwrap());
            assert!(matches!(why, "" | "build constraint" | "go:build ignore" | "cgo" | "ignored file"), "{file}: 정답이 읽지 않은 까닭 {why}");
            assert_eq!(aside(file, &std::fs::read_to_string(fixture.join(file)).unwrap()), !why.is_empty(), "{file}");
            left.extend((!why.is_empty()).then_some(file.to_string()));
            read_by_truth += why.is_empty() as usize;
        }
        assert_eq!((left, read_by_truth), (["app/gen.go", "shape/.hidden.go", "shape/_skip.go", "shape/area_windows.go", "shape/native.go", "shape/tagged.go"].map(String::from).to_vec(), 13));
    }

    /// 내려받은 Go 저장소에서 색인이 읽는 빌드가 엮지 않는 파일이, 정답 도구가 읽지 않은 파일(`<이름>.files.jsonl` 의 why 가 "build constraint", "go:build ignore", "cgo", "ignored file")과 같은지 본다.
    /// 정답이 다른 까닭으로 읽지 않은 파일(`vendor`, `testdata`, 모듈 밖)은 견주지 않는다. 엔진은 그 까닭을 가리지 않는다.
    /// `GALPI_REPO=<저장소 폴더> GALPI_TRUTH=<이름>.files.jsonl cargo test --release --lib 내려받은 -- --ignored --nocapture` 로 돌린다.
    /// 정답은 linux/amd64 에 cgo 를 끈 빌드로 만든 것이어야 한다(`measure/truth-go.sh`). 엔진이 따라가지 않는 링크는 견주지 않는다.
    #[test]
    #[ignore]
    fn 내려받은_go_저장소에서_빌드에서_빠지는_파일이_정답과_같다() {
        let repo = Path::new(&std::env::var("GALPI_REPO").expect("GALPI_REPO 에 저장소 폴더를 준다")).to_path_buf();
        let truth = std::fs::read_to_string(std::env::var("GALPI_TRUTH").expect("GALPI_TRUTH 에 정답의 파일 목록을 준다")).unwrap();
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
                differing.push(format!("{file}: 엔진 {}, 정답 {why:?}, 빌드 줄 {lines:?}", if out { "빠짐" } else { "남음" }));
            }
            if out {
                println!("{file}");
            }
        }
        eprintln!("{}: 견준 파일 {compared}, 빌드에서 빠지는 파일 {left}, 정답과 다른 파일 {}", repo.display(), differing.len());
        assert!(differing.is_empty(), "정답과 다른 파일:\n{}", differing.join("\n"));
    }

    /// 손으로 적은 Go 정답(`measure/truth-go/fixture`)과 견준다. 정답이 읽은 파일마다 호출하는 곳의 열쇠 집합이 같고, 정답이 가리킨 정의가 같은 이름과 줄로 적힌다.
    /// 정답의 자리 가운데 매개변수나 지역 값, 타입 매개변수를 부른 곳은 남기지 않는다. 이름만으로 부른 호출은 정답이 같은 파일의 정의를 가리킬 때만 그 정의로 잇는다.
    #[test]
    fn go_의_호출하는_곳과_정의가_손으로_적은_정답과_같다() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("measure/truth-go/fixture");
        let rows = |name: &str| -> Vec<serde_json::Value> {
            let text = std::fs::read_to_string(fixture.join(name)).unwrap();
            text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
        };
        let expected = rows("expected.jsonl");
        let read_by_truth: Vec<String> = rows("expected.files.jsonl").iter().filter(|row| row["why"] == "").map(|row| row["file"].as_str().unwrap().to_string()).collect();
        assert_eq!((expected.len(), read_by_truth.len()), (53, 13), "정답이 달라졌다");
        let facts: HashMap<&str, Facts> = read_by_truth.iter().map(|file| (file.as_str(), read(file, &std::fs::read_to_string(fixture.join(file)).unwrap()))).collect();
        // 타입을 정의한 폴더: (폴더, 타입 이름)
        let folder = |file: &str| file.rsplit_once('/').map_or("", |(folder, _)| folder).to_string();
        let types: HashSet<(String, &str)> =
            facts.iter().flat_map(|(file, facts)| facts.symbols.iter().filter(|s| matches!(s.kind.as_str(), "type" | "interface")).map(|s| (folder(file), s.name.as_str()))).collect();
        let (mut pointed, mut held, mut linked) = (0, 0, 0);
        let mut packages: BTreeSet<(String, &str)> = BTreeSet::new();
        // 선언이 모두 매개변수나 지역 값(정의가 아닌 Local), 타입 매개변수인 자리.
        let value = |row: &serde_json::Value| {
            let declared = row["d"].as_array().unwrap();
            row["x"] == 1 && !declared.is_empty() && declared.iter().all(|d| (d[3] == "Local" && d[4] == false) || d[3] == "TypeParam")
        };
        for (file, facts) in &facts {
            assert!(!facts.unreadable, "{file}");
            let got: BTreeSet<(u64, &str, bool)> = facts.calls.iter().map(|c| (c.line as u64, c.name.as_str(), c.lexical)).collect();
            let rows: Vec<&serde_json::Value> = expected.iter().filter(|row| row["f"] == *file).collect();
            let want: BTreeSet<(u64, &str, bool)> = rows.iter().filter(|row| !value(row)).map(|row| (row["l"].as_u64().unwrap(), row["n"].as_str().unwrap(), row["x"] == 1)).collect();
            assert_eq!(got, want, "{file} 의 호출하는 곳");
            held += rows.iter().filter(|row| value(row)).count();
            for call in &facts.calls {
                let row = rows.iter().find(|row| row["l"] == call.line && row["n"] == call.name.as_str() && (row["x"] == 1) == call.lexical).unwrap();
                // 정답의 선언 가운데 이 파일의 정의나 맨 바깥 변수.
                let here = row["d"].as_array().unwrap().iter().find(|d| d[0] == *file && (d[4] == true || d[7] == 1)).filter(|_| call.lexical);
                let want = here.map(|d| (d[1].as_str().unwrap(), d[5].as_u64().unwrap() as usize, d[6].as_u64().unwrap() as usize));
                let got = call.target.map(|at| &facts.symbols[at]).map(|symbol| (symbol.name.as_str(), symbol.line, symbol.end_line));
                assert_eq!(got, want, "{file}:{} {} 가 이어진 정의", call.line, call.name);
                linked += got.is_some() as usize;
            }
            let clauses: Vec<&str> = facts.exports.iter().filter(|export| export.name.is_empty()).filter_map(|export| export.local.as_deref()).collect();
            assert_eq!(clauses.len(), 1, "{file} 의 패키지 줄");
            packages.insert((folder(file), clauses[0]));
        }
        assert_eq!((held, linked), (3, 9), "남기지 않은 자리와 같은 파일의 정의로 이은 호출");
        // 한 폴더에 패키지가 둘일 수 있다(shape 와 그 시험용 shape_test).
        let want = [("app", "main"), ("shape", "shape"), ("shape", "shape_test"), ("shape/testdata/unit", "unit")];
        assert_eq!(packages, want.map(|(folder, clause)| (folder.to_string(), clause)).into_iter().collect());
        // 정답이 가리킨 선언 가운데 정의(함수, 메서드, 인터페이스에 적힌 메서드, 타입, 함수 리터럴을 담은 변수)와 패키지 맨 바깥의 변수.
        for d in expected.iter().flat_map(|row| row["d"].as_array().unwrap()) {
            if d[4] != true && d[7] != 1 {
                continue;
            }
            pointed += 1;
            let (file, name, kind) = (d[0].as_str().unwrap(), d[1].as_str().unwrap(), d[3].as_str().unwrap());
            let lines = (d[5].as_u64().unwrap() as usize, d[6].as_u64().unwrap() as usize);
            let symbol = facts[file].symbols.iter().find(|s| s.name == name && (s.line, s.end_line) == lines);
            let Some(symbol) = symbol else { panic!("{file}: {kind} {name} {lines:?} 가 없다") };
            assert_eq!(d[2].as_u64().unwrap() as usize, symbol.line, "{file}: {name} 의 이름이 적힌 줄");
            if matches!(kind, "Method" | "InterfaceMethod") {
                let holder = symbol.container.as_deref().unwrap_or_else(|| panic!("{file}: 메서드 {name} 에 주인이 없다"));
                assert!(symbol.kind == "method" && types.contains(&(folder(file), holder)), "{file}: 메서드 {name} 의 주인 {holder} 는 같은 폴더의 타입이다");
            }
        }
        assert!(pointed > 20, "정답이 가리킨 정의가 {pointed}개뿐이다");
    }

    #[test]
    fn 규칙_파일이_엔진이_읽지_않는_캡처_이름을_적으면_엮지_않는다() {
        const GOOD: lang::Rule = ("rules/good.scm", "(function_definition name: (identifier) @name) @definition.function");
        const TYPO: lang::Rule = ("rules/typo.scm", "(class_definition name: (identifier) @name) @definiton.class");
        // 조건에만 쓰는 이름은 `_` 로 시작하면 된다.
        const ONLY: lang::Rule = ("rules/only.scm", "((identifier) @_which (#eq? @_which \"x\"))");
        let python = |rules| Grammar { extensions: &[], language: || tree_sitter_python::LANGUAGE.into(), rules };
        let error = Rules::new(&python(&[GOOD, TYPO])).err().expect("잘못 적은 역할 이름을 받아들였다");
        assert!(error.starts_with("rules/typo.scm: ") && error.contains("@definiton.class"), "틀린 이름과 그 파일만 알린다: {error}");
        assert!(Rules::new(&python(&[GOOD, ONLY])).is_ok());
        for grammar in lang::LANGS.iter().flat_map(|lang| lang.grammars) {
            if let Err(error) = Rules::new(grammar) {
                panic!("{error}");
            }
        }
    }
    /// 함수 값을 부른 값은 그 함수 타입에 적힌 첫 결과다. 함수 타입을 적은 매개변수와 지역 변수는 부르는 걸음으로 이 파일에서 풀고,
    /// 함수 타입을 적은 필드는 주인의 `이름()` 줄로, 이름 붙인 함수 타입은 조상 줄로 적어 질의할 때 따라간다.
    #[test]
    fn go_의_함수_값을_부른_값은_그_함수_타입에_적힌_첫_결과다() {
        const HEAD: &str = "package p\n\nimport \"sync\"\n\ntype F func() *K\ntype S struct {\n\tf func() *T\n\tn F\n\tg func() (q.T, error)\n\th func() []T\n}\n";
        // 마지막 호출의 (via, field, 값을 낸 호출의 이름, 그 호출이 이어진 정의의 반환 타입).
        let last = |body: &str| {
            let facts = read("a.go", &format!("{HEAD}{body}\n"));
            assert!(!facts.unreadable, "{body}");
            let call = facts.calls.last().unwrap();
            let value = call.value.map(|value| &facts.calls[value]);
            (call.via.clone(), call.field.clone(), value.map(|value| value.name.clone()), value.and_then(|value| value.target).and_then(|target| facts.symbols[target].returns.clone()))
        };
        let got = |via: Option<&str>, field: Option<&str>, from: Option<&str>, returns: Option<&str>| (via.map(str::to_string), field.map(str::to_string), from.map(str::to_string), returns.map(str::to_string));
        // 함수 타입을 적은 매개변수와 지역 변수를 부른 값. 결과가 여럿이면 첫 결과다.
        let called = [
            ("func a(f func() *T) {\n\tf().Do()\n}", "T"), ("func a(f func() (*T, error)) {\n\tx, _ := f()\n\tx.Do()\n}", "T"), ("func a(f func(int) q.T) {\n\tf(1).Do()\n}", "q.T"),
            ("func a() {\n\tvar f func() *T\n\tf().Do()\n}", "T"), ("func a(f func() *T) {\n\tx := f()\n\tx.Do()\n}", "T"),
        ];
        for (body, of) in called {
            assert_eq!(last(body), got(Some(of), None, None, None), "{body}");
        }
        // 이름 붙인 함수 타입의 값은 그 타입이고(n.Do), 부른 값은 그 타입에서 부르는 걸음을 거친 값이다(n().Do). 타입 이름을 부른 것(F(n))은 바꿔 적은 것이라 그 타입 그대로다.
        assert_eq!(last("func a(n F) {\n\tn.Do()\n}"), got(Some("F"), None, None, None));
        assert_eq!(last("func a(n F) {\n\tn().Do()\n}"), got(Some("F"), Some("()"), None, None));
        assert_eq!(last("func a(n F) {\n\tF(n).Do()\n}"), got(None, None, Some("F"), Some("F")));
        // 필드를 부른 값은 값을 낸 호출을 적고, 타입은 주인의 `이름()` 줄에서 온다. 이름 붙인 함수 타입은 그 글자를 조상으로, 그 글자가 주인인 줄에 부르는 걸음과 결과를 적는다.
        assert_eq!(last("func a(s S) {\n\ts.f().Do()\n}"), got(None, None, Some("f"), None));
        let row = |holder: &str, name: &str, of: &str| (holder.to_string(), name.to_string(), of.to_string(), 0);
        let rows = [row("F", "", "func() *K"), row("S", "f", ""), row("S", "f()", "T"), row("S", "g", ""), row("S", "g()", "q.T"), row("S", "h", ""), row("S", "n", "F"), row("func() *K", "()", "K")];
        assert_eq!(go_typed(HEAD), rows);
        // 결과가 타입 매개변수인 필드는 부른 값의 줄을 적지 않는다.
        assert_eq!(go_typed("package p\n\ntype B[T any] struct {\n\tf func() T\n}\n"), [row("B", "f", "")]);
        // 읽지 않는 꼴. 그릇이나 함수를 돌려주는 함수 타입, 둘째 결과, 타입 매개변수와 함수 안에서 선언한 타입인 결과, 미리 선언된 타입, 그릇에서 꺼낸 함수,
        // 안쪽에서 다른 것으로 다시 선언한 이름, 바로 부른 리터럴, 이름 붙인 함수 타입을 적은 필드다.
        let unread = [
            "func a(f func() []T) {\n\tf().Do()\n}", "func a(f func() func() *T) {\n\tf()().Do()\n}", "func a(f func() (error, T)) {\n\t_, x := f()\n\tx.Do()\n}", "func a[T any](f func() T) {\n\tf().Do()\n}",
            "func a(f func() *T) {\n\ttype T struct{}\n\tf().Do()\n}", "func a(f func() string) {\n\tf().Do()\n}", "func a(fs []func() *T) {\n\tfs[0]().Do()\n}",
            "func a(f func() *T) {\n\t{\n\t\tf := 1\n\t\tf().Do()\n\t}\n}", "func a() {\n\tfunc() *T { return nil }().Do()\n}",
        ];
        for body in unread {
            assert_eq!(last(body), got(None, None, None, None), "{body}");
        }
        assert_eq!(last("func a(s S) {\n\ts.n().Do()\n}"), got(None, None, Some("n"), None));
        // 필드나 메서드를 담은 변수를 부른 값도 읽지 않는다. 메서드 값(m.Get)을 필드로 읽으면 끼워 넣은 타입의 같은 이름 필드를 부른 값으로 간다.
        assert_eq!(last("func a(s S) {\n\tg := s.f\n\tg().Do()\n}"), got(None, None, None, None));
        assert_eq!(last("type EV struct{ Get F }\ntype MV struct{ EV }\n\nfunc (MV) Get() *U { return nil }\n\nfunc a(m MV) {\n\tg := m.Get\n\tg().Do()\n}"), got(None, None, None, None));
        // 함수 리터럴 둘을 한 번에 담은 이름과 결과가 타입 매개변수인 리터럴은 반환 타입을 읽지 않는다.
        let literals = read("a.go", "package p\n\nfunc a[E any]() {\n\tx, y := func() *T { return nil }, func() *U { return nil }\n\tz := func() E { return *new(E) }\n\tw := func() *T { return nil }\n}\n");
        assert_eq!(literals.symbols.iter().filter_map(|symbol| Some((symbol.name.as_str(), symbol.returns.as_deref()?))).collect::<Vec<_>>(), [("w", "T")]);

        // sync.OnceValue 와 sync.OnceValues 에 리터럴을 넘겨 선언한 패키지 맨 바깥의 변수 하나는 부른 값이 그 리터럴의 첫 결과다. 그 밖의 변수는 부른 값의 타입이 없다.
        let once = "package p\n\nimport (\n\t\"sync\"\n\ts \"sync\"\n\tx \"example.com/sync\"\n)\n\nvar a T\nvar b F\nvar c = T{}\nvar d = &T{}\nvar e = g()\nvar i, j T\nvar k []T\nvar l func() *T\n\
            var m = sync.OnceValue(func() *T { return nil })\nvar (\n\tn = sync.OnceValues(func() (*U, error) { return nil, nil })\n\to = sync.OnceValue(g)\n\tp = sync.OnceFunc(func() {})\n\
            \tq = s.OnceValue(func() *T { return nil })\n\tr = x.OnceValue(func() *T { return nil })\n\tt F = sync.OnceValue(func() *T { return nil })\n\tu = sync.OnceValue(func() []T { return nil })\n\
            \tv, w = sync.OnceValue(func() *T { return nil }), 1\n\ty = sync.Once(func() *T { return nil })\n)\n\nfunc g() *T {\n\tz := sync.OnceValue(func() *T { return nil })\n\tz()\n\treturn nil\n}\n";
        let facts = read("a.go", once);
        assert_eq!(facts.symbols.iter().filter(|symbol| symbol.kind == "variable").filter_map(|symbol| Some((symbol.name.as_str(), symbol.returns.as_deref()?))).collect::<Vec<_>>(), [("m", "T"), ("n", "U")]);
        // sync 는 이 파일이 "sync" 경로를 그 이름으로 가져온 것이어야 한다. 다른 이름을 붙였거나, 경로가 다르거나, 이름 없이 들여왔으면 읽지 않는다.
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

    /// Java 의 정의와 호출하는 곳. 열쇠와 정의의 줄은 정답 도구(measure/truth-java/Truth.java)의 계약을 따른다.
    /// 이 소스를 저장소 하나로 두고 정답 도구를 돌리면 호출하는 곳 22줄의 열쇠와, 가리킨 정의의 첫 줄과 끝 줄이 여기 적은 것과 같다(2026-12-18).
    #[test]
    fn java_파일을_읽는다() {
        let facts = read("src/p/Outer.java", JAVA);
        assert!(!facts.unreadable);
        // 정의는 타입, 메서드, 생성자, 어노테이션 타입의 요소다. 첫 줄은 어노테이션과 꾸밈말의 줄이고 문서 주석은 들지 않는다.
        // 주인은 감싼 정의다. 타입 몸통 바로 아래의 것은 멤버고, static 을 적었거나 안에 적은 interface, enum, record, 어노테이션 타입, 인터페이스 안의 클래스, 생성자는 타입 이름에서 부르는 멤버다.
        // 이름 없는 클래스와 enum 상수의 몸통에 적은 메서드는 주인이 감싼 정의(메서드, enum)이고 멤버가 아니다. record 의 구성 요소와 enum 상수, 필드는 정의가 아니다.
        // 파일 맨 바깥의 타입은 파일 맨 바깥에 묶인다. 내보내는 이름은 package 줄과 맨 바깥 타입이다. Member types are exported too, under their path (`type_facts`).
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
        // Ancestors and types to look members up in that this file does not declare (Base, Runnable) get empty-spec rows; super(...) building a superclass from another file gets a row named super.
        assert_eq!(imports, [("java.util.List", "List", "List"), ("", "Base", "Base"), ("", "Runnable", "Runnable"), ("", "p", "p"), ("", "Base", "super")]);
        let exports: Vec<_> = facts.exports.iter().map(|export| (export.name.as_str(), export.local.as_deref())).collect();
        // The package row, the top-level type, and each member type under its path from the top-level type.
        let members = [("Outer.Api", Some("Api")), ("Outer.Api.Kept", Some("Kept")), ("Outer.Color", Some("Color")), ("Outer.Inner", Some("Inner")), ("Outer.Nested", Some("Nested"))];
        let members = members.into_iter().chain([("Outer.Point", Some("Point")), ("Outer.Tag", Some("Tag"))]);
        assert_eq!(exports, [("", Some("p")), ("Outer", Some("Outer"))].into_iter().chain(members).collect::<Vec<_>>());
        let typed: Vec<_> = facts.typed.iter().map(|t| (t.holder.as_str(), t.name.as_str(), t.of.as_str(), t.rank)).collect();
        assert_eq!(typed, [("Outer", "", "Base", SUPERCLASS), ("Outer", "later", "Runnable", 0)]);
        // 호출하는 곳의 열쇠는 (이름이 적힌 줄, 이름, 이름만으로 불렀나)다. this(...), super(...) 와 이름 하나로 적은 타입의 new 는 이름만으로 부른 호출이다.
        // 대상을 거친 호출, 점을 적은 타입의 new, 바깥 객체를 거친 new 와 super(...) 는 아니다. 여러 줄에 걸친 호출은 이름의 줄이다.
        // 메서드 참조, 배열을 만드는 식, 인자를 적은 enum 상수, 어노테이션은 자리가 아니다. 람다 몸통과 이름 없는 클래스 안의 호출은 자리다.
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
            ]
        );
        assert!(facts.calls.iter().all(|c| c.value.is_none() && c.arg.is_none()));
    }

    /// Java bare method calls (f()), this.f() and this(...) link to the enclosing types in the same file (`Seek`). The trailing comment on each line is the expectation.
    /// A call links only when, in the innermost type with a method of that name, exactly one method fits the count and no Object or Enum method does.
    /// Types naming an ancestor, anonymous classes, enum constant bodies and records may have methods the engine does not read, so the walk stops there.
    #[test]
    fn java_의_메서드는_감싼_타입에서_인자의_수로_고른다() {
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
        assert_eq!(given, [("one", Some(1)), ("one", Some(0)), ("this", None)], "인자의 수는 메서드 호출에만 적는다");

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
    fn java_의_조상과_조상에서_찾을_호출을_읽는다() {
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
        // Ancestor rows. The superclass has rank SUPERCLASS, interfaces 0. Type arguments are stripped; dotted names stay as written.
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
        // Look-alikes not recorded: Child.this.go(), a class without ancestors that declares the name (Plain, whose go() links in this file instead), enum constant bodies, records,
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
                (13, "go", None, None, None),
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
                (33, "go", None, None, None),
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
    fn java_의_익명_클래스_안의_이름만으로_부른_호출에_다음에_찾을_클래스를_적는다() {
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
    fn java_의_타입_이름을_거친_호출을_찾는_차례대로_잇는다() {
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
    fn java_의_이름만으로_부른_메서드가_감싼_타입에_없는_이름인지_본다() {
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

    /// 손으로 적은 Java 정답(`measure/truth-java/fixture`)과 견준다. 정답이 읽은 파일마다 호출하는 곳의 열쇠 집합이 같고,
    /// 정답이 가리킨 정의(메서드, 생성자, 타입)가 같은 이름, 종류, 첫 줄과 끝 줄로 적힌다. 메서드와 생성자의 주인은 그것을 감싼 타입이다.
    #[test]
    fn java_의_호출하는_곳과_정의가_손으로_적은_정답과_같다() {
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("measure/truth-java/fixture");
        let rows = |name: &str| -> Vec<serde_json::Value> {
            let text = std::fs::read_to_string(fixture.join(name)).unwrap();
            text.lines().map(|line| serde_json::from_str(line).unwrap()).collect()
        };
        let expected = rows("expected.jsonl");
        let read_by_truth: Vec<String> = rows("expected.files.jsonl").iter().filter(|row| row["why"] == "").map(|row| row["file"].as_str().unwrap().to_string()).collect();
        assert_eq!((expected.len(), read_by_truth.len()), (113, 13), "정답이 달라졌다");
        let facts: HashMap<&str, Facts> = read_by_truth.iter().map(|file| (file.as_str(), read(file, &std::fs::read_to_string(fixture.join(file)).unwrap()))).collect();
        for (file, facts) in &facts {
            assert!(!facts.unreadable, "{file}");
            let got: BTreeSet<(u64, &str, bool)> = facts.calls.iter().map(|c| (c.line as u64, c.name.as_str(), c.lexical)).collect();
            let want: BTreeSet<(u64, &str, bool)> = expected.iter().filter(|row| row["f"] == *file).map(|row| (row["l"].as_u64().unwrap(), row["n"].as_str().unwrap(), row["x"] == 1)).collect();
            assert_eq!(got, want, "{file} 의 호출하는 곳");
            // A same-file link points at the definition the truth names. A link to a type is right when the truth's constructor lies inside it (the scorer's rule in measure/calls-compare.mjs).
            for call in facts.calls.iter().filter(|c| c.target.is_some()) {
                let to = &facts.symbols[call.target.unwrap()];
                let row = expected.iter().find(|row| row["f"] == *file && row["l"] == call.line as u64 && row["n"] == call.name.as_str() && (row["x"] == 1) == call.lexical).unwrap();
                let pointed = row["d"].as_array().unwrap().iter().any(|d| d[0] == *file && d[1] == to.name.as_str() && (to.line..=to.end_line).contains(&(d[2].as_u64().unwrap() as usize)));
                assert!(pointed, "{file}:{} {} 를 정답에 없는 {} {} 로 이었다", call.line, call.name, to.kind, to.line);
            }
        }
        let mut pointed = BTreeSet::new();
        for d in expected.iter().flat_map(|row| row["d"].as_array().unwrap()).filter(|d| d[4] == true) {
            let (file, name, kind) = (d[0].as_str().unwrap(), d[1].as_str().unwrap(), d[3].as_str().unwrap());
            let lines = (d[5].as_u64().unwrap() as usize, d[6].as_u64().unwrap() as usize);
            let symbols = &facts[file].symbols;
            let Some(symbol) = symbols.iter().find(|s| s.name == name && (s.line, s.end_line) == lines) else { panic!("{file}: {kind} {name} {lines:?} 가 없다") };
            assert_eq!(symbol.kind, kind.to_lowercase(), "{file}: {name} 의 종류");
            if matches!(kind, "Method" | "Constructor") {
                // 감싼 정의 가운데 가장 안쪽 것. 이름 없는 클래스의 메서드는 그것을 만든 메서드가 감싼다.
                let around = symbols.iter().filter(|s| s.line <= symbol.line && symbol.end_line <= s.end_line && !std::ptr::eq(*s, symbol)).min_by_key(|s| s.end_line - s.line).unwrap();
                assert_eq!(symbol.container.as_deref(), Some(around.name.as_str()), "{file}: {name} 의 주인");
            }
            pointed.insert((file, name, lines));
        }
        assert_eq!(pointed.len(), 38, "정답이 가리킨 정의의 수");
    }

    /// Reads the type written for x in Java calls through a receiver (x.f()). One (name, via, field) per call; every call has its own name.
    #[test]
    fn java_의_대상에_적힌_타입을_읽는다() {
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
    fn java_의_반환_타입과_값을_낸_호출을_읽는다() {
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
        // Each method keeps its own type, also when same-named ones return different types (two): the query follows the one it picks. Type parameters, arrays, void and primitives are not read.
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
                ("n", None),
                ("ret", Some("Ret")),
                ("m", None)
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
                // new T() is a T; an anonymous class is not.
                ("c", Some("Foo"), None, None),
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
    fn java_의_import_문은_적힌_이름과_static_과_별표로_한_줄씩_적는다() {
        let facts = read(
            "a/p/A.java",
            "@Deprecated\npackage  a . p ;\n\nimport a.b.C;\nimport a.b.C.D;\nimport static a.b.C.m;\nimport static a.b.C.*;\nimport a.b.*;\nimport a.b.C;\n\npublic class A {}\ninterface B {}\nenum E { X }\nrecord R(int x) {}\n@interface N {}\n",
        );
        let imports: Vec<_> = facts.imports.iter().map(|import| (import.spec.as_str(), import.name.as_str(), import.local.as_str())).collect();
        assert_eq!(
            imports,
            [("a.b.*", "*", ""), ("a.b.C", "C", "C"), ("a.b.C.D", "D", "D"), ("static a.b.C.*", "*", ""), ("static a.b.C.m", "m", "m")],
            "같은 import 를 두 번 적어도 한 줄이다"
        );
        let exports: Vec<_> = facts.exports.iter().map(|export| (export.name.as_str(), export.local.as_deref())).collect();
        assert_eq!(exports, [("", Some("a.p")), ("A", Some("A")), ("B", Some("B")), ("E", Some("E")), ("N", Some("N")), ("R", Some("R"))], "패키지 줄과 맨 바깥 타입마다 한 줄");
        let none = read("Top.java", "class Top { class Inner {} void f() { class Local { class Deep {} } } }\n");
        assert_eq!(none.exports.iter().map(|export| export.name.as_str()).collect::<Vec<_>>(), ["Top", "Top.Inner"], "package 문이 없으면 패키지 줄이 없다");
        // A type inside a method has no path, nor do its member types. Two types of one simple name in a file get no row.
        let twice = read("Top.java", "class Top { class Inner {} static class Other { class Inner {} } }\n");
        assert_eq!(twice.exports.iter().map(|export| export.name.as_str()).collect::<Vec<_>>(), ["Top", "Top.Other"]);
    }

    /// Argument types (`Call::args`) and parameter types (`Symbol::accepts`) read for choosing overloads by argument type (`overload.rs`).
    /// Read: literals, declared names (parameters, locals, fields, `var x = new T()`), new T() and casts. Not read (`?`): a method call's value, a lambda, this, an array element, a field through a value.
    #[test]
    fn java_의_인자_타입과_매개변수_타입을_읽는다() {
        let source = "package p;\n\nclass A<T> {\n    String name;\n    private void f(int x) {}\n    protected void f(T x, java.util.List<? extends T> xs) {}\n    <U> void g(U u, java.util.List<U> us, Class<?> c, String... rest) {}\n    public void h(java.util.List<String> xs, Map<String, ?> m) {}\n    void run(long n, String[] words, T t) {\n        var made = new StringBuilder();\n        int local = 1;\n        f(1, 2L, 3.0f, 4.0, 'c', true, \"s\", A.class, null, -1, 0x1F);\n        f(name, n, words, t, local, made, new A<String>(), (Object) name);\n        f(made.toString(), x -> x, this, words[0], this.name);\n    }\n}\n";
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
                "?;?;?;?;?",
            ]
        );
    }

    /// A method-call argument whose call links to a method of the same file has the type that method returns. A generic return type, a type variable, an unlinked call and an overload stay unread.
    #[test]
    fn java_의_같은_파일의_메서드가_돌려준_값인_인자는_그_반환_타입으로_읽는다() {
        let source = "package p;\n\nclass A<T> {\n    Foo make() { return null; }\n    java.util.List<Foo> list() { return null; }\n    T held() { return null; }\n    Bar two() { return null; }\n    Bar two(int a) { return null; }\n    void run(Other o) {\n        f(make(), list(), held(), o.other(), two(1), this.make());\n    }\n}\n";
        let facts = read("src/p/A.java", source);
        let args: Vec<_> = facts.calls.iter().filter(|c| c.name == "f").map(|c| c.args.as_deref().unwrap_or("")).collect();
        assert_eq!(args, ["Foo;?;?;?;Bar;Foo"]);
    }
}
