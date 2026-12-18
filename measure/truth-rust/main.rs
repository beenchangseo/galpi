// 정답 쪽(Rust): rust-analyzer 가 호출마다 부르는 이름을 어느 선언으로 풀었는지, mod 와 use 마다 어느 파일로 풀었는지 낸다
// (docs/design.md 2절 "호출 연결의 측정", 3절 "측정").
// 사용: truth-rust <저장소 폴더> <결과 앞머리> <sysroot 폴더> <설정들>     measure/truth-rust.sh 가 돌린다.
//
//	<앞머리>.truth.jsonl    호출하는 곳마다 한 줄. Go 정답(measure/truth-go)과 같은 꼴이라 calls-compare.mjs 가 그대로 읽는다.
//	    파일(f), 줄(l), 이름(n), 이름만으로 불렀는지(x), 언제나 0(j), 선언을 찾았는지(r), 저장소 밖 선언이 있는지(o), 선언들(d).
//	    선언은 [파일, 이름, 줄, 종류, 정의인가, 선언의 첫 줄, 끝 줄, 모듈 맨 바깥의 값인가] 이고 저장소 안의 것만 적는다.
//	    Rust 에서 더한 칸이 둘이다. 매크로 호출의 인자 안에 적힌 자리면 m=1 을, r=false 면 풀지 못한 까닭(u)을 적는다.
//	<앞머리>.imports.jsonl  `mod 이름;` 마다, use 의 잎마다 한 줄. prototypes/import-resolve/compare.mjs 가 읽는 정답의 꼴이다.
//	    패키지 폴더(project), 파일(file), 적힌 경로(spec), 그 항목을 선언한 저장소 안 파일(target), 분석기가 풀었는지(r).
//	    target 은 저장소 밖이거나 풀지 못했으면 null 이다. 호출과 같이 m 과 u 를 적는다.
//	<앞머리>.files.jsonl    디스크의 .rs 파일마다 한 줄: 패키지 폴더(project), 파일(file), 크레이트(crate), 타깃 종류(target),
//	    어느 설정에서도 켜지지 않은 항목 수(off), 분석기가 읽지 않은 까닭(why, 읽었으면 "").
//	표준 오류: 요약, 설정을 하나씩 더할 때마다 풀린 자리 수, 풀지 못한 자리의 까닭별 수와 가장 많이 끈 cfg 조건 다섯,
//	    읽지 않은 파일의 까닭별 수, 올리지 못한 워크스페이스.
//
// 경로는 모두 저장소 폴더 기준이고 저장소 폴더 자체는 "." 이다. 줄은 줄바꿈 문자만 센다.
//
// 호출하는 곳을 세는 계약. Rust 규칙 파일은 이 계약과 같은 자리를 같은 열쇠로 적어야 한다.
//
//  1. 호출 식(CallExpr) 가운데 부르는 식에서 괄호를 벗긴 것이 경로인 것이 한 자리다.
//     조각이 하나고 앞에 `::` 가 없으면(f(), f::<T>()) x=1 이고, 그보다 길면(m::f(), T::f(), Self::f(), <T as Tr>::f()) x=0 이다.
//     메서드 호출 식(a.f())도 한 자리고 x=0 이다.
//  2. 열쇠는 파일, 경로의 마지막 이름이 적힌 줄, 그 이름, x 다. 호출 식이 시작한 줄이 아니다. 이름 앞의 r# 는 뗀다.
//     열쇠가 같은 호출이 한 줄에 여럿이면 한 줄로 합치고 선언을 모두 적는다. 하나라도 풀렸으면 r=true 다.
//  3. 튜플 구조체와 열거형 갈래를 호출처럼 적은 것(Point(1, 2), Kind::Round(x), Self(x))은 자리이고 그 구조체나 갈래를 가리킨다.
//     Self(x) 의 이름은 Self 다. 구조체 리터럴 S { .. } 은 자리가 아니다.
//  4. 매크로 호출 m!(..) 은 자리가 아니다. 매크로 인자 안에 적힌 호출은 자리다(m=1).
//     - 분석기가 매크로를 오류 없이 펼쳤으면 펼친 결과가 기준이다. 펼친 결과 안의 호출 식 가운데 이름 토큰이 파일에 적힌 것만 자리다.
//       매크로 정의가 만든 호출, 내장 매크로가 만든 호출은 파일에 적힌 것이 아니라서 자리가 아니다.
//       인자에 적혔어도 펼친 결과에서 호출 식이 아니게 된 것(무늬, stringify! 의 인자)도 자리가 아니다.
//     - 분석기가 매크로를 찾지 못했거나 펼치다 오류가 났으면 인자의 토큰에서 자리를 찾고 r=false 로 적는다.
//       이름 토큰 바로 뒤에 소괄호 묶음이 오면 한 자리다. 이름 앞이 `.` 하나거나 `::` 면 x=0 이고 아니면 x=1 이다.
//       이름 앞이 fn, struct, macro, `#`, `$` 면 자리가 아니다. `#` 뒤의 대괄호 묶음(속성)에는 들어가지 않는다.
//       무늬와 타입을 가려내지 못하므로 이 자리들은 어림이다. 오류가 났어도 펼친 결과에서 찾은 자리는 그대로 둔다.
//     - macro_rules! 와 macro 의 정의 본문은 걷지 않는다.
//     - include! 로 끌어온 파일의 호출은 그 파일의 자리다. 속성 매크로(#[test] 따위)가 붙은 항목의 호출은 여느 자리와 같다(m 없음).
//  5. 연산자, `?`, 색인, 역참조, drop 처럼 적지 않은 호출은 자리가 아니다.
//     부르는 식이 경로가 아니면 자리가 아니다: 그 자리에서 부른 클로저((|x| x)(1)), 필드에 담긴 함수((s.f)(1)), 호출이 돌려준 값을 부른 호출(f()() 의 바깥쪽).
//  6. 클로저나 함수 포인터를 담은 지역 변수, 매개변수, const, static 을 부른 것은 자리이고 그 변수를 적는다(Go 계약의 5번과 같다).
//     무엇이 담겼는지 따라가지 않는다.
//  7. 선언은 분석기가 고른 것을 그대로 적는다.
//     - 받는 쪽 타입을 알면 그 타입의 메서드나 연관 함수다. 트레이트 메서드를 구체 타입에 불렀으면 그 타입의 impl 안 함수를 적는다.
//       impl 이 그 메서드를 다시 적지 않았으면(트레이트의 기본 구현) 트레이트에 적힌 메서드를 적는다.
//     - 제네릭 경계(T: Tr)나 dyn Tr 을 거친 호출은 트레이트에 적힌 메서드를 적는다. 구현한 타입으로 따라가지 않는다.
//     - 내장 derive(Clone, Default 따위)가 만든 메서드는 그 derive 속성의 자리를 종류 Derive 로 적는다. 정의가 아니다.
//     - 매크로가 만든 선언은 이름이 파일에 적혔으면 그 줄을, 아니면 매크로 호출의 첫 줄을 적는다.
//       이름이 매크로 호출의 인자 안에 적혔거나 파일에 적히지 않았으면 종류 뒤에 (macro) 를 붙인다.
//  8. 저장소 밖 선언(표준 라이브러리, 내려받은 크레이트)은 적지 않는다(r=true, o=true). 워크스페이스의 크레이트와 저장소 안 경로 의존은 저장소 안이다.
//  9. 분석기가 풀지 못했으면 r=false 고 까닭(u)을 적는다. 까닭이 여럿이면 아래 순서에서 cfg 를 뺀 앞의 것을 적는다.
//     cfg           자리가 분석한 어느 설정에서도 켜지지 않은 항목이나 파일 안에 있다. 분석기는 꺼진 코드를 보지 않는다.
//     proc-macro    절차 매크로를 돌리지 않아서다: 함수꼴 절차 매크로의 인자 안이거나, 절차 매크로 속성이 붙은 항목 안이거나,
//                   받는 쪽(또는 경로 앞쪽) 타입에 펼치지 못한 derive 나 절차 매크로 속성이 붙었다.
//     macro         분석기가 찾지 못했거나 펼치다 오류가 난 그 밖의 매크로의 인자 안이다.
//     build-script  위에 들지 않고, 자리의 크레이트가 OUT_DIR 의 파일을 include! 한다. 빌드 스크립트를 돌리지 않아 그 파일이 없다.
//                   크레이트 단위로 가르므로 위쪽 한계다.
//     other         그 밖.
//     풀지 못한 호출이 돌려준 값에 이어 부른 것(a.f().g() 의 g, let x = a.f(); x.g() 의 g)은 받는 쪽 타입을 몰라 따라서 풀리지 않는다.
//     이런 자리는 값을 거슬러 올라가 처음 풀지 못한 호출의 까닭을 물려받는다. 거슬러 올라가는 것은 그 함수 안에서만이다.
//
// 종류: Func(자유 함수), Method(impl 안, self 있음), AssocFunc(impl 안, self 없음), TraitMethod(트레이트에 적힌 함수),
// Struct, Variant, Local(지역 변수와 매개변수), Const, Static, Derive. 호출할 수 없는 것을 가리킨 use 를 위해 Enum, Union, Trait, TypeAlias, Macro 도 있다.
// 정의인가(d[4])는 calls-truth.mjs 의 뜻을 따른다: 함수(본문 없는 트레이트 메서드도), 구조체, 갈래가 정의다.
// 변수와 const, static 은 클로저를 바로 담았을 때만 정의다(let f = |x| x;). 매개변수와 Derive 는 정의가 아니다.
// const 와 static 이 모듈 맨 바깥에 있으면 d[7]=1 이다.
// 선언의 첫 줄은 속성과 문서 주석을 뺀 첫 토큰의 줄이고 끝 줄은 마지막 토큰의 줄이다.
// 매크로가 만든 선언은 첫 토큰과 끝 토큰이 둘 다 파일에 적혔으면 그 줄들을, 아니면 매크로 호출이 차지한 줄들을 적는다.
//
// 가져오기의 꼴. `mod 이름;` 의 spec 은 "mod 이름" 이고 target 은 그 모듈의 파일이다. 본문을 적은 mod 는 적지 않는다.
// use 는 잎마다 한 줄이고 spec 은 잎까지의 경로다(use a::{b, c::*} 는 a::b 와 a::c::*). `as` 로 바꾼 이름은 spec 에 넣지 않고 {self} 는 앞 경로다.
// target 은 그 이름을 선언한 파일이다. 다시 내보낸 것(pub use)은 따라가서 선언한 파일을 적고, 모듈과 `*` 는 그 모듈(이나 열거형)을 정의한 파일을 적는다.
// 한 이름이 타입, 값, 매크로로 다른 파일을 가리키면 target 마다 한 줄이다.
//
// 설정을 여럿 분석해 답을 합친다. 분석기는 cfg 로 꺼진 코드를 보지 않으므로 설정 하나로는 그 안의 자리를 풀지 못한다.
// 설정들은 빈칸으로 나누고 설정 하나는 쉼표로 나눈다: 타깃 이름(없으면 이 장비의 것), test(cfg(test) 를 켠다),
// all-features(cargo 의 기능을 모두 켠다. 없으면 기본 기능이다), cfg=이름(그 cfg 를 켠다). debug_assertions 는 언제나 켠다.
// 기본 설정은 measure/truth-rust.sh 에 있다.
//   - 자리는 어느 설정에서든 풀렸으면 r=true 고, 선언은 설정마다 찾은 것을 모두 적는다.
//     calls-compare.mjs 는 엔진이 고른 선언이 모두 정답의 선언에 들면 맞다고 보므로, 설정에 따라 갈리는 선언은 어느 쪽을 골라도 맞다.
//   - 파일은 어느 설정에서든 읽혔으면 읽은 것이고, off 는 그 파일을 읽은 모든 설정에서 꺼져 있던 항목의 수다.
//   - 토큰에서 어림한 자리(계약 4)는 그 매크로를 다른 설정에서 오류 없이 펼쳤으면 버린다. 펼친 결과가 기준이다.
// 워크스페이스(Cargo.toml)마다 따로 올린다. 앞서 올린 워크스페이스에 든 패키지의 Cargo.toml 은 다시 올리지 않는다.
// tests/, benches/, examples/, build.rs 는 cargo 가 타깃으로 꼽으면 저마다 크레이트 하나로 읽는다. 빌드 스크립트도 읽기만 한다.
// 한 파일이 크레이트 여럿에 들면 분석기가 먼저 꼽는 크레이트의 답을 쓰고, 워크스페이스 여럿에 들면 먼저 올린 쪽의 답을 쓴다.
// cfg 로 꺼진 mod 가 가리키는 파일은 why="cfg" 로 적고 그 안의 호출은 u="cfg" 인 자리로 적는다. 파일 안에서 꺼진 항목은 off 에 센다.
// 어느 mod 도 가리키지 않는 파일(시험 자료, 쓰이지 않는 생성물)은 why="not in module tree" 이고 자리를 적지 않는다.
// 저장소 안을 가리키는 심볼릭 링크 폴더는 따라 들어가지 않고, 분석기가 링크를 거쳐 읽은 파일은 진짜 경로로 적는다.
// 저장소에 든 생성 코드는 mod 나 include! 로 닿으면 여느 파일과 같이 읽는다.
//
// 저장소의 코드는 읽기만 한다. 빌드 스크립트를 돌리지 않고 절차 매크로 서버를 띄우지 않는다.
// cargo 는 패키지와 타깃 목록을 받을 때만 부른다(measure/truth-rust.sh 가 어떤 명령이 불렸는지 적고 지킨다).
// 저장소의 .cargo/config.toml 은 읽지 않는다. 그 파일이 주는 --cfg 와 환경 변수는 분석에 들지 않는다.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use either::Either;
use hir::{
    Adt, AsAssocItem, AssocItemContainer, CallableKind, CfgAtom, CfgExpr, CfgOptions, Crate, HasSource, HirFileId, InFile,
    Local, ModuleDef, PathResolution, Semantics, Symbol,
};
use ide_db::{
    RootDatabase,
    base_db::{SourceDatabase, TargetKind},
};
use load_cargo::{LoadCargoConfig, ProcMacroServerChoice, load_workspace};
use paths::AbsPathBuf;
use project_model::{
    CargoConfig, CargoFeatures, CfgOverrides, ProjectManifest, ProjectWorkspace, ProjectWorkspaceKind, RustLibSource,
};
use syntax::{
    AstNode, Edition, NodeOrToken, SourceFile, SyntaxKind, SyntaxNode, SyntaxToken, T, TextSize,
    ast::{self, HasAttrs, HasName},
    match_ast,
};
use vfs::{FileId, Vfs};

// [파일, 줄, 이름, 종류, 정의인가, 선언의 첫 줄, 끝 줄, 모듈 맨 바깥의 값인가]. 이 순서로 견주면 파일, 줄, 이름 순이다.
type Decl = (String, u32, String, String, bool, u32, u32, u8);

// 풀지 못한 까닭. 한 열쇠에 여럿이 모이면 앞의 것을 적는다. cfg 는 어느 설정에서도 켜지지 않은 자리에만 남는다.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Cause {
    ProcMacro,
    Macro,
    BuildScript,
    Other,
    Cfg,
}

impl Cause {
    fn name(self) -> &'static str {
        match self {
            Cause::Cfg => "cfg",
            Cause::ProcMacro => "proc-macro",
            Cause::Macro => "macro",
            Cause::BuildScript => "build-script",
            Cause::Other => "other",
        }
    }
}

enum Found {
    Inside(Decl),
    Outside,
    No(Cause),
}

#[derive(Default)]
struct Site {
    resolved: bool,
    outside: bool,
    decls: BTreeSet<Decl>,
    in_macro: bool,
    cause: Option<Cause>,
    pred: Option<u32>,  // 이 자리를 끈 cfg 조건(Truth.preds 의 번호)
    guess: Option<u32>, // 매크로 인자의 토큰에서 어림하기만 한 자리면 그 매크로 호출의 `!` 자리
}

#[derive(Default)]
struct Link {
    resolved: bool,
    targets: BTreeSet<String>,
    in_macro: bool,
    cause: Option<Cause>,
}

// 파일을 읽은 크레이트: 타깃 이름, 타깃 종류, 크레이트의 루트 파일. walked 는 이 파일을 켜진 채로 읽은 횟수다.
#[derive(Clone)]
struct Owner {
    name: String,
    kind: &'static str,
    root: String,
    why: &'static str,
    walked: u32,
}

// 분석할 설정 하나: 타깃(없으면 이 장비의 것), test 를 켜는지, cargo 의 기능을 모두 켜는지, 더 켤 cfg 이름들.
struct Config {
    name: String,
    target: Option<String>,
    test: bool,
    all_features: bool,
    flags: Vec<String>,
}

struct Truth {
    root: AbsPathBuf,
    symlinks: Vec<(String, Option<String>)>, // 저장소 안의 링크: 링크의 경로 → 가리키는 진짜 경로(저장소 밖이면 None)
    round: usize,                       // 몇 번째 설정을 분석하고 있는가
    seen: HashSet<String>,              // 이번 설정에서 이미 걸은 파일
    preds: Vec<String>,                 // 항목을 끈 cfg 조건들
    off: BTreeMap<(String, u32), u32>,  // cfg 로 꺼진 항목: (파일, 마지막 토큰의 자리) → 꺼져 있던 횟수
    expanded: HashSet<(String, u32)>,   // 오류 없이 펼친 매크로 호출: (파일, `!` 의 자리)
    manifests: BTreeSet<String>,        // Cargo.toml 이 있는 폴더
    disk: Vec<String>,                  // 디스크의 .rs 파일
    failed: BTreeMap<String, String>,   // 올리지 못한 Cargo.toml 의 폴더 → 오류
    bare: BTreeMap<String, String>,     // 의존 크레이트 없이 올린 Cargo.toml 의 폴더 → 오류
    covered: HashSet<String>,           // 올린 워크스페이스에 든 패키지의 폴더
    sites: BTreeMap<(String, u32, String, u8), Site>,
    links: BTreeMap<(String, String), Link>,
    owners: BTreeMap<String, Owner>,
    out_dir: HashSet<String>, // OUT_DIR 의 파일을 include! 하지 못한 크레이트(루트 파일)
    exprs: usize,             // 읽은 파일의 호출 식 수
    workspaces: usize,
    crates: usize,
    std: String, // 표준 라이브러리를 올린 방식
}

// 걷고 있는 나무가 어디서 왔는가. Disk 는 분석기가 읽지 않아 디스크에서 바로 읽은 파일이다.
#[derive(Clone, Copy)]
enum Src {
    Db(HirFileId),
    Disk,
}

// 디스크에서 바로 읽은 파일 하나: 경로, 줄이 시작하는 자리들, 딸린 mod 를 찾을 폴더를 제 폴더로 삼는가(mod.rs, 루트, #[path]).
struct Here {
    rel: String,
    path: PathBuf,
    starts: Vec<u32>,
    mod_rs: bool,
}

struct Walk<'a, 'db> {
    t: &'a mut Truth,
    db: &'db RootDatabase,
    vfs: &'a Vfs,
    sema: Semantics<'db, RootDatabase>,
    live: &'a BTreeMap<String, FileId>, // 이 워크스페이스에서 모듈 나무에 든 파일
    cfg: &'db CfgOptions,
    owner: Owner,
    here: Here,
    pred: u32,          // 지금 걷는 곳을 끈 cfg 조건
    guess: Option<u32>, // 매크로 인자의 토큰에서 자리를 어림하는 중이면 그 매크로 호출의 `!` 자리
    starts: HashMap<FileId, Vec<u32>>,
}

fn line_starts(text: &str) -> Vec<u32> {
    std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at as u32 + 1)).collect()
}

fn line_at(starts: &[u32], at: TextSize) -> u32 {
    starts.partition_point(|&start| start <= u32::from(at)) as u32
}

// 토큰이 매크로 호출의 인자 안에 적혔는가.
fn in_macro_args(token: &SyntaxToken) -> bool {
    token.parent_ancestors().any(|it| {
        it.kind() == SyntaxKind::TOKEN_TREE && it.parent().is_some_and(|up| up.kind() == SyntaxKind::MACRO_CALL)
    })
}

impl Truth {
    // 분석기가 읽은 파일의 저장소 기준 경로. 저장소 밖이면 없다.
    // 링크된 폴더를 거친 경로는 진짜 파일의 경로로 바꾼다. 디스크의 파일 목록이 진짜 파일만 세기 때문이다.
    fn rel(&self, vfs: &Vfs, file: FileId) -> Option<String> {
        let path = vfs.file_path(file).as_path()?.strip_prefix(&self.root)?.as_str();
        for (link, real) in &self.symlinks {
            if let Some(rest) = path.strip_prefix(link.as_str())
                && (rest.is_empty() || rest.starts_with('/'))
            {
                return Some(format!("{}{rest}", real.as_ref()?).trim_start_matches('/').to_owned());
            }
        }
        Some(path.to_owned())
    }
}

fn plain(name: &str) -> String {
    name.trim_start_matches("r#").to_owned()
}

impl<'db> Walk<'_, 'db> {
    fn rel(&self, file: FileId) -> Option<String> {
        self.t.rel(self.vfs, file)
    }

    fn line(&mut self, file: FileId, at: TextSize) -> u32 {
        let db = self.db;
        line_at(self.starts.entry(file).or_insert_with(|| line_starts(db.file_text(file).text(db))), at)
    }

    // 토큰이 파일에 적힌 자리. 매크로가 펼친 결과의 토큰은 호출한 쪽이 파일에 적은 것일 때만 자리가 있다.
    fn written(&self, file: HirFileId, token: &SyntaxToken) -> Option<(FileId, TextSize)> {
        match file {
            HirFileId::FileId(it) => Some((it.file_id(self.db), token.text_range().start())),
            HirFileId::MacroFile(_) => {
                let range = InFile::new(file, token.clone()).original_file_range_opt(self.db)?;
                let id = range.file_id.file_id(self.db);
                // 내장 매크로가 만든 토큰은 매크로 호출 전체를 제 자리로 갖는다. 글자가 같아야 적힌 토큰이다.
                let text = self.db.file_text(id).text(self.db);
                let (start, end) = (usize::from(range.range.start()), usize::from(range.range.end()));
                (text.get(start..end) == Some(token.text())).then_some((id, range.range.start()))
            }
        }
    }

    // 파일에 적힌 그 자리가 매크로 호출의 인자 안인가.
    fn in_macro(&self, file: HirFileId, token: &SyntaxToken, id: FileId, at: TextSize) -> bool {
        match file {
            HirFileId::FileId(_) => in_macro_args(token),
            HirFileId::MacroFile(_) => {
                let tree = self.sema.parse_guess_edition(id);
                tree.syntax().token_at_offset(at).right_biased().is_some_and(|it| in_macro_args(&it))
            }
        }
    }

    // 토큰이 적힌 저장소 안 파일과 자리. 파일에 적힌 토큰이 아니거나 저장소 밖이면 없다.
    fn spot(&self, src: Src, token: &SyntaxToken) -> Option<(String, TextSize, Option<FileId>)> {
        match src {
            Src::Disk => Some((self.here.rel.clone(), token.text_range().start(), None)),
            Src::Db(file) => {
                let (id, at) = self.written(file, token)?;
                Some((self.rel(id)?, at, Some(id)))
            }
        }
    }

    // 열쇠가 되는 파일과 줄, 그리고 매크로 호출의 인자 안인지.
    fn place(&mut self, src: Src, token: &SyntaxToken) -> Option<(String, u32, bool)> {
        let (rel, at, id) = self.spot(src, token)?;
        Some(match (src, id) {
            (Src::Db(file), Some(id)) => (rel, self.line(id, at), self.in_macro(file, token, id, at)),
            _ => (rel, line_at(&self.here.starts, at), in_macro_args(token)),
        })
    }

    fn site(&mut self, src: Src, token: &SyntaxToken, x: u8, find: impl FnOnce(&mut Self) -> Found) {
        let Some((file, line, in_macro)) = self.place(src, token) else { return };
        let found = find(self);
        let (pred, guess) = (self.pred, self.guess);
        let key = (file, line, plain(token.text()), x);
        let fresh = !self.t.sites.contains_key(&key);
        let site = self.t.sites.entry(key).or_default();
        // 펼친 결과나 문법 나무에서 한 번이라도 본 자리는 어림이 아니다.
        if guess.is_none() || fresh {
            site.guess = guess;
        }
        site.in_macro |= in_macro;
        if matches!(found, Found::No(Cause::Cfg)) {
            site.pred.get_or_insert(pred);
        }
        match found {
            Found::Inside(decl) => {
                site.resolved = true;
                site.decls.insert(decl);
            }
            Found::Outside => {
                site.resolved = true;
                site.outside = true;
            }
            Found::No(cause) => site.cause = Some(site.cause.map_or(cause, |it| it.min(cause))),
        }
    }

    // 가져오기 한 줄. target 의 바깥 None 은 풀지 못한 것, 안쪽이 비었으면 저장소 밖이다.
    fn link(&mut self, src: Src, token: &SyntaxToken, spec: String, target: Option<BTreeSet<String>>, off: bool) {
        let Some((file, _, in_macro)) = self.place(src, token) else { return };
        let link = self.t.links.entry((file, spec)).or_default();
        link.in_macro |= in_macro;
        match target {
            Some(files) => {
                link.resolved = true;
                link.targets.extend(files);
            }
            None => {
                let cause = if off { Cause::Cfg } else { Cause::Other };
                link.cause = Some(link.cause.map_or(cause, |it| it.min(cause)));
            }
        }
    }

    // 노드에 붙은 cfg 가운데 지금 설정에서 거짓인 조건. 없으면 켜진 노드다.
    fn cfg_off(&self, node: &SyntaxNode) -> Option<String> {
        // ponytail: cfg_attr 로 감싼 cfg 는 보지 않는다. 그런 항목이 측정에 걸리면 cfg_attr 를 먼저 푼다.
        node.children().filter_map(ast::Attr::cast).find_map(|attr| match attr.meta()? {
            ast::Meta::CfgMeta(meta) => {
                let predicate = meta.cfg_predicate()?;
                let text = predicate.syntax().text().to_string().split_whitespace().collect::<String>();
                (self.cfg.check(&CfgExpr::parse_from_ast(predicate)) == Some(false)).then_some(text)
            }
            _ => None,
        })
    }

    // 지금부터 걷는 곳을 끈 조건을 기억한다.
    fn blame(&mut self, pred: String) {
        let known = self.t.preds.iter().position(|it| *it == pred);
        self.pred = known.unwrap_or_else(|| {
            self.t.preds.push(pred);
            self.t.preds.len() - 1
        }) as u32;
    }

    fn walk(&mut self, src: Src, node: &SyntaxNode, off: bool) {
        for child in node.children() {
            let mut off = off;
            if !off && let Some(pred) = self.cfg_off(&child) {
                off = true;
                self.blame(pred);
                // 꺼진 항목을 자리마다 센다. 설정을 여럿 분석하면 모든 설정에서 꺼진 항목만 파일 목록의 off 에 든다.
                if let Some((file, at, _)) = child.last_token().and_then(|it| self.spot(src, &it)) {
                    *self.t.off.entry((file, at.into())).or_default() += 1;
                }
            }
            match child.kind() {
                SyntaxKind::CALL_EXPR => self.call(src, ast::CallExpr::cast(child.clone()).unwrap(), off),
                SyntaxKind::METHOD_CALL_EXPR => self.method(src, ast::MethodCallExpr::cast(child.clone()).unwrap(), off),
                SyntaxKind::MACRO_CALL => {
                    self.macro_call(src, ast::MacroCall::cast(child).unwrap(), off);
                    continue;
                }
                SyntaxKind::MACRO_RULES | SyntaxKind::MACRO_DEF => continue,
                SyntaxKind::USE => {
                    if let Some(tree) = ast::Use::cast(child).unwrap().use_tree() {
                        self.use_tree(src, &tree, "", off);
                    }
                    continue;
                }
                SyntaxKind::MODULE => self.module(src, ast::Module::cast(child.clone()).unwrap(), off),
                _ => {}
            }
            // 속성 매크로가 붙은 항목은 분석기가 펼친 결과 쪽에서 읽는다. 내장 속성(#[test])이 그렇다.
            if !off
                && let Some(item) = ast::Item::cast(child.clone())
                && let Some(expanded) = self.sema.expand_attr_macro(&item)
            {
                self.walk(Src::Db(expanded.value.file_id), &expanded.value.value, false);
                continue;
            }
            self.walk(src, &child, off);
        }
    }

    fn call(&mut self, src: Src, call: ast::CallExpr, off: bool) {
        let Some(mut callee) = call.expr() else { return };
        while let ast::Expr::ParenExpr(inner) = &callee {
            let Some(inner) = inner.expr() else { return };
            callee = inner;
        }
        let ast::Expr::PathExpr(expr) = &callee else { return };
        let Some(path) = expr.path() else { return };
        let Some(segment) = path.segment() else { return };
        let Some(token) = segment.name_ref().and_then(|it| it.syntax().first_token()) else { return };
        let x = (path.qualifier().is_none() && segment.coloncolon_token().is_none()) as u8;
        self.site(src, &token, x, |walk| {
            if off {
                return Found::No(Cause::Cfg);
            }
            let found = match walk.sema.resolve_path(&path) {
                Some(PathResolution::Def(def)) => walk.decl(def),
                Some(PathResolution::Local(local)) => walk.local(local),
                // Self(..) 의 경로는 impl 을 가리킨다. 부르는 식의 타입이 어느 생성자인지 알려 준다.
                Some(PathResolution::SelfType(_)) => match walk.sema.resolve_expr_as_callable(&callee).map(|it| it.kind()) {
                    Some(CallableKind::TupleStruct(it)) => walk.decl(ModuleDef::Adt(Adt::Struct(it))),
                    Some(CallableKind::TupleEnumVariant(it)) => walk.decl(ModuleDef::EnumVariant(it)),
                    _ => None,
                },
                _ => None,
            };
            match found {
                Some(Some(decl)) => Found::Inside(decl),
                Some(None) => Found::Outside,
                None => Found::No(walk.path_why(&path)),
            }
        });
    }

    fn method(&mut self, src: Src, call: ast::MethodCallExpr, off: bool) {
        let Some(token) = call.name_ref().and_then(|it| it.syntax().first_token()) else { return };
        self.site(src, &token, 0, |walk| {
            if off {
                return Found::No(Cause::Cfg);
            }
            match walk.sema.resolve_method_call(&call).and_then(|it| walk.decl(ModuleDef::Function(it))) {
                Some(Some(decl)) => Found::Inside(decl),
                Some(None) => Found::Outside,
                None => Found::No(walk.method_why(&call, 12)),
            }
        });
    }

    // 풀지 못한 까닭이 절차 매크로를 돌리지 않아서인가: 받는 쪽(또는 경로 앞쪽) 타입이나 둘러싼 항목에 절차 매크로가 붙었는지 본다.
    fn why(&self, node: &SyntaxNode, adt: Option<Adt>) -> Cause {
        let derived = adt.and_then(|it| self.sema.source(it)).is_some_and(|it| self.proc_attr(it.value.syntax()));
        if derived || node.ancestors().any(|it| self.proc_attr(&it)) { Cause::ProcMacro } else { Cause::Other }
    }

    // 경로를 풀지 못한 까닭. 경로 앞쪽이 타입이면 그 타입을 본다.
    fn path_why(&self, path: &ast::Path) -> Cause {
        let adt = path.qualifier().and_then(|it| match self.sema.resolve_path(&it)? {
            PathResolution::Def(ModuleDef::Adt(it)) => Some(it),
            PathResolution::SelfType(it) => it.self_ty(self.db).as_adt(),
            _ => None,
        });
        self.why(path.syntax(), adt)
    }

    // 메서드 호출을 풀지 못한 까닭. 받는 쪽 타입을 알면 그 타입을 보고, 모르면 받는 쪽 식을 거슬러 올라간다.
    fn method_why(&self, call: &ast::MethodCallExpr, depth: u32) -> Cause {
        let receiver = call.receiver();
        let known = receiver.as_ref().and_then(|it| self.sema.type_of_expr(it));
        match self.why(call.syntax(), known.and_then(|it| it.original.strip_references().as_adt())) {
            Cause::Other => receiver.and_then(|it| self.trace(&it, depth)).unwrap_or(Cause::Other),
            cause => cause,
        }
    }

    // 식의 타입을 모르게 만든 맨 앞의 호출이 풀리지 않은 까닭. 메서드 사슬, 필드, 지역 변수에 값을 댄 식을 거슬러 올라간다.
    // 앞의 호출을 풀지 못해 뒤따라 풀리지 않은 자리를 앞의 호출과 같은 까닭으로 세려는 것이다.
    fn trace(&self, expr: &ast::Expr, depth: u32) -> Option<Cause> {
        if depth == 0 {
            return None;
        }
        let up = |it: Option<ast::Expr>| it.and_then(|it| self.trace(&it, depth - 1));
        match expr {
            ast::Expr::MethodCallExpr(it) => match self.sema.resolve_method_call(it) {
                None => Some(self.method_why(it, depth - 1)),
                Some(_) => up(it.receiver()),
            },
            ast::Expr::CallExpr(it) => {
                let ast::Expr::PathExpr(callee) = it.expr()? else { return None };
                let path = callee.path()?;
                self.sema.resolve_path(&path).is_none().then(|| self.path_why(&path))
            }
            ast::Expr::PathExpr(it) => {
                let PathResolution::Local(local) = self.sema.resolve_path(&it.path()?)? else { return None };
                let found = local.primary_source(self.db).source;
                let Either::Left(pattern) = found.value else { return None };
                // 이 Semantics 가 아는 나무에서 같은 무늬를 다시 찾는다. 다른 나무의 노드로는 물을 수 없다.
                let root = self.sema.parse_or_expand(found.file_id);
                let pattern = root.covering_element(pattern.syntax().text_range());
                up(pattern.ancestors().find_map(given).flatten())
            }
            ast::Expr::MacroExpr(it) => {
                let call = it.macro_call()?;
                let failed = self.sema.to_def(&call).is_none_or(|id| self.sema.expand(id).err.is_some());
                let proc = self.sema.resolve_macro_call(&call).is_some_and(|it| it.is_proc_macro());
                failed.then_some(if proc { Cause::ProcMacro } else { Cause::Macro })
            }
            ast::Expr::FieldExpr(it) => up(it.expr()),
            ast::Expr::AwaitExpr(it) => up(it.expr()),
            ast::Expr::TryExpr(it) => up(it.expr()),
            ast::Expr::ParenExpr(it) => up(it.expr()),
            ast::Expr::RefExpr(it) => up(it.expr()),
            ast::Expr::PrefixExpr(it) => up(it.expr()),
            ast::Expr::IndexExpr(it) => up(it.base()),
            _ => None,
        }
    }

    // 노드에 붙은 속성 가운데 절차 매크로(펼치지 못한 derive, 속성 매크로)가 있는가.
    fn proc_attr(&self, node: &SyntaxNode) -> bool {
        let is_proc = |path: Option<ast::Path>| {
            matches!(
                path.and_then(|it| self.sema.resolve_path(&it)),
                Some(PathResolution::Def(ModuleDef::Macro(it))) if it.is_proc_macro()
            )
        };
        node.children().filter_map(ast::Attr::cast).filter_map(|it| it.meta()).any(|meta| match &meta {
            ast::Meta::TokenTreeMeta(it) if it.path().is_some_and(|it| it.syntax().text() == "derive") => self
                .sema
                .resolve_derive_macro(&meta)
                .is_some_and(|all| all.iter().any(|it| it.is_none_or(|it| it.is_proc_macro()))),
            ast::Meta::TokenTreeMeta(it) => is_proc(it.path()),
            ast::Meta::PathMeta(it) => is_proc(it.path()),
            _ => false,
        })
    }

    fn macro_call(&mut self, src: Src, call: ast::MacroCall, off: bool) {
        let Some(args) = call.token_tree() else { return };
        let mark = call.excl_token().and_then(|it| self.spot(src, &it)).map(|(file, at, _)| (file, u32::from(at)));
        if off {
            self.guess = mark.as_ref().map(|it| it.1);
            self.tokens(src, args.syntax(), Cause::Cfg);
            self.guess = None;
            return;
        }
        let name = call.path().and_then(|it| it.segment()).and_then(|it| it.name_ref()).map(|it| plain(it.text()));
        let name = name.unwrap_or_default();
        let expanded = self.sema.to_def(&call).map(|id| (id, self.sema.expand(id)));
        if let Some((id, expanded)) = &expanded {
            let file = HirFileId::from(*id);
            self.walk(Src::Db(file), &expanded.value, false);
            // include! 로 끌어온 파일은 이 크레이트가 읽은 파일이다.
            if name == "include"
                && let Some(token) = expanded.value.first_token()
                && let Some(rel) = self.written(file, &token).and_then(|(id, _)| self.rel(id))
            {
                let owner = Owner { why: "", walked: 1, ..self.owner.clone() };
                self.t.owners.entry(rel).and_modify(|it| it.walked += 1).or_insert(owner);
            }
        }
        if expanded.is_none_or(|(_, it)| it.err.is_some()) {
            if name.starts_with("include") && args.syntax().text().to_string().contains("OUT_DIR") {
                self.t.out_dir.insert(self.owner.root.clone());
            }
            let proc = self.sema.resolve_macro_call(&call).is_some_and(|it| it.is_proc_macro());
            self.guess = mark.as_ref().map(|it| it.1);
            self.tokens(src, args.syntax(), if proc { Cause::ProcMacro } else { Cause::Macro });
            self.guess = None;
        } else if let Some(mark) = mark {
            self.t.expanded.insert(mark);
        }
    }

    // 펼치지 못한 매크로의 인자: 이름 뒤에 소괄호 묶음이 오면 풀지 못한 자리로 적는다(계약 4).
    fn tokens(&mut self, src: Src, tree: &SyntaxNode, cause: Cause) {
        let mut before = [SyntaxKind::EOF; 2]; // 앞의 뜻있는 토큰 둘
        let mut name: Option<(SyntaxToken, [SyntaxKind; 2])> = None;
        for element in tree.children_with_tokens() {
            match element {
                NodeOrToken::Token(token) if token.kind().is_trivia() => {}
                NodeOrToken::Token(token) => {
                    name = (token.kind() == SyntaxKind::IDENT).then(|| (token.clone(), before));
                    before = [before[1], token.kind()];
                }
                NodeOrToken::Node(inner) => {
                    let paren = inner.first_token().is_some_and(|it| it.kind() == T!['(']);
                    if let Some((token, [far, near])) = name.take()
                        && paren
                        && !matches!(near, T![fn] | T![struct] | T![macro] | T![#] | T![$])
                    {
                        let qualified = near == T![.] && far != T![.] || near == T![:] && far == T![:];
                        self.site(src, &token, !qualified as u8, |_| Found::No(cause));
                    }
                    if !(before[1] == T![#] || before == [T![#], T![!]]) {
                        self.tokens(src, &inner, cause);
                    }
                    before = [before[1], SyntaxKind::TOKEN_TREE];
                }
            }
        }
    }

    fn use_tree(&mut self, src: Src, tree: &ast::UseTree, prefix: &str, off: bool) {
        let own = tree.path().map(|it| it.syntax().text().to_string().split_whitespace().collect::<String>());
        let own = own.filter(|it| !(it == "self" && !prefix.is_empty()));
        let spec = match &own {
            Some(own) if prefix.is_empty() => own.clone(),
            Some(own) => format!("{prefix}::{own}"),
            None => prefix.to_owned(),
        };
        if let Some(list) = tree.use_tree_list() {
            for inner in list.use_trees() {
                self.use_tree(src, &inner, &spec, off);
            }
            return;
        }
        // 잎의 자리는 `*` 나 마지막 이름이다. 풀 경로는 제 경로고, {self} 와 경로 없는 `*` 는 감싼 쪽의 경로다.
        let star = tree.star_token();
        let last = || tree.path()?.segment()?.name_ref()?.syntax().first_token();
        let Some(token) = star.clone().or_else(last) else { return };
        let spec = if star.is_some() { format!("{spec}::*") } else { spec };
        let outer = || tree.syntax().ancestors().skip(1).filter_map(ast::UseTree::cast).find_map(|it| it.path());
        let Some(path) = own.and_then(|_| tree.path()).or_else(outer) else { return };
        let target = if off { None } else { self.sema.resolve_path_per_ns(&path).and_then(|it| self.targets(it)) };
        self.link(src, &token, spec, target, off);
    }

    // use 의 경로가 가리킨 선언들의 파일. 어느 이름 공간에서도 풀리지 않았으면 None 이다.
    fn targets(&mut self, found: hir::PathResolutionPerNs<'db>) -> Option<BTreeSet<String>> {
        let db = self.db;
        let mut files = BTreeSet::new();
        let mut any = false;
        for found in [found.type_ns, found.value_ns, found.macro_ns].into_iter().flatten() {
            let file = match found {
                PathResolution::Def(ModuleDef::Module(it)) => {
                    Some(self.rel(it.definition_source_file_id(db).original_file(db).file_id(db)))
                }
                PathResolution::Def(ModuleDef::BuiltinType(_)) => Some(None),
                PathResolution::Def(def) => self.decl(def).map(|it| it.map(|it| it.0)),
                _ => None,
            };
            if let Some(file) = file {
                any = true;
                files.extend(file);
            }
        }
        any.then_some(files)
    }

    fn module(&mut self, src: Src, module: ast::Module, off: bool) {
        if module.item_list().is_some() {
            return;
        }
        let Some(name) = module.name() else { return };
        let Some(token) = name.syntax().first_token() else { return };
        let spec = format!("mod {}", plain(name.text()));
        if off {
            self.link(src, &token, spec, None, true);
            // 꺼진 mod 가 가리키는 파일은 분석기가 읽지 않는다. 지금 걷는 파일에 적힌 mod 면 그 파일을 디스크에서 찾아 걷는다.
            // ponytail: 매크로 인자 안에 적힌 mod 는 그 매크로 호출을 감싼 `mod a { .. }` 를 경로에 넣지 않는다.
            // 그런 꼴이 측정에 걸리면 적힌 자리에서 감싼 mod 를 찾는다.
            if self.spot(src, &token).is_some_and(|it| it.0 == self.here.rel) {
                self.off_module(&module, &plain(name.text()));
            }
            return;
        }
        let db = self.db;
        let file = self.sema.to_def(&module).and_then(|it| it.as_source_file_id(db));
        let target = file.map(|it| self.rel(it.file_id(db)).into_iter().collect());
        self.link(src, &token, spec, target, false);
    }

    // cfg 로 꺼진 `mod 이름;` 이 가리키는 파일을 찾아 문법만으로 걷는다. 그 안의 호출은 모두 u="cfg" 다.
    fn off_module(&mut self, module: &ast::Module, name: &str) {
        let dir = self.here.path.parent().unwrap().to_path_buf();
        let mut base = if self.here.mod_rs { dir.clone() } else { dir.join(self.here.path.file_stem().unwrap()) };
        let inline: Vec<_> = module.syntax().ancestors().skip(1).filter_map(ast::Module::cast).collect();
        for outer in inline.iter().rev() {
            base.push(outer.name().map(|it| plain(it.text())).unwrap_or_default());
        }
        let moved = module.attrs().find_map(|it| match it.meta()? {
            ast::Meta::KeyValueMeta(it) if it.path()?.syntax().text() == "path" => match it.expr()? {
                ast::Expr::Literal(it) => Some(it.syntax().text().to_string().trim_matches('"').to_owned()),
                _ => None,
            },
            _ => None,
        });
        let candidates = match &moved {
            Some(moved) if inline.is_empty() => vec![dir.join(moved)],
            Some(moved) => vec![base.join(moved)],
            None => vec![base.join(format!("{name}.rs")), base.join(name).join("mod.rs")],
        };
        // 링크된 폴더를 거쳐 찾았으면 진짜 파일의 경로로 바꾼다.
        let Some(path) = candidates.into_iter().find_map(|it| std::fs::canonicalize(it).ok().filter(|it| it.is_file())) else {
            return;
        };
        let Ok(inside) = path.strip_prefix(&self.t.root) else { return };
        let rel = inside.to_string_lossy().into_owned();
        if self.live.contains_key(&rel) || self.t.owners.contains_key(&rel) {
            return;
        }
        let Ok(text) = std::fs::read_to_string(&path) else { return };
        self.t.owners.insert(rel.clone(), Owner { why: "cfg", walked: 0, ..self.owner.clone() });
        let tree = SourceFile::parse(&text, Edition::CURRENT).tree();
        let mod_rs = moved.is_some() || path.file_name().is_some_and(|it| it == "mod.rs");
        let here = Here { rel, path, starts: line_starts(&text), mod_rs };
        let back = std::mem::replace(&mut self.here, here);
        self.walk(Src::Disk, tree.syntax(), true);
        self.here = back;
    }

    // 선언 하나. 바깥 None 은 선언으로 적을 수 없는 것이고 안쪽 None 은 저장소 밖이다.
    fn decl(&mut self, def: ModuleDef) -> Option<Option<Decl>> {
        let db = self.db;
        match def {
            ModuleDef::Function(it) => {
                let kind = match it.as_assoc_item(db).map(|it| it.container(db)) {
                    Some(AssocItemContainer::Trait(_)) => "TraitMethod",
                    Some(AssocItemContainer::Impl(_)) if it.has_self_param(db) => "Method",
                    Some(AssocItemContainer::Impl(_)) => "AssocFunc",
                    None => "Func",
                };
                let found = it.source_with_range(db)?;
                let (range, node) = found.value;
                match node {
                    Some(node) => self.named(InFile::new(found.file_id, node), kind, true, 0),
                    // 내장 derive 가 만든 메서드는 소스가 없다. 분석기는 그 derive 속성의 자리를 준다.
                    None => {
                        let range = InFile::new(found.file_id, range).original_node_file_range_rooted(db);
                        let id = range.file_id.file_id(db);
                        let Some(rel) = self.rel(id) else { return Some(None) };
                        let first = self.line(id, range.range.start());
                        let last = self.line(id, range.range.end() - TextSize::from(1));
                        Some(Some((rel, first, it.name(db).as_str().to_owned(), "Derive".to_owned(), false, first, last, 0)))
                    }
                }
            }
            ModuleDef::Adt(Adt::Struct(it)) => self.named(it.source(db)?, "Struct", true, 0),
            ModuleDef::Adt(Adt::Enum(it)) => self.named(it.source(db)?, "Enum", false, 0),
            ModuleDef::Adt(Adt::Union(it)) => self.named(it.source(db)?, "Union", false, 0),
            ModuleDef::EnumVariant(it) => self.named(it.source(db)?, "Variant", true, 0),
            ModuleDef::Const(it) => self.value(it.source(db)?, "Const"),
            ModuleDef::Static(it) => self.value(it.source(db)?, "Static"),
            ModuleDef::Trait(it) => self.named(it.source(db)?, "Trait", false, 0),
            ModuleDef::TypeAlias(it) => self.named(it.source(db)?, "TypeAlias", false, 0),
            ModuleDef::Macro(it) => {
                let found = it.source(db)?;
                match found.value {
                    Either::Left(node) => self.named(InFile::new(found.file_id, node), "Macro", false, 0),
                    Either::Right(node) => self.named(InFile::new(found.file_id, node), "Macro", false, 0),
                }
            }
            ModuleDef::Module(_) | ModuleDef::BuiltinType(_) => None,
        }
    }

    fn named<N: AstNode + HasName>(&mut self, found: InFile<N>, kind: &str, defines: bool, top: u8) -> Option<Option<Decl>> {
        let name = found.value.name()?;
        self.item(found.file_id, found.value.syntax(), name, kind, defines, top)
    }

    // const 와 static: 클로저를 바로 담았을 때만 정의고, 모듈 맨 바깥에 있으면 맨 바깥의 값이다.
    fn value<N: AstNode + HasName>(&mut self, found: InFile<N>, kind: &str) -> Option<Option<Decl>> {
        let node = found.value.syntax();
        let defines = matches!(node.children().find_map(ast::Expr::cast), Some(ast::Expr::ClosureExpr(_)));
        let top = node.parent().is_some_and(|up| {
            up.kind() == SyntaxKind::SOURCE_FILE
                || up.kind() == SyntaxKind::ITEM_LIST && up.parent().is_some_and(|it| it.kind() == SyntaxKind::MODULE)
        });
        self.named(found, kind, defines, top as u8)
    }

    fn local(&mut self, local: Local<'db>) -> Option<Option<Decl>> {
        let found = local.primary_source(self.db).source;
        let Either::Left(pattern) = found.value else { return None };
        let holds = |it: &ast::LetStmt| matches!(it.initializer(), Some(ast::Expr::ClosureExpr(_)));
        let closure = pattern.syntax().parent().and_then(ast::LetStmt::cast).filter(holds);
        let node = closure.as_ref().map_or(pattern.syntax(), |it| it.syntax());
        self.item(found.file_id, node, pattern.name()?, "Local", closure.is_some(), 0)
    }

    fn item(
        &mut self,
        file: HirFileId,
        node: &SyntaxNode,
        name: ast::Name,
        kind: &str,
        defines: bool,
        top: u8,
    ) -> Option<Option<Decl>> {
        let db = self.db;
        // 매크로 호출을 거슬러 올라간 끝이 저장소 밖 파일이면 저장소 밖 선언이다.
        if self.rel(file.original_file(db).file_id(db)).is_none() {
            return Some(None);
        }
        // 문서 주석은 이 분석기에서 주석 토큰이 아니라 속성과 나란한 노드(DOC_COMMENT)다.
        let skipped = |kind: SyntaxKind| {
            matches!(kind, SyntaxKind::ATTR | SyntaxKind::DOC_COMMENT | SyntaxKind::COMMENT | SyntaxKind::WHITESPACE)
        };
        let first = match node.children_with_tokens().find(|it| !skipped(it.kind()))? {
            NodeOrToken::Node(it) => it.first_token()?,
            NodeOrToken::Token(it) => it,
        };
        let last = node.last_token()?;
        let (id, low, high) = match (self.written(file, &first), self.written(file, &last)) {
            (Some((id, low)), Some((other, high))) if id == other => (id, low, high),
            _ => {
                let range = InFile::new(file, node.text_range()).original_node_file_range_with_macro_call_input(db);
                (range.file_id.file_id(db), range.range.start(), range.range.end() - TextSize::from(1))
            }
        };
        let Some(rel) = self.rel(id) else { return Some(None) };
        let token = name.syntax().first_token()?;
        let at = self.written(file, &token).filter(|(it, _)| *it == id).map(|(_, at)| at);
        let made = at.is_none_or(|at| self.in_macro(file, &token, id, at));
        let kind = if made { format!("{kind}(macro)") } else { kind.to_owned() };
        let line = self.line(id, at.unwrap_or(low));
        Some(Some((rel, line, plain(name.text()), kind, defines, self.line(id, low), self.line(id, high), top)))
    }
}

// 무늬를 감싼 노드가 그 무늬에 값을 대는 것이면 그 식: let 의 초기값, if let 과 match 가 보는 식, for 가 도는 식,
// 클로저의 매개변수면 그 클로저를 받은 메서드 호출의 받는 쪽. 바깥 None 은 더 올라가 보라는 뜻이다.
fn given(node: SyntaxNode) -> Option<Option<ast::Expr>> {
    let fed = |it: ast::Param| {
        let closure = it.syntax().parent()?.parent().and_then(ast::ClosureExpr::cast)?;
        closure.syntax().parent()?.parent().and_then(ast::MethodCallExpr::cast)?.receiver()
    };
    match_ast! {
        match node {
            ast::LetStmt(it) => Some(it.initializer()),
            ast::LetExpr(it) => Some(it.expr()),
            ast::MatchArm(it) => Some(it.syntax().parent().and_then(|it| it.parent()).and_then(ast::MatchExpr::cast).and_then(|it| it.expr())),
            ast::ForExpr(it) => Some(it.iterable()),
            ast::Param(it) => Some(fed(it)),
            _ => None,
        }
    }
}

fn target_kind(kind: TargetKind) -> &'static str {
    match kind {
        TargetKind::Bin => "bin",
        TargetKind::Lib { is_proc_macro: true } => "proc-macro",
        TargetKind::Lib { is_proc_macro: false } => "lib",
        TargetKind::Example => "example",
        TargetKind::Test => "test",
        TargetKind::Bench => "bench",
        TargetKind::BuildScript => "custom-build",
        TargetKind::Other => "other",
    }
}

// Cargo.toml 하나의 워크스페이스를 올려 저장소 안 크레이트의 파일을 걷는다.
fn workspace(t: &mut Truth, dir: &str, manifest: &Path, sysroot: &AbsPathBuf, config: &Config) -> Result<(), String> {
    let cargo_config = CargoConfig {
        target: config.target.clone(),
        features: if config.all_features { CargoFeatures::All } else { CargoFeatures::default() },
        sysroot: Some(RustLibSource::Path(sysroot.clone())),
        sysroot_src: Some(sysroot.join("lib/rustlib/src/rust/library")),
        cfg_overrides: CfgOverrides {
            global: cfg::CfgDiff::new(
                std::iter::once("debug_assertions")
                    .chain(config.flags.iter().map(String::as_str))
                    .map(|it| CfgAtom::Flag(Symbol::intern(it)))
                    .collect(),
                Vec::new(),
            ),
            selective: Default::default(),
        },
        set_test: config.test,
        ..CargoConfig::default()
    };
    // 빌드 스크립트를 돌리지 않고(load_out_dirs_from_check) 절차 매크로 서버를 띄우지 않는다.
    let load_config = LoadCargoConfig {
        load_out_dirs_from_check: false,
        with_proc_macro_server: ProcMacroServerChoice::None,
        prefill_caches: false,
        num_worker_threads: 1,
        proc_macro_processes: 1,
    };
    let manifest = ProjectManifest::from_manifest_file(AbsPathBuf::assert_utf8(manifest.to_path_buf()));
    let loaded = manifest.and_then(|it| ProjectWorkspace::load(it, &cargo_config, &|_| ()));
    let loaded = loaded.map_err(|it| it.root_cause().to_string())?;
    let ProjectWorkspaceKind::Cargo { cargo, error, .. } = &loaded.kind else {
        return Err("cargo 워크스페이스가 아니다".to_owned());
    };
    // 의존 크레이트를 받지 못했으면 분석기는 워크스페이스의 패키지만으로 올린다. 그 답은 풀지 못한 자리가 많으니 요약에 적는다.
    if let Some(error) = error {
        t.bare.insert(dir.to_owned(), format!("{error:#}").lines().next().unwrap_or_default().to_owned());
    }
    if loaded.sysroot.is_rust_lib_src_empty() {
        return Err(format!("표준 라이브러리 소스를 올리지 못했다: {sysroot}"));
    }
    // cargo metadata 로 올리지 못하면 분석기는 폴더 구조만 보고 올린다. 그때는 표준 라이브러리의 의존 관계가 어림이다.
    t.std = match loaded.sysroot.metadata_error() {
        Some(error) => format!("폴더 구조로 올림({})", error.lines().next().unwrap_or_default()),
        None => format!("패키지 {}개", loaded.sysroot.num_packages()),
    };
    let mut targets = HashMap::new();
    for package in cargo.packages() {
        if let Some(dir) = cargo[package].manifest.parent().strip_prefix(&t.root) {
            t.covered.insert(if dir.as_str().is_empty() { ".".to_owned() } else { dir.as_str().to_owned() });
        }
        for &target in &cargo[package].targets {
            targets.insert(cargo[target].root.clone(), (cargo[target].name.clone(), target_kind(cargo[target].kind)));
        }
    }
    let (db, vfs, _) = load_workspace(loaded, &Default::default(), &load_config).map_err(|it| format!("{it:#}"))?;
    hir::attach_db(&db, || analyse(t, &db, &vfs, &targets));
    t.workspaces += (t.round == 0) as usize;
    Ok(())
}

fn analyse(t: &mut Truth, db: &RootDatabase, vfs: &Vfs, targets: &HashMap<AbsPathBuf, (String, &'static str)>) {
    let mut live = BTreeMap::new();
    for krate in Crate::all(db) {
        if !krate.origin(db).is_local() || t.rel(vfs, krate.root_file(db)).is_none() {
            continue;
        }
        t.crates += (t.round == 0) as usize;
        for module in krate.modules(db) {
            let Some(file) = module.as_source_file_id(db).map(|it| it.file_id(db)) else { continue };
            if let Some(rel) = t.rel(vfs, file) {
                live.entry(rel).or_insert(file);
            }
        }
    }
    for (rel_path, &file) in &live {
        // 한 설정 안에서는 파일을 한 번만 걷는다. 먼저 올린 워크스페이스가 걷는다.
        if !t.seen.insert(rel_path.clone()) {
            continue;
        }
        // 파일마다 새로 만든다. 펼친 나무들을 붙들고 있어서 오래 두면 메모리가 는다.
        let sema = Semantics::new(db);
        let Some(module) = sema.file_to_module_def(file) else { continue };
        let krate = module.krate(db);
        let root = krate.root_file(db);
        let (name, kind) = match vfs.file_path(root).as_path().and_then(|it| targets.get(it)) {
            Some((name, kind)) => (name.clone(), *kind),
            None => (krate.display_name(db).map(|it| it.to_string()).unwrap_or_default(), "other"),
        };
        let edition_file = sema.attach_first_edition(file);
        let tree = sema.parse(edition_file);
        let calls = |it: &SyntaxNode| matches!(it.kind(), SyntaxKind::CALL_EXPR | SyntaxKind::METHOD_CALL_EXPR);
        let exprs = tree.syntax().descendants().filter(calls).count();
        let owner = Owner { name, kind, root: t.rel(vfs, root).unwrap_or_default(), why: "", walked: 1 };
        let path = PathBuf::from(t.root.as_str()).join(rel_path);
        let mod_rs = module.is_crate_root(db) || module.is_mod_rs(db);
        let here = Here { rel: rel_path.clone(), path, starts: Vec::new(), mod_rs };
        let cfg = krate.cfg(db);
        let seat = owner.clone();
        let starts = HashMap::new();
        let mut walk = Walk { t: &mut *t, db, vfs, sema, live: &live, cfg, owner: seat, here, pred: 0, guess: None, starts };
        // 파일 맨 위의 #![cfg(..)] 가 거짓이면 파일 전체가 꺼진 것이다.
        let off = walk.cfg_off(tree.syntax());
        if let Some(pred) = &off {
            walk.blame(pred.clone());
        }
        walk.walk(Src::Db(edition_file.into()), tree.syntax(), off.is_some());
        // 한 설정에서라도 켜진 채로 읽었으면 읽은 파일이다.
        match t.owners.get_mut(rel_path) {
            Some(old) if old.why.is_empty() => old.walked += off.is_none() as u32,
            _ if off.is_none() => {
                t.exprs += exprs;
                t.owners.insert(rel_path.clone(), owner);
            }
            Some(_) => {}
            None => {
                t.owners.insert(rel_path.clone(), Owner { why: "cfg", walked: 0, ..owner });
            }
        }
    }
}

// 저장소의 .rs 파일과 Cargo.toml 을 찾는다. 점으로 시작하는 폴더에는 들어가지 않는다.
// 링크는 따라가지 않고 어디를 가리키는지만 적어 둔다. 링크 너머의 파일은 진짜 자리에서 한 번만 센다.
fn list(dir: &Path, root: &Path, t: &mut Truth, manifests: &mut Vec<String>) -> std::io::Result<()> {
    let mut entries = std::fs::read_dir(dir)?.collect::<Result<Vec<_>, _>>()?;
    entries.sort_by_key(|it| it.file_name());
    for entry in entries {
        let (path, name) = (entry.path(), entry.file_name().to_string_lossy().into_owned());
        let rel = path.strip_prefix(root).unwrap().to_string_lossy().into_owned();
        let kind = entry.file_type()?;
        if kind.is_symlink() {
            let real = std::fs::canonicalize(&path).ok();
            t.symlinks.push((rel, real.and_then(|it| Some(it.strip_prefix(root).ok()?.to_string_lossy().into_owned()))));
        } else if kind.is_dir() {
            if !name.starts_with('.') {
                list(&path, root, t, manifests)?;
            }
        } else if name == "Cargo.toml" {
            manifests.push(rel);
        } else if name.ends_with(".rs") {
            t.disk.push(rel);
        }
    }
    Ok(())
}

fn folder(file: &str) -> &str {
    file.rsplit_once('/').map_or(".", |(dir, _)| dir)
}

fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap()
}

fn run(repo: &str, prefix: &str, sysroot: &str, configs: &str) -> Result<(), String> {
    let io = |it: std::io::Error| it.to_string();
    let root = std::fs::canonicalize(repo).map_err(io)?;
    let sysroot = AbsPathBuf::assert_utf8(std::fs::canonicalize(sysroot).map_err(io)?);
    let configs: Vec<Config> = configs
        .split_whitespace()
        .map(|name| {
            let has = |word| name.split(',').any(|it| it == word);
            let flags = name.split(',').filter_map(|it| it.strip_prefix("cfg=")).map(str::to_owned).collect();
            let target = name.split(',').find(|it| !matches!(*it, "test" | "all-features") && !it.starts_with("cfg="));
            let (name, target) = (name.to_owned(), target.map(str::to_owned));
            Config { name, target, test: has("test"), all_features: has("all-features"), flags }
        })
        .collect();
    let mut t = Truth {
        root: AbsPathBuf::assert_utf8(root.clone()),
        symlinks: Vec::new(),
        round: 0,
        seen: HashSet::new(),
        preds: Vec::new(),
        off: BTreeMap::new(),
        expanded: HashSet::new(),
        manifests: BTreeSet::new(),
        disk: Vec::new(),
        failed: BTreeMap::new(),
        bare: BTreeMap::new(),
        covered: HashSet::new(),
        sites: BTreeMap::new(),
        links: BTreeMap::new(),
        owners: BTreeMap::new(),
        out_dir: HashSet::new(),
        exprs: 0,
        workspaces: 0,
        crates: 0,
        std: String::new(),
    };
    let mut manifests = Vec::new();
    list(&root, &root, &mut t, &mut manifests).map_err(io)?;
    t.disk.sort();
    // 얕은 폴더의 Cargo.toml 부터 올린다. 워크스페이스의 루트가 구성원보다 먼저 온다.
    manifests.sort_by_key(|it| (it.matches('/').count(), it.clone()));
    t.manifests = manifests.iter().map(|it| folder(it).to_owned()).collect();
    // 설정마다 같은 워크스페이스들을 다시 올려 답을 합친다. 올릴 Cargo.toml 은 첫 설정에서 정한다.
    let mut roots = Vec::new();
    let mut progress = Vec::new();
    for (round, config) in configs.iter().enumerate() {
        t.round = round;
        t.seen.clear();
        for manifest in &manifests {
            if if round == 0 { t.covered.contains(folder(manifest)) } else { !roots.contains(&manifest) } {
                continue;
            }
            if round == 0 {
                roots.push(manifest);
            }
            if let Err(error) = workspace(&mut t, folder(manifest), &root.join(manifest), &sysroot, config) {
                let first = error.lines().next().unwrap_or_default();
                t.failed.entry(folder(manifest).to_owned()).or_insert(format!("{}: {first}", config.name));
            }
        }
        progress.push(t.sites.values().filter(|it| it.resolved).count());
    }

    // 까닭이 남지 않은 자리 가운데 OUT_DIR 의 파일을 include! 하지 못한 크레이트의 것은 빌드 스크립트 탓으로 적는다.
    let built = |owners: &BTreeMap<String, Owner>, file: &str, cause: &mut Option<Cause>| {
        if *cause == Some(Cause::Other) && owners.get(file).is_some_and(|it| t.out_dir.contains(&it.root)) {
            *cause = Some(Cause::BuildScript);
        }
    };
    let (mut sites, mut inside, mut outside, mut unresolved) = (0, 0, 0, BTreeMap::<&str, usize>::new());
    let mut preds = vec![0usize; t.preds.len()];
    let mut rows = String::new();
    for ((file, line, name, x), site) in &mut t.sites {
        // 토큰으로 어림한 자리는 그 매크로를 다른 설정에서 펼쳤으면 버린다. 펼친 결과에 없던 자리다(계약 4).
        if site.guess.is_some_and(|at| t.expanded.contains(&(file.clone(), at))) {
            continue;
        }
        sites += 1;
        built(&t.owners, file, &mut site.cause);
        let (f, n, r, o) = (quote(file), quote(name), site.resolved, site.outside);
        write!(rows, r#"{{"f":{f},"l":{line},"n":{n},"x":{x},"j":0,"r":{r},"o":{o},"d":["#).unwrap();
        for (i, (file, at, name, kind, defines, first, last, top)) in site.decls.iter().enumerate() {
            let (comma, file, name, kind) = (if i > 0 { "," } else { "" }, quote(file), quote(name), quote(kind));
            write!(rows, "{comma}[{file},{name},{at},{kind},{defines},{first},{last},{top}]").unwrap();
        }
        rows.push(']');
        if site.in_macro {
            rows.push_str(r#","m":1"#);
        }
        match site.cause.filter(|_| !site.resolved) {
            Some(cause) => {
                write!(rows, r#","u":"{}""#, cause.name()).unwrap();
                *unresolved.entry(cause.name()).or_default() += 1;
                if let Some(pred) = site.pred.filter(|_| cause == Cause::Cfg) {
                    preds[pred as usize] += 1;
                }
            }
            None if site.decls.is_empty() => outside += 1,
            None => inside += 1,
        }
        rows.push_str("}\n");
    }
    std::fs::write(format!("{prefix}.truth.jsonl"), rows).map_err(io)?;

    // 파일이 속한 패키지 폴더: 가장 가까운 Cargo.toml 의 폴더.
    let project = |file: &str| {
        let mut dir = folder(file);
        loop {
            if t.manifests.contains(dir) {
                return Some(dir.to_owned());
            }
            if dir == "." {
                return None;
            }
            dir = folder(dir);
        }
    };
    let null = |it: Option<String>| it.map_or("null".to_owned(), |it| quote(&it));
    let (mut linked, mut unlinked) = (0, 0);
    let mut rows = String::new();
    for ((file, spec), link) in &mut t.links {
        built(&t.owners, file, &mut link.cause);
        let head = format!(r#"{{"project":{},"file":{},"spec":{}"#, null(project(file)), quote(file), quote(spec));
        let tail = match link.cause.filter(|_| !link.resolved) {
            Some(cause) => format!(r#","r":false,"u":"{}"}}"#, cause.name()),
            None => r#","r":true}"#.to_owned(),
        };
        let tail = if link.in_macro { tail.replacen(r#","r""#, r#","m":1,"r""#, 1) } else { tail };
        linked += !link.targets.is_empty() as usize;
        unlinked += !link.resolved as usize;
        if link.targets.is_empty() {
            writeln!(rows, r#"{head},"target":null{tail}"#).unwrap();
        }
        for target in &link.targets {
            writeln!(rows, r#"{head},"target":{}{tail}"#, quote(target)).unwrap();
        }
    }
    std::fs::write(format!("{prefix}.imports.jsonl"), rows).map_err(io)?;

    // 파일마다, 그 파일을 켜진 채로 읽은 모든 설정에서 꺼져 있던 항목의 수.
    let mut dead = HashMap::<&str, u32>::new();
    for ((file, _), times) in &t.off {
        if t.owners.get(file).is_some_and(|it| it.walked > 0 && *times >= it.walked) {
            *dead.entry(file).or_default() += 1;
        }
    }
    let mut skipped = BTreeMap::<&str, usize>::new();
    let mut read = 0;
    let mut rows = String::new();
    for file in &t.disk {
        let project = project(file);
        let owner = t.owners.get(file);
        let why = match (owner, &project) {
            (Some(owner), _) => owner.why,
            (None, None) => "no package",
            (None, Some(dir)) if t.failed.contains_key(dir) => "workspace error",
            (None, Some(_)) => "not in module tree",
        };
        if why.is_empty() {
            read += 1;
        } else {
            *skipped.entry(why).or_default() += 1;
        }
        let (krate, kind) = (null(owner.map(|it| it.name.clone())), null(owner.map(|it| it.kind.to_owned())));
        let off = dead.get(file.as_str()).copied().unwrap_or(0);
        let (project, file, why) = (null(project), quote(file), quote(why));
        writeln!(rows, r#"{{"project":{project},"file":{file},"crate":{krate},"target":{kind},"off":{off},"why":{why}}}"#)
            .unwrap();
    }
    std::fs::write(format!("{prefix}.files.jsonl"), rows).map_err(io)?;
    // 읽은 파일은 모두 디스크의 파일 목록에 있어야 한다. 없으면 파일을 찾는 규칙이 분석기와 어긋난 것이다.
    if let Some(file) = t.owners.keys().find(|it| t.disk.binary_search(it).is_err()) {
        return Err(format!("읽은 파일이 디스크의 파일 목록에 없다: {file}"));
    }

    // 이 프로세스가 가장 많이 쓴 메모리. macOS 는 바이트로, 리눅스는 KB 로 준다. cargo 가 쓴 것은 들지 않는다.
    let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let peak = usage.ru_maxrss / if cfg!(target_os = "macos") { 1024 * 1024 } else { 1024 };
    let name = Path::new(prefix).file_name().map(|it| it.to_string_lossy().into_owned()).unwrap_or_default();
    // 분석기의 판은 이 도구를 지은 Cargo.lock 에서 읽는다.
    let pinned = include_str!("Cargo.lock").split("name = \"ra_ap_hir\"\nversion = \"").nth(1);
    let analyzer = pinned.and_then(|it| it.split('"').next()).unwrap_or("?");
    eprintln!(
        "{name}: 워크스페이스 {}개, 크레이트 {}개, 디스크의 파일 {}개, 읽은 파일 {read}개, 호출 식 {}개, 호출하는 곳 {}개(저장소 안 {inside}, 저장소 밖 {outside}, 풀지 못함 {}), 가져오기 {}건(저장소 안 {linked}, 풀지 못함 {unlinked}) (ra_ap {}, 설정 {}, debug_assertions 켬, 표준 라이브러리 {}, 메모리 최고 {peak}MB)",
        t.workspaces,
        t.crates,
        t.disk.len(),
        t.exprs,
        sites,
        unresolved.values().sum::<usize>(),
        t.links.len(),
        analyzer,
        configs.iter().map(|it| it.name.as_str()).collect::<Vec<_>>().join(" "),
        t.std,
    );
    // 설정을 여럿 분석했으면 설정을 하나씩 더할 때마다 풀린 자리가 얼마나 늘었는지 적는다.
    for (config, resolved) in configs.iter().zip(&progress).filter(|_| configs.len() > 1) {
        eprintln!("  설정 {} 까지: 풀린 자리 {resolved}개", config.name);
    }
    for (cause, count) in &unresolved {
        eprintln!("  풀지 못한 자리 {cause}: {count}개");
    }
    // cfg 로 꺼진 자리를 가장 많이 끈 조건 다섯. 어느 설정을 더 분석하면 되는지 알려 준다.
    let mut worst: Vec<_> = preds.iter().zip(&t.preds).filter(|(count, _)| **count > 0).collect();
    worst.sort_by(|a, b| b.0.cmp(a.0).then(a.1.cmp(b.1)));
    for (count, pred) in worst.iter().take(5) {
        eprintln!("    cfg({pred}): {count}개");
    }
    for (why, count) in &skipped {
        eprintln!("  읽지 않은 파일 {why}: {count}개");
    }
    for (dir, error) in &t.failed {
        eprintln!("  워크스페이스 {dir} 를 올리지 못함: {error}");
    }
    for (dir, error) in &t.bare {
        eprintln!("  워크스페이스 {dir} 를 의존 크레이트 없이 올림: {error}");
    }
    Ok(())
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 5 {
        eprintln!("사용: truth-rust <저장소 폴더> <결과 앞머리> <sysroot 폴더> <설정들>");
        std::process::exit(2);
    }
    // 분석기는 깊게 되부른다. 넉넉한 스택에서 돌린다.
    let work = std::thread::Builder::new().stack_size(1 << 30).spawn(move || run(&args[1], &args[2], &args[3], &args[4]));
    if let Err(error) = work.unwrap().join().unwrap() {
        eprintln!("{error}");
        std::process::exit(1);
    }
}
