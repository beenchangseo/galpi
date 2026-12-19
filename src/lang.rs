//! 언어마다 다른 것을 표 하나에 둔다.
//!
//! 경로가 어느 언어인지는 `of` 하나가 정한다. 언어를 더하면 `LANGS` 에 줄 하나가 는다. 칸을 빠뜨린 줄은 컴파일되지 않는다.
//! Rust 코드로 남는 일(가져오기와 내보내기 읽기, import 문자열 풀기)은 enum 으로 가리킨다. enum 마다 가르는 곳은 하나다.
use tree_sitter::Language;
use tree_sitter_javascript as js;
use tree_sitter_typescript as ts;

/// 언어 하나.
pub struct Lang {
    /// 문법과 규칙. 확장자가 그 가운데 하나를 고른다.
    pub grammars: &'static [Grammar],
    /// 확장자가 맞아도 색인하지 않는 파일 이름의 끝. 선언 파일이다.
    pub skip_suffixes: &'static [&'static str],
    /// 걷지 않는 폴더의 이름. 설치된 패키지가 든 곳이다. 그 안이 바뀌면 모든 import 를 다시 풀고, 그 안으로 풀린 import 는 잇지 않는다.
    pub skip_dirs: &'static [&'static str],
    /// 바뀌면 모든 import 를 다시 푸는 설정 파일의 이름. `*` 는 아무 글자다.
    pub config: &'static [&'static str],
    /// 프로젝트의 뿌리를 알리는 파일의 이름. 설정 파일이기도 하다. 폴더를 걸으며 모아 import 를 푸는 부품에 준다.
    pub markers: &'static [&'static str],
    pub imports: Imports,
    pub resolver: Resolver,
    pub hidden: Hidden,
    /// 폴더를 패키지로 만드는 파일의 이름. 앞의 것만 색인하고, 뒤의 것(스텁)은 import 를 풀 때만 본다.
    /// 패키지 파일에 없는 이름은 같은 폴더의 하위 모듈로 본다. 패키지 파일이 없는 언어는 비운다.
    pub package_init: &'static [&'static str],
    /// 엔진이 import 를 풀며 찾는 모듈 파일 이름의 끝. 앞의 것만 색인하고, 뒤의 것(스텁)은 풀 때만 본다.
    /// 이런 파일이 없어지면 가리키는 import 가 없어도 모든 import 를 다시 푼다. 다른 부품이 푸는 언어는 비운다.
    pub module_suffixes: &'static [&'static str],
    /// 반환 타입 자리에 적으면 그 메서드를 가진 클래스를 뜻하는 낱말.
    pub receiver_type: &'static str,
    /// Methods a type has without writing them: (kind of type that has it, name, argument count). Kind "" means every type.
    /// Languages that look up bare method calls in the enclosing types (Java) count these as candidates; a call one of them fits is not linked to a repository definition.
    pub implicit: &'static [(&'static str, &'static str, i64)],
    /// 색인이 읽는 빌드 하나. 그 빌드가 엮지 않는 파일의 이름은 다른 파일에 보이지 않고, 그 파일의 호출은 다른 파일의 정의로 잇지 않는다. 빌드마다 엮는 파일이 갈리지 않는 언어는 None 이다.
    pub build: Option<Build>,
}

/// 빌드 하나를 정하는 값. 파일이 그 빌드에 드는지는 `excludes` 가 가린다. 빌드 줄과 파일 이름을 읽는 법은 Go 의 것이다.
pub struct Build {
    /// 질의에서 보여 주는 분석 조건이다.
    pub label: &'static str,
    /// 이 빌드에서 참인 태그.
    pub tags: &'static [&'static str],
    /// 뒤에 수가 붙으면 참인 태그의 앞머리. 언어의 판마다 하나씩 생기는 태그다(`go1.18`).
    pub releases: &'static str,
    /// 파일 이름의 끝에 적으면 태그로 읽는 낱말. 운영체제와 아키텍처다(`x_windows`, `x_arm64`, `x_linux_arm64`).
    pub systems: &'static [&'static str],
    pub machines: &'static [&'static str],
    /// 이 빌드에 없는 패키지의 import 경로. 가져온 파일은 빌드에서 빠진다.
    pub absent: &'static [&'static str],
}

impl Build {
    /// 이 빌드가 엮지 않는 파일인가. 파일 이름의 끝, `package` 문 앞의 빌드 줄, 가져온 경로 가운데 하나라도 이 빌드와 어긋나면 그렇다.
    /// Go 도구(go/build)가 파일을 고르는 차례를 따른다.
    pub fn excludes<'a>(&self, name: &str, source: &str, mut imports: impl Iterator<Item = &'a str>) -> bool {
        !self.named(name) || !self.lined(source) || imports.any(|path| self.absent.contains(&path))
    }

    fn holds(&self, tag: &str) -> bool {
        let release = |number: &str| !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit());
        self.tags.contains(&tag) || tag.strip_prefix(self.releases).is_some_and(release)
    }

    /// 파일 이름이 이 빌드에 맞는가. `_` 나 `.` 으로 시작하는 이름은 Go 도구가 패키지의 파일로 치지 않는다.
    /// 그 밖에는 첫 점 앞에서 끝의 `_test` 를 떼고 마지막 낱말 하나(운영체제나 아키텍처)나 둘(운영체제_아키텍처)을 태그로 읽는다.
    /// 밑줄이 없는 이름(`linux`)은 묶이지 않는다.
    fn named(&self, name: &str) -> bool {
        if name.starts_with(['_', '.']) {
            return false;
        }
        let stem = name.split('.').next().unwrap_or(name);
        let Some((_, rest)) = stem.split_once('_') else { return true };
        let mut words: Vec<&str> = rest.split('_').collect();
        if words.last() == Some(&"test") {
            words.pop();
        }
        match words[..] {
            [.., system, machine] if self.systems.contains(&system) && self.machines.contains(&machine) => self.holds(system) && self.holds(machine),
            [.., last] if self.systems.contains(&last) || self.machines.contains(&last) => self.holds(last),
            _ => true,
        }
    }

    /// `package` 문 앞의 빌드 줄이 이 빌드에서 참인가. 빌드 줄이 없으면 참이다.
    /// - 식을 적은 줄(`//go:build linux && !cgo`)이 있으면 그 줄만 본다. 블록 주석 안의 것은 줄이 아니다. 읽지 못한 식이나 둘째 줄이 있으면 Go 도구가 그 파일을 오류로 거절하므로 거짓이다.
    /// - 없으면 옛 줄(`// +build linux,!cgo`)을 본다. 맨 앞의 `//` 주석 묶음 안에 있고 그 뒤에 빈 줄이 있어야 줄이다. 줄마다 참이어야 한다.
    fn lined(&self, source: &str) -> bool {
        let mut written: Option<bool> = None;
        // 옛 줄은 빈 줄을 만나야 센다. `pending` 은 마지막 빈 줄 뒤에 읽은 옛 줄이다.
        let (mut old, mut pending) = (true, true);
        let (mut block, mut ended) = (false, false);
        'lines: for line in source.lines() {
            let mut line = line.trim();
            if line.is_empty() && !ended {
                (old, pending) = (old && pending, true);
                continue;
            }
            ended |= !line.starts_with("//");
            if !block {
                if let Some(expression) = line.strip_prefix("//go:build").filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace)) {
                    written = Some(written.is_none() && self.expression(expression) == Some(true));
                } else if let Some(options) = plus_build(line).filter(|_| !ended) {
                    pending &= self.options(options);
                }
            }
            // 주석이 아닌 글자가 나오면 거기서 끝난다. package 문이다.
            while !line.is_empty() {
                if block {
                    let Some(end) = line.find("*/") else { continue 'lines };
                    (block, line) = (false, line[end + 2..].trim());
                } else if line.starts_with("//") {
                    continue 'lines;
                } else if let Some(rest) = line.strip_prefix("/*") {
                    (block, line) = (true, rest.trim());
                } else {
                    break 'lines;
                }
            }
        }
        written.unwrap_or(old)
    }

    /// 식(`a && (b || !c)`)을 이 빌드에서 셈한다. 읽지 못한 식이면 None 이다.
    fn expression(&self, text: &str) -> Option<bool> {
        let mut tokens: Vec<&str> = Vec::new();
        let mut rest = text.trim_start_matches([' ', '\t']);
        while !rest.is_empty() {
            let word = rest.find(|letter: char| !(letter.is_alphanumeric() || letter == '_' || letter == '.')).unwrap_or(rest.len());
            let len = match word {
                0 if rest.starts_with("&&") || rest.starts_with("||") => 2,
                0 if rest.starts_with(['(', ')', '!']) => 1,
                0 => return None,
                word => word,
            };
            tokens.push(&rest[..len]);
            rest = rest[len..].trim_start_matches([' ', '\t']);
        }
        let mut tokens = tokens.into_iter().peekable();
        let value = self.any(&mut tokens)?;
        tokens.next().is_none().then_some(value)
    }

    fn any(&self, tokens: &mut Tokens<'_>) -> Option<bool> {
        let mut value = self.all(tokens)?;
        while tokens.next_if_eq(&"||").is_some() {
            value |= self.all(tokens)?;
        }
        Some(value)
    }

    fn all(&self, tokens: &mut Tokens<'_>) -> Option<bool> {
        let mut value = self.term(tokens)?;
        while tokens.next_if_eq(&"&&").is_some() {
            value &= self.term(tokens)?;
        }
        Some(value)
    }

    /// 태그 하나나 괄호로 싼 식. 앞에 `!` 를 하나 붙일 수 있다. 둘은 못 붙인다.
    fn term(&self, tokens: &mut Tokens<'_>) -> Option<bool> {
        let negated = tokens.next_if_eq(&"!").is_some();
        let value = match tokens.next()? {
            "(" => self.any(tokens).filter(|_| tokens.next() == Some(")"))?,
            ")" | "!" | "&&" | "||" => return None,
            tag => self.holds(tag),
        };
        Some(value != negated)
    }

    /// 옛 줄 하나를 이 빌드에서 셈한다. 빈칸으로 나눈 것 가운데 하나가 참이면 참이고, 그 하나는 쉼표로 나눈 것이 모두 참이어야 참이다.
    fn options(&self, text: &str) -> bool {
        let term = |term: &str| match term.strip_prefix('!') {
            Some(tag) => !tag.is_empty() && !tag.starts_with('!') && !self.holds(tag),
            None => self.holds(term),
        };
        text.split_whitespace().any(|option| option.split(',').all(term))
    }
}

type Tokens<'a> = std::iter::Peekable<std::vec::IntoIter<&'a str>>;

/// 옛 빌드 줄(`// +build linux`)이면 `+build` 뒤의 글자.
fn plus_build(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("//")?.trim().strip_prefix("+build")?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(rest)
}

/// 문법 하나와 그 문법으로 읽는 규칙.
pub struct Grammar {
    pub extensions: &'static [&'static str],
    pub language: fn() -> Language,
    /// 적은 차례대로 이어 붙여 엮는다.
    pub rules: &'static [Rule],
}

/// 규칙 하나의 (이름, 내용). 이름은 규칙이 틀렸을 때 알리는 데 쓴다.
pub type Rule = (&'static str, &'static str);

/// 가져오기와 내보내기를 읽는 길. `extract::Extractor::extract` 가 가른다.
pub enum Imports {
    /// oxc_parser 가 주는 모듈 기록.
    ModuleRecord,
    /// 규칙 파일이 `import.*` 역할로 읽은 import 문. 파일 맨 바깥에 묶인 이름은 모두 내보내는 이름이다.
    Captures,
    /// 규칙 파일이 `import.*` 역할로 읽은 import 문. import 하나가 패키지 하나를 통째로 가져온다.
    /// 파일이 속한 패키지의 이름(`package` 역할)을 내보내는 이름 한 줄로 적고, 파일 맨 바깥에 묶인 이름은 모두 내보내는 이름이다.
    Packages,
    /// 규칙 파일이 `import.*` 역할로 읽은 import 문. import 하나가 타입 하나나 패키지 하나를 가져온다(Java).
    /// 파일이 속한 패키지의 이름(`package` 역할)을 내보내는 이름 한 줄로 적고, 파일 맨 바깥에 묶인 이름(맨 바깥 타입)은 모두 내보내는 이름이다.
    Types,
}

/// import 문자열을 푸는 부품. `index::Work::resolve` 가 가른다.
pub enum Resolver {
    /// oxc_resolver. 설정 파일과 설치된 패키지를 스스로 읽는다.
    Oxc,
    /// 엔진이 프로젝트의 뿌리에서 직접 찾는다(design.md 3절).
    Python,
    /// 엔진이 모듈 파일(go.mod, go.work)로 저장소 안의 폴더를 찾는다. 파일이 아니라 폴더를 가리킨다.
    Go,
    /// 엔진이 저장소의 파일들이 적은 `package` 문과 맨 바깥 타입으로 찾는다(`index::JavaTypes`). 타입은 그 타입을 적은 파일, 패키지는 그 이름을 가리킨다.
    Java,
}

/// 통째로 다시 내보낼 때 넘어가지 않는 이름.
pub enum Hidden {
    Named(&'static str),
    Prefixed(&'static str),
}

impl Hidden {
    pub fn hides(&self, name: &str) -> bool {
        match self {
            Hidden::Named(hidden) => name == *hidden,
            Hidden::Prefixed(start) => name.starts_with(start),
        }
    }
}

macro_rules! rule {
    ($file:literal) => {
        (concat!("rules/", $file), include_str!(concat!("../rules/", $file)))
    };
}

// 문법 라이브러리가 싣고 있는 규칙.
const JS_LOCALS: Rule = ("tree-sitter-javascript/queries/locals.scm", js::LOCALS_QUERY);
const JS_TAGS: Rule = ("tree-sitter-javascript/queries/tags.scm", js::TAGS_QUERY);
const TS_LOCALS: Rule = ("tree-sitter-typescript/queries/locals.scm", ts::LOCALS_QUERY);
const TS_TAGS: Rule = ("tree-sitter-typescript/queries/tags.scm", ts::TAGS_QUERY);
const SHARED: Rule = rule!("javascript.scm");
const JAVASCRIPT: Rule = rule!("javascript-only.scm");
const TYPESCRIPT: Rule = rule!("typescript.scm");
const JSX: Rule = rule!("jsx.scm");
const PYTHON: Rule = rule!("python.scm");
const GO: Rule = rule!("go.scm");
const JAVA: Rule = rule!("java.scm");

pub static LANGS: &[Lang] = &[
    // JavaScript 와 TypeScript. 서로 가져오고 같은 설정으로 풀리므로 한 언어다. 문법만 확장자마다 다르다.
    Lang {
        grammars: &[
            Grammar { extensions: &["ts", "mts", "cts"], language: || ts::LANGUAGE_TYPESCRIPT.into(), rules: &[JS_LOCALS, TS_LOCALS, JS_TAGS, TS_TAGS, SHARED, TYPESCRIPT] },
            Grammar { extensions: &["tsx"], language: || ts::LANGUAGE_TSX.into(), rules: &[JS_LOCALS, TS_LOCALS, JS_TAGS, TS_TAGS, SHARED, TYPESCRIPT, JSX] },
            Grammar { extensions: &["js", "jsx", "mjs", "cjs"], language: || js::LANGUAGE.into(), rules: &[JS_LOCALS, JS_TAGS, SHARED, JAVASCRIPT, JSX] },
        ],
        skip_suffixes: &[".d.ts", ".d.mts", ".d.cts"],
        skip_dirs: &["node_modules"],
        config: &["package.json", "package-lock.json", "pnpm-lock.yaml", "yarn.lock", "bun.lock", "tsconfig*.json", "jsconfig*.json"],
        markers: &[],
        imports: Imports::ModuleRecord,
        resolver: Resolver::Oxc,
        hidden: Hidden::Named("default"),
        package_init: &[],
        module_suffixes: &[],
        receiver_type: "this",
        implicit: &[],
        build: None,
    },
    // Python.
    Lang {
        grammars: &[Grammar { extensions: &["py"], language: || tree_sitter_python::LANGUAGE.into(), rules: &[PYTHON] }],
        skip_suffixes: &[],
        skip_dirs: &[],
        config: &[],
        markers: &["pyproject.toml", "setup.py", "setup.cfg"],
        imports: Imports::Captures,
        resolver: Resolver::Python,
        hidden: Hidden::Prefixed("_"),
        package_init: &["__init__.py", "__init__.pyi"],
        module_suffixes: &[".py", ".pyi"],
        // Python 의 Self 는 규칙 파일이 읽는다. 이 낱말은 표를 만들기 전에 모든 언어에 쓰던 값 그대로다.
        receiver_type: "this",
        implicit: &[],
        build: None,
    },
    // Go. 정의, 호출하는 곳, import 문을 읽고 import 를 저장소 안의 폴더로 푼다. 이름은 파일 안에서만 묶는다. 다른 파일로는 패키지 맨 바깥의 이름으로만 잇는다(`index.rs` 의 `scope`). 메서드 호출은 리시버, 매개변수, 함수 안에서 선언한 변수에 적힌 타입과 호출이 돌려준 첫 값의 타입으로 잇는다(`query.rs` 의 SIBLING).
    Lang {
        // 문법 라이브러리가 싣고 있는 규칙(tags.scm)은 쓰지 않는다. 호출하는 곳을 세는 계약(measure/truth-go/main.go)과 다르게 센다.
        grammars: &[Grammar { extensions: &["go"], language: || tree_sitter_go::LANGUAGE.into(), rules: &[GO] }],
        skip_suffixes: &[],
        // vendor 는 넣지 않는다. 걷지 않는 폴더는 모든 언어에 걸려서 다른 언어의 vendor 폴더까지 색인에서 빠진다.
        skip_dirs: &[],
        // 모듈 파일과 워크스페이스 파일이다. import 를 푸는 부품(`index::GoModules`)이 읽는다. markers 에 적으면 Python 의 뿌리를 모으는 길로 들어간다.
        config: &["go.mod", "go.work"],
        markers: &[],
        imports: Imports::Packages,
        resolver: Resolver::Go,
        // 맞을 수 없는 값이다. Go 에는 통째로 다시 내보내는 문이 없고, 가져오는 이름이 빈 글자일 수 없다. 빈 글자는 패키지 줄의 이름이다.
        hidden: Hidden::Named(""),
        package_init: &[],
        module_suffixes: &[],
        // 맞을 수 없는 값이다. Go 에는 그런 낱말이 없고, 적힌 타입 이름은 빈 글자가 아니다.
        receiver_type: "",
        implicit: &[],
        // ponytail: 빌드는 linux/amd64 에 cgo 를 끈 것 하나다. 어느 저장소든 어느 사용자든 같다. 다른 운영체제의 파일이 정의한 이름으로도, 그 파일에서 다른 파일로도 잇지 않는다.
        //   저장소마다 빌드를 달리 읽어야 하면 이 값을 색인을 열 때 받는다. 그때는 색인이 호스트마다 달라진다.
        build: Some(Build {
            label: "Go linux/amd64 (CGO_ENABLED=0)",
            // 운영체제, 아키텍처, 운영체제 묶음, 컴파일러다. cgo 와 저장소가 지어 쓰는 태그는 거짓이다.
            tags: &["linux", "amd64", "unix", "gc"],
            // ponytail: 아직 나오지 않은 판의 태그(go1.999)도 참으로 본다. 그런 줄이 재는 저장소에 보이면 판 번호의 위를 막는다.
            releases: "go1.",
            // Go 도구가 파일 이름에서 읽는 낱말 전부다(go/build 의 knownOS, knownArch). unix 는 여기 없어서 x_unix 는 이름으로 묶이지 않는다.
            systems: &["aix", "android", "darwin", "dragonfly", "freebsd", "hurd", "illumos", "ios", "js", "linux", "nacl", "netbsd", "openbsd", "plan9", "solaris", "wasip1", "windows", "zos"],
            machines: &[
                "386", "amd64", "amd64p32", "arm", "armbe", "arm64", "arm64be", "loong64", "mips", "mipsle", "mips64", "mips64le", "mips64p32", "mips64p32le", "ppc", "ppc64", "ppc64le", "riscv", "riscv64",
                "s390", "s390x", "sparc", "sparc64", "wasm",
            ],
            // cgo 를 껐으므로 C 를 가져온 파일은 빠진다.
            absent: &["C"],
        }),
    },
    // Java. Reads definitions, call sites, package and import statements, and resolves imports to the repository file that declares the type, or to a package (`JavaTypes` in `index.rs`). Calls link to enclosing types, ancestors, type names, the written types of receivers and static imports; the argument count picks among same-named methods (`rules/java.scm`).
    Lang {
        // 문법 라이브러리가 싣고 있는 규칙(tags.scm)은 쓰지 않는다. 호출하는 곳을 세는 계약(measure/truth-java/Truth.java)과 다르게 센다.
        grammars: &[Grammar { extensions: &["java"], language: || tree_sitter_java::LANGUAGE.into(), rules: &[JAVA] }],
        skip_suffixes: &[],
        skip_dirs: &[],
        // 빌드 파일(pom.xml, build.gradle)은 읽지 않는다. 소스 뿌리와 패키지는 파일마다 적힌 package 문으로 찾는다.
        config: &[],
        markers: &[],
        imports: Imports::Types,
        resolver: Resolver::Java,
        // 맞을 수 없는 값이다. Java 에는 통째로 다시 내보내는 문이 없다.
        hidden: Hidden::Named(""),
        package_init: &[],
        module_suffixes: &[],
        // 맞을 수 없는 값이다. 적힌 타입 이름은 빈 글자가 아니다.
        receiver_type: "",
        // Every type has java.lang.Object's methods (interfaces its public ones). An enum also has java.lang.Enum's methods and the compiler-made values() and valueOf(String).
        // Listing too many only links fewer calls; listing too few links wrongly. So methods that vary by JDK version (describeConstable) are listed too.
        implicit: &[
            ("", "equals", 1),
            ("", "hashCode", 0),
            ("", "toString", 0),
            ("", "getClass", 0),
            ("", "notify", 0),
            ("", "notifyAll", 0),
            ("", "wait", 0),
            ("", "wait", 1),
            ("", "wait", 2),
            ("", "clone", 0),
            ("", "finalize", 0),
            ("enum", "name", 0),
            ("enum", "ordinal", 0),
            ("enum", "compareTo", 1),
            ("enum", "getDeclaringClass", 0),
            ("enum", "describeConstable", 0),
            ("enum", "values", 0),
            ("enum", "valueOf", 1),
            ("enum", "valueOf", 2),
        ],
        build: None,
    },
];

impl Lang {
    /// 이 경로를 읽는 문법. 이 언어가 색인하는 파일이 아니면 None 이다.
    pub fn grammar(&self, path: &str) -> Option<&'static Grammar> {
        let (_, extension) = path.rsplit_once('.')?;
        let grammar = self.grammars.iter().find(|grammar| grammar.extensions.contains(&extension))?;
        (!self.skip_suffixes.iter().any(|end| path.ends_with(end))).then_some(grammar)
    }
}

/// Java: java.lang type names a file means without importing them, for choosing overloads by argument type (`overload.rs`).
/// Only names whose meaning there matters are listed: Object, the box types, String, Class and the supertypes `JAVA_FINAL` lists. A name listed here that a file neither declares, imports nor finds in its package is java.lang's:
/// another type of that name from a star import would make the name ambiguous, which javac rejects (JLS 6.4.1).
pub const JAVA_LANG: &[&str] = &["Object", "String", "Class", "Boolean", "Byte", "Character", "Short", "Integer", "Long", "Float", "Double", "Number", "CharSequence", "Comparable", "Cloneable"];
/// Java: primitive types and their box classes (JLS 5.1.7).
pub const JAVA_BOXES: &[(&str, &str)] = &[
    ("boolean", "java.lang.Boolean"),
    ("byte", "java.lang.Byte"),
    ("char", "java.lang.Character"),
    ("short", "java.lang.Short"),
    ("int", "java.lang.Integer"),
    ("long", "java.lang.Long"),
    ("float", "java.lang.Float"),
    ("double", "java.lang.Double"),
];
/// Java: final classes of java.lang that literals, boxing and class literals give (JLS 15.8), each with every supertype it has in Java SE 21.
/// A final class has no subtype but itself, so these decide both ways. A supertype missing here would make a method that applies look as if it did not.
pub const JAVA_FINAL: &[(&str, &[&str])] = &[
    ("java.lang.String", &["java.lang.Object", "java.lang.CharSequence", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Integer", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Long", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Float", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Double", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Short", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    ("java.lang.Byte", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    ("java.lang.Character", &["java.lang.Object", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    ("java.lang.Boolean", &["java.lang.Object", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    (
        "java.lang.Class",
        &[
            "java.lang.Object",
            "java.io.Serializable",
            "java.lang.reflect.GenericDeclaration",
            "java.lang.reflect.AnnotatedElement",
            "java.lang.reflect.Type",
            "java.lang.invoke.TypeDescriptor",
            "java.lang.invoke.TypeDescriptor.OfField",
            "java.lang.constant.Constable",
        ],
    ),
];

/// 이 경로를 색인하는 언어. 색인하지 않는 파일이면 None 이다.
pub fn of(path: &str) -> Option<&'static Lang> {
    LANGS.iter().find(|lang| lang.grammar(path).is_some())
}

/// 걷지 않는 폴더의 이름인가.
pub fn skips(folder: &str) -> bool {
    LANGS.iter().any(|lang| lang.skip_dirs.contains(&folder))
}

/// 프로젝트의 뿌리를 알리는 파일의 이름인가.
pub fn is_marker(name: &str) -> bool {
    LANGS.iter().any(|lang| named(lang.markers, name))
}

/// 바뀌면 모든 import 를 다시 푸는 파일의 이름인가.
pub fn is_config(name: &str) -> bool {
    LANGS.iter().any(|lang| named(lang.config, name) || named(lang.markers, name))
}

/// 엔진이 import 를 풀며 찾는 모듈 파일인가.
pub fn is_module(path: &str) -> bool {
    LANGS.iter().any(|lang| lang.module_suffixes.iter().any(|end| path.ends_with(end)))
}

fn named(patterns: &[&str], name: &str) -> bool {
    patterns.iter().any(|pattern| match pattern.split_once('*') {
        Some((start, end)) => name.starts_with(start) && name.ends_with(end),
        None => name == *pattern,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 경로의_확장자가_언어와_문법을_정한다() {
        let read = |path: &str| of(path).and_then(|lang| lang.grammar(path)).map(|grammar| grammar.extensions[0]);
        for (path, want) in [
            ("a.ts", Some("ts")),
            ("a.mts", Some("ts")),
            ("a.cts", Some("ts")),
            ("a.tsx", Some("tsx")),
            ("a.js", Some("js")),
            ("a.jsx", Some("js")),
            ("a.mjs", Some("js")),
            ("a.cjs", Some("js")),
            ("pkg/a.py", Some("py")),
            ("cmd/a.go", Some("go")),
            ("a_test.go", Some("go")),
            ("src/A.java", Some("java")),
            (".ts", Some("ts")),
            // 선언 파일과 스텁은 색인하지 않는다.
            ("a.d.ts", None),
            ("a.d.mts", None),
            ("a.d.cts", None),
            ("a.pyi", None),
            ("a.PY", None),
            ("a.json", None),
            ("a.ts/b", None),
            ("Makefile", None),
        ] {
            assert_eq!(read(path), want, "{path}");
        }
        let languages: Vec<_> = ["a.ts", "a.tsx", "a.js", "a.py", "a.go", "A.java"].iter().map(|path| LANGS.iter().position(|lang| std::ptr::eq(lang, of(path).unwrap()))).collect();
        assert_eq!(languages, [Some(0), Some(0), Some(0), Some(1), Some(2), Some(3)], "JavaScript 와 TypeScript 는 한 줄이고 Python, Go, Java 는 다른 줄이다");
    }

    #[test]
    fn 설정_파일과_걷지_않는_폴더와_모듈_파일을_이름으로_가린다() {
        let config = ["package.json", "package-lock.json", "pnpm-lock.yaml", "yarn.lock", "bun.lock", "tsconfig.json", "tsconfig.build.json", "jsconfig.json"];
        let markers = ["pyproject.toml", "setup.py", "setup.cfg"];
        for name in config.iter().chain(&markers).chain(&["go.mod", "go.work"]) {
            assert!(is_config(name), "{name}");
        }
        assert!(!is_marker("go.mod") && !is_marker("go.work"), "Go 의 모듈 파일은 Python 의 뿌리를 모으는 길로 들어가지 않는다");
        for name in ["tsconfig.ts", "config.json", "package.json5", "requirements.txt", "Cargo.toml", "go.sum", "go.mod.bak"] {
            assert!(!is_config(name) && !is_marker(name), "{name}");
        }
        assert!(markers.iter().all(|name| is_marker(name)) && !config.iter().any(|name| is_marker(name)));
        assert!(skips("node_modules") && !skips("vendor") && !skips("src"));
        assert!(is_module("b/m.py") && is_module("b/m.pyi") && !is_module("b/m.ts") && !is_module("b"));
    }

    #[test]
    fn 통째로_다시_내보낼_때_넘어가지_않는_이름을_가린다() {
        let hides = |path: &str, name: &str| of(path).unwrap().hidden.hides(name);
        assert!(hides("a.ts", "default") && !hides("a.ts", "defaults") && !hides("a.ts", "_private"));
        assert!(hides("a.py", "_private") && hides("a.py", "__all__") && !hides("a.py", "default") && !hides("a.py", "public"));
        assert!(!hides("a.go", "private") && !hides("a.go", "Public") && !hides("a.go", "_") && !hides("a.go", "default"));
    }

    /// Go 줄의 빌드(linux/amd64, cgo 끔)가 엮지 않는 파일을 가린다. 기대하는 답은 Go 도구(go/build)가 파일을 고르는 규칙이다.
    #[test]
    fn 정해_둔_빌드가_엮지_않는_go_파일을_이름과_빌드_줄과_import_로_가린다() {
        let build = of("a.go").unwrap().build.as_ref().unwrap();
        assert!(of("a.ts").unwrap().build.is_none() && of("a.py").unwrap().build.is_none());
        let kept = |name: &str, source: &str| !build.excludes(name, source, std::iter::empty());

        // 식을 적은 빌드 줄. 참인 태그는 linux, amd64, unix, gc 와 판 태그(go1.N)뿐이다. cgo, ignore, 저장소가 지어 쓰는 태그는 거짓이다.
        for (expression, want) in [
            ("linux", true), ("amd64", true), ("unix", true), ("gc", true), ("go1.18", true), ("go1.1", true),
            ("windows", false), ("arm64", false), ("cgo", false), ("ignore", false), ("gofuzz", false), ("gccgo", false), ("go1", false), ("go1.x", false), ("go2.1", false),
            ("!windows", true), ("!linux", false), ("!cgo", true), ("!ignore", true),
            ("linux && amd64", true), ("linux && cgo", false), ("windows || linux", true), ("windows || darwin", false),
            // && 가 || 보다 먼저 묶인다. 괄호는 겹쳐 쓸 수 있고 빈칸은 없어도 된다.
            ("windows || linux && cgo", false), ("linux || windows && cgo", true), ("(windows || linux) && !cgo", true), ("!(windows || linux)", false),
            ("!(windows || (darwin && !linux))", true), ("((linux))", true), ("linux&&amd64||windows", true), ("  linux\t&&  !windows", true),
            // 읽지 못한 식은 Go 도구가 그 파일을 오류로 거절한다. 그래서 엮지 않는 파일이다.
            ("", false), ("linux &&", false), ("|| linux", false), ("(linux", false), ("linux)", false), ("!!windows", false), ("!", false),
            ("linux amd64", false), ("linux & amd64", false), ("linux,amd64", false), ("a-b || linux", false), ("!(windows", false),
        ] {
            assert_eq!(kept("a.go", &format!("//go:build {expression}\n\npackage p\n")), want, "//go:build {expression}");
        }

        // 빌드 줄이 놓인 자리. (소스, 이 빌드가 엮는가)
        for (source, want) in [
            ("package p\n", true),
            ("", true),
            // 빈 줄과 다른 주석 뒤에 와도 빌드 줄이다. 식을 적은 줄은 package 문 바로 위에 붙어 있어도 된다.
            ("// Copyright\n\n// doc\n//go:build windows\n\npackage p\n", false),
            ("\n\n// Copyright\n\n//go:build linux\n// doc\npackage p\n", true),
            ("//go:build windows\npackage p\n", false),
            ("\t//go:build windows\r\n\r\npackage p\r\n", false),
            ("//go:build\twindows\n\npackage p\n", false),
            // package 문 뒤나 블록 주석 안에 적은 것, 머리가 다른 것은 빌드 줄이 아니다.
            ("package p\n\n//go:build windows\n", true),
            ("/*\n//go:build windows\n*/\n\npackage p\n", true),
            ("/* a\n*/ /* b\n//go:build windows\n*/\npackage p\n", true),
            ("/* doc */ //go:build windows\npackage p\n", true),
            ("// go:build windows\n\npackage p\n", true),
            ("//go:buildx windows\n\npackage p\n", true),
            // 블록 주석이 끝난 뒤의 줄은 빌드 줄이다.
            ("/* doc */\n//go:build windows\n\npackage p\n", false),
            ("/*\ndoc\n*/ // tail\n//go:build windows\npackage p\n", false),
            // 식을 적은 줄이 둘이면 Go 도구가 거절한다.
            ("//go:build linux\n//go:build linux\n\npackage p\n", false),
            // 옛 줄. 한 줄 안에서 빈칸은 또는, 쉼표는 그리고, 느낌표는 아님이다. 줄이 여럿이면 모두 참이어야 한다.
            ("// +build linux\n// +build amd64\n\npackage p\n", true),
            ("// +build linux\n// +build windows\n\npackage p\n", false),
            ("// +build windows\n\n// +build linux\n\npackage p\n", false),
            ("// +build windows linux\n\npackage p\n", true),
            ("// +build windows darwin\n\npackage p\n", false),
            ("// +build linux,cgo\n\npackage p\n", false),
            ("// +build linux,!cgo windows\n\npackage p\n", true),
            ("// +build windows,amd64 linux,!cgo\n\npackage p\n", true),
            ("// +build !linux\n\npackage p\n", false),
            ("//+build windows\n\npackage p\n", false),
            ("//\t+build\twindows\n\npackage p\n", false),
            ("// doc\n// +build windows\n\npackage p\n", false),
            ("// +build windows\n\n// doc\npackage p\n", false),
            // 태그 없는 옛 줄, 느낌표 둘, 느낌표만 적은 것은 거짓이다. 태그로 쓸 수 없는 글자에 느낌표를 붙이면 참이다. Go 도구가 그렇게 읽는다.
            ("// +build\n\npackage p\n", false),
            ("// +build !!linux\n\npackage p\n", false),
            ("// +build !\n\npackage p\n", false),
            ("// +build !a-b\n\npackage p\n", true),
            ("// +build linux,,amd64\n\npackage p\n", false),
            // 옛 줄은 뒤에 빈 줄이 있어야 빌드 줄이다. 블록 주석 뒤의 것, package 문 뒤의 것, 머리가 다른 것도 아니다.
            ("// +build windows\npackage p\n", true),
            ("// +build windows\n// doc\npackage p\n", true),
            ("/* doc */\n// +build windows\n\npackage p\n", true),
            ("/*\n// +build windows\n\n*/\npackage p\n", true),
            ("package p\n\n// +build windows\n\n", true),
            ("// +buildx windows\n\npackage p\n", true),
            ("// a +build windows\n\npackage p\n", true),
            // 식을 적은 줄이 있으면 옛 줄은 읽지 않는다.
            ("//go:build linux\n// +build windows\n\npackage p\n", true),
            ("// +build linux\n\n//go:build windows\n\npackage p\n", false),
        ] {
            assert_eq!(kept("a.go", source), want, "{source:?}");
        }

        // 파일 이름. 첫 점 앞에서 끝의 _test 를 떼고 마지막 낱말 하나나 둘을 본다. 운영체제와 아키텍처의 이름일 때만 묶인다.
        for (name, want) in [
            ("x_linux.go", true), ("x_windows.go", false), ("x_amd64.go", true), ("x_arm64.go", false),
            ("x_linux_amd64.go", true), ("x_linux_arm64.go", false), ("x_windows_amd64.go", false), ("x_js_wasm.go", false),
            ("x_windows_test.go", false), ("x_linux_test.go", true), ("x_linux_arm64_test.go", false), ("x_test.go", true),
            // 이름이 운영체제뿐이면 묶이지 않는다. 첫 밑줄 앞의 낱말은 읽지 않는다.
            ("linux.go", true), ("windows.go", true), ("windows_test.go", true), ("windows_amd64.go", true), ("windows_arm64.go", false),
            // unix 는 태그지만 파일 이름의 낱말이 아니다. 끝이 아닌 낱말, 첫 점 뒤의 낱말도 읽지 않는다.
            ("x_unix.go", true), ("x_windows_util.go", true), ("x_test_windows.go", false), ("x.gen_windows.go", true), ("a_b_c_plan9.go", false),
            ("x.go", true), ("_windows.go", false), ("x_.go", true),
            // 밑줄이나 점으로 시작하는 이름은 어느 빌드에도 들지 않는다.
            ("_x.go", false), (".x.go", false), ("_x_linux.go", false), ("_x_test.go", false), ("x._y.go", true),
        ] {
            assert_eq!(kept(name, "package p\n"), want, "{name}");
        }
        assert!(!kept("x_linux.go", "//go:build windows\n\npackage p\n") && !kept("x_windows.go", "//go:build linux\n\npackage p\n"), "이름과 빌드 줄이 모두 맞아야 엮는다");

        // cgo 를 끈 빌드라 C 를 가져온 파일은 빠진다.
        assert!(build.excludes("a.go", "package p\n", ["fmt", "C"].into_iter()));
        assert!(!build.excludes("a.go", "package p\n", ["fmt", "example.com/C", "c"].into_iter()));
    }

    /// 다른 파일이 확장자로 언어를 가리기 시작하면 실패한다. 시험은 파일 이름을 적어 쓰므로 시험 앞까지만 본다.
    #[test]
    fn 확장자는_이_파일에만_적는다() {
        let mut words: Vec<String> = Vec::new();
        for lang in LANGS {
            for extension in lang.grammars.iter().flat_map(|grammar| grammar.extensions) {
                words.extend([format!(".{extension}"), format!("\"{extension}\"")]);
            }
            words.extend(lang.skip_suffixes.iter().chain(lang.module_suffixes).map(|end| end.to_string()));
        }
        let mut found = Vec::new();
        let sources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        for entry in std::fs::read_dir(sources).unwrap().flatten().filter(|entry| entry.file_name() != "lang.rs") {
            let text = std::fs::read_to_string(entry.path()).unwrap();
            for (at, line) in text.lines().take_while(|line| line.trim() != "#[cfg(test)]").enumerate() {
                // Rust 와 SQL 의 주석은 보지 않는다.
                if line.trim_start().starts_with("//") || line.trim_start().starts_with("--") {
                    continue;
                }
                // 뒤가 이름으로 이어지면 다른 낱말이다(.json 의 .js).
                let ends = |from: usize| !line[from..].starts_with(|next: char| next.is_alphanumeric() || next == '_');
                if words.iter().any(|word| line.match_indices(word.as_str()).any(|(from, _)| ends(from + word.len()))) {
                    found.push(format!("{}:{}: {}", entry.file_name().to_string_lossy(), at + 1, line.trim()));
                }
            }
        }
        assert!(found.is_empty(), "src/lang.rs 밖에 언어의 확장자를 적었다:\n{}", found.join("\n"));
    }
}
