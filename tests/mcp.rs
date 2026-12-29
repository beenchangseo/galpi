//! Tests that start the server and exchange MCP over stdio.
//!
//! JSON lines are exchanged directly instead of using an MCP library, because a library that is wrong the same way on both sides would hide the error.
use std::{
    collections::BTreeSet,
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

/// A repository with a file that defines `target` and a file that imports it and calls it `callers` times.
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
    /// Lines the server wrote to stderr. Received lines are also copied to the test output.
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

    /// The style up to the 2025-11-25 revision: used after the initialize exchange.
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

    /// Waits until the server writes a line containing `wanted` to stderr.
    fn told(&self, wanted: &str) -> String {
        loop {
            let line = self.errors.recv_timeout(WAIT).unwrap_or_else(|_| panic!("server did not write \"{wanted}\""));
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
            let line = self.lines.recv_timeout(WAIT).unwrap_or_else(|_| panic!("{method}: no answer"));
            let message: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("line is not JSON: {line}"));
            if message["id"] == id {
                return message;
            }
        }
    }

    /// Calls the query tool. Returns (marked as error, answer text).
    fn find(&mut self, arguments: Value) -> (bool, String) {
        let answer = self.request("tools/call", json!({ "name": "find_symbol", "arguments": arguments }));
        let result = &answer["result"];
        let text = result["content"][0]["text"].as_str().unwrap_or_else(|| panic!("no body: {answer}"));
        (result["isError"] == true, text.to_string())
    }

    /// Waits for the first index to finish, then takes the answer. `not_ready` refusals until then are expected.
    fn find_settled(&mut self, arguments: Value) -> String {
        let began = Instant::now();
        loop {
            let (failed, answer) = self.find(arguments.clone());
            if !refreshing(&answer) {
                assert!(!failed, "{answer}");
                return answer;
            }
            assert!(!failed || error(&answer) == Some("not_ready"), "{answer}");
            assert!(began.elapsed() < WAIT, "refresh did not finish: {answer}");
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

// The helpers below read the answer text the way an agent does.

/// (folder, commit, fingerprint) of the first line "worktree <folder> @ <commit>.<fingerprint of the index state>".
fn head(answer: &str) -> (&str, &str, &str) {
    let first = answer.lines().next().and_then(|line| line.strip_prefix("worktree ")?.rsplit_once(" @ "));
    let (root, revision) = first.unwrap_or_else(|| panic!("first line is not a snapshot: {answer}"));
    let (commit, index) = revision.split_once('.').unwrap();
    (root, commit, index)
}

fn refreshing(answer: &str) -> bool {
    answer.lines().nth(1).is_some_and(|line| line.starts_with("refreshing: "))
}

/// For a refusal, the kind in the "error <kind>: <description>" line.
fn error(answer: &str) -> Option<&str> {
    answer.lines().take(3).find_map(|line| Some(line.strip_prefix("error ")?.split_once(": ")?.0))
}

/// The lines after the snapshot line. Compared whole when the entire answer is fixed text.
fn body(answer: &str) -> Vec<&str> {
    searched(answer).0.into_iter().skip(1).collect()
}

const COMPLETE: &str = "complete: every line with the name and every override is listed or counted above";

/// The lines of an answer without those of its text search, and those. Neither has the one that says nothing is left out.
fn searched(answer: &str) -> (Vec<&str>, Vec<&str>) {
    let mut within = false;
    answer.lines().filter(|line| *line != COMPLETE).partition(|line| {
        within = line.starts_with("`git grep --untracked -w ") || within && line.starts_with("  ");
        !within
    })
}

/// Source lines carried in the answer: "<line number>| <content>".
fn source(answer: &str) -> Vec<&str> {
    let numbered = |line: &&str| line.split_once("| ").is_some_and(|(number, _)| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()));
    answer.lines().take_while(|line| !line.starts_with("callers: ")).filter(numbered).collect()
}

/// The two numbers of the "callers: <resolved> confirmed, <unresolved> unconfirmed" line. The counts of other uses may follow them.
fn totals(answer: &str) -> (usize, usize) {
    let read = || {
        let line = answer.lines().find_map(|line| line.strip_prefix("callers: "))?;
        let line = line.split("; other uses: ").next()?;
        let (confirmed, unconfirmed) = line.strip_suffix(" unconfirmed")?.split_once(" confirmed, ")?;
        Some((confirmed.parse().ok()?, unconfirmed.parse().ok()?))
    };
    read().unwrap_or_else(|| panic!("no call-site count: {answer}"))
}

/// For each call site, ("file:line", that line's source). Sections short on lines also put the file path on the call line.
fn sites(answer: &str) -> Vec<(String, Option<String>)> {
    let mut file = "";
    let mut found = Vec::new();
    let mut other = false;
    for line in answer.lines().skip_while(|line| !line.starts_with("callers: ")).skip(1) {
        other = line.starts_with("other uses") || other && !line.starts_with("unconfirmed: ");
        if other {
            continue;
        }
        match line.strip_prefix("  ") {
            Some(site) if site.starts_with("call ") || site.starts_with(|first: char| first.is_ascii_digit()) => {
                let inline = site.strip_prefix("call ");
                let site = inline.unwrap_or(site);
                let (place, snippet) = site.split_once(" | ").map_or((site, None), |(place, snippet)| (place, Some(snippet.to_string())));
                let place = place.split(' ').next().unwrap();
                let location = if inline.is_some() { place.to_string() } else { format!("{file}:{place}") };
                found.push((location, snippet));
            }
            // The code around a call, with its own line, or a candidate line of an unconfirmed link.
            Some(code) => {
                if let (Some((at, text)), Some((place, snippet @ None))) = (code.trim_start().split_once("| "), found.last_mut())
                    && place.ends_with(&format!(":{at}"))
                {
                    *snippet = Some(text.trim().to_string());
                }
            }
            None if line.starts_with("unconfirmed: ") || line.starts_with("more: ") => {}
            None => file = line.strip_suffix(" (changed since indexed)").unwrap_or(line),
        }
    }
    found
}

/// The other uses listed: "file:line kinds [enclosing definition]", without the source line. Call sites are those outside this list.
fn uses(answer: &str) -> Vec<String> {
    let mut file = "";
    let mut found = Vec::new();
    let listed = searched(answer).0.into_iter().skip_while(|line| !line.starts_with("other uses")).skip(1);
    for line in listed.take_while(|line| !line.starts_with("unconfirmed: ") && !line.starts_with("more: ")) {
        match line.strip_prefix("  ") {
            Some(site) => found.push(format!("{file}:{}", site.split(" | ").next().unwrap())),
            None => file = line,
        }
    }
    found
}

fn lines_of(answer: &str) -> Vec<String> {
    sites(answer).into_iter().map(|(place, _)| place).collect()
}

/// (omitted count, cursor) of the last line "more: <omitted> omitted; cursor <cursor>".
fn more(answer: &str) -> Option<(usize, &str)> {
    let (omitted, cursor) = answer.lines().last()?.strip_prefix("more: ")?.split_once(" omitted; cursor ")?;
    Some((omitted.parse().unwrap(), cursor))
}

/// The sections of an answer split per file. A section starts with definition lines ("<file>:<first>-<last> <kind> <name>").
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

/// (omitted count, file, cursor) of a section's last line "more: <omitted> omitted; file <file> cursor <cursor>".
fn more_of(part: &str) -> Option<(usize, &str, &str)> {
    let (omitted, rest) = part.lines().last()?.strip_prefix("more: ")?.split_once(" omitted; file ")?;
    let (file, cursor) = rest.split_once(" cursor ")?;
    Some((omitted.parse().unwrap(), file, cursor))
}

#[test]
fn a_cursor_continues_only_at_the_same_snapshot() {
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

    // At the same snapshot the next page continues. Joining the two pages equals the whole answer at once.
    let (_, first) = client.find(json!({ "name": "target", "limit": 5 }));
    assert_eq!(head(&first), head(&whole));
    let (omitted, cursor) = more(&first).unwrap_or_else(|| panic!("{first}"));
    assert_eq!((omitted, lines_of(&first).len()), (5, 2));
    let (failed, second) = client.find(json!({ "name": "target", "limit": 100, "cursor": cursor }));
    assert!(!failed && source(&second).is_empty(), "{second}");
    assert_eq!([lines_of(&first), lines_of(&second)].concat(), lines_of(&whole));

    // Switching branches changes the snapshot even if files are the same. Sending the cursor gets a refusal instead of the next page.
    git(&dir, &["checkout", "-q", "other"]);
    let (failed, refused) = client.find(json!({ "name": "target", "cursor": cursor }));
    assert!(failed, "{refused}");
    assert_eq!(error(&refused), Some("revision_changed"));
    assert!(!refused.contains("\ncallers: ") && source(&refused).is_empty(), "a refusal has no content: {refused}");
    assert_ne!(head(&refused).1, head(&first).1);
    assert_eq!(head(&refused).2, head(&first).2);

    // Asking again without a cursor answers at the new snapshot.
    let (failed, again) = client.find(json!({ "name": "target", "limit": 100 }));
    assert!(!failed);
    assert_eq!((lines_of(&again), head(&again)), (lines_of(&whole), head(&refused)));

    let (failed, bad) = client.find(json!({ "name": "target", "cursor": "not-a-cursor" }));
    assert!(failed && error(&bad) == Some("bad_cursor"), "{bad}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn editing_a_file_changes_the_running_servers_answer() {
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
        assert!(began.elapsed() < WAIT, "the new file was not applied: {answer}");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_ne!(head(&after).2, head(&before).2);
    assert_eq!(head(&after).1, head(&before).1);
    assert!(lines_of(&after).contains(&"src/more.ts:2".to_string()), "{after}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_server_reads_only_the_graph_of_the_worktree_it_started_in() {
    let dir = scratch("worktree");
    let (main, other) = (dir.join("main"), dir.join("other"));
    fs::create_dir_all(&main).unwrap();
    repo(&main, 2);
    git(&main, &["worktree", "add", "-q", "-b", "feature", other.to_str().unwrap()]);
    fs::write(other.join("src/app.ts"), "import { target } from './lib';\nexport const only = () => target();\n").unwrap();

    // No folder is passed. The server binds to the worktree containing the folder it started in.
    let mut here = Client::handshake(&main.join("src"), &[]);
    let mut there = Client::handshake(&other, &[]);
    let (a, b) = (here.find_settled(json!({ "name": "target" })), there.find_settled(json!({ "name": "target" })));
    assert_eq!((head(&a).0, head(&b).0), (main.to_str().unwrap(), other.to_str().unwrap()));
    assert_eq!((totals(&a).0, totals(&b).0), (2, 1));
    assert_ne!(head(&a).2, head(&b).2);
    assert!(main.join(".galpi/index.sqlite").is_file() && other.join(".galpi/index.sqlite").is_file());

    // A cursor from one worktree does not work on another worktree's server.
    let (_, page) = here.find(json!({ "name": "target", "limit": 1 }));
    let (failed, refused) = there.find(json!({ "name": "target", "cursor": more(&page).unwrap().1 }));
    assert!(failed && error(&refused) == Some("revision_changed"), "{refused}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_question_that_names_another_worktree_is_answered_from_its_files_as_they_are_now() {
    let dir = scratch("root");
    let (main, other, apart) = (dir.join("main"), dir.join("other"), dir.join("apart"));
    for (repository, callers) in [(&main, 2), (&apart, 3)] {
        fs::create_dir_all(repository).unwrap();
        repo(repository, callers);
    }
    git(&main, &["worktree", "add", "-q", "-b", "feature", other.to_str().unwrap()]);
    fs::write(other.join("src/app.ts"), "import { target } from './lib';\nexport const only = () => target();\n").unwrap();
    let mut client = Client::handshake(&main, &[]);
    let own = client.find_settled(json!({ "name": "target" }));

    // The first question waits until the index fits the files, so it is not refused and nothing is marked as refreshing.
    let (failed, there) = client.find(json!({ "name": "target", "root": other }));
    assert!(!failed && !refreshing(&there), "{there}");
    assert_eq!((head(&there).0, totals(&there).0), (other.to_str().unwrap(), 1));
    // Edits there are followed. A folder inside names the same worktree.
    fs::write(other.join("src/more.ts"), "import { target } from './lib';\nexport const more = () => target();\n").unwrap();
    let began = Instant::now();
    while totals(&client.find_settled(json!({ "name": "target", "root": other.join("src") }))).0 != 2 {
        assert!(began.elapsed() < WAIT, "the edit is not followed");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(client.find_settled(json!({ "name": "target", "root": "src" })), own, "the server's own worktree is answered from its own index");

    // A repository without an index is refused and left as it is, until someone makes one.
    let (failed, refused) = client.find(json!({ "name": "target", "root": apart }));
    assert!(failed && error(&refused) == Some("bad_root") && refused.contains(&format!("index --root {}", apart.display())), "{refused}");
    assert!(!apart.join(".galpi").exists());
    assert!(Command::new(env!("CARGO_BIN_EXE_galpi")).args(["index", "--root", apart.to_str().unwrap()]).output().unwrap().status.success());
    assert_eq!(totals(&client.find_settled(json!({ "name": "target", "root": apart }))).0, 3);
    let (failed, refused) = client.find(json!({ "name": "target", "root": dir.join("none") }));
    assert!(failed && error(&refused) == Some("bad_root"), "{refused}");

    // A worktree made again at the same path gets an index of its own, not the deleted one.
    git(&main, &["worktree", "remove", "--force", other.to_str().unwrap()]);
    git(&main, &["worktree", "add", "-q", "--detach", other.to_str().unwrap()]);
    assert_eq!(totals(&client.find_settled(json!({ "name": "target", "root": other }))).0, 2);
    assert!(other.join(".galpi/index.sqlite").is_file());
    fs::write(other.join("src/app.ts"), "").unwrap();
    let began = Instant::now();
    while totals(&client.find_settled(json!({ "name": "target", "root": other }))).0 != 0 {
        assert!(began.elapsed() < WAIT, "the edit is not followed");
        std::thread::sleep(Duration::from_millis(20));
    }

    // A server without a project of its own still answers about one that is named.
    let mut unbound = Client::handshake(&dir, &[]);
    assert_eq!(totals(&unbound.find_settled(json!({ "name": "target", "root": main }))).0, 2);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_server_seeded_from_a_sibling_worktree_index_answers_only_from_its_own_files() {
    let dir = scratch("seeded");
    let (main, other) = (dir.join("main"), dir.join("other"));
    fs::create_dir_all(&main).unwrap();
    repo(&main, 2);
    let mut here = Client::handshake(&main, &[]);
    assert_eq!(totals(&here.find_settled(json!({ "name": "target" }))).0, 2);

    // Delete the definition only in the new worktree. The calling file is byte-identical to main's. In the copied graph that call is still a resolved link.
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
        assert_eq!(body(answer), ["no definition named \"target\""], "links from the copied graph do not remain: {answer}");
    }
    let instance = |answer: &str| head(answer).2.split('.').next().unwrap().to_string();
    assert_ne!(instance(&a[0].1), instance(&b[0].1), "a copied index counts its own graph snapshots");

    // A cursor from either side does not work on the other side's server.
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
fn two_servers_started_at_once_in_a_new_worktree_answer_from_the_same_graph() {
    let dir = scratch("seeded-race");
    let (main, other) = (dir.join("main"), dir.join("other"));
    fs::create_dir_all(&main).unwrap();
    repo(&main, 2);
    let mut donor = Client::handshake(&main, &[]);
    donor.find_settled(json!({ "name": "target" }));
    git(&main, &["worktree", "add", "-q", "-b", "feature", other.to_str().unwrap()]);
    fs::write(other.join("src/more.ts"), "import { target } from './lib';\nexport const more = () => target();\n").unwrap();

    // Both see no index file and copy one in. Both share the file of whichever placed it first.
    let (mut one, mut two) = (Client::start(&other, &[]), Client::start(&other, &[]));
    one.greet();
    two.greet();
    let (a, b) = (one.find_settled(json!({ "name": "target" })), two.find_settled(json!({ "name": "target" })));
    assert_eq!(totals(&a), (3, 0), "{a}");
    assert_eq!(a, b);
    let seeded = [&one, &two].iter().filter(|client| client.errors.try_iter().any(|line| line.contains("starting from the index of"))).count();
    assert!(seeded > 0, "no server copied an index");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn queries_before_the_first_or_copied_index_is_synced_are_refused() {
    let dir = scratch("not-ready");
    let (main, other) = (dir.join("main"), dir.join("other"));
    fs::create_dir_all(&main).unwrap();
    repo(&main, 2);
    let target = json!({ "name": "target" });
    // While the test holds the write lock the server cannot sync the index. Every query meanwhile must be refused, without exception.
    let refused_while_held = |root: &Path, db: &Path| {
        let mut holder = Connection::open(db).unwrap();
        let held = holder.transaction_with_behavior(TransactionBehavior::Immediate).unwrap();
        let mut client = Client::handshake(root, &[]);
        for _ in 0..5 {
            let (failed, answer) = client.find(target.clone());
            assert!(failed && error(&answer) == Some("not_ready"), "{answer}");
            assert!(!answer.contains("src/"), "no graph rows are included: {answer}");
        }
        drop(held);
        client
    };

    // First index: tables exist, files not yet.
    let db = default_db(&main).unwrap();
    drop(Index::open(&main, &db).unwrap());
    let mut here = refused_while_held(&main, &db);
    assert_eq!(totals(&here.find_settled(target.clone())).0, 2);

    // Copied index: placed with main's graph inside. The new worktree deleted the definition, so answering from that graph would be wrong.
    git(&main, &["worktree", "add", "-q", "-b", "feature", other.to_str().unwrap()]);
    fs::write(other.join("src/lib.ts"), "export function kept() {\n  return 1;\n}\n").unwrap();
    let db = default_db(&other).unwrap();
    assert!(db.exists(), "the sibling worktree's index was placed");
    let mut there = refused_while_held(&other, &db);
    assert_eq!(body(&there.find_settled(target.clone())), ["no definition named \"target\""]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn an_unknown_folder_is_not_guessed_and_answers_no_project() {
    let dir = scratch("unbound");
    let mut client = Client::handshake(&dir, &[]);
    let tools = client.request("tools/list", json!({}));
    assert_eq!(tools["result"]["tools"][0]["name"], "find_symbol", "{tools}");
    assert_eq!(tools["result"]["tools"][0]["_meta"], json!({ "anthropic/alwaysLoad": true }), "{tools}");
    let (failed, answer) = client.find(json!({ "name": "target" }));
    assert!(failed && error(&answer) == Some("no_project"), "{answer}");
    assert!(!dir.join(".galpi").exists(), "writes nothing when not bound");

    // Wrong arguments are a protocol error.
    let wrong = client.request("tools/call", json!({ "name": "find_symbol", "arguments": { "name": 1 } }));
    assert!(wrong.get("error").is_some() || wrong["result"]["isError"] == true, "{wrong}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn answers_without_a_handshake_when_each_request_states_the_revision() {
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
fn two_servers_in_the_same_worktree_answer_from_the_same_graph() {
    let dir = scratch("shared");
    repo(&dir, 2);
    let (mut one, mut two) = (Client::handshake(&dir, &[]), Client::handshake(&dir, &[]));
    let (a, b) = (one.find_settled(json!({ "name": "target" })), two.find_settled(json!({ "name": "target" })));
    assert_eq!((head(&a), lines_of(&a)), (head(&b), lines_of(&b)));

    // If both servers notice one edit, the graph still changes once. A cursor from one side works on the other.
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

#[test]
fn a_server_leaves_an_index_that_another_version_rebuilt() {
    let dir = scratch("version");
    repo(&dir, 1);
    let mut client = Client::handshake(&dir, &[]);
    client.find_settled(json!({ "name": "target" }));
    let db = Connection::open(default_db(&dir).unwrap()).unwrap();
    db.execute("UPDATE meta SET value = '9999' WHERE key = 'format'", []).unwrap();
    fs::write(dir.join("src/lib.ts"), "export function moved() {}\n").unwrap();
    client.told("refresh failed: another version of galpi");
    let answer = client.request("tools/call", json!({ "name": "find_symbol", "arguments": { "name": "target" } }));
    assert!(answer["error"]["message"].as_str().is_some_and(|reason| reason.contains("restart the agent")), "{answer}");
    let written: i64 = db.query_row("SELECT COUNT(*) FROM symbol WHERE name = 'moved'", [], |row| row.get(0)).unwrap();
    assert_eq!(written, 0, "no row of this version in the other one's index");
    let _ = fs::remove_dir_all(dir);
}

/// A repository with the given files written and committed.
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
fn servers_started_at_once_on_an_empty_index_still_initialize() {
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
        assert_eq!(a, b, "run {attempt}: the first runs read indexes at different snapshots");
        assert!(a.contains("main.go:2-2 function main"), "{a}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn calls_follow_repeated_edits_to_a_config_read_through_extends() {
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
fn the_first_page_of_a_long_definition_also_carries_call_sites() {
    let dir = scratch("caller-first");
    let definition = format!("export function target() {{\n{}}}\n", "  console.log(0);\n".repeat(66));
    committed(
        &dir,
        &[("lib.ts", &definition), ("use.ts", "import { target } from './lib';\nexport function use() { target(); }\n")],
    );
    let mut client = Client::handshake(&dir, &[]);
    let mut page = client.find_settled(json!({ "name": "target", "limit": 60 }));
    assert_eq!(lines_of(&page), ["use.ts:2"], "{page}");
    assert!(page.lines().count() <= 60, "{page}");
    let mut joined = source(&page).into_iter().map(str::to_string).collect::<Vec<_>>();
    while let Some((_, cursor)) = more(&page) {
        let previous = cursor.to_string();
        let (failed, next) = client.find(json!({ "name": "target", "cursor": cursor, "limit": 100 }));
        assert!(!failed && more(&next).map(|(_, at)| at) != Some(previous.as_str()), "{next}");
        joined.extend(source(&next).into_iter().map(str::to_string));
        assert!(lines_of(&next).is_empty(), "calls carried on the first page appear again: {next}");
        page = next;
    }
    let expected = definition.lines().enumerate().map(|(at, line)| format!("{}| {line}", at + 1)).collect::<Vec<_>>();
    assert_eq!(joined, expected);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn definitions_crowded_in_one_file_continue_within_the_whole_answer_limit() {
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
fn unconfirmed_calls_are_answered_on_a_page_that_can_carry_their_candidates() {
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
fn a_cursor_continues_only_for_the_same_name_and_file() {
    let dir = scratch("cursor-target");
    repo(&dir, 5);
    let mut client = Client::handshake(&dir, &[]);
    let page = client.find_settled(json!({ "name": "target", "file": "src/lib.ts", "limit": 3 }));
    let (_, cursor) = more(&page).unwrap_or_else(|| panic!("{page}"));
    for query in [
        json!({ "name": "use0", "file": "src/lib.ts", "cursor": cursor }),
        json!({ "name": "target", "file": "src/app.ts", "cursor": cursor }),
    ] {
        let (failed, answer) = client.find(query);
        assert!(failed && error(&answer) == Some("bad_cursor"), "{answer}");
    }
    // Left out or in a list with others, the file and the name are clear from the cursor.
    let (failed, next) = client.find(json!({ "name": "target", "file": "src/lib.ts", "cursor": cursor }));
    assert!(!failed && !lines_of(&next).is_empty(), "{next}");
    for query in [json!({ "name": "target", "cursor": cursor }), json!({ "name": "use0, target", "cursor": cursor })] {
        assert_eq!(client.find(query).1, next);
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn the_build_profile_that_resolved_go_calls_appears_in_the_answer() {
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
fn the_build_profile_is_written_only_for_answers_on_files_it_split() {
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
    // An answer mixed with sections of other languages lists the files under that profile.
    let page = client.find_settled(json!({ "name": "hop" }));
    assert!(page.contains("\nanalysis: Go linux/amd64 (CGO_ENABLED=0) for svc/hop.go\n"), "{page}");
    assert!(page.contains("\"hop\" is defined in 2 files"), "{page}");
    // When one file was chosen, only the profile is written. Answers on non-Go files do not carry it.
    let page = client.find_settled(json!({ "name": "hop", "file": "svc/hop.go" }));
    assert!(page.contains("\nanalysis: Go linux/amd64 (CGO_ENABLED=0)\n"), "{page}");
    let page = client.find_settled(json!({ "name": "hop", "file": "web/hop.ts" }));
    assert!(!page.contains("analysis:"), "{page}");
    // Not written for paths not in the index or names not in that file.
    let page = client.find_settled(json!({ "file": "svc/missing.go" }));
    assert!(page.contains("svc/missing.go is not in the index") && !page.contains("analysis:"), "{page}");
    let page = client.find_settled(json!({ "name": "nothing", "file": "svc/hop.go" }));
    assert!(!page.contains("analysis:"), "{page}");
    let page = client.find_settled(json!({ "file": "svc/hop.go" }));
    assert!(page.contains("\nanalysis: Go linux/amd64 (CGO_ENABLED=0)\n"), "{page}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn an_in_memory_index_takes_no_cursor() {
    let dir = scratch("memory-cursor");
    committed(&dir, &[("a.ts", "export function f() {}\n")]);
    // The in-memory index is rebuilt every run, so a cursor from an earlier run only ever gets the different-snapshot refusal.
    let done = Command::new(env!("CARGO_BIN_EXE_galpi")).args(["find", "f", "--cursor", "1:3:0.none.0.0", "--db", ":memory:", "--root"]).arg(&dir).output().unwrap();
    assert!(!done.status.success());
    assert!(String::from_utf8_lossy(&done.stderr).contains("--cursor needs a file-backed index"), "{done:?}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn every_call_site_carries_its_source_line_and_an_argument_can_drop_it() {
    let dir = scratch("snippets");
    repo(&dir, 4);
    let mut client = Client::handshake(&dir, &[]);
    let whole = client.find_settled(json!({ "name": "target" }));
    assert_eq!(source(&whole), ["1| export function target() {", "2|   return 1;", "3| }"]);
    let expected: Vec<(String, Option<String>)> =
        (0..4).map(|n| (format!("src/app.ts:{}", n + 2), Some(format!("export function use{n}() {{ return target(); }}")))).collect();
    assert_eq!(sites(&whole), expected);

    // Dropping the line source leaves the same call sites.
    let (_, bare) = client.find(json!({ "name": "target", "snippets": false }));
    assert_eq!(lines_of(&bare), lines_of(&whole));
    assert!(sites(&bare).iter().all(|(_, snippet)| snippet.is_none()), "{bare}");
    assert_eq!(source(&bare), source(&whole));

    // Dropping the definition source fills the page from the call sites. The omitted count also counts only call sites.
    let (_, calls) = client.find(json!({ "name": "target", "source": false, "limit": 3 }));
    assert_eq!(body(&calls)[0], "src/lib.ts:1-3 function target");
    assert!(source(&calls).is_empty(), "{calls}");
    assert_eq!(sites(&calls), expected[..3]);
    assert_eq!(more(&calls).map(|(omitted, _)| omitted), Some(1));
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn the_next_page_follows_what_the_first_page_decided() {
    let dir = scratch("options");
    repo(&dir, 7);
    let mut client = Client::handshake(&dir, &[]);
    let whole = client.find_settled(json!({ "name": "target", "limit": 100 }));
    assert_eq!(lines_of(&whole), (2..9).map(|line| format!("src/app.ts:{line}")).collect::<Vec<_>>());

    // Asking for the next page with different arguments still follows the first page's. Following the arguments would shift positions by the number of source lines, so call sites would overlap or go missing.
    for (first, next) in [(json!({ "source": false }), json!({ "source": true, "snippets": false })), (json!({}), json!({ "source": false, "snippets": false }))] {
        let ask = |mut arguments: Value, options: Value| {
            arguments.as_object_mut().unwrap().extend(options.as_object().unwrap().clone());
            arguments
        };
        let (_, one) = client.find(ask(json!({ "name": "target", "limit": 5 }), first.clone()));
        let cursor = more(&one).unwrap_or_else(|| panic!("{one}")).1;
        let (failed, two) = client.find(ask(json!({ "name": "target", "limit": 100, "cursor": cursor }), next));
        assert!(!failed && source(&two).is_empty(), "{two}");
        assert_eq!([sites(&one), sites(&two)].concat(), sites(&whole), "when the first page was asked with {first}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn an_unknown_name_gets_similar_names() {
    let dir = scratch("similar");
    let names = ["render", "Render", "renderer", "renderAll", "prerender", "other"];
    let text: String = names.iter().map(|name| format!("export function {name}() {{}}\n")).collect();
    committed(&dir, &[("src/a.ts", &text)]);
    let mut client = Client::handshake(&dir, &[]);

    // Order: names differing only in case, names starting with it, names containing it. Within a group shorter names come first.
    let whole = client.find_settled(json!({ "name": "RENDER" }));
    let listed = ["Render function src/a.ts:2", "render function src/a.ts:1", "renderer function src/a.ts:3", "renderAll function src/a.ts:4", "prerender function src/a.ts:5"];
    assert_eq!(body(&whole), [&["no definition named \"RENDER\"", "similar names:"], &listed[..]].concat());

    // What exceeds the limit continues with a cursor.
    let (_, first) = client.find(json!({ "name": "RENDER", "limit": 2 }));
    let (omitted, cursor) = more(&first).unwrap_or_else(|| panic!("{first}"));
    let (_, second) = client.find(json!({ "name": "RENDER", "cursor": cursor }));
    assert_eq!((omitted, &body(&first)[2..4], &body(&second)[2..]), (3, &listed[..2], &listed[2..]));

    // If a file was chosen and the name is not in it, say which file lacks it and give the same name from other files.
    let (_, elsewhere) = client.find(json!({ "name": "other", "file": "src/b.ts" }));
    assert_eq!(body(&elsewhere), ["no definition named \"other\" in src/b.ts", "similar names:", "other function src/a.ts:6"]);

    // The searched name's characters are matched literally.
    for name in ["r_nder", "%"] {
        let (failed, none) = client.find(json!({ "name": name }));
        assert!(!failed && body(&none) == [format!("no definition named \"{name}\"")], "{none}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_file_without_a_name_gets_that_files_definitions_in_line_order() {
    let dir = scratch("outline");
    let text = "export function zoom() {\n  return 2;\n}\nexport class Shape {\n  area() {\n    return 0;\n  }\n}\nexport function make() {\n  return new Shape();\n}\n";
    committed(&dir, &[("src/shape.ts", text)]);
    let mut client = Client::handshake(&dir, &[]);
    let whole = client.find_settled(json!({ "file": "src/shape.ts" }));
    assert_eq!(body(&whole), ["src/shape.ts: 4 definitions; imported or called by no indexed file", "1-3 function zoom", "4-8 class Shape", "5-7 method Shape.area", "9-11 function make"]);

    let (_, first) = client.find(json!({ "file": "src/shape.ts", "limit": 3 }));
    let (omitted, cursor) = more(&first).unwrap_or_else(|| panic!("{first}"));
    let (_, second) = client.find(json!({ "file": "src/shape.ts", "cursor": cursor }));
    assert_eq!((omitted, &body(&first)[1..4], &body(&second)[1..]), (1, &body(&whole)[1..4], &body(&whole)[4..]));

    let (failed, unknown) = client.find(json!({ "file": "src/none.ts" }));
    assert!(!failed && body(&unknown) == ["src/none.ts is not in the index"], "{unknown}");

    // With neither name nor file nothing was asked. A protocol error.
    let empty = client.request("tools/call", json!({ "name": "find_symbol", "arguments": {} }));
    assert!(empty.get("error").is_some(), "{empty}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_name_with_an_owner_finds_only_that_owners_definitions() {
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
    // Asked without the owner, definitions in both files are answered per file.
    let both = client.find_settled(json!({ "name": "run" }));
    let part = |path: &str, owner: &str, returned: usize, calls: &[&str]| {
        let source = ["2|   run() {".to_string(), format!("3|     return {returned};"), "4|   }".to_string()];
        [vec![format!("{path}:2-4 method {owner}.run")], source.to_vec(), vec!["callers: 1 confirmed, 0 unconfirmed".to_string(), "src/use.ts".to_string()], calls.iter().map(|line| line.to_string()).collect()].concat()
    };
    assert_eq!(body(&both), [vec!["\"run\" is defined in 2 files".to_string()], part("src/a.ts", "Alpha", 1, &["  4 go", "    3| export function go(a: Alpha, b: Beta) {", "    4|   a.run();", "    5|   b.run();", "    6| }"]), part("src/b.ts", "Beta", 2, &["  5 go | b.run();"])].concat());

    let (_, alpha) = client.find(json!({ "name": "Alpha.run" }));
    assert_eq!(body(&alpha)[0], "src/a.ts:2-4 method Alpha.run");
    assert_eq!((totals(&alpha), sites(&alpha)), ((1, 0), vec![("src/use.ts:4".to_string(), Some("a.run();".to_string()))]));

    // If that owner does not exist, similar-named definitions are given.
    let (failed, none) = client.find(json!({ "name": "Gamma.run" }));
    assert!(!failed, "{none}");
    assert_eq!(body(&none), ["no definition named \"Gamma.run\"", "similar names:", "run method src/a.ts:2 in Alpha", "run method src/b.ts:2 in Beta"]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_name_in_several_files_splits_the_limit_across_sections_each_with_its_own_cursor() {
    let dir = scratch("several");
    // pick is in two files. a's is on line 3 with one call site; b's is on line 6 with five. One more call cannot be told apart.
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

    // The content and answer lines a leaves unused go to b. The header, each file path and the cursors also need lines.
    let whole = client.find_settled(json!({ "name": "pick", "limit": 12 }));
    let split = parts(&whole);
    assert_eq!(body(&whole)[0], "\"pick\" is defined in 2 files");
    assert_eq!(split.iter().map(lines).collect::<Vec<_>>(), [(3, 1), (5, 1)], "{whole}");
    // A section carries only sites resolved to its own definition. Unconfirmed ones are not carried; only their count is written per section, and those left out count as omitted.
    assert_eq!(split.iter().map(|part| totals(part)).collect::<Vec<_>>(), [(1, 1), (5, 1)]);
    assert_eq!(split.iter().map(|part| lines_of(part)).collect::<Vec<_>>(), [vec!["src/use-a.ts:2"], vec!["src/use-b.ts:2"]]);
    assert_eq!(split.iter().map(|part| more_of(part).map(|(omitted, file, _)| (omitted, file))).collect::<Vec<_>>(), [Some((1, "src/a.ts")), Some((6, "src/b.ts"))]);

    // A small limit also applies to the content and the whole answer.
    for limit in 1..=16 {
        let (_, answer) = client.find(json!({ "name": "pick", "limit": limit }));
        let used: usize = parts(&answer).iter().map(|part| source(part).len() + sites(part).len()).sum();
        assert!((1..=limit.min(15)).contains(&used), "{answer}");
        assert!(answer.lines().count() <= 20, "{answer}");
    }
    let (_, uncut) = client.find(json!({ "name": "pick", "limit": 100 }));
    let complete: usize = parts(&uncut).iter().map(|part| source(part).len() + sites(part).len()).sum();
    assert_eq!(complete, 15, "{uncut}");

    // Sending a section's cursor with that file continues where the section stopped. The section joined with the continued pages equals the answer for that file alone.
    // With a small limit both sections stop midway.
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
            assert_eq!(joined, content(&alone), "when {file} was asked with {options}");
        }
    }

    // Without source, sections carry only call sites.
    let (_, bare) = client.find(json!({ "name": "pick", "source": false, "limit": 4 }));
    assert_eq!(parts(&bare).iter().map(lines).collect::<Vec<_>>(), [(0, 1), (0, 3)], "{bare}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_server_with_a_fixed_page_size_ignores_the_request_limit() {
    let dir = scratch("fixed");
    repo(&dir, 7);
    let mut client = Client::handshake(&dir, &["--limit", "2"]);
    let lines = |answer: &str| source(answer).len() + lines_of(answer).len();

    let first = client.find_settled(json!({ "name": "target", "limit": 50 }));
    let (omitted, cursor) = more(&first).unwrap_or_else(|| panic!("{first}"));
    assert_eq!((lines(&first), omitted), (2, 8), "{first}");

    // Continued pages, and requests sending a value not valid as a limit, are answered at the fixed size too.
    for arguments in [json!({ "name": "target", "limit": 50, "cursor": cursor }), json!({ "name": "target", "limit": "many" })] {
        let (failed, page) = client.find(arguments);
        assert!(!failed && lines(&page) == 2 && more(&page).is_some(), "{page}");
    }

    // The tool description announces the fixed size so agents do not try to change the limit.
    let tools = client.request("tools/list", json!({}));
    let described = tools["result"]["tools"][0]["inputSchema"]["properties"]["limit"]["description"].as_str().unwrap_or_else(|| panic!("{tools}"));
    assert!(described.contains("fixed limit of 2 lines"), "{described}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn the_first_page_of_four_sections_carries_resolved_calls_per_section() {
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
        let request = Request { name: Some("hop".into()), file: None, limit: 20, cursor: None, source: true, snippets: true, ..Default::default() };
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

#[test]
fn ignored_folder_flood_does_not_mark_refreshing_while_real_edits_and_workspace_links_refresh() {
    let dir = scratch("ignored-flood");
    committed(
        &dir,
        &[
            (".gitignore", "target/\nbuild/\n"),
            ("packages/ws/index.ts", "export function wsFn() { return 1; }\n"),
            ("src/lib.ts", "export function liveTarget() { return 1; }\n"),
            ("src/use.ts", "import { liveTarget } from './lib';\nimport { wsFn } from '@acme/ws';\nexport function use() { liveTarget(); wsFn(); }\n"),
        ],
    );
    fs::create_dir_all(dir.join(".git/galpi-flood-tmp")).unwrap();
    fs::create_dir_all(dir.join("node_modules/flood-pkg")).unwrap();
    fs::create_dir_all(dir.join("target/flood-tmp")).unwrap();
    fs::create_dir_all(dir.join("build")).unwrap();
    fs::write(dir.join("build/later.ts"), "export function fromBuild() { return 1; }\n").unwrap();

    let mut client = Client::handshake(&dir, &[]);
    assert_eq!(lines_of(&client.find_settled(json!({ "name": "liveTarget", "file": "src/lib.ts", "source": false }))), ["src/use.ts:3"]);

    // Flood ignored folders (.git, nested node_modules, gitignored target) while querying.
    let dirs = [dir.join(".git/galpi-flood-tmp"), dir.join("node_modules/flood-pkg"), dir.join("target/flood-tmp")];
    for i in 0..120 {
        fs::write(dirs[i % dirs.len()].join(format!("f_{i}.js")), format!("export const x = {i};\n")).unwrap();
        if i % 15 == 0 {
            let (failed, ans) = client.find(json!({ "name": "liveTarget", "file": "src/lib.ts", "source": false }));
            assert!(!failed && !refreshing(&ans), "ignored flood triggered refreshing: {ans}");
        }
    }
    for i in 0..120 {
        let _ = fs::remove_file(dirs[i % dirs.len()].join(format!("f_{i}.js")));
    }
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(25));
        let (failed, ans) = client.find(json!({ "name": "liveTarget", "file": "src/lib.ts", "source": false }));
        assert!(!failed && !refreshing(&ans), "post-flood query saw refreshing: {ans}");
    }

    // Real source edits still refresh promptly.
    fs::write(dir.join("src/lib.ts"), "export function liveTarget() { return 1; }\nexport function afterFlood() { return 2; }\n").unwrap();
    let began = Instant::now();
    loop {
        let page = client.find_settled(json!({ "name": "afterFlood", "source": false }));
        if page.contains("src/lib.ts:2") {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(3), "real edit not reflected: {page}");
        std::thread::sleep(Duration::from_millis(20));
    }

    // Workspace symlinks under node_modules still refresh import resolution when created and removed.
    #[cfg(unix)]
    {
        fs::create_dir_all(dir.join("node_modules/@acme")).unwrap();
        let link = dir.join("node_modules/@acme/ws");
        std::os::unix::fs::symlink(dir.join("packages/ws"), &link).unwrap();
        let began = Instant::now();
        loop {
            let page = client.find_settled(json!({ "name": "wsFn", "file": "packages/ws/index.ts", "source": false }));
            if lines_of(&page) == ["src/use.ts:3"] {
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(3), "workspace symlink not reflected: {page}");
            std::thread::sleep(Duration::from_millis(20));
        }
        fs::remove_file(&link).unwrap();
        let began = Instant::now();
        loop {
            let page = client.find_settled(json!({ "name": "wsFn", "file": "packages/ws/index.ts", "source": false }));
            if totals(&page).0 == 0 {
                break;
            }
            assert!(began.elapsed() < Duration::from_secs(3), "removed workspace symlink not reflected: {page}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    // Editing .gitignore to un-ignore `build/` brings its files into the index.
    fs::write(dir.join(".gitignore"), "target/\n").unwrap();
    let began = Instant::now();
    loop {
        let page = client.find_settled(json!({ "name": "fromBuild", "source": false }));
        if page.contains("build/later.ts:1") {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(3), "un-ignored build file not reflected: {page}");
        std::thread::sleep(Duration::from_millis(20));
    }

    let _ = fs::remove_dir_all(dir);
}

#[test]
fn confirmed_callers_pack_by_actual_file_headers_within_line_limit() {
    let dir = scratch("pack-callers");
    // 32 call sites in one file render as 1 worktree + 1 def + 1 callers + 1 path + 32 sites = 36 lines,
    // which fits inside limit=40 on a single page instead of pessimistically charging 2 lines per call site.
    repo(&dir, 32);
    let mut client = Client::handshake(&dir, &[]);
    let page = client.find_settled(json!({ "name": "target", "source": false, "snippets": false, "limit": 40 }));
    assert!(page.lines().count() <= 40, "{page}");
    assert_eq!(lines_of(&page).len(), 32, "{page}");
    assert!(more(&page).is_none(), "expected all 32 callers on one page: {page}");

    // When a tight limit splits callers across pages, every page stays within limit and concatenates without gaps or duplicates.
    let mut all = Vec::new();
    let mut cur = client.find_settled(json!({ "name": "target", "source": false, "snippets": false, "limit": 20 }));
    loop {
        assert!(cur.lines().count() <= 20, "{cur}");
        all.extend(lines_of(&cur));
        let Some((_, cursor)) = more(&cur) else { break };
        let (failed, next) = client.find(json!({ "name": "target", "cursor": cursor, "limit": 20 }));
        assert!(!failed, "{next}");
        cur = next;
    }
    assert_eq!(all, (2..34).map(|line| format!("src/app.ts:{line}")).collect::<Vec<_>>());
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn unindexed_language_file_and_empty_worktree_state_why_nothing_was_found() {
    let dir = scratch("unindexed-hint");
    committed(&dir, &[("src/main.rb", "def main; end\n")]);
    let mut client = Client::handshake(&dir, &[]);

    // Pure unsupported-language worktree: empty file table explains why nothing was found on the first turn.
    let empty_tree = client.find_settled(json!({ "name": "main" }));
    assert!(empty_tree.contains("no TS/JS, Python, Go, Java or Rust files are indexed"), "{empty_tree}");

    // Passing a file whose language is not indexed explicitly states so even when other files are indexed.
    fs::write(dir.join("src/app.ts"), "export function hello() { return 1; }\n").unwrap();
    let began = Instant::now();
    loop {
        let ready = client.find_settled(json!({ "name": "hello", "source": false }));
        if ready.contains("src/app.ts:1-1") {
            break;
        }
        assert!(began.elapsed() < Duration::from_secs(3), "{ready}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let ruby_file = client.find_settled(json!({ "name": "main", "file": "src/main.rb" }));
    assert!(ruby_file.contains("src/main.rb is not in an indexed language"), "{ruby_file}");

    // Unknown symbol in a supported language keeps the clean concise reply.
    let missing_ts = client.find_settled(json!({ "name": "missingSymbol" }));
    assert_eq!(body(&missing_ts), ["no definition named \"missingSymbol\""]);
    let _ = fs::remove_dir_all(dir);
}

/// The callers in an answer, as `file:line name`, with a `?` where the call is not confirmed.
fn callers(answer: &str) -> Vec<String> {
    let (mut file, mut mark, mut found) = ("", "", Vec::new());
    for line in body(answer).iter().skip_while(|line| !line.starts_with("callers: ")).skip(1) {
        if let Some(call) = line.strip_prefix("  ") {
            // Not the lines around a call outside every function.
            if call.split(' ').next().is_some_and(|number| number.parse::<u32>().is_ok()) {
                found.push(format!("{file}:{}{mark}", call.split(" | ").next().unwrap()));
            }
        } else if line.starts_with("text search ") || *line == "other uses:" {
            break;
        } else if let Some(rest) = line.strip_prefix("unconfirmed") {
            (file, mark) = ("", if rest.is_empty() { "" } else { "?" });
        } else {
            file = line;
        }
    }
    found
}

#[test]
fn component_files_call_what_they_name() {
    let dir = scratch("components");
    committed(
        &dir,
        &[
            (".gitignore", "out/\n"),
            ("src/api.ts", "export function load() { return 1; }\nexport const save = () => load();\nexport class Store {\n  reset() {}\n}\nexport const store = new Store();\nexport function useList() {\n  const add = () => save();\n  return { add };\n}\nexport default function plain() {}\n"),
            ("src/Page.vue", "<script setup lang=\"ts\">\nimport { load, store } from './api';\nimport { computed } from 'vue';\nload();\nconst held = computed(() => store);\nheld.value.reset();\n</script>\n<template>\n  <p v-if=\"load()\" @click=\"held.reset()\">load</p>\n</template>\n"),
            // A word of a text is no use.
            ("src/List.svelte", "<script lang=\"ts\">\n  import { useList } from './api';\n  import Page from './Page.vue';\n  const { add } = useList();\n</script>\n<button onclick={() => add()}>load and save</button>\n<Page />\n"),
            ("src/pages/index.astro", "---\nimport * as api from '../api';\nconst one = api.load();\n---\n<p>{one}</p>\n{[1].map(() => <b>{api.save()}</b>)}\n"),
            ("out/Old.vue", "<script>\nimport { load, save } from '../src/api';\nload();\n</script>\n"),
            // Nuxt and others import components by themselves.
            ("src/my-card.vue", "<template><b>1</b></template>\n"),
            ("src/Cards.vue", "<template>\n<my-card />\n<MyCard />\n</template>\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let load = client.find_settled(json!({ "name": "load" }));
    assert_eq!(callers(&load), ["src/Page.vue:4 -", "src/Page.vue:9 Page", "src/api.ts:2 save", "src/pages/index.astro:3 one"], "{load}");
    let mut ask = |name: &str| client.find(json!({ "name": name })).1;
    for (name, want) in [
        ("save", vec!["src/api.ts:8 useList.add", "src/pages/index.astro:6 Index"]),
        ("Store.reset", vec!["src/Page.vue:6 -", "src/Page.vue:9 Page"]),
        ("add", vec!["src/List.svelte:6 List"]),
        ("Page", vec!["src/List.svelte:7 List"]),
    ] {
        let answer = ask(name);
        assert_eq!(callers(&answer), want, "{answer}");
    }

    let card = ask("MyCard");
    assert_eq!(searched(&card).1, ["`git grep --untracked -w MyCard`, already done, finds besides these lines: 2 calls not linked to a definition:", "  src/Cards.vue:2 | <my-card />", "  :3 | <MyCard />"], "{card}");

    // An edit shows, and so does what it means for a change.
    fs::write(dir.join("src/Page.vue"), "<script>\nimport plain, { save } from './api';\nplain(save());\n</script>\n").unwrap();
    fs::remove_file(dir.join("src/pages/index.astro")).unwrap();
    let began = Instant::now();
    loop {
        let save = client.find_settled(json!({ "name": "save" }));
        if callers(&save) == ["src/Page.vue:3 -", "src/api.ts:8 useList.add"] {
            break;
        }
        assert!(began.elapsed() < WAIT, "{save}");
        std::thread::sleep(Duration::from_millis(20));
    }
    let api = fs::read_to_string(dir.join("src/api.ts")).unwrap();
    fs::write(dir.join("src/api.ts"), api.replace("plain() {}", "plain(one: number) {}")).unwrap();
    let changed = Client::handshake(&dir, &[]).find_settled(json!({ "diff": "HEAD", "file": "src/api.ts" }));
    assert!(changed.contains("src/Page.vue") && !changed.contains("not read"), "{changed}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn component_files_name_a_definition_only_where_their_imports_lead_to_it() {
    let dir = scratch("component-paths");
    committed(
        &dir,
        &[
            ("tsconfig.json", "{ \"compilerOptions\": { \"paths\": { \"@/*\": [\"./src/*\"] } } }\n"),
            ("src/api.ts", "export function load() { return 1; }\nconst service = makeService();\nexport default service;\n"),
            // Another file with the same names, and one that exports them again.
            ("src/other.ts", "export function load() { return 2; }\nexport default function other() {}\n"),
            ("src/index.ts", "export * from './api';\nexport { load as start } from './api';\n"),
            ("src/Near.vue", "<script setup lang=\"ts\">\nimport http, { load } from './api';\nload();\n</script>\n"),
            ("src/Far.vue", "<script setup lang=\"ts\">\nimport { load } from '@/other';\nimport { load as other } from 'load';\nload();\nother();\n</script>\n"),
            ("src/Again.vue", "<script setup lang=\"ts\">\nimport { start } from '.';\n</script>\n<template><p :a=\"start()\" /></template>\n"),
            ("src/Whole.svelte", "<script lang=\"ts\">\n  import * as api from '@/api';\n  api.load();\n</script>\n"),
            // Nothing is imported: a framework may do that, unless the name is the file's own.
            ("src/Auto.vue", "<script setup lang=\"ts\">\nconst one = load();\n</script>\n"),
            ("src/Own.vue", "<script lang=\"ts\">\nexport default defineComponent({ methods: { load() { return 3; } } });\n</script>\n<template><p @click=\"load()\"></p></template>\n"),
            ("src/Auto.svelte", "<script lang=\"ts\">\n  let { load }: { load: () => void } = $props();\n  load();\n</script>\n"),
            // The names SvelteKit and Nuxt give without a tsconfig that says so.
            ("kit/svelte.config.js", "export default {};\n"),
            ("kit/src/lib/deep.ts", "export function deep() {}\n"),
            ("kit/src/routes/+page.svelte", "<script>\n  import { deep } from '$lib/deep';\n  deep();\n</script>\n"),
            ("web/nuxt.config.ts", "export default {};\n"),
            ("web/app/deep.ts", "export function wide() {}\n"),
            ("web/app/pages/index.vue", "<script setup>\nimport { wide } from '~/deep';\nwide();\n</script>\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    client.find_settled(json!({ "name": "load" }));
    for (name, file, want) in [
        ("load", "src/api.ts", vec!["src/Again.vue:4 Again", "src/Near.vue:3 -", "src/Whole.svelte:3 -"]),
        ("load", "src/other.ts", vec!["src/Far.vue:4 -"]),
        ("deep", "kit/src/lib/deep.ts", vec!["kit/src/routes/+page.svelte:3 -"]),
        ("wide", "web/app/deep.ts", vec!["web/app/pages/index.vue:3 -"]),
    ] {
        let (_, answer) = client.find(json!({ "name": name, "file": file }));
        assert_eq!(callers(&answer).into_iter().filter(|call| !call.ends_with('?')).collect::<Vec<_>>(), want, "{answer}");
    }
    let _ = fs::remove_dir_all(dir);
}

/// Every line that calls `run` here is a call of `Held.run`, found through what Vue, Pinia and Svelte give back.
#[test]
fn component_files_are_followed_through_the_types_of_their_framework() {
    let dir = scratch("component-types");
    committed(
        &dir,
        &[
            ("src/held.ts", "export class Held {\n  value = 1;\n  run() {}\n}\nexport interface Choice { value: string; run(): void }\n"),
            ("src/store.ts", "import { defineStore } from 'pinia';\nimport { ref } from 'vue';\nimport { Held } from './held';\nexport const useKept = defineStore('kept', () => {\n  const held = ref(new Held());\n  const act = () => held.value.run();\n  return { held, act };\n});\nexport const useOld = defineStore('old', { state: () => ({ held: new Held() }), actions: { go() {} } });\nexport function useBoth() {\n  const { act } = useKept();\n  return { act };\n}\n"),
            ("src/Panel.vue", "<script setup lang=\"ts\">\nimport { ref } from 'vue';\nimport { Held, type Choice } from './held';\nconst props = withDefaults(defineProps<{ held: Held; choice: Choice }>(), {});\nprops.held.run();\nprops.choice.run();\nconst inner = ref(new Held());\nfunction focus() {}\ndefineExpose({ focus, inner });\n</script>\n<template>\n  <p @click=\"inner.run()\" />\n</template>\n"),
            (
                "src/Page.vue",
                "<script setup lang=\"ts\">\nimport { computed, ref, toRefs, unref, useTemplateRef, watch, type Ref } from 'vue';\nimport { storeToRefs } from 'pinia';\nimport { Held } from './held';\nimport { useKept, useOld, useBoth } from './store';\nimport Panel from './Panel.vue';\nconst panel = ref<InstanceType<typeof Panel> | null>(null);\nconst again = useTemplateRef<InstanceType<typeof Panel>>('again');\nconst made = computed(() => new Held());\nconst given: Ref<Held | undefined> = ref();\nmade.value.run();\ngiven.value?.run();\nunref(made).run();\nwatch(made, (now) => now.run());\nuseKept().held.run();\nuseOld().held.run();\nstoreToRefs(useKept()).held.value.run();\nconst { act } = useBoth();\nact();\npanel.value?.focus();\npanel.value?.inner.run();\n</script>\n<template>\n  <Panel ref=\"panel\" @click=\"made.run()\" />\n  <Panel ref=\"again\" @click=\"again?.focus()\" />\n</template>\n",
            ),
            ("src/Rune.svelte", "<script lang=\"ts\">\n  import { Held } from './held';\n  let { held = $bindable() }: { held: Held } = $props();\n  let one = $state(new Held());\n  const two = $derived(one);\n  held.run();\n  one.run();\n</script>\n<button onclick={() => two.run()}>run</button>\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    client.find_settled(json!({ "name": "Held" }));
    for (name, want) in [
        (
            "Held.run",
            vec![
                "src/Page.vue:11 -",
                "src/Page.vue:12 -",
                "src/Page.vue:13 -",
                "src/Page.vue:14 -",
                "src/Page.vue:15 -",
                "src/Page.vue:16 -",
                "src/Page.vue:17 -",
                "src/Page.vue:21 -",
                "src/Page.vue:24 Page",
                "src/Panel.vue:5 -",
                "src/Panel.vue:12 Panel",
                "src/Rune.svelte:6 -",
                "src/Rune.svelte:7 -",
                "src/Rune.svelte:9 Rune",
                "src/store.ts:6 useKept.act",
            ],
        ),
        ("focus", vec!["src/Page.vue:20 -", "src/Page.vue:25 Page"]),
        ("act", vec!["src/Page.vue:19 -"]),
    ] {
        let (_, answer) = client.find(json!({ "name": name }));
        assert_eq!(callers(&answer), want, "{answer}");
    }
    let _ = fs::remove_dir_all(dir);
}

/// The line that counts the callers and the other uses.
fn counted(answer: &str) -> &str {
    answer.lines().find(|line| line.starts_with("callers: ")).unwrap_or_else(|| panic!("no counts: {answer}"))
}

/// Whoever changes a definition needs every place with its name. The answer says which are left after the callers, so that nobody has to search again.
#[test]
fn all_callers_come_at_once_and_a_text_search_tells_what_else_has_the_name() {
    let calls = |count: usize| "  load(1);\n".repeat(count);
    let dir = scratch("mentions");
    committed(
        &dir,
        &[
            ("src/api.ts", "// load reads one row.\nexport function load(id: number) { return id; }\nexport function wide() {}\n"),
            ("src/use.ts", &format!("import {{ load }} from './api';\nexport function all() {{\n{}}}\n", calls(80))),
            ("src/other.ts", "export class Box {\n  load() { return 'load'; }\n}\nexport const own = (box: Box) => box.load();\nexport const names = ['load', 'store'];\nexport const reload = 1;\n"),
            ("src/wide.ts", &format!("import {{ wide }} from './api';\nexport function every() {{\n{}}}\n", "  wide();\n".repeat(300))),
            ("docs/api.md", "Call `load` with an id.\n"),
            ("src/bare.ts", "export function bare() {}\nexport const entry = {\n  event:\n    'bare',\n  of: 1,\n};\n"),
            ("src/plain.ts", &format!("export function plain() {{}}\n{}export const q = 'plain()';\n", (0..45).map(|n| format!("export const p{n} = 'plain';\n")).collect::<String>())),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let answer = client.find_settled(json!({ "name": "load", "file": "src/api.ts" }));
    assert_eq!((totals(&answer), lines_of(&answer).len(), more(&answer)), ((80, 0), 80, None), "{answer}");
    let found = "`git grep --untracked -w load`, already done, finds besides these lines: 1 other definition, 1 call of something else, 1 comment line, 1 in files that are not indexed (docs/api.md), none of them `load(` or `.load`, 1 more:";
    assert_eq!(searched(&answer).1, [found, "  src/other.ts:5 | export const names = ['load', 'store'];"], "{answer}");
    assert!(answer.contains("\nimport and export statements: src/use.ts:1\n"), "{answer}");
    // Agents went on searching to be sure that this is all, so the answer says it is. Not one with a call that may be of another definition, or without the search.
    assert_eq!(answer.trim_end().lines().last(), Some(COMPLETE), "it says that nothing is left out");
    assert!(!client.find(json!({ "name": "load", "file": "src/api.ts", "limit": 20 })).1.contains(COMPLETE));
    // Nor while an edit waits to be indexed: it may have brought another call. One name or several.
    let index = Connection::open(default_db(&dir).unwrap()).unwrap();
    for name in ["load", "every, all"] {
        let request = Request { name: Some(name.into()), file: Some("src/api.ts".into()).filter(|_| name == "load"), limit: 600, search: true, snippets: true, ..Default::default() };
        let said = [Pending::default(), Pending { files: [("src/use.ts".to_string(), 1)].into(), ..Pending::default() }].map(|pending| render(&find(&index, &dir, &request, &pending, || {}).unwrap()).contains(COMPLETE));
        assert_eq!(said, [true, false], "{name}");
    }
    // Files git does not know yet are searched as well. The two definitions are in two files here.
    fs::write(dir.join("notes.txt"), "load\n").unwrap();
    let (_, both) = client.find(json!({ "name": "load" }));
    assert_eq!(searched(&both).1, [found.replace("1 other definition, 1 call of something else, ", "").replace("1 in files that are not indexed (docs/api.md)", "2 in files that are not indexed (docs/api.md, notes.txt)").as_str(), "  src/other.ts:5 | export const names = ['load', 'store'];"], "{both}");
    // Asking for many lines is asking for all callers, not for more code around each.
    let (_, wide) = client.find(json!({ "name": "load", "file": "src/api.ts", "limit": 500 }));
    assert_eq!(after(&wide, "src/api.ts:2-2 "), after(&answer, "src/api.ts:2-2 "));
    // Of a word on many lines only those that use it are listed.
    let (_, plain) = client.find(json!({ "name": "plain" }));
    assert_eq!(searched(&plain).1, ["`git grep --untracked -w plain`, already done, finds besides these lines: 46 more, 1 of them `plain(` or `.plain`:", "  src/plain.ts:47 | export const q = 'plain()';"], "{plain}");
    // A line that has nothing but the name comes with the lines around it: they say what it is for.
    let (_, bare) = client.find(json!({ "name": "bare" }));
    assert_eq!(searched(&bare).1, ["`git grep --untracked -w bare`, already done, finds besides these lines: 1 more:", "  src/bare.ts:4 | 2| export const entry = { … event: … 'bare', … of: 1, … };"], "{bare}");
    // What does not fit either way comes in pages as before, and a page says nothing of the rest.
    let (_, page) = client.find(json!({ "name": "wide" }));
    assert!(page.lines().count() <= 60 && more(&page).is_some() && searched(&page).1.is_empty(), "{page}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_text_search_shows_what_is_not_sure_to_be_something_else() {
    let dir = scratch("unsure");
    committed(
        &dir,
        &[
            ("src/a.ts", "export function build(n: number) { return n; }\nexport class Box {\n  size = 1;\n  build() { return this.size; }\n}\n"),
            // An import that leads nowhere may be of this definition.
            ("app/alias.ts", "import { build } from '@app/a';\nbuild(1);\n"),
            ("app/ok.ts", "import { build } from '../src/a';\nexport const x = build(1);\n/**\n * build it\n */\n// build\n/* build */ const w = 2;\nexport const say = 'http://host/build';\n"),
            ("app/many.ts", &format!("import {{ build }} from '../src/a';\n{}", (0..12).map(|n| format!("export const v{n} = [build];\n")).collect::<String>())),
            ("lib/size.py", "class Box:\n    def size(self):\n        return 1\n\n    def pages(self, total):\n        return total // self.size\n\n\n# size\n"),
            ("lib/limit.rs", "#[serde(with = \"limit\")]\npub struct Row(usize);\npub fn limit() -> usize { 1 }\npub fn set(out: &mut usize, of: &Other) {\n    *out = of.limit;\n}\n"),
            (".gitattributes", "src/gen.ts -diff\n"),
            ("src/gen.ts", "export const gen = 'build';\n"),
            ("app/k.kt", "fun main() { build(1) }\n"),
        ],
    );
    // A repository inside this one is indexed with it.
    committed(&dir.join("sub"), &[("lib/s.ts", "export const s = 'build';\n")]);
    let mut client = Client::handshake(&dir, &[]);
    let answer = client.find_settled(json!({ "name": "build", "file": "src/a.ts" }));
    // The method of that name is asked about as well, as it is in the same file.
    let heading = "`git grep --untracked -w build`, already done, finds besides these lines: 2 comment lines, 9 other uses (`show: \"uses\"`), 1 in files that are not indexed (app/k.kt), 1 call not linked to a definition, 5 more:";
    assert_eq!(
        searched(&answer).1,
        [
            heading,
            "  app/alias.ts:2 | build(1);",
            "  :1 | import { build } from '@app/a';",
            "  app/ok.ts:7 | /* build */ const w = 2;",
            "  :8 | export const say = 'http://host/build';",
            "  src/gen.ts:1 | export const gen = 'build';",
            "  sub/lib/s.ts:1 | export const s = 'build';",
            "  app/k.kt:1 | fun main() { build(1) }",
        ],
        "{answer}"
    );
    // `//` divides in Python, and `#` and `*` begin no comment in Rust.
    let (_, size) = client.find(json!({ "name": "size", "file": "lib/size.py", "snippets": false }));
    assert!(size.contains("1 comment line") && size.contains("lib/size.py:6"), "{size}");
    let (_, limit) = client.find(json!({ "name": "limit", "file": "lib/limit.rs" }));
    assert!(limit.contains("lib/limit.rs:1") && limit.contains("\n  :5 | ") && !limit.contains("comment"), "{limit}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn nothing_is_said_of_a_text_search_that_does_not_reach_all_files() {
    // The folder that is asked about is in a repository that ignores it, or a part of it.
    for ignored in ["copy/", "copy/gen/"] {
        let dir = scratch("ignored");
        committed(&dir, &[(".gitignore", ignored), ("copy/src/a.ts", "export function build() {}\n"), ("copy/gen/b.ts", "import { build } from '../src/a';\nbuild();\n")]);
        let answer = Client::handshake(&dir, &["--root", dir.join("copy").to_str().unwrap()]).find_settled(json!({ "name": "build" }));
        assert!(answer.contains("callers: 1 confirmed") && !answer.contains("text search"), "{ignored}: {answer}");
        let _ = fs::remove_dir_all(dir);
    }
}

#[test]
fn an_answer_that_fills_its_lines_still_has_the_text_search() {
    let dir = scratch("tight");
    let long = |name: &str, lines: usize| format!("export function {name}() {{\n{}}}\n", "  // line\n".repeat(lines - 2));
    let sizes = [44, 50, 52, 54, 56];
    let mut files: Vec<(String, String)> = sizes.iter().map(|&lines| (format!("src/f{lines}.ts"), long(&format!("f{lines}"), lines))).collect();
    files.extend(sizes.iter().map(|lines| (format!("src/u{lines}.ts"), format!("import {{ f{lines} }} from './f{lines}';\nexport const u = f{lines}();\n"))));
    for calls in (20..60).step_by(3) {
        files.push((format!("src/many{calls}.ts"), format!("export function many{calls}() {{}}\n{}", format!("many{calls}();\n").repeat(calls))));
    }
    files.extend([("src/short.ts".to_string(), long("short", 14)), ("src/u.ts".to_string(), "import { short } from './short';\nexport const u = short();\n".to_string())]);
    committed(&dir, &files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect::<Vec<_>>());
    let mut client = Client::handshake(&dir, &[]);
    client.find_settled(json!({ "name": "short" }));
    for lines in sizes {
        let (_, answer) = client.find(json!({ "name": format!("f{lines}") }));
        assert!(answer.contains("import and export statements: ") && answer.contains("finds besides these lines: nothing"), "{answer}");
    }
    // The line of the statements does not break a small limit.
    for limit in 10..40 {
        let (_, answer) = client.find(json!({ "name": "short", "limit": limit }));
        assert!(answer.lines().count() <= limit.max(20), "{limit}: {answer}");
        // Two names share the lines.
        let (_, both) = client.find(json!({ "name": "short, f44", "limit": limit }));
        assert!(both.lines().count() <= limit.max(20), "{limit}: {both}");
    }
    // However many callers there are, an answer that has them all has room for the search.
    for calls in (20..60).step_by(3) {
        let (_, answer) = client.find(json!({ "name": format!("many{calls}") }));
        assert!(more(&answer).is_none() && answer.contains("finds besides these lines: nothing"), "{answer}");
    }
    let _ = fs::remove_dir_all(dir);
}

/// Writes the files, indexes them and answers about one name.
fn asked(name: &str, files: &[(&str, &str)], arguments: Value) -> String {
    let dir = scratch(name);
    committed(&dir, files);
    let answer = Client::handshake(&dir, &[]).find_settled(arguments);
    let _ = fs::remove_dir_all(&dir);
    answer
}

#[test]
fn uses_that_are_not_calls_follow_the_callers_with_the_kind_of_each() {
    let files = [
        ("src/base.ts", "export const LIMIT = 5;\nexport let count = 0;\nexport interface Shape { area(): number }\nexport class Base {}\nexport function run() { return LIMIT; }\nexport type Alias = Shape;\n"),
        ("src/all.ts", "export { LIMIT as MOST, run } from './base';\n"),
        (
            "src/app.ts",
            "import { LIMIT, count as total, type Shape, Base, run } from './base';\nimport * as base from './base';\nimport { MOST } from './all';\n\n\
             export class Circle extends Base implements Shape { area() { return LIMIT; } }\n\
             export function use(shape: Shape, limit = LIMIT) {\n  [1].map(run);\n  run();\n  return total +\n    base.LIMIT +\n    MOST;\n}\n\
             export function own(LIMIT: number) { return LIMIT; }\nexport const other = { LIMIT: 1 };\n",
        ),
    ];
    let limit = asked("uses-const", &files, json!({ "name": "LIMIT" }));
    assert_eq!(counted(&limit), "callers: 0 confirmed, 0 unconfirmed; other uses: 5 read, 2 import, 1 export", "{limit}");
    // The parameter, the key and the names the import statements bind are no reads.
    assert_eq!(uses(&limit), ["src/app.ts:5 read Circle.area", "src/app.ts:6 read use", "src/app.ts:10 read use", "src/app.ts:11 read use", "src/base.ts:5 read run"], "{limit}");
    let shape = asked("uses-type", &files, json!({ "name": "Shape" }));
    assert_eq!(counted(&shape), "callers: 0 confirmed, 0 unconfirmed; other uses: 1 implements, 2 type, 1 import", "{shape}");
    // What implements it has a line of its own.
    assert_eq!(uses(&shape), ["src/app.ts:6 type use", "src/base.ts:6 type Alias"], "{shape}");
    let run = asked("uses-function", &files, json!({ "name": "run" }));
    assert_eq!(counted(&run), "callers: 1 confirmed, 0 unconfirmed; other uses: 1 value, 1 import, 1 export", "{run}");
    assert_eq!((lines_of(&run), uses(&run)), (vec!["src/app.ts:8".to_string()], vec!["src/app.ts:7 value use".to_string()]), "{run}");
}

#[test]
fn every_language_counts_the_uses_of_a_constant_a_type_and_a_function_passed_on() {
    let projects: [(&str, &[(&str, &str)], [(&str, &str); 3]); 5] = [
        (
            "js",
            &[
                ("base.js", "export const LIMIT = 5;\nexport class Base {}\nexport function run() {}\n"),
                ("app.js", "import { LIMIT, Base, run } from './base.js';\nexport class App extends Base {}\nexport const steps = [run, LIMIT];\n"),
            ],
            [("LIMIT", "1 read, 1 import"), ("Base", "1 extends, 1 import"), ("run", "1 value, 1 import")],
        ),
        (
            "python",
            &[
                ("pkg/__init__.py", ""),
                ("pkg/base.py", "LIMIT = 5\n\n\nclass Base:\n    pass\n\n\ndef run():\n    return LIMIT\n\n\nclass Kept[Base]:\n    pass\n"),
                (
                    "pkg/app.py",
                    "from pkg import base\nfrom pkg.base import LIMIT, Base, run as go\n\n\nclass App(Base):\n    pass\n\n\n\
                     def use(item: \"Base\", limit=LIMIT) -> Base:\n    LIMIT_OF = {1: go}\n    return base.LIMIT\n",
                ),
            ],
            [("LIMIT", "3 read, 1 import"), ("Base", "1 extends, 1 type, 1 import"), ("run", "1 value, 1 import")],
        ),
        (
            "go",
            &[
                ("go.mod", "module example.com/app\n"),
                ("base/base.go", "package base\n\nconst Limit = 5\n\ntype Base struct{}\n\nfunc Run() {}\n"),
                ("base/other.go", "package base\n\nvar most = Limit\n"),
                (
                    "app.go",
                    "package app\n\nimport \"example.com/app/base\"\n\ntype App struct {\n\tbase.Base\n}\n\n\
                     func use(base base.Base) int {\n\treturn 1\n}\n\nfunc make() (base.Base, func(), int) {\n\treturn base.Base{}, base.Run, base.Limit\n}\n",
                ),
            ],
            [("Limit", "2 read"), ("Base", "1 extends, 1 new, 2 type"), ("Run", "1 value")],
        ),
        (
            "java",
            &[
                ("src/base/Base.java", "package base;\n\npublic class Base {\n    public static final int LIMIT = 5;\n}\n"),
                ("src/base/Shape.java", "package base;\n\npublic interface Shape {\n    Base base();\n}\n"),
                (
                    "src/app/App.java",
                    "package app;\n\nimport base.Base;\nimport base.Shape;\n\npublic class App extends Base implements Shape {\n    \
                     public Base base() {\n        return null;\n    }\n\n    int limit() {\n        return Base.LIMIT;\n    }\n}\n",
                ),
            ],
            [("Base", "1 extends, 2 type, 1 value, 1 import"), ("Shape", "1 implements, 1 import"), ("App", "0")],
        ),
        (
            "rust",
            &[
                ("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\n"),
                ("src/lib.rs", "pub mod base;\npub mod app;\n"),
                ("src/base.rs", "pub const LIMIT: u32 = 5;\npub trait Shape {}\npub enum Side {\n    Left,\n    Right,\n}\npub fn run() {}\n"),
                (
                    "src/app.rs",
                    "use crate::base::{self, LIMIT, Shape, Side};\npub struct App {\n    pub side: Side,\n}\nimpl Shape for App {}\n\
                     pub fn use_all(shape: &dyn Shape) -> App {\n    let _ = Some(1).map(|_| base::run).map(|_| LIMIT + base::LIMIT);\n    App { side: Side::Left }\n}\n",
                ),
            ],
            [("LIMIT", "1 read, 1 import"), ("Shape", "1 implements, 1 type, 1 import"), ("run", "1 value")],
        ),
    ];
    for (language, files, expected) in projects {
        for (name, counts) in expected {
            let answer = asked(&format!("uses-{language}-{name}"), files, json!({ "name": name }));
            assert_eq!(counted(&answer), format!("callers: 0 confirmed, 0 unconfirmed; other uses: {counts}"), "{language}: {answer}");
        }
    }
}

/// Such a name means what that function imports, whatever the file imports under the same name.
#[test]
fn names_a_python_function_imports_for_itself_are_uses() {
    let files: &[(&str, &str)] = &[
        ("pkg/__init__.py", ""),
        ("pkg/base.py", "LIMIT = 5\n\n\nclass Base:\n    pass\n\n\ndef run():\n    pass\n"),
        ("pkg/other.py", "LIMIT = 6\n"),
        (
            "pkg/app.py",
            "from .other import LIMIT\nfrom .base import Base as Kept\n\n\ndef one():\n    from .base import LIMIT, Base as B\n    from . import base\n    print(LIMIT)\n    \
             return [\n        B,\n        base.run,\n    ]\n\n\ndef two():\n    import pkg.base as whole\n    import pkg.base\n    print(LIMIT)\n    return [\n        \
             whole.LIMIT,\n        pkg.base.run,\n    ]\n\n\ndef three():\n    try:\n        from .base import run\n    except ImportError:\n        run = None\n    return run\n",
        ),
        ("pkg/view.py", "def make(wrap):\n    def view():\n        pass\n\n    view.kind = 1\n    view = wrap(view)\n    return view\n"),
    ];
    for (name, file, counts) in [("LIMIT", "pkg/base.py", "2 read, 1 import"), ("LIMIT", "pkg/other.py", "1 read, 1 import"), ("Base", "pkg/base.py", "1 value, 2 import"), ("run", "pkg/base.py", "3 value, 1 import")] {
        let answer = asked(&format!("own-import-{name}-{}", file.len()), files, json!({ "name": name, "file": file }));
        assert_eq!(counted(&answer), format!("callers: 0 confirmed, 0 unconfirmed; other uses: {counts}"), "{answer}");
    }
    let answer = asked("own-import-view", files, json!({ "name": "view", "file": "pkg/view.py", "show": "uses" }));
    assert_eq!(uses(&answer), ["pkg/view.py:5 value make", "pkg/view.py:6 value,write make", "pkg/view.py:7 value make"], "{answer}");
}

/// The lines that say what a definition extends, implements and overrides, and what does so to it.
/// What an answer says of ancestors and overrides, one line each: those with a line of their own joined by `; `, without their code.
fn kin(answer: &str) -> Vec<String> {
    let words = ["extends", "implements", "overrides", "extended by", "implemented by", "overridden by"];
    // What stands in brackets after the count says how many of them are called by themselves.
    let without = |line: &str| {
        let line = line.split(" | ").next().unwrap();
        [" (calls in this answer too)", " (all there are, ", " (the only one, "].iter().find_map(|told| line.split_once(told)).map_or(line.to_string(), |(head, rest)| format!("{head}{}", &rest[rest.find(':').unwrap_or(0)..]))
    };
    let mut lines = answer.lines().peekable();
    let mut found = Vec::new();
    while let Some(line) = lines.next() {
        if words.iter().any(|word| line.strip_prefix(word).is_some_and(|rest| rest.starts_with([':', ' ']))) {
            let items: Vec<String> = std::iter::from_fn(|| lines.next_if(|next| line.ends_with(':') && next.starts_with("  "))).map(|item| without(item.trim_start())).collect();
            found.push([without(line), items.join("; ")].join(if items.is_empty() { "" } else { " " }));
        }
    }
    found
}

/// A name, what its answer says of ancestors and overrides, and what the line of counts says after the callers.
type Kin<'a> = (&'a str, &'a [&'a str], &'a str);

fn related(name: &str, files: &[(&str, &str)], expected: &[Kin]) {
    let dir = scratch(name);
    committed(&dir, files);
    let mut client = Client::handshake(&dir, &[]);
    for (name, lines, counts) in expected {
        let answer = client.find_settled(json!({ "name": name }));
        assert_eq!(kin(&answer), *lines, "{answer}");
        let counted = counted(&answer);
        let counted = counted.split_once("; other uses").map_or(counted, |(before, _)| before);
        assert_eq!(counted, format!("callers: {counts}"), "{answer}");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_type_says_who_implements_it_and_a_method_whose_calls_may_run_it() {
    related(
        "kin-ts",
        &[
            (
                "shape.ts",
                "export interface Shape { area(): number; name(): string }\nexport interface Solid extends Shape { volume(): number }\nexport class Base { name() { return ''; } static make() {} }\n",
            ),
            (
                "circle.ts",
                "import { Base, Shape, Solid } from './shape';\nimport * as all from './shape';\nexport class Circle extends all.Base implements Shape {\n  area() { return 1; }\n  name() { return ''; }\n  static make() {}\n}\n\
                 export class Ball implements Solid { area() { return 2; } name() { return ''; } volume() { return 3; } }\nexport class Ring extends Base { name() { return super.name(); } }\n\
                 export function half() { return class extends Circle { area() { return 4; } }; }\n",
            ),
            ("use.ts", "import { Shape } from './shape';\nimport { Ball } from './circle';\nexport function sum(shape: Shape) { return shape.area(); }\nexport function own(ball: Ball) { return ball.area(); }\n"),
        ],
        &[
            ("Shape", &["extended by: here Solid:2", "implemented by: circle.ts Circle:3"], "0 confirmed, 0 unconfirmed"),
            ("Circle", &["extends: shape.ts Base:3", "implements: shape.ts Shape:1", "extended by: here class extends Circle:10"], "0 confirmed, 0 unconfirmed"),
            ("Shape.area", &["implemented by 3: circle.ts:4 Circle.area; :10 half.area; :8 Ball.area"], "1 confirmed, 0 unconfirmed; 1 of what implements it"),
            ("Circle.area", &["implements: shape.ts Shape.area:1", "overridden by: circle.ts:10 half.area"], "0 confirmed, 0 unconfirmed; 1 through Shape.area; 0 of what overrides it"),
            ("half.area", &["overrides: here Circle.area:4", "implements: shape.ts Shape.area:1"], "0 confirmed, 0 unconfirmed; 1 through Shape.area"),
            ("Ball.area", &["implements: shape.ts Shape.area:1"], "1 confirmed, 0 unconfirmed; 1 through Shape.area"),
            // `super.name()` in Ring runs the method of Base and no other.
            ("Circle.name", &["overrides: shape.ts Base.name:3", "implements: shape.ts Shape.name:1"], "0 confirmed, 0 unconfirmed"),
            ("Circle.make", &[], "0 confirmed, 0 unconfirmed"),
        ],
    );
    related(
        "kin-python",
        &[
            ("shape.py", "class Shape:\n    def area(self):\n        return 0\n\n    def name(self):\n        return ''\n\n\nclass Form:\n    class Meta:\n        pass\n"),
            (
                "circle.py",
                "import shape\nfrom shape import Form, Shape\n\n\nclass Circle(Shape):\n    def __init__(self):\n        pass\n\n    def area(self):\n        return 1\n\n    def name(self):\n        return ''\n\n\n\
                 class Ring(shape.Shape):\n    def __init__(self):\n        pass\n\n    def name(self):\n        return super().name() + Shape.name(self)\n\n\nclass Own(Form):\n    class Meta(Form.Meta):\n        pass\n\n    class Last(Meta):\n        pass\n",
            ),
            (
                "use.py",
                "from circle import Circle, Ring\nfrom shape import Shape\n\n\ndef total(one: Shape):\n    return one.area()\n\n\ndef ring(one: Ring):\n    return one.area() + Ring().area()\n",
            ),
        ],
        &[
            ("Shape", &["extended by 2: circle.py Circle:5, Ring:16"], "0 confirmed, 0 unconfirmed"),
            // A Ring is no Circle.
            ("Circle.area", &["overrides: shape.py Shape.area:2"], "0 confirmed, 0 unconfirmed; 1 through Shape.area"),
            ("Circle.name", &["overrides: shape.py Shape.name:5"], "0 confirmed, 0 unconfirmed"),
            ("Circle.__init__", &[], "0 confirmed, 0 unconfirmed"),
            ("Form.Meta", &["extended by: circle.py Own.Meta:25"], "0 confirmed, 0 unconfirmed"),
            ("Own.Meta", &["extends: shape.py Form.Meta:10", "extended by: here Own.Last:28"], "0 confirmed, 0 unconfirmed"),
        ],
    );
    related(
        "kin-java",
        &[
            ("p/Shape.java", "package p;\npublic interface Shape<T> {\n    int area(T of);\n    interface Part {}\n}\n"),
            ("p/Base.java", "package p;\npublic abstract class Base<A> implements Shape<A> {\n    void own() {}\n    public int area(A of) { return 0; }\n}\n"),
            (
                "q/Circle.java",
                "package q;\nimport p.*;\npublic class Circle extends Base<String> {\n    void own() {}\n    @Override public int area(String of) { return super.area(of); }\n    public int area(Integer of) { return 1; }\n    static class Arc implements Part {}\n    \
                 Shape<String> other = new Shape<>() { public int area(String of) { return 2; } };\n}\n",
            ),
            ("q/Wrong.java", "package q;\nclass Wrong extends p.Base<String> {\n    public int area(Integer of) { return 1; }\n    public int area(int of) { return 1; }\n}\n"),
            ("q/Use.java", "package q;\nimport p.Shape;\nclass Use {\n    int all(Shape<String> one) { return one.area(\"\"); }\n    int own(Circle one) { return one.area(\"\"); }\n}\n"),
        ],
        &[
            ("Shape", &["implemented by 2: p/Base.java Base:2; q/Circle.java new Shape:8"], "1 confirmed, 0 unconfirmed"),
            ("Shape.area", &["implemented by 3: p/Base.java:4 Base.area; q/Circle.java:8 Circle.area; :5 Circle.area"], "1 confirmed, 0 unconfirmed; 2 of what implements it"),
            ("Circle.area", &["overrides: p/Base.java Base.area:4", "implements: p/Shape.java Shape.area:3"], "1 confirmed, 0 unconfirmed; 1 through Shape.area"),
            // Another package does not see a method without an access word, and T is a String here.
            ("Circle.own", &[], "0 confirmed, 0 unconfirmed"),
            ("Wrong.area", &[], "0 confirmed, 0 unconfirmed"),
            // A member type that Circle has from Shape.
            ("Shape.Part", &["implemented by: q/Circle.java Circle.Arc:7"], "0 confirmed, 0 unconfirmed"),
            ("Circle.Arc", &["implements: p/Shape.java Shape.Part:4"], "0 confirmed, 0 unconfirmed"),
        ],
    );
    related(
        "kin-rust",
        &[
            ("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (
                "src/lib.rs",
                "mod circle;\npub trait Shape { fn area(&self) -> u8; fn make() -> u8; }\npub trait Round: Shape {}\nimpl<T: Shape> Shape for Vec<T> {\n    fn area(&self) -> u8 { 3 }\n    fn make() -> u8 { 3 }\n}\n\
                 impl<'a, T: Shape> Shape for &'a T {\n    fn area(&self) -> u8 { 4 }\n    fn make() -> u8 { 4 }\n}\n",
            ),
            (
                "src/circle.rs",
                "use crate::Shape;\npub struct Circle;\nimpl Shape for Circle {\n    fn area(&self) -> u8 { 1 }\n    fn make() -> u8 { 1 }\n}\npub fn all(shape: &dyn Shape) -> u8 { shape.area() }\npub fn one(circle: &Circle) -> u8 { Shape::area(circle) }\n",
            ),
        ],
        &[
            ("Shape", &["extended by: here Round:3", "implemented by 3: src/circle.rs Circle:3; here Vec:4, for &'a T:8"], "0 confirmed, 0 unconfirmed"),
            // `Shape::area(circle)` runs that of Circle, no other.
            ("Circle.area", &["implements: src/lib.rs Shape.area:2"], "0 confirmed, 0 unconfirmed; 2 through Shape.area"),
            ("Vec.area", &["implements: here Shape.area:2"], "0 confirmed, 0 unconfirmed; 1 through Shape.area"),
            ("Shape.make", &["implemented by 3: src/circle.rs:5 Circle.make; src/lib.rs:6 Vec.make; :10 T.make"], "0 confirmed, 0 unconfirmed; 0 of what implements it"),
        ],
    );
}

/// Overloads of one method are named once, the methods of two types or two `impl`s each, though file and name are the same.
#[test]
fn what_overrides_a_method_is_named_once_for_each_type() {
    related(
        "kin-same-name",
        &[(
            "run.py",
            "class Run:\n    def go(self): ...\n\ndef one():\n    class Own(Run):\n        def go(self): ...\n\ndef two():\n    class Own(Run):\n        def go(self): ...\n",
        )],
        &[("Run.go", &["overridden by 2: run.py:6 Own.go; :10 Own.go"], "0 confirmed, 0 unconfirmed; 0 of what overrides it")],
    );
    related(
        "kin-same-type",
        &[
            ("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            ("src/lib.rs", "pub trait Go { fn go(&self); }\npub struct Of<T>(T);\nimpl Go for Of<u8> { fn go(&self) {} }\nimpl Go for Of<i8> { fn go(&self) {} }\n"),
        ],
        &[("Go.go", &["implemented by 2: src/lib.rs:3 Of.go; :4 Of.go"], "0 confirmed, 0 unconfirmed; 0 of what implements it")],
    );
}

/// More types than an answer walks through, but few methods of that name.
#[test]
fn what_overrides_a_method_of_a_class_with_hundreds_of_heirs_is_counted_to_the_end() {
    let heirs: String = (0..400).map(|at| format!("class Heir{at}(Run): ...\n")).collect();
    let run = format!("class Run:\n    def go(self): ...\n    def stay(self): ...\n{heirs}class Last(Heir399):\n    def go(self): ...\nclass Other:\n    def go(self): ...\nLast().go()\n");
    related("kin-many-heirs", &[("run.py", &run)], &[("Run.go", &["overridden by: run.py:405 Last.go"], "0 confirmed, 0 unconfirmed; 1 of what overrides it"), ("Run.stay", &[], "0 confirmed, 0 unconfirmed")]);
}

/// pydantic's class has no `go`, so the next ancestor's is meant. What an attribute holds may be a class below the one it was given.
#[test]
fn a_python_call_finds_the_ancestor_behind_a_known_library_class_and_may_run_what_overrides_it() {
    related(
        "kin-python-calls",
        &[
            (
                "app/base.py",
                "from pydantic import BaseModel\n\nclass Run:\n    def go(self): ...\n    def __or__(self, other: \"Run\") -> \"Run\": ...\n    @classmethod\n    def build(cls): ...\n\nclass Model(BaseModel, Run): ...\n\n\
                 class Own(Model):\n    def go(self): ...\n    @classmethod\n    def build(cls): ...\n",
            ),
            (
                "app/use.py",
                "from app.base import Model\n\ndef use(one: Model):\n    one.go()\n    (one | one).go()\n    one.model_dump()\n    Model.build()\n\nclass Kept:\n    made = Model\n    def make(self):\n        self.made.build()\n",
            ),
        ],
        &[
            ("Run.go", &["overridden by: app/base.py:12 Own.go"], "2 confirmed, 0 unconfirmed; 0 of what overrides it"),
            ("Own.go", &["overrides: here Run.go:4"], "0 confirmed, 0 unconfirmed; 2 through Run.go"),
            // `Model.build()` names the class.
            ("Own.build", &["overrides: here Run.build:6"], "0 confirmed, 0 unconfirmed; 1 through Run.build"),
        ],
    );
}

/// A call may run a method that overrides the one it names only if it names that overload, is no `super.f()`, and an object can be of both types.
#[test]
fn a_java_call_may_run_an_override_of_the_overload_it_names_on_a_type_both_share() {
    related(
        "kin-java-calls",
        &[
            ("p/Buf.java", "package p;\npublic class Buf {\n    public Buf put(int one) { return this; }\n    public Buf put(String one) { return this; }\n}\n"),
            ("p/Safe.java", "package p;\npublic class Safe extends Buf {\n    @Override public Buf put(String one) { return this; }\n}\n"),
            (
                "p/Use.java",
                "package p;\nclass Use {\n    void ints(Buf to) { to.put(1); }\n    void texts(Buf to) { to.put(\"\"); }\n    Buf own = new Buf() {\n        @Override public Buf put(String one) { return super.put(one); }\n    };\n}\n",
            ),
            ("p/Named.java", "package p;\npublic interface Named { int id(); }\n"),
            ("p/Row.java", "package p;\npublic interface Row extends Named {}\n"),
            ("p/Other.java", "package p;\npublic interface Other extends Named {}\n"),
            ("p/Base.java", "package p;\npublic class Base implements Named {\n    public int id() { return 1; }\n}\n"),
            ("p/Both.java", "package p;\npublic class Both extends Base implements Row {}\n"),
            ("p/Ask.java", "package p;\nclass Ask {\n    int row(Row of) { return of.id(); }\n    int other(Other of) { return of.id(); }\n}\n"),
        ],
        &[
            ("Safe.put", &["overrides: p/Buf.java Buf.put:4"], "0 confirmed, 0 unconfirmed; 1 through Buf.put"),
            // `Both` is a Row and has Base's method; nothing is Base and Other.
            ("Base.id", &["implements: p/Named.java Named.id:2"], "0 confirmed, 0 unconfirmed; 1 through Named.id"),
        ],
    );
}

#[test]
fn a_go_type_implements_what_its_method_set_has_all_methods_of() {
    related(
        "kin-go",
        &[
            ("go.mod", "module example.com/app\n\ngo 1.22\n"),
            (
                "api/api.go",
                "package api\n\nimport \"io\"\n\ntype Request struct{}\ntype Req = Request\n\ntype Store interface {\n\tPut(r *Request) error\n\tClose() error\n}\n\ntype Full interface {\n\tStore\n\tio.Reader\n}\n\n\
                 type Unknown interface {\n\tClose() error\n\tother.Thing\n}\n\ntype Hidden interface{ close() error }\n",
            ),
            (
                "srv/srv.go",
                "package srv\n\nimport pb \"example.com/app/api\"\n\ntype base struct{}\n\nfunc (b *base) Close() (err error) { return nil }\n\ntype Server struct {\n\t*base\n\tname string\n}\n\n\
                 func (s *Server) Put(r *pb.Req) error { return nil }\n\ntype Wrong struct{ base }\n\nfunc (Wrong) Put(r pb.Request) error { return nil }\nfunc (Wrong) close() error { return nil }\n\n\
                 func use(s pb.Store) { s.Put(nil) }\n",
            ),
            ("srv/more.go", "package srv\n\nfunc (s *Server) Read(b []byte) (n int, err error) { return 0, nil }\nfunc (s *Server) String() string { return s.name }\n"),
        ],
        &[
            // Close comes from the type it embeds, Req is another name for Request.
            ("Store", &["extended by: here Full:13", "implemented by: srv/srv.go Server:9"], "0 confirmed, 0 unconfirmed"),
            // Read is in another file of the package, io.Reader in the list of the standard library.
            ("Full", &["extends: here Store:8; not in the index: io.Reader", "implemented by: srv/srv.go Server:9"], "0 confirmed, 0 unconfirmed"),
            // The interface with the most methods says the most.
            ("Server", &["extends: here base:5", "implements: api/api.go Full:13, Store:8; not in the index: fmt.Stringer, io.Closer, io.ReadCloser, io.Reader"], "0 confirmed, 0 unconfirmed"),
            ("Server.Put", &["implements: api/api.go Store.Put:9"], "0 confirmed, 0 unconfirmed; 1 through Store.Put"),
            ("Server.String", &["implements: not in the index: fmt.Stringer"], "0 confirmed, 0 unconfirmed; may be called through fmt.Stringer, not in the index"),
            // It takes a Request where a *Request is asked for.
            ("Wrong.Put", &[], "0 confirmed, 0 unconfirmed"),
            // A lower-case method belongs to its package.
            ("Hidden", &[], "0 confirmed, 0 unconfirmed"),
            ("Unknown", &["extends: not in the index: other.Thing", "implemented by: not known without the methods of other.Thing"], "0 confirmed, 0 unconfirmed"),
        ],
    );
}

/// Whoever changes what a method takes changes those that override it and the calls of these, which name the type that overrides it.
#[test]
fn an_answer_about_a_method_has_the_calls_of_what_overrides_it() {
    let dir = scratch("kin-beneath");
    let calls = |count: usize| (0..count).map(|n| format!("export function f{n}(disk: Disk) {{ return disk.load('{n}'); }}\n")).collect::<String>();
    committed(
        &dir,
        &[
            ("src/store.ts", "export interface Store { load(id: string): string }\nexport class Disk implements Store { load(id: string) { return id; } }\nexport class Ram implements Store { load(id: string) { return id; } }\n"),
            ("src/any.ts", "import { Store } from './store';\nexport function any(store: Store) { return store.load('a'); }\n"),
            ("src/ram.ts", "import { Ram } from './store';\nexport function ram(ram: Ram) { return ram.load('b'); }\n"),
            ("src/disk.ts", &format!("import {{ Disk }} from './store';\n{}", calls(2))),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let answer = client.find_settled(json!({ "name": "Store.load" }));
    assert_eq!(counted(&answer), "callers: 1 confirmed, 0 unconfirmed; 3 of what implements it", "{answer}");
    let all = "calls of Disk.load here:2, which implements this one:
  src/disk.ts:2 f0 | export function f0(disk: Disk) { return disk.load('0'); }
  :3 f1 | export function f1(disk: Disk) { return disk.load('1'); }
calls of Ram.load here:3, which implements this one:
  src/ram.ts:2 ram | export function ram(ram: Ram) { return ram.load('b'); }
";
    assert!(answer.contains(all), "{answer}");
    // The answer grows to hold them all, as it does for the callers, unless a limit was asked for.
    let settled = |client: &mut Client, count: usize, ask: Value| {
        fs::write(dir.join("src/disk.ts"), format!("import {{ Disk }} from './store';\n{}", calls(count))).unwrap();
        let began = Instant::now();
        loop {
            let answer = client.find_settled(ask.clone());
            if answer.contains(&format!("; {}{} of what implements it", (count + 1).min(300), if count < 300 { "" } else { "+" })) {
                return answer;
            }
            assert!(began.elapsed() < Duration::from_secs(5), "{answer}");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let answer = settled(&mut client, 100, json!({ "name": "Store.load" }));
    assert!(answer.contains("\n  :101 f99 | ") && answer.contains("  src/ram.ts:2 ram | ") && !answer.contains("more calls of what"), "{answer}");
    let answer = client.find(json!({ "name": "Store.load", "limit": 40 })).1;
    assert!(answer.lines().count() <= 40 + 1 && answer.contains(" more calls of what implements this one (`show: \"type_hierarchy\"` names it all): "), "{answer}");
    let answer = settled(&mut client, 400, json!({ "name": "Store.load" }));
    assert!(answer.contains("+ more calls of what implements this one ") && answer.contains("\n  2 any | "), "{answer}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_file_with_a_line_picks_one_of_several_definitions_there() {
    let dir = scratch("overload-line");
    let calls = |of: &str| (0..150).map(|n| format!("    void {of}{n}(Store s) {{ s.put({of}); }}\n")).collect::<String>();
    committed(
        &dir,
        &[
            ("p/Store.java", "package p;\npublic interface Store {\n    void put(int a);\n    void put(String a);\n}\n"),
            ("p/Mem.java", "package p;\nclass Mem implements Store {\n    public void put(int a) {}\n    public void put(String a) { put(1); this.put(\"\"); }\n}\n"),
            ("p/Use.java", &format!("package p;\nclass Use {{\n    int i;\n    String t;\n{}{}}}\n", calls("i"), calls("t"))),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let both = client.find_settled(json!({ "name": "put", "file": "p/Store.java" }));
    assert!(both.contains("\ncallers: 300 confirmed, 0 unconfirmed; 1 of what implements it; of one definition alone: `file` with its line, `p/Store.java:3`\n"), "{both}");
    let (_, one) = client.find(json!({ "name": "put", "file": "p/Store.java:4" }));
    assert!(body(&one)[0] == "p/Store.java:4-4 method Store.put" && one.contains("callers: 150 confirmed, 0 unconfirmed; 1 of what implements it") && one.contains("\nimplemented by (the only one, every call of its own is below): p/Mem.java:4 Mem.put | ") && more(&one).is_none(), "{one}");
    // A line of nothing says nothing.
    let (_, none) = client.find(json!({ "name": "put", "file": "p/Store.java:9" }));
    assert!(none.contains("callers: 300 confirmed"), "{none}");
    let _ = fs::remove_dir_all(dir);
}

/// Agents ask for a method by its name alone. If all of that name belong together, choosing one of the files would be a question for nothing.
#[test]
fn a_name_whose_definitions_all_override_those_of_one_file_is_answered_at_once() {
    let dir = scratch("kin-bare");
    let long: String = (0..220).map(|n| format!("        self.n = {n}\n")).collect();
    let heir = |n: usize| (format!("app/h{n}.py"), format!("from app.base import Run\n\nclass H{n}(Run):\n    @wrapped\n    def go(\n        self, one):\n        return super().go(one)\n\ndef use{n}(h: H{n}):\n    return h.go(\n        {n})\n"));
    let heirs: Vec<(String, String)> = (0..5).map(heir).collect();
    let mut files = vec![("app/base.py", format!("class Run:\n    def go(self, one):\n{long}\ndef go(): ...\n"))];
    files.extend(heirs.iter().map(|(path, text)| (path.as_str(), text.clone())));
    committed(&dir, &files.iter().map(|(path, text)| (*path, text.as_str())).collect::<Vec<_>>());
    let mut client = Client::handshake(&dir, &[]);
    let answer = client.find_settled(json!({ "name": "go" }));
    let all = body(&answer);
    assert_eq!(all[..2], ["app/base.py:2-222 method Run.go", "app/base.py:224-224 function go"], "{answer}");
    // The long source gives way to what has to change along with it.
    assert!(answer.contains("\n31|         self.n = 28…[+191 lines]\n224| def go(): ...\n"), "{answer}");
    assert!(answer.contains("Run.go overridden by 5 (all there are, every call of their own is below):\n  app/h0.py:5 H0.go | def go( … 6| self, one):\n  app/h1.py:5 H1.go | "), "{answer}");
    assert!(answer.contains("callers: 5 confirmed, 0 unconfirmed; 5 of what overrides it"), "{answer}");
    assert!(answer.contains("\n  7 H4.go | return super().go(one)\n") && answer.contains("\n  app/h4.py:10 use4 | return h.go( … 11| 4)\n"), "{answer}");
    assert!(answer.contains("finds besides these lines: nothing"), "{answer}");
    // With a class of its own in another file there is a choice to make.
    fs::write(dir.join("app/other.py"), "class Other:\n    def go(self): ...\n").unwrap();
    let began = Instant::now();
    while !client.find_settled(json!({ "name": "go" })).contains("\"go\" is defined in 7 files; pass `file` to choose one") {
        assert!(began.elapsed() < WAIT, "the new file is read");
        std::thread::sleep(Duration::from_millis(20));
    }
    let (_, list) = client.find(json!({ "name": "go" }));
    assert!(list.contains("choose one, and its answer has what overrides it too\n") && list.contains("\napp/h0.py:4-7 method in H0, overrides the one in Run\n") && list.contains("\napp/other.py:2-2 method in Other\n"), "{list}");
    let _ = fs::remove_dir_all(dir);
}

/// Code that holds an interface runs what implements it, so following a change goes through the interface. A call that says which method it runs does not count.
#[test]
fn calls_through_an_interface_are_listed_and_followed_unless_they_name_another_type() {
    let dir = scratch("kin-walk");
    committed(
        &dir,
        &[
            (
                "src/store.ts",
                "export interface Store { load(id: string): string }\nexport class Disk implements Store { load(id: string) { return id; } }\nexport class Memory implements Store { load(id: string) { return id; } }\n\
                 export class Cached extends Memory { load(id: string) { return super.load(id); } }\n",
            ),
            (
                "src/service.ts",
                "import { Memory, Store } from './store';\nexport function read(store: Store) { return store.load('a'); }\nexport function own(memory: Memory) { return memory.load('b'); }\nexport function made() { return new Memory().load('c'); }\n",
            ),
            ("src/app.ts", "import { read } from './service';\nimport { Disk } from './store';\nexport function main() { read(new Disk()); }\n"),
            ("src/app.test.ts", "import { main } from './app';\nit('one', () => { main(); });\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let cached = client.find_settled(json!({ "name": "Cached.load" }));
    let want = [
        "src/store.ts:4-4 method Cached.load",
        "4| export class Cached extends Memory { load(id: string) { return super.load(id); } }",
        "overrides: here Memory.load:3",
        "implements: here Store.load:1",
        "calls: here Memory.load:3",
        "tests: src/app.test.ts (3 calls away, may run it)",
        "callers: 0 confirmed, 0 unconfirmed; 2 through Memory.load and Store.load; other uses: 0",
        "calls of Memory.load here:3, which may run this one:",
        "  src/service.ts:3 own | export function own(memory: Memory) { return memory.load('b'); }",
        "calls of Store.load here:1, which may run this one:",
        "  src/service.ts:2 read | export function read(store: Store) { return store.load('a'); }",
    ];
    assert_eq!(body(&cached), want);
    // A Memory is no Disk.
    let (_, impact) = client.find(json!({ "name": "Disk.load", "show": "indirect_callers" }));
    let want = [
        "src/store.ts:2-2 method Disk.load",
        "impact: 1 direct and 1 indirect callers in 2 files, and 1 test file; 2 of them only through an interface or base class: may run it",
        "directly, may run it",
        "  src/service.ts read:2 > Store.load",
        "2 calls away, may run it",
        "  src/app.ts main:3 > read",
    ];
    assert_eq!(body(&impact), want);
    let (_, tests) = client.find(json!({ "name": "Disk.load", "show": "tests" }));
    assert_eq!(body(&tests)[1..], ["tests: reached by calls from 1 file; 1 of them only through an interface or base class: may run it", "3 calls away, may run it", "  src/app.test.ts 2 > main"]);
    // `super.load()` runs the method of Memory.
    let (_, impact) = client.find(json!({ "name": "Memory.load", "show": "indirect_callers" }));
    let want = ["directly", "  src/service.ts own:3, made:4", "  src/store.ts Cached.load:4", "directly, may run it", "  src/service.ts read:2 > Store.load", "2 calls away, may run it", "  src/app.ts main:3 > read"];
    assert_eq!(body(&impact)[2..], want, "{impact}");
    // Both ways are asked in one: which of the two `load` runs is not known.
    let (_, way) = client.find(json!({ "name": "main -> Disk.load" }));
    assert!(way.contains("path: main may reach Disk.load in 2 calls"), "{way}");
    // A changed method nobody names is still run.
    let store = fs::read_to_string(dir.join("src/store.ts")).unwrap();
    fs::write(dir.join("src/store.ts"), store.replace("implements Store { load(id: string) { return id; } }\nexport class Memory", "implements Store { load(id: string) { return id + id; } }\nexport class Memory")).unwrap();
    let began = Instant::now();
    let changed = loop {
        let changed = client.find_settled(json!({ "diff": "HEAD" }));
        if changed.contains("1 changed") || began.elapsed() > WAIT {
            break changed;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(changed.contains("  2-2 method Disk.load: no direct caller found, 1 file importing Disk: src/app.ts; 1 through Store.load: src/service.ts read:2\n"), "{changed}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn everything_below_and_above_a_type_is_listed_on_request_page_by_page() {
    let dir = scratch("kin-all");
    let below: String = (0..30).map(|n| format!("export class C{n} extends {} {{ run() {{}} }}\n", if n == 0 { "Base".to_string() } else { format!("C{}", (n - 1) / 2) })).collect();
    committed(&dir, &[("src/base.ts", "import { Far } from 'far';\nexport interface Top { run(): void }\nexport class Base extends Far implements Top { run() {} }\n"), ("src/app.ts", &format!("import {{ Base }} from './base';\n{below}"))]);
    let mut client = Client::handshake(&dir, &[]);
    let answer = client.find_settled(json!({ "name": "Base" }));
    assert_eq!(kin(&answer), ["extends: not in the index: Far", "implements: here Top:2", "extended by: src/app.ts C0:2"], "{answer}");
    let answer = client.find(json!({ "name": "Base.run" })).1;
    let [_, line] = &kin(&answer)[..] else { panic!("{answer}") };
    assert!(line.starts_with("overridden by 30: src/app.ts:2 C0.run; :3 C1.run; ") && line.ends_with("; :31 C29.run") && answer.contains("\n  :4 C2.run | export class C2 extends C0 { run() {} }\n"), "whoever changes it needs them all: {answer}");

    // Nobody asks for the ones of a method and not for its calls next, so `hierarchy` of it gives the same. With few lines, or for overloads, it is the bare list.
    assert!(answer.contains("\noverridden by 30 (all there are, without calls of their own):\n"), "{answer}");
    assert_eq!(body(&client.find(json!({ "name": "Base.run", "show": "type_hierarchy" })).1), body(&answer));
    // The names of 0.3 are still taken.
    for (before, now) in [("hierarchy", "type_hierarchy"), ("impact", "indirect_callers")] {
        let [before, now] = [before, now].map(|show| client.find(json!({ "name": "Base", "show": show })).1);
        assert_eq!(before, now);
    }
    let few = client.find(json!({ "name": "Base.run", "show": "type_hierarchy", "limit": 20 })).1;
    assert!(few.contains("\nhierarchy: implements 1, overridden by 30\n"), "{few}");

    let whole = client.find(json!({ "name": "Base", "show": "type_hierarchy", "limit": 100 })).1;
    assert_eq!(body(&whole)[1..8], [
        "hierarchy: extends 1, implements 1, extended by 30",
        "extends",
        "  Far (not in the index)",
        "implements",
        "  src/base.ts:2-2 Top | export interface Top { run(): void }",
        "extended by",
        "  src/app.ts:2-2 C0 | export class C0 extends Base { run() {} }",
    ], "{whole}");
    assert!(whole.contains("\n  :4-4 C2 via C0 | export class C2 extends C0 { run() {} }\n"), "{whole}");
    // A page names the file again.
    let items = |answer: &str| body(answer).into_iter().filter(|line| line.starts_with("  ")).map(|line| line.trim_start().trim_start_matches("src/app.ts").to_string()).collect::<Vec<_>>();
    let (mut seen, mut answer) = (Vec::new(), client.find(json!({ "name": "Base", "show": "type_hierarchy", "limit": 20 })).1);
    loop {
        assert!(answer.lines().count() <= 20 + 1, "{answer}");
        seen.extend(items(&answer));
        let Some((_, cursor)) = more(&answer) else { break };
        answer = client.find(json!({ "name": "Base", "show": "type_hierarchy", "limit": 20, "cursor": cursor })).1;
    }
    assert_eq!((seen.len(), &seen), (32, &items(&whole)));

    // An answer about the type itself does not load every heir a popular one has, and says so.
    let wide: String = (0..310).map(|n| format!("export class W{n:03} implements Wide {{ go() {{}} }}\n")).collect();
    fs::write(dir.join("src/wide.ts"), format!("export interface Wide {{ go(): void }}\n{wide}")).unwrap();
    let began = Instant::now();
    let answer = loop {
        let answer = client.find_settled(json!({ "name": "Wide" }));
        if answer.contains("interface Wide") {
            break answer;
        }
        assert!(began.elapsed() < Duration::from_secs(5), "{answer}");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(kin(&answer)[0].starts_with("implemented by 300+: here W000:2, W001:3, "), "{answer}");
    let answer = client.find(json!({ "name": "Wide.go" })).1;
    assert!(kin(&answer)[0].starts_with("implemented by 300+: here W000.go:2, ") && kin(&answer)[0].ends_with(" more (`show: \"type_hierarchy\"`)"), "{answer}");
    let (_, whole) = client.find(json!({ "name": "Wide", "show": "type_hierarchy" }));
    assert_eq!(body(&whole)[1], "hierarchy: implemented by 310", "{whole}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_page_with_other_uses_also_goes_on_to_the_next_unconfirmed_call() {
    let app = "import { run } from './base';\nexport const a = [run];\nexport const b = [run];\nexport const c = [run];\nexport function go(x: any) {\n  x.run();\n  x.run();\n}\n";
    let dir = scratch("uses-pages");
    committed(&dir, &[("src/base.ts", "export function run() {}\n"), ("src/app.ts", app)]);
    let mut client = Client::handshake(&dir, &[]);
    client.find_settled(json!({ "name": "run" }));
    for limit in 1..8 {
        let (mut calls, mut pages, mut asked) = (0, 0, json!({ "name": "run", "file": "src/base.ts", "limit": limit }));
        loop {
            let (_, answer) = client.find(asked.clone());
            calls += answer.matches("| x.run();").count();
            pages += 1;
            assert!(pages < 5, "limit {limit} does not move on: {answer}");
            let Some(next) = answer.lines().last().and_then(|line| line.split_once("cursor ")) else { break };
            asked["cursor"] = json!(next.1);
        }
        assert_eq!(calls, 2, "limit {limit}");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn all_other_uses_are_listed_on_request_and_continue_with_the_cursor() {
    let reads: String = (0..30).map(|n| format!("export const v{n} = LIMIT;\n")).collect();
    let app = format!("import {{ LIMIT }} from './base';\nexport const f = () => LIMIT();\n{reads}");
    let dir = scratch("uses-all");
    committed(&dir, &[("src/base.ts", "export const LIMIT: any = 5;\n"), ("src/app.ts", &app)]);
    let mut client = Client::handshake(&dir, &[]);
    let first = client.find_settled(json!({ "name": "LIMIT", "limit": 10 }));
    assert_eq!((totals(&first), uses(&first).len(), more(&first)), ((1, 0), 5, None), "{first}");
    assert!(first.contains("other uses (5 of 31 lines; `show: \"uses\"` lists all):"), "{first}");
    let (mut seen, mut answer) = (Vec::new(), client.find_settled(json!({ "name": "LIMIT", "limit": 20, "show": "uses" })));
    assert!(answer.contains("other uses: 30 read, 1 import; in 1 file\n"), "{answer}");
    loop {
        seen.extend(uses(&answer));
        let Some((left, cursor)) = more(&answer) else { break };
        assert_eq!(seen.len() + left, 31, "{answer}");
        assert!(answer.lines().count() <= 20 + 1, "{answer}");
        answer = client.find(json!({ "name": "LIMIT", "limit": 20, "show": "uses", "cursor": cursor })).1;
    }
    let expected: Vec<String> = std::iter::once("src/app.ts:1 import -".to_string()).chain((0..30).map(|n| format!("src/app.ts:{} read v{n}", n + 3))).collect();
    assert_eq!(seen, expected);
    let _ = fs::remove_dir_all(&dir);
}

/// The answer's lines after the first one that starts with `from`, that one included.
fn after<'a>(answer: &'a str, from: &str) -> Vec<&'a str> {
    searched(answer).0.into_iter().skip_while(|line| !line.starts_with(from)).collect()
}

/// An agent that read a definition goes on to what it calls. The answer says where that is, what is not certain, and leaves out what no indexed file defines.
#[test]
fn what_a_definition_calls_follows_its_source_and_can_be_listed_in_full() {
    let dir = scratch("callees");
    committed(
        &dir,
        &[
            ("src/store.ts", "export class Store {\n  save(a: string) { return a; }\n  @log\n  load = (\n    key: string,\n  ) => key;\n}\nexport class Cache {\n  save(a: string) { return a; }\n}\n"),
            (
                "src/main.ts",
                "import { readFileSync } from 'fs';\nimport { Store, Cache } from './store';\nfunction local() { return 1; }\n\
                 export function run(store: Store, cache: Cache, other: any) {\n  store.save('a'); cache.save('a');\n  store.load('b');\n  local();\n  other.save('c');\n  other.save('d');\n  readFileSync('d');\n  other.nowhere();\n}\n\
                 export function quiet() { return 1; }\n",
            ),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let whole = client.find_settled(json!({ "name": "run" }));
    // Two holders of one file have a member save, and one line calls both.
    assert_eq!(after(&whole, "12| ")[1..], ["calls: src/store.ts Store.save:2, Cache.save:9, Store.load:3; here local:3; 1 unconfirmed", "callers: 0 confirmed, 0 unconfirmed; other uses: 0"], "{whole}");
    let (_, saved) = client.find(json!({ "name": "save", "file": "src/store.ts", "source": false }));
    assert_eq!((totals(&saved), lines_of(&saved)), ((1, 2), ["src/main.ts:5", "src/main.ts:8", "src/main.ts:9"].map(String::from).to_vec()), "a line that calls both is one call site of the name: {saved}");
    assert!(!saved.contains(COMPLETE), "{saved}");
    let (_, saved) = client.find(json!({ "name": "Cache.save", "source": false }));
    assert_eq!((totals(&saved), &lines_of(&saved)[..1]), ((1, 2), &["src/main.ts:5".to_string()][..]), "{saved}");
    // Nothing is said of a definition that calls nothing, or when only callers are asked.
    for arguments in [json!({ "name": "quiet" }), json!({ "name": "run", "source": false })] {
        let (_, answer) = client.find(arguments);
        assert!(!answer.contains("calls: "), "{answer}");
    }

    let (_, listed) = client.find(json!({ "name": "run", "show": "calls" }));
    let want = [
        "src/main.ts:4-12 function run",
        "calls: 4 confirmed, 1 unconfirmed",
        "src/store.ts",
        "  2-2 Store.save | save(a: string) { return a; }",
        "  9-9 Cache.save | save(a: string) { return a; }",
        // The line with the name, not the decorator above it.
        "  3-6 Store.load | 4| load = ( … 5| key: string,",
        "src/main.ts",
        "  3-3 local | function local() { return 1; }",
        "unconfirmed: which of the definitions of that name is called is not known",
        "  save at 8, 9 (2 definitions)",
    ];
    assert_eq!(body(&listed), want);
    // Pages joined give the same items, and a page's cursor belongs to the question it was given for.
    let items = |answer: &str| after(answer, "calls: ").iter().filter(|line| line.starts_with("  ")).map(|line| line.to_string()).collect::<Vec<_>>();
    let (mut joined, mut cursor) = (Vec::new(), None);
    loop {
        let (failed, page) = client.find(json!({ "name": "run", "show": "calls", "limit": 2, "cursor": cursor }));
        assert!(!failed, "{page}");
        joined.extend(items(&page));
        let Some((_, next)) = more(&page) else { break };
        let (_, other) = client.find(json!({ "name": "run", "cursor": next }));
        assert_eq!(error(&other), Some("bad_cursor"), "{other}");
        cursor = Some(next.to_string());
    }
    assert_eq!(joined, items(&listed));
    let _ = fs::remove_dir_all(dir);
}

/// Before changing a definition an agent asks what else it reaches and which tests to run. Callers of callers are followed over confirmed calls only, and what was not followed is said.
#[test]
fn a_change_is_followed_to_indirect_callers_and_to_the_tests_that_reach_it() {
    let dir = scratch("impact");
    committed(
        &dir,
        &[
            ("src/db.ts", "export function query(sql: string) { return sql; }\n"),
            // A constructor runs when its class is called, and a local function as part of the function around it.
            ("src/repo.ts", "import { query } from './db';\nexport class Repo {\n  constructor() { query('init'); }\n  load(id: string) { return query(id); }\n}\n"),
            ("src/service.ts", "import { Repo } from './repo';\nexport function service(repo: Repo) {\n  const inner = () => repo.load('a');\n  return inner;\n}\n"),
            ("src/app.ts", "import { Repo } from './repo';\nimport { service } from './service';\nservice(new Repo());\n"),
            ("src/loose.ts", "import { query } from './db';\nexport const kept = [query];\nexport function loose(some: any) { some.load('b'); }\n"),
            ("src/service.test.ts", "import { service } from './service';\nit('one', () => { service(null as any); });\nit('two', () => { service(null as any); });\n"),
            ("src/db.test.ts", "import { query } from './db';\nit.each([query])('is a function', () => {});\n"),
            ("job.py", "class Job:\n    def __init__(self):\n        connect()\n\ndef connect():\n    pass\n\ndef main():\n    Job()\n"),
            ("test_job.py", "from job import main\n\ndef test_main():\n    main()\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let impact = client.find_settled(json!({ "name": "query", "show": "indirect_callers" }));
    let want = [
        "src/db.ts:1-1 function query",
        "impact: 2 direct and 2 indirect callers in 3 files, and 1 test file; 1 more import query",
        "not followed: unconfirmed calls of load (1)",
        "directly",
        "  src/repo.ts Repo:3, Repo.load:4",
        "2 calls away",
        "  src/app.ts 3 > Repo",
        "  src/service.ts service.inner:3 > Repo.load",
        "import query, no call found",
        "  src/loose.ts",
    ];
    assert_eq!(body(&impact), want);
    let (_, tests) = client.find(json!({ "name": "query", "show": "tests" }));
    let want = ["tests: reached by calls from 1 file; 1 more import query", "not followed: unconfirmed calls of load (1)", "3 calls away", "  src/service.test.ts 2, 3 > service", "import query, no call found", "  src/db.test.ts"];
    assert_eq!(body(&tests)[1..], want);
    let (_, tests) = client.find(json!({ "name": "connect", "show": "tests" }));
    assert_eq!(body(&tests)[1..], ["tests: reached by calls from 1 file", "3 calls away", "  test_job.py test_main:4 > main"]);

    // The usual answer says where the nearest test is if it does not show one among the callers.
    let (_, answer) = client.find(json!({ "name": "connect" }));
    assert!(answer.contains("\ntests: test_job.py (3 calls away)\ncallers: 1 confirmed"), "{answer}");
    let (_, answer) = client.find(json!({ "name": "main" }));
    assert!(!answer.contains("\ntests: "), "{answer}");
    // Pages join without a gap here too, and a kind of answer there is not is refused with those there are.
    let (_, first) = client.find(json!({ "name": "query", "show": "indirect_callers", "limit": 2 }));
    let (_, next) = client.find(json!({ "name": "query", "show": "indirect_callers", "limit": 100, "cursor": more(&first).unwrap().1 }));
    let items = |answer: &str| body(answer).into_iter().filter(|line| line.starts_with("  ")).map(String::from).collect::<Vec<_>>();
    assert_eq!([items(&first), items(&next)].concat(), items(&impact));
    let refused = client.request("tools/call", json!({ "name": "find_symbol", "arguments": { "name": "query", "show": "everything" } }));
    assert!(refused["error"]["message"].as_str().is_some_and(|message| message.contains("callers, calls, indirect_callers, tests")), "{refused}");
    let _ = fs::remove_dir_all(dir);
}

/// A component is often exported as what a call makes of it (`export default observer(Avatar)`). Its users call that value, not the component: they are counted apart, under the line that makes it.
#[test]
fn wrappers_are_followed_in_every_way_they_are_written_and_only_for_what_can_be_called() {
    let dir = scratch("wrapped-forms");
    committed(
        &dir,
        &[
            ("src/parts.tsx", "import styled from 'styled-components';\ntype P = { wide: boolean };\nexport const Button = styled.button<P>`padding: 0;`;\nexport function helper() { return 1; }\nexport const Box = styled.div<P & { tall: boolean }>`margin: 0;`;\n"),
            (
                "src/forms.tsx",
                "import React, { forwardRef, memo } from 'react';
import { observer } from 'mobx-react';
import styled from 'styled-components';
import * as S from './parts';
export const Deep = memo(
  forwardRef(function DeepInner(props, ref) {
    function within() { return 1; }
    return <i onClick={within} />;
  }),
);
export const Compared = React.memo(
  function ComparedInner() { return <i />; },
  (one, other) => one.id === other.id,
);
export default observer(
  class ListInner extends React.Component {
    render() { return null; }
  },
);
function TableInner<T>() { return null; }
export const Table = memo(TableInner) as typeof TableInner;
function TypedInner() { return null; }
export const Typed: React.FC = memo(TypedInner);
function WayInner() { return null; }
export const Way = process.env.FAST ? memo(WayInner) : WayInner;
export const Primary = styled(S.Button)`color: red;`;
export const short = S.helper;
export const Wide = styled(S.Box)`color: blue;`;
export const Arrow = memo(() => {
  const inside = () => 1;
  return <i onClick={inside} />;
});
",
            ),
            (
                "src/data.ts",
                "export const routing = defineRouting({ locales: ['en'] });
export const { Link } = createNavigation(routing);
const userSchema = new Schema({});
export const User = model('User', userSchema);
const config: Config = { a: 1 };
export const { auth } = NextAuth(config);
const signUp = z.object({}).refine((data) => data.ok);
export const register = validated(signUp, async () => 1);
const past = createHistory();
export const push = past.push.bind(past);
const base = css`color: red;`;
export const box = compose(base);
const Param = createParam('x');
export const Alias = Param;
",
            ),
            (
                "src/page.tsx",
                "import List, { Arrow, Compared, Deep, Primary, Table, Typed, Way, Wide, short } from './forms';
import { Alias, Link, User, auth, box, push, register } from './data';
export const page = () => <><List /><Arrow /><Compared /><Deep /><Primary /><Table /><Typed /><Way /><Wide /></>;
export const rest = () => [short(), Alias(), Link(), new User(), auth(), box(), push(), register()];
",
            ),
            ("src/param.ts", "import { Param } from './data';\nconst Param = createParam('y');\nexport const Other = Param;\nexport const run = () => [Param(), Other()];\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    client.find_settled(json!({ "name": "page" }));
    let mut through = |name: &str, file: &str| {
        let (_, answer) = client.find(json!({ "name": name, "file": file, "source": false }));
        answer.lines().filter_map(|line| line.strip_prefix("through ")).map(|line| line.split(" | ").next().unwrap().to_string()).collect::<Vec<_>>()
    };
    let forms = [
        ("DeepInner", "Deep: src/forms.tsx:5"),
        ("ComparedInner", "Compared: src/forms.tsx:11"),
        ("ListInner", "default: src/forms.tsx:15"),
        ("TableInner", "Table: src/forms.tsx:21"),
        ("TypedInner", "Typed: src/forms.tsx:23"),
        ("WayInner", "Way: src/forms.tsx:25"),
    ];
    for (name, want) in forms {
        assert_eq!(through(name, "src/forms.tsx"), [want], "{name}");
    }
    for (name, want) in [("Button", "Primary: src/forms.tsx:26"), ("helper", "short: src/forms.tsx:27"), ("Box", "Wide: src/forms.tsx:28")] {
        assert_eq!(through(name, "src/parts.tsx"), [want], "{name}");
    }
    // Written in what is wrapped, and not what is wrapped.
    for name in ["within", "inside"] {
        assert_eq!(through(name, "src/forms.tsx"), [""; 0], "{name}");
    }
    // Nothing shows that these can be called: settings, a schema, an instance, a text. `Param` of data.ts is as little known, and that of param.ts is called.
    for name in ["routing", "userSchema", "config", "signUp", "past", "base", "Param"] {
        assert_eq!(through(name, "src/data.ts"), [""; 0], "{name}");
    }
    assert_eq!(through("Param", "src/param.ts"), ["Other: src/param.ts:3"]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn callers_of_what_a_wrapper_makes_are_given_apart_with_the_line_that_makes_it() {
    let dir = scratch("wrapped");
    committed(
        &dir,
        &[
            ("src/Avatar.tsx", "import { observer } from 'mobx-react';\nimport { memo } from 'react';\nexport function Avatar() {\n  return load();\n}\nexport const Small = memo(Avatar);\nexport default observer(Small);\nfunction load() { return null; }\n"),
            ("src/page.tsx", "import Avatar, { Small, Avatar as Plain } from './Avatar';\nexport function Page() {\n  return <Avatar />;\n}\nexport const row = () => <Small />;\nexport const cell = () => <Plain />;\n"),
            // In another file, by a call of what a call gives, over several lines.
            ("src/linked.tsx", "import { connect } from 'react-redux';\nimport { Page } from './page';\nexport default connect(\n  (state) => state,\n)(Page);\n"),
            ("src/linked.test.tsx", "import Linked from './linked';\nit('shows', () => { render(<Linked />); });\n"),
            // A function written where it is wrapped. What is inside such a function is not what is wrapped.
            ("src/inline.tsx", "import { memo } from 'react';\nexport default memo(function Inline() {\n  function within() { return 1; }\n  return within();\n});\n"),
            ("src/arrow.tsx", "import { memo } from 'react';\nimport Inline from './inline';\nexport const Arrow = memo(() => {\n  function inside() {}\n  return <Inline />;\n});\nexport const top = <Arrow />;\n"),
            // None of these is what a call makes of the page itself: an object that holds it, a function that gives it, what it gave, an instance.
            ("src/theme.tsx", "const start = { dark: false };\nconst sizes = [1, 2] as const;\nconst mode = 'dark';\nconst Theme = createContext(start, sizes, mode);\nconst Row = styled.div<{ wide: boolean }>`color: red;`;\nconst Wide = styled(Row)`color: blue;`;\nexport const themed = () => <Theme><Wide /></Theme>;\n"),
            ("src/circle.ts", "export function base() { return 1; }\nexport const one = wrap(two, () => base());\nexport const two = wrap(one, () => base());\nexport const end = () => two();\n"),
            ("src/other.tsx", "import { Page } from './page';\nconst table = { Page };\nconst given = make(() => Page);\nconst made = make(Page());\nconst own = new Holder(Page);\nexport const all = () => [table(), given(), made(), own()];\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let avatar = client.find_settled(json!({ "name": "Avatar", "source": false }));
    let want = [
        "src/Avatar.tsx:3-5 function Avatar",
        "callers: 1 confirmed, 0 unconfirmed; 2 through a wrapper; other uses: 1 value, 1 import",
        "src/page.tsx",
        "  6 cell | export const cell = () => <Plain />;",
        "through Small: src/Avatar.tsx:6 | export const Small = memo(Avatar);",
        "src/page.tsx",
        "  5 row | export const row = () => <Small />;",
        "through default: src/Avatar.tsx:7 | export default observer(Small);",
        "src/page.tsx",
        "  3 Page",
        "    2| export function Page() {",
        "    3|   return <Avatar />;",
        "    4| }",
        "other uses:",
        "src/Avatar.tsx",
        "  6 value Small | export const Small = memo(Avatar);",
        "import and export statements: src/page.tsx:1",
    ];
    assert_eq!(body(&avatar), want);
    let (_, page) = client.find(json!({ "name": "Page", "source": false }));
    assert!(page.contains("; 1 through a wrapper; ") && page.contains("\nthrough default: src/linked.tsx:3 | export default connect( … )(Page);\nsrc/linked.test.tsx\n  2 -\n    1| "), "{page}");

    let (_, inline) = client.find(json!({ "name": "Inline", "source": false }));
    let want = ["callers: 0 confirmed, 0 unconfirmed; 1 through a wrapper; other uses: 0", "through default: src/inline.tsx:2 | export default memo(function Inline() {", "src/arrow.tsx", "  5 Arrow", "    3| export const Arrow = memo(() => {", "    4|   function inside() {}", "    5|   return <Inline />;", "    6| });"];
    assert_eq!(body(&inline)[1..], want);
    for inside in ["within", "inside"] {
        let (_, answer) = client.find(json!({ "name": inside, "source": false }));
        assert!(!answer.contains("through"), "{answer}");
    }
    // What nothing can call has no callers, whatever it is passed to.
    for data in ["start", "sizes", "mode"] {
        let (_, answer) = client.find(json!({ "name": data, "source": false }));
        assert!(answer.contains("\ncallers: 0 confirmed, 0 unconfirmed; other uses: 1 read\n"), "{answer}");
    }
    let (_, styled) = client.find(json!({ "name": "Row", "source": false }));
    assert!(styled.contains("; 1 through a wrapper; ") && styled.contains("\nthrough Wide: src/theme.tsx:6 | const Wide = styled(Row)`color: blue;`;\n"), "{styled}");
    // Two variables that are made of each other, and that both call what is asked about.
    let (_, circle) = client.find(json!({ "name": "end -> base" }));
    let want = [
        "path: end reaches base in 2 calls",
        "  src/circle.ts:4 end | export const end = () => two();",
        "  :3 two | export const two = wrap(one, () => base());",
        "  src/circle.ts:1-1 function base",
    ];
    assert_eq!(body(&circle), want);

    // Pages of any size join to the same list, and every page says what its first calls go through.
    for limit in [1, 2, 3] {
        let (mut listed, mut cursor) = (Vec::new(), None);
        loop {
            let mut asked = json!({ "name": "Avatar", "source": false, "limit": limit });
            if let Some(cursor) = &cursor {
                asked["cursor"] = json!(cursor);
            }
            let (_, answer) = client.find(asked);
            let mut through = "";
            for line in answer.lines().take_while(|line| !line.starts_with("other uses")) {
                if let Some(name) = line.strip_prefix("through ") {
                    through = name.split(':').next().unwrap();
                } else if let Some(site) = line.strip_prefix("  ") {
                    listed.push(format!("{through} {}", site.split(' ').next().unwrap()));
                }
            }
            cursor = more(&answer).map(|(_, cursor)| cursor.to_string());
            if cursor.is_none() {
                break;
            }
        }
        assert_eq!(listed, [" 6", "Small 5", "default 3"], "limit {limit}");
    }

    // What follows calls goes on through the wrapper and says so.
    let (_, impact) = client.find(json!({ "name": "load", "show": "indirect_callers" }));
    let want = [
        "impact: 1 direct and 5 indirect callers in 3 files, and 1 test file",
        "directly",
        "  src/Avatar.tsx Avatar:4",
        "2 calls away",
        "  src/page.tsx Page:3 > default; row:5 > Small; cell:6 > Avatar",
        "3 calls away",
        "  src/other.tsx made:4 > Page",
        "4 calls away",
        "  src/other.tsx all:6 > made",
    ];
    assert_eq!(body(&impact)[1..], want);
    let (_, tests) = client.find(json!({ "name": "load", "show": "tests" }));
    assert_eq!(body(&tests)[1..], ["tests: reached by calls from 1 file", "3 calls away", "  src/linked.test.tsx 2 > default"]);
    let (_, way) = client.find(json!({ "name": "Page -> load" }));
    let want = [
        "path: Page reaches load in 2 calls",
        "  src/page.tsx:3 Page | return <Avatar />;",
        "  src/Avatar.tsx:7 default | export default observer(Small);",
        "  :6 Small | export const Small = memo(Avatar);",
        "  :4 Avatar | return load();",
        "  src/Avatar.tsx:8-8 function load",
    ];
    assert_eq!(body(&way), want);
    // What stands for a definition runs what that calls, and needs no call to reach it.
    let (_, way) = client.find(json!({ "name": "Small -> load" }));
    let want = [
        "path: Small reaches load in 1 call",
        "  src/Avatar.tsx:6 Small | export const Small = memo(Avatar);",
        "  :4 Avatar | return load();",
        "  src/Avatar.tsx:8-8 function load",
    ];
    assert_eq!(body(&way), want);
    let (_, way) = client.find(json!({ "name": "Avatar -> Small" }));
    let want = [
        "path: no confirmed calls lead from Avatar to Small; Small reaches Avatar in 0 calls",
        "  src/Avatar.tsx:6 Small | export const Small = memo(Avatar);",
        "  src/Avatar.tsx:3-5 function Avatar",
    ];
    assert_eq!(body(&way), want);
    fs::write(dir.join("src/page.tsx"), fs::read_to_string(dir.join("src/page.tsx")).unwrap().replace("<Avatar />", "<Avatar small />")).unwrap();
    drop(client);
    let change = Client::handshake(&dir, &[]).find_settled(json!({ "diff": "HEAD" }));
    assert!(change.contains("\n  2-4 function Page: 1 caller and 1 in tests: src/other.tsx made:4, src/linked.test.tsx:2 > default\n"), "{change}");
    let _ = fs::remove_dir_all(dir);
}

/// One question can take several names, which share its lines, and one can ask how a definition reaches another. Asking for each step in turn costs an agent a turn per call.
#[test]
fn several_names_share_an_answer_and_the_way_between_two_is_shown_call_by_call() {
    let dir = scratch("several");
    let long = format!("export function write(text: string) {{\n{}}}\n", "  text += 'x';\n".repeat(40));
    let callers: String = (0..30).map(|at| format!("write('{at}');\n")).collect();
    committed(
        &dir,
        &[
            ("src/steps.ts", "import { Store } from './store';\nexport function start() { return middle(); }\nexport function middle() { return new Store().save(); }\nexport function loose(some: any) { some.save(); }\n"),
            ("src/store.ts", "import { write } from './write';\nexport class Store {\n  save() { return write('x'); }\n}\n"),
            ("src/write.ts", &long),
            ("src/many.ts", &format!("import {{ write }} from './write';\n{callers}")),
            ("src/kin.ts", "export interface Shape { area(): number }\nexport class Disc implements Shape { area() { return 3; } }\nexport class Tile implements Shape { area() { return 4; } }\nexport const size = (shape: Shape) => shape.area();\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let way = client.find_settled(json!({ "name": "start -> write" }));
    let want = [
        "path: start reaches write in 3 calls",
        "  src/steps.ts:2 start | export function start() { return middle(); }",
        "  :3 middle | export function middle() { return new Store().save(); }",
        "  src/store.ts:3 Store.save | save() { return write('x'); }",
        "  src/write.ts:1-42 function write",
    ];
    assert_eq!(body(&way), want);
    let mut asked = |name: &str| client.find(json!({ "name": name })).1;
    assert_eq!(body(&asked("write->start"))[0], "path: no confirmed calls lead from write to start; start reaches write in 3 calls");
    // A type stands for what is in it.
    assert_eq!(body(&asked("Store -> write"))[..2], ["path: Store reaches write in 1 call", "  src/store.ts:3 Store.save | save() { return write('x'); }"]);
    // No way over calls that were followed is not "no way": what was not followed is said.
    assert_eq!(body(&asked("loose -> write")), ["path: no confirmed calls lead from loose to write or back", "not followed: unconfirmed calls of save (1)"]);
    assert_eq!(body(&asked("start -> Stor"))[..3], ["no definition named \"Stor\"", "similar names:", "Store class src/store.ts:2"]);

    let answer = client.find(json!({ "name": "write, Store.save, Stor", "limit": 60 })).1;
    assert!(answer.lines().count() <= 60, "{answer}");
    let at = |line: &str| answer.lines().position(|have| have == line).unwrap_or_else(|| panic!("no {line} in {answer}"));
    let order = [at("src/write.ts:1-42 function write"), at("src/store.ts:3-3 method Store.save"), at("no definition named \"Stor\"")];
    assert!(order.is_sorted(), "{answer}");
    // What a short definition leaves over goes to a long one, and the cursor of a part says which name it goes with.
    assert!(answer.contains("\n  40|   text += 'x';\n") || answer.contains("\n40|   text += 'x';\n"), "{answer}");
    let cursor = answer.lines().find_map(|line| Some(line.strip_prefix("more: ")?.split_once("; name write cursor ")?.1)).unwrap_or_else(|| panic!("{answer}"));
    let (_, next) = client.find(json!({ "name": "write", "cursor": cursor }));
    let top_level = |answer: &str| answer.matches(" - | write('").count();
    assert_eq!((top_level(&answer) + top_level(&next), next.contains("\n42| }\n"), more(&next)), (30, true, None), "{answer}{next}");
    // Two methods that override one have the same calls, and one word is searched for once.
    let (_, both) = client.find(json!({ "name": "Disc.area, Tile.area" }));
    assert!(both.contains("calls of Shape.area here:1, which may run this one:\n  src/kin.ts:4 size | ") && both.contains("\ncalls of Shape.area here:1: listed above\n"), "{both}");
    assert_eq!((both.matches("size | ").count(), both.matches("`git grep").count()), (1, 1), "{both}");
    let (_, few) = client.find(json!({ "name": "write, start, middle, Store, save, loose", "limit": 20 }));
    assert!(few.lines().count() <= 20 && few.ends_with("left out for lack of lines: Store, save, loose\n"), "{few}");
    let _ = fs::remove_dir_all(dir);
}

/// Before reading a part of the code an agent asks what is in it and who depends on it: a folder's files with their names, most used first, and how many files import a file.
#[test]
fn a_folder_tells_what_is_in_it_and_a_file_who_uses_it() {
    let dir = scratch("overview");
    committed(
        &dir,
        &[
            ("src/lib/index.ts", "export * from './dates';\nexport * from './deep/money';\n"),
            ("src/lib/dates.ts", "type Props = { at: Date };\nfunction inner(props: Props) { return props.at; }\nexport function format(at: Date) { return inner({ at }); }\nexport function parse(text: string) { return new Date(text); }\n"),
            ("src/lib/deep/money.ts", "const cents = (n: number) => n * 100;\nexport default cents;\n"),
            ("src/lib/dates.test.ts", "import { format } from './dates';\nformat(new Date());\n"),
            ("src/lib/unused.ts", "export function unused() {}\n"),
            ("src/app.ts", "import { parse } from './lib';\nimport money from './lib/deep/money';\nexport function app() { return parse('1') && money(1); }\n"),
            ("src/page.ts", "import { parse } from './lib/dates';\nimport { app } from './app';\nexport function page() { return parse('2') && app(); }\n"),
            ("src/store.ts", "export class Store {\n  save() {}\n}\n"),
            ("src/keep.ts", "import { Store } from './store';\nexport const keep = { store: new Store() };\n"),
            // It names neither the class nor its file.
            ("src/far.ts", "import { keep } from './keep';\nkeep.store.save();\n"),
            ("rules/rules.go", "package rules\n\ntype Limits struct{}\n\nfunc Load() Limits { return Limits{} }\n"),
            ("cmd/main.go", "package main\n\nimport \"example.org/x/rules\"\n\nfunc show(l rules.Limits) {}\n"),
            ("go.mod", "module example.org/x\n\ngo 1.22\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let began = Instant::now();
    let folder = loop {
        let folder = client.find_settled(json!({ "file": "src/lib/" }));
        if !folder.contains("not counted yet") {
            break folder;
        }
        assert!(began.elapsed() < WAIT, "calls through objects were not sorted out: {folder}");
        std::thread::sleep(Duration::from_millis(20));
    };
    let want = [
        "src/lib: 5 files, 1 of them tests",
        "imported or called from outside by 2 files (src/app.ts, src/page.ts)",
        "(how many other files import or call it, tests not counted)",
        "  deep/ 1 files (2) cents",
        // `parse` has two users and comes before `format`; what only the file itself can use is counted.
        "  dates.ts (3) parse, format; 2 more",
        "  index.ts (1) exports from dates.ts, deep/money.ts",
        "  unused.ts (0) unused",
    ];
    assert_eq!(body(&folder), want);
    let mut asked = |arguments: Value| client.find(arguments).1;
    assert_eq!(body(&asked(json!({ "file": "." })))[0], ".: 12 files, 1 of them tests");
    assert_eq!(body(&asked(json!({ "file": "src/missing" }))), ["src/missing is not in the index"]);
    // A Go file imports a package, and may name a type of it without a call.
    assert_eq!(body(&asked(json!({ "file": "rules" })))[1], "imported or called from outside by 1 file (cmd/main.go)");

    assert_eq!(body(&asked(json!({ "file": "src/lib/dates.ts" })))[0], "src/lib/dates.ts: 4 definitions; imported or called by 3 files and 1 test file");
    assert_eq!(body(&asked(json!({ "file": "src/lib/unused.ts" })))[0], "src/lib/unused.ts: 1 definitions; imported or called by no indexed file");
    assert_eq!(body(&asked(json!({ "file": "src/store.ts" })))[0], "src/store.ts: 2 definitions; imported or called by 2 files");
    assert_eq!(body(&asked(json!({ "file": "src/lib/dates.test.ts" })))[0], "src/lib/dates.test.ts: 0 definitions");
    let impact = asked(json!({ "file": "src/lib/dates.ts", "show": "indirect_callers" }));
    let want = [
        "src/lib/dates.ts: impact: 2 direct and 0 indirect callers in 2 files, and 1 test file; 1 more import it",
        "directly",
        "  src/app.ts app:3 > parse",
        "  src/page.ts page:3 > parse",
        "import it, no call found",
        "  src/lib/index.ts",
    ];
    assert_eq!(body(&impact), want);
    assert_eq!(body(&asked(json!({ "file": "src/page.ts", "show": "calls" }))), ["src/page.ts: calls: 2 confirmed, 0 unconfirmed", "src/lib/dates.ts", "  4-4 parse | export function parse(text: string) { return new Date(text); }", "src/app.ts", "  3-3 app | export function app() { return parse('1') && money(1); }"]);
    // A folder also narrows a name down.
    assert_eq!(body(&asked(json!({ "name": "app", "file": "src" })))[0], "src/app.ts:3-3 function app");
    assert_eq!(body(&asked(json!({ "name": "app", "file": "src/lib" })))[0], "no definition named \"app\" in src/lib");
    let _ = fs::remove_dir_all(dir);
}

/// An agent that does not know a name has words for it. Names are split at case and underscore, the words may come in any order, and what holds a definition and where it is count too.
#[test]
fn words_find_names_in_any_order_best_match_first() {
    let dir = scratch("words");
    let many: String = (0..40).map(|at| format!("export function defaultThing{at}() {{}}\n")).collect();
    committed(
        &dir,
        &[
            ("src/config.ts", "export const DEFAULT_LIMIT = () => 60;\nexport function limitRate() {}\nexport function onError() {}\nexport function error() {}\n"),
            ("src/users/model.ts", "export class User {\n  load() {}\n  ids() {}\n}\nexport class Team {\n  load() {}\n}\nexport function getUserIdFromToken(token: string) { return token; }\n"),
            ("src/socket.ts", "export class WebSocketServer {}\n"),
            ("src/many.ts", &many),
            ("lib/text.py", "def parse_date(text):\n    return text\n\ndef parse(text):\n    return text\n"),
            ("lib/dates.test.ts", "function parseDates() {}\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let found = client.find_settled(json!({ "name": "limit default" }));
    // A name with only the rarer word is still worth listing, the forty with only the common one are not.
    assert_eq!(body(&found), ["no definition named \"limit default\"; names that match its words, best first", "  DEFAULT_LIMIT function src/config.ts:1", "  limitRate function src/config.ts:2"]);
    // A page of names is short unless a limit is given, and goes on.
    let (_, many) = client.find(json!({ "name": "thing default" }));
    let (_, rest) = client.find(json!({ "name": "thing default", "limit": 100, "cursor": more(&many).unwrap().1 }));
    let listed: BTreeSet<&str> = body(&many)[1..16].iter().chain(&body(&rest)[1..]).copied().collect();
    assert_eq!((body(&many).len(), more(&many).unwrap().0, listed.len()), (17, 25, 40), "{many}{rest}");
    let mut first = |name: &str| body(&client.find(json!({ "name": name })).1)[1].to_string();
    // A word can be another form of the one in the name, or run across its parts.
    assert_eq!(first("tokens users"), "  getUserIdFromToken function src/users/model.ts:8");
    assert_eq!(first("websocket servers"), "  WebSocketServer class src/socket.ts:1");
    // What is in a test comes after what is not, and small words only decide between names that are alike otherwise.
    assert_eq!(first("dates parsing"), "  parse_date function lib/text.py:1");
    assert_eq!(first("error on"), "  onError function src/config.ts:3");
    assert_eq!(first("where is the error"), "  error function src/config.ts:4");
    // The holder tells definitions of one name apart.
    assert_eq!(first("team load"), "  load method src/users/model.ts:6 in Team; method src/users/model.ts:2 in User");
    // A name that is not there is looked for by its words when no name has it as a part.
    assert_eq!(first("fetchUserIdByToken"), "  getUserIdFromToken function src/users/model.ts:8");
    let (_, inside) = client.find(json!({ "name": "parse date", "file": "src" }));
    assert_eq!(body(&inside), ["no definition named \"parse date\" in src"]);
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn import_cycles_are_those_that_load_together() {
    let dir = scratch("cycles");
    git(&dir, &["init", "-q"]);
    for (path, text) in [
        ("web/tsconfig.json", "{ \"compilerOptions\": { \"emitDecoratorMetadata\": true } }"),
        // A cycle of three, one of whose steps is a re-export, and a shorter one inside it.
        ("web/shop/cart.ts", "import { price } from './index';\nimport Tax from './tax';\nexport const cart = () => price() + Tax();\n"),
        ("web/shop/index.ts", "export * from './price';\n"),
        ("web/shop/price.ts", "import { cart } from './cart';\nexport const price = () => cart();\n"),
        ("web/shop/tax.ts", "import { cart } from './cart';\nexport default function tax() {\n  return cart();\n}\n"),
        // Broken by a type import, by names used only as types, and by an import that runs later.
        ("web/a.ts", "import type { B } from './b';\nexport class A {\n  b?: B;\n}\n"),
        ("web/b.ts", "import { A } from './a';\nimport * as c from './c';\nexport class B extends A {\n  c?: typeof c.C | c.T;\n}\n"),
        ("web/c.ts", "import { B } from './b';\nexport type T = 1;\nexport class C extends B {}\nexport const d = () => import('./d');\n"),
        ("web/d.ts", "import { C } from './c';\nexport class D extends C {}\n"),
        // Decorator metadata keeps the type of a constructor's parameter.
        ("web/cat.ts", "import { Dog } from './dog';\n@Injectable()\nexport class Cat {\n  constructor(private dog: Dog) {}\n}\n"),
        ("web/dog.ts", "import { Cat } from './cat';\nexport class Dog {\n  constructor(private cat: Cat) {}\n}\nexport const cats = [Cat];\n"),
        ("py/pkg/__init__.py", "from .one import first\n"),
        ("py/pkg/one.py", "from . import two\nimport pkg.three\ndef first():\n    return two.two()\n"),
        ("py/pkg/two.py", "from typing import TYPE_CHECKING\nif TYPE_CHECKING:\n    from .one import first\ndef two():\n    from pkg.one import first\n    return first()\n"),
        // The module is meant, not the package around it.
        ("py/pkg/three.py", "from pkg import one\n"),
        // Tests of two packages may each import the other package.
        ("go/go.mod", "module x.io/m\n"),
        ("go/p/p.go", "package p\n\nfunc P() {}\n"),
        ("go/p/p_test.go", "package p\n\nimport \"x.io/m/q\"\n\nfunc t() { q.Q() }\n"),
        ("go/q/q.go", "package q\n\nfunc Q() {}\n"),
        ("go/q/q_test.go", "package q\n\nimport \"x.io/m/p\"\n\nfunc t() { p.P() }\n"),
    ] {
        fs::create_dir_all(dir.join(path).parent().unwrap()).unwrap();
        fs::write(dir.join(path), text).unwrap();
    }
    let mut client = Client::handshake(&dir, &[]);
    let legend = "`a (x) > b (y)`: a imports x from b, b imports y from a";
    let left_out = "not counted: imports of types only, or run later (inside a function, `import()`); with those";
    let all = client.find_settled(json!({ "show": "cycles" }));
    assert_eq!(
        body(&all),
        [
            &format!("import cycles: 4, in 3 groups of files that import each other, 8 files. {legend}"),
            &format!("{left_out} 4 groups, 13 files"),
            "4 files in web/shop/",
            "  cart.ts (Tax) > tax.ts (cart)",
            "  cart.ts (price) > index.ts (*) > price.ts (cart)",
            "2 files in py/pkg/",
            "  one.py (*) > three.py (one)",
            "2 files in web/",
            "  cat.ts (Dog) > dog.ts (Cat)",
        ]
    );
    let one = client.find_settled(json!({ "file": "web/shop/price.ts", "show": "cycles" }));
    assert_eq!(body(&one), [&format!("import cycles through web/shop/price.ts: 1, in 1 group of files that import each other, 4 files. {legend}"), "4 files in web/shop/", "  cart.ts (price) > index.ts (*) > price.ts (cart)"]);
    assert_eq!(body(&client.find_settled(json!({ "file": "web/d.ts", "show": "cycles" }))), ["no import cycles through web/d.ts", &format!("{left_out} 1 group, 4 files")]);
    assert_eq!(body(&client.find_settled(json!({ "file": "go", "show": "cycles" }))), ["no import cycles through go"]);
    assert_eq!(body(&client.find_settled(json!({ "file": "web/none.ts", "show": "cycles" }))), ["web/none.ts is not in the index"]);
}

/// What is gone is looked for by the path its import had, by an alias or a base folder too, and calls on what comes from outside are not taken for calls of it.
#[test]
fn a_change_names_what_still_calls_a_member_that_is_gone() {
    let dir = scratch("diff-gone");
    committed(
        &dir,
        &[
            ("tsconfig.json", r#"{ "compilerOptions": { "baseUrl": ".", "paths": { "@app/*": ["./src/*"] } } }"#),
            ("src/store.ts", "export class Store {\n  save() {}\n}\nexport const store = new Store();\n"),
            ("src/other.ts", "export class Other {\n  save() {}\n}\n"),
            ("src/alias.ts", "import { store } from '@app/store';\nstore.save();\n"),
            ("src/base.ts", "import { store } from 'src/store';\nstore.save();\n"),
            ("src/near.ts", "import { store } from './store';\nstore.save();\n"),
            ("src/far.ts", "import { far } from 'far';\nfar.save();\nfar.open().save();\n"),
            ("src/mine.ts", "import { Other } from './other';\nnew Other().save();\n"),
        ],
    );
    let ask = || Client::handshake(&dir, &[]).find_settled(json!({ "diff": "HEAD" }));
    let gone = |answer: &str| body(answer).into_iter().filter(|line| line.contains("taken out: ")).map(str::to_string).collect::<Vec<_>>();
    fs::write(dir.join("src/store.ts"), "export class Store {\n}\nexport const store = new Store();\n").unwrap();
    assert_eq!(gone(&ask()), ["  taken out: method Store.save; 3 unconfirmed calls of that name: src/alias.ts:2, src/base.ts:2, src/near.ts:2"]);
    fs::remove_file(dir.join("src/store.ts")).unwrap();
    assert_eq!(
        gone(&ask()),
        [
            "  taken out: class Store; no call or import of that name lost its definition, other uses are not known",
            "  taken out: variable store; still imported by src/alias.ts, src/base.ts, src/near.ts",
        ]
    );
}

/// What still calls a function that is gone: through its module in Python, by a static import or an inherited name in Java, through a value nobody typed in TypeScript.
/// A call on something from outside, or by a name imported from there, is not one of it.
#[test]
fn a_change_names_what_still_calls_a_function_that_is_gone() {
    let dir = scratch("diff-gone-function");
    let java = |package: &str, imports: &str, body: &str| format!("package {package};\n{imports}{body}");
    committed(
        &dir,
        &[
            ("app/__init__.py", ""),
            ("app/text.py", "def clean(x):\n    return x\n\ndef keep(x):\n    return x\n"),
            ("app/use.py", "import far\nfrom app import text\nfrom app.text import clean\n\ndef a(x):\n    return text.clean(x)\n\ndef b(x):\n    return clean(x)\n\ndef c(x):\n    from app import text as t\n    return t.clean(x)\n\ndef d(x):\n    return far.clean(x) + far.deep.clean(x)\n"),
            ("j/org/shop/Base.java", &java("org.shop", "", "public class Base {\n    public static int tax(int x) { return x; }\n    public static int same() { return 1; }\n}\n")),
            ("j/org/shop/Below.java", &java("org.shop", "", "class Below extends Base {\n    int a() { return tax(1); }\n}\n")),
            ("j/org/other/Uses.java", &java("org.other", "import static org.shop.Base.tax;\n", "class Uses {\n    int a() { return tax(1); }\n}\n")),
            ("j/org/other/Away.java", &java("org.other", "import static org.away.Base.tax;\n", "class Away {\n    int a() { return tax(1); }\n}\n")),
            ("t/mail.ts", "export class Mail {\n  static open(x: string) {\n    return x;\n  }\n}\n"),
            ("t/use.ts", "declare const loaded: any;\nexport const a = () => loaded.open('a');\n"),
            // What a library type is an ancestor of, and a class whose base has a member of that name.
            ("t/base.ts", "export class Base {\n  run(x: string) {\n    return x;\n  }\n}\n"),
            ("t/task.ts", "import { Queue } from 'queue';\nimport { Base } from './base';\nexport class Task extends Base {\n  run(x: string) {\n    return x + x;\n  }\n}\nexport class Line extends Queue {\n  push(x: string) {\n    return x;\n  }\n}\n"),
            ("t/runs.ts", "import { Task, Line } from './task';\nnew Task().run('a');\nnew Line().push('a');\n[1].push(2);\n"),
        ],
    );
    fs::write(dir.join("app/text.py"), "def keep(x):\n    return x\n").unwrap();
    fs::write(dir.join("j/org/shop/Base.java"), java("org.shop", "", "public class Base {\n    public static int same() { return 1; }\n}\n")).unwrap();
    fs::write(dir.join("t/mail.ts"), "export class Mail {\n}\n").unwrap();
    fs::write(dir.join("t/task.ts"), "import { Queue } from 'queue';\nimport { Base } from './base';\nexport class Task extends Base {\n}\nexport class Line extends Queue {\n}\n").unwrap();
    let answer = Client::handshake(&dir, &[]).find_settled(json!({ "diff": "HEAD" }));
    assert_eq!(
        body(&answer).into_iter().filter(|line| line.contains("taken out: ")).collect::<Vec<_>>(),
        [
            "  taken out: function clean; 3 calls of that name find no definition: app/use.py:6, app/use.py:9, app/use.py:13",
            "  taken out: method Base.tax; 1 call of that name finds no definition: j/org/other/Uses.java:4; 1 unconfirmed call of that name: j/org/shop/Below.java:3",
            "  taken out: method Mail.open; 1 unconfirmed call of that name: t/use.ts:2",
            "  taken out: method Task.run; no call or import of that name lost its definition, other uses are not known",
            "  taken out: method Line.push; 2 calls of that name on library types or what extends them: t/runs.ts:3, t/runs.ts:4",
        ]
    );
}

#[test]
fn a_change_since_a_commit_is_told_by_definition_with_what_calls_it() {
    let dir = scratch("diff");
    committed(
        &dir,
        &[
            ("README.md", "one\n"),
            ("src/price.ts", "export const RATE = 2;\nexport function price(x: number) {\n  return x * RATE;\n}\nexport function gone(x: number) {\n  return x;\n}\nexport function same() {}\nexport class Shop {\n  open() {\n    return 1;\n  }\n}\n"),
            ("src/cart.ts", "import { price, gone } from './price';\nexport function total(x: number) {\n  return price(x) + gone(x);\n}\n"),
            ("src/cart.test.ts", "import { total } from './cart';\ntest('total', () => {\n  total(1);\n});\n"),
            ("src/alias.ts", "import { gone as old } from './price';\nexport const again = () => old(1);\n"),
            ("src/drop.ts", "export function drop() {\n  return 1;\n}\nexport function sent() {\n  return 2;\n}\n"),
            ("src/inner.ts", "export function inner() {\n  return 1;\n}\n"),
            ("src/keep.ts", "import { drop } from './drop';\nexport const kept = () => drop();\n"),
            ("src/old.ts", "export function still() {\n  return 'a file that only moves';\n}\n"),
        ],
    );
    let price = fs::read_to_string(dir.join("src/price.ts")).unwrap();
    let price = price.replace("x * RATE", "x * RATE + 1").replace("export function gone(x: number) {\n  return x;\n}\n", "").replace("    return 1;\n", "") + "export function fresh() {\n  return 3;\n}\n";
    fs::write(dir.join("src/price.ts"), price).unwrap();
    fs::write(dir.join("src/cart.ts"), format!("// what is bought\n{}", fs::read_to_string(dir.join("src/cart.ts")).unwrap())).unwrap();
    fs::write(dir.join("README.md"), "two\n").unwrap();
    fs::remove_file(dir.join("src/drop.ts")).unwrap();
    fs::write(dir.join("src/inner.ts"), "export function inner() {\n}\n").unwrap();
    git(&dir, &["mv", "src/old.ts", "src/name.ts"]);
    fs::write(dir.join("src/extra.ts"), "import { price } from './price';\nexport function extra() {\n  return price(2);\n}\nexport function sent() {\n  return 2;\n}\n").unwrap();

    // A server that starts looks at every file before it says it is settled.
    let ask = |arguments: Value| Client::handshake(&dir, &[]).find_settled(arguments);
    let changed = ask(json!({ "diff": "HEAD" }));
    let since = body(&changed)[0].split_once(')').unwrap().0.to_string() + ")";
    assert!(since.starts_with("since HEAD (") && since.len() == 25, "{since}");
    assert_eq!(
        body(&changed),
        [
            &format!("{since}: definitions 3 changed, 3 new, 3 taken out, in 4 files"),
            "also lines outside of definitions in src/cart.ts; moved src/old.ts to src/name.ts; not indexed README.md",
            "src/drop.ts (deleted)",
            "  taken out: function drop; 1 call of that name finds no definition: src/keep.ts:2",
            "  taken out: function sent, now in src/extra.ts; no call or import of that name lost its definition, other uses are not known",
            "src/extra.ts (new)",
            "  2-4 new function extra: no caller found",
            "  5-7 new function sent: no caller found",
            "src/inner.ts",
            "  1-2 function inner: no caller found",
            "src/price.ts",
            "  2-4 function price: 2 callers: src/cart.ts total:4, src/extra.ts extra:3",
            "  7-8 method Shop.open: no caller found",
            "  10-12 new function fresh: no caller found",
            "  taken out: function gone; 1 call of that name finds no definition: src/cart.ts:4; still imported by src/alias.ts",
            "code of what changed:",
            "src/extra.ts",
            "  2| export function extra() {",
            "  3|   return price(2);",
            "  4| }",
            "  5| export function sent() {",
            "  6|   return 2;",
            "  7| }",
            "src/inner.ts",
            "  1| export function inner() {",
            "  2| }",
            "src/price.ts",
            "  2| export function price(x: number) {",
            "  3|   return x * RATE + 1;",
            "  4| }",
            "  7|   open() {",
            "  8|   }",
            "  10| export function fresh() {",
            "  11|   return 3;",
            "  12| }",
        ]
    );
    // Without the source, and where lines are short, the code is left out and the list is whole.
    let bare = ask(json!({ "diff": "HEAD", "source": false }));
    assert_eq!(body(&bare)[..], body(&changed)[..15], "{bare}");
    let short = ask(json!({ "diff": "HEAD", "limit": 26 }));
    assert_eq!(body(&short)[15..], ["code of what changed:", "src/inner.ts", "  1| export function inner() {", "  2| }", "src/price.ts", "  2| export function price(x: number) {", "  3|   return x * RATE + 1;", "  4| }", "no room for the code of 4 more definitions; ask with `file`"], "{short}");
    // The same change, followed to indirect callers and to the tests to run.
    let impact = ask(json!({ "diff": "HEAD", "show": "indirect_callers" }));
    assert_eq!(body(&impact)[0], format!("{since}: definitions 3 changed, 3 new, 3 taken out, in 4 files; impact: 1 direct and 0 indirect callers in 1 file, and 1 test file"));
    assert!(body(&impact)[1].ends_with("; taken out, their callers are not here: drop, sent, gone"), "{impact}");
    let tests = ask(json!({ "diff": "HEAD", "show": "tests" }));
    assert_eq!(body(&tests)[2..], ["2 calls away", "  src/cart.test.ts 3 > total"]);
    let inside = ask(json!({ "diff": "HEAD", "file": "src/extra.ts" }));
    assert_eq!(body(&inside).len(), 4 + 8, "{inside}");

    // Compared with a branch, what that branch got since is not part of the change.
    git(&dir, &["checkout", "-q", "-b", "work"]);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "work"]);
    git(&dir, &["checkout", "-q", "main"]);
    fs::write(dir.join("src/late.ts"), "export function late() {}\n").unwrap();
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "-qm", "late"]);
    git(&dir, &["checkout", "-q", "work"]);
    let branch = ask(json!({ "diff": "main" }));
    assert_eq!(body(&branch)[0], format!("{}: definitions 3 changed, 3 new, 3 taken out, in 4 files", since.replace("since HEAD", "since this parted from main")));
    assert_eq!(body(&branch)[2..], body(&changed)[2..]);
    let nothing = ask(json!({ "diff": "HEAD" }));
    assert!(body(&nothing)[0].ends_with("): nothing changed"), "{nothing}");

    // A change of many definitions is given a page at a time.
    fs::write(dir.join("src/many.ts"), (0..30).map(|at| format!("export function many{at}() {{\n}}\n")).collect::<String>()).unwrap();
    let mut client = Client::handshake(&dir, &[]);
    let first = client.find_settled(json!({ "diff": "HEAD", "limit": 20 }));
    let (left, cursor) = more(&first).unwrap();
    let (_, second) = client.find(json!({ "diff": "HEAD", "limit": 100, "cursor": cursor }));
    let listed: BTreeSet<&str> = body(&first).into_iter().chain(body(&second)).filter(|line| line.contains(" new function many")).collect();
    assert_eq!((listed.len(), left > 0, more(&second)), (30, true, None), "{first}{second}");

    // Only a commit is taken, never an option or a range, and not together with a name.
    for wrong in ["nope", "--output=x", "main..work", "^main"] {
        let (_, refused) = client.find(json!({ "diff": wrong }));
        assert_eq!(error(&refused), Some("bad_diff"), "{wrong}: {refused}");
    }
    let (_, missing) = client.find(json!({ "diff": "HEAD", "file": "src/typo.ts" }));
    assert_eq!(error(&missing), Some("bad_diff"), "{missing}");
    let refused = client.request("tools/call", json!({ "name": "find_symbol", "arguments": { "diff": "HEAD", "name": "price" } }));
    assert!(refused["error"]["message"].as_str().is_some_and(|message| message.contains("`diff` goes with")), "{refused}");
    let _ = fs::remove_dir_all(dir);
}

/// What is asked for by name need not be a definition: a property, a name from a library and a file are answered too.
#[test]
fn names_of_properties_libraries_and_files_are_answered() {
    let dir = scratch("other-names");
    committed(
        &dir,
        &[
            ("src/order.ts", "export interface Order { status: string; done: boolean }\nexport class Cart {\n  total = 0;\n  onPaid?: () => void;\n  get size() { return this.total; }\n  pay() { this.total += 1; this.onPaid?.(); }\n}\nexport interface Task { status: number }\n"),
            (
                "src/use.ts",
                "import { debounce as later, merge } from 'lodash';\nimport get from 'lodash/get';\nimport { Cart, type Order, type Task } from './order';\nexport function use(order: Order, task: Task, cart: Cart, any: any) {\n  order.status = 'paid';\n  const { status } = order;\n  task.status++;\n  any.status = 1;\n  const made: Order = { status, done: true };\n  cart.onPaid = () => {};\n  return [later(cart.size), get(made, 'a')];\n}\n",
            ),
            ("src/view.tsx", "type Props = { label: string };\nexport function View(props: Props) { return <b>{props.label}</b>; }\nexport const page = () => <View label=\"a\" />;\n"),
            ("src/deep/order.test.ts", "import _ from 'lodash';\n_.merge({}, {});\n"),
            ("web/order.test.ts", "import { use } from '../src/use';\ntype Held = { use: number };\nexport const held: Held = { use: use.length };\n"),
            ("src/loose.js", "export const far = (it) => it.nowhere;\n"),
            ("web/state.vue", "<template>{{ order.status }}</template>\n<style>.status { color: red }</style>\n"),
            ("app/main.py", "import numpy as np\nfrom rich.console import Console\n\ndef run():\n    return np.zeros(3), Console()\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let mut ask = |arguments: Value| client.find_settled(arguments);
    // Each declaration has its own places, whether they write, read or call it, and what is not known is counted apart.
    let status = ask(json!({ "name": "status" }));
    assert_eq!(
        body(&status),
        [
            "property status; declared in 2 places; 3 writes, 1 read; 1 write, 1 read of a type that is not known",
            "  Order.status src/order.ts:1: 2 writes, 1 read | export interface Order { status: string; done: boolean }",
            "src/use.ts",
            "  5 write use | order.status = 'paid';",
            "  6 read use | const { status } = order;",
            "  9 write use | const made: Order = { status, done: true };",
            "  Task.status src/order.ts:8: 1 write | export interface Task { status: number }",
            "src/use.ts",
            "  7 write use | task.status++;",
            "src/use.ts (of a type that is not known)",
            "  8 write use | any.status = 1;",
            "web/state.vue (of a type that is not known)",
            "  1 read State | <template>{{ order.status }}</template>",
        ],
        "{status}"
    );
    let one = ask(json!({ "name": "Task.status" }));
    assert!(body(&one)[0].starts_with("property Task.status; declared in 1 place; 1 write"), "{one}");
    // A function set as a property is a definition that only its own function can name, so the property is told too.
    let paid = ask(json!({ "name": "onPaid" }));
    assert!(body(&paid)[0].starts_with("also a property onPaid; declared in 1 place; 1 write, 1 call; ") && body(&paid)[1].starts_with("src/use.ts:10-10 function "), "{paid}");
    let paid = ask(json!({ "name": "onPaid", "show": "uses" }));
    assert!(body(&paid)[1].starts_with("defined in src/use.ts; "), "{paid}");
    assert!(paid.contains("\n  6 call Cart.pay | ") && paid.contains("\n  10 write use.onPaid | cart.onPaid"), "{paid}");
    let label = ask(json!({ "name": "Props.label" }));
    assert!(label.contains("  2 read View | ") && label.contains("  3 write page | "), "{label}");
    // Without a declaration, the places are all there is to say.
    let loose = ask(json!({ "name": "nowhere" }));
    assert_eq!(body(&loose), ["property nowhere; not declared by a type here; 1 read of a type that is not known", "src/loose.js (of a type that is not known)", "  1 read far | export const far = (it) => it.nowhere;"], "{loose}");
    // An accessor is a definition nothing calls. What reads it is told with its callers.
    let size = ask(json!({ "name": "Cart.size" }));
    assert!(size.contains("callers: 0 confirmed, 0 unconfirmed; other uses: 1 read") && size.contains("\n  11 read use | "), "{size}");
    assert!(body(&ask(json!({ "name": "Cart.size", "show": "uses" })))[1].starts_with("other uses: 1 read"));

    // One name can be a definition and a property: its uses are those of both.
    let both = ask(json!({ "name": "use", "show": "uses" }));
    assert!(body(&both)[0].starts_with("other uses: 1 value, 1 import; in 1 file; property use; declared in 1 place; 1 write"), "{both}");

    let merge = ask(json!({ "name": "merge" }));
    assert_eq!(body(&merge), ["\"merge\" is imported from outside the index (lodash) in 1 file; property merge; not declared by a type here; 1 call on library types", "`require(…)` and `import(…)` are not looked at", "from \"lodash\":", "  src/use.ts: import 1", "src/deep/order.test.ts (on library types)", "  2 call - | _.merge({}, {});"], "{merge}");
    let debounce = ask(json!({ "name": "debounce" }));
    assert!(debounce.contains("  src/use.ts: debounce as later: call 11; import 1"), "{debounce}");
    let lodash = ask(json!({ "name": "lodash" }));
    assert!(body(&lodash)[0].ends_with("(lodash, lodash/get) in 2 files") && lodash.contains("  src/deep/order.test.ts: _: "), "{lodash}");
    assert!(ask(json!({ "name": "numpy" })).contains("  app/main.py: np: "));
    assert!(ask(json!({ "name": "Console" })).contains("from \"rich.console\":\n  app/main.py: call 5; import 2"));

    // A file goes by its name, with or without its ending. One is answered as if it was asked for by `file`.
    assert_eq!(body(&ask(json!({ "name": "view.tsx" }))), body(&ask(json!({ "file": "src/view.tsx" }))));
    assert_eq!(body(&ask(json!({ "name": "deep/order.test" }))), body(&ask(json!({ "file": "src/deep/order.test.ts" }))));
    assert_eq!(body(&ask(json!({ "name": "order.test.ts" }))), ["2 files are called order.test.ts; pass `file` to choose one", "  src/deep/order.test.ts", "  web/order.test.ts"]);
    // Asked for next to another, each is answered as it is alone.
    let both = ask(json!({ "name": "Task.status, view.tsx" }));
    assert!(both.contains("\nproperty Task.status; ") && both.contains("\nsrc/view.tsx: 3 definitions"), "{both}");
    // What is none of these still gets the similar names.
    assert!(ask(json!({ "name": "statuses" })).contains("no definition named \"statuses\""));
    let _ = fs::remove_dir_all(dir);
}

/// What an answer about a property or a library leaves out is said, and what it counts is what the code does.
#[test]
fn answers_about_properties_and_libraries_count_what_is_there_and_say_what_is_not() {
    let dir = scratch("other-names-edges");
    committed(
        &dir,
        &[
            ("src/order.ts", "export interface Order { items: { name: string }[]; total: number; uniq: string; both: string }\nexport class Meter {\n  get plain() { return 1; }\n  constructor(private owner: string) {}\n  tell() { return this.owner; }\n}\nexport const helper = { go() { return 1; } };\n"),
            (
                "src/use.ts",
                "import { type Order, helper } from './order';\nexport function use(o: Order, list: number[], pair: { a?: number }, any: any) {\n  const [x = o.total] = list;\n  const { a: z = o.total } = pair;\n  [o.total] = list;\n  const kept = helper.go;\n  return [x, z, kept, any.plain, o.items[0].name];\n}\nexport type Uniq = Order['uniq'];\nexport type Two = Pick<Order, 'both' | 'total'>;\n",
            ),
            ("src/again.ts", "export * from 'rxjs';\nexport { debounce as later } from 'lodash';\n"),
            ("src/page.svelte", "<script>import { debounce } from 'lodash';</script>\n"),
            ("src/both.ts", "export interface Task { status: string }\nexport const done = (task: Task) => task.status;\n"),
            ("app/both.py", "def status():\n    return 1\n"),
            ("x/index.ts", "export const one = 1;\n"),
            ("y/index.ts", "export const two = 2;\n"),
            ("y/only.ts", "export const three = 3;\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let mut ask = |arguments: Value| client.find_settled(arguments);
    // A default value is read. What stands before it is written.
    let total = ask(json!({ "name": "Order.total" }));
    assert!(total.contains("\n  3 read use | ") && total.contains("\n  4 read use | ") && total.contains("\n  5 write use | "), "{total}");
    // A type names a property without a place for its value.
    let uniq = ask(json!({ "name": "uniq" }));
    assert!(body(&uniq)[0].ends_with("; not used; 1 read of a type that is not known") && uniq.contains("\n  9 read "), "{uniq}");
    assert!(ask(json!({ "name": "both" })).contains("\n  10 read "));
    // The owner is what has the property itself, not something further out. The constructor is no owner.
    assert!(ask(json!({ "name": "Order.name" })).contains("no definition named \"Order.name\""));
    assert!(ask(json!({ "name": "Order.items.name" })).contains("declared in 1 place; 1 read"));
    assert!(ask(json!({ "name": "Meter.owner" })).contains("declared in 1 place; 1 read"));
    // Where a member is defined it is not used, and a read whose type is not known is not left out of its answer.
    let go = ask(json!({ "name": "helper.go" }));
    assert!(go.contains("callers: 0 confirmed, 0 unconfirmed; other uses: 1 read\n"), "{go}");
    let plain = ask(json!({ "name": "Meter.plain" }));
    assert!(plain.contains("other uses: 0\n1 more read of `plain` on a type that is not known"), "{plain}");
    // A definition in another language does not hide a property.
    let status = ask(json!({ "name": "status", "show": "uses" }));
    assert!(status.contains("property status; declared in 1 place; 1 read") && status.contains("defined in app/both.py; "), "{status}");

    // What a file passes on from a library counts, and so does what a component file imports.
    assert!(ask(json!({ "name": "rxjs" })).contains("  src/again.ts: exports * again"));
    let debounce = ask(json!({ "name": "debounce" }));
    assert!(!debounce.contains("not read") && debounce.contains("src/page.svelte") && debounce.contains("  src/again.ts: exports debounce again"), "{debounce}");

    // `file` chooses among the files of one name as well.
    assert_eq!(body(&ask(json!({ "name": "index.ts", "file": "x/index.ts" }))), body(&ask(json!({ "file": "x/index.ts" }))));
    assert!(ask(json!({ "name": "index.ts", "file": "y" })).contains("\ny/index.ts: 1 definitions"));
    assert!(ask(json!({ "name": "only.ts", "file": "x" })).contains("no definition named \"only.ts\""));

    // The cursor of a name that ends a way before it starts goes back with that name.
    let way = ask(json!({ "name": "status -> total", "limit": 2 }));
    let (_, cursor) = way.lines().find_map(|line| line.strip_prefix("more: ")?.split_once("; name total cursor ")).unwrap_or_else(|| panic!("{way}"));
    assert_eq!(error(&ask(json!({ "name": "total", "limit": 2, "cursor": cursor }))), None);
    let _ = fs::remove_dir_all(dir);
}

/// The code around calls that stand close together leaves out no line between them.
#[test]
fn code_around_calls_close_together_has_no_gap() {
    let dir = scratch("around-gap");
    let body: String = (3..=120).map(|at| if [60, 61, 62, 70].contains(&at) { format!("  leaf({at});\n") } else { format!("  const v{at} = {at};\n") }).collect();
    committed(&dir, &[("src/leaf.ts", "export function leaf(at: number) { return at; }\n"), ("src/long.ts", &format!("import {{ leaf }} from './leaf';\nexport function long() {{\n{body}}}\n"))]);
    let mut client = Client::handshake(&dir, &[]);
    let answer = client.find_settled(json!({ "name": "leaf" }));
    let shown: Vec<usize> = answer.lines().filter_map(|line| line.strip_prefix("    ")?.split_once("| ")?.0.parse().ok()).collect();
    assert!(shown.contains(&60) && shown.contains(&70), "{answer}");
    let whole: Vec<usize> = (shown[0]..=shown[shown.len() - 1]).collect();
    assert_eq!(shown, whole, "{answer}");
    let _ = fs::remove_dir_all(dir);
}

/// More files have the name than one question reads. The answer says so instead of "not defined" or "not used".
/// Fields of the languages whose rule files say where one is declared and used (`rules/members/`).
#[test]
fn fields_of_other_languages_are_answered_by_the_type_that_declares_them() {
    let dir = scratch("fields");
    committed(
        &dir,
        &[
            ("go.mod", "module example.com/shop\n\ngo 1.22\n"),
            (
                "shop/order.go",
                "package shop\n\ntype Base struct{ ID int }\n\ntype Order struct {\n\tBase\n\tcount int\n\tnext  []func(*Order)\n\tat    int\n}\n\ntype Desk struct{ count int }\n\nfunc (o *Order) Add() { o.count++ }\nfunc New() Order { return Order{count: 1} }\nfunc Total(o Order, d Desk) int { return o.count + d.count + o.ID }\n",
            ),
            (
                "shop/more.go",
                "package shop\n\nimport \"strings\"\n\nfunc Sum(orders []Order, byName map[string]*Order) int {\n\ttotal := 0\n\tfor _, o := range orders {\n\t\ttotal += o.count\n\t}\n\tbyName[\"a\"].count = 2\n\trows := []struct{ count int }{{count: 3}}\n\tkeys := map[string]int{strings.ToUpper(\"count\"): rows[0].count}\n\t_ = lost().count\n\t_ = keys\n\treturn total\n}\n\nfunc (o *Order) Run() {\n\to.next[o.at](o)\n}\n",
            ),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let mut ask = |arguments: Value| client.find_settled(arguments);
    // Each struct has its own places: a struct without a name too, and what is not known is counted apart (`lost` is defined nowhere). A key of a map is no field.
    let count = ask(json!({ "name": "count" }));
    assert_eq!(
        body(&count),
        [
            "property count; declared in 3 places; 4 writes, 4 reads; 1 read of a type that is not known",
            "  count shop/more.go:11: 1 write, 1 read | rows := []struct{ count int }{{count: 3}}",
            "shop/more.go",
            "  11 write Sum | rows := []struct{ count int }{{count: 3}}",
            "  12 read Sum | keys := map[string]int{strings.ToUpper(\"count\"): rows[0].count}",
            "  Order.count shop/order.go:7: 3 writes, 2 reads | count int",
            "shop/more.go",
            "  8 read Sum | total += o.count",
            "  10 write Sum | byName[\"a\"].count = 2",
            "shop/order.go",
            "  14 write Order.Add | func (o *Order) Add() { o.count++ }",
            "  15 write New | func New() Order { return Order{count: 1} }",
            "  16 read Total | func Total(o Order, d Desk) int { return o.count + d.count + o.ID }",
            "  Desk.count shop/order.go:12: 1 read | type Desk struct{ count int }",
            "shop/order.go",
            "  16 read Total | func Total(o Order, d Desk) int { return o.count + d.count + o.ID }",
            "shop/more.go (of a type that is not known)",
            "  13 read Sum | _ = lost().count",
        ],
        "{count}"
    );
    let one = ask(json!({ "name": "Desk.count" }));
    assert!(body(&one)[0].starts_with("property Desk.count; declared in 1 place; 1 read"), "{one}");
    // A field of an embedded struct is found through the struct that embeds it, and the embedded type is a field of its own name.
    let id = ask(json!({ "name": "ID" }));
    assert_eq!(body(&id)[..2], ["property ID; declared in 1 place; 1 read", "  Base.ID shop/order.go:3: 1 read | type Base struct{ ID int }"], "{id}");
    // `o.next[o.at](o)` is read by the grammar as a conversion to a type with a type argument.
    let at = ask(json!({ "name": "Order.at" }));
    assert!(body(&at).contains(&"  19 read Order.Run | o.next[o.at](o)"), "{at}");
    let _ = fs::remove_dir_all(dir);
}

/// Fields, record components and enum constants of Java, by the class that declares them (`rules/members/java.scm`).
#[test]
fn fields_of_java_are_answered_by_the_class_that_declares_them() {
    let dir = scratch("java-fields");
    committed(
        &dir,
        &[
            ("shop/Order.java", "package shop;\n\nimport static shop.Color.GREEN;\n\npublic class Order extends Base {\n    private int count;\n    Order next;\n    Color color = Color.RED;\n\n    void add(int by) {\n        count += by;\n        this.count++;\n        next.count = id;\n    }\n\n    int total(Desk desk, Order[] all) {\n        int count = 0;\n        for (Order one : all) {\n            count += one.count + desk.count;\n        }\n        return count + lost().count + all.length;\n    }\n\n    boolean green() {\n        switch (color) {\n            case RED:\n                return false;\n            default:\n                return color == GREEN;\n        }\n    }\n\n    Runnable later() {\n        return new Runnable() {\n            int count;\n\n            public void run() {\n                count++;\n                Order.this.count--;\n            }\n        };\n    }\n}\n"),
            ("shop/Base.java", "package shop;\n\npublic class Base {\n    protected int id;\n    private int seen;\n}\n"),
            ("away/Far.java", "package away;\n\nimport shop.Order;\n\nclass Far {\n    Order next;\n\n    Order made() {\n        return new Order() {\n            Order own() {\n                return next;\n            }\n        };\n    }\n}\n"),
            ("shop/Log.java", "package shop;\n\nclass Log {\n    private int seen;\n\n    class Entry extends Base {\n        int next() {\n            return seen++;\n        }\n    }\n\n    int kept(int kind) {\n        switch (kind) {\n            case 0:\n                int seen = 0;\n            default:\n                seen = 1;\n                return seen;\n        }\n    }\n\n    Base made(int seen) {\n        return new Base() {\n            int own() {\n                return seen;\n            }\n        };\n    }\n}\n"),
            ("shop/Color.java", "package shop;\n\npublic enum Color {\n    RED, GREEN\n}\n"),
            ("shop/Desk.java", "package shop;\n\nimport org.away.Thing;\n\nclass Desk extends Thing {\n    int count = 1;\n\n    int left(Thing thing) {\n        return size + thing.count;\n    }\n}\n\nrecord Point(int x, int y) {\n    Point {\n        if (x < 0) throw new IllegalArgumentException();\n    }\n\n    int sum() {\n        return x + this.y;\n    }\n}\n"),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let mut ask = |arguments: Value| client.find_settled(arguments);
    // Each class has its own places: a class without a name too. A local of the name is no field (`total`), a declaration that gives a value writes it,
    // and what is not known is counted apart (`lost` is defined nowhere), as is a field of a type outside the repository (`thing.count`).
    let count = ask(json!({ "name": "count" }));
    assert_eq!(
        body(&count),
        [
            "property count; declared in 3 places; 6 writes, 2 reads; 1 read of a type that is not known; 1 read on library types",
            "  Desk.count shop/Desk.java:6: 1 write, 1 read | int count = 1;",
            "shop/Desk.java",
            "  6 write Desk | int count = 1;",
            "shop/Order.java",
            "  19 read Order.total | count += one.count + desk.count;",
            "  Order.count shop/Order.java:6: 4 writes, 1 read | private int count;",
            "shop/Order.java",
            "  11 write Order.add | count += by;",
            "  12 write Order.add | this.count++;",
            "  13 write Order.add | next.count = id;",
            "  19 read Order.total | count += one.count + desk.count;",
            "  39 write later.run | Order.this.count--;",
            "  count shop/Order.java:35: 1 write | int count;",
            "shop/Order.java",
            "  38 write later.run | count++;",
            "shop/Order.java (of a type that is not known)",
            "  21 read Order.total | return count + lost().count + all.length;",
        ],
        "{count}"
    );
    let one = ask(json!({ "name": "Desk.count" }));
    assert!(body(&one)[0].starts_with("property Desk.count; declared in 1 place; 1 write, 1 read"), "{one}");
    // An inherited field is found through the class that inherits it, by a name written alone.
    let id = ask(json!({ "name": "id" }));
    assert_eq!(body(&id)[..2], ["property id; declared in 1 place; 1 read", "  Base.id shop/Base.java:4: 1 read | protected int id;"], "{id}");
    // A private field is not inherited: the name in a class that extends its class is the field of the class around, and in a class without a name the parameter around.
    // A local of one group of `case`s is that local in the groups after it (`kept`).
    let seen = ask(json!({ "name": "seen" }));
    assert_eq!(
        body(&seen),
        ["property seen; declared in 2 places; 1 write", "  Base.seen shop/Base.java:5: not used | private int seen;", "  Log.seen shop/Log.java:4: 1 write | private int seen;", "shop/Log.java", "  8 write Entry.next | return seen++;"],
        "{seen}"
    );
    // A field without an access modifier is not inherited outside its package: in `away` the name is the field of the class around.
    let far = ask(json!({ "name": "Far.next" }));
    assert_eq!(body(&far), ["property Far.next; declared in 1 place; 1 read", "  Far.next away/Far.java:6: 1 read | Order next;", "away/Far.java", "  11 read made.own | return next;"], "{far}");
    // An enum constant: selected from the enum, a `case` label of a switch on it, and a name a static import brings.
    let red = ask(json!({ "name": "RED" }));
    assert_eq!(body(&red)[..2], ["property RED; declared in 1 place; 2 reads", "  Color.RED shop/Color.java:4: 2 reads | RED, GREEN"], "{red}");
    assert!(body(&red).contains(&"  26 read Order.green | case RED:"), "{red}");
    let green = ask(json!({ "name": "GREEN" }));
    assert!(body(&green).contains(&"  29 read Order.green | return color == GREEN;"), "{green}");
    // A record component is a field of the record. In a compact constructor its name is the parameter.
    let x = ask(json!({ "name": "x" }));
    assert_eq!(body(&x), ["property x; declared in 1 place; 1 read", "  Point.x shop/Desk.java:13: 1 read | record Point(int x, int y) {", "shop/Desk.java", "  19 read Point.sum | return x + this.y;"], "{x}");
    // A class with an ancestor outside the repository may inherit the name: nothing is confirmed.
    let size = ask(json!({ "name": "size" }));
    assert_eq!(body(&size)[0], "property size; not declared by a type here; 1 read of a type that is not known", "{size}");
    let _ = fs::remove_dir_all(dir);
}

/// Fields of Rust structs, of variants written with braces and of unions (`rules/members/rust.scm`).
#[test]
fn fields_of_rust_are_answered_by_the_struct_that_declares_them() {
    let dir = scratch("rust-fields");
    committed(
        &dir,
        &[
            ("Cargo.toml", "[package]\nname = \"shop\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
            (
                "src/lib.rs",
                "mod more;\n\npub struct Order {\n    pub count: u32,\n    pub next: Vec<u32>,\n    pub run: fn(u32) -> u32,\n}\n\npub struct Desk {\n    pub count: u32,\n}\n\npub enum Step {\n    Wait { count: u32 },\n    Done,\n}\n\npub union Bits {\n    pub count: u32,\n    pub raw: [u8; 4],\n}\n\nimpl Order {\n    pub fn new(count: u32) -> Self {\n        Self { count, next: Vec::new(), run: |n| n }\n    }\n    pub fn add(&mut self) {\n        self.count += 1;\n    }\n    pub fn ran(&self) -> u32 {\n        (self.run)(self.count)\n    }\n}\n",
            ),
            (
                "src/more.rs",
                "use crate::{Bits, Desk, Order, Step};\nuse std::rc::Rc;\n\npub fn total(order: Rc<Order>, desk: &Desk, step: Step) -> u32 {\n    let Desk { count } = desk;\n    let waited = match step {\n        Step::Wait { count: n } => n,\n        Step::Done => 0,\n    };\n    assert_eq!(order.count, order.next.iter().count() as u32);\n    order.count + count + waited + lost().count\n}\n\npub fn bits() -> Bits {\n    Bits { count: 1 }\n}\n",
            ),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let mut ask = |arguments: Value| client.find_settled(arguments);
    // Each struct, variant and union has its own places: `Self { count, .. }` writes the field of the `impl`'s type, a pattern reads it, `Rc<Order>` is looked through, and a macro's arguments are read.
    // The method `count()` of an iterator is no field, and what `lost()` gives is not known (it is defined nowhere).
    let count = ask(json!({ "name": "count" }));
    assert_eq!(
        body(&count),
        [
            "property count; declared in 4 places; 3 writes, 5 reads; 1 read of a type that is not known",
            "  Order.count src/lib.rs:4: 2 writes, 3 reads | pub count: u32,",
            "src/lib.rs",
            "  25 write Order.new | Self { count, next: Vec::new(), run: |n| n }",
            "  28 write Order.add | self.count += 1;",
            "  31 read Order.ran | (self.run)(self.count)",
            "src/more.rs",
            "  10 read total | assert_eq!(order.count, order.next.iter().count() as u32);",
            "  11 read total | order.count + count + waited + lost().count",
            "  Desk.count src/lib.rs:10: 1 read | pub count: u32,",
            "src/more.rs",
            "  5 read total | let Desk { count } = desk;",
            "  Wait.count src/lib.rs:14: 1 read | Wait { count: u32 },",
            "src/more.rs",
            "  7 read total | Step::Wait { count: n } => n,",
            "  Bits.count src/lib.rs:19: 1 write | pub count: u32,",
            "src/more.rs",
            "  15 write bits | Bits { count: 1 }",
            "src/more.rs (of a type that is not known)",
            "  11 read total | order.count + count + waited + lost().count",
        ],
        "{count}"
    );
    let one = ask(json!({ "name": "Wait.count" }));
    assert!(body(&one)[0].starts_with("property Wait.count; declared in 1 place; 1 read"), "{one}");
    // A field that holds a function is called with parentheses around it.
    let run = ask(json!({ "name": "run" }));
    assert_eq!(body(&run)[..2], ["property run; declared in 1 place; 1 write, 1 call", "  Order.run src/lib.rs:6: 1 write, 1 call | pub run: fn(u32) -> u32,"], "{run}");
    assert!(body(&run).contains(&"  31 call Order.ran | (self.run)(self.count)"), "{run}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn fields_of_python_are_answered_by_the_class_that_declares_them() {
    let dir = scratch("fields-python");
    committed(
        &dir,
        &[
            ("shop/__init__.py", ""),
            (
                "shop/order.py",
                "from enum import Enum\n\n\nclass Status(Enum):\n    NEW = 1\n    PAID = 2\n\n\nclass Base:\n    status: Status = Status.NEW\n    __slots__ = (\"note\",)\n\n    def __init__(self):\n        self.count = 0\n\n    def reset(self):\n        self.count = 0\n\n\n\
                 class Order(Base):\n    def __init__(self):\n        super().__init__()\n        self.status = Status.PAID\n        self.count += 1\n\n    def total(self):\n        return self.count\n\n\nclass Desk:\n    def __init__(self):\n        self.count = 0\n",
            ),
            (
                "shop/more.py",
                "from . import order\nfrom .order import Desk, Order, Status\n\n\ndef sum_up(orders: list[Order], desk: Desk, lost):\n    total = desk.count\n    for one in orders:\n        total += one.count\n        one.count = 0\n        one.note = one.total()\n\
                 \x20   if lost.count:\n        total += 1\n    return total, Status.NEW, order.Status\n",
            ),
        ],
    );
    let mut client = Client::handshake(&dir, &[]);
    let mut ask = |arguments: Value| client.find_settled(arguments);
    // Each class has its own places. A class that writes no type declares the attribute where it first gives it a value, and a class below it that only sets it does not declare it again.
    let count = ask(json!({ "name": "count" }));
    assert_eq!(
        body(&count),
        [
            "property count; declared in 2 places; 5 writes, 3 reads; 1 read of a type that is not known",
            "  Desk.count shop/order.py:32: 1 write, 1 read | self.count = 0",
            "shop/order.py",
            "  32 write Desk.__init__ | self.count = 0",
            "shop/more.py",
            "  6 read sum_up | total = desk.count",
            "  Base.count shop/order.py:14: 4 writes, 2 reads | self.count = 0",
            "shop/more.py",
            "  8 read sum_up | total += one.count",
            "  9 write sum_up | one.count = 0",
            "shop/order.py",
            "  14 write Base.__init__ | self.count = 0",
            "  17 write Base.reset | self.count = 0",
            "  24 write Order.__init__ | self.count += 1",
            "  27 read Order.total | return self.count",
            "shop/more.py (of a type that is not known)",
            "  11 read sum_up | if lost.count:",
        ],
        "{count}"
    );
    let one = ask(json!({ "name": "Desk.count" }));
    assert!(body(&one)[0].starts_with("property Desk.count; declared in 1 place; 1 write, 1 read"), "{one}");
    // The class that writes a type declares it for the classes below, which write it.
    let status = ask(json!({ "name": "status" }));
    assert_eq!(body(&status)[..2], ["property status; declared in 1 place; 2 writes", "  Base.status shop/order.py:10: 2 writes | status: Status = Status.NEW"], "{status}");
    // A member of an enum is an attribute of its class, and a name of `__slots__` is declared there.
    let new = ask(json!({ "name": "NEW" }));
    assert_eq!(body(&new)[..2], ["property NEW; declared in 1 place; 1 write, 2 reads", "  Status.NEW shop/order.py:5: 1 write, 2 reads | NEW = 1"], "{new}");
    let note = ask(json!({ "name": "note" }));
    assert_eq!(body(&note)[..2], ["property note; declared in 1 place; 1 write", "  Base.note shop/order.py:11: 1 write | __slots__ = (\"note\",)"], "{note}");
    // A class reached through its module, and a method, are definitions: no attribute of that name is made up.
    let class = ask(json!({ "name": "Status", "show": "uses" }));
    assert!(!class.contains("property Status"), "{class}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_property_in_too_many_files_says_what_was_not_read() {
    let dir = scratch("many-files");
    let mut files = vec![("src/zone.ts".to_string(), "export class Zone { get ident() { return 1; } }\nexport const seen = (zone: Zone) => zone.ident;\n".to_string())];
    files.extend((0..3001).map(|at| (format!("src/f{at}.ts"), format!("export const f{at} = (any: any) => any.ident;\n"))));
    let files: Vec<(&str, &str)> = files.iter().map(|(path, text)| (path.as_str(), text.as_str())).collect();
    committed(&dir, &files);
    let mut client = Client::handshake(&dir, &[]);
    let known = client.find_settled(json!({ "name": "Zone.ident" }));
    assert!(known.contains("other uses: 1 read") && known.contains("2 more files have this name and were not read"), "{known}");
    let unknown = client.find_settled(json!({ "name": "Other.ident" }));
    assert!(unknown.contains("property Other.ident: no declaration in the files that were read") && unknown.contains("2 more files have this name and were not read"), "{unknown}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_parameter_is_added_everywhere_and_the_next_answer_shows_it() {
    let dir = scratch("change");
    repo(&dir, 3);
    let mut client = Client::handshake(&dir, &[]);
    let tools = client.request("tools/list", json!({}));
    let tool = &tools["result"]["tools"][1];
    assert_eq!((&tool["name"], &tool["annotations"]["readOnlyHint"]), (&json!("change_signature"), &json!(false)), "{tools}");
    // The first index may not be done: the server waits for it.
    let mut change = |arguments: Value| {
        let answer = client.request("tools/call", json!({ "name": "change_signature", "arguments": arguments }));
        (answer["error"].is_object() || answer["result"]["isError"] == true, answer.to_string())
    };
    for wrong in [json!({ "name": "target" }), json!({ "parameter": "a: number" }), json!({ "name": "target", "remove": true, "parameter": "a: number" }), json!({ "name": "target", "parameter": "a: number", "position": -1 })] {
        assert!(change(wrong.clone()).0, "{wrong}");
    }
    assert!(!fs::read_to_string(dir.join("src/lib.ts")).unwrap().contains("a: number"));
    let (failed, answer) = change(json!({ "name": "target", "file": "src/lib.ts", "parameter": "a: number", "argument": "7" }));
    assert!(!failed && answer.contains("changed 1 definition and 3 calls of target in 2 files") && answer.contains("complete:"), "{answer}");
    assert!(fs::read_to_string(dir.join("src/lib.ts")).unwrap().starts_with("export function target(a: number) {"));
    assert_eq!(fs::read_to_string(dir.join("src/app.ts")).unwrap().matches("target(7)").count(), 3);
    let began = Instant::now();
    while !client.find_settled(json!({ "name": "target" })).contains("target(7)") {
        assert!(began.elapsed() < WAIT, "the change was not indexed");
    }
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn code_nested_thousands_deep_is_indexed_and_answered() {
    let dir = scratch("deep");
    // Each of these takes one frame for each step in a function that calls itself: a chain of calls, calls in arguments, `else if`.
    // As deep as ended the server before, and no deeper: Rust at 800, TypeScript between 2,000 and 5,000. The time grows with the square of the depth.
    let nest = |depth: usize| ("m(".repeat(depth), ")".repeat(depth));
    let (chain, rust, nested, python, branches) = (".m()".repeat(1000), nest(1000), nest(5000), nest(2000), "if (m(a)) {} else ".repeat(5000));
    committed(&dir, &[
        ("Cargo.toml", "[package]\nname = \"deep\"\nversion = \"0.1.0\"\nedition = \"2021\"\n"),
        ("src/lib.rs", &format!("pub struct S;\nimpl S {{ pub fn m(self) -> S {{ self }} }}\npub fn chain() {{ S{chain}; }}\npub fn one(a: u8) -> u8 {{ a }}\npub fn nested() {{ {}1{}; }}\n", rust.0.replace("m(", "one("), rust.1)),
        ("a.ts", &format!("export function m(a: any) {{ return a }}\nexport const nested = {}1{}\nexport function branches(a: any) {{ {branches}{{}} }}\n", nested.0, nested.1)),
        ("a.py", &format!("def m(a):\n    return a\nx = {}1{}\n", python.0, python.1)),
    ]);
    let mut client = Client::handshake(&dir, &[]);
    // Calls on one line count once.
    for (file, name, lines) in [("src/lib.rs", "one", 1), ("src/lib.rs", "m", 1), ("a.ts", "m", 2), ("a.py", "m", 1)] {
        let (confirmed, unconfirmed) = totals(&client.find_settled(json!({ "name": name, "file": file, "source": false, "limit": 20 })));
        assert_eq!(confirmed + unconfirmed, lines, "{file}");
    }
    let _ = fs::remove_dir_all(dir);
}
