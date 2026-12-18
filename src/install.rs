//! 설치기. 에이전트 설정 파일에 서버 하나를 등록하고, 써 넣은 명령으로 서버를 띄워 첫 질의까지 해 본다.
//!
//! `docs/design.md` 7절과 8절이다. 에이전트마다 따로 처리하고, 설정 파일에서는 우리 등록 하나만 바꾼다.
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

/// 에이전트에 등록하는 서버 이름. 구역 표시를 따로 두지 않는다. 이 이름의 등록 하나가 우리 구역이다.
const NAME: &str = env!("CARGO_PKG_NAME");
const ARGS: [&str; 1] = ["serve"];
/// 자체 점검이 부르는 질의 도구. 서버가 내놓는 이름과 같아야 한다.
const TOOL: &str = "find_symbol";
/// 설정 파일이 쓰는 사이에 바뀌면 새 내용에서 다시 시작하는 횟수.
const TRIES: usize = 5;
/// 자체 점검이 답 하나를 기다리는 한도. `초안` 이다.
const WAIT: Duration = Duration::from_secs(30);

/// 설정 파일의 꼴과, 그 안에서 서버 등록이 모인 자리.
pub enum Format {
    /// `servers` 는 서버 묶음 객체까지의 키다. `typed` 면 등록에 `"type": "stdio"` 를 적는다.
    Json { servers: &'static [&'static str], typed: bool },
    /// `servers` 는 서버 묶음 테이블까지의 키다.
    Toml { servers: &'static [&'static str] },
}

/// 지원하는 에이전트 하나. 에이전트를 늘리는 일은 `AGENTS` 에 줄을 더하는 것이다.
pub struct Agent {
    pub name: &'static str,
    /// 홈 아래의 설정 파일.
    file: &'static str,
    /// 홈 아래의 이 폴더가 있으면 이 에이전트를 쓰는 것으로 본다.
    marker: &'static str,
    /// 에이전트가 설정 자리를 옮길 때 읽는 환경 변수와, 그 폴더 아래의 설정 파일.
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
    // 아래 둘은 공개 문서의 형식대로 설정 파일 시험만 했다. 실제 에이전트가 이 등록으로 서버를 띄우는지는 `미확인` 이다.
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
    /// 설정 파일의 자리와, 있으면 이 에이전트를 쓰는 것으로 볼 폴더.
    fn place(&self, home: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> (PathBuf, PathBuf) {
        let moved = self.moved.and_then(|(name, file)| Some(PathBuf::from(var(name).filter(|dir| !dir.is_empty())?).join(file)));
        match moved {
            Some(config) => (config.clone(), config.parent().map(Path::to_path_buf).unwrap_or_default()),
            None => (home.join(self.file), home.join(self.marker)),
        }
    }

    /// 설정 파일의 자리. `var` 는 환경 변수를 읽는다.
    pub fn config(&self, home: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> PathBuf {
        self.place(home, var).0
    }
}

impl Format {
    /// 우리 등록만 넣거나(`command` 가 있을 때) 뺀 새 내용. 바꿀 것이 없으면 None 이다.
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

    /// 설정에 적힌 우리 등록의 실행 명령과 인자.
    fn registered(&self, text: &str) -> Option<(String, Vec<String>)> {
        let strings = |args: Vec<Option<&str>>| args.into_iter().map(|arg| arg.map(str::to_string)).collect::<Option<Vec<String>>>();
        match self {
            Format::Json { servers, .. } => {
                let root: Value = serde_json::from_str(text).ok()?;
                let entry = servers.iter().chain([&NAME]).try_fold(&root, |value, key| value.get(key))?;
                Some((entry["command"].as_str()?.to_string(), strings(entry["args"].as_array()?.iter().map(Value::as_str).collect())?))
            }
            Format::Toml { servers } => {
                let doc: DocumentMut = text.parse().ok()?;
                let entry = servers.iter().chain([&NAME]).try_fold(doc.as_table() as &dyn TableLike, |table, key| table.get(key)?.as_table_like())?;
                Some((entry.get("command")?.as_str()?.to_string(), strings(entry.get("args")?.as_array()?.iter().map(|arg| arg.as_str()).collect())?))
            }
        }
    }
}

/// JSON 객체의 멤버 하나. 자리는 글 안의 바이트 자리다.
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

/// `at` 에서 시작하는 값이 끝난 바로 뒤. serde_json 이 받아들인 글에만 쓴다. 꼴을 다시 확인하지 않는다.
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
            // 숫자, true, false, null 은 구분 기호 앞에서 끝난다.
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

/// `text[open]` 이 `{` 인 객체의 멤버들.
fn members(text: &str, open: usize) -> Vec<Member> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = blank(bytes, open + 1);
    while bytes[at] != b'}' {
        let name_end = value_end(bytes, at);
        let start = blank(bytes, blank(bytes, name_end) + 1);
        let end = value_end(bytes, start);
        found.push(Member { name: serde_json::from_str(&text[at..name_end]).expect("검증한 JSON 의 키다"), key: at, value: start..end });
        at = blank(bytes, end);
        if bytes[at] == b',' {
            at = blank(bytes, at + 1);
        }
    }
    found
}

/// `at` 이 있는 줄의 들여쓰기.
fn indent(text: &str, at: usize) -> &str {
    let line = &text[text[..at].rfind('\n').map_or(0, |end| end + 1)..at];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// 값을 글로 쓴다. `unit` 은 한 단계의 들여쓰기이고 `base` 는 값이 놓이는 줄의 들여쓰기다. `unit` 이 없으면 한 줄로 쓴다.
fn render(value: &Value, unit: Option<&str>, base: &str) -> String {
    let Some(unit) = unit else { return value.to_string() };
    let pretty = serde_json::to_string_pretty(value).expect("값을 글로 쓰는 일은 실패하지 않는다");
    let mut lines = pretty.lines();
    let mut out = lines.next().unwrap_or_default().to_string();
    // serde_json 은 한 단계를 공백 둘로 쓴다. 그 단계 수만큼 이 파일의 들여쓰기로 바꾼다.
    for line in lines {
        let body = line.trim_start_matches(' ');
        out += &format!("\n{base}{}{body}", unit.repeat((line.len() - body.len()) / 2));
    }
    out
}

/// `open` 에서 시작하는 객체의 끝에 멤버를 더하는 편집. 앞 멤버가 쓴 공백을 따라 쓴다.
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

/// 우리 등록을 뺀 나머지. 비게 된 묶음도 뺀다. 그 묶음을 우리가 만들었을 수 있어서다.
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

/// JSON 설정을 고친다. 파일 전체를 다시 쓰지 않고 우리 등록이 있는 자리만 바꿔 끼운다.
/// 전체를 다시 쓰면 남의 내용의 들여쓰기와 숫자 표기가 달라진다.
fn edit_json(text: &str, servers: &[&str], entry: Option<&Value>) -> Result<Option<String>, String> {
    let text = if text.trim().is_empty() { "{}" } else { text };
    let before: Value = serde_json::from_str(text).map_err(|error| format!("not valid JSON: {error}"))?;
    if !before.is_object() {
        return Err("the top level is not an object".into());
    }
    let bytes = text.as_bytes();
    let root = blank(bytes, 0);
    // 맨 바깥 멤버의 들여쓰기가 한 단계다. 한 줄로 쓴 파일이면 None 이다.
    let unit = match members(text, root).first() {
        Some(first) => text[root..first.key].rfind('\n').map(|end| &text[root + end + 1..first.key]),
        None => Some("  "),
    };
    let path: Vec<&str> = servers.iter().copied().chain([NAME]).collect();
    let (mut open, mut rest) = (root, &path[..]);
    let (range, piece) = loop {
        let (key, deeper) = rest.split_first().expect("길의 끝은 서버 이름이다");
        let all = members(text, open);
        // 같은 키가 여럿이면 읽는 쪽은 마지막 것을 쓴다.
        match (all.iter().rposition(|member| member.name == *key), entry) {
            (Some(at), _) if !deeper.is_empty() => {
                open = all[at].value.start;
                if bytes[open] != b'{' {
                    return Err(format!("`{key}` is not an object"));
                }
                rest = deeper;
            }
            (Some(at), Some(entry)) => {
                // 우리가 쓰는 항목이 모두 같으면 그대로 둔다. 에이전트나 사용자가 더한 항목은 건드리지 않는다.
                let now: Value = serde_json::from_str(&text[all[at].value.clone()]).expect("검증한 JSON 의 값이다");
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
                // 묶음이 없으면 남은 키만큼 감싸서 넣는다.
                let value = deeper.iter().rev().fold(entry.clone(), |inner, key| json!({ *key: inner }));
                break insertion(text, open, &all, key, &value, unit);
            }
            (None, None) => return Ok(None),
        }
    };
    let after = format!("{}{piece}{}", &text[..range.start], &text[range.end..]);
    // 고친 글을 다시 읽어 우리 등록 말고는 뜻이 그대로인지 본다. 자리를 잘못 짚은 편집을 파일에 쓰지 않으려는 것이다.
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

/// TOML 설정을 고친다. 고정된 테이블 이름이 우리 구역이다. 에이전트가 이 파일을 스스로 다시 쓰므로 주석 표시에 기대지 않는다.
/// 같은 테이블을 다르게 적은 꼴(`[mcp_servers."galpi"]`, 인라인 테이블, 점으로 이은 키)도 이미 있는 등록으로 본다.
fn edit_toml(text: &str, servers: &[&str], command: Option<&str>) -> Result<Option<String>, String> {
    // toml_edit 는 끝에 줄바꿈이 없는 글에 줄바꿈을 붙여서 쓴다. 붙여서 고치고, 쓴 글에서 다시 뗀다.
    let open_ended = !text.is_empty() && !text.ends_with('\n');
    let source = if open_ended { format!("{text}\n") } else { text.to_string() };
    // 오류의 전체 문구에는 설정 파일의 줄이 실린다. 토큰이 든 줄일 수 있어 요약만 쓴다.
    let mut doc: DocumentMut = source.parse().map_err(|error: toml_edit::TomlError| format!("not valid TOML: {}", error.message()))?;
    // 고치지 않고 다시 쓴 글이 원래와 다르면 우리 등록 밖의 바이트가 바뀐다. 줄바꿈이 CRLF 인 파일과,
    // 같은 윗 테이블 이름을 머리마다 다르게 적은 파일(`[a.x]` 와 `['a'.y]`)이 그렇다.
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
            // 우리가 쓰는 항목이 같으면 그대로 둔다. 에이전트가 이 등록 아래에 더한 항목(도구 승인 등)은 건드리지 않는다.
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

/// `target` 옆에 임시 파일을 쓴다. 권한은 `like` 를 따른다.
fn stage(target: &Path, like: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let staged = target.with_file_name(format!("{name}.{NAME}-{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    // 설정 파일에는 토큰이 들어 있을 수 있다. 따를 원본이 없으면 주인만 읽게 만든다.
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

/// 설정 파일 하나에서 우리 등록만 넣거나(`command` 가 있을 때) 뺀다. 파일이 바뀌었으면 true 다.
///
/// 처음 바꾸기 전에 원본을 옆에 보관하고, 임시 파일에 쓴 뒤 바꿔치기한다. 바꿔치기 직전에 다시 읽어 그 사이에 바뀌었으면 새 내용에서 다시 시작한다.
/// 다시 읽기와 바꿔치기 사이의 틈은 남는다(`docs/design.md` 8절).
/// `between` 은 임시 파일을 쓴 뒤 다시 읽기 전에 불린다. 시험이 그 사이에 다른 등록을 끼워 넣는 데 쓴다.
pub fn rewrite(config: &Path, format: &Format, command: Option<&str>, mut between: impl FnMut()) -> Result<bool, String> {
    // 링크로 둔 설정이면 링크가 가리키는 파일을 바꾼다. 링크를 보통 파일로 바꿔치기하지 않으려는 것이다.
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

/// 써 넣은 명령으로 띄운 서버. 표준 입출력으로 JSON 줄을 주고받는다.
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

/// 자체 점검(`docs/design.md` 7절). 설정 파일에 적힌 명령으로 `cwd` 에서 서버를 띄워 MCP 로 묻는다.
/// `symbol` 이 있으면 그 이름의 소스와 호출하는 곳 목록까지 받아야 통과다.
pub fn check(config: &Path, format: &Format, cwd: &Path, symbol: Option<&str>) -> Result<(), String> {
    // 방금 쓴 값을 기억해 두었다가 쓰지 않고 파일에서 다시 읽는다. 에이전트가 읽는 것이 이 파일이다.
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
    let stdout = BufReader::new(child.stdout.take().expect("출력을 이어 두었다"));
    std::thread::spawn(move || stdout.lines().map_while(Result::ok).for_each(|line| drop(send.send(line))));
    let mut served = Served { stdin: child.stdin.take().expect("입력을 이어 두었다"), child, lines, next: 0 };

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
    // 답의 첫 줄은 "worktree <폴더> @ <시점>" 이다. 다른 worktree 에 묶인 서버의 답은 이 프로젝트의 것이 아니다.
    let here = body.first().and_then(|line| line.strip_prefix("worktree ")?.rsplit_once(" @ ")).is_some_and(|(root, _)| Path::new(root) == cwd);
    // 소스 줄은 "<줄 번호>| <내용>" 이다.
    let sourced = body.iter().any(|line| line.split_once("| ").is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())));
    let answered = called["isError"] != true && here && sourced && body.iter().any(|line| line.starts_with("callers: "));
    if !answered {
        return Err(format!("the first query for `{symbol}` did not return its source: {}", body.iter().take(2).copied().collect::<Vec<_>>().join("; ")));
    }
    Ok(())
}

/// 색인을 만들고 첫 질의에 쓸 이름을 고른다. 한 파일에만 정의된 이름이어야 질의가 소스를 준다. 함수가 있으면 함수를 고른다.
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

/// 에이전트 하나의 결과.
enum Outcome {
    Changed,
    Same,
    Absent,
    Failed(String),
}

/// `galpi install` 과 `galpi uninstall`. `project` 는 지금 폴더가 든 git worktree 다. `only` 는 쉼표로 이은 에이전트 이름이다.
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
        // 색인은 한 번만 만든다. 만들지 못하면 등록한 에이전트 모두의 첫 질의가 실패한 것이다.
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
