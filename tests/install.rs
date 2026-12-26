//! Installer tests: the four installer cases and the self-check.
//!
//! Each test makes an empty home folder and writes only inside it. The binary is started with an emptied environment.
//! If values such as the tester's `CLAUDE_CONFIG_DIR` leaked in, the tests would edit real config files.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use galpi::install::{AGENTS, Agent, Format, check, known, read_yaml, rewrite};
use serde_json::{Value, json};

/// A JSON config holding other people's content, with things that change if the file is rewritten whole: a big integer, `1.50`, `é`,
/// `"mcpServers"` and braces inside a string, the same key elsewhere, no trailing newline.
const STATE: &str = r#"{
  "note": "says \"mcpServers\": { \"galpi\": 1 } and ends with a brace }",
  "big": 12345678901234567890123,
  "ratio": 1.50,
  "projects": {
    "/work/app": {
      "mcpServers": {
        "galpi": { "command": "not-ours" }
      },
      "allowed": [],
      "trusted": true
    }
  },
  "mcpServers": {
    "other": {
      "type": "stdio",
      "command": "/bin/echo",
      "args": [
        "hi"
      ],
      "env": {}
    }
  },
  "tail": "é\\"
}"#;

const COMPACT: &str = r#"{"note":"a \"mcpServers\" b }","projects":{"p":{"mcpServers":{"galpi":{}}}},"mcpServers":{"other":{"command":"x","args":[]}},"n":1.50}"#;

const ONE_LINE: &str = r#"{ "mcpServers": { "first": { "command": "x" }, "other": { "command": "y" } }, "n": 1.50 }
"#;

/// A config of an agent that reads comments: comments that hold keys and braces, comment marks inside strings, trailing commas.
const NOTED: &str = r#"// "mcpServers": {}
{
  /* "mcpServers": { "galpi": {} } */
  "url": "https://example.invalid/*,}", // "x": {
  "mcpServers": {
    // the first one
    "other": { "command": "y", "args": ["a,]"] }, // the last one
    // "old": { "command": "z" },
  },
}
"#;

/// The comments in `NOTED`.
const NOTES: [&str; 6] = ["// \"mcpServers\": {}\n", "/* \"mcpServers\": { \"galpi\": {} } */", "// \"x\": {", "// the first one", "// the last one", "// \"old\": { \"command\": \"z\" },"];

/// A TOML config holding other people's content: comments, uneven whitespace, multi-line strings, subtables, an array of tables.
const CONFIG: &str = r#"# top comment
model = "some-model"   # trailing comment
approval_policy = 'on-request'

[mcp_servers.other]
command = "/bin/echo"
args   = [ "hi", ]   # odd spacing stays
env = { REGION = "local" }

[mcp_servers.other.tools.read]
approval_mode = "approve"

[profiles."my profile"]
text = """
multi
line"""

[[notify]]
kind = "sound"
"#;

/// A YAML config holding other people's content: comments, quotes, a text block that looks like our entry, a list that is not indented.
const BLOCKS: &str = r#"# top comment
model: some-model   # trailing comment
"a: b": 'it''s'
mcp_servers:
  # the first one
  other:
    command: "/bin/echo"
    args: ["hi"]
    note: |
      # not a comment
      mcp_servers:
        galpi: {}

    on: true
  # late: {}

# about the next key
list:
- mcp_servers: 1.50
-   deep:
      galpi: ~
"#;

/// Configs where another server is already registered. The second value is the text our entry is expected to start with, to check that the file's indentation was followed.
fn fixtures(agent: &Agent) -> Vec<(String, &'static str)> {
    let mut all = match agent.format {
        Format::Json { .. } => vec![
            (STATE.to_string(), ",\n    \"galpi\": {\n      \""),
            (STATE.replace("  ", "\t") + "\n", ",\n\t\t\"galpi\": {\n\t\t\t\""),
            (STATE.replace("  ", "    "), ",\n        \"galpi\": {\n            \""),
            (COMPACT.to_string(), ",\"galpi\":{\""),
            (ONE_LINE.to_string(), ", \"galpi\": {\""),
        ],
        Format::Toml => vec![
            (CONFIG.to_string(), "mcp_servers.galpi]\n"),
            (CONFIG.trim_end().to_string(), "mcp_servers.galpi]\n"),
            ("[mcp_servers.other]\ncommand = \"x\"\n".to_string(), "[mcp_servers.galpi]\n"),
            ("[mcp_servers.other]\ncommand = \"x\"".to_string(), "[mcp_servers.galpi]\n"),
        ],
        Format::Yaml => vec![
            (BLOCKS.to_string(), "  # late: {}\n  galpi:\n    "),
            (BLOCKS.replace("  ", "    ").trim_end().to_string(), "    # late: {}\n    galpi:\n        "),
            ("---\nmcp_servers:\n  other:\n    command: x\n".to_string(), "x\n  galpi:\n    "),
            ("mcp_servers:\n  other:\n    command: x".to_string(), "x\n  galpi:\n    "),
            ("mcp_servers: # mine\n other: {command: x}\n\n\nz: 1\n".to_string(), "{command: x}\n galpi:\n  "),
        ],
    };
    if let Format::Json { comments: true } = agent.format {
        all.push((NOTED.to_string(), "\n    \"galpi\": {\n      \""));
    }
    all.into_iter().map(|(text, lead)| (keyed(agent, &text), lead)).collect()
}

/// The text with this agent's key for the map of servers.
fn keyed(agent: &Agent, text: &str) -> String {
    match agent.format {
        Format::Toml => text.to_string(),
        _ => text.replace("mcpServers", agent.servers).replace("mcp_servers", agent.servers),
    }
}

/// One agent for each way of writing a config: the format, the key of the map and the form of an entry.
fn shapes() -> Vec<&'static Agent> {
    let mut seen = Vec::new();
    let new = |agent: &&Agent| {
        let shape = format!("{:?} {} {}", std::mem::discriminant(&agent.format), agent.servers, (agent.entry)("@")) + if matches!(agent.format, Format::Json { comments: true }) { "comments" } else { "" };
        !seen.contains(&shape) && {
            seen.push(shape);
            true
        }
    };
    AGENTS.iter().filter(new).collect()
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("galpi-install-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("home")).unwrap();
    fs::create_dir_all(dir.join("plain")).unwrap();
    fs::canonicalize(dir).unwrap()
}

/// The command the installer registers: the absolute path of the running binary.
fn exe() -> String {
    fs::canonicalize(env!("CARGO_BIN_EXE_galpi")).unwrap().to_str().unwrap().to_string()
}

struct Run {
    ok: bool,
    /// Standard output. One line per agent.
    lines: Vec<String>,
    notes: String,
}

/// Runs the binary with `dir/home` as home.
fn galpi(dir: &Path, cwd: &Path, args: &[&str]) -> Run {
    let done = Command::new(env!("CARGO_BIN_EXE_galpi"))
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("HOME", dir.join("home"))
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        // Even if a git repository sits above the test folder, it is not taken as the project.
        .env("GIT_CEILING_DIRECTORIES", dir)
        .output()
        .unwrap();
    Run {
        ok: done.status.success(),
        lines: String::from_utf8(done.stdout).unwrap().lines().map(str::to_string).collect(),
        notes: String::from_utf8_lossy(&done.stderr).into_owned(),
    }
}

/// That agent's config file location under home. Creates the folder.
fn config_of(agent: &Agent, dir: &Path) -> PathBuf {
    let config = agent.config(&dir.join("home"), &|_| None);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    config
}

/// If `after` is `before` with one chunk inserted, returns that chunk. None if any original byte changed.
fn inserted(before: &str, after: &str) -> Option<String> {
    let (before, after) = (before.as_bytes(), after.as_bytes());
    let head = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let tail = before[head..].iter().rev().zip(after[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    (head + tail == before.len()).then(|| String::from_utf8_lossy(&after[head..after.len() - tail]).into_owned())
}

/// Reads the servers registered in a config without going through the installer's code. In TOML per name `command` and `args`.
fn servers(agent: &Agent, text: &str) -> Value {
    match agent.format {
        Format::Json { .. } => {
            let bare = || NOTES.iter().fold(text.to_string(), |text, note| text.replace(&note.replace("mcpServers", agent.servers), "")).split_whitespace().collect::<String>().replace(",}", "}");
            let root: Value = serde_json::from_str(text).or_else(|_| serde_json::from_str(&bare())).unwrap_or_else(|error| panic!("not JSON: {error}\n{text}"));
            root[agent.servers].clone()
        }
        Format::Toml => {
            let doc: toml_edit::DocumentMut = text.parse().unwrap_or_else(|error| panic!("not TOML: {error}\n{text}"));
            let Some(table) = doc.get(agent.servers).and_then(toml_edit::Item::as_table_like) else { return Value::Null };
            let mut found = serde_json::Map::new();
            for (name, server) in table.iter() {
                let server = server.as_table_like().unwrap();
                let args: Option<Vec<&str>> = server.get("args").and_then(|args| args.as_array()).map(|args| args.iter().filter_map(|arg| arg.as_str()).collect());
                found.insert(name.to_string(), json!({ "command": server.get("command").and_then(|command| command.as_str()), "args": args }));
            }
            Value::Object(found)
        }
        Format::Yaml => read_yaml(text).unwrap_or_else(|error| panic!("{error}\n{text}"))[agent.servers].clone(),
    }
}

/// Tests each agent and config in a fresh home. Passes (test folder, config file, initial content, expected starting text).
fn each_fixture(name: &str, test: impl Fn(&Agent, &Path, &Path, &str, &str)) {
    for agent in shapes() {
        for (nth, (text, lead)) in fixtures(agent).into_iter().enumerate() {
            let dir = scratch(&format!("{name}-{}-{nth}", agent.name));
            let config = config_of(agent, &dir);
            fs::write(&config, &text).unwrap();
            test(agent, &dir, &config, &text, lead);
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn backup_of(config: &Path) -> PathBuf {
    config.with_file_name(format!("{}.galpi-backup", config.file_name().unwrap().to_str().unwrap()))
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

#[test]
fn one_run_leaves_other_entries_byte_for_byte() {
    each_fixture("once", |agent, dir, config, before, lead| {
        let run = galpi(dir, &dir.join("plain"), &["install", "--agent", agent.name]);
        assert!(run.ok && run.lines == [format!("{}: registered", agent.name)], "{:?}\n{}", run.lines, run.notes);
        let after = fs::read_to_string(config).unwrap();
        let piece = inserted(before, &after).unwrap_or_else(|| panic!("{}: original bytes changed\n{after}", agent.name));
        assert!(after.contains(lead) && !before.contains(lead), "{}: did not follow the file's format: {piece:?}", agent.name);
        assert_eq!(servers(agent, &after)["galpi"], (agent.entry)(&exe()), "{after}");
        assert_eq!(fs::read_to_string(backup_of(config)).unwrap(), before, "keeps the original alongside");
    });
}

#[test]
fn two_runs_equal_one_run() {
    each_fixture("twice", |agent, dir, config, before, _| {
        galpi(dir, &dir.join("plain"), &["install"]);
        let once = fs::read(config).unwrap();
        let run = galpi(dir, &dir.join("plain"), &["install"]);
        assert!(run.ok && run.lines.contains(&format!("{}: unchanged", agent.name)), "{:?}\n{}", run.lines, run.notes);
        assert_eq!(fs::read(config).unwrap(), once);
        assert_eq!(fs::read_to_string(backup_of(config)).unwrap(), before, "the kept original stays the first one");
    });
}

#[test]
fn uninstall_restores_the_bytes_from_before_install() {
    each_fixture("remove", |agent, dir, config, before, _| {
        galpi(dir, &dir.join("plain"), &["install"]);
        let run = galpi(dir, &dir.join("plain"), &["uninstall"]);
        assert!(run.ok && run.lines.contains(&format!("{}: removed", agent.name)), "{:?}\n{}", run.lines, run.notes);
        assert_eq!(fs::read_to_string(config).unwrap(), before);
        let again = galpi(dir, &dir.join("plain"), &["uninstall"]);
        assert!(again.ok && again.lines.contains(&format!("{}: not registered", agent.name)), "{:?}", again.lines);
        assert_eq!(fs::read_to_string(config).unwrap(), before);
    });
}

#[test]
fn one_agent_failing_to_write_does_not_stop_the_others() {
    use std::os::unix::fs::PermissionsExt;
    for broken in &AGENTS[..3] {
        let dir = scratch(&format!("isolated-{}", broken.name));
        for agent in AGENTS {
            fs::write(config_of(agent, &dir), &fixtures(agent)[0].0).unwrap();
        }
        // The temporary file is written next to the config file, so the write fails if that folder is not writable.
        let config = config_of(broken, &dir);
        let (folder, before) = (config.parent().unwrap(), fs::read(&config).unwrap());
        let entries = names_in(folder);
        fs::set_permissions(folder, fs::Permissions::from_mode(0o555)).unwrap();
        assert!(fs::write(folder.join("probe"), "").is_err(), "this test cannot run as a user who can write to read-only folders (root)");

        let run = galpi(&dir, &dir.join("plain"), &["install"]);
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!run.ok, "any failure makes the run fail: {:?}", run.lines);
        for (agent, line) in AGENTS.iter().zip(&run.lines) {
            match agent.name == broken.name {
                true => assert!(line.starts_with(&format!("{}: failed: ", agent.name)), "{line}"),
                false => assert_eq!(*line, format!("{}: registered", agent.name)),
            }
        }
        assert_eq!(fs::read(&config).unwrap(), before, "the failed agent's config is unchanged");
        assert_eq!(names_in(folder), entries, "leaves no temporary file or backup");
        let _ = fs::remove_dir_all(dir);
    }
}

/// A config with one more server registered, imitating another program writing in between.
fn with_late(agent: &Agent, text: &str) -> String {
    match agent.format {
        Format::Json { .. } => text.replacen("\"other\":", "\"late\":{\"command\":\"/bin/true\"},\"other\":", 1),
        Format::Yaml => {
            let at = text.find("other:").unwrap();
            let line = text[..at].rfind('\n').unwrap() + 1;
            format!("{}{}late: {{ command: /bin/true }}\n{}", &text[..line], &text[line..at], &text[line..])
        }
        Format::Toml => format!("{text}\n[mcp_servers.late]\ncommand = \"/bin/true\"\n"),
    }
}

#[test]
fn an_entry_added_after_our_read_stays_in_the_final_config() {
    each_fixture("raced", |agent, _, config, before, _| {
        let raced = with_late(agent, before);
        let mut calls = 0;
        let changed = rewrite(config, agent, Some("/opt/galpi"), || {
            calls += 1;
            if calls == 1 {
                fs::write(config, &raced).unwrap();
            }
        });
        assert_eq!(changed, Ok(true));
        let after = fs::read_to_string(config).unwrap();
        assert!(inserted(&raced, &after).is_some(), "{}: bytes of the inserted content changed\n{after}", agent.name);
        let found = servers(agent, &after);
        assert_eq!(found["galpi"], (agent.entry)("/opt/galpi"));
        assert_eq!(found["late"]["command"], "/bin/true", "{after}");
    });
}

#[test]
fn a_config_that_keeps_changing_makes_us_give_up_without_writing() {
    each_fixture("restless", |agent, _, config, before, _| {
        let mut latest = before.to_string();
        let changed = rewrite(config, agent, Some("/opt/galpi"), || {
            latest.push('\n');
            fs::write(config, &latest).unwrap();
        });
        assert!(changed.is_err(), "{changed:?}");
        assert_eq!(fs::read_to_string(config).unwrap(), latest);
        let left = names_in(config.parent().unwrap());
        assert!(!left.iter().any(|name| name.ends_with(".tmp")), "leaves no temporary file: {left:?}");
    });
}

#[test]
fn an_unreadable_config_is_not_touched() {
    for agent in shapes() {
        let broken: &[&str] = match agent.format {
            Format::Json { comments: false } => &["{\"mcpServers\": {", "{\"mcpServers\": []}", "[]", "// note\n{}", "{\"n\": 1,}"],
            Format::Json { comments: true } => &["{\"mcpServers\": {", "{\"mcpServers\": []}", "[]", "{} /* note", "{\"n\": \"1", "{\"n\": 1,,}", "{,}", "// {}"],
            Format::Toml => &["token = \"s3cret-value\"\n[mcp_servers", "mcp_servers = 1\n"],
            // Not parseable, or a map of servers that is not a block of lines.
            Format::Yaml => &[
                "token: s3cret-value\nmcp_servers:\n  other:\n   a: 1\n  b\n",
                "token: \"s3cret-value\nmcp_servers:\n",
                "mcp_servers: 1\n",
                "mcp_servers:\n- a\n",
                "- mcp_servers\n",
                "mcp_servers: {}\n---\nmcp_servers: {}\n",
                "mcp_servers: {other: {command: s3cret-value}, galpi: {command: x, args: []}}\n",
                "{mcp_servers: {galpi: {command: x, args: []}}}\n",
                "mcp_servers: &all\n  galpi: {command: x, args: []}\nmcp_servers:\n  other: {}\n",
            ],
        };
        for (nth, text) in broken.iter().enumerate() {
            let text = &keyed(agent, text);
            let dir = scratch(&format!("broken-{}-{nth}", agent.name));
            let config = config_of(agent, &dir);
            fs::write(&config, text).unwrap();
            let entries = names_in(config.parent().unwrap());
            for command in ["install", "uninstall"] {
                let run = galpi(&dir, &dir.join("plain"), &[command, "--agent", agent.name]);
                assert!(!run.ok && run.lines[0].starts_with(&format!("{}: failed: ", agent.name)), "{text}: {:?}", run.lines);
                assert!(!format!("{:?}{}", run.lines, run.notes).contains("s3cret-value"), "the config file's content is not printed");
            }
            assert_eq!(fs::read_to_string(&config).unwrap(), *text);
            assert_eq!(names_in(config.parent().unwrap()), entries, "leaves no temporary file or backup");
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn yaml_holds_the_same_values_as_json() {
    assert_eq!(
        read_yaml(BLOCKS).unwrap(),
        json!({
            "model": "some-model",
            "a: b": "it's",
            "mcp_servers": { "other": { "command": "/bin/echo", "args": ["hi"], "note": "# not a comment\nmcp_servers:\n  galpi: {}\n", "on": true } },
            "list": [{ "mcp_servers": 1.50 }, { "deep": { "galpi": null } }]
        })
    );
    assert_eq!(read_yaml("").unwrap(), Value::Null);
    assert_eq!(read_yaml("a: &x [1, \"1\"]\nb: *x\n? [c]\n: null\n").unwrap(), json!({ "a": [1, "1"], "b": "*1", "[\"c\"]": null }));
    for broken in ["a: 1\n b: 2\n", "a: \"1\n", "a: 1\n---\na: 2\n", "a: 1\na: 2\n", "a: [1\n"] {
        assert!(read_yaml(broken).is_err(), "{broken:?}");
    }
}

#[test]
fn an_empty_yaml_map_is_written_out_and_comes_back() {
    let agent = AGENTS.iter().find(|agent| agent.name == "hermes").unwrap();
    // Without our entry, with it, and after it was removed again.
    let texts = [
        ("mcp_servers: {} # none\nz: 1\n", "mcp_servers: # none\n  galpi:\n    command: \"/g\"\n    args: [\"serve\"]\nz: 1\n", "mcp_servers: {} # none\nz: 1\n"),
        ("z: 1", "z: 1\nmcp_servers:\n  galpi:\n    command: \"/g\"\n    args: [\"serve\"]", "z: 1\nmcp_servers: {}"),
        ("mcp_servers:\n    # a: {}\n", "mcp_servers:\n    # a: {}\n  galpi:\n    command: \"/g\"\n    args: [\"serve\"]\n", "mcp_servers: {}\n    # a: {}\n"),
    ];
    for (nth, (before, with, after)) in texts.into_iter().enumerate() {
        let dir = scratch(&format!("yaml-{nth}"));
        let config = config_of(agent, &dir);
        fs::write(&config, before).unwrap();
        assert_eq!(rewrite(&config, agent, Some("/g"), || {}), Ok(true));
        assert_eq!(fs::read_to_string(&config).unwrap(), with);
        assert_eq!(rewrite(&config, agent, None, || {}), Ok(true));
        assert_eq!(fs::read_to_string(&config).unwrap(), after);
        let _ = fs::remove_dir_all(dir);
    }

    // Another command replaces our entry where it is. What stands around it stays.
    let dir = scratch("yaml-replaced");
    let config = config_of(agent, &dir);
    fs::write(&config, "mcp_servers:\n  galpi:\n    command: /old\n    args: [serve]\n    env:\n      A: 1\n\n  # next\n  other: {}\n").unwrap();
    assert_eq!(rewrite(&config, agent, Some("/g"), || {}), Ok(true));
    assert_eq!(fs::read_to_string(&config).unwrap(), "mcp_servers:\n  galpi:\n    command: \"/g\"\n    args: [\"serve\"]\n\n  # next\n  other: {}\n");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn the_same_table_spelled_differently_counts_as_an_existing_entry() {
    let spellings = [
        "[mcp_servers.other]\ncommand = \"x\"\n\n[mcp_servers.\"galpi\"]\ncommand = \"@\"\nargs = [\"serve\"]\n",
        "['mcp_servers'.other]\ncommand = \"x\"\n\n['mcp_servers'.'galpi']\ncommand = '@'\nargs = ['serve']\n",
        "# note\n[mcp_servers]\nother = { command = \"x\" }\ngalpi = { command = \"@\", args = [\"serve\"] }\n",
        "[mcp_servers]\nother.command = \"x\"\ngalpi.command = \"@\"\ngalpi.args = [\"serve\"]\n",
        "mcp_servers = { other = { command = \"x\" }, galpi = { command = \"@\", args = [\"serve\"] } }\n",
        "mcp_servers.other.command = \"x\"\nmcp_servers.galpi.command = \"@\"\nmcp_servers.galpi.args = [\"serve\"]\n",
        // Fields the agent appended under our entry are kept if the fields we write are the same.
        "[mcp_servers.galpi]\ncommand = \"@\"\nargs = [\"serve\"]\nenabled = true\n\n[mcp_servers.galpi.tools.find_symbol]\napproval_mode = \"approve\"\n\n[mcp_servers.other]\ncommand = \"x\"\n",
    ];
    for agent in AGENTS.iter().filter(|agent| matches!(agent.format, Format::Toml)) {
        for (nth, spelling) in spellings.iter().enumerate() {
            let dir = scratch(&format!("spelled-{}-{nth}", agent.name));
            let config = config_of(agent, &dir);

            // If even the command is the same, not one character changes.
            let same = spelling.replace('@', &exe());
            fs::write(&config, &same).unwrap();
            let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: unchanged", agent.name)], "{same}: {:?}\n{}", run.lines, run.notes);
            assert_eq!(fs::read_to_string(&config).unwrap(), same);

            // If the command differs, that entry is rewritten. There are never two entries.
            fs::write(&config, spelling.replace('@', "/old/galpi")).unwrap();
            let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: registered", agent.name)], "{spelling}: {:?}\n{}", run.lines, run.notes);
            let after = fs::read_to_string(&config).unwrap();
            let found = servers(agent, &after);
            assert_eq!(found["galpi"], (agent.entry)(&exe()), "{after}");
            assert_eq!((found["other"]["command"].as_str(), found.as_object().unwrap().len()), (Some("x"), 2), "{after}");
            assert_eq!(after.matches("/old/galpi").count() + after.matches("galpi.tools").count(), 0, "the old entry remains: {after}");

            let run = galpi(&dir, &dir.join("plain"), &["uninstall", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: removed", agent.name)], "{:?}", run.lines);
            let found = servers(agent, &fs::read_to_string(&config).unwrap());
            assert_eq!((found["other"]["command"].as_str(), found.as_object().unwrap().len()), (Some("x"), 1));
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn a_config_whose_bytes_would_change_on_rewrite_is_not_edited() {
    // toml_edit rewrites CRLF as LF, and unifies a parent table name spelled differently in different headers.
    let texts = [
        "model = \"m\"\r\n\r\n[mcp_servers.other]\r\ncommand = \"x\"\r\n",
        "[mcp_servers.other]\ncommand = \"x\"\n\n['mcp_servers'.more]\ncommand = \"y\"\n",
    ];
    for agent in AGENTS.iter().filter(|agent| matches!(agent.format, Format::Toml)) {
        for (nth, text) in texts.iter().enumerate() {
            let dir = scratch(&format!("unfaithful-{}-{nth}", agent.name));
            let config = config_of(agent, &dir);
            fs::write(&config, text).unwrap();
            let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
            assert!(!run.ok && run.lines[0].starts_with(&format!("{}: failed: ", agent.name)), "{text:?}: {:?}", run.lines);
            assert_eq!(fs::read_to_string(&config).unwrap(), *text);
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn an_empty_or_missing_server_map_gets_only_our_entry() {
    for agent in shapes() {
        let texts: &[&str] = match agent.format {
            Format::Json { .. } => &["{\n  \"n\": 1.50,\n  \"mcpServers\": {}\n}\n", "{\n\t\"n\": 1.50\n}", "{}", "", "{\"n\":1.50}"],
            Format::Toml => &["model = \"m\"  # keep\n", "", "model = \"m\"\n\n[profiles.a]\nmodel = \"n\"\n"],
            Format::Yaml => &["model: m  # keep\n", "", "model: m", "mcp_servers:\n\nmodel: m\n", "mcp_servers:\n  # none yet\n", "# nothing\n"],
        };
        for (nth, before) in texts.iter().enumerate() {
            let before = &keyed(agent, before);
            let dir = scratch(&format!("bare-{}-{nth}", agent.name));
            let config = config_of(agent, &dir);
            fs::write(&config, before).unwrap();
            let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: registered", agent.name)], "{before:?}: {:?}\n{}", run.lines, run.notes);
            let after = fs::read_to_string(&config).unwrap();
            if !before.is_empty() && before != "{}" {
                assert!(inserted(before, &after).is_some(), "{before:?} -> {after:?}");
            }
            assert_eq!(servers(agent, &after), json!({ "galpi": (agent.entry)(&exe()) }), "{after}");
            let _ = fs::remove_dir_all(dir);
        }
    }
}

/// What each agent's documentation says: the file, the folder that shows the agent is used, the variables that move the file, and the entry with `@` for the command.
fn documented() -> Vec<Value> {
    let rows: Vec<Value> = include_str!("agents.jsonl").lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    for agent in AGENTS {
        assert!(rows.iter().any(|row| row["agent"] == agent.name), "{}: name its documentation page in tests/agents.jsonl", agent.name);
    }
    rows.into_iter().filter(|row| AGENTS.iter().any(|agent| row["agent"] == agent.name)).collect()
}

#[test]
fn each_agent_gets_the_file_and_the_entry_its_documentation_shows() {
    for row in documented() {
        let text = |key: &str| row[key].as_str().unwrap();
        let agent = AGENTS.iter().find(|agent| agent.name == text("agent")).unwrap();
        let dir = scratch(&format!("documented-{}", agent.name));
        let on = |key: &str| if cfg!(target_os = "macos") && row["macos"].is_object() { row["macos"][key].as_str().unwrap() } else { text(key) };
        let config = dir.join("home").join(on("file"));
        // Only the agent's folder is there: installed, but no config written yet. Without such a folder the file has to be there.
        fs::create_dir_all(dir.join("home").join(on("folder"))).unwrap();
        if on("folder").is_empty() {
            fs::create_dir_all(config.parent().unwrap()).unwrap();
            fs::write(&config, "{\n  \"schema_version\": 1\n}\n").unwrap();
        }
        let run = galpi(&dir, &dir.join("plain"), &["install"]);
        assert!(run.ok && run.lines.contains(&format!("{}: registered", agent.name)), "{:?}\n{}", run.lines, run.notes);
        let after = fs::read_to_string(&config).unwrap();
        let entry: Value = serde_json::from_str(&row["entry"].to_string().replace("\"@\"", &Value::from(exe()).to_string())).unwrap();
        assert_eq!((agent.servers, servers(agent, &after)), (text("servers"), json!({ "galpi": entry })), "{after}");
        let run = galpi(&dir, &dir.join("plain"), &["uninstall", "--agent", agent.name]);
        assert!(run.ok && run.lines == [format!("{}: removed", agent.name)], "{:?}\n{}", run.lines, run.notes);
        assert_eq!(config.exists(), on("folder").is_empty(), "a file we made is gone again");
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn a_config_file_we_make_is_readable_by_its_owner_only() {
    use std::os::unix::fs::PermissionsExt;
    let (dir, agent) = (scratch("fresh"), &AGENTS[0]);
    let config = config_of(agent, &dir);
    assert_eq!(rewrite(&config, agent, Some("/opt/galpi"), || {}), Ok(true));
    assert_eq!(fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600, "the file may hold tokens");
    assert!(!backup_of(&config).exists(), "there was no original to keep");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn of_several_files_the_one_that_exists_is_edited() {
    // CodeBuddy reads only the first of its files that exists, so making a better one would hide the servers in an older one.
    for (name, file) in [("opencode", ".config/opencode/opencode.jsonc"), ("kilo", ".config/kilo/kilo.json"), ("amp", ".config/amp/settings.jsonc"), ("codebuddy", ".codebuddy/mcp.json"), ("codebuddy", ".codebuddy.json")] {
        let dir = scratch(&format!("several-{name}"));
        let (agent, config) = (AGENTS.iter().find(|agent| agent.name == name).unwrap(), dir.join("home").join(file));
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        fs::write(&config, &fixtures(agent)[0].0).unwrap();
        let entries = names_in(config.parent().unwrap()).len();
        let run = galpi(&dir, &dir.join("plain"), &["install"]);
        assert!(run.ok && run.lines == [format!("{name}: registered")], "{:?}\n{}", run.lines, run.notes);
        assert_eq!(servers(agent, &fs::read_to_string(&config).unwrap())["galpi"], (agent.entry)(&exe()));
        assert_eq!(names_in(config.parent().unwrap()).len(), entries + 1, "only the backup is new");
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn a_binary_of_a_package_manager_is_registered_by_its_lasting_path() {
    let agent = &AGENTS[0];
    // Homebrew and Scoop keep the version in the path of the file and link to the current one.
    for (version, link, binary) in [("Cellar/galpi/1.0", "opt/galpi", "bin/galpi"), ("apps/galpi/1.0", "apps/galpi/current", "galpi")] {
        let dir = scratch("packaged");
        let real = dir.join(version).join(binary);
        fs::create_dir_all(real.parent().unwrap()).unwrap();
        fs::create_dir_all(dir.join("opt")).unwrap();
        fs::copy(exe(), &real).unwrap();
        std::os::unix::fs::symlink(dir.join(version), dir.join(link)).unwrap();
        let config = config_of(agent, &dir);
        fs::write(&config, "{}").unwrap();
        let done = Command::new(&real).args(["install", "--agent", agent.name]).current_dir(dir.join("plain")).env_clear().env("HOME", dir.join("home")).env("GIT_CEILING_DIRECTORIES", &dir).output().unwrap();
        assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
        let lasting = fs::canonicalize(&dir).unwrap().join(link).join(binary);
        assert_eq!(servers(agent, &fs::read_to_string(&config).unwrap())["galpi"]["command"], lasting.to_str().unwrap());
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn comments_stay_at_the_line_they_were_written_on() {
    let agent = AGENTS.iter().find(|agent| agent.name == "gemini").unwrap();
    let entry = |indent: &str| format!("\"galpi\": {{\n{indent}  \"command\": \"/g\",\n{indent}  \"args\": [\n{indent}    \"serve\"\n{indent}  ]\n{indent}}}");
    let ours = entry("    ");
    // With our entry, and without it.
    let texts = [
        (format!("{{\n  \"mcpServers\": {{\n    \"a\": {{}}, // the last\n    {ours}\n  }}\n}}"), "{\n  \"mcpServers\": {\n    \"a\": {} // the last\n  }\n}"),
        (format!("{{\n  \"mcpServers\": {{\n    \"a\": {{}}, // the last\n    {ours},\n  }}\n}}"), "{\n  \"mcpServers\": {\n    \"a\": {}, // the last\n  }\n}"),
        (format!("{{\n  \"mcpServers\": {{\n    \"a\": {{}}, /* c */\n    {ours}\n  }},\n}}"), "{\n  \"mcpServers\": {\n    \"a\": {} /* c */\n  },\n}"),
        (format!("{{\n  \"mcpServers\": {{\n    // none yet\n    {ours}\n  }}\n}}"), "{\n  \"mcpServers\": {\n    // none yet\n  }\n}"),
        (format!("{{ \"mcpServers\": {{ \"a\": {{}}, // the last\n{}\n}} }}", entry("")), "{ \"mcpServers\": { \"a\": {} // the last\n} }"),
    ];
    for (nth, (with, without)) in texts.iter().enumerate() {
        let dir = scratch(&format!("comments-{nth}"));
        let config = config_of(agent, &dir);
        fs::write(&config, without).unwrap();
        assert_eq!(rewrite(&config, agent, Some("/g"), || {}), Ok(true));
        assert_eq!(fs::read_to_string(&config).unwrap(), *with);
        assert_eq!(rewrite(&config, agent, None, || {}), Ok(true));
        assert_eq!(fs::read_to_string(&config).unwrap(), *without);
        let _ = fs::remove_dir_all(dir);
    }

    // An entry in the middle goes without the comment above the next one.
    let dir = scratch("comments-middle");
    let config = config_of(agent, &dir);
    fs::write(&config, "{\"mcpServers\": {\n  \"galpi\": {},\n  // next\n  \"b\": {}\n}}").unwrap();
    assert_eq!(rewrite(&config, agent, None, || {}), Ok(true));
    assert_eq!(fs::read_to_string(&config).unwrap(), "{\"mcpServers\": {\n  // next\n  \"b\": {}\n}}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn config_permissions_and_symlinks_are_kept() {
    use std::os::unix::fs::PermissionsExt;
    for agent in shapes() {
        let dir = scratch(&format!("linked-{}", agent.name));
        let (config, real) = (config_of(agent, &dir), dir.join("dotfiles-config"));
        fs::write(&real, &fixtures(agent)[0].0).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &config).unwrap();
        let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
        assert!(run.ok, "{:?}\n{}", run.lines, run.notes);
        assert!(fs::symlink_metadata(&config).unwrap().file_type().is_symlink(), "a symlink is not replaced by a regular file");
        assert_eq!(servers(agent, &fs::read_to_string(&real).unwrap())["galpi"], (agent.entry)(&exe()));
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn a_missing_agent_is_not_a_failure_and_only_chosen_agents_are_handled() {
    let dir = scratch("absent");
    let run = galpi(&dir, &dir.join("plain"), &["install"]);
    assert!(run.ok && run.lines.is_empty() && run.notes.contains(&format!("not found here: {}", known())), "{:?}\n{}", run.lines, run.notes);
    assert_eq!(galpi(&dir, &dir.join("plain"), &["install", "--agent", "codex"]).lines, ["codex: not found"], "an agent that was asked for gets its line");
    assert!(names_in(&dir.join("home")).is_empty(), "no config is created for a missing agent");

    for agent in AGENTS {
        fs::write(config_of(agent, &dir), &fixtures(agent)[0].0).unwrap();
    }
    let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", "codex,claude"]);
    assert!(run.ok && run.lines == ["codex: registered", "claude: registered"], "{:?}\n{}", run.lines, run.notes);
    // Whoever has just registered an agent is told what to write into its instructions. For the agents we do not write it for, it is the line of the READMEs.
    let advice = |run: &Run| run.notes.lines().find_map(|line| line.strip_prefix("  ").filter(|line| line.contains("`find_symbol`"))).map(str::to_string);
    let line = advice(&run).unwrap_or_else(|| panic!("{}", run.notes));
    for readme in ["README.md", "README.ko.md"] {
        let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(readme)).unwrap();
        assert!(text.lines().any(|other| other == line), "{readme} does not have: {line}");
    }
    assert_eq!(advice(&galpi(&dir, &dir.join("plain"), &["install", "--agent", "codex,claude"])), None);
    for agent in AGENTS.iter().filter(|agent| !matches!(agent.name, "codex" | "claude")) {
        assert_eq!(fs::read_to_string(config_of(agent, &dir)).unwrap(), fixtures(agent)[0].0);
    }
    let unknown = galpi(&dir, &dir.join("plain"), &["install", "--agent", "nobody"]);
    assert!(!unknown.ok && unknown.notes.contains(&known()), "{}", unknown.notes);
    assert!(galpi(&dir, &dir.join("plain"), &["--help"]).notes.contains(&known()), "the usage text names the agents");
    assert!(!galpi(&dir, &dir.join("plain"), &["install", "--root", "."]).ok, "takes no folder, because that would differ from how the agent starts the server");
    let _ = fs::remove_dir_all(dir);
}

const GUIDES: [&str; 2] = [".claude/rules/galpi.md", ".codex/AGENTS.md"];

/// A home where Claude Code and Codex are used, with this text in each file of instructions.
fn guided(name: &str, text: Option<&str>) -> (PathBuf, [PathBuf; 2]) {
    let dir = scratch(name);
    let guides = GUIDES.map(|guide| dir.join("home").join(guide));
    for guide in &guides {
        fs::create_dir_all(guide.parent().unwrap()).unwrap();
        if let Some(text) = text {
            fs::write(guide, text).unwrap();
        }
    }
    (dir, guides)
}

#[test]
fn instructions_are_added_once_and_removed_to_the_last_byte() {
    for (nth, text) in [None, Some(""), Some("\n"), Some("# Mine"), Some("# Mine\n"), Some("# Mine\r\n\r\nbe brief \u{e9}\r\n"), Some("a\n\n\n")].into_iter().enumerate() {
        let (dir, guides) = guided(&format!("guide-{nth}"), text);
        let read = || guides.each_ref().map(|guide| fs::read_to_string(guide).ok());
        let run = galpi(&dir, &dir.join("plain"), &["install", "--instructions"]);
        assert!(run.ok && guides.iter().all(|guide| run.notes.contains(&format!("wrote the instructions in {}", guide.display()))), "{}", run.notes);
        let written = read();
        for after in written.iter().flatten() {
            assert!(inserted(text.unwrap_or_default(), after).is_some_and(|ours| ours.contains("`find_symbol`")), "{after}");
        }
        // With the instructions there, a later install needs no flag and changes nothing.
        for args in [&["install"][..], &["install", "--instructions"]] {
            let again = galpi(&dir, &dir.join("plain"), args);
            assert!(again.ok && read() == written && !again.notes.contains("the instructions in"), "{}", again.notes);
        }
        let run = galpi(&dir, &dir.join("plain"), &["uninstall"]);
        // An empty file is as good as none: both are gone afterwards, unless the user had a file there.
        assert!(run.ok && read().map(Option::unwrap_or_default) == [text.unwrap_or_default(); 2], "{text:?}: {:?}\n{}", read(), run.notes);
        assert_eq!(guides[0].exists(), text.is_some(), "a file we made is removed, a file of the user stays");
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn what_is_written_around_the_instructions_stays() {
    let (dir, guides) = guided("guide-around", Some("before\n"));
    assert!(galpi(&dir, &dir.join("plain"), &["install", "--instructions"]).ok);
    let text = fs::read_to_string(&guides[1]).unwrap();
    fs::write(&guides[1], format!("first\n{text}after\n").replace("## galpi", "## an older text")).unwrap();
    assert!(galpi(&dir, &dir.join("plain"), &["install"]).ok);
    assert_eq!(fs::read_to_string(&guides[1]).unwrap(), format!("first\n{text}after\n"), "our part is renewed, the rest stays");
    assert!(galpi(&dir, &dir.join("plain"), &["uninstall", "--agent", "codex"]).ok);
    assert_eq!(fs::read_to_string(&guides[1]).unwrap(), "first\nbefore\nafter\n");
    assert!(fs::read_to_string(&guides[0]).unwrap().contains("## galpi"), "only the chosen agent is handled");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn lines_the_user_adds_around_the_instructions_are_not_joined() {
    // The text before, and what the user writes above and below afterwards.
    for (nth, (text, above, below, left)) in [(None, "# above\n", "# below\n", "# above\n# below\n"), (Some("be brief"), "", "be kind\n", "be brief\nbe kind\n"), (Some("be brief\n"), "", "\nbe kind\n", "be brief\n\nbe kind\n")].into_iter().enumerate() {
        for ends in ["\n", "\r\n"] {
            let (dir, guides) = guided(&format!("guide-lines-{nth}-{}", ends.len()), text);
            assert!(galpi(&dir, &dir.join("plain"), &["install", "--instructions"]).ok);
            let written = fs::read_to_string(&guides[1]).unwrap();
            fs::write(&guides[1], format!("{above}{written}{below}").replace('\n', ends)).unwrap();
            assert!(galpi(&dir, &dir.join("plain"), &["uninstall"]).ok);
            assert_eq!(fs::read_to_string(&guides[1]).unwrap(), left.replace('\n', ends));
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn a_link_that_leads_nowhere_is_not_replaced_by_a_file() {
    let (dir, guides) = guided("guide-link", None);
    std::os::unix::fs::symlink(dir.join("gone.md"), &guides[1]).unwrap();
    let run = galpi(&dir, &dir.join("plain"), &["install", "--instructions"]);
    assert!(!run.ok && run.lines.iter().any(|line| line.contains("is a link to a file that is not there")), "{:?}", run.lines);
    assert!(guides[1].is_symlink() && guides[0].exists());
    assert!(galpi(&dir, &dir.join("plain"), &["uninstall"]).ok && guides[1].is_symlink());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn instructions_with_a_broken_pair_of_marks_are_not_touched() {
    for (nth, text) in ["<!-- galpi:start -->\nmine\n", "mine\n<!-- galpi:end -->\n", "<!-- galpi:end -->\nmine\n<!-- galpi:start -->\n", "<!-- galpi:start -->\n<!-- galpi:start -->\nmine\n<!-- galpi:end -->\n"].iter().enumerate() {
        let (dir, guides) = guided(&format!("guide-broken-{nth}"), Some(text));
        for command in [&["install", "--instructions"][..], &["uninstall"]] {
            let run = galpi(&dir, &dir.join("plain"), command);
            assert!(!run.ok && run.lines.iter().filter(|line| line.contains("failed: instructions: ") && line.contains("not one pair")).count() == 2, "{command:?}: {:?}", run.lines);
            assert_eq!(guides.each_ref().map(|guide| fs::read_to_string(guide).unwrap()), [*text; 2]);
        }
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn without_a_terminal_to_ask_on_no_instructions_are_written() {
    let (dir, guides) = guided("guide-silent", None);
    let run = galpi(&dir, &dir.join("plain"), &["install"]);
    assert!(run.ok && run.notes.contains("galpi install --instructions") && !run.notes.contains("[Y/n]"), "{}", run.notes);
    assert!(guides.iter().all(|guide| !guide.exists()));
    // An agent that cannot be registered gets no instructions either.
    fs::write(dir.join("home/.codex/config.toml"), "not = [toml").unwrap();
    assert!(!galpi(&dir, &dir.join("plain"), &["install", "--instructions"]).ok);
    assert!(guides[0].exists() && !guides[1].exists());
    assert!(!galpi(&dir, &dir.join("plain"), &["uninstall", "--instructions"]).ok, "uninstall always removes them, so it takes no flag");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn refresh_renews_the_instructions_that_are_there_and_nothing_else() {
    let (dir, guides) = guided("guide-refresh", None);
    fs::write(&guides[1], "mine\n\n<!-- galpi:start: of an older version -->\nold\n<!-- galpi:end -->\n").unwrap();
    let run = galpi(&dir, &dir.join("plain"), &["install", "--refresh"]);
    let text = fs::read_to_string(&guides[1]).unwrap();
    assert!(run.ok && run.lines.is_empty() && text.starts_with("mine\n\n<!-- galpi:start") && text.contains("`find_symbol`") && !text.contains("old\n"), "{text}\n{}", run.notes);
    assert!(!guides[0].exists() && !dir.join("home/.claude.json").exists() && !dir.join("home/.codex/config.toml").exists());
    // One that cannot be renewed does not keep the other from it.
    fs::write(&guides[0], "<!-- galpi:start -->\n").unwrap();
    fs::write(&guides[1], text.replace("`find_symbol`", "old")).unwrap();
    let run = galpi(&dir, &dir.join("plain"), &["install", "--refresh"]);
    assert!(!run.ok && run.notes.contains("not one pair") && fs::read_to_string(&guides[1]).unwrap() == text, "{}", run.notes);
    let _ = fs::remove_dir_all(dir);

    // Files we made are gone after a renewal and a removal.
    let (dir, guides) = guided("guide-renewed", None);
    assert!(galpi(&dir, &dir.join("plain"), &["install", "--instructions"]).ok);
    for guide in &guides {
        fs::write(guide, fs::read_to_string(guide).unwrap().replace("`find_symbol`", "old")).unwrap();
    }
    assert!(galpi(&dir, &dir.join("plain"), &["install", "--refresh"]).ok && galpi(&dir, &dir.join("plain"), &["uninstall"]).ok);
    for guide in &guides {
        assert!(!guide.exists() && !backup_of(guide).exists(), "{}", guide.display());
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn instructions_follow_an_agent_folder_that_was_moved() {
    let dir = scratch("guide-moved");
    for (name, variable, file) in [("claude", "CLAUDE_CONFIG_DIR", "rules/galpi.md"), ("codex", "CODEX_HOME", "AGENTS.md")] {
        let moved = dir.join(name);
        fs::create_dir_all(&moved).unwrap();
        let done = Command::new(env!("CARGO_BIN_EXE_galpi"))
            .args(["install", "--instructions", "--agent", name])
            .current_dir(dir.join("plain"))
            .env_clear()
            .env("HOME", dir.join("home"))
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("GIT_CEILING_DIRECTORIES", &dir)
            .env(variable, &moved)
            .output()
            .unwrap();
        assert!(done.status.success() && moved.join(file).is_file(), "{}", String::from_utf8_lossy(&done.stderr));
    }
    assert!(names_in(&dir.join("home")).is_empty());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn follows_a_config_location_the_agent_moved() {
    for row in documented() {
        let agent = AGENTS.iter().find(|agent| row["agent"] == agent.name).unwrap();
        for (variable, file) in row["moved"].as_object().into_iter().flatten() {
            let dir = scratch(&format!("moved-{}-{variable}", agent.name));
            // The variable names the file itself if no path under it is given.
            let (value, config) = match file.as_str().unwrap() {
                "" => (dir.join("moved.json"), dir.join("moved.json")),
                file => (dir.join("moved"), dir.join("moved").join(file)),
            };
            // There is a config at the default home location too. An agent using the moved location does not read it.
            let before = &fixtures(agent)[0].0;
            for config in [&config, &config_of(agent, &dir)] {
                fs::create_dir_all(config.parent().unwrap()).unwrap();
                fs::write(config, before).unwrap();
            }
            let done = Command::new(env!("CARGO_BIN_EXE_galpi"))
                .args(["install", "--agent", agent.name])
                .current_dir(dir.join("plain"))
                .env_clear()
                .env("HOME", dir.join("home"))
                .env("PATH", std::env::var_os("PATH").unwrap_or_default())
                .env("GIT_CEILING_DIRECTORIES", &dir)
                .env(variable, value)
                .output()
                .unwrap();
            assert!(done.status.success(), "{variable}: {}", String::from_utf8_lossy(&done.stderr));
            assert_eq!(servers(agent, &fs::read_to_string(&config).unwrap())["galpi"], (agent.entry)(&exe()), "{variable}");
            assert_eq!(fs::read_to_string(config_of(agent, &dir)).unwrap(), *before, "{variable}: the default location is not touched");
            let _ = fs::remove_dir_all(dir);
        }
    }
}

fn git(dir: &Path, args: &[&str]) {
    let done = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid", "-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
}

/// A repository with a file that defines `target` and a file that calls it.
fn repo(dir: &Path) -> PathBuf {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.ts"), "export function target() {\n  return 1;\n}\n").unwrap();
    fs::write(dir.join("src/app.ts"), "import { target } from './lib';\nexport const use = () => target();\n").unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "first"]);
    dir.to_path_buf()
}

#[test]
fn inside_a_project_builds_the_index_and_runs_the_first_query_with_the_registered_command() {
    let dir = scratch("project");
    let project = repo(&dir.join("repo"));
    for agent in AGENTS {
        fs::write(config_of(agent, &dir), &fixtures(agent)[0].0).unwrap();
    }
    // Run from a subfolder, the worktree containing that folder is the project.
    let run = galpi(&dir, &project.join("src"), &["install"]);
    let expected: Vec<String> = AGENTS.iter().map(|agent| format!("{}: registered", agent.name)).collect();
    assert!(run.ok && run.lines == expected, "{:?}\n{}", run.lines, run.notes);
    assert!(run.notes.contains("find_symbol `target`"), "{}", run.notes);
    assert!(project.join(".galpi/index.sqlite").is_file());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn outside_a_project_skips_index_and_first_query_and_says_so() {
    let dir = scratch("outside");
    fs::write(config_of(&AGENTS[0], &dir), &fixtures(&AGENTS[0])[0].0).unwrap();
    let run = galpi(&dir, &dir.join("plain"), &["install"]);
    assert!(run.ok && run.lines[0] == format!("{}: registered", AGENTS[0].name), "{:?}\n{}", run.lines, run.notes);
    assert!(run.notes.contains("no project here") && run.notes.contains("skipped"), "{}", run.notes);
    assert!(names_in(&dir.join("plain")).is_empty(), "writes nothing outside a project");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn passes_the_self_check_even_when_same_named_definitions_crowd_one_file() {
    let dir = scratch("crowded-definition");
    let project = dir.join("repo");
    fs::create_dir_all(&project).unwrap();
    let definitions = "function aaa() {}\n".repeat(60);
    fs::write(project.join("many.ts"), definitions).unwrap();
    git(&project, &["init", "-q"]);
    git(&project, &["add", "."]);
    git(&project, &["commit", "-q", "-m", "first"]);
    let agent = AGENTS.iter().find(|agent| agent.name == "claude").unwrap();
    fs::write(config_of(agent, &dir), &fixtures(agent)[0].0).unwrap();
    let run = galpi(&dir, &project, &["install", "--agent", agent.name]);
    assert!(run.ok && run.lines == ["claude: registered"], "{:?}\n{}", run.lines, run.notes);
    assert!(run.notes.contains("find_symbol `aaa`"), "{}", run.notes);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn install_fails_if_the_index_cannot_be_built() {
    let dir = scratch("unindexed");
    let project = repo(&dir.join("repo"));
    // A file where the index folder should be makes the index impossible to build.
    fs::write(project.join(".galpi"), "").unwrap();
    fs::write(config_of(&AGENTS[0], &dir), &fixtures(&AGENTS[0])[0].0).unwrap();
    let run = galpi(&dir, &project, &["install", "--agent", AGENTS[0].name]);
    assert!(!run.ok && run.lines[0].starts_with(&format!("{}: failed: self-check: ", AGENTS[0].name)), "{:?}\n{}", run.lines, run.notes);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn the_self_check_starts_and_queries_the_command_written_in_the_config() {
    let dir = scratch("checked");
    let (project, elsewhere) = (repo(&dir.join("repo")), repo(&dir.join("elsewhere")));
    for root in [&project, &elsewhere] {
        assert!(galpi(&dir, root, &["index"]).ok);
    }
    let agent = AGENTS.iter().find(|agent| matches!(agent.format, Format::Json { .. })).unwrap();
    let config = config_of(agent, &dir);
    let register = |script: String| {
        let entry = json!({ "galpi": { "command": "/bin/sh", "args": ["-c", script] } });
        fs::write(&config, json!({ agent.servers: entry }).to_string()).unwrap();
    };

    // Make the command written in the config leave a trace. If a remembered command had been started, there is no trace.
    let trace = dir.join("trace");
    register(format!("touch '{}' && exec '{}' serve", trace.display(), exe()));
    assert_eq!(check(&config, agent, &project, Some("target")), Ok(()));
    assert!(trace.exists());

    register("exit 0".to_string());
    assert!(check(&config, agent, &project, None).is_err(), "a server that does not answer is a failure");

    register(format!("cd '{}' && exec '{}' serve", elsewhere.display(), exe()));
    assert_eq!(check(&config, agent, &project, None), Ok(()));
    let bound = check(&config, agent, &project, Some("target"));
    assert!(bound.is_err(), "an answer from a server bound to another worktree does not count as the first query: {bound:?}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn status_is_strictly_read_only_and_classifies_agents() {
    let dir = scratch("status-agents");
    let project = repo(&dir.join("repo"));

    // Outside a git worktree: succeeds and reports no_project without touching the folder.
    let outside = galpi(&dir, &dir.join("plain"), &["status", "--json"]);
    assert!(outside.ok, "{}", outside.notes);
    let parsed: Value = serde_json::from_str(&outside.lines.join("\n")).unwrap();
    assert!(parsed["worktree"].is_null());
    assert_eq!(parsed["index"]["state"], "no_project");
    assert!(names_in(&dir.join("plain")).is_empty());

    // Set up each agent in a distinct state inside the isolated HOME.
    let claude = AGENTS.iter().find(|a| a.name == "claude").unwrap();
    let codex = AGENTS.iter().find(|a| a.name == "codex").unwrap();
    let cursor = AGENTS.iter().find(|a| a.name == "cursor").unwrap();
    fs::write(config_of(claude, &dir), serde_json::to_string(&json!({ "mcpServers": { "galpi": { "type": "stdio", "command": exe(), "args": ["serve"] } } })).unwrap()).unwrap();
    fs::write(config_of(codex, &dir), "[mcp_servers.galpi]\ncommand = \"/nonexistent/galpi-missing-bin\"\nargs = [\"serve\"]\n").unwrap();
    fs::write(config_of(cursor, &dir), "{ \"mcpServers\": { \"other\": { \"command\": \"/bin/echo\", \"args\": [] } } }").unwrap();

    // Inside an unindexed git worktree: must NOT create `.galpi/`.
    let run = galpi(&dir, &project, &["status", "--json"]);
    assert!(run.ok, "{}", run.notes);
    assert!(!project.join(".galpi").exists(), "galpi status must never create .galpi/");
    let parsed: Value = serde_json::from_str(&run.lines.join("\n")).unwrap();
    assert_eq!(parsed["index"]["state"], "missing");
    let by_name = |name: &str| parsed["agents"].as_array().unwrap().iter().find(|a| a["name"] == name).unwrap().clone();
    assert_eq!(by_name("claude")["status"], "registered");
    assert_eq!(by_name("claude")["matches_current"], true);
    assert_eq!(by_name("codex")["status"], "missing_binary");
    assert_eq!(by_name("cursor")["status"], "not_registered");
    assert_eq!(by_name("gemini")["status"], "not_found");

    // Malformed config reports unreadable rather than silently not_registered.
    fs::write(config_of(cursor, &dir), "{ not valid json").unwrap();
    let broken = galpi(&dir, &project, &["status", "--json"]);
    assert!(broken.ok, "{}", broken.notes);
    let parsed: Value = serde_json::from_str(&broken.lines.join("\n")).unwrap();
    let cursor_entry = parsed["agents"].as_array().unwrap().iter().find(|a| a["name"] == "cursor").unwrap();
    assert_eq!(cursor_entry["status"], "unreadable");
    assert!(cursor_entry["error"].as_str().is_some_and(|e| !e.is_empty()));

    // Human-readable output succeeds cleanly too.
    let human = galpi(&dir, &project, &["status"]);
    assert!(human.ok, "{}", human.notes);
    let text = human.lines.join("\n");
    assert!(text.contains("index: missing") && text.contains("claude: registered") && text.contains("codex: missing binary"), "{text}");
    assert!(!project.join(".galpi").exists());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn status_reports_ready_index_format_mismatch_and_plain_sqlite_read_only() {
    let dir = scratch("status-index");
    let project = repo(&dir.join("repo"));
    let other = repo(&dir.join("other"));
    assert!(galpi(&dir, &project, &["index"]).ok);

    // Ready index: exact counts, format, root match, and non-zero size.
    let ready = galpi(&dir, &project, &["status", "--json"]);
    assert!(ready.ok, "{}", ready.notes);
    let parsed: Value = serde_json::from_str(&ready.lines.join("\n")).unwrap();
    assert_eq!(parsed["index"]["state"], "ready");
    assert_eq!(parsed["index"]["format"], galpi::index::FORMAT);
    assert_eq!(parsed["index"]["root_matches"], true);
    assert!(parsed["index"]["counts"]["files"].as_i64().unwrap() >= 1);
    assert!(parsed["index"]["counts"]["symbols"].as_i64().unwrap() >= 1);
    assert_eq!(parsed["index"]["counts"]["stale"], 0);
    assert!(parsed["index"]["db_bytes"].as_u64().unwrap() > 0);

    // Mismatched root warning when inspecting another worktree's DB.
    let db_path = project.join(".galpi/index.sqlite");
    let mismatch_root = galpi(&dir, &other, &["status", "--db", db_path.to_str().unwrap()]);
    assert!(mismatch_root.ok, "{}", mismatch_root.notes);
    let text = mismatch_root.lines.join("\n");
    assert!(text.contains("index: ready") && text.contains("warning: index root"), "{text}");

    // Format mismatch is reported without rebuilding or modifying the file.
    let old_db = dir.join("old.sqlite");
    fs::copy(&db_path, &old_db).unwrap();
    let conn = rusqlite::Connection::open(&old_db).unwrap();
    conn.execute("UPDATE meta SET value = '999' WHERE key = 'format'", []).unwrap();
    drop(conn);
    let old_run = galpi(&dir, &project, &["status", "--db", old_db.to_str().unwrap(), "--json"]);
    assert!(old_run.ok, "{}", old_run.notes);
    let parsed: Value = serde_json::from_str(&old_run.lines.join("\n")).unwrap();
    assert_eq!(parsed["index"]["state"], "format_mismatch");
    assert_eq!(parsed["index"]["format"], "999");
    assert_eq!(parsed["index"]["expected_format"], galpi::index::FORMAT);

    // Plain non-galpi SQLite file is classified as not_an_index and left byte-for-byte untouched.
    let plain_db = dir.join("plain.sqlite");
    let conn = rusqlite::Connection::open(&plain_db).unwrap();
    conn.execute("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)", []).unwrap();
    drop(conn);
    let before = fs::read(&plain_db).unwrap();
    let plain_run = galpi(&dir, &project, &["status", "--db", plain_db.to_str().unwrap(), "--json"]);
    assert!(plain_run.ok, "{}", plain_run.notes);
    let parsed: Value = serde_json::from_str(&plain_run.lines.join("\n")).unwrap();
    assert_eq!(parsed["index"]["state"], "not_an_index");
    assert_eq!(fs::read(&plain_db).unwrap(), before);
    let _ = fs::remove_dir_all(dir);
}
