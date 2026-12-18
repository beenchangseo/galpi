//! MCP 서버. 표준 입출력으로 에이전트와 말하고, 뒤에서는 파일 변경을 지켜보며 그래프를 맞춘다.
//!
//! 서버 하나는 worktree 하나에 묶인다(`docs/design.md` 4절). 묶일 폴더를 모르면 모든 질의에 "프로젝트 미지정"으로 답한다.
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

/// 변경 알림이 이만큼 조용하면 모아 둔 것을 반영한다. `초안` 이다.
const QUIET: Duration = Duration::from_millis(30);
/// 알림이 끊이지 않아도 이만큼 지나면 반영한다. `초안` 이다.
const LONGEST_WAIT: Duration = Duration::from_millis(500);
/// 수정을 반영한 뒤 알림이 이만큼 조용해야 미뤄 둔 호출 가리기를 시작한다. 가리기 한 묶음이 도는 동안 온 수정은 그 묶음이 끝나야 반영된다. `초안` 이다.
const REST: Duration = Duration::from_millis(100);

const TOOL: &str = "find_symbol";

/// 질의 도구가 받는 인자. `fixed` 는 서버를 띄울 때 고정한 페이지 크기다.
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

/// 인자를 읽어 질의로 바꾼다. 받은 값은 믿지 않고 형을 확인한다. `fixed` 가 있으면 요청의 `limit` 은 읽지 않고 그 값을 쓴다.
pub fn request(arguments: &JsonObject, fixed: Option<usize>) -> Result<Request, String> {
    // 빈 문자열은 주지 않은 것으로 읽는다. 쓰지 않는 인자를 빈 값으로 채워 보내는 에이전트가 있다.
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
    /// 띄울 때 고정한 페이지 크기. 있으면 모든 답이 이 크기다.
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
        let Value::Object(schema) = tool_schema(self.limit) else { unreachable!("도구 인자 설명은 객체다") };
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
        // 갱신 중인 범위를 먼저 읽는다. 읽은 뒤에 끝난 갱신은 "갱신 중"으로 남아도 틀리지 않지만, 반대 순서면 빠뜨릴 수 있다.
        let pending = bound.pending.lock().expect("갱신 쪽이 죽지 않았다").clone();
        let db = bound.db.lock().expect("질의는 한 번에 하나다");
        let answer = query::find(&db, &bound.root, &request, &pending, || {}).map_err(|error| ErrorData::internal_error(error.to_string(), None))?;
        let content = vec![ContentBlock::text(query::render(&answer))];
        Ok(if answer.get("error").is_some() { CallToolResult::error(content) } else { CallToolResult::success(content) }.into())
    }
}

/// 알림이 가리킨 경로 가운데 그래프에 넣을 것. 알림을 놓쳤다고 운영체제가 알려 왔거나 알림이 실패했으면 None 이고, 그때는 전부 다시 본다.
fn changed(event: &notify::Result<notify::Event>) -> Option<impl Iterator<Item = &PathBuf>> {
    let event = event.as_ref().ok().filter(|event| !event.need_rescan())?;
    Some(event.paths.iter().filter(|path| !path.components().any(|part| matches!(part.as_os_str().to_str(), Some(".git" | ".galpi")))))
}

fn relative<'a>(root: &Path, path: &'a Path) -> Option<&'a str> {
    path.strip_prefix(root).ok()?.to_str()
}

/// 알림이 온 때에 그 파일을 "갱신 중"으로 적는다. 갱신 쪽이 반영이나 호출 가리기를 하는 동안 온 알림도 그 사이의 응답에 나온다.
fn note(pending: &Mutex<Pending>, root: &Path, event: &notify::Result<notify::Event>) {
    let Some(paths) = changed(event) else { return };
    let mut pending = pending.lock().expect("질의 쪽이 죽지 않았다");
    for rel in paths.filter_map(|path| relative(root, path)) {
        *pending.files.entry(rel.to_string()).or_default() += 1;
    }
}

/// 알림 하나씩을 반영했다고 적는다. 반영하는 동안 같은 파일의 알림이 또 왔으면 그 몫이 남는다.
fn reflected(pending: &Mutex<Pending>, root: &Path, paths: &[PathBuf]) {
    let mut pending = pending.lock().expect("질의 쪽이 죽지 않았다");
    for rel in paths.iter().filter_map(|path| relative(root, path)) {
        if let Some(left) = pending.files.get_mut(rel) {
            *left -= 1;
            if *left == 0 {
                pending.files.remove(rel);
            }
        }
    }
}

/// 처음에 전부 맞추고, 그 뒤로는 바뀌었다고 알림이 온 경로만 맞춘다. 끝나지 않는다.
fn keep_fresh(mut index: Index, pending: Arc<Mutex<Pending>>) {
    let (send, events) = mpsc::channel();
    // 감시를 먼저 건다. 처음 색인을 하는 동안 바뀐 파일도 알림으로 남는다.
    let (root, noted) = (index.root().to_path_buf(), pending.clone());
    // 파일을 열고 닫은 것은 알림으로 받지 않는다. Linux 는 서버가 색인하려고 파일을 연 것도 알려 오므로, 받으면 갱신이 끝나지 않는다.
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
        // 감시를 못 걸면 그래프가 낡는다. "갱신 중"을 켠 채로 둬서 응답이 그 사실을 밝히게 한다.
        eprintln!("{}: cannot watch {}: {error}", env!("CARGO_PKG_NAME"), index.root().display());
    }
    let mut everything = true;
    loop {
        if everything {
            pending.lock().expect("질의 쪽이 죽지 않았다").all = true;
            match index.sync(Scan::Everything) {
                Ok(_) => everything = watcher.is_err(),
                Err(error) => eprintln!("{}: refresh failed: {error}", env!("CARGO_PKG_NAME")),
            }
            pending.lock().expect("질의 쪽이 죽지 않았다").all = everything;
            // 띄운 서버는 곧 고친 파일을 읽는다. 알림을 기다리기 전에 규칙을 엮어 둔다. 이미 엮었으면 아무 일도 하지 않는다.
            index.warm();
        }
        // 알림을 모은다. 잠깐 조용해지거나 너무 오래 모았으면 반영한다.
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut began: Option<Instant> = None;
        // 알림이 없는 동안 미뤄 둔 호출 가리기를 한 묶음씩 한다. 묶음 사이에 온 알림이 먼저다.
        // 시작하기 전에는 잠깐 기다린다. 연달아 오는 수정이 가리기 한 묶음이 끝나기를 기다리지 않게 하려는 것이다.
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
                    return; // 감시가 끝났다. 서버도 끝나는 중이다.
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

/// 표준 입출력으로 서버를 띄운다. 입력이 닫히면 끝난다. `limit` 을 주면 페이지 크기를 그 값으로 고정한다.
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
            // 쓰기 전에 입력이 닫혔다. 어떤 서버인지만 물어보고 닫는 에이전트가 있다. 오류가 아니다.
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
    fn 반영하는_동안_또_온_알림은_갱신_중으로_남는다() {
        let (pending, root) = (Mutex::new(Pending::default()), Path::new("/repo"));
        let saved = |path: &str| Ok(notify::Event::new(notify::EventKind::Any).add_path(root.join(path)));
        note(&pending, root, &saved("a.ts"));
        note(&pending, root, &saved("a.ts"));
        note(&pending, root, &saved(".git/index"));
        note(&pending, root, &saved("b.ts").map(|event| event.set_flag(notify::event::Flag::Rescan)));
        note(&pending, root, &Err(notify::Error::generic("감시 실패")));
        let waiting = || pending.lock().unwrap().files.keys().cloned().collect::<Vec<_>>();
        assert_eq!(waiting(), ["a.ts"], "저장소 밖의 경로와 다시 훑으라는 알림은 적지 않는다");
        reflected(&pending, root, &[root.join("a.ts")]);
        assert_eq!(waiting(), ["a.ts"], "반영하는 동안 온 둘째 알림이 남는다");
        reflected(&pending, root, &[root.join("a.ts")]);
        assert!(waiting().is_empty());
    }
}
