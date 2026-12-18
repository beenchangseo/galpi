//! 설치기 시험. `docs/design.md` 8절의 네 가지와 7절의 자체 점검이다.
//!
//! 시험마다 빈 홈 폴더를 만들어 그 안에서만 쓴다. 실행 파일은 환경 변수를 비우고 띄운다.
//! 시험을 돌리는 사람의 `CLAUDE_CONFIG_DIR` 같은 값이 새어 들어가면 진짜 설정 파일을 고치게 된다.
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use galpi::install::{AGENTS, Agent, Format, check, rewrite};
use serde_json::{Value, json};

/// 남의 내용이 든 JSON 설정. 통째로 다시 쓰면 달라지는 것들을 넣었다: 큰 정수, `1.50`, `é`,
/// 문자열 안의 `"mcpServers"` 와 중괄호, 다른 자리의 같은 키, 끝에 줄바꿈 없음.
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

/// 남의 내용이 든 TOML 설정. 주석, 고르지 않은 공백, 여러 줄 문자열, 하위 테이블, 테이블 배열이 있다.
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

/// 다른 서버가 이미 등록된 설정들. 둘째 값은 우리 등록이 시작할 것으로 기대하는 글이다. 그 파일의 들여쓰기를 따랐는지 본다.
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

/// 설치기가 등록하는 실행 명령. 지금 돌고 있는 실행 파일의 절대 경로다.
fn exe() -> String {
    fs::canonicalize(env!("CARGO_BIN_EXE_galpi")).unwrap().to_str().unwrap().to_string()
}

struct Run {
    ok: bool,
    /// 표준 출력. 에이전트마다 한 줄이다.
    lines: Vec<String>,
    notes: String,
}

/// `dir/home` 을 홈으로 삼아 실행 파일을 띄운다.
fn galpi(dir: &Path, cwd: &Path, args: &[&str]) -> Run {
    let done = Command::new(env!("CARGO_BIN_EXE_galpi"))
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .env("HOME", dir.join("home"))
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        // 시험 폴더 위쪽에 git 저장소가 있어도 그것을 프로젝트로 잡지 않는다.
        .env("GIT_CEILING_DIRECTORIES", dir)
        .output()
        .unwrap();
    Run {
        ok: done.status.success(),
        lines: String::from_utf8(done.stdout).unwrap().lines().map(str::to_string).collect(),
        notes: String::from_utf8_lossy(&done.stderr).into_owned(),
    }
}

/// 홈 아래 그 에이전트의 설정 파일 자리. 폴더를 만들어 둔다.
fn config_of(agent: &Agent, dir: &Path) -> PathBuf {
    let config = agent.config(&dir.join("home"), &|_| None);
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    config
}

/// `after` 가 `before` 에 한 덩어리를 끼워 넣은 것이면 그 덩어리를 준다. 원래 바이트가 하나라도 달라졌으면 None 이다.
fn inserted(before: &str, after: &str) -> Option<String> {
    let (before, after) = (before.as_bytes(), after.as_bytes());
    let head = before.iter().zip(after).take_while(|(a, b)| a == b).count();
    let tail = before[head..].iter().rev().zip(after[head..].iter().rev()).take_while(|(a, b)| a == b).count();
    (head + tail == before.len()).then(|| String::from_utf8_lossy(&after[head..after.len() - tail]).into_owned())
}

/// 설정에 등록된 서버들을 설치기의 코드를 거치지 않고 읽는다. 이름마다 `command` 와 `args`, 있으면 `type` 이다.
fn servers(format: &Format, text: &str) -> Value {
    match format {
        Format::Json { servers, .. } => {
            let root: Value = serde_json::from_str(text).unwrap_or_else(|error| panic!("JSON 이 아님: {error}\n{text}"));
            servers.iter().fold(&root, |value, key| &value[*key]).clone()
        }
        Format::Toml { servers } => {
            let doc: toml_edit::DocumentMut = text.parse().unwrap_or_else(|error| panic!("TOML 이 아님: {error}\n{text}"));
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

/// 우리 등록이 가져야 할 값.
fn ours(format: &Format, command: &str) -> Value {
    match format {
        Format::Json { typed: true, .. } => json!({ "type": "stdio", "command": command, "args": ["serve"] }),
        _ => json!({ "command": command, "args": ["serve"] }),
    }
}

/// 에이전트와 설정마다 새 홈을 만들어 시험한다. 넘기는 것은 (시험 폴더, 설정 파일, 처음 내용, 기대하는 시작 글)이다.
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
fn 한_번_실행하면_다른_등록은_바이트까지_그대로다() {
    each_fixture("once", |agent, dir, config, before, lead| {
        let run = galpi(dir, &dir.join("plain"), &["install", "--agent", agent.name]);
        assert!(run.ok && run.lines == [format!("{}: registered", agent.name)], "{:?}\n{}", run.lines, run.notes);
        let after = fs::read_to_string(config).unwrap();
        let piece = inserted(before, &after).unwrap_or_else(|| panic!("{}: 원래 바이트가 달라졌다\n{after}", agent.name));
        assert!(piece.contains(lead), "{}: 그 파일의 꼴을 따르지 않았다: {piece:?}", agent.name);
        assert_eq!(servers(&agent.format, &after)["galpi"], ours(&agent.format, &exe()), "{after}");
        assert_eq!(fs::read_to_string(backup_of(config)).unwrap(), before, "원본을 옆에 보관한다");
    });
}

#[test]
fn 두_번_실행한_결과는_한_번_실행한_결과와_같다() {
    each_fixture("twice", |agent, dir, config, before, _| {
        galpi(dir, &dir.join("plain"), &["install"]);
        let once = fs::read(config).unwrap();
        let run = galpi(dir, &dir.join("plain"), &["install"]);
        assert!(run.ok && run.lines.contains(&format!("{}: unchanged", agent.name)), "{:?}\n{}", run.lines, run.notes);
        assert_eq!(fs::read(config).unwrap(), once);
        assert_eq!(fs::read_to_string(backup_of(config)).unwrap(), before, "보관한 원본은 처음 것 그대로다");
    });
}

#[test]
fn 제거하면_설치_전의_바이트로_돌아간다() {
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
fn 한_에이전트의_쓰기가_실패해도_다른_에이전트는_등록된다() {
    use std::os::unix::fs::PermissionsExt;
    for broken in AGENTS {
        let dir = scratch(&format!("isolated-{}", broken.name));
        for agent in AGENTS {
            fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
        }
        // 임시 파일을 설정 파일 옆에 쓰므로 그 폴더에 쓸 수 없으면 쓰기가 실패한다.
        let config = config_of(broken, &dir);
        let (folder, before) = (config.parent().unwrap(), fs::read(&config).unwrap());
        let entries = names_in(folder);
        fs::set_permissions(folder, fs::Permissions::from_mode(0o555)).unwrap();
        assert!(fs::write(folder.join("probe"), "").is_err(), "읽기 전용 폴더에 쓸 수 있는 사용자(root)로는 이 시험을 돌릴 수 없다");

        let run = galpi(&dir, &dir.join("plain"), &["install"]);
        fs::set_permissions(folder, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!run.ok, "하나라도 실패하면 실패로 끝난다: {:?}", run.lines);
        for (agent, line) in AGENTS.iter().zip(&run.lines) {
            match agent.name == broken.name {
                true => assert!(line.starts_with(&format!("{}: failed: ", agent.name)), "{line}"),
                false => assert_eq!(*line, format!("{}: registered", agent.name)),
            }
        }
        assert_eq!(fs::read(&config).unwrap(), before, "실패한 쪽의 설정은 그대로다");
        assert_eq!(names_in(folder), entries, "임시 파일이나 보관본을 남기지 않는다");
        let _ = fs::remove_dir_all(dir);
    }
}

/// 설정에 다른 서버 하나를 더 등록한 내용. 다른 프로그램이 그 사이에 쓴 것을 흉내 낸다.
fn with_late(format: &Format, text: &str) -> String {
    match format {
        Format::Json { .. } => text.replacen("\"other\":", "\"late\":{\"command\":\"/bin/true\"},\"other\":", 1),
        Format::Toml { .. } => format!("{text}\n[mcp_servers.late]\ncommand = \"/bin/true\"\n"),
    }
}

#[test]
fn 읽은_뒤에_끼어든_다른_등록은_최종_설정에_남는다() {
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
        assert!(inserted(&raced, &after).is_some(), "{}: 끼어든 내용의 바이트가 달라졌다\n{after}", agent.name);
        let found = servers(&agent.format, &after);
        assert_eq!(found["galpi"], ours(&agent.format, "/opt/galpi"));
        assert_eq!(found["late"]["command"], "/bin/true", "{after}");
    });
}

#[test]
fn 설정이_계속_바뀌면_포기하고_우리_것을_쓰지_않는다() {
    each_fixture("restless", |agent, _, config, before, _| {
        let mut latest = before.to_string();
        let changed = rewrite(config, &agent.format, Some("/opt/galpi"), || {
            latest.push('\n');
            fs::write(config, &latest).unwrap();
        });
        assert!(changed.is_err(), "{changed:?}");
        assert_eq!(fs::read_to_string(config).unwrap(), latest);
        let left = names_in(config.parent().unwrap());
        assert!(!left.iter().any(|name| name.ends_with(".tmp")), "임시 파일을 남기지 않는다: {left:?}");
    });
}

#[test]
fn 읽을_수_없는_설정은_건드리지_않는다() {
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
                assert!(!format!("{:?}{}", run.lines, run.notes).contains("s3cret-value"), "설정 파일의 내용을 출력에 싣지 않는다");
            }
            assert_eq!(fs::read_to_string(&config).unwrap(), *text);
            assert_eq!(names_in(config.parent().unwrap()), entries, "임시 파일이나 보관본을 남기지 않는다");
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn 같은_테이블을_다르게_적어도_이미_있는_등록으로_본다() {
    let spellings = [
        "[mcp_servers.other]\ncommand = \"x\"\n\n[mcp_servers.\"galpi\"]\ncommand = \"@\"\nargs = [\"serve\"]\n",
        "['mcp_servers'.other]\ncommand = \"x\"\n\n['mcp_servers'.'galpi']\ncommand = '@'\nargs = ['serve']\n",
        "# note\n[mcp_servers]\nother = { command = \"x\" }\ngalpi = { command = \"@\", args = [\"serve\"] }\n",
        "[mcp_servers]\nother.command = \"x\"\ngalpi.command = \"@\"\ngalpi.args = [\"serve\"]\n",
        "mcp_servers = { other = { command = \"x\" }, galpi = { command = \"@\", args = [\"serve\"] } }\n",
        "mcp_servers.other.command = \"x\"\nmcp_servers.galpi.command = \"@\"\nmcp_servers.galpi.args = [\"serve\"]\n",
        // 에이전트가 우리 등록 아래에 덧붙인 항목은 우리가 쓰는 항목이 같으면 그대로 둔다.
        "[mcp_servers.galpi]\ncommand = \"@\"\nargs = [\"serve\"]\nenabled = true\n\n[mcp_servers.galpi.tools.find_symbol]\napproval_mode = \"approve\"\n\n[mcp_servers.other]\ncommand = \"x\"\n",
    ];
    for agent in AGENTS.iter().filter(|agent| matches!(agent.format, Format::Toml { .. })) {
        for (nth, spelling) in spellings.iter().enumerate() {
            let dir = scratch(&format!("spelled-{}-{nth}", agent.name));
            let config = config_of(agent, &dir);

            // 실행 명령까지 같으면 한 글자도 바꾸지 않는다.
            let same = spelling.replace('@', &exe());
            fs::write(&config, &same).unwrap();
            let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: unchanged", agent.name)], "{same}: {:?}\n{}", run.lines, run.notes);
            assert_eq!(fs::read_to_string(&config).unwrap(), same);

            // 실행 명령이 다르면 그 등록을 바꿔 쓴다. 등록이 둘이 되지 않는다.
            fs::write(&config, spelling.replace('@', "/old/galpi")).unwrap();
            let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: registered", agent.name)], "{spelling}: {:?}\n{}", run.lines, run.notes);
            let after = fs::read_to_string(&config).unwrap();
            let found = servers(&agent.format, &after);
            assert_eq!(found["galpi"], ours(&agent.format, &exe()), "{after}");
            assert_eq!((found["other"]["command"].as_str(), found.as_object().unwrap().len()), (Some("x"), 2), "{after}");
            assert_eq!(after.matches("/old/galpi").count() + after.matches("galpi.tools").count(), 0, "옛 등록이 남았다: {after}");

            let run = galpi(&dir, &dir.join("plain"), &["uninstall", "--agent", agent.name]);
            assert!(run.ok && run.lines == [format!("{}: removed", agent.name)], "{:?}", run.lines);
            let found = servers(&agent.format, &fs::read_to_string(&config).unwrap());
            assert_eq!((found["other"]["command"].as_str(), found.as_object().unwrap().len()), (Some("x"), 1));
            let _ = fs::remove_dir_all(dir);
        }
    }
}

#[test]
fn 다시_쓰면_남의_바이트가_바뀌는_설정은_고치지_않는다() {
    // toml_edit 는 CRLF 를 LF 로 바꿔 쓰고, 같은 윗 테이블 이름을 머리마다 다르게 적은 것을 한 가지로 맞춰 쓴다.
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
fn 서버_묶음이_비었거나_없어도_우리_등록만_더한다() {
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
fn 설정_파일이_없으면_우리_등록만_든_파일을_만든다() {
    use std::os::unix::fs::PermissionsExt;
    for agent in AGENTS {
        let dir = scratch(&format!("fresh-{}", agent.name));
        let config = config_of(agent, &dir);
        // 설정 파일은 없고 에이전트의 폴더만 있다. 깔았지만 아직 설정을 쓴 적이 없는 상태다.
        fs::create_dir_all(dir.join("home").join(format!(".{}", agent.name))).unwrap();
        let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
        assert!(run.ok && run.lines == [format!("{}: registered", agent.name)], "{:?}\n{}", run.lines, run.notes);
        let after = fs::read_to_string(&config).unwrap();
        assert_eq!(servers(&agent.format, &after), json!({ "galpi": ours(&agent.format, &exe()) }), "{after}");
        if let Format::Json { .. } = agent.format {
            assert_eq!(serde_json::from_str::<Value>(&after).unwrap().as_object().unwrap().len(), 1, "{after}");
        }
        assert_eq!(fs::metadata(&config).unwrap().permissions().mode() & 0o777, 0o600, "토큰이 들어갈 수 있는 파일이다");
        assert!(!backup_of(&config).exists(), "보관할 원본이 없었다");
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn 설정_파일의_권한과_링크를_그대로_둔다() {
    use std::os::unix::fs::PermissionsExt;
    for agent in AGENTS {
        let dir = scratch(&format!("linked-{}", agent.name));
        let (config, real) = (config_of(agent, &dir), dir.join("dotfiles-config"));
        fs::write(&real, &fixtures(&agent.format)[0].0).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &config).unwrap();
        let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", agent.name]);
        assert!(run.ok, "{:?}\n{}", run.lines, run.notes);
        assert!(fs::symlink_metadata(&config).unwrap().file_type().is_symlink(), "링크를 보통 파일로 바꾸지 않는다");
        assert_eq!(servers(&agent.format, &fs::read_to_string(&real).unwrap())["galpi"], ours(&agent.format, &exe()));
        assert_eq!(fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o640);
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn 없는_에이전트는_실패가_아니고_고른_에이전트만_다룬다() {
    let dir = scratch("absent");
    let run = galpi(&dir, &dir.join("plain"), &["install"]);
    let expected: Vec<String> = AGENTS.iter().map(|agent| format!("{}: not found", agent.name)).collect();
    assert!(run.ok && run.lines == expected, "{:?}\n{}", run.lines, run.notes);
    assert!(names_in(&dir.join("home")).is_empty(), "없는 에이전트의 설정을 만들지 않는다");

    for agent in AGENTS {
        fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
    }
    let run = galpi(&dir, &dir.join("plain"), &["install", "--agent", "codex,claude"]);
    assert!(run.ok && run.lines == ["codex: registered", "claude: registered"], "{:?}\n{}", run.lines, run.notes);
    for agent in AGENTS.iter().filter(|agent| !matches!(agent.name, "codex" | "claude")) {
        assert_eq!(fs::read_to_string(config_of(agent, &dir)).unwrap(), fixtures(&agent.format)[0].0);
    }
    assert!(!galpi(&dir, &dir.join("plain"), &["install", "--agent", "nobody"]).ok);
    assert!(!galpi(&dir, &dir.join("plain"), &["install", "--root", "."]).ok, "에이전트가 서버를 띄우는 조건과 달라지므로 폴더를 받지 않는다");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 에이전트가_옮겨_둔_설정_자리를_따른다() {
    let dir = scratch("moved");
    let moved = [("claude", "CLAUDE_CONFIG_DIR", ".claude.json"), ("codex", "CODEX_HOME", "config.toml"), ("gemini", "GEMINI_CLI_HOME", ".gemini/settings.json")];
    let mut command = Command::new(env!("CARGO_BIN_EXE_galpi"));
    command.arg("install").current_dir(dir.join("plain")).env_clear().env("HOME", dir.join("home")).env("PATH", std::env::var_os("PATH").unwrap_or_default());
    for (name, variable, file) in moved {
        let config = dir.join(name).join(file);
        fs::create_dir_all(config.parent().unwrap()).unwrap();
        command.env(variable, dir.join(name));
        // 홈의 기본 자리에도 설정이 있다. 옮겨 둔 자리를 쓰는 에이전트는 이것을 읽지 않는다.
        let agent = AGENTS.iter().find(|agent| agent.name == name).unwrap();
        fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
    }
    let done = command.env("GIT_CEILING_DIRECTORIES", &dir).output().unwrap();
    assert!(done.status.success(), "{}", String::from_utf8_lossy(&done.stderr));
    for (name, _, file) in moved {
        let agent = AGENTS.iter().find(|agent| agent.name == name).unwrap();
        let after = fs::read_to_string(dir.join(name).join(file)).unwrap();
        assert_eq!(servers(&agent.format, &after), json!({ "galpi": ours(&agent.format, &exe()) }), "{name}: {after}");
        assert_eq!(fs::read_to_string(config_of(agent, &dir)).unwrap(), fixtures(&agent.format)[0].0, "{name}: 기본 자리는 건드리지 않는다");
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

/// `target` 을 정의한 파일과 그것을 부르는 파일이 있는 저장소.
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
fn 프로젝트_안에서는_색인을_만들고_등록한_명령으로_첫_질의까지_한다() {
    let dir = scratch("project");
    let project = repo(&dir.join("repo"));
    for agent in AGENTS {
        fs::write(config_of(agent, &dir), &fixtures(&agent.format)[0].0).unwrap();
    }
    // 하위 폴더에서 돌려도 그 폴더가 든 worktree 가 프로젝트다.
    let run = galpi(&dir, &project.join("src"), &["install"]);
    let expected: Vec<String> = AGENTS.iter().map(|agent| format!("{}: registered", agent.name)).collect();
    assert!(run.ok && run.lines == expected, "{:?}\n{}", run.lines, run.notes);
    assert!(run.notes.contains("find_symbol `target`"), "{}", run.notes);
    assert!(project.join(".galpi/index.sqlite").is_file());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 프로젝트_밖에서는_색인과_첫_질의를_건너뛰고_그렇게_알린다() {
    let dir = scratch("outside");
    fs::write(config_of(&AGENTS[0], &dir), &fixtures(&AGENTS[0].format)[0].0).unwrap();
    let run = galpi(&dir, &dir.join("plain"), &["install"]);
    assert!(run.ok && run.lines[0] == format!("{}: registered", AGENTS[0].name), "{:?}\n{}", run.lines, run.notes);
    assert!(run.notes.contains("no project here") && run.notes.contains("skipped"), "{}", run.notes);
    assert!(names_in(&dir.join("plain")).is_empty(), "프로젝트가 아니면 아무것도 쓰지 않는다");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 같은_이름의_정의가_한_파일에_몰려도_설치_자체_점검을_통과한다() {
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
fn 색인을_만들지_못하면_설치는_실패다() {
    let dir = scratch("unindexed");
    let project = repo(&dir.join("repo"));
    // 색인 폴더 자리에 파일이 있으면 색인을 만들 수 없다.
    fs::write(project.join(".galpi"), "").unwrap();
    fs::write(config_of(&AGENTS[0], &dir), &fixtures(&AGENTS[0].format)[0].0).unwrap();
    let run = galpi(&dir, &project, &["install", "--agent", AGENTS[0].name]);
    assert!(!run.ok && run.lines[0].starts_with(&format!("{}: failed: self-check: ", AGENTS[0].name)), "{:?}\n{}", run.lines, run.notes);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 자체_점검은_설정_파일에_적힌_명령을_띄워_묻는다() {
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

    // 설정에 적힌 명령이 돈 흔적을 남기게 한다. 기억해 둔 명령을 띄웠다면 흔적이 없다.
    let trace = dir.join("trace");
    register(format!("touch '{}' && exec '{}' serve", trace.display(), exe()));
    assert_eq!(check(&config, &agent.format, &project, Some("target")), Ok(()));
    assert!(trace.exists());

    register("exit 0".to_string());
    assert!(check(&config, &agent.format, &project, None).is_err(), "답하지 않는 서버는 실패다");

    register(format!("cd '{}' && exec '{}' serve", elsewhere.display(), exe()));
    assert_eq!(check(&config, &agent.format, &project, None), Ok(()));
    let bound = check(&config, &agent.format, &project, Some("target"));
    assert!(bound.is_err(), "다른 worktree 에 묶인 서버의 답은 첫 질의로 치지 않는다: {bound:?}");
    let _ = fs::remove_dir_all(dir);
}
