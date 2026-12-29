use std::{
    collections::HashMap,
    io::Write,
    path::PathBuf,
    process::{Command, ExitCode},
    time::Instant,
};

use galpi::{
    change, hierarchy,
    index::{self, Error, Index, Scan, default_db},
    install, properties,
    query::{self, Pending},
    serve, upgrade, uses,
};

/// The usage text. The agents come from the installer's table.
fn usage() -> Error {
    format!("{USAGE}\nagents: {}", install::known()).into()
}

const USAGE: &str = "usage:
  galpi serve [--root <dir>] [--db <file>] [--limit <n>]   MCP server on stdin/stdout
  galpi index [--root <dir>] [--db <file>]         build or refresh the index
  galpi find [<name>] [--file <path>] [--show <what>] [--diff <commit>] [--limit <n>] [--cursor <c>] [--no-source] [--no-snippets] [--root <dir>] [--db <file>]
  galpi change <name> [--file <path>] (--parameter <text> [--argument <code>] | --remove) [--position <n>] [--root <dir>] [--db <file>]   add or remove a parameter, in the definition, what overrides it and every call
  galpi status [--root <dir>] [--db <file>] [--json] show index and agent registration status without modifying anything
  galpi edges [--root <dir>] [--db <file>]         print each file's import edges, one JSON object per line
  galpi calls [--root <dir>] [--db <file>]         print each file's definitions and calls, one JSON object per line
  galpi uses [--root <dir>] [--db <file>]          print each linked use that is not a call, one JSON array per line
  galpi hierarchy [--root <dir>] [--db <file>]     print each type with its ancestors and each method with those it overrides, one JSON array per line
  galpi install [--agent <name>[,<name>]] [--instructions]   register this server with the agents found here, then ask it a first query. --instructions also tells Claude Code and Codex when to use it, without asking you first
  galpi uninstall [--agent <name>[,<name>]]        remove that registration and those instructions
  galpi upgrade [--check]                          replace this binary with the newest release; --check only tells if there is one
  galpi --version                                  print the version

upgrade is the only command that uses the network.
install and uninstall change only their own part of each agent's files and keep the original next to it as <file>.galpi-backup.
serve --limit fixes the response line limit at <n> and ignores the limit a request asks for.
--root defaults to the git worktree that contains the current directory.
--db defaults to <root>/.galpi/index.sqlite.";

/// Takes `--name value` pairs out. What remains is positional arguments.
fn option(args: &mut Vec<String>, name: &str) -> Result<Option<String>, Error> {
    let Some(at) = args.iter().position(|arg| arg == name) else { return Ok(None) };
    if at + 1 >= args.len() {
        return Err(format!("{name} needs a value").into());
    }
    args.remove(at);
    Ok(Some(args.remove(at)))
}

/// The top folder of the git worktree that contains the current folder.
fn worktree() -> Option<PathBuf> {
    let output = Command::new("git").args(["rev-parse", "--show-toplevel"]).output().ok().filter(|output| output.status.success())?;
    Some(PathBuf::from(String::from_utf8(output.stdout).ok()?.trim_end_matches('\n')))
}

fn run() -> Result<(), Error> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let root = option(&mut args, "--root")?.map(PathBuf::from).or_else(worktree);
    let db = option(&mut args, "--db")?.map(PathBuf::from);
    let command = if args.is_empty() { String::new() } else { args.remove(0) };
    if command == "--version" {
        println!("galpi {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if command == "serve" {
        let limit = match option(&mut args, "--limit")? {
            Some(lines) => Some(lines.parse::<usize>().ok().filter(|&lines| lines > 0).ok_or("--limit needs a positive number")?),
            None => None,
        };
        if !args.is_empty() {
            return Err(usage());
        }
        return serve::run(root.as_deref(), db.as_deref(), limit);
    }
    if command == "status" {
        let json_out = if let Some(at) = args.iter().position(|arg| arg == "--json") {
            args.remove(at);
            true
        } else {
            false
        };
        if !args.is_empty() {
            return Err(usage());
        }
        return print_status(root.as_deref(), db.as_deref(), json_out);
    }
    if matches!(command.as_str(), "install" | "uninstall") {
        // Agents start the server without a folder argument. The self-check must run under the same condition, so it takes no folder.
        let only = option(&mut args, "--agent")?;
        let mut flag = |name: &str| args.iter().position(|arg| arg == name).map(|at| args.remove(at)).is_some();
        let (instructions, refresh) = (flag("--instructions"), flag("--refresh"));
        if !args.is_empty() || std::env::args().any(|arg| matches!(arg.as_str(), "--root" | "--db")) {
            return Err(usage());
        }
        return match (command == "install", instructions, refresh) {
            (true, false, true) if only.is_none() => install::refresh(),
            (install, instructions, false) if install || !instructions => install::run(install, root.as_deref(), only.as_deref(), instructions),
            _ => Err(usage()),
        };
    }
    if command == "upgrade" {
        let check = args.iter().position(|arg| arg == "--check").map(|at| args.remove(at)).is_some();
        if !args.is_empty() {
            return Err(usage());
        }
        return upgrade::run(check);
    }
    if !matches!(command.as_str(), "index" | "find" | "change" | "edges" | "calls" | "uses" | "properties" | "hierarchy") {
        return Err(usage());
    }
    // If the folder to bind to is unknown, do not guess.
    let root = root.ok_or("no project: run inside a git worktree or pass --root <dir>")?;
    let db = match db {
        Some(db) => db,
        None => default_db(&root)?,
    };
    let mut index = Index::open(&root, &db)?;
    // The in-memory index is built fresh on every run. A marker from an earlier run never belongs to this index, so its snapshot always differs.
    if command == "find" && args.iter().any(|arg| arg == "--cursor") && index.db().path() == Some("") {
        return Err("--cursor needs a file-backed index: an in-memory index is rebuilt on every run, so no earlier cursor matches it".into());
    }
    let began = Instant::now();
    let report = index.sync(Scan::Everything)?;
    match command.as_str() {
        "index" if args.is_empty() => {
            // Settle every call that goes through a target. Other commands give the same answer without settling.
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
            for key in ["file", "cursor", "show", "diff"] {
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
            // What remains is a single name. Unknown options are not read as a name.
            if args.len() > 1 || args.iter().any(|arg| arg.starts_with("--")) {
                return Err(usage());
            }
            arguments.extend(args.pop().map(|name| ("name".to_string(), name.into())));
            let answer = query::find(index.db(), index.root(), &serve::request(&arguments, None)?, &Pending::default(), || {})?;
            print!("{}", query::render(&answer));
        }
        "change" => {
            let mut arguments = serde_json::Map::new();
            for key in ["file", "parameter", "argument"] {
                arguments.extend(option(&mut args, &format!("--{key}"))?.map(|value| (key.to_string(), value.into())));
            }
            if let Some(position) = option(&mut args, "--position")? {
                arguments.insert("position".into(), position.parse::<u64>().map_err(|_| "--position needs a number")?.into());
            }
            if let Some(at) = args.iter().position(|arg| arg == "--remove") {
                args.remove(at);
                arguments.insert("remove".into(), true.into());
            }
            if args.len() != 1 || args[0].starts_with("--") {
                return Err(usage());
            }
            arguments.extend(args.pop().map(|name| ("name".to_string(), name.into())));
            index.settle_all()?;
            println!("{}", change::change(index.db(), index.root(), &serve::asked_change(&arguments)?)??);
        }
        "edges" if args.is_empty() => print_edges(&index)?,
        "calls" if args.is_empty() => print_calls(&index)?,
        "uses" if args.is_empty() => print_uses(&index)?,
        "hierarchy" if args.is_empty() => {
            index.settle_all()?;
            hierarchy::dump(index.db(), |line| println!("{line}"))?
        }
        "properties" => print_properties(&index, &args)?,
        _ => return Err(usage()),
    }
    Ok(())
}

/// One line per property name: how long it took to find, and each place with the declarations it is of. Used by measurements against compiler answers.
fn print_properties(index: &Index, names: &[String]) -> Result<(), Error> {
    for name in names {
        let began = Instant::now();
        let found = properties::find(index.db(), index.root(), name, None)?;
        let ms = began.elapsed().as_millis() as u64;
        let places: Vec<serde_json::Value> = found
            .places
            .iter()
            .map(|place| {
                let of = place.of.as_ref().map(|of| of.iter().map(|&at| (&found.declared[at].path, found.declared[at].line)).collect::<Vec<_>>());
                serde_json::json!({ "file": place.path, "line": place.line, "how": format!("{:?}", place.how), "of": of, "outside": place.outside })
            })
            .collect();
        println!("{}", serde_json::json!({ "name": name, "ms": ms, "declared": found.declared.len(), "unread": found.unread, "places": places }));
    }
    Ok(())
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes as f64 >= KIB {
        format!("{:.1} KB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Read-only status report covering binary, worktree index health, and agent registrations.
fn print_status(root: Option<&std::path::Path>, db: Option<&std::path::Path>, as_json: bool) -> Result<(), Error> {
    let exe = std::env::current_exe().ok().and_then(|p| std::fs::canonicalize(&p).ok().or(Some(p)));
    let worktree = root.map(|r| std::fs::canonicalize(r).unwrap_or_else(|_| r.to_path_buf()));
    let idx = index::inspect(root, db);
    let agents = install::inspect()?;
    if as_json {
        let counts = idx.counts.as_ref().map(|c| {
            serde_json::json!({
                "files": c.files,
                "symbols": c.symbols,
                "calls": c.calls,
                "imports": c.imports,
                "tied": c.tied,
                "loose": c.loose,
                "stale": c.stale,
            })
        });
        let agents_json: Vec<serde_json::Value> = agents
            .iter()
            .map(|a| {
                serde_json::json!({
                    "name": a.name,
                    "status": a.status,
                    "config": a.config.to_string_lossy(),
                    "command": a.command,
                    "args": a.args,
                    "matches_current": a.matches_current,
                    "error": a.error,
                })
            })
            .collect();
        let payload = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "executable": exe.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "worktree": worktree.as_ref().map(|p| p.to_string_lossy().into_owned()),
            "index": {
                "path": idx.path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                "state": idx.state,
                "format": idx.format,
                "expected_format": idx.expected_format,
                "root": idx.root,
                "root_matches": idx.root_matches,
                "revision": idx.revision,
                "counts": counts,
                "db_bytes": idx.db_bytes,
                "wal_bytes": idx.wal_bytes,
                "error": idx.error,
            },
            "agents": agents_json,
        });
        println!("{}", serde_json::to_string_pretty(&payload)?);
        return Ok(());
    }
    match &exe {
        Some(path) => println!("galpi {} ({})", env!("CARGO_PKG_VERSION"), path.display()),
        None => println!("galpi {}", env!("CARGO_PKG_VERSION")),
    }
    match &worktree {
        Some(path) => println!("worktree: {}", path.display()),
        None => println!("worktree: none (run inside a git worktree or pass --root <dir>)"),
    }
    match idx.state {
        "no_project" => println!("index: none"),
        "missing" => println!("index: missing ({}; run `galpi index` to build)", idx.path.as_ref().unwrap().display()),
        "uninitialized" => println!("index: uninitialized ({})", idx.path.as_ref().unwrap().display()),
        "not_an_index" => println!("index: not a galpi index ({})", idx.path.as_ref().unwrap().display()),
        "format_mismatch" => println!(
            "index: format mismatch (found {}, expected {}; {})",
            idx.format.as_deref().unwrap_or("?"),
            idx.expected_format,
            idx.path.as_ref().unwrap().display()
        ),
        "unreadable" => println!(
            "index: unreadable ({}: {})",
            idx.path.as_ref().unwrap().display(),
            idx.error.as_deref().unwrap_or("unknown error")
        ),
        "ready" => {
            println!(
                "index: ready ({}, format {}, rev {})",
                idx.path.as_ref().unwrap().display(),
                idx.format.as_deref().unwrap_or(idx.expected_format),
                idx.revision.as_deref().unwrap_or("?")
            );
            if idx.root_matches == Some(false) {
                println!("  warning: index root ({}) differs from worktree", idx.root.as_deref().unwrap_or("?"));
            }
            if let Some(c) = &idx.counts {
                println!("  files: {}  symbols: {}  calls: {}  imports: {}", c.files, c.symbols, c.calls, c.imports);
                println!("  tied: {}  loose: {}  stale: {}  size: {} (wal {})", c.tied, c.loose, c.stale, format_bytes(idx.db_bytes), format_bytes(idx.wal_bytes));
            }
        }
        other => println!("index: {other}"),
    }
    // Only the user-level config each agent reads is checked. A plugin or a project `.mcp.json` can still serve galpi when this says not registered.
    println!("agents (user-level config only; plugins and project .mcp.json are not checked):");
    let absent: Vec<&str> = agents.iter().filter(|agent| agent.status == "not_found").map(|agent| agent.name).collect();
    for a in &agents {
        match a.status {
            "not_found" => {}
            "registered" => {
                let cmd = a.command.as_deref().unwrap_or("");
                let args = a.args.as_deref().map(|v| v.join(" ")).unwrap_or_default();
                let diff = if a.matches_current == Some(false) { " [other binary]" } else { "" };
                println!("  {}: registered ({} {}){} [{}]", a.name, cmd, args, diff, a.config.display());
            }
            "missing_binary" => {
                println!("  {}: missing binary ({}) [{}]", a.name, a.command.as_deref().unwrap_or(""), a.config.display());
            }
            "not_registered" => println!("  {}: not registered [{}]", a.name, a.config.display()),
            "unreadable" => println!("  {}: unreadable ({}) [{}]", a.name, a.error.as_deref().unwrap_or("error"), a.config.display()),
            other => println!("  {}: {other}", a.name),
        }
    }
    if !absent.is_empty() {
        println!("  not found: {}", absent.join(", "));
    }
    Ok(())
}

/// Prints the stored import links of every indexed file, one line each. Used by the measurement that compares against a compiler's resolution.
/// Rows with an empty path in files that have a package row (Go) are not printed. They are not imports written in source; they tell the engine to look up bare-name calls and calls through a package name in a package.
fn print_edges(index: &Index) -> Result<(), Error> {
    let db = index.db();
    let rust_like = galpi::lang::sql_like("f.path", galpi::lang::Resolver::Rust);
    let mut edges = db.prepare(&format!(
        "SELECT i.spec, COALESCE(t.path, i.other) FROM import i LEFT JOIN file t ON t.id = i.target
          WHERE i.file = ?1 AND NOT (i.spec = '' AND (EXISTS (SELECT 1 FROM export e WHERE e.file = ?1 AND e.name = '') OR EXISTS (SELECT 1 FROM file f WHERE f.id = ?1 AND {rust_like})))
         UNION
         SELECT e.from_spec, COALESCE(t.path, e.from_other) FROM export e LEFT JOIN file t ON t.id = e.from_file
          WHERE e.file = ?1 AND e.from_spec IS NOT NULL
         ORDER BY 1"
    ))?;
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

/// Prints definitions and calls for every indexed file. Each call carries the definitions it is linked to as resolved. Used by the measurement that compares against a compiler's resolution.
/// A definition is [name, first line, last line]; a call is [line, name as written, called by bare name, resolved definitions].
fn print_calls(index: &Index) -> Result<(), Error> {
    let db = index.db();
    let mut reached: HashMap<(String, usize, String, bool), Vec<serde_json::Value>> = HashMap::new();
    for (file, line, name, lexical, to_file, to_name, lines) in index.links()? {
        reached.entry((file, line, name, lexical)).or_default().push(serde_json::json!([to_file, to_name, lines.map(|l| l.0), lines.map(|l| l.1)]));
    }
    let mut symbols = db.prepare("SELECT name, line, end_line FROM symbol WHERE file = ?1 ORDER BY line, name")?;
    // A call of a name an object pattern gives a property has that name after `=` (`HELD` in extract.rs).
    let mut calls = db.prepare("SELECT DISTINCT line, name, lexical, CASE WHEN via GLOB '=?*' THEN substr(via, 2) ELSE name END FROM call WHERE file = ?1 ORDER BY 1, 4, 3")?;
    let files: Vec<(i64, String)> =
        db.prepare("SELECT id, path FROM file ORDER BY path")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
    for (id, path) in files {
        let symbols: Vec<serde_json::Value> = symbols
            .query_map([id], |row| Ok(serde_json::json!([row.get::<_, String>(0)?, row.get::<_, usize>(1)?, row.get::<_, usize>(2)?])))?
            .collect::<Result<_, _>>()?;
        let calls: Vec<(usize, String, bool, String)> = calls.query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect::<Result<_, _>>()?;
        let calls: Vec<serde_json::Value> = calls
            .into_iter()
            .map(|(line, name, lexical, written)| serde_json::json!([line, written, lexical, reached.get(&(path.clone(), line, name, lexical)).map_or(&[][..], Vec::as_slice)]))
            .collect();
        println!("{}", serde_json::json!({ "file": path, "symbols": symbols, "calls": calls }));
    }
    Ok(())
}

/// Prints the uses the index links outside calls. Measurements against compiler answers read this.
fn print_uses(index: &Index) -> Result<(), Error> {
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for found in uses::linked(index.db())? {
        writeln!(out, "{}", serde_json::json!(found))?;
    }
    Ok(())
}

fn main() -> ExitCode {
    // Settle workers compile and run their queries on several connections at once. With memory statistics on, SQLite takes one process-wide lock on every allocation, and nothing here reads them.
    // It must be set before SQLite initializes, so before any connection opens.
    unsafe { rusqlite::ffi::sqlite3_config(rusqlite::ffi::SQLITE_CONFIG_MEMSTATUS, 0) };
    let done = std::thread::Builder::new().stack_size(galpi::DEEP).spawn(run).expect("a thread can start").join();
    match done.unwrap_or_else(|panic| std::panic::resume_unwind(panic)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
