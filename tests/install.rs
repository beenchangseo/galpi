//! Installer tests: the four installer cases and the self-check.
//!
//! Each test makes an empty home folder and writes only inside it. The binary is started with an emptied environment.
//! If values such as the tester's `CLAUDE_CONFIG_DIR` leaked in, the tests would edit real config files.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use galpi::install::{AGENTS, Agent, Format, check, rewrite};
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

/// Configs where another server is already registered. The second value is the text our entry is expected to start with, to check that the file's indentation was followed.
fn fixtures(format: &Format) -> Vec<(String, &'static str)> {
    match format {
        Format::Json { .. } => vec![
            (STATE.to_string(), ",\n    \"galpi\": {\n      \""),
            (STATE.replace("  ", "\t") + "\n", ",\n\t\t\"galpi\": {\n\t\t\t\""),
            (STATE.replace("  ", "    "), ",\n        \"galpi\": {\n            \""),
            (COMPACT.to_string(), ",\"galpi\":{\""),
            (ONE_LINE.to_string(), ", \"galpi\": {\""),
        ],
        Format::Toml { .. } => vec![
            (CONFIG.to_string(), "mcp_servers.galpi]\n"),
            (CONFIG.trim_end().to_string(), "mcp_servers.galpi]\n"),
            ("[mcp_servers.other]\ncommand = \"x\"\n".to_string(), "[mcp_servers.galpi]\n"),
            ("[mcp_servers.other]\ncommand = \"x\"".to_string(), "[mcp_servers.galpi]\n"),
        ],
    }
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

/// Reads the servers registered in a config without going through the installer's code. Per name: `command`, `args` and, if present, `type`.
fn servers(format: &Format, text: &str) -> Value {
    match format {
        Format::Json { servers, .. } => {
            let root: Value = serde_json::from_str(text).unwrap_or_else(|error| panic!("not JSON: {error}\n{text}"));
            servers.iter().fold(&root, |value, key| &value[*key]).clone()
        }
        Format::Toml { servers } => {
            let doc: toml_edit::DocumentMut = text.parse().unwrap_or_else(|error| panic!("not TOML: {error}\n{text}"));
            let mut table: &dyn toml_edit::TableLike = doc.as_table();
            for key in *servers {
                let Some(inner) = table.get(key).and_then(toml_edit::Item::as_table_like) else { return Value::Null };
                table = inner;
            }
            let mut found = serde_json::Map::new();
            for (name, server) in table.iter() {
                let server = server.as_table_like().unwrap();
                let args: Option<Vec<&str>> = server.get("args").and_then(|args| args.as_array()).map(|args| args.iter().filter_map(|arg| arg.as_str()).collect());
                found.insert(name.to_string(), json!({ "command": server.get("command").and_then(|command| command.as_str()), "args": args }));
            }
            Value::Object(found)
        }
    }
}

/// The values our entry must have.
fn ours(format: &Format, command: &str) -> Value {
    match format {
        Format::Json { typed: true, .. } => json!({ "type": "stdio", "command": command, "args": ["serve"] }),
        _ => json!({ "command": command, "args": ["serve"] }),
    }
}

/// Tests each agent and config in a fresh home. Passes (test folder, config file, initial content, expected starting text).
fn each_fixture(name: &str, test: impl Fn(&Agent, &Path, &Path, &str, &str)) {
    for agent in AGENTS {
        for (nth, (text, lead)) in fixtures(&agent.format).into_iter().enumerate() {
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
        assert!(piece.contains(lead), "{}: did not follow the file's format: {piece:?}", agent.name);
        assert_eq!(servers(&agent.format, &after)["galpi"], ours(&agent.format, &exe()), "{after}");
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
    for broken in AGENTS {
        let dir = scratch(&format!("isolated-{}", broken.name));
        for agent in AGENTS {
            fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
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
fn with_late(format: &Format, text: &str) -> String {
    match format {
        Format::Json { .. } => text.replacen("\"other\":", "\"late\":{\"command\":\"/bin/true\"},\"other\":", 1),
        Format::Toml { .. } => format!("{text}\n[mcp_servers.late]\ncommand = \"/bin/true\"\n"),
    }
}

#[test]
fn an_entry_added_after_our_read_stays_in_the_final_config() {
    each_fixture("raced", |agent, _, config, before, _| {
        let raced = with_late(&agent.format, before);
        let mut calls = 0;
        let changed = rewrite(config, &agent.format, Some("/opt/galpi"), || {
            calls += 1;
            if calls == 1 {
                fs::write(config, &raced).unwrap();
            }
        });
        assert_eq!(changed, Ok(true));
        let after = fs::read_to_string(config).unwrap();
        assert!(inserted(&raced, &after).is_some(), "{}: bytes of the inserted content changed\n{after}", agent.name);
        let found = servers(&agent.format, &after);
        assert_eq!(found["galpi"], ours(&agent.format, "/opt/galpi"));
        assert_eq!(found["late"]["command"], "/bin/true", "{after}");
    });
}

#[test]
fn a_config_that_keeps_changing_makes_us_give_up_without_writing() {
    each_fixture("restless", |agent, _, config, before, _| {
        let mut latest = before.to_string();
        let changed = rewrite(config, &agent.format, Some("/opt/galpi"), || {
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
    for agent in AGENTS {
        let broken: &[&str] = match agent.format {
            Format::Json { .. } => &["{\"mcpServers\": {", "{\"mcpServers\": []}", "[]", "// note\n{}"],
            Format::Toml { .. } => &["token = \"s3cret-value\"\n[mcp_servers", "mcp_servers = 1\n"],
        };
        for (nth, text) in broken.iter().enumerate() {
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
    for agent in AGENTS.iter().filter(|agent| matches!(agent.format, Format::Toml { .. })) {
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
            let found = servers(&agent.format, &after);
            assert_eq!(found["galpi"], ours(&agent.format, &exe()), "{after}");
            assert_eq!((found["other"]["command"].as_str(), found.as_object().unwrap().len()), (Some("x"), 2), "{after}");
            assert_eq!(after.matches("/old/galpi").count() + after.matches("galpi.tools").count(), 0, "the old entry remains: {after}");

            let run = galpi(&dir, &dir.join("plain"), &["uninstall", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: removed", agent.name)], "{:?}", run.lines);
            let found = servers(&agent.format, &fs::read_to_string(&config).unwrap());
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
    for agent in AGENTS.iter().filter(|agent| matches!(agent.format, Format::Toml { .. })) {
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
    for agent in AGENTS {
        let texts: &[&str] = match agent.format {
            Format::Json { .. } => &["{\n  \"n\": 1.50,\n  \"mcpServers\": {}\n}\n", "{\n\t\"n\": 1.50\n}", "{}", "", "{\"n\":1.50}"],
            Format::Toml { .. } => &["model = \"m\"  # keep\n", "", "model = \"m\"\n\n[profiles.a]\nmodel = \"n\"\n"],
        };
        for (nth, before) in texts.iter().enumerate() {
            let dir = scratch(&format!("bare-{}-{nth}", agent.name));
            let config = config_of(agent, &dir);
            fs::write(&config, before).unwrap();
            let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: registered", agent.name)], "{before:?}: {:?}\n{}", run.lines, run.notes);
            let after = fs::read_to_string(&config).unwrap();
            if !before.is_empty() && *before != "{}" {
                assert!(inserted(before, &after).is_some(), "{before:?} -> {after:?}");
            }
            assert_eq!(servers(&agent.format, &after), json!({ "galpi": ours(&agent.format, &exe()) }), "{after}");
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn a_missing_config_file_is_created_with_only_our_entry() {
    use std::os::unix::fs::PermissionsExt;
    for agent in AGENTS {
        let dir = scratch(&format!("fresh-{}", agent.name));
        let config = config_of(agent, &dir);
        // No config file, only the agent's folder: installed but has never written a config.
        fs::create_dir_all(dir.join("home").join(format!(".{}", agent.name))).unwrap();
        let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
        assert!(run.ok && run.lines == [format!("{}: registered", agent.name)], "{:?}\n{}", run.lines, run.notes);
        let after = fs::read_to_string(&config).unwrap();
        assert_eq!(servers(&agent.format, &after), json!({ "galpi": ours(&agent.format, &exe()) }), "{after}");
        if let Format::Json { .. } = agent.format {
            assert_eq!(serde_json::from_str::<Value>(&after).unwrap().as_object().unwrap().len(), 1, "{after}");
        }
        assert_eq!(fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600, "the file may hold tokens");
        assert!(!backup_of(&config).exists(), "there was no original to keep");
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn config_permissions_and_symlinks_are_kept() {
    use std::os::unix::fs::PermissionsExt;
    for agent in AGENTS {
        let dir = scratch(&format!("linked-{}", agent.name));
        let (config, real) = (config_of(agent, &dir), dir.join("dotfiles-config"));
        fs::write(&real, &fixtures(&agent.format)[0].0).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &config).unwrap();
        let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
        assert!(run.ok, "{:?}\n{}", run.lines, run.notes);
        assert!(fs::symlink_metadata(&config).unwrap().file_type().is_symlink(), "a symlink is not replaced by a regular file");
        assert_eq!(servers(&agent.format, &fs::read_to_string(&real).unwrap())["galpi"], ours(&agent.format, &exe()));
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn a_missing_agent_is_not_a_failure_and_only_chosen_agents_are_handled() {
    let dir = scratch("absent");
    let run = galpi(&dir, &dir.join("plain"), &["install"]);
    let expected: Vec<String> = AGENTS.iter().map(|agent| format!("{}: not found", agent.name)).collect();
    assert!(run.ok && run.lines == expected, "{:?}\n{}", run.lines, run.notes);
    assert!(names_in(&dir.join("home")).is_empty(), "no config is created for a missing agent");

    for agent in AGENTS {
        fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
    }
    let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", "codex,claude"]);
    assert!(run.ok && run.lines == ["codex: registered", "claude: registered"], "{:?}\n{}", run.lines, run.notes);
    for agent in AGENTS.iter().filter(|agent| !matches!(agent.name, "codex" | "claude")) {
        assert_eq!(fs::read_to_string(config_of(agent, &dir)).unwrap(), fixtures(&agent.format)[0].0);
    }
    assert!(!galpi(&dir, &dir.join("plain"), &["install", "--agent", "nobody"]).ok);
    assert!(!galpi(&dir, &dir.join("plain"), &["install", "--root", "."]).ok, "takes no folder, because that would differ from how the agent starts the server");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn follows_a_config_location_the_agent_moved() {
    let dir = scratch("moved");
    let moved = [("claude", "CLAUDE_CONFIG_DIR", ".claude.json"), ("codex", "CODEX_HOME", "config.toml"), ("gemini", "GEMINI_CLI_HOME", ".gemini/settings.json")];
    let mut command = Command::new(env!("CARGO_BIN_EXE_galpi"));
    command.arg("install").current_dir(dir.join("plain")).env_clear().env("HOME", dir.join("home")).env("PATH", std::env::var_os("PATH").unwrap_or_default());
    for (name, variable, file) in moved {
        let config = dir.join(name).join(file);
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        command.env(variable, dir.join(name));
        // There is a config at the default home location too. An agent using the moved location does not read it.
        let agent = AGENTS.iter().find(|agent| agent.name == name).unwrap();
        fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
    }
    let done = command.env("GIT_CEILING_DIRECTORIES", &dir).output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    for (name, _, file) in moved {
        let agent = AGENTS.iter().find(|agent| agent.name == name).unwrap();
        let after = fs::read_to_string(dir.join(name).join(file)).unwrap();
        assert_eq!(servers(&agent.format, &after), json!({ "galpi": ours(&agent.format, &exe()) }), "{name}: {after}");
        assert_eq!(fs::read_to_string(config_of(agent, &dir)).unwrap(), fixtures(&agent.format)[0].0, "{name}: the default location is not touched");
    }
    let _ = fs::remove_dir_all(dir);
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
        fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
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
    fs::write(config_of(&AGENTS[0], &dir), &fixtures(&AGENTS[0].format)[0].0).unwrap();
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
    fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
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
    fs::write(config_of(&AGENTS[0], &dir), &fixtures(&AGENTS[0].format)[0].0).unwrap();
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
    let Format::Json { servers: keys, .. } = agent.format else { unreachable!() };
    let register = |script: String| {
        let entry = json!({ "galpi": { "command": "/bin/sh", "args": ["-c", script] } });
        fs::write(&config, keys.iter().rev().fold(entry, |inner, key| json!({ *key: inner })).to_string()).unwrap();
    };

    // Make the command written in the config leave a trace. If a remembered command had been started, there is no trace.
    let trace = dir.join("trace");
    register(format!("touch '{}' && exec '{}' serve", trace.display(), exe()));
    assert_eq!(check(&config, &agent.format, &project, Some("target")), Ok(()));
    assert!(trace.exists());

    register("exit 0".to_string());
    assert!(check(&config, &agent.format, &project, None).is_err(), "a server that does not answer is a failure");

    register(format!("cd '{}' && exec '{}' serve", elsewhere.display(), exe()));
    assert_eq!(check(&config, &agent.format, &project, None), Ok(()));
    let bound = check(&config, &agent.format, &project, Some("target"));
    assert!(bound.is_err(), "an answer from a server bound to another worktree does not count as the first query: {bound:?}");
    let _ = fs::remove_dir_all(dir);
}
