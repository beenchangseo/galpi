//! 띄운 서버와 표준 입출력으로 MCP 를 주고받으며 보는 시험. `docs/design.md` 2절과 4절이다.
//!
//! 서버 쪽 MCP 부품을 쓰지 않고 JSON 줄을 직접 주고받는다. 부품이 양쪽에서 같은 식으로 틀리면 모르기 때문이다.
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use galpi::{index::{Index, default_db}, query::{Pending, Request, find, render}};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};

const WAIT: Duration = Duration::from_secs(20);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("galpi-mcp-{}-{name}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::canonicalize(dir).unwrap()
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

/// `target` 을 정의한 파일과, 그것을 가져와 `callers` 번 부르는 파일이 있는 저장소.
fn repo(dir: &Path, callers: usize) {
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("src/lib.ts"), "export function target() {\n  return 1;\n}\n").unwrap();
    let calls: String = (0..callers).map(|n| format!("export function use{n}() {{ return target(); }}\n")).collect();
    fs::write(dir.join("src/app.ts"), format!("import {{ target }} from './lib';\n{calls}")).unwrap();
    git(dir, &["init", "-q"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "first"]);
}

struct Client {
    child: Child,
    stdin: ChildStdin,
    lines: mpsc::Receiver<String>,
    /// 서버가 표준 오류에 쓴 줄. 받은 줄은 시험의 출력으로도 옮긴다.
    errors: mpsc::Receiver<String>,
    next: u64,
}

impl Client {
    fn start(cwd: &Path, args: &[&str]) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_galpi"))
            .arg("serve")
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let (send, lines) = mpsc::channel();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || stdout.lines().map_while(Result::ok).for_each(|line| drop(send.send(line))));
        let (told, errors) = mpsc::channel();
        let stderr = BufReader::new(child.stderr.take().unwrap());
        std::thread::spawn(move || {
            stderr.lines().map_while(Result::ok).for_each(|line| {
                eprintln!("{line}");
                drop(told.send(line));
            })
        });
        Client { stdin: child.stdin.take().unwrap(), child, lines, errors, next: 0 }
    }

    /// 2025-11-25 판까지의 방식: initialize 를 주고받은 뒤에 쓴다.
    fn handshake(cwd: &Path, args: &[&str]) -> Client {
        let mut client = Client::start(cwd, args);
        client.greet();
        client
    }

    fn greet(&mut self) {
        let hello = self.request(
            "initialize",
            json!({ "protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": { "name": "test", "version": "0" } }),
        );
        assert_eq!(hello["result"]["protocolVersion"], "2025-11-25", "{hello}");
        self.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }));
    }

    /// 서버가 표준 오류에 `wanted` 가 든 줄을 쓸 때까지 기다린다.
    fn told(&self, wanted: &str) -> String {
        loop {
            let line = self.errors.recv_timeout(WAIT).unwrap_or_else(|_| panic!("서버가 \"{wanted}\" 를 쓰지 않음"));
            if line.contains(wanted) {
                return line;
            }
        }
    }

    fn send(&mut self, message: Value) {
        writeln!(self.stdin, "{message}").unwrap();
        self.stdin.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let id = self.next;
        self.send(json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
        loop {
            let line = self.lines.recv_timeout(WAIT).unwrap_or_else(|_| panic!("{method}: 답이 오지 않음"));
            let message: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("JSON 이 아닌 줄: {line}"));
            if message["id"] == id {
                return message;
            }
        }
    }

    /// 질의 도구를 부른다. 돌려주는 것은 (오류로 표시됐나, 응답의 글)이다.
    fn find(&mut self, arguments: Value) -> (bool, String) {
        let answer = self.request("tools/call", json!({ "name": "find_symbol", "arguments": arguments }));
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("본문이 없음: {answer}"));
        (result["isError"] == true, text.to_string())
    }

    /// 처음 색인이 끝날 때까지 기다렸다가 답을 받는다. 그동안의 "아직 준비 중" 거절은 기다릴 일이다.
    fn find_settled(&mut self, arguments: Value) -> String {
        let began = Instant::now();
        loop {
            let (failed, answer) = self.find(arguments.clone());
            if !refreshing(&answer) {
                assert!(!failed, "{answer}");
                return answer;
            }
            assert!(!failed || error(&answer) == Some("not_ready"), "{answer}");
            assert!(began.elapsed() < WAIT, "갱신이 끝나지 않음: {answer}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// 아래는 답의 글을 에이전트가 읽듯이 읽는다.

/// 첫 줄 "worktree <폴더> @ <커밋>.<색인 상태의 지문>" 의 (폴더, 커밋, 지문).
fn head(answer: &str) -> (&str, &str, &str) {
    let first = answer.lines().next().and_then(|line| line.strip_prefix("worktree ")?.rsplit_once(" @ "));
    let (root, revision) = first.unwrap_or_else(|| panic!("첫 줄이 시점이 아님: {answer}"));
    let (commit, index) = revision.split_once('.').unwrap();
    (root, commit, index)
}

fn refreshing(answer: &str) -> bool {
    answer.lines().nth(1).is_some_and(|line| line.starts_with("refreshing: "))
}

/// 거절이면 "error <종류>: <설명>" 줄의 종류.
fn error(answer: &str) -> Option<&str> {
    answer.lines().take(3).find_map(|line| Some(line.strip_prefix("error ")?.split_once(": ")?.0))
}

/// 시점 줄 뒤의 줄들. 답 전체가 정해진 글일 때 통째로 견준다.
fn body(answer: &str) -> Vec<&str> {
    answer.lines().skip(1).collect()
}

/// 답에 실린 소스 줄: "<줄 번호>| <내용>".
fn source(answer: &str) -> Vec<&str> {
    let numbered = |line: &&str| line.split_once("| ").is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()));
    answer.lines().take_while(|line| !line.starts_with("callers: ")).filter(numbered).collect()
}

/// "callers: <확정> confirmed, <미확정> unconfirmed" 줄의 두 수.
fn totals(answer: &str) -> (usize, usize) {
    let read = || {
        let line = answer.lines().find_map(|line| line.strip_prefix("callers: "))?;
        let (confirmed, unconfirmed) = line.strip_suffix(" unconfirmed")?.split_once(" confirmed, ")?;
        Some((confirmed.parse().ok()?, unconfirmed.parse().ok()?))
    };
    read().unwrap_or_else(|| panic!("호출하는 곳의 수가 없음: {answer}"))
}

/// 호출하는 곳마다 ("파일:줄", 그 줄의 소스). 줄이 빠듯한 갈래는 호출 줄에 파일 경로도 적는다.
fn sites(answer: &str) -> Vec<(String, Option<String>)> {
    let mut file = "";
    let mut found = Vec::new();
    for line in answer.lines().skip_while(|line| !line.starts_with("callers: ")).skip(1) {
        match line.strip_prefix("  ") {
            Some(site) if site.starts_with("call ") || site.starts_with(|first: char| first.is_ascii_digit()) => {
                let inline = site.strip_prefix("call ");
                let site = inline.unwrap_or(site);
                let (place, snippet) = site.split_once(" | ").map_or((site, None), |(place, snippet)| (place, Some(snippet.to_string())));
                let place = place.split(' ').next().unwrap();
                let location = if inline.is_some() { place.to_string() } else { format!("{file}:{place}") };
                found.push((location, snippet));
            }
            // 미확정 연결의 후보 줄.
            Some(_) => {}
            None if line.starts_with("unconfirmed: ") || line.starts_with("more: ") => {}
            None => file = line.strip_suffix(" (changed since indexed)").unwrap_or(line),
        }
    }
    found
}

fn lines_of(answer: &str) -> Vec<String> {
    sites(answer).into_iter().map(|(place, _)| place).collect()
}

/// 마지막 줄 "more: <생략한 수> omitted; cursor <이어받기 표식>" 의 (생략한 수, 표식).
fn more(answer: &str) -> Option<(usize, &str)> {
    let (omitted, cursor) = answer.lines().last()?.strip_prefix("more: ")?.split_once(" omitted; cursor ")?;
    Some((omitted.parse().unwrap(), cursor))
}

/// 파일마다 나눠 답한 글의 갈래들. 갈래는 정의 줄("<파일>:<첫 줄>-<끝 줄> <종류> <이름>")들로 시작한다.
fn parts(answer: &str) -> Vec<String> {
    let defines = |line: &str| {
        let span = line.split(' ').next().and_then(|place| place.rsplit_once(':')).and_then(|(_, span)| span.split_once('-'));
        span.is_some_and(|(first, last)| first.parse::<usize>().is_ok() && last.parse::<usize>().is_ok())
    };
    let mut parts: Vec<String> = Vec::new();
    let mut heading = false;
    for line in answer.lines().skip_while(|line| !defines(line)) {
        if defines(line) && !heading {
            parts.push(String::new());
        }
        heading = defines(line);
        *parts.last_mut().unwrap() += &format!("{line}\n");
    }
    parts
}

/// 갈래의 마지막 줄 "more: <생략한 수> omitted; file <파일> cursor <이어받기 표식>" 의 (생략한 수, 파일, 표식).
fn more_of(part: &str) -> Option<(usize, &str, &str)> {
    let (omitted, rest) = part.lines().last()?.strip_prefix("more: ")?.split_once(" omitted; file ")?;
    let (file, cursor) = rest.split_once(" cursor ")?;
    Some((omitted.parse().unwrap(), file, cursor))
}

#[test]
fn 이어받기는_같은_시점에서만_된다() {
    let dir = scratch("cursor");
    repo(&dir, 7);
    git(&dir, &["checkout", "-q", "-b", "other"]);
    git(&dir, &["commit", "-q", "--allow-empty", "-m", "second"]);
    git(&dir, &["checkout", "-q", "main"]);
    let mut client = Client::handshake(&dir, &[]);

    let whole = client.find_settled(json!({ "name": "target", "limit": 100 }));
    assert_eq!((source(&whole).len(), totals(&whole)), (3, (7, 0)), "{whole}");
    assert!(more(&whole).is_none(), "{whole}");
    assert_eq!(head(&whole).0, dir.to_str().unwrap());

    // 같은 시점이면 다음 페이지가 이어진다. 두 페이지를 이으면 한 번에 받은 것과 같다.
    let (_, first) = client.find(json!({ "name": "target", "limit": 5 }));
    assert_eq!(head(&first), head(&whole));
    let (omitted, cursor) = more(&first).unwrap_or_else(|| panic!("{first}"));
    assert_eq!((omitted, lines_of(&first).len()), (5, 2));
    let (failed, second) = client.find(json!({ "name": "target", "limit": 100, "cursor": cursor }));
    assert!(!failed && source(&second).is_empty(), "{second}");
    assert_eq!([lines_of(&first), lines_of(&second)].concat(), lines_of(&whole));

    // 브랜치를 바꾸면 파일이 같아도 시점이 다르다. 표식을 보내면 다음 페이지 대신 거절이 온다.
    git(&dir, &["checkout", "-q", "other"]);
    let (failed, refused) = client.find(json!({ "name": "target", "cursor": cursor }));
    assert!(failed, "{refused}");
    assert_eq!(error(&refused), Some("revision_changed"));
    assert!(!refused.contains("\ncallers: ") && source(&refused).is_empty(), "거절에는 내용이 없다: {refused}");
    assert_ne!(head(&refused).1, head(&first).1);
    assert_eq!(head(&refused).2, head(&first).2);

    // 표식 없이 다시 물으면 새 시점으로 답한다.
    let (failed, again) = client.find(json!({ "name": "target", "limit": 100 }));
    assert!(!failed);
    assert_eq!((lines_of(&again), head(&again)), (lines_of(&whole), head(&refused)));

    let (failed, bad) = client.find(json!({ "name": "target", "cursor": "not-a-cursor" }));
    assert!(failed && error(&bad) == Some("bad_cursor"), "{bad}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 파일을_고치면_띄워_둔_서버의_답이_바뀐다() {
    let dir = scratch("refresh");
    repo(&dir, 2);
    let mut client = Client::handshake(&dir, &[]);
    let before = client.find_settled(json!({ "name": "target" }));
    assert_eq!(totals(&before).0, 2);

    fs::write(dir.join("src/more.ts"), "import { target as t } from './lib';\nexport const more = () => t();\n").unwrap();
    let began = Instant::now();
    let after = loop {
        let (_, answer) = client.find(json!({ "name": "target" }));
        if totals(&answer).0 == 3 {
            break answer;
        }
        assert!(began.elapsed() < WAIT, "새 파일이 반영되지 않음: {answer}");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_ne!(head(&after).2, head(&before).2);
    assert_eq!(head(&after).1, head(&before).1);
    assert!(lines_of(&after).contains(&"src/more.ts:2".to_string()), "{after}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 서버는_자기가_띄워진_worktree_의_그래프만_읽는다() {
    let dir = scratch("worktree");
    let (main, other) = (dir.join("main"), dir.join("other"));
    fs::create_dir_all(&main).unwrap();
    repo(&main, 2);
    git(&main, &["worktree", "add", "-q", "-b", "feature", other.to_str().unwrap()]);
    fs::write(other.join("src/app.ts"), "import { target } from './lib';\nexport const only = () => target();\n").unwrap();

    // 폴더를 따로 알려 주지 않는다. 띄워진 폴더가 든 worktree 에 묶인다.
    let mut here = Client::handshake(&main.join("src"), &[]);
    let mut there = Client::handshake(&other, &[]);
    let (a, b) = (here.find_settled(json!({ "name": "target" })), there.find_settled(json!({ "name": "target" })));
    assert_eq!((head(&a).0, head(&b).0), (main.to_str().unwrap(), other.to_str().unwrap()));
    assert_eq!((totals(&a).0, totals(&b).0), (2, 1));
    assert_ne!(head(&a).2, head(&b).2);
    assert!(main.join(".galpi/index.sqlite").is_file() && other.join(".galpi/index.sqlite").is_file());

    // 한 worktree 에서 받은 표식은 다른 worktree 의 서버에서 통하지 않는다.
    let (_, page) = here.find(json!({ "name": "target", "limit": 1 }));
    let (failed, refused) = there.find(json!({ "name": "target", "cursor": more(&page).unwrap().1 }));
    assert!(failed && error(&refused) == Some("revision_changed"), "{refused}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 옆_worktree_의_색인에서_시작한_서버도_자기_worktree_의_파일로만_답한다() {
    let dir = scratch("seeded");
    let (main, other) = (dir.join("main"), dir.join("other"));
    fs::create_dir_all(&main).unwrap();
    repo(&main, 2);
    let mut here = Client::handshake(&main, &[]);
    assert_eq!(totals(&here.find_settled(json!({ "name": "target" }))).0, 2);

    // 새 worktree 에서만 정의를 지운다. 부르는 파일은 main 과 바이트까지 같다. 옮겨 온 그래프에는 그 호출이 확정 연결로 남아 있다.
    git(&main, &["worktree", "add", "-q", "-b", "feature", other.to_str().unwrap()]);
    fs::write(other.join("src/lib.ts"), "export function kept() {\n  return 1;\n}\n").unwrap();
    let mut there = Client::handshake(&other, &[]);
    there.told(&format!("starting from the index of {} (", main.display()));
    there.find_settled(json!({ "name": "target" }));

    let target = json!({ "name": "target", "limit": 100 });
    let ask = |client: &mut Client| (0..20).map(|_| client.find(target.clone())).collect::<Vec<_>>();
    let (a, b) = std::thread::scope(|scope| {
        let (a, b) = (scope.spawn(|| ask(&mut here)), scope.spawn(|| ask(&mut there)));
        (a.join().unwrap(), b.join().unwrap())
    });
    for (failed, answer) in &a {
        assert!(!failed && head(answer).0 == main.to_str().unwrap(), "{answer}");
        assert_eq!((source(answer).len(), totals(answer), lines_of(answer)), (3, (2, 0), vec!["src/app.ts:2".to_string(), "src/app.ts:3".to_string()]), "{answer}");
    }
    for (failed, answer) in &b {
        assert!(!failed && head(answer).0 == other.to_str().unwrap(), "{answer}");
        assert_eq!(body(answer), ["no definition named \"target\""], "옮겨 온 그래프의 연결이 남지 않는다: {answer}");
    }
    let instance = |answer: &str| head(answer).2.split('.').next().unwrap().to_string();
    assert_ne!(instance(&a[0].1), instance(&b[0].1), "옮겨 온 색인은 자기 그래프 시점을 따로 센다");

    // 어느 쪽에서 받은 표식도 다른 쪽 서버에서 통하지 않는다.
    let paged = json!({ "name": "use", "limit": 1 });
    let (_, here_page) = here.find(paged.clone());
    let (_, there_page) = there.find(paged);
    for (client, page) in [(&mut there, &here_page), (&mut here, &there_page)] {
        let (failed, refused) = client.find(json!({ "name": "use", "cursor": more(page).unwrap_or_else(|| panic!("{page}")).1 }));
        assert!(failed && error(&refused) == Some("revision_changed"), "{refused}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 새_worktree_에_서버를_동시에_둘_띄워도_같은_그래프로_답한다() {
    let dir = scratch("seeded-race");
    let (main, other) = (dir.join("main"), dir.join("other"));
    fs::create_dir_all(&main).unwrap();
    repo(&main, 2);
    let mut donor = Client::handshake(&main, &[]);
    donor.find_settled(json!({ "name": "target" }));
    git(&main, &["worktree", "add", "-q", "-b", "feature", other.to_str().unwrap()]);
    fs::write(other.join("src/more.ts"), "import { target } from './lib';\nexport const more = () => target();\n").unwrap();

    // 둘 다 색인 파일이 없는 것을 보고 옮겨 온다. 먼저 놓은 쪽의 파일을 둘이 같이 쓴다.
    let (mut one, mut two) = (Client::start(&other, &[]), Client::start(&other, &[]));
    one.greet();
    two.greet();
    let (a, b) = (one.find_settled(json!({ "name": "target" })), two.find_settled(json!({ "name": "target" })));
    assert_eq!(totals(&a), (3, 0), "{a}");
    assert_eq!(a, b);
    let seeded = [&one, &two].iter().filter(|client| client.errors.try_iter().any(|line| line.contains("starting from the index of"))).count();
    assert!(seeded > 0, "어느 서버도 옮겨 오지 않았다");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 처음_색인이나_옮겨_온_색인을_맞추기_전의_질의는_거절한다() {
    let dir = scratch("not-ready");
    let (main, other) = (dir.join("main"), dir.join("other"));
    fs::create_dir_all(&main).unwrap();
    repo(&main, 2);
    let target = json!({ "name": "target" });
    // 시험이 쓰기 잠금을 쥔 동안 서버는 색인을 맞추지 못한다. 그동안의 질의는 하나도 빠짐없이 거절이어야 한다.
    let refused_while_held = |root: &Path, db: &Path| {
        let mut holder = Connection::open(db).unwrap();
        let held = holder.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        let mut client = Client::handshake(root, &[]);
        for _ in 0..5 {
            let (failed, answer) = client.find(target.clone());
            assert!(failed && error(&answer) == Some("not_ready"), "{answer}");
            assert!(!answer.contains("src/"), "그래프의 줄이 실리지 않는다: {answer}");
        }
        drop(held);
        client
    };

    // 처음 색인: 표만 있고 파일은 아직 없다.
    let db = default_db(&main).unwrap();
    drop(Index::open(&main, &db).unwrap());
    let mut here = refused_while_held(&main, &db);
    assert_eq!(totals(&here.find_settled(target.clone())).0, 2);

    // 옮겨 온 색인: main 의 그래프가 든 채로 놓여 있다. 새 worktree 에서는 정의를 지웠으므로 그 그래프로 답하면 틀린다.
    git(&main, &["worktree", "add", "-q", "-b", "feature", other.to_str().unwrap()]);
    fs::write(other.join("src/lib.ts"), "export function kept() {\n  return 1;\n}\n").unwrap();
    let db = default_db(&other).unwrap();
    assert!(db.exists(), "옆 worktree 의 색인이 놓였다");
    let mut there = refused_while_held(&other, &db);
    assert_eq!(body(&there.find_settled(target.clone())), ["no definition named \"target\""]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 폴더를_모르면_추측하지_않고_프로젝트_미지정으로_답한다() {
    let dir = scratch("unbound");
    let mut client = Client::handshake(&dir, &[]);
    let tools = client.request("tools/list", json!({}));
    assert_eq!(tools["result"]["tools"][0]["name"], "find_symbol", "{tools}");
    let (failed, answer) = client.find(json!({ "name": "target" }));
    assert!(failed && error(&answer) == Some("no_project"), "{answer}");
    assert!(!dir.join(".galpi").exists(), "묶이지 않았으면 아무것도 쓰지 않는다");

    // 인자가 틀리면 프로토콜 오류다.
    let wrong = client.request("tools/call", json!({ "name": "find_symbol", "arguments": { "name": 1 } }));
    assert!(wrong.get("error").is_some() || wrong["result"]["isError"] == true, "{wrong}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 악수_없이_요청마다_판을_적는_방식으로도_답한다() {
    let dir = scratch("modern");
    repo(&dir, 1);
    let mut client = Client::start(&dir, &[]);
    let meta = json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": { "name": "test", "version": "0" },
        "io.modelcontextprotocol/clientCapabilities": {},
    });
    let found = client.request("server/discover", json!({ "_meta": meta }));
    let versions = found["result"]["supportedVersions"].as_array().unwrap_or_else(|| panic!("{found}"));
    assert!(versions.contains(&json!("2026-07-28")), "{found}");

    let began = Instant::now();
    loop {
        let answer = client.request("tools/call", json!({ "name": "find_symbol", "arguments": { "name": "target" }, "_meta": meta }));
        let text = answer["result"]["content"][0]["text"].as_str().unwrap_or_else(|| panic!("{answer}"));
        if !refreshing(text) {
            assert_eq!(totals(text).0, 1, "{text}");
            assert_eq!(answer["result"]["resultType"], "complete", "{answer}");
            break;
        }
        assert!(began.elapsed() < WAIT);
        std::thread::sleep(Duration::from_millis(20));
    }

    let unsupported = client.request("tools/list", json!({ "_meta": { "io.modelcontextprotocol/protocolVersion": "1900-01-01" } }));
    assert_eq!(unsupported["error"]["code"], -32022, "{unsupported}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 같은_worktree_에_서버를_둘_띄워도_같은_그래프로_답한다() {
    let dir = scratch("shared");
    repo(&dir, 2);
    let (mut one, mut two) = (Client::handshake(&dir, &[]), Client::handshake(&dir, &[]));
    let (a, b) = (one.find_settled(json!({ "name": "target" })), two.find_settled(json!({ "name": "target" })));
    assert_eq!((head(&a), lines_of(&a)), (head(&b), lines_of(&b)));

    // 한 번 고친 것을 두 서버가 각자 알아채도 그래프는 한 번만 바뀐다. 한쪽에서 받은 표식이 다른 쪽에서도 통한다.
    fs::write(dir.join("src/more.ts"), "import { target } from './lib';\nexport const more = [\n  target(),\n  target(),\n  target(),\n];\n").unwrap();
    let began = Instant::now();
    let settled = |client: &mut Client| loop {
        let answer = client.find_settled(json!({ "name": "target", "limit": 4 }));
        if totals(&answer).0 == 5 {
            break answer;
        }
        assert!(began.elapsed() < WAIT, "{answer}");
        std::thread::sleep(Duration::from_millis(10));
    };
    let (a, b) = (settled(&mut one), settled(&mut two));
    std::thread::sleep(Duration::from_millis(300));
    let (_, later) = two.find(json!({ "name": "target", "limit": 4 }));
    assert_eq!((head(&a), head(&b)), (head(&later), head(&later)));
    let (failed, rest) = two.find(json!({ "name": "target", "limit": 100, "cursor": more(&a).unwrap().1 }));
    assert!(!failed && lines_of(&rest).len() == 4, "{rest}");
    let _ = fs::remove_dir_all(dir);
}

/// 파일들을 쓰고 커밋한 저장소.
fn committed(dir: &Path, files: &[(&str, &str)]) {
    for (rel, text) in files {
        fs::create_dir_all(dir.join(rel).parent().unwrap()).unwrap();
        fs::write(dir.join(rel), text).unwrap();
    }
    git(dir, &["init", "-q"]);
    git(dir, &["add", "."]);
    git(dir, &["commit", "-q", "-m", "first"]);
}

#[test]
fn 빈_색인에_서버를_동시에_띄워도_초기화된다() {
    let dir = scratch("cold-race");
    for attempt in 0..24 {
        let root = dir.join(attempt.to_string());
        committed(&root, &[("main.go", "package main\nfunc main() {}\n")]);
        let gate = std::sync::Barrier::new(2);
        let (mut one, mut two) = std::thread::scope(|scope| {
            let start = || {
                gate.wait();
                Client::handshake(&root, &[])
            };
            let (a, b) = (scope.spawn(start), scope.spawn(start));
            (a.join().unwrap(), b.join().unwrap())
        });
        let (a, b) = (one.find_settled(json!({ "name": "main" })), two.find_settled(json!({ "name": "main" })));
        assert_eq!(a, b, "{attempt}번째 처음 실행에서 서로 다른 시점의 색인을 읽음");
        assert!(a.contains("main.go:2-2 function main"), "{a}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn extends로_읽은_설정을_연달아_고쳐도_호출이_따라간다() {
    let dir = scratch("extended-config");
    let to_a = r#"{ "compilerOptions": { "paths": { "@impl": ["./a.ts"] } } }"#;
    let to_b = r#"{ "compilerOptions": { "paths": { "@impl": ["./b.ts"] } } }"#;
    committed(
        &dir,
        &[
            ("tsconfig.json", r#"{ "extends": "./shared.json", "include": ["*.ts"] }"#),
            ("shared.json", r#"{ "extends": "./options.json" }"#),
            ("options.json", to_a),
            ("a.ts", "export function target() {}\n"),
            ("b.ts", "export function target() {}\n"),
            ("use.ts", "import { target } from '@impl';\nexport function use() { target(); }\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let ask = |file: &str| json!({ "name": "target", "file": file, "source": false });
    assert_eq!(lines_of(&client.find_settled(ask("a.ts"))), ["use.ts:2"]);
    for (options, target, other) in [(to_b, "b.ts", "a.ts"), (to_a, "a.ts", "b.ts")] {
        fs::write(dir.join("options.json"), options).unwrap();
        let began = Instant::now();
        loop {
            let page = client.find_settled(ask(target));
            if lines_of(&page) == ["use.ts:2"] {
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(3), "{page}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(totals(&client.find_settled(ask(other))), (0, 0));
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 긴_정의의_첫_페이지에도_호출한_곳을_싣는다() {
    let dir = scratch("caller-first");
    let definition = format!("export function target() {{\n{}}}\n", "  console.log(0);\n".repeat(66));
    committed(
        &dir,
        &[("lib.ts", &definition), ("use.ts", "import { target } from './lib';\nexport function use() { target(); }\n")],
    );
    let mut client = Client::handshake(&dir, &[]);
    let mut page = client.find_settled(json!({ "name": "target" }));
    assert_eq!(lines_of(&page), ["use.ts:2"], "{page}");
    assert!(page.lines().count() <= 60, "{page}");
    let mut joined = source(&page).into_iter().map(str::to_string).collect::<Vec<_>>();
    while let Some((_, cursor)) = more(&page) {
        let previous = cursor.to_string();
        let (failed, next) = client.find(json!({ "name": "target", "cursor": cursor, "limit": 100 }));
        assert!(!failed && more(&next).map(|(_, at)| at) != Some(previous.as_str()), "{next}");
        joined.extend(source(&next).into_iter().map(str::to_string));
        assert!(lines_of(&next).is_empty(), "첫 페이지에 실은 호출이 다시 나옴: {next}");
        page = next;
    }
    let expected = definition.lines().enumerate().map(|(at, line)| format!("{}| {line}", at + 1)).collect::<Vec<_>>();
    assert_eq!(joined, expected);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 정의가_한_파일에_몰려도_답_전체가_한도_안에서_이어진다() {
    let dir = scratch("definition-budget");
    let classes = (0..64).map(|at| format!("export class C{at} {{ run() {{}} }}\n")).collect::<String>();
    committed(&dir, &[("many.ts", &classes)]);
    let mut client = Client::handshake(&dir, &[]);
    for with_source in [false, true] {
        let mut page = client.find_settled(json!({ "name": "run", "limit": 20, "source": with_source }));
        let mut definitions = Vec::new();
        let mut shown = Vec::new();
        loop {
            assert!(page.lines().count() <= 20, "{page}");
            definitions.extend(page.lines().filter(|line| line.contains(" method C")).map(str::to_string));
            shown.extend(source(&page).into_iter().map(str::to_string));
            let Some((_, cursor)) = more(&page) else { break };
            let (failed, next) = client.find(json!({ "name": "run", "cursor": cursor, "limit": 20 }));
            assert!(!failed && more(&next).map(|(_, at)| at) != Some(cursor), "{next}");
            page = next;
        }
        assert_eq!(definitions.len(), 64);
        assert_eq!(definitions.iter().collect::<std::collections::BTreeSet<_>>().len(), 64);
        let expected: Vec<String> = if with_source {
            classes.lines().enumerate().map(|(at, line)| format!("{}| {line}", at + 1)).collect()
        } else {
            Vec::new()
        };
        assert_eq!(shown, expected);
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 미확정_호출은_후보를_함께_실을_수_있는_페이지에서_답한다() {
    let dir = scratch("candidate-budget");
    let definition = format!("export function dup() {{\n{}}}\n", "  console.log(0);\n".repeat(9));
    committed(
        &dir,
        &[
            ("lib.ts", &definition),
            ("others.ts", "class A { dup() {} }\nclass B { dup() {} }\nclass C { dup() {} }\nclass D { dup() {} }\n"),
            ("use.ts", "import { dup } from './lib';\nexport function use(p: any) {\n  dup();\n  p.dup();\n}\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    for limit in 20..=25 {
        let mut page = client.find_settled(json!({ "name": "dup", "file": "lib.ts", "limit": limit }));
        let mut calls = Vec::new();
        loop {
            assert_eq!(totals(&page), (1, 1), "{page}");
            assert!(page.lines().count() <= limit, "{page}");
            if let Some(heading) = page.lines().find(|line| line.starts_with("unconfirmed: ")) {
                let candidates = page.lines().filter(|line| line.starts_with("  candidate ")).count();
                assert!(candidates > 0, "{page}");
                assert!(candidates == 5 || heading.ends_with(&format!("(showing {candidates})")), "{page}");
            }
            calls.extend(lines_of(&page));
            let Some((_, cursor)) = more(&page) else { break };
            let (failed, next) = client.find(json!({ "name": "dup", "file": "lib.ts", "limit": limit, "cursor": cursor }));
            assert!(!failed && more(&next).map(|(_, at)| at) != Some(cursor), "{next}");
            page = next;
        }
        assert_eq!(calls, ["use.ts:3", "use.ts:4"]);
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 표식은_같은_이름과_파일에서만_이어받는다() {
    let dir = scratch("cursor-target");
    repo(&dir, 5);
    let mut client = Client::handshake(&dir, &[]);
    let page = client.find_settled(json!({ "name": "target", "file": "src/lib.ts", "limit": 3 }));
    let (_, cursor) = more(&page).unwrap_or_else(|| panic!("{page}"));
    for query in [
        json!({ "name": "use0", "file": "src/lib.ts", "cursor": cursor }),
        json!({ "name": "target", "file": "src/app.ts", "cursor": cursor }),
        json!({ "name": "target", "cursor": cursor }),
    ] {
        let (failed, answer) = client.find(query);
        assert!(failed && error(&answer) == Some("bad_cursor"), "{answer}");
    }
    let (failed, next) = client.find(json!({ "name": "target", "file": "src/lib.ts", "cursor": cursor }));
    assert!(!failed && !lines_of(&next).is_empty(), "{next}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn go_호출을_확정한_빌드_조건이_응답에_나온다() {
    let dir = scratch("build-evidence");
    committed(
        &dir,
        &[
            ("go.mod", "module example.com/platform\n"),
            ("main.go", "package main\nfunc main() { Host() }\n"),
            ("host_linux.go", "package main\nfunc Host() {}\n"),
            ("host_darwin.go", "package main\nfunc Host() {}\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let page = client.find_settled(json!({ "name": "Host", "file": "host_linux.go" }));
    assert!(page.contains("analysis: Go linux/amd64 (CGO_ENABLED=0)"), "{page}");
    assert_eq!(lines_of(&page), ["main.go:2"]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 빌드_조건은_그_조건으로_가른_파일의_답에만_적는다() {
    let dir = scratch("build-scope");
    committed(
        &dir,
        &[
            ("go.mod", "module example.com/mixed\n"),
            ("svc/hop.go", "package svc\nfunc hop() {}\nfunc use() { hop() }\n"),
            ("web/hop.ts", "export function hop() {}\nhop();\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    // 다른 언어의 갈래와 섞인 답에는 그 조건이 걸린 파일을 함께 적는다.
    let page = client.find_settled(json!({ "name": "hop" }));
    assert!(page.contains("\nanalysis: Go linux/amd64 (CGO_ENABLED=0) for svc/hop.go\n"), "{page}");
    assert!(page.contains("\"hop\" is defined in 2 files"), "{page}");
    // 한 파일을 골랐으면 조건만 적는다. Go 가 아닌 파일의 답에는 적지 않는다.
    let page = client.find_settled(json!({ "name": "hop", "file": "svc/hop.go" }));
    assert!(page.contains("\nanalysis: Go linux/amd64 (CGO_ENABLED=0)\n"), "{page}");
    let page = client.find_settled(json!({ "name": "hop", "file": "web/hop.ts" }));
    assert!(!page.contains("analysis:"), "{page}");
    // 색인에 없는 경로와, 그 파일에 없는 이름에는 적지 않는다.
    let page = client.find_settled(json!({ "file": "svc/missing.go" }));
    assert!(page.contains("svc/missing.go is not in the index") && !page.contains("analysis:"), "{page}");
    let page = client.find_settled(json!({ "name": "nothing", "file": "svc/hop.go" }));
    assert!(!page.contains("analysis:"), "{page}");
    let page = client.find_settled(json!({ "file": "svc/hop.go" }));
    assert!(page.contains("\nanalysis: Go linux/amd64 (CGO_ENABLED=0)\n"), "{page}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 메모리_색인에는_이어받기_표식을_받지_않는다() {
    let dir = scratch("memory-cursor");
    committed(&dir, &[("a.ts", "export function f() {}\n")]);
    // 메모리 색인은 실행마다 새로 만들어, 앞 실행이 준 표식이 언제나 시점이 다르다는 거절만 받는다.
    let done = Command::new(env!("CARGO_BIN_EXE_galpi")).args(["find", "f", "--cursor", "1:3:0.none.0.0", "--db", ":memory:", "--root"]).arg(&dir).output().unwrap();
    assert!(!done.status.success());
    assert!(String::from_utf8_lossy(&done.stderr).contains("--cursor needs a file-backed index"), "{done:?}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 호출하는_곳마다_그_줄의_소스를_싣고_인자로_뺄_수_있다() {
    let dir = scratch("snippets");
    repo(&dir, 4);
    let mut client = Client::handshake(&dir, &[]);
    let whole = client.find_settled(json!({ "name": "target" }));
    assert_eq!(source(&whole), ["1| export function target() {", "2|   return 1;", "3| }"]);
    let expected: Vec<(String, Option<String>)> =
        (0..4).map(|n| (format!("src/app.ts:{}", n + 2), Some(format!("export function use{n}() {{ return target(); }}")))).collect();
    assert_eq!(sites(&whole), expected);

    // 그 줄의 소스를 빼도 호출하는 곳은 같다.
    let (_, bare) = client.find(json!({ "name": "target", "snippets": false }));
    assert_eq!(lines_of(&bare), lines_of(&whole));
    assert!(sites(&bare).iter().all(|(_, snippet)| snippet.is_none()), "{bare}");
    assert_eq!(source(&bare), source(&whole));

    // 정의의 소스를 빼면 페이지가 호출하는 곳부터 찬다. 생략한 수도 호출하는 곳만 센다.
    let (_, calls) = client.find(json!({ "name": "target", "source": false, "limit": 3 }));
    assert_eq!(body(&calls)[0], "src/lib.ts:1-3 function target");
    assert!(source(&calls).is_empty(), "{calls}");
    assert_eq!(sites(&calls), expected[..3]);
    assert_eq!(more(&calls).map(|(omitted, _)| omitted), Some(1));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 다음_페이지는_첫_페이지가_정한_대로_이어진다() {
    let dir = scratch("options");
    repo(&dir, 7);
    let mut client = Client::handshake(&dir, &[]);
    let whole = client.find_settled(json!({ "name": "target", "limit": 100 }));
    assert_eq!(lines_of(&whole), (2..9).map(|line| format!("src/app.ts:{line}")).collect::<Vec<_>>());

    // 다음 페이지를 다른 인자로 물어도 첫 페이지의 것을 따른다. 인자를 따르면 자리가 소스 줄 수만큼 어긋나 호출하는 곳이 겹치거나 빠진다.
    for (first, next) in [(json!({ "source": false }), json!({ "source": true, "snippets": false })), (json!({}), json!({ "source": false, "snippets": false }))] {
        let ask = |mut arguments: Value, options: Value| {
            arguments.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
            arguments
        };
        let (_, one) = client.find(ask(json!({ "name": "target", "limit": 5 }), first.clone()));
        let cursor = more(&one).unwrap_or_else(|| panic!("{one}")).1;
        let (failed, two) = client.find(ask(json!({ "name": "target", "limit": 100, "cursor": cursor }), next));
        assert!(!failed && source(&two).is_empty(), "{two}");
        assert_eq!([sites(&one), sites(&two)].concat(), sites(&whole), "첫 페이지를 {first} 로 물었을 때");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 없는_이름을_물으면_비슷한_이름을_준다() {
    let dir = scratch("similar");
    let names = ["render", "Render", "renderer", "renderAll", "prerender", "other"];
    let text: String = names.iter().map(|name| format!("export function {name}() {{}}\n")).collect();
    committed(&dir, &[("src/a.ts", &text)]);
    let mut client = Client::handshake(&dir, &[]);

    // 대소문자만 다른 이름, 그 이름으로 시작하는 이름, 그 이름이 든 이름 순서다. 같은 묶음에서는 짧은 이름이 먼저다.
    let whole = client.find_settled(json!({ "name": "RENDER" }));
    let listed = ["Render function src/a.ts:2", "render function src/a.ts:1", "renderer function src/a.ts:3", "renderAll function src/a.ts:4", "prerender function src/a.ts:5"];
    assert_eq!(body(&whole), [&["no definition named \"RENDER\"", "similar names:"], &listed[..]].concat());

    // 한도를 넘는 것은 이어받는다.
    let (_, first) = client.find(json!({ "name": "RENDER", "limit": 2 }));
    let (omitted, cursor) = more(&first).unwrap_or_else(|| panic!("{first}"));
    let (_, second) = client.find(json!({ "name": "RENDER", "cursor": cursor }));
    assert_eq!((omitted, &body(&first)[2..4], &body(&second)[2..]), (3, &listed[..2], &listed[2..]));

    // 파일을 골라 물었는데 그 파일에 없으면 어느 파일에 없는지 적고, 다른 파일의 같은 이름을 준다.
    let (_, elsewhere) = client.find(json!({ "name": "other", "file": "src/b.ts" }));
    assert_eq!(body(&elsewhere), ["no definition named \"other\" in src/b.ts", "similar names:", "other function src/a.ts:6"]);

    // 찾는 이름의 글자는 글자 그대로 찾는다.
    for name in ["rend_r", "%"] {
        let (failed, none) = client.find(json!({ "name": name }));
        assert!(!failed && body(&none) == [format!("no definition named \"{name}\"")], "{none}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 이름_없이_파일만_주면_그_파일의_정의를_줄_순서로_준다() {
    let dir = scratch("outline");
    let text = "export function zoom() {\n  return 2;\n}\nexport class Shape {\n  area() {\n    return 0;\n  }\n}\nexport function make() {\n  return new Shape();\n}\n";
    committed(&dir, &[("src/shape.ts", text)]);
    let mut client = Client::handshake(&dir, &[]);
    let whole = client.find_settled(json!({ "file": "src/shape.ts" }));
    assert_eq!(body(&whole), ["src/shape.ts: 4 definitions", "1-3 function zoom", "4-8 class Shape", "5-7 method Shape.area", "9-11 function make"]);

    let (_, first) = client.find(json!({ "file": "src/shape.ts", "limit": 3 }));
    let (omitted, cursor) = more(&first).unwrap_or_else(|| panic!("{first}"));
    let (_, second) = client.find(json!({ "file": "src/shape.ts", "cursor": cursor }));
    assert_eq!((omitted, &body(&first)[1..4], &body(&second)[1..]), (1, &body(&whole)[1..4], &body(&whole)[4..]));

    let (failed, unknown) = client.find(json!({ "file": "src/none.ts" }));
    assert!(!failed && body(&unknown) == ["src/none.ts is not in the index"], "{unknown}");

    // 이름도 파일도 없으면 물은 것이 없다. 프로토콜 오류다.
    let empty = client.request("tools/call", json!({ "name": "find_symbol", "arguments": {} }));
    assert!(empty.get("error").is_some(), "{empty}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 주인을_붙인_이름은_그_주인의_정의만_찾는다() {
    let dir = scratch("owner");
    committed(
        &dir,
        &[
            ("src/a.ts", "export class Alpha {\n  run() {\n    return 1;\n  }\n}\n"),
            ("src/b.ts", "export class Beta {\n  run() {\n    return 2;\n  }\n}\n"),
            ("src/use.ts", "import { Alpha } from './a';\nimport { Beta } from './b';\nexport function go(a: Alpha, b: Beta) {\n  a.run();\n  b.run();\n}\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    // 주인 없이 물으면 두 파일의 정의를 파일마다 답한다.
    let both = client.find_settled(json!({ "name": "run" }));
    let part = |path: &str, owner: &str, returned: usize, line: usize, call: &str| {
        let source = ["2|   run() {".to_string(), format!("3|     return {returned};"), "4|   }".to_string()];
        [vec![format!("{path}:2-4 method {owner}.run")], source.to_vec(), vec!["callers: 1 confirmed, 0 unconfirmed".to_string(), "src/use.ts".to_string(), format!("  {line} go | {call}")]].concat()
    };
    assert_eq!(body(&both), [vec!["\"run\" is defined in 2 files".to_string()], part("src/a.ts", "Alpha", 1, 4, "a.run();"), part("src/b.ts", "Beta", 2, 5, "b.run();")].concat());

    let (_, alpha) = client.find(json!({ "name": "Alpha.run" }));
    assert_eq!(body(&alpha)[0], "src/a.ts:2-4 method Alpha.run");
    assert_eq!((totals(&alpha), sites(&alpha)), ((1, 0), vec![("src/use.ts:4".to_string(), Some("a.run();".to_string()))]));

    // 그 주인이 없으면 이름이 비슷한 정의를 준다.
    let (failed, none) = client.find(json!({ "name": "Gamma.run" }));
    assert!(!failed, "{none}");
    assert_eq!(body(&none), ["no definition named \"Gamma.run\"", "similar names:", "run method src/a.ts:2 in Alpha", "run method src/b.ts:2 in Beta"]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 몇_파일에_있는_이름은_갈래들이_한도를_나눠_쓰고_갈래마다_이어받는다() {
    let dir = scratch("several");
    // pick 은 두 파일에 있다. a 의 것은 3줄에 부르는 곳이 하나, b 의 것은 6줄에 부르는 곳이 다섯이다. 어느 것인지 모르는 호출이 하나 더 있다.
    let calls = |from: &str, count: usize| {
        let uses: String = (0..count).map(|n| format!("export function use{n}() {{ return pick(); }}\n")).collect();
        format!("import {{ pick }} from './{from}';\n{uses}")
    };
    committed(
        &dir,
        &[
            ("src/a.ts", "export function pick() {\n  return 1;\n}\n"),
            ("src/b.ts", "export function pick() {\n  const one = 1;\n  const two = 2;\n  const three = 3;\n  return one + two + three;\n}\n"),
            ("src/use-a.ts", &calls("a", 1)),
            ("src/use-b.ts", &calls("b", 5)),
            ("src/loose.ts", "export function loose(thing: any) {\n  return thing.pick();\n}\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let lines = |part: &String| (source(part).len(), sites(part).len());

    // a 가 남긴 내용과 응답 줄 수는 b 에서 쓴다. 머리말과 각 파일 경로, 표식에도 줄이 필요하다.
    let whole = client.find_settled(json!({ "name": "pick", "limit": 12 }));
    let split = parts(&whole);
    assert_eq!(body(&whole)[0], "\"pick\" is defined in 2 files");
    assert_eq!(split.iter().map(lines).collect::<Vec<_>>(), [(3, 1), (5, 1)], "{whole}");
    // 갈래는 제 정의로 확정된 곳만 싣는다. 미확정은 싣지 않고 수만 갈래마다 적으며, 싣지 않은 것은 생략한 수에 든다.
    assert_eq!(split.iter().map(|part| totals(part)).collect::<Vec<_>>(), [(1, 1), (5, 1)]);
    assert_eq!(split.iter().map(|part| lines_of(part)).collect::<Vec<_>>(), [vec!["src/use-a.ts:2"], vec!["src/use-b.ts:2"]]);
    assert_eq!(split.iter().map(|part| more_of(part).map(|(omitted, file, _)| (omitted, file))).collect::<Vec<_>>(), [Some((1, "src/a.ts")), Some((6, "src/b.ts"))]);

    // 작은 한도도 내용과 응답 전체에 걸린다.
    for limit in 1..=16 {
        let (_, answer) = client.find(json!({ "name": "pick", "limit": limit }));
        let used: usize = parts(&answer).iter().map(|part| source(part).len() + sites(part).len()).sum();
        assert!((1..=limit.min(15)).contains(&used), "{answer}");
        assert!(answer.lines().count() <= 20, "{answer}");
    }
    let (_, uncut) = client.find(json!({ "name": "pick", "limit": 100 }));
    let complete: usize = parts(&uncut).iter().map(|part| source(part).len() + sites(part).len()).sum();
    assert_eq!(complete, 15, "{uncut}");

    // 갈래의 표식을 그 파일과 함께 보내면 갈래가 멈춘 자리에서 이어진다. 갈래와 이어받은 페이지를 이으면 그 파일을 골라 한 번에 받은 답이다.
    // 한도가 작으면 두 갈래가 중간에 멈춘다.
    let content = |answer: &str| (source(answer).into_iter().map(str::to_string).collect::<Vec<_>>(), sites(answer));
    let with = |mut arguments: Value, options: &Value| {
        arguments.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
        arguments
    };
    for options in [json!({ "limit": 5 }), json!({ "limit": 12 }), json!({ "limit": 4, "source": false })] {
        let (_, first) = client.find(with(json!({ "name": "pick" }), &options));
        let split = parts(&first);
        assert_eq!(split.len(), 2, "{first}");
        for part in &split {
            let (_, file, cursor) = more_of(part).unwrap_or_else(|| panic!("{first}"));
            let (mut joined, mut cursor) = (content(part), Some(cursor.to_string()));
            while let Some(at) = cursor {
                let (failed, page) = client.find(json!({ "name": "pick", "file": file, "limit": 2, "cursor": at }));
                assert!(!failed, "{page}");
                let (lines, calls) = content(&page);
                joined.0.extend(lines);
                joined.1.extend(calls);
                cursor = more(&page).map(|(_, cursor)| cursor.to_string());
            }
            let (_, alone) = client.find(with(with(json!({ "name": "pick", "file": file }), &options), &json!({ "limit": 100 })));
            assert!(more(&alone).is_none(), "{alone}");
            assert_eq!(joined, content(&alone), "{file} 을 {options} 로 물었을 때");
        }
    }

    // 소스를 빼면 갈래에는 호출하는 곳만 실린다.
    let (_, bare) = client.find(json!({ "name": "pick", "source": false, "limit": 4 }));
    assert_eq!(parts(&bare).iter().map(lines).collect::<Vec<_>>(), [(0, 1), (0, 3)], "{bare}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 페이지_크기를_고정해_띄운_서버는_요청의_한도를_읽지_않는다() {
    let dir = scratch("fixed");
    repo(&dir, 7);
    let mut client = Client::handshake(&dir, &["--limit", "2"]);
    let lines = |answer: &str| source(answer).len() + lines_of(answer).len();

    let first = client.find_settled(json!({ "name": "target", "limit": 50 }));
    let (omitted, cursor) = more(&first).unwrap_or_else(|| panic!("{first}"));
    assert_eq!((lines(&first), omitted), (2, 8), "{first}");

    // 이어받는 페이지도, 한도로 받을 수 없는 값을 보낸 요청도 고정한 크기로 답한다.
    for arguments in [json!({ "name": "target", "limit": 50, "cursor": cursor }), json!({ "name": "target", "limit": "many" })] {
        let (failed, page) = client.find(arguments);
        assert!(!failed && lines(&page) == 2 && more(&page).is_some(), "{page}");
    }

    // 에이전트가 한도를 바꾸려 들지 않게 도구 설명이 고정된 크기를 알린다.
    let tools = client.request("tools/list", json!({}));
    let described = tools["result"]["tools"][0]["inputSchema"]["properties"]["limit"]["description"].as_str().unwrap_or_else(|| panic!("{tools}"));
    assert!(described.contains("fixed limit of 2 lines"), "{described}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn 네_갈래의_첫_페이지에_갈래마다_확정_호출을_싣는다() {
    let dir = scratch("four-caller-pages");
    for lang in ["ts", "go"] {
        let root = dir.join(lang);
        let mut files = Vec::new();
        for folder in ["a", "b", "c", "d"] {
            let (definition, callers) = if lang == "go" {
                ("package p\n\nfunc hop() {}\n", "package p\n\nfunc go1() { hop() }\nfunc go2() { hop() }\n")
            } else {
                ("export function hop() {}\n", "import { hop } from './def';\n\nexport function go1() { hop(); }\nexport function go2() { hop(); }\n")
            };
            files.push((format!("{folder}/def.{lang}"), definition));
            files.push((format!("{folder}/use.{lang}"), callers));
        }
        committed(&root, &files.iter().map(|(path, body)| (path.as_str(), *body)).collect::<Vec<_>>());
        let mut client = Client::handshake(&root, &[]);
        for limit in 20..=21 {
            let first = client.find_settled(json!({ "name": "hop", "limit": limit }));
            assert!(first.lines().count() <= limit, "{first}");
            let split = parts(&first);
            assert_eq!(split.len(), 4, "{first}");
            for (folder, part) in ["a", "b", "c", "d"].into_iter().zip(split) {
                assert_eq!(totals(&part), (2, 0), "{part}");
                let mut actual = sites(&part);
                assert!(!actual.is_empty() && actual[0].1.as_ref().is_some_and(|text| text.contains("hop()")), "{part}");
                let (_, file, cursor) = more_of(&part).unwrap();
                let (failed, next) = client.find(json!({ "name": "hop", "file": file, "cursor": cursor, "limit": 20 }));
                assert!(!failed && more(&next).is_none(), "{next}");
                actual.extend(sites(&next));
                assert_eq!(actual.into_iter().map(|(place, _)| place).collect::<Vec<_>>(), [3, 4].map(|line| format!("{folder}/use.{lang}:{line}")));
            }
        }
        let index = Connection::open(default_db(&root).unwrap()).unwrap();
        let request = Request { name: Some("hop".into()), file: None, limit: 20, cursor: None, source: true, snippets: true };
        let pending = Pending { all: true, ..Pending::default() };
        let answer = render(&find(&index, &root, &request, &pending, || {}).unwrap());
        assert!(refreshing(&answer) && answer.lines().count() <= 20, "{answer}");
        let split = parts(&answer);
        assert_eq!(split.len(), 4, "{answer}");
        for part in split {
            assert!(!sites(&part).is_empty(), "{answer}");
        }
    }
    let _ = fs::remove_dir_all(dir);
}
