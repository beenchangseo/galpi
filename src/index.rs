//! 그래프를 SQLite 에 담고 디스크의 지금 상태와 맞춘다.
//!
//! 맞추는 일은 `Index::sync` 하나다. 몇 번을 돌려도 "지금 디스크를 처음부터 색인한 그래프"와 같아진다.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    fs, io,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ignore::WalkBuilder;
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, config::DbConfig, params};

use crate::{
    extract::{Binding, Extractor, Facts, Import},
    lang::{self, Lang},
    query::judge,
    typescript::TypeScriptImports,
};

/// 저장 형식이 바뀌면 올린다. 다르면 색인을 버리고 다시 만든다.
const FORMAT: &str = "23";
/// 서버가 `settle` 한 번에 가리려는 호출 수. 파일 단위로 끊으므로 호출이 많은 파일 하나가 이 수를 넘길 수 있다. 한 번이 길면 그동안 온 수정의 반영이 늦는다. `초안` 이다.
pub const SETTLE: usize = 4000;
/// 나눠 가릴 때 한쪽이 맡는 호출 수. 나눈 쪽은 연결을 새로 열고 쓰기가 끝날 때마다 읽어 둔 것을 버려서, 일이 적으면 나누지 않는 쪽이 빠르다. `초안` 이다.
pub const SHARE: usize = 20_000;
/// 연결마다 준비해 두는 SQL 문의 수. 파일 하나를 다시 쓰는 데 문이 열일곱 개 든다.
/// 라이브러리의 기본값(16)으로는 그 문들이 서로를 밀어내, 파일마다 문을 다시 준비한다(outline 의 처음 색인이 4.5% 길었다).
const STATEMENTS: usize = 64;
/// 색인 명령이 호출이 많은 저장소에서 `settle` 한 번에 가리는 호출 수. 기다리는 수정이 없으므로 크게 잡아 여러 코어로 나눈다. `초안` 이다.
const SETTLE_LARGE: usize = 100_000;
/// 호출이 이보다 많은 저장소를 크게 묶어 나눠 가린다. 작은 저장소는 나눠도 줄일 시간이 1초가 안 되고 묶음만큼 메모리가 는다. `초안` 이다.
/// 처음 색인에서 나눠서 줄어든 시간은 호출 10만~11만 개인 TypeScript 저장소 셋에서 0.3~0.4초, 18만~20만 개인 Python 저장소 둘에서 2.6~3.0초였다(`engine-python.md` 4절).
const LARGE: usize = 150_000;
/// 다른 worktree 의 색인을 옮길 때 그쪽의 쓰기가 끝나기를 기다리는 시간. 넘기면 그 worktree 를 건너뛴다. 서버는 띄우는 길에 기다린다. `초안` 이다.
pub const DONOR_WAIT: Duration = Duration::from_secs(2);
/// 이보다 오래된 옮기기 임시 파일은 죽은 프로세스가 남긴 것으로 보고 지운다. 살아 있는 옮기기는 몇 초다. `초안` 이다.
const LEFTOVER: Duration = Duration::from_secs(600);
/// 옮기기 임시 파일의 이름. 뒤에 프로세스 번호가 붙는다.
const STAGED: &str = "index.sqlite.seed-";
/// 갱신 잠금과 초기화 경합을 기다리는 최대 시간. `초안` 이다.
const WRITE_WAIT: Duration = Duration::from_secs(600);

const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
-- shape 는 다른 파일의 호출을 가릴 때 이 파일에서 읽는 줄의 지문이다(`shape`). 파일을 고쳐도 이 값이 그대로면 그 파일의 호출만 다시 가린다.
CREATE TABLE file (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE, hash INTEGER NOT NULL, unreadable INTEGER NOT NULL, shape INTEGER NOT NULL);
-- 정의. binding 은 이름이 묶인 곳이다: module(파일 맨 바깥), local(함수나 블록 안),
-- member(container 의 인스턴스에서 부르는 멤버), static(container 이름에서 바로 부르는 멤버), shared(둘 다. Python 의 메서드). 이름으로 찾아갈 수 없는 정의는 NULL.
-- returns 는 함수와 메서드가 돌려주는 타입의 이름이다. 적힌 그대로이고, 질의할 때 이 파일의 import 를 따라 정의한 파일까지 간다.
-- passes 는 첫 인자와 같은 타입을 돌려주는 함수(add<T>(o: T): T)면 1 이다. 부른 값의 타입은 그 호출의 arg 다.
-- arity is the argument count a method takes, in languages that tell overloads apart by count (Java). With varargs it is the parameter count negated (accepts one fewer and up).
--   NULL when the parameter list could not be read (accepts any count), and for other languages and definitions.
-- params holds the parameter types written on a method, for languages that tell overloads apart by parameter types (Java). Joined with commas as written, without whitespace; varargs get a trailing ....
--   Same-named methods in an ancestor and a descendant override each other only if this text is equal. NULL when the list could not be read, and for other languages and definitions.
-- accepts holds the parameter types that choosing among overloads by argument type compares (Java, `overload.rs`), joined with ';': type variables erased to their first bound,
--   type arguments of wildcards and type variables dropped, varargs as T[]..., '-' first for a private method. NULL where params is NULL.
CREATE TABLE symbol (id INTEGER PRIMARY KEY, file INTEGER NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL,
    container TEXT, binding TEXT, line INTEGER NOT NULL, end_line INTEGER NOT NULL, returns TEXT, passes INTEGER NOT NULL, arity INTEGER, params TEXT, accepts TEXT);
CREATE INDEX symbol_by_file ON symbol (file, name);
CREATE INDEX symbol_by_name ON symbol (name);
-- 호출. caller 는 감싼 정의, target 은 같은 파일 안에서 정해진 정의.
-- target 이 NULL 인 lexical 호출은 가져온 이름이거나 전역 이름이다. 가져온 이름은 질의할 때 import 로 잇는다.
-- receiver 는 대상을 거친 호출의 대상이 이 파일에서 묶이지 않은 이름 하나일 때 그 이름이다. 가져온 이름이면 질의할 때 import 로 잇는다.
-- via 는 대상이 그 이름으로 적힌 타입의 인스턴스일 때 그 이름, field 는 대상이 그 인스턴스의 속성일 때 속성 이름이다(this.x.f() 의 x).
-- 멤버는 질의할 때 그 타입과 조상에서 찾는다(typed).
-- value 는 대상이 같은 파일의 그 호출이 돌려준 값일 때 그 호출이다(f().g() 의 f()). 그 호출이 이어진 정의의 returns 에서 멤버를 찾는다.
-- arg 는 첫 인자의 타입 이름이다(new T() 의 T, 타입을 적은 이름). 적힌 그대로이고, 질의할 때 이 파일의 import 를 따라 간다.
-- arity is the argument count written in a Java method call. NULL when the argument list could not be read, and for other calls.
-- Java bare method calls, this.f() and this(...) get a same-file target when exactly one method of that name in the enclosing type fits the argument count.
-- free is 1 for a Java bare method call when no enclosing or outer type declares that name and none can hold members the engine does not read; otherwise NULL.
--   Only these calls link to statically imported methods (STATIC_IMPORTED in query.rs).
-- args holds the argument types of a Java method call, joined with ';' (literal types, written types of new and casts, declared types of names; '' where not read), as `Call::args` in extract.rs.
--   NULL when the argument list could not be read, and for other calls.
-- outer: for a Java bare call whose via is the T of the anonymous class (new T() { }) around it, the class whose body holds that anonymous class; otherwise NULL.
CREATE TABLE call (id INTEGER PRIMARY KEY, file INTEGER NOT NULL, line INTEGER NOT NULL, name TEXT NOT NULL, lexical INTEGER NOT NULL,
    caller INTEGER, target INTEGER, receiver TEXT, via TEXT, field TEXT, value INTEGER, arg TEXT, arity INTEGER, free INTEGER, args TEXT, outer TEXT);
CREATE INDEX call_by_file ON call (file, name);
CREATE INDEX call_by_name ON call (name);
CREATE INDEX call_by_target ON call (target);
CREATE INDEX call_by_value ON call (value) WHERE value IS NOT NULL;
-- 소스에 적힌 타입. 클래스 holder 의 속성 name 에 적힌 타입 이름이 type 이다. 타입을 이름 하나로 적지 않은 속성은 type 이 '' 이다.
-- name 이 '' 이면 holder 가 extends 로 적은 조상이다.
-- 이름은 적힌 그대로다. 질의할 때 이 파일의 import 를 따라 정의한 파일까지 간다.
-- rank 는 조상(name '')을 적은 차례다. 차례대로 멤버를 찾는 언어(Python)에서만 1부터 적고 그 밖에는 0 이다.
CREATE TABLE typed (file INTEGER NOT NULL, holder TEXT NOT NULL, name TEXT NOT NULL, type TEXT NOT NULL, rank INTEGER NOT NULL);
CREATE INDEX typed_by_holder ON typed (file, holder, name);
-- 내보내는 이름. local 이 있으면 이 파일에서 정의한 것, from_name 이 있으면 다시 내보내는 것. name '*' 는 export * from.
-- from_file 은 색인한 파일, from_other 는 색인하지 않는 저장소 안 파일(선언 파일, json 등)이나 Python 의 이름 공유 패키지(__init__.py 없는 폴더)의 경로.
-- Go 파일은 name 이 '' 인 줄 하나에 그 파일의 패키지 이름을 local 로 적는다. 같은 폴더에서 그 이름이 같은 파일들이 한 패키지다.
-- Java 파일도 name 이 '' 인 줄 하나에 package 문의 이름을 local 로 적는다(package 문이 없으면 그 줄이 없다). 맨 바깥 타입마다 name 과 local 이 그 이름인 줄이다.
--   Java 의 패키지는 폴더가 아니라 이 이름이다. 소스 뿌리가 다른 여러 폴더의 파일이 한 패키지일 수 있다.
--   A member type whose simple name no other type in the file has is a row too: name is its path from the top-level type ('Outer.Inner'), local its simple name.
CREATE TABLE export (file INTEGER NOT NULL, name TEXT NOT NULL, local TEXT, from_spec TEXT, from_file INTEGER, from_other TEXT, from_name TEXT);
CREATE INDEX export_by_file ON export (file, name);
CREATE INDEX export_by_from ON export (from_file);
CREATE INDEX export_by_other ON export (from_other) WHERE from_other IS NOT NULL;
-- 가져오는 이름. target, other 는 import 문자열이 가리키는 파일이고 def_file, def_name 은 다시 내보내기를 따라간 끝의 정의.
-- 통째로 가져온 이름을 거쳐 부른 멤버(ns.f())도 한 줄이다. name 은 f, local 은 'ns.f' 다.
-- Go 의 import 는 파일이 아니라 패키지 폴더를 가리킨다. 그 폴더를 other 에 적는다. 저장소 폴더는 '' 이고, 풀지 못했으면 NULL 이다.
-- Go 파일은 이름만으로 불렀는데 그 파일에서 묶이지 않은 이름마다 spec 이 '' 인 줄을 적는다. name 과 local 이 그 이름이다.
-- 같은 패키지의 파일 하나만 그 이름을 내보내면 def_file, def_name 이 그 정의다. 가져온 이름을 이름만으로 부른 호출과 같은 길로 확정된다.
-- 묶이지 않은 이름 p 를 거쳐 부른 이름(p.X())마다도 spec 이 '' 인 줄을 적는다. name 은 X, local 은 'p.X' 다.
-- p 가 이 파일이 가져온 패키지 하나의 이름이고 그 패키지의 파일 하나만 X 를 내보내면 그 정의다. 통째로 가져온 이름을 거쳐 부른 멤버와 같은 길로 확정된다.
-- Java 의 import 는 문 하나가 한 줄이다. spec 은 적힌 이름이고 static 이면 앞에 'static ', 끝에 * 를 적었으면 뒤에 '.*' 가 붙는다.
--   import a.b.C;          name 'C', local 'C', target 은 C 를 적은 파일, def 는 그 파일의 C. TypeScript 의 import { C } 와 같은 줄이라 new C() 와 C.m() 이 같은 길로 이어진다.
--   import a.b.C.D;        name 'D', local 'D', target 은 맨 바깥 타입 C 를 적은 파일. def is that file's export row 'C.D' if it has one (below), else empty.
--   import static a.b.C.m; name 'm', local 'm', target 은 C 를 적은 파일. m 은 내보내는 이름이 아니라 def 가 비어 있다. 멤버를 찾을 주인(C)은 spec 의 끝에서 둘째 마디다.
--   import static a.b.C.*; name '*', local '', target 은 C 를 적은 파일, def 는 (그 파일, '*').
--   import a.b.C.*;        a.b.C 가 타입으로 풀리면 static 과 같다. 아니면 패키지다.
--   import a.b.*;          name '*', local '', 패키지 a.b 의 파일이 저장소에 있으면 other 가 패키지 이름 'a.b' 다. 경로가 아니다.
--   풀지 못했거나(저장소 밖, 같은 타입을 적은 파일 가운데 하나를 고르지 못함) 이름 없는 패키지의 타입이면 target 과 other 가 비어 있다.
--   Some rows are not import statements: spec is '' and name, local are a type name the file uses but does not declare (T in new T(), T.f()). Only files with a package line have them.
--     def is the top-level type of that name in the same package, else the type from the only star-imported package that has it (`java_scope`). target and other are empty.
--     So new T() and T.f() link the same way as calls through import {C}. Rows importing a member type are linked separately by MEMBER_TYPE in query.rs.
CREATE TABLE import (file INTEGER NOT NULL, spec TEXT NOT NULL, name TEXT NOT NULL, local TEXT NOT NULL,
    target INTEGER, other TEXT, def_file INTEGER, def_name TEXT);
CREATE INDEX import_by_file ON import (file, local);
CREATE INDEX import_by_target ON import (target);
CREATE INDEX import_by_def ON import (def_file, def_name);
CREATE INDEX import_by_other ON import (other) WHERE other IS NOT NULL;
-- The empty-spec rows alone, with every column the walk reads from them (SIBLING, SIBLINGS, BRIDGE and RENAMED in query.rs). Each judging connection collects them once per chunk;
-- without this index that read scans the whole table (vscode: 330,194 rows, 16 of them empty-spec, read by every worker of every chunk).
CREATE INDEX import_by_package ON import (def_file, def_name, file, local, name) WHERE spec = '';
-- TypeScript 와 JavaScript 의 import 나 다시 내보내기를 풀면서 읽은 설정. 알림을 받는 연결이 달라도 같은 설정을 다시 읽는다.
CREATE TABLE typescript_input (path TEXT PRIMARY KEY) WITHOUT ROWID;
-- 대상을 거친 호출을 질의가 어느 쪽으로 답하는지 미리 가려 둔 것. 파일 file 의 호출 call 이 이름 name 을 불렀다.
-- tied 는 적힌 타입을 따라가 파일 def 의 멤버로 확정된 호출이고, loose 는 어디로도 정하지 못한 미확정 호출이다.
-- 같은 파일, 줄, 감싼 정의에서 같은 이름을 여러 번 불렀으면 한 줄만 둔다. 질의의 답이 그렇게 센다.
-- loose_file 은 이름과 파일마다 loose 의 줄 수다. 흔한 이름은 미확정 호출이 많아 질의마다 세지 않고, 답의 순서인 경로 순서로 읽는다.
CREATE TABLE tied (def INTEGER NOT NULL, name TEXT NOT NULL, file INTEGER NOT NULL, call INTEGER NOT NULL, PRIMARY KEY (def, name, file, call)) WITHOUT ROWID;
CREATE INDEX tied_by_file ON tied (file);
CREATE TABLE loose (name TEXT NOT NULL, file INTEGER NOT NULL, call INTEGER NOT NULL, PRIMARY KEY (name, file, call)) WITHOUT ROWID;
CREATE TABLE loose_file (name TEXT NOT NULL, path TEXT NOT NULL, file INTEGER NOT NULL, n INTEGER NOT NULL, PRIMARY KEY (name, path)) WITHOUT ROWID;
-- 호출을 다시 가려야 하는 파일. 줄이 하나라도 있으면 질의는 가려 둔 것을 쓰지 않고 그 자리에서 가린다.
-- seed 가 1 이면 다른 파일이 그 파일에서 읽는 줄이나 가져오는 이름이 달라진 것이고, 그 파일을 거쳐 타입을 따라가는 파일까지는 아직 넓히지 않았다.
CREATE TABLE stale (file INTEGER PRIMARY KEY, seed INTEGER NOT NULL);
";

/// 무엇을 다시 볼지.
pub enum Scan<'a> {
    /// 폴더를 걸어 모든 파일을 본다. 처음 색인과 서버를 띄울 때 쓴다.
    Everything,
    /// 바뀌었다고 알림이 온 경로만 본다.
    Paths(&'a [PathBuf]),
}

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    /// 파일 구성이나 설정이 바뀌었을 수 있어 모든 import 를 다시 풀었다.
    pub structural: bool,
    /// 고치지 않은 파일에서 다시 맞춘 연결 수.
    pub relinked: usize,
    /// 그래프가 달라져 시점이 올라갔다.
    pub changed: bool,
}

pub struct Index {
    root: PathBuf,
    db: Connection,
    typescript: TypeScriptImports,
    /// Python 의 import 를 푸는 뿌리. 파일 구성이나 설정이 바뀌면 버리고 다시 찾는다.
    python: Option<Python>,
    /// Go 의 import 를 푸는 모듈 지도. 파일 구성이나 설정이 바뀌면 버리고 다시 만든다.
    go_modules: Option<GoModules>,
    extractor: Extractor,
    /// 색인하지 않는 파일 가운데 있다는 것을 이미 그래프에 반영한 경로.
    /// 빌드 결과물처럼 계속 바뀌는 파일 때문에 매번 폴더를 다시 걷지 않으려는 것이다.
    seen: HashSet<PathBuf>,
    /// 마지막으로 폴더를 걸을 때 본 폴더와 링크. 저장소 기준 경로다. 없어진 경로가 폴더였는지는 없어진 뒤에는 알 수 없어서 적어 둔다.
    folders: HashSet<String>,
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// 색인 파일의 기본 자리. worktree 안에 두므로 worktree 마다 따로다.
/// 파일이 없으면 같은 저장소의 다른 worktree 의 색인을 옮겨 놓는다. 옮기지 못하면 한 줄 알리고 비워 둔다. 그러면 처음부터 색인한다.
pub fn default_db(root: &Path) -> io::Result<PathBuf> {
    let dir = root.join(".galpi");
    fs::create_dir_all(&dir)?;
    let ignore = dir.join(".gitignore");
    if !ignore.exists() {
        fs::write(ignore, "*\n")?;
    }
    let db = dir.join("index.sqlite");
    if !db.exists() {
        sweep(&dir);
        let began = Instant::now();
        match seed(root, &db) {
            Ok(Some(donor)) => eprintln!("{}: starting from the index of {} ({} ms)", env!("CARGO_PKG_NAME"), donor.display(), began.elapsed().as_millis()),
            Ok(None) => {}
            Err(error) => eprintln!("{}: indexing from scratch: {error}", env!("CARGO_PKG_NAME")),
        }
    }
    Ok(db)
}

/// 색인 자리 `db` 에 같은 저장소의 다른 worktree 의 색인을 옮겨 놓는다. 옮겨 온 worktree 를 돌려준다. 쓸 만한 것이 없으면 None 이다.
/// 옮긴 그래프는 그 worktree 의 것이다. 첫 `sync` 가 이 worktree 의 파일로 맞추기 전에는 질의가 읽지 않는다(`view`).
fn seed(root: &Path, db: &Path) -> Result<Option<PathBuf>, Error> {
    // 쓰기 기록만 남은 자리에 놓으면 SQLite 가 그 기록을 놓은 파일에 덧입혀 파일이 깨진다.
    if beside(db, "-wal").exists() {
        return Err(format!("{} is in the way", beside(db, "-wal").display()).into());
    }
    let root = fs::canonicalize(root)?;
    let listed = Command::new("git").arg("-C").arg(&root).args(["worktree", "list", "--porcelain"]).output();
    let Some(listed) = listed.ok().filter(|listed| listed.status.success()) else { return Ok(None) };
    let found = worktrees(&String::from_utf8_lossy(&listed.stdout)).into_iter().filter_map(|(path, head)| Some((fs::canonicalize(path).ok()?, head)));
    let Some(donors) = donors(&root, found.collect()) else { return Ok(None) };
    let staged = db.with_file_name(format!("{STAGED}{}", std::process::id()));
    let mut skipped = Vec::new();
    for donor in donors {
        let from = donor.join(".galpi").join("index.sqlite");
        if !from.exists() {
            continue;
        }
        match snapshot(&from, &donor, &staged).and_then(adopt) {
            Ok(adopted) => {
                place(adopted, db)?;
                return Ok(Some(donor));
            }
            Err(error) => skipped.push(format!("{}: {error}", donor.display())),
        }
    }
    if skipped.is_empty() { Ok(None) } else { Err(skipped.join("; ").into()) }
}

/// `git worktree list --porcelain` 의 (폴더, 체크아웃된 커밋). 저장소만 있는 항목(bare)은 뺀다.
fn worktrees(porcelain: &str) -> Vec<(PathBuf, Option<String>)> {
    let mut found = Vec::new();
    for block in porcelain.split("\n\n") {
        let field = |key: &str| block.lines().find_map(|line| line.strip_prefix(key));
        if let (Some(path), false) = (field("worktree "), block.lines().any(|line| line == "bare")) {
            found.push((PathBuf::from(path), field("HEAD ").map(str::to_string)));
        }
    }
    found
}

/// 옮겨 올 worktree 의 차례. 체크아웃된 커밋이 이 worktree 와 같은 것이 먼저고, 그다음은 git 이 적은 차례다. 모두 정규화한 경로다.
/// 이 worktree 가 목록에 없으면 None 이다. worktree 안의 폴더를 뿌리로 주었으면 다른 worktree 의 색인은 다른 폴더 기준의 경로라 쓸 수 없다.
fn donors(ours: &Path, listed: Vec<(PathBuf, Option<String>)>) -> Option<Vec<PathBuf>> {
    let head = listed.iter().find(|(path, _)| path == ours)?.1.clone();
    let (mut same, other): (Vec<_>, Vec<_>) = listed.into_iter().filter(|(path, _)| path != ours).partition(|(_, found)| *found == head);
    same.extend(other);
    Some(same.into_iter().map(|(path, _)| path).collect())
}

/// `db` 옆의 SQLite 파일(`-wal`, `-shm`).
fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// 옮기는 동안의 임시 파일. 놓지 못하고 버려지면 그 이름들을 지운다. 놓은 뒤에 지우면 놓은 이름만 남는다.
struct Staged(PathBuf);

impl Staged {
    /// 같은 이름으로 남은 것을 먼저 지운다. 남의 쓰기 기록이 남아 있으면 옮긴 파일을 열 때 그것이 덧입혀진다.
    /// 블록 복제(macOS 의 clonefile)는 받는 이름이 없어야 된다.
    fn new(path: &Path) -> io::Result<Staged> {
        let staged = Staged(path.to_path_buf());
        for name in staged.names() {
            match fs::remove_file(name) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            }
        }
        Ok(staged)
    }

    fn names(&self) -> [PathBuf; 3] {
        [self.0.clone(), beside(&self.0, "-wal"), beside(&self.0, "-shm")]
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        for name in self.names() {
            let _ = fs::remove_file(name);
        }
    }
}

/// 다른 worktree 의 색인에서 커밋된 한 시점을 옮긴 것. 아직 그 색인의 `instance` 를 달고 있어 자리에 놓을 수 없다.
pub struct Taken(Staged);

/// 새 `instance` 를 달고 쓰기 기록을 접어, 파일 하나로 온전한 것. `place` 는 이것만 받는다.
pub struct Adopted(Staged);

/// 다른 worktree(`donor`)의 색인 `from` 에서 커밋된 한 시점을 `staged` 와 그 `-wal` 로 옮긴다.
/// 그쪽의 쓰기 잠금을 쥔 채 옮긴다. 그동안 쓰기 기록에는 커밋이 붙지 않고 기록이 처음부터 다시 쓰이지도 않는다.
/// 다른 연결이 그사이 체크포인트로 본 파일에 옮겨 적는 페이지는 모두 옮긴 쓰기 기록에 있어, 옮긴 것을 열 때 기록이 덮는다.
pub fn snapshot(from: &Path, donor: &Path, staged: &Path) -> Result<Taken, Error> {
    let taken = Taken(Staged::new(staged)?);
    let mut db = Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    // 이 연결을 닫을 때 그쪽의 쓰기 기록을 본 파일에 옮겨 적지 않는다. 남의 색인에는 쓰지 않는다.
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.busy_timeout(DONOR_WAIT)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if meta(&tx, "format")?.as_deref() != Some(FORMAT) {
        return Err("its index has another format".into());
    }
    // 그 색인도 아직 다른 worktree 의 그래프다. 옮기면 그 그래프가 둘째 다리를 건너온다.
    if meta(&tx, "root")?.as_deref() != Some(&*fs::canonicalize(donor)?.to_string_lossy()) {
        return Err("its index holds another folder's graph".into());
    }
    if !tx.query_row("SELECT EXISTS (SELECT 1 FROM file)", [], |row| row.get::<_, bool>(0))? {
        return Err("its index is empty".into());
    }
    for (path, copy) in [(from.to_path_buf(), staged.to_path_buf()), (beside(from, "-wal"), beside(staged, "-wal"))] {
        // 블록을 복제하기 전에 아직 디스크에 내리지 않은 쓰기를 내린다.
        match fs::File::open(&path) {
            Ok(file) => file.sync_all()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound && path != from => continue,
            Err(error) => return Err(error.into()),
        }
        fs::copy(&path, &copy)?;
    }
    tx.rollback()?;
    Ok(taken)
}

/// 옮긴 것에 새 `instance` 를 적고 쓰기 기록을 본 파일에 접는다. 그래프와 `root` 는 옮겨 온 그대로다. `root` 가 이 worktree 와 달라 첫 `sync` 전에는 답에 쓰이지 않는다.
pub fn adopt(taken: Taken) -> Result<Adopted, Error> {
    let Taken(staged) = taken;
    let db = Connection::open_with_flags(&staged.0, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.execute("UPDATE meta SET value = ?1 WHERE key = 'instance'", [instance(&staged.0)])?;
    let busy: bool = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    db.close().map_err(|(_, error)| error)?;
    // 쓰기 기록과 떨어진 파일을 놓으면 기록에만 있던 커밋을 잃는다.
    if busy || beside(&staged.0, "-wal").exists() {
        return Err("the copy kept its write-ahead log".into());
    }
    Ok(Adopted(staged))
}

/// 옮긴 것을 색인 자리 `db` 에 놓는다. 이름이 이미 있으면 다른 프로세스가 먼저 놓았거나 만든 것이고, 그 파일을 쓴다.
/// 이름을 바꿔 놓지 않는다. 바꾸기는 있는 이름을 덮어, 다른 프로세스가 열어 둔 색인을 갈아 치운다.
pub fn place(adopted: Adopted, db: &Path) -> io::Result<()> {
    match fs::hard_link(&adopted.0.0, db) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// 죽은 프로세스가 남긴 옮기기 임시 파일을 지운다. 이름 대신 나이로 가린다. 다른 프로세스가 지금 옮기는 파일을 지우지 않으려는 것이다.
fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let old = entry.metadata().ok().and_then(|found| age(&found)).is_some_and(|age| age > LEFTOVER);
        if old && entry.file_name().to_string_lossy().starts_with(STAGED) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// 파일의 inode 가 마지막으로 바뀐 뒤 지난 시간. 수정 시각은 쓰지 않는다. 블록을 복제한 파일은 원본의 수정 시각을 물려받는다(macOS 의 clonefile).
fn age(found: &fs::Metadata) -> Option<Duration> {
    #[cfg(unix)]
    let changed = UNIX_EPOCH + Duration::from_secs(u64::try_from(std::os::unix::fs::MetadataExt::ctime(found)).ok()?);
    #[cfg(not(unix))]
    let changed = found.modified().ok()?;
    SystemTime::now().duration_since(changed).ok()
}

/// 색인 파일마다 다른 값. 그래프 시점에 들어가, 다른 색인 파일에서 받은 이어받기 표식이 통하지 않게 한다.
fn instance(salt: &Path) -> String {
    let mut seed = DefaultHasher::new();
    (SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_nanos()), std::process::id(), salt).hash(&mut seed);
    format!("{:x}", seed.finish())
}

/// 읽기만 하는 연결. 쓰는 쪽을 기다리지 않는다.
pub fn reader(db_path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.set_prepared_statement_cache_capacity(STATEMENTS);
    Ok(db)
}

fn meta(db: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    db.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0)).optional()
}

/// 빈 파일이나 우리가 만든 색인만 다시 쓸 수 있다. 첫 저장 형식부터 있던 표와 메타데이터로 확인한다.
fn current_format(db: &Connection, path: &Path) -> Result<bool, Error> {
    let (objects, tables): (i64, i64) = db.query_row(
        "SELECT COUNT(*), COALESCE(SUM(type = 'table' AND name IN ('meta', 'file', 'symbol', 'call', 'export', 'import')), 0) FROM sqlite_master",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if objects == 0 {
        return Ok(false);
    }
    let wrong_file = || format!("{} is not an index file", path.display());
    if tables != 6 || !db.query_row("SELECT COUNT(*) = 2 FROM pragma_table_info('meta') WHERE name IN ('key', 'value')", [], |row| row.get::<_, bool>(0))? {
        return Err(wrong_file().into());
    }
    let format = meta(db, "format")?;
    if !format.as_ref().and_then(|format| format.parse::<u32>().ok()).is_some_and(|format| format > 0)
        || !meta(db, "root")?.is_some_and(|root| Path::new(&root).is_absolute())
        || !meta(db, "instance")?.is_some_and(|instance| u64::from_str_radix(&instance, 16).is_ok())
        || !meta(db, "counter")?.is_some_and(|counter| counter.parse::<u64>().is_ok())
    {
        return Err(wrong_file().into());
    }
    Ok(format.as_deref() == Some(FORMAT))
}

fn initialize(db: &mut Connection, root: &Path, path: &Path) -> Result<(), Error> {
    // 앞선 서버가 표를 만들고 처음 갱신의 쓰기를 잡을 수 있다. 쓰기를 오래 기다리면 맞는 표를 읽을 기회가 없다.
    db.busy_timeout(Duration::ZERO)?;
    let began = Instant::now();
    loop {
        match try_initialize(db, root, path) {
            Err(error) if began.elapsed() < WRITE_WAIT
                && matches!(error.downcast_ref::<rusqlite::Error>().and_then(rusqlite::Error::sqlite_error_code), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)) =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}

fn try_initialize(db: &mut Connection, root: &Path, path: &Path) -> Result<(), Error> {
    // 사용자 DB 인지는 저널 모드를 바꾸기 전에 읽기로 확인한다. 이미 맞는 색인은 갱신 중이어도 읽을 수 있다.
    let (current, mode) = {
        let read = db.transaction()?;
        (current_format(&read, path)?, read.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))?)
    };
    // WAL 전환은 트랜잭션 밖에서만 할 수 있다. 파일 없는 SQLite 연결은 한 연결 안에서만 쓴다.
    if mode != "wal" && db.path() != Some("") {
        let mode: String = db.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if mode != "wal" {
            return Err(format!("{}: cannot enable WAL (journal mode {mode})", path.display()).into());
        }
    }
    if current {
        return Ok(());
    }

    // 먼저 열린 연결이 그사이 스키마를 만들었을 수 있다. 쓰기 잠금 아래서 다시 확인한다.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if current_format(&tx, path)? {
        return Ok(());
    }
    tx.execute_batch("DROP TABLE IF EXISTS meta; DROP TABLE IF EXISTS file; DROP TABLE IF EXISTS symbol;
        DROP TABLE IF EXISTS call; DROP TABLE IF EXISTS typed; DROP TABLE IF EXISTS export; DROP TABLE IF EXISTS import;
        DROP TABLE IF EXISTS tied; DROP TABLE IF EXISTS loose; DROP TABLE IF EXISTS loose_file; DROP TABLE IF EXISTS stale; DROP TABLE IF EXISTS typescript_input;")?;
    tx.execute_batch(SCHEMA)?;
    let instance = instance(root);
    for (key, value) in [("format", FORMAT), ("root", &root.to_string_lossy()), ("instance", &instance), ("counter", "0")] {
        tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", [key, value])?;
    }
    tx.commit()?;
    Ok(())
}

/// 색인 상태의 지문. 색인을 만들 때 정한 값과, 그래프가 달라질 때마다 오르는 번호다.
pub fn fingerprint(db: &Connection) -> rusqlite::Result<String> {
    Ok(format!("{}.{}", meta(db, "instance")?.unwrap_or_default(), meta(db, "counter")?.unwrap_or_default()))
}

/// 질의가 그래프를 읽는 하나뿐인 문.
pub enum View<'a> {
    /// 이 worktree 의 파일로 맞춘 그래프를 읽는 시점.
    Mine(Transaction<'a>),
    /// 다른 폴더의 파일로 맞춘 그래프다. 옮겨 온 색인이 첫 `sync` 를 마치지 않았거나 worktree 폴더가 옮겨졌다. 색인 상태의 지문만 준다.
    Foreign(String),
}

/// 그래프가 `root` 의 것인지를 읽기 시점 하나 안에서 본다. 지문도 그 시점에서 읽으므로, 본 뒤에 끝난 `sync` 가 답에 섞이지 않는다.
pub fn view<'a>(db: &'a Connection, root: &Path) -> rusqlite::Result<View<'a>> {
    let tx = db.unchecked_transaction()?;
    if meta(&tx, "root")?.as_deref() == Some(&*root.to_string_lossy()) {
        return Ok(View::Mine(tx));
    }
    Ok(View::Foreign(fingerprint(&tx)?))
}

impl Index {
    /// `root` 는 worktree 의 가장 위 폴더다. 색인 파일이 없거나 형식이 다르면 새로 만든다.
    /// 다른 폴더의 그래프가 든 파일(옮겨 온 색인, 폴더째 옮긴 worktree)은 그대로 두고, 첫 `sync` 가 이 폴더로 맞춘다.
    pub fn open(root: &Path, db_path: &Path) -> Result<Index, Error> {
        let root = fs::canonicalize(root)?;
        let mut db = Connection::open(db_path)?;
        db.set_prepared_statement_cache_capacity(STATEMENTS);
        initialize(&mut db, &root, db_path)?;
        // 같은 worktree 에 서버가 둘이면 갱신 쓰기를 번갈아 한다.
        db.busy_timeout(WRITE_WAIT)?;
        // 커밋마다 디스크 동기화를 기다리지 않는다. 전원이 끊기면 마지막 커밋을 잃을 수 있지만 색인은 소스에서 다시 만든다.
        // 처음 색인은 쓰기 기록(WAL)을 색인만큼 키운다. 색인에 옮겨 적은 뒤에는 이 크기로 줄인다.
        db.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA journal_size_limit = 67108864;")?;
        let typescript = TypeScriptImports::new(&root);
        Ok(Index { root, db, typescript, python: None, go_modules: None, extractor: Extractor::default(), seen: HashSet::new(), folders: HashSet::new() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn db(&self) -> &Connection {
        &self.db
    }

    /// 규칙을 미리 엮어 둔다. 띄운 서버가 첫 수정을 읽을 때 엮는 시간을 내지 않게 한다.
    pub fn warm(&mut self) {
        let has = |lang: &&Lang| {
            let like: Vec<String> = lang.grammars.iter().flat_map(|grammar| grammar.extensions).map(|extension| format!("path LIKE '%.{extension}'")).collect();
            self.db.query_row(&format!("SELECT EXISTS (SELECT 1 FROM file WHERE {})", like.join(" OR ")), [], |row| row.get(0)).unwrap_or(true)
        };
        self.extractor.warm(lang::LANGS.iter().filter(has));
    }

    /// 그래프를 디스크의 지금 상태와 맞춘다. 한 트랜잭션으로 쓴다.
    pub fn sync(&mut self, scan: Scan) -> rusqlite::Result<Report> {
        let root = &self.root;
        self.typescript.begin();
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // 다른 폴더의 파일로 맞춘 그래프다. 어느 파일이 다른지 알림으로는 알 수 없으므로 모든 파일을 본다.
        // 쓰기 잠금 안에서 보므로, 같은 파일을 연 두 프로세스 가운데 먼저 쓴 쪽만 맞춘다.
        let foreign = meta(&tx, "root")?.as_deref() != Some(&*root.to_string_lossy());
        let scan = if foreign { Scan::Everything } else { scan };
        let stored: BTreeMap<String, (i64, i64)> = tx
            .prepare("SELECT path, id, hash FROM file")?
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect::<Result<_, _>>()?;

        // 1. 무엇을 다시 볼지 정한다. structural 은 "파일 구성이나 설정이 달라졌을 수 있다"는 뜻이고, 그러면 폴더를 다시 걷는다.
        let mut structural = matches!(scan, Scan::Everything);
        let mut look: BTreeSet<String> = BTreeSet::new();
        let mut appeared: Vec<&PathBuf> = Vec::new();
        if let Scan::Paths(paths) = scan {
            for path in paths {
                let Some(rel) = path.strip_prefix(root).ok().and_then(Path::to_str) else { continue };
                if rel.split('/').any(|part| matches!(part, ".git" | ".galpi")) {
                    continue;
                }
                // 설치된 패키지가 달라지면 같은 import 문자열이 다른 곳으로 풀릴 수 있다. workspace 링크가 그렇다.
                if rel.split('/').any(lang::skips) {
                    structural = true;
                    continue;
                }
                // 다른 연결이 읽은 설정과 그 설정이 든 폴더도 같은 쓰기 시점에서 본다.
                let (below, after) = (format!("{rel}/"), format!("{rel}0"));
                let resolver_input: bool = tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM typescript_input WHERE path = ?1 OR (path >= ?2 AND path < ?3))")?
                    .query_row(params![rel, below, after], |row| row.get(0))?;
                // 설정 파일이면서 코드인 파일(setup.py)은 내용도 다시 읽는다.
                if is_config(rel) || resolver_input {
                    structural = true;
                    if lang::of(rel).is_none() {
                        continue;
                    }
                }
                let kind = fs::symlink_metadata(path).ok().map(|found| found.file_type());
                if kind.is_none() {
                    self.seen.remove(path);
                }
                if stored.contains_key(rel) {
                    if kind.is_some_and(|kind| kind.is_file()) {
                        look.insert(rel.to_string());
                    } else {
                        structural = true;
                    }
                } else if kind.is_some_and(|kind| kind.is_dir()) {
                    structural = true;
                } else if kind.is_some() {
                    // 색인하지 않는 파일이 새로 생겼을 수 있다. 새 코드 파일이거나, import 가 가리킬 수 있는 다른 파일이다.
                    if !self.seen.contains(path) {
                        appeared.push(path);
                        structural = true;
                    }
                } else {
                    // 없어졌다. 색인한 파일이 든 폴더였거나, import 가 가리키던 파일이나 그런 파일이 든 폴더였으면 다시 본다.
                    // Python 의 모듈 파일은 가리키는 import 가 없어도 다시 본다. 같은 모듈이 다른 프로젝트 둘에 있으면 잇지 않으므로(`Python::rooted`),
                    // 색인하지 않는 쪽(스텁, 무시 목록에 든 .py)이 없어지면 그 import 가 남은 쪽으로 이어진다.
                    // 폴더나 링크였으면 그 아래를 보던 import 가 있을 수 있다. 알림은 그 경로 하나에만 온다.
                    // ponytail: 색인에 적지 않은 것은 이름과 지난번에 걸은 목록으로만 가린다. 무시 목록에 든 폴더가 통째로 없어지면 보지 못한다. 그때는 import 를 풀며 본 경로를 색인에 적어 둔다.
                    let probed = lang::is_module(rel) || self.folders.contains(rel);
                    let (below, after) = (format!("{rel}/"), format!("{rel}0"));
                    let pointed: bool = tx
                        .prepare_cached(
                            "SELECT EXISTS (SELECT 1 FROM import WHERE other = ?1 OR (other > ?2 AND other < ?3))
                                 OR EXISTS (SELECT 1 FROM export WHERE from_other = ?1 OR (from_other > ?2 AND from_other < ?3))",
                        )?
                        .query_row(params![rel, below, after], |row| row.get(0))?;
                    if probed || pointed || stored.range(below.clone()..).next().is_some_and(|(path, _)| path.starts_with(&below)) {
                        structural = true;
                    }
                }
            }
        }
        let mut report = Report { structural, ..Report::default() };
        let mut removed: Vec<i64> = Vec::new();
        let mut added: HashSet<String> = HashSet::new();
        // 패키지 파일에 없는 이름을 하위 모듈로 보는 언어(Python)의 파일이 생기거나 없어졌다. 패키지에서 가져온 이름이 하위 모듈인지가 달라질 수 있다.
        let packaged = |path: &String| lang::of(path).is_some_and(|lang| !lang.package_init.is_empty());
        let mut submodules_moved = false;
        // 표지 파일로 프로젝트를 찾아 import 를 푸는 언어. 그 언어의 파일이 있을 때만 뿌리를 찾는다.
        let rooted = |path: &String| lang::of(path).filter(|lang| !lang.markers.is_empty());
        // 모듈 파일로 import 를 푸는 언어. 언어 표에 모듈 파일을 설정 파일로 적은 줄이다. 그 언어의 파일이 있을 때만 모듈 지도를 만든다.
        let moduled = |path: &String| lang::of(path).filter(|lang| lang.config.contains(&GoModules::MODULE));
        if structural {
            let (disk, markers, configs, folders) = walk(root);
            self.folders = folders;
            removed = stored.iter().filter(|(path, _)| !disk.contains(*path)).map(|(_, &(id, _))| id).collect();
            added = disk.iter().filter(|path| !stored.contains_key(*path)).cloned().collect();
            submodules_moved = added.iter().any(packaged) || stored.keys().any(|path| packaged(path) && !disk.contains(path));
            self.python = disk.iter().find_map(rooted).map(|lang| Python::new(lang, root, &disk, &markers));
            self.go_modules = disk.iter().find_map(moduled).map(|lang| GoModules::new(lang, root, &disk, &configs));
            // 폴더가 통째로 없어지면 그 안의 파일은 알림이 따로 오지 않을 수 있다. 지금 없는 경로는 잊는다.
            self.seen.retain(|path| fs::symlink_metadata(path).is_ok());
            let unindexed = |path: &&PathBuf| !path.strip_prefix(root).ok().and_then(Path::to_str).is_some_and(|rel| disk.contains(rel));
            self.seen.extend(appeared.into_iter().filter(unindexed).cloned());
            if matches!(scan, Scan::Everything) {
                look = disk;
            } else {
                look.extend(added.iter().cloned());
                look.retain(|path| disk.contains(path));
            }
        }

        // 2. 없어진 파일을 지우고, 새 파일의 자리를 먼저 만든다. 새 파일끼리 서로 가리킬 수 있어서다.
        // 패키지 줄이 있는 파일이 없어지면 같은 폴더의 파일들이 이름만으로 찾던 정의가 달라질 수 있다. 줄을 지우기 전에 그 폴더를 적어 둔다.
        let mut rescope: BTreeSet<String> = BTreeSet::new();
        let java_file = |path: &str| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java));
        let mut java_names_moved = stored.iter().any(|(path, &(id, _))| removed.contains(&id) && java_file(path));
        for id in &removed {
            let packaged: Option<String> =
                tx.prepare_cached("SELECT f.path FROM file f JOIN export e ON e.file = f.id AND e.name = '' WHERE f.id = ?1")?.query_row([id], |row| row.get(0)).optional()?;
            rescope.extend(packaged.map(|path| parent(&path).to_string()));
            // 이 파일이 다른 파일의 타입에 단 멤버를 읽던 호출은 그 타입의 파일을 거쳐 왔다. 줄을 지우기 전에 그 파일에서 넓히게 적어 둔다.
            for host in hosts(&tx, *id)? {
                tx.prepare_cached(MARK)?.execute(params![host, true])?;
            }
            forget(&tx, *id)?;
            tx.execute("DELETE FROM stale WHERE file = ?1", [id])?;
            for table in ["symbol", "call", "typed", "export", "import"] {
                tx.execute(&format!("DELETE FROM {table} WHERE file = ?1"), [id])?;
            }
            tx.execute("DELETE FROM file WHERE id = ?1", [id])?;
        }
        for path in look.iter().filter(|path| added.contains(*path)) {
            tx.execute("INSERT INTO file (path, hash, unreadable, shape) VALUES (?1, 0, 0, 0)", [path])?;
        }
        report.removed = removed.len();
        report.added = added.len();

        // 3. 내용이 달라진 파일을 다시 읽어 정의, 호출, 내보내기를 쓴다.
        // ponytail: 파일을 하나씩 읽는다. 처음 색인이 느리면 파일별 추출을 여러 스레드로 나눈다. 추출은 파일끼리 독립이다.
        // Python 의 뿌리와 Go 의 모듈 지도는 파일 구성이 그대로면 앞서 찾은 것을 쓴다. 이 프로세스에서 처음이면 폴더를 걸어 찾는다.
        let python = stored.keys().find_map(rooted).filter(|_| self.python.is_none());
        let go = stored.keys().find_map(moduled).filter(|_| self.go_modules.is_none());
        if python.is_some() || go.is_some() {
            let (disk, markers, configs, _) = walk(root);
            if let Some(lang) = python {
                self.python = Some(Python::new(lang, root, &disk, &markers));
            }
            if let Some(lang) = go {
                self.go_modules = Some(GoModules::new(lang, root, &disk, &configs));
            }
        }
        let no_python = Python::default();
        let python = self.python.as_ref().unwrap_or(&no_python);
        let no_modules = GoModules::default();
        let go_modules = self.go_modules.as_ref().unwrap_or(&no_modules);
        // 경로가 파일인지 폴더인지 본 것은 갱신 한 번 안에서만 쓴다.
        python.seen.borrow_mut().clear();
        python.solved.borrow_mut().iter_mut().for_each(HashMap::clear);
        let work = Work {
            tx: &tx,
            root,
            typescript: &self.typescript,
            python,
            go_modules,
            touched: RefCell::default(),
            rescope: RefCell::new(rescope),
            packages: RefCell::default(),
            names: RefCell::default(),
            java_types: RefCell::default(),
        };
        let mut rewritten: Vec<Rewritten> = Vec::new();
        // 처음 색인은 모든 파일을 읽는다. 규칙을 미리 한꺼번에 엮어 둔다.
        if stored.is_empty() && !look.is_empty() {
            self.extractor.warm(look.iter().filter_map(|path| lang::of(path)));
        }
        for rel in &look {
            let path = root.join(rel);
            let (hash, facts) = match fs::read(&path) {
                Ok(bytes) => {
                    let mut hasher = DefaultHasher::new();
                    bytes.hash(&mut hasher);
                    let hash = hasher.finish() as i64;
                    if !added.contains(rel) && stored.get(rel).is_some_and(|&(_, old)| old == hash) {
                        continue;
                    }
                    match String::from_utf8(bytes) {
                        Ok(source) => (hash, self.extractor.extract(&path, &source)),
                        Err(_) => (hash, Facts { unreadable: true, ..Facts::default() }),
                    }
                }
                Err(_) => (0, Facts { unreadable: true, ..Facts::default() }),
            };
            let id = work.file_id(rel)?.expect("앞에서 자리를 만든 파일");
            let types_before = if java_file(rel) { declared_types(&tx, id)? } else { Vec::new() };
            let read = if java_file(rel) && !added.contains(rel) { Some(read_rows(&tx, id)?) } else { None };
            let (exports_changed, kept, hosts) = work.rewrite(id, &path, hash, &facts)?;
            let types_moved = java_file(rel) && declared_types(&tx, id)? != types_before;
            rewritten.push(Rewritten { id, path, calls: facts.calls.len(), imports: facts.imports, exports_changed, types_moved, kept, hosts, read });
        }
        report.modified = rewritten.len() - report.added.min(rewritten.len());

        // 패키지 줄이나 내보내는 이름이 달라진 폴더마다, 고치지 않은 파일이 패키지에서 찾아 둔 이름을 다시 찾는다.
        // 가져오는 이름을 쓰기(4) 전에 한다. 다시 쓴 파일의 줄은 위에서 지워 아직 없으므로 고치지 않은 파일의 줄만 본다. 처음 색인에서는 볼 줄이 없다.
        // 다시 쓴 파일의 줄은 4 가 내보내기를 모두 쓴 뒤에 적으므로 처음부터 맞다. 4 뒤에 하면 그 줄을 그 파일이 가져온 폴더 수만큼 다시 본다.
        let mut memo = Memo::new();
        let folders = work.rescope.take();
        for folder in &folders {
            report.relinked += work.relink_folder(&mut memo, folder)?;
        }
        // A Java package is a name, not a folder: when a package line or a top-level type changes, every Java file's empty-spec rows are looked up again.
        if !folders.is_empty() {
            report.relinked += work.relink_java(&mut memo)?;
        }

        // 4. 가져오는 이름을 쓴다. 내보내기를 모두 쓴 뒤라야 정의를 찾을 수 있다.
        for file in &rewritten {
            work.put_imports(&mut memo, file)?;
        }

        // 5. 고치지 않은 파일의 연결을 다시 맞춘다.
        // Java 의 import 는 다른 파일이 적은 package 문과 맨 바깥 타입으로 풀린다. 그것이 달라진 Java 파일이 있으면 파일 구성이 그대로여도 Java 의 import 를 모두 다시 푼다.
        let java = |path: &Path| path.to_str().and_then(lang::of).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java));
        let moved = match structural {
            true => work.resolve_again(false)?,
            false if rewritten.iter().any(|file| file.exports_changed && java(&file.path)) => work.resolve_again(true)?,
            false => 0,
        };
        report.relinked += moved;
        if moved > 0 || submodules_moved {
            // import 나 다시 내보내기가 가리키는 파일이 달라졌다. 그 전에 찾아 둔 정의는 버리고 모든 연결을 다시 맞춘다.
            memo.clear();
            report.relinked += work.relink_all(&mut memo)?;
        } else {
            // 가리키는 파일이 그대로면, 정의가 달라질 수 있는 곳은 내보내는 이름이 바뀐 파일을 거치는 연결뿐이다.
            for file in rewritten.iter().filter(|file| file.exports_changed) {
                report.relinked += work.relink_through(&mut memo, file.id)?;
            }
        }

        // 6. 내용이 달라진 파일과 가져오는 이름이 다시 맞춰진 파일은 호출을 다시 가려야 한다. 가리는 일은 아래 7 이나 `settle` 이 한다.
        // 다른 파일이 읽는 줄과 그 줄이 따라가는 가져온 이름이 그대로인 파일은 그 파일의 호출만 다시 가린다(seed 0).
        // 본문만 고친 수정이 그렇다. 나머지는 그 파일을 거쳐 타입을 따라가는 파일까지 넓힌다(seed 1).
        {
            let mut mark = tx.prepare_cached(MARK)?;
            let mut reshaped: Vec<i64> = Vec::new();
            let mut narrowed: Vec<(i64, BTreeSet<String>)> = Vec::new();
            for file in &rewritten {
                let same = match &file.kept {
                    Some((names, before)) => *before == work.links(file.id, names)?,
                    None => false,
                };
                // 이 파일이 멤버를 단 타입의 파일이 달라졌으면 고치기 전의 그 파일에서도 넓힌다. 그 파일을 거쳐 이 파일의 멤버를 읽던 호출이 있다.
                // 지금의 그 파일로는 이 파일에서 넓혀 간다(`settle_some`). 빌드에서 빠지게 된 파일은 지문이 그대로여도 여기서 걸린다.
                let moved = hosts(&tx, file.id)? != file.hosts;
                // A Java file whose rows changed only in members (`members_moved`) is widened below to the calls of those names only.
                let members = match &file.read {
                    Some(before) if !same && !moved && !file.exports_changed && !file.types_moved => members_moved(&tx, file.id, before)?,
                    _ => None,
                };
                // Only a change to the names `inherited` looks up across the repository (exports, declared types) moves an unresolved ancestor. A new method does not.
                java_names_moved |= (file.exports_changed || file.types_moved || moved) && java(&file.path);
                if !same && java(&file.path) && members.is_none() {
                    reshaped.push(file.id);
                }
                mark.execute(params![file.id, (!same || moved) && members.is_none()])?;
                narrowed.extend(members.map(|names| (file.id, names)));
                for host in file.hosts.iter().filter(|_| moved) {
                    mark.execute(params![host, true])?;
                }
            }
            for id in work.touched.take() {
                mark.execute(params![id, true])?;
            }
            // Java's walk looks up ancestor names that no import resolves (outside the repository when no repo type has that name) and package-qualified ancestor names across all types and packages of the repository (`inherited` in query.rs).
            // That path has no import row, so widening (`settle_some`) never reaches it. When a Java file appears, disappears or changes the rows other files read, widen from every file naming such an ancestor.
            // A file whose rows changed but whose names did not still matters to files naming one of its types package-qualified (a.b.C): their walk lands in it without an import row.
            // ponytail: re-judges all such files whichever type names changed. If structural edits that rename types get slow on large repos, collect the changed names and packages and pick only the files naming them.
            if java_names_moved {
                let unresolved: Vec<(i64, String)> = tx
                    .prepare_cached(
                        "SELECT DISTINCT f.id, f.path FROM typed t JOIN file f ON f.id = t.file
                          WHERE t.name = '' AND NOT EXISTS (SELECT 1 FROM import i WHERE i.file = t.file AND i.def_file IS NOT NULL
                                AND i.local = CASE instr(t.type, '.') WHEN 0 THEN t.type ELSE substr(t.type, 1, instr(t.type, '.') - 1) END)",
                    )?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<_, _>>()?;
                for (id, _) in unresolved.iter().filter(|(_, path)| java_file(path)) {
                    mark.execute(params![id, true])?;
                }
            } else {
                let mut naming = tx.prepare_cached(NAMING)?;
                for file in reshaped {
                    let ids: Vec<i64> = naming.query_map([file], |row| row.get(0))?.collect::<Result<_, _>>()?;
                    for id in ids {
                        mark.execute(params![id, true])?;
                    }
                }
            }
            // The files widening would reach from such a file (and from the files naming its types package-qualified, as above) re-judge their calls only when they call a changed name.
            // Every lookup of a member or constructor in another file is by the called name or by the name of a call on whose value it was made, and that call is in the same file.
            for (id, names) in narrowed {
                let hit: HashSet<i64> = tx
                    .prepare_cached(&format!("WITH RECURSIVE hit(file) AS (SELECT ?1 UNION {} {WIDEN}) SELECT file FROM hit", NAMING.replacen("DISTINCT ", "", 1)))?
                    .query_map([id], |row| row.get(0))?
                    .collect::<Result<_, _>>()?;
                let mut calling = tx.prepare_cached("SELECT DISTINCT file FROM call WHERE name = ?1")?;
                for name in &names {
                    let files: Vec<i64> = calling.query_map([name], |row| row.get(0))?.collect::<Result<_, _>>()?;
                    for file in files.into_iter().filter(|file| hit.contains(file)) {
                        mark.execute(params![file, false])?;
                    }
                }
            }
        }
        // 7. 다시 가릴 것이 이번에 고친 파일의 호출뿐이고 적으면 여기서 가린다. 본문만 고친 수정이 그렇다.
        // 그러면 반영이 끝난 때 다시 가릴 파일이 남지 않아, 바로 다음 질의도 가려 둔 것을 읽는다.
        // 넓힐 파일이 있거나 앞서 미뤄 둔 것이 남아 있으면 `settle` 에 맡긴다. 그 일은 반영의 시간에 들지 않아야 한다.
        let (waiting, widening): (usize, usize) = tx.query_row("SELECT COUNT(*), COALESCE(SUM(seed), 0) FROM stale", [], |row| Ok((row.get(0)?, row.get(1)?)))?;
        if waiting > 0 && widening == 0 && waiting == rewritten.len() && rewritten.iter().map(|file| file.calls).sum::<usize>() <= SETTLE {
            settle_some(&tx, usize::MAX, usize::MAX)?;
        }

        // 이제 이 폴더의 그래프다. 시점도 새로 정해, 맞추기 전의 파일에서 받은 이어받기 표식이 통하지 않게 한다.
        if foreign {
            tx.execute("UPDATE meta SET value = ?1 WHERE key = 'root'", [&*root.to_string_lossy()])?;
            tx.execute("UPDATE meta SET value = ?1 WHERE key = 'instance'", [instance(root)])?;
        }
        report.changed = foreign || report.removed + rewritten.len() + report.relinked > 0;
        if report.changed {
            tx.execute("UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'counter'", [])?;
        }
        // 모든 import 와 다시 내보내기를 풀었을 때만 이전 입력 목록을 버린다. 연결과 목록은 함께 커밋한다.
        if structural {
            tx.execute("DELETE FROM typescript_input", [])?;
        }
        let inputs = self.typescript.take_reads();
        if !inputs.is_empty() {
            let mut keep = tx.prepare_cached("INSERT OR IGNORE INTO typescript_input (path) VALUES (?1)")?;
            for path in inputs {
                keep.execute([path])?;
            }
        }
        tx.commit()?;
        Ok(report)
    }

    /// 미뤄 둔 호출 가리기를 끝까지 한다. 색인 명령이 쓴다.
    pub fn settle_all(&mut self) -> rusqlite::Result<()> {
        let calls: usize = self.db.query_row("SELECT COUNT(*) FROM call", [], |row| row.get(0))?;
        let chunk = if calls > LARGE { SETTLE_LARGE } else { SETTLE };
        while !self.settle(chunk, SHARE)? {}
        Ok(())
    }

    /// 미뤄 둔 호출 가리기를 한 묶음 한다. 파일을 하나씩 더해 호출이 `calls` 개를 채우면 거기까지만 한다. 남은 것이 없으면 true 다.
    /// 묶음의 호출이 `share` 보다 많으면 한쪽이 `share` 개를 넘지 않게, 코어 수까지 나눠 가린다.
    /// 가려 둔 것은 그래프에서 나오는 값이라 질의의 답을 바꾸지 않는다. 그래서 그래프 시점은 올리지 않는다.
    pub fn settle(&mut self, calls: usize, share: usize) -> rusqlite::Result<bool> {
        // 서버는 알림을 반영할 때마다 여기를 부른다. 가릴 것이 없으면 쓰기를 쥐지 않고 돌아간다.
        if !self.db.query_row("SELECT EXISTS (SELECT 1 FROM stale)", [], |row| row.get::<_, bool>(0))? {
            return Ok(true);
        }
        // 파일 없는 SQLite 연결의 그래프는 다른 연결에서 읽을 수 없다.
        let share = if self.db.path() == Some("") { usize::MAX } else { share };
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let done = settle_some(&tx, calls, share)?;
        tx.commit()?;
        Ok(done)
    }

    /// 그래프 전체를 정해진 순서의 글자로 늘어놓는다. 두 그래프가 같은지 견주는 데 쓴다. 번호 대신 경로와 이름으로 적는다.
    pub fn dump(&self) -> rusqlite::Result<Vec<String>> {
        // 가리키는 번호가 있는데 그 줄이 없으면 끊긴 연결이다. NULL 과 구별해 적는다.
        let path = |table: &str, id: &str| format!("CASE WHEN {id} IS NOT NULL AND {table}.id IS NULL THEN '!끊김' ELSE {table}.path END");
        let queries = [
            "SELECT 'file', path, hash, unreadable, shape FROM file".to_string(),
            "SELECT 'symbol', f.path, s.name, s.kind, s.container, s.binding, s.line, s.end_line, s.returns, s.passes, s.arity, s.params, s.accepts
               FROM symbol s JOIN file f ON f.id = s.file"
                .to_string(),
            "SELECT 'call', f.path, c.line, c.name, c.lexical, c.caller IS NOT NULL, k.name, k.line, c.target IS NOT NULL, t.name, t.line,
                    c.receiver, c.via, c.field, c.value IS NOT NULL, v.line, v.name, c.arg, c.arity, c.free, c.args, c.outer
               FROM call c JOIN file f ON f.id = c.file LEFT JOIN symbol k ON k.id = c.caller LEFT JOIN symbol t ON t.id = c.target
               LEFT JOIN call v ON v.id = c.value"
                .to_string(),
            "SELECT 'typed', f.path, t.holder, t.name, t.type FROM typed t JOIN file f ON f.id = t.file".to_string(),
            format!(
                "SELECT 'export', f.path, e.name, e.local, e.from_spec, {}, e.from_other, e.from_name
                   FROM export e JOIN file f ON f.id = e.file LEFT JOIN file g ON g.id = e.from_file",
                path("g", "e.from_file")
            ),
            format!(
                "SELECT 'import', f.path, i.spec, i.name, i.local, {}, i.other, {}, i.def_name
                   FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target LEFT JOIN file d ON d.id = i.def_file",
                path("t", "i.target"),
                path("d", "i.def_file")
            ),
            // 가려 둔 호출. 어느 호출이 대표로 남았는지는 적지 않는다. 줄과 감싼 정의가 같으면 같은 줄이다.
            "SELECT 'tied', h.name, f.path, CASE WHEN f.id IS NULL OR c.id IS NULL OR d.id IS NULL THEN '!끊김' END, c.line, k.container, k.name, d.path
               FROM tied h LEFT JOIN file f ON f.id = h.file LEFT JOIN call c ON c.id = h.call AND c.file = h.file AND c.name = h.name
               LEFT JOIN symbol k ON k.id = c.caller LEFT JOIN file d ON d.id = h.def"
                .to_string(),
            "SELECT 'loose', h.name, f.path, CASE WHEN f.id IS NULL OR c.id IS NULL THEN '!끊김' END, c.line, k.container, k.name
               FROM loose h LEFT JOIN file f ON f.id = h.file LEFT JOIN call c ON c.id = h.call AND c.file = h.file AND c.name = h.name
               LEFT JOIN symbol k ON k.id = c.caller"
                .to_string(),
            "SELECT 'loose_file', l.name, l.path, l.n, CASE WHEN f.path IS NOT l.path THEN '!끊김' END FROM loose_file l LEFT JOIN file f ON f.id = l.file".to_string(),
        ];
        let mut lines = Vec::new();
        for sql in queries {
            let mut statement = self.db.prepare(&sql)?;
            let columns = statement.column_count();
            let mut rows = statement.query([])?;
            while let Some(row) = rows.next()? {
                let cell = |i| {
                    row.get_ref(i).map(|value| match value {
                        rusqlite::types::ValueRef::Null => "-".to_string(),
                        rusqlite::types::ValueRef::Integer(n) => n.to_string(),
                        rusqlite::types::ValueRef::Text(text) => format!("'{}'", String::from_utf8_lossy(text)),
                        other => format!("{other:?}"),
                    })
                };
                let cells: Vec<String> = (0..columns).map(cell).collect::<Result<_, _>>()?;
                lines.push(cells.join("|"));
            }
        }
        lines.sort();
        Ok(lines)
    }
}

/// 무시 목록과, 언어마다 정한 설정 파일과 프로젝트의 표지(`lang::LANGS`). 바뀌면 import 가 풀리는 곳이나 색인 대상이 달라질 수 있다.
fn is_config(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    matches!(name, ".gitignore" | ".ignore") || lang::is_config(name)
}

/// Python 의 import 를 푸는 뿌리(design.md 3절).
/// 프로젝트는 표지 파일이 있고 `__init__.py` 가 없는 폴더다. 저장소 폴더는 언제나 프로젝트다.
/// 프로젝트의 뿌리는 그 폴더, 그 아래 `src`, `pyproject.toml` 이 선언한 소스 폴더다.
#[derive(Default)]
struct Python {
    /// (프로젝트 폴더, 그 뿌리들). 깊은 폴더가 앞이다. 모두 절대 경로다.
    projects: Vec<(PathBuf, Vec<PathBuf>)>,
    /// 경로가 파일인지(true) 폴더인지(false). 없으면 None 이다. 갱신 한 번 안에서만 쓴다.
    /// 경로의 글자 그대로를 열쇠로 쓴다. `Path` 를 열쇠로 쓰면 찾을 때마다 경로를 마디로 쪼개 읽는다.
    seen: RefCell<HashMap<OsString, Option<bool>>>,
    /// 프로젝트마다, 점으로 시작하지 않는 import 문자열을 뿌리들에서 찾은 결과(`rooted`). 갱신 한 번 안에서만 쓴다.
    /// 바깥 패키지를 가져오는 문자열은 모든 프로젝트의 뿌리를 다 뒤져야 없다는 것을 안다. 파일마다 다시 뒤지면 프로젝트가 많은 저장소에서 갱신의 대부분이 이 일이다.
    solved: RefCell<Vec<HashMap<String, Rooted>>>,
}

/// 뿌리들에서 찾은 결과. 앞이 true 면 뒤가 답이다. false 면 뒤는 이름 공유 패키지로만 찾은 것이고, 파일의 위 폴더를 더 본다.
type Rooted = (bool, Option<(PathBuf, bool)>);

impl Python {
    /// `code` 는 색인할 파일, `markers` 는 표지 파일의 저장소 기준 경로다.
    fn new(lang: &Lang, root: &Path, code: &BTreeSet<String>, markers: &[String]) -> Python {
        let mut folders: BTreeSet<&str> = markers.iter().map(|path| path.rsplit_once('/').map_or("", |(folder, _)| folder)).collect();
        folders.retain(|folder| !lang.package_init.first().is_some_and(|init| code.contains(&format!("{folder}/{init}"))));
        folders.insert("");
        let mut projects: Vec<(PathBuf, Vec<PathBuf>)> = folders
            .into_iter()
            .map(|folder| {
                let folder = root.join(folder);
                let mut roots = vec![folder.clone()];
                for extra in std::iter::once(folder.join("src")).chain(declared(&folder)) {
                    if extra.is_dir() && !roots.contains(&extra) {
                        roots.push(extra);
                    }
                }
                (folder, roots)
            })
            .collect();
        projects.sort_by(|a, b| b.0.components().count().cmp(&a.0.components().count()).then_with(|| a.0.cmp(&b.0)));
        let solved = RefCell::new(vec![HashMap::new(); projects.len()]);
        Python { projects, seen: RefCell::default(), solved }
    }

    fn kind(&self, path: &Path) -> Option<bool> {
        if let Some(&known) = self.seen.borrow().get(path.as_os_str()) {
            return known;
        }
        let kind = fs::metadata(path).ok().map(|found| found.is_file());
        self.seen.borrow_mut().insert(path.as_os_str().to_os_string(), kind);
        kind
    }

    /// 폴더 `dir` 이 패키지일 때 그것을 가리키는 것. `__init__.py` 가 있으면 그 파일이고, 없으면 폴더다(이름 공유 패키지).
    fn package(&self, lang: &Lang, dir: &Path) -> Option<(PathBuf, bool)> {
        for init in lang.package_init {
            if self.kind(&dir.join(init)) == Some(true) {
                return Some((dir.join(init), true));
            }
        }
        (self.kind(dir) == Some(false)).then(|| (dir.to_path_buf(), false))
    }

    /// 뿌리 `root` 아래에서 모듈 `parts` 를 찾는다. 돌려주는 것은 (경로, 파일인가)다. 패키지가 모듈 파일보다, 모듈 파일이 이름 공유 패키지보다 먼저다.
    fn find(&self, lang: &Lang, root: &Path, parts: &[&str]) -> Option<(PathBuf, bool)> {
        let mut dir = root.to_path_buf();
        for (index, part) in parts.iter().enumerate() {
            let last = index + 1 == parts.len();
            let below = dir.join(part);
            match self.package(lang, &below) {
                Some(found @ (_, true)) if last => return Some(found),
                Some((_, true)) => {}
                folder => {
                    for end in lang.module_suffixes {
                        let module = format!("{part}{end}");
                        if self.kind(&dir.join(&module)) == Some(true) {
                            return last.then(|| (dir.join(&module), true));
                        }
                    }
                    if last || folder.is_none() {
                        return folder;
                    }
                }
            }
            dir = below;
        }
        None
    }

    /// `from` 파일이 적은 import 문자열이 가리키는 것. (경로, 파일인가)다. `lang` 은 그 파일의 언어이고, 패키지 파일과 모듈 파일의 이름을 준다.
    fn resolve(&self, lang: &Lang, repo: &Path, from: &Path, spec: &str) -> Option<(PathBuf, bool)> {
        let level = spec.bytes().take_while(|&byte| byte == b'.').count();
        let parts: Vec<&str> = spec[level..].split('.').filter(|part| !part.is_empty()).collect();
        let here = from.parent()?;
        if level > 0 {
            // 상대 import 는 파일 위치로 푼다.
            let mut base = here;
            for _ in 1..level {
                base = base.parent().filter(|dir| dir.starts_with(repo))?;
            }
            return if parts.is_empty() { self.package(lang, base) } else { self.find(lang, base, &parts) };
        }
        if parts.is_empty() {
            return None;
        }
        let own = self.projects.iter().position(|(folder, _)| here.starts_with(folder))?;
        let known = self.solved.borrow()[own].get(spec).cloned();
        let (settled, found) = known.unwrap_or_else(|| {
            let rooted = self.rooted(lang, own, &parts);
            self.solved.borrow_mut()[own].insert(spec.to_string(), rooted.clone());
            rooted
        });
        if settled {
            return found;
        }
        // 패키지가 아닌 위 폴더. 그 폴더에서 스크립트를 돌릴 때 탐색 경로가 되는 자리다.
        // 패키지 폴더에서는 찾지 않는다. 바깥 패키지와 이름이 같은 저장소 폴더로 잘못 이어진다.
        for dir in here.ancestors().take_while(|dir| dir.starts_with(repo)) {
            if !lang.package_init.first().is_some_and(|init| self.kind(&dir.join(init)) == Some(true)) {
                if let Some(found @ (_, true)) = self.find(lang, dir, &parts) {
                    return Some(found);
                }
            }
        }
        found
    }

    /// 프로젝트 `own` 의 파일이 적은 모듈 `parts` 를 프로젝트들의 뿌리에서 찾는다. 적은 파일이 어디 있는지는 읽지 않는다.
    fn rooted(&self, lang: &Lang, own: usize, parts: &[&str]) -> Rooted {
        // 자기 프로젝트의 뿌리가 먼저다. 이름 공유 패키지로만 찾은 것은 다른 뿌리에 진짜 모듈이 없을 때 쓴다.
        let mut spare = None;
        for root in &self.projects[own].1 {
            match self.find(lang, root, parts) {
                Some(found @ (_, true)) => return (true, Some(found)),
                folder => spare = spare.or(folder),
            }
        }
        // 다른 프로젝트의 뿌리에서는 하나로만 풀릴 때 잇는다. 둘 이상이면 어느 것인지 알 수 없다.
        let mut others: Vec<PathBuf> = Vec::new();
        for (_, roots) in self.projects.iter().enumerate().filter(|(index, _)| *index != own).map(|(_, project)| project) {
            for root in roots {
                match self.find(lang, root, parts) {
                    Some((path, true)) if !others.contains(&path) => others.push(path),
                    Some((_, true)) => {}
                    folder => spare = spare.or(folder),
                }
            }
        }
        match others.len() {
            0 => (false, spare),
            1 => (true, others.pop().map(|path| (path, true))),
            _ => (true, None),
        }
    }
}

/// `pyproject.toml` 이 선언한 소스 폴더. 읽는 자리는 다섯이다(prototype-python.md 2절):
/// setuptools 의 `packages.find.where` 와 `package-dir`, pytest 의 `pythonpath`, mypy 의 `mypy_path`, pyright 의 `extraPaths`.
fn declared(project: &Path) -> Vec<PathBuf> {
    declared_in(project).unwrap_or_default()
}

fn declared_in(project: &Path) -> Option<Vec<PathBuf>> {
    let document = fs::read_to_string(project.join("pyproject.toml")).ok()?.parse::<toml_edit::DocumentMut>().ok()?;
    let mut found: Vec<String> = Vec::new();
    for keys in [
        &["setuptools", "packages", "find", "where"][..],
        &["setuptools", "package-dir"],
        &["pytest", "ini_options", "pythonpath"],
        &["mypy", "mypy_path"],
        &["pyright", "extraPaths"],
    ] {
        let Some(item) = keys.iter().try_fold(document.as_item().get("tool")?, |item, key| item.get(key)) else { continue };
        // 글자 하나에 여럿을 적는 자리가 있다. 빈칸, 쌍점, 쉼표로 나눈다.
        match (item.as_str(), item.as_array(), item.as_table_like()) {
            (Some(text), ..) => found.extend(text.split([' ', ':', ',']).filter(|part| !part.is_empty()).map(str::to_string)),
            (_, Some(list), _) => found.extend(list.iter().filter_map(|value| value.as_str()).map(str::to_string)),
            (.., Some(table)) => found.extend(table.iter().filter_map(|(_, value)| value.as_str()).map(str::to_string)),
            _ => {}
        }
    }
    // 폴더 이름을 정리한다(./src, src/). 프로젝트 밖을 가리키는 것은 그대로 둔다. 뿌리는 어디든 될 수 있다.
    Some(found.iter().map(|path| project.join(path).components().collect()).collect())
}

/// Go 의 import 경로를 푸는 모듈 지도. 폴더를 걸으며 본 모듈 파일(`go.mod`)과 워크스페이스 파일(`go.work`)로 만든다.
/// 폴더는 저장소 기준 경로이고 저장소 폴더는 "" 다. `vendor` 폴더에서는 찾지 않고, `require` 에 적힌 판은 읽지 않는다.
#[derive(Default)]
struct GoModules {
    /// 모듈 폴더 → 그 모듈의 파일이 가져올 수 있는 모듈의 (경로, 폴더). 경로가 긴 것이 앞이고, 경로가 같으면 자기 모듈이 앞이다.
    /// 가져올 수 있는 모듈은 자기 모듈, 그 모듈을 `use` 로 적은 워크스페이스의 모듈들, 상대 경로로 바꿔 끼운(`replace`) 모듈이다.
    /// 같은 저장소의 다른 모듈이라도 여기 없으면 잇지 않는다. 빌드는 그 모듈을 저장소 밖(모듈 캐시)에서 읽는다.
    modules: HashMap<String, Vec<(String, String)>>,
    /// 색인하는 파일이 바로 든 폴더.
    packages: HashSet<String>,
}

impl GoModules {
    const MODULE: &'static str = "go.mod";
    const WORKSPACE: &'static str = "go.work";

    /// `code` 는 색인할 파일, `configs` 는 걸으며 본 설정 파일의 저장소 기준 경로다.
    fn new(lang: &Lang, root: &Path, code: &BTreeSet<String>, configs: &[String]) -> GoModules {
        let named = |path: &&String| [Self::MODULE, Self::WORKSPACE].contains(&path.rsplit('/').next().unwrap_or(path));
        let files: Vec<(&str, String)> = configs.iter().filter(named).map(|path| (path.as_str(), fs::read_to_string(root.join(path)).unwrap_or_default())).collect();
        GoModules::of(lang, code, &files)
    }

    /// `files` 는 모듈 파일과 워크스페이스 파일의 (저장소 기준 경로, 내용)이다.
    fn of(lang: &Lang, code: &BTreeSet<String>, files: &[(&str, String)]) -> GoModules {
        // 모듈 폴더 → (모듈 경로, 바꿔 끼운 폴더들). 워크스페이스 폴더 → (use 로 적은 폴더들, 바꿔 끼운 폴더들).
        let mut declared: HashMap<&str, (Option<String>, Vec<String>)> = HashMap::new();
        let mut workspaces: HashMap<&str, (Vec<String>, Vec<String>)> = HashMap::new();
        for (path, text) in files {
            let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
            let lines = directives(text);
            let first = |verb: &'static str| lines.iter().filter(move |(found, _)| found == verb).filter_map(|(_, words)| words.first());
            // `replace 경로 [판] => 대상`. 대상이 상대 경로일 때만 저장소 안의 폴더다. 다른 모듈 경로나 절대 경로면 저장소 밖이다.
            let swapped = || lines.iter().filter(|(verb, _)| verb == "replace").filter_map(|(_, words)| words.iter().skip_while(|word| *word != "=>").nth(1));
            let replaced: Vec<String> = swapped().filter(|to| to.starts_with('.')).filter_map(|to| within(folder, to)).collect();
            if name == Self::MODULE {
                declared.insert(folder, (first("module").next().filter(|path| !path.is_empty()).cloned(), replaced));
            } else {
                workspaces.insert(folder, (first("use").filter_map(|to| within(folder, to)).collect(), replaced));
            }
        }
        let mut modules = HashMap::new();
        for (&own, (_, replaced)) in &declared {
            // 워크스페이스는 모듈 폴더에서 위로 올라가며 처음 만나는 것 하나다. 그 워크스페이스가 이 모듈을 적지 않았으면 쓰지 않는다.
            let workspace = above(own).find_map(|folder| workspaces.get(folder)).filter(|(uses, _)| uses.iter().any(|used| used == own));
            let usable = [own].into_iter().chain(workspace.into_iter().flat_map(|(uses, replaced)| uses.iter().chain(replaced)).map(String::as_str)).chain(replaced.iter().map(String::as_str));
            let mut usable: Vec<(String, String)> = usable.filter_map(|folder| Some((declared.get(folder)?.0.clone()?, folder.to_string()))).collect();
            usable.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
            modules.insert(own.to_string(), usable);
        }
        let packages = code.iter().filter(|path| lang.grammar(path).is_some()).map(|path| parent(path).to_string()).collect();
        GoModules { modules, packages }
    }

    /// 파일 `from` 이 적은 import 경로 `spec` 이 가리키는 폴더. 표준 라이브러리, 저장소 밖의 모듈, 모듈에 들지 않은 파일이면 None 이다.
    fn folder(&self, from: &str, spec: &str) -> Option<String> {
        let own = self.module_of(parent(from))?;
        // 경로가 spec 의 앞머리인 모듈 가운데 가장 긴 것 하나만 본다. 앞머리는 `/` 에서 끝나야 한다. m/ab 는 m/a 의 아래가 아니다.
        let (module, rest) = self.modules[own].iter().find_map(|(path, module)| {
            let rest = spec.strip_prefix(path.as_str())?;
            (rest.is_empty() || rest.starts_with('/')).then_some((module, rest))
        })?;
        let folder = match (module.is_empty(), rest.is_empty()) {
            (_, true) => module.clone(),
            (true, false) => rest[1..].to_string(),
            (false, false) => format!("{module}{rest}"),
        };
        // 패키지는 그 언어의 파일이 바로 든 폴더다. 그 폴더가 더 안쪽 모듈에 들면 다른 모듈의 패키지다.
        (self.packages.contains(&folder) && self.module_of(&folder) == Some(module)).then_some(folder)
    }

    /// 폴더가 속한 모듈의 폴더. 위로 올라가며 처음 만나는 모듈 파일의 폴더다.
    fn module_of<'a>(&self, folder: &'a str) -> Option<&'a str> {
        above(folder).find(|folder| self.modules.contains_key(*folder))
    }
}

/// Java 의 import 를 푸는 표. 색인한 Java 파일들의 패키지 줄과 맨 바깥 타입(내보내는 이름)으로 만든다. 빌드 파일은 읽지 않는다.
/// 소스 뿌리는 파일마다 package 문으로 찾는다. `package a.b` 인 `x/a/b/C.java` 의 뿌리는 `x` 고, package 문이 없으면 그 파일의 폴더다.
/// 폴더가 package 문과 맞지 않는 파일(시험 자료, 틀 파일)은 뿌리가 없고, 그 파일의 타입과 패키지는 다른 파일의 import 가 찾지 않는다. javac 도 그 경로로는 찾지 못한다.
#[derive(Default)]
struct JavaTypes {
    /// 패키지까지 적은 맨 바깥 타입의 이름(`a.b.C`) → 그 타입을 적은 (파일, 소스 뿌리)들.
    types: HashMap<String, Vec<(i64, String)>>,
    /// 뿌리가 있는 파일이 하나라도 든 패키지의 이름.
    packages: HashSet<String>,
    /// 파일의 저장소 기준 경로 → 소스 뿌리.
    roots: HashMap<String, String>,
}

/// Java 의 import 하나가 가리키는 것.
#[derive(Debug, PartialEq)]
enum JavaTarget {
    /// 그 타입을 적은 파일. 안쪽 타입(`a.b.C.D`)과 static 멤버(`static a.b.C.m`)는 맨 바깥 타입의 파일이다.
    Type(i64),
    /// 패키지. 끝에 `*` 를 적은 import 가 가리킨 패키지가 저장소에 있다.
    Package(String),
    Unresolved,
}

impl JavaTypes {
    /// `files` 는 Java 파일마다 (번호, 저장소 기준 경로, 패키지 이름, 맨 바깥 타입들)이다. package 문이 없으면 패키지 이름이 빈 글자다.
    fn of(files: impl IntoIterator<Item = (i64, String, String, Vec<String>)>) -> JavaTypes {
        let mut table = JavaTypes::default();
        for (file, path, package, types) in files {
            let folder = parent(&path);
            let tail = package.replace('.', "/");
            let root = match (tail.is_empty(), folder == tail) {
                (true, _) => Some(folder),
                (false, true) => Some(""),
                (false, false) => folder.strip_suffix(tail.as_str()).and_then(|rest| rest.strip_suffix('/')),
            };
            let Some(root) = root.map(str::to_string) else { continue };
            for name in types {
                let named = if package.is_empty() { name } else { format!("{package}.{name}") };
                table.types.entry(named).or_default().push((file, root.clone()));
            }
            table.packages.insert(package);
            table.roots.insert(path, root);
        }
        table
    }

    /// 파일 `from` 이 적은 import 의 경로(`type_facts` 가 적은 꼴)가 가리키는 것.
    /// - 끝에 `*` 가 없으면 적은 이름이 타입이다. static 이면 마지막 마디(멤버)를 뗀 이름이 타입이다.
    /// - 끝에 `*` 가 있으면 그 앞의 이름이 타입이거나(static 이면 반드시 타입) 패키지다. 타입으로 풀리면 타입이다.
    /// - 패키지인 이름(`java.util.*`)이 저장소에 없으면 풀지 않는다. 저장소 밖(JDK, 라이브러리)이다.
    fn resolve(&self, from: &str, spec: &str) -> JavaTarget {
        let (fixed, name) = spec.strip_prefix("static ").map_or((false, spec), |rest| (true, rest));
        let (name, star) = name.strip_suffix(".*").map_or((name, false), |rest| (rest, true));
        let parts: Vec<&str> = name.split('.').collect();
        let named = if fixed && !star { &parts[..parts.len() - 1] } else { &parts[..] };
        match self.type_of(from, named) {
            Some(Some(file)) => JavaTarget::Type(file),
            Some(None) => JavaTarget::Unresolved,
            None if star && !fixed && self.packages.contains(name) => JavaTarget::Package(name.to_string()),
            None => JavaTarget::Unresolved,
        }
    }

    /// 마디로 나눈 이름이 가리키는 맨 바깥 타입의 파일. 없으면 None, 여러 파일이 적었는데 하나를 고르지 못하면 Some(None) 이다.
    /// 앞에서부터 패키지 이름을 늘려 가며 그 패키지의 맨 바깥 타입인지 본다. 처음 맞는 것이 그 타입이고 뒤의 마디는 안쪽 타입이다(JLS 6.5.4).
    /// 이름 없는 패키지의 타입은 import 로 가져올 수 없어 보지 않는다.
    /// 같은 타입을 여러 파일이 적었으면 가져온 파일과 소스 뿌리가 같은 파일이 꼭 하나일 때 그 파일이다. 다른 뿌리의 것을 고르면 잘못된 연결이 된다.
    fn type_of(&self, from: &str, parts: &[&str]) -> Option<Option<i64>> {
        (1..parts.len()).find_map(|end| self.named(from, &parts[..=end].join(".")))
    }

    /// The file declaring the top-level type with the qualified name `a.b.C`. None if there is none, Some(None) if several files declare it and none can be picked.
    fn named(&self, from: &str, name: &str) -> Option<Option<i64>> {
        let found = self.types.get(name)?;
        if let [(only, _)] = found[..] {
            return Some(Some(only));
        }
        let own = self.roots.get(from);
        let mut same = found.iter().filter(|(_, root)| Some(root) == own);
        Some(match (same.next(), same.next()) {
            (Some(&(file, _)), None) => Some(file),
            _ => None,
        })
    }
}

/// `go.mod` 와 `go.work` 의 지시문. (낱말, 그 뒤의 낱말들)이다. 괄호로 묶은 꼴은 줄마다 하나로 편다.
// ponytail: gofmt 가 쓰는 꼴만 읽는다. 지시문은 한 줄에 하나이고 괄호는 띄어 적은 것이다. 다른 꼴이 나오면 문법대로 토큰을 나눈다.
fn directives(text: &str) -> Vec<(String, Vec<String>)> {
    let mut found = Vec::new();
    let mut block: Option<String> = None;
    for line in text.lines() {
        let code = line.split("//").next().unwrap_or_default();
        let mut words: Vec<String> = code.split_whitespace().map(|word| word.trim_matches(['"', '`']).to_string()).collect();
        if words.is_empty() {
            continue;
        }
        if block.is_some() && words[0] == ")" {
            block = None;
        } else if block.is_none() && words.len() == 2 && words[1] == "(" {
            block = words.drain(..).next();
        } else {
            let verb = block.clone().unwrap_or_else(|| words.remove(0));
            found.push((verb, words));
        }
    }
    found
}

/// 폴더 `folder` 에서 본 상대 경로 `path` 가 가리키는 저장소 안 폴더. 저장소 밖이면 None 이다.
fn within(folder: &str, path: &str) -> Option<String> {
    if path.starts_with('/') {
        return None;
    }
    let mut parts: Vec<&str> = folder.split('/').filter(|part| !part.is_empty()).collect();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()?),
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// 경로가 든 폴더. 저장소 폴더에 바로 든 것이면 "" 다.
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// 폴더에 바로 든 파일(별칭 f)을 고르는 SQL 조건과 그 인자. 저장소 폴더("")에 바로 든 파일은 경로에 `/` 가 없는 파일이다.
fn directly(folder: &str) -> (&'static str, Vec<String>) {
    match folder {
        "" => ("instr(f.path, '/') = 0", Vec::new()),
        _ => ("f.path > ?1 AND f.path < ?2 AND instr(substr(f.path, length(?1) + 1), '/') = 0", vec![format!("{folder}/"), format!("{folder}0")]),
    }
}

/// 폴더와 그 위의 폴더들. 가까운 것이 앞이고 저장소 폴더("")가 맨 뒤다.
fn above(folder: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(folder), |folder| (!folder.is_empty()).then(|| parent(folder)))
}

/// 색인할 코드 파일, 프로젝트의 표지 파일, 설정 파일, 폴더와 링크. 저장소 기준 경로다. .gitignore 를 따르고 링크는 따라가지 않는다.
fn walk(root: &Path) -> (BTreeSet<String>, Vec<String>, Vec<String>, HashSet<String>) {
    let walker = WalkBuilder::new(root)
        .hidden(false)
        .parents(false)
        .require_git(false)
        .follow_links(false)
        .filter_entry(|entry| !entry.file_name().to_str().is_some_and(|name| matches!(name, ".git" | ".galpi") || lang::skips(name)))
        .build();
    let mut found = BTreeSet::new();
    let mut markers = Vec::new();
    let mut configs = Vec::new();
    let mut folders = HashSet::new();
    for entry in walker.flatten() {
        let Some(rel) = entry.path().strip_prefix(root).ok().and_then(Path::to_str) else { continue };
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            let name = rel.rsplit('/').next().unwrap_or(rel);
            if lang::is_marker(name) {
                markers.push(rel.to_string());
            }
            if lang::is_config(name) {
                configs.push(rel.to_string());
            }
            if lang::of(rel).is_some() {
                found.insert(rel.to_string());
            }
        } else {
            folders.insert(rel.to_string());
        }
    }
    (found, markers, configs, folders)
}

/// `Index::settle` 이 트랜잭션 하나 안에서 하는 일. `sync` 도 가릴 것이 적으면 반영하는 트랜잭션 안에서 부른다.
/// 나눠 가리는 쪽은 다른 연결이라 이 트랜잭션이 쓴 것을 보지 못한다. 그래서 `sync` 는 `share` 를 가장 크게 주어 나누지 않게 한다.
fn settle_some(tx: &Connection, calls: usize, share: usize) -> rusqlite::Result<bool> {
    let path = PathBuf::from(tx.path().expect("색인은 파일에 있다"));
    // 달라진 파일을 거쳐 타입을 따라가는 파일까지 넓힌다. 걸음은 가져온 이름이 정의된 파일(def_file)로만 옮겨 가므로, 그 길을 거슬러 닿는 파일이 전부다.
    // 길이 없어졌으면 그 길을 적은 파일을 다시 쓴 것이다. 타입 이름의 길이면 그 파일이 넓히는 표시로 여기 있다(지문이나 그 이름의 연결이 달라졌다). 본문에서만 쓰던 이름의 길은 다른 파일의 걸음이 지나지 않는다.
    // 멤버를 타입과 다른 파일에 적는 언어에서는 걸음이 한 군데 더 간다. 타입을 정의한 파일에서, 그 타입에 멤버를 단 파일로다(`query.rs` 의 SIBLING).
    // 그래서 멤버를 단 파일에서는 그 타입을 정의한 파일로도 넓힌다. 패키지 줄이 없는 파일(그런 줄을 적지 않는 언어)에서는 파일마다 한 번 찾아보고 끝난다.
    // 타입에 붙인 다른 이름(별칭)을 적은 파일에서도 그 타입을 정의한 파일로 넓힌다. 걸음은 그 타입에서 별칭을 거쳐, 별칭 이름으로 멤버를 단 파일로 간다(`query.rs` 의 RENAMED).
    // 다른 파일이 읽는 줄이 그대로인 파일(seed 0)에서는 넓히지 않는다.
    // Java static imports (their rows have a target but no def_file) are followed too: a bare call's overload choice among statically imported methods is judged here (`imported_typed` in query.rs),
    // a walk can start from the method a static import supplies (`made().go()`), and a bare call no enclosing class answers links to a statically imported method (`outward` in query.rs).
    if tx.query_row("SELECT EXISTS (SELECT 1 FROM stale WHERE seed = 1)", [], |row| row.get(0))? {
        tx.execute_batch(&format!(
            "WITH RECURSIVE hit(file) AS (
                 SELECT file FROM stale WHERE seed = 1
                 {WIDEN})
             INSERT OR IGNORE INTO stale (file, seed) SELECT file, 0 FROM hit;
             UPDATE stale SET seed = 0 WHERE seed = 1;",
        ))?;
    }
    // 이번에 가릴 파일. 호출 수가 calls 를 넘을 때까지 고른다.
    let (mut files, mut picked): (Vec<i64>, usize) = (Vec::new(), 0);
    {
        let mut pick = tx.prepare_cached("SELECT s.file, (SELECT COUNT(*) FROM call c WHERE c.file = s.file) FROM stale s ORDER BY s.file")?;
        let mut rows = pick.query([])?;
        while picked < calls {
            let Some(row) = rows.next()? else { break };
            files.push(row.get(0)?);
            picked += row.get::<_, usize>(1)?;
        }
    }
    for file in &files {
        forget(tx, *file)?;
    }
    // 타입을 따라가는 계산이 가리는 시간의 대부분이고, 파일마다 따로 할 수 있다. 일이 많으면 코어 수까지 나눠 읽기만 하는 연결에서 돌린다.
    // 이 연결이 쓰기를 쥐고 있어 그동안 다른 쓰기가 끼어들지 못한다. 여기까지 고친 표(stale, tied, loose, loose_file)는 가릴 때 읽지 않으므로 읽는 쪽이 보는 그래프는 지금 것과 같다.
    // A chunk of up to `share` calls stays on this connection. A larger one is split so no part takes more: the last, smaller chunk of a large first index
    // (java-netty: 26,046 of 226,046 calls) ran alone on this connection, without the workers' page cache, while every other core waited.
    let parts = picked.div_ceil(share).clamp(1, std::thread::available_parallelism().map_or(1, |cores| cores.get()));
    // The larger worker cache (below) pays off only for Java's walk, and costs up to its size per worker.
    // vscode (TypeScript, two Java fixture files) peaked at 515-610 MB with a 64 MB cache against 390 MB without, so only chunks whose files are mostly Java get it.
    let java = {
        let mut path = tx.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
        let mut java = 0;
        for file in &files {
            let at: String = path.query_row([file], |row| row.get(0))?;
            java += usize::from(lang::of(&at).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java)));
        }
        java * 2 > files.len()
    };
    let (path, files) = (&path, &files);
    let judged: Vec<rusqlite::Result<Vec<_>>> = match parts {
        1 => vec![judge_some(tx, files.iter())],
        _ => std::thread::scope(|scope| {
            // The walk reads the same type, import and symbol pages over and over. SQLite's default page cache (2 MB) misses on most of them on a large Java index
            // (java-netty: about 40% of first-index time in page reads), so each worker gets a larger one. It lives only as long as this chunk.
            let worker = |path: &Path| -> rusqlite::Result<Connection> {
                let db = reader(path)?;
                if java {
                    db.execute_batch(JUDGE_CACHE)?;
                }
                Ok(db)
            };
            let running: Vec<_> = (0..parts).map(|part| scope.spawn(move || judge_some(&worker(path)?, files.iter().skip(part).step_by(parts)))).collect();
            running.into_iter().map(|worker| worker.join().expect("가리는 쪽이 죽지 않았다")).collect()
        }),
    };
    {
        let mut tie = tx.prepare_cached("INSERT INTO tied (def, name, file, call) VALUES (?1, ?2, ?3, ?4)")?;
        let mut loosen = tx.prepare_cached("INSERT INTO loose (name, file, call) VALUES (?1, ?2, ?3)")?;
        let mut count = tx.prepare_cached("INSERT INTO loose_file (name, path, file, n) SELECT ?1, path, id, ?3 FROM file WHERE id = ?2")?;
        let mut totals: BTreeMap<(String, i64), usize> = BTreeMap::new();
        for (name, file, call, def) in judged.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten() {
            match def {
                Some(def) => drop(tie.execute(params![def, name, file, call])?),
                None => {
                    loosen.execute(params![name, file, call])?;
                    *totals.entry((name, file)).or_default() += 1;
                }
            }
        }
        for ((name, file), n) in totals {
            count.execute(params![name, file, n])?;
        }
        let mut done = tx.prepare_cached("DELETE FROM stale WHERE file = ?1")?;
        for file in files {
            done.execute([file])?;
        }
    }
    let done = !tx.query_row("SELECT EXISTS (SELECT 1 FROM stale)", [], |row| row.get::<_, bool>(0))?;
    Ok(done)
}

/// The recursive part of widening (`settle_some`): from the files in `hit`, the files whose walk goes through them.
const WIDEN: &str = "UNION SELECT i.file FROM hit CROSS JOIN import i ON i.def_file = hit.file
                 UNION SELECT i.file FROM hit CROSS JOIN import i ON i.target = hit.file AND i.spec LIKE 'static %'
                 UNION SELECT j.def_file FROM hit CROSS JOIN export p ON p.file = hit.file AND p.name = ''
                        CROSS JOIN symbol s ON s.file = p.file AND s.binding = 'member'
                        CROSS JOIN import j ON j.file = s.file AND j.local = s.container AND j.spec = '' AND j.def_file IS NOT NULL
                 UNION SELECT j.def_file FROM hit CROSS JOIN export p ON p.file = hit.file AND p.name = ''
                        CROSS JOIN import j ON j.file = p.file AND j.spec = '' AND j.local <> j.name AND instr(j.local, '.') = 0 AND j.def_file IS NOT NULL";

/// The files whose ancestor rows name a type of Java file ?1 package-qualified (a.b.C). Their walk lands in that file without an import row (`sync` 6).
const NAMING: &str = "SELECT DISTINCT t.file FROM export p CROSS JOIN export e ON e.file = p.file AND e.from_name IS NULL AND e.name <> ''
                       CROSS JOIN typed t ON t.name = '' AND (t.type = p.local || '.' || e.name OR substr(t.type, 1, length(p.local || '.' || e.name) + 1) = p.local || '.' || e.name || '.')
                      WHERE p.file = ?1 AND p.name = ''";

/// What other files' calls can read from a Java file, apart from its exports and `hosts`: its definitions without lines, its written types, its import rows. Each sorted.
type Read = [Vec<Vec<rusqlite::types::Value>>; 3];

fn read_rows(tx: &Connection, file: i64) -> rusqlite::Result<Read> {
    let rows = |sql: &str, columns: usize| -> rusqlite::Result<Vec<Vec<rusqlite::types::Value>>> {
        tx.prepare_cached(sql)?.query_map([file], |row| (0..columns).map(|at| row.get(at)).collect())?.collect()
    };
    Ok([
        rows("SELECT name, kind, container, binding, returns, passes, arity, params, accepts FROM symbol WHERE file = ?1 ORDER BY 1, 2, 3, 4, 5, 6, 7, 8, 9", 9)?,
        rows("SELECT holder, name, type, rank FROM typed WHERE file = ?1 ORDER BY 1, 2, 3, 4", 4)?,
        rows("SELECT spec, name, local, target, other, def_file, def_name FROM import WHERE file = ?1 ORDER BY 1, 2, 3, 4, 5, 6, 7", 7)?,
    ])
}

/// The member names another file's calls must be judged again for after Java file `file` was rewritten from `before`, when nothing else they read from it changed. None otherwise.
/// - Types and top-level definitions are read without the called name (APART, kinds, ancestors, `made`): they must be equal, as must the written types.
/// - `through_type` builds Java's walk when any definition has parameter types: that must stay so.
/// - Other files resolve the names written in this file (ancestors, return and parameter types) through its import rows (`links`). An import row that changed adds the members naming it.
fn members_moved(tx: &Connection, file: i64, before: &Read) -> rusqlite::Result<Option<BTreeSet<String>>> {
    use rusqlite::types::Value;
    fn text(value: &Value) -> &str {
        match value {
            Value::Text(text) => text,
            _ => "",
        }
    }
    fn words(rows: &[&Vec<Value>]) -> HashSet<String> {
        rows.iter().flat_map(|row| row.iter()).flat_map(|value| text(value).split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))).filter(|word| !word.is_empty()).map(str::to_string).collect()
    }
    let after = read_rows(tx, file)?;
    let typeish = |row: &&Vec<Value>| matches!(text(&row[1]), "class" | "interface" | "enum" | "record" | "annotation") || text(&row[3]) == "module";
    let types = |read: &Read| read[0].iter().filter(typeish).cloned().collect::<Vec<_>>();
    if before[1] != after[1] || types(before) != types(&after) {
        return Ok(None);
    }
    let params = |read: &Read| read[0].iter().any(|row| row[7] != Value::Null);
    if params(before) != params(&after) && !tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE params IS NOT NULL AND file <> ?1)")?.query_row([file], |row| row.get::<_, bool>(0))? {
        return Ok(None);
    }
    // Rows grouped by a column, in their sorted order.
    fn by<'a>(rows: &'a [Vec<Value>], column: usize, keep: impl Fn(&&Vec<Value>) -> bool) -> BTreeMap<String, Vec<&'a Vec<Value>>> {
        let mut by: BTreeMap<String, Vec<&Vec<Value>>> = BTreeMap::new();
        for row in rows.iter().filter(keep) {
            by.entry(text(&row[column]).to_string()).or_default().push(row);
        }
        by
    }
    let moved = |old: &BTreeMap<String, Vec<&Vec<Value>>>, new: &BTreeMap<String, Vec<&Vec<Value>>>| -> BTreeSet<String> {
        old.keys().chain(new.keys()).filter(|key| old.get(*key) != new.get(*key)).cloned().collect()
    };
    let (old, new) = (by(&before[0], 0, |row| !typeish(row)), by(&after[0], 0, |row| !typeish(row)));
    let mut names = moved(&old, &new);
    let fixed = words(&before[1].iter().chain(before[0].iter().filter(typeish)).collect::<Vec<_>>());
    for local in moved(&by(&before[2], 2, |_| true), &by(&after[2], 2, |_| true)).into_iter().filter(|local| !local.is_empty()) {
        if fixed.contains(&local) {
            return Ok(None);
        }
        for (name, rows) in old.iter().chain(&new) {
            if words(rows).contains(&local) {
                names.insert(name.clone());
            }
        }
    }
    Ok(Some(names))
}

/// 파일 몇 개의 호출을 가린다.
/// Page cache of a worker connection that judges calls, in KiB (negative cache_size). `초안`: 16 MB, measured on java-netty only (16, 32, 64 and 256 MB took the same time there).
const JUDGE_CACHE: &str = "PRAGMA cache_size = -16384;";

fn judge_some<'a>(db: &Connection, files: impl Iterator<Item = &'a i64>) -> rusqlite::Result<Vec<(String, i64, i64, Option<i64>)>> {
    db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS chunk (file INTEGER PRIMARY KEY); DELETE FROM chunk;")?;
    {
        let mut put = db.prepare_cached("INSERT INTO chunk (file) VALUES (?1)")?;
        for file in files {
            put.execute([file])?;
        }
    }
    judge(db)
}

/// 파일 하나의 호출을 가려 둔 줄을 지운다. 그 파일의 호출을 지우기 전에 부른다. 미확정으로 적어 둔 줄은 그 파일이 부른 이름으로 찾는다.
fn forget(tx: &Connection, file: i64) -> rusqlite::Result<()> {
    const NAMES: &str = "name IN (SELECT DISTINCT name FROM call WHERE file = ?1)";
    tx.prepare_cached(&format!("DELETE FROM loose WHERE file = ?1 AND {NAMES}"))?.execute([file])?;
    tx.prepare_cached(&format!("DELETE FROM loose_file WHERE path = (SELECT path FROM file WHERE id = ?1) AND {NAMES}"))?.execute([file])?;
    tx.prepare_cached("DELETE FROM tied WHERE file = ?1")?.execute([file])?;
    Ok(())
}

/// 다시 가릴 파일을 적는다. 이미 지운 파일은 적지 않는다. 넓히는 표시(seed 1)는 한 번 적히면 남는다.
const MARK: &str = "INSERT INTO stale (file, seed) SELECT id, ?2 FROM file WHERE id = ?1 ON CONFLICT (file) DO UPDATE SET seed = MAX(seed, excluded.seed)";

/// 파일 `file` 이 다른 파일의 타입에 멤버를 달았을 때, 그 타입을 정의한 파일들. 걸음은 그 파일에서 이 파일의 멤버로 온다(`query.rs` 의 SIBLING).
/// 그 길이 없어지면(멤버를 지움, 파일을 지움, 빌드에서 빠짐, 타입을 찾던 줄이 다른 곳을 가리킴) 그 파일을 거쳐 온 호출을 다시 가려야 하는데, 없어진 뒤에는 어느 파일이었는지 알 수 없다.
/// 가려 둔 줄(tied)의 def 로도 다 찾지 못한다. 정의 둘 이상에 닿아 확정하지 않은 호출은 거기 없다. 그래서 길을 지우거나 고치기 전에 이것을 읽어 둔다.
/// 파일이 다른 파일의 타입에 다른 이름을 붙였을 때(별칭)의 그 타입의 파일도 든다. 걸음은 그 파일에서 별칭을 거쳐, 별칭 이름으로 멤버를 단 파일로 간다(`query.rs` 의 RENAMED).
fn hosts(tx: &Connection, file: i64) -> rusqlite::Result<Vec<i64>> {
    tx.prepare_cached(
        "SELECT j.def_file FROM export p CROSS JOIN symbol s ON s.file = p.file AND s.binding = 'member'
          CROSS JOIN import j ON j.file = s.file AND j.local = s.container AND j.spec = '' AND j.def_file IS NOT NULL
          WHERE p.file = ?1 AND p.name = ''
          UNION SELECT j.def_file FROM export p
          CROSS JOIN import j ON j.file = p.file AND j.spec = '' AND j.local <> j.name AND instr(j.local, '.') = 0 AND j.def_file IS NOT NULL
          WHERE p.file = ?1 AND p.name = '' ORDER BY 1",
    )?
    .query_map([file], |row| row.get(0))?
    .collect()
}

/// 다른 파일의 호출을 가릴 때 이 파일에서 읽는 줄의 지문. 타입을 따라가는 걸음(`query.rs` 의 THROUGH_TYPE, RECEIVER_SETTLED)이 다른 파일에서 읽는 것만 든다.
/// - 내보내는 이름. 가져온 이름을 이 파일 안의 이름으로 바꿀 때 읽는다.
/// - 멤버(member, static)의 주인, 이름, 반환 타입, 첫 인자의 타입을 돌려주는지.
/// - 내보낸 맨 바깥 정의의 반환 타입과 첫 인자의 타입을 돌려주는지. 다른 파일이 그 함수를 불러 받은 값의 타입이다.
/// - 적힌 타입(속성, 조상, 맨 바깥 변수).
///
/// 멤버를 단 파일이 그 타입을 패키지에서 찾으라고 적은 줄(`query.rs` 의 SIBLING 이 거슬러 가는 줄)은 여기 없다. 그 줄이 있는지는 이 파일의 멤버와 내보내는 이름으로 정해지는데,
/// 빌드에서 빠지는 파일은 멤버가 그대로인 채 그 줄만 적지 않는다. 그 줄이 가리키는 곳도 다른 파일이 정한다. 그래서 그 줄의 끝(`hosts`)을 고치기 전과 뒤로 따로 견준다(`sync` 의 6).
///
/// 줄 번호, 호출, 안쪽 정의, 내보내지 않은 맨 바깥 정의는 들지 않는다. 걸음이 다른 파일에서 그 줄을 읽지 않는다. 걸음이 읽는 것을 늘리면 여기도 늘린다. 빠뜨리면 본문만 고친 것으로 보고 넘어가, 고치지 않은 파일의 가려 둔 줄이 낡는다.
fn shape(facts: &Facts) -> i64 {
    let exported: HashSet<&str> = facts.exports.iter().filter_map(|export| export.local.as_deref()).collect();
    let mut seen: Vec<(u8, Option<&str>, &str, Option<&str>, Option<&str>, u32)> = Vec::new();
    for export in &facts.exports {
        let (spec, there) = export.from.as_ref().map_or((None, None), |(spec, there)| (Some(spec.as_str()), Some(there.as_str())));
        seen.push((0, export.local.as_deref(), &export.name, spec, there, 0));
    }
    // 이름이 같은 클래스가 둘 이상이고 그 가운데 하나라도 맨 바깥의 것이 아니면 걸음은 그 이름을 거쳐 가지 않는다(`query.rs` 의 APART).
    let mut classes: HashMap<&str, (usize, bool)> = HashMap::new();
    // Java's enum counts too: only in a file with a package row, as in APART.
    let packaged = facts.exports.iter().any(|export| export.name.is_empty());
    for symbol in facts.symbols.iter().filter(|symbol| matches!(symbol.kind.as_str(), "class" | "interface" | "record" | "annotation") || packaged && symbol.kind == "enum") {
        let known = classes.entry(&symbol.name).or_default();
        *known = (known.0 + 1, known.1 || symbol.binding != Some(Binding::Module));
    }
    seen.extend(classes.into_iter().filter(|&(_, (count, inner))| count > 1 && inner).map(|(name, _)| (6, None, name, None, None, 0)));
    for symbol in &facts.symbols {
        let kind = match symbol.binding {
            Some(Binding::Member) => 1,
            Some(Binding::Static) => 2,
            Some(Binding::Shared) => 5,
            Some(Binding::Module) if exported.contains(symbol.name.as_str()) => 3,
            _ => continue,
        };
        seen.push((kind, symbol.container.as_deref(), &symbol.name, symbol.returns.as_deref(), None, u32::from(symbol.passes)));
        // Java's overload gate and walk also read the argument count and parameter types of same-named methods, and the kind of a type (enum, record) (`inherited` in query.rs). Only Java files have such rows.
        if symbol.params.is_some() || symbol.arity.is_some() {
            seen.push((7, symbol.container.as_deref(), &symbol.name, symbol.params.as_deref(), symbol.accepts.as_deref(), symbol.arity.map_or(u32::MAX, |arity| arity as i32 as u32)));
        }
    }
    // class, enum and annotation in a file with a package row are Java's. Their presence tells them from interfaces.
    for symbol in facts.symbols.iter().filter(|symbol| symbol.kind == "record" || (packaged && matches!(symbol.kind.as_str(), "enum" | "class" | "annotation"))) {
        seen.push((8, symbol.container.as_deref(), &symbol.name, Some(symbol.kind.as_str()), None, 0));
    }
    for typed in &facts.typed {
        // 조상은 적은 차례도 읽는다. 차례가 바뀌면 멤버를 고르는 클래스가 달라진다.
        seen.push((4, Some(&typed.holder), &typed.name, Some(&typed.of), None, typed.rank));
    }
    // 걸음은 줄이 있는지만 본다. 같은 줄이 몇 번 있는지, 어떤 순서인지는 답에 들지 않는다.
    seen.sort_unstable();
    seen.dedup();
    let mut hasher = DefaultHasher::new();
    seen.hash(&mut hasher);
    hasher.finish() as i64
}

/// The types a file declares as (name, kind), sorted: what `inherited` (query.rs) finds across the repository for an ancestor name no import resolves (ANYWHERE).
fn declared_types(tx: &Connection, file: i64) -> rusqlite::Result<Vec<(String, String)>> {
    tx.prepare_cached("SELECT name, kind FROM symbol WHERE file = ?1 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation') ORDER BY name, kind")?
        .query_map([file], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

/// 가져온 이름 하나가 이어진 곳: (이 파일 안의 이름, 정의한 파일, 정의의 이름).
type Links = Vec<(String, Option<i64>, Option<String>)>;

/// 이번에 다시 쓴 파일.
struct Rewritten {
    id: i64,
    path: PathBuf,
    /// 이 파일의 호출 수.
    calls: usize,
    imports: Vec<Import>,
    exports_changed: bool,
    /// A Java file whose declared types (name, kind) differ from before the rewrite (`declared_types`).
    types_moved: bool,
    /// 다른 파일이 읽는 줄(`shape`)이 고치기 전과 같으면, 그 줄에 적힌 타입 이름들과 고치기 전에 그 이름들이 이어져 있던 곳.
    kept: Option<(HashSet<String>, Links)>,
    /// 고치기 전에 이 파일이 멤버를 달아 둔 타입의 파일들(`hosts`).
    hosts: Vec<i64>,
    /// A Java file that was indexed before: its rows before the rewrite (`read_rows`).
    read: Option<Read>,
}

/// (파일, 내보내는 이름) → 그 이름이 실제로 정의된 (파일, 이름)
type Memo = HashMap<(i64, String), Option<(i64, String)>>;

/// 트랜잭션 하나 안에서 하는 일.
struct Work<'a> {
    tx: &'a Transaction<'a>,
    root: &'a Path,
    typescript: &'a TypeScriptImports,
    python: &'a Python,
    go_modules: &'a GoModules,
    /// 다시 쓰지 않았는데 가져오는 이름이 가리키는 정의가 달라진 파일. 그 파일의 호출을 다시 가려야 한다.
    touched: RefCell<HashSet<i64>>,
    /// 패키지 줄이 있는 파일의 내보내는 이름이 달라졌거나 그런 파일이 없어진 폴더. 그 폴더의 파일들이 이름만으로 찾는 정의가 달라질 수 있다(`relink_folder`).
    rescope: RefCell<BTreeSet<String>>,
    /// 폴더 → 그 폴더의 파일들이 이루는 패키지.
    /// 이것과 `names` 는 갱신 한 번 안에서만 쓰고, 파일을 다 다시 쓴 뒤(3 뒤)부터 채운다. 그 뒤로는 파일과 내보내는 이름이 달라지지 않는다.
    packages: RefCell<HashMap<String, Rc<Package>>>,
    /// (폴더, 패키지 이름) → 그 패키지의 파일들이 내보내는 이름 → 정의한 파일. 여러 파일이 정의한 이름은 None 이다.
    names: RefCell<HashMap<(String, String), Rc<Scope>>>,
    /// Java 의 import 를 푸는 표. `packages` 처럼 파일을 다 다시 쓴 뒤 처음 Java 의 import 를 풀 때 만든다.
    java_types: RefCell<Option<Rc<JavaTypes>>>,
}

/// 패키지 하나에서 이름만으로 보이는 이름과 그 이름을 정의한 파일. 여러 파일이 정의한 이름은 None 이다.
type Scope = HashMap<String, Option<i64>>;

/// 폴더 하나에 바로 든 파일들의 패키지 줄에서 읽은 것.
struct Package {
    /// 파일 → 그 파일의 패키지 이름. 패키지 줄이 없는 파일은 들지 않는다.
    clauses: HashMap<i64, String>,
    /// 이 폴더를 가져온 파일이 보는 패키지의 이름. 이름을 내보내는 파일들의 패키지 이름 가운데 `_test` 로 끝나지 않는 것이 꼭 하나일 때 그 이름이다.
    /// import 경로의 마지막 마디가 아니다(폴더 `client/v3` 의 `package clientv3`). 둘 이상이면 빌드가 어느 것을 쓰는지 읽지 않으므로 None 이다.
    importable: Option<String>,
}

/// 해석기가 찾은 import 의 목적지다. 저장 형식에서 쓰는 두 칸으로 바꾸는 곳은 쓰기 쪽이다.
enum ImportTarget {
    Indexed(i64),
    Unindexed(String),
    Unresolved,
}

impl ImportTarget {
    fn columns(&self) -> (Option<i64>, Option<&str>) {
        match self {
            Self::Indexed(file) => (Some(*file), None),
            Self::Unindexed(path) => (None, Some(path)),
            Self::Unresolved => (None, None),
        }
    }
}

impl Work<'_> {
    fn file_id(&self, rel: &str) -> rusqlite::Result<Option<i64>> {
        self.tx.prepare_cached("SELECT id FROM file WHERE path = ?1")?.query_row([rel], |row| row.get(0)).optional()
    }

    /// import 문자열이 가리키는 곳. (색인한 파일, 색인하지 않는 저장소 안 파일의 경로) 가운데 하나이거나 둘 다 없다.
    /// Python 의 이름 공유 패키지(`__init__.py` 없는 폴더)는 색인하지 않는 경로로 돌려준다. 그 폴더에서 가져온 이름은 하위 모듈이다(`define`).
    /// Go 의 import 는 패키지 폴더를 가리킨다. 그 폴더도 색인하지 않는 경로로 돌려준다. 저장소 폴더는 빈 글자다.
    fn resolve(&self, from: &Path, spec: &str) -> rusqlite::Result<ImportTarget> {
        let found = match from.to_str().and_then(lang::of).map(|lang| (lang, &lang.resolver)) {
            Some((lang, lang::Resolver::Python)) => self.python.resolve(lang, self.root, from, spec).map(|(path, _)| path),
            Some((_, lang::Resolver::Go)) => {
                let rel = from.strip_prefix(self.root).ok().and_then(Path::to_str);
                return Ok(rel.and_then(|rel| self.go_modules.folder(rel, spec)).map_or(ImportTarget::Unresolved, ImportTarget::Unindexed));
            }
            Some((_, lang::Resolver::Java)) => {
                let rel = from.strip_prefix(self.root).ok().and_then(Path::to_str).unwrap_or_default();
                return Ok(match self.java_types()?.resolve(rel, spec) {
                    JavaTarget::Type(file) => ImportTarget::Indexed(file),
                    JavaTarget::Package(name) => ImportTarget::Unindexed(name),
                    JavaTarget::Unresolved => ImportTarget::Unresolved,
                });
            }
            Some((_, lang::Resolver::Oxc)) | None => self.typescript.resolve(from, spec),
        };
        let Some(rel) = found.as_ref().and_then(|path| path.strip_prefix(self.root).ok()).and_then(Path::to_str) else { return Ok(ImportTarget::Unresolved) };
        if rel.split('/').any(lang::skips) {
            return Ok(ImportTarget::Unresolved);
        }
        Ok(match self.file_id(rel)? {
            Some(id) => ImportTarget::Indexed(id),
            None => ImportTarget::Unindexed(rel.to_string()),
        })
    }

    /// Java 의 import 를 푸는 표. 색인한 Java 파일의 패키지 줄과 내보내는 이름에서 읽는다.
    fn java_types(&self) -> rusqlite::Result<Rc<JavaTypes>> {
        if let Some(known) = self.java_types.borrow().as_ref() {
            return Ok(known.clone());
        }
        let mut files: BTreeMap<i64, (String, String, Vec<String>)> = BTreeMap::new();
        let mut rows = self.tx.prepare("SELECT f.id, f.path, e.name, e.local FROM file f JOIN export e ON e.file = f.id")?;
        let mut rows = rows.query([])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(1)?;
            if !lang::of(&path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java)) {
                continue;
            }
            let (name, local): (String, Option<String>) = (row.get(2)?, row.get(3)?);
            let file = files.entry(row.get(0)?).or_insert_with(|| (path, String::new(), Vec::new()));
            // Member types (`Outer.Inner`) are found through their top-level type (`type_of`).
            match name.is_empty() {
                true => file.1 = local.unwrap_or_default(),
                false if name.contains('.') => {}
                false => file.2.push(name),
            }
        }
        let table = Rc::new(JavaTypes::of(files.into_iter().map(|(id, (path, package, types))| (id, path, package, types))));
        *self.java_types.borrow_mut() = Some(table.clone());
        Ok(table)
    }

    fn exports_of(&self, id: i64) -> rusqlite::Result<Vec<[rusqlite::types::Value; 6]>> {
        self.tx
            .prepare_cached("SELECT name, local, from_spec, from_file, from_other, from_name FROM export WHERE file = ?1 ORDER BY 1, 2, 3, 4, 5, 6")?
            .query_map([id], |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?]))?
            .collect()
    }

    /// 타입 이름 `names` 를 이 파일의 import 가 어디로 잇는지. 걸음은 다른 파일에 적힌 타입 이름을 그 파일의 import 로 푼다.
    /// 그 밖의 import 는 그 파일의 호출만 쓰므로 달라져도 다른 파일의 호출을 다시 가릴 일이 아니다.
    /// An import that no repository file answers is compared by its spec: Java's overload choice reads a type outside the repository by its qualified name (`overload.rs`).
    fn links(&self, id: i64, names: &HashSet<String>) -> rusqlite::Result<Links> {
        let mut links: Links =
            self.tx.prepare_cached("SELECT local, def_file, COALESCE(def_name, spec) FROM import WHERE file = ?1")?.query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
        links.retain(|(local, ..)| names.contains(local));
        links.sort_unstable();
        links.dedup();
        Ok(links)
    }

    /// 파일 하나의 줄을 지우고 새로 쓴다. 가져오는 이름은 `put_imports` 가 쓴다. 내보내는 이름이 달라졌는지와 `Rewritten::kept`, `Rewritten::hosts` 를 돌려준다.
    fn rewrite(&self, id: i64, path: &Path, hash: i64, facts: &Facts) -> rusqlite::Result<(bool, Option<(HashSet<String>, Links)>, Vec<i64>)> {
        let tx = self.tx;
        let before = self.exports_of(id)?;
        let hosts = hosts(tx, id)?;
        let shape = shape(facts);
        let kept = match tx.prepare_cached("SELECT shape FROM file WHERE id = ?1")?.query_row([id], |row| row.get::<_, i64>(0))? == shape {
            true => {
                // 걸음이 이 파일의 import 로 푸는 이름은 적힌 타입과 반환 타입이다.
                // 가져온 이름을 그대로 내보낸 것은 다시 내보내기로 적히므로(`extract.rs`), 그 이름이 달라지면 가져간 파일의 연결이 다시 맞춰져 그 파일이 표시된다. 그렇게 적는지는 `extract.rs` 의 시험이 본다.
                let returns = facts.symbols.iter().filter_map(|symbol| symbol.returns.clone());
                // Java: choosing overloads by argument type also reads parameter types (`Symbol::accepts`) through this file's imports (`overload.rs`).
                let accepts = facts.symbols.iter().filter_map(|symbol| symbol.accepts.as_deref()).flat_map(|list| list.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$')));
                let names: HashSet<String> = facts.typed.iter().map(|typed| typed.of.clone()).chain(returns).chain(accepts.filter(|name| !name.is_empty()).map(str::to_string)).collect();
                let links = self.links(id, &names)?;
                Some((names, links))
            }
            false => None,
        };
        forget(tx, id)?;
        for table in ["symbol", "call", "typed", "export", "import"] {
            tx.prepare_cached(&format!("DELETE FROM {table} WHERE file = ?1"))?.execute([id])?;
        }
        tx.prepare_cached("UPDATE file SET hash = ?2, unreadable = ?3, shape = ?4 WHERE id = ?1")?.execute(params![id, hash, facts.unreadable, shape])?;

        let mut ids = Vec::with_capacity(facts.symbols.len());
        let mut insert = tx.prepare_cached(
            "INSERT INTO symbol (file, name, kind, container, binding, line, end_line, returns, passes, arity, params, accepts) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?;
        for symbol in &facts.symbols {
            let binding = symbol.binding.map(|binding| match binding {
                Binding::Module => "module",
                Binding::Local => "local",
                Binding::Member => "member",
                Binding::Static => "static",
                Binding::Shared => "shared",
            });
            insert.execute(params![id, symbol.name, symbol.kind, symbol.container, binding, symbol.line, symbol.end_line, symbol.returns, symbol.passes, symbol.arity, symbol.params, symbol.accepts])?;
            ids.push(tx.last_insert_rowid());
        }
        let mut insert = tx.prepare_cached(
            "INSERT INTO call (file, line, name, lexical, caller, target, receiver, via, field, value, arg, arity, free, args, outer) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        )?;
        let mut calls = Vec::with_capacity(facts.calls.len());
        for call in &facts.calls {
            let (caller, target) = (call.caller.map(|i| ids[i]), call.target.map(|i| ids[i]));
            insert.execute(params![id, call.line, call.name, call.lexical, caller, target, call.receiver, call.via, call.field, None::<i64>, call.arg, call.arity, call.free.then_some(1), call.args, call.outer])?;
            calls.push(tx.last_insert_rowid());
        }
        // 값을 낸 호출은 그 값을 쓰는 호출보다 뒤에 있을 수 있으므로 번호를 다 받은 뒤에 적는다.
        let mut valued = tx.prepare_cached("UPDATE call SET value = ?1 WHERE id = ?2")?;
        for (call, &row) in facts.calls.iter().zip(&calls) {
            if let Some(value) = call.value {
                valued.execute(params![calls[value], row])?;
            }
        }
        let mut insert = tx.prepare_cached("INSERT INTO typed (file, holder, name, type, rank) VALUES (?1, ?2, ?3, ?4, ?5)")?;
        for typed in &facts.typed {
            insert.execute(params![id, typed.holder, typed.name, typed.of, typed.rank])?;
        }
        let mut insert = tx.prepare_cached(
            "INSERT INTO export (file, name, local, from_spec, from_file, from_other, from_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        for export in &facts.exports {
            let (spec, there) = export.from.as_ref().map_or((None, None), |(spec, there)| (Some(spec), Some(there)));
            let target = match spec {
                Some(spec) => self.resolve(path, spec)?,
                None => ImportTarget::Unresolved,
            };
            let (from_file, from_other) = target.columns();
            insert.execute(params![id, export.name, export.local, spec, from_file, from_other, there])?;
        }
        let after = self.exports_of(id)?;
        // 내보내는 이름은 이름 순서로 읽으므로 패키지 줄(이름이 빈 글자)이 있으면 맨 앞이다. 패키지 줄만 달라지거나 없어진 것도 여기 든다.
        let packaged = |rows: &[[rusqlite::types::Value; 6]]| rows.first().is_some_and(|row| row[0] == rusqlite::types::Value::Text(String::new()));
        if before != after && (packaged(&before) || packaged(&after)) {
            self.rescope.borrow_mut().extend(path.strip_prefix(self.root).ok().and_then(Path::to_str).map(|rel| parent(rel).to_string()));
        }
        Ok((before != after, kept, hosts))
    }

    /// `file` 이 내보내는 `name` 이 실제로 정의된 곳. 다시 내보내기를 따라간다. `seen` 은 돌고 도는 것을 막는다.
    /// 같은 이름을 여러 곳에서 다시 내보내면 경로가 앞서는 파일을 따른다. 파일 번호로 고르면 파일을 더한 순서에 따라 답이 달라진다.
    fn lookup(&self, file: i64, name: &str, seen: &mut HashSet<i64>) -> rusqlite::Result<Option<(i64, String)>> {
        if !seen.insert(file) {
            return Ok(None);
        }
        let direct: Option<(Option<i64>, Option<String>)> = self
            .tx
            .prepare_cached("SELECT from_file, from_name FROM export WHERE file = ?1 AND name = ?2 ORDER BY (SELECT path FROM file WHERE id = from_file), rowid LIMIT 1")?
            .query_row(params![file, name], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        match direct {
            Some((_, None)) => return Ok(Some((file, name.to_string()))),
            // 색인하지 않는 파일이나 저장소 밖에서 다시 내보내는 이름이다. 정의한 곳을 모른다.
            Some((None, Some(_))) => return Ok(None),
            Some((Some(from), Some(there))) if there == "*" => return Ok(Some((from, there))),
            // Python 의 패키지 파일이 자기 하위 모듈을 가져온 것이다(from . import mod). 아래에서 하위 모듈로 찾는다.
            Some((Some(from), Some(there))) if from == file && there == name => {}
            Some((Some(from), Some(there))) => return self.lookup(from, &there, seen),
            None => {}
        }
        // 지운 파일을 가리키는 다시 내보내기는 연결을 다시 맞출 때까지 남는다(`sync` 의 2와 5 사이). 없는 파일은 아무것도 내보내지 않는다.
        let Some(path) = self.tx.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([file], |row| row.get::<_, String>(0)).optional()? else {
            return Ok(None);
        };
        let Some(lang) = lang::of(&path) else { return Ok(None) };
        // export * from 은 default 를 넘기지 않는다. Python 의 from m import * 는 밑줄로 시작하는 이름을 넘기지 않는다.
        // ponytail: __all__ 은 읽지 않는다. 거기 적어 넘긴 밑줄 이름은 잇지 못하고, 거기서 뺀 이름은 잇는다.
        if lang.hidden.hides(name) {
            return self.package_member(lang, &path, name);
        }
        let stars: Vec<i64> = self
            .tx
            .prepare_cached("SELECT from_file FROM export WHERE file = ?1 AND name = '*' AND from_file IS NOT NULL ORDER BY (SELECT path FROM file WHERE id = from_file), rowid")?
            .query_map([file], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        for from in stars {
            if let Some(found) = self.lookup(from, name, seen)? {
                return Ok(Some(found));
            }
        }
        self.package_member(lang, &path, name)
    }

    /// Python 의 패키지 파일(`__init__.py`)에 없는 이름은 같은 폴더의 하위 모듈이다(`from pkg import mod`).
    fn package_member(&self, lang: &Lang, path: &str, name: &str) -> rusqlite::Result<Option<(i64, String)>> {
        match lang.package_init.first().and_then(|init| path.strip_suffix(init)) {
            Some(folder) if folder.is_empty() || folder.ends_with('/') => self.submodule(folder.trim_end_matches('/'), name),
            _ => Ok(None),
        }
    }

    /// Python 패키지 폴더 `folder` 의 하위 모듈 `name`. 통째로 가리키므로 그쪽 이름은 "*" 다.
    /// 가져온 파일의 언어는 받지 않는다. 패키지 파일이 있는 언어마다 그 언어의 파일 이름으로 찾는다.
    fn submodule(&self, folder: &str, name: &str) -> rusqlite::Result<Option<(i64, String)>> {
        let below = if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
        for lang in lang::LANGS {
            let (Some(init), Some(end)) = (lang.package_init.first(), lang.module_suffixes.first()) else { continue };
            for rel in [format!("{below}/{init}"), format!("{below}{end}")] {
                if let Some(id) = self.file_id(&rel)? {
                    return Ok(Some((id, "*".to_string())));
                }
            }
        }
        Ok(None)
    }

    /// 가져오는 이름 하나가 정의된 곳. 이름 없이 파일만 불러오거나 통째로 가져오면 그 파일이다.
    /// `other` 는 import 문자열이 색인하지 않는 경로를 가리킬 때 그 경로다. Python 의 이름 공유 패키지(폴더)면 가져온 이름은 그 폴더의 하위 모듈이다.
    fn define(&self, memo: &mut Memo, target: Option<i64>, other: Option<&str>, name: &str) -> rusqlite::Result<Option<(i64, String)>> {
        let Some(target) = target else {
            return match other {
                Some(folder) if !name.is_empty() && name != "*" => self.submodule(folder, name),
                _ => Ok(None),
            };
        };
        if name.is_empty() || name == "*" {
            return Ok(Some((target, name.to_string())));
        }
        let key = (target, name.to_string());
        if let Some(known) = memo.get(&key) {
            return Ok(known.clone());
        }
        let found = self.lookup(target, name, &mut HashSet::new())?;
        memo.insert(key, found.clone());
        Ok(found)
    }

    /// A Java single-type import of a member type (`import a.b.Outer.Inner`) is defined by that type's export row in the top-level type's file (`Outer.Inner`, written by `type_facts`).
    /// The row's name must be the end of the spec, so a member type inherited from an ancestor is not taken for another type of that simple name in the file.
    fn member(&self, target: Option<i64>, spec: &str, name: &str) -> rusqlite::Result<Option<(i64, String)>> {
        let Some(target) = target.filter(|_| !spec.starts_with("static ") && !spec.ends_with(".*")) else { return Ok(None) };
        let mut paths = self.tx.prepare_cached("SELECT name FROM export WHERE file = ?1 AND local = ?2 AND instr(name, '.') > 0")?;
        let paths: Vec<String> = paths.query_map(params![target, name], |row| row.get(0))?.collect::<Result<_, _>>()?;
        let mut ending = paths.into_iter().filter(|path| spec.strip_suffix(path.as_str()).is_some_and(|rest| rest.ends_with('.')));
        Ok(match (ending.next(), ending.next()) {
            (Some(path), None) => Some((target, path)),
            _ => None,
        })
    }

    /// 경로가 빈 글자인 import 줄의 이름 `name` 이 정의된 곳. `local` 은 그 줄에 적힌, 파일 `path`(번호 `file`) 안에서 부르는 이름이다.
    /// 패키지는 같은 폴더에서 패키지 줄의 이름이 같은 파일들이다. 한 파일만 그 이름을 내보내면 그 파일의 정의다.
    /// 여러 파일이 내보내면 잇지 않는다. 빌드 조건으로 갈린 파일들이 같은 이름을 정의한 것이고, 빌드가 어느 파일을 쓰는지는 읽지 않는다. 하나를 고르면 잘못된 연결이 된다.
    /// - 이름만 적은 줄(`local` 이 `name`)은 그 파일의 패키지에서 찾는다. 그 패키지에 없는 이름이면 점 import 로 들여온 폴더들에서 찾고, 한 폴더에만 있을 때 그 정의다.
    /// - `p.X` 줄은 p 라는 이름으로 가져온 폴더에서 찾는다. 이름을 p 로 붙인 import 의 폴더와, 이름을 붙이지 않았고 `package` 문의 이름이 p 인 폴더다.
    ///   그런 폴더가 꼭 하나일 때만 찾는다. 풀지 못한 import 에 붙인 이름이 p 면 p 는 저장소 밖의 패키지다.
    /// - 다른 폴더에서는 대문자로 시작하는 이름만 찾는다(`imported`).
    /// 패키지 줄이 없는 파일(다른 언어의 `import x from ""`)은 패키지가 없어 None 이다. `define` 이 그런 줄에 내던 답과 같다.
    fn scope(&self, path: &str, file: i64, name: &str, local: &str) -> rusqlite::Result<Option<(i64, String)>> {
        if lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java)) {
            return self.java_scope(path, file, name);
        }
        let folder = parent(path);
        let package = self.package(folder)?;
        let Some(clause) = package.clauses.get(&file) else { return Ok(None) };
        let defined = match local.strip_suffix(name).and_then(|rest| rest.strip_suffix('.')) {
            Some(through) => {
                let mut folders: BTreeSet<Option<String>> = self.whole(file, through)?.into_iter().collect();
                for unnamed in self.whole(file, "")?.into_iter().flatten() {
                    if self.package(&unnamed)?.importable.as_deref() == Some(through) {
                        folders.insert(Some(unnamed));
                    }
                }
                let mut folders = folders.into_iter();
                match (folders.next(), folders.next()) {
                    (Some(Some(only)), None) => self.imported(&only, name)?.flatten(),
                    _ => None,
                }
            }
            None => match self.names(folder, clause)?.get(name) {
                Some(defined) => *defined,
                None => {
                    let folders: BTreeSet<String> = self.whole(file, ".")?.into_iter().flatten().collect();
                    let mut found = Vec::new();
                    for dotted in &folders {
                        found.extend(self.imported(dotted, name)?);
                    }
                    match found[..] {
                        [only] => only,
                        _ => None,
                    }
                }
            },
        };
        Ok(defined.map(|defined| (defined, name.to_string())))
    }

    /// The definition for a Java empty-spec row: a type name the file uses, does not declare and does not import by a single-type import (`type_facts` in extract.rs).
    /// A top-level type of the same package (by name, not folder) comes first. Otherwise the type from the only star-imported package that has it (JLS 6.4.1).
    /// If the same package has it in several source roots and none can be picked, nothing links; star imports are not tried.
    /// Two star-imported packages with that name is code javac rejects. Star imports of packages outside the repository (the JDK) are not read.
    /// javac also rejects a name given by both an outside package and a repository package, so one repository hit is the answer.
    fn java_scope(&self, path: &str, file: i64, name: &str) -> rusqlite::Result<Option<(i64, String)>> {
        let package: Option<String> = self.tx.prepare_cached("SELECT local FROM export WHERE file = ?1 AND name = ''")?.query_row([file], |row| row.get(0)).optional()?.flatten();
        let Some(package) = package else { return Ok(None) };
        let table = self.java_types()?;
        let defined = match table.named(path, &format!("{package}.{name}")) {
            Some(found) => found,
            None => {
                let mut found = BTreeSet::new();
                let packages: Vec<String> =
                    self.tx.prepare_cached("SELECT other FROM import WHERE file = ?1 AND name = '*' AND other IS NOT NULL")?.query_map([file], |row| row.get(0))?.collect::<Result<_, _>>()?;
                for package in packages {
                    found.extend(table.named(path, &format!("{package}.{name}")));
                }
                let mut found = found.into_iter();
                match (found.next(), found.next()) {
                    (Some(only), None) => only,
                    _ => None,
                }
            }
        };
        Ok(defined.map(|defined| (defined, name.to_string())))
    }

    /// 파일이 통째로 가져온 줄 가운데 그 파일 안에서 부르는 이름이 `local` 인 줄들이 가리키는 폴더. 풀지 못한 줄은 None 이다.
    /// 읽어 두지 않고 찾을 때마다 읽는다. 갱신 한 번 안에서도 `resolve_again` 이 가리키는 폴더를 바꾼다.
    /// 파일을 다시 적을 때도 그 줄들이 먼저 들어 있다. 읽은 것이 통째로 가져온 줄을 경로가 빈 줄보다 앞에 두고 `put_imports` 가 그 차례로 적는다.
    fn whole(&self, file: i64, local: &str) -> rusqlite::Result<Vec<Option<String>>> {
        self.tx.prepare_cached("SELECT other FROM import WHERE file = ?1 AND local = ?2 AND name = '*'")?.query_map(params![file, local], |row| row.get(0))?.collect()
    }

    /// 폴더 `folder` 를 가져온 파일이 보는 이름 `name` 을 정의한 파일. 그 폴더에 없는 이름이면 None 이고, 여러 파일이 정의한 이름이면 Some(None) 이다.
    /// 다른 패키지에서는 대문자로 시작하는 이름만 보인다. 소문자로 시작하는 이름을 이름만으로 불렀는데 제 패키지에 없으면 미리 선언된 이름(len, min)이거나 읽지 못한 파일의 이름이다.
    /// 점 import 로 들여온 폴더가 같은 이름을 정의했어도 그 정의가 아니다.
    fn imported(&self, folder: &str, name: &str) -> rusqlite::Result<Option<Option<i64>>> {
        let package = self.package(folder)?;
        let Some(clause) = package.importable.as_ref().filter(|_| name.starts_with(char::is_uppercase)) else { return Ok(None) };
        Ok(self.names(folder, clause)?.get(name).copied())
    }

    /// 폴더에 바로 든 파일들의 패키지 줄을 읽는다.
    fn package(&self, folder: &str) -> rusqlite::Result<Rc<Package>> {
        if let Some(known) = self.packages.borrow().get(folder) {
            return Ok(known.clone());
        }
        let (directly, bounds) = directly(folder);
        let sql = format!(
            "SELECT e.file, e.local, EXISTS (SELECT 1 FROM export x WHERE x.file = e.file AND x.name > '')
               FROM file f CROSS JOIN export e ON e.file = f.id AND e.name = '' WHERE {directly} AND e.local IS NOT NULL"
        );
        let mut clauses = HashMap::new();
        let mut visible: BTreeSet<String> = BTreeSet::new();
        let mut statement = self.tx.prepare_cached(&sql)?;
        let mut rows = statement.query(rusqlite::params_from_iter(bounds))?;
        while let Some(row) = rows.next()? {
            let (file, clause, names): (i64, String, bool) = (row.get(0)?, row.get(1)?, row.get(2)?);
            if names && !clause.ends_with("_test") {
                visible.insert(clause.clone());
            }
            clauses.insert(file, clause);
        }
        let importable = if visible.len() == 1 { visible.pop_first() } else { None };
        let found = Rc::new(Package { clauses, importable });
        self.packages.borrow_mut().insert(folder.to_string(), found.clone());
        Ok(found)
    }

    /// 폴더 `folder` 에서 패키지 줄의 이름이 `clause` 인 파일들이 내보내는 이름.
    fn names(&self, folder: &str, clause: &str) -> rusqlite::Result<Rc<Scope>> {
        let key = (folder.to_string(), clause.to_string());
        if let Some(known) = self.names.borrow().get(&key) {
            return Ok(known.clone());
        }
        let mut read = self.tx.prepare_cached("SELECT name FROM export WHERE file = ?1 AND name <> ''")?;
        let mut names = Scope::new();
        for (&file, _) in self.package(folder)?.clauses.iter().filter(|(_, found)| *found == clause) {
            for name in read.query_map([file], |row| row.get::<_, String>(0))? {
                names.entry(name?).and_modify(|defined| *defined = None).or_insert(Some(file));
            }
        }
        let names = Rc::new(names);
        self.names.borrow_mut().insert(key, names.clone());
        Ok(names)
    }

    fn put_imports(&self, memo: &mut Memo, file: &Rewritten) -> rusqlite::Result<()> {
        let mut insert = self.tx.prepare_cached(
            "INSERT INTO import (file, spec, name, local, target, other, def_file, def_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        let rel = file.path.strip_prefix(self.root).ok().and_then(Path::to_str).unwrap_or_default();
        let mut resolved: HashMap<&str, ImportTarget> = HashMap::new();
        for import in &file.imports {
            if !resolved.contains_key(import.spec.as_str()) {
                resolved.insert(&import.spec, self.resolve(&file.path, &import.spec)?);
            }
            let (target, other) = resolved[import.spec.as_str()].columns();
            let found = match import.spec.is_empty() {
                true => self.scope(rel, file.id, &import.name, &import.local)?,
                false => self.define(memo, target, other, &import.name)?.map_or_else(|| self.member(target, &import.spec, &import.name), |found| Ok(Some(found)))?,
            };
            let (def_file, def_name) = found.unzip();
            insert.execute(params![file.id, import.spec, import.name, import.local, target, other, def_file, def_name])?;
        }
        Ok(())
    }

    /// 모든 import 문자열을 다시 푼다. `java` 면 Java 파일의 것만 푼다. 바뀐 줄 수를 돌려준다.
    // ponytail: 하나씩 차례로 푼다. 큰 저장소에서 느리면 푸는 일을 여러 스레드로 나눈다.
    fn resolve_again(&self, java: bool) -> rusqlite::Result<usize> {
        let paths: HashMap<i64, String> =
            self.tx.prepare("SELECT id, path FROM file")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        let mut updated = 0;
        for (select, update) in [
            ("SELECT rowid, file, spec, target, other FROM import ORDER BY file", "UPDATE import SET target = ?2, other = ?3 WHERE rowid = ?1"),
            (
                "SELECT rowid, file, from_spec, from_file, from_other FROM export WHERE from_spec IS NOT NULL ORDER BY file",
                "UPDATE export SET from_file = ?2, from_other = ?3 WHERE rowid = ?1",
            ),
        ] {
            // 읽는 동안에는 쓰지 않는다. 달라진 줄만 모았다가 다 읽은 뒤에 쓴다.
            let mut changes: Vec<(i64, Option<i64>, Option<String>)> = Vec::new();
            let mut statement = self.tx.prepare(select)?;
            let mut rows = statement.query([])?;
            // 같은 파일의 같은 문자열은 한 번만 푼다. 줄이 파일 순서로 온다.
            let mut file = 0;
            let mut skip = false;
            let mut solved: HashMap<String, ImportTarget> = HashMap::new();
            while let Some(row) = rows.next()? {
                let (rowid, from, spec): (i64, i64, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
                let before: (Option<i64>, Option<String>) = (row.get(3)?, row.get(4)?);
                if from != file {
                    file = from;
                    solved.clear();
                    skip = java && !lang::of(&paths[&from]).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java));
                }
                if skip {
                    continue;
                }
                if !solved.contains_key(&spec) {
                    let now = self.resolve(&self.root.join(&paths[&from]), &spec)?;
                    solved.insert(spec.clone(), now);
                }
                let (target, other) = solved[&spec].columns();
                if (target, other) != (before.0, before.1.as_deref()) {
                    changes.push((rowid, target, other.map(str::to_string)));
                }
            }
            let mut update = self.tx.prepare(update)?;
            for (rowid, target, other) in &changes {
                update.execute(params![rowid, target, other])?;
            }
            updated += changes.len();
        }
        Ok(updated)
    }

    /// 모든 가져오는 이름의 정의를 다시 찾는다. 바뀐 줄 수를 돌려준다.
    fn relink_all(&self, memo: &mut Memo) -> rusqlite::Result<usize> {
        self.relink(memo, "SELECT rowid, target, name, def_file, def_name, file, other, CASE spec WHEN '' THEN (SELECT path FROM file WHERE id = import.file) END, local FROM import", [])
    }

    /// 폴더 `folder` 에 바로 든 파일들과 그 폴더를 통째로 가져온 파일들의 경로가 빈 import 줄을 다시 잇는다. 그 폴더의 패키지 줄이나 내보내는 이름이 달라졌을 때 부른다.
    /// 패키지 맨 바깥의 이름은 같은 폴더의 같은 패키지 안에서 이름만으로 보이고, 그 폴더를 가져온 파일에서 패키지 이름을 거치거나 점 import 로 보인다. 그 밖의 줄은 달라지지 않는다.
    fn relink_folder(&self, memo: &mut Memo, folder: &str) -> rusqlite::Result<usize> {
        let (directly, mut bounds) = directly(folder);
        bounds.push(folder.to_string());
        const ROW: &str = "i.rowid, i.target, i.name, i.def_file, i.def_name, i.file, i.other, f.path, i.local";
        let select = format!(
            "SELECT {ROW} FROM file f CROSS JOIN import i ON i.file = f.id WHERE {directly} AND i.spec = ''
             UNION
             SELECT {ROW} FROM import w CROSS JOIN file f ON f.id = w.file CROSS JOIN import i ON i.file = w.file WHERE w.other = ?{} AND i.spec = ''",
            bounds.len()
        );
        self.relink(memo, &select, rusqlite::params_from_iter(bounds))
    }

    /// Relinks the empty-spec import rows of all Java files (`java_scope`). A package spans folders and source roots, so this is not narrowed to a folder.
    fn relink_java(&self, memo: &mut Memo) -> rusqlite::Result<usize> {
        let files: Vec<(i64, String)> = self.tx.prepare("SELECT id, path FROM file")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        let mut relinked = 0;
        for (id, _) in files.iter().filter(|(_, path)| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java))) {
            relinked += self.relink(
                memo,
                "SELECT i.rowid, i.target, i.name, i.def_file, i.def_name, i.file, i.other, f.path, i.local FROM import i CROSS JOIN file f ON f.id = i.file WHERE i.file = ?1 AND i.spec = ''",
                [id],
            )?;
        }
        Ok(relinked)
    }

    /// `id` 파일의 내보내기가 달라졌을 때, 그 파일을 가져오는 파일과 그 파일을 다시 내보내는 파일을 가져오는 파일의 연결을 다시 맞춘다.
    fn relink_through(&self, memo: &mut Memo, id: i64) -> rusqlite::Result<usize> {
        self.relink(
            memo,
            "WITH RECURSIVE through(id) AS (VALUES(?1) UNION SELECT e.file FROM export e JOIN through ON e.from_file = through.id)
             SELECT i.rowid, i.target, i.name, i.def_file, i.def_name, i.file, i.other, NULL, i.local FROM import i JOIN through ON i.target = through.id",
            [id],
        )
    }

    fn relink<P: rusqlite::Params>(&self, memo: &mut Memo, select: &str, params: P) -> rusqlite::Result<usize> {
        // 끝에서 둘째 칸은 경로가 빈 줄을 적은 파일의 경로다. 그런 줄은 그 파일의 패키지와 그 파일이 가져온 패키지에서 찾고(`scope`), 나머지는 가리키는 파일에서 찾는다.
        type Row = (i64, Option<i64>, String, Option<i64>, Option<String>, i64, Option<String>, Option<String>, String);
        let rows: Vec<Row> = self
            .tx
            .prepare_cached(select)?
            .query_map(params, |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?)))?
            .collect::<Result<_, _>>()?;
        let mut update = self.tx.prepare_cached("UPDATE import SET def_file = ?2, def_name = ?3 WHERE rowid = ?1")?;
        let mut updated = 0;
        let mut holds = self.tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND container = ?2 AND binding = 'member')")?;
        let mut spec = self.tx.prepare_cached("SELECT spec FROM import WHERE rowid = ?1")?;
        for (rowid, target, name, def_file, def_name, file, other, scoped, local) in rows {
            let found = match &scoped {
                Some(path) => self.scope(path, file, &name, &local)?,
                None => match self.define(memo, target, other.as_deref(), &name)? {
                    Some(found) => Some(found),
                    None if target.is_some() => self.member(target, &spec.query_row([rowid], |row| row.get::<_, String>(0))?, &name)?,
                    None => None,
                },
            };
            let now = found.unzip();
            if now != (def_file, def_name) {
                update.execute(params![rowid, now.0, now.1])?;
                self.touched.borrow_mut().insert(file);
                // 메서드의 주인을 찾던 줄이면 그 타입을 정의하던 파일에서도 넓힌다. 그 파일을 거쳐 이 파일의 메서드를 읽던 호출이 있다(`hosts`).
                if let Some(host) = def_file.filter(|_| scoped.is_some()) {
                    if holds.query_row(params![file, local], |row| row.get(0))? {
                        self.touched.borrow_mut().insert(host);
                    }
                }
                updated += 1;
            }
        }
        Ok(updated)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 늦게_여는_연결은_먼저_만든_표를_읽고_첫_갱신을_기다리지_않는다() {
        let root = std::env::temp_dir().join(format!("galpi-initialize-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let root = fs::canonicalize(root).unwrap();
        let path = root.join("index.sqlite");
        let mut first = Connection::open(&path).unwrap();
        first.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
        let gate = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let schema = first.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
            schema.execute_batch(SCHEMA).unwrap();
            for (key, value) in [("format", FORMAT), ("root", &root.to_string_lossy()), ("instance", "1"), ("counter", "0")] {
                schema.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", [key, value]).unwrap();
            }
            let (send, receive) = std::sync::mpsc::channel();
            let (root, path, start) = (&root, &path, &gate);
            let opener = scope.spawn(move || {
                start.wait();
                let result = Index::open(root, path).and_then(|index| Ok(fingerprint(index.db())?));
                send.send(result).unwrap();
            });
            gate.wait();
            // 뒤의 연결은 아직 빈 스키마를 읽는다. 앞의 연결은 스키마를 커밋한 뒤 첫 갱신 동안 쓰기를 쥔다.
            let before = receive.recv_timeout(Duration::from_millis(60));
            schema.commit().unwrap();
            let syncing = first.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
            let opened = receive.recv_timeout(Duration::from_secs(3));
            drop(syncing);
            opener.join().unwrap();
            assert!(matches!(before, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            assert_eq!(opened.expect("첫 갱신이 끝나기 전에 열려야 한다").unwrap(), "1.0");
        });
        drop(first);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn 옮겨_올_worktree_는_커밋이_같은_것부터_git_이_적은_차례로_고른다() {
        let listed = "worktree /r/main\nHEAD aaa\nbranch refs/heads/main\n\nworktree /r/bare\nbare\n\nworktree /r/b\nHEAD bbb\ndetached\n\n\
                      worktree /r/ours\nHEAD bbb\nbranch refs/heads/x\n\nworktree /r/c\nHEAD bbb\nlocked\n\n";
        let found = worktrees(listed);
        assert_eq!(found.len(), 4, "저장소만 있는 항목은 뺀다: {found:?}");
        assert_eq!(donors(Path::new("/r/ours"), found.clone()).unwrap(), ["/r/b", "/r/c", "/r/main"].map(PathBuf::from));
        assert!(donors(Path::new("/r/ours/src"), found).is_none(), "worktree 의 맨 위 폴더가 아니면 옮겨 오지 않는다");
    }

    #[test]
    fn java_의_import_는_package_문과_맨_바깥_타입으로_타입을_적은_파일이나_패키지로_푼다() {
        // 소스 뿌리 셋(a/src, a/test, b/src)과 폴더가 package 문과 맞지 않는 파일 하나, 이름 없는 패키지의 파일 하나다.
        let files = [
            (1, "a/src/p/C.java", "p", &["C"][..]),
            (2, "a/src/p/q/D.java", "p.q", &["D", "E"][..]),
            (3, "a/test/p/CTest.java", "p", &["CTest"][..]),
            (4, "b/src/p/Twin.java", "p", &["Twin"][..]),
            (5, "a/src/p/Twin.java", "p", &["Twin"][..]),
            (6, "a/test/p/Twin.java", "p", &["Twin"][..]),
            (7, "b/src/r/Two.java", "r", &["Two"][..]),
            (8, "b/src/r/Twice.java", "r", &["Two"][..]),
            (9, "fixtures/Odd.java", "x.y", &["Odd"][..]),
            (10, "Top.java", "", &["Top"][..]),
            (11, "b/src/p/package-info.java", "p", &[][..]),
            (12, "b/src/p/C/Shadow.java", "p.C", &["Shadow"][..]),
        ];
        let table = JavaTypes::of(files.iter().map(|&(id, path, package, types)| (id, path.to_string(), package.to_string(), types.iter().map(|t| t.to_string()).collect())));
        use JavaTarget::{Package, Type, Unresolved};
        for (from, spec, want, rule) in [
            ("a/test/p/CTest.java", "p.C", Type(1), "다른 소스 뿌리의 타입도 이름이 하나면 그 파일이다"),
            ("a/src/p/C.java", "p.q.E", Type(2), "한 파일이 적은 둘째 맨 바깥 타입"),
            ("a/src/p/C.java", "p.C.Inner", Type(1), "안쪽 타입은 맨 바깥 타입의 파일이다"),
            ("a/src/p/C.java", "p.C.Inner.Deeper", Type(1), "안쪽의 안쪽도 같다"),
            ("a/src/p/C.java", "p.C.Shadow", Type(1), "앞에서부터 처음 맞는 것이 타입이다. 패키지 p.C 의 Shadow 가 아니다(JLS 6.5.4)"),
            ("a/src/p/C.java", "static p.C.m", Type(1), "static import 는 마지막 마디를 뗀 것이 타입이다"),
            ("a/src/p/C.java", "static p.C.*", Type(1), "static import 의 * 앞은 타입이다"),
            ("a/src/p/C.java", "static p.C.Inner.m", Type(1), "안쪽 타입의 static 멤버"),
            ("a/src/p/C.java", "p.C.*", Type(1), "* 앞이 타입으로 풀리면 그 타입의 안쪽 타입을 가져온 것이다"),
            ("a/src/p/C.java", "p.*", Package("p".to_string()), "* 앞이 저장소의 패키지면 그 이름이다. 뿌리 셋에 걸쳐 있다"),
            ("a/src/p/C.java", "p.q.*", Package("p.q".to_string()), "아래 패키지"),
            ("a/src/p/C.java", "static p.*", Unresolved, "static import 의 * 앞은 타입이어야 한다"),
            ("a/src/p/C.java", "static p.q.D", Unresolved, "static import 의 마지막 마디는 멤버다. 패키지 p.q 의 타입 D 가 아니다"),
            ("a/src/p/C.java", "p.Missing", Unresolved, "패키지는 있는데 타입이 없다. 저장소 밖(같은 패키지의 jar)일 수 있다"),
            ("a/src/p/C.java", "java.util.List", Unresolved, "저장소 밖"),
            ("a/src/p/C.java", "java.util.*", Unresolved, "저장소에 없는 패키지"),
            ("a/src/p/C.java", "p", Unresolved, "패키지는 타입이 아니다"),
            ("a/src/p/C.java", "Top", Unresolved, "이름 없는 패키지의 타입은 가져올 수 없다"),
            ("a/src/p/C.java", "x.y.Odd", Unresolved, "폴더가 package 문과 맞지 않는 파일의 타입은 찾지 않는다"),
            ("a/src/p/C.java", "x.y.*", Unresolved, "그 파일만 든 패키지도 없는 것이다"),
            ("b/src/r/Two.java", "p.Twin", Type(4), "같은 타입을 여러 뿌리가 적었으면 가져온 파일과 같은 뿌리의 것이다"),
            ("a/src/p/C.java", "p.Twin", Type(5), "같은 뿌리의 것"),
            ("a/test/p/CTest.java", "static p.Twin.m", Type(6), "static import 도 같은 뿌리의 것"),
            ("a/src/p/q/D.java", "p.Twin", Type(5), "같은 뿌리의 다른 폴더"),
            ("fixtures/Odd.java", "p.Twin", Unresolved, "뿌리가 없는 파일에서는 여럿 가운데 고르지 않는다"),
            ("b/src/r/Two.java", "r.Two", Unresolved, "같은 뿌리에 둘이면 고르지 않는다"),
            ("a/src/p/C.java", "r.Two", Unresolved, "다른 뿌리에만 둘이면 고르지 않는다"),
            ("Top.java", "p.C", Type(1), "이름 없는 패키지의 파일도 import 를 푼다"),
        ] {
            assert_eq!(table.resolve(from, spec), want, "{from} 의 {spec:?}: {rule}");
        }
    }

    #[test]
    fn go_의_import_경로는_가져올_수_있는_모듈_가운데_경로가_가장_긴_것의_폴더로_푼다() {
        // 저장소 폴더의 모듈 m 과 워크스페이스. deep 은 경로가 폴더와 다른 모듈(m/w), near 는 m/a, twin 은 경로가 같은 모듈(m)이다.
        // inner 는 어디에도 적지 않은 안쪽 모듈이고, app 은 워크스페이스 밖에서 바꿔 끼우기만 하는 모듈이다.
        let files = [
            ("go.mod", "module m\n\ngo 1.26\n\nrequire r v1.0.0\n\nreplace r => ./swapped\n"),
            ("go.work", "go 1.26\n\nuse (\n\t.\n\t./deep\n\t./near // 설명\n\t./twin\n)\n\nreplace s => ./side\n"),
            ("deep/go.mod", "module m/w\n"),
            ("near/go.mod", "module \"m/a\"\n"),
            ("twin/go.mod", "module m\n"),
            ("inner/go.mod", "module m/inner\n"),
            ("app/go.mod", "module app\n\nreplace (\n\tr v1.0.0 => ../swapped // 판을 적은 꼴\n\tgone => ../../outside\n\tfar => example.com/fork v1.2.3\n)\n"),
            ("swapped/go.mod", "module r\n"),
            ("side/go.mod", "module s\n"),
        ];
        let code = ["x.go", "p/f.go", "ab/f.go", "w/p/f.go", "only/sub/f.go", "deep/z.go", "deep/p/f.go", "twin/p/f.go", "inner/y.go", "inner/p/f.go", "app/main.go", "swapped/f.go", "swapped/p/f.go", "side/f.go", "empty/notes.py"];
        let code: BTreeSet<String> = code.into_iter().map(str::to_string).collect();
        let files: Vec<(&str, String)> = files.into_iter().map(|(path, text)| (path, text.to_string())).collect();
        let map = GoModules::of(lang::of("x.go").unwrap(), &code, &files);
        for (from, spec, want, rule) in [
            ("x.go", "m/p", Some("p"), "모듈 경로 뒤의 나머지가 모듈 폴더 아래의 폴더다. 경로가 같은 모듈(twin)이 있어도 자기 모듈이다"),
            ("x.go", "m/w/p", Some("deep/p"), "경로가 가장 긴 모듈을 고른다. m 으로 풀면 w/p 다"),
            ("x.go", "m/ab", Some("ab"), "앞머리는 / 에서 끝나야 한다. m/ab 는 m/a 의 아래가 아니다"),
            ("twin/p/f.go", "m/p", Some("twin/p"), "경로가 같은 모듈이 둘이면 자기 모듈이다. go.work 에 적힌 차례가 뒤여도 같다"),
            ("x.go", "m/empty", None, "색인한 Go 파일이 바로 든 폴더가 아니면 패키지가 아니다"),
            ("x.go", "m/only", None, "아래 폴더에만 파일이 있어도 패키지가 아니다"),
            ("x.go", "m/inner/p", None, "안쪽 모듈의 폴더는 다른 모듈이다"),
            ("inner/y.go", "m/inner/p", Some("inner/p"), "그 폴더도 제 모듈의 파일에서는 풀린다"),
            ("x.go", "r", Some("swapped"), "한 줄로 적은 상대 경로 replace"),
            ("app/main.go", "r/p", Some("swapped/p"), "괄호로 묶고 판을 적은 상대 경로 replace"),
            ("app/main.go", "gone", None, "저장소 밖을 가리키는 replace"),
            ("app/main.go", "far", None, "다른 모듈 경로로 바꿔 끼운 replace"),
            ("inner/y.go", "r/p", None, "replace 는 적은 모듈에만 듣는다"),
            ("deep/z.go", "m", Some(""), "go.work 의 use 로 적은 모듈끼리 가져온다. 저장소 폴더의 패키지는 빈 글자다"),
            ("app/main.go", "m/w/p", None, "go.work 에 적지 않은 모듈은 그 워크스페이스를 쓰지 않는다"),
            ("deep/z.go", "s", Some("side"), "go.work 의 replace"),
            ("app/main.go", "s", None, "go.work 의 replace 도 그 워크스페이스의 모듈에만 듣는다"),
            ("x.go", "fmt", None, "표준 라이브러리"),
            ("x.go", "net/http", None, "표준 라이브러리"),
            ("x.go", "example.com/other/p", None, "저장소 밖의 모듈"),
            ("x.go", "", None, "빈 경로"),
        ] {
            assert_eq!(map.folder(from, spec).as_deref(), want, "{from} 의 {spec:?}: {rule}");
        }
        let bare = GoModules::of(lang::of("x.go").unwrap(), &code, &files[2..]);
        assert_eq!(bare.folder("x.go", "m/p"), None, "모듈에 들지 않은 파일의 import 는 풀지 않는다");
        assert_eq!(bare.folder("deep/z.go", "m/w/p").as_deref(), Some("deep/p"), "워크스페이스가 없어도 자기 모듈의 폴더는 풀린다");
    }
}
