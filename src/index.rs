//! Keeps the graph in SQLite and matches it to the current state of the disk.
//!
//! Matching is done by `Index::sync` alone. However many times it runs, the result equals "a graph indexed from scratch from the current disk".
use std::{
    cell::{OnceCell, RefCell},
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, hash_map::Entry},
    ffi::OsString,
    fs, io,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    process::Command,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use ignore::{IncrementalIgnore, WalkBuilder};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, config::DbConfig, ffi, params};

use serde_json::json;

use crate::{
    extract::{self, Binding, Extractor, Facts, Import, Late, MADE, NAMED, SUPERCLASS, Symbol},
    lang::{self, Lang},
    node_packages::NodePackages,
    python_refresh,
    query::{Confirmed, Judged, Of, confirmed_with, each, judge, typed_links},
    rust_read::{IMPL, LET},
    rust_shared::{self, Shared},
    rust::RustWorkspace,
    ts_types::{names_from_outside, own_globals},
    typescript::TypeScriptImports,
};

/// Raise this when the storage format changes. If it differs, the index is discarded and rebuilt.
pub const FORMAT: &str = "37";
/// Number of calls sorted out in one `settle`. It cuts at file boundaries, so one file with many calls can exceed it. An edit that arrives meanwhile waits for it to end (vscode: about 0.15 seconds).
pub const SETTLE: usize = 32_000;
/// Number of calls one worker takes when sorting in parallel. A worker opens a connection and reads the types its calls lead to anew.
pub const SHARE: usize = 6_400;
/// An edit's own calls are sorted out while it is applied if they are no more than this.
const AT_ONCE: usize = 4000;
/// Number of SQL statements prepared per connection. Rewriting one file takes seventeen statements.
/// With the library default (16) those statements push each other out and are prepared again for every file (the first index of outline was 4.5% longer).
const STATEMENTS: usize = 64;
/// How long to wait for another worktree's writes to finish when copying its index. Past this, that worktree is skipped. The server waits on its way up.
pub const DONOR_WAIT: Duration = Duration::from_secs(2);
/// Copy temp files older than this are taken as left by a dead process and removed. A live copy takes seconds.
const LEFTOVER: Duration = Duration::from_secs(600);
/// So many files depending on edited Python files are searched for calls to sort again while the edit is applied.
const FEW: usize = 32;
/// Name of the copy temp file. The process id is appended.
const STAGED: &str = "index.sqlite.seed-";
/// Maximum wait for the refresh lock and initialization races.
const WRITE_WAIT: Duration = Duration::from_secs(600);

const SCHEMA: &str = "
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
-- shape is the fingerprint of the rows read from this file when sorting other files' calls (`shape`). If an edit leaves it unchanged, only that file's calls are sorted again.
CREATE TABLE file (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE, hash INTEGER NOT NULL, unreadable INTEGER NOT NULL, shape INTEGER NOT NULL);
-- Definitions. binding is where the name is bound: module (file top level), local (inside a function or block),
-- member (a member called on instances of container), static (a member called directly on the container name), shared (both; Python methods), type (a TypeScript interface at the file's top level, which is not a value). NULL for definitions not reachable by name.
-- returns is the name of the type a Java method or a Rust function returns. As written; at query time it is followed through this file's imports to the defining file.
--   '<k>' is a member returning its class's type parameter at position k, which the walk fills from the classes it climbed (FILLED in query.rs).
-- passes is 1 for a Rust function that returns the same type as its first argument (fn add<T>(o: T) -> T). The type of the argument value is that call's arg.
-- arity is the argument count a method takes, in languages that tell overloads apart by count (Java). With varargs it is the parameter count negated (accepts one fewer and up).
--   NULL when the parameter list could not be read (accepts any count), and for other languages and definitions.
-- params holds the parameter types written on a method, for languages that tell overloads apart by parameter types (Java). Joined with commas as written, without whitespace; varargs get a trailing ....
--   Same-named methods in an ancestor and a descendant override each other only if this text is equal. NULL when the list could not be read, and for other languages and definitions.
-- access is the access of a Java method that is not public: '-' private, '#' protected, '~' package; otherwise NULL.
-- written is what a Java, Rust or Go type, method, function or (Go) variable writes, with type parameters and type arguments (`java.rs`, `rust_read.rs`, `go_read.rs`), and what a Python class, function or top-level variable writes, with the values it gives where it writes no type (`python_read.rs`). NULL for TypeScript and JavaScript, which have table typing.
CREATE TABLE symbol (id INTEGER PRIMARY KEY, file INTEGER NOT NULL, name TEXT NOT NULL, kind TEXT NOT NULL,
    container TEXT, binding TEXT, line INTEGER NOT NULL, end_line INTEGER NOT NULL, returns TEXT, passes INTEGER NOT NULL, arity INTEGER, params TEXT, access TEXT, written TEXT);
CREATE INDEX symbol_by_file ON symbol (file, name);
CREATE INDEX symbol_by_name ON symbol (name);
-- Go variables whose type is that of an expression, which may name a method (`sync` 6).
CREATE INDEX symbol_by_value ON symbol (file) WHERE substr(written, 1, 1) = '=';
-- Calls. caller is the enclosing definition, target the definition settled within the same file.
-- A lexical call with a NULL target is an imported or global name. Imported names are linked through imports at query time.
-- receiver is, for a call through an object, the name when the object is a single name not bound in this file. If imported, it is linked through imports at query time.
--   On a bare Python call of a name a function or class binds, what that name is defined or imported as, or '' if expr says it. Such a call is not of what the file imports.
--   It is also a top-level class of this file when the call reaches a static member through the class's ancestors (C.f() lacking C's own static f).
-- via is the name when the object is an instance of the type written with that name, and field is the property name when the object is a property of that instance (x in this.x.f(); Java, Rust).
--   Members are looked up in that type and its ancestors at query time (typed).
--   For a bare TypeScript call of a name that holds a value it is '=', and after it the name written there if what it calls has another: const { f: g } = x; g() calls f (`HELD` in extract.rs).
-- value is the call when the object is the value that call in the same file returned (f() in f().g()). The member is looked up in the returns of the definition that call links to.
-- arg is the type name of the first argument in a Rust call (a name with a written type). As written; at query time it is followed through this file's imports.
-- arity is the argument count written in a Java method call. NULL when the argument list could not be read, and for other calls.
-- Java bare method calls, this.f() and this(...) get a same-file target when exactly one method of that name in the enclosing type fits the argument count.
-- free is 1 for a Java bare method call when no enclosing or outer type declares that name and none can hold members the engine does not read; otherwise NULL.
--   Only these calls link to statically imported methods (STATIC_IMPORTED in query.rs).
-- outer is 'fixed' for a call that never runs an overriding method (`hierarchy.rs`); otherwise NULL.
-- expr is what a call is made on: with its arguments for Java, Rust, Go and Python (`java.rs`, `rust_read.rs`, `go_read.rs`, `python_read.rs`), for a call through an object in TypeScript and JavaScript as `ts_read.rs` describes. NULL for other languages.
CREATE TABLE call (id INTEGER PRIMARY KEY, file INTEGER NOT NULL, line INTEGER NOT NULL, name TEXT NOT NULL, lexical INTEGER NOT NULL,
    caller INTEGER, target INTEGER, receiver TEXT, via TEXT, field TEXT, value INTEGER, arg TEXT, arity INTEGER, free INTEGER, outer TEXT, expr TEXT);
CREATE INDEX call_by_file ON call (file, name);
CREATE INDEX call_by_name ON call (name);
CREATE INDEX call_by_target ON call (target);
CREATE INDEX call_by_value ON call (value) WHERE value IS NOT NULL;
-- Calls whose expr holds a method reference, which no row names (`narrow_moved`).
CREATE INDEX call_by_reference ON call (file) WHERE instr(expr, 'm(') > 0;
-- Bare Python calls of a name a function or class binds: the definition may have any other name (`python_typed` in query.rs).
CREATE INDEX call_by_other_name ON call (file) WHERE lexical = 1 AND receiver IS NOT NULL;
-- Types written in the source. type is the type name written on property name of class holder. A property whose type is not written as one name has type ''.
-- If name is '', it is an ancestor holder names with extends.
-- A name starting with ':' is a static property of class holder (TypeScript, JavaScript).
-- Names are as written. At query time they are followed through this file's imports to the defining file.
-- A name '<impl>' is a Rust trait impl of holder, written out in type (`rust_read.rs`). With rank 1, holder is a trait and the impl is for a type parameter.
-- A row of holder '.' says only that a Java file writes a type with its package (`NAMED` in extract.rs).
-- rank says more of an ancestor (name ''), with the numbers `SUPERCLASS`, `SAME` and `EITHER` of extract.rs; otherwise 0.
CREATE TABLE typed (file INTEGER NOT NULL, holder TEXT NOT NULL, name TEXT NOT NULL, type TEXT NOT NULL, rank INTEGER NOT NULL);
CREATE INDEX typed_by_holder ON typed (file, holder, name);
-- What each name a TypeScript or JavaScript file declares is: a class with its members, an interface, an alias, a function, a variable, an enum. text is as `ts_read.rs` describes.
-- 'NS.f' is what namespace NS declares, 'C~0' the first C declared inside a function. The row named '' holds the values the expr of the file's calls share.
CREATE TABLE typing (file INTEGER NOT NULL, name TEXT NOT NULL, text TEXT NOT NULL, PRIMARY KEY (file, name)) WITHOUT ROWID;
-- Exported names. With local, defined in this file; with from_name, a re-export. name '*' is export * from.
-- from_file is an indexed file; from_other is the path of a non-indexed file in the repository (declaration files, json, ...) or of a Python namespace package (a folder without __init__.py).
--   For TypeScript and JavaScript also the path a file of the repository would have that is not there. Without either the import is of something outside the repository.
-- A Go file writes one row with name '' holding its package name as local. Files in the same folder with the same such name form one package.
-- A Java file also writes one row with name '' holding its package clause's name as local (no row without a package clause). Each top-level type is a row whose name and local are that name.
--   A Java package is this name, not a folder. Files in several folders with different source roots can be one package.
--   A member type whose simple name no other type in the file has is a row too: name is its path from the top-level type ('Outer.Inner'), local its simple name.
CREATE TABLE export (file INTEGER NOT NULL, name TEXT NOT NULL, local TEXT, from_spec TEXT, from_file INTEGER, from_other TEXT, from_name TEXT, late INTEGER);
CREATE INDEX export_by_file ON export (file, name);
-- From a definition to what it is exported as. A file can export thousands.
CREATE INDEX export_by_local ON export (file, local);
CREATE INDEX export_by_from ON export (from_file, file);
CREATE INDEX export_by_other ON export (from_other) WHERE from_other IS NOT NULL;
-- Imported names. target, other are the file the import string points to; def_file, def_name the definition at the end of the re-export chain.
--   In Go, Python and Rust a def_name without a def_file is the path of the package, module or item outside the repository that the name is known to stand for.
-- A member called through a whole-module import name (ns.f()) is one row too. name is f, local is 'ns.f'. In Python only names used without a call have such a row.
-- What functions and classes of a Python file import has local 'module:name', after what is imported ('module:name.f' for a member used through it).
-- A Go import points to a package folder, not a file. That folder goes in other. The repository folder is ''; NULL if unresolved.
-- A Go file writes a row with spec '' for each name called bare but not bound in that file. name and local are that name.
-- If only one file of the same package exports that name, def_file, def_name are that definition. It is settled the same way as a bare call of an imported name.
-- Each name called through an unbound name p (p.X()) also gets a row with spec ''. name is X, local is 'p.X'.
-- If p is the name of one package this file imports and only one file of that package exports X, it is that definition. Settled the same way as a member called through a whole-module import name.
-- A Java import is one row per statement. spec is the written name, prefixed with 'static ' if static and suffixed with '.*' if it ends in *.
--   import a.b.C;          name 'C', local 'C', target is the file declaring C, def is that file's C. The same row as TypeScript's import { C }, so new C() and C.m() link the same way.
--   import a.b.C.D;        name 'D', local 'D', target is the file declaring top-level type C. def is that file's export row 'C.D' if it has one (below), else empty.
--   import static a.b.C.m; name 'm', local 'm', target is the file declaring C. m is not an exported name, so def is empty. The holder to search for members (C) is the second-to-last segment of spec.
--   import static a.b.C.*; name '*', local '', target is the file declaring C, def is (that file, '*').
--   import a.b.C.*;        if a.b.C resolves as a type, the same as static. Otherwise a package.
--   import a.b.*;          name '*', local '', and if files of package a.b are in the repository, other is the package name 'a.b', not a path.
--   If unresolved (outside the repository, or one of several files declaring the same type cannot be picked) or a type of the unnamed package, target and other are empty.
--   Some rows are not import statements: spec is '' and name, local are a type name the file uses but does not declare (T in new T(), T.f()). Only files with a package line have them.
--     def is the top-level type of that name in the same package, else the type from the only star-imported package that has it (`java_scope`). target and other are empty.
--     So new T() and T.f() link the same way as calls through import {C}. Rows importing a member type are linked separately by MEMBER_TYPE in query.rs.
--   Nor is a row whose local has a dot: a type or member reached through an imported type (Outer.Inner) or written with its package.
-- late says that the import does not load the other file when this one loads (`extract::Late`). It holds for a re-export too. NULL if it does.
CREATE TABLE import (file INTEGER NOT NULL, spec TEXT NOT NULL, name TEXT NOT NULL, local TEXT NOT NULL,
    target INTEGER, other TEXT, def_file INTEGER, def_name TEXT, late INTEGER);
CREATE INDEX import_by_file ON import (file, local);
CREATE INDEX import_by_target ON import (target, file) WHERE target IS NOT NULL;
CREATE INDEX import_by_def ON import (def_file, def_name, file) WHERE def_file IS NOT NULL;
CREATE INDEX import_by_other ON import (other) WHERE other IS NOT NULL;
-- Names given another name where they are imported (`python_typed` in query.rs).
CREATE INDEX import_renamed ON import (name, local) WHERE local <> name AND instr(local, '.') = 0 AND instr(local, ':') = 0;
-- The empty-spec rows alone, with every column the walk reads from them (SIBLING, SIBLINGS, BRIDGE and RENAMED in query.rs). Each judging connection collects them once per chunk;
-- without this index that read scans the whole table (vscode: 330,194 rows, 16 of them empty-spec, read by every worker of every chunk).
CREATE INDEX import_by_package ON import (def_file, def_name, file, local, name) WHERE spec = '';
-- Uses that are not calls (`uses.rs`): one row per file and name, at holds the lines and kinds packed. def is the definition of the same file the name means,
-- 0 for a name linked at query time through this file's import row of that local name. '>X' is the name X that a re-export statement gives other files (the export row X).
CREATE TABLE use (file INTEGER NOT NULL, name TEXT NOT NULL, def INTEGER NOT NULL, at BLOB NOT NULL, PRIMARY KEY (file, name, def)) WITHOUT ROWID;
-- Ancestors that types name (`hierarchy.rs`). name and def as in use. sub is the type that has the ancestor, 0 if it is of another file: then by is the name this file gives it.
-- kind is that of the use: 2 extends, 3 implements, or 4 if sub is only another name for name (Go). line and last are the lines of the declaration that says so (the impl in Rust).
CREATE TABLE base (file INTEGER NOT NULL, name TEXT NOT NULL, def INTEGER NOT NULL, sub INTEGER NOT NULL, by TEXT NOT NULL, line INTEGER NOT NULL, last INTEGER NOT NULL, kind INTEGER NOT NULL,
    PRIMARY KEY (file, name, def, sub, by, line, last, kind)) WITHOUT ROWID;
-- What the methods of a Go file take and give, by type and name (`go_sets.rs`). A row without a name is about the type: what it embeds that `base` cannot name, or what another name for a type stands for.
CREATE TABLE signature (file INTEGER NOT NULL, holder TEXT NOT NULL, name TEXT NOT NULL, symbol INTEGER NOT NULL, text TEXT NOT NULL, PRIMARY KEY (file, holder, name, symbol)) WITHOUT ROWID;
-- Rust macros (`rust_shared.rs`): what a file defines and what it says about where macros are seen, and in the row 'calls' the names of the macros its content hangs on.
CREATE TABLE macro (file INTEGER NOT NULL, how TEXT NOT NULL, name TEXT NOT NULL, text TEXT NOT NULL);
CREATE INDEX macro_by_file ON macro (file);
-- Config read while resolving TypeScript and JavaScript imports and re-exports. Connections that receive notifications differently read the same config again.
CREATE TABLE typescript_input (path TEXT PRIMARY KEY) WITHOUT ROWID;
-- Calls through an object, sorted ahead by which way the query answers them. Call call of file file called name name.
-- tied are calls confirmed as members of file def by following written types, name being the member's; loose are unconfirmed calls that could not be settled anywhere.
-- holder is the container of the definition a tied call reaches ('' for none), which tells same-named members of one file apart.
-- Calls of the same name on the same file, line and enclosing definition keep one row. That is how the query's answer counts them.
-- A tied line that reaches several holders of one file has a row for each, numbered by again from 0. So the rows with again 0 count the lines that reach the name.
-- loose_file is the number of loose rows per name and file. Common names have many unconfirmed calls, so they are not counted per query but read in path order, the order of the answer.
-- Its outside is the number of calls of that name known to be of something outside the repository. They have no row of their own.
CREATE TABLE tied (def INTEGER NOT NULL, name TEXT NOT NULL, file INTEGER NOT NULL, call INTEGER NOT NULL, again INTEGER NOT NULL, holder TEXT NOT NULL, PRIMARY KEY (def, name, file, call, again)) WITHOUT ROWID;
CREATE INDEX tied_by_file ON tied (file);
CREATE TABLE loose (name TEXT NOT NULL, file INTEGER NOT NULL, call INTEGER NOT NULL, PRIMARY KEY (name, file, call)) WITHOUT ROWID;
CREATE TABLE loose_file (name TEXT NOT NULL, path TEXT NOT NULL, file INTEGER NOT NULL, n INTEGER NOT NULL, outside INTEGER NOT NULL, PRIMARY KEY (name, path)) WITHOUT ROWID;
-- Files whose calls must be sorted again. If there is any row, the query does not use the sorted results and sorts on the spot.
-- seed 1 means rows other files read from that file, or its imports, changed, and the widening to files that follow types through that file has not happened yet.
CREATE TABLE stale (file INTEGER PRIMARY KEY, seed INTEGER NOT NULL);
-- Names of TypeScript files that came to mean something else, or with export 1 names those files export, for as long as the files that read them are not all in stale (`follow`). done 1: followed already.
CREATE TABLE moved (file INTEGER NOT NULL, export INTEGER NOT NULL, name TEXT NOT NULL, done INTEGER NOT NULL, PRIMARY KEY (file, export, name)) WITHOUT ROWID;
CREATE INDEX moved_waiting ON moved (file) WHERE done = 0;
-- Definitions of edited Python files that changed, from which the files to sort again are found by the names calls and definitions write (`python_refresh.rs`). owner is a class, '' for the top level or '^' for a function.
CREATE TABLE renamed (file INTEGER NOT NULL, name TEXT NOT NULL, owner TEXT NOT NULL, PRIMARY KEY (file, name, owner)) WITHOUT ROWID;
";

/// What to look at again.
pub enum Scan<'a> {
    /// Walk the folders and look at every file. Used for the first index and when the server starts.
    Everything,
    /// Look only at paths notified as changed.
    Paths(&'a [PathBuf]),
}

#[derive(Debug, Default, PartialEq)]
pub struct Report {
    pub added: usize,
    pub removed: usize,
    pub modified: usize,
    /// The file set or config may have changed, so every import was resolved again.
    pub structural: bool,
    /// Number of links matched again in files that were not edited.
    pub relinked: usize,
    /// The graph changed and the snapshot went up.
    pub changed: bool,
}

pub struct Index {
    root: PathBuf,
    db: Connection,
    typescript: TypeScriptImports,
    /// Roots for resolving Python imports. Discarded and found again when the file set or config changes.
    python: Option<Python>,
    /// Module map for resolving Go imports. Discarded and rebuilt when the file set or config changes.
    go_modules: Option<GoModules>,
    /// Repository-relative `Cargo.toml` paths when Rust files are indexed. Discarded and refreshed when the file set or config changes.
    rust_configs: Option<Vec<String>>,
    /// One per thread that reads files.
    extractors: Vec<Extractor>,
    /// Paths among non-indexed files whose existence is already reflected in the graph.
    /// So that files that keep changing, such as build output, do not make the folders be walked again every time.
    seen: HashSet<PathBuf>,
    /// Folders and links seen on the last folder walk. Repository-relative paths. Recorded because once a path is gone, whether it was a folder cannot be known.
    folders: HashSet<String>,
}

pub type Error = Box<dyn std::error::Error + Send + Sync>;

/// Default path of the index file inside a worktree without creating directories or copying a donor index.
pub fn default_db_path(root: &Path) -> PathBuf {
    root.join(".galpi").join("index.sqlite")
}

/// Read-only counts from a ready index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexCounts {
    pub files: i64,
    pub symbols: i64,
    pub calls: i64,
    pub imports: i64,
    pub tied: i64,
    pub loose: i64,
    pub stale: i64,
}

/// Read-only inspection of a worktree's index state. Never creates directories or opens the database for writing.
#[derive(Debug, Clone)]
pub struct IndexStatus {
    pub path: Option<PathBuf>,
    /// One of `"no_project"`, `"missing"`, `"uninitialized"`, `"format_mismatch"`, `"not_an_index"`, `"unreadable"`, or `"ready"`.
    pub state: &'static str,
    pub format: Option<String>,
    pub expected_format: &'static str,
    pub root: Option<String>,
    pub root_matches: Option<bool>,
    pub revision: Option<String>,
    pub counts: Option<IndexCounts>,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub error: Option<String>,
}

/// Inspects an index strictly read-only without creating `.galpi/`, seeding a donor, or upgrading the schema.
pub fn inspect(root: Option<&Path>, db: Option<&Path>) -> IndexStatus {
    let canonical_root = root.and_then(|r| fs::canonicalize(r).ok().or_else(|| Some(r.to_path_buf())));
    let db_path = db.map(Path::to_path_buf).or_else(|| canonical_root.as_deref().map(default_db_path));
    let mut out = IndexStatus {
        path: db_path.clone(),
        state: "no_project",
        format: None,
        expected_format: FORMAT,
        root: None,
        root_matches: None,
        revision: None,
        counts: None,
        db_bytes: 0,
        wal_bytes: 0,
        error: None,
    };
    let Some(path) = db_path else { return out };
    let Ok(meta_fs) = fs::metadata(&path) else {
        out.state = "missing";
        return out;
    };
    out.db_bytes = meta_fs.len();
    out.wal_bytes = fs::metadata(beside(&path, "-wal")).map(|m| m.len()).unwrap_or(0);
    if out.db_bytes == 0 {
        out.state = "uninitialized";
        return out;
    }
    let conn = match Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
        Ok(conn) => conn,
        Err(error) => {
            out.state = "unreadable";
            out.error = Some(error.to_string());
            return out;
        }
    };
    let _ = conn.busy_timeout(Duration::from_millis(500));
    let mut inspect_db = || -> rusqlite::Result<Result<(), (&'static str, Option<String>)>> {
        let tx = conn.unchecked_transaction()?;
        let (objects, tables): (i64, i64) = tx.query_row(
            "SELECT COUNT(*), COALESCE(SUM(type = 'table' AND name IN ('meta', 'file', 'symbol', 'call', 'export', 'import')), 0) FROM sqlite_master",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if objects == 0 {
            return Ok(Err(("uninitialized", None)));
        }
        let has_meta_cols: bool = tx.query_row("SELECT COUNT(*) = 2 FROM pragma_table_info('meta') WHERE name IN ('key', 'value')", [], |row| row.get(0))?;
        if tables != 6 || !has_meta_cols {
            return Ok(Err(("not_an_index", None)));
        }
        let format = meta(&tx, "format")?;
        let stored_root = meta(&tx, "root")?;
        let stored_instance = meta(&tx, "instance")?;
        let stored_counter = meta(&tx, "counter")?;
        let valid_meta = format.as_ref().and_then(|f| f.parse::<u32>().ok()).is_some_and(|f| f > 0)
            && stored_root.as_deref().is_some_and(|r| Path::new(r).is_absolute())
            && stored_instance.as_deref().is_some_and(|i| u64::from_str_radix(i, 16).is_ok())
            && stored_counter.as_deref().is_some_and(|c| c.parse::<u64>().is_ok());
        if !valid_meta {
            return Ok(Err(("not_an_index", None)));
        }
        out.format = format.clone();
        out.root = stored_root.clone();
        out.root_matches = canonical_root.as_ref().zip(stored_root.as_deref()).map(|(work, stored)| Path::new(stored) == work);
        out.revision = Some(format!("{}.{}", stored_instance.unwrap_or_default(), stored_counter.unwrap_or_default()));
        if format.as_deref() != Some(FORMAT) {
            return Ok(Err(("format_mismatch", None)));
        }
        let counts = tx.query_row(
            "SELECT (SELECT COUNT(*) FROM file), (SELECT COUNT(*) FROM symbol), (SELECT COUNT(*) FROM call),
                    (SELECT COUNT(*) FROM import), (SELECT COUNT(*) FROM tied), (SELECT COUNT(*) FROM loose), (SELECT COUNT(*) FROM stale)",
            [],
            |row| {
                Ok(IndexCounts {
                    files: row.get(0)?,
                    symbols: row.get(1)?,
                    calls: row.get(2)?,
                    imports: row.get(3)?,
                    tied: row.get(4)?,
                    loose: row.get(5)?,
                    stale: row.get(6)?,
                })
            },
        )?;
        out.counts = Some(counts);
        Ok(Ok(()))
    };
    match inspect_db() {
        Ok(Ok(())) => out.state = "ready",
        Ok(Err((state, err))) => {
            out.state = state;
            out.error = err;
        }
        Err(error) => {
            out.state = "unreadable";
            out.error = Some(error.to_string());
        }
    }
    out
}

/// Default place of the index file. It is inside the worktree, so each worktree has its own.
/// If there is no file, copy in the index of another worktree of the same repository. If that fails, say so in one line and leave it empty. Then indexing starts from scratch.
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

/// Copies the index of another worktree of the same repository into the index place `db`. Returns the worktree copied from. None if nothing usable exists.
/// The copied graph belongs to that worktree. Queries do not read it until the first `sync` matches it to this worktree's files (`view`).
fn seed(root: &Path, db: &Path) -> Result<Option<PathBuf>, Error> {
    // Placed where only a write log remains, SQLite would apply that log to the placed file and corrupt it.
    if beside(db, "-wal").exists() {
        return Err(format!("{} is in the way", beside(db, "-wal").display()).into());
    }
    let root = fs::canonicalize(root)?;
    let Some(found) = listed(&root) else { return Ok(None) };
    let Some(donors) = donors(&root, found) else { return Ok(None) };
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

/// The worktrees of the repository `root` is a worktree of, by canonical path. None if git does not say.
fn listed(root: &Path) -> Option<Vec<(PathBuf, Option<String>)>> {
    let listed = Command::new("git").arg("-C").arg(root).args(["worktree", "list", "--porcelain"]).output().ok().filter(|listed| listed.status.success())?;
    Some(worktrees(&String::from_utf8_lossy(&listed.stdout)).into_iter().filter_map(|(path, head)| Some((fs::canonicalize(path).ok()?, head))).collect())
}

/// Whether both folders are worktrees of one repository. Both are canonical.
pub(crate) fn siblings(ours: &Path, other: &Path) -> bool {
    listed(ours).is_some_and(|found| found.iter().any(|(path, _)| path == ours) && found.iter().any(|(path, _)| path == other))
}

/// (folder, checked-out commit) from `git worktree list --porcelain`. Repository-only entries (bare) are left out.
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

/// The order of worktrees to copy from. Those whose checked-out commit equals this worktree's come first, then git's order. All paths are canonical.
/// None if this worktree is not in the list. If a folder inside a worktree was given as the root, another worktree's index has paths relative to a different folder and cannot be used.
fn donors(ours: &Path, listed: Vec<(PathBuf, Option<String>)>) -> Option<Vec<PathBuf>> {
    let head = listed.iter().find(|(path, _)| path == ours)?.1.clone();
    let (mut same, other): (Vec<_>, Vec<_>) = listed.into_iter().filter(|(path, _)| path != ours).partition(|(_, found)| *found == head);
    same.extend(other);
    Some(same.into_iter().map(|(path, _)| path).collect())
}

/// SQLite files next to `db` (`-wal`, `-shm`).
fn beside(db: &Path, suffix: &str) -> PathBuf {
    let mut name = db.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// Temp files during a copy. If dropped without being placed, those names are removed. Removed after placing, only the placed name remains.
struct Staged(PathBuf);

impl Staged {
    /// Removes leftovers with the same name first. If someone else's write log remains, it is applied when the copied file is opened.
    /// Block cloning (clonefile on macOS) needs the target name to be free.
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

/// A committed snapshot copied from another worktree's index. It still carries that index's `instance`, so it cannot be placed.
pub struct Taken(Staged);

/// Carries a new `instance` and has its write log folded in, whole as one file. `place` takes only this.
pub struct Adopted(Staged);

/// Copies a committed snapshot of another worktree's (`donor`) index `from` into `staged` and its `-wal`.
/// Copies while holding that index's write lock. Meanwhile no commit is appended to the write log and the log is not rewritten from the start.
/// Pages other connections copy into the main file by checkpoint meanwhile are all in the copied write log, so the log covers them when the copy is opened.
pub fn snapshot(from: &Path, donor: &Path, staged: &Path) -> Result<Taken, Error> {
    let taken = Taken(Staged::new(staged)?);
    let mut db = Connection::open_with_flags(from, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    // Closing this connection must not copy that index's write log into its main file. Never write to another index.
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    db.busy_timeout(DONOR_WAIT)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if meta(&tx, "format")?.as_deref() != Some(FORMAT) {
        return Err("its index has another format".into());
    }
    // That index is still another worktree's graph too. Copying it would bring that graph across a second hop.
    if meta(&tx, "root")?.as_deref() != Some(&*fs::canonicalize(donor)?.to_string_lossy()) {
        return Err("its index holds another folder's graph".into());
    }
    if !tx.query_row("SELECT EXISTS (SELECT 1 FROM file)", [], |row| row.get::<_, bool>(0))? {
        return Err("its index is empty".into());
    }
    for (path, copy) in [(from.to_path_buf(), staged.to_path_buf()), (beside(from, "-wal"), beside(staged, "-wal"))] {
        // Flush writes not yet on disk before cloning blocks.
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

/// Writes a new `instance` into the copy and folds the write log into the main file. The graph and `root` stay as copied. `root` differs from this worktree, so the copy is not used in answers before the first `sync`.
pub fn adopt(taken: Taken) -> Result<Adopted, Error> {
    let Taken(staged) = taken;
    // The system has nothing of a cloned file in memory: read in one go it is there before SQLite asks page by page.
    io::copy(&mut io::BufReader::with_capacity(1 << 20, fs::File::open(&staged.0)?), &mut io::sink())?;
    let db = Connection::open_with_flags(&staged.0, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.execute("UPDATE meta SET value = ?1 WHERE key = 'instance'", [instance(&staged.0)])?;
    let busy: bool = db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
    db.close().map_err(|(_, error)| error)?;
    // Placing a file apart from its write log loses commits that were only in the log.
    if busy || beside(&staged.0, "-wal").exists() {
        return Err("the copy kept its write-ahead log".into());
    }
    Ok(Adopted(staged))
}

/// Places the copy at the index place `db`. If the name already exists, another process placed or created it first, and that file is used.
/// Does not place by renaming. Renaming overwrites an existing name and swaps out an index another process has open.
pub fn place(adopted: Adopted, db: &Path) -> io::Result<()> {
    match fs::hard_link(&adopted.0.0, db) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => Err(error),
        _ => Ok(()),
    }
}

/// Removes copy temp files left by dead processes. Chosen by age, not name, so a file another process is copying now is not removed.
fn sweep(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let old = entry.metadata().ok().and_then(|found| age(&found)).is_some_and(|age| age > LEFTOVER);
        if old && entry.file_name().to_string_lossy().starts_with(STAGED) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

/// Time since the file's inode last changed. Modification time is not used: a block-cloned file inherits the original's modification time (clonefile on macOS).
fn age(found: &fs::Metadata) -> Option<Duration> {
    #[cfg(unix)]
    let changed = UNIX_EPOCH + Duration::from_secs(u64::try_from(std::os::unix::fs::MetadataExt::ctime(found)).ok()?);
    #[cfg(not(unix))]
    let changed = found.modified().ok()?;
    SystemTime::now().duration_since(changed).ok()
}

/// A value unique to each index file. It goes into the graph snapshot so a cursor from another index file does not work.
fn instance(salt: &Path) -> String {
    let mut seed = DefaultHasher::new();
    (SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_nanos()), std::process::id(), salt).hash(&mut seed);
    format!("{:x}", seed.finish())
}

/// A read-only connection. It does not wait for the writer.
pub fn reader(db_path: &Path) -> rusqlite::Result<Connection> {
    let db = Connection::open_with_flags(db_path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    db.set_prepared_statement_cache_capacity(STATEMENTS);
    Ok(db)
}

/// Whether the file at `path` is the index `db` has open, not one made there after that was deleted.
pub(crate) fn is_open(db: &Connection, path: &Path) -> bool {
    let instance = |db: &Connection| meta(db, "instance").ok().flatten();
    reader(path).is_ok_and(|now| instance(&now).is_some_and(|now| instance(db) == Some(now)))
}

fn meta(db: &Connection, key: &str) -> rusqlite::Result<Option<String>> {
    db.query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0)).optional()
}

/// Only an empty file or an index we made may be rewritten. Checked by tables and metadata present since the first storage format.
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

/// Fails once another version of galpi has rebuilt the index in its format. A server of the replaced version may still run. It must not read that index as its own, nor write rows into it.
fn same_format(db: &Connection) -> rusqlite::Result<()> {
    if meta(db, "format")?.as_deref() == Some(FORMAT) {
        return Ok(());
    }
    let reason = "another version of galpi rebuilt this index: restart the agent to run that version here too";
    Err(rusqlite::Error::SqliteFailure(ffi::Error::new(ffi::SQLITE_SCHEMA), Some(reason.into())))
}

fn initialize(db: &mut Connection, root: &Path, path: &Path) -> Result<(), Error> {
    // An earlier server may have created the tables and taken the write for its first refresh. Waiting long for the write would leave no chance to read tables that already fit.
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
    // Whether it is a user DB is checked by reading before changing the journal mode. An index that already fits can be read even while it refreshes.
    let (current, mode) = {
        let read = db.transaction()?;
        (current_format(&read, path)?, read.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))?)
    };
    // Switching to WAL is possible only outside a transaction. A SQLite connection without a file is used only within one connection.
    if mode != "wal" && db.path() != Some("") {
        let mode: String = db.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if mode != "wal" {
            return Err(format!("{}: cannot enable WAL (journal mode {mode})", path.display()).into());
        }
    }
    if current {
        return Ok(());
    }

    // A connection opened earlier may have created the schema meanwhile. Check again under the write lock.
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if current_format(&tx, path)? {
        return Ok(());
    }
    let old: Vec<String> = tx.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%'")?.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?;
    for table in old {
        tx.execute_batch(&format!("DROP TABLE \"{table}\""))?;
    }
    tx.execute_batch(SCHEMA)?;
    let instance = instance(root);
    for (key, value) in [("format", FORMAT), ("root", &root.to_string_lossy()), ("instance", &instance), ("counter", "0")] {
        tx.execute("INSERT INTO meta (key, value) VALUES (?1, ?2)", [key, value])?;
    }
    tx.commit()?;
    Ok(())
}

/// Fingerprint of the index state: a value fixed when the index was made, and a number that goes up whenever the graph changes.
pub fn fingerprint(db: &Connection) -> rusqlite::Result<String> {
    Ok(format!("{}.{}", meta(db, "instance")?.unwrap_or_default(), meta(db, "counter")?.unwrap_or_default()))
}

/// The only door through which queries read the graph.
pub enum View<'a> {
    /// A snapshot for reading a graph matched to this worktree's files.
    Mine(Transaction<'a>),
    /// A graph matched to files in another folder. A copied index has not finished its first `sync`, or the worktree folder was moved. Gives only the index state fingerprint.
    Foreign(String),
}

/// Checks within one read snapshot whether the graph is `root`'s. The fingerprint is read in the same snapshot, so a `sync` that ends after the check does not mix into the answer.
pub fn view<'a>(db: &'a Connection, root: &Path) -> rusqlite::Result<View<'a>> {
    let tx = db.unchecked_transaction()?;
    same_format(&tx)?;
    if meta(&tx, "root")?.as_deref() == Some(&*root.to_string_lossy()) {
        return Ok(View::Mine(tx));
    }
    Ok(View::Foreign(fingerprint(&tx)?))
}

impl Index {
    /// `root` is the top folder of the worktree. If the index file is missing or its format differs, a new one is made.
    /// A file holding another folder's graph (a copied index, a worktree moved as a folder) is left as is, and the first `sync` matches it to this folder.
    pub fn open(root: &Path, db_path: &Path) -> Result<Index, Error> {
        let root = fs::canonicalize(root)?;
        let mut db = Connection::open(db_path)?;
        db.set_prepared_statement_cache_capacity(STATEMENTS);
        initialize(&mut db, &root, db_path)?;
        // Two servers on the same worktree take turns writing refreshes.
        db.busy_timeout(WRITE_WAIT)?;
        // Do not wait for a disk sync on every commit. A power cut may lose the last commit, but the index is rebuilt from source.
        // The first index grows the write log (WAL) as large as the index. After it is copied into the index, it is shrunk to this size.
        db.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA journal_size_limit = 67108864;")?;
        let typescript = TypeScriptImports::new(&root);
        Ok(Index { root, db, typescript, python: None, go_modules: None, rust_configs: None, extractors: Vec::new(), seen: HashSet::new(), folders: HashSet::new() })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn db(&self) -> &Connection {
        &self.db
    }

    /// `query::confirmed`, judged on as many connections as there are cores: on one, a repository the size of vscode takes minutes. For measurements.
    pub fn links(&self) -> rusqlite::Result<Vec<Confirmed>> {
        let files: Vec<i64> = self.db.prepare("SELECT id FROM file")?.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?;
        let path = PathBuf::from(self.db.path().expect("the index is in a file"));
        let parts = std::thread::available_parallelism().map_or(1, |cores| cores.get());
        let (files, path) = (&files, &path);
        let typed: Vec<rusqlite::Result<Vec<Confirmed>>> = std::thread::scope(|scope| {
            let running: Vec<_> = (0..parts).map(|part| deep(scope, move || in_chunks(&reader(path)?, files.iter().skip(part).step_by(parts), typed_links))).collect();
            running.into_iter().map(|worker| worker.join().expect("a worker died")).collect()
        });
        confirmed_with(&self.db, typed.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect())
    }

    /// Config files TypeScript import resolution read in the last sync. Used by the watcher to keep indirect configs live even inside ignored folders.
    pub(crate) fn typescript_inputs(&self) -> rusqlite::Result<BTreeSet<String>> {
        let mut stmt = self.db.prepare("SELECT path FROM typescript_input")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        rows.collect()
    }

    /// Compiles the rules ahead of time, so a started server does not spend compile time when it reads the first edit.
    pub fn warm(&self) {
        let has = |grammar: &&'static lang::Grammar| {
            let like: Vec<String> = grammar.extensions.iter().map(|extension| format!("path LIKE '%.{extension}'")).collect();
            self.db.query_row(&format!("SELECT EXISTS (SELECT 1 FROM file WHERE {})", like.join(" OR ")), [], |row| row.get(0)).unwrap_or(true)
        };
        extract::warm(lang::LANGS.iter().flat_map(|lang| lang.grammars).filter(has));
    }

    /// Matches the graph to the current state of the disk. Writes in one transaction.
    pub fn sync(&mut self, scan: Scan) -> rusqlite::Result<Report> {
        let root = &self.root;
        self.typescript.begin();
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        same_format(&tx)?;
        // A graph matched to files in another folder. Notifications cannot say which files differ, so every file is checked.
        // Checking happens inside the write lock, so of two processes that opened the same file only the one that writes first matches it.
        let foreign = meta(&tx, "root")?.as_deref() != Some(&*root.to_string_lossy());
        let scan = if foreign { Scan::Everything } else { scan };
        let stored: BTreeMap<String, (i64, i64)> = tx
            .prepare("SELECT path, id, hash FROM file")?
            .query_map([], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))?
            .collect::<Result<_, _>>()?;

        // 1. Decide what to look at again. structural means "the file set or config may have changed", and then the folders are walked again.
        let mut structural = matches!(scan, Scan::Everything);
        let mut look: BTreeSet<String> = BTreeSet::new();
        let mut appeared: Vec<&PathBuf> = Vec::new();
        if let Scan::Paths(paths) = scan {
            for path in paths {
                let Some(rel) = path.strip_prefix(root).ok().and_then(Path::to_str) else { continue };
                if rel.split('/').any(|part| matches!(part, ".git" | ".galpi")) {
                    continue;
                }
                // When installed packages change, the same import string can resolve elsewhere. Workspace links do.
                if rel.split('/').any(lang::skips) {
                    structural = true;
                    continue;
                }
                // The config other connections read, and the folders holding it, are also seen at the same write snapshot.
                let (below, after) = (format!("{rel}/"), format!("{rel}0"));
                let resolver_input: bool = tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM typescript_input WHERE path = ?1 OR (path >= ?2 AND path < ?3))")?
                    .query_row(params![rel, below, after], |row| row.get(0))?;
                // A file that is both config and code (setup.py) has its content read again too.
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
                    // A file not indexed may have appeared. A new code file, or another file an import can point to.
                    if !self.seen.contains(path) {
                        appeared.push(path);
                        structural = true;
                    }
                } else {
                    // Gone. Look again if it was a folder holding indexed files, a file an import pointed to, or a folder holding such a file.
                    // Python module files are looked at again even if no import points to them. The same module in two different projects is not linked (`Python::rooted`),
                    // so when the non-indexed one (a stub, a .py in the ignore list) disappears, that import links to the one left.
                    // If it was a folder or link, an import may have looked below it. The notification comes only for that one path.
                    // ponytail: what the index does not record is judged only by name and the list from the last walk. A whole ignored folder disappearing goes unseen. If that matters, record in the index the paths seen while resolving imports.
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
        // A file of a language that takes names missing from the package file as submodules (Python) appeared or disappeared. Whether a name imported from a package is a submodule may change.
        let packaged = |path: &String| lang::of(path).is_some_and(|lang| !lang.package_init.is_empty());
        let mut submodules_moved = false;
        // Languages that find projects by marker files to resolve imports. Roots are found only when files of that language exist.
        let rooted = |path: &String| lang::of(path).filter(|lang| !lang.markers.is_empty());
        // Languages that resolve imports by module files: rows in the language table that list module files as config files. The module map is built only when files of that language exist.
        let moduled = |path: &String| lang::of(path).filter(|lang| lang.config.contains(&GoModules::MODULE));
        let rusted = |path: &String| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Rust));
        let mut rust_moved = false;
        if structural {
            let Walked { code: disk, markers, configs, folders } = walk(root);
            self.folders = folders;
            removed = stored.iter().filter(|(path, _)| !disk.contains(*path)).map(|(_, &(id, _))| id).collect();
            added = disk.iter().filter(|path| !stored.contains_key(*path)).cloned().collect();
            submodules_moved = added.iter().any(packaged) || stored.keys().any(|path| packaged(path) && !disk.contains(path));
            rust_moved = added.iter().any(rusted) || stored.keys().any(|path| rusted(path) && !disk.contains(path));
            self.python = disk.iter().find_map(rooted).map(|lang| Python::new(lang, root, &disk, &markers));
            self.go_modules = disk.iter().find_map(moduled).map(|lang| GoModules::new(lang, root, &disk, &configs));
            self.typescript.packages = Some(NodePackages::new(root, &configs));
            self.rust_configs = disk.iter().any(rusted).then(|| configs.iter().filter(|c| c.rsplit('/').next() == Some("Cargo.toml")).cloned().collect());
            // When a whole folder disappears, the files in it may not get their own notifications. Forget paths that are gone now.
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

        // 2. Delete files that are gone, and create rows for new files first, because new files may point at each other.
        // When a file with a package row disappears, the definitions files in the same folder found by bare name may change. Record that folder before deleting the rows.
        let mut rescope: BTreeSet<String> = BTreeSet::new();
        let java_file = |path: &str| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java));
        let typescript_file = |path: &str| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Oxc));
        let mut java_names_moved = stored.iter().any(|(path, &(id, _))| removed.contains(&id) && java_file(path));
        let scripts_gone = stored.iter().any(|(path, (id, _))| removed.contains(id) && typescript_file(path));
        // Type names of Java files declared or no longer declared, and packages with the files that joined them.
        let mut java_types: HashSet<String> = HashSet::new();
        let mut java_packages: HashMap<String, HashSet<i64>> = HashMap::new();
        for id in stored.iter().filter(|(path, (id, _))| removed.contains(id) && java_file(path)).map(|(_, (id, _))| *id) {
            java_types.extend(declared_types(&tx, id)?.into_iter().map(|(name, _)| name));
            java_packages.extend(package_of(&tx, id)?.map(|package| (package, HashSet::new())));
        }
        // What names of Python files mean something else since this edit.
        let mut renamed: Vec<python_refresh::Moved> = Vec::new();
        let mut macros_moved = rust_shared::Moved::default();
        // Names of methods that Rust traits of the repository got or lost.
        let mut trait_methods: BTreeSet<String> = BTreeSet::new();
        for id in &removed {
            trait_methods.extend(rust_trait_methods(&tx, *id)?);
            renamed.extend(python_refresh::member(&tx, *id)?);
            mark_below(&tx, *id)?;
            let packaged: Option<String> =
                tx.prepare_cached("SELECT f.path FROM file f JOIN export e ON e.file = f.id AND e.name = '' WHERE f.id = ?1")?.query_row([id], |row| row.get(0)).optional()?;
            rescope.extend(packaged.map(|path| parent(&path).to_string()));
            // Calls that read members this file attached to another file's type came through that type's file. Record it before deleting the rows so the widening starts from that file.
            for host in hosts(&tx, *id)? {
                tx.prepare_cached(MARK)?.execute(params![host, true])?;
            }
            forget(&tx, *id)?;
            for table in ["stale", "moved", "renamed"] {
                tx.execute(&format!("DELETE FROM {table} WHERE file = ?1"), [id])?;
            }
            macros_moved.gone(&tx, *id)?;
            for table in ["symbol", "call", "typed", "typing", "export", "import", "use", "macro", "base", "signature"] {
                tx.execute(&format!("DELETE FROM {table} WHERE file = ?1"), [id])?;
            }
            tx.execute("DELETE FROM file WHERE id = ?1", [id])?;
        }
        for path in look.iter().filter(|path| added.contains(*path)) {
            tx.execute("INSERT INTO file (path, hash, unreadable, shape) VALUES (?1, 0, 0, 0)", [path])?;
        }
        report.removed = removed.len();
        report.added = added.len();

        // 3. Read files whose content changed again and write definitions, calls and exports.
        // ponytail: files are read one at a time. If the first index is slow, split per-file extraction across threads. Extraction is independent per file.
        // Python roots, the Go module map and the npm packages are reused if the file set is unchanged. The first time in this process, the folders are walked to find them.
        let python = stored.keys().find_map(rooted).filter(|_| self.python.is_none());
        let go = stored.keys().find_map(moduled).filter(|_| self.go_modules.is_none());
        let rust_missing = stored.keys().any(rusted) && self.rust_configs.is_none();
        let scripts = |path: &String| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Oxc));
        let packages_missing = self.typescript.packages.is_none() && stored.keys().any(scripts);
        if python.is_some() || go.is_some() || rust_missing || packages_missing {
            let Walked { code: disk, markers, configs, .. } = walk(root);
            if let Some(lang) = python {
                self.python = Some(Python::new(lang, root, &disk, &markers));
            }
            if let Some(lang) = go {
                self.go_modules = Some(GoModules::new(lang, root, &disk, &configs));
            }
            if packages_missing {
                self.typescript.packages = Some(NodePackages::new(root, &configs));
            }
            if rust_missing {
                self.rust_configs = Some(configs.into_iter().filter(|c| c.rsplit('/').next() == Some("Cargo.toml")).collect());
            }
        }
        let no_python = Python::default();
        let python = self.python.as_ref().unwrap_or(&no_python);
        let no_modules = GoModules::default();
        let go_modules = self.go_modules.as_ref().unwrap_or(&no_modules);
        // What was seen about whether a path is a file or a folder is used only within one refresh.
        python.seen.borrow_mut().clear();
        python.solved.borrow_mut().iter_mut().for_each(HashMap::clear);
        let work = Work {
            tx: &tx,
            root,
            typescript: &self.typescript,
            python,
            go_modules,
            rust_configs: self.rust_configs.as_deref().unwrap_or(&[]),
            touched: RefCell::default(),
            rescope: RefCell::new(rescope),
            packages: RefCell::default(),
            names: RefCell::default(),
            java_types: RefCell::default(),
            rust_manifests: OnceCell::new(),
            python_modules: OnceCell::new(),
            rust: RefCell::default(),
        };
        // What a Rust file holds hangs on the macros of others that it calls. Those definitions are read first, and a file is read again when one of them moved.
        if self.rust_configs.is_some() && structural {
            let crates = Some(work.rust_crates()?);
            if meta(&tx, "rust_crates")? != crates {
                tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('rust_crates', ?1)", [crates])?;
                macros_moved.all = true;
            }
        }
        let known = |path: &String| stored.get(path).filter(|_| !added.contains(path)).map(|(_, hash)| *hash);
        let recalled = rust_shared::refresh(&tx, root, look.iter().filter(|path| rusted(path)).map(|path| (path, known(path))), macros_moved)?;
        look.extend(recalled.keys().cloned());
        let macros = if look.iter().any(rusted) { Some(Shared::load(&tx)?) } else { None };
        let mut rewritten: Vec<Rewritten> = Vec::new();
        // The first index reads every file. Compile all the rules ahead of time.
        if stored.is_empty() && !look.is_empty() {
            extract::warm(look.iter().filter_map(|path| lang::of(path)?.grammar(path)));
        }
        // None for a file whose content is the same, and what its macros stand for.
        let read = |extractor: &mut Extractor, rel: &String| -> Option<(i64, Facts, rust_shared::Called)> {
            let unreadable = || Facts { unreadable: true, ..Facts::default() };
            let path = root.join(rel);
            let Ok(bytes) = fs::read(&path) else { return Some((0, unreadable(), Default::default())) };
            let hash = rust_shared::hash(&bytes);
            let same = known(rel) == Some(hash);
            if same && !recalled.contains_key(rel) {
                return None;
            }
            let Ok(source) = String::from_utf8(bytes) else { return Some((hash, unreadable(), Default::default())) };
            let mut called = rust_shared::Called::default();
            if let Some(macros) = macros.as_ref().filter(|_| rusted(rel)) {
                (extractor.given, called) = macros.given(rel, &source);
                if same && recalled.get(rel) == Some(&called.texts) {
                    return None;
                }
            }
            Some((hash, extractor.extract(&path, &source), called))
        };
        let look: Vec<&String> = look.iter().collect();
        let files = look.chunks(READ_AT_ONCE).flat_map(|some| some.iter().zip(read_all(&mut self.extractors, some, &read)));
        for (rel, (hash, facts, called)) in files.filter_map(|(rel, read)| Some((*rel, read?))) {
            let path = root.join(rel);
            let id = file_id(&tx, rel)?.expect("file whose row was created above");
            let (types_before, package_before) = if java_file(rel) { (declared_types(&tx, id)?, package_of(&tx, id)?) } else { Default::default() };
            // What other files read of a TypeScript file (`ts_types.rs`) and of a Python file (`python_types.rs`). On the first index every file is judged anyway.
            let written = if typescript_file(rel) && !stored.is_empty() { Some(TypeScriptRows::of(&tx, id)?) } else { None };
            let told = if is_python(rel) && !added.contains(rel) { Some(python_refresh::told(&tx, id)?) } else { None };
            let read = if !added.contains(rel) && !typescript_file(rel) && !is_python(rel) { Some(read_rows(&tx, id)?) } else { None };
            let methods_before = if rusted(rel) && !stored.is_empty() { Some(rust_trait_methods(&tx, id)?) } else { None };
            let (exports_changed, kept, hosts, exports_before) = work.rewrite(id, &path, hash, &facts)?;
            if let Some(before) = methods_before {
                trait_methods.extend(before.symmetric_difference(&rust_trait_methods(&tx, id)?).cloned());
            }
            if rusted(rel) {
                rust_shared::put_calls(&tx, id, &called)?;
            }
            let types_after = if java_file(rel) { declared_types(&tx, id)? } else { Vec::new() };
            let types_moved = types_after != types_before;
            if java_file(rel) {
                let differs = |one: &[(String, String)], other: &[(String, String)]| one.iter().filter(|of| !other.contains(of)).map(|(name, _)| name.clone()).collect::<Vec<_>>();
                java_types.extend(differs(&types_before, &types_after).into_iter().chain(differs(&types_after, &types_before)));
                let package = package_of(&tx, id)?;
                if package != package_before {
                    java_packages.extend(package_before.map(|package| (package, HashSet::new())));
                    if let Some(package) = package {
                        java_packages.entry(package).or_default().insert(id);
                    }
                }
            }
            rewritten.push(Rewritten { id, path, calls: facts.calls.len(), imports: facts.imports, late: facts.late, exports_changed, types_moved, kept, hosts, read, told, exports_before, written });
        }
        report.modified = rewritten.len() - report.added.min(rewritten.len());

        // Resolve Rust `pub use` / `pub mod` export links once every rewritten file's export/mod metadata is in SQLite.
        let mut rust_names = Some(HashSet::new());
        if rewritten.iter().any(|file| file.exports_before.is_some()) {
            rust_names = work.resolve_rust_exports(&mut rewritten)?;
        }

        // For each folder whose package row or exported names changed, look up again the names unedited files found in the package.
        // Done before writing imports (4). Rows of rewritten files were deleted above and are not there yet, so only unedited files' rows are seen. The first index has no rows to look at.
        // Rows of rewritten files are written after 4 has written every export, so they are right from the start. Done after 4, those rows would be looked at again once per folder that file imports.
        let mut memo = Memo::new();
        let folders = work.rescope.take();
        for folder in &folders {
            report.relinked += work.relink_folder(&mut memo, folder)?;
        }
        // A Java package is a name, not a folder: when a package line or a top-level type changes, every Java file's empty-spec rows are looked up again.
        if !folders.is_empty() {
            report.relinked += work.relink_java(&mut memo)?;
        }

        // 4. Write imports. Definitions can be found only after every export is written.
        for file in &rewritten {
            work.put_imports(&mut memo, file)?;
        }

        // 5. Match links of unedited files again.
        // Java imports resolve by the package clauses and top-level types other files declare. If any Java file changed its exports, resolve that language's imports again even if the file set is unchanged.
        // Rust has its own rules for when and how (`relink_rust`).
        let rust_path = |path: &Path| path.to_str().and_then(lang::of).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Rust));
        let java = |path: &Path| path.to_str().and_then(lang::of).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java));
        let java_moved = rewritten.iter().any(|file| file.exports_changed && java(&file.path));
        let moved = if structural || java_moved { work.resolve_again(structural)? } else { 0 };
        report.relinked += moved;
        // Which package is outside the repository hangs on the modules it has (`GoModules::beyond`).
        let mut modules_moved = false;
        if structural && self.go_modules.is_some() {
            let modules = Some(work.go_modules.told());
            modules_moved = meta(&tx, "go_modules")? != modules && !stored.is_empty();
            tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('go_modules', ?1)", [modules])?;
        }
        if moved > 0 || submodules_moved || modules_moved {
            // A file an import or re-export points to has changed. Drop the definitions found before and match every link again.
            memo.clear();
            report.relinked += work.relink_all(&mut memo)?;
        } else {
            // If the files pointed to are unchanged, the only links whose definition can change are those through files whose exported names changed.
            for file in rewritten.iter().filter(|file| file.exports_changed && !rust_path(&file.path)) {
                report.relinked += work.relink_through(&mut memo, file.id)?;
            }
        }
        if structural && !stored.is_empty() {
            report.relinked += work.mark_outside()?;
        }
        // Where a Rust path leads follows from the export rows, the set of Rust files and the manifests alone. If none of them changed since the links were last matched, in this process or another, no link did.
        if self.rust_configs.is_some() && structural {
            let manifests = Some(crate::rust::fingerprint(work.rust_manifests()));
            if meta(&tx, "rust_manifests")? != manifests {
                tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('rust_manifests', ?1)", [manifests])?;
                rust_moved = true;
            }
        }
        if rust_moved {
            rust_names = None;
        }
        if rust_names.as_ref().is_none_or(|names| !names.is_empty()) {
            report.relinked += work.relink_rust(&rewritten, rust_names)?;
        }

        // A name every file has from outside is of the repository when a script here defines it (`ts_types.rs`): any file may call it then.
        if scripts_gone || rewritten.iter().any(|file| file.path.to_str().is_some_and(typescript_file)) {
            let own: String = tx
                .prepare_cached(&format!(
                    "SELECT COALESCE(group_concat(name, ' '), '') FROM (SELECT n.value AS name FROM json_each(?1) n WHERE EXISTS
                       (SELECT 1 FROM symbol s CROSS JOIN file f ON f.id = s.file WHERE s.name = n.value AND s.container IS NULL AND s.binding IS NOT 'local' AND {}
                           AND (s.binding IS NULL OR NOT EXISTS (SELECT 1 FROM import i WHERE i.file = f.id AND i.spec <> '') AND NOT EXISTS (SELECT 1 FROM export e WHERE e.file = f.id))) ORDER BY 1)",
                    lang::sql_like("f.path", lang::Resolver::Oxc)
                ))?
                .query_row([json!(names_from_outside().collect::<Vec<_>>()).to_string()], |row| row.get(0))?;
            if own != own_globals(&tx)? {
                tx.execute("INSERT OR REPLACE INTO meta (key, value) VALUES ('globals', ?1)", [own])?;
                tx.execute(&format!("INSERT OR IGNORE INTO stale (file, seed) SELECT id, 0 FROM file WHERE {}", lang::sql_like("path", lang::Resolver::Oxc)), [])?;
            }
        }

        // 6. Files whose content changed and files whose imports were matched again must have their calls sorted out again. The sorting is done by 7 below or by `settle`.
        // A file whose rows other files read, and the imports those rows follow, are unchanged sorts out again only its own calls (seed 0).
        // Edits to bodies only are like that. Others widen to files that follow types through that file (seed 1).
        {
            let mut mark = tx.prepare_cached(MARK)?;
            // A trait may give its methods to any type, so what no trait here declared may have been from outside (`outside` in rust_types.rs).
            for name in &trait_methods {
                tx.prepare_cached("INSERT OR IGNORE INTO stale (file, seed) SELECT DISTINCT file, 0 FROM call WHERE name = ?1")?.execute([name])?;
            }
            let mut reshaped: Vec<i64> = Vec::new();
            let mut narrowed: Vec<(i64, bool, Narrowed)> = Vec::new();
            let mut moved: BTreeMap<i64, Moved> = BTreeMap::new();
            for file in &rewritten {
                if file.path.to_str().is_some_and(typescript_file) {
                    if let Some(before) = &file.written {
                        moved.insert(file.id, before.moved(&TypeScriptRows::of(&tx, file.id)?));
                    }
                    mark.execute(params![file.id, false])?;
                    continue;
                }
                // A Python file widens by the names of what changed in it. Of a new one that is its own name in its package: other names lead to it through imports (`touch`).
                if file.path.to_str().is_some_and(is_python) {
                    let names = match &file.told {
                        Some(before) => python_refresh::moved(before, &python_refresh::told(&tx, file.id)?),
                        None => {
                            renamed.extend(python_refresh::member(&tx, file.id)?);
                            if !stored.is_empty() {
                                mark_below(&tx, file.id)?;
                            }
                            Some(BTreeSet::new())
                        }
                    };
                    mark.execute(params![file.id, names.is_none()])?;
                    renamed.extend(names.into_iter().flatten().map(|(name, owner)| (file.id, name, owner)));
                    continue;
                }
                let same = match &file.kept {
                    Some((names, before)) => *before == work.links(file.id, names)?,
                    None => false,
                };
                // If the file of the type this file attached members to changed, also widen from that file as it was before the edit. Calls through that file read this file's members.
                // From that file as it is now, widening goes through this file (`settle_some`). A file that dropped out of the build is caught here even if its fingerprint is unchanged.
                let moved = hosts(&tx, file.id)? != file.hosts;
                let is_java = java(&file.path);
                // When only member methods or top-level exported functions changed (`narrow_moved`), widen only to files calling those member names or importing those exported functions.
                let narrow = match &file.read {
                    Some(before) if !same && !moved && !file.types_moved => narrow_moved(&tx, file.id, before, file.exports_changed, is_java)?,
                    _ => None,
                };
                // Only a change to the names `inherited` looks up across the repository (exports, declared types) moves an unresolved ancestor. A new method does not.
                java_names_moved |= (file.exports_changed || file.types_moved || moved) && is_java;
                if !same && is_java && narrow.is_none() {
                    reshaped.push(file.id);
                }
                mark.execute(params![file.id, (!same || moved) && narrow.is_none()])?;
                narrowed.extend(narrow.map(|names| (file.id, is_java, names)));
                for host in file.hosts.iter().filter(|_| moved) {
                    mark.execute(params![host, true])?;
                }
            }
            let edited: HashSet<i64> = rewritten.iter().map(|file| file.id).collect();
            for (id, touched) in work.touched.take() {
                mark.execute(params![id, matches!(touched, Touched::Any)])?;
                match touched {
                    Touched::Any => {}
                    Touched::TypeScript(names) => moved.entry(id).or_default().names.extend(names),
                    // An edited file was compared above.
                    Touched::Python(names) => renamed.extend(names.into_iter().filter(|_| !edited.contains(&id)).map(|(name, owner)| (id, name, owner))),
                }
            }
            // Where few files depend on the edited ones, those to sort again are found now. Elsewhere it reads much, and `settle` does it. The first index sorts them all.
            if !renamed.is_empty() && !stored.is_empty() {
                match python_refresh::again(&tx, &renamed, FEW)? {
                    Some(files) => {
                        for file in files {
                            mark.execute(params![file, false])?;
                        }
                    }
                    None => {
                        let mut keep = tx.prepare_cached("INSERT OR IGNORE INTO renamed (file, name, owner) VALUES (?1, ?2, ?3)")?;
                        for (file, name, owner) in &renamed {
                            keep.execute(params![file, name, owner])?;
                            // While a file waits in stale, answers do not use what was sorted before.
                            mark.execute(params![file, false])?;
                        }
                    }
                }
            }
            let mut put = tx.prepare_cached("INSERT INTO moved (file, export, name, done) VALUES (?1, ?2, ?3, 0) ON CONFLICT DO UPDATE SET done = 0")?;
            for (id, Moved { names, exports }) in moved {
                for (export, names) in [(false, names), (true, exports)] {
                    for name in names {
                        put.execute(params![id, export, name])?;
                    }
                }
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
                // A name no file answers is a type outside the repository only while no file declares it and the repository lacks the package it is imported from (`simple`, `qualified` in java_types.rs).
                let mut flipped: HashSet<&str> = HashSet::new();
                for (package, joined) in &java_packages {
                    let files: Vec<i64> = tx.prepare_cached("SELECT file FROM export WHERE name = '' AND local = ?1")?.query_map([package], |row| row.get(0))?.collect::<Result<_, _>>()?;
                    if files.iter().all(|file| joined.contains(file)) {
                        flipped.insert(package);
                    }
                }
                let unanswered: Vec<(i64, String, String, String)> = tx
                    .prepare_cached("SELECT i.file, i.spec, i.local, f.path FROM import i CROSS JOIN file f ON f.id = i.file WHERE i.def_file IS NULL AND i.name <> '*'")?
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
                    .collect::<Result<_, _>>()?;
                let packaged = |spec: &str| spec.trim_start_matches("static ").split('.').take_while(|part| !part.starts_with(|c: char| c.is_ascii_uppercase())).collect::<Vec<_>>().join(".");
                for (id, spec, local, _) in unanswered.iter().filter(|(.., path)| java_file(path)) {
                    if spec.is_empty() && java_types.contains(local) || flipped.contains(packaged(spec).as_str()) {
                        mark.execute(params![id, true])?;
                    }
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
            // The files widening would reach from such a file (and from the files naming its types package-qualified for Java) re-judge their calls only when they call or refer to a changed member name
            // or import a changed exported function. Every lookup of a member or constructor in another file is by the called name (in that file), and every lookup of a module function in `made`
            // goes through an import row pointing to `(def_file, def_name)`.
            for (id, is_java, moved_names) in narrowed {
                if !moved_names.members.is_empty() {
                    // A method reference (`T::m`) or a Go method value (`x.m`) uses the member too. Only `expr` keeps one.
                    // A Java constructor, whose name is its class's, is also called as `super(...)` by a class naming that superclass and referred to as `T::new`.
                    let (made, built) = match is_java {
                        true => (
                            " OR instr(expr, ';new)') > 0 AND instr(expr, ?1) > 0",
                            format!(" UNION SELECT file FROM typed WHERE name = '' AND rank = {SUPERCLASS} AND (type = ?1 OR substr(type, -length(?1) - 1) = '.' || ?1)"),
                        ),
                        false => ("", String::new()),
                    };
                    let mut calling = tx.prepare_cached(&format!(
                        "SELECT DISTINCT file FROM call WHERE name = ?1 UNION SELECT DISTINCT file FROM call WHERE instr(expr, 'm(') > 0 AND (instr(expr, ';' || ?1 || ')') > 0{made}){built}"
                    ))?;
                    let mut valued = tx.prepare_cached("SELECT DISTINCT file FROM symbol WHERE substr(written, 1, 1) = '=' AND instr(written, ';' || ?1 || ')') > 0")?;
                    let mut callers: Vec<(i64, bool)> = Vec::new();
                    for name in &moved_names.members {
                        for file in calling.query_map([name], |row| row.get::<_, i64>(0))? {
                            let file = file?;
                            if file != id {
                                callers.push((file, false));
                            }
                        }
                        // A variable whose value names it is read by other files' calls, which do not name it.
                        for file in valued.query_map([name], |row| row.get::<_, i64>(0))? {
                            callers.push((file?, true));
                        }
                    }
                    if !callers.is_empty() {
                        let widen = widen_sql();
                        let sql = match is_java {
                            true => format!("WITH RECURSIVE hit(file) AS (SELECT ?1 UNION {} {widen}) SELECT file FROM hit", NAMING.replacen("DISTINCT ", "", 1)),
                            false => format!("WITH RECURSIVE hit(file) AS (SELECT ?1 {widen}) SELECT file FROM hit"),
                        };
                        let hit: HashSet<i64> = tx.prepare_cached(&sql)?.query_map([id], |row| row.get(0))?.collect::<Result<_, _>>()?;
                        for (file, widens) in callers.into_iter().filter(|(file, _)| hit.contains(file)) {
                            mark.execute(params![file, widens])?;
                        }
                    }
                }
                // A file holding the function's value in a top-level variable (`MADE`, or a Go variable's expression) also widens: other files' calls through that variable read the function's return type.
                if !moved_names.exports.is_empty() {
                    let mut importing = tx.prepare_cached(&format!(
                        "SELECT i.file, max(EXISTS (SELECT 1 FROM typed t WHERE t.file = i.file AND t.holder = '' AND t.rank = {MADE} AND t.type = i.local)
                                OR EXISTS (SELECT 1 FROM symbol v WHERE v.file = i.file AND substr(v.written, 1, 1) = '=' AND instr(v.written, '(' || i.local || ')') > 0))
                           FROM import i WHERE i.def_file = ?1 AND i.def_name = ?2 GROUP BY i.file"
                    ))?;
                    for name in &moved_names.exports {
                        let files: Vec<(i64, bool)> = importing.query_map(params![id, name], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
                        for (file, held) in files {
                            mark.execute(params![file, held])?;
                        }
                    }
                }
            }
        }
        // 7. If only this edit's files need sorting again and they are few, sort them here. Edits to bodies only are like that.
        // Then no file is left to sort when applying ends, and the very next query reads the sorted results too.
        // If there are files to widen to or earlier deferred work remains, leave it to `settle`. That work must not count toward the time to apply.
        let followed = follow(&tx, NEAR)?;
        let (waiting, widening): (usize, usize) = tx.query_row("SELECT COUNT(*), COALESCE(SUM(seed), 0) + EXISTS (SELECT 1 FROM renamed) FROM stale", [], |row| Ok((row.get(0)?, row.get(1)?)))?;
        if followed && waiting > 0 && widening == 0 && waiting == rewritten.len() && rewritten.iter().map(|file| file.calls).sum::<usize>() <= AT_ONCE {
            settle_some(&tx, usize::MAX, usize::MAX)?;
        }

        // This is now this folder's graph. The snapshot is set anew too, so cursors from files before the match do not work.
        if foreign {
            tx.execute("UPDATE meta SET value = ?1 WHERE key = 'root'", [&*root.to_string_lossy()])?;
            tx.execute("UPDATE meta SET value = ?1 WHERE key = 'instance'", [instance(root)])?;
        }
        report.changed = foreign || report.removed + rewritten.len() + report.relinked > 0;
        if report.changed {
            tx.execute("UPDATE meta SET value = CAST(value AS INTEGER) + 1 WHERE key = 'counter'", [])?;
        }
        // The previous input list is dropped only when every import and re-export was resolved. Links and list are committed together.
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

    /// Runs deferred call sorting to the end. Used by the index command.
    pub fn settle_all(&mut self) -> rusqlite::Result<()> {
        while !self.settle(SETTLE, SHARE)? {}
        Ok(())
    }

    /// Runs one batch of deferred call sorting. Files are added one by one until the calls reach `calls`, and only that much is done. true if nothing is left.
    /// If the batch has more calls than `share`, it is split across up to the number of cores so that no worker takes more than `share`.
    /// Sorted results are values derived from the graph and do not change query answers. So the graph snapshot is not raised.
    pub fn settle(&mut self, calls: usize, share: usize) -> rusqlite::Result<bool> {
        // The server calls this every time it applies notifications. With nothing to sort, it returns without taking the write.
        if !self.db.query_row("SELECT EXISTS (SELECT 1 FROM stale)", [], |row| row.get::<_, bool>(0))? {
            return Ok(true);
        }
        // The graph of a SQLite connection without a file cannot be read from another connection.
        let share = if self.db.path() == Some("") { usize::MAX } else { share };
        let tx = self.db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        same_format(&tx)?;
        let done = settle_some(&tx, calls, share)?;
        tx.commit()?;
        Ok(done)
    }

    /// Lays out the whole graph as text in a fixed order. Used to compare two graphs. Written with paths and names instead of ids.
    pub fn dump(&self) -> rusqlite::Result<Vec<String>> {
        // An id that points to a missing row is a broken link. Written distinct from NULL.
        let path = |table: &str, id: &str| format!("CASE WHEN {id} IS NOT NULL AND {table}.id IS NULL THEN '!broken' ELSE {table}.path END");
        let queries = [
            "SELECT 'file', path, hash, unreadable, shape FROM file".to_string(),
            "SELECT 'symbol', f.path, s.name, s.kind, s.container, s.binding, s.line, s.end_line, s.returns, s.passes, s.arity, s.params, s.access, s.written
               FROM symbol s JOIN file f ON f.id = s.file"
                .to_string(),
            "SELECT 'call', f.path, c.line, c.name, c.lexical, c.caller IS NOT NULL, k.name, k.line, c.target IS NOT NULL, t.name, t.line,
                    c.receiver, c.via, c.field, c.value IS NOT NULL, v.line, v.name, c.arg, c.arity, c.free, c.outer, c.expr
               FROM call c JOIN file f ON f.id = c.file LEFT JOIN symbol k ON k.id = c.caller LEFT JOIN symbol t ON t.id = c.target
               LEFT JOIN call v ON v.id = c.value"
                .to_string(),
            "SELECT 'typed', f.path, t.holder, t.name, t.type FROM typed t JOIN file f ON f.id = t.file".to_string(),
            "SELECT 'typing', f.path, t.name, t.text FROM typing t JOIN file f ON f.id = t.file".to_string(),
            format!(
                "SELECT 'export', f.path, e.name, e.local, e.from_spec, {}, e.from_other, e.from_name, e.late
                   FROM export e JOIN file f ON f.id = e.file LEFT JOIN file g ON g.id = e.from_file",
                path("g", "e.from_file")
            ),
            format!(
                "SELECT 'import', f.path, i.spec, i.name, i.local, {}, i.other, {}, i.def_name, i.late
                   FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target LEFT JOIN file d ON d.id = i.def_file",
                path("t", "i.target"),
                path("d", "i.def_file")
            ),
            "SELECT 'use', f.path, u.name, CASE WHEN u.def <> 0 AND s.id IS NULL THEN '!broken' ELSE s.name END, s.line, hex(u.at)
               FROM use u JOIN file f ON f.id = u.file LEFT JOIN symbol s ON s.id = u.def"
                .to_string(),
            "SELECT 'base', f.path, b.name, CASE WHEN b.def <> 0 AND d.id IS NULL OR b.sub <> 0 AND s.id IS NULL THEN '!broken' ELSE d.name END, d.line, s.name, s.line, b.by, b.line, b.last, b.kind
               FROM base b JOIN file f ON f.id = b.file LEFT JOIN symbol d ON d.id = b.def LEFT JOIN symbol s ON s.id = b.sub"
                .to_string(),
            "SELECT 'signature', f.path, g.holder, g.name, s.name, s.line, g.text FROM signature g JOIN file f ON f.id = g.file LEFT JOIN symbol s ON s.id = g.symbol".to_string(),
            // Sorted calls. Which call remained as the representative is not written. Same line and same enclosing definition mean the same row. A function may call a definition under another name.
            "SELECT 'tied', h.name, f.path, CASE WHEN f.id IS NULL OR c.id IS NULL OR d.id IS NULL OR s.id IS NULL THEN '!broken' END, c.line, k.container, k.name, d.path, h.holder, h.again
               FROM tied h LEFT JOIN file f ON f.id = h.file LEFT JOIN call c ON c.id = h.call AND c.file = h.file
               LEFT JOIN symbol k ON k.id = c.caller LEFT JOIN file d ON d.id = h.def
               LEFT JOIN symbol s ON s.id = (SELECT min(id) FROM symbol WHERE file = h.def AND name = h.name AND COALESCE(container, '') = h.holder)"
                .to_string(),
            "SELECT 'loose', h.name, f.path, CASE WHEN f.id IS NULL OR c.id IS NULL THEN '!broken' END, c.line, k.container, k.name
               FROM loose h LEFT JOIN file f ON f.id = h.file LEFT JOIN call c ON c.id = h.call AND c.file = h.file AND c.name = h.name
               LEFT JOIN symbol k ON k.id = c.caller"
                .to_string(),
            "SELECT 'loose_file', l.name, l.path, l.n, l.outside, CASE WHEN f.path IS NOT l.path THEN '!broken' END FROM loose_file l LEFT JOIN file f ON f.id = l.file".to_string(),
            "SELECT 'macro', f.path, m.how, m.name, m.text FROM macro m LEFT JOIN file f ON f.id = m.file".to_string(),
            "SELECT 'globals', value FROM meta WHERE key = 'globals' AND value <> ''".to_string(),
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

/// The ignore list, plus each language's config files and project markers (`lang::LANGS`). When these change, where imports resolve or what is indexed may change.
fn is_config(rel: &str) -> bool {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    matches!(name, ".gitignore" | ".ignore") || lang::is_config(name)
}

/// Roots for resolving Python imports.
/// A project is a folder with a marker file and no `__init__.py`. The repository folder is always a project.
/// A project's roots are that folder, `src` under it, and the source folders `pyproject.toml` declares.
#[derive(Default)]
struct Python {
    /// (project folder, its roots). Deeper folders first. All absolute paths.
    projects: Vec<(PathBuf, Vec<PathBuf>)>,
    /// Whether a path is a file (true) or a folder (false). None if missing. Used only within one refresh.
    /// The path's text as is is the key. With `Path` as the key, every lookup splits the path into components.
    seen: RefCell<HashMap<OsString, Option<bool>>>,
    /// Per project, the result of looking up import strings not starting with a dot in its roots (`rooted`). Used only within one refresh.
    /// A string importing an outside package is known missing only after searching every project's roots. Searching again per file makes this most of a refresh in repositories with many projects.
    solved: RefCell<Vec<HashMap<String, Rooted>>>,
}

/// Result of looking up in the roots. If the first is true, the second is the answer. If false, the second was found only as a namespace package, and folders above the file are looked at too.
type Rooted = (bool, Option<(PathBuf, bool)>);

impl Python {
    /// `code` are the files to index, `markers` the repository-relative paths of marker files.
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

    /// What points to folder `dir` when it is a package. The `__init__.py` file if there is one, otherwise the folder (namespace package).
    fn package(&self, lang: &Lang, dir: &Path) -> Option<(PathBuf, bool)> {
        for init in lang.package_init {
            if self.kind(&dir.join(init)) == Some(true) {
                return Some((dir.join(init), true));
            }
        }
        (self.kind(dir) == Some(false)).then(|| (dir.to_path_buf(), false))
    }

    /// Looks up module `parts` under root `root`. Returns (path, whether a file). A package comes before a module file, a module file before a namespace package.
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

    /// What an import string written by file `from` points to, as (path, whether a file). `lang` is that file's language and gives the names of package and module files.
    fn resolve(&self, lang: &Lang, repo: &Path, from: &Path, spec: &str) -> Option<(PathBuf, bool)> {
        let level = spec.bytes().take_while(|&byte| byte == b'.').count();
        let parts: Vec<&str> = spec[level..].split('.').filter(|part| !part.is_empty()).collect();
        let here = from.parent()?;
        if level > 0 {
            // Relative imports resolve by file location.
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
        // A folder above that is not a package. It becomes the search path when a script runs from that folder.
        // Not looked up in package folders. That would wrongly link to a repository folder named like an outside package.
        for dir in here.ancestors().take_while(|dir| dir.starts_with(repo)) {
            if !lang.package_init.first().is_some_and(|init| self.kind(&dir.join(init)) == Some(true)) {
                if let Some(found @ (_, true)) = self.find(lang, dir, &parts) {
                    return Some(found);
                }
            }
        }
        found
    }

    /// Looks up module `parts` written by a file of project `own` in the projects' roots. Where the writing file is does not matter.
    fn rooted(&self, lang: &Lang, own: usize, parts: &[&str]) -> Rooted {
        // The own project's roots come first. Something found only as a namespace package is used when no other root has a real module.
        let mut spare = None;
        for root in &self.projects[own].1 {
            match self.find(lang, root, parts) {
                Some(found @ (_, true)) => return (true, Some(found)),
                folder => spare = spare.or(folder),
            }
        }
        // In other projects' roots, link only if it resolves to exactly one. With two or more, which one is unknown.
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

/// Source folders `pyproject.toml` declares, for an install (setuptools, uv, maturin, pdm, hatch, poetry) or for a tool that looks for modules (pytest, mypy, pyright).
fn declared(project: &Path) -> Vec<PathBuf> {
    declared_in(project).unwrap_or_default()
}

fn declared_in(project: &Path) -> Option<Vec<PathBuf>> {
    let document = fs::read_to_string(project.join("pyproject.toml")).ok()?.parse::<toml_edit::DocumentMut>().ok()?;
    let tool = document.as_item().get("tool")?;
    let at = |keys: &[&str]| keys.iter().try_fold(tool, |item, key| item.get(key));
    let mut found: Vec<String> = Vec::new();
    for keys in [
        &["setuptools", "packages", "find", "where"][..],
        &["setuptools", "package-dir"],
        &["uv", "build-backend", "module-root"],
        &["maturin", "python-source"],
        &["pdm", "build", "package-dir"],
        &["pytest", "ini_options", "pythonpath"],
        &["mypy", "mypy_path"],
        &["pyright", "extraPaths"],
    ] {
        let Some(item) = at(keys) else { continue };
        // Some places write several in one string. Split on spaces, colons and commas.
        match (item.as_str(), item.as_array(), item.as_table_like()) {
            (Some(text), ..) => found.extend(text.split([' ', ':', ',']).filter(|part| !part.is_empty()).map(str::to_string)),
            (_, Some(list), _) => found.extend(list.iter().filter_map(|value| value.as_str()).map(str::to_string)),
            (.., Some(table)) => found.extend(table.iter().filter_map(|(_, value)| value.as_str()).map(str::to_string)),
            _ => {}
        }
    }
    let list = |keys: &[&str]| at(keys).and_then(|item| item.as_array()).into_iter().flatten();
    // hatch lists the folders of the packages, and an install puts the folders above them in reach.
    let packages = list(&["hatch", "build", "targets", "wheel", "packages"]).filter_map(|value| Path::new(value.as_str()?).parent()?.to_str());
    // `{ include = "name", from = "folder" }`
    let folders = list(&["poetry", "packages"]).filter_map(|value| value.as_inline_table()?.get("from")?.as_str());
    found.extend(packages.chain(folders).map(str::to_string));
    // Tidies folder names (./src, src/). Ones pointing outside the project are kept as is. A root can be anywhere.
    Some(found.iter().map(|path| project.join(path).components().collect()).collect())
}

/// Module map that resolves Go import paths. Built from module files (`go.mod`) and workspace files (`go.work`) seen while walking folders.
/// Folders are repository-relative paths and the repository folder is "". `vendor` folders are not searched, and versions in `require` are not read.
#[derive(Default)]
struct GoModules {
    /// Module folder -> (path, folder) of modules that module's files can import. Longer paths first; with equal paths, the own module first.
    /// Importable modules are the own module, modules of a workspace that lists that module in `use`, and modules swapped in by relative path (`replace`).
    /// Another module in the same repository is not linked unless listed here. The build reads that module from outside the repository (the module cache).
    modules: HashMap<String, Vec<(String, String)>>,
    /// Paths of all modules of the repository.
    declared: Vec<String>,
    /// Folders that directly hold indexed files.
    packages: HashSet<String>,
}

impl GoModules {
    const MODULE: &'static str = "go.mod";
    const WORKSPACE: &'static str = "go.work";

    /// `code` are the files to index, `configs` the repository-relative paths of config files seen while walking.
    fn new(lang: &Lang, root: &Path, code: &BTreeSet<String>, configs: &[String]) -> GoModules {
        let named = |path: &&String| [Self::MODULE, Self::WORKSPACE].contains(&path.rsplit('/').next().unwrap_or(path));
        let files: Vec<(&str, String)> = configs.iter().filter(named).map(|path| (path.as_str(), fs::read_to_string(root.join(path)).unwrap_or_default())).collect();
        GoModules::of(lang, code, &files)
    }

    /// `files` are (repository-relative path, content) of module files and workspace files.
    fn of(lang: &Lang, code: &BTreeSet<String>, files: &[(&str, String)]) -> GoModules {
        // Module folder -> (module path, swapped-in folders). Workspace folder -> (folders listed in use, swapped-in folders).
        let mut declared: HashMap<&str, (Option<String>, Vec<String>)> = HashMap::new();
        let mut workspaces: HashMap<&str, (Vec<String>, Vec<String>)> = HashMap::new();
        for (path, text) in files {
            let (folder, name) = path.rsplit_once('/').unwrap_or(("", path));
            let lines = directives(text);
            let first = |verb: &'static str| lines.iter().filter(move |(found, _)| found == verb).filter_map(|(_, words)| words.first());
            // `replace path [version] => target`. The target is a folder in the repository only when it is a relative path. Another module path or an absolute path is outside the repository.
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
            // A module's workspace is the first one met going up from the module folder. If that workspace does not list this module, it is not used.
            let workspace = above(own).find_map(|folder| workspaces.get(folder)).filter(|(uses, _)| uses.iter().any(|used| used == own));
            let usable = [own].into_iter().chain(workspace.into_iter().flat_map(|(uses, replaced)| uses.iter().chain(replaced)).map(String::as_str)).chain(replaced.iter().map(String::as_str));
            let mut usable: Vec<(String, String)> = usable.filter_map(|folder| Some((declared.get(folder)?.0.clone()?, folder.to_string()))).collect();
            usable.sort_by_key(|(path, _)| std::cmp::Reverse(path.len()));
            modules.insert(own.to_string(), usable);
        }
        let packages = code.iter().filter(|path| lang.grammar(path).is_some()).map(|path| parent(path).to_string()).collect();
        let declared = declared.into_values().filter_map(|(path, _)| path).collect();
        GoModules { modules, declared, packages }
    }

    /// The folder that import path `spec` written by file `from` points to. None for the standard library, modules outside the repository, and files in no module.
    fn folder(&self, from: &str, spec: &str) -> Option<String> {
        let own = self.module_of(parent(from))?;
        // Only the longest module whose path is a prefix of spec counts. The prefix must end at `/`. m/ab is not under m/a.
        let (module, rest) = self.modules[own].iter().find_map(|(path, module)| {
            let rest = spec.strip_prefix(path.as_str())?;
            (rest.is_empty() || rest.starts_with('/')).then_some((module, rest))
        })?;
        let folder = match (module.is_empty(), rest.is_empty()) {
            (_, true) => module.clone(),
            (true, false) => rest[1..].to_string(),
            (false, false) => format!("{module}{rest}"),
        };
        // A package is a folder that directly holds files of the language. If that folder lies in a deeper module, it is a package of that other module.
        (self.packages.contains(&folder) && self.module_of(&folder) == Some(module)).then_some(folder)
    }

    /// What `beyond` reads.
    fn told(&self) -> String {
        let (mut folders, mut declared): (Vec<&String>, Vec<&String>) = (self.modules.keys().collect(), self.declared.iter().collect());
        folders.sort();
        declared.sort();
        json!([folders, declared]).to_string()
    }

    /// Whether import path `spec`, which `folder` found nothing for, is of no module the repository has, even one that the build of `from` takes from elsewhere.
    fn beyond(&self, from: &str, spec: &str) -> bool {
        self.module_of(parent(from)).is_some() && !self.declared.iter().any(|path| spec.strip_prefix(path.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/')))
    }

    /// The folder of the module a folder belongs to: the folder of the first module file met going up.
    fn module_of<'a>(&self, folder: &'a str) -> Option<&'a str> {
        above(folder).find(|folder| self.modules.contains_key(*folder))
    }
}

/// Table that resolves Java imports. Built from the package rows and top-level types (exported names) of indexed Java files. Build files are not read.
/// Source roots are found per file from its package clause. The root of `x/a/b/C.java` with `package a.b` is `x`; without a package clause it is the file's folder.
/// A file whose folder does not match its package clause (test data, template files) has no root, and other files' imports do not find its types and package. javac cannot find them by that path either.
#[derive(Default)]
struct JavaTypes {
    /// Name of a top-level type with its package (`a.b.C`) -> (file, source root) of the files that declare it.
    types: HashMap<String, Vec<(i64, String)>>,
    /// Names of packages that contain at least one file with a root.
    packages: HashSet<String>,
    /// Repository-relative path of a file -> source root.
    roots: HashMap<String, String>,
}

/// What one Java import points to.
#[derive(Debug, PartialEq)]
enum JavaTarget {
    /// The file that declares the type. Inner types (`a.b.C.D`) and static members (`static a.b.C.m`) are in the top-level type's file.
    Type(i64),
    /// A package. The package an import ending in `*` points to exists in the repository.
    Package(String),
    Unresolved,
}

impl JavaTypes {
    /// `files` are, per Java file, (id, repository-relative path, package name, top-level types). Without a package clause the package name is empty.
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

    /// What the import path (in the form `type_facts` writes) written by file `from` points to.
    /// - Without a trailing `*`, the written name is a type. If static, the name minus its last segment (the member) is the type.
    /// - With a trailing `*`, the name before it is a type (always, if static) or a package. If it resolves as a type, it is a type.
    /// - A package name (`java.util.*`) not in the repository is not resolved. It is outside the repository (JDK, libraries).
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

    /// The file of the top-level type a segmented name points to. None if there is none, Some(None) if several files declare it and one cannot be picked.
    /// Grows the package name from the front and checks whether the next segment is a top-level type of that package. The first match is the type and later segments are inner types (JLS 6.5.4).
    /// Types of the unnamed package cannot be imported, so they are not looked at.
    /// If several files declare the same type, it is the file with the same source root as the importing file, when exactly one exists. Picking one from another root would be a wrong link.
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

/// Directives of `go.mod` and `go.work`: (word, the words after it). Parenthesized forms are flattened to one per line.
// ponytail: only the form gofmt writes is read: one directive per line, parentheses spaced apart. If another form shows up, split tokens by the grammar.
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

/// The folder in the repository that relative path `path` seen from folder `folder` points to. None if outside the repository.
pub(crate) fn within(folder: &str, path: &str) -> Option<String> {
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

/// The folder holding a path. "" if it is directly in the repository folder.
pub(crate) fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// SQL condition and arguments that pick files directly in a folder (alias f). Files directly in the repository folder ("") are files whose path has no `/`.
fn directly(folder: &str) -> (&'static str, Vec<String>) {
    match folder {
        "" => ("instr(f.path, '/') = 0", Vec::new()),
        _ => ("f.path > ?1 AND f.path < ?2 AND instr(substr(f.path, length(?1) + 1), '/') = 0", vec![format!("{folder}/"), format!("{folder}0")]),
    }
}

/// A folder and the folders above it. Nearest first, repository folder ("") last.
pub(crate) fn above(folder: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(folder), |folder| (!folder.is_empty()).then(|| parent(folder)))
}

fn walker(root: &Path) -> WalkBuilder {
    let mut builder = WalkBuilder::new(root);
    builder.hidden(false).parents(false).require_git(false).follow_links(false);
    builder
}

/// Incremental ignore matcher with the same ignore rules as `walk`.
pub(crate) fn ignore_matcher(root: &Path) -> IncrementalIgnore {
    walker(root).build_matchers().into_iter().next().expect("WalkBuilder with one root yields one matcher")
}

/// What is in the folders of a repository, as repository-relative paths.
#[derive(Default)]
struct Walked {
    /// Files to index.
    code: BTreeSet<String>,
    /// Project marker files.
    markers: Vec<String>,
    configs: Vec<String>,
    /// Folders and links.
    folders: HashSet<String>,
}

/// Follows .gitignore and does not follow links.
fn walk(root: &Path) -> Walked {
    let walker = walker(root)
        .filter_entry(|entry| !entry.file_name().to_str().is_some_and(|name| matches!(name, ".git" | ".galpi") || lang::skips(name)))
        .build();
    let mut found = Walked::default();
    for entry in walker.flatten() {
        let Some(rel) = entry.path().strip_prefix(root).ok().and_then(Path::to_str) else { continue };
        if entry.file_type().is_some_and(|kind| kind.is_file()) {
            let name = rel.rsplit('/').next().unwrap_or(rel);
            if lang::is_marker(name) {
                found.markers.push(rel.to_string());
            }
            if lang::is_config(name) {
                found.configs.push(rel.to_string());
            }
            if lang::of(rel).is_some() {
                found.code.insert(rel.to_string());
            }
        } else {
            found.folders.insert(rel.to_string());
        }
    }
    found
}

/// The work `Index::settle` does inside one transaction. `sync` also calls it inside the applying transaction when there is little to sort.
/// Parallel workers use other connections and do not see what this transaction wrote. So `sync` passes the largest `share` so nothing is split.
fn settle_some(tx: &Connection, calls: usize, share: usize) -> rusqlite::Result<bool> {
    let path = PathBuf::from(tx.path().expect("the index is in a file"));
    // Widen to files that follow types through the changed files. A walk moves only to the file where an imported name is defined (def_file), so the files reached by walking that path backward are all of them.
    // If a path is gone, the file that wrote it was rewritten. If it was the path of a type name, that file is here with a widening mark (its fingerprint or that name's link changed). Paths of names used only in bodies are not walked by other files.
    // In languages that write members in a different file from the type, a call goes one place further: from the file defining the type to the file that attached members to it (`methods` in `go_types.rs`).
    // So from a file that attached members, widen to the file defining that type too. Files without a package row (languages that do not write one) look once per file and end.
    // From a file that gives a type another name (an alias), also widen to the file defining that type: another file attaches members under the alias name.
    // Files whose rows other files read are unchanged (seed 0) do not widen.
    // Java static imports (their rows have a target but no def_file) are followed too: a bare call's overload choice among statically imported methods is judged here (`choose_bare` in java_types.rs),
    // a walk can start from the method a static import supplies (`made().go()`), and a bare call no enclosing class answers links to a statically imported method.
    if tx.query_row("SELECT EXISTS (SELECT 1 FROM stale WHERE seed = 1)", [], |row| row.get(0))? {
        let widen = widen_sql();
        tx.execute_batch(&format!(
            "WITH RECURSIVE hit(file) AS (
                 SELECT file FROM stale WHERE seed = 1
                 {widen})
             INSERT OR IGNORE INTO stale (file, seed) SELECT file, 0 FROM hit;
             UPDATE stale SET seed = 0 WHERE seed = 1;",
        ))?;
    }
    if !follow(tx, FAR)? {
        return Ok(false);
    }
    let renamed: Vec<python_refresh::Moved> = tx.prepare_cached("SELECT file, name, owner FROM renamed")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
    if !renamed.is_empty() {
        for file in python_refresh::again(tx, &renamed, usize::MAX)?.unwrap_or_default() {
            tx.prepare_cached(MARK)?.execute(params![file, false])?;
        }
        tx.execute("DELETE FROM renamed", [])?;
    }
    // Files to sort this time. Picked until the call count exceeds calls.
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
    // Following types is most of the sorting time and can run per file. With much work, it is split up to the number of cores and run on read-only connections.
    // This connection holds the write, so no other write can slip in meanwhile. Of what this transaction changed so far only `stale` may differ for them, which sorting does not read.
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
        1 => vec![judge_anew(tx, files.iter())],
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
            let running: Vec<_> = (0..parts).map(|part| deep(scope, move || judge_anew(&worker(path)?, files.iter().skip(part).step_by(parts)))).collect();
            running.into_iter().map(|worker| worker.join().expect("a sorting worker died")).collect()
        }),
    };
    {
        let mut tie = tx.prepare_cached("INSERT INTO tied (def, name, file, call, again, holder) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
        let mut loosen = tx.prepare_cached("INSERT INTO loose (name, file, call) VALUES (?1, ?2, ?3)")?;
        let mut count = tx.prepare_cached("INSERT INTO loose_file (name, path, file, n, outside) SELECT ?1, path, id, ?3, ?4 FROM file WHERE id = ?2")?;
        let mut totals: BTreeMap<(String, i64), (usize, usize)> = BTreeMap::new();
        let judged: Vec<(i64, Vec<Judged>)> = judged.into_iter().collect::<Result<Vec<_>, _>>()?.into_iter().flatten().collect();
        for (file, _) in &judged {
            forget(tx, *file)?;
        }
        for (name, file, call, of) in judged.into_iter().flat_map(|(_, rows)| rows) {
            match of {
                Of::Here(def, again, holder) => drop(tie.execute(params![def, name, file, call, again, holder])?),
                Of::Open => {
                    loosen.execute(params![name, file, call])?;
                    totals.entry((name, file)).or_default().0 += 1;
                }
                Of::Outside => totals.entry((name, file)).or_default().1 += 1,
            }
        }
        for ((name, file), (open, outside)) in totals {
            count.execute(params![name, file, open, outside])?;
        }
        let mut done = tx.prepare_cached("DELETE FROM stale WHERE file = ?1")?;
        for file in files {
            done.execute([file])?;
        }
    }
    let done = !tx.query_row("SELECT EXISTS (SELECT 1 FROM stale)", [], |row| row.get::<_, bool>(0))?;
    Ok(done)
}

/// Whether files may have to be sorted again that are not in `stale` yet: widening or following a name would still add them.
pub(crate) const SPREADING: &str = "(EXISTS (SELECT 1 FROM stale WHERE seed = 1) OR EXISTS (SELECT 1 FROM moved WHERE done = 0) OR EXISTS (SELECT 1 FROM renamed))";

/// Files whose sorted calls may be from before the last edits, those that widening and following names would still add included.
/// Where names are still followed (`moved`, `renamed`), every file that leads to them through imports is taken: more than will be sorted again, but none is left out.
pub(crate) fn waiting(db: &Connection) -> rusqlite::Result<BTreeSet<i64>> {
    let widen = widen_sql();
    db.prepare_cached(&format!(
        "WITH RECURSIVE hit(file) AS (
             SELECT file FROM stale WHERE seed = 1 UNION SELECT file FROM moved WHERE done = 0 UNION SELECT file FROM renamed
             {widen}
             UNION SELECT i.file FROM hit CROSS JOIN import i ON i.target = hit.file AND i.name = '*')
         SELECT file FROM stale UNION SELECT file FROM hit"
    ))?
    .query_map([], |row| row.get(0))?
    .collect()
}

fn is_python(path: &str) -> bool {
    lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Python))
}

/// The names of the methods that the traits of a Rust file declare.
fn rust_trait_methods(tx: &Connection, file: i64) -> rusqlite::Result<BTreeSet<String>> {
    let rust = lang::sql_like("f.path", lang::Resolver::Rust);
    tx.prepare_cached(&format!("SELECT s.name FROM file f CROSS JOIN symbol s ON s.file = f.id AND substr(s.written, 1, 1) = 't' WHERE f.id = ?1 AND {rust}"))?.query_map([file], |row| row.get(0))?.collect()
}

/// A `conftest.py` comes or goes: the tests below it may be given other fixtures.
fn mark_below(tx: &Connection, file: i64) -> rusqlite::Result<()> {
    let below = lang::sql_conftest("f.path", "p.path");
    tx.prepare_cached(&format!("INSERT INTO stale (file, seed) SELECT p.id, 1 FROM file f CROSS JOIN file p ON {below} WHERE f.id = ?1 AND p.id <> ?1 ON CONFLICT (file) DO UPDATE SET seed = 1"))?.execute([file])?;
    Ok(())
}

/// The recursive part of widening (`settle_some`): from the files in `hit`, the files whose walk goes through them.
pub(crate) fn widen_sql() -> String {
    let rust_like = lang::sql_like("f.path", lang::Resolver::Rust);
    let python_like = lang::sql_like("f.path", lang::Resolver::Python);
    let package = lang::sql_package("f.path");
    let (conftest, python_below) = (lang::sql_conftest("f.path", "p.path"), lang::sql_like("p.path", lang::Resolver::Python));
    format!(
        "UNION SELECT i.file FROM hit CROSS JOIN import i ON i.def_file = hit.file
                 UNION SELECT i.file FROM hit CROSS JOIN import i ON i.target = hit.file AND i.spec LIKE 'static %'
                 UNION SELECT j.def_file FROM hit CROSS JOIN export p ON p.file = hit.file AND p.name = ''
                        CROSS JOIN symbol s ON s.file = p.file AND s.binding = 'member'
                        CROSS JOIN import j ON j.file = s.file AND j.local = s.container AND j.spec = '' AND j.def_file IS NOT NULL
                 UNION SELECT j.def_file FROM hit CROSS JOIN export p ON p.file = hit.file AND p.name = ''
                        CROSS JOIN import j ON j.file = p.file AND j.spec = '' AND j.local <> j.name AND instr(j.local, '.') = 0 AND j.def_file IS NOT NULL
                 UNION SELECT j.def_file FROM hit CROSS JOIN file f ON f.id = hit.file AND {rust_like}
                        CROSS JOIN symbol s ON s.file = f.id AND s.binding IN ('member', 'shared', 'static') AND s.container IS NOT NULL
                        CROSS JOIN import j ON j.file = s.file AND j.local = s.container AND j.def_file IS NOT NULL AND j.def_file <> s.file
                 UNION SELECT j.def_file FROM hit CROSS JOIN file f ON f.id = hit.file AND {rust_like}
                        CROSS JOIN typed t ON t.file = f.id AND t.name IN ('', '<impl>')
                        CROSS JOIN import j ON j.file = t.file AND j.local = t.holder AND j.def_file IS NOT NULL AND j.def_file <> t.file
                 UNION SELECT i.file FROM hit CROSS JOIN file f ON f.id = hit.file AND {python_like} CROSS JOIN import i ON i.target = f.id
                 UNION SELECT p.id FROM hit CROSS JOIN file f ON f.id = hit.file AND {python_like} CROSS JOIN file p ON p.path = {package}
                 UNION SELECT p.id FROM hit CROSS JOIN file f ON f.id = hit.file CROSS JOIN file p ON {conftest} AND {python_below}"
    )
}

/// A name missing from a Python package file (`__init__.py`) is a submodule in the same folder (`from pkg import mod`).
pub(crate) fn package_member(db: &Connection, lang: &Lang, path: &str, name: &str) -> rusqlite::Result<Option<(i64, String)>> {
    match lang.package_init.first().and_then(|init| path.strip_suffix(init)) {
        Some(folder) if folder.is_empty() || folder.ends_with('/') => submodule(db, folder.trim_end_matches('/'), name),
        _ => Ok(None),
    }
}

/// Submodule `name` of Python package folder `folder`. It points to the whole module, so the name on that side is "*".
/// The importing file's language is not taken. Each language with package files is looked up by that language's file names.
pub(crate) fn submodule(db: &Connection, folder: &str, name: &str) -> rusqlite::Result<Option<(i64, String)>> {
    let below = if folder.is_empty() { name.to_string() } else { format!("{folder}/{name}") };
    for lang in lang::LANGS {
        let (Some(init), Some(end)) = (lang.package_init.first(), lang.module_suffixes.first()) else { continue };
        for rel in [format!("{below}/{init}"), format!("{below}{end}")] {
            if let Some(id) = file_id(db, &rel)? {
                return Ok(Some((id, "*".to_string())));
            }
        }
    }
    Ok(None)
}

/// How many files are read before their rows are written, which bounds the memory.
const READ_AT_ONCE: usize = 256;

/// Reads the files on several threads, each with an extractor of its own, and returns what `read` says of each in their order.
fn read_all<T: Send>(extractors: &mut Vec<Extractor>, files: &[&String], read: &(impl Fn(&mut Extractor, &String) -> T + Sync)) -> Vec<T> {
    // A thread for fewer files than this costs more than it saves.
    let threads = std::thread::available_parallelism().map_or(1, |cores| cores.get().min(8)).min(files.len().div_ceil(8)).max(1);
    if extractors.len() < threads {
        extractors.resize_with(threads, Extractor::default);
    }
    if threads == 1 {
        return files.iter().map(|rel| read(&mut extractors[0], rel)).collect();
    }
    let next = AtomicUsize::new(0);
    let work = |extractor: &mut Extractor| {
        std::iter::from_fn(|| {
            let at = next.fetch_add(1, Ordering::Relaxed);
            files.get(at).map(|rel| (at, read(extractor, rel)))
        })
        .collect::<Vec<_>>()
    };
    let mut found: Vec<(usize, T)> = std::thread::scope(|scope| {
        let start = |extractor| deep(scope, || work(extractor));
        let threads: Vec<_> = extractors[..threads].iter_mut().map(start).collect();
        threads.into_iter().flat_map(|thread| thread.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))).collect()
    });
    found.sort_unstable_by_key(|(at, _)| *at);
    found.into_iter().map(|(_, one)| one).collect()
}

/// A thread for work that follows code as deep as it is nested (`DEEP`).
pub(crate) fn deep<'scope, T: Send + 'scope>(scope: &'scope std::thread::Scope<'scope, '_>, work: impl FnOnce() -> T + Send + 'scope) -> std::thread::ScopedJoinHandle<'scope, T> {
    std::thread::Builder::new().stack_size(crate::DEEP).spawn_scoped(scope, work).expect("a thread can start")
}

pub(crate) fn file_id(db: &Connection, rel: &str) -> rusqlite::Result<Option<i64>> {
    db.prepare_cached("SELECT id FROM file WHERE path = ?1")?.query_row([rel], |row| row.get(0)).optional()
}

/// What means something else in a file whose import rows moved.
enum Touched {
    Any,
    /// Names as `local_name` gives them.
    TypeScript(HashSet<String>),
    /// Names with their owners (`python_refresh.rs`).
    Python(BTreeSet<(String, String)>),
}

/// The files that write a type of Java file ?1 package-qualified (a.b.C), as an ancestor or anywhere else (`NAMED`). Their walk lands in that file without an import row (`sync` 6).
const NAMING: &str = "SELECT DISTINCT t.file FROM export p CROSS JOIN export e ON e.file = p.file AND e.from_name IS NULL AND e.name <> ''
                       CROSS JOIN typed t ON t.name = '' AND (t.type = p.local || '.' || e.name OR substr(t.type, 1, length(p.local || '.' || e.name) + 1) = p.local || '.' || e.name || '.')
                      WHERE p.file = ?1 AND p.name = ''";

/// The rows of a TypeScript file that `ts_types.rs` reads for the calls of other files: its types by name, its exports, and where its imports lead.
struct TypeScriptRows {
    types: BTreeMap<String, String>,
    exports: BTreeSet<[Option<String>; 3]>,
    /// `local_name`, then local, name, spec, target, def_file and def_name.
    imports: BTreeSet<(String, String, String, String, Option<i64>, Option<i64>, Option<String>)>,
}

/// Names of a TypeScript file that came to mean something else: its own or imported ones, and exported ones.
#[derive(Default)]
struct Moved {
    names: HashSet<String>,
    exports: HashSet<String>,
}

/// The name of an import row as the types of its file write it: `ns` for `ns.f`, the path for what `import('./m')` gives.
fn local_name<'a>(local: &'a str, spec: &'a str) -> &'a str {
    if local.starts_with("import ") { spec } else { outer_name(local) }
}

/// The name that leads to a member of a namespace.
fn outer_name(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

impl TypeScriptRows {
    fn of(tx: &Connection, file: i64) -> rusqlite::Result<TypeScriptRows> {
        // The row without a name is what the file's own calls name.
        let types = tx.prepare_cached("SELECT name, text FROM typing WHERE file = ?1 AND name <> ''")?.query_map([file], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        let exports = tx.prepare_cached("SELECT name, local, from_name FROM export WHERE file = ?1")?.query_map([file], |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?]))?.collect::<Result<_, _>>()?;
        let imports = tx
            .prepare_cached("SELECT local, name, spec, target, def_file, def_name FROM import WHERE file = ?1")?
            .query_map([file], |row| {
                let (local, spec): (String, String) = (row.get(0)?, row.get(2)?);
                Ok((local_name(&local, &spec).to_string(), local, row.get(1)?, spec, row.get(3)?, row.get(4)?, row.get(5)?))
            })?
            .collect::<Result<_, _>>()?;
        Ok(TypeScriptRows { types, exports, imports })
    }

    fn moved(&self, now: &TypeScriptRows) -> Moved {
        let types = |one: &TypeScriptRows, other: &TypeScriptRows| one.types.iter().filter(|(name, text)| other.types.get(*name) != Some(text)).map(|(name, _)| outer_name(name).to_string()).collect::<Vec<_>>();
        Moved {
            names: types(self, now).into_iter().chain(types(now, self)).chain(self.imports.symmetric_difference(&now.imports).map(|(name, ..)| name.clone())).collect(),
            exports: self.exports.symmetric_difference(&now.exports).filter_map(|[name, ..]| name.clone()).collect(),
        }
    }
}

/// Whether a text of `ts_read.rs` may name `name`. A digit or a letter that says what follows may stand right before a name.
fn names(text: &str, name: &str) -> bool {
    let inside = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_' || byte >= 0x80;
    text.match_indices(name).any(|(at, _)| {
        let before = text.as_bytes()[..at].last().is_none_or(|&byte| !inside(byte) || byte.is_ascii_digit() || b"NKSsi".contains(&byte));
        before && text.as_bytes().get(at + name.len()).is_none_or(|&byte| !inside(byte) && byte != b'$')
    })
}

/// How many files `follow` looks into while an edit is applied, and in one step of the deferred work.
const NEAR: usize = 30;
const FAR: usize = 1000;

/// Marks the TypeScript files that read, through any number of others, names that moved (`moved`), looking into at most `files` of them. True when nothing is left to follow.
/// A type leads on only to what its text names: names of its own file, and through that file's imports names of others.
fn follow(tx: &Connection, files: usize) -> rusqlite::Result<bool> {
    let mut next = tx.prepare_cached("SELECT file FROM moved WHERE done = 0 LIMIT 1")?;
    let mut here = tx.prepare_cached("SELECT name, export, done FROM moved WHERE file = ?1")?;
    let mut texts = tx.prepare_cached("SELECT name, text FROM typing WHERE file = ?1 AND name <> ''")?;
    let mut exported = tx.prepare_cached("SELECT name, local FROM export WHERE file = ?1 AND from_name IS NULL AND local IS NOT NULL")?;
    let mut importing = tx.prepare_cached("SELECT file, local, spec, NULLIF(def_name, '*') FROM import WHERE def_file = ?1 UNION SELECT file, local, spec, NULL FROM import WHERE target = ?1 AND name = '*'")?;
    let mut reach = tx.prepare_cached("INSERT OR IGNORE INTO moved (file, export, name, done) VALUES (?1, 0, ?2, 0)")?;
    let mut finish = tx.prepare_cached("UPDATE moved SET done = 1 WHERE file = ?1 AND done = 0")?;
    let mut done = tx.prepare_cached("INSERT OR IGNORE INTO moved (file, export, name, done) VALUES (?1, 0, ?2, 1)")?;
    let mut mark = tx.prepare_cached(MARK)?;
    for _ in 0..files {
        let Some(file) = next.query_row([], |row| row.get::<_, i64>(0)).optional()? else {
            tx.prepare_cached("DELETE FROM moved")?.execute([])?;
            return Ok(true);
        };
        let rows: Vec<(String, bool, bool)> = here.query_map([file], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
        let waiting = |exports: bool| rows.iter().filter(move |(_, export, done)| *export == exports && !done).map(|(name, ..)| name.clone());
        let (mut fresh, mut exports): (Vec<String>, HashSet<String>) = (waiting(false).collect(), waiting(true).collect());
        let mut followed: HashSet<String> = rows.iter().filter(|(_, export, _)| !export).map(|(name, ..)| name.clone()).collect();
        let mut left: Vec<(String, String)> = texts.query_map([file], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        let mut at = 0;
        while at < fresh.len() {
            let name = fresh[at].clone();
            left.retain(|(row, text)| {
                let named = names(text, &name);
                if named && followed.insert(outer_name(row).to_string()) {
                    fresh.push(outer_name(row).to_string());
                }
                !named
            });
            at += 1;
        }
        let known: Vec<(String, String)> = exported.query_map([file], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        finish.execute([file])?;
        for name in &fresh {
            done.execute(params![file, name])?;
        }
        exports.extend(known.iter().filter(|(_, local)| fresh.iter().any(|name| name == outer_name(local))).map(|(name, _)| name.clone()));
        let mut rows = importing.query([file])?;
        while let Some(row) = rows.next()? {
            let name: Option<String> = row.get(3)?;
            // A name that is not among the exports is one of a namespace the file exports whole (`export = x`). A row without a name imports the whole file.
            if name.map_or(!exports.is_empty(), |name| exports.contains(&name) || !known.iter().any(|(export, _)| *export == name)) {
                let importer: i64 = row.get(0)?;
                mark.execute(params![importer, false])?;
                reach.execute(params![importer, local_name(&row.get::<_, String>(1)?, &row.get::<_, String>(2)?)])?;
            }
        }
    }
    Ok(false)
}

/// What other files' calls can read from a file, apart from `hosts`: its definitions without lines, its written types, its import rows, and its export rows. Each sorted.
type Read = [Vec<Vec<rusqlite::types::Value>>; 4];

struct Narrowed {
    members: BTreeSet<String>,
    exports: BTreeSet<String>,
}

fn read_rows(tx: &Connection, file: i64) -> rusqlite::Result<Read> {
    let rows = |sql: &str, columns: usize| -> rusqlite::Result<Vec<Vec<rusqlite::types::Value>>> {
        tx.prepare_cached(sql)?.query_map([file], |row| (0..columns).map(|at| row.get(at)).collect())?.collect()
    };
    Ok([
        rows("SELECT name, kind, container, binding, returns, passes, arity, params, access, written FROM symbol WHERE file = ?1 ORDER BY 1, 2, 3, 4, 5, 6, 7, 8, 9, 10", 10)?,
        rows("SELECT holder, name, type, rank FROM typed WHERE file = ?1 AND holder <> '.' ORDER BY 1, 2, 3, 4", 4)?,
        rows("SELECT spec, name, local, target, other, def_file, def_name FROM import WHERE file = ?1 ORDER BY 1, 2, 3, 4, 5, 6, 7", 7)?,
        rows("SELECT name, local, from_spec, from_file, from_other, from_name FROM export WHERE file = ?1 ORDER BY 1, 2, 3, 4, 5, 6", 6)?,
    ])
}

/// The member names and exported function names another file's calls must be judged again for after `file` was rewritten from `before`,
/// when nothing else other files read from it changed. None otherwise (falls back to full widening).
/// - Types, non-function top-level definitions, and written types (`typed`) are read without a call/export name (APART, kinds, ancestors, properties): they must be equal.
/// - For Java, exports (package rows and top-level types) must also be unchanged, and `through_type`'s global `params IS NOT NULL` check must stay invariant.
/// - For non-Java languages, direct local exports of top-level functions (`binding = 'module'`, `kind = 'function'`) may be added, removed, or have their signatures changed:
///   `relink_through` / `relink_folder` already marked files whose import links moved (`work.touched`), and `made` reads such functions only through import rows pointing to `(file, export_name)`.
/// - Other files resolve type names written in this file through its import rows. A changed import row mentioned by fixed rows falls back to full widening;
///   one mentioned only by members or functions adds those members or exported functions.
fn narrow_moved(tx: &Connection, file: i64, before: &Read, exports_changed: bool, is_java: bool) -> rusqlite::Result<Option<Narrowed>> {
    use rusqlite::types::Value;
    fn text(value: &Value) -> &str {
        match value {
            Value::Text(text) => text,
            _ => "",
        }
    }
    /// Names, and names with what they are taken through (`p.T`), as import rows have them.
    fn words(rows: &[&Vec<Value>]) -> HashSet<String> {
        let whole = rows.iter().flat_map(|row| row.iter()).flat_map(|value| text(value).split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '$' | '.'))));
        whole.flat_map(|word| word.split('.').chain([word])).filter(|word| !word.is_empty()).map(str::to_string).collect()
    }
    if is_java && exports_changed {
        return Ok(None);
    }
    let after = read_rows(tx, file)?;
    let func_sym = |row: &&Vec<Value>| !is_java && text(&row[3]) == "module" && text(&row[1]) == "function";
    let fixed_sym = |row: &&Vec<Value>| matches!(text(&row[1]), "class" | "interface" | "enum" | "record" | "annotation") || (text(&row[3]) == "module" && !func_sym(row));
    let fixed_syms = |read: &Read| read[0].iter().filter(fixed_sym).cloned().collect::<Vec<_>>();
    if before[1] != after[1] || fixed_syms(before) != fixed_syms(&after) {
        return Ok(None);
    }
    // These rows do not tell which of several types of one name a member moved between.
    let types: Vec<&str> = after[0].iter().filter(fixed_sym).map(|row| text(&row[0])).collect();
    if is_java && types.windows(2).any(|two| two[0] == two[1]) {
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
    let (old_members, new_members) = (by(&before[0], 0, |row| !fixed_sym(row) && !func_sym(row)), by(&after[0], 0, |row| !fixed_sym(row) && !func_sym(row)));
    let (old_funcs, new_funcs) = (by(&before[0], 0, func_sym), by(&after[0], 0, func_sym));
    let mut members = moved(&old_members, &new_members);
    // A lambda takes its parameter types from the one method its interface leaves without a body (`java_types.rs`), and its file never names that method.
    // A method with a body counts too: it may be the body of an inherited one. Widen fully.
    let interfaces: HashSet<&str> = after[0].iter().filter(|row| text(&row[1]) == "interface").map(|row| text(&row[0])).collect();
    if is_java && members.iter().any(|name| old_members.get(name).into_iter().chain(new_members.get(name)).flatten().any(|row| interfaces.contains(text(&row[2])))) {
        return Ok(None);
    }
    // `for x := range v.m` (Go) reads the parameter of a method that takes one function, and no call is named m.
    if members.iter().any(|name| old_members.get(name).into_iter().chain(new_members.get(name)).flatten().any(|row| text(&row[9]).starts_with("(func("))) {
        return Ok(None);
    }
    let mut changed_funcs = moved(&old_funcs, &new_funcs);
    let mut exports = BTreeSet::new();

    // Fixed names that a module function must not collide with (types, non-function top-level symbols, typed holders/variables).
    // A function a top-level variable of this file holds the value of (`MADE`) is one too: calls in other files reach its return type through that variable, not through an import of the function.
    let made = |row: &&Vec<Value>| row[3] == Value::Integer(i64::from(MADE));
    let fixed_names: HashSet<&str> = before[0]
        .iter()
        .filter(fixed_sym)
        .map(|row| text(&row[0]))
        .chain(before[1].iter().flat_map(|row| [text(&row[0]), text(&row[1])]))
        .chain(before[1].iter().filter(made).map(|row| text(&row[2])))
        .chain(before[1].iter().filter_map(|row| led(text(&row[2]))))
        .chain(before[0].iter().filter(fixed_sym).filter_map(|row| text(&row[9]).strip_prefix('=')).flat_map(|value| value.split(|c: char| !(c.is_alphanumeric() || c == '_'))))
        .filter(|name| !name.is_empty())
        .collect();

    // Check differing export rows: only direct local exports of pure module functions are narrowable.
    if before[3] != after[3] {
        let (old_exp, new_exp) = (by(&before[3], 0, |_| true), by(&after[3], 0, |_| true));
        for exp_name in moved(&old_exp, &new_exp) {
            for row in old_exp.get(&exp_name).into_iter().flatten().chain(new_exp.get(&exp_name).into_iter().flatten()) {
                let local = text(&row[1]);
                let direct = !exp_name.is_empty() && exp_name != "*" && !local.is_empty() && row[2] == Value::Null && row[3] == Value::Null && row[4] == Value::Null && row[5] == Value::Null;
                if !direct || fixed_names.contains(local) || !(old_funcs.contains_key(local) || new_funcs.contains_key(local)) {
                    return Ok(None);
                }
                changed_funcs.insert(local.to_string());
            }
            exports.insert(exp_name);
        }
    }

    // Check changed import rows: any import mentioned by fixed rows falls back to full widening.
    let fixed_words = words(&before[1].iter().chain(before[0].iter().filter(fixed_sym)).collect::<Vec<_>>());
    for local in moved(&by(&before[2], 2, |_| true), &by(&after[2], 2, |_| true)) {
        // A star import may give any name of the file another meaning.
        if local.is_empty() {
            return Ok(None);
        }
        if fixed_words.contains(&local) {
            return Ok(None);
        }
        for (name, rows) in old_members.iter().chain(&new_members) {
            if words(rows).contains(&local) {
                members.insert(name.clone());
            }
        }
        for (name, rows) in old_funcs.iter().chain(&new_funcs) {
            if words(rows).contains(&local) {
                changed_funcs.insert(name.clone());
            }
        }
    }

    // Map every changed module function to all of its direct export names (in before or after), rejecting collisions with fixed/non-function exports.
    if !changed_funcs.is_empty() {
        for local in &changed_funcs {
            if fixed_names.contains(local.as_str()) {
                return Ok(None);
            }
        }
        for row in before[3].iter().chain(&after[3]) {
            let (exp_name, local) = (text(&row[0]), text(&row[1]));
            if row[5] == Value::Null && changed_funcs.contains(local) && !exp_name.is_empty() {
                exports.insert(exp_name.to_string());
            }
        }
        // Reject if any changed export name is also used by another non-function export (e.g. re-export or type export).
        for row in before[3].iter().chain(&after[3]) {
            let (exp_name, local) = (text(&row[0]), text(&row[1]));
            if exports.contains(exp_name) && (row[5] != Value::Null || !changed_funcs.contains(local)) {
                return Ok(None);
            }
        }
    }

    // A member or function is also read by a path step (`m()` in `T.m()`, the row of a top-level variable made by a call, METHOD_STEP; `m()` in the path of a value, HELD_VALUE in query.rs), where no call is
    // named m: widen fully. A name with two leading underscores (Python's `__enter__`) is read where only the language names it.
    if !members.is_empty() || !changed_funcs.is_empty() {
        if members.iter().any(|name| name.starts_with("__")) {
            return Ok(None);
        }
        // A class answering for properties it lacks (its row '*', UNKNOWN in extract.rs) is read by what it and its ancestors do not have, where no call is named that.
        let had = |read: &Read| read[0].iter().map(|row| (text(&row[2]).to_string(), text(&row[0]).to_string())).collect::<BTreeSet<_>>();
        if had(before) != had(&after) && tx.prepare_cached("SELECT EXISTS (SELECT 1 FROM typed WHERE name = '*')")?.query_row([], |row| row.get::<_, bool>(0))? {
            return Ok(None);
        }
        let mut paths = tx.prepare_cached("SELECT type FROM typed WHERE holder = '' AND type LIKE '%()' OR instr(type, '/') > 0 UNION SELECT returns FROM symbol WHERE instr(returns, '/') > 0")?;
        let stepped = paths.query_map([], |row| row.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
        if stepped.iter().flat_map(|path| path.split(['.', '/'])).filter_map(|step| step.trim_end_matches("[]").strip_suffix("()")).any(|step| members.contains(step) || changed_funcs.contains(step)) {
            return Ok(None);
        }
    }
    Ok(Some(Narrowed { members, exports }))
}

/// Page cache of a worker connection that judges calls, in KiB (negative cache_size). 16 MB, measured on java-netty only (16, 32, 64 and 256 MB took the same time there).
const JUDGE_CACHE: &str = "PRAGMA cache_size = -16384;";

/// Sorts out the calls of a few files.
pub(crate) fn judge_some<'a>(db: &Connection, files: impl Iterator<Item = &'a i64>) -> rusqlite::Result<Vec<Judged>> {
    in_chunks(db, files, judge)
}

/// Each call of a few files that following types leads to a definition (`query::each`).
pub(crate) fn each_of<'a>(db: &Connection, files: impl Iterator<Item = &'a i64>) -> rusqlite::Result<Vec<(i64, i64, i64, usize)>> {
    in_chunks(db, files, each)
}

/// Sorts out the calls of a few files and gives back those files whose sorted rows are to be written: most files sorted again come out as they were, and one connection writes.
fn judge_anew<'a>(db: &Connection, files: impl Iterator<Item = &'a i64>) -> rusqlite::Result<Vec<(i64, Vec<Judged>)>> {
    let mut by: BTreeMap<i64, Vec<Judged>> = files.map(|file| (*file, Vec::new())).collect();
    let files: Vec<i64> = by.keys().copied().collect();
    for row in judge_some(db, files.iter())? {
        by.get_mut(&row.1).expect("a call of these files").push(row);
    }
    type Rows = (BTreeSet<(String, i64, i64, usize, String)>, BTreeSet<(String, i64)>, BTreeMap<String, usize>);
    let mut tied = db.prepare_cached("SELECT name, call, def, again, holder FROM tied WHERE file = ?1")?;
    let mut loose = db.prepare_cached(&format!("SELECT name, call FROM loose WHERE file = ?1 AND {CALLED}"))?;
    let mut outside = db.prepare_cached(&format!("SELECT name, outside FROM loose_file WHERE path = (SELECT path FROM file WHERE id = ?1) AND outside > 0 AND {CALLED}"))?;
    let mut anew = Vec::new();
    for (file, rows) in by {
        let before: Rows = (
            tied.query_map([file], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?.collect::<Result<_, _>>()?,
            loose.query_map([file], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?,
            outside.query_map([file], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?,
        );
        let mut now = Rows::default();
        for (name, _, call, of) in &rows {
            match of {
                Of::Here(def, again, holder) => drop(now.0.insert((name.clone(), *call, *def, *again, holder.clone()))),
                Of::Open => drop(now.1.insert((name.clone(), *call))),
                Of::Outside => *now.2.entry(name.clone()).or_default() += 1,
            }
        }
        if now != before {
            anew.push((file, rows));
        }
    }
    Ok(anew)
}

/// Reads the calls of some files, with the files of one language at a time in the chunk table.
fn in_chunks<'a, T>(db: &Connection, files: impl Iterator<Item = &'a i64>, read: impl Fn(&Connection) -> rusqlite::Result<Vec<T>>) -> rusqlite::Result<Vec<T>> {
    db.execute_batch(
        "CREATE TEMP TABLE IF NOT EXISTS chunk (file INTEGER PRIMARY KEY);
         CREATE TEMP TABLE IF NOT EXISTS started (call INTEGER, member TEXT, file INTEGER, name TEXT, field TEXT, ofile INTEGER, oname TEXT, far INTEGER, trail TEXT, apart INTEGER);",
    )?;
    // Each language's files are judged apart: a step of the walk pays for the branches of every language in its chunk (immich: Python scripts among TypeScript files), and no answer depends on which files share one.
    let mut groups: Vec<(Option<lang::Resolver>, Vec<i64>)> = Vec::new();
    {
        let mut path = db.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
        for &file in files {
            let resolver = lang::of(&path.query_row([file], |row| row.get::<_, String>(0))?).map(|lang| lang.resolver);
            match groups.iter_mut().find(|group| group.0 == resolver) {
                Some(group) => group.1.push(file),
                None => groups.push((resolver, vec![file])),
            }
        }
    }
    let mut judged = Vec::new();
    for (_, files) in groups {
        db.execute_batch("DELETE FROM chunk")?;
        let mut put = db.prepare_cached("INSERT INTO chunk (file) VALUES (?1)")?;
        for file in files {
            put.execute([file])?;
        }
        judged.extend(read(db)?);
    }
    Ok(judged)
}

/// Sorted rows are found by the names file ?1 calls.
const CALLED: &str = "name IN (SELECT DISTINCT name FROM call WHERE file = ?1)";

/// Deletes the sorted rows of one file's calls. Called before that file's calls are deleted. Rows recorded as unconfirmed are found by the names that file called.
fn forget(tx: &Connection, file: i64) -> rusqlite::Result<()> {
    tx.prepare_cached(&format!("DELETE FROM loose WHERE file = ?1 AND {CALLED}"))?.execute([file])?;
    tx.prepare_cached(&format!("DELETE FROM loose_file WHERE path = (SELECT path FROM file WHERE id = ?1) AND {CALLED}"))?.execute([file])?;
    tx.prepare_cached("DELETE FROM tied WHERE file = ?1")?.execute([file])?;
    Ok(())
}

/// Records files to sort again. Files already deleted are not recorded. A widening mark (seed 1), once recorded, stays.
const MARK: &str = "INSERT INTO stale (file, seed) SELECT id, ?2 FROM file WHERE id = ?1 ON CONFLICT (file) DO UPDATE SET seed = MAX(seed, excluded.seed)";

/// When file `file` attached members to another file's type, the files defining that type. Calls come from those files to this file's members (`methods` in `go_types.rs`).
/// When that path disappears (member deleted, file deleted, dropped from the build, the row that found the type points elsewhere), calls that came through that file must be sorted again, but once it is gone which file it was is unknown.
/// The def of sorted rows (tied) does not find them all either: calls that reached two or more definitions and were not confirmed are not there. So this is read before deleting or changing the path.
/// Also includes the file of a type when the file gave that type another name (an alias): another file attaches members under the alias name.
fn hosts(tx: &Connection, file: i64) -> rusqlite::Result<Vec<i64>> {
    let rust_like = lang::sql_like("f.path", lang::Resolver::Rust);
    tx.prepare_cached(&format!(
        "SELECT j.def_file FROM export p CROSS JOIN symbol s ON s.file = p.file AND s.binding = 'member'
          CROSS JOIN import j ON j.file = s.file AND j.local = s.container AND j.spec = '' AND j.def_file IS NOT NULL
          WHERE p.file = ?1 AND p.name = ''
          UNION SELECT j.def_file FROM export p
          CROSS JOIN import j ON j.file = p.file AND j.spec = '' AND j.local <> j.name AND instr(j.local, '.') = 0 AND j.def_file IS NOT NULL
          WHERE p.file = ?1 AND p.name = ''
          UNION SELECT j.def_file FROM file f
          CROSS JOIN symbol s ON s.file = f.id AND s.binding IN ('member', 'shared', 'static') AND s.container IS NOT NULL
          CROSS JOIN import j ON j.file = s.file AND j.local = s.container AND j.def_file IS NOT NULL AND j.def_file <> s.file
          WHERE f.id = ?1 AND {rust_like}
          UNION SELECT j.def_file FROM file f
          CROSS JOIN typed t ON t.file = f.id AND t.name IN ('', '<impl>')
          CROSS JOIN import j ON j.file = t.file AND j.local = t.holder AND j.def_file IS NOT NULL AND j.def_file <> t.file
          WHERE f.id = ?1 AND {rust_like} ORDER BY 1"
    ))?
    .query_map([file], |row| row.get(0))?
    .collect()
}

/// The top-level name of the file that a written path leads on at (`.x.p.m()`, `.asset`; HELD_PATH and STATIC_CLASS in query.rs). Walks from other files reach it whether or not it is exported.
fn led(of: &str) -> Option<&str> {
    of.strip_prefix('.')?.split('.').next().map(|name| name.trim_end_matches("()"))
}

/// Fingerprint of the rows read from this file when sorting other files' calls. Holds only what walks that follow types (THROUGH_TYPE, RECEIVER_SETTLED in `query.rs`) read from other files.
/// - Exported names. Read when turning an imported name into a name inside this file.
/// - Holder, name and return type of members (member, static), and whether they return their first argument's type.
/// - Return types of exported top-level definitions, and whether they return their first argument's type. It is the type of the value another file gets by calling that function.
/// - Written types (properties, ancestors, top-level variables).
///
/// The row a member-attaching file writes to find the type in its package (the row `methods` in `go_types.rs` goes back on) is not here. Whether that row exists is decided by this file's members and exported names,
/// but a file dropped from the build leaves its members as they were and just does not write that row. Where that row points is decided by other files too. So the row's end (`hosts`) is compared separately before and after the edit (6 in `sync`).
///
/// Line numbers, calls, inner definitions and top-level definitions that are not exported are not included. Walks do not read them from other files. If walks read more, add it here too. If something is left out, an edit is taken as body-only and passed over, and unedited files' sorted rows go stale.
fn shape(facts: &Facts) -> i64 {
    // Where a file declares several types of one name, `java_types.rs` tells by lines whose a member is: the types around each.
    let types: Vec<&Symbol> = facts.symbols.iter().filter(|symbol| symbol.written.is_some() && matches!(symbol.kind.as_str(), "class" | "interface" | "enum" | "record" | "annotation")).collect();
    let mut names = HashSet::new();
    let paths: Vec<(&Symbol, String)> = if types.iter().all(|of| names.insert(&of.name)) {
        Vec::new()
    } else {
        let around = |inner: &Symbol| types.iter().filter(|of| of.line <= inner.line && inner.end_line <= of.end_line).map(|of| of.name.as_str()).collect::<Vec<_>>().join(".");
        facts.symbols.iter().filter(|symbol| symbol.binding.is_some()).map(|symbol| (symbol, around(symbol))).collect()
    };
    let exported: HashSet<&str> = facts.exports.iter().filter_map(|export| export.local.as_deref()).chain(facts.typed.iter().filter_map(|typed| led(&typed.of))).collect();
    let mut seen: Vec<(u8, Option<&str>, &str, Option<&str>, Option<&str>, u32)> = Vec::new();
    for export in &facts.exports {
        let (spec, there) = export.from.as_ref().map_or((None, None), |(spec, there)| (Some(spec.as_str()), Some(there.as_str())));
        seen.push((0, export.local.as_deref(), &export.name, spec, there, 0));
    }
    // If there are two or more classes of the same name and any of them is not at the top level, walks do not go through that name (APART in `query.rs`).
    let mut classes: HashMap<&str, (usize, bool)> = HashMap::new();
    // Java's enum counts too: only in a file with a package row, as in APART.
    let packaged = facts.exports.iter().any(|export| export.name.is_empty());
    for symbol in facts.symbols.iter().filter(|symbol| matches!(symbol.kind.as_str(), "class" | "interface" | "record" | "annotation") || packaged && symbol.kind == "enum") {
        let known = classes.entry(&symbol.name).or_default();
        *known = (known.0 + 1, known.1 || !matches!(symbol.binding, Some(Binding::Module | Binding::Type)));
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
        if symbol.params.is_some() || symbol.arity.is_some() || symbol.access.is_some() {
            seen.push((7, symbol.container.as_deref(), &symbol.name, symbol.params.as_deref(), symbol.access, symbol.arity.map_or(u32::MAX, |arity| arity as i32 as u32)));
        }
    }
    // What the type readers (`java_types.rs`, `rust_types.rs`, `go_types.rs`, `python_types.rs`) read of a definition. In Python, what is around a definition and which of two of one name comes last count too, so each goes with its place in the order.
    for (at, symbol) in facts.symbols.iter().filter(|symbol| symbol.written.is_some()).enumerate() {
        seen.push((10, symbol.container.as_deref(), &symbol.name, symbol.written.as_deref(), None, at as u32));
    }
    // A Go name defined twice is neither definition (`go_types.rs`).
    let mut once = HashSet::new();
    for symbol in facts.symbols.iter().filter(|symbol| packaged && symbol.arity.is_none() && matches!(symbol.binding, Some(Binding::Module | Binding::Member))) {
        if !once.insert((&symbol.container, &symbol.name)) {
            seen.push((13, symbol.container.as_deref(), &symbol.name, None, None, 0));
        }
    }
    for (symbol, path) in &paths {
        seen.push((11, Some(path), &symbol.name, symbol.written.as_deref(), symbol.access, symbol.binding.map_or(0, |of| of as u32)));
        seen.push((12, Some(path), &symbol.name, Some(symbol.kind.as_str()), None, 0));
    }
    // class, enum and annotation in a file with a package row are Java's. Their presence tells them from interfaces.
    // A top-level class elsewhere: walks go from a call on its name to its static side (STATIC_CLASS in query.rs).
    for symbol in facts.symbols.iter().filter(|symbol| symbol.kind == "record" || (packaged && matches!(symbol.kind.as_str(), "enum" | "class" | "annotation")) || (symbol.kind == "class" && symbol.binding == Some(Binding::Module))) {
        seen.push((8, symbol.container.as_deref(), &symbol.name, Some(symbol.kind.as_str()), None, 0));
    }
    // Names written paths lead on at: whether each is a definition here, and of which kind (NAMED_SELECT in query.rs).
    let led_to: HashSet<&str> = facts.typed.iter().filter_map(|typed| led(&typed.of)).collect();
    for symbol in facts.symbols.iter().filter(|symbol| symbol.binding == Some(Binding::Module) && led_to.contains(symbol.name.as_str())) {
        seen.push((9, None, &symbol.name, Some(symbol.kind.as_str()), None, 0));
    }
    // Only the file itself reads its open Rust locals, which hold numbers of its calls.
    for typed in facts.typed.iter().filter(|typed| typed.holder != NAMED && typed.name != LET) {
        // Ancestors also record their written order. A changed order changes which class's member is picked.
        seen.push((4, Some(&typed.holder), &typed.name, Some(&typed.of), None, typed.rank));
    }
    // Walks only check whether a row exists. How many times or in what order does not affect the answer.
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

/// The package a Java file names.
fn package_of(tx: &Connection, file: i64) -> rusqlite::Result<Option<String>> {
    tx.prepare_cached("SELECT local FROM export WHERE file = ?1 AND name = ''")?.query_row([file], |row| row.get(0)).optional().map(Option::flatten)
}

/// Where one imported name links: (name inside this file, defining file, definition name).
type Links = Vec<(String, Option<i64>, Option<String>)>;

/// A file rewritten this time.
struct Rewritten {
    id: i64,
    path: PathBuf,
    /// Number of calls in this file.
    calls: usize,
    imports: Vec<Import>,
    late: Late,
    exports_changed: bool,
    /// A Java file whose declared types (name, kind) differ from before the rewrite (`declared_types`).
    types_moved: bool,
    /// If the rows other files read (`shape`) are the same as before the edit, the type names in those rows and where those names linked before the edit.
    kept: Option<(HashSet<String>, Links)>,
    /// Files of the types this file attached members to before the edit (`hosts`).
    hosts: Vec<i64>,
    /// A file that was indexed before: its rows before the rewrite (`read_rows`).
    read: Option<Read>,
    /// The same for a Python file.
    told: Option<python_refresh::Told>,
    /// For rewritten Rust files, export rows before the rewrite (compared after `resolve_rust_exports`).
    exports_before: Option<Vec<[rusqlite::types::Value; 6]>>,
    /// For rewritten TypeScript files, the rows other files read, before the rewrite.
    written: Option<TypeScriptRows>,
}

/// The columns `target`, `def_file` and `def_name` of a Rust import.
type RustLink = (Option<i64>, Option<i64>, Option<String>);

/// (file, exported name) -> the (file, name) where that name is actually defined
type Memo = HashMap<(i64, String), Option<(i64, String)>>;

/// The work done inside one transaction.
struct Work<'a> {
    tx: &'a Transaction<'a>,
    root: &'a Path,
    typescript: &'a TypeScriptImports,
    python: &'a Python,
    go_modules: &'a GoModules,
    rust_configs: &'a [String],
    /// Files not rewritten whose imports now point to a different definition. Their calls must be sorted again.
    touched: RefCell<HashMap<i64, Touched>>,
    /// Folders where a file with a package row changed its exported names, or where such a file disappeared. The definitions those folders' files find by bare name may change (`relink_folder`).
    rescope: RefCell<BTreeSet<String>>,
    /// Folder -> the packages its files form.
    /// This and `names` are used only within one refresh and are filled once every file has been rewritten (after 3). From then on files and exported names do not change.
    packages: RefCell<HashMap<String, Rc<Package>>>,
    /// (folder, package name) -> names exported by that package's files -> defining file. None for names several files define.
    names: RefCell<HashMap<(String, String), Rc<Scope>>>,
    /// Table that resolves Java imports. Like `packages`, built the first time Java imports are resolved after every file has been rewritten.
    java_types: RefCell<Option<Rc<JavaTypes>>>,
    /// The path and text of every readable `Cargo.toml`, read from disk when first needed.
    rust_manifests: OnceCell<Vec<(String, String)>>,
    /// Names of all Python files and of the folders they are in.
    python_modules: OnceCell<HashSet<String>>,
    /// Workspace & module-tree resolver for Rust. Built after every file has been rewritten.
    rust: RefCell<Option<Rc<RustWorkspace>>>,
}

/// Names visible by bare name in one package and the files defining them. None for names several files define.
type Scope = HashMap<String, Option<i64>>;

/// What was read from the package rows of the files directly in one folder.
struct Package {
    /// File -> its package name. Files without a package row are not included.
    clauses: HashMap<i64, String>,
    /// The package name a file importing this folder sees: the one package name, among those of files exporting names, that does not end in `_test`, if there is exactly one.
    /// Not the last segment of the import path (`package clientv3` in folder `client/v3`). With two or more, None, since which one the build uses is not read.
    importable: Option<String>,
}

/// The destination of an import the resolver found. The writing side turns it into the two columns of the storage format.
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
    /// Where an import string points: one of (indexed file, path of a non-indexed file in the repository), or neither.
    /// A Python namespace package (folder without `__init__.py`) is returned as a non-indexed path. Names imported from that folder are submodules (`define`).
    /// A Go import points to a package folder. That folder is also returned as a non-indexed path. The repository folder is the empty string.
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
            // Rust files are linked by `rust_links` and `resolve_rust_exports`.
            Some((_, lang::Resolver::Rust)) => return Ok(ImportTarget::Unresolved),
            Some((_, lang::Resolver::Oxc)) | None => match self.typescript.resolve(from, spec, &|rel| Ok(file_id(self.tx, rel)?.is_some()))? {
                // It still means something of the repository: a file not written yet, or gone.
                None => return Ok(self.typescript.missing(self.root, from, spec).and_then(|path| Some(path.to_str()?.to_string())).map_or(ImportTarget::Unresolved, ImportTarget::Unindexed)),
                found => found,
            },
        };
        let Some(rel) = found.as_ref().and_then(|path| path.strip_prefix(self.root).ok()).and_then(Path::to_str) else { return Ok(ImportTarget::Unresolved) };
        if rel.split('/').any(lang::skips) {
            return Ok(ImportTarget::Unresolved);
        }
        Ok(match file_id(self.tx, rel)? {
            Some(id) => ImportTarget::Indexed(id),
            None => ImportTarget::Unindexed(rel.to_string()),
        })
    }

    /// Table that resolves Java imports. Read from the package rows and exported names of indexed Java files.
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

    fn rust_manifests(&self) -> &[(String, String)] {
        self.rust_manifests.get_or_init(|| self.rust_configs.iter().filter_map(|path| Some((path.clone(), fs::read_to_string(self.root.join(path)).ok()?))).collect())
    }

    /// The crates of the repository (`Shared`), which the manifests and the Rust files alone tell.
    fn rust_crates(&self) -> rusqlite::Result<String> {
        let mut files = self.tx.prepare(&format!("SELECT path, id FROM file WHERE {}", lang::sql_like("path", lang::Resolver::Rust)))?;
        let files = files.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        Ok(rust_shared::crates_text(&RustWorkspace::crates(self.rust_manifests(), &files)))
    }

    /// Workspace and module-tree resolver for Rust. Built once per sync from Cargo manifests and indexed `.rs` export rows.
    fn rust_workspace(&self) -> rusqlite::Result<Rc<RustWorkspace>> {
        if let Some(known) = self.rust.borrow().as_ref() {
            return Ok(known.clone());
        }
        let mut rs_files: HashMap<String, i64> = HashMap::new();
        let rust_like = lang::sql_like("path", lang::Resolver::Rust);
        {
            let mut stmt = self.tx.prepare(&format!("SELECT id, path FROM file WHERE {rust_like}"))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                rs_files.insert(row.get(1)?, row.get(0)?);
            }
        }
        let mut raw_exports: HashMap<String, Vec<(String, Option<String>, Option<String>, Option<String>)>> = HashMap::new();
        if !rs_files.is_empty() {
            let rust_like_f = lang::sql_like("f.path", lang::Resolver::Rust);
            let mut stmt = self.tx.prepare(&format!(
                "SELECT f.path, e.name, e.local, e.from_spec, e.from_name FROM file f JOIN export e ON e.file = f.id WHERE {rust_like_f}"
            ))?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                raw_exports.entry(row.get(0)?).or_default().push((row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?));
            }
        }
        let ws = Rc::new(RustWorkspace::build(self.rust_manifests(), &rs_files, &raw_exports));
        *self.rust.borrow_mut() = Some(ws.clone());
        Ok(ws)
    }

    /// Where the imports of the Rust file `rel` lead: for each, the file its path ends in, and the file and name of the definition (`RustWorkspace::columns`).
    /// A row without a spec is a name looked up through the `use`s of the file.
    fn rust_links(&self, rel: &str, imports: &[Import]) -> rusqlite::Result<Vec<RustLink>> {
        let ws = self.rust_workspace()?;
        let mut uses: Vec<_> = imports.iter().filter(|import| !import.spec.is_empty()).map(|import| (import.spec.clone(), import.name.clone(), import.local.clone())).collect();
        let clash = ws.clashing(rel, &uses);
        uses.retain(|(_, _, local)| !clash.contains(local));
        let link = |import: &Import| {
            if import.spec.is_empty() {
                let (file, name) = ws.columns(ws.resolve_scope(rel, &import.name, &import.local, &uses));
                let beyond = || ws.beyond(rel, &import.local.replace('.', "::"), &uses).filter(|_| import.local.contains([':', '.']));
                return (None, file, if file.is_some() { name } else { beyond().or(name) });
            }
            match ws.resolve_full(rel, &import.spec) {
                Some((file, _)) if clash.contains(&import.local) => (Some(file), None, None),
                Some((file, name)) => (Some(file), name.is_some().then_some(file), name),
                None => {
                    let again = ws.columns(None).1;
                    (None, None, ws.beyond(rel, &import.spec, &uses).or(again).filter(|_| !clash.contains(&import.local)))
                }
            }
        };
        Ok(imports.iter().map(link).collect())
    }

    /// Resolves `from_file` on rewritten Rust files' re-exports once every file's export/mod metadata is written,
    /// then updates `exports_changed` against each file's pre-rewrite exports.
    /// Returns the names whose rows changed, or `None` if a changed row can bring any name (`rust::named`).
    fn resolve_rust_exports(&self, rewritten: &mut [Rewritten]) -> rusqlite::Result<Option<HashSet<String>>> {
        let mut names = Some(HashSet::new());
        let ws = self.rust_workspace()?;
        let mut read_re = self.tx.prepare_cached("SELECT rowid, from_spec FROM export WHERE file = ?1 AND from_spec IS NOT NULL")?;
        let mut upd = self.tx.prepare_cached("UPDATE export SET from_file = ?2 WHERE rowid = ?1")?;
        for file in rewritten.iter_mut() {
            let Some(before) = file.exports_before.take() else { continue };
            let rel = file.path.strip_prefix(self.root).ok().and_then(Path::to_str).unwrap_or_default();
            let pending: Vec<(i64, String)> = read_re.query_map([file.id], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
            for (rowid, spec) in pending {
                if let Some(target) = ws.resolve_spec(rel, &spec) {
                    upd.execute(params![rowid, target])?;
                }
            }
            let after = self.exports_of(file.id)?;
            file.exports_changed = after != before;
            if !file.exports_changed {
                continue;
            }
            // shortcut: every row is compared with every other. Sort both lists first if files with tens of thousands of top-level items show up.
            for row in before.iter().filter(|row| !after.contains(row)).chain(after.iter().filter(|row| !before.contains(row))) {
                let Some(known) = &mut names else { break };
                match &row[0] {
                    rusqlite::types::Value::Text(name) if let Some(name) = crate::rust::named(name) => drop(known.insert(name.to_string())),
                    _ => names = None,
                }
            }
        }
        Ok(names)
    }

    fn exports_of(&self, id: i64) -> rusqlite::Result<Vec<[rusqlite::types::Value; 6]>> {
        self.tx
            .prepare_cached("SELECT name, local, from_spec, from_file, from_other, from_name FROM export WHERE file = ?1 ORDER BY 1, 2, 3, 4, 5, 6")?
            .query_map([id], |row| Ok([row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?]))?
            .collect()
    }

    /// Where this file's imports link the type names `names`. A walk resolves type names written in another file through that file's imports.
    /// Other imports are used only by that file's own calls, so a change in them does not require sorting other files' calls again.
    /// An import that no repository file answers is compared by its spec: Java's overload choice reads a type outside the repository by its qualified name (`java_types.rs`).
    fn links(&self, id: i64, names: &HashSet<String>) -> rusqlite::Result<Links> {
        let mut links: Links =
            self.tx.prepare_cached("SELECT local, def_file, COALESCE(def_name, spec) FROM import WHERE file = ?1")?.query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
        links.retain(|(local, ..)| names.contains(local));
        links.sort_unstable();
        links.dedup();
        Ok(links)
    }

    /// Deletes one file's rows and writes them anew. Imports are written by `put_imports`. Returns whether exported names changed, plus `Rewritten::kept`, `Rewritten::hosts`, and pre-rewrite Rust exports.
    fn rewrite(&self, id: i64, path: &Path, hash: i64, facts: &Facts) -> rusqlite::Result<(bool, Option<(HashSet<String>, Links)>, Vec<i64>, Option<Vec<[rusqlite::types::Value; 6]>>)> {
        let tx = self.tx;
        let is_rust = path.to_str().and_then(lang::of).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Rust));
        let before = self.exports_of(id)?;
        let hosts = hosts(tx, id)?;
        let shape = shape(facts);
        let kept = match tx.prepare_cached("SELECT shape FROM file WHERE id = ?1")?.query_row([id], |row| row.get::<_, i64>(0))? == shape {
            true => {
                // The names a walk resolves through this file's imports are written types and return types.
                // An imported name exported as is is recorded as a re-export (`extract.rs`), so if that name changes, links of importing files are matched again and those files are marked. A test in `extract.rs` checks that it is recorded that way.
                let returns = facts.symbols.iter().filter_map(|symbol| symbol.returns.clone());
                // A path a top-level variable's value was made by (`T.m()`, `.x.m()`) starts at a type or name resolved the same way.
                let paths = facts.typed.iter().filter_map(|typed| led(&typed.of).or_else(|| typed.of.strip_suffix("()")?.split('.').next()).map(str::to_string));
                let mut names: HashSet<String> = facts.typed.iter().map(|typed| typed.of.trim_start_matches('^').to_string()).chain(paths).chain(returns).collect();
                // Java, Rust and Go: every type a definition writes is read through this file's imports too (`java_types.rs`, `rust_types.rs`, `go_types.rs`).
                let written = facts.symbols.iter().filter_map(|symbol| symbol.written.as_deref());
                match path.to_str().and_then(lang::of).map(|lang| lang.resolver) {
                    Some(lang::Resolver::Rust) => {
                        let impls = facts.typed.iter().filter(|typed| typed.name == IMPL).flat_map(|typed| [&*typed.of, &*typed.holder]);
                        names.extend(written.chain(impls).flat_map(crate::rust_read::names).map(str::to_string));
                    }
                    Some(lang::Resolver::Java) => {
                        names.extend(written.flat_map(|list| list.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))).filter(|name| !name.is_empty()).map(str::to_string));
                        // A star import, which has no local name, decides what a name no row links means.
                        if facts.symbols.iter().any(|symbol| symbol.written.is_some()) {
                            names.insert(String::new());
                        }
                    }
                    Some(lang::Resolver::Go) => {
                        for name in written.flat_map(|text| text.split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '.')))) {
                            // `p.X` is also X of a variable p.
                            names.extend(name.split_once('.').into_iter().map(|(first, _)| first).chain([name]).filter(|name| !name.is_empty()).map(str::to_string));
                        }
                    }
                    _ => {}
                }
                let links = self.links(id, &names)?;
                Some((names, links))
            }
            false => None,
        };
        forget(tx, id)?;
        for table in ["symbol", "call", "typed", "typing", "export", "import", "use", "base", "signature"] {
            tx.prepare_cached(&format!("DELETE FROM {table} WHERE file = ?1"))?.execute([id])?;
        }
        tx.prepare_cached("UPDATE file SET hash = ?2, unreadable = ?3, shape = ?4 WHERE id = ?1")?.execute(params![id, hash, facts.unreadable, shape])?;

        let mut ids = Vec::with_capacity(facts.symbols.len());
        let mut insert = tx.prepare_cached(
            "INSERT INTO symbol (file, name, kind, container, binding, line, end_line, returns, passes, arity, params, access, written) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        )?;
        for symbol in &facts.symbols {
            let binding = symbol.binding.map(|binding| match binding {
                Binding::Module => "module",
                Binding::Local => "local",
                Binding::Member => "member",
                Binding::Static => "static",
                Binding::Shared => "shared",
                Binding::Type => "type",
            });
            insert.execute(params![id, symbol.name, symbol.kind, symbol.container, binding, symbol.line, symbol.end_line, symbol.returns, symbol.passes, symbol.arity, symbol.params, symbol.access, symbol.written])?;
            ids.push(tx.last_insert_rowid());
        }
        let mut insert = tx.prepare_cached(
            "INSERT INTO call (file, line, name, lexical, caller, target, receiver, via, field, value, arg, arity, free, outer, expr) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        )?;
        let mut calls = Vec::with_capacity(facts.calls.len());
        for call in &facts.calls {
            let (caller, target) = (call.caller.map(|i| ids[i]), call.target.map(|i| ids[i]));
            insert.execute(params![id, call.line, call.name, call.lexical, caller, target, call.receiver, call.via, call.field, None::<i64>, call.arg, call.arity, call.free.then_some(1), call.outer, call.expr])?;
            calls.push(tx.last_insert_rowid());
        }
        // A call that produces a value may come after the call that uses it, so it is recorded after every id is assigned.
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
        let mut insert = tx.prepare_cached("INSERT INTO typing (file, name, text) VALUES (?1, ?2, ?3)")?;
        for (name, text) in &facts.typing {
            insert.execute(params![id, name, text])?;
        }
        let mut insert = tx.prepare_cached(
            "INSERT INTO export (file, name, local, from_spec, from_file, from_other, from_name, late) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        )?;
        for export in &facts.exports {
            let (spec, there) = export.from.as_ref().map_or((None, None), |(spec, there)| (Some(spec), Some(there)));
            let target = match spec {
                Some(spec) if !is_rust => self.resolve(path, spec)?,
                _ => ImportTarget::Unresolved,
            };
            let (from_file, from_other) = target.columns();
            let late = export.from.as_ref().and_then(|from| facts.late.get(from));
            insert.execute(params![id, export.name, export.local, spec, from_file, from_other, there, late])?;
        }
        let mut insert = tx.prepare_cached("INSERT INTO use (file, name, def, at) VALUES (?1, ?2, ?3, ?4)")?;
        let there = |target: Option<usize>| target.map_or(0, |i| ids[i]);
        for found in &facts.uses {
            insert.execute(params![id, found.name, there(found.target), crate::uses::pack(&found.at)])?;
        }
        let mut insert = tx.prepare_cached("INSERT OR IGNORE INTO base (file, name, def, sub, by, line, last, kind) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
        for base in &facts.bases {
            insert.execute(params![id, base.name, there(base.target), there(base.sub), base.by, base.lines.0, base.lines.1, base.kind as u8])?;
        }
        let mut insert = tx.prepare_cached("INSERT INTO signature (file, holder, name, symbol, text) VALUES (?1, ?2, ?3, ?4, ?5)")?;
        for (symbol, text) in &facts.signatures {
            let of = &facts.symbols[*symbol];
            let (holder, name) = of.container.as_ref().map_or((&of.name, ""), |holder| (holder, &of.name));
            insert.execute(params![id, holder, name, ids[*symbol], text])?;
        }
        if is_rust {
            return Ok((false, kept, hosts, Some(before)));
        }
        let after = self.exports_of(id)?;
        // Exported names are read in name order, so a package row (empty name) comes first. A change or removal of just the package row is included here too.
        let packaged = |rows: &[[rusqlite::types::Value; 6]]| rows.first().is_some_and(|row| row[0] == rusqlite::types::Value::Text(String::new()));
        if before != after && (packaged(&before) || packaged(&after)) {
            self.rescope.borrow_mut().extend(path.strip_prefix(self.root).ok().and_then(Path::to_str).map(|rel| parent(rel).to_string()));
        }
        Ok((before != after, kept, hosts, None))
    }

    /// Where `name` exported by `file` is actually defined. Follows re-exports. `seen` prevents cycles.
    /// If several places re-export the same name, the file with the earlier path wins. Picking by file id would make the answer depend on the order files were added.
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
            // A name re-exported from a non-indexed file or from outside the repository. Where it is defined is unknown.
            Some((None, Some(_))) => return Ok(None),
            Some((Some(from), Some(there))) if there == "*" => return Ok(Some((from, there))),
            // A Python package file imported its own submodule (from . import mod). It is looked up as a submodule below.
            Some((Some(from), Some(there))) if from == file && there == name => {}
            Some((Some(from), Some(there))) => return self.lookup(from, &there, seen),
            None => {}
        }
        // A re-export pointing to a deleted file remains until links are matched again (between 2 and 5 of `sync`). A missing file exports nothing.
        let Some(path) = self.tx.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([file], |row| row.get::<_, String>(0)).optional()? else {
            return Ok(None);
        };
        let Some(lang) = lang::of(&path) else { return Ok(None) };
        // export * from does not pass on default. Python's from m import * does not pass on names starting with an underscore.
        // ponytail: __all__ is not read. Underscore names passed on by listing them there are not linked, and names left out there are linked.
        if lang.hidden.hides(name) {
            return package_member(self.tx, lang, &path, name);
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
        package_member(self.tx, lang, &path, name)
    }

    /// Where one imported name is defined. When only a file is loaded without names, or imported whole, it is that file.
    /// `other` is the path when the import string points to a non-indexed path. If it is a Python namespace package (a folder), the imported name is a submodule of that folder.
    fn define(&self, memo: &mut Memo, target: Option<i64>, other: Option<&str>, name: &str) -> rusqlite::Result<Option<(i64, String)>> {
        let Some(target) = target else {
            return match other {
                Some(folder) if !name.is_empty() && name != "*" => submodule(self.tx, folder, name),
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

    /// Where name `name` of an import row with an empty path is defined. `local` is the name written in that row, used inside file `path` (id `file`).
    /// A package is the files in one folder whose package rows have the same name. If only one file exports that name, it is that file's definition.
    /// If several files export it, it is not linked. Those are files split by build constraints defining the same name, and which file the build uses is not read. Picking one would be a wrong link.
    /// - A row with just a name (`local` is `name`) is looked up in that file's package. If the package does not have it, look in folders brought in by dot imports, and if exactly one folder has it, that is the definition.
    /// - A `p.X` row is looked up in the folders imported as p: folders of imports named p, and folders imported without a name whose `package` clause name is p.
    ///   Looked up only if there is exactly one such folder. If p names an import that could not be resolved, p is a package outside the repository.
    /// - In other folders, only names starting with an uppercase letter are looked up (`imported`).
    /// A file without a package row (another language's `import x from ""`) has no package, so None. The same answer `define` gave for such rows.
    /// Without a file, the name is the import path of the package outside the repository that p is (`beyond`).
    fn scope(&self, path: &str, file: i64, name: &str, local: &str) -> rusqlite::Result<(Option<i64>, Option<String>)> {
        if let Some(lang::Resolver::Java) = lang::of(path).map(|lang| &lang.resolver) {
            return Ok(self.java_scope(path, file, name)?.unzip());
        }
        let folder = parent(path);
        let package = self.package(folder)?;
        let Some(clause) = package.clauses.get(&file) else { return Ok((None, None)) };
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
                    (None | Some(None), None) if !self.names(folder, clause)?.contains_key(through) => return Ok((None, self.beyond(path, file, through)?)),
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
        Ok(defined.map(|defined| (defined, name.to_string())).unzip())
    }

    /// The import path of the package that `name` stands for in a Go file, if it is outside the repository. The caller knows of no package of the repository called so there.
    /// An import without a name says only in its path what its package may be called, by one word or several: `gopkg.in/yaml.v3` is yaml, `github.com/mattn/go-isatty/v2` isatty.
    /// A name no import may stand for is one of a declaration that could not be read.
    fn beyond(&self, path: &str, file: i64, name: &str) -> rusqlite::Result<Option<String>> {
        let mut rows = self.tx.prepare_cached("SELECT spec, local FROM import WHERE file = ?1 AND name = '*' AND spec <> '' AND other IS NULL AND local IN (?2, '') ORDER BY local = '', rowid")?;
        let specs: Vec<(String, bool)> = rows.query_map(params![file, name], |row| Ok((row.get(0)?, row.get::<_, String>(1)? == name)))?.collect::<Result<_, _>>()?;
        let called = |part: &str| {
            let words: Vec<&str> = part.split(['-', '.', '_']).collect();
            (0..words.len()).any(|from| (from + 1..=words.len()).any(|to| words[from..to].concat() == name))
        };
        let may = |spec: &str| spec.rsplit('/').take(2).enumerate().any(|(nth, part)| called(part) && (nth == 0 || spec.rsplit('/').next().is_some_and(crate::extract::is_version)));
        Ok(specs.into_iter().find(|(spec, named)| (*named || may(spec)) && self.go_modules.beyond(path, spec)).map(|(spec, _)| spec))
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

    /// Folders that a file's whole-package import rows with in-file name `local` point to. None for rows not resolved.
    /// Read on every lookup instead of cached. Even within one refresh, `resolve_again` changes the folders they point to.
    /// When a file is rewritten, those rows are in place first too. What was read puts whole-package rows before empty-path rows, and `put_imports` writes them in that order.
    fn whole(&self, file: i64, local: &str) -> rusqlite::Result<Vec<Option<String>>> {
        self.tx.prepare_cached("SELECT other FROM import WHERE file = ?1 AND local = ?2 AND name = '*'")?.query_map(params![file, local], |row| row.get(0))?.collect()
    }

    /// The file defining name `name` that a file importing folder `folder` sees. None if the folder does not have the name, Some(None) if several files define it.
    /// From other packages only names starting with an uppercase letter are visible. A bare call of a lowercase name missing from its own package is a predeclared name (len, min) or a name in an unread file.
    /// Even if a folder brought in by a dot import defines the same name, that is not the definition.
    fn imported(&self, folder: &str, name: &str) -> rusqlite::Result<Option<Option<i64>>> {
        let package = self.package(folder)?;
        let Some(clause) = package.importable.as_ref().filter(|_| name.starts_with(char::is_uppercase)) else { return Ok(None) };
        Ok(self.names(folder, clause)?.get(name).copied())
    }

    /// Reads the package rows of the files directly in a folder.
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

    /// Names exported by the files in folder `folder` whose package row name is `clause`.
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
            "INSERT INTO import (file, spec, name, local, target, other, def_file, def_name, late) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        let rel = file.path.strip_prefix(self.root).ok().and_then(Path::to_str).unwrap_or_default();
        if lang::of(rel).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Rust)) {
            for (import, (target, def_file, def_name)) in file.imports.iter().zip(self.rust_links(rel, &file.imports)?) {
                insert.execute(params![file.id, import.spec, import.name, import.local, target, None::<&str>, def_file, def_name, None::<u8>])?;
            }
            return Ok(());
        }
        let mut resolved: HashMap<&str, ImportTarget> = HashMap::new();
        for import in &file.imports {
            if !resolved.contains_key(import.spec.as_str()) {
                resolved.insert(&import.spec, self.resolve(&file.path, &import.spec)?);
            }
            let (target, other) = resolved[import.spec.as_str()].columns();
            let (def_file, def_name) = match import.spec.is_empty() {
                true => self.scope(rel, file.id, &import.name, &import.local)?,
                false if target.is_none() && other.is_none() && is_python(rel) => (None, self.python_outside(&import.spec)?),
                false => self.define(memo, target, other, &import.name)?.map_or_else(|| self.member(target, &import.spec, &import.name), |found| Ok(Some(found)))?.unzip(),
            };
            let late = file.late.get(&(import.spec.clone(), import.name.clone()));
            insert.execute(params![file.id, import.spec, import.name, import.local, target, other, def_file, def_name, late])?;
        }
        Ok(())
    }

    /// The import row `local` of `file` points to a different definition.
    fn touch(&self, file: i64, local: &str, spec: &str) -> rusqlite::Result<()> {
        let mut touched = self.touched.borrow_mut();
        let touched = match touched.entry(file) {
            Entry::Occupied(known) => known.into_mut(),
            Entry::Vacant(new) => {
                let path: String = self.tx.prepare_cached("SELECT path FROM file WHERE id = ?1")?.query_row([file], |row| row.get(0))?;
                new.insert(match lang::of(&path).map(|lang| lang.resolver) {
                    Some(lang::Resolver::Oxc) => Touched::TypeScript(HashSet::new()),
                    Some(lang::Resolver::Python) => Touched::Python(BTreeSet::new()),
                    _ => Touched::Any,
                })
            }
        };
        match touched {
            Touched::Any => {}
            Touched::TypeScript(names) => drop(names.insert(local_name(local, spec).to_string())),
            Touched::Python(names) => match python_refresh::bound(local) {
                (python_refresh::STAR, _) => *touched = Touched::Any,
                (name, owner) => drop(names.insert((name.to_string(), owner.to_string()))),
            },
        }
        Ok(())
    }

    /// The module an absolute import of a Python file names, if it is outside the repository: no file or folder of Python files here has its first name.
    fn python_outside(&self, spec: &str) -> rusqlite::Result<Option<String>> {
        if self.python_modules.get().is_none() {
            let paths = self.tx.prepare(&format!("SELECT path FROM file WHERE {}", lang::sql_like("path", lang::Resolver::Python)))?.query_map([], |row| row.get(0))?.collect::<Result<Vec<String>, _>>()?;
            let names = paths.iter().flat_map(|path| path.split('/')).map(|part| part.split('.').next().unwrap_or(part));
            drop(self.python_modules.set(names.map(str::to_string).collect()));
        }
        let first = spec.split('.').next().unwrap_or_default();
        Ok((!first.is_empty() && !self.python_modules.get().is_some_and(|names| names.contains(first))).then(|| spec.to_string()))
    }

    /// Says again of the imports of Python files that lead nowhere whether they are of a module outside the repository, once files came or went. Returns the number of changed rows.
    fn mark_outside(&self) -> rusqlite::Result<usize> {
        let rows: Vec<(i64, i64, String, String, Option<String>)> = self
            .tx
            .prepare(&format!(
                "SELECT i.rowid, i.file, i.spec, i.local, i.def_name FROM import i CROSS JOIN file f ON f.id = i.file WHERE i.target IS NULL AND i.other IS NULL AND i.def_file IS NULL AND i.spec <> '' AND {}",
                lang::sql_like("f.path", lang::Resolver::Python)
            ))?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?
            .collect::<Result<_, _>>()?;
        let mut updated = 0;
        for (rowid, file, spec, local, before) in rows {
            let now = self.python_outside(&spec)?;
            if now != before {
                self.tx.prepare_cached("UPDATE import SET def_name = ?2 WHERE rowid = ?1")?.execute(params![rowid, now])?;
                self.touch(file, &local, &spec)?;
                updated += 1;
            }
        }
        Ok(updated)
    }

    /// Resolves the import strings of every language but Rust again, or of Java alone. Returns the number of changed rows.
    // ponytail: resolved one at a time in order. If slow on large repositories, split resolving across threads.
    fn resolve_again(&self, all: bool) -> rusqlite::Result<usize> {
        let files = match all {
            true => format!("NOT {}", lang::sql_like("path", lang::Resolver::Rust)),
            false => lang::sql_like("path", lang::Resolver::Java),
        };
        let paths: HashMap<i64, String> =
            self.tx.prepare("SELECT id, path FROM file")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        let mut updated = 0;
        for (is_import, select, update) in [
            (true, "SELECT rowid, file, spec, target, other, local FROM import WHERE", "UPDATE import SET target = ?2, other = ?3 WHERE rowid = ?1"),
            (
                false,
                "SELECT rowid, file, from_spec, from_file, from_other, '' FROM export WHERE from_spec IS NOT NULL AND",
                "UPDATE export SET from_file = ?2, from_other = ?3 WHERE rowid = ?1",
            ),
        ] {
            // No writes while reading. Changed rows are collected and written after reading ends.
            let mut changes: Vec<(i64, i64, Option<i64>, Option<String>, String, String)> = Vec::new();
            let mut statement = self.tx.prepare(&format!("{select} file IN (SELECT id FROM file WHERE {files}) ORDER BY file"))?;
            let mut rows = statement.query([])?;
            // The same string in the same file is resolved once. Rows arrive in file order.
            let mut file = 0;
            let mut solved: HashMap<String, ImportTarget> = HashMap::new();
            while let Some(row) = rows.next()? {
                let (rowid, from, spec): (i64, i64, String) = (row.get(0)?, row.get(1)?, row.get(2)?);
                let before: (Option<i64>, Option<String>) = (row.get(3)?, row.get(4)?);
                if from != file {
                    file = from;
                    solved.clear();
                }
                if !solved.contains_key(&spec) {
                    let now = self.resolve(&self.root.join(&paths[&from]), &spec)?;
                    solved.insert(spec.clone(), now);
                }
                let (target, other) = solved[&spec].columns();
                if (target, other) != (before.0, before.1.as_deref()) {
                    changes.push((rowid, from, target, other.map(str::to_string), row.get::<_, String>(5)?, spec));
                }
            }
            let mut update = self.tx.prepare(update)?;
            for (rowid, from, target, other, local, spec) in &changes {
                update.execute(params![rowid, target, other])?;
                if is_import {
                    self.touch(*from, local, spec)?;
                }
            }
            updated += changes.len();
        }
        Ok(updated)
    }

    /// Looks up the definitions of every name imported in a language other than Rust again. Returns the number of changed rows.
    fn relink_all(&self, memo: &mut Memo) -> rusqlite::Result<usize> {
        let select = format!(
            "SELECT i.rowid, i.target, i.name, i.def_file, i.def_name, i.file, i.other, CASE i.spec WHEN '' THEN f.path END, i.local FROM import i JOIN file f ON f.id = i.file WHERE NOT {}",
            lang::sql_like("f.path", lang::Resolver::Rust)
        );
        self.relink(memo, &select, [])
    }

    /// Links again the empty-path import rows of files directly in folder `folder` and of files importing that folder as a whole. Called when that folder's package rows or exported names change.
    /// Top-level names of a package are visible by bare name within the same package in the same folder, and from files importing that folder through the package name or a dot import. Other rows do not change.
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

    /// Links the imports and re-exports of the Rust files that were not rewritten again. Those of `rewritten` have just been linked by the same workspace. Returns the number of changed rows.
    /// With `names`, only what can lead through a name of them (`RustWorkspace::reached`): imports by whole files, since a path may start at a name another import of the file binds.
    fn relink_rust(&self, rewritten: &[Rewritten], names: Option<HashSet<String>>) -> rusqlite::Result<usize> {
        let rust = lang::sql_like("path", lang::Resolver::Rust);
        let mut files: BTreeMap<i64, String> =
            self.tx.prepare(&format!("SELECT id, path FROM file WHERE {rust}"))?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        rewritten.iter().for_each(|file| drop(files.remove(&file.id)));
        if files.is_empty() {
            return Ok(0);
        }
        let ws = self.rust_workspace()?;
        let names = names.and_then(|names| ws.reached(names));
        let led = |path: &str| names.as_ref().is_none_or(|names| crate::rust::mentions(path, names));
        // The files are picked first: reading the rows twice costs less than copying the text of all of them.
        let mut reached: HashSet<i64> = HashSet::new();
        let mut statement = self.tx.prepare("SELECT file, spec, name, local FROM import")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            if led(row.get_ref(1)?.as_str()?) || led(row.get_ref(2)?.as_str()?) || led(row.get_ref(3)?.as_str()?) {
                reached.insert(row.get(0)?);
            }
        }
        // Rows are read in one pass and put together per file: a lookup per file would seek every row by itself.
        let mut imports: HashMap<i64, (Vec<Import>, Vec<(i64, RustLink)>)> = HashMap::new();
        let mut statement = self.tx.prepare("SELECT file, spec, name, local, rowid, target, def_file, def_name FROM import ORDER BY rowid")?;
        let mut rows = statement.query([])?;
        while let Some(row) = rows.next()? {
            let file = row.get(0)?;
            if reached.contains(&file) && files.contains_key(&file) {
                let (written, before) = imports.entry(file).or_default();
                written.push(Import { spec: row.get(1)?, name: row.get(2)?, local: row.get(3)? });
                before.push((row.get(4)?, (row.get(5)?, row.get(6)?, row.get(7)?)));
            }
        }
        let mut update = self.tx.prepare_cached("UPDATE import SET target = ?2, def_file = ?3, def_name = ?4 WHERE rowid = ?1")?;
        let mut holds = self.tx.prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND container = ?2 AND binding IN ('member', 'shared', 'static'))
                 OR EXISTS (SELECT 1 FROM typed WHERE file = ?1 AND holder = ?2 AND name = '')",
        )?;
        let mut updated = 0;
        for (file, path) in &files {
            let Some((written, before)) = imports.get(file) else { continue };
            for ((import, (rowid, before)), now) in written.iter().zip(before).zip(self.rust_links(path, written)?) {
                if now == *before {
                    continue;
                }
                update.execute(params![rowid, now.0, now.1, now.2])?;
                updated += 1;
                self.touched.borrow_mut().insert(*file, Touched::Any);
                // If the row was finding a method's holder, also widen from the file that defined that type. Calls through that file read this file's methods (`hosts`).
                if let Some(host) = before.1.filter(|_| (before.1, &before.2) != (now.1, &now.2)) {
                    if holds.query_row(params![file, import.local], |row| row.get(0))? {
                        self.touched.borrow_mut().insert(host, Touched::Any);
                    }
                }
            }
        }
        let again: Vec<(i64, i64, String, Option<i64>)> = self
            .tx
            .prepare("SELECT rowid, file, from_spec, from_file FROM export WHERE from_spec IS NOT NULL")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
            .collect::<Result<_, _>>()?;
        let mut update = self.tx.prepare_cached("UPDATE export SET from_file = ?2 WHERE rowid = ?1")?;
        for (rowid, file, spec, before) in again {
            let Some(path) = files.get(&file).filter(|_| led(&spec)) else { continue };
            let now = ws.resolve_spec(path, &spec);
            if now != before {
                update.execute(params![rowid, now])?;
                updated += 1;
            }
        }
        Ok(updated)
    }

    /// When the exports of file `id` changed, matches again the links of files importing that file and of files importing files that re-export it.
    fn relink_through(&self, memo: &mut Memo, id: i64) -> rusqlite::Result<usize> {
        self.relink(
            memo,
            "WITH RECURSIVE through(id) AS (VALUES(?1) UNION SELECT e.file FROM export e JOIN through ON e.from_file = through.id)
             SELECT i.rowid, i.target, i.name, i.def_file, i.def_name, i.file, i.other, NULL, i.local FROM import i JOIN through ON i.target = through.id",
            [id],
        )
    }

    fn relink<P: rusqlite::Params>(&self, memo: &mut Memo, select: &str, params: P) -> rusqlite::Result<usize> {
        // The second-to-last column is the path of the file that wrote an empty-path row. Such rows are looked up in that file's package and the packages it imports (`scope`); the rest in the file they point to.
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
            let now = match &scoped {
                Some(path) => self.scope(path, file, &name, &local)?,
                None => match self.define(memo, target, other.as_deref(), &name)? {
                    Some(found) => Some(found),
                    None if target.is_some() => self.member(target, &spec.query_row([rowid], |row| row.get::<_, String>(0))?, &name)?,
                    // `mark_outside` looks after what such a row says.
                    None if other.is_none() && def_file.is_none() => continue,
                    None => None,
                }
                .unzip(),
            };
            if now != (def_file, def_name) {
                update.execute(params![rowid, now.0, now.1])?;
                self.touch(file, &local, &spec.query_row([rowid], |row| row.get::<_, String>(0))?)?;
                // If the row was finding a method's holder, also widen from the file that defined that type. Calls through that file read this file's methods (`hosts`).
                if let Some(host) = def_file {
                    if scoped.is_some() && holds.query_row(params![file, local], |row| row.get(0))? {
                        self.touched.borrow_mut().insert(host, Touched::Any);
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
    fn files_read_on_several_threads_keep_their_order() {
        let names: Vec<String> = (0..300).map(|at| at.to_string()).collect();
        let files: Vec<&String> = names.iter().collect();
        assert_eq!(read_all(&mut Vec::new(), &files, &|_, name| name.clone()), names);
        assert_eq!(read_all(&mut Vec::new(), &files[..3], &|_, name| name.clone()), names[..3]);
    }

    #[test]
    fn late_connection_reads_tables_made_earlier_and_does_not_wait_for_first_refresh() {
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
            // The later connection still reads an empty schema. The earlier connection holds the write during its first refresh after committing the schema.
            let before = receive.recv_timeout(Duration::from_millis(60));
            schema.commit().unwrap();
            let syncing = first.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
            let opened = receive.recv_timeout(Duration::from_secs(3));
            drop(syncing);
            opener.join().unwrap();
            assert!(matches!(before, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            assert_eq!(opened.expect("must open before the first refresh ends").unwrap(), "1.0");
        });
        drop(first);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn worktree_to_copy_from_is_picked_same_commit_first_then_in_git_order() {
        let listed = "worktree /r/main\nHEAD aaa\nbranch refs/heads/main\n\nworktree /r/bare\nbare\n\nworktree /r/b\nHEAD bbb\ndetached\n\n\
                      worktree /r/ours\nHEAD bbb\nbranch refs/heads/x\n\nworktree /r/c\nHEAD bbb\nlocked\n\n";
        let found = worktrees(listed);
        assert_eq!(found.len(), 4, "repository-only entries are left out: {found:?}");
        assert_eq!(donors(Path::new("/r/ours"), found.clone()).unwrap(), ["/r/b", "/r/c", "/r/main"].map(PathBuf::from));
        assert!(donors(Path::new("/r/ours/src"), found).is_none(), "nothing is copied unless the root is the worktree's top folder");
    }

    #[test]
    fn java_imports_resolve_to_declaring_file_or_package_by_package_clause_and_top_level_types() {
        // Three source roots (a/src, a/test, b/src), one file whose folder does not match its package clause, and one file in the unnamed package.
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
            ("a/test/p/CTest.java", "p.C", Type(1), "a type in another source root is that file when the name is unique"),
            ("a/src/p/C.java", "p.q.E", Type(2), "second top-level type declared in one file"),
            ("a/src/p/C.java", "p.C.Inner", Type(1), "an inner type is in the top-level type's file"),
            ("a/src/p/C.java", "p.C.Inner.Deeper", Type(1), "an inner type of an inner type too"),
            ("a/src/p/C.java", "p.C.Shadow", Type(1), "the first match from the front is the type, not Shadow of package p.C (JLS 6.5.4)"),
            ("a/src/p/C.java", "static p.C.m", Type(1), "a static import's type is the name minus its last segment"),
            ("a/src/p/C.java", "static p.C.*", Type(1), "in a static import, the name before * is a type"),
            ("a/src/p/C.java", "static p.C.Inner.m", Type(1), "static member of an inner type"),
            ("a/src/p/C.java", "p.C.*", Type(1), "if the name before * resolves as a type, its inner types are imported"),
            ("a/src/p/C.java", "p.*", Package("p".to_string()), "if the name before * is a package in the repository, it is that name; it spans three roots"),
            ("a/src/p/C.java", "p.q.*", Package("p.q".to_string()), "subpackage"),
            ("a/src/p/C.java", "static p.*", Unresolved, "in a static import, the name before * must be a type"),
            ("a/src/p/C.java", "static p.q.D", Unresolved, "a static import's last segment is a member, not type D of package p.q"),
            ("a/src/p/C.java", "p.Missing", Unresolved, "the package exists but the type does not; it may be outside the repository (a jar of the same package)"),
            ("a/src/p/C.java", "java.util.List", Unresolved, "outside the repository"),
            ("a/src/p/C.java", "java.util.*", Unresolved, "package not in the repository"),
            ("a/src/p/C.java", "p", Unresolved, "a package is not a type"),
            ("a/src/p/C.java", "Top", Unresolved, "types of the unnamed package cannot be imported"),
            ("a/src/p/C.java", "x.y.Odd", Unresolved, "types of a file whose folder does not match its package clause are not found"),
            ("a/src/p/C.java", "x.y.*", Unresolved, "a package holding only that file does not exist either"),
            ("b/src/r/Two.java", "p.Twin", Type(4), "if several roots declare the same type, the one in the importing file's root"),
            ("a/src/p/C.java", "p.Twin", Type(5), "the one in the same root"),
            ("a/test/p/CTest.java", "static p.Twin.m", Type(6), "a static import too takes the one in the same root"),
            ("a/src/p/q/D.java", "p.Twin", Type(5), "another folder in the same root"),
            ("fixtures/Odd.java", "p.Twin", Unresolved, "a file without a root does not pick among several"),
            ("b/src/r/Two.java", "r.Two", Unresolved, "two in the same root: none is picked"),
            ("a/src/p/C.java", "r.Two", Unresolved, "two only in other roots: none is picked"),
            ("Top.java", "p.C", Type(1), "files of the unnamed package resolve imports too"),
        ] {
            assert_eq!(table.resolve(from, spec), want, "{spec:?} in {from}: {rule}");
        }
    }

    #[test]
    fn go_import_path_resolves_to_folder_of_longest_matching_importable_module() {
        // Module m in the repository folder, and a workspace. deep is a module whose path differs from its folder (m/w), near is m/a, twin is a module with the same path (m).
        // inner is an inner module listed nowhere, and app is a module outside the workspace that only swaps in replacements.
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
            ("x.go", "m/p", Some("p"), "the rest after the module path is the folder under the module folder; the own module wins over a module with the same path (twin)"),
            ("x.go", "m/w/p", Some("deep/p"), "the module with the longest path is picked; resolved by m it would be w/p"),
            ("x.go", "m/ab", Some("ab"), "the prefix must end at /; m/ab is not under m/a"),
            ("twin/p/f.go", "m/p", Some("twin/p"), "of two modules with the same path, the own module wins, even if listed later in go.work"),
            ("x.go", "m/empty", None, "a folder that does not directly hold indexed Go files is not a package"),
            ("x.go", "m/only", None, "files only in subfolders do not make a package"),
            ("x.go", "m/inner/p", None, "an inner module's folder is another module"),
            ("inner/y.go", "m/inner/p", Some("inner/p"), "that folder resolves from files of its own module"),
            ("x.go", "r", Some("swapped"), "relative-path replace on one line"),
            ("app/main.go", "r/p", Some("swapped/p"), "relative-path replace in parentheses with a version"),
            ("app/main.go", "gone", None, "replace pointing outside the repository"),
            ("app/main.go", "far", None, "replace swapping in another module path"),
            ("inner/y.go", "r/p", None, "replace applies only to the module that writes it"),
            ("deep/z.go", "m", Some(""), "modules listed in go.work use import each other; the repository folder's package is the empty string"),
            ("app/main.go", "m/w/p", None, "a module not listed in go.work does not use that workspace"),
            ("deep/z.go", "s", Some("side"), "replace in go.work"),
            ("app/main.go", "s", None, "replace in go.work also applies only to that workspace's modules"),
            ("x.go", "fmt", None, "standard library"),
            ("x.go", "net/http", None, "standard library"),
            ("x.go", "example.com/other/p", None, "module outside the repository"),
            ("x.go", "", None, "empty path"),
        ] {
            assert_eq!(map.folder(from, spec).as_deref(), want, "{spec:?} in {from}: {rule}");
        }
        let bare = GoModules::of(lang::of("x.go").unwrap(), &code, &files[2..]);
        assert_eq!(bare.folder("x.go", "m/p"), None, "imports of files in no module are not resolved");
        assert_eq!(bare.folder("deep/z.go", "m/w/p").as_deref(), Some("deep/p"), "without a workspace, the own module's folders still resolve");
    }
}
