//! The MCP server. Talks to the agent over stdio and keeps the graph in step with file changes in the background.
//!
//! One server is bound to one worktree. If the folder to bind to is unknown, every query is answered with `no_project`.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use notify::{RecursiveMode, Watcher};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation, JsonObject, ListToolsResult,
        PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool, ToolAnnotations,
    },
    service::RequestContext,
};
use rusqlite::Connection;
use serde_json::{Value, json};

use crate::{
    index::{Error, Index, SETTLE, SHARE, Scan, reader},
    query::{self, DEFAULT_LIMIT, MIN_REPLY_LINES, Pending, Request, SEVERAL},
};

/// When change notifications stay quiet this long, apply what has been collected. `draft` value.
const QUIET: Duration = Duration::from_millis(30);
/// Even if notifications keep coming, apply after this long. `draft` value.
const LONGEST_WAIT: Duration = Duration::from_millis(500);
/// After applying edits, notifications must stay quiet this long before deferred call settling starts. Edits that arrive while a settling batch runs are applied after that batch ends. `draft` value.
const REST: Duration = Duration::from_millis(100);

const TOOL: &str = "find_symbol";

/// Arguments the query tool takes. `fixed` is the page size fixed when the server started.
pub fn tool_schema(fixed: Option<usize>) -> Value {
    let limit = match fixed {
        Some(lines) => format!("Ignored. This server uses a fixed limit of {lines} lines. A limit below {MIN_REPLY_LINES} leaves extra room for headers and cursors."),
        None => format!("Maximum response lines. Default {DEFAULT_LIMIT}. A limit below {MIN_REPLY_LINES} caps the items and leaves extra room for headers and cursors."),
    };
    let file = format!(
        "Path from the worktree root. A name defined in up to {SEVERAL} files gets one part per file, sharing the line limit; `file` picks one file in full. Alone, lists that file's definitions."
    );
    json!({
        "type": "object",
        "properties": {
            "name": { "type": "string", "description": "Name of a function, method, class, interface, type or enum. May be qualified: `Class.method`." },
            "file": { "type": "string", "description": file },
            "limit": { "type": "integer", "minimum": 1, "description": limit },
            "cursor": { "type": "string", "description": "Continue the previous answer using the same name and file. A cursor printed after `file <path>` goes back with that `file`." },
            "source": { "type": "boolean", "description": "False skips the definition's source. Default true." },
            "snippets": { "type": "boolean", "description": "False lists call sites without their source line. Default true." },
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
    let (name, file) = (text("name")?, text("file")?);
    if name.is_none() && file.is_none() {
        return Err("`name` or `file` is required".to_string());
    }
    Ok(Request { name, file, limit, cursor: text("cursor")?, source: flag("source")?, snippets: flag("snippets")? })
}

struct Bound {
    root: PathBuf,
    db: Mutex<Connection>,
    pending: Arc<Mutex<Pending>>,
}

struct Server {
    bound: Option<Bound>,
    /// Page size fixed at startup. If set, every answer uses this size.
    limit: Option<usize>,
}

impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        let about = match &self.bound {
            Some(bound) => format!(
                "Answers are plain text read from the code graph of one worktree: {}. Every answer starts with that worktree and its graph revision. \
                 If you are working in another worktree, these answers describe other files. \
                 Call sites under `unconfirmed:` may call a different definition with the same name. \
                 `refreshing:` means edits are not in the graph yet. A cursor works only for the revision that issued it.",
                bound.root.display()
            ),
            None => "This server was started outside a project, so it answers nothing. Start it inside a git worktree or with `--root <dir>`.".to_string(),
        };
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new(env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION")))
            .with_instructions(about)
    }

    async fn list_tools(&self, _: Option<PaginatedRequestParams>, _: RequestContext<RoleServer>) -> Result<ListToolsResult, ErrorData> {
        let Value::Object(schema) = tool_schema(self.limit) else { unreachable!("the tool argument schema is an object") };
        let tool = Tool::new(
            TOOL,
            "Find a symbol by name in this worktree. See where it is called before changing it. Returns its source and call sites with the calling line, each confirmed or unconfirmed. \
             The first page makes room for a confirmed caller when available. Unknown names return similar names. With only `file`, lists that file's definitions.",
            Arc::new(schema),
        )
        .with_annotations(ToolAnnotations::new().read_only(true));
        Ok(ListToolsResult::with_all_items(vec![tool]))
    }

    async fn call_tool(&self, call: CallToolRequestParams, _: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        if call.name != TOOL {
            return Err(ErrorData::invalid_params(format!("unknown tool: {}", call.name), None));
        }
        let Some(bound) = &self.bound else {
            let refusal = json!({ "error": "no_project", "message": "Started outside a project. Start the server inside a git worktree or with `--root <dir>`." });
            return Ok(CallToolResult::error(vec![ContentBlock::text(query::render(&refusal))]).into());
        };
        let request = request(&call.arguments.unwrap_or_default(), self.limit).map_err(|message| ErrorData::invalid_params(message, None))?;
        // Read the in-progress set first. A refresh that ends after this read stays "refreshing", which is not wrong; the reverse order could miss one.
        let pending = bound.pending.lock().expect("the refresh side has not died").clone();
        let db = bound.db.lock().expect("one query at a time");
        let answer = query::find(&db, &bound.root, &request, &pending, || {}).map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        let content = vec![ContentBlock::text(query::render(&answer))];
        Ok(if answer.get("error").is_some() { CallToolResult::error(content) } else { CallToolResult::success(content) }.into())
    }
}

/// The notified paths that belong in the graph. None if the OS reported missed notifications or the notification failed; then everything is checked again.
fn changed(event: &notify::Result<notify::Event>) -> Option<impl Iterator<Item = &PathBuf>> {
    let event = event.as_ref().ok().filter(|event| !event.need_rescan())?;
    Some(event.paths.iter().filter(|path| !path.components().any(|part| matches!(part.as_os_str().to_str(), Some(".git" | ".galpi")))))
}

fn relative<'a>(root: &Path, path: &'a Path) -> Option<&'a str> {
    path.strip_prefix(root).ok()?.to_str()
}

/// Marks the file as "refreshing" when its notification arrives. Notifications that arrive while the refresh side applies or settles calls also appear in answers given meanwhile.
fn note(pending: &Mutex<Pending>, root: &Path, event: &notify::Result<notify::Event>) {
    let Some(paths) = changed(event) else { return };
    let mut pending = pending.lock().expect("the query side has not died");
    for rel in paths.filter_map(|path| relative(root, path)) {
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
    // Start watching first, so files changed during the first index are still notified.
    let (root, noted) = (index.root().to_path_buf(), pending.clone());
    // Opening and closing files are not taken as notifications. Linux also reports the server's own opens for indexing, so taking them would keep the refresh from ever ending.
    let kinds = notify::Config::default().with_event_kinds(notify::EventKindMask::CORE);
    let watcher = notify::RecommendedWatcher::new(
        move |event| {
            note(&noted, &root, &event);
            drop(send.send(event));
        },
        kinds,
    )
    .and_then(|mut watcher| watcher.watch(index.root(), RecursiveMode::Recursive).map(|()| watcher));
    if let Err(error) = &watcher {
        // Without a watch the graph goes stale. Leave "refreshing" on so answers say so.
        eprintln!("{}: cannot watch {}: {error}", env!("CARGO_PKG_NAME"), index.root().display());
    }
    let mut everything = true;
    loop {
        if everything {
            pending.lock().expect("the query side has not died").all = true;
            match index.sync(Scan::Everything) {
                Ok(_) => everything = watcher.is_err(),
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
        let (mut settled, mut rested) = (false, false);
        loop {
            let event = match began {
                None if !settled => {
                    let waited = match rested {
                        true => events.try_recv().map_err(|error| error == mpsc::TryRecvError::Disconnected),
                        false => events.recv_timeout(REST).map_err(|error| error == mpsc::RecvTimeoutError::Disconnected),
                    };
                    match waited {
                        Ok(event) => Some(event),
                        Err(true) => None,
                        Err(false) => {
                            rested = true;
                            settled = index.settle(SETTLE, SHARE).unwrap_or_else(|error| {
                                eprintln!("{}: settle failed: {error}", env!("CARGO_PKG_NAME"));
                                true
                            });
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
            match changed(&event) {
                Some(fresh) => paths.extend(fresh.cloned()),
                None => everything = true,
            }
            if !paths.is_empty() || everything {
                began.get_or_insert_with(Instant::now);
            }
        }
        if !everything {
            if let Err(error) = index.sync(Scan::Paths(&paths)) {
                eprintln!("{}: refresh failed: {error}", env!("CARGO_PKG_NAME"));
                everything = true;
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
            let index = Index::open(root, &db_path)?;
            if index.db().path() == Some("") {
                return Err("galpi serve needs a file-backed index".into());
            }
            let bound = Bound {
                root: index.root().to_path_buf(),
                db: Mutex::new(reader(&db_path)?),
                pending: Arc::new(Mutex::new(Pending { all: true, ..Pending::default() })),
            };
            let pending = bound.pending.clone();
            std::thread::spawn(move || keep_fresh(index, pending));
            Some(bound)
        }
        None => None,
    };
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(async {
        match (Server { bound, limit }).serve(rmcp::transport::stdio()).await {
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

    #[test]
    fn a_notification_arriving_while_applying_stays_refreshing() {
        let (pending, root) = (Mutex::new(Pending::default()), Path::new("/repo"));
        let saved = |path: &str| Ok(notify::Event::new(notify::EventKind::Any).add_path(root.join(path)));
        note(&pending, root, &saved("a.ts"));
        note(&pending, root, &saved("a.ts"));
        note(&pending, root, &saved(".git/index"));
        note(&pending, root, &saved("b.ts").map(|event| event.set_flag(notify::event::Flag::Rescan)));
        note(&pending, root, &Err(notify::Error::generic("watch failed")));
        let waiting = || pending.lock().unwrap().files.keys().cloned().collect::<Vec<_>>();
        assert_eq!(waiting(), ["a.ts"], "paths outside the repository and rescan notifications are not recorded");
        reflected(&pending, root, &[root.join("a.ts")]);
        assert_eq!(waiting(), ["a.ts"], "the second notification that arrived while applying remains");
        reflected(&pending, root, &[root.join("a.ts")]);
        assert!(waiting().is_empty());
    }
}
