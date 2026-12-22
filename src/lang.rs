//! What differs by language lives in one table.
//!
//! `of` alone decides which language a path is. Adding a language adds one row to `LANGS`. A row that leaves out a field does not compile.
//! Work that stays in Rust code (reading imports and exports, resolving import strings) is chosen by an enum. Each enum is matched in one place.
use tree_sitter::Language;
use tree_sitter_javascript as js;
use tree_sitter_typescript as ts;

/// One language.
pub struct Lang {
    /// Grammars and rules. The extension picks one of them.
    pub grammars: &'static [Grammar],
    /// File name endings not indexed even when the extension matches. These are declaration files.
    pub skip_suffixes: &'static [&'static str],
    /// Folder names not walked. They hold installed packages. A change inside one resolves every import again, and imports resolved into one are not linked.
    pub skip_dirs: &'static [&'static str],
    /// Names of config files whose change resolves every import again. `*` matches any characters.
    pub config: &'static [&'static str],
    /// Names of files that mark a project root. They are config files too. They are collected while walking folders and given to the part that resolves imports.
    pub markers: &'static [&'static str],
    pub imports: Imports,
    pub resolver: Resolver,
    pub hidden: Hidden,
    /// Names of files that make a folder a package. Only the first is indexed; the later ones (stubs) are read only when resolving imports.
    /// A name missing from the package file is taken as a submodule in the same folder. Empty for languages without package files.
    pub package_init: &'static [&'static str],
    /// Module file name endings the engine looks for when resolving imports. Only the first is indexed; the later ones (stubs) are read only when resolving.
    /// When such a file disappears, every import is resolved again even if no import points to it. Empty for languages resolved by another part.
    pub module_suffixes: &'static [&'static str],
    /// The word that, written as a return type, means the class that has the method.
    pub receiver_type: &'static str,
    /// Methods a type has without writing them: (kind of type that has it, name, argument count). Kind "" means every type.
    /// Languages that look up bare method calls in the enclosing types (Java) count these as candidates; a call one of them fits is not linked to a repository definition.
    pub implicit: &'static [(&'static str, &'static str, i64)],
    /// The one build the index reads. Names in files this build leaves out are not visible to other files, and calls in those files are not linked to definitions in other files. None for languages where the files a build includes do not vary by build.
    pub build: Option<Build>,
}

/// The values that fix one build. `excludes` decides whether a file is in the build. The way build lines and file names are read is Go's.
pub struct Build {
    /// The analysis condition shown in queries.
    pub label: &'static str,
    /// Tags true in this build.
    pub tags: &'static [&'static str],
    /// Prefixes of tags that are true when followed by a number. Each language release adds one such tag (`go1.18`).
    pub releases: &'static str,
    /// Words read as tags at the end of a file name. These are operating systems and architectures (`x_windows`, `x_arm64`, `x_linux_arm64`).
    pub systems: &'static [&'static str],
    pub machines: &'static [&'static str],
    /// Import paths of packages missing from this build. A file that imports one is left out of the build.
    pub absent: &'static [&'static str],
}

impl Build {
    /// Whether this build leaves the file out. It does if any of these disagrees with the build: the end of the file name, the build lines before the `package` clause, or an imported path.
    /// Follows the order in which the Go tool (go/build) selects files.
    pub fn excludes<'a>(&self, name: &str, source: &str, mut imports: impl Iterator<Item = &'a str>) -> bool {
        !self.named(name) || !self.lined(source) || imports.any(|path| self.absent.contains(&path))
    }

    fn holds(&self, tag: &str) -> bool {
        let release = |number: &str| !number.is_empty() && number.bytes().all(|digit| digit.is_ascii_digit());
        self.tags.contains(&tag) || tag.strip_prefix(self.releases).is_some_and(release)
    }

    /// Whether the file name fits this build. The Go tool does not count names starting with `_` or `.` as package files.
    /// Otherwise, before the first dot, drop a trailing `_test` and read the last word (OS or architecture) or last two words (OS_architecture) as tags.
    /// A name without an underscore (`linux`) is not constrained.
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

    /// Whether the build lines before the `package` clause are true in this build. True if there are none.
    /// - If there is an expression line (`//go:build linux && !cgo`), only that line counts. One inside a block comment is not a line. If the expression cannot be read or there is a second line, the Go tool rejects the file as an error, so this is false.
    /// - Otherwise the old lines (`// +build linux,!cgo`) count. A line must be inside the leading group of `//` comments and be followed by a blank line. Every line must be true.
    fn lined(&self, source: &str) -> bool {
        let mut written: Option<bool> = None;
        // Old lines count only once a blank line is met. `pending` holds the old lines read after the last blank line.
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
            // Text that is not a comment ends it. That is the package clause.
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

    /// Evaluates an expression (`a && (b || !c)`) in this build. None if the expression cannot be read.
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

    /// One tag or a parenthesized expression. One `!` may precede it, not two.
    fn term(&self, tokens: &mut Tokens<'_>) -> Option<bool> {
        let negated = tokens.next_if_eq(&"!").is_some();
        let value = match tokens.next()? {
            "(" => self.any(tokens).filter(|_| tokens.next() == Some(")"))?,
            ")" | "!" | "&&" | "||" => return None,
            tag => self.holds(tag),
        };
        Some(value != negated)
    }

    /// Evaluates one old line in this build. True if any of its space-separated parts is true, and a part is true only if all of its comma-separated pieces are true.
    fn options(&self, text: &str) -> bool {
        let term = |term: &str| match term.strip_prefix('!') {
            Some(tag) => !tag.is_empty() && !tag.starts_with('!') && !self.holds(tag),
            None => self.holds(term),
        };
        text.split_whitespace().any(|option| option.split(',').all(term))
    }
}

type Tokens<'a> = std::iter::Peekable<std::vec::IntoIter<&'a str>>;

/// For an old build line (`// +build linux`), the text after `+build`.
fn plus_build(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("//")?.trim().strip_prefix("+build")?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(rest)
}

/// One grammar and the rules read with it.
pub struct Grammar {
    pub extensions: &'static [&'static str],
    pub language: fn() -> Language,
    /// Concatenated and compiled in the order written.
    pub rules: &'static [Rule],
}

/// (name, content) of one rule. The name is used to report a broken rule.
pub type Rule = (&'static str, &'static str);

/// How imports and exports are read. `extract::Extractor::extract` matches on it.
pub enum Imports {
    /// The module record from oxc_parser.
    ModuleRecord,
    /// Import statements read by the rule file with `import.*` roles. Every name bound at the top level of the file is exported.
    Captures,
    /// Import statements read by the rule file with `import.*` roles. One import brings in a whole package.
    /// The name of the file's package (`package` role) is written as one export row, and every name bound at the top level of the file is exported.
    Packages,
    /// Import statements read by the rule file with `import.*` roles. One import brings in one type or one package (Java).
    /// The name of the file's package (`package` role) is written as one export row, and every name bound at the top level of the file (the top-level types) is exported.
    Types,
    /// Rust `mod` declarations, `#[path]` attributes, nested `use`/`pub use` trees, macro-argument call sites, and `impl`/`trait` metadata (`rust.rs`).
    Rust,
}

/// The part that resolves import strings. `index::Work::resolve` matches on it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Resolver {
    /// oxc_resolver. It reads config files and installed packages itself.
    Oxc,
    /// The engine searches from the project root itself.
    Python,
    /// The engine finds folders in the repository from module files (go.mod, go.work). It points to a folder, not a file.
    Go,
    /// The engine finds it from the `package` clauses and top-level types written in the repository's files (`index::JavaTypes`). A type points to the file that declares it; a package points to its name.
    Java,
    /// The engine builds Cargo workspaces, crate targets, and module trees from `Cargo.toml` and `mod`/`use` declarations (`rust::RustWorkspace`).
    Rust,
}

/// Names that a whole re-export does not pass on.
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

// Rules shipped with the grammar libraries.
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
const RUST: Rule = rule!("rust.scm");

pub static LANGS: &[Lang] = &[
    // JavaScript and TypeScript. They import each other and resolve with the same config, so they are one language. Only the grammar differs by extension.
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
        // Python's Self is read by the rule file. This word is the value every language used before this table existed.
        receiver_type: "this",
        implicit: &[],
        build: None,
    },
    // Go. Reads definitions, call sites and import statements, and resolves imports to folders in the repository. Names bind only within a file. Across files, links go only through package top-level names (`scope` in `index.rs`). Method calls are linked by the types written on receivers, parameters and variables declared inside functions, and by the type of the first value a call returns (SIBLING in `query.rs`).
    Lang {
        // The rules shipped with the grammar library (tags.scm) are not used. They count differently from the call-site contract (measure/truth-go/main.go).
        grammars: &[Grammar { extensions: &["go"], language: || tree_sitter_go::LANGUAGE.into(), rules: &[GO] }],
        skip_suffixes: &[],
        // vendor is not listed. Skipped folders apply to every language, so other languages' vendor folders would drop out of the index too.
        skip_dirs: &[],
        // The module file and the workspace file. The part that resolves imports (`index::GoModules`) reads them. Listing them in markers would send them down Python's root-collecting path.
        config: &["go.mod", "go.work"],
        markers: &[],
        imports: Imports::Packages,
        resolver: Resolver::Go,
        // A value that cannot match. Go has no statement that re-exports a whole module, and an imported name cannot be empty. The empty string is the name of the package row.
        hidden: Hidden::Named(""),
        package_init: &[],
        module_suffixes: &[],
        // A value that cannot match. Go has no such word, and a written type name is never empty.
        receiver_type: "",
        implicit: &[],
        // ponytail: there is one build, linux/amd64 with cgo off. It is the same for every repository and every user. Names defined by files for other operating systems are not linked, and neither are calls from those files to other files.
        //   If a repository needs a different build, take this value when the index is opened. The index then differs by host.
        build: Some(Build {
            label: "Go linux/amd64 (CGO_ENABLED=0)",
            // Operating system, architecture, OS group and compiler. cgo and tags a repository makes up are false.
            tags: &["linux", "amd64", "unix", "gc"],
            // ponytail: tags of releases not out yet (go1.999) are also taken as true. If such a line shows up in a measured repository, cap the release number.
            releases: "go1.",
            // Every word the Go tool reads from file names (knownOS, knownArch in go/build). unix is not here, so x_unix is not constrained by its name.
            systems: &["aix", "android", "darwin", "dragonfly", "freebsd", "hurd", "illumos", "ios", "js", "linux", "nacl", "netbsd", "openbsd", "plan9", "solaris", "wasip1", "windows", "zos"],
            machines: &[
                "386", "amd64", "amd64p32", "arm", "armbe", "arm64", "arm64be", "loong64", "mips", "mipsle", "mips64", "mips64le", "mips64p32", "mips64p32le", "ppc", "ppc64", "ppc64le", "riscv", "riscv64",
                "s390", "s390x", "sparc", "sparc64", "wasm",
            ],
            // cgo is off, so files that import C are left out.
            absent: &["C"],
        }),
    },
    // Java. Reads definitions, call sites, package and import statements, and resolves imports to the repository file that declares the type, or to a package (`JavaTypes` in `index.rs`). Calls link to enclosing types, ancestors, type names, the written types of receivers and static imports; the argument count picks among same-named methods (`rules/java.scm`).
    Lang {
        // The rules shipped with the grammar library (tags.scm) are not used. They count differently from the call-site contract (measure/truth-java/Truth.java).
        grammars: &[Grammar { extensions: &["java"], language: || tree_sitter_java::LANGUAGE.into(), rules: &[JAVA] }],
        skip_suffixes: &[],
        skip_dirs: &[],
        // Build files (pom.xml, build.gradle) are not read. Source roots and packages are found from the package clause each file declares.
        config: &[],
        markers: &[],
        imports: Imports::Types,
        resolver: Resolver::Java,
        // A value that cannot match. Java has no statement that re-exports a whole module.
        hidden: Hidden::Named(""),
        package_init: &[],
        module_suffixes: &[],
        // A value that cannot match. A written type name is never empty.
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
    // Rust. Reads definitions, call sites (including calls inside macro arguments), `mod`/`#[path]`/`use`/`pub use` trees, `impl` blocks, traits, and types.
    // Resolves imports through Cargo.toml workspaces, crate roots, module trees, and `pub use` re-exports (`rust.rs`).
    Lang {
        grammars: &[Grammar { extensions: &["rs"], language: || tree_sitter_rust::LANGUAGE.into(), rules: &[RUST] }],
        skip_suffixes: &[],
        skip_dirs: &[],
        config: &["Cargo.toml"],
        markers: &[],
        imports: Imports::Rust,
        resolver: Resolver::Rust,
        hidden: Hidden::Named(""),
        package_init: &[],
        module_suffixes: &[],
        receiver_type: "Self",
        implicit: &[],
        build: None,
    },
];

impl Lang {
    /// The grammar that reads this path. None if this language does not index the file.
    pub fn grammar(&self, path: &str) -> Option<&'static Grammar> {
        let (_, extension) = path.rsplit_once('.')?;
        let grammar = self.grammars.iter().find(|grammar| grammar.extensions.contains(&extension))?;
        (!self.skip_suffixes.iter().any(|end| path.ends_with(end))).then_some(grammar)
    }
}

/// Java: java.lang public top-level type names a file means without importing them, for choosing overloads by argument type (`overload.rs`).
/// Every stable Java SE 21 `java.lang` type (preview APIs excluded), verified with `javap`. A name listed here that a file neither declares, imports nor finds in its package is java.lang's:
/// another type of that name from a star import would make the name ambiguous, which javac rejects (JLS 6.4.1).
pub const JAVA_LANG: &[&str] = &[
    "AbstractMethodError",
    "Appendable",
    "ArithmeticException",
    "ArrayIndexOutOfBoundsException",
    "ArrayStoreException",
    "AssertionError",
    "AutoCloseable",
    "Boolean",
    "BootstrapMethodError",
    "Byte",
    "CharSequence",
    "Character",
    "Class",
    "ClassCastException",
    "ClassCircularityError",
    "ClassFormatError",
    "ClassLoader",
    "ClassNotFoundException",
    "ClassValue",
    "CloneNotSupportedException",
    "Cloneable",
    "Comparable",
    "Deprecated",
    "Double",
    "Enum",
    "EnumConstantNotPresentException",
    "Error",
    "Exception",
    "ExceptionInInitializerError",
    "Float",
    "FunctionalInterface",
    "IllegalAccessError",
    "IllegalAccessException",
    "IllegalArgumentException",
    "IllegalCallerException",
    "IllegalMonitorStateException",
    "IllegalStateException",
    "IllegalThreadStateException",
    "IncompatibleClassChangeError",
    "IndexOutOfBoundsException",
    "InheritableThreadLocal",
    "InstantiationError",
    "InstantiationException",
    "Integer",
    "InternalError",
    "InterruptedException",
    "Iterable",
    "LayerInstantiationException",
    "LinkageError",
    "Long",
    "MatchException",
    "Math",
    "Module",
    "ModuleLayer",
    "NegativeArraySizeException",
    "NoClassDefFoundError",
    "NoSuchFieldError",
    "NoSuchFieldException",
    "NoSuchMethodError",
    "NoSuchMethodException",
    "NullPointerException",
    "Number",
    "NumberFormatException",
    "Object",
    "OutOfMemoryError",
    "Override",
    "Package",
    "Process",
    "ProcessBuilder",
    "ProcessHandle",
    "Readable",
    "Record",
    "ReflectiveOperationException",
    "Runnable",
    "Runtime",
    "RuntimeException",
    "RuntimePermission",
    "SafeVarargs",
    "SecurityException",
    "SecurityManager",
    "Short",
    "StackOverflowError",
    "StackTraceElement",
    "StackWalker",
    "StrictMath",
    "String",
    "StringBuffer",
    "StringBuilder",
    "StringIndexOutOfBoundsException",
    "SuppressWarnings",
    "System",
    "Thread",
    "ThreadDeath",
    "ThreadGroup",
    "ThreadLocal",
    "Throwable",
    "TypeNotPresentException",
    "UnknownError",
    "UnsatisfiedLinkError",
    "UnsupportedClassVersionError",
    "UnsupportedOperationException",
    "VerifyError",
    "VirtualMachineError",
    "Void",
    "WrongThreadException",
];
/// Java: the subset of `JAVA_LANG` that are interfaces (not classes). Every other entry in `JAVA_LANG` is a class, so a lambda or method reference can never convert to it (JLS 15.27.3).
pub const JAVA_LANG_INTERFACES: &[&str] = &[
    "Appendable",
    "AutoCloseable",
    "CharSequence",
    "Cloneable",
    "Comparable",
    "Deprecated",
    "FunctionalInterface",
    "Iterable",
    "Override",
    "ProcessHandle",
    "Readable",
    "Runnable",
    "SafeVarargs",
    "SuppressWarnings",
];
/// Java: direct supertypes of non-final `java.lang` classes in Java SE 21 (`javap`). Used for subtyping among known `java.lang` types (`overload.rs`).
pub const JAVA_LANG_SUPER: &[(&str, &[&str])] = &[
    ("java.lang.Throwable", &["java.io.Serializable"]),
    ("java.lang.Exception", &["java.lang.Throwable"]),
    ("java.lang.RuntimeException", &["java.lang.Exception"]),
    ("java.lang.Error", &["java.lang.Throwable"]),
    ("java.lang.AssertionError", &["java.lang.Error"]),
    ("java.lang.LinkageError", &["java.lang.Error"]),
    ("java.lang.VirtualMachineError", &["java.lang.Error"]),
    ("java.lang.ThreadDeath", &["java.lang.Error"]),
    ("java.lang.IncompatibleClassChangeError", &["java.lang.LinkageError"]),
    ("java.lang.BootstrapMethodError", &["java.lang.LinkageError"]),
    ("java.lang.ClassCircularityError", &["java.lang.LinkageError"]),
    ("java.lang.ClassFormatError", &["java.lang.LinkageError"]),
    ("java.lang.ExceptionInInitializerError", &["java.lang.LinkageError"]),
    ("java.lang.NoClassDefFoundError", &["java.lang.LinkageError"]),
    ("java.lang.UnsatisfiedLinkError", &["java.lang.LinkageError"]),
    ("java.lang.VerifyError", &["java.lang.LinkageError"]),
    ("java.lang.UnsupportedClassVersionError", &["java.lang.ClassFormatError"]),
    ("java.lang.AbstractMethodError", &["java.lang.IncompatibleClassChangeError"]),
    ("java.lang.IllegalAccessError", &["java.lang.IncompatibleClassChangeError"]),
    ("java.lang.InstantiationError", &["java.lang.IncompatibleClassChangeError"]),
    ("java.lang.NoSuchFieldError", &["java.lang.IncompatibleClassChangeError"]),
    ("java.lang.NoSuchMethodError", &["java.lang.IncompatibleClassChangeError"]),
    ("java.lang.InternalError", &["java.lang.VirtualMachineError"]),
    ("java.lang.OutOfMemoryError", &["java.lang.VirtualMachineError"]),
    ("java.lang.StackOverflowError", &["java.lang.VirtualMachineError"]),
    ("java.lang.UnknownError", &["java.lang.VirtualMachineError"]),
    ("java.lang.ReflectiveOperationException", &["java.lang.Exception"]),
    ("java.lang.CloneNotSupportedException", &["java.lang.Exception"]),
    ("java.lang.InterruptedException", &["java.lang.Exception"]),
    ("java.lang.ClassNotFoundException", &["java.lang.ReflectiveOperationException"]),
    ("java.lang.IllegalAccessException", &["java.lang.ReflectiveOperationException"]),
    ("java.lang.InstantiationException", &["java.lang.ReflectiveOperationException"]),
    ("java.lang.NoSuchFieldException", &["java.lang.ReflectiveOperationException"]),
    ("java.lang.NoSuchMethodException", &["java.lang.ReflectiveOperationException"]),
    ("java.lang.ArithmeticException", &["java.lang.RuntimeException"]),
    ("java.lang.ArrayStoreException", &["java.lang.RuntimeException"]),
    ("java.lang.ClassCastException", &["java.lang.RuntimeException"]),
    ("java.lang.EnumConstantNotPresentException", &["java.lang.RuntimeException"]),
    ("java.lang.IllegalArgumentException", &["java.lang.RuntimeException"]),
    ("java.lang.IllegalCallerException", &["java.lang.RuntimeException"]),
    ("java.lang.IllegalMonitorStateException", &["java.lang.RuntimeException"]),
    ("java.lang.IllegalStateException", &["java.lang.RuntimeException"]),
    ("java.lang.IndexOutOfBoundsException", &["java.lang.RuntimeException"]),
    ("java.lang.LayerInstantiationException", &["java.lang.RuntimeException"]),
    ("java.lang.NegativeArraySizeException", &["java.lang.RuntimeException"]),
    ("java.lang.NullPointerException", &["java.lang.RuntimeException"]),
    ("java.lang.SecurityException", &["java.lang.RuntimeException"]),
    ("java.lang.TypeNotPresentException", &["java.lang.RuntimeException"]),
    ("java.lang.UnsupportedOperationException", &["java.lang.RuntimeException"]),
    ("java.lang.IllegalThreadStateException", &["java.lang.IllegalArgumentException"]),
    ("java.lang.NumberFormatException", &["java.lang.IllegalArgumentException"]),
    ("java.lang.ArrayIndexOutOfBoundsException", &["java.lang.IndexOutOfBoundsException"]),
    ("java.lang.StringIndexOutOfBoundsException", &["java.lang.IndexOutOfBoundsException"]),
    ("java.lang.Number", &["java.io.Serializable"]),
    ("java.lang.Enum", &["java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    ("java.lang.Thread", &["java.lang.Runnable"]),
    ("java.lang.InheritableThreadLocal", &["java.lang.ThreadLocal"]),
    ("java.lang.Package", &["java.lang.reflect.AnnotatedElement"]),
];
/// Java: `java.lang` base classes that declare zero static methods in Java SE 21 (`javap`).
/// A statically imported class extending one of these inherits no static methods from it.
pub const JAVA_STATICS_EMPTY: &[&str] = &["Object", "Throwable", "Exception", "RuntimeException", "Error"];
/// Python: classes of the standard library that give the classes written under them no property of their own.
pub const PYTHON_PLAIN_BASES: &[&str] = &["object", "Generic", "Protocol", "ABC", "typing.Generic", "typing.Protocol", "abc.ABC"];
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
/// Java: final classes of java.lang in Java SE 21 (`javap`), each with every supertype it has.
/// A final class has no subtype but itself, so these decide both ways. A supertype missing here would make a method that applies look as if it did not.
pub const JAVA_FINAL: &[(&str, &[&str])] = &[
    ("java.lang.String", &["java.lang.Object", "java.lang.CharSequence", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.StringBuffer", &["java.lang.Object", "java.lang.Appendable", "java.lang.CharSequence", "java.lang.Comparable", "java.io.Serializable"]),
    ("java.lang.StringBuilder", &["java.lang.Object", "java.lang.Appendable", "java.lang.CharSequence", "java.lang.Comparable", "java.io.Serializable"]),
    ("java.lang.Integer", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Long", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Float", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Double", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable", "java.lang.constant.ConstantDesc"]),
    ("java.lang.Short", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    ("java.lang.Byte", &["java.lang.Object", "java.lang.Number", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    ("java.lang.Character", &["java.lang.Object", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    ("java.lang.Boolean", &["java.lang.Object", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"]),
    ("java.lang.Void", &["java.lang.Object"]),
    ("java.lang.Math", &["java.lang.Object"]),
    ("java.lang.StrictMath", &["java.lang.Object"]),
    ("java.lang.System", &["java.lang.Object"]),
    ("java.lang.ProcessBuilder", &["java.lang.Object"]),
    ("java.lang.StackWalker", &["java.lang.Object"]),
    ("java.lang.ModuleLayer", &["java.lang.Object"]),
    ("java.lang.Module", &["java.lang.Object", "java.lang.reflect.AnnotatedElement"]),
    ("java.lang.StackTraceElement", &["java.lang.Object", "java.io.Serializable"]),
    ("java.lang.MatchException", &["java.lang.Object", "java.lang.Throwable", "java.lang.Exception", "java.lang.RuntimeException", "java.io.Serializable"]),
    ("java.lang.WrongThreadException", &["java.lang.Object", "java.lang.Throwable", "java.lang.Exception", "java.lang.RuntimeException", "java.io.Serializable"]),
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

/// The language that indexes this path. None if the file is not indexed.
pub fn of(path: &str) -> Option<&'static Lang> {
    LANGS.iter().find(|lang| lang.grammar(path).is_some())
}

/// Whether this is the name of a folder not walked.
pub fn skips(folder: &str) -> bool {
    LANGS.iter().any(|lang| lang.skip_dirs.contains(&folder))
}

/// Whether this is the name of a file that marks a project root.
pub fn is_marker(name: &str) -> bool {
    LANGS.iter().any(|lang| named(lang.markers, name))
}

/// Whether this is the name of a file whose change resolves every import again.
pub fn is_config(name: &str) -> bool {
    LANGS.iter().any(|lang| named(lang.config, name) || named(lang.markers, name))
}

/// Whether this is a module file the engine looks for when resolving imports.
pub fn is_module(path: &str) -> bool {
    LANGS.iter().any(|lang| lang.module_suffixes.iter().any(|end| path.ends_with(end)))
}

fn named(patterns: &[&str], name: &str) -> bool {
    patterns.iter().any(|pattern| match pattern.split_once('*') {
        Some((start, end)) => name.starts_with(start) && name.ends_with(end),
        None => name == *pattern,
    })
}

/// Standard Rust file names and suffix used by `rust::RustWorkspace` (kept in `lang.rs` so extensions live in one file).
pub(crate) const RUST_EXT: &str = ".rs";
pub(crate) const RUST_LIB: &str = "src/lib.rs";
pub(crate) const RUST_MAIN: &str = "src/main.rs";
pub(crate) const RUST_MOD: &str = "mod.rs";
pub(crate) const RUST_BUILD: &str = "build.rs";
pub(crate) const RUST_MAIN_FILE: &str = "main.rs";

/// SQL predicate matching `file` rows (under column/alias `column`, e.g. `"path"` or `"f.path"`) whose extension belongs to `resolver`.
pub fn sql_like(column: &str, resolver: Resolver) -> String {
    let parts: Vec<String> = LANGS
        .iter()
        .filter(|lang| lang.resolver == resolver)
        .flat_map(|lang| lang.grammars)
        .flat_map(|grammar| grammar.extensions)
        .map(|ext| format!("{column} LIKE '%.{ext}'"))
        .collect();
    if parts.is_empty() { "0".to_string() } else { format!("({})", parts.join(" OR ")) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_of_path_picks_language_and_grammar() {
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
            ("src/lib.rs", Some("rs")),
            (".ts", Some("ts")),
            // Declaration files and stubs are not indexed.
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
        let languages: Vec<_> = ["a.ts", "a.tsx", "a.js", "a.py", "a.go", "A.java", "lib.rs"].iter().map(|path| LANGS.iter().position(|lang| std::ptr::eq(lang, of(path).unwrap()))).collect();
        assert_eq!(languages, [Some(0), Some(0), Some(0), Some(1), Some(2), Some(3), Some(4)], "JavaScript and TypeScript share a row; Python, Go, Java and Rust each have their own");
    }

    #[test]
    fn config_files_skipped_folders_and_module_files_are_told_by_name() {
        let config = ["package.json", "package-lock.json", "pnpm-lock.yaml", "yarn.lock", "bun.lock", "tsconfig.json", "tsconfig.build.json", "jsconfig.json"];
        let markers = ["pyproject.toml", "setup.py", "setup.cfg"];
        for name in config.iter().chain(&markers).chain(&["go.mod", "go.work", "Cargo.toml"]) {
            assert!(is_config(name), "{name}");
        }
        assert!(!is_marker("go.mod") && !is_marker("go.work") && !is_marker("Cargo.toml"), "Go and Rust manifests do not go down Python's root-collecting path");
        for name in ["tsconfig.ts", "config.json", "package.json5", "requirements.txt", "Cargo.lock", "go.sum", "go.mod.bak"] {
            assert!(!is_config(name) && !is_marker(name), "{name}");
        }
        assert!(markers.iter().all(|name| is_marker(name)) && !config.iter().any(|name| is_marker(name)));
        assert!(skips("node_modules") && !skips("vendor") && !skips("src"));
        assert!(is_module("b/m.py") && is_module("b/m.pyi") && !is_module("b/m.ts") && !is_module("b"));
    }

    #[test]
    fn tells_names_a_whole_re_export_does_not_pass_on() {
        let hides = |path: &str, name: &str| of(path).unwrap().hidden.hides(name);
        assert!(hides("a.ts", "default") && !hides("a.ts", "defaults") && !hides("a.ts", "_private"));
        assert!(hides("a.py", "_private") && hides("a.py", "__all__") && !hides("a.py", "default") && !hides("a.py", "public"));
        assert!(!hides("a.go", "private") && !hides("a.go", "Public") && !hides("a.go", "_") && !hides("a.go", "default"));
    }

    /// Tells which files the Go row's build (linux/amd64, cgo off) leaves out. The expected answers are the rules by which the Go tool (go/build) selects files.
    #[test]
    fn tells_go_files_the_fixed_build_leaves_out_by_name_build_line_and_import() {
        let build = of("a.go").unwrap().build.as_ref().unwrap();
        assert!(of("a.ts").unwrap().build.is_none() && of("a.py").unwrap().build.is_none());
        let kept = |name: &str, source: &str| !build.excludes(name, source, std::iter::empty());

        // Expression build lines. The only true tags are linux, amd64, unix, gc and release tags (go1.N). cgo, ignore and tags a repository makes up are false.
        for (expression, want) in [
            ("linux", true), ("amd64", true), ("unix", true), ("gc", true), ("go1.18", true), ("go1.1", true),
            ("windows", false), ("arm64", false), ("cgo", false), ("ignore", false), ("gofuzz", false), ("gccgo", false), ("go1", false), ("go1.x", false), ("go2.1", false),
            ("!windows", true), ("!linux", false), ("!cgo", true), ("!ignore", true),
            ("linux && amd64", true), ("linux && cgo", false), ("windows || linux", true), ("windows || darwin", false),
            // && binds tighter than ||. Parentheses may nest and spaces are optional.
            ("windows || linux && cgo", false), ("linux || windows && cgo", true), ("(windows || linux) && !cgo", true), ("!(windows || linux)", false),
            ("!(windows || (darwin && !linux))", true), ("((linux))", true), ("linux&&amd64||windows", true), ("  linux\t&&  !windows", true),
            // The Go tool rejects a file whose expression cannot be read. So the file is left out.
            ("", false), ("linux &&", false), ("|| linux", false), ("(linux", false), ("linux)", false), ("!!windows", false), ("!", false),
            ("linux amd64", false), ("linux & amd64", false), ("linux,amd64", false), ("a-b || linux", false), ("!(windows", false),
        ] {
            assert_eq!(kept("a.go", &format!("//go:build {expression}\n\npackage p\n")), want, "//go:build {expression}");
        }

        // Where a build line sits. (source, whether this build includes it)
        for (source, want) in [
            ("package p\n", true),
            ("", true),
            // A build line still counts after blank lines and other comments. An expression line may sit right above the package clause.
            ("// Copyright\n\n// doc\n//go:build windows\n\npackage p\n", false),
            ("\n\n// Copyright\n\n//go:build linux\n// doc\npackage p\n", true),
            ("//go:build windows\npackage p\n", false),
            ("\t//go:build windows\r\n\r\npackage p\r\n", false),
            ("//go:build\twindows\n\npackage p\n", false),
            // Text after the package clause, inside a block comment, or with a different head is not a build line.
            ("package p\n\n//go:build windows\n", true),
            ("/*\n//go:build windows\n*/\n\npackage p\n", true),
            ("/* a\n*/ /* b\n//go:build windows\n*/\npackage p\n", true),
            ("/* doc */ //go:build windows\npackage p\n", true),
            ("// go:build windows\n\npackage p\n", true),
            ("//go:buildx windows\n\npackage p\n", true),
            // A line after a block comment ends is a build line.
            ("/* doc */\n//go:build windows\n\npackage p\n", false),
            ("/*\ndoc\n*/ // tail\n//go:build windows\npackage p\n", false),
            // The Go tool rejects two expression lines.
            ("//go:build linux\n//go:build linux\n\npackage p\n", false),
            // Old lines. Within a line, a space means or, a comma means and, and an exclamation mark means not. With several lines, all must be true.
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
            // An old line without tags, a double exclamation mark, or a bare exclamation mark is false. An exclamation mark before characters that cannot be a tag is true. That is how the Go tool reads them.
            ("// +build\n\npackage p\n", false),
            ("// +build !!linux\n\npackage p\n", false),
            ("// +build !\n\npackage p\n", false),
            ("// +build !a-b\n\npackage p\n", true),
            ("// +build linux,,amd64\n\npackage p\n", false),
            // An old line is a build line only if a blank line follows it. Not after a block comment, not after the package clause, not with a different head.
            ("// +build windows\npackage p\n", true),
            ("// +build windows\n// doc\npackage p\n", true),
            ("/* doc */\n// +build windows\n\npackage p\n", true),
            ("/*\n// +build windows\n\n*/\npackage p\n", true),
            ("package p\n\n// +build windows\n\n", true),
            ("// +buildx windows\n\npackage p\n", true),
            ("// a +build windows\n\npackage p\n", true),
            // If there is an expression line, old lines are not read.
            ("//go:build linux\n// +build windows\n\npackage p\n", true),
            ("// +build linux\n\n//go:build windows\n\npackage p\n", false),
        ] {
            assert_eq!(kept("a.go", source), want, "{source:?}");
        }

        // File names. Before the first dot, drop a trailing _test and look at the last one or two words. Constrained only by OS and architecture names.
        for (name, want) in [
            ("x_linux.go", true), ("x_windows.go", false), ("x_amd64.go", true), ("x_arm64.go", false),
            ("x_linux_amd64.go", true), ("x_linux_arm64.go", false), ("x_windows_amd64.go", false), ("x_js_wasm.go", false),
            ("x_windows_test.go", false), ("x_linux_test.go", true), ("x_linux_arm64_test.go", false), ("x_test.go", true),
            // A name that is only an OS is not constrained. The word before the first underscore is not read.
            ("linux.go", true), ("windows.go", true), ("windows_test.go", true), ("windows_amd64.go", true), ("windows_arm64.go", false),
            // unix is a tag but not a file name word. Words not at the end and words after the first dot are not read either.
            ("x_unix.go", true), ("x_windows_util.go", true), ("x_test_windows.go", false), ("x.gen_windows.go", true), ("a_b_c_plan9.go", false),
            ("x.go", true), ("_windows.go", false), ("x_.go", true),
            // Names starting with an underscore or a dot are in no build.
            ("_x.go", false), (".x.go", false), ("_x_linux.go", false), ("_x_test.go", false), ("x._y.go", true),
        ] {
            assert_eq!(kept(name, "package p\n"), want, "{name}");
        }
        assert!(!kept("x_linux.go", "//go:build windows\n\npackage p\n") && !kept("x_windows.go", "//go:build linux\n\npackage p\n"), "both the name and the build line must fit");

        // The build has cgo off, so files that import C are left out.
        assert!(build.excludes("a.go", "package p\n", ["fmt", "C"].into_iter()));
        assert!(!build.excludes("a.go", "package p\n", ["fmt", "example.com/C", "c"].into_iter()));
    }

    /// Fails once another file starts telling languages apart by extension. Tests write file names, so only the code before the tests is checked.
    #[test]
    fn extensions_are_written_only_in_this_file() {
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
                // Rust and SQL comments are not checked.
                if line.trim_start().starts_with("//") || line.trim_start().starts_with("--") {
                    continue;
                }
                // If a name continues after it, it is another word (.js in .json).
                let ends = |from: usize| !line[from..].starts_with(|next: char| next.is_alphanumeric() || next == '_');
                if words.iter().any(|word| line.match_indices(word.as_str()).any(|(from, _)| ends(from + word.len()))) {
                    found.push(format!("{}:{}: {}", entry.file_name().to_string_lossy(), at + 1, line.trim()));
                }
            }
        }
        assert!(found.is_empty(), "language extensions written outside src/lang.rs:\n{}", found.join("\n"));
    }
}
