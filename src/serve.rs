//! The MCP server. Talks to the agent over stdio and keeps the graph in step with file changes in the background.
//!
//! One server is bound to one worktree. If the folder to bind to is unknown, a query is answered with `no_project`. A query can name another worktree itself (`others.rs`).
use std::{
    collections::BTreeSet,
    fs,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use ignore::IncrementalIgnore;
use notify::{
    EventKind, RecursiveMode, Watcher,
    event::{CreateKind, RemoveKind},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, JsonObject, ListToolsResult, MetaObject,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::{
    change::{Change, What, change},
    index::{Error, Index, SETTLE, SHARE, Scan, ignore_matcher, is_open, reader},
    lang,
    others::Others,
    query::{self, DEFAULT_LIMIT, MIN_REPLY_LINES, Pending, Request, Show, WHOLE},
};

/// When change notifications stay quiet this long, apply what has been collected.
const QUIET: Duration = Duration::from_millis(30);
/// Even if notifications keep coming, apply after this long.
const LONGEST_WAIT: Duration = Duration::from_millis(500);
/// After applying edits, notifications must stay quiet this long before deferred call settling starts. Edits that arrive while a settling batch runs are applied after that batch ends.
const REST: Duration = Duration::from_millis(100);
/// Base and maximum wait before retrying a failed deferred settle batch, and the retry limit before yielding until the next edit or rescan.
const SETTLE_RETRY_BASE: Duration = Duration::from_millis(200);
const SETTLE_RETRY_MAX: Duration = Duration::from_secs(10);
const SETTLE_MAX_FAILURES: u32 = 8;

fn settle_backoff(failures: u32) -> Duration {
    let shift = failures.saturating_sub(1).min(10);
    SETTLE_RETRY_BASE.saturating_mul(1u32 << shift).min(SETTLE_RETRY_MAX)
}

/// Applies one deferred settle attempt and updates `(settled, rested, failures)`.
fn apply_settle_result(result: Result<bool, impl std::fmt::Display>, settled: &mut bool, rested: &mut bool, failures: &mut u32) {
    *rested = true;
    match result {
        Ok(done) => {
            *failures = 0;
            *settled = done;
        }
        Err(error) => {
            *failures += 1;
            eprintln!("{}: settle failed (attempt {}): {error}", env!("CARGO_PKG_NAME"), *failures);
            if *failures >= SETTLE_MAX_FAILURES {
                *settled = true;
            }
        }
    }
}

const TOOL: &str = "find_symbol";
const CHANGE: &str = "change_signature";
/// How long a change waits for the index to have the last edits.
const CAUGHT_UP: Duration = Duration::from_secs(20);

/// Arguments the tool that changes parameters takes.
pub fn change_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "Function or method. `Class.method` picks one." },
            "file": { "type": "string", "description": "Where it is defined: path from the worktree root, or `path:line`." },
            "parameter": { "type": "string", "description": "To add one: as the definition would write it, `origin: string`, `String origin`, `origin string`." },
            "argument": { "type": "string", "description": "What every call passes for it, as code: `'audit'`. Unset: calls stay as they are." },
            "position": { "type": "integer", "minimum": 0, "description": "Which parameter, 0 is the first (`self` does not count). Unset: the last." },
            "remove": { "type": "boolean", "description": "True: take the parameter at `position` out, with what calls pass for it." },
            "root": { "type": "string", "description": "Another worktree, if you work there: absolute path." },
        },
        "required": ["name"],
    })
}

/// Reads the arguments into a change.
pub fn asked_change(arguments: &JsonObject) -> Result<Change, String> {
    let text = |key: &str| match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.trim().to_string()).filter(|text| !text.is_empty())),
        Some(_) => Err(format!("`{key}` must be a string")),
    };
    let position = match arguments.get("position") {
        None | Some(Value::Null) => None,
        Some(at) => Some(at.as_u64().ok_or("`position` must be 0 or more")? as usize),
    };
    let what = match (arguments.get("remove").and_then(Value::as_bool).unwrap_or(false), text("parameter")?, text("argument")?) {
        (true, None, None) => What::Remove,
        (false, Some(parameter), argument) => What::Add { parameter, argument },
        _ => return Err("give `parameter` with `argument` to add one, or `remove: true` with `position`".to_string()),
    };
    Ok(Change { name: text("name")?.ok_or("`name` is required")?, file: text("file")?, position, what })
}

/// Arguments the query tool takes. `fixed` is the page size fixed when the server started.
pub fn tool_schema(fixed: Option<usize>) -> Value {
    let limit = match fixed {
        Some(lines) => format!("Ignored. This server uses a fixed limit of {lines} lines. Below {MIN_REPLY_LINES}, headers and cursors come on top."),
        None => format!("Most lines, up to 1000. Unset: {DEFAULT_LIMIT}, or up to {WHOLE} if that holds all."),
    };
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "Function, method, class, type, constant, field, library or file. `Class.method` picks one. `A, B`: several at once. `A -> B`: how A reaches B through calls. Or words of it: `date parse`." },
            "file": { "type": "string", "description": "Path from the worktree root. With `name`: where it is defined (`path:line` for one of several there). Alone: what is defined in that file or folder (`.` for the top)." },
            "show": { "type": "string", "enum": Show::ALL.map(|(name, _)| name), "description": "`callers` (default): everything to edit. `calls`: what it calls. `indirect_callers`: callers of callers. `type_hierarchy`: what a type extends or implements, and what does so to it. `tests`: test files that reach it. `uses`: types, reads, writes, imports. `cycles`: import cycles." },
            "diff": { "type": "string", "description": "Instead of `name`: a commit or branch. What differs from it on disk, with callers; with `show`, what that reaches or which tests to run." },
            "root": { "type": "string", "description": "Another worktree or indexed repository, if you work there: absolute path." },
            "limit": { "type": "integer", "minimum": 1, "description": limit },
            "cursor": { "type": "string", "description": "Continues the previous answer." },
            "source": { "type": "boolean", "description": "False: no source of definitions." },
            "snippets": { "type": "boolean", "description": "False: no code of call sites." },
        },
    })
}

/// Reads the arguments into a query. Received values are not trusted; their types are checked. If `fixed` is set, the request's `limit` is ignored and that value is used.
pub fn request(arguments: &JsonObject, fixed: Option<usize>) -> Result<Request, String> {
    // An empty string reads as not given. Some agents fill unused arguments with empty values.
    let text = |key: &str| match arguments.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone()).filter(|text| !text.is_empty())),
        Some(_) => Err(format!("`{key}` must be a string")),
    };
    let flag = |key: &str| match arguments.get(key) {
        None | Some(Value::Null) => Ok(true),
        Some(Value::Bool(on)) => Ok(*on),
        Some(_) => Err(format!("`{key}` must be a boolean")),
    };
    let limit = match (fixed, arguments.get("limit")) {
        (Some(lines), _) => lines,
        (None, None | Some(Value::Null)) => DEFAULT_LIMIT,
        (None, Some(value)) => value.as_u64().filter(|&n| n > 0).ok_or("`limit` must be a positive integer")? as usize,
    };
    let (name, file, diff) = (text("name")?, text("file")?, text("diff")?);
    let show = match text("show")? {
        None => Show::default(),
        Some(asked) => Show::of(&asked).ok_or_else(|| format!("`show` must be one of {}", Show::ALL.map(|(name, _)| name).join(", ")))?,
    };
    if name.is_none() && file.is_none() && diff.is_none() && show != Show::Cycles {
        return Err("`name`, `file` or `diff` is required".to_string());
    }
    if diff.is_some() && (name.is_some() || matches!(show, Show::Calls | Show::Uses | Show::Hierarchy | Show::Cycles)) {
        return Err("`diff` goes with `file` and `show` (`callers`, `indirect_callers`, `tests`), not with `name` or another `show`".to_string());
    }
    if name.is_none() && matches!(show, Show::Uses | Show::Hierarchy) {
        return Err("`show: \"uses\"` and `show: \"type_hierarchy\"` need a `name`".to_string());
    }
    let stretch = fixed.is_none() && arguments.get("limit").is_none_or(Value::is_null);
    Ok(Request { name, file, line: None, limit, stretch, search: true, cursor: text("cursor")?, source: flag("source")?, body: None, snippets: flag("snippets")?, show, diff })
}

/// A worktree with its index, which a thread keeps fresh.
pub(crate) struct Bound {
    pub root: PathBuf,
    db: Mutex<Connection>,
    pub pending: Arc<Mutex<Pending>>,
}

impl Bound {
    pub fn open(root: &Path, db_path: &Path) -> Result<Bound, Error> {
        let index = Index::open(root, db_path)?;
        if index.db().path() == Some("") {
            return Err("galpi serve needs a file-backed index".into());
        }
        let bound = Bound {
            root: index.root().to_path_buf(),
            db: Mutex::new(reader(db_path)?),
            pending: Arc::new(Mutex::new(Pending { all: true, ..Pending::default() })),
        };
        let pending = bound.pending.clone();
        std::thread::Builder::new().stack_size(crate::DEEP).spawn(move || keep_fresh(index, pending))?;
        Ok(bound)
    }

    /// False once the worktree was removed, also if another was made at the same path: a file watch may end with the folder it was set on.
    pub fn stands(&self) -> bool {
        let db = self.db.lock().expect("one query at a time");
        db.path().is_some_and(|path| is_open(&db, Path::new(path)))
    }
}

struct Server {
    bound: Option<Arc<Bound>>,
    others: Others,
    /// Page size fixed at startup. If set, every answer uses this size.
    limit: Option<usize>,
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let about = match &self.bound {
            Some(bound) => format!(
                "Index of the code in worktree {}. Ask it before grep/rg. In a shell: `{} find <name>`. \
                 `unconfirmed:` sites may call another definition of that name; `refreshing:` means edits are not indexed yet.",
                bound.root.display(),
                // Its folder need not be on the PATH.
                std::env::current_exe().map_or_else(|_| env!("CARGO_PKG_NAME").to_string(), |own| own.display().to_string())
            ),
            None => "This server was started outside a project. Name one with `root` in every question, or start the server inside a git worktree or with `--root <dir>`.".to_string(),
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")))
            .with_instructions(about)
    }

    async fn list_tools(&self, _: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> Result<ListToolsResult, ErrorData> {
        let Value::Object(schema) = tool_schema(self.limit) else { unreachable!("the tool argument schema is an object") };
        let tool = Tool::new(
            TOOL,
            "Prefer this over grep/rg for TS/JS, Python, Go, Java and Rust symbols. The default answer has every place to edit when a definition changes: its source, callers in all files, what overrides or implements it and the callers of that, and a text search for the name. If it ends with `complete:`, edit next. \
             Not for literal strings, config files or other languages.",
            Arc::new(schema),
        )
        .with_annotations(ToolAnnotations::new().read_only(true))
        // Claude Code shows an agent only the names of MCP tools until it searches for one. This one is to be thought of before grep, which is always in sight. `"alwaysLoad": false` in the user's config still hides it.
        .with_meta(MetaObject(rmcp::object!({ "anthropic/alwaysLoad": true })));
        let Value::Object(schema) = change_schema() else { unreachable!("the tool argument schema is an object") };
        let change = Tool::new(
            CHANGE,
            "Adds or removes a parameter of a function or method in one step: edits its definition, everything that overrides or implements it, and every call in all files (TS/JS, Python, Go, Java, Rust). \
             Call it first: no search or `find_symbol` is needed before. Lists each changed line, then what it left for you. If that ends with `complete:`, the change is done and checked.",
            Arc::new(schema),
        )
        .with_annotations(ToolAnnotations::new().read_only(false).destructive(false).idempotent(false).open_world(false))
        .with_meta(MetaObject(rmcp::object!({ "anthropic/alwaysLoad": true })));
        Ok(ListToolsResult::with_all_items(vec![tool, change]))
    }

    async fn call_tool(&self, call: CallToolRequestParams, _: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        if call.name != TOOL && call.name != CHANGE {
            return Err(ErrorData::invalid_params(format!("unknown tool: {}", call.name), None));
        }
        let refuse = |error: &str, message: &str| Ok(CallToolResult::error(vec![ContentBlock::text(query::render(&json!({ "error": error, "message": message })))]).into());
        let arguments = call.arguments.unwrap_or_default();
        // Read all of the question first, so that a wrong one opens no index.
        let wrong = |message: String| ErrorData::invalid_params(message, None);
        let asked = if call.name == CHANGE { Err(asked_change(&arguments).map_err(wrong)?) } else { Ok(request(&arguments, self.limit).map_err(wrong)?) };
        let bound = match arguments.get("root") {
            Some(Value::String(root)) if !root.is_empty() => match self.others.open(self.bound.as_ref(), root) {
                Ok(bound) => bound,
                Err(message) => return refuse("bad_root", &message),
            },
            None | Some(Value::Null | Value::String(_)) => match &self.bound {
                Some(bound) => bound.clone(),
                None => return refuse("no_project", "Started outside a project. Name one with `root`, or start the server inside a git worktree or with `--root <dir>`."),
            },
            Some(_) => return Err(ErrorData::invalid_params("`root` must be a string", None)),
        };
        let request = match asked {
            Ok(request) => request,
            Err(asked) => {
                let began = Instant::now();
                let behind = |pending: &Pending| pending.all || !pending.files.is_empty();
                while behind(&bound.pending.lock().expect("the refresh side has not died")) {
                    if began.elapsed() > CAUGHT_UP {
                        return refuse("refreshing", "The index has not caught up with the last edits. Nothing was written. Ask again in a moment.");
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                let db = bound.db.lock().expect("one query at a time");
                let done = change(&db, &bound.root, &asked).map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
                return Ok(match done {
                    Ok(told) => CallToolResult::success(vec![ContentBlock::text(told)]),
                    Err(why) => CallToolResult::error(vec![ContentBlock::text(why)]),
                }
                .into());
            }
        };
        // Read the in-progress set first. A refresh that ends after this read stays "refreshing", which is not wrong; the reverse order could miss one.
        let pending = bound.pending.lock().expect("the refresh side has not died").clone();
        let db = bound.db.lock().expect("one query at a time");
        let answer = query::find(&db, &bound.root, &request, &pending, || {}).map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        let content = vec![ContentBlock::text(query::render(&answer))];
        Ok(if answer.get("error").is_some() { CallToolResult::error(content) } else { CallToolResult::success(content) }.into())
    }
}

enum WatchEvent {
    Paths(Vec<PathBuf>),
    Rescan,
}

/// Filters OS file-change notifications once in the watcher callback so ignored build outputs and ordinary
/// third-party files under `node_modules` neither mark queries `refreshing` nor wake incremental sync.
struct WatchFilter {
    root: PathBuf,
    ignore: IncrementalIgnore,
    inputs: Arc<Mutex<BTreeSet<String>>>,
}

impl WatchFilter {
    fn new(root: PathBuf, inputs: Arc<Mutex<BTreeSet<String>>>) -> Self {
        let ignore = ignore_matcher(&root);
        Self { root, ignore, inputs }
    }

    fn reload(&mut self) {
        self.ignore = ignore_matcher(&self.root);
    }

    /// Returns the notified paths that can affect the graph, or `Rescan` when the OS reported missed
    /// notifications or a watch error. Runs once per event so `note` and `reflected` always see the exact same paths.
    fn filter(&mut self, event: &notify::Result<notify::Event>) -> WatchEvent {
        let Ok(event) = event else {
            self.reload();
            return WatchEvent::Rescan;
        };
        if event.need_rescan() {
            // macOS FSEvents attaches the specific subdirectory when `MustScanSubDirs` is scoped to one subtree.
            // If every reported path lies inside an ignored subtree, skip the full-repository rescan.
            if !event.paths.is_empty() && event.paths.iter().all(|path| self.is_ignored_subtree(path)) {
                return WatchEvent::Paths(Vec::new());
            }
            self.reload();
            return WatchEvent::Rescan;
        }
        let mut paths = Vec::new();
        for path in &event.paths {
            if self.relevant(path, &event.kind) {
                paths.push(path.clone());
            }
        }
        WatchEvent::Paths(paths)
    }

    fn is_ignored_subtree(&mut self, path: &Path) -> bool {
        let Ok(rel) = path.strip_prefix(&self.root) else { return false };
        let Some(rel_str) = rel.to_str() else { return false };
        let parts: Vec<&str> = rel
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => part.to_str(),
                _ => None,
            })
            .collect();
        if parts.is_empty() {
            return false;
        }
        if parts.iter().any(|part| matches!(*part, ".git" | ".galpi")) {
            return true;
        }
        if self.is_tracked_input(rel_str) {
            return false;
        }
        if let Some(skip_idx) = parts.iter().rposition(|part| lang::skips(part)) {
            let after = &parts[skip_idx + 1..];
            if after.is_empty() {
                return false;
            }
            let pkg_depth = if after.first().is_some_and(|part| part.starts_with('@')) { 2 } else { 1 };
            if after.len() < pkg_depth {
                return false;
            }
            let mut pkg_root = self.root.clone();
            for part in &parts[..=skip_idx + pkg_depth] {
                pkg_root.push(part);
            }
            return fs::symlink_metadata(&pkg_root).is_ok_and(|meta| meta.is_dir() && !meta.file_type().is_symlink());
        }
        self.ignore.matched(rel, true).is_ignore()
    }

    fn relevant(&mut self, path: &Path, kind: &EventKind) -> bool {
        let Ok(rel) = path.strip_prefix(&self.root) else { return false };
        let Some(rel_str) = rel.to_str() else { return false };
        let parts: Vec<&str> = rel
            .components()
            .filter_map(|component| match component {
                Component::Normal(part) => part.to_str(),
                _ => None,
            })
            .collect();
        if parts.iter().any(|part| matches!(*part, ".git" | ".galpi")) {
            return false;
        }
        let name = parts.last().copied().unwrap_or("");
        // Changes to ignore files can bring previously ignored files into the index or remove indexed ones.
        if matches!(name, ".gitignore" | ".ignore") {
            self.reload();
            return true;
        }
        if let Some(skip_idx) = parts.iter().rposition(|part| lang::skips(part)) {
            return self.relevant_skipped(path, rel_str, &parts, skip_idx, name);
        }
        let is_dir = match fs::symlink_metadata(path) {
            Ok(meta) => meta.is_dir(),
            Err(_) => matches!(kind, EventKind::Create(CreateKind::Folder) | EventKind::Remove(RemoveKind::Folder)),
        };
        if self.ignore.matched(rel, is_dir).is_ignore() {
            // Keep config files, indirect TypeScript configs, and Python modules (an ignored .py/.pyi can shadow a sibling project).
            return lang::is_config(name) || lang::is_module(rel_str) || self.is_tracked_input(rel_str);
        }
        true
    }

    /// Inside skipped package folders (`node_modules`), only workspace symlinks, removed package-root entries,
    /// tsconfig/jsconfig files, and files recorded in `typescript_input` can change in-repository resolution.
    fn relevant_skipped(&self, path: &Path, rel_str: &str, parts: &[&str], skip_idx: usize, name: &str) -> bool {
        let after = &parts[skip_idx + 1..];
        let meta = fs::symlink_metadata(path).ok();
        if meta.as_ref().is_some_and(|meta| meta.file_type().is_symlink()) {
            return true;
        }
        if after.is_empty() {
            // Creating an empty `node_modules` folder changes nothing; deleting it can remove workspace links inside.
            return meta.is_none();
        }
        let pkg_depth = if after.first().is_some_and(|part| part.starts_with('@')) { 2 } else { 1 };
        // A removed entry at package-root depth may have been a workspace symlink before deletion.
        if meta.is_none() && after.len() <= pkg_depth {
            return true;
        }
        if is_ts_config_name(name) || self.is_tracked_input(rel_str) {
            return true;
        }
        if after.len() > pkg_depth {
            let mut pkg_root = self.root.clone();
            for part in &parts[..=skip_idx + pkg_depth] {
                pkg_root.push(part);
            }
            if fs::symlink_metadata(&pkg_root).is_ok_and(|meta| meta.file_type().is_symlink()) {
                return true;
            }
        }
        false
    }

    fn is_tracked_input(&self, rel: &str) -> bool {
        let inputs = self.inputs.lock().expect("the refresh side has not died");
        tracked_input(&inputs, rel)
    }
}

fn is_ts_config_name(name: &str) -> bool {
    (name.starts_with("tsconfig") || name.starts_with("jsconfig")) && name.ends_with(".json")
}

fn tracked_input(inputs: &BTreeSet<String>, rel: &str) -> bool {
    if inputs.contains(rel) {
        return true;
    }
    let prefix = format!("{rel}/");
    inputs.range(prefix.clone()..).next().is_some_and(|path| path.starts_with(&prefix))
}

fn relative<'a>(root: &Path, path: &'a Path) -> Option<&'a str> {
    path.strip_prefix(root).ok()?.to_str()
}

/// Marks the file as "refreshing" when its notification arrives. Notifications that arrive while the refresh side applies or settles calls also appear in answers given meanwhile.
fn note(pending: &Mutex<Pending>, root: &Path, paths: &[PathBuf]) {
    let mut pending = pending.lock().expect("the query side has not died");
    for rel in paths.iter().filter_map(|path| relative(root, path)) {
        *pending.files.entry(rel.to_string()).or_default() += 1;
    }
}

/// Records that one notification each has been applied. If another notification for the same file arrived while applying, its share remains.
fn reflected(pending: &Mutex<Pending>, root: &Path, paths: &[PathBuf]) {
    let mut pending = pending.lock().expect("the query side has not died");
    for rel in paths.iter().filter_map(|path| relative(root, path)) {
        if let Some(left) = pending.files.get_mut(rel) {
            *left -= 1;
            if *left == 0 {
                pending.files.remove(rel);
            }
        }
    }
}

/// Syncs everything first, then only the paths notified as changed. Never returns.
fn keep_fresh(mut index: Index, pending: Arc<Mutex<Pending>>) {
    let (send, events) = mpsc::channel();
    let inputs = Arc::new(Mutex::new(index.typescript_inputs().unwrap_or_default()));
    // Start watching first, so files changed during the first index are still notified.
    let (root, noted) = (index.root().to_path_buf(), pending.clone());
    let mut filter = WatchFilter::new(root.clone(), inputs.clone());
    // Opening and closing files are not taken as notifications. Linux also reports the server's own opens for indexing, so taking them would keep the refresh from ever ending.
    let kinds = notify::Config::default().with_event_kinds(notify::EventKindMask::CORE);
    let watcher = notify::RecommendedWatcher::new(
        move |event| match filter.filter(&event) {
            WatchEvent::Rescan => drop(send.send(WatchEvent::Rescan)),
            WatchEvent::Paths(paths) if !paths.is_empty() => {
                note(&noted, &root, &paths);
                drop(send.send(WatchEvent::Paths(paths)));
            }
            WatchEvent::Paths(_) => {}
        },
        kinds,
    )
    .and_then(|mut watcher| watcher.watch(index.root(), RecursiveMode::Recursive).map(|()| watcher));
    if let Err(error) = &watcher {
        // Without a watch the graph goes stale. Leave "refreshing" on so answers say so.
        eprintln!("{}: cannot watch {}: {error}", env!("CARGO_PKG_NAME"), index.root().display());
    }
    let sync_inputs = |index: &Index, inputs: &Mutex<BTreeSet<String>>| {
        if let Ok(read) = index.typescript_inputs() {
            *inputs.lock().expect("the watcher has not died") = read;
        }
    };
    let mut everything = true;
    loop {
        if everything {
            pending.lock().expect("the query side has not died").all = true;
            match index.sync(Scan::Everything) {
                Ok(_) => {
                    everything = watcher.is_err();
                    sync_inputs(&index, &inputs);
                }
                Err(error) => eprintln!("{}: refresh failed: {error}", env!("CARGO_PKG_NAME")),
            }
            pending.lock().expect("the query side has not died").all = everything;
            // A freshly started server soon reads edited files. Compile the rules before waiting for notifications. Does nothing if already compiled.
            index.warm();
        }
        // Collect notifications. Apply when things go quiet briefly or after collecting too long.
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut began: Option<Instant> = None;
        // While there are no notifications, run deferred call settling one batch at a time. Notifications between batches come first.
        // Wait briefly before starting, so a quick run of edits does not wait for a settling batch to finish.
        // Transient settle errors back off exponentially while still waking immediately on incoming file events.
        let (mut settled, mut rested, mut failures) = (false, false, 0u32);
        loop {
            let event = match began {
                None if !settled => {
                    let waited = match (failures > 0, rested) {
                        (true, _) => events.recv_timeout(settle_backoff(failures)).map_err(|error| error == mpsc::RecvTimeoutError::Disconnected),
                        (false, true) => events.try_recv().map_err(|error| error == mpsc::TryRecvError::Disconnected),
                        (false, false) => events.recv_timeout(REST).map_err(|error| error == mpsc::RecvTimeoutError::Disconnected),
                    };
                    match waited {
                        Ok(event) => Some(event),
                        Err(true) => None,
                        Err(false) => {
                            apply_settle_result(index.settle(SETTLE, SHARE), &mut settled, &mut rested, &mut failures);
                            continue;
                        }
                    }
                }
                None => events.recv().ok(),
                Some(began) if began.elapsed() < LONGEST_WAIT => events.recv_timeout(QUIET).ok(),
                Some(_) => None,
            };
            let Some(event) = event else {
                if began.is_none() {
                    return; // The watch has ended. The server is shutting down too.
                }
                break;
            };
            match event {
                WatchEvent::Paths(fresh) => paths.extend(fresh),
                WatchEvent::Rescan => everything = true,
            }
            if !paths.is_empty() || everything {
                began.get_or_insert_with(Instant::now);
            }
        }
        if !everything {
            match index.sync(Scan::Paths(&paths)) {
                Ok(_) => sync_inputs(&index, &inputs),
                Err(error) => {
                    eprintln!("{}: refresh failed: {error}", env!("CARGO_PKG_NAME"));
                    everything = true;
                }
            }
        }
        reflected(&pending, index.root(), &paths);
    }
}

/// Starts the server over stdio. Ends when input closes. If `limit` is given, the page size is fixed to that value.
pub fn run(root: Option<&Path>, db_path: Option<&Path>, limit: Option<usize>) -> Result<(), Error> {
    let bound = match root {
        Some(root) => {
            let db_path = match db_path {
                Some(path) => path.to_path_buf(),
                None => crate::index::default_db(root)?,
            };
            Some(Arc::new(Bound::open(root, &db_path)?))
        }
        None => None,
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        match (Server { bound, others: Others::default(), limit }).serve(rmcp::transport::stdio()).await {
            Ok(running) => drop(running.waiting().await?),
            // Input closed before writing. Some agents only ask what the server is and close. Not an error.
            Err(rmcp::service::ServerInitializeError::ConnectionClosed(_)) => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("galpi-serve-{tag}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_notification_arriving_while_applying_stays_refreshing() {
        let root = temp_root("pending");
        let (pending, inputs) = (Mutex::new(Pending::default()), Arc::new(Mutex::new(BTreeSet::new())));
        let mut filter = WatchFilter::new(root.clone(), inputs);
        let saved = |path: &str| Ok(notify::Event::new(EventKind::Any).add_path(root.join(path)));
        let apply = |filter: &mut WatchFilter, event: &notify::Result<notify::Event>| {
            if let WatchEvent::Paths(paths) = filter.filter(event)
                && !paths.is_empty()
            {
                note(&pending, &root, &paths);
            }
        };
        apply(&mut filter, &saved("a.ts"));
        apply(&mut filter, &saved("a.ts"));
        apply(&mut filter, &saved(".git/index"));
        apply(&mut filter, &saved("b.ts").map(|event| event.set_flag(notify::event::Flag::Rescan)));
        apply(&mut filter, &Err(notify::Error::generic("watch failed")));
        let waiting = || pending.lock().unwrap().files.keys().cloned().collect::<Vec<_>>();
        assert_eq!(waiting(), ["a.ts"], "paths outside the repository and rescan notifications are not recorded");
        reflected(&pending, &root, &[root.join("a.ts")]);
        assert_eq!(waiting(), ["a.ts"], "the second notification that arrived while applying remains");
        reflected(&pending, &root, &[root.join("a.ts")]);
        assert!(waiting().is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn watch_filter_drops_ignored_build_and_nested_node_modules_noise_while_keeping_live_inputs() {
        let root = temp_root("filter");
        fs::write(root.join(".gitignore"), "target/\nbuild/\n__pycache__/\nignored.py\n").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join("target/tmp")).unwrap();
        fs::create_dir_all(root.join("build/classes")).unwrap();
        fs::create_dir_all(root.join("__pycache__")).unwrap();
        fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
        fs::create_dir_all(root.join("node_modules/@acme/tsconfig")).unwrap();
        fs::create_dir_all(root.join("packages/core")).unwrap();
        fs::write(root.join("src/a.ts"), "export const a = 1;\n").unwrap();
        fs::write(root.join("target/tmp/f.js"), "export const f = 1;\n").unwrap();
        fs::write(root.join("build/classes/A.class"), b"").unwrap();
        fs::write(root.join("__pycache__/a.cpython-312.pyc"), b"").unwrap();
        fs::write(root.join("node_modules/pkg/index.js"), "module.exports = {};\n").unwrap();
        fs::write(root.join("node_modules/pkg/package.json"), "{}\n").unwrap();
        fs::write(root.join("node_modules/@acme/tsconfig/base.json"), "{}\n").unwrap();
        fs::write(root.join("target/tsconfig.local.json"), "{}\n").unwrap();
        fs::write(root.join("ignored.py"), "def rival(): pass\n").unwrap();

        let inputs = Arc::new(Mutex::new(BTreeSet::from(["node_modules/@acme/tsconfig/base.json".to_string()])));
        let mut filter = WatchFilter::new(root.clone(), inputs);
        let kept = |filter: &mut WatchFilter, rel: &str| match filter.filter(&Ok(notify::Event::new(EventKind::Any).add_path(root.join(rel)))) {
            WatchEvent::Paths(paths) => !paths.is_empty(),
            WatchEvent::Rescan => panic!("unexpected rescan"),
        };

        // Noise that cannot affect the graph is dropped before reaching `pending` or `index.sync`.
        for dropped in [
            ".git/index",
            ".galpi/index.sqlite-wal",
            "target/tmp/f.js",
            "build/classes/A.class",
            "__pycache__/a.cpython-312.pyc",
            "node_modules",
            "node_modules/pkg",
            "node_modules/pkg/index.js",
            "node_modules/pkg/package.json",
        ] {
            assert!(!kept(&mut filter, dropped), "{dropped} should be dropped");
        }

        // Scoped Rescan events on ignored subtrees are dropped; unscoped or live-path Rescan events trigger full rescan.
        let rescan = |filter: &mut WatchFilter, paths: Vec<PathBuf>| {
            let mut ev = notify::Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
            ev.paths = paths;
            matches!(filter.filter(&Ok(ev)), WatchEvent::Rescan)
        };
        assert!(!rescan(&mut filter, vec![root.join(".git/objects")]));
        assert!(!rescan(&mut filter, vec![root.join("target/tmp")]));
        assert!(!rescan(&mut filter, vec![root.join("node_modules/pkg")]));
        assert!(rescan(&mut filter, vec![]), "empty Q_OVERFLOW rescan must rescan all");
        assert!(rescan(&mut filter, vec![PathBuf::from("/")]), "ancestor rescan outside root must rescan all");
        assert!(rescan(&mut filter, vec![root.clone()]), "root rescan must rescan all");
        assert!(rescan(&mut filter, vec![root.join("src")]), "live folder rescan must rescan all");
        assert!(rescan(&mut filter, vec![root.join("node_modules")]), "node_modules root rescan must rescan all");
        assert!(rescan(&mut filter, vec![root.join("node_modules/@acme/tsconfig")]), "folder holding typescript_input must rescan all");

        // Source files, ignore files, config files, indirect tsconfig inputs, and ignored Python rival modules stay live.
        for live in [
            "src/a.ts",
            ".gitignore",
            "node_modules/@acme/tsconfig/base.json",
            "target/tsconfig.local.json",
            "ignored.py",
            "node_modules/removed-workspace-pkg",
            "node_modules/@acme/removed-pkg",
        ] {
            assert!(kept(&mut filter, live), "{live} should be kept");
        }

        #[cfg(unix)]
        {
            fs::create_dir_all(root.join("node_modules/@acme")).unwrap();
            std::os::unix::fs::symlink(root.join("packages/core"), root.join("node_modules/@acme/core")).unwrap();
            assert!(kept(&mut filter, "node_modules/@acme/core"), "workspace symlink must be kept");
        }

        // Editing .gitignore reloads the matcher so un-ignored directories are accepted immediately.
        fs::write(root.join(".gitignore"), "build/\n").unwrap();
        assert!(kept(&mut filter, ".gitignore"));
        assert!(kept(&mut filter, "target/tmp/f.js"), "un-ignored path must be kept after .gitignore reload");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn settle_failures_retry_with_bounded_backoff_and_recover() {
        assert_eq!(settle_backoff(1), Duration::from_millis(200));
        assert_eq!(settle_backoff(2), Duration::from_millis(400));
        assert_eq!(settle_backoff(3), Duration::from_millis(800));
        assert_eq!(settle_backoff(8), SETTLE_RETRY_MAX);

        // Transient errors keep `settled = false` so the loop retries; a subsequent Ok resets `failures` and finishes.
        let (mut settled, mut rested, mut failures) = (false, false, 0);
        apply_settle_result(Err::<bool, _>("database is locked"), &mut settled, &mut rested, &mut failures);
        assert!(!settled && rested && failures == 1);
        apply_settle_result(Ok::<bool, &str>(false), &mut settled, &mut rested, &mut failures);
        assert!(!settled && failures == 0);
        apply_settle_result(Ok::<bool, &str>(true), &mut settled, &mut rested, &mut failures);
        assert!(settled && failures == 0);

        // Persistent errors stop retrying once SETTLE_MAX_FAILURES is reached instead of spinning forever.
        let (mut settled, mut rested, mut failures) = (false, false, 0);
        for attempt in 1..=SETTLE_MAX_FAILURES {
            apply_settle_result(Err::<bool, _>("disk I/O error"), &mut settled, &mut rested, &mut failures);
            assert_eq!(failures, attempt);
            assert_eq!(settled, attempt == SETTLE_MAX_FAILURES);
        }
    }
}
