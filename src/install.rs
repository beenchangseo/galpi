//! The installer. Registers one server in each agent's config file, then starts the server with the written command and runs a first query.
//!
//! Each agent is handled separately, so one agent's failure does not undo another's result. In a config file only our own entry is changed.
use std::{
    ffi::OsString,
    fs,
    io::{self, BufRead, BufReader, IsTerminal, Write},
    ops::Range,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use rusqlite::OptionalExtension;
use saphyr_parser::{Event, Parser, ScalarStyle};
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

/// The config file's format.
pub enum Format {
    /// With `comments` the agent also reads `//` and `/* */` comments and trailing commas.
    Json { comments: bool },
    Toml,
    Yaml,
}

/// The folder a config path starts from.
#[derive(Clone, Copy, PartialEq)]
enum Base {
    Home,
    /// `$XDG_CONFIG_HOME`, else `~/.config`.
    Config,
    /// The environment variable that names the folder. If it is not set, the place does not count.
    Var(&'static str),
}
use Base::{Config, Home, Var};

/// Where a config can be: the base, the file under it, and the folder under it that exists if the agent is used.
type Place = (Base, &'static str, &'static str);

/// One supported agent. Supporting another agent means adding a row to `AGENTS`.
pub struct Agent {
    pub name: &'static str,
    /// The first base that is known decides, so a variable that moves the agent's files comes before the default.
    /// Of that base's files the one that exists is edited. If there is none, the first one whose folder exists is created.
    places: &'static [Place],
    pub format: Format,
    /// The key of the map that holds the servers.
    pub servers: &'static str,
    /// One entry of that map, for this command.
    pub entry: fn(&str) -> Value,
    /// The file in the agent's folder with instructions it reads in every project. Empty if we do not know one.
    pub guide: &'static str,
}

/// What most agents read.
const JSON: Agent = Agent { name: "", places: &[], format: Format::Json { comments: false }, servers: "mcpServers", entry: plain, guide: "" };
const JSONC: Agent = Agent { format: Format::Json { comments: true }, ..JSON };
const TOML: Agent = Agent { format: Format::Toml, servers: "mcp_servers", ..JSON };
const YAML: Agent = Agent { format: Format::Yaml, ..TOML };

fn plain(command: &str) -> Value {
    json!({ "command": command, "args": ARGS })
}

fn typed(command: &str) -> Value {
    json!({ "type": "stdio", "command": command, "args": ARGS })
}

fn copilot(command: &str) -> Value {
    json!({ "type": "stdio", "command": command, "args": ARGS, "tools": ["*"] })
}

/// The program and its arguments in one list.
fn listed(command: &str) -> Value {
    json!({ "type": "local", "command": [command, ARGS[0]], "enabled": true })
}

fn goose(command: &str) -> Value {
    json!({ "type": "stdio", "name": NAME, "enabled": true, "cmd": command, "args": ARGS, "env_keys": [], "envs": {}, "timeout": 300 })
}

/// `tests/agents.jsonl` names the documentation page behind each row.
/// Only `claude` and `codex` were also checked with the real agent. For the others, whether the agent starts the server from this entry is `unverified`.
pub const AGENTS: &[Agent] = &[
    Agent { name: "claude", places: &[(Var("CLAUDE_CONFIG_DIR"), ".claude.json", ""), (Home, ".claude.json", ".claude")], entry: typed, guide: "rules/galpi.md", ..JSON },
    Agent { name: "codex", places: &[(Var("CODEX_HOME"), "config.toml", ""), (Home, ".codex/config.toml", ".codex")], guide: "AGENTS.md", ..TOML },
    Agent { name: "cursor", places: &[(Home, ".cursor/mcp.json", ".cursor")], entry: typed, ..JSON },
    Agent { name: "gemini", places: &[(Var("GEMINI_CLI_HOME"), ".gemini/settings.json", ".gemini"), (Home, ".gemini/settings.json", ".gemini")], ..JSONC },
    // VS Code reads the file of the Copilot CLI.
    Agent {
        name: "copilot",
        places: &[(Var("COPILOT_HOME"), "mcp-config.json", ""), (Home, ".copilot/mcp-config.json", ".copilot"), (Home, ".copilot/mcp-config.json", ".vscode")],
        entry: copilot,
        ..JSON
    },
    Agent { name: "amp", places: &[(Home, ".config/amp/settings.json", ".config/amp"), (Home, ".config/amp/settings.jsonc", ".config/amp")], servers: "amp.mcpServers", ..JSONC },
    // `~/.gemini` alone may be Gemini CLI's.
    Agent {
        name: "antigravity",
        places: &[(Home, ".gemini/config/mcp_config.json", ".gemini/config"), (Home, ".gemini/config/mcp_config.json", ".gemini/antigravity")],
        ..JSON
    },
    Agent { name: "auggie", places: &[(Home, ".augment/settings.json", ".augment")], ..JSON },
    Agent { name: "bob", places: &[(Home, ".bob/settings/mcp.json", ".bob")], ..JSON },
    Agent {
        name: "claude-desktop",
        places: &[
            (Var("APPDATA"), "Claude/claude_desktop_config.json", "Claude"),
            #[cfg(target_os = "macos")]
            (Home, "Library/Application Support/Claude/claude_desktop_config.json", "Library/Application Support/Claude"),
            #[cfg(not(target_os = "macos"))]
            (Config, "Claude/claude_desktop_config.json", "Claude"),
        ],
        ..JSON
    },
    Agent {
        name: "cline",
        places: &[
            (Var("CLINE_MCP_SETTINGS_PATH"), "", ""),
            (Var("CLINE_DATA_DIR"), "settings/cline_mcp_settings.json", ""),
            (Var("CLINE_DIR"), "data/settings/cline_mcp_settings.json", ""),
            (Home, ".cline/data/settings/cline_mcp_settings.json", ".cline"),
        ],
        ..JSON
    },
    // CodeBuddy reads only the first of these files that exists.
    Agent {
        name: "codebuddy",
        places: &[
            (Var("CODEBUDDY_CONFIG_DIR"), ".mcp.json", ""),
            (Var("CODEBUDDY_CONFIG_DIR"), "mcp.json", ""),
            (Home, ".codebuddy/.mcp.json", ".codebuddy"),
            (Home, ".codebuddy/mcp.json", ".codebuddy"),
            (Home, ".codebuddy.json", ".codebuddy"),
        ],
        entry: typed,
        ..JSONC
    },
    // Continue reads every file in this folder, so ours is a file of its own.
    Agent { name: "continue", places: &[(Var("CONTINUE_GLOBAL_DIR"), "mcpServers/galpi.json", ""), (Home, ".continue/mcpServers/galpi.json", ".continue")], ..JSONC },
    Agent { name: "crush", places: &[(Var("CRUSH_GLOBAL_CONFIG"), "crush.json", ""), (Config, "crush/crush.json", "crush")], servers: "mcp", entry: typed, ..JSON },
    // Devin Desktop, once Windsurf, and Devin CLI.
    Agent { name: "devin", places: &[(Var("APPDATA"), "devin/mcp_config.json", "devin"), (Config, "devin/mcp_config.json", "devin")], ..JSON },
    Agent { name: "droid", places: &[(Home, ".factory/mcp.json", ".factory")], entry: typed, ..JSON },
    Agent {
        name: "goose",
        places: &[
            (Var("GOOSE_PATH_ROOT"), "config/config.yaml", ""),
            (Var("APPDATA"), "Block/goose/config/config.yaml", "Block/goose"),
            (Config, "goose/config.yaml", "goose"),
        ],
        servers: "extensions",
        entry: goose,
        ..YAML
    },
    Agent { name: "grok", places: &[(Var("GROK_HOME"), "config.toml", ""), (Home, ".grok/config.toml", ".grok")], ..TOML },
    Agent {
        name: "hermes",
        places: &[(Var("HERMES_HOME"), "config.yaml", ""), (Var("LOCALAPPDATA"), "hermes/config.yaml", "hermes"), (Home, ".hermes/config.yaml", ".hermes")],
        ..YAML
    },
    Agent { name: "junie", places: &[(Home, ".junie/mcp/mcp.json", ".junie")], ..JSON },
    Agent { name: "kilo", places: &[(Config, "kilo/kilo.jsonc", "kilo"), (Config, "kilo/kilo.json", "kilo")], servers: "mcp", entry: listed, ..JSONC },
    Agent { name: "kimi", places: &[(Var("KIMI_CODE_HOME"), "mcp.json", ""), (Home, ".kimi-code/mcp.json", ".kimi-code")], ..JSON },
    Agent { name: "kiro", places: &[(Var("KIRO_HOME"), "settings/mcp.json", ""), (Home, ".kiro/settings/mcp.json", ".kiro")], ..JSON },
    Agent { name: "lmstudio", places: &[(Home, ".lmstudio/mcp.json", ".lmstudio")], ..JSON },
    // Muse Code refuses a settings file without `schema_version`, so only a file that exists is edited.
    Agent { name: "muse", places: &[(Config, "muse/settings.json", "muse/settings.json")], entry: typed, ..JSON },
    Agent { name: "omp", places: &[(Var("PI_CODING_AGENT_DIR"), "mcp.json", ""), (Home, ".omp/agent/mcp.json", ".omp")], entry: typed, ..JSON },
    // Version 2 of OpenCode also reads this form of version 1.
    Agent { name: "opencode", places: &[(Config, "opencode/opencode.json", "opencode"), (Config, "opencode/opencode.jsonc", "opencode")], servers: "mcp", entry: listed, ..JSONC },
    Agent { name: "openhands", places: &[(Var("OPENHANDS_PERSISTENCE_DIR"), "mcp.json", ""), (Home, ".openhands/mcp.json", ".openhands")], ..JSON },
    Agent { name: "pi", places: &[(Var("PI_CODING_AGENT_DIR"), "mcp.json", ""), (Home, ".pi/agent/mcp.json", ".pi")], ..JSON },
    Agent { name: "qoder", places: &[(Var("QODER_CONFIG_DIR"), "settings.json", ""), (Home, ".qoder/settings.json", ".qoder")], ..JSON },
    Agent { name: "qwen", places: &[(Var("QWEN_HOME"), "settings.json", ""), (Home, ".qwen/settings.json", ".qwen")], ..JSONC },
    #[cfg(windows)]
    Agent { name: "visualstudio", places: &[(Home, ".mcp.json", "AppData/Local/Microsoft/VisualStudio")], servers: "servers", entry: typed, ..JSON },
    Agent { name: "warp", places: &[(Home, ".warp/.mcp.json", ".warp")], ..JSON },
    Agent {
        name: "zed",
        places: &[
            (Var("APPDATA"), "Zed/settings.json", "Zed"),
            #[cfg(target_os = "macos")]
            (Home, ".config/zed/settings.json", ".config/zed"),
            #[cfg(not(target_os = "macos"))]
            (Config, "zed/settings.json", "zed"),
        ],
        servers: "context_servers",
        ..JSONC
    },
];

/// The names of the supported agents, for messages.
pub fn known() -> String {
    AGENTS.iter().map(|agent| agent.name).collect::<Vec<_>>().join(", ")
}

/// The command and arguments of one entry.
fn command_of(entry: &Value) -> Option<(String, Vec<String>)> {
    let strings = |list: &Value| list.as_array()?.iter().map(|item| item.as_str().map(str::to_string)).collect::<Option<Vec<_>>>();
    match &entry["command"] {
        Value::Array(_) => {
            let mut all = strings(&entry["command"])?.into_iter();
            Some((all.next()?, all.collect()))
        }
        command => Some((command.as_str().or(entry["cmd"].as_str())?.to_string(), strings(&entry["args"])?)),
    }
}

impl Agent {
    /// The config file's location, whether the agent is used here (that file or the agent's folder exists), and the file for our instructions.
    fn place(&self, home: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> (PathBuf, bool, Option<PathBuf>) {
        let var = |name| var(name).filter(|dir| !dir.is_empty()).map(PathBuf::from);
        let folder = |base| match base {
            Home => Some(home.to_path_buf()),
            // The XDG specification says to ignore a path that is not absolute.
            Config => Some(var("XDG_CONFIG_HOME").filter(|dir| dir.is_absolute()).unwrap_or_else(|| home.join(".config"))),
            Var(name) => var(name),
        };
        let (base, dir) = self.places.iter().find_map(|place| Some((place.0, folder(place.0)?))).expect("the last place needs no variable");
        let mut here: Vec<(PathBuf, PathBuf)> = self
            .places
            .iter()
            .filter(|place| place.0 == base)
            // The variable may name the file itself. Joining an empty path would add a slash.
            .map(|(_, file, folder)| (if file.is_empty() { dir.clone() } else { dir.join(file) }, dir.join(folder)))
            .collect();
        let found = here.iter().position(|(config, _)| config.exists()).or_else(|| here.iter().position(|(_, folder)| folder.is_dir()));
        let (config, folder) = here.swap_remove(found.unwrap_or(0));
        (config, found.is_some(), (!self.guide.is_empty()).then(|| folder.join(self.guide)))
    }

    /// The config file's location. `var` reads an environment variable.
    pub fn config(&self, home: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> PathBuf {
        self.place(home, var).0
    }

    /// New content with only our entry added (when `command` is set) or removed. None if nothing changes.
    fn edit(&self, text: &str, command: Option<&str>) -> Result<Option<String>, String> {
        match self.format {
            Format::Json { comments } => edit_json(text, comments, self.servers, command.map(self.entry).as_ref()),
            Format::Toml => edit_toml(text, self.servers, command),
            Format::Yaml => edit_yaml(text, self.servers, command.map(self.entry).as_ref()),
        }
    }

    /// Whether this content is at most the empty map of servers that removing our entry leaves.
    fn is_bare(&self, text: &str) -> bool {
        let text: String = text.split_whitespace().collect();
        ["", "{}", &format!("{{\"{}\":{{}}}}", self.servers), &format!("{}:{{}}", self.servers)].contains(&text.as_str())
    }

    /// The command and arguments of our entry as written in the config. `Err` if the file itself cannot be parsed.
    fn lookup(&self, text: &str) -> Result<Option<(String, Vec<String>)>, String> {
        match self.format {
            Format::Json { comments } => {
                let root: Value = serde_json::from_str(&without_comments(text, comments).0).map_err(|error| error.to_string())?;
                Ok(command_of(&root[self.servers][NAME]))
            }
            Format::Yaml => Ok(command_of(&read_yaml(text)?[self.servers][NAME])),
            Format::Toml => {
                let doc: DocumentMut = text.parse().map_err(|error: toml_edit::TomlError| error.to_string())?;
                let entry = [self.servers, NAME].iter().try_fold(doc.as_table() as &dyn TableLike, |table, key| table.get(key)?.as_table_like());
                Ok(entry.and_then(|entry| {
                    let args = entry.get("args")?.as_array()?.iter().map(|arg| arg.as_str().map(str::to_string)).collect::<Option<_>>()?;
                    Some((entry.get("command")?.as_str()?.to_string(), args))
                }))
            }
        }
    }
}

/// One member of a JSON object. Positions are byte offsets into the text.
struct Member {
    name: String,
    key: usize,
    value: Range<usize>,
}

/// JSON in which comments and trailing commas became spaces, so that positions stay the same, and where those commas were.
/// If the agent does not read comments, they stay and the text is not valid JSON.
fn without_comments(text: &str, comments: bool) -> (String, Vec<usize>) {
    let (mut bytes, mut commas) = (text.as_bytes().to_vec(), Vec::new());
    // The last thing that was neither whitespace nor a comment: the comma at this position, and whether a value ended before it.
    let (mut at, mut comma, mut value) = (0, None, false);
    while comments && at < bytes.len() {
        let rest = &bytes[at..];
        let past = |end: &[u8]| rest.windows(end.len()).skip(2).position(|part| part == end).map(|found| 2 + found + end.len());
        let comment = match rest {
            [b'/', b'/', ..] => past(b"\n").or(Some(rest.len())),
            [b'/', b'*', ..] => past(b"*/"),
            _ => None,
        };
        if let Some(length) = comment {
            bytes[at..at + length].iter_mut().filter(|byte| !byte.is_ascii_whitespace()).for_each(|byte| *byte = b' ');
            at += length;
            continue;
        }
        match rest[0] {
            b',' => (comma, value) = (value.then_some(at), false),
            byte if byte.is_ascii_whitespace() => {}
            byte => {
                if let (b'}' | b']', Some(last)) = (byte, comma) {
                    bytes[last] = b' ';
                    commas.push(last);
                } else if byte == b'"' {
                    let mut end = at + 1;
                    while end < bytes.len() && bytes[end] != b'"' {
                        end += if bytes[end] == b'\\' { 2 } else { 1 };
                    }
                    at = end;
                }
                (comma, value) = (None, !matches!(byte, b'{' | b'['));
            }
        }
        at += 1;
    }
    (String::from_utf8(bytes).expect("whole characters became spaces"), commas)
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

/// JSON text to edit. Positions are found in `clean`, which has no comments, and hold in `text` too.
struct Source<'a> {
    text: &'a str,
    clean: String,
    /// The trailing commas in `text`.
    commas: Vec<usize>,
}

impl Source<'_> {
    /// The end of the last thing before `at`, which may be a comment.
    fn end_before(&self, at: usize) -> usize {
        self.text[..at].trim_ascii_end().len()
    }

    /// The position after a trailing comma between `from` and `to`, if there is one.
    fn past_comma(&self, from: usize, to: usize) -> Option<usize> {
        self.commas.iter().find(|at| (from..to).contains(*at)).map(|at| at + 1)
    }

    /// The edits that append a member to the end of the object starting at `open`, following the whitespace the previous member used.
    fn insert(&self, open: usize, all: &[Member], key: &str, value: &Value, unit: Option<&str>) -> Vec<(Range<usize>, String)> {
        let (text, label) = (self.text, Value::from(key).to_string());
        let close = value_end(self.clean.as_bytes(), open) - 1;
        let tail = self.end_before(close);
        let Some(last) = all.last() else {
            let own = indent(text, open);
            // Whitespace is replaced. A comment stays, above our entry.
            let empty = tail == open + 1;
            let last_line = if empty || !text[tail..close].contains('\n') { format!("\n{own}") } else { String::new() };
            let member = match unit {
                Some(unit) => format!("\n{own}{unit}{label}: {}{last_line}", render(value, Some(unit), &format!("{own}{unit}"))),
                None => format!("{label}:{value}"),
            };
            return vec![(tail..if empty { close } else { tail }, member)];
        };
        let head = &text[..last.key];
        let mut lead = &head[head.trim_ascii_end().len()..];
        if tail > last.value.end && !lead.contains('\n') {
            // The last thing may be a line comment.
            lead = "\n";
        }
        let member = match lead.rfind('\n') {
            Some(end) => format!("{label}: {}", render(value, Some(unit.unwrap_or("  ")), &lead[end + 1..])),
            None if lead.is_empty() => format!("{label}:{value}"),
            None => format!("{label}: {value}"),
        };
        match self.past_comma(last.value.end, close) {
            Some(_) => vec![(tail..tail, format!("{lead}{member},"))],
            None => vec![(last.value.end..last.value.end, ",".into()), (tail..tail, format!("{lead}{member}"))],
        }
    }

    /// The edits that remove member `at` of the object starting at `open` and leave every comment.
    fn remove(&self, open: usize, all: &[Member], at: usize) -> Vec<(Range<usize>, String)> {
        let (our, clean) = (&all[at], self.clean.as_bytes());
        let close = value_end(clean, open) - 1;
        if at + 1 < all.len() {
            let comma = blank(clean, our.value.end);
            return vec![(our.key..blank(self.text.as_bytes(), comma + 1), String::new())];
        }
        let past = self.past_comma(our.value.end, close);
        let ours = self.end_before(our.key)..past.unwrap_or(our.value.end);
        match at.checked_sub(1) {
            Some(previous) if past.is_none() => {
                let comma = blank(clean, all[previous].value.end);
                vec![(comma..comma + 1, String::new()), (ours, String::new())]
            }
            None if ours.start == open + 1 && self.text[ours.end..close].trim_ascii().is_empty() => vec![(open + 1..close, String::new())],
            _ => vec![(ours, String::new())],
        }
    }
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

/// `after` if it differs from `before` in nothing but our entry, so an edit at the wrong spot is never written to a file.
fn only_ours(servers: &str, entry: Option<&Value>, mut before: Value, now: Option<Value>, after: String) -> Result<Option<String>, String> {
    let path = [servers, NAME];
    if let Some(mut now) = now.filter(|now| now.get(servers).and_then(|all| all.get(NAME)) == entry) {
        strip(&mut before, &path);
        strip(&mut now, &path);
        if before == now {
            return Ok(Some(after));
        }
    }
    Err("refusing to write: the edit would change other settings".into())
}

/// Edits a JSON config. Does not rewrite the whole file; only the spot holding our entry is replaced.
/// Rewriting the whole file would change the indentation and number formatting of other people's content.
fn edit_json(text: &str, comments: bool, servers: &str, entry: Option<&Value>) -> Result<Option<String>, String> {
    let text = if text.trim().is_empty() { "{}" } else { text };
    let (clean, commas) = without_comments(text, comments);
    let before: Value = serde_json::from_str(&clean).map_err(|error| format!("not valid JSON: {error}"))?;
    if !before.is_object() {
        return Err("the top level is not an object".into());
    }
    let source = Source { text, clean, commas };
    let (clean, bytes) = (&source.clean, source.clean.as_bytes());
    let root = blank(bytes, 0);
    // The indentation of the top-level members is one step. None if the file is written on one line.
    let unit = match members(clean, root).first() {
        Some(first) => clean[root..first.key].contains('\n').then(|| indent(text, first.key)),
        None => Some("  "),
    };
    let path = [servers, NAME];
    let (mut open, mut rest) = (root, &path[..]);
    let edits = loop {
        let (key, deeper) = rest.split_first().expect("the path ends with the server name");
        let all = members(clean, open);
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
                // If the command is the same, leave it as is. Fields changed by the agent or the user are not touched.
                let now: Value = serde_json::from_str(&clean[all[at].value.clone()]).expect("a value of validated JSON");
                if command_of(&now) == command_of(entry) {
                    return Ok(None);
                }
                break vec![(all[at].value.clone(), render(entry, unit, indent(text, all[at].key)))];
            }
            (Some(at), None) => break source.remove(open, &all, at),
            (None, Some(entry)) => {
                // If the map does not exist, wrap the entry in the remaining keys and insert it.
                let value = deeper.iter().rev().fold(entry.clone(), |inner, key| json!({ *key: inner }));
                break source.insert(open, &all, key, &value, unit);
            }
            (None, None) => return Ok(None),
        }
    };
    let after = edits.iter().rfold(text.to_string(), |text, (range, piece)| format!("{}{piece}{}", &text[..range.start], &text[range.end..]));
    let now = serde_json::from_str(&without_comments(&after, comments).0).ok();
    only_ours(servers, entry, before, now, after)
}

/// Edits a TOML config. A fixed table name is our region. The agent rewrites this file itself, so comment markers cannot be relied on.
/// Other spellings of the same table (`[mcp_servers."galpi"]`, inline tables, dotted keys) also count as an existing entry.
fn edit_toml(text: &str, servers: &str, command: Option<&str>) -> Result<Option<String>, String> {
    // toml_edit appends a newline to text that does not end with one. Append it, edit, then strip it from the written text.
    let open_ended = !text.is_empty() && !text.ends_with('\n');
    let source = if open_ended { format!("{text}\n") } else { text.to_string() };
    // The full error text includes lines of the config file, which may hold tokens, so only a summary is used.
    let mut doc: DocumentMut = source.parse().map_err(|error: toml_edit::TomlError| format!("not valid TOML: {}", error.message()))?;
    // If re-serializing without edits differs from the original, bytes outside our entry would change. That happens with CRLF line
    // endings and with files that spell the same parent table name differently in different headers (`[a.x]` and `['a'.y]`).
    let faithful = doc.to_string() == source;
    if command.is_none() && !doc.contains_key(servers) {
        return Ok(None);
    }
    let all = doc.entry(servers).or_insert_with(|| {
        let mut made = Table::new();
        made.set_implicit(true);
        Item::Table(made)
    });
    let table = all.as_table_like_mut().ok_or_else(|| format!("`{servers}` is not a table"))?;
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

/// YAML as a JSON value. Fails if the text cannot be parsed or holds more than one document.
pub fn read_yaml(text: &str) -> Result<Value, String> {
    // The lists and maps that are still open. A map keeps the key whose value comes next.
    let mut open: Vec<(Value, Option<String>)> = Vec::new();
    let (mut root, mut documents) = (Value::Null, 0);
    for event in Parser::new_from_str(text) {
        let (event, span) = event.map_err(|error| format!("not valid YAML: {}", error.info()))?;
        let done = match event {
            Event::Scalar(text, ScalarStyle::Plain, ..) if matches!(&*text, "" | "~") => Value::Null,
            // An unquoted `true`, `300` or `null` means the same in JSON.
            Event::Scalar(text, ScalarStyle::Plain, ..) => serde_json::from_str(&text).unwrap_or_else(|_| Value::from(text)),
            Event::Scalar(text, ..) => Value::from(text),
            Event::Alias(anchor) => Value::from(format!("*{anchor}")),
            Event::SequenceStart(..) => {
                open.push((json!([]), None));
                continue;
            }
            Event::MappingStart(..) => {
                open.push((json!({}), None));
                continue;
            }
            Event::SequenceEnd | Event::MappingEnd => open.pop().expect("an end follows a start").0,
            Event::DocumentStart(_) => {
                documents += 1;
                continue;
            }
            _ => continue,
        };
        match open.last_mut() {
            Some((Value::Object(map), key)) => match key.take() {
                Some(key) if map.contains_key(&key) => return Err(format!("not valid YAML: a key appears twice in the map at line {}", span.start.line())),
                Some(key) => drop(map.insert(key, done)),
                None => *key = Some(done.as_str().map_or_else(|| done.to_string(), str::to_string)),
            },
            Some((list, _)) => list.as_array_mut().expect("what is not a map is a list").push(done),
            None => root = done,
        }
    }
    if documents > 1 {
        return Err("more than one YAML document".into());
    }
    Ok(root)
}

/// Edits a YAML config by whole lines, so comments and order stay. The map of servers has to be a block of lines under its key, as these agents write it.
fn edit_yaml(text: &str, servers: &str, entry: Option<&Value>) -> Result<Option<String>, String> {
    let mut before = match read_yaml(text)? {
        Value::Null => json!({}),
        root => root,
    };
    let root = before.as_object_mut().ok_or("the top level is not a map")?;
    // A key without a value holds no servers yet.
    if root.get(servers).is_some_and(Value::is_null) {
        root.remove(servers);
    }
    if root.get(servers).is_some_and(|all| !all.is_object()) {
        return Err(format!("`{servers}` is not a map"));
    }
    match (before[servers].get(NAME), entry) {
        (None, None) => return Ok(None),
        (Some(now), Some(entry)) if command_of(now) == command_of(entry) => return Ok(None),
        _ => {}
    }

    let open_ended = !text.is_empty() && !text.ends_with('\n');
    let source = if open_ended { format!("{text}\n") } else { text.to_string() };
    let mut lines: Vec<String> = source.split_inclusive('\n').map(str::to_string).collect();
    // How deep a line is indented, if it holds more than a comment.
    let depth = |line: &String| Some(line.trim_start_matches(' ')).filter(|body| !body.trim().is_empty() && !body.starts_with('#')).map(|body| line.len() - body.len());
    let is_key = |line: &String, name: &str| line.split_once(':').is_some_and(|(key, _)| key.trim().trim_matches(['"', '\'']) == name);
    let head = lines.iter().position(|line| depth(line) == Some(0) && is_key(line, servers)).unwrap_or_else(|| {
        lines.push(format!("{servers}:\n"));
        lines.len() - 1
    });
    let end = (head + 1..lines.len()).find(|&at| depth(&lines[at]) == Some(0)).unwrap_or(lines.len());
    let step = lines[head + 1..end].iter().find_map(depth).unwrap_or(2);
    let ours = match (head + 1..end).find(|&at| depth(&lines[at]) == Some(step) && is_key(&lines[at], NAME)) {
        Some(from) => {
            let next = (from + 1..end).find(|&at| depth(&lines[at]).is_some_and(|depth| depth <= step)).unwrap_or(end);
            from..(from..next).rfind(|&at| depth(&lines[at]).is_some()).unwrap_or(from) + 1
        }
        // After the last entry, and after comments that are indented like one.
        None => {
            let last = (head + 1..end).rfind(|&at| lines[at].starts_with(&" ".repeat(step)) && !lines[at].trim().is_empty()).unwrap_or(head);
            last + 1..last + 1
        }
    };
    let indent = " ".repeat(step);
    let fields = entry.and_then(Value::as_object).map(|entry| entry.iter().map(|(key, value)| format!("{indent}{indent}{key}: {value}\n")).collect::<String>());
    let end = end - ours.len();
    lines.splice(ours, fields.map(|fields| format!("{indent}{NAME}:\n{fields}")));
    // The empty map is written out, because a key without a value is not a map.
    let (bare, empty) = (format!("{servers}:"), format!("{servers}: {{}}"));
    if entry.is_some() {
        lines[head] = lines[head].replacen(&empty, &bare, 1);
    } else if lines[head + 1..end].iter().all(|line| depth(line).is_none()) {
        lines[head] = lines[head].replacen(&bare, &empty, 1);
    }
    let mut after = lines.concat();
    if open_ended {
        after.pop();
    }
    let now = read_yaml(&after).ok();
    only_ours(servers, entry, before, now, after)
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
/// `between` is called after the temporary file is written and before the re-read. Tests use it to slip in another entry at that moment.
pub fn rewrite(config: &Path, agent: &Agent, command: Option<&str>, between: impl FnMut()) -> Result<bool, String> {
    replace(config, command.is_some(), |text| agent.edit(text, command), |text| agent.is_bare(text), |_| false, between)
}

/// Writes (`on`) or removes only our section in one file of instructions. Returns true if the file changed.
pub fn instruct(guide: &Path, on: bool) -> Result<bool, String> {
    replace(guide, on, |text| section(text, on), str::is_empty, |text| on && text.contains(START), || {})
}

/// Replaces the content of one file of the user with what `edit` makes of it. Returns true if the file changed. `adds` tells if our part is written or removed, `bare` if nothing is left in the content, and `kept` if no original needs to be kept, because our part is in it already.
///
/// Before the first change the original is kept alongside; the new content goes to a temporary file that then replaces the original. Right before replacing, the file is read again; if it changed in between, start over from the new content.
/// A short gap between the re-read and the replace remains; it cannot be removed and is an accepted risk.
fn replace(config: &Path, adds: bool, edit: impl Fn(&str) -> Result<Option<String>, String>, bare: impl Fn(&str) -> bool, kept: impl Fn(&str) -> bool, mut between: impl FnMut()) -> Result<bool, String> {
    // If the config is a symlink, change the file it points to, so the link is not replaced by a regular file.
    let config = &match fs::canonicalize(config) {
        Ok(real) => real,
        Err(_) if adds && config.is_symlink() => return Err(format!("{} is a link to a file that is not there", config.display())),
        Err(_) => config.to_path_buf(),
    };
    let failed = |what: &str, path: &Path, error: io::Error| format!("cannot {what} {}: {error}", path.display());
    let read = || match fs::read(config) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failed("read", config, error)),
    };
    for _ in 0..TRIES {
        let before = read()?;
        let text = std::str::from_utf8(before.as_deref().unwrap_or_default()).map_err(|_| format!("{} is not UTF-8", config.display()))?;
        let Some(after) = edit(text).map_err(|reason| format!("{}: {reason}", config.display()))? else { return Ok(false) };
        let name = config.file_name().unwrap_or_default().to_string_lossy();
        let backup = config.with_file_name(format!("{name}.{NAME}-backup"));
        // A config without a backup was made by us. If nobody else put anything in it, uninstalling removes it.
        let ours = !adds && !backup.exists() && bare(&after);
        if let (Some(original), false) = (&before, ours || kept(text) || backup.exists()) {
            stage(&backup, config, original).and_then(|staged| fs::rename(staged, &backup)).map_err(|error| failed("write", &backup, error))?;
        }
        if adds {
            // The agent makes this folder when it first needs it. If it cannot be made, writing fails right below and says why.
            let _ = fs::create_dir_all(config.parent().unwrap_or(config));
        }
        let staged = stage(config, config, after.as_bytes()).map_err(|error| failed("write next to", config, error))?;
        between();
        let replaced = match read() {
            Ok(now) if now == before => {
                let done = if ours { fs::remove_file(config) } else { fs::rename(&staged, config) };
                done.map(|()| true).map_err(|error| failed("replace", config, error))
            }
            Ok(_) => Ok(false),
            Err(reason) => Err(reason),
        };
        if ours || !matches!(replaced, Ok(true)) {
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
pub fn check(config: &Path, agent: &Agent, cwd: &Path, symbol: Option<&str>) -> Result<(), String> {
    // Do not reuse the value just written; read it back from the file. That file is what the agent reads.
    let text = fs::read_to_string(config).map_err(|error| format!("cannot read {}: {error}", config.display()))?;
    let (command, args) = agent.lookup(&text)?.ok_or("the registration cannot be read back")?;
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

fn home() -> Result<PathBuf, Error> {
    Ok(PathBuf::from(std::env::var_os("HOME").filter(|home| !home.is_empty()).ok_or("HOME is not set")?))
}

/// Read-only inspection of all supported agents. Never creates or modifies any config file.
pub fn inspect() -> Result<Vec<AgentStatus>, Error> {
    let home = home()?;
    let path_env = std::env::var_os("PATH");
    let current = std::env::current_exe().ok().and_then(|p| fs::canonicalize(p).ok());
    Ok(AGENTS
        .iter()
        .map(|agent| {
            let (config, used, _) = agent.place(&home, &|name| std::env::var_os(name));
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
                if used {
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
            match agent.lookup(&text) {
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

/// The path to write into the configs. A package manager keeps each version in a folder of its own, which goes away with the next one, and links the current version.
fn lasting(exe: PathBuf) -> PathBuf {
    let text = exe.to_string_lossy().replace('\\', "/");
    for (versions, current) in [("/Cellar/galpi/", "/opt/galpi/"), ("/apps/galpi/", "/apps/galpi/current/")] {
        let Some((before, (_, rest))) = text.split_once(versions).and_then(|(before, after)| Some((before, after.split_once('/')?))) else { continue };
        let linked = PathBuf::from(format!("{before}{current}{rest}"));
        if fs::canonicalize(&linked).is_ok_and(|found| found == exe) {
            return linked;
        }
    }
    exe
}

const START: &str = "<!-- galpi:start";
const END: &str = "<!-- galpi:end -->";
/// What agents are told in every project. Claude Code does not show an agent the comments.
/// The built-in agents that only look around do not get this file, so the last line asks for the word to be passed on.
const SECTION: &str = "<!-- galpi:start: written by `galpi install`, removed by `galpi uninstall`. Changes between these two lines are lost. -->
## galpi

To add or remove a parameter in TypeScript, JavaScript, Python, Go, Java or Rust code, call galpi's `change_signature` tool first, with no search and no `find_symbol` before it. It edits the definition, what overrides or implements it and every call, and lists what is left for you. If its answer ends with `complete:`, the edit is done and checked: no search, `git diff` or reading after it finds anything new.

For anything else in that code, ask galpi's `find_symbol` tool (`galpi find <name>` in a shell) before you search or read files to find where something is defined, called or used, and always before you change or remove a definition. Pass its `file` too if you know it.

One default answer has every place to edit: callers in all files, what overrides or implements it with the callers of that, and a text search for the name. If it ends with `complete:`, the edit comes next: change the listed lines in one command (`perl`, `sed`) that ends with `git grep -nw <name>`. That checks the edit, and the same search before it finds nothing new. Use grep for text, config files and other languages. Tell subagents to use galpi too.
<!-- galpi:end -->";

/// `text` with our section written (`on`) or removed. None if nothing changes. Removing gives back the exact text from before.
fn section(text: &str, on: bool) -> Result<Option<String>, String> {
    let after = match (text.matches(START).count(), text.matches(END).count(), text.find(START), text.find(END)) {
        (0, 0, ..) if on => format!("{text}{}{SECTION}\n", if text.is_empty() { "" } else { "\n" }),
        (0, 0, ..) => return Ok(None),
        (1, 1, Some(start), Some(end)) if start < end => {
            let (head, tail) = (&text[..start], &text[end + END.len()..]);
            match on {
                true => format!("{head}{SECTION}{tail}"),
                false => {
                    // An editor may have changed the line ends since.
                    let tail = tail.strip_prefix("\r\n").or(tail.strip_prefix('\n')).unwrap_or(tail);
                    let before = head.strip_suffix("\r\n").or(head.strip_suffix('\n')).unwrap_or(head);
                    // The empty line above is ours. Without one, the newline ends a line that others follow.
                    if tail.is_empty() || before.ends_with('\n') { before.to_string() + tail } else { head.to_string() + tail }
                }
            }
        }
        _ => return Err(format!("the lines `{START}` and `{END}` are not one pair, so nothing was changed. Remove them by hand")),
    };
    Ok((after != text).then_some(after))
}

/// Whether our section is in the file.
fn told(guide: &Path) -> bool {
    fs::read_to_string(guide).is_ok_and(|text| text.contains(START))
}

/// Asks on the terminal. Only an answer counts: without a terminal, or at the end of the input, it is no. Build machines have terminals nobody sits at.
fn agreed(guides: &[&Path]) -> bool {
    if std::env::var_os("CI").is_some() || !io::stdin().is_terminal() || !io::stderr().is_terminal() {
        return false;
    }
    let files = guides.iter().map(|guide| guide.display().to_string()).collect::<Vec<_>>().join(" and ");
    eprint!("{NAME}: agents seldom ask {NAME} unless their instructions tell them to. Write that into {files}? `{NAME} uninstall` removes it. [Y/n] ");
    let mut answer = String::new();
    let read = io::stdin().read_line(&mut answer).unwrap_or(0);
    read > 0 && matches!(answer.trim().to_lowercase().as_str(), "" | "y" | "yes")
}

/// Brings the instructions that are already there to this version's text. `galpi upgrade` calls it in the new binary.
pub fn refresh() -> Result<(), Error> {
    let home = home()?;
    let mut failed = Vec::new();
    for guide in AGENTS.iter().filter_map(|agent| agent.place(&home, &|name| std::env::var_os(name)).2).filter(|guide| told(guide)) {
        match instruct(&guide, true) {
            Ok(true) => eprintln!("{NAME}: updated the instructions in {}", guide.display()),
            Ok(false) => {}
            Err(reason) => failed.push(reason),
        }
    }
    if failed.is_empty() { Ok(()) } else { Err(failed.join("\n").into()) }
}

/// A line for the instructions of the other agents. The READMEs have it too.
const ADVICE: &str = "Before you search or read code files, use galpi's `find_symbol` tool, or `galpi find <name>` in a shell, to find definitions and their callers. The answer includes a text search for the name, so do not grep for it again. To add or remove a parameter, call `change_signature` first: it edits the definition, every override and every call.";

/// `galpi install` and `galpi uninstall`. `project` is the git worktree containing the current folder. `only` is a comma-separated list of agent names.
/// `instructions` writes the instructions without asking.
pub fn run(install: bool, project: Option<&Path>, only: Option<&str>, instructions: bool) -> Result<(), Error> {
    let home = home()?;
    let agents: Vec<&Agent> = match only {
        Some(names) => names
            .split(',')
            .map(|name| AGENTS.iter().find(|agent| agent.name == name).ok_or_else(|| format!("unknown agent `{name}`; known: {}", known())))
            .collect::<Result<_, _>>()?,
        None => AGENTS.iter().collect(),
    };
    let command = lasting(fs::canonicalize(std::env::current_exe()?)?);
    let command = command.to_str().ok_or("the path of this executable is not UTF-8")?;

    let mut guides: Vec<(&str, PathBuf)> = Vec::new();
    let mut outcomes: Vec<(&Agent, PathBuf, Outcome)> = agents
        .into_iter()
        .map(|agent| {
            let (config, used, guide) = agent.place(&home, &|name| std::env::var_os(name));
            guides.extend(guide.filter(|_| used).map(|guide| (agent.name, guide)));
            let outcome = if !used {
                Outcome::Absent
            } else {
                match rewrite(&config, agent, install.then_some(command), || {}) {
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
            if let Err(reason) = symbol.clone().and_then(|symbol| check(config, agent, &cwd, symbol.as_deref())) {
                *outcome = Outcome::Failed(format!("self-check: {reason}"));
            }
        }
        if outcomes.iter().any(|(.., outcome)| matches!(outcome, Outcome::Changed)) {
            eprintln!("{NAME}: restart running agents to load the server (that time is not part of the install)");
        }
    }

    // An agent that could not be registered is not told to use the server.
    guides.retain(|(name, _)| !install || outcomes.iter().any(|(agent, _, outcome)| agent.name == *name && present(outcome)));
    let new: Vec<&Path> = guides.iter().map(|(_, guide)| guide.as_path()).filter(|guide| !told(guide)).collect();
    let write = install && !new.is_empty() && (instructions || agreed(&new));
    for (name, guide) in guides.iter().filter(|(_, guide)| !install || write || told(guide)) {
        match instruct(guide, install) {
            Ok(true) => eprintln!("{NAME}: {} the instructions in {}", if install { "wrote" } else { "removed" }, guide.display()),
            Ok(false) => {}
            Err(reason) => {
                let (.., outcome) = outcomes.iter_mut().find(|(agent, ..)| agent.name == *name).expect("each guide is of one of these agents");
                *outcome = Outcome::Failed(format!("instructions: {reason}"));
            }
        }
    }
    let knows = |agent: &Agent| guides.iter().any(|(name, guide)| agent.name == *name && told(guide));
    if install && outcomes.iter().any(|(agent, _, outcome)| matches!(outcome, Outcome::Changed) && !knows(agent)) {
        eprintln!("{NAME}: agents seldom ask {NAME} unless their instructions tell them to. `{NAME} install --instructions` writes that for Claude Code and Codex. For other agents, add this line to the instructions yourself:\n  {ADVICE}");
    }

    // Most of the agents are not on any one machine. They get a line only if they were asked for.
    let absent: Vec<&str> = outcomes.iter().filter(|(.., outcome)| matches!(outcome, Outcome::Absent)).map(|(agent, ..)| agent.name).collect();
    if only.is_none() && !absent.is_empty() {
        eprintln!("{NAME}: not found here: {}", absent.join(", "));
    }
    for (agent, _, outcome) in outcomes.iter().filter(|(.., outcome)| only.is_some() || !matches!(outcome, Outcome::Absent)) {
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
