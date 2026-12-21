//! The installer. Registers one server in each agent's config file, then starts the server with the written command and runs a first query.
//!
//! Each agent is handled separately, so one agent's failure does not undo another's result. In a config file only our own entry is changed.
use std::{
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, Write},
    ops::Range,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use rusqlite::OptionalExtension;
use serde_json::{Value, json};
use toml_edit::{Array, DocumentMut, Item, Table, TableLike};

use crate::index::{Error, Index, Scan, default_db};

/// The server name registered with agents. There is no separate region marker: the one entry under this name is our region.
const NAME: &str = env!("CARGO_PKG_NAME");
const ARGS: [&str; 1] = ["serve"];
/// The query tool the self-check calls. Must match the name the server exposes.
const TOOL: &str = "find_symbol";
/// How many times to start over from the new content if the config file changes while we write.
const TRIES: usize = 5;
/// How long the self-check waits for one answer.
const WAIT: Duration = Duration::from_secs(30);

/// The config file's format and the place inside it where server entries are collected.
pub enum Format {
    /// `servers` is the key path to the server-map object. If `typed`, the entry gets `"type": "stdio"`.
    Json { servers: &'static [&'static str], typed: bool },
    /// `servers` is the key path to the server-map table.
    Toml { servers: &'static [&'static str] },
}

/// One supported agent. Supporting another agent means adding a row to `AGENTS`.
pub struct Agent {
    pub name: &'static str,
    /// The config file under the home folder.
    file: &'static str,
    /// If this folder exists under home, the agent is considered in use.
    marker: &'static str,
    /// The environment variable the agent reads when its config location moves, and the config file under that folder.
    moved: Option<(&'static str, &'static str)>,
    pub format: Format,
}

pub const AGENTS: &[Agent] = &[
    Agent {
        name: "claude",
        file: ".claude.json",
        marker: ".claude",
        moved: Some(("CLAUDE_CONFIG_DIR", ".claude.json")),
        format: Format::Json { servers: &["mcpServers"], typed: true },
    },
    Agent {
        name: "codex",
        file: ".codex/config.toml",
        marker: ".codex",
        moved: Some(("CODEX_HOME", "config.toml")),
        format: Format::Toml { servers: &["mcp_servers"] },
    },
    // The two below were only tested on config files in their documented format. Whether the real agent starts the server from this entry is `unverified`.
    Agent { name: "cursor", file: ".cursor/mcp.json", marker: ".cursor", moved: None, format: Format::Json { servers: &["mcpServers"], typed: true } },
    Agent {
        name: "gemini",
        file: ".gemini/settings.json",
        marker: ".gemini",
        moved: Some(("GEMINI_CLI_HOME", ".gemini/settings.json")),
        format: Format::Json { servers: &["mcpServers"], typed: false },
    },
];

impl Agent {
    /// The config file's location and, if present, the folder that marks the agent as in use.
    fn place(&self, home: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> (PathBuf, PathBuf) {
        let moved = self.moved.and_then(|(name, file)| Some(PathBuf::from(var(name).filter(|dir| !dir.is_empty())?).join(file)));
        match moved {
            Some(config) => (config.clone(), config.parent().map(Path::to_path_buf).unwrap_or_default()),
            None => (home.join(self.file), home.join(self.marker)),
        }
    }

    /// The config file's location. `var` reads an environment variable.
    pub fn config(&self, home: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> PathBuf {
        self.place(home, var).0
    }
}

impl Format {
    /// New content with only our entry added (when `command` is set) or removed. None if nothing changes.
    fn edit(&self, text: &str, command: Option<&str>) -> Result<Option<String>, String> {
        match self {
            Format::Json { servers, typed } => {
                let entry = command.map(|command| match typed {
                    true => json!({ "type": "stdio", "command": command, "args": ARGS }),
                    false => json!({ "command": command, "args": ARGS }),
                });
                edit_json(text, servers, entry.as_ref())
            }
            Format::Toml { servers } => edit_toml(text, servers, command),
        }
    }

    /// Reads our entry from config text, returning `Err` when the file itself cannot be parsed as JSON/TOML.
    fn lookup(&self, text: &str) -> Result<Option<(String, Vec<String>)>, String> {
        let strings = |args: Vec<Option<&str>>| args.into_iter().map(|arg| arg.map(str::to_string)).collect::<Option<Vec<String>>>();
        match self {
            Format::Json { servers, .. } => {
                let root: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
                let Some(entry) = servers.iter().chain([&NAME]).try_fold(&root, |value, key| value.get(key)) else { return Ok(None) };
                let Some(command) = entry["command"].as_str() else { return Ok(None) };
                let Some(args) = entry["args"].as_array().and_then(|arr| strings(arr.iter().map(Value::as_str).collect())) else { return Ok(None) };
                Ok(Some((command.to_string(), args)))
            }
            Format::Toml { servers } => {
                let doc: DocumentMut = text.parse().map_err(|error: toml_edit::TomlError| error.to_string())?;
                let Some(entry) = servers.iter().chain([&NAME]).try_fold(doc.as_table() as &dyn TableLike, |table, key| table.get(key)?.as_table_like()) else {
                    return Ok(None);
                };
                let Some(command) = entry.get("command").and_then(|v| v.as_str()) else { return Ok(None) };
                let Some(args) = entry.get("args").and_then(|v| v.as_array()).and_then(|arr| strings(arr.iter().map(|arg| arg.as_str()).collect())) else {
                    return Ok(None);
                };
                Ok(Some((command.to_string(), args)))
            }
        }
    }

    /// The command and arguments of our entry as written in the config.
    fn registered(&self, text: &str) -> Option<(String, Vec<String>)> {
        self.lookup(text).ok().flatten()
    }
}

/// One member of a JSON object. Positions are byte offsets into the text.
struct Member {
    name: String,
    key: usize,
    value: Range<usize>,
}

fn blank(bytes: &[u8], mut at: usize) -> usize {
    while bytes.get(at).is_some_and(u8::is_ascii_whitespace) {
        at += 1;
    }
    at
}

/// The position right after the value that starts at `at`. Only used on text serde_json accepted; the shape is not checked again.
fn value_end(bytes: &[u8], mut at: usize) -> usize {
    let mut depth = 0usize;
    loop {
        match bytes[at] {
            b'"' => {
                at += 1;
                while bytes[at] != b'"' {
                    at += if bytes[at] == b'\\' { 2 } else { 1 };
                }
            }
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth -= 1,
            // Numbers, true, false and null end before a delimiter.
            _ if depth == 0 => {
                let rest = &bytes[at..];
                return at + rest.iter().position(|byte| matches!(byte, b',' | b'}' | b']') || byte.is_ascii_whitespace()).unwrap_or(rest.len());
            }
            _ => {}
        }
        at += 1;
        if depth == 0 {
            return at;
        }
    }
}

/// The members of the object at `text[open]`, which is `{`.
fn members(text: &str, open: usize) -> Vec<Member> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = blank(bytes, open + 1);
    while bytes[at] != b'}' {
        let name_end = value_end(bytes, at);
        let start = blank(bytes, blank(bytes, name_end) + 1);
        let end = value_end(bytes, start);
        found.push(Member { name: serde_json::from_str(&text[at..name_end]).expect("a key of validated JSON"), key: at, value: start..end });
        at = blank(bytes, end);
        if bytes[at] == b',' {
            at = blank(bytes, at + 1);
        }
    }
    found
}

/// The indentation of the line containing `at`.
fn indent(text: &str, at: usize) -> &str {
    let line = &text[text[..at].rfind('\n').map_or(0, |end| end + 1)..at];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// Writes a value as text. `unit` is one indentation step and `base` is the indentation of the line the value sits on. Without `unit` it is written on one line.
fn render(value: &Value, unit: Option<&str>, base: &str) -> String {
    let Some(unit) = unit else { return value.to_string() };
    let pretty = serde_json::to_string_pretty(value).expect("writing a value as text does not fail");
    let mut lines = pretty.lines();
    let mut out = lines.next().unwrap_or_default().to_string();
    // serde_json writes one step as two spaces. Replace that many steps with this file's indentation.
    for line in lines {
        let body = line.trim_start_matches(' ');
        out += &format!("\n{base}{}{body}", unit.repeat((line.len() - body.len()) / 2));
    }
    out
}

/// An edit that appends a member to the end of the object starting at `open`, following the whitespace the previous member used.
fn insertion(text: &str, open: usize, all: &[Member], key: &str, value: &Value, unit: Option<&str>) -> (Range<usize>, String) {
    let label = Value::from(key).to_string();
    let Some(last) = all.last() else {
        let inside = open + 1..value_end(text.as_bytes(), open) - 1;
        return match unit {
            Some(unit) => {
                let own = indent(text, open);
                (inside, format!("\n{own}{unit}{label}: {}\n{own}", render(value, Some(unit), &format!("{own}{unit}"))))
            }
            None => (inside, format!("{label}:{value}")),
        };
    };
    let head = &text[..last.key];
    let lead = &head[head.trim_end().len()..];
    let member = match lead.rfind('\n') {
        Some(end) => format!("{label}: {}", render(value, Some(unit.unwrap_or("  ")), &lead[end + 1..])),
        None if lead.is_empty() => format!("{label}:{value}"),
        None => format!("{label}: {value}"),
    };
    (last.value.end..last.value.end, format!(",{lead}{member}"))
}

/// What remains after removing our entry. A map left empty is removed too, since we may have created it.
fn strip(value: &mut Value, path: &[&str]) {
    let (Some((key, deeper)), Some(object)) = (path.split_first(), value.as_object_mut()) else { return };
    if deeper.is_empty() {
        object.remove(*key);
    } else if let Some(inner) = object.get_mut(*key) {
        strip(inner, deeper);
        if inner.as_object().is_some_and(serde_json::Map::is_empty) {
            object.remove(*key);
        }
    }
}

/// Edits a JSON config. Does not rewrite the whole file; only the spot holding our entry is replaced.
/// Rewriting the whole file would change the indentation and number formatting of other people's content.
fn edit_json(text: &str, servers: &[&str], entry: Option<&Value>) -> Result<Option<String>, String> {
    let text = if text.trim().is_empty() { "{}" } else { text };
    let before: Value = serde_json::from_str(text).map_err(|error| format!("not valid JSON: {error}"))?;
    if !before.is_object() {
        return Err("the top level is not an object".into());
    }
    let bytes = text.as_bytes();
    let root = blank(bytes, 0);
    // The indentation of the top-level members is one step. None if the file is written on one line.
    let unit = match members(text, root).first() {
        Some(first) => text[root..first.key].rfind('\n').map(|end| &text[root + end + 1..first.key]),
        None => Some("  "),
    };
    let path: Vec<&str> = servers.iter().copied().chain([NAME]).collect();
    let (mut open, mut rest) = (root, &path[..]);
    let (range, piece) = loop {
        let (key, deeper) = rest.split_first().expect("the path ends with the server name");
        let all = members(text, open);
        // If the same key appears more than once, readers use the last one.
        match (all.iter().rposition(|member| member.name == *key), entry) {
            (Some(at), _) if !deeper.is_empty() => {
                open = all[at].value.start;
                if bytes[open] != b'{' {
                    return Err(format!("`{key}` is not an object"));
                }
                rest = deeper;
            }
            (Some(at), Some(entry)) => {
                // If every field we write is the same, leave it as is. Fields added by the agent or the user are not touched.
                let now: Value = serde_json::from_str(&text[all[at].value.clone()]).expect("a value of validated JSON");
                if entry.as_object().is_some_and(|ours| ours.iter().all(|(key, value)| now.get(key) == Some(value))) {
                    return Ok(None);
                }
                break (all[at].value.clone(), render(entry, unit, indent(text, all[at].key)));
            }
            (Some(at), None) => {
                let gone = match (at.checked_sub(1), all.get(at + 1)) {
                    (_, Some(next)) => all[at].key..next.key,
                    (Some(previous), None) => all[previous].value.end..all[at].value.end,
                    (None, None) => open + 1..value_end(bytes, open) - 1,
                };
                break (gone, String::new());
            }
            (None, Some(entry)) => {
                // If the map does not exist, wrap the entry in the remaining keys and insert it.
                let value = deeper.iter().rev().fold(entry.clone(), |inner, key| json!({ *key: inner }));
                break insertion(text, open, &all, key, &value, unit);
            }
            (None, None) => return Ok(None),
        }
    };
    let after = format!("{}{piece}{}", &text[..range.start], &text[range.end..]);
    // Read the edited text again and check that nothing but our entry changed meaning, so an edit at the wrong spot is never written to the file.
    let refused = "refusing to write: the edit would change other settings";
    let (mut was, mut now) = (before, serde_json::from_str::<Value>(&after).map_err(|_| refused)?);
    if path.iter().try_fold(&now, |value, key| value.get(key)) != entry {
        return Err(refused.into());
    }
    strip(&mut was, &path);
    strip(&mut now, &path);
    if was != now {
        return Err(refused.into());
    }
    Ok(Some(after))
}

/// Edits a TOML config. A fixed table name is our region. The agent rewrites this file itself, so comment markers cannot be relied on.
/// Other spellings of the same table (`[mcp_servers."galpi"]`, inline tables, dotted keys) also count as an existing entry.
fn edit_toml(text: &str, servers: &[&str], command: Option<&str>) -> Result<Option<String>, String> {
    // toml_edit appends a newline to text that does not end with one. Append it, edit, then strip it from the written text.
    let open_ended = !text.is_empty() && !text.ends_with('\n');
    let source = if open_ended { format!("{text}\n") } else { text.to_string() };
    // The full error text includes lines of the config file, which may hold tokens, so only a summary is used.
    let mut doc: DocumentMut = source.parse().map_err(|error: toml_edit::TomlError| format!("not valid TOML: {}", error.message()))?;
    // If re-serializing without edits differs from the original, bytes outside our entry would change. That happens with CRLF line
    // endings and with files that spell the same parent table name differently in different headers (`[a.x]` and `['a'.y]`).
    let faithful = doc.to_string() == source;
    let mut table: &mut dyn TableLike = doc.as_table_mut();
    for key in servers {
        if command.is_none() && !table.contains_key(key) {
            return Ok(None);
        }
        let inner = table.entry(key).or_insert_with(|| {
            let mut made = Table::new();
            made.set_implicit(true);
            Item::Table(made)
        });
        table = inner.as_table_like_mut().ok_or_else(|| format!("`{key}` is not a table"))?;
    }
    match command {
        Some(command) => {
            // If the fields we write are the same, leave it as is. Fields the agent added under this entry (tool approvals and so on) are not touched.
            let same = table.get(NAME).and_then(Item::as_table_like).is_some_and(|ours| {
                ours.get("command").and_then(Item::as_str) == Some(command)
                    && ours.get("args").and_then(Item::as_array).is_some_and(|args| args.iter().map(|arg| arg.as_str()).eq(ARGS.map(Some)))
            });
            if same {
                return Ok(None);
            }
            let mut ours = Table::new();
            ours.insert("command", toml_edit::value(command));
            ours.insert("args", toml_edit::value(Array::from_iter(ARGS)));
            table.remove(NAME);
            table.insert(NAME, Item::Table(ours));
        }
        None => {
            if table.remove(NAME).is_none() {
                return Ok(None);
            }
        }
    }
    if !faithful {
        return Err("refusing to write: rewriting this file would change bytes outside our entry (for example CRLF line endings)".into());
    }
    let mut after = doc.to_string();
    if open_ended && after.ends_with('\n') {
        after.pop();
    }
    Ok(Some(after))
}

/// Writes a temporary file next to `target`. Permissions follow `like`.
fn stage(target: &Path, like: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let staged = target.with_file_name(format!("{name}.{NAME}-{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // Config files may contain tokens. Without an original to copy permissions from, make it readable by the owner only.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let written = options.open(&staged).and_then(|mut file| {
        if let Ok(original) = fs::metadata(like) {
            file.set_permissions(original.permissions())?;
        }
        file.write_all(bytes)?;
        file.sync_all()
    });
    match written {
        Ok(()) => Ok(staged),
        Err(error) => {
            let _ = fs::remove_file(&staged);
            Err(error)
        }
    }
}

/// Adds (when `command` is set) or removes only our entry in one config file. Returns true if the file changed.
///
/// Before the first change the original is kept alongside; the new content goes to a temporary file that then replaces the original. Right before replacing, the file is read again; if it changed in between, start over from the new content.
/// A short gap between the re-read and the replace remains; it cannot be removed and is an accepted risk.
/// `between` is called after the temporary file is written and before the re-read. Tests use it to slip in another entry at that moment.
pub fn rewrite(config: &Path, format: &Format, command: Option<&str>, mut between: impl FnMut()) -> Result<bool, String> {
    // If the config is a symlink, change the file it points to, so the link is not replaced by a regular file.
    let config = &fs::canonicalize(config).unwrap_or_else(|_| config.to_path_buf());
    let failed = |what: &str, path: &Path, error: io::Error| format!("cannot {what} {}: {error}", path.display());
    let read = || match fs::read(config) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failed("read", config, error)),
    };
    for _ in 0..TRIES {
        let before = read()?;
        let text = std::str::from_utf8(before.as_deref().unwrap_or_default()).map_err(|_| format!("{} is not UTF-8", config.display()))?;
        let Some(after) = format.edit(text, command).map_err(|reason| format!("{}: {reason}", config.display()))? else { return Ok(false) };
        let name = config.file_name().unwrap_or_default().to_string_lossy();
        let backup = config.with_file_name(format!("{name}.{NAME}-backup"));
        if let (Some(original), false) = (&before, backup.exists()) {
            stage(&backup, config, original).and_then(|staged| fs::rename(staged, &backup)).map_err(|error| failed("write", &backup, error))?;
        }
        let staged = stage(config, config, after.as_bytes()).map_err(|error| failed("write next to", config, error))?;
        between();
        let replaced = match read() {
            Ok(now) if now == before => fs::rename(&staged, config).map(|()| true).map_err(|error| failed("replace", config, error)),
            Ok(_) => Ok(false),
            Err(reason) => Err(reason),
        };
        if !matches!(replaced, Ok(true)) {
            let _ = fs::remove_file(&staged);
        }
        if replaced? {
            return Ok(true);
        }
    }
    Err(format!("{} kept changing while it was being edited", config.display()))
}

/// A server started with the written command. Exchanges JSON lines over stdio.
struct Served {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    next: u64,
}

impl Served {
    fn send(&mut self, message: Value) -> Result<(), String> {
        writeln!(self.stdin, "{message}").and_then(|()| self.stdin.flush()).map_err(|error| format!("the server closed its input: {error}"))
    }

    fn ask(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.next += 1;
        self.send(json!({ "jsonrpc": "2.0", "id": self.next, "method": method, "params": params }))?;
        loop {
            let line = self.lines.recv_timeout(WAIT).map_err(|_| format!("`{method}` got no answer"))?;
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            if message["id"] == self.next {
                return message.get("result").cloned().ok_or_else(|| format!("`{method}` failed: {}", message["error"]["message"]));
            }
        }
    }
}

impl Drop for Served {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The self-check. Starts the server from `cwd` with the command written in the config file and queries it over MCP.
/// If `symbol` is given, passing requires receiving that name's source and its list of call sites.
pub fn check(config: &Path, format: &Format, cwd: &Path, symbol: Option<&str>) -> Result<(), String> {
    // Do not reuse the value just written; read it back from the file. That file is what the agent reads.
    let text = fs::read_to_string(config).map_err(|error| format!("cannot read {}: {error}", config.display()))?;
    let (command, args) = format.registered(&text).ok_or("the registration cannot be read back")?;
    let mut child = Command::new(&command)
        .args(&args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start `{command}`: {error}"))?;
    let (send, lines) = mpsc::channel();
    let stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
    std::thread::spawn(move || stdout.lines().map_while(Result::ok).for_each(|line| drop(send.send(line))));
    let mut served = Served { stdin: child.stdin.take().expect("stdin is piped"), child, lines, next: 0 };

    let client = json!({ "name": format!("{NAME}-install"), "version": env!("CARGO_PKG_VERSION") });
    served.ask("initialize", json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": client }))?;
    served.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))?;
    let tools = served.ask("tools/list", json!({}))?;
    if !tools["tools"].as_array().is_some_and(|tools| tools.iter().any(|tool| tool["name"] == TOOL)) {
        return Err(format!("the server does not offer `{TOOL}`"));
    }
    let Some(symbol) = symbol else { return Ok(()) };
    let called = served.ask("tools/call", json!({ "name": TOOL, "arguments": { "name": symbol } }))?;
    let body: Vec<&str> = called["content"][0]["text"].as_str().unwrap_or_default().lines().collect();
    // The answer's first line is "worktree <folder> @ <snapshot>". An answer from a server bound to another worktree does not belong to this project.
    let here = body.first().and_then(|line| line.strip_prefix("worktree ")?.rsplit_once(" @ ")).is_some_and(|(root, _)| Path::new(root) == cwd);
    // A source line is "<line number>| <content>".
    let sourced = body.iter().any(|line| line.split_once("| ").is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())));
    let answered = called["isError"] != true && here && sourced && body.iter().any(|line| line.starts_with("callers: "));
    if !answered {
        return Err(format!("the first query for `{symbol}` did not return its source: {}", body.iter().take(2).copied().collect::<Vec<_>>().join("; ")));
    }
    Ok(())
}

/// Builds the index and picks a name for the first query. The name must be defined in only one file for the query to return source. Prefers a function if there is one.
fn prepare(root: &Path) -> Result<Option<String>, Error> {
    let began = Instant::now();
    let mut index = Index::open(root, &default_db(root)?)?;
    index.sync(Scan::Everything)?;
    index.settle_all()?;
    let files: i64 = index.db().query_row("SELECT COUNT(*) FROM file", [], |row| row.get(0))?;
    eprintln!("{NAME}: indexed {} ({files} files) in {} ms", root.display(), began.elapsed().as_millis());
    let name =
        index.db().query_row("SELECT name FROM symbol GROUP BY name HAVING COUNT(DISTINCT file) = 1 ORDER BY MAX(kind = 'function') DESC, name LIMIT 1", [], |row| row.get(0));
    Ok(name.optional()?)
}

/// The result for one agent.
enum Outcome {
    Changed,
    Same,
    Absent,
    Failed(String),
}

/// Read-only registration status of one supported agent.
#[derive(Debug, Clone)]
pub struct AgentStatus {
    pub name: &'static str,
    pub config: PathBuf,
    /// One of `"registered"`, `"missing_binary"`, `"not_registered"`, `"not_found"`, or `"unreadable"`.
    pub status: &'static str,
    pub command: Option<String>,
    pub args: Option<Vec<String>>,
    pub matches_current: Option<bool>,
    pub error: Option<String>,
}

/// Resolves a registered command to an existing file on disk (either directly or via `PATH`).
fn resolve_command(command: &str, path_env: Option<&OsString>) -> Option<PathBuf> {
    let path = Path::new(command);
    if path.components().count() > 1 || path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    std::env::split_paths(path_env?).map(|dir| dir.join(command)).find(|candidate| candidate.is_file())
}

/// Read-only inspection of all supported agents. Never creates or modifies any config file.
pub fn inspect() -> Result<Vec<AgentStatus>, Error> {
    let home = PathBuf::from(std::env::var_os("HOME").filter(|home| !home.is_empty()).ok_or("HOME is not set")?);
    let path_env = std::env::var_os("PATH");
    let current = std::env::current_exe().ok().and_then(|p| fs::canonicalize(p).ok());
    Ok(AGENTS
        .iter()
        .map(|agent| {
            let (config, marker) = agent.place(&home, &|name| std::env::var_os(name));
            let mut out = AgentStatus {
                name: agent.name,
                config: config.clone(),
                status: "not_found",
                command: None,
                args: None,
                matches_current: None,
                error: None,
            };
            if !config.exists() {
                if marker.is_dir() {
                    out.status = "not_registered";
                }
                return out;
            }
            let text = match fs::read_to_string(&config) {
                Ok(text) => text,
                Err(error) => {
                    out.status = "unreadable";
                    out.error = Some(error.to_string());
                    return out;
                }
            };
            match agent.format.lookup(&text) {
                Ok(None) => out.status = "not_registered",
                Ok(Some((command, args))) => {
                    let resolved = resolve_command(&command, path_env.as_ref());
                    out.status = if resolved.is_some() { "registered" } else { "missing_binary" };
                    out.matches_current = resolved.and_then(|p| fs::canonicalize(p).ok()).zip(current.as_ref()).map(|(a, b)| a == *b);
                    out.command = Some(command);
                    out.args = Some(args);
                }
                Err(error) => {
                    out.status = "unreadable";
                    out.error = Some(error);
                }
            }
            out
        })
        .collect())
}

/// `galpi install` and `galpi uninstall`. `project` is the git worktree containing the current folder. `only` is a comma-separated list of agent names.
pub fn run(install: bool, project: Option<&Path>, only: Option<&str>) -> Result<(), Error> {
    let home = PathBuf::from(std::env::var_os("HOME").filter(|home| !home.is_empty()).ok_or("HOME is not set")?);
    let known = || AGENTS.iter().map(|agent| agent.name).collect::<Vec<_>>().join(", ");
    let agents: Vec<&Agent> = match only {
        Some(names) => names
            .split(',')
            .map(|name| AGENTS.iter().find(|agent| agent.name == name).ok_or_else(|| format!("unknown agent `{name}`; known: {}", known())))
            .collect::<Result<_, _>>()?,
        None => AGENTS.iter().collect(),
    };
    let command = fs::canonicalize(std::env::current_exe()?)?;
    let command = command.to_str().ok_or("the path of this executable is not UTF-8")?;

    let mut outcomes: Vec<(&Agent, PathBuf, Outcome)> = agents
        .into_iter()
        .map(|agent| {
            let (config, marker) = agent.place(&home, &|name| std::env::var_os(name));
            let outcome = if install && !config.exists() && !marker.is_dir() {
                Outcome::Absent
            } else {
                match rewrite(&config, &agent.format, install.then_some(command), || {}) {
                    Ok(true) => Outcome::Changed,
                    Ok(false) => Outcome::Same,
                    Err(reason) => Outcome::Failed(reason),
                }
            };
            (agent, config, outcome)
        })
        .collect();

    let present = |outcome: &Outcome| matches!(outcome, Outcome::Changed | Outcome::Same);
    if install && outcomes.iter().any(|(.., outcome)| present(outcome)) {
        let cwd = fs::canonicalize(project.map_or_else(std::env::current_dir, |root| Ok(root.to_path_buf()))?)?;
        // Build the index once. If it cannot be built, the first query failed for every registered agent.
        let symbol = match project {
            Some(_) => prepare(&cwd).map_err(|error| format!("cannot index {}: {error}", cwd.display())),
            None => Ok(None),
        };
        match &symbol {
            Ok(Some(name)) => eprintln!("{NAME}: first query through each registered command: {TOOL} `{name}`"),
            Ok(None) if project.is_some() => eprintln!("{NAME}: the index has no symbol to ask for, so the first query was skipped"),
            Ok(None) => eprintln!("{NAME}: no project here (not inside a git worktree), so indexing and the first query were skipped"),
            Err(_) => {}
        }
        for (agent, config, outcome) in outcomes.iter_mut().filter(|(.., outcome)| present(outcome)) {
            if let Err(reason) = symbol.clone().and_then(|symbol| check(config, &agent.format, &cwd, symbol.as_deref())) {
                *outcome = Outcome::Failed(format!("self-check: {reason}"));
            }
        }
        if outcomes.iter().any(|(.., outcome)| matches!(outcome, Outcome::Changed)) {
            eprintln!("{NAME}: restart running agents to load the server (that time is not part of the install)");
        }
    }

    for (agent, _, outcome) in &outcomes {
        let word = match (outcome, install) {
            (Outcome::Changed, true) => "registered".to_string(),
            (Outcome::Changed, false) => "removed".to_string(),
            (Outcome::Same, true) => "unchanged".to_string(),
            (Outcome::Same, false) => "not registered".to_string(),
            (Outcome::Absent, _) => "not found".to_string(),
            (Outcome::Failed(reason), _) => format!("failed: {}", reason.replace('\n', " ")),
        };
        println!("{}: {word}", agent.name);
    }
    let failed = outcomes.iter().filter(|(.., outcome)| matches!(outcome, Outcome::Failed(_))).count();
    if failed > 0 {
        return Err(format!("{failed} of {} agents failed", outcomes.len()).into());
    }
    Ok(())
}
