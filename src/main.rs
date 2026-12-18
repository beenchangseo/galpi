use std::{
    collections::HashMap,
    path::PathBuf,
    process::{Command, ExitCode},
    time::Instant,
};

use galpi::{
    index::{Error, Index, Scan, default_db},
    install,
    query::{self, Pending},
    serve,
};

const USAGE: &str = "usage:
  galpi serve [--root <dir>] [--db <file>] [--limit <n>]   MCP server on stdin/stdout
  galpi index [--root <dir>] [--db <file>]         build or refresh the index
  galpi find [<name>] [--file <path>] [--limit <n>] [--cursor <c>] [--no-source] [--no-snippets] [--root <dir>] [--db <file>]
  galpi edges [--root <dir>] [--db <file>]         print each file's import edges, one JSON object per line
  galpi calls [--root <dir>] [--db <file>]         print each file's definitions and calls, one JSON object per line
  galpi install [--agent <name>[,<name>]]          register this server with the agents found here, then ask it a first query
  galpi uninstall [--agent <name>[,<name>]]        remove that registration

install and uninstall change only their own entry in each agent's config and keep the original next to it as <file>.galpi-backup.
serve --limit fixes the response line limit at <n> and ignores the limit a request asks for.
--root defaults to the git worktree that contains the current directory.
--db defaults to <root>/.galpi/index.sqlite.";

/// `--이름 값` 을 꺼낸다. 남은 것은 자리 인자다.
fn option(args: &mut Vec<String>, name: &str) -> Result<Option<String>, Error> {
    let Some(at) = args.iter().position(|arg| arg == name) else { return Ok(None) };
    if at + 1 >= args.len() {
        return Err(format!("{name} needs a value").into());
    }
    args.remove(at);
    Ok(Some(args.remove(at)))
}

/// 지금 폴더가 든 git worktree 의 가장 위 폴더.
fn worktree() -> Option<PathBuf> {
    let output = Command::new("git").args(["rev-parse", "--show-toplevel"]).output().ok().filter(|output| output.status.success())?;
    Some(PathBuf::from(String::from_utf8(output.stdout).ok()?.trim_end_matches('\n')))
}

fn run() -> Result<(), Error> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let root = option(&mut args, "--root")?.map(PathBuf::from).or_else(worktree);
    let db = option(&mut args, "--db")?.map(PathBuf::from);
    let command = if args.is_empty() { String::new() } else { args.remove(0) };
    if command == "serve" {
        let limit = match option(&mut args, "--limit")? {
            Some(lines) => Some(lines.parse::<usize>().ok().filter(|&lines| lines > 0).ok_or("--limit needs a positive number")?),
            None => None,
        };
        if !args.is_empty() {
            return Err(USAGE.into());
        }
        return serve::run(root.as_deref(), db.as_deref(), limit);
    }
    if matches!(command.as_str(), "install" | "uninstall") {
        // 에이전트는 서버를 폴더 인자 없이 띄운다. 자체 점검도 같은 조건으로 해야 하므로 폴더를 따로 받지 않는다.
        let only = option(&mut args, "--agent")?;
        if !args.is_empty() || std::env::args().any(|arg| matches!(arg.as_str(), "--root" | "--db")) {
            return Err(USAGE.into());
        }
        return install::run(command == "install", root.as_deref(), only.as_deref());
    }
    if !matches!(command.as_str(), "index" | "find" | "edges" | "calls") {
        return Err(USAGE.into());
    }
    // 묶일 폴더를 모르면 추측하지 않는다.
    let root = root.ok_or("no project: run inside a git worktree or pass --root <dir>")?;
    let db = match db {
        Some(db) => db,
        None => default_db(&root)?,
    };
    let mut index = Index::open(&root, &db)?;
    // 메모리 색인은 실행마다 새로 만든다. 앞 실행이 준 표식은 이 색인의 것이 아니라서 언제나 시점이 다르다.
    if command == "find" && args.iter().any(|arg| arg == "--cursor") && index.db().path() == Some("") {
        return Err("--cursor needs a file-backed index: an in-memory index is rebuilt on every run, so no earlier cursor matches it".into());
    }
    let began = Instant::now();
    let report = index.sync(Scan::Everything)?;
    match command.as_str() {
        "index" if args.is_empty() => {
            // 대상을 거친 호출을 끝까지 가려 둔다. 다른 명령은 가려 두지 않은 채로도 같은 답을 낸다.
            index.settle_all()?;
            let count = |table: &str| index.db().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get::<_, i64>(0));
            eprintln!(
                "{}: {} files, {} symbols, {} calls, {} imports in {} ms (added {}, removed {}, modified {})",
                index.root().display(),
                count("file")?,
                count("symbol")?,
                count("call")?,
                count("import")?,
                began.elapsed().as_millis(),
                report.added,
                report.removed,
                report.modified
            );
        }
        "find" => {
            let mut arguments = serde_json::Map::new();
            for key in ["file", "cursor"] {
                arguments.extend(option(&mut args, &format!("--{key}"))?.map(|value| (key.to_string(), value.into())));
            }
            if let Some(limit) = option(&mut args, "--limit")? {
                arguments.insert("limit".into(), limit.parse::<u64>().map_err(|_| "--limit needs a number")?.into());
            }
            for key in ["source", "snippets"] {
                if let Some(at) = args.iter().position(|arg| *arg == format!("--no-{key}")) {
                    args.remove(at);
                    arguments.insert(key.into(), false.into());
                }
            }
            // 남은 것은 이름 하나다. 모르는 옵션을 이름으로 읽지 않는다.
            if args.len() > 1 || args.iter().any(|arg| arg.starts_with("--")) {
                return Err(USAGE.into());
            }
            arguments.extend(args.pop().map(|name| ("name".to_string(), name.into())));
            let answer = query::find(index.db(), index.root(), &serve::request(&arguments, None)?, &Pending::default(), || {})?;
            print!("{}", query::render(&answer));
        }
        "edges" if args.is_empty() => print_edges(&index)?,
        "calls" if args.is_empty() => print_calls(&index)?,
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

/// 색인한 파일마다 저장한 import 연결을 한 줄씩 찍는다. 컴파일러가 푼 결과와 대조하는 측정에 쓴다.
/// 패키지 줄이 있는 파일(Go)의 경로가 빈 줄은 찍지 않는다. 소스에 적힌 import 가 아니라 이름만으로 부르거나 패키지 이름을 거쳐 부른 이름을 패키지에서 찾으라는 줄이다.
fn print_edges(index: &Index) -> Result<(), Error> {
    let db = index.db();
    let mut edges = db.prepare(
        "SELECT i.spec, COALESCE(t.path, i.other) FROM import i LEFT JOIN file t ON t.id = i.target
          WHERE i.file = ?1 AND NOT (i.spec = '' AND EXISTS (SELECT 1 FROM export e WHERE e.file = ?1 AND e.name = ''))
         UNION
         SELECT e.from_spec, COALESCE(t.path, e.from_other) FROM export e LEFT JOIN file t ON t.id = e.from_file
          WHERE e.file = ?1 AND e.from_spec IS NOT NULL
         ORDER BY 1",
    )?;
    let files: Vec<(i64, String, bool)> =
        db.prepare("SELECT id, path, unreadable FROM file ORDER BY path")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
    for (id, path, unreadable) in files {
        let imports: Vec<serde_json::Value> = edges
            .query_map([id], |row| Ok(serde_json::json!({ "spec": row.get::<_, String>(0)?, "to": row.get::<_, Option<String>>(1)? })))?
            .collect::<Result<_, _>>()?;
        println!("{}", serde_json::json!({ "file": path, "unreadable": unreadable, "imports": imports }));
    }
    Ok(())
}

/// 색인한 파일마다 정의와 호출을 찍는다. 호출에는 확정으로 이어진 정의를 붙인다. 컴파일러가 푼 결과와 대조하는 측정에 쓴다.
/// 정의는 [이름, 첫 줄, 끝 줄], 호출은 [줄, 이름, 이름만으로 불렀나, 확정으로 이어진 정의들] 이다.
fn print_calls(index: &Index) -> Result<(), Error> {
    let db = index.db();
    let mut reached: HashMap<(String, usize, String, bool), Vec<serde_json::Value>> = HashMap::new();
    for (file, line, name, lexical, to_file, to_name, lines) in query::confirmed(db)? {
        reached.entry((file, line, name, lexical)).or_default().push(serde_json::json!([to_file, to_name, lines.map(|l| l.0), lines.map(|l| l.1)]));
    }
    let mut symbols = db.prepare("SELECT name, line, end_line FROM symbol WHERE file = ?1 ORDER BY line, name")?;
    let mut calls = db.prepare("SELECT DISTINCT line, name, lexical FROM call WHERE file = ?1 ORDER BY 1, 2, 3")?;
    let files: Vec<(i64, String)> =
        db.prepare("SELECT id, path FROM file ORDER BY path")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
    for (id, path) in files {
        let symbols: Vec<serde_json::Value> = symbols
            .query_map([id], |row| Ok(serde_json::json!([row.get::<_, String>(0)?, row.get::<_, usize>(1)?, row.get::<_, usize>(2)?])))?
            .collect::<Result<_, _>>()?;
        let calls: Vec<(usize, String, bool)> = calls.query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
        let calls: Vec<serde_json::Value> = calls
            .into_iter()
            .map(|(line, name, lexical)| {
                let to = reached.remove(&(path.clone(), line, name.clone(), lexical)).unwrap_or_default();
                serde_json::json!([line, name, lexical, to])
            })
            .collect();
        println!("{}", serde_json::json!({ "file": path, "symbols": symbols, "calls": calls }));
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
