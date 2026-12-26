//! Refresh tests: a graph that applied edits equals the graph indexed from scratch in the same state.
//! Two snapshot tests that need no server are here too: an update that slips in after the snapshot check, and the match between snapshot ids and graphs.
use std::{
    collections::HashSet,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use galpi::{
    index::{Index, SETTLE, SHARE, Scan, adopt, default_db, fingerprint, place, reader, snapshot},
    query::{Pending, Request, Show, confirmed, find, render},
};
use rusqlite::Connection;
use serde_json::json;

/// A temporary folder per test. `repo` is the folder to index, and the index file is kept outside it.
struct Bench {
    dir: PathBuf,
    repo: PathBuf,
    fresh: usize,
    /// When the last `check` finished applying: the files whose calls still have to be judged again, and whether widening goes on to the files that go through them.
    /// A small file whose body alone changed is judged inside the refresh, so it is not left here.
    marked: Vec<(String, bool)>,
}

impl Bench {
    fn new(name: &str) -> Bench {
        let dir = std::env::temp_dir().join(format!("galpi-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("repo")).unwrap();
        let dir = fs::canonicalize(dir).unwrap();
        Bench { repo: dir.join("repo"), dir, fresh: 0, marked: Vec::new() }
    }

    fn write(&self, rel: &str, text: &str) -> PathBuf {
        write(&self.repo, rel, text)
    }

    fn open(&self) -> Index {
        let mut index = Index::open(&self.repo, &self.dir.join("kept.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        settle(&mut index);
        both_ways(&index, "first index");
        index
    }

    /// The graph of the current disk indexed from scratch.
    fn rebuilt(&mut self) -> Vec<String> {
        self.fresh += 1;
        rebuilt_at(&self.repo, &self.dir.join(format!("fresh-{}.sqlite", self.fresh)))
    }

    /// Checks that the graph that applied only the notified paths equals the re-indexed graph.
    fn check(&mut self, index: &mut Index, events: &[PathBuf], what: &str) -> galpi::index::Report {
        settle(index);
        let before = (fingerprint(index.db()).unwrap(), index.dump().unwrap());
        let report = index.sync(Scan::Paths(events)).unwrap();
        self.marked = marked(index);
        // Right after applying, files to judge again remain. The answers at that point must equal the answers after everything is judged.
        let unsettled = answers(index, what);
        settle(index);
        assert_eq!(unsettled, both_ways(index, what), "{what}: answers before judging again differ from answers after");
        let (got, want) = (index.dump().unwrap(), self.rebuilt());
        // If the fingerprints of the index state are equal the graphs are equal, and if the graph changed the fingerprint changed too.
        assert_eq!(before.0 != fingerprint(index.db()).unwrap(), before.1 != got, "{what}: fingerprint and graph changed separately: {report:?}");
        if got != want {
            let only = |a: &[String], b: &[String]| a.iter().filter(|line| !b.contains(line)).cloned().collect::<Vec<_>>().join("\n  ");
            panic!("{what}: graphs differ\nonly in the refreshed one:\n  {}\nonly in the re-indexed one:\n  {}", only(&got, &want), only(&want, &got));
        }
        assert!(!got.iter().any(|line| line.contains("!broken")), "{what}: broken link");
        report
    }
}

fn write(repo: &Path, rel: &str, text: &str) -> PathBuf {
    let path = repo.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

/// The graph of `root` indexed from scratch into `path`. The index file is deleted.
fn rebuilt_at(root: &Path, path: &Path) -> Vec<String> {
    let mut index = Index::open(root, path).unwrap();
    index.sync(Scan::Everything).unwrap();
    settle(&mut index);
    let lines = index.dump().unwrap();
    drop(index);
    remove_index(path);
    lines
}

/// The files whose calls still have to be judged again, and whether widening goes on to the files that go through them.
fn marked(index: &Index) -> Vec<(String, bool)> {
    let mut read = index.db().prepare("SELECT f.path, s.seed FROM stale s JOIN file f ON f.id = s.file ORDER BY 1").unwrap();
    read.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

/// Finishes the deferred judging of calls.
fn settle(index: &mut Index) {
    // Every other time, the files are split up and judged on different connections. What is recorded must be the same either way.
    static TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let share = if TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 2 == 0 { galpi::index::SHARE } else { 1 };
    while !index.settle(galpi::index::SETTLE, share).unwrap() {}
}

/// Every answer asked per definition. Judging calls on the spot starts anew with each page and each walk over callers, and that is most of what these tests cost.
/// So one definition in eight is paged through with a small limit and the others are asked for at once, and one in four has its callers' callers followed. `what` picks them: other ones at each step, the same ones each time a step asks.
fn answers(index: &Index, what: &str) -> Vec<String> {
    let turn = what.bytes().fold(0usize, |sum, byte| sum.wrapping_mul(31).wrapping_add(byte.into()));
    let db = index.db();
    let definitions: Vec<(String, String)> = db
        .prepare("SELECT DISTINCT f.path, s.name FROM symbol s JOIN file f ON f.id = s.file ORDER BY 1, 2")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    // Import cycles go through every import row.
    let cycles = Request { show: Show::Cycles, limit: 1000, ..Default::default() };
    let mut pages = vec![find(db, index.root(), &cycles, &Pending::default(), || {}).unwrap().to_string()];
    for (at, (file, name)) in definitions.into_iter().enumerate() {
        // Following callers of callers reads what was judged ahead in its own way.
        if turn.wrapping_add(at) % 4 == 1 {
            let request = Request { name: Some(name.clone()), file: Some(file.clone()), limit: 1000, show: Show::Impact, ..Default::default() };
            pages.push(find(db, index.root(), &request, &Pending::default(), || {}).unwrap().to_string());
        }
        let limit = if turn.wrapping_add(at) % 8 == 0 { 3 } else { 1000 };
        let mut cursor = None;
        loop {
            // The text search starts git, which takes longer than all else here. What it reads of the graph is judged ahead as well.
            let search = turn.wrapping_add(at) % 8 == 2;
            let request = Request { name: Some(name.clone()), file: Some(file.clone()), limit, search, cursor, source: true, snippets: true, ..Default::default() };
            let answer = find(db, index.root(), &request, &Pending::default(), || {}).unwrap();
            pages.push(answer.to_string());
            cursor = answer.get("cursor").map(|cursor| cursor.as_str().unwrap().to_string());
            if cursor.is_none() {
                break;
            }
        }
    }
    pages
}

/// Checks that answers reading what was judged at index time equal answers judged on the spot during the query. Called on a fully judged index.
/// While files to judge again remain, queries do not use what was judged ahead. Marking files makes that so: callers are then judged on the spot, and answers that follow calls judge the marked files.
fn both_ways(index: &Index, what: &str) -> Vec<String> {
    // While files to judge remain, calls are judged on the spot instead of reading what was judged ahead. That makes the comparison below compare like with like.
    let left: i64 = index.db().query_row("SELECT COUNT(*) FROM stale", [], |row| row.get(0)).unwrap();
    assert_eq!(left, 0, "{what}: files to judge remain after judging everything");
    let kept = answers(index, what);
    // Following calls judges 64 files on the spot at most (`ON_THE_SPOT`) and says so when more wait. 0 is no file: it marks where there is none.
    index.db().execute("INSERT INTO stale (file, seed) SELECT 0, 0 UNION ALL SELECT * FROM (SELECT id, 0 FROM file ORDER BY id LIMIT 64)", []).unwrap();
    let judged = answers(index, what);
    index.db().execute("DELETE FROM stale", []).unwrap();
    for (kept, judged) in kept.iter().zip(&judged) {
        assert_eq!(kept, judged, "{what}: answers judged ahead (left) differ from answers judged on the spot");
    }
    assert_eq!(kept.len(), judged.len(), "{what}: answer page counts differ");
    kept
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_graph_that_applied_set_edits_equals_the_reindexed_graph() {
    let mut bench = Bench::new("scripted");
    bench.write("tsconfig.json", r#"{ "compilerOptions": { "paths": { "@lib/*": ["./lib/*"] } } }"#);
    bench.write("lib/util.ts", "export function work() { return 1; }\nexport function rest() { return 2; }\n");
    bench.write("lib/index.ts", "export * from './util';\nexport { work as job } from './util';\n");
    bench.write("app/main.ts", "import { work, job } from '../lib';\nimport { rest } from '@lib/util';\nexport function main() { work(); job(); rest(); }\n");
    bench.write("app/side.ts", "import data from './data.json';\nimport { gone } from './later';\nexport const side = () => gone(data);\n");
    let mut index = bench.open();
    assert_eq!(index.dump().unwrap(), bench.rebuilt());

    let util = bench.write("lib/util.ts", "export function work() { return 10; }\nexport function rest() { return 2; }\n");
    let report = bench.check(&mut index, &[util.clone()], "body-only edit");
    assert_eq!((report.modified, report.relinked, report.structural), (1, 0, false));

    bench.write("lib/util.ts", "export function labor() { return 10; }\nexport function rest() { return 2; }\n");
    let report = bench.check(&mut index, &[util.clone()], "exported name changed");
    assert!(report.relinked > 0 && !report.structural, "files importing through a re-export are relinked too: {report:?}");

    bench.write("lib/util.ts", "export function work() { return 10; }\nexport function rest() { return 2; }\n");
    bench.check(&mut index, &[util.clone()], "name restored");

    let later = bench.write("app/later.ts", "export function gone(x: unknown) { return x; }\n");
    let report = bench.check(&mut index, &[later.clone()], "file added");
    assert_eq!((report.added, report.structural), (1, true));

    let data = bench.write("app/data.json", "{}");
    bench.check(&mut index, &[data.clone()], "unindexed file added");
    bench.write("app/data.json", "{ \"a\": 1 }");
    let report = bench.check(&mut index, &[data.clone()], "unindexed file edited");
    assert!(!report.structural && !report.changed, "an edit to an already applied file leaves the graph alone: {report:?}");
    fs::remove_file(&data).unwrap();
    bench.check(&mut index, &[data], "unindexed file deleted");

    // A component file is indexed like any other.
    let page = bench.write("app/page.vue", "<script>\nimport { work } from '../lib';\n</script>\n");
    assert!(bench.check(&mut index, &[page.clone()], "component added").structural);
    bench.write("app/page.vue", "<script>\nimport { work } from '../lib';\nwork();\n</script>\n<template><p @click=\"work()\" /></template>\n");
    assert!(bench.check(&mut index, &[page.clone()], "component edited").changed);
    fs::remove_file(&page).unwrap();
    assert_eq!(bench.check(&mut index, &[page], "component deleted").removed, 1);

    fs::remove_file(&later).unwrap();
    let report = bench.check(&mut index, &[later], "file deleted");
    assert_eq!(report.removed, 1);

    let moved = bench.repo.join("lib/tool.ts");
    fs::rename(&util, &moved).unwrap();
    bench.check(&mut index, &[util.clone(), moved.clone()], "file renamed");
    fs::rename(&moved, &util).unwrap();
    bench.check(&mut index, &[util, moved], "file name restored");

    let config = bench.write("tsconfig.json", r#"{ "compilerOptions": { "paths": { "@lib/*": ["./other/*"] } } }"#);
    bench.check(&mut index, &[config.clone()], "config path alias changed");
    bench.write("other/util.ts", "export function rest() { return 3; }\n");
    bench.check(&mut index, &[bench.repo.join("other")], "folder added");
    fs::rename(bench.repo.join("lib"), bench.repo.join("core")).unwrap();
    bench.check(&mut index, &[bench.repo.join("lib"), bench.repo.join("core")], "folder renamed");
    fs::remove_file(&config).unwrap();
    bench.check(&mut index, &[config], "config file deleted");

    // A new file imports its own name through a file that re-exports it. If the definition found when the new file was written is stale, this is wrong.
    let hub = bench.write("app/hub.ts", "export { late } from './late';\n");
    bench.check(&mut index, &[hub], "a file re-exporting a file that does not exist yet");
    let late = bench.write("app/late.ts", "import { late as again } from './hub';\nexport function late() { again(); }\n");
    bench.check(&mut index, &[late], "the file the re-export pointed to added");

    // When a folder is moved whole, unindexed files inside it get no notification of their own.
    let data = bench.write("app/data.json", "{}");
    bench.check(&mut index, &[data.clone()], "unindexed file added again");
    let (app, old) = (bench.repo.join("app"), bench.repo.join("old"));
    fs::rename(&app, &old).unwrap();
    bench.check(&mut index, &[app.clone(), old.clone()], "folder holding an unindexed file moved");
    fs::remove_file(old.join("data.json")).unwrap();
    bench.check(&mut index, &[old.join("data.json")], "that file deleted from the moved folder");
    fs::rename(&old, &app).unwrap();
    bench.check(&mut index, &[old, app], "folder moved back");
    bench.write("app/data.json", "{}");
    bench.check(&mut index, &[data], "that file added to the restored folder");

    let ignore = bench.write(".gitignore", "other/\n");
    let report = bench.check(&mut index, &[ignore], "folder added to the ignore list");
    assert_eq!(report.removed, 1);

    let broken = bench.write("app/main.ts", "export function main( {\n");
    bench.check(&mut index, &[broken.clone()], "syntax error");
    fs::write(&broken, [0xff, 0xfe, 0x00]).unwrap();
    bench.check(&mut index, &[broken], "file that cannot be read as text");

    // A full check fixes things even when notifications were missed.
    bench.write("app/missed.ts", "import { side } from './side';\nside();\n");
    index.sync(Scan::Everything).unwrap();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), bench.rebuilt());
    // If nothing changed, the graph snapshot stays too.
    assert!(!index.sync(Scan::Everything).unwrap().changed);
}

/// The lines that record judged calls depend not only on their own file but on other files read while following types. When such a file changes, calls in files that were not edited must be judged again.
#[test]
fn when_a_type_in_another_file_changes_calls_through_that_type_are_judged_again() {
    let mut bench = Bench::new("depends");
    let kind = bench.write("lib/kind.ts", "export class Kind {\n  run() {}\n}\n");
    bench.write("lib/other.ts", "export class Kind {\n  run() {}\n  stop() {}\n}\n");
    let barrel = bench.write("lib/index.ts", "export { Kind } from './kind';\n");
    let user = bench.write("app/use.ts", "import { Kind } from '../lib';\nexport function use(k: Kind) { k.run(); k.stop(); }\n");
    // On the same line and in the same enclosing definition, one call links as a member of the same file and one by following the declared type, to the same definition. They count as one site.
    bench.write("app/twice.ts", "export class Twice {\n  go() {}\n  both(t: Twice) { this.go(); t.go(); }\n}\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "run", "lib/kind.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "stop", "lib/other.ts"), ["app/use.ts:2 unconfirmed"]);
    assert_eq!(callers_of(&index, "go", "app/twice.ts"), ["app/twice.ts:3 confirmed"]);

    // Only the file that defines the type is edited. Calls in the file that declares that type go from unconfirmed to confirmed.
    fs::write(&kind, "export class Kind {\n  run() {}\n  stop() {}\n}\n").unwrap();
    bench.check(&mut index, &[kind.clone()], "member added to the type");
    assert_eq!(callers_of(&index, "stop", "lib/kind.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "stop", "lib/other.ts"), [] as [&str; 0]);

    // Point the re-exporting file at another definition. The calling file only imports through that file, and only where the imported name is defined changes.
    fs::write(&barrel, "export { Kind } from './other';\n").unwrap();
    bench.check(&mut index, &[barrel.clone()], "re-export target changed");
    assert_eq!(callers_of(&index, "run", "lib/other.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "run", "lib/kind.ts"), [] as [&str; 0]);

    // The file that defines the type goes away. Calls through that type are unconfirmed again.
    fs::remove_file(bench.repo.join("lib/other.ts")).unwrap();
    bench.check(&mut index, &[bench.repo.join("lib/other.ts")], "file defining the type deleted");
    assert_eq!(callers_of(&index, "run", "lib/kind.ts"), ["app/use.ts:2 unconfirmed"]);

    // When the calling file goes away, its judged lines go too.
    fs::remove_file(&user).unwrap();
    bench.check(&mut index, &[user], "calling file deleted");
    assert_eq!(callers_of(&index, "run", "lib/kind.ts"), [] as [&str; 0]);
}

/// "file:line kinds" of every use that is not a call.
fn uses_of(index: &Index, name: &str, file: &str) -> Vec<String> {
    let request = Request { name: Some(name.to_string()), file: Some(file.to_string()), limit: 50, show: Show::Uses, ..Default::default() };
    let answer = find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap();
    let (mut path, mut uses) = ("", Vec::new());
    for line in answer["lines"].as_array().unwrap_or_else(|| panic!("no other uses: {answer}")).iter().skip(1).map(|line| line.as_str().unwrap()) {
        match line.strip_prefix("  ") {
            Some(used) => uses.push(format!("{path}:{}", used.splitn(3, ' ').take(2).collect::<Vec<_>>().join(" "))),
            None => path = line,
        }
    }
    uses
}

/// The file that uses the name is never edited: what it means changes in another file.
#[test]
fn uses_that_are_not_calls_follow_a_definition_that_moves_to_another_file() {
    let mut bench = Bench::new("uses-move");
    let barrel = bench.write("ts/index.ts", "export { LIMIT, Shape } from './a';\n");
    bench.write("ts/a.ts", "export const LIMIT = 1;\nexport interface Shape {}\n");
    bench.write("ts/b.ts", "export const LIMIT = 2;\nexport interface Shape {}\n");
    bench.write("ts/use.ts", "import { LIMIT, type Shape } from './index';\nexport const most = LIMIT;\nexport class Circle implements Shape {}\n");
    bench.write("go.mod", "module example.com/app\n");
    let go = [bench.write("base/a.go", "package base\n\nconst Limit = 1\n"), bench.write("base/b.go", "package base\n")];
    bench.write("use.go", "package app\n\nimport \"example.com/app/base\"\n\nvar most = base.Limit\n");
    bench.write("base/use.go", "package base\n\nvar most = Limit\n");
    let java = [bench.write("java/base/A.java", "package base;\n\npublic interface Shape {}\n"), bench.write("java/base/B.java", "package base;\n")];
    bench.write("java/base/Circle.java", "package base;\n\nclass Circle implements Shape {}\n");
    let mut index = bench.open();
    assert_eq!(uses_of(&index, "LIMIT", "ts/a.ts"), ["ts/index.ts:1 export", "ts/use.ts:1 import", "ts/use.ts:2 read"]);
    assert_eq!(uses_of(&index, "LIMIT", "ts/b.ts"), [] as [&str; 0]);
    assert_eq!(uses_of(&index, "Limit", "base/a.go"), ["base/use.go:3 read", "use.go:5 read"]);
    assert_eq!(uses_of(&index, "Shape", "java/base/A.java"), ["java/base/Circle.java:3 implements"]);

    fs::write(&barrel, "export { LIMIT, Shape } from './b';\n").unwrap();
    bench.check(&mut index, &[barrel], "re-export target changed");
    assert_eq!(uses_of(&index, "Shape", "ts/b.ts"), ["ts/index.ts:1 export", "ts/use.ts:1 import", "ts/use.ts:3 implements"]);
    assert_eq!(uses_of(&index, "LIMIT", "ts/a.ts"), [] as [&str; 0]);

    fs::write(&go[0], "package base\n").unwrap();
    fs::write(&go[1], "package base\n\nconst Limit = 1\n").unwrap();
    fs::write(&java[0], "package base;\n").unwrap();
    fs::write(&java[1], "package base;\n\npublic interface Shape {}\n").unwrap();
    bench.check(&mut index, &[&go[..], &java[..]].concat(), "definitions moved within a package");
    assert_eq!(uses_of(&index, "Limit", "base/b.go"), ["base/use.go:3 read", "use.go:5 read"]);
    assert_eq!(uses_of(&index, "Shape", "java/base/B.java"), ["java/base/Circle.java:3 implements"]);
}

/// What a definition extends, implements and overrides and what does so to it: "word: path name", one step away.
fn kin_of(index: &Index, name: &str, file: &str) -> Vec<String> {
    let request = Request { name: Some(name.to_string()), file: Some(file.to_string()), limit: 100, show: Show::Hierarchy, snippets: false, ..Default::default() };
    let answer = find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap();
    let (mut word, mut path, mut kin) = (String::new(), "", Vec::new());
    for line in answer["lines"].as_array().map_or(&[][..], |lines| lines).iter().skip(1).map(|line| line.as_str().unwrap()) {
        match line.strip_prefix("  ").map(|of| of.split_once(':').unwrap_or((of, ""))) {
            Some((file, of)) => {
                path = if file.is_empty() { path } else { file };
                kin.push(format!("{word}: {path} {}", of.split(' ').skip(1).collect::<Vec<_>>().join(" ")).trim_end().to_string());
            }
            None => word = line.to_string(),
        }
    }
    kin
}

/// The file with the class is never edited: what its ancestors are, and with them what its methods override, changes in other files.
#[test]
fn ancestors_and_overrides_follow_an_edit_of_another_file() {
    let mut bench = Bench::new("kin-move");
    let shape = |value: &str| format!("export interface Shape {{ area(): {value} }}\n");
    let ts = bench.write("ts/index.ts", "export { Shape } from './a';\n");
    bench.write("ts/a.ts", &shape("number"));
    bench.write("ts/b.ts", &shape("string"));
    bench.write("ts/circle.ts", "import { Shape } from './index';\nexport class Circle implements Shape { area(): any { return 1; } }\nexport const other = class extends Circle { area() { return 2; } };\n");
    bench.write("ts/use.ts", "import { Shape } from './b';\nexport function use(shape: Shape) { return shape.area(); }\n");
    let python = bench.write("pkg/__init__.py", "from .a import Shape\n");
    let class = "class Shape:\n    def area(self):\n        pass\n";
    bench.write("pkg/a.py", class);
    bench.write("pkg/b.py", class);
    bench.write("circle.py", "from pkg import Shape\n\n\nclass Circle(Shape):\n    def area(self):\n        pass\n");
    let java = [bench.write("java/p/A.java", "package p;\npublic interface Shape { int area(); }\n"), bench.write("java/p/B.java", "package p;\n")];
    bench.write("java/p/Circle.java", "package p;\nclass Circle implements Shape { public int area() { return 1; } }\n");
    bench.write("Cargo.toml", "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let rust = bench.write("src/lib.rs", "pub mod a;\npub mod b;\npub mod circle;\npub use a::Shape;\n");
    bench.write("src/a.rs", "pub trait Shape { fn area(&self) -> u8; }\n");
    bench.write("src/b.rs", "pub trait Shape { fn area(&self) -> u8; }\n");
    bench.write("src/circle.rs", "use crate::Shape;\npub struct Circle;\nimpl Shape for Circle { fn area(&self) -> u8 { 1 } }\n");
    bench.write("go.mod", "module example.com/app\n");
    let go = [bench.write("api/api.go", "package api\n\ntype Shape interface{ Area(by int) int }\n"), bench.write("srv/more.go", "package srv\n")];
    bench.write("srv/srv.go", "package srv\n\ntype Circle struct{}\n\nfunc (c *Circle) Area(by int) int { return 1 }\n");
    let mut index = bench.open();
    for (name, file, of) in [("Circle", "ts/circle.ts", "ts/a.ts Shape"), ("Circle", "circle.py", "pkg/a.py Shape"), ("Circle", "java/p/Circle.java", "java/p/A.java Shape"), ("Circle", "src/circle.rs", "src/a.rs Shape"), ("Circle", "srv/srv.go", "api/api.go Shape")] {
        assert!(kin_of(&index, name, file)[0].ends_with(of), "{file}: {:?}", kin_of(&index, name, file));
    }
    assert_eq!(kin_of(&index, "area", "ts/a.ts"), ["implemented by: ts/circle.ts Circle.area", "implemented by: ts/circle.ts other.area"]);
    assert_eq!(kin_of(&index, "area", "ts/b.ts"), [] as [&str; 0]);
    assert_eq!(kin_of(&index, "area", "circle.py"), ["overrides: pkg/a.py Shape.area"]);
    assert_eq!(kin_of(&index, "Area", "api/api.go"), ["implemented by: srv/srv.go Circle.Area"]);

    fs::write(&ts, "export { Shape } from './b';\n").unwrap();
    fs::write(&python, "from .b import Shape\n").unwrap();
    fs::write(&java[0], "package p;\n").unwrap();
    fs::write(&java[1], "package p;\npublic interface Shape { int area(); }\n").unwrap();
    fs::write(&rust, "pub mod a;\npub mod b;\npub mod circle;\npub use b::Shape;\n").unwrap();
    // Another method to have, in the package of the type and not in its file.
    fs::write(&go[0], "package api\n\ntype Shape interface{ Area(by int) int; Name() string }\n").unwrap();
    bench.check(&mut index, &[&[ts, python, rust][..], &java[..], &go[..1]].concat(), "ancestors moved to other files");
    for (file, of) in [("ts/circle.ts", "ts/b.ts Shape"), ("circle.py", "pkg/b.py Shape"), ("java/p/Circle.java", "java/p/B.java Shape"), ("src/circle.rs", "src/b.rs Shape")] {
        assert!(kin_of(&index, "Circle", file)[0].ends_with(of), "{file}: {:?}", kin_of(&index, "Circle", file));
    }
    assert_eq!(kin_of(&index, "area", "ts/a.ts"), [] as [&str; 0]);
    assert_eq!(kin_of(&index, "area", "ts/b.ts"), ["implemented by: ts/circle.ts Circle.area", "implemented by: ts/circle.ts other.area"]);
    assert_eq!(kin_of(&index, "area", "java/p/Circle.java"), ["implements: java/p/B.java Shape.area"]);
    assert_eq!(kin_of(&index, "area", "src/b.rs"), ["implemented by: src/circle.rs Circle.area"]);
    assert_eq!(kin_of(&index, "Circle", "srv/srv.go"), [] as [&str; 0]);

    fs::write(&go[1], "package srv\n\nfunc (c *Circle) Name() string { return \"\" }\n").unwrap();
    bench.check(&mut index, &go[1..], "a method added in another file of the package");
    assert_eq!(kin_of(&index, "Circle", "srv/srv.go"), ["implements: api/api.go Shape"]);
}

/// A file whose body alone changed has only its own calls judged again. With few calls it is judged inside the refresh, and no files to judge again remain when the refresh ends.
/// Other files are judged again only when they reach a name whose meaning changed (`readers` in index.rs).
/// Whether the others can be skipped is checked by the graph equalling the re-indexed graph (`check`). Whether they were skipped is checked by the marks left when the refresh ends.
#[test]
fn when_lines_other_files_read_are_unchanged_only_the_edited_file_is_judged_again() {
    let mut bench = Bench::new("narrow");
    bench.write("lib/a.ts", "export class Base { run() {} }\n");
    bench.write("lib/b.ts", "export class Base { stop() {} }\n");
    let pick = bench.write("lib/pick.ts", "export { Base } from './a';\n");
    let class = "export class Mid extends Base { own(): Mid { return this; } }\nexport function make(): Mid { return new Mid(); }\n";
    let mid = bench.write("lib/mid.ts", &format!("import {{ Base }} from './pick';\n{class}"));
    bench.write("app/use.ts", "import { Mid, make } from '../lib/mid';\nexport function use(m: Mid) { m.run(); m.stop(); m.own().run(); make().own(); }\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "run", "lib/a.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "stop", "lib/b.ts"), ["app/use.ts:2 unconfirmed"]);

    // Shift lines, edit a method body, and add a function that is not exported. The lines other files read stay the same.
    let body = "export class Mid extends Base { own(): Mid { helper(); return this; } }\nexport function make(): Mid { return new Mid(); }\nfunction helper() { make().own(); }\n";
    fs::write(&mid, format!("// moved\nimport {{ Base }} from './pick';\n{body}")).unwrap();
    bench.check(&mut index, &[mid.clone()], "body-only edit");
    assert_eq!(bench.marked, [], "a small body-only file is judged inside the refresh");
    assert_eq!(callers_of(&index, "own", "lib/mid.ts"), ["app/use.ts:2 confirmed", "lib/mid.ts:5 confirmed"]);

    // Import a new name used only in bodies. Another file's walk resolves through this file's imports only the type names declared in this file.
    fs::write(&mid, format!("import {{ Base }} from './pick';\nimport {{ Base as Other }} from './b';\n{body}function more() {{ new Other().stop(); }}\n")).unwrap();
    bench.check(&mut index, &[mid.clone()], "name used only in bodies imported");
    assert_eq!(bench.marked, []);
    assert_eq!(callers_of(&index, "stop", "lib/b.ts"), ["lib/mid.ts:6 confirmed", "app/use.ts:2 unconfirmed"]);

    // Even when only bodies changed, go on to other files if in the same refresh a type name declared in that file links to another definition.
    // An ancestor imported through a re-exporting file becomes another file's. The calling file imports that ancestor directly from neither of the two edited files.
    fs::write(&pick, "export { Base } from './b';\n").unwrap();
    fs::write(&mid, format!("// moved\nimport {{ Base }} from './pick';\n{class}")).unwrap();
    bench.check(&mut index, &[pick.clone(), mid.clone()], "ancestor of a body-only file changed in the same refresh");
    let own = |paths: &[&str]| paths.iter().map(|path| (path.to_string(), false)).collect::<Vec<_>>();
    assert_eq!(bench.marked, own(&["app/use.ts", "lib/mid.ts", "lib/pick.ts"]));
    assert_eq!(callers_of(&index, "stop", "lib/b.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "run", "lib/a.ts"), ["app/use.ts:2 unconfirmed"]);

    // A file with many calls is not judged inside the refresh even when only its body changed, so judging does not use up the refresh's time. Only that file is marked and judged later.
    // Put the calls on one line. Answers count one site per line, so the query's page count does not grow.
    let many = |extra: &str| format!("import {{ Mid }} from './mid';\nexport function big(m: Mid) {{\n  {}\n{extra}}}\n", "m.own(); ".repeat(galpi::index::SETTLE + 1));
    let big = bench.write("lib/big.ts", &many(""));
    bench.check(&mut index, &[big.clone()], "file with many calls added");
    fs::write(&big, many("  m.own().own();\n")).unwrap();
    bench.check(&mut index, &[big.clone()], "body-only edit of the file with many calls");
    assert_eq!(bench.marked, [("lib/big.ts".to_string(), false)]);

    // While deferred work remains, even a body-only edit of a small file is not judged inside the refresh, because the remaining work would then be judged inside the refresh too.
    fs::write(&big, many("")).unwrap();
    index.sync(Scan::Paths(&[big.clone()])).unwrap();
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{class}")).unwrap();
    index.sync(Scan::Paths(&[mid.clone()])).unwrap();
    assert_eq!(marked(&index), [("lib/big.ts".to_string(), false), ("lib/mid.ts".to_string(), false)]);
    bench.check(&mut index, &[], "deferred work judged");

    // If an edit other files read (changing an ancestor) has not been judged yet and the body of the same file changes again, those files stay marked.
    let no_base = class.replace(" extends Base", "");
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{no_base}")).unwrap();
    index.sync(Scan::Paths(&[mid.clone()])).unwrap();
    fs::write(&mid, format!("// moved\nimport {{ Base }} from './pick';\n{no_base}")).unwrap();
    index.sync(Scan::Paths(&[mid.clone()])).unwrap();
    assert_eq!(marked(&index), own(&["app/use.ts", "lib/big.ts", "lib/mid.ts"]));
    bench.check(&mut index, &[], "body-only edit with other files still marked");
    // Restore `extends Base` and add a member.
    let wider = class.replace("own()", "stop() {} own()");
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{wider}")).unwrap();
    bench.check(&mut index, &[mid.clone()], "member added");
    assert_eq!(callers_of(&index, "stop", "lib/mid.ts"), ["app/use.ts:2 confirmed"]);

    // Removing a called name from the body also removes the unconfirmed lines recorded under that name.
    // Judged unconfirmed lines are found by the names the file calls, so when the file is rewritten they must be removed before its calls are.
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{wider}function lost(x) {{ x.vanish(); }}\n")).unwrap();
    bench.check(&mut index, &[mid.clone()], "unconfirmed call added");
    assert!(index.dump().unwrap().iter().any(|line| line.starts_with("'loose'") && line.contains("vanish")), "no line recorded as unconfirmed");
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{wider}function lost(x) {{}}\n")).unwrap();
    bench.check(&mut index, &[mid.clone()], "unconfirmed call removed");
    assert_eq!(bench.marked, []);
}

/// Change the lines other files read one at a time. If such a line is left out of the fingerprint, the edit is taken as body-only and skipped, and the judged lines of the unedited file go stale.
/// Each case also checks that the judged lines of the unedited file (app/use.ts) really change. A case where they do not would test nothing.
#[test]
fn when_any_line_other_files_read_changes_files_going_through_it_are_judged_again() {
    let mut bench = Bench::new("widen");
    bench.write("lib/a.ts", "export class Base { run() {} }\n");
    bench.write("lib/b.ts", "export class Base { stop() {} }\n");
    let pick = bench.write("lib/pick.ts", "export { Base } from './a';\n");
    // One walk step per line: a member's return type, an exported function's return type, a static member, a declared property, an ancestor, a function returning its first argument, an imported variable, whether a member exists, a type exported under another name.
    bench.write(
        "app/use.ts",
        "import { Mid, make, same, k, I } from '../lib/mid';\n\
         export function use(m: Mid, i: I) {\n\
           m.own().only();\n\
           make().only();\n\
           Mid.of().only();\n\
           m.p.only();\n\
           m.run();\n\
           same(m).only();\n\
           k.only();\n\
           m.stop();\n\
           make().run();\n\
           i.run();\n\
         }\n",
    );
    // The type name Base appears only in declared types (ancestor, variable).
    const WHOLE: &str = "import { Base } from './pick';\n\
        export class Mid extends Base { p: Mid; only() {} own(): Mid { return this; } static of(): Mid { return new Mid(); } }\n\
        export function make(): Mid { return new Mid(); }\nexport function same<T>(o: T): T { return o; }\nexport const k: Base = new Base();\n\
        interface Ia { run(): void }\ninterface Ib { stop(): void }\nexport { Ia as I };\n";
    // A file where the type name Base appears only in return types.
    const RETURNS: &str = "import { Base } from './pick';\nexport class Mid { only() {} }\nexport function make(): Base { return null!; }\n\
        export function same<T>(o: T): T { return o; }\nexport const k = 1;\nexport interface I { run(): void }\n";
    let mid = bench.write("lib/mid.ts", WHOLE);
    let mut index = bench.open();
    // The judged lines for the calls of app/use.ts.
    let leaning = |index: &Index| -> Vec<String> { index.dump().unwrap().into_iter().filter(|line| (line.starts_with("'tied'") || line.starts_with("'loose'")) && line.contains("'app/use.ts'")).collect() };

    let read = [("app/use.ts".to_string(), false), ("lib/mid.ts".to_string(), false)];
    // (what changes, text to replace, replacement text). Only one place changes.
    let one_line = [
        ("member return type", "own(): Mid", "own(): Base"),
        ("exported function return type", "make(): Mid", "make(): Base"),
        ("static member return type", "static of(): Mid", "static of(): Base"),
        ("whether a static member exists", " static of(): Mid { return new Mid(); }", ""),
        ("declared property type", "p: Mid", "p: Base"),
        ("ancestor", " extends Base", ""),
        ("whether a member exists", "only() {}", "only() {} stop() {}"),
        ("whether it returns the first argument's type", "same<T>(o: T): T", "same<T>(n: number, o: T): T"),
        ("declared type of a top-level variable", "k: Base = new Base()", "k: Mid = new Mid()"),
        ("name in this file an export points to", "export { Ia as I }", "export { Ib as I }"),
    ];
    for (what, from, to) in one_line {
        assert_eq!(WHOLE.matches(from).count(), 1, "{what}");
        fs::write(&mid, WHOLE).unwrap();
        bench.check(&mut index, &[mid.clone()], &format!("{what}: before the edit"));
        let before = leaning(&index);
        fs::write(&mid, WHOLE.replace(from, to)).unwrap();
        bench.check(&mut index, &[mid.clone()], what);
        assert_eq!(bench.marked, read, "{what}");
        assert_ne!(leaning(&index), before, "{what}: judged lines of the unedited file did not change");
    }

    // Only bodies changed, but in the same refresh a type name declared in that file links to another definition. The name appears in only one of declared types and return types.
    for (what, text) in [("name in a declared type", WHOLE), ("name in a return type", RETURNS)] {
        fs::write(&pick, "export { Base } from './a';\n").unwrap();
        fs::write(&mid, text).unwrap();
        bench.check(&mut index, &[pick.clone(), mid.clone()], &format!("{what}: before the edit"));
        let before = leaning(&index);
        fs::write(&pick, "export { Base } from './b';\n").unwrap();
        fs::write(&mid, format!("{text}function extra() {{}}\n")).unwrap();
        bench.check(&mut index, &[pick.clone(), mid.clone()], what);
        assert_eq!(bench.marked, [&read[..], &[("lib/pick.ts".to_string(), false)]].concat(), "{what}");
        assert_ne!(leaning(&index), before, "{what}: judged lines of the unedited file did not change");
        // With the same content, a body-only edit judges only that file again.
        fs::write(&mid, format!("// moved\n{text}function extra() {{ make(); }}\n")).unwrap();
        bench.check(&mut index, &[mid.clone()], &format!("{what}: body only"));
        assert_eq!(bench.marked, [], "{what}: body only");
    }
}

/// A TypeScript name that changed is followed name by name: through names of its file that mention it, and through imports of those. Files importing another name of an edited file are left alone.
#[test]
fn typescript_files_are_judged_again_only_when_they_reach_a_name_that_changed() {
    let mut bench = Bench::new("reach");
    bench.write("lib/a.ts", "export class A { run() {} }\n");
    bench.write("lib/b.ts", "export class B { run() {} }\n");
    let source = "import { A } from './a';\nimport { B } from './b';\nexport class One { a = new A(); }\nexport class Two { b = new B(); }\nexport function two() { return new Two(); }\n";
    let both = bench.write("lib/both.ts", source);
    bench.write("lib/index.ts", "export * from './both';\n");
    bench.write("lib/more.ts", "import { One, two } from '.';\nexport const far = () => two().b;\nexport const near = () => new One().a;\n");
    bench.write("app/one.ts", "import { One } from '../lib';\nnew One().a.run();\n");
    bench.write("app/two.ts", "import { Two } from '../lib/both';\nnew Two().b.run();\n");
    bench.write("app/far.ts", "import { far } from '../lib/more';\nfar().run();\n");
    bench.write("app/near.ts", "import { near } from '../lib/more';\nnear().run();\n");
    bench.write("app/whole.ts", "import * as lib from '../lib/both';\nlib.two().b.run();\n");
    bench.write("app/late.ts", "export async function late() {\n  const { far } = await import('../lib/more');\n  far().run();\n}\n");
    let mut index = bench.open();
    let through_two = ["app/far.ts:2 confirmed", "app/late.ts:3 confirmed", "app/two.ts:2 confirmed", "app/whole.ts:2 confirmed"];
    assert_eq!(callers_of(&index, "run", "lib/b.ts"), through_two);
    assert_eq!(callers_of(&index, "run", "lib/a.ts"), ["app/near.ts:2 confirmed", "app/one.ts:2 confirmed"]);

    fs::write(&both, source.replace("b = new B()", "b = new A()")).unwrap();
    bench.check(&mut index, &[both.clone()], "type of a field no one wrote down");
    let marked = |bench: &Bench| bench.marked.iter().map(|(path, _)| path.clone()).collect::<Vec<_>>();
    assert_eq!(marked(&bench), ["app/far.ts", "app/late.ts", "app/two.ts", "app/whole.ts", "lib/both.ts", "lib/more.ts"]);
    assert_eq!(callers_of(&index, "run", "lib/b.ts"), [] as [&str; 0]);
    assert_eq!(callers_of(&index, "run", "lib/a.ts").len(), 6);

    // Only a file importing the whole file can reach a name no one imports. One that is not exported is out of reach.
    let source = source.replace("b = new B()", "b = new A()");
    fs::write(&both, format!("{source}export function three() {{ return new One(); }}\n")).unwrap();
    bench.check(&mut index, &[both.clone()], "exported function added");
    assert_eq!(marked(&bench), ["app/whole.ts", "lib/both.ts"]);
    fs::write(&both, format!("{source}function three() {{ return new One(); }}\n")).unwrap();
    bench.check(&mut index, &[both.clone()], "function no longer exported");
    fs::write(&both, format!("{source}function three() {{ return new Two(); }}\n")).unwrap();
    bench.check(&mut index, &[both], "function of the file itself changed");
    assert_eq!(marked(&bench), [] as [&str; 0]);
}

#[test]
fn in_python_the_files_whose_calls_write_the_name_of_what_changed_are_judged_again() {
    let mut bench = Bench::new("widen-py");
    bench.write("lib/__init__.py", "");
    bench.write("lib/a.py", "class A:\n    def run(self): ...\n    def both(self): ...\n");
    bench.write("lib/b.py", "class B:\n    def run(self): ...\n    def both(self): ...\n");
    bench.write("lib/rules.py", "from typing import Protocol, overload\nfrom .a import A\nfrom .b import B\nclass Closing(Protocol):\n    def close(self): ...\n@overload\ndef pick(x: Closing) -> A: ...\n@overload\ndef pick(x: object) -> B: ...\ndef pick(x): ...\n");
    const WHOLE: &str = "from typing import NamedTuple\nfrom .a import A\nfrom .b import B\nclass Mid(A, B):\n    made = A\n    def __init__(self, x: A): self.kept = x\n    def __enter__(self): return self\n    def held(self): return self.kept\n\
         \x20   def close(self): ...\nclass Pair(NamedTuple):\n    one: A\n    two: B\ndef give(): return Pair(A(), B())\ndef turn():\n    global late\n    late = A()\nif True:\n    hub = A()\n";
    let mid = bench.write("lib/mid.py", WHOLE);
    // Each reads one thing of lib/mid.py, by a name of its own or through what another file makes of it.
    bench.write("app/between.py", "from lib.mid import Mid, give as given, hub as centre\nimport lib.mid as mid\ndef passed(m: Mid): return m.held()\ndef first():\n    one, two = given()\n    return one\n");
    let users = [
        ("app/order.py", "from lib.mid import Mid\ndef use(m: Mid):\n    m.both()\n"),
        ("app/entered.py", "from lib.mid import Mid\ndef use(m: Mid):\n    with m as held:\n        held.run()\n"),
        ("app/field.py", "from lib.mid import Mid\ndef use(m: Mid):\n    m.made().run()\n"),
        ("app/given.py", "from app.between import passed\nfrom lib.mid import Mid\ndef use(m: Mid):\n    passed(m).run()\n"),
        ("app/place.py", "from app.between import first\ndef use():\n    first().run()\n"),
        ("app/asked.py", "from lib.mid import Mid\nfrom lib.rules import pick\ndef use(m: Mid):\n    pick(m).run()\n"),
        ("app/module.py", "import lib.mid\nlib.mid.late.run()\n"),
        ("app/centre.py", "from app.between import centre as c\nc.run()\n"),
        ("app/idle.py", "from lib.a import A\nfrom lib.mid import Mid\ndef use(a: A):\n    a.run()\n"),
    ];
    for (path, text) in users {
        bench.write(path, text);
    }
    let mut index = bench.open();
    let leaning = |index: &Index, path: &str| -> Vec<String> { index.dump().unwrap().into_iter().filter(|line| (line.starts_with("'tied'") || line.starts_with("'loose'")) && line.contains(&format!("'{path}'"))).collect() };
    for (path, _) in &users[..8] {
        assert!(leaning(&index, path).iter().any(|line| line.starts_with("'tied'")), "{path}: {:?}", leaning(&index, path));
    }
    let edits: [(&str, &str, &str, &[&str]); 8] = [
        ("order of the written parents", "class Mid(A, B)", "class Mid(B, A)", &["app/order.py"]),
        ("what `with` calls", "def __enter__(self): return self", "def __enter__(self): return B()", &["app/entered.py"]),
        ("a field holding a class", "made = A", "made = B", &["app/field.py"]),
        ("the type of a parameter a field is set to, which a method returns, which a function of another file returns", "x: A", "x: B", &["app/given.py"]),
        ("a place of a named tuple, which another file takes apart", "one: A", "one: B", &["app/place.py"]),
        ("a member a protocol asks for", "    def close(self): ...", "    def shut(self): ...", &["app/asked.py"]),
        ("what a function sets a global name to", "late = A()", "late = B()", &["app/module.py"]),
        ("a variable another file gives another name", "hub = A()", "hub = B()", &["app/centre.py"]),
    ];
    for (what, from, to, moved) in edits {
        assert_eq!(WHOLE.matches(from).count(), 1, "{what}");
        fs::write(&mid, WHOLE).unwrap();
        bench.check(&mut index, &[mid.clone()], &format!("{what}: before the edit"));
        let before: Vec<_> = moved.iter().map(|path| leaning(&index, path)).collect();
        fs::write(&mid, WHOLE.replace(from, to)).unwrap();
        bench.check(&mut index, &[mid.clone()], what);
        let marked: Vec<&str> = bench.marked.iter().map(|(path, _)| path.as_str()).collect();
        for (path, before) in moved.iter().zip(before) {
            assert_ne!(leaning(&index, path), before, "{what}: judged lines of {path} did not change");
            assert!(marked.contains(path), "{what}: {marked:?}");
        }
        assert!(!marked.contains(&"app/idle.py"), "{what}: {marked:?}");
    }
    // An edit that changes no value judges only that file again.
    fs::write(&mid, WHOLE).unwrap();
    bench.check(&mut index, &[mid.clone()], "body only: before the edit");
    fs::write(&mid, format!("# moved\n{WHOLE}    hub.both()\n")).unwrap();
    bench.check(&mut index, &[mid.clone()], "body only");
    assert_eq!(bench.marked, [], "body only");
}

/// Switching to a branch far away changes hundreds of files at once. SQLite takes at most 500 parts in one compound SELECT.
#[test]
fn python_files_edited_by_the_hundreds_at_once_are_applied() {
    let mut bench = Bench::new("many-py");
    let text = |n: usize, class: &str| format!("class A{n}:\n    def run(self): ...\nclass B{n}:\n    def run(self): ...\ndef make{n}(): return {class}{n}()\n");
    let paths: Vec<PathBuf> = (0..501).map(|n| bench.write(&format!("m{n}.py"), &text(n, "A"))).collect();
    bench.write("user.py", "from m500 import make500\nmake500().run()\n");
    let mut index = bench.open();
    for (n, path) in paths.iter().enumerate() {
        fs::write(path, text(n, "B")).unwrap();
    }
    bench.check(&mut index, &paths, "every module changed");
}

/// pytest gives a test the fixture of its parameter's name, from a conftest.py no import row leads to.
#[test]
fn python_tests_are_judged_again_when_a_fixture_they_ask_for_changes() {
    let mut bench = Bench::new("fixtures-py");
    bench.write("lib/a.py", "class A:\n    def run(self): ...\n");
    bench.write("lib/b.py", "class B:\n    def run(self): ...\n");
    const MORE: &str = "import pytest\nfrom lib.a import A\nfrom lib.b import B\n@pytest.fixture\ndef brought(): return A()\n";
    const WHOLE: &str = "import pytest\nfrom lib.a import A\nfrom lib.b import B\nfrom lib.more import brought\n@pytest.fixture\ndef given(): return A()\n@pytest.fixture(name=\"named\")\ndef make(): return A()\n";
    let more = bench.write("lib/more.py", MORE);
    let above = bench.write("suite/conftest.py", WHOLE);
    for (path, asked) in [("apart/test_given.py", "given"), ("suite/deep/test_named.py", "named"), ("suite/test_brought.py", "brought"), ("suite/test_given.py", "given"), ("suite/test_other.py", "other")] {
        bench.write(path, &format!("def test({asked}): {asked}.run()\n"));
    }
    let mut index = bench.open();
    let linked = |index: &Index| ["lib/a.py", "lib/b.py"].map(|of| callers_of(index, "run", of).into_iter().filter_map(|line| Some(line.strip_suffix(":1 confirmed")?.to_string())).collect::<Vec<_>>());
    assert_eq!(linked(&index), [vec!["suite/deep/test_named.py", "suite/test_brought.py", "suite/test_given.py"], vec![]]);

    let again = |bench: &Bench| bench.marked.iter().map(|(path, _)| path.clone()).filter(|path| path != "suite/conftest.py").collect::<Vec<_>>();
    fs::write(&above, WHOLE.replace("given(): return A()", "given(): return B()")).unwrap();
    bench.check(&mut index, &[above.clone()], "a fixture gives something else");
    assert_eq!(linked(&index), [vec!["suite/deep/test_named.py", "suite/test_brought.py"], vec!["suite/test_given.py"]]);
    assert_eq!(again(&bench), ["suite/test_given.py"]);

    fs::write(&above, WHOLE.replace("name=\"named\"", "name=\"other\"")).unwrap();
    bench.check(&mut index, &[above.clone()], "a fixture has another name");
    assert_eq!(linked(&index), [vec!["suite/test_brought.py", "suite/test_given.py", "suite/test_other.py"], vec![]]);
    assert_eq!(again(&bench), ["suite/deep/test_named.py", "suite/test_given.py", "suite/test_other.py"]);

    fs::write(&more, MORE.replace("return A()", "return B()")).unwrap();
    bench.check(&mut index, &[more], "a fixture the conftest.py imports gives something else");
    assert_eq!(linked(&index), [vec!["suite/test_given.py", "suite/test_other.py"], vec!["suite/test_brought.py"]]);

    let near = bench.write("suite/deep/conftest.py", "import pytest\nfrom lib.b import B\n@pytest.fixture\ndef named(): return B()\n");
    bench.check(&mut index, &[near], "a nearer conftest.py comes");
    assert_eq!(linked(&index), [vec!["suite/test_given.py", "suite/test_other.py"], vec!["suite/deep/test_named.py", "suite/test_brought.py"]]);

    fs::remove_file(&above).unwrap();
    bench.check(&mut index, &[above], "a conftest.py goes");
    assert_eq!(linked(&index), [vec![], vec!["suite/deep/test_named.py"]]);
}

#[test]
fn an_edit_that_changes_only_how_an_import_loads_changes_the_cycles() {
    let mut bench = Bench::new("late");
    let a = bench.write("a.ts", "import type { B } from './b';\nexport class A {}\nexport const b = null as B | null;\n");
    bench.write("b.ts", "import { A } from './a';\nexport class B extends A {}\n");
    let x = bench.write("x.py", "def f():\n    from y import g\n    return g()\n");
    bench.write("y.py", "from x import f\ndef g():\n    return f\n");
    let config = bench.write("tsconfig.json", "{}");
    let mut index = bench.open();
    let first = |index: &Index| {
        let request = Request { show: Show::Cycles, limit: 60, ..Default::default() };
        render(&find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap()).lines().nth(1).unwrap().split(',').next().unwrap().to_string()
    };
    assert_eq!(first(&index), "no import cycles");

    fs::write(&x, "from y import g\ndef f():\n    return g()\n").unwrap();
    bench.check(&mut index, &[x.clone()], "an import moved out of a function");
    assert_eq!(first(&index), "import cycles: 1");
    fs::write(&x, "if TYPE_CHECKING:\n    from y import g\ndef f():\n    return g()\n").unwrap();
    bench.check(&mut index, &[x], "an import moved under a type check");
    assert_eq!(first(&index), "no import cycles");

    // The name is still used only as a type.
    fs::write(&a, "import { B } from './b';\nexport class A {}\nexport const b = null as B | null;\n").unwrap();
    bench.check(&mut index, &[a.clone()], "type taken out of an import");
    assert_eq!(first(&index), "no import cycles");
    // The project's settings decide about such an import. They are not part of the graph.
    fs::write(&config, "{ \"compilerOptions\": { \"verbatimModuleSyntax\": true } }").unwrap();
    assert_eq!(first(&index), "import cycles: 1");
    fs::write(&config, "{}").unwrap();
    fs::write(&a, "import { B } from './b';\nexport class A {}\nexport const b = () => new B();\n").unwrap();
    bench.check(&mut index, &[a], "a type used as a value");
    assert_eq!(first(&index), "import cycles: 1");
}

#[test]
fn when_two_files_re_export_the_same_name_the_earlier_path_wins() {
    // File ids are given in the order files enter the index. Picking the smaller id would make a graph with a later added file differ from the re-indexed graph.
    let mut bench = Bench::new("twice");
    bench.write("z/first.ts", "export function both() {}\n");
    bench.write("lib/named.ts", "export { missing as pick } from '../z/first';\nexport { real as pick } from '../a/second';\n");
    bench.write("lib/stars.ts", "export * from '../z/first';\nexport * from '../a/second';\n");
    bench.write("app/main.ts", "import { pick } from '../lib/named';\nimport { both } from '../lib/stars';\nexport function main() { pick(); both(); }\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "both", "z/first.ts"), ["app/main.ts:3 confirmed"]);

    let second = bench.write("a/second.ts", "export function real() {}\nexport function both() {}\n");
    bench.check(&mut index, &[second], "file with the earlier path added later");
    assert_eq!(callers_of(&index, "both", "a/second.ts"), ["app/main.ts:3 confirmed"]);
    assert_eq!(callers_of(&index, "both", "z/first.ts"), [] as [&str; 0]);
    assert_eq!(callers_of(&index, "real", "a/second.ts"), ["app/main.ts:3 confirmed"]);
}

#[test]
fn deleting_a_re_exporting_file_while_editing_a_file_importing_through_it_is_applied() {
    // A re-export pointing at a deleted file stays until links are matched again. The import of a file edited in the same refresh follows that line.
    let mut bench = Bench::new("gone");
    let real = bench.write("lib/real.ts", "export function work() {}\n");
    bench.write("lib/index.ts", "export { work } from './real';\n");
    bench.write("app/main.ts", "import { work } from '../lib';\nexport function main() { work(); }\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "work", "lib/real.ts"), ["app/main.ts:2 confirmed"]);

    fs::remove_file(&real).unwrap();
    let main = bench.write("app/main.ts", "import { work } from '../lib';\nexport function main() { work(); work(); }\n");
    let report = bench.check(&mut index, &[real, main], "re-exporting file deleted and importing file edited");
    assert_eq!((report.removed, report.modified), (1, 1));
}

#[test]
fn a_python_module_left_unlinked_in_two_projects_links_to_the_remaining_one_when_the_unindexed_one_goes() {
    // When modules of the same name are in two projects, the import is not linked. The unindexed one is pointed at by no import, but when it goes away the import links to the remaining one.
    for (what, rival, ignored) in [("stub deleted", "b/m.pyi", ""), ("ignored module deleted", "b/m.py", "b/m.py\n")] {
        let mut bench = Bench::new("python-rival");
        bench.write(".gitignore", ignored);
        bench.write("b/pyproject.toml", "");
        let rival = bench.write(rival, "");
        bench.write("c/pyproject.toml", "");
        bench.write("c/m.py", "def f(): ...\n");
        bench.write("a/use.py", "from m import f\nf()\n");
        let mut index = bench.open();
        assert_eq!(callers_of(&index, "f", "c/m.py"), [] as [&str; 0], "{what}");

        fs::remove_file(&rival).unwrap();
        bench.check(&mut index, &[rival], what);
        assert_eq!(callers_of(&index, "f", "c/m.py"), ["a/use.py:2 confirmed"], "{what}");
    }
}

/// When a folder or link goes away, a notification comes only for that one path. Imports that looked under it are resolved again even when no indexed file was under it.
#[cfg(unix)]
#[test]
fn imports_that_looked_under_a_folder_or_link_without_indexed_files_are_resolved_again_when_it_goes() {
    let mut bench = Bench::new("folder-gone");
    bench.write("b/pyproject.toml", "");
    bench.write("b/m.pyi", "");
    bench.write("c/pyproject.toml", "");
    bench.write("c/m.py", "def f(): ...\n");
    bench.write("a/use.py", "from m import f\nf()\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "f", "c/m.py"), [] as [&str; 0]);
    let folder = bench.repo.join("b");
    fs::rename(&folder, bench.dir.join("moved-out")).unwrap();
    bench.check(&mut index, &[folder], "project folder holding only stubs moved out of the repository");
    assert_eq!(callers_of(&index, "f", "c/m.py"), ["a/use.py:2 confirmed"]);

    let mut bench = Bench::new("link-gone");
    bench.write("real/x.ts", "export function f() {}\n");
    bench.write("app/main.ts", "import { f } from '../lib/x';\nf();\n");
    let link = bench.repo.join("lib");
    std::os::unix::fs::symlink("real", &link).unwrap();
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "f", "real/x.ts"), ["app/main.ts:2 confirmed"]);
    fs::remove_file(&link).unwrap();
    bench.check(&mut index, &[link], "folder link the import went through deleted");
    assert_eq!(callers_of(&index, "f", "real/x.ts"), [] as [&str; 0]);
}

#[test]
fn editing_a_go_module_file_resolves_again_the_folders_imports_point_to() {
    let mut bench = Bench::new("go-modules");
    bench.write("main.go", "package main\n\nimport (\n\t\"example.com/x/a\"\n\t\"example.com/y\"\n\t\"fmt\"\n)\n");
    bench.write("a/a.go", "package a\n\nimport \"example.com/x\"\n");
    let only = bench.write("b/b.go", "package b\n");
    let mut index = bench.open();
    // Imports resolved to a folder: "file path>folder", where the repository folder is the empty string.
    let pointed = |index: &Index| -> Vec<String> {
        let mut read = index.db().prepare("SELECT f.path || ' ' || i.spec || '>' || i.other FROM import i JOIN file f ON f.id = i.file WHERE i.other IS NOT NULL ORDER BY 1").unwrap();
        read.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(pointed(&index), [] as [&str; 0], "nothing resolves without a module file");

    let module = bench.write("go.mod", "module example.com/x\n");
    let report = bench.check(&mut index, &[module.clone()], "module file placed in the repository folder");
    assert!(report.structural && report.relinked > 0, "{report:?}");
    assert_eq!(pointed(&index), ["a/a.go example.com/x>", "main.go example.com/x/a>a"]);

    let inner = bench.write("a/go.mod", "module example.com/x/a\n");
    bench.check(&mut index, &[inner], "folder became an inner module");
    assert_eq!(pointed(&index), [] as [&str; 0], "inner module folders do not resolve from the outer module, nor outer module folders from the inner module");

    let workspace = bench.write("go.work", "use (\n\t.\n\t./a\n)\n");
    bench.check(&mut index, &[workspace.clone()], "two modules joined in a workspace");
    assert_eq!(pointed(&index), ["a/a.go example.com/x>", "main.go example.com/x/a>a"]);

    fs::remove_file(&workspace).unwrap();
    fs::write(&module, "module example.com/x\n\nreplace example.com/y => ./b\n").unwrap();
    let swapped = bench.write("b/go.mod", "module example.com/y\n");
    bench.check(&mut index, &[workspace, module, swapped], "workspace deleted and another module swapped in by relative path");
    assert_eq!(pointed(&index), ["main.go example.com/y>b"]);

    fs::remove_file(&only).unwrap();
    bench.check(&mut index, &[only], "last Go file of the pointed folder deleted");
    assert_eq!(pointed(&index), [] as [&str; 0]);
}

/// Java imports resolve through the package statements and top-level types other files declare. They are resolved again whenever such a file is added, moved, edited or deleted.
/// When only package statements or top-level types changed, the set of files stays the same. Imports of unedited files must still be resolved again then.
#[test]
fn java_imports_are_resolved_again_when_a_file_declaring_the_type_is_added_moved_edited_or_deleted() {
    let mut bench = Bench::new("java-imports");
    bench.write("app/src/x/Main.java", "package x;\n\nimport p.C;\nimport p.C.Inner;\nimport static p.C.m;\nimport p.*;\nimport java.util.List;\n\nclass Main {}\n");
    bench.write("app/src/x/Other.java", "package x;\n\nclass Other {}\n");
    let mut index = bench.open();
    // "spec>target": a file path for a type, a package name for a package.
    let pointed = |index: &Index| -> Vec<String> {
        let mut read = index
            .db()
            .prepare("SELECT DISTINCT i.spec || '>' || COALESCE(t.path, i.other, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target WHERE f.path = 'app/src/x/Main.java' ORDER BY 1")
            .unwrap();
        read.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let unresolved = ["java.util.List>", "p.*>", "p.C.Inner>", "p.C>", "static p.C.m>"];
    assert_eq!(pointed(&index), unresolved, "no file declares the type");

    let lib = bench.write("lib/src/p/C.java", "package p;\n\npublic class C { public static void m() {} public static class Inner {} }\n");
    bench.check(&mut index, &[lib.clone()], "file declaring the imported type added");
    let found = ["java.util.List>", "p.*>p", "p.C.Inner>lib/src/p/C.java", "p.C>lib/src/p/C.java", "static p.C.m>lib/src/p/C.java"];
    assert_eq!(pointed(&index), found);

    fs::write(&lib, "package p;\n\npublic class D { public static void m() {} public static class Inner {} }\n").unwrap();
    let report = bench.check(&mut index, &[lib.clone()], "that file's top-level type renamed");
    assert!(!report.structural && report.relinked > 0, "imports resolved again with the set of files unchanged: {report:?}");
    assert_eq!(pointed(&index), ["java.util.List>", "p.*>p", "p.C.Inner>", "p.C>", "static p.C.m>"]);

    fs::write(&lib, "package p;\n\npublic class C { public static void m() {} public static class Inner {} }\n").unwrap();
    bench.check(&mut index, &[lib.clone()], "top-level type name restored");
    assert_eq!(pointed(&index), found);

    fs::write(&lib, "package q;\n\npublic class C { public static void m() {} public static class Inner {} }\n").unwrap();
    bench.check(&mut index, &[lib.clone()], "package statement changed in place so it no longer matches the folder");
    assert_eq!(pointed(&index), unresolved, "files whose folder does not match the package statement are not looked up");

    fs::remove_file(&lib).unwrap();
    let moved = bench.write("lib/src/q/C.java", "package q;\n\npublic class C { public static void m() {} public static class Inner {} }\n");
    bench.check(&mut index, &[lib.clone(), moved.clone()], "moved to another package");
    assert_eq!(pointed(&index), unresolved);

    fs::remove_file(&moved).unwrap();
    bench.write("lib/src/p/C.java", "package p;\n\npublic class C {}\n");
    let twin = bench.write("test/src/p/C.java", "package p;\n\npublic class C {}\n");
    bench.check(&mut index, &[moved, lib.clone(), twin.clone()], "moved back and the same type added under another source root");
    assert_eq!(pointed(&index), ["java.util.List>", "p.*>p", "p.C.Inner>", "p.C>", "static p.C.m>"], "a type declared under two roots is not picked");

    let own = bench.write("app/src/p/C.java", "package p;\n\npublic class C {}\n");
    bench.check(&mut index, &[own.clone()], "that type placed under the importing file's root");
    assert_eq!(pointed(&index), ["java.util.List>", "p.*>p", "p.C.Inner>app/src/p/C.java", "p.C>app/src/p/C.java", "static p.C.m>app/src/p/C.java"], "the one under the same root is picked");

    for gone in [own, twin, lib] {
        fs::remove_file(&gone).unwrap();
        bench.check(&mut index, &[gone], "file declaring the type deleted");
    }
    assert_eq!(pointed(&index), unresolved);
}

/// A Java method call links to the one method in its enclosing types that fits the argument count. Changing a parameter count in the declaring file re-picks that file's calls.
/// A method of the same name in another file of the package is never picked.
#[test]
fn java_changing_a_methods_parameter_count_picks_again_for_calls_in_that_file() {
    let mut bench = Bench::new("java-arity");
    let a = bench.write("src/p/A.java", "package p;\n\nclass A {\n    void f(int x) {}\n    void f(int x, int y) {}\n    void g() { f(1); this.f(1, 2); }\n}\n");
    bench.write("src/p/B.java", "package p;\n\nclass B {\n    void g() { f(1); }\n    void f(int x) {}\n}\n");
    let mut index = bench.open();
    // "calling file:line name>line of the linked definition"
    let linked = |index: &Index| -> Vec<String> {
        let sql = "SELECT f.path || ':' || c.line || ' ' || c.name || '>' || t.line FROM call c JOIN file f ON f.id = c.file JOIN symbol t ON t.id = c.target ORDER BY 1";
        index.db().prepare(sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(linked(&index), ["src/p/A.java:6 f>4", "src/p/A.java:6 f>5", "src/p/B.java:4 f>5"]);

    fs::write(&a, "package p;\n\nclass A {\n    void f() {}\n    void f(int x, int y) {}\n    void g() { f(1); this.f(1, 2); }\n}\n").unwrap();
    bench.check(&mut index, &[a.clone()], "parameter of the one-parameter method removed");
    assert_eq!(linked(&index), ["src/p/A.java:6 f>5", "src/p/B.java:4 f>5"], "f(1) breaks because no method takes one argument");

    fs::write(&a, "package p;\n\nclass A {\n    void f(int... xs) {}\n    void f(int x, int y) {}\n    void g() { f(1); this.f(1, 2); }\n}\n").unwrap();
    bench.check(&mut index, &[a.clone()], "that method made variadic");
    assert_eq!(linked(&index), ["src/p/A.java:6 f>4", "src/p/B.java:4 f>5"], "both methods take two arguments, so none is picked");
}

/// The overload gate across files: a call in another file links to the one same-named method that fits its argument count, through a type name (A.f(1)),
/// an ancestor (f(1, 2), g(1, 2) in a subclass), a declared type (a.g(1)) and a static import (f(1) in C). Editing only a parameter count in the declaring file
/// (A.java) re-picks those calls; the shape of a file includes each method's parameter count (`shape` in index.rs).
#[test]
fn java_changing_a_methods_parameter_count_picks_again_for_calls_in_other_files() {
    const A: &str = "package p;\n\npublic class A {\n    public static void f(int x) {}\n    public static void f(int x, int y) {}\n    public void g(int x) {}\n    public void g(int x, int y) {}\n}\n";
    let mut bench = Bench::new("java-arity-across");
    let a = bench.write("src/p/A.java", A);
    bench.write("src/p/B.java", "package p;\n\nclass B extends A {\n    void run(A a) {\n        A.f(1);\n        f(1, 2);\n        a.g(1);\n        g(1, 2);\n    }\n}\n");
    bench.write("src/q/C.java", "package q;\n\nimport static p.A.f;\n\nclass C {\n    void run() { f(1); }\n}\n");
    let mut index = bench.open();
    // "calling file:line name>line of the linked definition", calls from other files only
    let linked = |index: &Index| -> Vec<String> {
        let mut found: Vec<String> = confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 != link.4).map(|link| format!("{}:{} {}>{}", link.0, link.1, link.2, link.6.unwrap().0)).collect();
        found.sort();
        found
    };
    let first = ["src/p/B.java:5 f>4", "src/p/B.java:6 f>5", "src/p/B.java:7 g>6", "src/p/B.java:8 g>7", "src/q/C.java:6 f>4"];
    assert_eq!(linked(&index), first);

    fs::write(&a, A.replace("f(int x) {}", "f(int x, String s) {}")).unwrap();
    bench.check(&mut index, &[a.clone()], "f(int) gets a second parameter");
    assert_eq!(linked(&index), ["src/p/B.java:6 f>5", "src/p/B.java:7 g>6", "src/p/B.java:8 g>7"], "no f fits one argument; of the two that fit two, the argument types (int, int) choose f(int, int)");

    fs::write(&a, A.replace("g(int x) {}", "g() {}")).unwrap();
    bench.check(&mut index, &[a.clone()], "g(int) loses its parameter");
    assert_eq!(linked(&index), ["src/p/B.java:5 f>4", "src/p/B.java:6 f>5", "src/p/B.java:8 g>7", "src/q/C.java:6 f>4"], "no g fits one argument");

    fs::write(&a, A).unwrap();
    bench.check(&mut index, &[a], "restored");
    assert_eq!(linked(&index), first);
}

/// Java calls looked up in the enclosing type's ancestors (f(), this.f(), super.f(), f() in an anonymous class) are re-judged when only the file declaring the ancestor changes.
/// The callers (Child.java, Use.java) stay as they are. A same-named overload in an ancestor, a superclass extending an unknown class, or a vanished ancestor means no link.
/// Use.java looks a member up in a type from another file (Child), the same path a call through a declared type (x.f()) takes.
#[test]
fn java_calls_to_inherited_methods_are_judged_again_when_the_file_declaring_the_ancestor_changes() {
    const BASE: &str = "package a;\n\npublic class Base implements Api {\n    public void go() {}\n    public void only(int n) {}\n}\n";
    const API: &str = "package a;\n\npublic interface Api {\n    default void hook() {}\n}\n";
    let mut bench = Bench::new("java-inherited");
    let base = bench.write("src/a/Base.java", BASE);
    let api = bench.write("src/a/Api.java", API);
    bench.write(
        "src/b/Child.java",
        "package b;\n\nimport a.Base;\n\npublic class Child extends Base {\n    void run() {\n        go();\n        this.go();\n        super.go();\n        hook();\n        only(1);\n    }\n}\n",
    );
    bench.write("src/b/Use.java", "package b;\n\nclass Use {\n    void use() {\n        new Child() {\n            void in() { go(); }\n        };\n    }\n}\n");
    let mut index = bench.open();
    let linked = |go: Option<&str>, hook: Option<&str>, only: bool| -> Vec<Edge> {
        let mut edges: Vec<Edge> = go.into_iter().flat_map(|to| [edge("src/b/Child.java", 7, to, "go"), edge("src/b/Child.java", 8, to, "go"), edge("src/b/Child.java", 9, to, "go"), edge("src/b/Use.java", 6, to, "go")]).collect();
        edges.extend(hook.map(|to| edge("src/b/Child.java", 10, to, "hook")));
        edges.extend(only.then(|| edge("src/b/Child.java", 11, "src/a/Base.java", "only")));
        // new Child() links to the class in the same package whatever its ancestors are.
        edges.push(edge("src/b/Use.java", 5, "src/b/Child.java", "Child"));
        edges.sort();
        edges
    };
    let (base_go, api_hook) = (Some("src/a/Base.java"), Some("src/a/Api.java"));
    let first = linked(base_go, api_hook, true);
    assert_eq!(confirmed_edges(&index), first);

    // Add a same-named overload to the superclass. Its parameter types differ, so it does not override. Overloads are told apart by argument count:
    // go(int) does not fit go(), so the calls still link. Varargs go(int...) fits too, and then the argument types choose (`java_types.rs`): go() applies without varargs, so it is the one.
    fs::write(&base, BASE.replace("    public void only", "    public void go(int n) {}\n    public void only")).unwrap();
    bench.check(&mut index, &[base.clone()], "overload with another count added to the superclass");
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&base, BASE.replace("    public void only", "    public void go(int... n) {}\n    public void only")).unwrap();
    bench.check(&mut index, &[base.clone()], "same-named overload added to the superclass");
    assert_eq!(confirmed_edges(&index), first);
    // Add a same-named overload to the interface. The argument types choose the class chain's go() again.
    fs::write(&base, BASE).unwrap();
    fs::write(&api, API.replace("default void hook() {}", "default void hook() {}\n    default void go(String... s) {}")).unwrap();
    bench.check(&mut index, &[base.clone(), api.clone()], "same-named overload added to the interface");
    assert_eq!(confirmed_edges(&index), first);
    // An equal signature is an override. The class chain's comes first.
    fs::write(&api, API.replace("default void hook() {}", "default void hook() {}\n    default void go() {}")).unwrap();
    bench.check(&mut index, &[api.clone()], "equal signature added to the interface");
    assert_eq!(confirmed_edges(&index), first);
    // With the method gone from the superclass, the interface's is the one.
    fs::write(&base, BASE.replace("    public void go() {}\n", "")).unwrap();
    bench.check(&mut index, &[base.clone()], "method removed from the superclass");
    assert_eq!(confirmed_edges(&index), linked(api_hook, api_hook, true));
    fs::write(&api, API).unwrap();
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[api.clone(), base.clone()], "reverted");
    assert_eq!(confirmed_edges(&index), first);

    // The superclass extends a class of the JDK, whose methods are listed: none is named like these.
    fs::write(&base, BASE.replace("implements Api", "extends java.util.ArrayList<String> implements Api")).unwrap();
    bench.check(&mut index, &[base.clone()], "superclass extends a listed class");
    assert_eq!(confirmed_edges(&index), first);
    // The superclass extends a class nothing here knows. Whether that class has a same-named overload is unknown, so nothing links,
    // except super.go(): its receiver's type is Base itself, which declares exactly one go (the user's "only one" rule).
    fs::write(&base, BASE.replace("implements Api", "extends org.ext.Rows<String> implements Api")).unwrap();
    bench.check(&mut index, &[base.clone()], "superclass extends an unknown class");
    assert_eq!(confirmed_edges(&index), [edge("src/b/Child.java", 9, "src/a/Base.java", "go"), edge("src/b/Use.java", 5, "src/b/Child.java", "Child")]);
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[base.clone()], "reverted");
    assert_eq!(confirmed_edges(&index), first);

    // An unresolved ancestor name is skipped as outside the repository only while no repository type has that name. Once a file declares such a type, the ancestor is unread.
    // Neither the file naming the ancestor nor the caller changes; only the file declaring that type appears and disappears.
    fs::write(&base, BASE.replace("implements Api", "implements Api, Hidden")).unwrap();
    bench.check(&mut index, &[base.clone()], "superclass adds an unresolved interface");
    assert_eq!(confirmed_edges(&index), first);
    let hidden = bench.write("src/c/Hidden.java", "package c;\n\npublic interface Hidden {}\n");
    bench.check(&mut index, &[hidden.clone()], "interface of that name declared in another package");
    assert_eq!(confirmed_edges(&index), linked(None, None, false));
    fs::remove_file(&hidden).unwrap();
    bench.check(&mut index, &[hidden], "that interface deleted");
    assert_eq!(confirmed_edges(&index), first);
    // A package-qualified ancestor name reads that package's type without an import. A same-named overload in that type is chosen among by argument type: go() applies without varargs.
    let far = bench.write("src/c/Far.java", "package c;\n\npublic interface Far {}\n");
    fs::write(&base, BASE.replace("implements Api", "implements Api, c.Far")).unwrap();
    bench.check(&mut index, &[base.clone(), far.clone()], "superclass adds a package-qualified interface");
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&far, "package c;\n\npublic interface Far {\n    default void go(long... n) {}\n}\n").unwrap();
    bench.check(&mut index, &[far.clone()], "same-named overload added to that interface");
    assert_eq!(confirmed_edges(&index), first);
    fs::remove_file(&far).unwrap();
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[far, base.clone()], "reverted");
    assert_eq!(confirmed_edges(&index), first);

    // Turn the superclass into an interface of the same name (javac rejects this). Only checks that it equals a fresh index.
    fs::write(&base, "package a;\n\npublic interface Base extends Api {\n    default void go() {}\n    default void only(int n) {}\n}\n").unwrap();
    bench.check(&mut index, &[base.clone()], "superclass becomes an interface");
    // Delete the superclass.
    fs::remove_file(&base).unwrap();
    bench.check(&mut index, &[base.clone()], "superclass deleted");
    assert_eq!(confirmed_edges(&index), linked(None, None, false));
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[base], "superclass restored");
    assert_eq!(confirmed_edges(&index), first);
}

/// Java calls through type names (new T(), T.f()) link to types in other folders or source roots of the same package.
/// Editing the file that declares the type, not the caller, relinks them.
#[test]
fn java_editing_a_file_declaring_a_type_links_calls_through_that_type_again() {
    let mut bench = Bench::new("java-types");
    bench.write("app/src/p/Main.java", "package p;\n\nimport p.Box.Inner;\n\nclass Main {\n    void g() {\n        new Box();\n        Box.make();\n        new Inner();\n    }\n}\n");
    let declared = |tail: &str| format!("package p;\n\npublic class Box {{\n    public static Box make() {{ return null; }}\n{tail}}}\n");
    let lib = bench.write("lib/src/p/Box.java", &declared("    public static class Inner {}\n"));
    let mut index = bench.open();
    // "line name>file of the linked definition"
    let linked = |index: &Index| -> Vec<String> {
        let mut found: Vec<String> = confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 == "app/src/p/Main.java").map(|link| format!("{} {}>{}", link.1, link.2, link.4)).collect();
        found.sort();
        found
    };
    let all = ["7 Box>lib/src/p/Box.java", "8 make>lib/src/p/Box.java", "9 Inner>lib/src/p/Box.java"];
    assert_eq!(linked(&index), all, "a type and its member type in another source root of the same package");

    fs::write(&lib, declared("    public static class Inner {}\n    public static Box make(int n) { return null; }\n")).unwrap();
    bench.check(&mut index, &[lib.clone()], "overloaded the static method in the declaring file");
    assert_eq!(linked(&index), all, "make(int) does not fit make()");
    fs::write(&lib, declared("    public static class Inner {}\n    public static Box make(int... n) { return null; }\n")).unwrap();
    bench.check(&mut index, &[lib.clone()], "overloaded the static method with varargs");
    assert_eq!(linked(&index), all, "make(int...) also fits make(); the argument types choose make(), which applies without varargs");

    fs::write(&lib, declared("    public static class Other {}\n")).unwrap();
    bench.check(&mut index, &[lib.clone()], "renamed the member type");
    assert_eq!(linked(&index), ["7 Box>lib/src/p/Box.java", "8 make>lib/src/p/Box.java"]);

    fs::write(&lib, declared("    public static class Inner {}\n").replacen("package p;", "package q;", 1)).unwrap();
    bench.check(&mut index, &[lib.clone()], "changed the package line of the declaring file");
    assert!(linked(&index).is_empty(), "a type of another package is not visible without an import");

    fs::write(&lib, declared("    public static class Inner {}\n")).unwrap();
    bench.check(&mut index, &[lib.clone()], "restored the package line");
    assert_eq!(linked(&index), all);

    let twin = bench.write("test/src/p/Box.java", &declared("    public static class Inner {}\n"));
    bench.check(&mut index, &[twin.clone()], "added the same type in another source root");
    assert!(linked(&index).is_empty(), "two roots other than the caller's declare the type, so none is picked");

    fs::remove_file(&twin).unwrap();
    bench.check(&mut index, &[twin], "removed that type");
    assert_eq!(linked(&index), all);
}

/// In Java a call through a receiver (x.f()) links to a member of the type written for x: a parameter, a local, a field, a cast, or a field of a field.
/// Editing only the file declaring that type (T.java) relinks the calls in the untouched file (Use.java). Of two methods of that name that both fit the argument count, the argument types choose.
#[test]
fn java_calls_through_a_receivers_declared_type_are_judged_again_when_the_file_declaring_that_type_changes() {
    const KIND: &str = "package p;\n\nimport q.U;\n\npublic class T {\n    public U next;\n    public void m() {}\n}\n";
    let mut bench = Bench::new("java-typed");
    let kind = bench.write("lib/src/p/T.java", KIND);
    bench.write("lib/src/q/U.java", "package q;\n\npublic class U {\n    public void m() {}\n}\n");
    bench.write(
        "app/src/x/Use.java",
        "package x;\n\nimport p.T;\n\nclass Use {\n    T field;\n    void go(T t, Object o) {\n        t.m();\n        T local = t;\n        local.m();\n        field.m();\n        ((T) o).m();\n        t.next.m();\n    }\n}\n",
    );
    let mut index = bench.open();
    // Confirmed links when T's m is defined in file t and the m of next's type in file next. U lives in another package so it is found through an import.
    let linked = |t: Option<&str>, next: Option<&str>| -> Vec<Edge> {
        let mut edges: Vec<Edge> = t.into_iter().flat_map(|to| [8, 10, 11, 12].map(|line| edge("app/src/x/Use.java", line, to, "m"))).collect();
        edges.extend(next.map(|to| edge("app/src/x/Use.java", 13, to, "m")));
        edges.sort();
        edges
    };
    let first = linked(Some("lib/src/p/T.java"), Some("lib/src/q/U.java"));
    assert_eq!(confirmed_edges(&index), first);

    // Rename the method in the declaring file. Every call through that type drops.
    fs::write(&kind, KIND.replace("void m()", "void n()")).unwrap();
    bench.check(&mut index, &[kind.clone()], "rename the method in the declaring file");
    assert_eq!(confirmed_edges(&index), linked(None, Some("lib/src/q/U.java")));
    // Add a second method with the same name. Overloads are told apart by argument count: m(int) does not fit m(). Varargs m(int...) does, and the argument types choose m().
    fs::write(&kind, KIND.replace("void m() {}", "void m() {}\n    public void m(int i) {}")).unwrap();
    bench.check(&mut index, &[kind.clone()], "add an overload with another count");
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&kind, KIND.replace("void m() {}", "void m() {}\n    public void m(int... i) {}")).unwrap();
    bench.check(&mut index, &[kind.clone()], "add a second method with the same name");
    assert_eq!(confirmed_edges(&index), first);
    // Change the field's written type. The call through the field goes to the new type's (T) method.
    fs::write(&kind, KIND.replace("public U next", "public T next")).unwrap();
    bench.check(&mut index, &[kind.clone()], "change the field type");
    assert_eq!(confirmed_edges(&index), linked(Some("lib/src/p/T.java"), Some("lib/src/p/T.java")));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind], "restore the type");
    assert_eq!(confirmed_edges(&index), first);
}

/// Java calls that need type arguments (`java_types.rs`): a value taken out of a generic type, a lambda parameter, a method reference's return value, an overload chosen by what a lambda returns.
/// Use.java never calls Make.make (it only refers to it) nor Shape.of (its lambda implements it), yet editing only the file that declares either judges Use.java again.
#[test]
fn java_calls_read_through_type_arguments_are_judged_again_when_only_the_functional_interface_or_the_referred_method_changes() {
    const SHAPE: &str = "package p;\n\npublic interface Shape<A, B> {\n    B of(A a);\n}\n";
    const MAKE: &str = "package p;\n\npublic class Make {\n    public static R make(Q q) { return null; }\n}\n";
    let mut bench = Bench::new("java-generic");
    let shape = bench.write("lib/src/p/Shape.java", SHAPE);
    let make = bench.write("lib/src/p/Make.java", MAKE);
    bench.write("lib/src/p/R.java", "package p;\n\npublic class R {\n    public void go() {}\n}\n");
    bench.write("lib/src/p/Q.java", "package p;\n\npublic class Q {\n    public void go() {}\n}\n");
    bench.write(
        "lib/src/p/Box.java",
        "package p;\n\npublic class Box<T> {\n    public T get() { return null; }\n    public <U> Box<U> map(Shape<? super T, ? extends U> by) { return null; }\n    public static void run(Runnable by) {}\n    public static <V> void run(java.util.concurrent.Callable<V> by) {}\n}\n",
    );
    bench.write(
        "app/src/x/Use.java",
        "package x;\n\nimport java.util.List;\nimport p.*;\n\nclass Use {\n    void use(Box<Q> box, List<R> all, Object o) {\n        box.get().go();\n        all.get(0).go();\n        box.map(q -> { q.go(); return o; });\n        box.map(Make::make).get().go();\n        all.stream().filter(r -> r != null).forEach(r -> r.go());\n        Box.run(() -> { });\n        Box.run(() -> o);\n    }\n}\n",
    );
    let mut index = bench.open();
    let linked = |lambda: bool, referred: Option<&str>| -> Vec<Edge> {
        let mut edges = vec![edge("app/src/x/Use.java", 8, "lib/src/p/Q.java", "go"), edge("app/src/x/Use.java", 9, "lib/src/p/R.java", "go"), edge("app/src/x/Use.java", 12, "lib/src/p/R.java", "go")];
        edges.extend(lambda.then(|| edge("app/src/x/Use.java", 10, "lib/src/p/Q.java", "go")));
        edges.extend(referred.map(|to| edge("app/src/x/Use.java", 11, to, "go")));
        edges.extend([8, 11].map(|line| edge("app/src/x/Use.java", line, "lib/src/p/Box.java", "get")));
        edges.extend([10, 11].map(|line| edge("app/src/x/Use.java", line, "lib/src/p/Box.java", "map")));
        edges.extend([13, 14].map(|line| edge("app/src/x/Use.java", line, "lib/src/p/Box.java", "run")));
        edges.sort();
        edges
    };
    let (q, r) = (Some("lib/src/p/Q.java"), Some("lib/src/p/R.java"));
    assert_eq!(confirmed_edges(&index), linked(true, r));
    let run = |line: usize| -> usize {
        confirmed(index.db()).unwrap().into_iter().find(|link| link.0 == "app/src/x/Use.java" && link.1 == line && link.2 == "run").and_then(|link| link.6).unwrap().0
    };
    assert_eq!((run(13), run(14)), (6, 7), "a lambda without a value is a Runnable, one with a value a Callable");

    fs::write(&make, MAKE.replace("static R make", "static Q make")).unwrap();
    bench.check(&mut index, &[make.clone()], "change what the referred method returns");
    assert_eq!(confirmed_edges(&index), linked(true, q));
    fs::write(&make, MAKE).unwrap();
    bench.check(&mut index, &[make], "restore the referred method");
    fs::write(&shape, SHAPE.replace("B of(A a)", "B of(Object a)")).unwrap();
    bench.check(&mut index, &[shape.clone()], "change the parameter the lambda takes");
    assert_eq!(confirmed_edges(&index), linked(false, r));
    fs::write(&shape, SHAPE).unwrap();
    bench.check(&mut index, &[shape], "restore the interface");
    assert_eq!(confirmed_edges(&index), linked(true, r));
}

/// Java chains whose types come from files the caller never names (`java_types.rs`). Use.java stays as it is; each step edits one other file and the links must equal a fresh index's.
/// - A chain (`a.one().get().go()`) takes its last type from the type argument B writes for its superclass, and from what a method in the middle returns.
/// - A type written with its package (`q.Deep far()`) has no import row; an edit of Deep.java still reaches the chain.
/// - A star import swapped for another changes what `List` means in A.java, with no other row changed.
/// - A default method over an inherited abstract one leaves an interface without the method a lambda needs, though no file calls that method.
/// - A package appearing in the repository changes whether an outside argument can be a repository type.
#[test]
fn java_chains_through_files_the_caller_never_names_are_judged_again_when_one_of_them_changes() {
    const A: &str = "package p;\n\nimport java.util.*;\n\npublic class A {\n    public B one() { return null; }\n    public q.Deep far() { return null; }\n    public List<C> all() { return null; }\n    public org.ext.Thing thing() { return null; }\n    public Loose loose() { return null; }\n}\n";
    const B: &str = "package p;\n\npublic class B extends G<C> {\n    public C two() { return null; }\n}\n";
    const DEEP: &str = "package q;\n\npublic class Deep {\n    public p.C in() { return null; }\n}\n";
    const FN: &str = "package p;\n\npublic interface Fn extends Base<C> {\n}\n";
    let mut bench = Bench::new("java-chains");
    let a = bench.write("lib/src/p/A.java", A);
    let b = bench.write("lib/src/p/B.java", B);
    bench.write("lib/src/p/G.java", "package p;\n\npublic class G<T> {\n    public T get() { return null; }\n}\n");
    bench.write("lib/src/p/C.java", "package p;\n\npublic class C {\n    public void go() {}\n}\n");
    bench.write("lib/src/p/D.java", "package p;\n\npublic class D {\n    public void go() {}\n}\n");
    bench.write("lib/src/p/Base.java", "package p;\n\npublic interface Base<T> {\n    void on(T t);\n}\n");
    let face = bench.write("lib/src/p/Fn.java", FN);
    let deep = bench.write("lib/src/q/Deep.java", DEEP);
    bench.write("lib/src/p/Pick.java", "package p;\n\npublic class Pick {\n    public static void take(C c) {}\n    public static void take(Object o) {}\n    public static void run(Fn f) {}\n}\n");
    bench.write(
        "app/src/x/Use.java",
        "package x;\n\nimport p.A;\nimport p.Pick;\n\nclass Use {\n    void use(A a) {\n        a.one().get().go();\n        a.one().two().go();\n        a.far().in().go();\n        a.all().get(0).go();\n        Pick.run(c -> c.go());\n        Pick.take(a.thing());\n        Pick.take(a.loose());\n    }\n}\n",
    );
    let mut index = bench.open();
    // "line file" of every go, and the line of the take each argument picks.
    let linked = |index: &Index| -> Vec<String> {
        let mut found: Vec<String> = confirmed(index.db())
            .unwrap()
            .into_iter()
            .filter(|link| link.0 == "app/src/x/Use.java" && matches!(link.2.as_str(), "go" | "take"))
            .map(|link| format!("{} {}{}", link.1, link.4.rsplit('/').next().unwrap(), if link.2 == "take" { format!(":{}", link.6.unwrap().0) } else { String::new() }))
            .collect();
        found.sort();
        found
    };
    let first = ["10 C.java", "11 C.java", "12 C.java", "13 Pick.java:5", "14 Pick.java:5", "8 C.java", "9 C.java"];
    assert_eq!(linked(&index), first);
    let but = |line: &str, now: Option<&str>| -> Vec<String> {
        let mut want: Vec<String> = first.iter().filter(|link| !link.starts_with(&format!("{line} "))).map(|link| link.to_string()).chain(now.map(|to| format!("{line} {to}"))).collect();
        want.sort();
        want
    };
    for (path, text, from, to, want, what) in [
        (&b, B, "extends G<C>", "extends G<D>", but("8", Some("D.java")), "another type argument for the superclass"),
        (&b, B, "public C two", "public D two", but("9", Some("D.java")), "the method in the middle returns another type"),
        (&deep, DEEP, "public p.C in", "public p.D in", but("10", Some("D.java")), "a method of a type written with its package"),
        (&a, A, "import java.util.*;", "import org.ext.*;", but("11", None), "a star import swapped"),
        (&face, FN, "Base<C> {\n", "Base<C> {\n    default void on(C c) {}\n", but("12", None), "a default method over the abstract one"),
    ] {
        fs::write(path, text.replace(from, to)).unwrap();
        bench.check(&mut index, &[path.clone()], what);
        assert_eq!(linked(&index), want, "{what}");
        fs::write(path, text).unwrap();
        bench.check(&mut index, &[path.clone()], what);
        assert_eq!(linked(&index), first, "{what}, undone");
    }
    // Loose and org.ext.Thing are outside the repository, so neither is a C. Once some file declares a Loose, or the repository has a package org.ext, each may be a type of it that extends C.
    for (path, text, want) in [("lib/src/z/Loose.java", "package z;\n\npublic class Loose {}\n", but("14", None)), ("lib/src/org/ext/Other.java", "package org.ext;\n\npublic class Other {}\n", but("13", None))] {
        let added = bench.write(path, text);
        bench.check(&mut index, &[added.clone()], path);
        assert_eq!(linked(&index), want, "add {path}");
        fs::remove_file(&added).unwrap();
        bench.check(&mut index, &[added], path);
        assert_eq!(linked(&index), first, "remove {path}");
    }
}

/// What a lambda's parameter is may come from what the call around it is made for (`java_types.rs`): a method's parameter or a superclass constructor's. A method reference to a constructor chooses an overload by the constructor's parameters.
/// Use.java names neither Base's nor Made's constructor in a call: it reaches them through `super(...)` and `Made::new`. An anonymous class's body sees the member types its type inherits.
#[test]
fn java_calls_in_lambdas_are_judged_again_when_what_the_call_around_them_is_made_for_changes() {
    const BASE: &str = "package p;\n\nimport java.util.function.*;\n\npublic class Base {\n    public Base(Function<R, String> by) {}\n}\n";
    const PICK: &str = "package p;\n\nimport java.util.*;\nimport java.util.function.*;\n\npublic class Pick {\n    public static void take(List<R> all) {}\n    public static void make(Supplier<R> by) {}\n    public static void make(Function<String, R> by) {}\n}\n";
    const MADE: &str = "package p;\n\npublic class Made extends R {\n    public Made(String name) {}\n}\n";
    const HOLDER: &str = "package p;\n\npublic class Holder extends Above {\n}\n";
    const ABOVE: &str = "package p;\n\npublic class Above {\n    public static class In {\n        public String go() { return null; }\n    }\n}\n";
    let mut bench = Bench::new("java-made-for");
    let base = bench.write("lib/src/p/Base.java", BASE);
    let pick = bench.write("lib/src/p/Pick.java", PICK);
    let made = bench.write("lib/src/p/Made.java", MADE);
    let above = bench.write("lib/src/p/Above.java", ABOVE);
    bench.write("lib/src/p/Holder.java", HOLDER);
    bench.write("lib/src/p/R.java", "package p;\n\npublic class R {\n    public String go() { return null; }\n}\n");
    bench.write("lib/src/p/Q.java", "package p;\n\npublic class Q {\n    public String go() { return null; }\n}\n");
    bench.write(
        "app/src/x/Use.java",
        "package x;\n\nimport java.util.*;\nimport java.util.function.*;\nimport p.*;\n\nclass Use extends Base {\n    static <T> List<T> made(Function<T, String> by) { return null; }\n    Use() {\n        super(r -> r.go());\n    }\n    void use() {\n        Pick.take(made(r -> r.go()));\n        Pick.make(Made::new);\n        new Holder() { void in(In in) { in.go(); } };\n    }\n}\n",
    );
    let mut index = bench.open();
    // "line file" of every go, and the line of the make the reference picks.
    let linked = |index: &Index| -> Vec<String> {
        let calls = confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 == "app/src/x/Use.java" && matches!(link.2.as_str(), "go" | "make"));
        let mut found: Vec<String> = calls.map(|link| format!("{} {}{}", link.1, link.4.rsplit('/').next().unwrap(), if link.2 == "make" { format!(":{}", link.6.unwrap().0) } else { String::new() })).collect();
        found.sort();
        found
    };
    let first = ["10 R.java", "13 R.java", "14 Pick.java:9", "15 Above.java"];
    assert_eq!(linked(&index), first);
    for (path, text, from, to, at, want, what) in [
        (&base, BASE, "Function<R, String>", "Function<Q, String>", 0, Some("10 Q.java"), "the superclass's constructor takes another function"),
        (&pick, PICK, "List<R> all", "List<Q> all", 1, Some("13 Q.java"), "the method around the call takes another list"),
        (&made, MADE, "Made(String name)", "Made()", 2, Some("14 Pick.java:8"), "the constructor referred to takes nothing"),
        (&above, ABOVE, "class In", "class Out", 3, None, "the inherited member type is gone"),
    ] {
        fs::write(path, text.replace(from, to)).unwrap();
        bench.check(&mut index, &[path.clone()], what);
        let now: Vec<&str> = first.iter().enumerate().filter_map(|(index, link)| if index == at { want } else { Some(*link) }).collect();
        assert_eq!(linked(&index), now, "{what}");
        fs::write(path, text).unwrap();
        bench.check(&mut index, &[path.clone()], what);
        assert_eq!(linked(&index), first, "{what}, undone");
    }
}

/// A Java call on a returned value (`b.one().go()`, `var r = b.one(); r.go()`, `new B().one().go()`) links to a member of the type the method Java chooses returns.
/// Editing only the file declaring that method (B.java) relinks the untouched caller: another return type moves the links, an overload of another count returning another type
/// leaves them (the count picks one()), a type parameter as return type drops them.
/// When the method the walk finds first (B.one(int)) is not the one Java chooses (the inherited A.one()), both the call of one and the call on its value follow A.one().
/// B.make(1) does not fit B's own make() but the inherited static A.make(int).
/// A value from a statically imported method (`made().go()`) follows that method's return type, and moves when only its file (H.java) changes.
#[test]
fn java_calls_through_a_returned_value_are_judged_again_when_the_file_declaring_the_method_changes() {
    const MAKER: &str = "package p;\n\npublic class B {\n    public R one() { return null; }\n}\n";
    let mut bench = Bench::new("java-returned");
    let maker = bench.write("lib/src/p/B.java", MAKER);
    bench.write("lib/src/p/R.java", "package p;\n\npublic class R {\n    public void go() {}\n}\n");
    bench.write("lib/src/p/Q.java", "package p;\n\npublic class Q {\n    public void go() {}\n}\n");
    bench.write("lib/src/p/A.java", "package p;\n\npublic class A {\n    public R one() { return null; }\n    public static Q make(int a) { return null; }\n}\n");
    bench.write(
        "app/src/x/Use.java",
        "package x;\n\nimport p.B;\n\nclass Use {\n    void run(B b) {\n        b.one().go();\n        var r = b.one();\n        r.go();\n        new B().one().go();\n        B.make(1).go();\n    }\n}\n",
    );
    const HOLDER: &str = "package p;\n\npublic class H {\n    public static R made() { return null; }\n}\n";
    let holder = bench.write("lib/src/p/H.java", HOLDER);
    bench.write("app/src/x/Static.java", "package x;\n\nimport static p.H.made;\n\nclass Static {\n    void run() {\n        made().go();\n    }\n}\n");
    let held = |to: &str| [edge("app/src/x/Static.java", 7, "lib/src/p/H.java", "made"), edge("app/src/x/Static.java", 7, to, "go")];
    let mut index = bench.open();
    let linked = |to: Option<&str>| -> Vec<Edge> {
        let mut edges: Vec<Edge> = held("lib/src/p/R.java").into();
        edges.extend([7, 8, 10].map(|line| edge("app/src/x/Use.java", line, "lib/src/p/B.java", "one")));
        edges.push(edge("app/src/x/Use.java", 10, "lib/src/p/B.java", "B"));
        edges.extend(to.into_iter().flat_map(|to| [7, 9, 10].map(|line| edge("app/src/x/Use.java", line, to, "go"))));
        edges.sort();
        edges
    };
    assert_eq!(confirmed_edges(&index), linked(Some("lib/src/p/R.java")));
    fs::write(&maker, MAKER.replace("public R one()", "public Q one()")).unwrap();
    bench.check(&mut index, &[maker.clone()], "change the return type");
    assert_eq!(confirmed_edges(&index), linked(Some("lib/src/p/Q.java")));
    fs::write(&maker, MAKER.replace("    public R one()", "    public Q one(int a) { return null; }\n    public R one()")).unwrap();
    bench.check(&mut index, &[maker.clone()], "add an overload returning another type");
    assert_eq!(confirmed_edges(&index), linked(Some("lib/src/p/R.java")));
    fs::write(&maker, MAKER.replace("public class B {\n    public R one()", "public class B<R> {\n    public R one()")).unwrap();
    bench.check(&mut index, &[maker.clone()], "return a type parameter");
    assert_eq!(confirmed_edges(&index), linked(None));
    fs::write(&maker, "package p;\n\npublic class B extends A {\n    public Q one(int a) { return null; }\n    public static R make() { return null; }\n}\n").unwrap();
    bench.check(&mut index, &[maker.clone()], "inherit the method Java chooses");
    let mut edges: Vec<Edge> = held("lib/src/p/R.java").into();
    edges.push(edge("app/src/x/Use.java", 10, "lib/src/p/B.java", "B"));
    edges.extend([7, 9, 10].map(|line| edge("app/src/x/Use.java", line, "lib/src/p/R.java", "go")));
    edges.extend([7, 8, 10].map(|line| edge("app/src/x/Use.java", line, "lib/src/p/A.java", "one")));
    edges.extend([edge("app/src/x/Use.java", 11, "lib/src/p/A.java", "make"), edge("app/src/x/Use.java", 11, "lib/src/p/Q.java", "go")]);
    edges.sort();
    assert_eq!(confirmed_edges(&index), edges);
    fs::write(&maker, MAKER).unwrap();
    bench.check(&mut index, &[maker], "restore the method");
    assert_eq!(confirmed_edges(&index), linked(Some("lib/src/p/R.java")));
    fs::write(&holder, HOLDER.replace("static R made()", "static Q made()")).unwrap();
    bench.check(&mut index, &[holder], "change the statically imported method's return type");
    let mut edges: Vec<Edge> = linked(Some("lib/src/p/R.java")).into_iter().filter(|edge| edge.0 != "app/src/x/Static.java").chain(held("lib/src/p/Q.java")).collect();
    edges.sort();
    assert_eq!(confirmed_edges(&index), edges);
}

/// A Java super(...) links to the superclass it builds, declared in another file of the package. A file may build several superclasses (rows named super, one per class).
/// super(...) in a class that names no superclass builds Object and links nowhere. Renaming the superclass in its own file drops only that link.
#[test]
fn java_super_calls_link_to_the_constructors_of_different_ancestors_per_file() {
    let mut bench = Bench::new("java-super");
    let base = bench.write("src/p/A.java", "package p;\n\nclass A {\n    A(int x) {}\n}\n");
    bench.write("src/p/C.java", "package p;\n\nclass C {}\n");
    bench.write(
        "src/p/B.java",
        "package p;\n\nclass B extends A {\n    B() { super(1); }\n    static class D extends C {\n        D() { super(); }\n    }\n    static class E implements Runnable {\n        E() { super(); }\n        public void run() {}\n    }\n}\n",
    );
    let mut index = bench.open();
    let (to_a, to_c) = (edge("src/p/B.java", 4, "src/p/A.java", "A"), edge("src/p/B.java", 6, "src/p/C.java", "C"));
    assert_eq!(confirmed_edges(&index), [to_a.clone(), to_c.clone()]);
    fs::write(&base, "package p;\n\nclass Z {\n    Z(int x) {}\n}\n").unwrap();
    bench.check(&mut index, &[base.clone()], "rename the superclass");
    assert_eq!(confirmed_edges(&index), [to_c.clone()]);
    fs::write(&base, "package p;\n\nclass A {\n    A(int x) {}\n}\n").unwrap();
    bench.check(&mut index, &[base], "restore it");
    assert_eq!(confirmed_edges(&index), [to_a, to_c]);
}

/// super(...) also links when the class names its superclass through the type around it (`Outer.In`), with its package, or by the simple name of a member type it imports or an enclosing class inherits (`java_types.rs`).
/// `new` of a type inside a member type, imported by name, links too.
/// The call is named `super`, and the superclass's callers show it, whether read from the stored links or worked out on the spot (`check` compares the two).
#[test]
fn java_a_super_call_links_to_a_superclass_named_through_its_holder_its_package_or_an_ancestor() {
    const OUTER: &str = "package p;\n\npublic class Outer {\n    public static class In {\n        public In(int x) {}\n        public static class Deep {}\n    }\n}\n";
    const BASE: &str = "package p;\n\npublic class Base extends Above {\n}\n";
    const ABOVE: &str = "package p;\n\npublic class Above {\n    protected static class Kept {}\n}\n";
    let mut bench = Bench::new("java-super-named");
    let outer = bench.write("lib/src/p/Outer.java", OUTER);
    let base = bench.write("lib/src/p/Base.java", BASE);
    let above = bench.write("lib/src/p/Above.java", ABOVE);
    bench.write(
        "app/src/x/Use.java",
        "package x;\n\nimport p.Outer;\n\nclass One extends Outer.In {\n    One() {\n        super(1);\n    }\n}\n\nclass Two extends p.Base {\n    Two() {\n        super();\n    }\n    static class Three extends Kept {\n        Three() {\n            super();\n        }\n    }\n}\n",
    );
    bench.write("app/src/x/Four.java", "package x;\n\nimport p.Outer.In;\nimport p.Outer.In.Deep;\n\nclass Four extends In {\n    Four() {\n        super(1);\n        new Deep();\n    }\n}\n");
    let mut index = bench.open();
    let (kept, whole, inner) = (edge("app/src/x/Use.java", 17, "lib/src/p/Above.java", "Kept"), edge("app/src/x/Use.java", 13, "lib/src/p/Base.java", "Base"), edge("app/src/x/Use.java", 7, "lib/src/p/Outer.java", "In"));
    let (imported, deep) = (edge("app/src/x/Four.java", 8, "lib/src/p/Outer.java", "In"), edge("app/src/x/Four.java", 9, "lib/src/p/Outer.java", "Deep"));
    let all = [imported.clone(), deep.clone(), inner.clone(), whole.clone(), kept.clone()];
    assert_eq!(confirmed_edges(&index), all);
    assert_eq!(callers_of(&index, "In", "lib/src/p/Outer.java"), ["app/src/x/Four.java:8 confirmed", "app/src/x/Use.java:7 confirmed"]);
    assert_eq!(callers_of(&index, "Kept", "lib/src/p/Above.java"), ["app/src/x/Use.java:17 confirmed"]);
    for (path, text, from, to, want, what) in [
        (&outer, OUTER, "In", "Out", vec![whole.clone(), kept.clone()], "rename the type inside and the constructor"),
        (&above, ABOVE, "Kept", "Gone", vec![imported.clone(), deep.clone(), inner.clone(), whole.clone()], "rename the inherited type"),
        (&base, BASE, " extends Above", "", vec![imported.clone(), deep.clone(), inner.clone(), whole.clone()], "drop the ancestor it is inherited from"),
    ] {
        fs::write(path, text.replace(from, to)).unwrap();
        bench.check(&mut index, &[path.clone()], what);
        assert_eq!(confirmed_edges(&index), want, "{what}");
        fs::write(path, text).unwrap();
        bench.check(&mut index, &[path.clone()], what);
        assert_eq!(confirmed_edges(&index), all, "{what}, undone");
    }
}

/// A Java class whose superclass is unknown (outside the repository and not in `rules/java-library.txt`) links a bare call to its own method when it declares exactly one method of that name
/// and the argument count fits (the user's "only one" rule). A second method of that name in the class drops the link; removing it brings the link back.
#[test]
fn java_a_bare_call_links_with_an_unread_ancestor_when_the_enclosing_class_has_the_only_method() {
    const OWN: &str = "package p;\n\nclass Failure extends org.ext.Failed {\n    private static String format(String fmt) { return fmt; }\n    static String make(String fmt) {\n        return format(fmt);\n    }\n}\n";
    let mut bench = Bench::new("java-only-one");
    let own = bench.write("src/p/Failure.java", OWN);
    let mut index = bench.open();
    let linked = vec![edge("src/p/Failure.java", 6, "src/p/Failure.java", "format")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&own, OWN.replace("    static String make", "    private static String format(Object fmt) { return null; }\n    static String make")).unwrap();
    bench.check(&mut index, &[own.clone()], "add a second format");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&own, OWN).unwrap();
    bench.check(&mut index, &[own], "remove it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// The "only one" rule holds for a call through a receiver too: `f.format(..)` on a parameter typed `Failure` (whose superclass is unknown) links to Failure's only format.
/// A receiver typed `Sub extends Failure` does not: Sub declares no format, and the rule covers only the class the receiver's type names.
/// A second format in Failure.java drops the link from the untouched Use.java; removing it brings the link back.
#[test]
fn java_a_call_through_a_receiver_links_with_an_unread_ancestor_when_the_receiver_type_has_the_only_method() {
    const OWN: &str = "package p;\n\npublic class Failure extends org.ext.Failed {\n    public String format(String fmt) { return fmt; }\n}\n";
    let mut bench = Bench::new("java-only-one-member");
    let own = bench.write("lib/src/p/Failure.java", OWN);
    bench.write("lib/src/p/Sub.java", "package p;\n\npublic class Sub extends Failure {\n}\n");
    bench.write("app/src/x/Use.java", "package x;\n\nimport p.Failure;\nimport p.Sub;\n\nclass Use {\n    void go(Failure f, Sub s) {\n        f.format(\"a\");\n        s.format(\"b\");\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/x/Use.java", 8, "lib/src/p/Failure.java", "format")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&own, OWN.replace("    public String format", "    public String format(Object o) { return null; }\n    public String format")).unwrap();
    bench.check(&mut index, &[own.clone()], "add a second format");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&own, OWN).unwrap();
    bench.check(&mut index, &[own], "remove it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// A Java class that names a superclass may still call a statically imported method by name: every enclosing class and its whole chain are read and none has a method of that name.
/// A class whose superclass is unknown (Other) may inherit one, so its call is not linked. RuntimeException is listed and has none (Listed).
/// An overload added to the holder (Help.java) is still resolved when the argument type selects one (`check("a")`), while an unread argument (`check(o.unknown())`) drops;
/// an inherited method of that name, of any argument count, added to the superclass (Base.java) shadows the static import and drops both.
#[test]
fn java_a_class_declaring_ancestors_links_to_a_static_imported_method_when_no_ancestor_has_the_name() {
    const HELP: &str = "package p;\n\npublic class Help {\n    public static void check(String s) {}\n}\n";
    const BASE: &str = "package p;\n\npublic class Base {\n}\n";
    let mut bench = Bench::new("java-static-past-ancestors");
    let help = bench.write("lib/src/p/Help.java", HELP);
    let base = bench.write("lib/src/p/Base.java", BASE);
    bench.write("app/src/x/Use.java", "package x;\n\nimport static p.Help.check;\n\nimport p.Base;\n\nclass Use extends Base {\n    class In {\n        void go(Object o) {\n            check(\"a\");\n            check(o.unknown());\n        }\n    }\n}\n");
    bench.write("app/src/x/Other.java", "package x;\n\nimport static p.Help.check;\n\nclass Other extends org.ext.Failed {\n    void go() {\n        check(\"b\");\n    }\n}\n");
    bench.write("app/src/x/Listed.java", "package x;\n\nimport static p.Help.check;\n\nclass Listed extends RuntimeException {\n    void go() {\n        check(\"c\");\n    }\n}\n");
    let mut index = bench.open();
    let listed = edge("app/src/x/Listed.java", 7, "lib/src/p/Help.java", "check");
    let both = vec![listed.clone(), edge("app/src/x/Use.java", 10, "lib/src/p/Help.java", "check"), edge("app/src/x/Use.java", 11, "lib/src/p/Help.java", "check")];
    let typed_only = vec![listed.clone(), edge("app/src/x/Use.java", 10, "lib/src/p/Help.java", "check")];
    assert_eq!(confirmed_edges(&index), both);
    fs::write(&help, HELP.replace("    public static void check(String s) {}", "    public static void check(String s) {}\n    public static void check(Object o) {}")).unwrap();
    bench.check(&mut index, &[help.clone()], "add an overload to the holder");
    assert_eq!(confirmed_edges(&index), typed_only, "check(\"a\") resolves by String argument type; check(o.unknown()) drops");
    fs::write(&help, HELP).unwrap();
    bench.check(&mut index, &[help], "remove it");
    assert_eq!(confirmed_edges(&index), both);
    fs::write(&base, BASE.replace("{\n}", "{\n    protected void check(int a, int b) {}\n}")).unwrap();
    bench.check(&mut index, &[base.clone()], "add a method of that name to the superclass");
    assert_eq!(confirmed_edges(&index), [listed]);
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[base], "remove that one");
    assert_eq!(confirmed_edges(&index), both);
}

/// A statically imported method whose holder has a superclass links across the repository superclass chain (`Holder extends Parent` and `Deep extends Mid extends Top`).
/// A fitting method of that name added to the superclass (Parent.java) still resolves calls whose argument type selects one (`make("a")`) while dropping calls with an unread argument (`make(o.unknown())`).
#[test]
fn java_when_the_owner_of_a_static_imported_method_declares_ancestors_they_are_searched_too() {
    const PARENT: &str = "package p;\n\npublic class Parent {\n}\n";
    let mut bench = Bench::new("java-static-holder-parent");
    let parent = bench.write("lib/src/p/Parent.java", PARENT);
    bench.write("lib/src/p/Holder.java", "package p;\n\npublic class Holder extends Parent {\n    public static Holder make(String s) { return null; }\n}\n");
    bench.write("lib/src/p/Top.java", "package p;\n\npublic class Top {\n}\n");
    bench.write("lib/src/p/Mid.java", "package p;\n\npublic class Mid extends Top {\n}\n");
    bench.write("lib/src/p/Deep.java", "package p;\n\npublic class Deep extends Mid {\n    public static Deep deep(String s) { return null; }\n}\n");
    bench.write("app/src/x/Use.java", "package x;\n\nimport static p.Deep.deep;\nimport static p.Holder.make;\n\nclass Use {\n    void go(Object o) {\n        make(\"a\");\n        make(o.unknown());\n        deep(\"b\");\n    }\n}\n");
    let mut index = bench.open();
    let all = vec![
        edge("app/src/x/Use.java", 8, "lib/src/p/Holder.java", "make"),
        edge("app/src/x/Use.java", 9, "lib/src/p/Holder.java", "make"),
        edge("app/src/x/Use.java", 10, "lib/src/p/Deep.java", "deep"),
    ];
    let after_overload = vec![
        edge("app/src/x/Use.java", 8, "lib/src/p/Holder.java", "make"),
        edge("app/src/x/Use.java", 10, "lib/src/p/Deep.java", "deep"),
    ];
    assert_eq!(confirmed_edges(&index), all);
    fs::write(&parent, PARENT.replace("{\n}", "{\n    public static Parent make(Object o) { return null; }\n}")).unwrap();
    bench.check(&mut index, &[parent.clone()], "add a fitting make to the superclass");
    assert_eq!(confirmed_edges(&index), after_overload);
    fs::write(&parent, PARENT).unwrap();
    bench.check(&mut index, &[parent], "remove it");
    assert_eq!(confirmed_edges(&index), all);
}

/// A Java call through a static field written after a type name (`Codec.STRICT.encode()`) links to a member of that field's written type.
/// Editing only the file declaring the type and its field (Codec.java) relinks the untouched Use.java: a new field type moves the link, and renaming the method drops it.
#[test]
fn java_calls_through_a_static_field_after_a_type_name_are_judged_again_when_the_file_declaring_the_field_changes() {
    const CODEC: &str = "package p;\n\npublic class Codec {\n    public static final Codec STRICT = null;\n    public void encode() {}\n}\n";
    let mut bench = Bench::new("java-type-field");
    let codec = bench.write("lib/src/p/Codec.java", CODEC);
    bench.write("lib/src/p/Other.java", "package p;\n\npublic class Other {\n    public void encode() {}\n}\n");
    bench.write("app/src/x/Use.java", "package x;\n\nimport p.Codec;\n\nclass Use {\n    void go() {\n        Codec.STRICT.encode();\n    }\n}\n");
    let mut index = bench.open();
    let through = |to: &str| vec![edge("app/src/x/Use.java", 7, to, "encode")];
    assert_eq!(confirmed_edges(&index), through("lib/src/p/Codec.java"));
    fs::write(&codec, CODEC.replace("public static final Codec STRICT = null;", "public static final Other STRICT = null;")).unwrap();
    bench.check(&mut index, &[codec.clone()], "change the field type");
    assert_eq!(confirmed_edges(&index), through("lib/src/p/Other.java"));
    fs::write(&codec, CODEC.replace("void encode()", "void write()")).unwrap();
    bench.check(&mut index, &[codec.clone()], "rename the method");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&codec, CODEC).unwrap();
    bench.check(&mut index, &[codec], "restore");
    assert_eq!(confirmed_edges(&index), through("lib/src/p/Codec.java"));
}

/// A Java parameter typed by a type parameter with one bound (`<T extends Api> void go(T t)`) has the bound's members: `t.run()` links to Api's run.
/// Editing only Api.java relinks the untouched Use.java: renaming run drops the link, restoring it brings the link back.
#[test]
fn java_calls_on_a_parameter_typed_by_a_type_parameter_with_one_bound_link_to_the_bounds_members() {
    const API: &str = "package p;\n\npublic interface Api {\n    void run();\n}\n";
    let mut bench = Bench::new("java-bound");
    let api = bench.write("lib/src/p/Api.java", API);
    bench.write("app/src/x/Use.java", "package x;\n\nimport p.Api;\n\nclass Use {\n    <T extends Api> void go(T t) {\n        t.run();\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/x/Use.java", 7, "lib/src/p/Api.java", "run")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&api, API.replace("void run()", "void stop()")).unwrap();
    bench.check(&mut index, &[api.clone()], "rename the method in the bound");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&api, API).unwrap();
    bench.check(&mut index, &[api], "restore it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// A Java field typed by its class's type parameter with one bound (`class Box<T extends Api> { T held; }`) has the bound's members inside that class: `held.run()` links to Api's run.
/// A subclass (Sub extends Box<Api>) reads the field through its own type argument, Api too.
/// Editing only Api.java relinks the untouched Box.java: renaming run drops the link, restoring it brings the link back.
#[test]
fn java_calls_on_a_field_typed_by_a_type_parameter_with_one_bound_link_to_the_bounds_members() {
    const API: &str = "package p;\n\npublic interface Api {\n    void run();\n}\n";
    let mut bench = Bench::new("java-bound-field");
    let api = bench.write("lib/src/p/Api.java", API);
    bench.write("app/src/x/Box.java", "package x;\n\nimport p.Api;\n\nclass Box<T extends Api> {\n    T held;\n    void go() {\n        held.run();\n        this.held.run();\n    }\n}\n");
    bench.write("app/src/x/Sub.java", "package x;\n\nimport p.Api;\n\nclass Sub extends Box<Api> {\n    void s() {\n        held.run();\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/x/Box.java", 8, "lib/src/p/Api.java", "run"), edge("app/src/x/Box.java", 9, "lib/src/p/Api.java", "run"), edge("app/src/x/Sub.java", 7, "lib/src/p/Api.java", "run")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&api, API.replace("void run()", "void stop()")).unwrap();
    bench.check(&mut index, &[api.clone()], "rename the method in the bound");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&api, API).unwrap();
    bench.check(&mut index, &[api], "restore it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// A Java bare call inside an inner class whose chain has no method of that name is the enclosing class's method (JLS 15.12.1).
/// Adding a method of that name to the inner class's interface in another file moves the call to the interface; removing it moves the call back.
#[test]
fn java_a_bare_call_in_an_inner_class_links_to_the_outer_classs_method_when_no_ancestor_has_it() {
    const FACE: &str = "package p;\n\npublic interface I {\n    void run();\n}\n";
    let mut bench = Bench::new("java-outward");
    let face = bench.write("src/p/I.java", FACE);
    bench.write("src/p/B.java", "package p;\n\nclass B {\n    void helper() {}\n    class In implements I {\n        public void run() {\n            helper();\n        }\n    }\n}\n");
    let mut index = bench.open();
    let outer = vec![edge("src/p/B.java", 7, "src/p/B.java", "helper")];
    assert_eq!(confirmed_edges(&index), outer);
    fs::write(&face, FACE.replace("    void run();\n", "    void run();\n    void helper();\n")).unwrap();
    bench.check(&mut index, &[face.clone()], "add helper to the interface");
    assert_eq!(confirmed_edges(&index), [edge("src/p/B.java", 7, "src/p/I.java", "helper")]);
    fs::write(&face, FACE).unwrap();
    bench.check(&mut index, &[face], "remove it");
    assert_eq!(confirmed_edges(&index), outer);
}

/// A Java bare call in an anonymous class body (new I() { }) whose T and T's ancestors have no method of that name is the method of the class around the body (JLS 15.12.1),
/// also through a second anonymous class around the first. Adding the method to I in another file moves the calls to I; removing it moves them back.
/// With T unread (Task, which no file declares; the JDK's types are read), the user's "only one" exception applies: that call links only while the class around declares one method of that name,
/// while the calls under the read I keep choosing by argument count.
#[test]
fn java_a_bare_call_in_an_anonymous_class_links_to_the_enclosing_classs_method_when_t_lacks_it() {
    const FACE: &str = "package p;\n\npublic interface I {\n    void run();\n}\n";
    const USE: &str = "package p;\n\nclass B {\n    void helper() {}\n    void go() {\n        new I() {\n            public void run() {\n                helper();\n                new I() {\n                    public void run() {\n                        helper();\n                    }\n                };\n            }\n        };\n        new Task() {\n            public void run() {\n                helper();\n            }\n        };\n    }\n}\n";
    let mut bench = Bench::new("java-anonymous");
    let face = bench.write("src/p/I.java", FACE);
    let used = bench.write("src/p/B.java", USE);
    let mut index = bench.open();
    let made = [edge("src/p/B.java", 6, "src/p/I.java", "I"), edge("src/p/B.java", 9, "src/p/I.java", "I")];
    let outer = vec![made[0].clone(), edge("src/p/B.java", 8, "src/p/B.java", "helper"), made[1].clone(), edge("src/p/B.java", 11, "src/p/B.java", "helper"), edge("src/p/B.java", 18, "src/p/B.java", "helper")];
    assert_eq!(confirmed_edges(&index), outer);
    fs::write(&face, FACE.replace("    void run();\n", "    void run();\n    default void helper() {}\n")).unwrap();
    bench.check(&mut index, &[face.clone()], "add helper to the interface");
    let moved = [made[0].clone(), edge("src/p/B.java", 8, "src/p/I.java", "helper"), made[1].clone(), edge("src/p/B.java", 11, "src/p/I.java", "helper"), edge("src/p/B.java", 18, "src/p/B.java", "helper")];
    assert_eq!(confirmed_edges(&index), moved);
    fs::write(&face, FACE).unwrap();
    bench.check(&mut index, &[face], "remove it");
    assert_eq!(confirmed_edges(&index), outer);
    fs::write(&used, USE.replace("    void helper() {}\n", "    void helper() {}\n    void helper(int n) {}\n")).unwrap();
    bench.check(&mut index, &[used.clone()], "add a second helper");
    let shifted = [edge("src/p/B.java", 7, "src/p/I.java", "I"), edge("src/p/B.java", 9, "src/p/B.java", "helper"), edge("src/p/B.java", 10, "src/p/I.java", "I"), edge("src/p/B.java", 12, "src/p/B.java", "helper")];
    assert_eq!(confirmed_edges(&index), shifted);
    fs::write(&used, USE).unwrap();
    bench.check(&mut index, &[used], "remove it");
    assert_eq!(confirmed_edges(&index), outer);
}

/// A Java member type may name as its ancestor a member type its outer class inherits (`class In extends Base`, Base declared in A, the outer class's superclass; JLS 8.5).
/// No import names Base, so `inherited` finds it among the outer class's ancestors. Renaming Base in A.java drops the link from the untouched B.java; restoring it brings it back.
#[test]
fn java_calls_in_a_class_extending_an_inner_type_inherited_by_the_outer_class_are_judged_again_when_the_file_declaring_it_changes() {
    const BASE: &str = "package p;\n\npublic class A {\n    public abstract class Base {\n        protected void shared() {}\n    }\n}\n";
    let mut bench = Bench::new("java-inherited-member-type");
    let base = bench.write("lib/src/p/A.java", BASE);
    bench.write("app/src/q/B.java", "package q;\n\nimport p.A;\n\nclass B extends A {\n    class In extends Base {\n        void go() {\n            shared();\n        }\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/q/B.java", 8, "lib/src/p/A.java", "shared")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&base, BASE.replace("class Base", "class Other")).unwrap();
    bench.check(&mut index, &[base.clone()], "rename the member type");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[base], "restore it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// `new Mid.In()` where Mid inherits the member type In from A links to In, in a file that names neither A nor its file.
#[test]
fn java_a_constructor_call_of_an_inherited_member_type_is_judged_again_when_the_files_giving_it_change() {
    const BASE: &str = "package p;\n\npublic class A {\n    public static class In {}\n}\n";
    const MID: &str = "package p;\n\npublic class Mid extends A {}\n";
    let mut bench = Bench::new("java-new-inherited");
    let base = bench.write("lib/src/p/A.java", BASE);
    let mid = bench.write("lib/src/p/Mid.java", MID);
    bench.write("app/src/q/B.java", "package q;\n\nimport p.Mid;\n\nclass B {\n    void go() {\n        new Mid.In();\n    }\n}\n");
    let mut index = bench.open();
    let to = |file: &'static str| vec![edge("app/src/q/B.java", 7, file, "In")];
    assert_eq!(confirmed_edges(&index), to("lib/src/p/A.java"));
    for (file, before, after, want, what) in [
        (&base, BASE, BASE.replace("class In", "class Out"), vec![], "rename the member type"),
        (&mid, MID, MID.replace(" extends A", ""), vec![], "drop the superclass"),
        (&mid, MID, MID.replace("{}", "{ public static class In {} }"), to("lib/src/p/Mid.java"), "declare the member type nearer"),
    ] {
        fs::write(file, after).unwrap();
        bench.check(&mut index, &[file.clone()], what);
        assert_eq!(confirmed_edges(&index), want, "{what}");
        fs::write(file, before).unwrap();
        bench.check(&mut index, &[file.clone()], "restore it");
        assert_eq!(confirmed_edges(&index), to("lib/src/p/A.java"), "{what}, restored");
    }
}

/// Two member types of one name in a file: `java_types.rs` tells by lines whose a member is. The rows of a method moved from one to the other stay the same.
#[test]
fn java_calls_on_one_of_two_member_types_of_one_name_are_judged_again_when_a_method_moves_between_them() {
    const TWO: &str = "package p;\n\npublic class T {\n    public static class A {\n        public static class In {\n            public void m() {}\n        }\n    }\n    public static class B {\n        public static class In {\n        }\n    }\n}\n";
    let mut bench = Bench::new("java-twin-members");
    let two = bench.write("lib/src/p/T.java", TWO);
    bench.write("app/src/q/Use.java", "package q;\n\nimport p.T;\n\nclass Use {\n    void go(T.A.In a, T.B.In b) {\n        a.m();\n        b.m();\n    }\n}\n");
    let mut index = bench.open();
    let from = |line| vec![edge("app/src/q/Use.java", line, "lib/src/p/T.java", "m")];
    assert_eq!(confirmed_edges(&index), from(7));
    let method = "            public void m() {}\n";
    let moved = TWO.replace(method, "").replacen("        }\n    }\n}", &format!("{method}        }}\n    }}\n}}"), 1);
    fs::write(&two, moved).unwrap();
    bench.check(&mut index, &[two.clone()], "move the method to the other type");
    assert_eq!(confirmed_edges(&index), from(8));
    fs::write(&two, TWO).unwrap();
    bench.check(&mut index, &[two], "move it back");
    assert_eq!(confirmed_edges(&index), from(7));
}

/// A Java class may name its superclass package-qualified (`extends p.A`) with no import row, so widening from A.java never reaches B.java.
/// The walk reaches I.m through the import of I; `inherited` reads A too. A method m added to A.java, which changes no type name, takes the call from I.m
/// (`java_types.rs` links it when the walk cannot climb to it), and removing it gives the call back to I.m.
#[test]
fn java_adding_a_method_to_a_package_qualified_ancestor_judges_inherited_calls_again() {
    const BASE: &str = "package p;\n\npublic class A {\n}\n";
    let mut bench = Bench::new("java-qualified-ancestor");
    let base = bench.write("lib/src/p/A.java", BASE);
    bench.write("lib/src/p/I.java", "package p;\n\npublic interface I {\n    void m();\n}\n");
    bench.write("app/src/q/B.java", "package q;\n\nimport p.I;\n\nabstract class B extends p.A implements I {\n    void go() {\n        m();\n    }\n}\n");
    let mut index = bench.open();
    let through = vec![edge("app/src/q/B.java", 7, "lib/src/p/I.java", "m")];
    assert_eq!(confirmed_edges(&index), through);
    fs::write(&base, BASE.replace("{\n}", "{\n    public void m() {}\n}")).unwrap();
    bench.check(&mut index, &[base.clone()], "add the method to the superclass");
    assert_eq!(confirmed_edges(&index), [edge("app/src/q/B.java", 7, "lib/src/p/A.java", "m")]);
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[base], "remove it");
    assert_eq!(confirmed_edges(&index), through);
}

/// A Java member type imported by a nested single-type import (`import p.T.In`) is a type name like a top-level one: calls through a parameter of that type
/// and static calls through its name link to its methods. Its import row points at T's export row `T.In`. Editing only T.java relinks the untouched Use.java:
/// a second type named In in T.java, or renaming In, drops the links.
#[test]
fn java_calls_through_an_imported_inner_type_are_judged_again_when_the_file_declaring_it_changes() {
    const KIND: &str = "package p;\n\npublic class T {\n    public static class In {\n        public void m() {}\n        public static void s() {}\n    }\n}\n";
    let mut bench = Bench::new("java-member-type");
    let kind = bench.write("lib/src/p/T.java", KIND);
    bench.write("app/src/x/Use.java", "package x;\n\nimport p.T.In;\n\nclass Use {\n    void go(In i) {\n        i.m();\n        In.s();\n    }\n}\n");
    let mut index = bench.open();
    let first = vec![edge("app/src/x/Use.java", 7, "lib/src/p/T.java", "m"), edge("app/src/x/Use.java", 8, "lib/src/p/T.java", "s")];
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&kind, KIND.replace("    }\n}", "    }\n    static class Other {\n        class In {}\n    }\n}")).unwrap();
    bench.check(&mut index, &[kind.clone()], "add a second type named In");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "remove it");
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&kind, KIND.replace("class In", "class Out")).unwrap();
    bench.check(&mut index, &[kind.clone()], "rename the member type");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind], "restore it");
    assert_eq!(confirmed_edges(&index), first);
}

/// A Java bare method call links to a statically imported method when no enclosing type has the name (STATIC_IMPORTED in query.rs).
/// Editing the file that declares the method breaks or restores links from files that were not edited, because links are computed at query time
/// from import rows, definitions and typed rows. No link when several static imports can supply the name, one is of an unknown class,
/// the name has two methods, the holder has a superclass, or an enclosing type has the name.
#[test]
fn java_editing_the_file_declaring_a_static_imported_method_links_its_calls_again() {
    let mut bench = Bench::new("java-static");
    let c = bench.write("lib/src/p/C.java", "package p;\n\npublic class C {\n    public static void m() {}\n}\n");
    bench.write("lib/src/p/D.java", "package p;\n\npublic class D {\n    public static void m() {}\n    public static void n() {}\n}\n");
    bench.write("app/src/x/One.java", "package x;\n\nimport static p.C.m;\n\nclass One {\n    void a() { m(); }\n}\n");
    bench.write("app/src/x/Star.java", "package x;\n\nimport static p.C.*;\nimport static p.D.n;\n\nclass Star {\n    void a() { m(); n(); }\n}\n");
    bench.write("app/src/x/Two.java", "package x;\n\nimport static p.C.*;\nimport static p.D.*;\n\nclass Two {\n    void a() { m(); }\n}\n");
    bench.write("app/src/x/Shadow.java", "package x;\n\nimport static p.C.m;\nimport static p.D.*;\n\nclass Shadow {\n    void a() { m(); }\n}\n");
    bench.write("app/src/x/Out.java", "package x;\n\nimport static p.C.*;\nimport static org.ext.Checks.*;\n\nclass Out {\n    void a() { m(); }\n}\n");
    bench.write("app/src/x/Own.java", "package x;\n\nimport static p.C.m;\n\nclass Own {\n    void m(int x) {}\n    class In { void a() { m(); } }\n}\n");
    let mut index = bench.open();
    // "caller file:line name>definition file:line"
    let linked = |index: &Index| -> Vec<String> {
        let mut found: Vec<String> = confirmed(index.db()).unwrap().into_iter().map(|(from, line, name, _, to, _, lines)| format!("{from}:{line} {name}>{to}:{}", lines.unwrap().0)).collect();
        found.sort();
        found
    };
    let both = [
        "app/src/x/One.java:6 m>lib/src/p/C.java:4",
        "app/src/x/Shadow.java:7 m>lib/src/p/C.java:4",
        "app/src/x/Star.java:7 m>lib/src/p/C.java:4",
        "app/src/x/Star.java:7 n>lib/src/p/D.java:5",
    ];
    let d_only = ["app/src/x/Star.java:7 n>lib/src/p/D.java:5"];
    assert_eq!(linked(&index), both, "no link for Two (C.* and D.* both supply m), Out (a * of an unknown class) or Own (an enclosing type has m); Shadow links to C.m (single-static-import shadows D.*)");

    for (text, what, want) in [
        // Overloads are told apart by argument count: m(int) does not fit m(), but varargs m(int...) does.
        ("public class C {\n    public static void m() {}\n    public static void m(int x) {}\n}", "add an overload with another count", &both[..]),
        // Varargs m(int...) fits m() too; then the argument types choose, and m() applies without varargs (`java_types.rs`).
        ("public class C {\n    public static void m() {}\n    public static void m(int... xs) {}\n}", "add a varargs overload that also fits", &both),
        // A static import takes static members only, so Two's m() is then D's.
        ("public class C {\n    public void m() {}\n}", "drop static", &["app/src/x/Star.java:7 n>lib/src/p/D.java:5", "app/src/x/Two.java:7 m>lib/src/p/D.java:4"]),
        // The unread superclass on C drops m(), while Star's n() still links because single-static-import D.n shadows C.*.
        ("public class C extends Base {\n    public static void m() {}\n}", "add a superclass", &d_only),
        // C no longer has m, so the wildcard import of C.* supplies no m; Two's m() is then D's.
        ("public class C {\n    public static class Inner { public static void m() {} }\n}", "move into a nested type", &["app/src/x/Shadow.java:7 m>lib/src/p/D.java:4", "app/src/x/Star.java:7 n>lib/src/p/D.java:5", "app/src/x/Two.java:7 m>lib/src/p/D.java:4"]),
        // The file set is unchanged but C.* stops resolving; Star's n() still links via single-static-import D.n shadowing C.*.
        ("public class E {\n    public static void m() {}\n}", "rename the top-level type", &d_only),
        ("public class C {\n    public static void m() {}\n}", "restore", &both),
    ] {
        fs::write(&c, format!("package p;\n\n{text}\n")).unwrap();
        bench.check(&mut index, &[c.clone()], what);
        assert_eq!(linked(&index), want, "{what}");
    }
    fs::remove_file(&c).unwrap();
    bench.check(&mut index, &[c.clone()], "delete the declaring file");
    assert_eq!(linked(&index), d_only);
}

/// Java overloads that fit the argument count alike are chosen by the arguments' types (`java_types.rs`, user decision 2026-12-18), and chosen again when only a file the choice reads changes:
/// the file declaring an argument's type (its ancestors), and the file declaring the methods (the imports that resolve its parameter types, which its shape does not hold,
/// including one outside the repository, read by its qualified name). The caller (Use.java) stays as it is.
#[test]
fn java_in_a_file_where_only_methods_changed_only_files_calling_those_names_are_judged_again() {
    const UTIL: &str = "package p;\n\npublic class U {\n    public static R one() { return null; }\n    public static void two() {}\n}\n";
    let mut bench = Bench::new("java-members");
    let util = bench.write("lib/src/p/U.java", UTIL);
    bench.write("lib/src/p/R.java", "package p;\n\npublic class R {\n    public void go() {}\n}\n");
    bench.write("lib/src/p/Q.java", "package p;\n\npublic class Q {\n    public void go() {}\n}\n");
    bench.write("app/src/x/One.java", "package x;\n\nimport p.U;\n\nclass One {\n    void run() {\n        U.one().go();\n    }\n}\n");
    bench.write("app/src/x/Two.java", "package x;\n\nimport p.U;\n\nclass Two {\n    void run() {\n        U.two();\n    }\n}\n");
    let mut index = bench.open();
    assert!(confirmed_edges(&index).contains(&edge("app/src/x/One.java", 7, "lib/src/p/R.java", "go")));
    // A method no file calls: only the edited file is judged again, within the refresh.
    fs::write(&util, UTIL.replace("    public static void two() {}", "    public static void two() {}\n    public static void three() {}")).unwrap();
    bench.check(&mut index, &[util.clone()], "add a method no file calls");
    assert_eq!(bench.marked, []);
    // A return type: the file calling that method is judged again (its chained call moves), the file calling only the other method is not.
    // The new type name also changes the edited file's import rows; only the method naming it reads them.
    fs::write(&util, UTIL.replace("public static R one()", "public static Q one()")).unwrap();
    bench.check(&mut index, &[util.clone()], "change a return type");
    assert_eq!(bench.marked, [("app/src/x/One.java".to_string(), false), ("lib/src/p/U.java".to_string(), false)]);
    assert!(confirmed_edges(&index).contains(&edge("app/src/x/One.java", 7, "lib/src/p/Q.java", "go")));
}

/// A Java call's value passed as an argument chooses among same-arity overloads by what the producing method returns, a primitive type included:
/// through a declared type (`s.isOpen()`), a chain (`s.self().isOpen()`), a field (`h.shop.isOpen()`) and a bare call looked up in the enclosing class's ancestors (`opened()`).
/// Editing Shop.java so isOpen returns a String leaves no overload applicable for the three calls through it, and the untouched Use.java drops those links; restoring it brings them back.
#[test]
fn java_a_call_value_argument_chooses_an_overload_by_the_return_type_of_the_method_it_calls() {
    const SHOP: &str = "package p;\n\npublic class Shop {\n    public boolean isOpen() { return true; }\n    public Shop self() { return this; }\n}\n";
    let mut bench = Bench::new("java-call-value-argument");
    bench.write("lib/src/p/Check.java", "package p;\n\npublic class Check {\n    public static void assertTrue(boolean b) {}\n    public static void assertTrue(java.util.function.BooleanSupplier s) {}\n}\n");
    let shop = bench.write("lib/src/p/Shop.java", SHOP);
    bench.write("lib/src/p/Holder.java", "package p;\n\npublic class Holder {\n    public Shop shop;\n}\n");
    bench.write("lib/src/p/Base.java", "package p;\n\npublic class Base {\n    protected boolean opened() { return true; }\n}\n");
    bench.write(
        "app/src/q/Use.java",
        "package q;\n\nimport p.*;\nimport static p.Check.assertTrue;\n\nclass Use extends Base {\n    void go(Shop s, Holder h) {\n        assertTrue(s.isOpen());\n        assertTrue(s.self().isOpen());\n        assertTrue(h.shop.isOpen());\n        assertTrue(opened());\n    }\n}\n",
    );
    let mut index = bench.open();
    let chosen = |index: &Index| -> Vec<u64> { confirmed_edges(index).into_iter().filter(|edge| edge.3 == "assertTrue").map(|edge| edge.1).collect() };
    assert_eq!(chosen(&index), [8, 9, 10, 11]);
    fs::write(&shop, SHOP.replace("public boolean isOpen()", "public String isOpen()")).unwrap();
    bench.check(&mut index, &[shop.clone()], "isOpen returns a String");
    assert_eq!(chosen(&index), [11]);
    fs::write(&shop, SHOP).unwrap();
    bench.check(&mut index, &[shop], "restore it");
    assert_eq!(chosen(&index), [8, 9, 10, 11]);
}

/// An annotation type element is a method that takes no arguments and returns its written type: `t.value()` links to it, and `t.kind().run()` follows its return type.
/// Editing Tag.java so kind() returns a type without run drops that link from the untouched Use.java; restoring it brings it back.
#[test]
fn java_annotation_elements_take_no_arguments_and_return_their_type() {
    const TAG: &str = "package p;\n\npublic @interface Tag {\n    String value();\n    Kind kind();\n}\n";
    let mut bench = Bench::new("java-annotation-element");
    let tag = bench.write("lib/src/p/Tag.java", TAG);
    bench.write("lib/src/p/Kind.java", "package p;\n\npublic class Kind {\n    public void run() {}\n}\n");
    bench.write("lib/src/p/Other.java", "package p;\n\npublic class Other {\n}\n");
    bench.write("app/src/q/Use.java", "package q;\n\nimport p.Tag;\n\nclass Use {\n    void go(Tag t) {\n        t.value();\n        t.kind().run();\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/q/Use.java", 7, "lib/src/p/Tag.java", "value"), edge("app/src/q/Use.java", 8, "lib/src/p/Kind.java", "run"), edge("app/src/q/Use.java", 8, "lib/src/p/Tag.java", "kind")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&tag, TAG.replace("Kind kind()", "Other kind()")).unwrap();
    bench.check(&mut index, &[tag.clone()], "kind returns Other");
    assert_eq!(confirmed_edges(&index), [linked[0].clone(), linked[2].clone()]);
    fs::write(&tag, TAG).unwrap();
    bench.check(&mut index, &[tag], "restore it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// A record component is a field of the record with an accessor returning its type: `this.kind.run()` in the record and `r.kind().run()` elsewhere follow it.
/// A bare call in the record body links to the method the record declares (`helper()`); a call of a compiler-made accessor (`kind()`, `r.name()`) links to nothing.
/// Editing R.java so the component has a type without run drops the link from the untouched Use.java; restoring it brings it back.
#[test]
fn java_record_components_are_typed_fields_with_accessors_and_calls_in_the_record_link_to_its_methods() {
    const R: &str = "package p;\n\npublic record R(Kind kind, String name) {\n    void go() {\n        helper();\n        kind();\n        this.kind.run();\n    }\n    void helper() {}\n}\n";
    let mut bench = Bench::new("java-record-components");
    let r = bench.write("lib/src/p/R.java", R);
    bench.write("lib/src/p/Kind.java", "package p;\n\npublic class Kind {\n    public void run() {}\n}\n");
    bench.write("lib/src/p/Other.java", "package p;\n\npublic class Other {\n}\n");
    bench.write("app/src/q/Use.java", "package q;\n\nimport p.R;\n\nclass Use {\n    void go(R r) {\n        r.kind().run();\n        r.name();\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/q/Use.java", 7, "lib/src/p/Kind.java", "run"), edge("lib/src/p/R.java", 5, "lib/src/p/R.java", "helper"), edge("lib/src/p/R.java", 7, "lib/src/p/Kind.java", "run")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&r, R.replace("R(Kind kind", "R(Other kind")).unwrap();
    bench.check(&mut index, &[r.clone()], "the component is an Other");
    assert_eq!(confirmed_edges(&index), [linked[1].clone()]);
    fs::write(&r, R).unwrap();
    bench.check(&mut index, &[r], "restore it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// A field read on a method's value (`a.make().out.run()`) moves the walk from the type the method returns to the field's type.
/// The method Java chooses for make is checked against the type it returns, not the field's type, so the call links; a field of another type drops it.
#[test]
fn java_a_field_read_on_a_method_value_is_followed_after_the_method_is_chosen() {
    const BOX: &str = "package p;\n\npublic class Box {\n    public Kind out;\n}\n";
    let mut bench = Bench::new("java-value-field");
    bench.write("lib/src/p/A.java", "package p;\n\npublic class A {\n    public Box make() { return null; }\n}\n");
    let boxed = bench.write("lib/src/p/Box.java", BOX);
    bench.write("lib/src/p/Kind.java", "package p;\n\npublic class Kind {\n    public void run() {}\n}\n");
    bench.write("lib/src/p/Other.java", "package p;\n\npublic class Other {\n}\n");
    bench.write("app/src/q/Use.java", "package q;\n\nimport p.A;\n\nclass Use {\n    void go(A a) {\n        a.make().out.run();\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/q/Use.java", 7, "lib/src/p/A.java", "make"), edge("app/src/q/Use.java", 7, "lib/src/p/Kind.java", "run")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&boxed, BOX.replace("Kind out", "Other out")).unwrap();
    bench.check(&mut index, &[boxed.clone()], "the field is an Other");
    assert_eq!(confirmed_edges(&index), [linked[0].clone()]);
    fs::write(&boxed, BOX).unwrap();
    bench.check(&mut index, &[boxed], "restore it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// An enum has a compiler-made valueOf(String) besides a valueOf it declares. The argument types choose between them:
/// `Style.valueOf(r)` with a Result links to the declared one, `Style.valueOf("A")` is the compiler-made one and links to nothing.
/// Editing Style.java so the declared one takes a CharSequence, which a Result is not, drops the link from the untouched Use.java.
#[test]
fn java_an_enum_valueof_overload_is_chosen_against_the_compiler_made_one_by_argument_type() {
    const STYLE: &str = "package p;\n\npublic enum Style {\n    A;\n    public static Style valueOf(Result r) { return A; }\n}\n";
    let mut bench = Bench::new("java-enum-valueof");
    let style = bench.write("lib/src/p/Style.java", STYLE);
    bench.write("lib/src/p/Result.java", "package p;\n\npublic class Result {\n}\n");
    bench.write("app/src/q/Use.java", "package q;\n\nimport p.*;\n\nclass Use {\n    void go(Result r) {\n        Style.valueOf(r);\n        Style.valueOf(\"A\");\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/q/Use.java", 7, "lib/src/p/Style.java", "valueOf")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&style, STYLE.replace("valueOf(Result r)", "valueOf(CharSequence r)")).unwrap();
    bench.check(&mut index, &[style.clone()], "valueOf takes a CharSequence");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&style, STYLE).unwrap();
    bench.check(&mut index, &[style], "restore it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// A call made on a value whose method only a later pass settles links to the method of the type that value has:
/// `Kit.engine("x").execute()`, where the argument type chooses among two engine methods, and `make().run()`, where make is found in the class's superclass.
/// Editing Kit.java so engine(String) returns a type without execute drops that link from the untouched Use.java; restoring it brings it back.
#[test]
fn java_a_call_on_a_value_settled_by_a_later_pass_links_through_the_type_of_that_value() {
    const KIT: &str = "package p;\n\npublic class Kit {\n    public static Builder engine(String id) { return null; }\n    public static Builder engine(Engine e) { return null; }\n}\n";
    let mut bench = Bench::new("java-later-value");
    let kit = bench.write("lib/src/p/Kit.java", KIT);
    bench.write("lib/src/p/Engine.java", "package p;\n\npublic class Engine {\n}\n");
    bench.write("lib/src/p/Builder.java", "package p;\n\npublic class Builder {\n    public void execute() {}\n}\n");
    bench.write("lib/src/p/Other.java", "package p;\n\npublic class Other {\n}\n");
    bench.write("lib/src/p/Base.java", "package p;\n\npublic class Base {\n    protected Builder make() { return null; }\n}\n");
    bench.write("app/src/q/Use.java", "package q;\n\nimport p.*;\n\nclass Use extends Base {\n    void go() {\n        Kit.engine(\"x\").execute();\n        make().execute();\n    }\n}\n");
    let mut index = bench.open();
    let chosen = |index: &Index| -> Vec<(u64, String)> { confirmed_edges(index).into_iter().filter(|edge| edge.3 == "execute").map(|edge| (edge.1, edge.2)).collect() };
    let builder = "lib/src/p/Builder.java".to_string();
    assert_eq!(chosen(&index), [(7, builder.clone()), (8, builder.clone())]);
    fs::write(&kit, KIT.replace("public static Builder engine(String id)", "public static Other engine(String id)")).unwrap();
    bench.check(&mut index, &[kit.clone()], "engine(String) returns an Other");
    assert_eq!(chosen(&index), [(8, builder.clone())]);
    fs::write(&kit, KIT).unwrap();
    bench.check(&mut index, &[kit], "restore it");
    assert_eq!(chosen(&index), [(7, builder.clone()), (8, builder)]);
}

#[test]
fn java_an_overload_chosen_by_argument_types_is_chosen_again_when_an_import_resolving_an_argument_ancestor_or_parameter_type_changes() {
    const D: &str = "package p;\n\nimport a.Foo;\n\npublic class D {\n    public static void f(Foo x) {}\n    public static void f(Object o) {}\n    public static void f(String s) {}\n}\n";
    const E: &str = "package p;\n\nimport java.util.List;\n\npublic class E {\n    public static void g(List x) {}\n    public static void g(Object o) {}\n}\n";
    const BAR: &str = "package a;\n\npublic class Bar {}\n";
    let mut bench = Bench::new("java-overload-types");
    let d = bench.write("src/p/D.java", D);
    let e = bench.write("src/p/E.java", E);
    bench.write("src/a/Foo.java", "package a;\n\npublic class Foo {}\n");
    bench.write("src/b/Foo.java", "package b;\n\npublic class Foo {}\n");
    bench.write("src/c/Other.java", "package c;\n\npublic class Other {}\n");
    let bar = bench.write("src/a/Bar.java", BAR);
    bench.write(
        "src/x/Use.java",
        "package x;\n\nimport a.Bar;\nimport a.Foo;\nimport p.D;\nimport p.E;\n\nclass Use {\n    void go(Foo foo, Bar bar, java.util.List xs) {\n        D.f(foo);\n        D.f(bar);\n        D.f(\"s\");\n        D.f(xs.get(0));\n        E.g(xs);\n    }\n}\n",
    );
    let mut index = bench.open();
    // "caller line>line of the linked definition"
    let linked = |index: &Index| -> Vec<String> {
        let mut found: Vec<String> = confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 == "src/x/Use.java").map(|link| format!("{}>{}", link.1, link.6.unwrap().0)).collect();
        found.sort();
        found
    };
    // Foo picks f(Foo), the most specific; Bar is none of Foo and String, so f(Object); a String literal picks f(String). xs is a raw List, so xs.get(0) is an Object: f(Object).
    // java.util.List is the List E imports, so g(List).
    let first = ["10>6", "11>7", "12>8", "13>7", "14>6"];
    assert_eq!(linked(&index), first);

    fs::write(&bar, "package a;\n\npublic class Bar extends Foo {}\n").unwrap();
    bench.check(&mut index, &[bar.clone()], "the argument's type gets an ancestor");
    assert_eq!(linked(&index), ["10>6", "11>6", "12>8", "13>7", "14>6"], "Bar is now a Foo, and f(Foo) is more specific than f(Object)");

    // D's text for the parameter type stays Foo; only its import moves to another Foo.
    fs::write(&d, D.replace("import a.Foo;", "import b.Foo;")).unwrap();
    bench.check(&mut index, &[d.clone()], "the parameter type's import changes");
    assert_eq!(linked(&index), ["10>7", "11>7", "12>8", "13>7", "14>6"], "a.Foo is not b.Foo, so f(Object)");

    // Package c has no Foo, so the parameter type is not read and nothing is chosen.
    fs::write(&d, D.replace("import a.Foo;", "import c.Foo;")).unwrap();
    bench.check(&mut index, &[d.clone()], "the parameter type's import is not answered");
    assert_eq!(linked(&index), ["14>6"], "an unread parameter type may accept any argument");

    fs::write(&d, D).unwrap();
    fs::write(&bar, BAR).unwrap();
    bench.check(&mut index, &[d, bar], "restored");
    assert_eq!(linked(&index), first);

    // java.awt.List is another type outside the repository, and java.util.List, which the JDK list holds with all its ancestors, is not one: g(Object).
    fs::write(&e, E.replace("java.util.List", "java.awt.List")).unwrap();
    bench.check(&mut index, &[e.clone()], "the parameter type's import moves to another type outside the repository");
    assert_eq!(linked(&index), ["10>6", "11>7", "12>8", "13>7", "14>7"]);
    fs::write(&e, E).unwrap();
    bench.check(&mut index, &[e], "restored");
    assert_eq!(linked(&index), first);
}

/// In Go, files in one folder whose `package` statements have the same name form one package. A bare call links to a name that exactly one file of that package defines.
/// When the package line or a top-level name changes, the definitions found by unedited files in the same folder are found again too.
#[test]
fn go_a_bare_call_links_to_a_name_only_one_file_of_the_same_package_defines() {
    let mut bench = Bench::new("go-package");
    bench.write("p/a.go", "package p\n\nfunc A() {\n\tb()\n\town()\n\ttwice()\n\thelper()\n\tlen(nil)\n\tfmt.Print()\n}\nfunc own() {}\n");
    let b = bench.write("p/b.go", "package p\n\nfunc b() { A() }\nfunc twice() {}\n");
    let c = bench.write("p/c.go", "package p\n\nfunc twice() {}\n");
    let test = bench.write("p/a_test.go", "package p_test\n\nfunc helper() {}\nfunc T() {\n\tA()\n\thelper()\n}\n");
    let far = bench.write("q/a.go", "package p\n\nfunc far() { b() }\n");
    let mut index = bench.open();
    // Lines asking for a bare call to be looked up in the package: "file name>defining file", where the defining file is empty if not linked.
    // Lines asking for a call's receiver name to be looked up as a package variable are produced separately by `named`.
    let rows = |index: &Index, named: &str| -> Vec<String> {
        let sql = format!(
            "SELECT f.path || ' ' || i.name || '>' || COALESCE(d.path, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file d ON d.id = i.def_file
              WHERE i.spec = '' AND i.local = i.name AND {named} EXISTS (SELECT 1 FROM call c WHERE c.file = i.file AND c.receiver = i.name) ORDER BY 1"
        );
        index.db().prepare(&sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let (asked, named) = (|index: &Index| rows(index, "NOT"), |index: &Index| rows(index, ""));
    // Names this file defines (own) are not looked up in the package. A call through a name that was not imported (fmt.Print) is not looked up among the same package's names.
    // Not linked: a name two files define (twice), a name another package in the same folder defines (helper seen from p, A seen from p_test), and a name a same-named package in another folder defines (b seen from q).
    assert_eq!(asked(&index), ["p/a.go b>p/b.go", "p/a.go helper>", "p/a.go len>", "p/a.go twice>", "p/a_test.go A>", "p/b.go A>p/a.go", "q/a.go b>"]);
    // That call's receiver name (fmt) is not the name of a package this file imports, so it is looked up as a variable declared by another file of the same package. No file declares it.
    assert_eq!(named(&index), ["p/a.go fmt>"]);
    let own = [edge("p/a.go", 5, "p/a.go", "own"), edge("p/a_test.go", 6, "p/a_test.go", "helper")];
    assert_eq!(confirmed_edges(&index), [vec![edge("p/a.go", 4, "p/b.go", "b")], own.to_vec(), vec![edge("p/b.go", 3, "p/a.go", "A")]].concat());
    assert_eq!(callers_of(&index, "twice", "p/b.go"), [] as [&str; 0]);

    fs::write(&b, "package other\n\nfunc b() { A() }\nfunc twice() {}\n").unwrap();
    let report = bench.check(&mut index, &[b.clone()], "package statement name changed");
    assert!(report.relinked > 0 && !report.structural, "links of unedited files are matched again: {report:?}");
    assert_eq!(asked(&index), ["p/a.go b>", "p/a.go helper>", "p/a.go len>", "p/a.go twice>p/c.go", "p/a_test.go A>", "p/b.go A>", "q/a.go b>"]);
    assert_eq!(confirmed_edges(&index), [vec![edge("p/a.go", 5, "p/a.go", "own"), edge("p/a.go", 6, "p/c.go", "twice")], own[1..].to_vec()].concat());

    fs::write(&b, "package p\n\nfunc twice() {}\n").unwrap();
    fs::write(&c, "package p\n\nfunc twice() {}\nfunc b() { A() }\n").unwrap();
    bench.check(&mut index, &[b.clone(), c.clone()], "function moved to another file of the same package");
    assert_eq!(asked(&index), ["p/a.go b>p/c.go", "p/a.go helper>", "p/a.go len>", "p/a.go twice>", "p/a_test.go A>", "p/c.go A>p/a.go", "q/a.go b>"]);

    fs::write(&b, "package p\n\nfunc twice() {}\nfunc b() {}\n").unwrap();
    let report = bench.check(&mut index, &[b.clone()], "name another file defines defined again");
    assert_eq!(report.relinked, 1, "{report:?}");
    assert_eq!(asked(&index)[0], "p/a.go b>", "a name two files define links to neither");
    assert_eq!(callers_of(&index, "b", "p/b.go"), [] as [&str; 0]);
    assert_eq!(callers_of(&index, "b", "p/c.go"), [] as [&str; 0]);
    fs::write(&b, "package p\n\nfunc twice() {}\n").unwrap();
    bench.check(&mut index, &[b.clone()], "second definition removed");
    assert_eq!(asked(&index)[0], "p/a.go b>p/c.go");
    assert_eq!(callers_of(&index, "b", "p/c.go"), ["p/a.go:4 confirmed"]);

    // A test package (p_test) defining the same name does not clash with p's name. Files of that package link to each other.
    let more = bench.write("p/b_test.go", "package p_test\n\nfunc b() {}\nfunc U() { helper() }\n");
    let report = bench.check(&mut index, &[more.clone()], "test package file added");
    assert_eq!((report.added, report.relinked), (1, 0), "{report:?}");
    assert_eq!(asked(&index), ["p/a.go b>p/c.go", "p/a.go helper>", "p/a.go len>", "p/a.go twice>", "p/a_test.go A>", "p/b_test.go helper>p/a_test.go", "p/c.go A>p/a.go", "q/a.go b>"]);

    fs::remove_file(&test).unwrap();
    let report = bench.check(&mut index, &[test], "file defining a name other files call deleted");
    assert_eq!((report.removed, report.relinked), (1, 1), "{report:?}");
    assert_eq!(asked(&index)[4], "p/b_test.go helper>");
    fs::remove_file(&more).unwrap();
    bench.check(&mut index, &[more], "last file of the package deleted");
    fs::remove_file(&far).unwrap();
    bench.check(&mut index, &[far], "last Go file of the folder deleted");
    fs::remove_file(&c).unwrap();
    bench.check(&mut index, &[c], "one of the two definitions of a name removed");
    assert_eq!(asked(&index), ["p/a.go b>", "p/a.go helper>", "p/a.go len>", "p/a.go twice>p/b.go"]);
    assert_eq!(confirmed_edges(&index), [edge("p/a.go", 5, "p/a.go", "own"), edge("p/a.go", 6, "p/b.go", "twice")]);
}

/// Go looks up a call through a package name (`p.X()`) in the one folder imported under the name p. For a named import, p is the given name;
/// for an unnamed import, p is the name in the imported folder's `package` statements. Names brought in by a dot import are looked up for bare calls.
/// When the imported folder's package line or top-level names change, the definitions found by unedited importing files are found again too.
#[test]
fn go_a_call_through_a_package_name_is_looked_up_in_the_one_folder_imported_under_that_name() {
    const MAIN: &str = "package main\n\nimport (\n\t\"example.com/m/client/v3\"\n\t\"example.com/m/mixed\"\n\t\"example.com/m/solo\"\n\tu \"example.com/m/util\"\n\t\"fmt\"\n)\n\n\
        func main() {\n\tclientv3.New()\n\tv3.New()\n\tclientv3.Twice()\n\tu.Dot()\n\tutil.Dot()\n\tmixed.F()\n\tsolo.One()\n\tsibling.Run()\n\tfmt.Println()\n\tu.min()\n}\n";
    let mut bench = Bench::new("go-selector");
    let module = bench.write("go.mod", "module example.com/m\n");
    let api = bench.write("client/v3/api.go", "package clientv3\n\nfunc New() {}\nfunc Twice() {}\n");
    let more = bench.write("client/v3/more.go", "package clientv3\n\nfunc Twice() {}\n");
    bench.write("client/v3/api_test.go", "package clientv3_test\n\nimport \"example.com/m/client/v3\"\n\nfunc T() { clientv3.New() }\n");
    bench.write("util/u.go", "package util\n\nfunc Dot() {}\nfunc New() {}\nfunc min() {}\n");
    let spare = bench.write("util/spare.go", "package util\n");
    bench.write("alt/a.go", "package util\n\nfunc Only() {}\n");
    bench.write("mixed/a.go", "package mixed\n\nfunc F() {}\n");
    bench.write("mixed/gen.go", "package main\n\nfunc main() {}\n");
    let solo = bench.write("solo/s.go", "package solo\n\nfunc One() {}\n");
    bench.write("sibling/s.go", "package sibling\n\nfunc Run() {}\n");
    let main = bench.write("app/main.go", MAIN);
    bench.write("app/vars.go", "package main\n\nvar sibling struct{}\n");
    bench.write("app/two.go", "package main\n\nimport (\n\t\"example.com/m/alt\"\n\t\"example.com/m/util\"\n)\n\nfunc two() {\n\tutil.Only()\n\tutil.Dot()\n}\n");
    let dot = bench.write("app/dot.go", "package main\n\nfunc dot() {\n\tDot()\n\tNew()\n\tmin()\n}\n");
    let mut index = bench.open();
    // Lines with an empty path: "file name called in this file>defining file", where the defining file is empty if not linked.
    // Lines asking for a call's receiver name to be looked up as a package variable are produced separately by `named`.
    let rows = |index: &Index, named: &str| -> Vec<String> {
        let sql = format!(
            "SELECT f.path || ' ' || i.local || '>' || COALESCE(d.path, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file d ON d.id = i.def_file
              WHERE i.spec = '' AND {named} (i.local = i.name AND EXISTS (SELECT 1 FROM call c WHERE c.file = i.file AND c.receiver = i.name)) ORDER BY 1"
        );
        index.db().prepare(&sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let (asked, named) = (|index: &Index| rows(index, "NOT"), |index: &Index| rows(index, ""));
    let linked = |index: &Index| -> Vec<String> { asked(index).into_iter().filter(|row| !row.ends_with('>')).collect() };
    // Linked: an unnamed import by the `package` statement's name (clientv3), not by the folder (client/v3), and a named import by the given name (u).
    // A test package (clientv3_test) importing its own folder and calling into it is linked too.
    // Not linked: the last path segment (v3), the original name of a named import (util), a name two files define (Twice), a folder with two `package` names (mixed),
    // a variable another file of the same package defines (sibling; a folder of that name exists but was not imported), a package outside the repository (fmt),
    // two folders imported under the same name (util) (two.go; even a name only one of them defines is not linked), a name of another folder called bare without a dot import (dot.go),
    // and a name the imported folder defines but that starts in lowercase so it is not visible outside (u.min; min in dot.go is still the predeclared min after the dot import is added).
    let first = [
        "app/dot.go Dot>", "app/dot.go New>", "app/dot.go min>",
        "app/main.go clientv3.New>client/v3/api.go", "app/main.go clientv3.Twice>", "app/main.go fmt.Println>", "app/main.go mixed.F>", "app/main.go sibling.Run>",
        "app/main.go solo.One>solo/s.go", "app/main.go u.Dot>util/u.go", "app/main.go u.min>", "app/main.go util.Dot>", "app/main.go v3.New>",
        "app/two.go util.Dot>", "app/two.go util.Only>",
        "client/v3/api_test.go clientv3.New>client/v3/api.go",
    ];
    assert_eq!(asked(&index), first);
    // A receiver name is also looked up as a package variable when it does not look like the name of a package this file imports. An imported package's name is taken as the given name (u) or the last path segment (mixed, solo, fmt).
    // When the last segment is a version number, the segment before it (client) is taken. So clientv3, v3 and util hidden by a given name are looked up too. Only sibling has a file declaring the variable, and its type is in a form that is not read, so the call does not link.
    assert_eq!(named(&index), ["app/main.go clientv3>", "app/main.go sibling>app/vars.go", "app/main.go util>", "app/main.go v3>", "client/v3/api_test.go clientv3>"]);
    let through = [edge("app/main.go", 12, "client/v3/api.go", "New"), edge("app/main.go", 15, "util/u.go", "Dot"), edge("app/main.go", 18, "solo/s.go", "One"), edge("client/v3/api_test.go", 5, "client/v3/api.go", "New")];
    assert_eq!(confirmed_edges(&index), through);
    // A call that linked to another definition (clientv3.New) is not listed as an unconfirmed call of a definition that only shares the name. Only v3.New, linked nowhere, is listed.
    assert_eq!(callers_of(&index, "New", "util/u.go"), ["app/main.go:13 unconfirmed"]);
    assert_eq!(callers_of(&index, "New", "client/v3/api.go"), ["app/main.go:12 confirmed", "client/v3/api_test.go:5 confirmed", "app/main.go:13 unconfirmed"]);

    fs::write(&dot, "package main\n\nimport . \"example.com/m/util\"\n\nfunc dot() {\n\tDot()\n\tNew()\n\tmin()\n}\n").unwrap();
    bench.check(&mut index, &[dot.clone()], "dot import added");
    assert_eq!(linked(&index)[..2], ["app/dot.go Dot>util/u.go", "app/dot.go New>util/u.go"]);
    let dotted = [edge("app/dot.go", 6, "util/u.go", "Dot"), edge("app/dot.go", 7, "util/u.go", "New")];
    assert_eq!(confirmed_edges(&index), [&dotted[..], &through[..]].concat());

    fs::write(&main, MAIN.replace("\t\"example.com/m/client/v3\"", "\tv3 \"example.com/m/client/v3\"")).unwrap();
    bench.check(&mut index, &[main.clone()], "name given to the import");
    assert_eq!(linked(&index)[2..], ["app/main.go solo.One>solo/s.go", "app/main.go u.Dot>util/u.go", "app/main.go v3.New>client/v3/api.go", "client/v3/api_test.go clientv3.New>client/v3/api.go"]);
    fs::write(&main, MAIN).unwrap();
    bench.check(&mut index, &[main.clone()], "given name removed");
    let settled = [&["app/dot.go Dot>util/u.go", "app/dot.go New>util/u.go"][..], &first[2..]].concat();
    assert_eq!(asked(&index), settled);

    fs::write(&spare, "package util\n\nfunc Dot() {}\n").unwrap();
    let report = bench.check(&mut index, &[spare.clone()], "another file of the imported folder defines the same name again");
    assert!((report.relinked, report.structural) == (2, false), "links of the two unedited importing files are matched again: {report:?}");
    assert_eq!(linked(&index), ["app/dot.go New>util/u.go", "app/main.go clientv3.New>client/v3/api.go", "app/main.go solo.One>solo/s.go", "client/v3/api_test.go clientv3.New>client/v3/api.go"]);
    assert_eq!(callers_of(&index, "Dot", "util/u.go"), ["app/main.go:15 unconfirmed", "app/main.go:16 unconfirmed", "app/two.go:10 unconfirmed"]);
    fs::write(&spare, "package util\n").unwrap();
    let report = bench.check(&mut index, &[spare], "second definition removed");
    assert_eq!(report.relinked, 2, "{report:?}");
    assert_eq!(asked(&index), settled);

    fs::write(&api, "package v3\n\nfunc New() {}\nfunc Twice() {}\n").unwrap();
    let report = bench.check(&mut index, &[api.clone()], "one file of the imported folder changed its package statement name");
    assert!((report.relinked, report.structural) == (2, false), "{report:?}");
    assert_eq!(linked(&index)[2..], ["app/main.go solo.One>solo/s.go", "app/main.go u.Dot>util/u.go"], "a folder with two package names links under neither");
    fs::write(&more, "package v3\n\nfunc Twice() {}\n").unwrap();
    let report = bench.check(&mut index, &[more.clone()], "the other files changed their package statement name too");
    assert_eq!(report.relinked, 1, "{report:?}");
    assert_eq!(linked(&index)[2..], ["app/main.go solo.One>solo/s.go", "app/main.go u.Dot>util/u.go", "app/main.go v3.New>client/v3/api.go"]);
    assert_eq!(callers_of(&index, "New", "client/v3/api.go"), ["app/main.go:13 confirmed", "app/main.go:12 unconfirmed", "client/v3/api_test.go:5 unconfirmed"]);
    fs::write(&api, "package clientv3\n\nfunc New() {}\nfunc Twice() {}\n").unwrap();
    fs::write(&more, "package clientv3\n\nfunc Twice() {}\n").unwrap();
    bench.check(&mut index, &[api, more], "package statement names restored");
    assert_eq!(asked(&index), settled);

    fs::write(&module, "module example.com/n\n").unwrap();
    let report = bench.check(&mut index, &[module.clone()], "module path changed");
    assert!(report.structural && report.relinked > 0, "{report:?}");
    assert_eq!(linked(&index), [] as [&str; 0], "when imports do not resolve to folders, neither calls through package names nor dot-imported names link");
    assert_eq!(confirmed_edges(&index), []);
    fs::write(&module, "module example.com/m\n").unwrap();
    bench.check(&mut index, &[module], "module path restored");
    assert_eq!(asked(&index), settled);

    fs::remove_file(&solo).unwrap();
    bench.check(&mut index, &[solo.clone()], "last Go file of the imported folder deleted");
    assert!(!linked(&index).iter().any(|row| row.contains("solo")));
    fs::write(&solo, "package solo\n\nfunc One() {}\n").unwrap();
    bench.check(&mut index, &[solo], "that file placed again");
    assert_eq!(asked(&index), settled);
    assert_eq!(confirmed_edges(&index), [&dotted[..], &through[..]].concat());
}

/// Go fixes one build (linux/amd64, cgo off), and names defined by files that build does not compile are not visible to other files.
/// When files defining the same name are split by build constraints, the one file that stays in the build is linked. The excluded file's definitions and the calls inside it stay in the index.
/// An excluded file does not look up other files' names either. Its calls link only to definitions in the same file.
/// Editing a build line or file name changes what that file exports, so definitions found by unedited files are found again too.
#[test]
fn go_names_defined_by_a_file_excluded_from_the_build_are_not_visible_to_other_files() {
    const OTHER: &str = "package p\n\nfunc twice() {}\nfunc Twice() {}\nfunc only() {}\nfunc inside() { only(); solo() }\n";
    const GENERATOR: &str = "package main\n\nfunc main() { Twice() }\n";
    let mut bench = Bench::new("go-build");
    bench.write("go.mod", "module example.com/m\n");
    bench.write("p/a.go", "package p\n\nfunc A() {\n\ttwice()\n\tonly()\n}\nfunc solo() {}\n");
    bench.write("p/b.go", "package p\n\nfunc twice() {}\nfunc Twice() {}\n");
    let other = bench.write("p/c.go", &format!("//go:build windows\n\n{OTHER}"));
    // A generator script excluded from the build. Its different `package` name does not blur the package name importers of this folder see.
    let generator = bench.write("p/gen.go", &format!("//go:build ignore\n\n{GENERATOR}"));
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q() { p.Twice() }\n");
    let mut index = bench.open();
    // Lines with an empty path: "file name called in this file>defining file", where the defining file is empty if not linked.
    let asked = |index: &Index| -> Vec<String> {
        let sql = "SELECT f.path || ' ' || i.local || '>' || COALESCE(d.path, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file d ON d.id = i.def_file WHERE i.spec = '' ORDER BY 1";
        index.db().prepare(sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    // Names two files define (twice, Twice) link to b.go, which stays in the build. A name only excluded files define (only) is not linked.
    // Excluded files (c.go, gen.go) write no empty-path lines. solo called by c.go is not linked even though only one remaining file defines it.
    let split = ["p/a.go only>", "p/a.go twice>p/b.go", "q/q.go p.Twice>p/b.go"];
    assert_eq!(asked(&index), split);
    let edges = [edge("p/a.go", 4, "p/b.go", "twice"), edge("p/c.go", 8, "p/c.go", "only"), edge("q/q.go", 5, "p/b.go", "Twice")];
    assert_eq!(confirmed_edges(&index), edges);
    // Asking by name also returns definitions in excluded files. Calls inside that file are confirmed, and bare calls from other files (line 5 of a.go) are not listed as calls of that definition.
    assert_eq!(callers_of(&index, "only", "p/c.go"), ["p/c.go:8 confirmed"]);
    assert_eq!(callers_of(&index, "twice", "p/c.go"), [] as [&str; 0]);
    assert_eq!(callers_of(&index, "twice", "p/b.go"), ["p/a.go:4 confirmed"]);
    assert_eq!(callers_of(&index, "solo", "p/a.go"), [] as [&str; 0]);

    fs::write(&other, OTHER).unwrap();
    let report = bench.check(&mut index, &[other.clone()], "build line removed");
    assert!(report.relinked == 3 && !report.structural, "links of the two unedited files are matched again: {report:?}");
    // Now both files stay in the build, so twice and Twice link nowhere. only has become a name one file defines.
    let both = ["p/a.go only>p/c.go", "p/a.go twice>", "p/c.go solo>p/a.go", "q/q.go p.Twice>"];
    assert_eq!(asked(&index), both);
    assert_eq!(confirmed_edges(&index), [edge("p/a.go", 5, "p/c.go", "only"), edge("p/c.go", 6, "p/a.go", "solo"), edge("p/c.go", 6, "p/c.go", "only")]);
    fs::write(&other, format!("//go:build windows\n\n{OTHER}")).unwrap();
    let report = bench.check(&mut index, &[other.clone()], "build line written again");
    assert_eq!(report.relinked, 3, "{report:?}");
    assert_eq!(asked(&index), split);
    assert_eq!(confirmed_edges(&index), edges);

    fs::write(&generator, GENERATOR).unwrap();
    bench.check(&mut index, &[generator.clone()], "build line removed from the file with another package name");
    assert_eq!(asked(&index), [&split[..2], &["p/gen.go Twice>", "q/q.go p.Twice>"]].concat(), "a folder with two `package` names links under neither");
    fs::write(&generator, format!("//go:build ignore\n\n{GENERATOR}")).unwrap();
    bench.check(&mut index, &[generator], "that build line written again");
    assert_eq!(asked(&index), split);

    fs::write(&other, OTHER).unwrap();
    bench.check(&mut index, &[other.clone()], "build line removed again");
    assert_eq!(asked(&index), both);
    let named = bench.repo.join("p/c_windows.go");
    fs::rename(&other, &named).unwrap();
    bench.check(&mut index, &[other.clone(), named.clone()], "another operating system written at the end of the file name");
    assert_eq!(asked(&index), split);
    assert_eq!(callers_of(&index, "only", "p/c_windows.go"), ["p/c_windows.go:6 confirmed"]);
    fs::rename(&named, &other).unwrap();
    bench.check(&mut index, &[named, other.clone()], "file name restored");
    assert_eq!(asked(&index), both);
    let skipped = bench.repo.join("p/_c.go");
    fs::rename(&other, &skipped).unwrap();
    bench.check(&mut index, &[other.clone(), skipped.clone()], "underscore written at the start of the file name");
    assert_eq!(asked(&index), split);
    fs::rename(&skipped, &other).unwrap();
    bench.check(&mut index, &[skipped, other.clone()], "file name restored");
    assert_eq!(asked(&index), both);

    fs::write(&other, OTHER.replacen("\n\n", "\n\nimport \"C\"\n\n", 1)).unwrap();
    bench.check(&mut index, &[other], "C imported");
    assert_eq!(asked(&index), split);
    assert_eq!(confirmed_edges(&index), edges);
}

/// Methods are also declared outside the file that defines the type. Editing a file declaring methods judges again the calls unedited files make through that type.
#[test]
fn go_methods_on_a_type_link_even_when_declared_in_another_file_of_the_same_package() {
    const KIND: &str = "package p\n\ntype T struct{}\n\nfunc (t *T) Own() {}\n";
    const FAR: &str = "package p\n\nfunc (t *T) Far() {}\n";
    let mut bench = Bench::new("go-member");
    bench.write("go.mod", "module example.com/m\n");
    let kind = bench.write("p/t.go", KIND);
    let far = bench.write("p/far.go", FAR);
    bench.write("p/use.go", "package p\n\nfunc use(t *T) {\n\tt.Far()\n\tt.Own()\n}\nfunc (t *T) Mine() {\n\tt.Far()\n\tt.Mine()\n}\n");
    // The type parameter T is not the package's T. Own called on such a value does not link to T's method.
    bench.write("p/gen.go", "package p\n\nfunc g[T any](x T) {\n\tx.Own()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(t *p.T) {\n\tt.Far()\n\tt.Own()\n}\n");
    let mut index = bench.open();
    // The confirmed links when the file declaring Far is `far`. None means nothing links through Far.
    // Even when the type is not found (`typed` false), the call links to a method (Mine) the calling file attached to a type of that name.
    let linked = |far: Option<&str>, typed: bool| -> Vec<Edge> {
        let far = far.filter(|_| typed);
        let mut edges = vec![edge("p/use.go", 9, "p/use.go", "Mine")];
        edges.extend(far.into_iter().flat_map(|far| [edge("p/use.go", 4, far, "Far"), edge("p/use.go", 8, far, "Far"), edge("q/q.go", 6, far, "Far")]));
        edges.extend([edge("p/use.go", 5, "p/t.go", "Own"), edge("q/q.go", 7, "p/t.go", "Own")].into_iter().filter(|_| typed));
        edges.sort();
        edges
    };
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    assert_eq!(callers_of(&index, "Far", "p/far.go"), ["p/use.go:4 confirmed", "p/use.go:8 confirmed", "q/q.go:6 confirmed"]);

    let near = bench.repo.join("p/near.go");
    fs::write(&far, "package p\n").unwrap();
    fs::write(&near, FAR).unwrap();
    bench.check(&mut index, &[far.clone(), near.clone()], "method moved to another file of the same package");
    assert_eq!(confirmed_edges(&index), linked(Some("p/near.go"), true));
    fs::remove_file(&near).unwrap();
    fs::write(&far, FAR).unwrap();
    bench.check(&mut index, &[near, far.clone()], "method moved back");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    fs::write(&far, "package p\n\nfunc helper() {}\n").unwrap();
    bench.check(&mut index, &[far.clone()], "last method on another file's type removed");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    fs::write(&far, FAR).unwrap();
    bench.check(&mut index, &[far.clone()], "that method written again");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    // Rename just one method. The lines in that file that looked up the type name stay the same. Calls of unedited files are judged again only if widening goes from that file to the file defining the type.
    fs::write(&far, format!("{FAR}func (t *T) Other() {{}}\n")).unwrap();
    bench.check(&mut index, &[far.clone()], "another method written on the same type");
    fs::write(&far, format!("{}func (t *T) Other() {{}}\n", FAR.replace("Far", "Farther"))).unwrap();
    bench.check(&mut index, &[far.clone()], "one of the two methods renamed");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    fs::write(&far, FAR).unwrap();
    bench.check(&mut index, &[far.clone()], "name restored");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    // A method declared by a file excluded from the build is not reachable from other files. No line is written asking to look up the type name in the package.
    let named = bench.repo.join("p/far_windows.go");
    fs::rename(&far, &named).unwrap();
    bench.check(&mut index, &[far.clone(), named.clone()], "another operating system written at the end of the method file's name");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    fs::rename(&named, &far).unwrap();
    bench.check(&mut index, &[named, far.clone()], "file name restored");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    // A file declaring only methods keeps the same exports and definitions even with a build line. Only the lines that looked up the type name change.
    fs::write(&far, format!("//go:build windows\n\n{FAR}")).unwrap();
    bench.check(&mut index, &[far.clone()], "build line written in the methods-only file");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    fs::write(&far, FAR).unwrap();
    bench.check(&mut index, &[far.clone()], "that build line removed");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    // Two files declare one method and the build the index reads cannot tell them apart. Neither is linked. Deleting one links to the remaining one again.
    let twin = bench.write("p/far_too.go", &format!("//go:build !tiny\n\n{FAR}"));
    bench.check(&mut index, &[twin.clone()], "file declaring the same method added");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    assert_eq!(callers_of(&index, "Far", "p/far.go"), ["p/use.go:4 unconfirmed", "p/use.go:8 unconfirmed", "q/q.go:6 unconfirmed"]);
    fs::remove_file(&twin).unwrap();
    bench.check(&mut index, &[twin], "that file deleted");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    fs::remove_file(&kind).unwrap();
    bench.check(&mut index, &[kind.clone()], "file defining the type deleted");
    assert_eq!(confirmed_edges(&index), linked(None, false));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind], "that file placed again");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    // A type name defined by two files that stay in the build is looked up in neither file.
    let again = bench.write("p/t_too.go", "package p\n\ntype T struct{}\n");
    bench.check(&mut index, &[again.clone()], "file defining the same type added");
    assert_eq!(confirmed_edges(&index), linked(None, false));
    fs::remove_file(&again).unwrap();
    bench.check(&mut index, &[again], "that file deleted");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    // A line that looked up a method's owner comes to point at another file though neither the file writing that line nor the calling file changed. Calls that came through the file that line pointed at are judged again.
    // Go cannot attach methods to another package's type. The index reads what is written, so even with a file that attaches methods to a type brought in by a dot import the refreshed index must equal the re-indexed one.
    let odd = [bench.write("e/odd.go", "package e\n\nimport . \"example.com/m/p\"\n\nfunc (t *T) Odd() {}\n"), bench.write("p/odd.go", "package p\n\nfunc odd(t *T) {\n\tt.Odd()\n}\n")];
    bench.check(&mut index, &odd, "file attaching a method to a dot-imported type added");
    let mut reached = linked(Some("p/far.go"), true);
    reached.insert(0, edge("p/odd.go", 4, "e/odd.go", "Odd"));
    assert_eq!(confirmed_edges(&index), reached);
    let nearer = bench.write("e/t.go", "package e\n\ntype T struct{}\n");
    bench.check(&mut index, &[nearer.clone()], "that file's package defines a type of the same name");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    fs::remove_file(&nearer).unwrap();
    bench.check(&mut index, &[nearer], "that definition removed");
    assert_eq!(confirmed_edges(&index), reached);
}

/// In Go, when the folder a package name in a return type points to changes, calls through that value are judged again even if the lines the declaring file shows other files are unchanged.
/// This edit changes only an import line's path. Top-level names and the return type text (`a.T`) stay; only the definition that name links to changes.
#[test]
fn go_calls_are_judged_again_when_the_folder_a_package_in_a_return_type_points_to_changes() {
    const NEW: &str = "package k\n\nimport a \"example.com/m/a\"\n\nfunc New() a.T { return a.T{} }\n";
    let mut bench = Bench::new("go-import-swap");
    bench.write("go.mod", "module example.com/m\n");
    for folder in ["a", "b"] {
        bench.write(&format!("{folder}/t.go"), &format!("package {folder}\n\ntype T struct{{}}\n\nfunc (t T) M() {{}}\n"));
    }
    let new = bench.write("k/new.go", NEW);
    bench.write("k/use.go", "package k\n\nfunc use() { New().M() }\n");
    let mut index = bench.open();
    let linked = |to: &str| {
        let mut edges = vec![edge("k/use.go", 3, "k/new.go", "New"), edge("k/use.go", 3, to, "M")];
        edges.sort();
        edges
    };
    assert_eq!(confirmed_edges(&index), linked("a/t.go"));
    fs::write(&new, NEW.replace("m/a\"", "m/b\"")).unwrap();
    bench.check(&mut index, &[new.clone()], "only the import line's path changed");
    assert_eq!(confirmed_edges(&index), linked("b/t.go"));
}

/// In Go, a call through an element taken from a container follows the element type where the container was declared. Editing the file declaring the container judges it again without editing the calling file.
/// hold.go declares every container: a field, a named container, a top-level variable, a function returning a map, and a function returning a channel. The calling files (use.go, q.go) are never edited.
#[test]
fn go_calls_through_an_element_taken_from_a_container_are_judged_again_when_the_file_declaring_the_container_changes() {
    const HOLD: &str = "package p\n\ntype S struct {\n\titems []*T\n}\n\ntype Ts []*T\n\nvar all = map[string]*T{}\n\nfunc Each() map[string]*T { return nil }\n\nfunc Feed() chan *T { return nil }\n";
    let mut bench = Bench::new("go-elements");
    bench.write("go.mod", "module example.com/m\n");
    bench.write("p/t.go", "package p\n\ntype T struct{}\n\nfunc (t *T) M() {}\n");
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u *U) M() {}\n");
    let hold = bench.write("p/hold.go", HOLD);
    bench.write("p/use.go", "package p\n\nfunc use(s *S, ts Ts) {\n\ts.items[0].M()\n\tfor _, x := range s.items {\n\t\tx.M()\n\t}\n\tts[0].M()\n\tall[\"k\"].M()\n\tfor _, x := range Each() {\n\t\tx.M()\n\t}\n\tx := <-Feed()\n\tx.M()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(s *p.S) {\n\tfor _, x := range p.Each() {\n\t\tx.M()\n\t}\n\ty := <-p.Feed()\n\ty.M()\n}\n");
    let mut index = bench.open();
    // The confirmed links when the file defines M for the field's element (field), the elements of the named container and variable (named), the element of the returned map (each), and the value received from the channel (feed).
    let linked = |field: Option<&str>, named: Option<&str>, each: Option<&str>, feed: Option<&str>| -> Vec<Edge> {
        let through = |file: &'static str, lines: &[u64], to: Option<&str>| -> Vec<Edge> { to.into_iter().flat_map(|to| lines.iter().map(move |&line| edge(file, line, to, "M"))).collect() };
        let mut edges = vec![edge("p/use.go", 10, "p/hold.go", "Each"), edge("p/use.go", 13, "p/hold.go", "Feed"), edge("q/q.go", 6, "p/hold.go", "Each"), edge("q/q.go", 9, "p/hold.go", "Feed")];
        edges.extend(through("p/use.go", &[4, 6], field));
        edges.extend(through("p/use.go", &[8, 9], named));
        edges.extend(through("p/use.go", &[11], each).into_iter().chain(through("q/q.go", &[7], each)));
        edges.extend(through("p/use.go", &[14], feed).into_iter().chain(through("q/q.go", &[10], feed)));
        edges.sort();
        edges
    };
    let (t, u) = (Some("p/t.go"), Some("p/u.go"));
    let first = linked(t, t, t, t);
    assert_eq!(confirmed_edges(&index), first);

    // Change the element type of the container declared in the field.
    fs::write(&hold, HOLD.replace("items []*T", "items []*U")).unwrap();
    bench.check(&mut index, &[hold.clone()], "element type of the field's container changed");
    assert_eq!(confirmed_edges(&index), linked(u, t, t, t));
    // Once it is no longer a container, calls on taken elements do not link. The same goes for containers whose element cannot be read.
    for (written, what) in [("items *T", "field changed to a non-container"), ("items []func() *T", "field changed to a container whose element cannot be read")] {
        fs::write(&hold, HOLD.replace("items []*T", written)).unwrap();
        bench.check(&mut index, &[hold.clone()], what);
        assert_eq!(confirmed_edges(&index), linked(None, t, t, t), "{what}");
    }
    // Change the element type of the named container and of the variable's container. With an added layer, what is taken once is still a container.
    fs::write(&hold, HOLD.replace("Ts []*T", "Ts []*U").replace("map[string]*T{}", "map[string]*U{}")).unwrap();
    bench.check(&mut index, &[hold.clone()], "element type of the named container and the variable changed");
    assert_eq!(confirmed_edges(&index), linked(t, u, t, t));
    fs::write(&hold, HOLD.replace("Ts []*T", "Ts [][]*T").replace("map[string]*T{}", "map[string][]*T{}")).unwrap();
    bench.check(&mut index, &[hold.clone()], "layer added to the named container and the variable's container");
    assert_eq!(confirmed_edges(&index), linked(t, None, t, t));
    // Change the container the function returns. The file in another package (q.go) is judged again too. Turning the channel into a slice stops values received and taken from linking.
    fs::write(&hold, HOLD.replace("func Each() map[string]*T", "func Each() []*U").replace("chan *T", "[]*T")).unwrap();
    bench.check(&mut index, &[hold.clone()], "container the function returns changed");
    assert_eq!(confirmed_edges(&index), linked(t, t, u, None));
    fs::write(&hold, HOLD.replace("chan *T", "<-chan U")).unwrap();
    bench.check(&mut index, &[hold.clone()], "element type of the channel the function returns changed");
    assert_eq!(confirmed_edges(&index), linked(t, t, t, u));
    fs::write(&hold, HOLD).unwrap();
    bench.check(&mut index, &[hold.clone()], "all containers restored");
    assert_eq!(confirmed_edges(&index), first);
}

/// In Go, a call through a value a call returned follows the return type of the definition that produced the value. When that type changes, it is judged again without editing the calling file.
/// The calling file (use.go) looks up only the function G by name. The type T that G returns, T's method M, and the type M returns are each in a different file.
#[test]
fn go_calls_through_a_value_a_call_returned_are_judged_again_when_the_return_type_changes() {
    const M: &str = "package p\n\nfunc (t *T) M() *U { return nil }\n";
    const G: &str = "package p\n\nfunc G() *T { return nil }\n";
    const KIND: &str = "package p\n\ntype T struct{}\n\nfunc (t *T) Own() *U { return nil }\n";
    let mut bench = Bench::new("go-returns");
    bench.write("go.mod", "module example.com/m\n");
    let kind = bench.write("p/t.go", KIND);
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u *U) N() {}\n");
    bench.write("p/v.go", "package p\n\ntype V struct{}\n\nfunc (v *V) N() {}\n");
    let m = bench.write("p/m.go", M);
    let g = bench.write("p/g.go", G);
    bench.write("p/use.go", "package p\n\nfunc use() {\n\ty := G()\n\tx := y.M()\n\tx.N()\n\tG().M().N()\n}\n");
    // Calls starting from a variable declared with a type. They do not go through G.
    bench.write("p/lit.go", "package p\n\nfunc lit() {\n\tz := &T{}\n\tz.M().N()\n\tz.Own().N()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q() {\n\ty := p.G()\n\tx, ok := y.M(), true\n\tx.N()\n\tw := y.M()\n\tw.N()\n\tp.G().M().N()\n}\n");
    let mut index = bench.open();
    // The confirmed links when the file defining G is g and G returns T (chained), the file confirming M is m, and the files defining N on the values M and Own return are n and own.
    // In a declaration with two values (q.go line 7), x receives the first.
    let linked = |g: Option<&str>, chained: bool, m: Option<&str>, n: Option<&str>, own: Option<&str>| -> Vec<Edge> {
        let mut edges: Vec<Edge> = g.into_iter().flat_map(|g| [edge("p/use.go", 4, g, "G"), edge("p/use.go", 7, g, "G"), edge("q/q.go", 6, g, "G"), edge("q/q.go", 11, g, "G")]).collect();
        let through = |file: &'static str, lines: &[u64], to: Option<&str>, name: &str| -> Vec<Edge> { to.into_iter().flat_map(|to| lines.iter().map(move |&line| edge(file, line, to, name))).collect() };
        edges.extend(through("p/lit.go", &[5], m, "M"));
        edges.extend(through("p/lit.go", &[5], m.and(n), "N"));
        edges.push(edge("p/lit.go", 6, "p/t.go", "Own"));
        edges.extend(through("p/lit.go", &[6], own, "N"));
        if chained && g.is_some() {
            edges.extend(through("p/use.go", &[5, 7], m, "M"));
            edges.extend(through("q/q.go", &[7, 9, 11], m, "M"));
            edges.extend(through("p/use.go", &[6, 7], n, "N"));
            edges.extend(through("q/q.go", &[8, 10, 11], n, "N"));
        }
        edges.sort();
        edges
    };
    let (g_at, m_at, u, v) = (Some("p/g.go"), Some("p/m.go"), Some("p/u.go"), Some("p/v.go"));
    let first = linked(g_at, true, m_at, u, u);
    assert_eq!(confirmed_edges(&index), first);
    assert_eq!(callers_of(&index, "N", "p/u.go"), ["p/lit.go:5 confirmed", "p/lit.go:6 confirmed", "p/use.go:6 confirmed", "p/use.go:7 confirmed", "q/q.go:8 confirmed", "q/q.go:10 confirmed", "q/q.go:11 confirmed"]);

    // The method lies outside the file that defines the type. Changing the type it returns judges again calls three files away (use.go looks up only G; G is in g.go, T in t.go, M in m.go).
    fs::write(&m, M.replace("*U", "*V")).unwrap();
    bench.check(&mut index, &[m.clone()], "type returned by a method outside the type's file changed");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, v, u));
    fs::write(&m, M.replace("*U", "[]U")).unwrap();
    bench.check(&mut index, &[m.clone()], "that method returns a slice");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, None, u));
    fs::write(&m, M).unwrap();
    bench.check(&mut index, &[m.clone()], "that method's return type restored");
    assert_eq!(confirmed_edges(&index), first);
    // The same goes for a method declared in the file that defines the type.
    fs::write(&kind, KIND.replace("*U", "V")).unwrap();
    bench.check(&mut index, &[kind.clone()], "type returned by a method in the type's file changed");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, u, v));
    // Several values together have no methods.
    fs::write(&kind, KIND.replace("*U", "(V, error)")).unwrap();
    bench.check(&mut index, &[kind.clone()], "a second result written on that method");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, u, None));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "that method's return type restored");

    // Change the type the function returns. Calls through that value in another file of the same package (use.go) and in a file of another package (q.go) are judged again. U has no M.
    fs::write(&g, G.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[g.clone()], "type the function returns changed");
    assert_eq!(confirmed_edges(&index), linked(g_at, false, m_at, u, u));
    fs::write(&g, G.replace("func G() *T", "func G[T any]() *T")).unwrap();
    bench.check(&mut index, &[g.clone()], "the function's type parameter hides the return type's name");
    assert_eq!(confirmed_edges(&index), linked(g_at, false, m_at, u, u));
    fs::write(&g, G).unwrap();
    bench.check(&mut index, &[g.clone()], "function's return type restored");
    assert_eq!(confirmed_edges(&index), first);
    // Move the function to another file of the same package.
    let moved = bench.repo.join("p/g_moved.go");
    fs::write(&g, "package p\n").unwrap();
    fs::write(&moved, G).unwrap();
    bench.check(&mut index, &[g.clone(), moved.clone()], "function moved to another file of the same package");
    assert_eq!(confirmed_edges(&index), linked(Some("p/g_moved.go"), true, m_at, u, u));
    // When two files define the function, neither is linked. Calls through its value do not link either.
    fs::write(&g, G.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[g.clone()], "same function defined again returning another type");
    assert_eq!(confirmed_edges(&index), linked(None, false, m_at, u, u));
    fs::remove_file(&moved).unwrap();
    fs::write(&g, G).unwrap();
    bench.check(&mut index, &[moved, g.clone()], "function moved back");
    assert_eq!(confirmed_edges(&index), first);

    // Two files declare one method and the build the index reads cannot tell them apart (a file using cgo and one that does not). The two methods return different types, both of which have N.
    // Neither M nor N on the value M returns is confirmed. Without knowing which file is in the build, the value's type is unknown too.
    let twin = bench.write("p/m_too.go", &format!("//go:build !tiny\n\n{}", M.replace("*U", "*V")));
    bench.check(&mut index, &[twin.clone()], "file declaring the same method returning another type added");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, None, None, u));
    assert_eq!(callers_of(&index, "N", "p/v.go"), ["p/lit.go:5 unconfirmed", "p/use.go:6 unconfirmed", "p/use.go:7 unconfirmed", "q/q.go:8 unconfirmed", "q/q.go:10 unconfirmed", "q/q.go:11 unconfirmed"]);
    // The same when both methods return the same type.
    fs::write(&twin, format!("//go:build !tiny\n\n{M}")).unwrap();
    bench.check(&mut index, &[twin.clone()], "both files' methods return the same type");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, None, None, u));
    assert_eq!(callers_of(&index, "M", "p/m.go"), ["p/lit.go:5 unconfirmed", "p/use.go:5 unconfirmed", "p/use.go:7 unconfirmed", "q/q.go:7 unconfirmed", "q/q.go:9 unconfirmed", "q/q.go:11 unconfirmed"]);
    // Nothing continues from a method declared by a file excluded from the build. Only methods of files that stay in the build are considered.
    let aside = bench.repo.join("p/m_windows.go");
    fs::rename(&twin, &aside).unwrap();
    fs::write(&aside, M.replace("*U", "*V")).unwrap();
    bench.check(&mut index, &[twin, aside.clone()], "method returning another type written in a file excluded from the build");
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&m, "package p\n").unwrap();
    bench.check(&mut index, &[m.clone()], "method of the file that stays in the build removed");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, None, None, u));
    fs::remove_file(&aside).unwrap();
    fs::write(&m, M).unwrap();
    bench.check(&mut index, &[aside, m], "method moved back");
    assert_eq!(confirmed_edges(&index), first);

    // Move the methods of the type M returns out of the file defining that type. Editing that file still judges again the calls three files away.
    let u_file = bench.repo.join("p/u.go");
    let n = bench.write("p/n.go", "package p\n\nfunc (u *U) N() {}\n");
    fs::write(&u_file, "package p\n\ntype U struct{}\n").unwrap();
    bench.check(&mut index, &[u_file, n.clone()], "method on the value's type moved to another file");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, Some("p/n.go"), Some("p/n.go")));
    fs::write(&n, "package p\n\nfunc (u *U) Other() {}\n").unwrap();
    bench.check(&mut index, &[n], "that method renamed");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, None, None));
}

/// In Go, a package variable declared from a call (`var Shared = mk()`) holds the value that call returns, in the files of its package and in other packages (`p.Shared`).
/// The calling files (use.go, q.go) look up only the variable. Changing the function's return type in its own file (mk.go) judges them again without editing them or the variable's file.
#[test]
fn go_calls_through_a_package_variable_declared_from_a_call_are_judged_again_when_the_call_changes() {
    const MK: &str = "package p\n\nfunc mk() *T { return nil }\n";
    const HELD: &str = "package p\n\nvar Shared = mk()\n";
    let mut bench = Bench::new("go-made");
    bench.write("go.mod", "module example.com/m\n");
    bench.write("p/t.go", "package p\n\ntype T struct{}\n\nfunc (t *T) Do() {}\n");
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u *U) Do() {}\n");
    let mk = bench.write("p/mk.go", MK);
    let held = bench.write("p/v.go", HELD);
    bench.write("p/use.go", "package p\n\nfunc use() {\n\tShared.Do()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q() {\n\tp.Shared.Do()\n}\n");
    let mut index = bench.open();
    // The confirmed links when the file defining mk is `made` and Do is the method of the file `to`.
    let linked = |made: Option<&str>, to: Option<&str>| -> Vec<Edge> {
        let mut edges: Vec<Edge> = made.into_iter().map(|made| edge("p/v.go", 3, made, "mk")).collect();
        edges.extend(to.into_iter().flat_map(|to| [edge("p/use.go", 4, to, "Do"), edge("q/q.go", 6, to, "Do")]));
        edges.sort();
        edges
    };
    let (at, t, u) = (Some("p/mk.go"), Some("p/t.go"), Some("p/u.go"));
    let first = linked(at, t);
    assert_eq!(confirmed_edges(&index), first);

    fs::write(&mk, MK.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[mk.clone()], "type the function returns changed");
    assert_eq!(confirmed_edges(&index), linked(at, u));
    // Several results need as many names. One name is not declared from them, two are.
    fs::write(&mk, MK.replace("*T", "(*U, error)")).unwrap();
    bench.check(&mut index, &[mk.clone()], "the function returns several values");
    assert_eq!(confirmed_edges(&index), linked(at, None));
    fs::write(&held, HELD.replace("Shared", "Shared, err")).unwrap();
    bench.check(&mut index, &[held.clone()], "variable declared with a second name for the second value");
    assert_eq!(confirmed_edges(&index), linked(at, u));
    fs::write(&held, HELD).unwrap();
    bench.check(&mut index, &[held.clone()], "second name removed");
    assert_eq!(confirmed_edges(&index), linked(at, None));
    fs::write(&mk, MK.replace("*T", "[]T")).unwrap();
    bench.check(&mut index, &[mk.clone()], "the function returns a slice");
    assert_eq!(confirmed_edges(&index), linked(at, None));
    fs::write(&mk, MK).unwrap();
    bench.check(&mut index, &[mk.clone()], "return type restored");
    assert_eq!(confirmed_edges(&index), first);

    // The variable's value changes. A call of a name no file defines gives no type.
    fs::write(&held, HELD.replace("mk()", "other()")).unwrap();
    bench.check(&mut index, &[held.clone()], "variable declared from another call");
    assert_eq!(confirmed_edges(&index), linked(None, None));
    fs::write(&held, HELD.replace("Shared", "Shared, err")).unwrap();
    bench.check(&mut index, &[held.clone()], "variable declared with a second name");
    assert_eq!(confirmed_edges(&index), linked(at, None));
    fs::write(&held, HELD).unwrap();
    bench.check(&mut index, &[held.clone()], "variable restored");
    assert_eq!(confirmed_edges(&index), first);

    // Move the function to another file, then define it in two files.
    let moved = bench.repo.join("p/mk_moved.go");
    fs::write(&mk, "package p\n").unwrap();
    fs::write(&moved, MK.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[mk.clone(), moved.clone()], "function moved to another file returning another type");
    assert_eq!(confirmed_edges(&index), linked(Some("p/mk_moved.go"), u));
    fs::write(&mk, MK).unwrap();
    bench.check(&mut index, &[mk.clone()], "same function defined again returning another type");
    assert_eq!(confirmed_edges(&index), linked(None, None));
    fs::remove_file(&moved).unwrap();
    bench.check(&mut index, &[moved], "function moved back");
    assert_eq!(confirmed_edges(&index), first);
}

/// In Go, a call through the value of calling a function value follows the type of the first result written in that function type. Editing the file declaring that type (decl.go) judges it again without editing the calling file.
/// One file holds a field with a function type, a named function type, a variable holding a function literal, and a variable declared with sync.OnceValue; the same package and another package call them.
#[test]
fn go_calls_through_the_value_of_calling_a_function_value_are_judged_again_when_the_file_declaring_that_function_type_changes() {
    const DECL: &str = "package p\n\nimport \"sync\"\n\ntype F func() *T\n\ntype S struct {\n\tGet func() *T\n}\n\nvar Mk = func() *T { return nil }\n\nvar Once = sync.OnceValue(func() *T { return nil })\n";
    let mut bench = Bench::new("go-called");
    bench.write("go.mod", "module example.com/m\n");
    bench.write("p/t.go", "package p\n\ntype T struct{}\n\nfunc (t *T) M() {}\n");
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u *U) M() {}\n");
    // The value of calling a variable holding a method value. An embedded type has a field of the same name (a named function type), which the method hides.
    bench.write("p/mv.go", "package p\n\ntype EV struct{ Get F }\ntype MV struct{ EV }\n\nfunc (MV) Get() *U { return nil }\n\nfunc mv(m MV) {\n\tg := m.Get\n\tg().M()\n}\n");
    // A package whose last segment equals the standard library's sync. Its OnceValue returns a function whose result differs from the function it receives.
    bench.write("sync/sync.go", "package sync\n\nfunc OnceValue[A any](f func() A) func() int { return nil }\n");
    let decl = bench.write("p/decl.go", DECL);
    bench.write("p/use.go", "package p\n\nfunc use(s S, n F) {\n\ts.Get().M()\n\tn().M()\n\tMk().M()\n\tOnce().M()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(s p.S, n p.F) {\n\ts.Get().M()\n\tn().M()\n\tp.Mk().M()\n\tp.Once().M()\n}\n");
    let mut index = bench.open();
    // The confirmed links where M on the values of calling the field, the named function type and the variable holding a literal links to `to`, and with `once` M on the value of calling the variable declared with sync.OnceValue links to `to` too.
    let linked = |to: Option<&str>, once: bool| -> Vec<Edge> {
        let mut edges = vec![edge("p/mv.go", 10, "p/u.go", "M"), edge("p/use.go", 6, "p/decl.go", "Mk"), edge("p/use.go", 7, "p/decl.go", "Once"), edge("q/q.go", 8, "p/decl.go", "Mk"), edge("q/q.go", 9, "p/decl.go", "Once")];
        if let Some(to) = to {
            edges.extend([4, 5, 6].into_iter().chain(once.then_some(7)).map(|line| edge("p/use.go", line, to, "M")));
            edges.extend([6, 7, 8].into_iter().chain(once.then_some(9)).map(|line| edge("q/q.go", line, to, "M")));
        }
        edges.sort();
        edges
    };
    let (t, u) = (Some("p/t.go"), Some("p/u.go"));
    let first = linked(t, true);
    assert_eq!(confirmed_edges(&index), first);

    fs::write(&decl, DECL.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[decl.clone()], "result type written in the function type changed");
    assert_eq!(confirmed_edges(&index), linked(u, true));
    fs::write(&decl, DECL.replace("*T", "(error, *T)")).unwrap();
    bench.check(&mut index, &[decl.clone()], "that type written as the second result");
    assert_eq!(confirmed_edges(&index), linked(None, false));
    fs::write(&decl, DECL).unwrap();
    bench.check(&mut index, &[decl.clone()], "result type restored");
    assert_eq!(confirmed_edges(&index), first);
    // If sync is not the standard library package, its OnceValue is the one to read.
    fs::write(&decl, DECL.replace("\"sync\"", "\"example.com/m/sync\"")).unwrap();
    bench.check(&mut index, &[decl.clone()], "sync replaced by a package at another path");
    let mut other = linked(t, false);
    other.insert(0, edge("p/decl.go", 13, "sync/sync.go", "OnceValue"));
    assert_eq!(confirmed_edges(&index), other);
    fs::write(&decl, DECL.replace("\"sync\"", "s \"sync\"").replace("sync.OnceValue", "s.OnceValue")).unwrap();
    bench.check(&mut index, &[decl.clone()], "sync imported under another name");
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&decl, DECL).unwrap();
    bench.check(&mut index, &[decl.clone()], "import restored");
    assert_eq!(confirmed_edges(&index), first);
}

/// In Go, a call whose receiver type is written where it is called (a type assertion, a literal, a type switch case, a conversion, the value returned by a call with type arguments) follows the file declaring that type.
/// The calling files (use.go, q.go) are not edited. Editing only the file declaring the type (t.go) or the file declaring the function that produced the value (make.go) judges those calls again.
#[test]
fn go_calls_through_a_type_written_at_the_call_are_judged_again_when_the_file_declaring_that_type_changes() {
    const KIND: &str = "package p\n\ntype T struct{}\n\nfunc (t T) M() {}\n";
    const MAKE: &str = "package p\n\nfunc Make[K any](k K) *T { return nil }\n";
    let mut bench = Bench::new("go-written-at-call");
    bench.write("go.mod", "module example.com/m\n");
    let kind = bench.write("p/t.go", KIND);
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u U) M() {}\n");
    let make = bench.write("p/make.go", MAKE);
    bench.write(
        "p/use.go",
        "package p\n\nfunc use(y any, z struct{}) {\n\ty.(*T).M()\n\tT{}.M()\n\t(&T{}).M()\n\tswitch v := y.(type) {\n\tcase *T:\n\t\tv.M()\n\tcase *U, nil:\n\t\tv.M()\n\t}\n\
         \tT(z).M()\n\tx := T(z)\n\tx.M()\n\tg := Make[int](1)\n\tg.M()\n\tMake[int](1).M()\n\tif c, ok := y.(interface{ M() }); ok {\n\t\tc.M()\n\t}\n}\n",
    );
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(y any, z struct{}) {\n\ty.(*p.T).M()\n\tp.T{}.M()\n\tswitch v := y.(type) {\n\tcase p.T:\n\t\tv.M()\n\t}\n\tp.T(z).M()\n\tp.Make[int](1).M()\n}\n");
    let mut index = bench.open();
    // The confirmed links when the file defining the name T is t, the file defining M on the call with a written type is typed, the file defining M on the converted value is converted, and the file defining M on the value Make returns is made.
    // A call through a value of an unnamed interface (use.go line 20) is always the method written in that interface (line 19). A call in a case listing several types (line 11) never links.
    let linked = |t: &str, typed: Option<&str>, converted: Option<&str>, made: Option<&str>| -> Vec<Edge> {
        let through = |to: Option<&str>, at: &[(&'static str, u64)]| -> Vec<Edge> { to.into_iter().flat_map(|to| at.iter().map(move |&(file, line)| edge(file, line, to, "M"))).collect() };
        let mut edges = vec![edge("p/use.go", 13, t, "T"), edge("p/use.go", 14, t, "T"), edge("q/q.go", 12, t, "T"), edge("p/use.go", 20, "p/use.go", "M")];
        edges.extend([edge("p/use.go", 16, "p/make.go", "Make"), edge("p/use.go", 18, "p/make.go", "Make"), edge("q/q.go", 13, "p/make.go", "Make")]);
        edges.extend(through(typed, &[("p/use.go", 4), ("p/use.go", 5), ("p/use.go", 6), ("p/use.go", 9), ("q/q.go", 6), ("q/q.go", 7), ("q/q.go", 10)]));
        edges.extend(through(converted, &[("p/use.go", 13), ("p/use.go", 15), ("q/q.go", 12)]));
        edges.extend(through(made, &[("p/use.go", 17), ("p/use.go", 18), ("q/q.go", 13)]));
        edges.sort();
        edges
    };
    let (t, u) = (Some("p/t.go"), Some("p/u.go"));
    let first = linked("p/t.go", t, t, t);
    assert_eq!(confirmed_edges(&index), first);

    // Rename the method in the file declaring the type. Every call written with that type drops.
    fs::write(&kind, KIND.replace("M()", "N()")).unwrap();
    bench.check(&mut index, &[kind.clone()], "method renamed in the file declaring the type");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", None, None, None));
    // The type becomes a function of the same name. T(z) is now a call, not a conversion, and its value is the function's return type U. Calls written with T as the type do not link.
    fs::write(&kind, "package p\n\nfunc T(z struct{}) *U { return nil }\n").unwrap();
    bench.check(&mut index, &[kind.clone()], "type became a function of the same name");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", None, u, None));
    // The type becomes another name for U.
    fs::write(&kind, "package p\n\ntype T = U\n").unwrap();
    bench.check(&mut index, &[kind.clone()], "type became an alias");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", u, u, u));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "type restored");
    assert_eq!(confirmed_edges(&index), first);

    // Change the type returned by a function called with type arguments. Only calls through that value are judged again.
    fs::write(&make, MAKE.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[make.clone()], "type returned by the function called with type arguments changed");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", t, t, u));
    fs::write(&make, MAKE.replace("[K any](k K)", "[T any](k T)")).unwrap();
    bench.check(&mut index, &[make.clone()], "that function's type parameter hides the return type's name");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", t, t, None));
    fs::write(&make, MAKE).unwrap();
    bench.check(&mut index, &[make], "that function restored");
    assert_eq!(confirmed_edges(&index), first);

    // Move the type to another file of the same package.
    let moved = bench.write("p/t_moved.go", KIND);
    fs::write(&kind, "package p\n").unwrap();
    bench.check(&mut index, &[kind, moved], "type moved to another file of the same package");
    let there = Some("p/t_moved.go");
    assert_eq!(confirmed_edges(&index), linked("p/t_moved.go", there, there, there));
}

/// In Go, a call through a field follows the field's declared type, a call to an embedded type's method follows that type, and a call through a package top-level variable follows the variable's declared type.
/// Editing only the files declaring those types (s.go, vars.go) judges again the calls of other files in the same package (use.go, call.go) and of a file in another package (q.go).
/// A method on the outer type hides the embedded type's method of the same name, whichever file of the same package declares it.
#[test]
fn go_calls_through_fields_embedded_types_and_package_variables_are_judged_again_when_the_file_declaring_the_type_changes() {
    const KIND: &str = "package p\n\ntype S struct {\n\tF *T\n\tBase\n}\n";
    const HELD: &str = "package p\n\nvar Held T\n";
    const OUTER: &str = "package p\n\nfunc (s *S) Own() {}\n";
    let mut bench = Bench::new("go-fields");
    bench.write("go.mod", "module example.com/m\n");
    let kind = bench.write("p/s.go", KIND);
    bench.write("p/t.go", "package p\n\ntype T struct{}\n\nfunc (t *T) M() {}\n");
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u *U) M() {}\n");
    // The embedded type also declares a field of the same name (F). The outer type's F hides it. Even when the outer F has a type in a form that is not read, the walk does not fall through to this field.
    bench.write("p/base.go", "package p\n\ntype Base struct {\n\tF *U\n}\n\nfunc (b *Base) Own() {}\n");
    bench.write("p/other.go", "package p\n\ntype Other struct{}\n\nfunc (o *Other) Own() {}\n");
    bench.write("p/use.go", "package p\n\nfunc use(s *S) {\n\ts.F.M()\n\ts.Own()\n\ts.Base.Own()\n\tx := s.F\n\tx.M()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(s *p.S) {\n\ts.F.M()\n\ts.Own()\n\tp.Held.M()\n}\n");
    let held = bench.write("p/vars.go", HELD);
    bench.write("p/call.go", "package p\n\nfunc call() {\n\tHeld.M()\n}\n");
    // This file binds the variable's name. A parameter or local variable follows the type written there, and a name given to an import belongs to the imported package, so it is not looked up as a variable of the same package.
    bench.write("p/bound.go", "package p\n\nfunc bound(Held *U) {\n\tHeld.M()\n}\n\nfunc inner() {\n\tHeld := &U{}\n\tHeld.M()\n}\n");
    bench.write("p/imp.go", "package p\n\nimport Held \"example.com/m/q\"\n\nfunc imp() {\n\tHeld.M()\n}\n");
    // When a type embedded alongside is from outside the repository, the walk does not go up. It is unknown whether that type has the same name at the same depth. A call through the embedded type's name links.
    bench.write("p/w.go", "package p\n\nimport \"io\"\n\ntype W struct {\n\t*io.Reader\n\tBase\n}\n\nfunc useW(w *W) {\n\tw.Own()\n\tw.Base.Own()\n}\n");
    // A method of an interface embedded in an interface.
    bench.write("p/i.go", "package p\n\ntype I interface {\n\tDo()\n}\n\ntype J interface {\n\tI\n}\n\nfunc useJ(j J) {\n\tj.Do()\n}\n");
    // The type parameter T is not the package's T. Fields and embeddings written with that name do not reach T's methods.
    bench.write("p/box.go", "package p\n\ntype Box[T any] struct {\n\tv T\n\tT\n}\n\nfunc useBox(b *Box[int]) {\n\tb.v.M()\n\tb.T.M()\n\tb.M()\n}\n");
    // A struct declared inside a function is not the package's struct of the same name.
    bench.write("p/local.go", "package p\n\nfunc local() {\n\ttype S struct{ F *U }\n\tvar s S\n\ts.F.M()\n}\n");
    // Call a method of the embedded type that only a file excluded from the build declares (Only). Even when that file appears, the walk does not go up to link it.
    bench.write("p/only.go", "package p\n\nfunc only(s *S) {\n\ts.Only()\n}\n");
    let mut index = bench.open();
    // The confirmed links when the file defining M through field F is m, the file defining Own called on S's value is own, the file defining Own called through the embedded Base's name is named, and the file defining M through the variable Held is held.
    let linked = |m: Option<&str>, own: Option<&str>, named: Option<&str>, held: Option<&str>| -> Vec<Edge> {
        let through = |sites: &[(&str, u64)], to: Option<&str>, name: &str| -> Vec<Edge> { to.into_iter().flat_map(|to| sites.iter().map(move |&(file, line)| edge(file, line, to, name))).collect() };
        let mut edges = vec![edge("p/bound.go", 4, "p/u.go", "M"), edge("p/bound.go", 9, "p/u.go", "M"), edge("p/local.go", 6, "p/u.go", "M"), edge("p/w.go", 12, "p/base.go", "Own"), edge("p/i.go", 12, "p/i.go", "Do")];
        edges.extend(through(&[("p/use.go", 4), ("p/use.go", 8), ("q/q.go", 6)], m, "M"));
        edges.extend(through(&[("p/use.go", 5), ("q/q.go", 7)], own, "Own"));
        edges.extend(through(&[("p/use.go", 6)], named, "Own"));
        edges.extend(through(&[("p/call.go", 4), ("q/q.go", 8)], held, "M"));
        edges.sort();
        edges
    };
    let (t, u, base, other) = (Some("p/t.go"), Some("p/u.go"), Some("p/base.go"), Some("p/other.go"));
    let first = linked(t, base, base, t);
    assert_eq!(confirmed_edges(&index), first);
    // A call on a value of a struct that also embeds a type from outside the repository (line 11 of w.go) is not confirmed.
    assert_eq!(callers_of(&index, "Own", "p/base.go"), ["p/use.go:5 confirmed", "p/use.go:6 confirmed", "p/w.go:12 confirmed", "q/q.go:7 confirmed", "p/w.go:11 unconfirmed"]);

    // Change the field's declared type. Only the file defining the struct is edited.
    fs::write(&kind, KIND.replace("F *T", "F *U")).unwrap();
    bench.check(&mut index, &[kind.clone()], "field type changed");
    assert_eq!(confirmed_edges(&index), linked(u, base, base, t));
    // The walk stops at a field whose type cannot be read. It does not fall through to the embedded type's field of the same name (Base.F) and link to U's method.
    fs::write(&kind, KIND.replace("F *T", "F []T")).unwrap();
    bench.check(&mut index, &[kind.clone()], "field changed to a form whose type cannot be read");
    assert_eq!(confirmed_edges(&index), linked(None, base, base, t));
    // When the outer type lacks the field, it is the embedded type's field.
    fs::write(&kind, KIND.replace("\tF *T\n", "")).unwrap();
    bench.check(&mut index, &[kind.clone()], "field removed");
    assert_eq!(confirmed_edges(&index), linked(u, base, base, t));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "field restored");
    assert_eq!(confirmed_edges(&index), first);

    // Change the embedded type. The field named Base goes away.
    fs::write(&kind, KIND.replace("\tBase\n", "\t*Other\n")).unwrap();
    bench.check(&mut index, &[kind.clone()], "embedded type changed");
    assert_eq!(confirmed_edges(&index), linked(t, other, None, t));
    // Two types are embedded and both have Own. At the same depth, neither wins. A call through a written name still links.
    fs::write(&kind, KIND.replace("\tBase\n", "\tBase\n\tOther\n")).unwrap();
    bench.check(&mut index, &[kind.clone()], "another type embedded");
    assert_eq!(confirmed_edges(&index), linked(t, None, base, t));
    // If only one of the two has Own, it wins.
    fs::write(&kind, KIND.replace("\tBase\n", "\tBase\n\tT\n")).unwrap();
    bench.check(&mut index, &[kind.clone()], "another type without that method embedded");
    assert_eq!(confirmed_edges(&index), first);
    // If there is a field of the same name, that name is a field holding a function, not a method. The walk does not go up to the embedded type's method.
    fs::write(&kind, KIND.replace("\tBase\n", "\tBase\n\tOwn func()\n")).unwrap();
    bench.check(&mut index, &[kind.clone()], "function-typed field named like the method written");
    assert_eq!(confirmed_edges(&index), linked(t, None, base, t));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "struct restored");
    assert_eq!(confirmed_edges(&index), first);

    // Attach a method of the same name to the outer type in another file. That method hides the embedded type's method. Neither the calling file nor the file defining the struct was edited.
    let outer = bench.write("p/outer.go", OUTER);
    bench.check(&mut index, &[outer.clone()], "outer type's method written in another file");
    assert_eq!(confirmed_edges(&index), linked(t, Some("p/outer.go"), base, t));
    // When two files declare that method, neither is linked. The walk does not go up to the embedded type either.
    let twin = bench.write("p/outer_too.go", &format!("//go:build !tiny\n\n{OUTER}"));
    bench.check(&mut index, &[twin.clone()], "file declaring the same method added");
    assert_eq!(confirmed_edges(&index), linked(t, None, base, t));
    fs::remove_file(&twin).unwrap();
    fs::remove_file(&outer).unwrap();
    bench.check(&mut index, &[twin, outer.clone()], "outer type's method removed");
    assert_eq!(confirmed_edges(&index), first);
    // A method declared by a file excluded from the build hides nothing. The link does not move. Nor does the walk go up to link the method that file attached to the embedded type (Only).
    let aside = bench.write("p/outer_windows.go", &format!("{OUTER}\nfunc (b *Base) Only() {{}}\n"));
    bench.check(&mut index, &[aside.clone()], "outer type's method written in a file excluded from the build");
    assert_eq!(confirmed_edges(&index), first);
    assert_eq!(callers_of(&index, "Only", "p/outer_windows.go"), ["p/only.go:4 unconfirmed"]);
    fs::write(&aside, format!("//go:build ignore\n\n{OUTER}\nfunc (b *Base) Only() {{}}\n")).unwrap();
    bench.check(&mut index, &[aside.clone()], "build line written in that file too");
    assert_eq!(confirmed_edges(&index), first);
    fs::remove_file(&aside).unwrap();
    bench.check(&mut index, &[aside], "that file deleted");
    assert_eq!(confirmed_edges(&index), first);

    // Change the variable's declared type. Only the file declaring the variable is edited. The type written on the value is read too.
    for (written, to) in [("var Held U", u), ("var Held = &U{}", u), ("var Held = new(T)", t), ("var Held = U{}", u), ("var Held []T", None), ("var Held = make()", None)] {
        fs::write(&held, HELD.replace("var Held T", written)).unwrap();
        bench.check(&mut index, &[held.clone()], &format!("variable declared as {written}"));
        assert_eq!(confirmed_edges(&index), linked(t, base, base, to), "{written}");
    }
    // Move the variable to another file of the same package.
    let moved = bench.repo.join("p/vars_moved.go");
    fs::write(&held, "package p\n").unwrap();
    fs::write(&moved, HELD).unwrap();
    bench.check(&mut index, &[held.clone(), moved.clone()], "variable moved to another file of the same package");
    assert_eq!(confirmed_edges(&index), first);
    // A variable declared by two files is looked up in neither. Deleting one follows the remaining one's type.
    fs::write(&held, HELD.replace("var Held T", "var Held U")).unwrap();
    bench.check(&mut index, &[held.clone()], "same variable declared again with another type");
    assert_eq!(confirmed_edges(&index), linked(t, base, base, None));
    assert_eq!(callers_of(&index, "M", "p/u.go"), ["p/bound.go:4 confirmed", "p/bound.go:9 confirmed", "p/local.go:6 confirmed", "p/box.go:9 unconfirmed", "p/box.go:10 unconfirmed", "p/box.go:11 unconfirmed", "p/call.go:4 unconfirmed", "p/imp.go:6 unconfirmed", "q/q.go:8 unconfirmed"]);
    fs::remove_file(&moved).unwrap();
    bench.check(&mut index, &[moved.clone()], "first declaration removed");
    assert_eq!(confirmed_edges(&index), linked(t, base, base, u));
    // A variable declared by a file excluded from the build is not visible to other files.
    let named = bench.repo.join("p/vars_windows.go");
    fs::rename(&held, &named).unwrap();
    bench.check(&mut index, &[held.clone(), named.clone()], "another operating system written at the end of the variable file's name");
    assert_eq!(confirmed_edges(&index), linked(t, base, base, None));
    fs::remove_file(&named).unwrap();
    fs::write(&held, HELD).unwrap();
    bench.check(&mut index, &[named, held], "variable restored");
    assert_eq!(confirmed_edges(&index), first);
}

/// A method called on a value of a struct with two or more embedded types links only when exactly one exists at the shallowest depth (Go's selector rule).
/// For each similar form that changes the answer, only the file declaring that type is edited, and the refreshed index is checked to equal the re-indexed one and the confirmed link to be that one or none. The calling file is never edited.
#[test]
fn go_with_several_embedded_types_a_call_links_to_the_only_method_at_the_shallowest_depth() {
    const S: &str = "package p\n\nimport \"example.com/m/r\"\n\ntype S struct {\n\tA\n\tr.B\n}\n";
    const A: &str = "package p\n\ntype A struct {\n\tF *T\n}\n\nfunc (a *A) M() {}\n\nfunc (a *A) Get() *T { return nil }\n";
    const B: &str = "package r\n\ntype B struct{}\n";
    const FACES: &str = "package p\n\ntype I interface {\n\tJ\n}\n\ntype J interface {\n\tOnly()\n}\n\ntype K interface {\n\tOnly()\n}\n";
    let mut bench = Bench::new("go-depth");
    bench.write("go.mod", "module example.com/m\n");
    let (kind, a, b, faces) = (bench.write("p/s.go", S), bench.write("p/a.go", A), bench.write("r/b.go", B), bench.write("p/i.go", FACES));
    bench.write("p/t.go", "package p\n\ntype T struct{}\n\nfunc (t *T) Do() {}\n");
    bench.write("p/deep.go", "package p\n\ntype Deep struct {\n\tF *T\n}\n\nfunc (d *Deep) M() {}\n\nfunc (d *Deep) Get() *T { return nil }\n");
    bench.write("p/c.go", "package p\n\ntype C struct {\n\t*Deep\n}\n");
    bench.write("r/u.go", "package r\n\ntype U struct{}\n\nfunc (u *U) Do() {}\n");
    bench.write("q/use.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Use(s *p.S) {\n\ts.M()\n\ts.Get().Do()\n\ts.F.Do()\n\ts.Only()\n}\n");
    // A file declaring B's methods. No file looks up names in it. The calling file imported p, and the B that p found in r is the one in r/b.go.
    let (more, aside) = (bench.repo.join("r/b_more.go"), bench.repo.join("r/b_windows.go"));
    let mut index = bench.open();
    // The files of the definitions the calling file's five calls reach: s.M(), s.Get(), Do() on its value, Do() through field F, s.Only().
    let linked = |m: Option<&str>, get: Option<&str>, after: Option<&str>, field: Option<&str>, only: Option<&str>| -> Vec<Edge> {
        let mut edges: Vec<Edge> = [(6, m, "M"), (7, get, "Get"), (7, after, "Do"), (8, field, "Do"), (9, only, "Only")].into_iter().filter_map(|(line, to, name)| Some(edge("q/use.go", line, to?, name))).collect();
        edges.sort();
        edges
    };
    let (pa, deep, t, u, rb, pi) = (Some("p/a.go"), Some("p/deep.go"), Some("p/t.go"), Some("r/u.go"), Some("r/b_more.go"), Some("p/i.go"));
    let (first, none) = (linked(pa, pa, t, t, None), linked(None, None, None, None, None));
    // M, Get and F are only in A. Even with two embedded types, there is only one at depth 1.
    assert_eq!(confirmed_edges(&index), first);
    let only_a = "package p\n\ntype S struct {\n\tA\n}\n";
    let nested = "package p\n\ntype A struct {\n\tDeep\n}\n";
    let both = "package r\n\nfunc (b *B) M() {}\n\nfunc (b *B) Get() *U { return nil }\n";
    let held = "package r\n\ntype B struct {\n\tF *U\n}\n";
    let (twice, also) = (FACES.replace("\tJ\n", "\tJ\n\tK\n"), format!("{A}\nfunc (a *A) Only() {{}}\n"));
    let outside = "package p\n\nimport (\n\t\"io\"\n\n\t\"example.com/m/r\"\n)\n\ntype S struct {\n\tA\n\tr.B\n\tio.Reader\n}\n";
    // (file to edit and its content, deleted if there is no content; what was done; the confirmed links after it)
    let turns: Vec<(Vec<(&PathBuf, Option<&str>)>, &str, Vec<Edge>)> = vec![
        // When two types at the same depth have the same name, neither wins.
        (vec![(&more, Some("package r\n\nfunc (b *B) M() {}\n"))], "same method written on another embedded type, in a file no one looks up names in", linked(None, pa, t, t, None)),
        (vec![(&kind, Some(only_a))], "embedded types reduced to one", first.clone()),
        (vec![(&kind, Some(S))], "two embedded again", linked(None, pa, t, t, None)),
        // The same holds when declared in the file defining the type. This is caught separately from the rule that drops calls reaching two definitions because a method declared in another file got in.
        (vec![(&more, None), (&b, Some("package r\n\ntype B struct{}\n\nfunc (b *B) M() {}\n"))], "that method moved to the file defining the type", linked(None, pa, t, t, None)),
        // When two methods return a value, methods on that value do not link either. The type one of them returns must not be followed.
        (vec![(&b, Some(B)), (&more, Some("package r\n\nfunc (b *B) Get() *U { return nil }\n"))], "value-returning method written on the other embedded type too", linked(pa, None, None, t, None)),
        (vec![(&more, None), (&b, Some(held))], "same-named field written on the other embedded type too", linked(pa, pa, t, None, None)),
        (vec![(&b, Some(B))], "that field removed", first.clone()),
        // If it exists only one layer deeper, that one wins. Once the same name appears shallower, that one wins.
        (vec![(&a, Some(nested))], "method and field moved to a type the embedded type embeds", linked(deep, deep, t, t, None)),
        (vec![(&more, Some(both))], "same method written on a shallower type", linked(rb, rb, u, t, None)),
        (vec![(&b, Some(held))], "same field written on a shallower type", linked(rb, rb, u, u, None)),
        // If the same name shallower is a function-typed field, the name is not a method. Calling the field gives what its type returns.
        (vec![(&more, None), (&b, Some("package r\n\ntype B struct {\n\tM   func()\n\tGet func() *U\n}\n"))], "same-named function-typed field written on a shallower type", linked(None, None, u, t, None)),
        (vec![(&b, Some(B)), (&kind, Some("package p\n\nimport \"example.com/m/r\"\n\ntype S struct {\n\tA\n\tr.B\n\tM func()\n}\n"))], "same-named function-typed field written on the outer struct", linked(None, deep, t, t, None)),
        // If an unread type is shallower or at the same depth, nothing wins. It is unknown whether that type has the name. Deeper, it does not matter.
        (vec![(&kind, Some(outside))], "type from outside the repository embedded at a shallower depth", none.clone()),
        (vec![(&a, Some(A))], "method raised to the depth of the outside type", none.clone()),
        (vec![(&kind, Some(S)), (&b, Some("package r\n\nimport \"io\"\n\ntype B struct {\n\tio.Reader\n}\n"))], "outside type moved deeper", first.clone()),
        // A name given to a struct and an alias keep the underlying type's fields and embedded types as they are.
        (vec![(&b, Some("package r\n\ntype B Hidden\n\ntype Hidden struct {\n\tM func()\n}\n"))], "embedded type changed to a name given to another struct", linked(None, pa, t, t, None)),
        (vec![(&b, Some("package r\n\ntype B = Hidden\n\ntype Hidden struct {\n\tM func()\n}\n"))], "embedded type changed to an alias", linked(None, pa, t, t, None)),
        (vec![(&b, Some("package r\n\ntype B []int\n"))], "embedded type changed to a name given to a slice", first.clone()),
        // A type reached by two paths at one depth gives two.
        (vec![(&b, Some(B)), (&a, Some("package p\n\ntype A struct {\n\t*Deep\n}\n")), (&kind, Some("package p\n\ntype S struct {\n\tA\n\tC\n}\n"))], "two types embed the same type", none.clone()),
        // It ends even with types embedding each other. A type already seen shallower is not seen again.
        (vec![(&kind, Some(S)), (&a, Some("package p\n\ntype A struct {\n\t*S\n\tDeep\n}\n"))], "embedded type embeds the outer struct", linked(deep, deep, t, t, None)),
        // The methods of an embedded interface, including those of interfaces it embeds, are at the same depth. If two of them have it there, or another embedded type has it too, nothing wins.
        (vec![(&a, Some(A)), (&kind, Some("package p\n\nimport \"example.com/m/r\"\n\ntype S struct {\n\tA\n\tr.B\n\tI\n}\n"))], "interface embedded too", linked(pa, pa, t, t, pi)),
        (vec![(&faces, Some(&twice))], "that interface embeds another interface with the same method", first.clone()),
        (vec![(&faces, Some(FACES)), (&a, Some(&also))], "interface's method written on another embedded type too", first.clone()),
        // Methods declared by files excluded from the build are not counted.
        (vec![(&a, Some(A)), (&kind, Some(S)), (&aside, Some("package r\n\nfunc (b *B) M() {}\n"))], "same method of another embedded type written in a file excluded from the build", first.clone()),
    ];
    for (edits, what, expected) in turns {
        for (path, text) in &edits {
            match text {
                Some(text) => fs::write(path, text).unwrap(),
                None => fs::remove_file(path).unwrap(),
            }
        }
        bench.check(&mut index, &edits.iter().map(|(path, _)| (*path).clone()).collect::<Vec<_>>(), what);
        assert_eq!(confirmed_edges(&index), expected, "{what}");
    }
}

/// In Go, a method written on an alias name (`func (TA) M()` after `type TA = U`) is a method of the type the alias points to. M called on a value of U is that method, not M of a type U embeds.
/// The types (t.go, v.go), the alias (alias.go) and the method (meth.go) are each in a different file. The calling files (cu.go, cv.go, q.go) look up neither the alias nor the file declaring the method by name.
/// Editing only the file declaring the alias judges those calls again.
#[test]
fn go_a_method_written_on_an_alias_name_is_a_method_of_the_type_the_alias_points_to() {
    const KIND: &str = "package p\n\ntype Base struct{}\n\nfunc (Base) M() {}\n\nfunc (Base) Own() {}\n\ntype U struct {\n\tBase\n}\n";
    const ALIAS: &str = "package p\n\ntype TA = U\n";
    const METH: &str = "package p\n\nfunc (TA) M() {}\n";
    const EMPTY: &str = "package p\n";
    let mut bench = Bench::new("go-alias");
    bench.write("go.mod", "module example.com/m\n");
    let (kind, alias, meth) = (bench.write("p/t.go", KIND), bench.write("p/alias.go", ALIAS), bench.write("p/meth.go", METH));
    bench.write("p/v.go", "package p\n\ntype V struct {\n\tBase\n}\n\ntype X struct{}\n");
    // W embeds one U and W2 embeds two. For a type embedding two, the shallowest is picked separately (`shallowest` in `query.rs`).
    bench.write("p/cu.go", "package p\n\ntype W struct {\n\tU\n}\n\ntype W2 struct {\n\tU\n\tX\n}\n\nfunc cu(u U, w W, w2 W2) {\n\tu.M()\n\tw.M()\n\tu.Own()\n\tw2.M()\n\tw2.Own()\n}\n");
    bench.write("p/cv.go", "package p\n\nfunc cv(v V) {\n\tv.M()\n}\n");
    bench.write("p/ca.go", "package p\n\nfunc ca(a TA) {\n\ta.M()\n\ta.Own()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(u p.U, v *p.V) {\n\tu.M()\n\tv.M()\n}\n");
    let aside = bench.repo.join("p/alias_windows.go");
    let mut index = bench.open();
    // The file defining M called on values of U (and of W and W2, which embed U), of V and of alias TA, and the file defining Own called on values of U (and W2) and TA.
    let linked = |u: Option<&str>, v: Option<&str>, a: Option<&str>, own: (Option<&str>, Option<&str>)| -> Vec<Edge> {
        let m = [("p/cu.go", 13, u), ("p/cu.go", 14, u), ("p/cu.go", 16, u), ("q/q.go", 6, u), ("p/cv.go", 4, v), ("q/q.go", 7, v), ("p/ca.go", 4, a)];
        let mut edges: Vec<Edge> = m.into_iter().filter_map(|(file, line, to)| Some(edge(file, line, to?, "M"))).collect();
        edges.extend([("p/cu.go", 15, own.0), ("p/cu.go", 17, own.0), ("p/ca.go", 5, own.1)].into_iter().filter_map(|(file, line, to)| Some(edge(file, line, to?, "Own"))));
        edges.sort();
        edges
    };
    let (t, by, at) = (Some("p/t.go"), Some("p/meth.go"), Some("p/alias.go"));
    let first = linked(by, t, by, (t, t));
    // With no alias. A method written on an alias name belongs to no type.
    let gone = linked(t, t, None, (t, None));
    assert_eq!(confirmed_edges(&index), first);
    let on_kind = "package p\n\nfunc (U) M() {}\n";
    let (held, held_on_kind) = (format!("{ALIAS}\nfunc (TA) M() {{}}\n"), format!("{ALIAS}\nfunc (U) M() {{}}\n"));
    let with_alias = format!("{KIND}\ntype TA = U\n");
    // (file to edit and its content, deleted if there is no content; what was done; the confirmed links after it)
    let turns: Vec<(Vec<(&PathBuf, Option<&str>)>, &str, Vec<Edge>)> = vec![
        (vec![(&alias, Some(EMPTY))], "alias removed", gone.clone()),
        (vec![(&alias, Some(ALIAS))], "alias written again", first.clone()),
        (vec![(&alias, Some("package p\n\ntype TA = V\n"))], "alias points to another file's type", linked(t, by, by, (t, t))),
        (vec![(&alias, Some("package p\n\ntype (\n\tTA = *U\n)\n"))], "alias points to a pointer", first.clone()),
        (vec![(&alias, Some("package p\n\ntype TA = TB\n\ntype TB = U\n"))], "alias of an alias", first.clone()),
        (vec![(&alias, Some("package p\n\ntype TA = TB\n\ntype TB = U\n\nfunc (TA) Own() {}\n")), (&meth, Some(EMPTY))], "another method written in that file on the alias of the alias", linked(t, t, t, (at, at))),
        (vec![(&alias, Some(ALIAS)), (&meth, Some(METH))], "back to one alias", first.clone()),
        // Written on the type's name or in the file declaring the alias, it is the same method.
        (vec![(&meth, Some(on_kind))], "method rewritten on the type's name", first.clone()),
        (vec![(&meth, Some(EMPTY)), (&alias, Some(&held))], "method moved to the file declaring the alias", linked(at, t, at, (t, t))),
        (vec![(&alias, Some(&held_on_kind))], "method rewritten on the type's name in that file", linked(at, t, at, (t, t))),
        (vec![(&alias, Some(ALIAS))], "method removed", linked(t, t, t, (t, t))),
        (vec![(&meth, Some(METH))], "method on the alias name written again in another file", first.clone()),
        // Move the alias to the file defining the type, or delete the file. An alias in a file excluded from the build does not exist.
        (vec![(&alias, None), (&kind, Some(&with_alias))], "alias moved to the file defining the type", first.clone()),
        (vec![(&kind, Some(KIND)), (&aside, Some(ALIAS))], "alias moved to a file excluded from the build", gone.clone()),
        (vec![(&aside, None), (&alias, Some(ALIAS))], "alias moved back to a file in the build", first.clone()),
        (vec![(&alias, None)], "file declaring the alias deleted", gone.clone()),
        (vec![(&alias, Some(ALIAS)), (&meth, None)], "alias written again and the method file deleted", linked(t, t, t, (t, t))),
    ];
    for (edits, what, expected) in turns {
        for (path, text) in &edits {
            match text {
                Some(text) => fs::write(path, text).unwrap(),
                None => fs::remove_file(path).unwrap(),
            }
        }
        bench.check(&mut index, &edits.iter().map(|(path, _)| (*path).clone()).collect::<Vec<_>>(), what);
        assert_eq!(confirmed_edges(&index), expected, "{what}");
    }
}

/// What a Go call is made on may get its type from a declaration in another file that the calling file does not name, or names without saying what it takes from it.
/// Each such declaration is in a file of its own (d0.go, d1.go, ...), and one call of its package and one of another depend on it. It gives type A (a.go), then B (b.go), goes away, and comes back.
#[test]
fn go_calls_are_judged_again_when_a_declaration_their_type_comes_from_changes() {
    // The declaration, with `@` for the type, and the function calling M, with `~` where another package writes `p.`.
    const KINDS: [(&str, &str); 16] = [
        ("const C0 @ = 1", "func u() { ~C0.M() }"),
        ("const (\n\tC1 = @(iota)\n\tD1\n)", "func u() { ~D1.M() }"),
        ("func C2() (error, @) { return nil, 0 }", "func u() { _, x := ~C2(); x.M() }"),
        ("func C3() (x @) { return }", "func u() { ~V3.M() }"),
        ("func C4[T any](x T) (y @) { return }", "func u() { ~C4(1).M() }"),
        ("type C5 []@", "func u(y ~C5) { for _, x := range y { x.M() } }"),
        ("type C6 map[@]int", "func u(y ~C6) { for x := range y { x.M() } }"),
        ("type C7 int\n\nfunc (C7) Next() (x @) { return }", "func u(y ~C7) { f := y.Next; f().M() }"),
        ("type C8 int\n\nfunc (C8) Next() (x @) { return }", "func u() { ~V8().M() }"),
        ("type C9 int\n\nfunc (C9) All(yield func(@) bool) {}", "func u(y ~C9) { for x := range y.All { x.M() } }"),
        ("var C10 = func() (x @) { return }", "func u() { ~C10().M() }"),
        ("type C11 struct {\n\tDo func() @\n}", "func u(y ~C11) { y.Do().M() }"),
        ("type C12 interface {\n\tGet() @\n}", "func u[T ~C12](y T) { y.Get().M() }"),
        ("type C13[T any] struct {\n\tIn T\n\tOf @\n}", "func u(y ~C13[int]) { y.Of.M() }"),
        ("type C14 = @", "func u(y ~C14) { y.M() }"),
        ("type C15 struct {\n\t@\n}", "func u(y ~C15) { y.M() }"),
    ];
    let mut bench = Bench::new("go-declared-elsewhere");
    bench.write("go.mod", "module example.com/m\n");
    let own = |of: &str| format!("package p\n\ntype {of} int\n\nfunc ({of}) M() {{}}\n");
    let a = bench.write("p/a.go", &own("A"));
    bench.write("p/b.go", &own("B"));
    bench.write("p/v.go", "package p\n\nvar V3 = C3()\n\nvar V8 = C8(1).Next\n");
    let declared = |at: usize, of: &str| format!("package p\n\n{}\n", KINDS[at].0.replace('@', of));
    let files: Vec<PathBuf> = (0..KINDS.len()).map(|at| bench.write(&format!("p/d{at}.go"), &declared(at, "A"))).collect();
    for (at, (_, calling)) in KINDS.iter().enumerate() {
        let calling = calling.replace("func u", &format!("func u{at}"));
        bench.write(&format!("p/u{at}.go"), &format!("package p\n\n{}\n", calling.replace('~', "")));
        bench.write(&format!("q/u{at}.go"), &format!("package q\n\nimport \"example.com/m/p\"\n\n{}\n", calling.replace('~', "p.")));
    }
    let mut index = bench.open();
    let linked = |to: &[Option<&str>]| -> Vec<Edge> {
        let mut edges: Vec<Edge> = to.iter().enumerate().filter_map(|(at, to)| Some((at, (*to)?))).flat_map(|(at, to)| [edge(&format!("p/u{at}.go"), 3, to, "M"), edge(&format!("q/u{at}.go"), 5, to, "M")]).collect();
        edges.sort();
        edges
    };
    let through = |index: &Index| -> Vec<Edge> { confirmed_edges(index).into_iter().filter(|edge| edge.3 == "M").collect() };
    let mut to = vec![Some("p/a.go"); KINDS.len()];
    assert_eq!(through(&index), linked(&to));
    for (at, file) in files.iter().enumerate() {
        for (of, there) in [("B", Some("p/b.go")), ("", None), ("A", Some("p/a.go"))] {
            fs::write(file, if of.is_empty() { "package p\n".to_string() } else { declared(at, of) }).unwrap();
            to[at] = there;
            let what = format!("{} with the type {of:?}", KINDS[at].0);
            bench.check(&mut index, std::slice::from_ref(file), &what);
            assert_eq!(through(&index), linked(&to), "{what}");
        }
    }
    // A name declared twice is no type, and one no file declares neither.
    let moved = bench.repo.join("p/moved.go");
    let turns = [
        (vec![(&a, Some(format!("{}\ntype A int\n", own("A"))))], "type declared twice", None),
        (vec![(&a, Some(own("A")))], "type declared once again", Some("p/a.go")),
        (vec![(&a, None)], "file declaring the type deleted", None),
        (vec![(&moved, Some(own("A")))], "type declared in another file", Some("p/moved.go")),
    ];
    for (edits, what, there) in turns {
        for (path, text) in &edits {
            match text {
                Some(text) => fs::write(path, text).unwrap(),
                None => fs::remove_file(path).unwrap(),
            }
        }
        bench.check(&mut index, &edits.iter().map(|(path, _)| (*path).clone()).collect::<Vec<_>>(), what);
        assert_eq!(through(&index), linked(&vec![there; KINDS.len()]), "{what}");
    }
}

/// A random number generator that gives the same numbers for the same seed.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % sides as u64) as usize
    }

    fn pick<'a, T>(&mut self, from: &'a [T]) -> &'a T {
        &from[self.roll(from.len())]
    }
}

const NAMES: [&str; 4] = ["alpha", "beta", "gamma", "delta"];
const FOLDERS: [&str; 3] = ["a", "b", "c"];
/// Names written in Go files. Only names starting with an uppercase letter are visible in other packages.
const GO_NAMES: [&str; 4] = ["Alpha", "Beta", "gamma", "delta"];
/// Type and method names used for calls through a value's type in Go files. They overlap no other name, so types, methods and calls with these names appear only in the one-per-line forms `content_go` writes.
const GO_TYPES: [&str; 2] = ["T0", "T1"];
/// The end of a first result's type in `typed_go` when it is the first of several results.
const LISTED: &str = "+";
/// The type of a first result without that end.
fn first_of(of: &str) -> &str {
    of.split(LISTED).next().unwrap()
}
const GO_METHODS: [&str; 2] = ["M0", "M1"];
/// Names of Go functions and methods that declare the type of their first result. These too appear only in the one-per-line forms `content_go` writes. A variable receives the value, or a method is called directly on it.
const GO_FUNCS: [&str; 2] = ["F0", "F1"];
const GO_GIVERS: [&str; 2] = ["R0", "R1"];
/// Names of structs and interfaces that declare fields and embed types, and names of variables declared at package top level. These too appear only in the one-per-line forms `content_go` writes.
/// One variable starts in lowercase and is not visible in other packages.
const GO_STRUCTS: [&str; 2] = ["S0", "S1"];
const GO_FACES: [&str; 2] = ["J0", "J1"];
const GO_VARS: [&str; 2] = ["G0", "g1"];
/// Names of the methods in the lines `loose_go` writes. The model `linked_by_package` works out does not follow those lines: they are only compared with the graph indexed from scratch.
const GO_LOOSE: [&str; 2] = ["N0", "N1"];
/// A name a targeted edit writes in place of a return type. No file defines it.
const RETURNED: [&str; 4] = ["C", "K", "alpha", "beta"];
/// File names used by the random edit tests. Only the first four exist at the start.
const STEMS: [&str; 6] = ["m0", "m1", "m2", "m3", "m4", "m5"];
const PY_STEMS: [&str; 6] = ["conftest", "m1", "m2", "m3", "m4", "m5"];
const FIXTURES: [&str; 3] = ["fix0", "fix1", "fix2"];
/// Go mixes in files whose names end in an operating system. The build the index reads (linux/amd64, cgo off) does not compile `_windows` and does compile `_linux`.
const GO_STEMS: [&str; 6] = ["m0", "m1", "m2", "m3", "m4_windows", "m5_linux"];
/// Build lines written at the top of Go files, and whether the build the index reads excludes the file. Answers written by hand from Go's rules. `set_aside` uses these answers without going through the engine.
const GO_BUILDS: [(&str, bool); 8] = [
    ("//go:build windows\n\n", true),
    ("//go:build linux && !cgo\n\n", false),
    ("//go:build !linux || (darwin && amd64)\n\n", true),
    ("// +build windows darwin\n// +build amd64\n\n", true),
    ("// +build linux,amd64 windows\n\n", false),
    // When there is an expression line, old-style lines are not read.
    ("//go:build linux\n// +build windows\n\n", false),
    // An old-style line without a blank line after it, and a line inside a block comment, are not build lines.
    ("// +build windows\n", false),
    ("/*\n//go:build windows\n*/\n", false),
];

/// Why a Go file is excluded from the build the index reads, if it is. Worked out again from the path and content instead of trusting lines the engine wrote.
/// Reads only the forms the tests make: the name ending (`GO_STEMS`), the build line at the top of the file (`GO_BUILDS`; `tinker_go` may put a comment line before it), and a single `import "C"` line.
fn set_aside(path: &str, text: &str) -> Option<&'static str> {
    let head = text.trim_start_matches("// moved\n");
    if path.ends_with("_windows.go") {
        Some("its name")
    } else if GO_BUILDS.iter().any(|(line, out)| *out && head.starts_with(line)) {
        Some("a build line")
    } else {
        text.lines().any(|line| line == "import \"C\"").then_some("an import of C")
    }
}

/// Makes one file's content at random. It imports other files by relative path and alias, re-exports, and calls both bare names and through namespace-imported names.
fn content(dice: &mut Dice) -> String {
    if dice.roll(20) == 0 {
        return "export function broken( {\n".to_string();
    }
    let mut lines = Vec::new();
    let mut callable = Vec::new();
    let mut spaces = vec!["obj".to_string()];
    let module = |dice: &mut Dice| match dice.roll(3) {
        0 => format!("./m{}", dice.roll(6)),
        1 => format!("../{}/m{}", dice.pick(&FOLDERS), dice.roll(6)),
        _ => format!("@lib/m{}", dice.roll(6)),
    };
    if dice.roll(4) == 0 {
        lines.push(format!("import Data from '../{}/data.vue';", dice.pick(&FOLDERS)));
        callable.push("Data".to_string());
    }
    for n in 0..dice.roll(4) {
        let (name, from) = (*dice.pick(&NAMES), module(dice));
        match dice.roll(5) {
            0 => lines.push(format!("export {{ {name} }} from '{from}';")),
            1 => lines.push(format!("export * from '{from}';")),
            2 => lines.push(format!("export {{ {name} as {} }} from '{from}';", dice.pick(&NAMES))),
            3 => {
                lines.push(format!("import * as ns{n} from '{from}';"));
                spaces.push(format!("ns{n}"));
            }
            _ => {
                lines.push(format!("import {{ {name} as in{n} }} from '{from}';"));
                callable.push(format!("in{n}"));
            }
        }
    }
    if dice.roll(4) == 0 {
        lines.push("import data from './data.json';".to_string());
    }
    let mut defined: Vec<&str> = NAMES.iter().copied().filter(|_| dice.roll(2) == 0).collect();
    defined.dedup();
    callable.extend(defined.iter().map(|name| name.to_string()));
    for name in &defined {
        // One in three is a class with a method and a property with a declared type. Calls through a receiver of that type link to another file's member.
        if dice.roll(3) == 0 {
            let (method, other, kind) = (dice.pick(&NAMES), dice.pick(&NAMES), dice.pick(&callable).clone());
            lines.push(format!("export class {name} {{ p: {kind}; {method}(): {kind} {{ return this.p; }} {other}() {{ this.p.{method}(); }} }}"));
            continue;
        }
        let mut body = String::new();
        for _ in 0..dice.roll(3) {
            match (callable.is_empty(), dice.roll(3)) {
                (false, 0 | 1) => body += &format!(" {}();", dice.pick(&callable)),
                _ => body += &format!(" {}.{}();", dice.pick(&spaces), dice.pick(&NAMES)),
            }
        }
        lines.push(format!("{}function {name}() {{{body} }}", if dice.roll(3) > 0 { "export " } else { "" }));
    }
    // Put forms where the type-following walk crosses into another file in every file. Random choice alone rarely makes such links.
    // Export class C, variable k with a declared type, maker with a declared return type, and same returning its first argument's type three times in four, and import and call through those of other files.
    // Declared types (typed lines, a call's via and field), return types (a symbol's returns) and calls through a value a function returned (a call's value) are all included.
    lines.push(format!("import {{ C as C9, k as k9, maker as mk9, same as same9 }} from '{}';", module(dice)));
    let kinds = ["C", "C9", "C9", callable.first().map_or("alpha", String::as_str)];
    let name = |dice: &mut Dice| *dice.pick(&NAMES);
    if dice.roll(4) > 0 {
        let mut members = String::new();
        for member in NAMES {
            if dice.roll(3) > 0 {
                members += &format!(" {}{member}(): {} {{ return this.p; }}", ["", "", "static "][dice.roll(3)], dice.pick(&kinds));
            }
        }
        lines.push(format!("export class C {}{{ p: {}; q: () => {};{members} }}", ["", "extends C9 "][dice.roll(2)], dice.pick(&kinds), dice.pick(&kinds)));
    }
    if dice.roll(4) > 0 {
        let kind = dice.pick(&kinds);
        lines.push(format!("export const k: {kind} = new {kind}();"));
    }
    if dice.roll(4) > 0 {
        let kind = dice.pick(&kinds);
        lines.push(format!("export function maker(): {kind} {{ return new {kind}(); }}"));
    }
    if dice.roll(4) > 0 {
        lines.push("export function same<T>(o: T): T { return o; }".to_string());
    }
    // Instances of a class passed as an argument (InstanceType): returned, held in a field a subclass fills, and in an object a function returned. Written without a roll, so the seeds keep the files they had.
    lines.push(format!("import {{ inst as in9, Held as H9, give as gv9 }} from '{}';", if lines.len() % 2 == 0 { "./m1" } else { "@lib/m2" }));
    lines.push("export function inst<T>(key: T): InstanceType<T> { return null as any; }\nexport class Held<S> { held: InstanceType<S>; constructor(made: S) {} }\nexport class Of extends H9<typeof C9> {}".to_string());
    lines.push("export const give = <S>(made: S) => { const h = new Held(made); return { held: h.held, own: in9(C9) }; };".to_string());
    lines.push("export function given() { in9(C9).alpha(); new Of().held.beta(); gv9(C9).held.gamma(); give(C9).own.alpha(); in9(k9).beta(); }".to_string());
    // Ancestors in other files, of a class with a name and of one without. Written without a roll too.
    lines.push("export class Both extends C9 implements C9, H9<C9> { alpha() { return null as any; } }\nexport const nameless = () => class extends C9 { beta() { return super.beta(); } };".to_string());
    let base = dice.pick(&kinds);
    lines.push(format!(
        "export class K extends {base} {{ x: C9; y: () => C9; go(a: C9) {{ this.x.{}(); a.{}(); super.{}(); this.{}(); new C9().{}(); this.y().{}(); C9.{}(); same9(a).{}(); }} }}",
        name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    lines.push(format!(
        "export async function chain() {{ k9.{}(); mk9().{}(); const v = mk9(); v.{}(); same9(new C9()).{}(); (await mk9()).{}().{}(); maker().{}(); }}",
        name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    // A die of its own, so the seeds keep the rolls they had.
    lines.extend(untold(&mut Dice(dice.0 ^ 0x9e37_79b9_7f4a_7c15), &kinds, module));
    // Imports by a package name. Rolled with a copy of the dice, so the seeds keep the files they had.
    let mut aside = Dice(dice.0);
    lines.push(format!("import {{ C as P9, {} as pk9 }} from '@x/a/m{}';", name(&mut aside), aside.roll(6)));
    lines.push(format!("export function packaged(p: P9) {{ pk9(); p.{}(); }}", name(&mut aside)));
    lines.join("\n") + "\n"
}

/// Forms whose types no one wrote down, or that `ts_types.rs` works out from more than one file: inferred results, generics, guards, overloads, namespaces, whole modules, and names taken out of a value.
fn untold(dice: &mut Dice, kinds: &[&str], module: impl Fn(&mut Dice) -> String) -> Vec<String> {
    let mut lines = vec![
        format!("import {{ guess as gs8, Box as Box8, Shape as Shape8, isC as is8, Inner as Inner8, made as made8, pick as pick8 }} from '{}';", module(dice)),
        format!("import * as ns8 from '{}';", module(dice)),
    ];
    let kind = |dice: &mut Dice| dice.pick(kinds).to_string();
    let name = |dice: &mut Dice| *dice.pick(&NAMES);
    // One in five is another file's, by name or among all it exports. One in ten is missing.
    let mut give = |dice: &mut Dice, name: &str, text: String| match dice.roll(10) {
        0 => lines.push(format!("export {{ {name} }} from '{}';", module(dice))),
        1 => lines.push(format!("export * from '{}';", module(dice))),
        2 => {}
        _ => lines.push(text),
    };
    let guess = match dice.roll(4) {
        0 => format!("export const guess = () => new {}();", kind(dice)),
        1 => "export function guess() { const one = mk9(); return one; }".to_string(),
        2 => format!("export function guess(x?: C9) {{ if (x) {{ return x.{}(); }} return new {}(); }}", name(dice), kind(dice)),
        _ => format!("export const guess = () => gs8().{}();", name(dice)),
    };
    give(dice, "guess", guess);
    let open = ["return this.item;", "return this.item.p;", "return ns8.guess();"][dice.roll(3)];
    let text = format!(
        "export class Box<T extends {}> {{ constructor(public item: T) {{}} open() {{ {open} }} map<U>(f: (item: T) => U): Box<U> {{ return null as any; }} static of<V>(v: V) {{ return new Box(v); }} }}",
        kind(dice)
    );
    give(dice, "Box", text);
    let text = match dice.roll(3) {
        0 => format!("export interface Shape {{ p: {}; {}(): {} }}", kind(dice), name(dice), kind(dice)),
        1 => format!("export type Shape = {{ p: {} }} & {};", kind(dice), kind(dice)),
        _ => "export type Shape = { p: ReturnType<typeof gs8> };".to_string(),
    };
    give(dice, "Shape", text);
    let text = match dice.roll(3) {
        0 => format!("export function isC(x: unknown): x is {} {{ return true; }}", kind(dice)),
        1 => "export const isC = (x: unknown) => x instanceof C9;".to_string(),
        _ => "export const isC = (x: unknown) => is8(x);".to_string(),
    };
    give(dice, "isC", text);
    let text = format!("export namespace Inner {{ export class D {{ {}(): {} {{ return null!; }} }} export const d = new D(); export const far = new {}(); }}", name(dice), kind(dice), kind(dice));
    give(dice, "Inner", text);
    let text = format!("export const made = {{ one: mk9(), two: new {}(), three() {{ return this.two; }} }};", kind(dice));
    give(dice, "made", text);
    let text = format!("export function pick(a: string): {};\nexport function pick(a: number): {};\nexport function pick(a: any): any {{}}", kind(dice), kind(dice));
    give(dice, "pick", text);
    let calls = [
        format!("gs8().{}();", name(dice)),
        format!("new Box8(mk9()).open().{}();", name(dice)),
        format!("Box8.of(new C9()).item.{}();", name(dice)),
        format!("b.map((one) => one.p).open().{}();", name(dice)),
        format!("s.p.{}();", name(dice)),
        format!("if (is8(u)) {{ u.{}(); }} else {{ u.{}(); }}", name(dice), name(dice)),
        format!("new Inner8.D().{}().{}();", name(dice), name(dice)),
        format!("Inner8.far.{}(); ns8.Inner.d.{}();", name(dice), name(dice)),
        format!("made8.one.{}(); made8.three().{}();", name(dice), name(dice)),
        format!("const {{ alpha: first, beta }} = {}; first(); beta();", ["k9", "ns8.k", "gs8()"][dice.roll(3)]),
        format!("[new C9(), mk9()].map((one) => one.{}());", name(dice)),
        format!("pick8(1).{}(); pick8('').{}();", name(dice), name(dice)),
        format!("ns8.k.{}(); ns8.guess().{}(); new ns8.C().{}();", name(dice), name(dice), name(dice)),
        format!("const whole = ns8; whole.k.{}();", name(dice)),
        format!("const m = await import('{}'); m.k.{}(); m.guess().{}();", module(dice), name(dice), name(dice)),
    ];
    let calls: Vec<String> = calls.into_iter().filter(|_| dice.roll(3) > 0).map(|call| format!("  {call}")).collect();
    lines.push(format!("export async function untold(u: C9 | K, s: Shape8, b: Box8<C9>) {{\n{}\n}}", calls.join("\n")));
    lines
}

/// Edits only bodies. Shifts lines and adds an unexported function that calls through imported names. The lines other files read from this file stay the same.
fn tinker(dice: &mut Dice, text: &str) -> String {
    let head = if dice.roll(2) == 0 { "// moved\n" } else { "" };
    let extra = dice.roll(1000);
    format!("{head}{text}function extra{extra}() {{ k9.{}(); mk9().{}(); new C9().{}(); }}\n", dice.pick(&NAMES), dice.pick(&NAMES), dice.pick(&NAMES))
}

/// Makes one Python file's content at random. It has absolute and relative imports, submodules imported from a package, imports inside functions, and classes with several parents.
fn content_py(dice: &mut Dice) -> String {
    if dice.roll(20) == 0 {
        return "def broken(:\n".to_string();
    }
    let mut lines = Vec::new();
    let mut callable = Vec::new();
    let mut spaces = vec!["obj".to_string()];
    // A name written without a dot (m3) resolves differently depending on where the root is. The folder holding pyproject.toml is the root.
    let module = |dice: &mut Dice| match dice.roll(4) {
        0 => format!(".{}", dice.pick(&PY_STEMS)),
        1 => format!("..{}.{}", dice.pick(&FOLDERS), dice.pick(&PY_STEMS)),
        2 => dice.pick(&PY_STEMS).to_string(),
        _ => format!("{}.{}", dice.pick(&FOLDERS), dice.pick(&PY_STEMS)),
    };
    for n in 0..dice.roll(4) {
        let (name, from) = (*dice.pick(&NAMES), module(dice));
        match dice.roll(6) {
            0 => lines.push(format!("from {from} import {name}")),
            1 => lines.push(format!("from {from} import *")),
            2 => lines.push(format!("from {from} import {name} as {}", dice.pick(&NAMES))),
            3 => {
                // The name imported from the package is a submodule.
                lines.push(format!("from {} import {} as ns{n}", [".", "..", "a", "b", "c"][dice.roll(5)], dice.pick(&PY_STEMS)));
                spaces.push(format!("ns{n}"));
            }
            4 => {
                // After import a.m0, it is called as a.m0.f().
                let dotted = format!("{}.{}", dice.pick(&FOLDERS), dice.pick(&PY_STEMS));
                lines.push(format!("import {dotted}"));
                spaces.push(dotted);
            }
            _ => {
                lines.push(format!("from {from} import {name} as in{n}"));
                callable.push(format!("in{n}"));
            }
        }
    }
    let defined: Vec<&str> = NAMES.iter().copied().filter(|_| dice.roll(2) == 0).collect();
    callable.extend(defined.iter().map(|name| name.to_string()));
    for name in &defined {
        if dice.roll(3) == 0 {
            let (method, other, kind) = (dice.pick(&NAMES), dice.pick(&NAMES), dice.pick(&callable).clone());
            lines.push(format!("class {name}:\n    p: {kind}\n    def {method}(self) -> {kind}: return self.p\n    def {other}(self): self.p.{method}()"));
            continue;
        }
        let mut body = String::from(" pass;");
        for _ in 0..dice.roll(3) {
            match (callable.is_empty(), dice.roll(4)) {
                (false, 0 | 1) => body += &format!(" {}();", dice.pick(&callable)),
                // A name imported inside a function is visible only in that function.
                (_, 2) => body += &format!(" from {} import {} as inner; inner();", module(dice), dice.pick(&NAMES)),
                _ => body += &format!(" {}.{}();", dice.pick(&spaces), dice.pick(&NAMES)),
            }
        }
        lines.push(format!("def {name}():{body}"));
    }
    // Put forms where the type-following walk crosses into another file in every file: classes with several parents, names received with `with`, and properties whose type is known from the first value assigned.
    lines.push(format!("from {} import C as C9, k as k9, maker as mk9, K as K9", module(dice)));
    let kinds = ["C", "C9", "C9", callable.first().map_or("alpha", String::as_str)];
    let name = |dice: &mut Dice| *dice.pick(&NAMES);
    if dice.roll(4) > 0 {
        let mut members = String::new();
        for member in NAMES {
            if dice.roll(3) > 0 {
                members += &format!("\n{}    def {member}(self) -> {}: return self.p", ["", "", "    @staticmethod\n", "    @classmethod\n"][dice.roll(4)], dice.pick(&kinds));
            }
        }
        lines.push(format!(
            "class C{}:\n    p: {}\n    made = {}\n    def __enter__(self): return self{members}",
            ["", "(C9)", "(C9, K9)", "(K9, C9)"][dice.roll(4)],
            dice.pick(&kinds),
            dice.pick(&kinds)
        ));
    }
    if dice.roll(4) > 0 {
        let kind = dice.pick(&kinds);
        lines.push(format!("k: {kind} = {kind}()"));
    }
    if dice.roll(4) > 0 {
        let kind = dice.pick(&kinds);
        lines.push(format!("def maker() -> {kind}: return {kind}()"));
    }
    let bases = match dice.roll(3) {
        0 => dice.pick(&kinds).to_string(),
        _ => format!("{}, {}", dice.pick(&kinds), dice.pick(&kinds)),
    };
    lines.push(format!(
        "class K({bases}):\n    x: C9\n    def __init__(self, a: C9):\n        self.y = a\n        self.z = mk9()\n        self.w = self.made()\n    def go(self, a: C9):\n        self.x.{}(); a.{}(); super().{}(); self.{}(); C9().{}(); self.y.{}(); self.z.{}(); self.w.{}(); C9.{}(); K.{}()\n        with mk9() as v: v.{}()",
        name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    lines.push(format!(
        "def chain():\n    k9.{}(); mk9().{}(); v = mk9(); v.{}(); maker().{}(); mk9().{}().{}()\n    with k9 as w: w.{}()",
        name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    // Values followed as paths: functions without written return types, names taking values by position, and what a contextmanager function yields. H9 and pair9 may be another file's.
    lines.push(format!("from {} import H as H9, pair as pair9", module(dice)));
    let held = ["mk9()", "k9", "H9().first()", "C9()", "maker()", "self.left"];
    lines.push(format!(
        "class H({}):\n    def __init__(self):\n        self.left, self.right = self.both()\n        self.kept = {}\n    def both(self): return {}, {}\n    def first(self):\n        v = {}\n        return v\n    @contextmanager\n    def held(self): yield {}\n    def __getattr__(self, name) -> C9: ...\n    def __call__(self) -> {}: ...",
        ["", "H9", "C9"][dice.roll(3)],
        dice.pick(&held),
        dice.pick(&held),
        dice.pick(&held),
        dice.pick(&held),
        dice.pick(&held),
        ["C9", "K9", "H9"][dice.roll(3)]
    ));
    lines.push(format!("def pair(): return {}, {}", dice.pick(&held[..5]), dice.pick(&held[..5])));
    lines.push("g9 = None".to_string());
    lines.push(format!(
        "def taken():\n    global g9\n    g9 = mk9()\n    one, two = pair9(); one.{}(); two.{}()\n    h = H9(); h.left.{}(); h.right.{}(); h.kept.{}(); h.first().{}()\n    with h.held() as v: v.{}()\n    g9.{}()\n    h.{}.{}(); h.{}(1).{}(); h().{}()",
        name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    // Names bound in two ways, by an import and by a definition or value: at the top of the file and in a function.
    let one = name(dice);
    lines.push(format!(
        "try:\n    from {} import {} as two9\nexcept ImportError:\n    {}",
        module(dice),
        name(dice),
        ["two9 = None", "def two9(): ..."][dice.roll(2)]
    ));
    lines.push(format!(
        "def twice(flag, {one}):\n    two9(); {one}()\n    if flag:\n        from {} import {} as {one}\n    else:\n        {}\n    {one}(); [*{one}()]\n    {one} = mk9({one})\n    {one}()",
        module(dice),
        name(dice),
        [format!("def {one}(): ..."), format!("{one} = None"), format!("from {} import {one}", module(dice))][dice.roll(3)]
    ));
    // Names of the file that a function imports or defines, one decorated with what it was imported as, and one that hides a module of the package.
    lines.push(format!("late9 = None\nfrom {} import late9 as far9", module(dice)));
    lines.push(format!(
        "def later():\n    global late9\n    {}\n    late9.{}()\ndef lately(): late9(); late9.{}(); late9().{}(); far9(); far9.{}(); far9().{}()",
        [format!("from {} import {} as late9", module(dice), dice.pick(&["k", "C", "maker", "alpha"])), "class late9(C9): ...".to_string(), "def late9() -> C9: ...".to_string(), "late9 = mk9()".to_string()][dice.roll(4)],
        name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    lines.push(format!("from {} import {} as again9\n@again9.{}()\ndef again9() -> C9: ...", module(dice), dice.pick(&["k", "C", "alpha"]), name(dice)));
    if dice.roll(3) == 0 {
        lines.push(format!("{} = {}", dice.pick(&PY_STEMS), ["None", "C9()", "C9", "again9"][dice.roll(4)]));
    }
    // A name assigned again, one bound by two with statements, and positions of a written list.
    lines.push(format!(
        "def split9() -> Tuple[C9, {}]: ...\ndef again(flag):\n    v = C9()\n    v.{}()\n    v = v.{}()\n    v.{}()\n    if flag:\n        v = {}\n        v.{}()\n    v.{}()\n    with C9() as u: u.{}()\n    with mk9() as u: u.{}()\n    one, two = split9(); one.{}(); two.{}()",
        ["C9", "K9", "H9"][dice.roll(3)], name(dice), name(dice), name(dice), dice.pick(&held[..5]), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    // Fixtures, which reach tests of other files without an import, and the tests that ask for them.
    lines.push(format!("import pytest\nfrom {} import Tests9 as T9", module(dice)));
    for fixture in FIXTURES {
        let (other, kind) = (*dice.pick(&FIXTURES), dice.pick(&held[..5]));
        match dice.roll(8) {
            0 => lines.push(format!("@pytest.fixture\ndef {fixture}({other}): return {other}")),
            1 => lines.push(format!("@pytest.fixture\ndef {fixture}({other}): yield {}", [kind.to_string(), format!("{other}.{}()", name(dice))][dice.roll(2)])),
            2 => lines.push(format!("@pytest.fixture(name=\"{fixture}\")\ndef made{fixture}(): return {kind}")),
            3 => lines.push(format!("from {} import {} as {fixture}", module(dice), other)),
            _ => {}
        }
    }
    let within = |dice: &mut Dice| match dice.roll(3) {
        0 => format!("    @pytest.fixture\n    def {}(self, {}): return {}\n", dice.pick(&FIXTURES), dice.pick(&FIXTURES), dice.pick(&held[..5])),
        1 => format!("    @pytest.fixture\n    def {}(self): self.fixed = {}; return self\n", dice.pick(&FIXTURES), dice.pick(&held[..5])),
        _ => String::new(),
    };
    lines.push(format!(
        "class Tests9{}:\n{}    def test_in(self, fix0, fix1, fix2):\n        fix0.{}(); fix1.{}(); fix2.{}(); self.fixed.{}()\ndef test_out(fix0, fix1, fix2):\n    fix0.{}(); fix1.{}(); fix2.{}()",
        ["", "(T9)", "(C9)"][dice.roll(3)],
        within(dice),
        name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    lines.join("\n") + "\n"
}

/// Edits only bodies. Shifts lines and adds a line to the body of the last function (chain) that calls through an imported name. In Python every name in a module is exported, so no function is added.
fn tinker_py(dice: &mut Dice, text: &str) -> String {
    let head = if dice.roll(2) == 0 { "# moved\n" } else { "" };
    format!("{head}{text}    k9.{}(); mk9().{}(); C9().{}()\n", dice.pick(&NAMES), dice.pick(&NAMES), dice.pick(&NAMES))
}

/// Changes a path alias, the workspace settings, or the name and entries of the package in a folder.
fn config_ts(dice: &mut Dice, repo: &Path) -> PathBuf {
    // The seeds keep the path aliases they had: which of the three changes is rolled with a copy of the dice.
    let (mut aside, alias) = (Dice(dice.0), dice.roll(3));
    match aside.roll(6) {
        0 => {
            let (name, text) = [("package.json", r#"{ "workspaces": ["*"] }"#), ("pnpm-workspace.yaml", "packages:\n  - a\n  - b\n")][aside.roll(2)];
            let config = repo.join(name);
            if fs::remove_file(&config).is_err() {
                fs::write(&config, text).unwrap();
            }
            config
        }
        1 | 2 => {
            let (folder, name) = (aside.pick(&FOLDERS), ["@x/a", "@x/a", "@x/b"][aside.roll(3)]);
            let entries = [r#""main": "m0.js""#, r#""exports": { "./*": "./dist/*.js" }"#, r#""exports": { "./*": { "source": "./*.ts", "default": "./dist/no/*.js" } }"#][aside.roll(3)];
            let config = repo.join(folder).join("package.json");
            if repo.join(folder).is_dir() {
                fs::write(&config, format!(r#"{{ "name": "{name}", {entries} }}"#)).unwrap();
            }
            config
        }
        _ => {
            let config = repo.join("tsconfig.json");
            match alias {
                0 => drop(fs::remove_file(&config)),
                n => fs::write(&config, format!(r#"{{ "compilerOptions": {{ "paths": {{ "@lib/*": ["./{}/*"] }} }} }}"#, FOLDERS[n])).unwrap(),
            }
            config
        }
    }
}

/// Adds and removes package markers (__init__.py) and project markers (pyproject.toml). Whether a folder is a package and where the root is change.
fn config_py(dice: &mut Dice, repo: &Path) -> PathBuf {
    let folder = repo.join(["", "a", "b", "c"][dice.roll(4)]);
    let path = folder.join(["__init__.py", "pyproject.toml"][dice.roll(2)]);
    fs::create_dir_all(&folder).unwrap();
    match (dice.roll(3), path.ends_with("pyproject.toml")) {
        (0, _) => drop(fs::remove_file(&path)),
        (1, true) => fs::write(&path, format!("[tool.setuptools.packages.find]\nwhere = [\"{}\"]\n", dice.pick(&FOLDERS))).unwrap(),
        (_, true) => fs::write(&path, "[project]\nname = \"x\"\n").unwrap(),
        _ => fs::write(&path, content_py(dice)).unwrap(),
    }
    path
}

/// Makes one Go file's content at random: imports (plain, named, dot, blank), functions, methods, interfaces, top-level variables,
/// bare calls, calls through selector expressions, calls after go and defer, and calls with type arguments.
/// A selector's receiver can be a name that is no import's name (obj), a name given to an import (ns0), a name that may be an imported folder's `package` name (a, b), or a top-level name of this file.
/// `package` names are picked leaning to one side (a). A folder can be imported under a name only when its files write the same name. Test packages (a_test) are mixed in too.
/// Parameters, short declarations and range variables with the same name as a top-level name of this file are included too. Calls to that name in their scope stay unlinked, and calls outside the scope link to the top-level definition.
/// Build lines (`GO_BUILDS`) and `import "C"` are mixed in too. A file excluded from the build the index reads exports no top-level names and looks up no names of other files.
/// Calls through a value's type are included too. Types (`GO_TYPES`) and their methods (`GO_METHODS`) are written separately, and methods are called with that type on a receiver or parameter. Type, method and call can each land in a different file.
/// Calls through variables declared with a type inside functions, and through values returned by functions (`GO_FUNCS`) and methods (`GO_GIVERS`) that declare the type of their first result, are included too. The definition that produced the value, its type and that type's methods can each land in a different file.
/// Calls through structs (`GO_STRUCTS`) and interfaces (`GO_FACES`) that declare fields and embed types, and through package top-level variables (`GO_VARS`), are included too. The field's type, the embedded type and the variable can each land in a different file or package.
/// Import paths mesh with the module paths `config_go` writes. They point at folders under a module, a module's top package (the repository folder for the repository folder's module),
/// and folders that became inner modules. Paths that would reach a repository file (side.d.ts) if resolved by another language's way are mixed in too. Those must not resolve.
fn content_go(dice: &mut Dice) -> String {
    if dice.roll(20) == 0 {
        return "package p\n\nfunc broken( {\n".to_string();
    }
    // Build lines and C are picked with the side random generator. Rolling more dice here would change every later edit for the same seed.
    let mut side = Dice(dice.0 ^ 0x36FB_EFAA_6FB1_25E3);
    // One in six writes a build line. Three of those are lines the build the index reads excludes. Writing them more often would miss some kinds of linked rows (`GO_ROWS`) for the set seeds.
    let build = if side.roll(6) == 0 { side.pick(&GO_BUILDS).0 } else { "" };
    let mut lines = vec![format!("{build}package {}", dice.pick(&["a", "a", "a", "a", "a", "a", "b", "a_test"]))];
    // A build with cgo off excludes files that import C.
    if side.roll(16) == 0 {
        lines.push("import \"C\"".to_string());
    }
    let mut spaces = vec!["obj".to_string(), "a".to_string(), "a".to_string(), "b".to_string()];
    for n in 0..dice.roll(4) {
        let path = match dice.roll(10) {
            0 => "fmt".to_string(),
            1..=5 => format!("example.com/x/{}", dice.pick(&FOLDERS)),
            6 => "example.com/x".to_string(),
            7 => "example.com/y".to_string(),
            8 => "./side".to_string(),
            _ => format!("../{}/side", dice.pick(&FOLDERS)),
        };
        match dice.roll(6) {
            0 | 4 => lines.push(format!("import \"{path}\"")),
            1 | 5 => {
                lines.push(format!("import ns{n} \"{path}\""));
                spaces.extend([format!("ns{n}"), format!("ns{n}")]);
            }
            2 => lines.push(format!("import . \"{path}\"")),
            _ => lines.push(format!("import _ \"{path}\"")),
        }
    }
    let name = |dice: &mut Dice| *dice.pick(&GO_NAMES);
    let defined: Vec<&str> = GO_NAMES.iter().copied().filter(|_| dice.roll(3) == 0).collect();
    for defining in &defined {
        let mut body = String::new();
        let hidden = |dice: &mut Dice| *dice.pick(&defined);
        // One in four takes a top-level name of this file as a parameter.
        let taken = if dice.roll(4) == 0 { format!("{} func()", hidden(dice)) } else { String::new() };
        for _ in 0..dice.roll(6) {
            match dice.roll(9) {
                0 => body += &format!(" {}();", name(dice)),
                1 => body += &format!(" go {}();", name(dice)),
                2 => body += &format!(" defer {}.{}();", dice.pick(&spaces), name(dice)),
                3 => body += &format!(" {}[int]({}());", name(dice), name(dice)),
                4 => body += &format!(" inner := func() {{ {}() }}; inner();", name(dice)),
                // Hides it only inside the block. Calling the same name outside the block gives the top-level definition.
                5 => {
                    let (local, after) = (hidden(dice), name(dice));
                    body += &format!(" {{ {local} := obj.{}; {local}() }}; {after}();", name(dice));
                }
                6 => {
                    let local = hidden(dice);
                    body += &format!(" for _, {local} := range obj.{}() {{ {local}(); {}() }};", name(dice), name(dice));
                }
                // A call through a top-level name of this file. The receiver is a bound name, so it is not looked up in the package.
                7 => body += &format!(" {}.{}();", hidden(dice), name(dice)),
                _ => body += &format!(" {}.{}();", dice.pick(&spaces), name(dice)),
            }
        }
        // One in three is a type with its methods. The receiver is a value or a pointer.
        match dice.roll(3) {
            0 => lines.push(format!("type {defining} struct{{}}\nfunc (t {}{defining}) {}({taken}) {{{body} }}", ["", "*"][dice.roll(2)], name(dice))),
            _ => lines.push(format!("func {defining}({taken}) {{{body} }}")),
        }
    }
    if dice.roll(3) == 0 {
        lines.push(format!("type I interface {{\n\t{}()\n\t{}() int\n}}", name(dice), name(dice)));
    }
    // Calls through a value's type. A type, its methods, and functions calling those methods through a receiver or parameter are written one per line. `typed_go` reads these forms back from the source.
    // Methods are written in files that do not define the type too, becoming methods of a type another file of the same package defines. Forms whose type the engine does not read (slices, variadic parameters, names hidden by type parameters) are mixed in too.
    // These too are picked with the side random generator.
    // The imported folder is picked leaning to the two folders that hold files from the start.
    let near = ["a", "a", "b", "b", "c"];
    for n in 0..side.roll(7) {
        let (of, method, star) = (*side.pick(&GO_TYPES), *side.pick(&GO_METHODS), ["", "*"][side.roll(2)]);
        let line = match side.roll(12) {
            0 | 1 => format!("type {of} struct{{}}"),
            2..=4 => format!("func (r9 {star}{of}) {method}() {{}}"),
            5 | 6 => format!("func (r9 {star}{of}) U{n}() {{ r9.{method}() }}"),
            7 | 8 => format!("func u{n}(v9 {star}{of}) {{ v9.{method}() }}"),
            // A type from another package. Every other time that package is imported with a name. Using only the names of imports picked above rarely reaches the type.
            9 | 10 => {
                let named = side.roll(2) == 0;
                if named {
                    lines.insert(1, format!("import t{n} \"example.com/x/{}\"", side.pick(&near)));
                }
                format!("func u{n}(v9 {star}{}.{of}) {{ v9.{method}() }}", if named { format!("t{n}") } else { side.pick(&spaces).clone() })
            }
            _ => format!("func u{n}{} {{ v9.{method}() }}", [format!("(v9 []{of})"), format!("(v9 ...{of})"), format!("[{of} any](v9 {star}{of})")][side.roll(3)]),
        };
        lines.push(line);
    }
    // Calls through variables declared inside functions and through values calls returned. Functions and methods declaring the type of their first result, and functions where a variable receives that value or a method is called directly on it, are written one per line. `typed_go` reads these forms back too.
    // Forms whose value or type the engine does not read (the second name on the left, slices, results hidden by type parameters) and forms where the declared type comes before the value (var v9 T = F()) are mixed in too. These too are picked with the side random generator.
    // Names are picked leaning to the first ones. Picked evenly, the definition producing the value, its type and that type's methods rarely mesh.
    let skewed = |side: &mut Dice, names: &[&'static str; 2]| names[(side.roll(4) == 0) as usize];
    for n in 0..side.roll(14) {
        let (of, to, star) = (skewed(&mut side, &GO_TYPES), skewed(&mut side, &GO_TYPES), ["", "*"][side.roll(2)]);
        let (maker, giver) = (skewed(&mut side, &GO_FUNCS), skewed(&mut side, &GO_GIVERS));
        // One in four calls a method that returns a value.
        let method = if side.roll(4) == 0 { skewed(&mut side, &GO_GIVERS) } else { skewed(&mut side, &GO_METHODS) };
        // One in three is a type and function of another package. Half of those import that package with a name.
        let through = match side.roll(6) {
            0 => {
                lines.insert(1, format!("import s{n} \"example.com/x/{}\"", side.pick(&near)));
                format!("s{n}.")
            }
            1 => format!("{}.", side.pick(&spaces)),
            _ => String::new(),
        };
        // Forms of writing the result: one, the first of several, named, a type of another package, and an unread slice.
        let result = [format!("{star}{to}"), format!("{to}"), format!("({star}{to}, error)"), format!("(z9 {star}{to})"), format!("{star}{through}{to}"), format!("[]{to}")][side.roll(6)].clone();
        let line = match side.roll(14) {
            // One in eight has a type parameter hiding the result's name.
            0..=2 => format!("func {maker}{}() {result} {{ return }}", if side.roll(8) == 0 { format!("[{to} any]") } else { String::new() }),
            3..=5 => format!("func (r9 {star}{of}) {giver}() {result} {{ return }}"),
            6 | 7 => {
                let declared = [
                    format!("var v9 {star}{through}{of}"),
                    format!("v9 := {through}{of}{{}}"),
                    format!("v9 := &{through}{of}{{}}"),
                    format!("v9 := new({through}{of})"),
                    format!("v9 := a9.({star}{through}{of})"),
                    format!("v9, ok := a9.({star}{through}{of})"),
                    format!("v9 := []{of}{{}}"),
                    format!("var v9 {star}{of} = {through}{maker}()"),
                ];
                format!("func w{n}(a9 any) {{ {}; v9.{method}() }}", side.pick(&declared))
            }
            8..=10 => {
                let taken = [
                    format!("v9 := {through}{maker}(); v9.{method}()"),
                    format!("v9, err := {through}{maker}(); v9.{method}()"),
                    format!("var v9 = {through}{maker}(); v9.{method}()"),
                    format!("{through}{maker}().{method}()"),
                    format!("_, v9 := {through}{maker}(); v9.{method}()"),
                ];
                format!("func w{n}() {{ {} }}", side.pick(&taken))
            }
            11 | 12 => format!("func w{n}(a9 {star}{through}{of}) {{ {} }}", [format!("v9 := a9.{giver}(); v9.{method}()"), format!("a9.{giver}().{method}()")][side.roll(2)]),
            _ => format!("func w{n}() {{ {} }}", [format!("y9 := {through}{maker}(); v9 := y9.{giver}(); v9.{method}()"), format!("{through}{maker}().{giver}().{method}()")][side.roll(2)]),
        };
        lines.push(line);
    }
    // Calls through fields, embedded types and package top-level variables. Structs and interfaces, methods on them, variables, and functions calling methods through them are written one per line. `typed_go` reads these forms back too.
    // Fields whose type the engine does not read (slices, function types, names hidden by type parameters), structs with two embedded types, and parameters and imports that bind a variable's name are mixed in too.
    // Picked with a third random generator. Rolling the first two more would change the earlier lines for the same seed.
    // The mixing values (this one, the one of the side generator and the one of `loose_go`) were chosen so that the 150 steps of the set seed meet every kind of row these lines produce (`GO_ROWS`). Of forty pairs tried for the other two, one met them all.
    let mut more = Dice(dice.0 ^ 8);
    let wide: Vec<&str> = GO_TYPES.into_iter().chain(GO_STRUCTS).collect();
    // Variable names this file has already bound. A file declares a name once or gives it to an import once.
    let mut bound: Vec<&str> = Vec::new();
    for n in 0..more.roll(12) {
        let (of, star) = (skewed(&mut more, &GO_STRUCTS), ["", "*"][more.roll(2)]);
        // Field and variable types are picked leaning to types with methods. Mixing structs evenly rarely reaches a method through a field.
        let to = if more.roll(3) == 0 { *more.pick(&wide) } else { skewed(&mut more, &GO_TYPES) };
        let (method, held) = (skewed(&mut more, &GO_METHODS), skewed(&mut more, &GO_VARS));
        // One in six is from another package. That package is imported with a name.
        let through = if more.roll(6) == 0 {
            lines.insert(1, format!("import e{n} \"example.com/x/{}\"", more.pick(&near)));
            format!("e{n}.")
        } else {
            String::new()
        };
        // Every other time, a function calling through the type or variable just written, and the type and method it reaches, are written together in the same file. Lines picked separately rarely mesh type, field and method.
        // The type reached is the other struct (peer). A type this file defines is this file's even when another file defines the same name.
        let (paired, peer) = (more.roll(2) == 0, GO_STRUCTS[(of == GO_STRUCTS[0]) as usize]);
        let reached = |lines: &mut Vec<String>, of: &str| lines.extend([format!("type {of} struct {{ g9 []{to} }}"), format!("func (r9 {of}) {method}() {{}}")]);
        let line = match more.roll(23) {
            0..=3 => {
                // One in eight has a type parameter hiding the names of fields and embedded types.
                let hidden = if more.roll(8) == 0 { format!("[{} any]", more.pick(&GO_TYPES)) } else { String::new() };
                let mut members: Vec<String> = (0..1 + more.roll(3))
                    .map(|at| {
                        let (to, star) = (if at > 0 { *more.pick(&wide) } else if paired { peer } else { to }, ["", "*"][more.roll(2)]);
                        match more.roll(10) {
                            0..=3 => format!("{} {star}{through}{to}", ["f9", "f9", "f9", "g9"][more.roll(4)]),
                            4 => format!("f9 []{to}"),
                            5 => format!("{method} func()"),
                            _ => format!("{star}{through}{to}"),
                        }
                    })
                    .collect();
                // If the first member is a field, go through that field; if it is an embedded type, call its method directly or go through the value its method returns.
                // When embedding, one in four also writes a function-typed field of the same name. That field hides the embedded type's method.
                let giver = skewed(&mut more, &GO_GIVERS);
                let called = match (members[0].split_once(' '), more.roll(4)) {
                    (Some((field, _)), at) => [format!("v9.{field}.{method}()"), format!("y9 := v9.{field}; y9.{method}()")][at % 2].clone(),
                    (None, 0) if paired => {
                        members.push(format!("{method} func()"));
                        format!("v9.{method}()")
                    }
                    (None, 1) if paired => {
                        lines.push(format!("func (r9 {peer}) {giver}() *{peer} {{ return }}"));
                        format!("v9.{giver}().{method}()")
                    }
                    _ => format!("v9.{method}()"),
                };
                if paired {
                    reached(&mut lines, peer);
                    lines.push(format!("func x{n}p(v9 {star}{of}) {{ {called} }}"));
                }
                format!("type {of}{hidden} struct {{ {} }}", members.join("; "))
            }
            4 | 5 => {
                // Names are picked leaning to the first ones and embedded interfaces leaning to the last ones. That way the walk sometimes goes up to an embedded interface's methods.
                let face = skewed(&mut more, &GO_FACES);
                let other = GO_FACES[(face == GO_FACES[0]) as usize];
                let mut members: Vec<String> = (0..1 + more.roll(2))
                    .map(|_| if (more.roll(3) == 0) == (face == GO_FACES[0]) { format!("{}()", skewed(&mut more, &GO_METHODS)) } else { format!("{through}{}", GO_FACES[(more.roll(4) != 0) as usize]) })
                    .collect();
                if paired {
                    members[0] = other.to_string();
                    lines.extend([format!("type {other} interface {{ {method}() }}"), format!("func x{n}p(v9 {face}) {{ v9.{method}() }}")]);
                }
                format!("type {face} interface {{ {} }}", members.join("; "))
            }
            6..=8 => [format!("func (r9 {star}{of}) {method}() {{}}"), format!("func (r9 {star}{of}) {}() {star}{to} {{ return }}", skewed(&mut more, &GO_GIVERS))][(more.roll(4) == 0) as usize].clone(),
            9..=12 => {
                // One in six has a parameter binding the variable's name. One in four is an interface type.
                let by = if more.roll(6) == 0 { held } else { "v9" };
                let on = if more.roll(4) == 0 { skewed(&mut more, &GO_FACES) } else { of };
                let body = [
                    format!("{by}.{method}()"),
                    format!("{by}.{method}()"),
                    format!("{by}.f9.{method}()"),
                    format!("{by}.f9.{method}()"),
                    format!("{by}.g9.f9.{method}()"),
                    format!("{by}.{to}.{method}()"),
                    format!("y9 := {by}.f9; y9.{method}()"),
                    format!("{by}.{}().{method}()", skewed(&mut more, &GO_GIVERS)),
                    format!("{by}.{}().{method}()", skewed(&mut more, &GO_GIVERS)),
                ];
                format!("func x{n}({by} {star}{through}{on}) {{ {} }}", more.pick(&body))
            }
            13 | 14 if !bound.contains(&held) => {
                bound.push(held);
                let to = if paired { of } else { to };
                let declared = [
                    format!("var {held} {star}{through}{to}"),
                    format!("var {held} = {through}{to}{{}}"),
                    format!("var {held} = &{through}{to}{{}}"),
                    format!("var {held} = new({through}{to})"),
                    format!("var {held} []{to}"),
                    format!("var {held} = {through}{}()", skewed(&mut more, &GO_FUNCS)),
                    format!("var {held} = {through}{}()", skewed(&mut more, &GO_FUNCS)),
                ];
                // A variable declared by a call is followed only in the same file. With that form, the calling function is always written too.
                let at = more.roll(7);
                if paired {
                    reached(&mut lines, of);
                }
                lines.extend((paired || at > 4).then(|| format!("func z{n}p() {{ {held}.{method}() }}")));
                declared[at].clone()
            }
            // Give the variable's name to an import. Calls through that name belong to the imported package, so they are not looked up as the variable.
            15 if !bound.contains(&held) => {
                bound.push(held);
                lines.insert(1, format!("import {held} \"example.com/x/{}\"", more.pick(&near)));
                format!("func z{n}() {{ {held}.{method}() }}")
            }
            _ => {
                // One in eight prefixes a name that may never have been imported, and three in eight import another package with a name and go through that package's variable.
                let through = match more.roll(8) {
                    0 => format!("{}.", more.pick(&spaces)),
                    1..=3 if through.is_empty() => {
                        lines.insert(1, format!("import e{n} \"example.com/x/{}\"", more.pick(&near)));
                        format!("e{n}.")
                    }
                    _ => through,
                };
                format!("func z{n}() {{ {through}{held}.{}{method}() }}", ["", "", "", "f9.", &format!("{to}.")][more.roll(5)])
            }
        };
        lines.push(line);
    }
    if dice.roll(3) == 0 {
        lines.push(format!("var (\n\tk = 1\n\thook = func() {{ {}() }}\n)", name(dice)));
    }
    loose_go(&mut Dice(dice.0 ^ 23), &mut lines);
    // A name defined twice in a file has no type and no method. Three files in four keep the first definition of each.
    if more.roll(4) > 0 {
        let mut seen: HashSet<String> = HashSet::new();
        lines.retain(|line| {
            let mut words = line.split([' ', '(', '[', '*', ')']).filter(|word| !word.is_empty());
            let name = match (words.next(), words.next(), words.next(), words.next()) {
                (Some("type"), Some(name), ..) => name.to_string(),
                (Some("func"), Some(name), ..) if GO_FUNCS.contains(&name) || name.starts_with('K') => name.to_string(),
                (Some("func"), Some("r7" | "r9" | "b7"), Some(of), Some(method)) => format!("{of}.{}", if method == "E]" { "N" } else { method }),
                _ => return true,
            };
            seen.insert(name)
        });
    }
    lines.join("\n") + "\n"
}

/// Lines whose types come from further away: constants, types declared over other types, generic types and functions, function values and method values, elements and keys, ranges over functions, and variables declared from any of them.
/// Each kind of definition is in one file of three or four, so that the files of a package often declare a name once. One file in two has calls of every form.
fn loose_go(dice: &mut Dice, lines: &mut Vec<String>) {
    // A name of another package one time in four.
    let far = |dice: &mut Dice, lines: &mut Vec<String>, name: &str| match dice.roll(4) {
        0 => {
            let at = lines.len();
            lines.insert(1, format!("import i{at} \"example.com/x/{}\"", dice.pick(&["a", "a", "b", "b", "c"])));
            format!("i{at}.{name}")
        }
        _ => name.to_string(),
    };
    let (of, other) = if dice.roll(2) == 0 { ("L0", "L1") } else { ("L1", "L0") };
    let to = far(dice, lines, other);
    let method = |dice: &mut Dice, of: &str, name: &str, to: &str| match dice.roll(3) {
        0 => format!("func (r7 *{of}) {name}(yield func(*{to}) bool) {{}}"),
        _ => format!("func (r7 *{of}) {name}() *{to} {{ return nil }}"),
    };
    let methods: Vec<String> = GO_LOOSE.iter().map(|name| method(dice, of, name, &to)).collect();
    match dice.roll(8) {
        // The comment keeps `typed_go` from reading it.
        0..=2 => {
            lines.push(format!("type {of} struct {{ f7 *{to}; h7 func() *{to}; m7 map[{of}]*{to}; *{to} }} // loose"));
            lines.extend(methods);
            if dice.roll(3) > 0 {
                lines.push(format!("type {other} {}{of}", ["[]*", "func() *"][dice.roll(2)]));
                lines.extend(GO_LOOSE.map(|name| method(dice, other, name, of)));
            }
        }
        3 => lines.push(format!("type {of} {}{to}", ["", "= ", "= *", "[]*", "func() *"][dice.roll(5)])),
        4 => lines.extend(methods),
        _ => {}
    }
    if dice.roll(4) == 0 {
        lines.push(["func K0() (*L0, *L1) { return }", "func K0[E any](x7 E) E { return x7 }"][dice.roll(2)].to_string());
        lines.push(format!("func K1({} {{ return }}", [format!("x7 {of}) *B0[*{to}]"), format!(") func() *{to}"), format!("x7 *{of}) *{to}")][dice.roll(3)]));
    }
    if dice.roll(4) == 0 {
        lines.push(format!("type B0[E any] struct {{ e7 E; f7 *{to} }} // loose\nfunc (b7 *B0[E]) N0() E {{ return b7.e7 }}"));
    }
    if dice.roll(4) == 0 {
        lines.push([format!("const C0 {to} = 1"), format!("const (\n\tC0 {of} = iota\n\tC2\n)")][dice.roll(2)].clone());
    }
    if dice.roll(4) == 0 {
        for (held, other) in [("V0", "V1"), ("V1", "V0")] {
            let make = *dice.pick(&["K0", "K1"]);
            let (make, other) = (far(dice, lines, make), far(dice, lines, other));
            let value = [format!("{make}(C0)"), format!("{other}.N0()"), format!("{other}.N1"), format!("func() *{to} {{ return nil }}"), format!("map[{of}]*{to}{{}}"), format!("{other}.f7"), format!("&{to}{{}}"), format!("&{to}{{}}")];
            lines.push(format!("var {held} = {}", dice.pick(&value)));
        }
        lines.push("var V2, V3 = K0()".to_string());
    }
    if dice.roll(2) == 0 {
        return;
    }
    let (method, make, held) = (*dice.pick(&GO_LOOSE), *dice.pick(&["K0", "K1"]), *dice.pick(&["V0", "V1"]));
    let (to, make, held) = (far(dice, lines, "L1"), far(dice, lines, make), far(dice, lines, held));
    let used = [
        format!("a7.{method}().N1()"),
        format!("g7 := a7.{method}; g7().N0()"),
        format!("for x7 := range a7.{method} {{ x7.N0() }}"),
        format!("a7.f7.{method}(); a7.h7().N1()"),
        "for x7, y7 := range a7.m7 { x7.N0(); y7.N1() }".to_string(),
        format!("{make}(a7).{method}()"),
        format!("x7, y7 := {make}(); x7.N0(); y7.N1()"),
        format!("C0.{method}(); C2.N0()"),
        format!("{held}.{method}(); {held}().N0(); {held}[a7].N1(); V3.N0()"),
        format!("{to}(a7).{method}()"),
        format!("B0[*{to}]{{}}.N0().{method}()"),
        format!("a7[0].{method}(); a7().N1()"),
        format!("switch x7 := any(a7).(type) {{ case *{to}: x7.{method}(); default: x7.N1() }}"),
    ];
    for (form, used) in used.iter().enumerate() {
        lines.push(format!("func y{form}(a7 {}{}) {{ {used} }}", ["", "*"][dice.roll(2)], dice.pick(&["L0", "L1"])));
    }
}

/// Where a value came from: a declared type (None for a form the engine does not read), the value of a function call (as called: `F0`, `s3.F0`),
/// or a name this function does not bind (as written: `G0`, `e3.G0`). That name may be a package top-level variable.
#[derive(Clone)]
enum Origin {
    Written(Option<String>),
    Made(String),
    /// The first value of a function call, for the first of two names.
    First(String),
    Held(String),
}

/// One call through a value: (line, where the receiver's value started, the methods and fields gone through from there in order, the called name, the form the receiver was written in). A field gone through is written with a leading dot (`.f9`).
type Reached = (usize, Origin, Vec<String>, String, &'static str);

/// The forms `content_go` uses to call methods on values of struct or interface types. Written in the last slot of `Reached`.
const WIDE: [&str; 4] = ["on a struct or interface", "through a field", "by a name declared from a field", "after a method of a struct or interface"];

/// What `typed_go` read from one file. Definitions are in the order written.
#[derive(Default)]
struct Typed {
    /// Types defined at top level, each as often as it is defined.
    types: Vec<String>,
    /// (owner, name, type declared for the first result) of methods.
    methods: Vec<(String, String, Option<String>)>,
    /// (name, type declared for the first result) of top-level functions (`GO_FUNCS`).
    funcs: Vec<(String, Option<String>)>,
    calls: Vec<Reached>,
    /// (owner, name, declared type, is embedded) of fields. An embedded type is a field called by the type's last name. Interfaces embedded in interfaces have an empty name.
    fields: Vec<(String, String, Option<String>, bool)>,
    /// Types defined as interfaces.
    faces: HashSet<String>,
    /// (name, where the value came from) of top-level variables (`GO_VARS`).
    vars: Vec<(String, Origin)>,
    /// Names that look like an imported package's name: a name given to an import or the last path segment.
    named: HashSet<String>,
}

/// Reads back from source the parts of calls through a value's type that `content_go` wrote one per line. Lines the engine wrote are not read.
/// Also reads struct fields and embedded types, interfaces embedded in interfaces, declared types of top-level variables, and names given to imports.
/// Of declared types, keeps only those that can have methods. One `*` is stripped. Slices, variadic parameters and names hidden by type parameters have no type.
/// Only the first result is read, marked when it is the first of several (`LISTED`). Statements in a function are read in order, recording for each name where its value came from. If a declaration writes a type, that is the type even with a value. The second name on the left is an error, which has none of these methods.
fn typed_go(text: &str) -> Typed {
    let mut read = Typed::default();
    let called = |body: &str, by: &str| body.split_once(&format!("{{ {by}.")).and_then(|(_, rest)| rest.split_once("()")).map(|(member, _)| member.to_string());
    let named = |written: &str| {
        let of = written.strip_prefix('*').unwrap_or(written);
        (!of.is_empty() && !of.starts_with(['[', '.', '*'])).then(|| of.to_string())
    };
    // A slice written where other files read (results, fields, top-level variables) has the written text itself as its type. That type has no methods, and what is looked up in the package is the element's name.
    let wide = |written: &str| named(written).or_else(|| written.starts_with("[]").then(|| written.to_string()));
    // The type of the first result written after the parameter list, ending in `LISTED` if there are more.
    let given = |after: &str| {
        after.split_once(" {").and_then(|(written, _)| {
            let several = written.starts_with('(') && written.contains(',');
            let first = written.trim_start_matches('(').split([',', ')']).next().unwrap().trim_start_matches("z9 ");
            wide(first).map(|of| if several { of + LISTED } else { of })
        })
    };
    for (at, line) in text.lines().enumerate() {
        if let Some(name) = line.strip_prefix("type ").and_then(|rest| rest.strip_suffix(" struct{}")).filter(|name| GO_TYPES.contains(name)) {
            read.types.push(name.to_string());
        } else if let Some((written, rest)) = line.strip_prefix("func (r9 ").and_then(|rest| rest.split_once(") ")) {
            let of = written.trim_start_matches('*').to_string();
            let (name, after) = rest.split_once("() ").unwrap();
            read.methods.push((of.clone(), name.to_string(), given(after)));
            read.calls.extend(called(rest, "r9").map(|member| (at + 1, Origin::Written(Some(of)), Vec::new(), member, "receiver")));
        } else if let Some((head, rest)) = line.strip_prefix("func u").and_then(|rest| rest.split_once("(v9 ")) {
            let (written, body) = rest.split_once(") ").unwrap();
            let hidden = head.split_once('[').map(|(_, bound)| bound.trim_end_matches(" any]"));
            let of = named(written).filter(|of| hidden != Some(of.as_str()));
            read.calls.push((at + 1, Origin::Written(of), Vec::new(), called(body, "v9").unwrap(), "parameter"));
        } else if let Some((head, after)) = line.strip_prefix("func ").filter(|rest| GO_FUNCS.iter().any(|name| rest.starts_with(name))).and_then(|rest| rest.split_once("() ")) {
            let (name, hidden) = head.split_once('[').map_or((head, None), |(name, bound)| (name, Some(bound.trim_end_matches(" any]"))));
            read.funcs.push((name.to_string(), given(after).filter(|of| hidden != Some(first_of(of.trim_start_matches("[]"))))));
        } else if let Some((name, members)) = line.strip_prefix("type ").and_then(|rest| rest.strip_suffix(" }")).and_then(|rest| rest.split_once(" struct { ")) {
            let (name, hidden) = name.split_once('[').map_or((name, None), |(name, bound)| (name, Some(bound.trim_end_matches(" any]"))));
            // Function types are not read. Names hidden by type parameters are not read either.
            let seen = |written: &str| wide(written).filter(|of| !of.contains('(') && hidden != Some(of.trim_start_matches("[]")));
            read.types.push(name.to_string());
            for member in members.split("; ") {
                read.fields.push(match member.split_once(' ') {
                    Some((field, written)) => (name.to_string(), field.to_string(), seen(written), false),
                    None => (name.to_string(), member.rsplit(['.', '*']).next().unwrap().to_string(), seen(member), true),
                });
            }
        } else if let Some((name, members)) = line.strip_prefix("type ").and_then(|rest| rest.strip_suffix(" }")).and_then(|rest| rest.split_once(" interface { ")) {
            read.types.push(name.to_string());
            read.faces.insert(name.to_string());
            for member in members.split("; ") {
                match member.strip_suffix("()") {
                    Some(method) => read.methods.push((name.to_string(), method.to_string(), None)),
                    None => read.fields.push((name.to_string(), String::new(), named(member), true)),
                }
            }
        } else if let Some((name, rest)) = line.strip_prefix("var ").and_then(|rest| rest.split_once(' ')).filter(|(name, _)| GO_VARS.contains(name)) {
            let literal = |value: &str| value.strip_suffix("{}").map(|of| of.trim_start_matches('&').to_string()).or_else(|| Some(value.strip_prefix("new(")?.strip_suffix(')')?.to_string()));
            let origin = match rest.strip_prefix("= ") {
                None => Origin::Written(wide(rest)),
                Some(value) => literal(value).map_or_else(|| Origin::Made(value.trim_end_matches("()").to_string()), |of| Origin::Written(wide(&of))),
            };
            read.vars.push((name.to_string(), origin));
        } else if let Some(rest) = line.strip_prefix("import ") {
            let (alias, path) = rest.split_once(' ').map_or((None, rest), |(alias, path)| (Some(alias), path));
            read.named.insert(alias.unwrap_or_else(|| path.trim_matches('"').rsplit('/').next().unwrap()).to_string());
        } else if let Some((taken, body)) = line.strip_prefix("func x").and_then(|rest| rest.split_once('(')).and_then(|(_, rest)| rest.split_once(") { ")) {
            let origin = Origin::Written(named(taken.split_once(' ').unwrap().1));
            // A call through a name declared holding one field (y9 := v9.f9; y9.M0()) is the same as a call through that field (v9.f9.M0()).
            let (chain, declared) = match body.trim_end_matches(" }").split_once("; y9.") {
                Some((declared, called)) => (format!("{}.{called}", declared.trim_start_matches("y9 := ")), true),
                None => (body.trim_end_matches(" }").to_string(), false),
            };
            let mut parts: Vec<&str> = chain.trim_end_matches("()").split('.').skip(1).collect();
            let member = parts.pop().unwrap();
            let mut over: Vec<String> = Vec::new();
            for part in parts {
                match part.strip_suffix("()") {
                    // Go through the value a method returned. Calling that method is a call too.
                    Some(method) => {
                        read.calls.push((at + 1, origin.clone(), over.clone(), method.to_string(), WIDE[0]));
                        over.push(method.to_string());
                    }
                    None => over.push(format!(".{part}")),
                }
            }
            let by = match over.last() {
                _ if declared => WIDE[2],
                None => WIDE[0],
                Some(hop) if hop.starts_with('.') => WIDE[1],
                Some(_) => WIDE[3],
            };
            read.calls.push((at + 1, origin, over, member.to_string(), by));
        } else if let Some(chain) = line.strip_prefix("func z").and_then(|rest| rest.split_once("() { ")).and_then(|(_, body)| body.strip_suffix("() }")) {
            let parts: Vec<&str> = chain.split('.').collect();
            let held = parts.iter().position(|part| GO_VARS.contains(part)).unwrap();
            let over = parts[held + 1..parts.len() - 1].iter().map(|part| format!(".{part}")).collect();
            read.calls.push((at + 1, Origin::Held(parts[..=held].join(".")), over, parts[parts.len() - 1].to_string(), "variable"));
        } else if let Some((taken, body)) = line.strip_prefix("func w").and_then(|rest| rest.split_once('(')).and_then(|(_, rest)| rest.split_once(") { ")) {
            // name → (where the value started, methods gone through, the word that calls through that name)
            let mut held: std::collections::HashMap<&str, (Origin, Vec<String>, &'static str)> = Default::default();
            if let Some(written) = taken.strip_prefix("a9 ") {
                held.insert("a9", (Origin::Written(named(written)), Vec::new(), "parameter"));
            }
            for statement in body.trim_end_matches(" }").split("; ") {
                let (names, value) = match statement.strip_prefix("var ") {
                    Some(rest) => rest.split_once(" = ").unwrap_or((rest, "")),
                    None => statement.split_once(" := ").unwrap_or(("", statement)),
                };
                // If the value is an expression with a written type (a literal, new, a type assertion), it is that type; if it is a call, it is the value the call returned. A chain produces values from the front.
                let literal = value.strip_suffix("{}").map(|of| of.trim_start_matches('&')).or_else(|| value.strip_prefix("new(").or_else(|| value.strip_prefix("a9.(")).and_then(|of| of.strip_suffix(')')));
                let made = match literal {
                    Some(of) => Some((Origin::Written(named(of)), Vec::new(), "local")),
                    None if value.is_empty() => None,
                    None => {
                        let mut parts = value.trim_end_matches("()").split("().");
                        let first = parts.next().unwrap();
                        // If the chain's head went through a name (a9.R0), that method was called on that name's value; otherwise a function was called (F0, s3.F0).
                        let (origin, mut over, mut by) = match first.split_once('.').and_then(|(head, member)| Some((held.get(head)?.clone(), member))) {
                            Some(((origin, mut over, by), member)) => {
                                read.calls.push((at + 1, origin.clone(), over.clone(), member.to_string(), by));
                                over.push(member.to_string());
                                (origin, over, "on a method's result")
                            }
                            None => (Origin::Made(first.to_string()), Vec::new(), "on a function's result"),
                        };
                        for member in parts {
                            read.calls.push((at + 1, origin.clone(), over.clone(), member.to_string(), by));
                            over.push(member.to_string());
                            by = "on a method's result";
                        }
                        Some((origin, over, if by.contains("function") { "by a name declared from a function" } else { "by a name declared from a method" }))
                    }
                };
                // A declaration with a written type is that type.
                let bound = match names.split_once(' ') {
                    Some((name, written)) if !name.ends_with(',') => Some((name, (Origin::Written(named(written)), Vec::new(), "local"))),
                    Some(("_,", name)) => Some((name, (Origin::Written(None), Vec::new(), "second name"))),
                    Some((name, _)) => made.map(|(origin, over, by)| (name.trim_end_matches(','), (if let Origin::Made(called) = origin { Origin::First(called) } else { origin }, over, by))),
                    None => made.filter(|_| !names.is_empty()).map(|made| (names, made)),
                };
                held.extend(bound);
            }
        }
    }
    // If the variable's name was given to an import, that name is the imported package. Up to the first field after that name is the name looked up in that package (G0.T0 in G0.T0.M0()).
    let Typed { calls, named, vars, .. } = &mut read;
    for (_, origin, over, ..) in calls.iter_mut() {
        if let Origin::Held(written) = origin {
            if named.contains(written.as_str()) && !vars.iter().any(|held| held.0 == *written) && !over.is_empty() {
                written.push_str(&over.remove(0));
            }
        }
    }
    read
}

/// A type: the file defining it and its name there. When no file, several files or one file twice define it, the file it is written in and the text written.
type Stand = (String, String);

/// What a name after a value refers to.
#[derive(Clone)]
struct Found {
    /// The file declaring it, its owner, and which of the owner's declarations of that name in the file it is.
    at: (String, String, usize),
    /// The type a field has or a method returns.
    gives: Option<String>,
    method: bool,
    /// A method declared outside the file defining the type.
    beside: bool,
    /// Which embedding it was reached through.
    through: Option<&'static str>,
}

enum Own {
    Is(Found),
    Lacks(Vec<Option<Stand>>),
    Twice,
    Unread,
}

/// Go's rule for the name after a value, worked out from what `typed_go` read.
struct Selectors<'a> {
    sources: &'a std::collections::HashMap<String, (String, bool, Typed)>,
    /// The file defining a name as a file writes it.
    reach: &'a dyn Fn(&str, &str) -> Option<String>,
}

impl Selectors<'_> {
    fn read(&self, file: &str) -> &Typed {
        &self.sources[file].2
    }

    fn defined(&self, file: &str, name: &str) -> usize {
        let read = self.read(file);
        read.types.iter().chain(read.funcs.iter().map(|made| &made.0)).chain(read.vars.iter().map(|held| &held.0)).filter(|own| *own == name).count()
    }

    fn stand(&self, file: &str, of: &str) -> Stand {
        let name = of.rsplit('.').next().unwrap();
        (self.reach)(file, of).filter(|found| self.defined(found, name) == 1).map_or((file.to_string(), of.to_string()), |found| (found, name.to_string()))
    }

    /// A value a call gives: its only one, or the first of several when as many names take them.
    fn given(&self, file: &str, of: &str, first: bool) -> Option<Stand> {
        (of.contains(LISTED) == first).then(|| self.stand(file, first_of(of)))
    }

    /// Every method of that name on a type. Methods are written in the file defining the type and in others that find that type by its name. A type without one definition has those the file writing it declares.
    fn methods(&self, at: &Stand, member: &str) -> Vec<Found> {
        let (file, name) = at;
        let beside = self.sources.iter().filter(|(other, source)| *other != file && source.1 && self.defined(file, name) == 1 && self.defined(other, name) == 0 && (self.reach)(other, name).as_ref() == Some(file));
        std::iter::once(file)
            .chain(beside.map(|(other, _)| other))
            .flat_map(|holder| {
                let declared = self.read(holder).methods.iter().filter(|method| method.0 == *name && method.1 == member);
                declared.enumerate().map(move |(nth, method)| Found { at: (holder.clone(), name.clone(), nth), gives: method.2.clone(), method: true, beside: holder != file, through: None })
            })
            .collect()
    }

    /// What the type itself says of the name. An interface has the methods of those it embeds, each looked through once (`seen`).
    fn own(&self, at: &Stand, member: &str, seen: &mut Vec<Stand>) -> Own {
        let (file, name) = at;
        let read = self.read(file);
        let fields = read.fields.iter().filter(|field| field.0 == *name && field.1 == member).enumerate();
        let mut named = self.methods(at, member);
        if named.is_empty() && self.defined(file, name) == 1 {
            named.extend(fields.map(|(nth, field)| Found { at: (file.clone(), name.clone(), nth), gives: field.2.clone(), method: false, beside: false, through: None }));
        }
        match named.len() {
            0 if self.defined(file, name) != 1 => return Own::Unread,
            0 => {}
            1 => return Own::Is(named.remove(0)),
            _ => return Own::Twice,
        }
        let embedded: Vec<Option<Stand>> = read.fields.iter().filter(|field| field.0 == *name && field.3).map(|field| Some(self.stand(file, field.2.as_ref()?))).collect();
        if !read.faces.contains(name) {
            return Own::Lacks(embedded);
        }
        let (mut found, mut unread): (Option<Found>, bool) = (None, false);
        for of in embedded {
            if of.as_ref().is_some_and(|of| seen.contains(of)) {
                continue;
            }
            seen.extend(of.clone());
            match of.map_or(Own::Unread, |of| self.own(&of, member, seen)) {
                Own::Is(other) if found.as_ref().is_some_and(|found| found.at != other.at) => return Own::Twice,
                Own::Is(other) => found = Some(Found { through: Some("an interface to an embedded interface"), ..other }),
                Own::Lacks(_) => {}
                Own::Twice => return Own::Twice,
                Own::Unread => unread = true,
            }
        }
        found.map_or(if unread { Own::Unread } else { Own::Lacks(Vec::new()) }, Own::Is)
    }

    /// The one method or field of that name at the shallowest depth, and why there is one or none. A type that is not read at that depth or above may have the name too.
    fn find(&self, from: &Stand, member: &str) -> (Option<Found>, Vec<&'static str>) {
        let (mut level, mut seen, mut several): (Vec<(Stand, bool)>, Vec<Stand>, bool) = (vec![(from.clone(), false)], Vec::new(), false);
        while !level.is_empty() {
            let (mut found, mut below, mut unread): (Vec<Found>, Vec<(Stand, bool)>, bool) = Default::default();
            for (at, twice) in &level {
                match self.own(at, member, &mut Vec::new()) {
                    Own::Is(_) if *twice => return (None, vec!["several embedded types, none or several at the shallowest depth"]),
                    Own::Is(one) => found.push(one),
                    Own::Twice => return (None, vec!["held back"]),
                    Own::Unread => return (None, vec!["a type that is not read"]),
                    Own::Lacks(embedded) => {
                        several |= embedded.len() > 1;
                        unread |= embedded.contains(&None);
                        for of in embedded.into_iter().flatten() {
                            match below.iter_mut().find(|known| known.0 == of) {
                                Some(known) => known.1 = true,
                                None => below.push((of, *twice)),
                            }
                        }
                    }
                }
            }
            match found.len() {
                0 if unread => return (None, vec!["a type that is not read"]),
                0 => {}
                1 => {
                    let mut one = found.remove(0);
                    let embeds = self.read(&from.0).fields.iter().any(|field| field.0 == from.1 && field.3);
                    let note = match seen.is_empty() {
                        true if embeds && !one.method => Some("climb stopped by a field of that name"),
                        true if embeds && one.beside => Some("climb stopped by a method in a sibling file"),
                        true => None,
                        false => several.then_some("several embedded types, the shallowest one taken"),
                    };
                    if !seen.is_empty() {
                        one.through = Some("a struct to an embedded type");
                    }
                    return (Some(one), note.into_iter().collect());
                }
                _ => return (None, vec!["several embedded types, none or several at the shallowest depth"]),
            }
            seen.extend(level.into_iter().map(|(at, _)| at));
            below.retain(|(of, _)| !seen.contains(of));
            level = below;
        }
        (None, Vec::new())
    }
}

/// Shifts lines and, three times in four, edits only bodies: adds three calls at the end of one existing function's body. Top-level names and members stay, so the lines other files read from this file stay the same.
/// The functions whose bodies are edited are those `content_go` wrote with `GO_NAMES` names, methods, and functions added by earlier edits. Lines with calls through a value's type are left alone, because `typed_go` reads their forms back.
/// One time in four, renames one function and adds a function. A function is added even to files with no function to edit. Every top-level Go function is exported, so the file's shape changes then.
/// A rename breaks or newly links this file's calls to that name and bare calls to it from other files of the same package.
fn tinker_go(dice: &mut Dice, text: &str) -> String {
    let head = if dice.roll(2) == 0 { "// moved\n" } else { "" };
    let (from, to) = (*dice.pick(&GO_NAMES), *dice.pick(&GO_NAMES));
    // The rename roll (1) was chosen so that, over the 150 steps of the set seeds, the step that picks a file other files depend on rolls a body-only edit. There is only one such step, and with a roll of 0 that step renames.
    let (renamed, extra) = (dice.roll(4) == 1, dice.roll(1000));
    let calls = format!("{}(); obj.{}(); defer {}();", dice.pick(&GO_NAMES), dice.pick(&GO_NAMES), dice.pick(&GO_NAMES));
    let plain = |line: &str| line.starts_with("func (t ") || line.starts_with("func extra") || GO_NAMES.iter().any(|name| line.starts_with(&format!("func {name}(")));
    let bodies: Vec<usize> = text.lines().enumerate().filter(|(_, line)| plain(line) && line.ends_with(" }")).map(|(at, _)| at).collect();
    if renamed || bodies.is_empty() {
        let text = if renamed { text.replacen(&format!("func {from}("), &format!("func {to}("), 1) } else { text.to_string() };
        return format!("{head}{text}func extra{extra}() {{ {calls} }}\n");
    }
    let chosen = bodies[extra % bodies.len()];
    let lines: Vec<String> = text.lines().enumerate().map(|(at, line)| if at == chosen { format!("{} {calls} }}", line.strip_suffix(" }").unwrap()) } else { line.to_string() }).collect();
    format!("{head}{}\n", lines.join("\n"))
}

/// Adds and removes one of a module file (go.mod), a workspace file (go.work) and a package file in the repository folder (main.go).
/// Which modules are where and which can import each other changes. The repository folder's module is example.com/x,
/// and a folder's module is example.com/y or a path under the repository folder's module (example.com/x/<folder>).
fn config_go(dice: &mut Dice, repo: &Path) -> PathBuf {
    let folder = ["", "", "a", "b", "c"][dice.roll(5)];
    let (path, text) = match dice.roll(6) {
        0 => {
            let swapped = ["", "\nreplace example.com/y => ./c\n"][dice.roll(2)];
            (repo.join("go.work"), format!("go 1.26\n\nuse (\n\t.\n\t./{}\n\t./{} // 둘째\n)\n{swapped}", dice.pick(&FOLDERS), dice.pick(&FOLDERS)))
        }
        1 => (repo.join("main.go"), content_go(dice)),
        _ => {
            let module = match (folder, dice.roll(2)) {
                ("", _) => "example.com/x".to_string(),
                (_, 0) => "example.com/y".to_string(),
                _ => format!("example.com/x/{folder}"),
            };
            let up = if folder.is_empty() { "./" } else { "../" };
            let swapped = match dice.roll(4) {
                0 => format!("\nreplace example.com/y => {up}{}\n", dice.pick(&FOLDERS)),
                1 => format!("\nreplace (\n\texample.com/y v1.0.0 => {up}{} // 판을 적은 꼴\n\texample.com/x => {up}\n)\n", dice.pick(&FOLDERS)),
                _ => String::new(),
            };
            (repo.join(folder).join("go.mod"), format!("module {module}\n\ngo 1.26\n{swapped}"))
        }
    };
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    match dice.roll(4) {
        0 => drop(fs::remove_file(&path)),
        _ => fs::write(&path, text).unwrap(),
    }
    path
}

/// Makes one Java file's content at random: classes, interfaces, enums, records, annotation types, static methods, instance methods, constructors,
/// bare calls, calls through a receiver, new (one name, a dotted name, type arguments), this(...) and super(...), calls inside lambdas and anonymous classes, and method references.
/// The package statement is p, q or absent. When it matches the folder the file sits in (`JAVA_STEMS`), the folder above (a, b, c) is the source root, so several roots share one package.
/// Imports take five forms (type, inner type, static member, static *, package *) plus type * and ones outside the repository, and the types they point at are names other files may declare at top level (the Alphas).
fn content_java(dice: &mut Dice) -> String {
    if dice.roll(20) == 0 {
        return "class Broken {\n    void run( {\n}\n".to_string();
    }
    let package = ["", "p", "p", "q"][dice.roll(4)];
    let mut lines: Vec<String> = if package.is_empty() { Vec::new() } else { vec![format!("package {package};\n")] };
    let name = |dice: &mut Dice| *dice.pick(&NAMES);
    let upper = |name: &str| format!("{}{}", name[..1].to_uppercase(), &name[1..]);
    // A class with a name no other file has, whose static method this file imports statically and calls bare from another class. It links through the import
    // until an edit moves the class out of the package (package line, nesting in Wrap) or renames it.
    let own = dice.roll(1000);
    let owned = !package.is_empty() && dice.roll(2) == 0;
    if owned {
        lines.push(format!("import static {package}.Own{own}.own{own};"));
    }
    for _ in 0..dice.roll(5) {
        let (package, class, member) = (*dice.pick(&["p", "q"]), upper(name(dice)), name(dice));
        lines.push(match dice.roll(7) {
            0 => format!("import {package}.{class};"),
            1 => format!("import {package}.{class}.Inner;"),
            2 => format!("import static {package}.{class}.{member};"),
            3 => format!("import static {package}.{class}.*;"),
            4 => format!("import {package}.*;"),
            5 => format!("import {package}.{class}.*;"),
            _ => "import java.util.List;".to_string(),
        });
    }
    let defined: Vec<&str> = NAMES.iter().copied().filter(|_| dice.roll(2) == 0).collect();
    for defining in defined {
        let class = upper(defining);
        let mut body = String::new();
        for _ in 0..dice.roll(4) {
            body += &match dice.roll(14) {
                0 => format!(" {}();", name(dice)),
                1 => format!(" obj.{}();", name(dice)),
                2 => format!(" new {class}();"),
                3 => format!(" new a.{class}<String>();"),
                4 => format!(" Runnable r = () -> {}();", name(dice)),
                5 => format!(" new Runnable() {{ public void run() {{ {}(); }} }};", name(dice)),
                6 => format!(" Runnable m = {class}::{};", name(dice)),
                7 => format!(" super.{}(1);", name(dice)),
                // Calls through another file's type; they link when the type is in the same package or imported.
                8 => format!(" {}.{}(v9);", upper(name(dice)), name(dice)),
                9 => format!(" new {}();", upper(name(dice))),
                // A bare call with one argument fits the generated methods (T0 v9), in this file or through a static import.
                10 => format!(" {}(v9);", name(dice)),
                // A local whose written type is another file's class; the call links through that type and its ancestors.
                11 => format!(" {} x = null; x.{}(v9);", upper(name(dice)), name(dice)),
                // A call on the value a bare call returns; it links through the type the method Java chooses returns.
                12 => format!(" {}(v9).{}(v9);", name(dice), name(dice)),
                _ => format!(" this.{}(1);", name(dice)),
            };
        }
        // Half the methods return a class named like a generated one, which a call on the returned value looks in.
        let method = |modifier: &str, dice: &mut Dice| {
            let returned = if dice.roll(2) == 0 { "void".to_string() } else { upper(name(dice)) };
            format!("    {modifier}{returned} {}(T0 v9) {{{body} }}", name(dice))
        };
        match dice.roll(3) {
            0 => lines.push(format!("interface {class} {{\n    void {}();\n{}\n}}", name(dice), method(["default ", "static "][dice.roll(2)], dice))),
            1 => lines.push(format!("record {class}(int n) {{\n    {class} {{ check(n); }}\n{}\n}}", method(["", "static "][dice.roll(2)], dice))),
            _ => {
                // Ancestors are type names from other files or this file. Calls to inherited methods are re-judged when the file declaring that type changes.
                let (parent, api) = (upper(name(dice)), upper(name(dice)));
                let ancestors = [String::new(), format!(" extends {parent}"), format!(" implements {api}"), format!(" extends {parent} implements {api}")][dice.roll(4)].clone();
                let text = format!("class {class}{ancestors} {{\n    {class}() {{ this(1); }}\n    {class}(int n) {{ super(); }}\n{}\n    class Inner {{}}\n}}", method(["", "static "][dice.roll(2)], dice));
                // One in four is put inside another class. An inner type is not an exported name.
                lines.push(if dice.roll(4) == 0 { format!("class Wrap {{ static {text}\n}}") } else { text });
            }
        }
    }
    if owned {
        lines.push(format!("class Own{own} {{\n    static void own{own}(T0 v9) {{}}\n}}\nclass User{own} {{\n    void use(T0 v9) {{ own{own}(v9); }}\n}}"));
    }
    // Lib0 and Lib1 (with methods lib0 and lib1) are type names of their own: one file of a package and source root often declares one alone, and other files' calls to it link across files.
    // A file mostly calls each, mostly through an import, else from its own package, half the time with a call on the value it returns.
    let mut calls = String::new();
    for lib in 0..2 {
        if dice.roll(4) > 0 {
            if dice.roll(4) > 0 {
                lines.insert((!package.is_empty()) as usize, format!("import {}.Lib{lib};", ["p", "p", "q"][dice.roll(3)]));
            }
            let then = if dice.roll(2) == 0 { format!(".{}(v9)", name(dice)) } else { String::new() };
            calls += &match dice.roll(4) {
                0 => format!(" Lib{lib}.lib{lib}(v9){then};"),
                // Through a local of that type: the link is judged and stored, so the declaring file is one other files lean on.
                _ => format!(" Lib{lib} x{lib} = null; x{lib}.lib{lib}(v9){then};"),
            };
        }
    }
    if !calls.is_empty() {
        lines.push(format!("class Call{own} {{\n    void call(T0 v9) {{{calls} }}\n}}"));
    }
    if dice.roll(8) > 0 {
        let lib = dice.roll(2);
        lines.push(format!("class Lib{lib} {{\n    {}{} lib{lib}(T0 v9) {{}}\n}}", ["", "static "][dice.roll(2)], ["void", "Alpha", "Beta"][dice.roll(3)]));
    }
    if dice.roll(3) == 0 {
        lines.push(format!("enum Kind {{\n    ONE(1),\n    TWO(2) {{ void {}() {{}} }};\n    Kind(int n) {{}}\n}}", name(dice)));
    }
    if dice.roll(4) == 0 {
        lines.push("@interface Tag {\n    String value() default \"\";\n}".to_string());
    }
    // Code read by type arguments comes from dice of its own, so what the checks at the end of the random tests count does not move with it.
    typed_java(&mut Dice(dice.0 ^ 0x5bd1_e995), !package.is_empty(), &mut lines);
    lines.join("\n") + "\n"
}

/// Adds what only `java_types.rs` reads: Many0 and Many1, whose methods return a list of a type, a type written with its package and their own type argument; the functional interfaces Fun0 and Fun1, which may
/// inherit their method or give the inherited one a body; and calls through both, on list elements, lambda parameters and what a method reference returns. A star import decides what List means.
/// What a lambda takes also comes from what the call around it is made for: Many's constructor through `super(...)` and `new Many<>(...)`, and Many's `same` through a generic call.
fn typed_java(dice: &mut Dice, packaged: bool, lines: &mut Vec<String>) {
    let class = |dice: &mut Dice| {
        let name = *dice.pick(&NAMES);
        format!("{}{}", name[..1].to_uppercase(), &name[1..])
    };
    lines.insert(packaged as usize, ["import java.util.*;", "import java.util.*;", "import java.util.List;", "import org.ext.*;"][dice.roll(4)].to_string());
    let (at, many, fun, of) = (dice.roll(100), dice.roll(2), dice.roll(2), class(dice));
    if dice.roll(2) == 0 {
        let (each, far, up) = (class(dice), class(dice), class(dice));
        let above = [String::new(), format!(" extends Many{}<{up}>", 1 - many)][dice.roll(2)].clone();
        lines.push(format!("class Many{many}<T>{above} {{\n    List<{each}> all() {{ return null; }}\n    {}.{far} far() {{ return null; }}\n    T own() {{ return null; }}\n    void take({of} v8) {{}}\n    void take(Object v8) {{}}\n    void same(List<{of}> v8) {{}}\n    Many{many}(List<T> of, Fun{fun} by) {{}}\n}}", dice.pick(&["p", "q"])));
    }
    if dice.roll(2) == 0 {
        lines.push(match dice.roll(3) {
            0 => format!("interface Fun{fun} {{\n    void on({of} v8);\n}}"),
            1 => format!("interface Fun{fun} extends Fun{} {{\n}}", 1 - fun),
            _ => format!("interface Fun{fun} extends Fun{} {{\n    default void on({of} v8) {{}}\n}}", 1 - fun),
        });
    }
    let mut body = String::new();
    for _ in 0..4 {
        let (many, name, other) = (dice.roll(2), *dice.pick(&NAMES), *dice.pick(&NAMES));
        body += &match dice.roll(10) {
            0 => format!(" m{many}.all().get(0).{name}(v8);"),
            1 => format!(" m{many}.far().{name}(v8);"),
            2 => format!(" m{many}.own().{name}(v8);"),
            3 => format!(" m{many}.take(m{}.far());", 1 - many),
            4 => format!(" Fun{many} f{} = v7 -> v7.{name}(v8);", body.len()),
            5 => format!(" m{many}.all().stream().map({}::{name}).findFirst().get().{other}(v8);", class(dice)),
            6 => format!(" m{many}.same(made(v7 -> v7.{name}(v8)));"),
            7 => format!(" List<{}> l{} = made(v7 -> v7.{name}(v8));", class(dice), body.len()),
            8 => format!(" new Many{many}<>(m{}.all(), v7 -> v7.{other}(v8)).own().{name}(v8);", 1 - many),
            _ => format!(" new {}.{}().{name}(v8);", dice.pick(&["p", "q"]), class(dice)),
        };
    }
    let (up, name) = (class(dice), *dice.pick(&NAMES));
    lines.push(format!(
        "class Typed{at} extends Many{many}<{up}> {{\n    Typed{at}(T0 v8) {{ super(null, v7 -> v7.{name}(v8)); }}\n    static <A> List<A> made(java.util.function.Consumer<A> by) {{ return null; }}\n    void typed(Many0<{}> m0, Many1<{}> m1, T0 v8) {{{body} }}\n}}",
        class(dice),
        class(dice)
    ));
}

/// Shifts lines; one time in four, renames one method and adds a class.
/// Otherwise edits, in place, lines other files' imports read or this file's imports. The set of files stays the same.
/// The package statement (p to q, q removed, p written when absent), a top-level type's name, moving a top-level class into another class, and an import line's static, `.*` or inner type.
fn tinker_java(dice: &mut Dice, text: &str) -> String {
    // One time in three, Many's constructor (`typed_java`) takes the other functional interface: a member other files reach through `super(...)`.
    let text = &match Dice(dice.0 ^ 0x2545_f491).roll(3) {
        0 if text.contains("Fun0 by)") => text.replace("Fun0 by)", "Fun1 by)"),
        0 => text.replace("Fun1 by)", "Fun0 by)"),
        _ => text.to_string(),
    };
    let head = if dice.roll(2) == 0 { "// moved\n" } else { "" };
    // A third of the time only a method body changes, with no other edit below, so the file's shape stays and only it is re-judged.
    let pick = dice.roll(12);
    if pick < 4 && text.contains(" v9) {") {
        return format!("{head}{}", text.replacen(" v9) {", &format!(" v9) {{ {}(v9);", dice.pick(&NAMES)), 1));
    }
    // Most of the rest changes only the members of a type, with no other edit below: a method added, a return type changed, an overload added or a method renamed.
    // Other files read those rows by the called name only, so the refresh re-judges only the files calling a changed name (`members_moved` in index.rs).
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let methods: Vec<usize> = (0..lines.len()).filter(|&at| lines[at].contains("(T0 v9) {")).collect();
    if !methods.is_empty() && pick < 11 {
        // Mostly the method of a Lib class, which other files call.
        let lib = methods.iter().copied().find(|&at| lines[at].contains(" lib"));
        let at = lib.filter(|_| dice.roll(4) > 0).unwrap_or_else(|| *dice.pick(&methods));
        let line = lines[at].clone();
        let (declared, rest) = line.split_once("(T0 v9)").unwrap();
        let (front, name) = declared.rsplit_once(' ').unwrap();
        let (modifiers, returned) = front.rsplit_once(' ').unwrap();
        let other = *dice.pick(&NAMES);
        // The kind comes from the roll above: two of the seven rolls left each add a method, change a return type and add an overload, one renames.
        match pick % 4 {
            // A method with a name other files may call that this file does not declare yet, if there is one.
            0 => {
                let added = NAMES.into_iter().chain(["lib0", "lib1"]).find(|name| !text.contains(&format!(" {name}(T0")) && !text.contains(&format!(" {name}()"))).unwrap_or("added");
                lines.insert(at + 1, format!("{modifiers} void {added}(T0 v9) {{}}"));
            }
            1 => lines[at] = format!("{modifiers} {} {name}(T0 v9){rest}", if returned == "void" { format!("{}{}", other[..1].to_uppercase(), &other[1..]) } else { "void".to_string() }),
            2 => lines.insert(at + 1, format!("{modifiers} void {name}(T0 v9, int n) {{}}")),
            _ => lines[at] = format!("{front} {other}(T0 v9){rest}"),
        }
        return format!("{head}{}\n", lines.join("\n"));
    }
    let (from, to) = (*dice.pick(&NAMES), *dice.pick(&NAMES));
    let text = if dice.roll(4) == 0 { text.replacen(&format!(" {from}(T0"), &format!(" {to}(T0"), 1) } else { text.to_string() };
    let upper = |name: &str| format!("{}{}", name[..1].to_uppercase(), &name[1..]);
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    let imports: Vec<usize> = (0..lines.len()).filter(|&at| lines[at].starts_with("import ")).collect();
    let import = (!imports.is_empty()).then(|| *dice.pick(&imports));
    match (dice.roll(8), import) {
        (0, _) => match lines.iter().position(|line| line.starts_with("package ")) {
            Some(at) if lines[at] == "package p;" => lines[at] = "package q;".to_string(),
            Some(at) => drop(lines.remove(at)),
            None => lines.insert(0, "package p;".to_string()),
        },
        (1, _) => {
            if let Some(line) = lines.iter_mut().find(|line| !line.starts_with(' ') && line.contains(&format!(" {} ", upper(from)))) {
                *line = line.replacen(&upper(from), &upper(to), 1);
            }
        }
        (2, _) => {
            if let Some(at) = lines.iter().position(|line| line.starts_with("class ")) {
                lines[at] = format!("class Wrap {{ static {}", lines[at]);
                lines.push("}".to_string());
            }
        }
        (3, Some(at)) => lines[at] = lines[at].strip_prefix("import static ").map_or_else(|| lines[at].replacen("import ", "import static ", 1), |rest| format!("import {rest}")),
        (4, Some(at)) => lines[at] = lines[at].strip_suffix(".*;").map_or_else(|| lines[at].replacen(';', ".*;", 1), |rest| format!("{rest};")),
        (5, Some(at)) => lines[at] = lines[at].strip_suffix(".Inner;").map_or_else(|| lines[at].replacen(';', ".Inner;", 1), |rest| format!("{rest};")),
        _ => {}
    }
    let text = lines.join("\n") + "\n";
    // Half the time only a method body changes (a call added), so the file's shape stays and only it is re-judged. Otherwise a new type is added.
    let called = format!(" v9) {{ {}(v9);", dice.pick(&NAMES));
    if dice.roll(2) == 0 && text.contains(" v9) {") {
        return format!("{head}{}", text.replacen(" v9) {", &called, 1));
    }
    format!("{head}{text}class Extra{} {{ void run() {{ {}(); obj.{}(); new Extra0(); }} }}\n", dice.roll(1000), dice.pick(&NAMES), dice.pick(&NAMES))
}

/// Adds and removes a build file (pom.xml). The engine does not read it.
fn config_java(dice: &mut Dice, repo: &Path) -> PathBuf {
    let path = repo.join(["", "a", "b", "c"][dice.roll(4)]).join("pom.xml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    match dice.roll(3) {
        0 => drop(fs::remove_file(&path)),
        n => fs::write(&path, format!("<project><artifactId>x{n}</artifactId></project>\n")).unwrap(),
    }
    path
}

/// What the random edit tests use differently per language.
struct Flavor {
    name: &'static str,
    ext: &'static str,
    content: fn(&mut Dice) -> String,
    tinker: fn(&mut Dice, &str) -> String,
    /// Changes the config at random and returns the changed path.
    config: fn(&mut Dice, &Path) -> PathBuf,
    /// Name of a file that is not indexed but that imports may point to.
    other: fn(&mut Dice) -> String,
    /// What is written before a return type.
    returns: &'static str,
    /// The definition of one exported top-level function.
    define: fn(&str) -> String,
    /// What must be written at the top of the file (Go's package statement).
    head: &'static str,
    /// Six file names. The extension is `ext`.
    stems: [&'static str; 6],
    /// (path, content) of config files present before random editing. Go needs a module file for imports to resolve to folders. Starting without one, no call through a package name links in most steps.
    planted: &'static [(&'static str, &'static str)],
    /// Whether this language checks cross-file links at every step by working them out again from package rules instead of trusting the engine's answer (`linked_by_package`). Go is the only language linked by those rules.
    /// Whether dead links, the four targeted edits and a step that judged again only the files other files depend on were met is checked in every language regardless of this value.
    by_package: bool,
    /// The text at one place where a type is written, and the texts targeted edits write there instead. Calls linked through that type go to another definition or break.
    retyped: (&'static str, [&'static str; 4]),
}

/// TypeScript and Python write the type of the first argument the same way.
const RETYPED: (&str, [&str; 4]) = ("a: C9", ["a: C", "a: K", "a: alpha", "a: beta"]);

/// A workspace with one package other files import by its name.
const PLANTED_TS: &[(&str, &str)] = &[("package.json", r#"{ "workspaces": ["*"] }"#), ("a/package.json", r#"{ "name": "@x/a", "main": "dist/m0.js" }"#)];

fn typescript(name: &'static str) -> Flavor {
    let define = |name: &str| format!("export function {name}() {{}}\n");
    Flavor { name, ext: "ts", content, tinker, config: config_ts, other: |dice| ["data.json", "data.vue"][dice.roll(2)].to_string(), returns: "): ", define, head: "", stems: STEMS, planted: PLANTED_TS, by_package: false, retyped: RETYPED }
}

fn python(name: &'static str) -> Flavor {
    let (other, define) = (|dice: &mut Dice| format!("m{}.pyi", dice.roll(6)), |name: &str| format!("def {name}(): pass\n"));
    Flavor { name, ext: "py", content: content_py, tinker: tinker_py, config: config_py, other, returns: "-> ", define, head: "", stems: PY_STEMS, planted: &[], by_package: false, retyped: RETYPED }
}

/// Go resolves imports to folders and links bare calls up to other files of the same package and folders imported with a dot import, and calls through a package name up to the folder imported under that name.
/// Calls through a value's type (methods) link by the types written on receivers, parameters and variables declared inside functions, and by the type of the first value a call returned.
/// Types written on struct fields, embedded types and types written on package top-level variables are followed too.
/// Those links are worked out again from source and compared at every step (`by_package`), and as in other languages, dead links, the four targeted edits and a step that judged again only the files other files depend on must be met.
fn go(name: &'static str) -> Flavor {
    let define = |name: &str| format!("func {name}() {{}}\n");
    // The place to rewrite is the form taken by pointer. Over the 150 steps of the set seeds, no file writing `(v9 T0)` existed when a targeted edit looked for this place.
    let retyped = ("(v9 *T0)", ["(v9 T1)", "(v9 *T1)", "(v9 T0)", "(v9 a.T0)"]);
    Flavor { name, ext: "go", content: content_go, tinker: tinker_go, config: config_go, other: |_| "side.d.ts".to_string(), returns: ") ", define, head: "package keep\n\n", stems: GO_STEMS, planted: &[("go.mod", "module example.com/x\n")], by_package: true, retyped }
}

/// Java reads definitions, call sites and imports, and resolves imports to the file declaring the type or to a package. Calls link within the file, through type names,
/// declared types, ancestors and static imports; like the other languages, a run must meet a dead link, the four aimed edits and a file other files lean on.
fn java(name: &'static str) -> Flavor {
    let define = |name: &str| format!("interface Keep_{name} {{\n    static void {name}() {{}}\n}}\n");
    // The type written before a method's name is its return type (`returns`). The parameter content_java writes for each method is the other place an aimed edit retypes.
    let retyped = ("(T0 v9)", ["(T1 v9)", "(a.T0 v9)", "(T0[] v9)", "(T0 v8)"]);
    Flavor { name, ext: "java", content: content_java, tinker: tinker_java, config: config_java, other: |_| "Side.class".to_string(), returns: " ", define, head: "", stems: JAVA_STEMS, planted: &[], by_package: false, retyped }
}

/// Java file names. Folders p and q are package folders, so files with that package statement have the folder above (a, b, c) as source root. m4 sits directly in the root folder and has a root only when it has no package statement.
const JAVA_STEMS: [&str; 6] = ["p/m0", "p/m1", "q/m2", "p/m3", "m4", "q/m5"];

/// Kinds of rows in a Java index, for the check that the random edits reach every kind once (`JAVA_ROWS`).
/// A call row's kind is (bare call, linked to a same-file definition); "call free" is a bare call no enclosing type answers, the only kind a static import can supply.
/// An import line's kind is (is static, ends in `.*`, resolved to a file, resolved to a package, has a definition) written as 0 and 1, and an exported name's kind is whether it is the package line.
/// "link static import" is a confirmed link from a bare call to a file that the calling file imports statically, itself included (STATIC_IMPORTED in query.rs).
fn java_rows(index: &Index) -> Vec<String> {
    let kinds = "SELECT 'symbol ' || kind || ' ' || COALESCE(binding, '-') FROM symbol UNION SELECT 'call ' || lexical || (target IS NOT NULL) FROM call
        UNION SELECT 'import ' || (spec LIKE 'static %') || (spec LIKE '%.*') || (target IS NOT NULL) || (other IS NOT NULL) || (def_name IS NOT NULL) FROM import
        UNION SELECT 'export ' || (name = '') FROM export UNION SELECT 'call free' FROM call WHERE free = 1";
    let mut rows: Vec<String> = index.db().prepare(kinds).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    // Only a free call (no enclosing type has the name) can link through a static import, so a linked free call in a file importing the target statically is one.
    let imported = "SELECT EXISTS (SELECT 1 FROM call c JOIN file f ON f.id = c.file JOIN import i ON i.file = c.file JOIN file t ON t.id = i.target
        WHERE f.path = ?1 AND c.line = ?2 AND c.name = ?3 AND c.free = 1 AND t.path = ?4 AND i.spec LIKE 'static %')";
    let statically = confirmed(index.db()).unwrap().into_iter().any(|(from, line, name, _, to, ..)| index.db().query_row(imported, rusqlite::params![from, line, name, to], |row| row.get(0)).unwrap());
    rows.extend(statically.then(|| "link static import".to_string()));
    // A confirmed link at a call on another call's value (`f(v9).g(v9)`).
    let valued = "SELECT EXISTS (SELECT 1 FROM call c JOIN file f ON f.id = c.file WHERE f.path = ?1 AND c.line = ?2 AND c.name = ?3 AND c.value IS NOT NULL)";
    let chained = confirmed(index.db()).unwrap().into_iter().any(|(from, line, name, ..)| index.db().query_row(valued, rusqlite::params![from, line, name], |row| row.get(0)).unwrap());
    rows.extend(chained.then(|| "link value".to_string()));
    rows
}

/// The distinct method and constructor rows of Java file `rel` that other files read (name; owner, return type, parameter types, argument count), then its other definition rows.
fn java_members(index: &Index, rel: &str) -> [Vec<(String, String)>; 2] {
    let rows = |kinds: &str| -> Vec<(String, String)> {
        let sql = format!(
            "SELECT DISTINCT s.name, s.kind || '|' || COALESCE(s.container, '') || '|' || COALESCE(s.returns, '') || '|' || COALESCE(s.params, '') || '|' || COALESCE(s.arity, '')
               FROM symbol s JOIN file f ON f.id = s.file WHERE f.path = ?1 AND s.kind {kinds} ORDER BY 1, 2"
        );
        index.db().prepare(&sql).unwrap().query_map([rel], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
    };
    [rows("IN ('method', 'constructor')"), rows("NOT IN ('method', 'constructor')")]
}

/// Kinds of rows the random Java edit test must put in the index at least once.
/// Imports resolved as a type (00101), inner type (00100), static member (10100), static * (11101), type * (01101) and package * (01010), and unresolved ones (00000, 01000, 10000, 11000).
/// Calls: through a target and bare, each both linked to a same-file definition (this.f(1), this(1)) and unlinked; free bare calls, one linked through a static import, one on a returned value.
const JAVA_ROWS: [&str; 31] = [
    "call 00", "call 01", "call 10", "call 11", "call free", "link static import", "link value", "export 0", "export 1", "import 00000", "import 00001", "import 00100", "import 00101", "import 01000",
    "import 01010", "import 01101", "import 10000", "import 10100", "import 11000", "import 11101", "symbol annotation module", "symbol class member", "symbol class module",
    "symbol class static", "symbol constructor static", "symbol enum module", "symbol interface module", "symbol method -", "symbol method member", "symbol method static", "symbol record module",
];

/// Makes one Rust file's content at random. It imports other modules via `crate::` and `super::`, re-exports with `pub use`,
/// defines structs, traits, impls, cross-file impls, and calls bare, scoped, and typed receiver methods.
fn content_rust(dice: &mut Dice) -> String {
    if dice.roll(20) == 0 {
        return "pub fn broken( {\n".to_string();
    }
    let mut lines = Vec::new();
    let mut callable = Vec::new();
    let mut spaces = vec!["obj".to_string()];
    let module = |dice: &mut Dice| match dice.roll(2) {
        0 => format!("super::m{}", dice.roll(6)),
        _ => format!("crate::{}::m{}", dice.pick(&FOLDERS), dice.roll(6)),
    };
    for n in 0..dice.roll(4) {
        let (name, from) = (*dice.pick(&NAMES), module(dice));
        match dice.roll(5) {
            0 => lines.push(format!("pub use {from}::{name};")),
            1 => lines.push(format!("pub use {from}::*;")),
            2 => lines.push(format!("pub use {from}::{name} as {};", dice.pick(&NAMES))),
            3 => {
                lines.push(format!("use {from} as ns{n};"));
                spaces.push(format!("ns{n}"));
            }
            _ => {
                lines.push(format!("use {from}::{name} as in{n};"));
                callable.push(format!("in{n}"));
            }
        }
    }
    let mut defined: Vec<&str> = NAMES.iter().copied().filter(|_| dice.roll(2) == 0).collect();
    defined.dedup();
    callable.extend(defined.iter().map(|name| name.to_string()));
    for name in &defined {
        if dice.roll(3) == 0 {
            let (method, other, kind) = (dice.pick(&NAMES), dice.pick(&NAMES), dice.pick(&callable).clone());
            lines.push(format!("pub struct {name} {{ pub p: {kind} }}"));
            lines.push(format!("impl {name} {{ pub fn {method}(&self) -> {kind} {{ self.p }} pub fn {other}(&self) {{ self.p.{method}(); }} }}"));
            continue;
        }
        let mut body = String::new();
        for _ in 0..dice.roll(3) {
            match (callable.is_empty(), dice.roll(3)) {
                (false, 0 | 1) => body += &format!(" {}();", dice.pick(&callable)),
                _ => {
                    let sp = dice.pick(&spaces);
                    if sp == "obj" {
                        body += &format!(" {sp}.{}();", dice.pick(&NAMES));
                    } else {
                        body += &format!(" {sp}::{}();", dice.pick(&NAMES));
                    }
                }
            }
        }
        lines.push(format!("{}fn {name}() {{{body} }}", if dice.roll(3) > 0 { "pub " } else { "" }));
    }
    lines.push(format!("use {}::{{C as C9, maker as mk9}};", module(dice)));
    let kinds = ["C", "C9", "C9", callable.first().map_or("alpha", String::as_str)];
    let name = |dice: &mut Dice| *dice.pick(&NAMES);
    if dice.roll(4) > 0 {
        let mut members = String::new();
        for member in NAMES {
            if dice.roll(3) > 0 {
                let recv = ["&self", "&self", ""][dice.roll(3)];
                members += &format!(" pub fn {member}({recv}) -> {} {{ todo!() }}", dice.pick(&kinds));
            }
        }
        lines.push(format!("pub struct C {{ pub p: {} }}", dice.pick(&kinds)));
        lines.push(format!("impl C {{{members} }}"));
        if dice.roll(2) == 0 {
            lines.push(format!("impl C9 {{ pub fn {} (&self) -> {} {{ todo!() }} }}", name(dice), dice.pick(&kinds)));
        }
    }
    if dice.roll(4) > 0 {
        let kind = dice.pick(&kinds);
        lines.push(format!("pub fn maker() -> {kind} {{ todo!() }}"));
    }
    lines.push(format!("pub trait Base {{ fn {} (&self) -> {} {{ todo!() }} }}", name(dice), dice.pick(&kinds)));
    lines.push(format!(
        "pub struct K {{ pub x: C9 }}\nimpl Base for K {{}}\nimpl K {{ pub fn go(&self, a: C9) {{ self.x.{}(); a.{}(); self.{}(); C9::{}(); }} }}",
        name(dice), name(dice), name(dice), name(dice)
    ));
    // A trait of one file implemented for a type of another. Written without a roll, so the seeds keep the files they had.
    lines.push("use crate::a::m1::Base as Base9;\nimpl Base9 for C9 { fn alpha(&self) -> C9 { todo!() } }\nimpl<T: Base9> Base9 for Vec<T> { fn beta(&self) -> C9 { todo!() } }".to_string());
    lines.push(format!(
        "pub fn chain() {{ mk9().{}(); let v = mk9(); v.{}(); maker().{}(); mk9().{}().{}(); }}",
        name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    lines.join("\n") + "\n"
}

/// Edits only bodies in Rust: shifts lines and adds calls inside `chain()` without changing exports, types, or signatures.
fn tinker_rust(dice: &mut Dice, text: &str) -> String {
    let head = if dice.roll(2) == 0 { "// moved\n" } else { "" };
    if let Some((before, after)) = text.rsplit_once("pub fn chain() {") {
        let added = format!(" mk9().{}(); maker().{}();", dice.pick(&NAMES), dice.pick(&NAMES));
        return format!("{head}{before}pub fn chain() {{{added}{after}");
    }
    format!("{head}{text}")
}

/// Adds or modifies a Cargo.toml in the repo root or a subfolder so config refreshes are exercised.
fn config_rust(dice: &mut Dice, repo: &Path) -> PathBuf {
    let path = repo.join(["", "a", "b", "c"][dice.roll(4)]).join("Cargo.toml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    if path == repo.join("Cargo.toml") {
        let name = ["demo", "demo_alt", "demo"][dice.roll(3)];
        fs::write(&path, format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\npath = \"lib.rs\"\n")).unwrap();
    } else {
        match dice.roll(2) {
            0 => drop(fs::remove_file(&path)),
            _ => fs::write(&path, "[package]\nname = \"sub\"\nversion = \"0.1.0\"\n").unwrap(),
        }
    }
    path
}

const RUST_PLANTED: &[(&str, &str)] = &[
    ("Cargo.toml", "[package]\nname = \"demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[lib]\npath = \"lib.rs\"\n"),
    ("lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
    ("a.rs", "pub mod m0;\npub mod m1;\npub mod m2;\npub mod m3;\npub mod m4;\npub mod m5;\n"),
    ("b.rs", "pub mod m0;\npub mod m1;\npub mod m2;\npub mod m3;\npub mod m4;\npub mod m5;\n"),
    ("c.rs", "pub mod m0;\npub mod m1;\npub mod m2;\npub mod m3;\npub mod m4;\npub mod m5;\n"),
];

fn rust(name: &'static str) -> Flavor {
    let define = |name: &str| format!("pub fn {name}() {{}}\n");
    Flavor { name, ext: "rs", content: content_rust, tinker: tinker_rust, config: config_rust, other: |_| "README.txt".to_string(), returns: "-> ", define, head: "", stems: STEMS, planted: RUST_PLANTED, by_package: false, retyped: RETYPED }
}

/// One per language the engine reads (`galpi::lang::LANGS`).
const FLAVORS: [fn(&'static str) -> Flavor; 5] = [typescript, python, go, java, rust];

#[test]
fn every_language_the_engine_reads_has_material_for_the_random_edit_test() {
    for (row, lang) in galpi::lang::LANGS.iter().enumerate() {
        let covered = FLAVORS.iter().any(|flavor| galpi::lang::of(&format!("m0.{}", flavor("").ext)).is_some_and(|found| std::ptr::eq(found, lang)));
        assert!(covered, "no Flavor uses language {} of src/lang.rs. Make a Flavor, add it to FLAVORS, and run the two random edit tests (random_edits, seeded_like_fresh) on that language too", row + 1);
    }
}

#[test]
fn a_graph_that_applied_random_edits_equals_the_reindexed_graph() {
    random_edits(typescript("random"));
}

#[test]
fn random_python_edits_leave_a_graph_equal_to_the_reindexed_graph() {
    random_edits(python("random-py"));
}

#[test]
fn random_go_edits_leave_a_graph_equal_to_the_reindexed_graph() {
    random_edits(go("random-go"));
}

#[test]
fn random_java_edits_leave_a_graph_equal_to_the_reindexed_graph() {
    random_edits(java("random-java"));
}

/// Rust links are matched again only for the names whose rows changed, and for all when the manifests changed, also between two processes. A link spoiled by hand shows which were.
#[test]
fn rust_links_are_matched_again_only_when_what_they_follow_from_changed() {
    let bench = Bench::new("rust-relink");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "pub mod a;\npub mod b;\n");
    bench.write("src/a.rs", "pub fn one() {}\n");
    bench.write("src/b.rs", "use crate::a::one;\npub fn run() { one(); }\n");
    let mut index = bench.open();
    let spoil = |index: &Index| assert_ne!(index.db().execute("UPDATE import SET def_name = 'spoiled' WHERE def_name = 'one'", []).unwrap(), 0);
    let spoiled = |index: &Index| index.db().query_row("SELECT EXISTS (SELECT 1 FROM import WHERE def_name = 'spoiled')", [], |row| row.get::<_, bool>(0)).unwrap();
    let again = |index: Index| {
        drop(index);
        let mut index = Index::open(&bench.repo, &bench.dir.join("kept.sqlite")).unwrap();
        index.sync(Scan::Everything).unwrap();
        index
    };
    spoil(&index);
    index = again(index);
    assert!(spoiled(&index), "a new process matched the links again though nothing changed");
    index.sync(Scan::Paths(&[bench.write("src/a.rs", "pub fn one() {}\npub fn two() {}\n")])).unwrap();
    assert!(spoiled(&index), "a function of another name matched the link again");
    index.sync(Scan::Paths(&[bench.write("src/a.rs", "pub fn two() {}\n")])).unwrap();
    assert!(!spoiled(&index), "the function is gone and the link to it was not matched again");
    index.sync(Scan::Paths(&[bench.write("src/a.rs", "pub fn one() {}\n")])).unwrap();
    spoil(&index);
    bench.write("Cargo.toml", "[package]\nname = \"q\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    index = again(index);
    assert!(!spoiled(&index), "the manifest changed between two processes and the links were not matched again");
}

/// A name leads elsewhere when the item behind it changes, however many `use`s renamed it on the way and whether it comes by a path or a star import, and when a star import goes through a name that another file gives to another module.
#[test]
fn rust_names_passed_on_under_other_names_follow_the_item() {
    let mut bench = Bench::new("rust-passed-on");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "pub mod a;\npub mod b;\npub mod far;\npub mod hub;\npub mod star;\npub mod other;\npub use b::two as three;\n");
    bench.write("src/other.rs", "pub fn one() {}\n");
    let one = "pub fn one() {}\n";
    let a = bench.write("src/a.rs", one);
    bench.write("src/b.rs", "use crate::a::one as own;\npub use self::own as two;\npub mod c;\n");
    bench.write("src/b/c.rs", "use super::*;\npub fn run() {\n    own();\n    two();\n}\n");
    bench.write("src/far.rs", "use crate::star::*;\npub fn run() {\n    crate::three();\n    one();\n}\n");
    bench.write("src/star.rs", "pub use crate::hub::from::*;\n");
    let hub = bench.write("src/hub.rs", "pub use crate::a as from;\n");
    let mut index = bench.open();
    let all = ["src/b/c.rs:3 confirmed", "src/b/c.rs:4 confirmed", "src/far.rs:3 confirmed", "src/far.rs:4 confirmed"];
    assert_eq!(callers_of(&index, "one", "src/a.rs"), all);
    bench.write("src/a.rs", "pub fn other() {}\n");
    bench.check(&mut index, &[a.clone()], "the item is gone");
    bench.write("src/a.rs", one);
    bench.check(&mut index, &[a], "the item is back");
    assert_eq!(callers_of(&index, "one", "src/a.rs"), all);
    bench.write("src/hub.rs", "pub use crate::other as from;\n");
    bench.check(&mut index, &[hub], "the star import goes to another module");
    assert_eq!(callers_of(&index, "one", "src/other.rs"), ["src/far.rs:4 confirmed"]);
}

#[test]
fn random_rust_edits_leave_a_graph_equal_to_the_reindexed_graph() {
    random_edits(rust("random-rust"));
}

/// One line of a Rust file. Most lines pass names on: by path, under another name, by star import, through a renamed module, from an inline module or an enum, from outside. The names are many, so that most files do not mention the one that changes.
fn rust_line(dice: &mut Dice) -> String {
    let name = |dice: &mut Dice| format!("{}{}", dice.pick(&NAMES), dice.roll(4));
    let module = |dice: &mut Dice| format!("crate::{}::m{}", dice.pick(&["a", "b"]), dice.roll(4));
    let public = *dice.pick(&["pub ", "pub ", ""]);
    match dice.roll(16) {
        0..=3 => format!("{public}fn {}() {{ {}(); {}::{}(); }}", name(dice), name(dice), module(dice), name(dice)),
        4..=6 => format!("{public}use {}::{} as {};", module(dice), name(dice), name(dice)),
        7 | 8 => format!("{public}use {}::*;", module(dice)),
        9 => format!("{public}use {} as {};", module(dice), name(dice)),
        10 => format!("{public}use {}::{}::*;", module(dice), name(dice)),
        11 => format!("{public}mod {} {{ use super::*; {public}fn {}() {{ {}(); }} }}", name(dice), name(dice), name(dice)),
        12 => format!("{public}enum {} {{ {}(u8), {}(u8) }}", name(dice), name(dice), name(dice)),
        13 => format!("{public}use outer::{} as {};", name(dice), name(dice)),
        14 => format!("#[macro_export] macro_rules! {} {{ () => {{}}; }}", name(dice)),
        _ => format!("impl {} {{ pub fn go(&self) {{ {}!(); }} }}", name(dice), name(dice)),
    }
}

/// Edits one line at a time. A file written anew nearly always changes a module or a star import too, and then every link is matched again: only small edits take the way by names (`relink_rust`).
#[test]
fn random_rust_line_edits_leave_a_graph_equal_to_the_reindexed_graph() {
    let (seed, steps) = seed_and_steps();
    let mut dice = Dice(seed);
    let mut bench = Bench::new("random-rust-lines");
    RUST_PLANTED.iter().for_each(|(path, text)| drop(bench.write(path, text)));
    let mut files: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for at in 0..8 {
        let lines: Vec<String> = (0..8).map(|_| rust_line(&mut dice)).collect();
        files.push((bench.write(&format!("{}/m{}.rs", ["a", "b"][at / 4], at % 4), &lines.join("\n")), lines));
    }
    let mut index = bench.open();
    for step in 0..steps {
        let (path, lines) = &mut files[dice.roll(8)];
        let (at, line) = (dice.roll(lines.len()), rust_line(&mut dice));
        match dice.roll(3) {
            0 if lines.len() > 4 => drop(lines.remove(at)),
            1 => lines[at] = line,
            _ => lines.insert(at, line),
        }
        fs::write(&path, lines.join("\n")).unwrap();
        index.sync(Scan::Paths(&[path.clone()])).unwrap();
        settle(&mut index);
        assert_same(&index.dump().unwrap(), &bench.rebuilt(), &format!("seed {seed} step {step}"));
    }
}

/// One line of a file of two crates that call each other's macros. The names are few, so most lines meet another of the same name.
fn rust_macro_line(dice: &mut Dice) -> String {
    let name = |dice: &mut Dice| format!("m{}", dice.roll(3));
    let from = |dice: &mut Dice| *dice.pick(&["", "", "crate::", "round::", "shape::", "super::", "other::"]);
    let module = *dice.pick(&["a", "b"]);
    match dice.roll(12) {
        0 | 1 => format!("{}macro_rules! {} {{ () => {{ $crate::f{}() }}; }}", dice.pick(&["#[macro_export] ", "#[macro_export] ", "", "#[cfg(windows)] "]), name(dice), dice.roll(2)),
        2 => format!("#[macro_export] macro_rules! {} {{ () => {{ {}{}!() }}; }}", name(dice), dice.pick(&["$crate::", ""]), name(dice)),
        3 => format!("{}macro_rules! {} {{ () => {{ pub fn made() -> $crate::T{} {{ $crate::f1() }} }}; }}", dice.pick(&["#[macro_export] ", ""]), name(dice), dice.roll(2)),
        4 => format!("{}{}!();", from(dice), name(dice)),
        5..=7 => format!("fn call{}() {{ let one = {}{}!(); one.go(); made().go(); }}", dice.roll(4), from(dice), name(dice)),
        8 => format!("use {}::{}{};", dice.pick(&["crate", "round", "shape"]), name(dice), dice.pick(&["", " as m0", " as _"])),
        9 => format!("{}use {} as {};", dice.pick(&["pub(crate) ", ""]), name(dice), name(dice)),
        10 => format!("{} mod {module};", dice.pick(&["#[macro_use]", "#[macro_use]", "", "#[cfg(windows)] #[macro_use]"])),
        _ => dice.pick(&["use round::*;", "#[macro_use] extern crate round;", "#[macro_use] extern crate shape;", "use shape::*;", "#[macro_use] mod inside { macro_rules! m1 { () => { crate::f0() }; } }"]).to_string(),
    }
}

/// What a file holds hangs on macros of other files: which one a call means, and what that one calls.
#[test]
fn random_rust_macro_edits_leave_a_graph_equal_to_the_reindexed_graph() {
    let (seed, steps) = seed_and_steps();
    let mut dice = Dice(seed);
    let mut bench = Bench::new("random-rust-macros");
    bench.write("Cargo.toml", "[workspace]\nmembers = [\"shape\", \"app\"]\n");
    bench.write("shape/Cargo.toml", "[package]\nname = \"shape\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let manifest = |name: &str| format!("[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\n{name} = {{ package = \"shape\", path = \"../shape\" }}\n");
    let app = bench.write("app/Cargo.toml", &manifest("round"));
    let first = "pub struct T0; impl T0 { pub fn go(&self) {} }\npub struct T1; impl T1 { pub fn go(&self) {} }\npub fn f0() -> T0 { T0 }\npub fn f1() -> T1 { T1 }";
    let mut files: Vec<(PathBuf, Vec<String>)> = Vec::new();
    for path in ["shape/src/lib.rs", "shape/src/a.rs", "shape/src/b.rs", "app/src/lib.rs", "app/src/a.rs", "app/src/a/b.rs"] {
        let mut lines: Vec<String> = (0..5).map(|_| rust_macro_line(&mut dice)).collect();
        if path.ends_with("lib.rs") {
            lines.splice(0..0, [first.to_string(), "#[macro_use] mod a;".to_string(), "mod b;".to_string()]);
        }
        files.push((bench.write(path, &lines.join("\n")), lines));
    }
    let mut index = bench.open();
    for step in 0..steps {
        let mut events = Vec::new();
        for _ in 0..=dice.roll(2) {
            let (path, lines) = &mut files[dice.roll(6)];
            let (at, line) = (dice.roll(lines.len()), rust_macro_line(&mut dice));
            match dice.roll(3) {
                0 if lines.len() > 4 => drop(lines.remove(at)),
                1 => lines[at] = line,
                _ => lines.insert(at, line),
            }
            // A file goes for a step now and then.
            if dice.roll(12) == 0 { fs::remove_file(&path).unwrap_or(()) } else { fs::write(&path, lines.join("\n")).unwrap() }
            events.push(path.clone());
        }
        if dice.roll(10) == 0 {
            fs::write(&app, manifest(dice.pick(&["round", "shape"]))).unwrap();
            events.push(app.clone());
        }
        bench.check(&mut index, &events, &format!("seed {seed} step {step}"));
    }
}

/// Checks what the Go index upholds. Returns the kinds of rows in that index.
/// - The only imports linked to definitions are the empty-path lines. There is one per name of a bare call to a name not bound in this file, and one per receiver and name pair of a call through an unbound name.
///     Calls through names bound at this file's top level have no such line. Files the build the index reads excludes have none at all.
/// - The answers of those lines are worked out again from export rows and namespace-import rows and compared, instead of trusting what the engine recorded.
///         - A name-only line is the file when exactly one file in the same folder with the same package line name exports the name. If none, it is looked up in a folder imported by dot import when exactly one such folder has the name.
///         - A `p.X` line is looked up in the folder when, among folders imported with the name p and folders imported without a name whose importable package name is p, there is exactly one in total.
///         - A folder's importable package name is the one name among the exporting files' package names that does not end in `_test`, when there is exactly one. It links when exactly one file in that package exports the name.
///         - Names looked up in another folder are visible only when they start with an uppercase letter.
/// - Confirmed cross-file links go to the definition the line points to: a name-only line for bare calls, a `p.X` line for calls through a receiver. Every line pointing to another file's definition has a confirmed link.
/// - Every Go file has exactly one package line (an export whose name is the empty string). Every Go file the test makes writes a package statement. The other exports are the names of definitions bound at the file's top level.
/// - A file the build the index reads excludes exports no names and writes no empty-path lines. Other files export every definition bound at top level and write such a line for every call to or through an unbound name.
///     Which files are excluded is worked out again from the paths and content on disk (`set_aside`).
/// - Imports point only at folders that directly hold indexed Go files. Reaching a file by another language's way (side.d.ts) or an empty folder fails.
/// - Calls through a value's type (types in `GO_TYPES`, `GO_STRUCTS` and `GO_FACES`, methods in `GO_METHODS` and `GO_GIVERS`) are worked out again from source by the language's rule (`typed_go`, `Selectors`), not from lines the engine wrote.
///     Only two things come from the earlier stage's rows: the folder an import points to, and the package name a folder can be imported under.
///         - A type name is looked up from the file it is written in, like a function's name. A name that file or the one found defines twice is no type. Its only methods are those written beside it in the same file.
///         - A call links to the one method at the shallowest depth of embedding. None when that depth has two of the name, when it is a field, and when a type at that depth or above is not read.
///         - A variable has the type it is declared with, else that of its value. A call gives its only result, and as many names as there are results take one each.
///         - A name not bound in the file is a variable of the same package, unless it looks like an imported package's name. A name written after a package's (`e3.G0`) is that package's variable.
///     A file may ask for more names than these calls need: those its other declarations and calls write. Their answers follow the same rule.
/// - Of the lines `loose_go` writes, only which were linked is recorded. What they link to is checked against the graph indexed from scratch.
fn linked_by_package(index: &Index, what: &str) -> Vec<String> {
    use std::collections::{BTreeSet, HashMap};
    let count = |sql: &str| -> i64 { index.db().query_row(sql, [], |row| row.get(0)).unwrap() };
    assert_eq!(count("SELECT COUNT(*) FROM import WHERE target IS NOT NULL OR (def_file IS NOT NULL AND (spec <> '' OR def_name <> name))"), 0, "{what}: an import that is not a name looked up in the package links to a file or definition");
    let unbound = "c.lexical = 1 AND c.target IS NULL";
    let asks = "i.file = c.file AND i.spec = '' AND i.name = c.name";
    // Files that call or go through unbound names yet have no lines asking for a lookup in the package. Only files excluded from the build can. Checked after working out which files are excluded.
    let unasked = format!(
        "SELECT DISTINCT f.path FROM call c JOIN file f ON f.id = c.file WHERE ({unbound} AND NOT EXISTS (SELECT 1 FROM import i WHERE {asks} AND i.local = c.name))
            OR (c.receiver IS NOT NULL AND NOT EXISTS (SELECT 1 FROM import i WHERE {asks} AND i.local = c.receiver || '.' || c.name))"
    );
    // Type name lines are worked out again from source below and compared. The name targeted edits write in place of a return type (`RETURNED`) is a type name too.
    // So are lines asking to look up struct and interface names and package top-level variable names.
    let type_names: Vec<&str> = GO_TYPES.into_iter().chain(RETURNED).chain(GO_STRUCTS).chain(GO_FACES).chain(GO_VARS).collect();
    // The owners of methods on types this file does not define are looked up in the package too. When a targeted edit deletes only a type declaration, `GO_NAMES` names get such lines too.
    let owner = "EXISTS (SELECT 1 FROM symbol s WHERE s.file = i.file AND s.binding = 'member' AND s.container = i.name AND i.local = i.name)";
    // So are the names in what a call is made on or a definition is written with, and the type an alias names, under the alias's name.
    let noted = "(EXISTS (SELECT 1 FROM call c WHERE c.file = i.file AND instr(c.expr, i.local)) OR EXISTS (SELECT 1 FROM symbol s WHERE s.file = i.file AND (instr(s.written, i.local) OR s.name = i.local AND instr(s.written, i.name))))";
    let uncalled = format!(
        "SELECT COUNT(*) FROM import i WHERE i.spec = '' AND i.name NOT IN ('{}') AND NOT {owner} AND NOT {noted}
            AND NOT EXISTS (SELECT 1 FROM use u WHERE u.file = i.file AND u.name = i.local AND u.def = 0)
            AND NOT EXISTS (SELECT 1 FROM call c WHERE {asks} AND (({unbound} AND i.local = c.name) OR i.local = c.receiver || '.' || c.name))",
        type_names.join("', '")
    );
    assert_eq!(count(&uncalled), 0, "{what}: looks up in the package a name never called or gone through unbound and not the owner of a method this file declares");
    let bound = "SELECT COUNT(*) FROM import i JOIN export e ON e.file = i.file AND e.name <> '' AND i.local = e.name || '.' || i.name WHERE i.spec = ''";
    assert_eq!(count(bound), 0, "{what}: looks up in the package a call through a name bound at this file's top level");
    let folder = |path: &str| path.rsplit_once('/').map_or("", |(folder, _)| folder).to_string();
    type Row = (String, String, Option<String>, Option<String>, Option<String>);
    let rows = |sql: &str| -> Vec<Row> {
        index.db().prepare(sql).unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))).unwrap().collect::<Result<_, _>>().unwrap()
    };
    // (folder, package name, name) → files exporting that name
    let mut defined: HashMap<(String, String, String), Vec<String>> = Default::default();
    // folder → package names of the files exporting names that do not end in `_test`
    let mut visible: HashMap<String, BTreeSet<String>> = Default::default();
    for (path, name, clause, ..) in rows("SELECT f.path, e.name, p.local, NULL, NULL FROM export e JOIN file f ON f.id = e.file JOIN export p ON p.file = e.file AND p.name = '' WHERE e.name <> ''") {
        let clause = clause.unwrap();
        if !clause.ends_with("_test") {
            visible.entry(folder(&path)).or_default().insert(clause.clone());
        }
        defined.entry((folder(&path), clause, name)).or_default().push(path);
    }
    // (folder, package name, name) → number of files defining that name at top level. Files excluded from the build count too.
    let mut written: HashMap<(String, String, String), usize> = Default::default();
    for (path, name, clause, ..) in rows("SELECT DISTINCT f.path, s.name, p.local, NULL, NULL FROM symbol s JOIN file f ON f.id = s.file JOIN export p ON p.file = s.file AND p.name = '' WHERE s.binding = 'module'") {
        *written.entry((folder(&path), clause.unwrap(), name)).or_default() += 1;
    }
    let none: &[String] = &[];
    let importable = |folder: &str| visible.get(folder).filter(|clauses| clauses.len() == 1).and_then(|clauses| clauses.first());
    // Files exporting that name in the folder's importable package, and those of them a file importing the folder sees. Names starting in lowercase are not visible outside.
    let inside = |folder: &str, name: &str| importable(folder).and_then(|clause| defined.get(&(folder.to_string(), clause.clone(), name.to_string()))).map_or(none, Vec::as_slice);
    let seen = |folder: &str, name: &str| if name.starts_with(char::is_uppercase) { inside(folder, name) } else { none };
    // file → (name called in this file, folder pointed to) of namespace-import rows
    let mut whole: HashMap<String, Vec<(String, Option<String>)>> = Default::default();
    for (path, local, other, ..) in rows("SELECT f.path, i.local, i.other, NULL, NULL FROM import i JOIN file f ON f.id = i.file WHERE i.spec <> ''") {
        whole.entry(path).or_default().push((local, other));
    }
    let files = |found: &[String]| ["no file", "one file", "several files"][found.len().min(2)];
    let shown = |folder: &str, name: &str| if seen(folder, name).is_empty() && !inside(folder, name).is_empty() { "a file that does not export it" } else { files(seen(folder, name)) };
    let mut kinds: HashSet<String> = HashSet::new();
    // Whether it is an import called by the name `through`: the given name is that, or the package name of a folder imported without a name is that.
    let carried = |through: &str, (local, other): &(String, Option<String>)| match local.as_str() {
        "" => other.as_ref().is_some_and(|folder| importable(folder).is_some_and(|clause| clause == through)),
        alias => alias == through,
    };
    // Lines asking to look up a type name in the package: (file, name called in this file, defining file)
    let mut typed_rows: BTreeSet<(String, String, Option<String>)> = BTreeSet::new();
    // (calling file, through a receiver, name, defining file), and those of names the file calls. A line written for a type has no call.
    let (mut pointed, mut reached): (HashSet<(String, bool, String, String)>, Vec<(String, bool, String, String)>) = Default::default();
    let called: HashSet<(String, String)> = rows("SELECT DISTINCT f.path, COALESCE(c.receiver || '.', '') || c.name, NULL, NULL, NULL FROM call c JOIN file f ON f.id = c.file WHERE (c.lexical = 1 AND c.target IS NULL) OR c.receiver IS NOT NULL").into_iter().map(|row| (row.0, row.1)).collect();
    let asked = "SELECT f.path, i.name, p.local, d.path, i.local FROM import i JOIN file f ON f.id = i.file LEFT JOIN export p ON p.file = i.file AND p.name = '' LEFT JOIN file d ON d.id = i.def_file WHERE i.spec = ''";
    for (path, name, clause, got, local) in rows(asked) {
        let (clause, local) = (clause.unwrap(), local.unwrap());
        if type_names.contains(&name.as_str()) {
            typed_rows.insert((path, local, got));
            continue;
        }
        // The line of `type L0 = L1` is not a name written in the file. Only `loose_go` writes one.
        if name.starts_with('L') && local.starts_with('L') && name != local {
            continue;
        }
        let imports = whole.get(&path).map_or(&[][..], Vec::as_slice);
        let through = local.strip_suffix(&name).and_then(|rest| rest.strip_suffix('.'));
        assert!(through.is_some() || local == name, "{what}: an empty-path line of {path} calls {name} as {local}");
        let own = (folder(&path), clause, name.clone());
        let (found, kind) = match through {
            None => match defined.get(&own) {
                Some(files_of) if written.get(&own).is_some_and(|count| *count > files_of.len()) => (&files_of[..], format!("asked, defined in {} and in files set aside", files(files_of))),
                Some(own) => (&own[..], format!("asked, defined in {}", files(own))),
                None => {
                    if written.contains_key(&own) {
                        kinds.insert("asked, defined only in files set aside".to_string());
                    }
                    let dotted: BTreeSet<&String> = imports.iter().filter(|(local, _)| local == ".").filter_map(|(_, other)| other.as_ref()).collect();
                    let answers: Vec<&[String]> = dotted.iter().map(|folder| seen(folder, &name)).filter(|found| !found.is_empty()).collect();
                    match answers[..] {
                        [] if dotted.iter().any(|folder| !inside(folder, &name).is_empty()) => (none, "asked, a dot import defines it in a file that does not export it".to_string()),
                        [] => (none, "asked, defined in no file".to_string()),
                        [only] => (only, format!("asked, a dot import defines it in {}", files(only))),
                        _ => (none, "asked, several dot imports define it".to_string()),
                    }
                }
            },
            Some(through) => {
                let aliased = imports.iter().any(|(local, _)| !local.is_empty() && local == through);
                let folders: BTreeSet<Option<&String>> = imports.iter().filter(|import| carried(through, import)).map(|(_, other)| other.as_ref()).collect();
                let by = if aliased { "an alias" } else { "a package name" };
                match folders.into_iter().collect::<Vec<_>>()[..] {
                    [] => (none, "through a name no import carries".to_string()),
                    [None] => (none, "through an alias of a package outside".to_string()),
                    [Some(only)] => (seen(only, &name), format!("through {by}, defined in {}", shown(only, &name))),
                    _ => (none, "through a name several imports carry".to_string()),
                }
            }
        };
        let want = if let [one] = found { Some(one.clone()) } else { None };
        assert_eq!(got, want, "{what}: the file defining {name}, called as {local} by {path}, is {found:?} ({kind})");
        kinds.insert(kind);
        let by_call = called.contains(&(path.clone(), local.clone()));
        let row = got.map(|to| (path, through.is_some(), name, to));
        reached.extend(row.clone().filter(|_| by_call));
        pointed.extend(row);
    }
    let mut across: HashSet<(String, bool, String, String)> = HashSet::new();
    // Calls linked to methods are checked separately below.
    let member = |name: &str| GO_METHODS.contains(&name) || GO_GIVERS.contains(&name);
    for (file, _, name, lexical, to, defined, _) in confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 != link.4 && !member(&link.2) && !GO_LOOSE.contains(&link.2.as_str())) {
        assert!(defined == name && pointed.contains(&(file.clone(), !lexical, name.clone(), to.clone())), "{what}: {name} in {file} links to {defined} in {to}, not the definition found in the package");
        kinds.insert(format!("call across files {}", if lexical { "by name" } else { "through a package" }));
        across.insert((file, !lexical, name, to));
    }
    // Which lines of `loose_go` have a call linked to a method in another file.
    for (file, line, ..) in confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 != link.4 && GO_LOOSE.contains(&link.2.as_str())) {
        let text = fs::read_to_string(index.root().join(file)).unwrap();
        kinds.extend(text.lines().nth(line - 1).and_then(|line| line.strip_prefix("func y")?.split('(').next()).map(|form| format!("further away {form}, linked")));
    }
    let texts = |sql: &str| -> HashSet<String> { index.db().prepare(sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap() };
    // Check the reverse too. For every line pointing to another file's definition, the call of that name is a confirmed link.
    let unconfirmed: Vec<_> = reached.iter().filter(|link| link.0 != link.3 && !across.contains(*link)).collect();
    assert!(unconfirmed.is_empty(), "{what}: definition found in the package but no confirmed link: {unconfirmed:?}");
    let packages = "SELECT COUNT(*) FROM file f WHERE f.path LIKE '%.go' AND (SELECT COUNT(*) FROM export e WHERE e.file = f.id AND e.name = '' AND e.local <> '') <> 1";
    assert_eq!(count(packages), 0, "{what}: a Go file does not have exactly one package line");
    let strange = "SELECT COUNT(*) FROM export e WHERE e.local IS NULL OR e.from_spec IS NOT NULL OR e.from_file IS NOT NULL OR e.from_other IS NOT NULL OR e.from_name IS NOT NULL
                      OR (e.name <> '' AND (e.local <> e.name OR NOT EXISTS (SELECT 1 FROM symbol s WHERE s.file = e.file AND s.name = e.name AND s.binding = 'module')))";
    assert_eq!(count(strange), 0, "{what}: exports something that is no top-level definition of the file");
    let named = texts("SELECT f.path FROM export e JOIN file f ON f.id = e.file WHERE e.name <> ''");
    let unnamed = texts("SELECT f.path FROM symbol s JOIN file f ON f.id = s.file WHERE s.binding = 'module' AND NOT EXISTS (SELECT 1 FROM export e WHERE e.file = s.file AND e.name = s.name)");
    let mut aside: HashSet<String> = HashSet::new();
    // file → (`package` statement name, stays in the build, what `typed_go` read)
    let mut sources: HashMap<String, (String, bool, Typed)> = Default::default();
    for path in texts("SELECT path FROM file WHERE path LIKE '%.go'") {
        let text = fs::read_to_string(index.root().join(&path)).unwrap();
        let clause = text.lines().find_map(|line| line.strip_prefix("package ")).unwrap().to_string();
        sources.insert(path.clone(), (clause, set_aside(&path, &text).is_none(), typed_go(&text)));
        match set_aside(&path, &text) {
            Some(why) => {
                assert!(!named.contains(&path), "{what}: {path}, excluded from the build, exports names");
                kinds.insert(format!("set aside by {why}"));
                aside.insert(path);
            }
            None => {
                assert!(!unnamed.contains(&path), "{what}: a top-level definition of {path}, which stays in the build, has no export");
                kinds.extend((text.contains("build ") || path.ends_with("_linux.go")).then(|| "kept under a build line or a name".to_string()));
            }
        }
    }
    let (asking, unasked) = (texts("SELECT f.path FROM import i JOIN file f ON f.id = i.file WHERE i.spec = ''"), texts(&unasked));
    assert!(asking.is_disjoint(&aside), "{what}: a file excluded from the build looks up names in the package: {:?}", asking.intersection(&aside).collect::<Vec<_>>());
    assert!(unasked.is_subset(&aside), "{what}: a file that stays in the build calls or goes through unbound names but has no lookup line: {:?}", unasked.difference(&aside).collect::<Vec<_>>());
    kinds.extend((!unasked.is_empty()).then(|| "set aside with an unbound call, no row".to_string()));
    // Whether it is a type, function or variable this file defines at top level. The three never share names.
    let defines = |read: &Typed, name: &str| read.types.iter().any(|of| of == name) || read.funcs.iter().any(|made| made.0 == name) || read.vars.iter().any(|held| held.0 == name);
    // (folder, package name, name) → files that define that type, function or variable and stay in the build
    let mut typed_in: HashMap<(String, String, String), Vec<&String>> = Default::default();
    for (path, (clause, _, read)) in sources.iter().filter(|(_, source)| source.1) {
        for name in read.types.iter().chain(read.funcs.iter().map(|made| &made.0)).chain(read.vars.iter().map(|held| &held.0)).collect::<BTreeSet<_>>() {
            typed_in.entry((folder(path), clause.clone(), name.clone())).or_default().push(path);
        }
    }
    let nowhere: &[&String] = &[];
    // The file reached by looking up a written name (T or p.T, F or p.F) from file path: that file if it defines the name, otherwise the answer of the line asking for a lookup in the package. Excluded files do not write that line.
    let reach = |path: &str, written: &str| -> Option<String> {
        let (clause, kept, read) = &sources[path];
        let (through, name) = written.split_once('.').map_or((None, written), |(through, name)| (Some(through), name));
        if through.is_none() && defines(read, name) {
            return Some(path.to_string());
        }
        let imports = whole.get(path).filter(|_| *kept).map_or(&[][..], Vec::as_slice);
        let within = |folder: &str, clause: &str| typed_in.get(&(folder.to_string(), clause.to_string(), name.to_string())).map_or(nowhere, Vec::as_slice);
        // Names in another folder are visible only when they start with an uppercase letter.
        let outside = |folder: &String| importable(folder).filter(|_| name.starts_with(char::is_uppercase)).map_or(nowhere, |clause| within(folder, clause));
        let found = match through {
            _ if !kept => nowhere,
            None => match within(&folder(path), clause) {
                [] => {
                    let dotted: BTreeSet<&String> = imports.iter().filter(|(local, _)| local == ".").filter_map(|(_, other)| other.as_ref()).collect();
                    match dotted.into_iter().map(outside).filter(|found| !found.is_empty()).collect::<Vec<_>>()[..] {
                        [only] => only,
                        _ => nowhere,
                    }
                }
                own => own,
            },
            Some(through) => match imports.iter().filter(|import| carried(through, import)).map(|(_, other)| other.as_ref()).collect::<BTreeSet<_>>().into_iter().collect::<Vec<_>>()[..] {
                [Some(only)] => outside(only),
                _ => nowhere,
            },
        };
        if let [one] = found { Some(one.to_string()) } else { None }
    };
    let rule = Selectors { sources: &sources, reach: &reach };
    // The type of the value a call starts from, and for an unbound name where that name's variable was found. The type a function returns, and the one a variable is declared with, is looked up in the file declaring it.
    // An unbound name follows the declaration if this file declares the variable. Otherwise it is looked up in the same package when it does not look like an imported package's name.
    // A name written after an imported package's name (e3.G0) is looked up in that package. If it is a type there, a call through it names that type's method.
    let start = |path: &str, origin: &Origin| -> (Option<Stand>, &'static str) {
        let made = |file: &str, called: &str, first: bool| -> Option<Stand> {
            let (at, name) = (reach(file, called)?, called.rsplit('.').next().unwrap());
            let [made] = sources[&at].2.funcs.iter().filter(|made| made.0 == name).collect::<Vec<_>>()[..] else { return None };
            rule.given(&at, made.1.as_ref()?, first)
        };
        let from = |file: &str, origin: &Origin| -> Option<Stand> {
            match origin {
                Origin::Written(of) => of.as_ref().map(|of| rule.stand(file, of)),
                Origin::Made(called) => made(file, called, false),
                Origin::First(called) => made(file, called, true),
                Origin::Held(_) => None,
            }
        };
        let Origin::Held(written) = origin else { return (from(path, origin), "") };
        let (clause, _, read) = &sources[path];
        let declared = |file: &str| sources[file].2.vars.iter().find(|held| held.0 == written.rsplit('.').next().unwrap()).map(|held| &held.1);
        let through = written.rsplit_once('.').map(|(through, _)| through);
        if let (None, Some(own)) = (through, declared(path)) {
            return (from(path, own), if matches!(own, Origin::Made(_)) { "declared from a call in its own file" } else { "in its own file" });
        }
        match (through, reach(path, written)) {
            (None, _) if read.named.contains(written.as_str()) => (None, "whose name an import binds"),
            (None, Some(file)) => (declared(&file).and_then(|origin| from(&file, origin)), if folder(&file) == folder(path) { "in a sibling file" } else { "in a package imported with a dot" }),
            (None, None) if typed_in.get(&(folder(path), clause.clone(), written.clone())).is_some_and(|files| files.len() > 1) => (None, "in several files"),
            (None, None) => (None, "in no file"),
            (Some(through), _) if !read.named.contains(through) => (None, "behind a name no import carries"),
            (Some(_), None) => (None, "in no package"),
            (Some(_), Some(file)) => match declared(&file) {
                Some(origin) => (from(&file, origin), if matches!(origin, Origin::Made(_)) { "in another package, declared from a call" } else { "in another package" }),
                None => (Some(rule.stand(path, written)), "named like a type of another package"),
            },
        }
    };
    let (mut rows, mut links): (BTreeSet<(String, String, Option<String>)>, BTreeSet<(String, usize, String, String)>) = Default::default();
    for (path, (clause, kept, read)) in &sources {
        // Type names looked up in the package: types written on receivers, method owners, types functions and methods return, and types written on fields and embedded types. Types this file defines are not written.
        // Unbound receiver names are looked up too. If one looks like an imported package's name it is not looked up, and a name written after it (e3.G0) is looked up in that package.
        let asks = |written: &String| type_names.contains(&written.rsplit('.').next().unwrap()) && written.rsplit_once('.').map_or(!read.named.contains(written.as_str()), |(through, _)| read.named.contains(through));
        let via = read.calls.iter().filter_map(|call| match &call.1 {
            Origin::Written(of) => of.as_ref(),
            Origin::Held(written) => Some(written).filter(|written| asks(written)),
            Origin::Made(_) | Origin::First(_) => None,
        });
        let returned = read.funcs.iter().filter_map(|made| made.1.as_ref()).chain(read.methods.iter().filter_map(|method| method.2.as_ref()));
        let written = via.chain(read.methods.iter().map(|method| &method.0)).chain(returned).chain(read.fields.iter().filter_map(|field| field.2.as_ref()));
        rows.extend(written.map(|of| first_of(of.trim_start_matches("[]"))).filter(|of| *kept && !defines(read, of)).map(|of| (path.clone(), of.to_string(), reach(path, of))));
        for (line, origin, over, member, by) in &read.calls {
            let (mut at, held) = start(path, origin);
            let mut far = false;
            for hop in over {
                let Some(from) = &at else { break };
                let found = rule.find(from, hop.trim_start_matches('.')).0;
                at = match found.filter(|found| found.method != hop.starts_with('.')) {
                    // A field whose type cannot have methods is a type too, one without any.
                    Some(Found { method: false, at: (file, ..), gives, .. }) => {
                        kinds.extend(gives.as_ref().is_none_or(|of| of.starts_with("[]")).then(|| "stopped at a field whose type has no methods".to_string()));
                        gives.map(|of| rule.stand(&file, &of))
                    }
                    Some(Found { at: (file, ..), gives, beside, .. }) => {
                        far |= beside;
                        gives.and_then(|of| rule.given(&file, &of, false))
                    }
                    None => None,
                };
            }
            let (found, notes) = at.as_ref().map_or_else(Default::default, |at| rule.find(at, member));
            let (one, held_back) = (found.filter(|found| found.method), notes.contains(&"held back"));
            let to = one.as_ref().map(|found| &found.at.0);
            links.extend(to.map(|to| (path.clone(), *line, member.clone(), to.clone())));
            kinds.extend(one.as_ref().and_then(|found| found.through).map(|from| format!("climbed from {from}, linked")));
            kinds.extend(at.as_ref().filter(|at| to.is_some() && rule.defined(&at.0, &at.1) != 1).map(|_| "a type without one definition, linked".to_string()));
            kinds.extend(notes.iter().filter(|_| !held_back).map(|note| note.to_string()));
            let outcome = if to.is_some() { "linked" } else if held_back { "held back" } else { "not linked" };
            let kind = match (origin, over.is_empty()) {
                (Origin::Held(_), _) => format!("package variable {held}, {outcome}"),
                _ if WIDE.contains(by) => format!("call {by}, {outcome}"),
                (Origin::Written(None), true) if *by == "second name" => "value call by the second name of a declaration, an error".to_string(),
                (Origin::Written(None), true) => "typed call, no type read".to_string(),
                (Origin::Written(Some(of)), true) => {
                    let at = at.as_ref().unwrap();
                    let lost = sources.iter().any(|(other, source)| !source.1 && folder(other) == folder(&at.0) && source.2.methods.iter().any(|method| method.0 == at.1 && method.1 == *member));
                    match to {
                        Some(to) if to == path => format!("typed call by a {by}, method in the same file"),
                        Some(_) if of.contains('.') => format!("typed call by a {by}, method in another package"),
                        Some(_) => format!("typed call by a {by}, method in a sibling file"),
                        None if held_back => "typed call held back, several methods".to_string(),
                        None if !of.contains('.') && typed_in.get(&(folder(path), clause.clone(), of.clone())).is_some_and(|files| files.len() > 1) => "typed call, type in several files".to_string(),
                        None if lost => "typed call, method only in a file set aside".to_string(),
                        None => "typed call, no method".to_string(),
                    }
                }
                _ => {
                    if to.is_some() && matches!(origin, Origin::Made(called) | Origin::First(called) if called.contains('.')) {
                        kinds.insert("value call linked, the function in another package".to_string());
                    }
                    kinds.extend((far && to.is_some()).then(|| "value call linked after a method written beside its type".to_string()));
                    format!("value call {by}, {}", if at.is_none() { "no value" } else if outcome == "not linked" { "no method" } else { outcome })
                }
            };
            kinds.insert(kind);
        }
    }
    // A file may look up more names than calls go through: those an expression or a declaration it wrote down needs. Their answers follow the same rule.
    let unwritten: Vec<_> = rows.difference(&typed_rows).collect();
    assert!(unwritten.is_empty(), "{what}: lines asking for type name lookups are missing or answer otherwise: {unwritten:?}");
    for (path, local, got) in &typed_rows {
        assert_eq!(*got, reach(path, local), "{what}: the file defining {local}, looked up by {path}");
    }
    let through_types: BTreeSet<_> = confirmed(index.db()).unwrap().into_iter().filter(|link| member(&link.2)).map(|(file, line, name, _, to, ..)| (file, line, name, to)).collect();
    // If they differ, show the line the call is written on too.
    let differing: Vec<String> = through_types.symmetric_difference(&links).map(|(file, line, ..)| format!("{file}:{line} {}", fs::read_to_string(index.root().join(file)).unwrap().lines().nth(line - 1).unwrap_or_default())).collect();
    assert_eq!(through_types, links, "{what}: calls linked through a value's type differ from those worked out from source: {differing:?}");
    let packages: HashSet<String> = texts("SELECT path FROM file WHERE path LIKE '%.go'").iter().map(|path| folder(path)).collect();
    let pointed = texts("SELECT other FROM import WHERE other IS NOT NULL");
    let stray: Vec<&String> = pointed.difference(&packages).collect();
    assert!(stray.is_empty(), "{what}: an import points somewhere other than a folder directly holding Go files: {stray:?}");
    let read = "SELECT 'symbol ' || kind FROM symbol UNION SELECT 'bound ' || binding FROM symbol WHERE binding IS NOT NULL
                UNION SELECT 'call ' || lexical FROM call UNION SELECT 'call to ' || t.binding FROM call c JOIN symbol t ON t.id = c.target
                UNION SELECT 'export ' || CASE name WHEN '' THEN 'package' ELSE 'name' END FROM export
                UNION SELECT 'import ' || CASE WHEN local IN ('', '.', '_') THEN local ELSE 'alias' END FROM import WHERE spec <> ''
                UNION SELECT 'import to ' || CASE other WHEN '' THEN 'root' ELSE 'folder' END FROM import WHERE other IS NOT NULL";
    kinds.into_iter().chain(texts(read)).collect()
}

/// Kinds of rows the random Go edit test must put in the index at least once. They include imports resolved to a folder and imports resolved to the repository folder.
/// Three kinds of binding place, calls linked to top-level and in-function definitions, and exports with a package line and with names are included too.
/// Names looked up in the package include ones with no defining file, one and several, and cross-file confirmed links are included.
/// Names looked up through a package name include ones found by the `package` statement name and ones found by a name given to an import (with no defining file, one and several).
/// A name that is no import's name, a name of two imports, a name given to a package outside the repository, names found through a dot import, and cross-file confirmed links of calls through a receiver are included too.
/// Of names the imported folder defines but that start in lowercase and are not visible outside, those found through a dot import are included.
/// Such names found through a package name are not included. Since files excluded from the build stopped writing lines, the 150 steps of the set seeds do not meet them (400 steps do).
/// Files the build the index reads excludes include all three causes (name, build line, importing C), and files that stay despite writing a build line or an operating system name are included.
/// A name an excluded file and one remaining file both define, linked to the remaining file, and a name only excluded files define, not linked, are included too.
/// An excluded file that calls or goes through an unbound name yet writes no lookup line is included too.
/// Calls through a value's type include calls through receivers and parameters linked to a method of the same file and to a method of another file of the same package, and calls linked through a type of another package written on a parameter.
/// Unlinked ones are included too: a method two files declare so it is not confirmed, a type two files define, a method only in an excluded file, a missing method, and forms whose type the engine does not read.
/// Calls through a variable declared with a type inside a function include ones linked to a method of the same file and of another file of the same package.
/// Calls through a value a call returned include four forms: through a name that received the value a function or method returned, and directly through that value. Each form includes linked, missing-method and unknown-value-type cases.
/// Links through a value another package's function returned, links through a value a method outside the type's defining file returned, and the second name of a declaration, which is an error, are included too.
/// Calls on values of struct or interface types include linked calls made directly, through a field, through a name declared holding a field, and through a value a method returned.
/// Also included: links to methods of embedded types (of structs, of interfaces), cases where a method in another file of the same package or a same-named field is less deep than the embedded type's,
/// links to the one shallowest method of a struct with two or more embedded types and cases with no such one, and fields whose type has no methods.
/// Every form `loose_go` writes has a call linked to another file ("further away").
/// Calls through package top-level variables include ones linked with the variable in the same file, in another file of the same package, or in another package, and ones linked to a variable declared by a call in the same file.
/// Ones two files declare, ones no file declares, ones whose name an import binds, and ones written after a name that was not imported are included as unlinked.
/// An engine that resolves no imports, binds no names or links nothing across files is caught here.
const GO_ROWS: [&str; 106] = [
    "asked, a dot import defines it in a file that does not export it", "asked, a dot import defines it in one file", "asked, a dot import defines it in several files",
    "asked, defined in no file", "asked, defined in one file", "asked, defined in several files",
    "asked, defined in one file and in files set aside", "asked, defined only in files set aside",
    "kept under a build line or a name", "set aside by a build line", "set aside by an import of C", "set aside by its name", "set aside with an unbound call, no row",
    "bound local", "bound member", "bound module", "call 0", "call 1", "call across files by name", "call across files through a package", "call to local", "call to module", "export name", "export package",
    "import ", "import .", "import _", "import alias", "import to folder", "import to root",
    "symbol function", "symbol interface", "symbol method", "symbol type", "symbol variable",
    "through a name no import carries", "through a name several imports carry",
    "through a package name, defined in one file", "through an alias of a package outside",
    "through an alias, defined in no file", "through an alias, defined in one file", "through an alias, defined in several files",
    "typed call by a parameter, method in a sibling file", "typed call by a parameter, method in another package", "typed call by a parameter, method in the same file",
    "typed call by a receiver, method in a sibling file", "typed call by a receiver, method in the same file",
    "typed call held back, several methods", "typed call, method only in a file set aside", "typed call, no method", "typed call, no type read", "typed call, type in several files",
    "typed call by a local, method in a sibling file", "typed call by a local, method in the same file", "a type without one definition, linked", "a type that is not read",
    "value call by a name declared from a function, linked", "value call by a name declared from a function, no method", "value call by a name declared from a function, no value",
    "value call by a name declared from a method, linked", "value call by a name declared from a method, no method", "value call by a name declared from a method, no value",
    "value call on a function's result, linked", "value call on a function's result, no method", "value call on a function's result, no value",
    "value call on a method's result, linked", "value call on a method's result, no method", "value call on a method's result, no value",
    "value call by the second name of a declaration, an error", "value call linked, the function in another package", "value call linked after a method written beside its type",
    "call on a struct or interface, linked", "call on a struct or interface, not linked", "call on a struct or interface, held back",
    "call through a field, linked", "call through a field, not linked", "call by a name declared from a field, linked", "call after a method of a struct or interface, linked",
    "climbed from a struct to an embedded type, linked", "climbed from an interface to an embedded interface, linked",
    "climb stopped by a method in a sibling file", "climb stopped by a field of that name", "several embedded types, the shallowest one taken", "several embedded types, none or several at the shallowest depth", "stopped at a field whose type has no methods",
    "package variable in its own file, linked", "package variable in a sibling file, linked", "package variable in another package, linked",
    "package variable declared from a call in its own file, linked", "package variable in several files, not linked", "package variable in no file, not linked",
    "package variable whose name an import binds, not linked", "package variable behind a name no import carries, not linked",
    "further away 0, linked", "further away 1, linked", "further away 2, linked", "further away 3, linked", "further away 4, linked", "further away 5, linked", "further away 6, linked",
    "further away 7, linked", "further away 8, linked", "further away 9, linked", "further away 10, linked", "further away 11, linked", "further away 12, linked",
];

/// Seed and step count. Environment variables can change them. A failure reports the seed and step.
fn seed_and_steps() -> (u64, usize) {
    let seed: u64 = std::env::var("SYNC_SEED").ok().and_then(|text| text.parse().ok()).unwrap_or(20261211);
    let steps: usize = std::env::var("SYNC_STEPS").ok().and_then(|text| text.parse().ok()).unwrap_or(150);
    (seed, steps)
}

/// The eight files before random editing, and the config files that language has from the start.
fn plant(dice: &mut Dice, flavor: &Flavor, repo: &Path) {
    for (path, text) in flavor.planted {
        write(repo, path, text);
    }
    for folder in ["a", "b"] {
        for stem in &flavor.stems[..4] {
            let rel = format!("{folder}/{stem}.{}", flavor.ext);
            write(repo, &rel, &placed(Path::new(&rel), (flavor.content)(dice)));
        }
    }
}

/// Generated Java content that declares a Lib class gets the package line its folder implies (p or q, none in a source root), so its types are found by
/// other files' imports. Lib is the type other files call across files (`content_java`); other generated files keep a random package line, often one that
/// does not match the folder, whose types no import finds. Other languages' content is returned as it is.
fn placed(path: &Path, text: String) -> String {
    if path.extension().is_none_or(|ext| ext != "java") || !text.contains("class Lib") {
        return text;
    }
    let folder = path.parent().and_then(Path::file_name).and_then(|name| name.to_str()).filter(|name| ["p", "q"].contains(name));
    let kept: Vec<&str> = text.lines().filter(|line| !line.starts_with("package ")).collect();
    folder.map_or(String::new(), |name| format!("package {name};\n")) + &kept.join("\n") + "\n"
}

/// Picks one edit at random, applies it on disk, and returns what was done and the paths to notify. None if it picked an edit that cannot be made.
fn random_edit(dice: &mut Dice, flavor: &Flavor, repo: &Path) -> Option<(&'static str, Vec<PathBuf>)> {
    let (ext, content, tinker) = (flavor.ext, flavor.content, flavor.tinker);
    // Files in folders below are picked too. Java goes in a package folder (a/p).
    let mut existing = Vec::new();
    let mut open: Vec<PathBuf> = FOLDERS.iter().map(|folder| repo.join(folder)).collect();
    while let Some(folder) = open.pop() {
        let Ok(entries) = fs::read_dir(folder) else { continue };
        for path in entries.flatten().map(|entry| entry.path()) {
            match path.is_dir() {
                true => open.push(path),
                false if path.extension().is_some_and(|found| found == ext) => existing.push(path),
                false => {}
            }
        }
    }
    existing.sort();
    let target = repo.join(format!("{}/{}.{ext}", dice.pick(&FOLDERS), flavor.stems[dice.roll(6)]));
    Some(match dice.roll(15) {
        0..=3 if !existing.is_empty() => {
            let path = dice.pick(&existing).clone();
            fs::write(&path, placed(&path, content(dice))).unwrap();
            ("content edited", vec![path])
        }
        4 if !existing.is_empty() => {
            let path = dice.pick(&existing).clone();
            fs::remove_file(&path).unwrap();
            ("file deleted", vec![path])
        }
        5 if !existing.is_empty() => {
            let path = dice.pick(&existing).clone();
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::rename(&path, &target).unwrap();
            ("file renamed", vec![path, target])
        }
        6 => ("config file changed", vec![(flavor.config)(dice, repo)]),
        7 => {
            let data = repo.join(format!("{}/{}", dice.pick(&FOLDERS), (flavor.other)(dice)));
            // A component file is read, and has calls in its script and its markup.
            let text = if data.extension().is_some_and(|ext| ext == "vue") { format!("<template><p @click=\"in0()\">{{{{ alpha() }}}}</p></template>\n<script setup lang=\"ts\">\n{}</script>\n", content(dice)) } else { "{}".to_string() };
            if fs::remove_file(&data).is_err() && data.parent().unwrap().is_dir() {
                fs::write(&data, text).unwrap();
            }
            ("other file created or deleted", vec![data])
        }
        8 => {
            let (from, to) = (repo.join(dice.pick(&FOLDERS)), repo.join(dice.pick(&FOLDERS)));
            if !from.is_dir() || to.exists() {
                return None;
            }
            fs::rename(&from, &to).unwrap();
            ("folder renamed", vec![from, to])
        }
        9 => {
            let ignore = repo.join(".gitignore");
            match dice.roll(2) {
                0 => drop(fs::remove_file(&ignore)),
                _ => fs::write(&ignore, format!("{}/\n", dice.pick(&FOLDERS))).unwrap(),
            }
            ("ignore list changed", vec![ignore])
        }
        10 | 11 if !existing.is_empty() => {
            let path = dice.pick(&existing).clone();
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, tinker(dice, &text)).unwrap();
            ("body-only edit", vec![path])
        }
        12 if !existing.is_empty() => {
            // A name a body-only file imports can link elsewhere in the same refresh because of another file edited with it.
            let (one, other) = (dice.pick(&existing).clone(), dice.pick(&existing).clone());
            let text = fs::read_to_string(&one).unwrap();
            fs::write(&one, tinker(dice, &text)).unwrap();
            fs::write(&other, placed(&other, content(dice))).unwrap();
            ("body-only file and content-edited file", vec![one, other])
        }
        _ => {
            write(repo, target.strip_prefix(repo).unwrap().to_str().unwrap(), &placed(&target, content(dice)));
            ("file added or overwritten", vec![target])
        }
    })
}

fn random_edits(flavor: Flavor) {
    let (seed, steps) = seed_and_steps();
    let mut dice = Dice(seed);
    let mut bench = Bench::new(flavor.name);
    plant(&mut dice, &flavor, &bench.repo);
    let mut index = bench.open();
    assert_eq!(index.dump().unwrap(), bench.rebuilt());
    let (mut tinkered, mut narrowed, mut leaned, mut reached) = (0, 0, 0, 0);
    let (mut edits, mut rows, mut members): (std::collections::BTreeMap<&str, usize>, HashSet<String>, std::collections::BTreeMap<&str, usize>) = Default::default();

    for step in 0..steps {
        let Some((what, events)) = random_edit(&mut dice, &flavor, &bench.repo) else { continue };
        // One time in four, the next edit is stacked without judging everything: only one file is judged, or none.
        if dice.roll(4) == 0 {
            index.sync(Scan::Paths(&events)).unwrap();
            if dice.roll(2) == 0 {
                index.settle(1, galpi::index::SHARE).unwrap();
            }
            continue;
        }
        let rel = events[0].strip_prefix(&bench.repo).unwrap().to_str().unwrap().to_string();
        let before = (flavor.ext == "java" && what == "body-only edit").then(|| java_members(&index, &rel));
        bench.check(&mut index, &events, &format!("seed {seed} step {step} {what}"));
        *edits.entry(what).or_default() += 1;
        // A Java edit that changed methods but no type, and marked no file to widen from, took the member-only rule. Count it by what changed and whether it marked another file.
        if let Some([methods, types]) = before {
            let [now, types_now] = java_members(&index, &rel);
            if methods != now && types == types_now && !bench.marked.iter().any(|(_, widen)| *widen) {
                // How many rows carry each name: a rename lowers one count, even when another type of the file keeps a method of the old name.
                let names = |rows: &[(String, String)]| rows.iter().fold(std::collections::BTreeMap::<String, usize>::new(), |mut names, row| {
                    *names.entry(row.0.clone()).or_default() += 1;
                    names
                });
                let (old, new) = (names(&methods), names(&now));
                let kind = match () {
                    _ if old.iter().any(|(name, count)| new.get(name).is_none_or(|now| now < count)) => "rename a method",
                    _ if old.keys().ne(new.keys()) => "add a method",
                    _ if now.len() > methods.len() => "add an overload",
                    _ => "change a return type",
                };
                *members.entry(kind).or_default() += 1;
                reached += bench.marked.iter().any(|(path, _)| *path != rel) as usize;
            }
        }
        if flavor.by_package {
            rows.extend(linked_by_package(&index, &format!("seed {seed} step {step} {what}")));
        }
        if flavor.ext == "java" {
            rows.extend(java_rows(&index));
        }
        // Count whether a body-only step judged only that file again, and whether other files' judged lines pointed at that file at the time.
        if what == "body-only edit" {
            let rel = events[0].strip_prefix(&bench.repo).unwrap().to_str().unwrap();
            let leaning: i64 = index
                .db()
                .query_row("SELECT COUNT(*) FROM tied h JOIN file d ON d.id = h.def WHERE d.path = ?1 AND h.file <> h.def", [rel], |row| row.get(0))
                .unwrap();
            tinkered += 1;
            if bench.marked.is_empty() {
                narrowed += 1;
                leaned += (leaning > 0) as usize;
            }
        }
    }
    eprintln!("seed {seed}: body-only steps {tinkered}, steps that judged only that file again {narrowed}, of which steps where other files' judged lines pointed at that file {leaned}");
    // If the path that judges only that file again was never tested, the test is stale. Checked only for the set seeds. Other seeds may lack such a step by chance.
    eprintln!("seed {seed}: edits compared {edits:?}");
    assert!(std::env::var("SYNC_SEED").is_ok() || steps < 100 || leaned > 0, "no body-only step judged again only a file other files lean on");
    // Java must reach the member-only rule with each kind of member edit, and at least once re-judge another file through it. Only at the fixed seed, as above.
    eprintln!("seed {seed}: member-only edits {members:?}, of which re-judged another file {reached}");
    assert!(flavor.ext != "java" || std::env::var("SYNC_SEED").is_ok() || steps < 100 || (members.len() == 4 && reached > 0), "member-only edits not all met: {members:?}, re-judged another file {reached}");
    // Java checks the kinds of rows it read. If the generated content lacks a shape, the path that updates that row is not tested.
    let unread: Vec<&str> = JAVA_ROWS.into_iter().filter(|kind| !rows.contains(*kind)).collect();
    assert!(flavor.ext != "java" || std::env::var("SYNC_SEED").is_ok() || steps < 100 || unread.is_empty(), "rows never put in the index: {unread:?}");
    // Languages worked out again by package rules check the kinds of rows read. If the generated content lacks methods, imports or linked calls, the path that refreshes those rows goes untested.
    let unseen: Vec<&str> = GO_ROWS.into_iter().filter(|kind| !rows.contains(*kind)).collect();
    if flavor.by_package {
        let shown = ["asked", "through", "call across", "typed", "value", "call on", "call by", "call through", "call after", "package variable", "climb", "several", "stopped"];
        let mut seen: Vec<&String> = rows.iter().filter(|kind| shown.iter().any(|head| kind.starts_with(head))).collect();
        seen.sort();
        eprintln!("seed {seed}: kinds of rows looked up in the package {seen:?}");
    }
    assert!(!flavor.by_package || std::env::var("SYNC_SEED").is_ok() || steps < 100 || unseen.is_empty(), "rows never put in the index: {unseen:?}");
}

/// git that does not read the user's git config (same as `tests/mcp.rs`). Returns standard output.
fn git(dir: &Path, args: &[&str]) -> String {
    let done = std::process::Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid", "-c", "init.defaultBranch=main"])
        .args(args)
        .output()
        .unwrap();
    assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
    String::from_utf8(done.stdout).unwrap()
}

/// A repository with `files` written and committed on `main`, and worktrees made next to it with `git worktree add`. The first is `main`.
fn worktrees(dir: &Path, files: &[(&str, &str)], others: &[&str]) -> Vec<PathBuf> {
    let main = dir.join("main");
    for (rel, text) in files {
        write(&main, rel, text);
    }
    git(&main, &["init", "-q"]);
    git(&main, &["add", "-A"]);
    git(&main, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let mut all = vec![main.clone()];
    for name in others {
        let path = dir.join(name);
        git(&main, &["worktree", "add", "-q", "-b", name, path.to_str().unwrap()]);
        all.push(path);
    }
    all
}

/// Deletes the index file and the SQLite files next to it.
fn remove_index(db: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", db.display()));
    }
}

/// A `meta` value of the index file.
fn meta_of(db: &Path, key: &str) -> String {
    reader(db).unwrap().query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0)).unwrap()
}

/// Builds or syncs the index from scratch at the default location and judges everything.
fn indexed(root: &Path) -> Index {
    let mut index = Index::open(root, &default_db(root).unwrap()).unwrap();
    index.sync(Scan::Everything).unwrap();
    settle(&mut index);
    index
}

const TWO_FILES: [(&str, &str); 2] = [
    ("lib.ts", "export function target() {}\nexport function keep() {\n  return 1;\n}\n"),
    ("app.ts", "import { target, keep } from './lib';\nexport function main() { target(); keep(); }\n"),
];

/// If there is no index to copy over, or it cannot be used, nothing is placed and that worktree indexes from scratch. An unusable one is skipped and the next one is tried.
#[test]
fn an_unusable_index_to_copy_is_skipped_and_without_one_the_worktree_indexes_from_scratch() {
    let bench = Bench::new("fallback");
    let solo = &worktrees(&bench.dir.join("solo"), &TWO_FILES, &[])[0];
    let db = default_db(solo).unwrap();
    assert!(!db.exists(), "without another worktree there is nothing to place");
    drop(indexed(solo));

    let empty = worktrees(&bench.dir.join("empty"), &[("README.md", "nothing to index\n")], &["second"]);
    drop(indexed(&empty[0]));
    // A temporary file another process is copying right now is not deleted even when its modification time is old. A block clone (clonefile) inherits the original's modification time.
    let moving = write(&empty[1], ".galpi/index.sqlite.seed-1", "");
    fs::File::options().write(true).open(&moving).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
    assert!(!default_db(&empty[1]).unwrap().exists(), "an empty index is not copied");
    assert!(moving.exists(), "another process's temporary file is not deleted for an old modification time alone");

    let [main, other, third] = <[PathBuf; 3]>::try_from(worktrees(&bench.dir.join("three"), &TWO_FILES, &["other", "third"])).unwrap();
    drop(indexed(&main));
    let (main_db, other_db) = (main.join(".galpi/index.sqlite"), other.join(".galpi/index.sqlite"));
    let nothing = |why: &str| assert!(!default_db(&other).unwrap().exists(), "{why}: nothing is placed");

    let mut holder = Connection::open(&main_db).unwrap();
    let held = holder.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let began = std::time::Instant::now();
    nothing("index holding the write lock for long");
    assert!(began.elapsed() >= galpi::index::DONOR_WAIT, "it waits for the write to finish, then skips");
    drop(held);
    let mut index = Index::open(&other, &other_db).unwrap();
    index.sync(Scan::Everything).unwrap();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), rebuilt_at(&other, &bench.dir.join("fresh.sqlite")));
    drop(index);
    remove_index(&other_db);

    let stray = write(&other, ".galpi/index.sqlite-wal", "left behind");
    nothing("place with only a write-ahead log left");
    fs::remove_file(stray).unwrap();

    let (format, root) = (meta_of(&main_db, "format"), meta_of(&main_db, "root"));
    let set = |key: &str, value: &str| assert_eq!(holder.execute("UPDATE meta SET value = ?2 WHERE key = ?1", [key, value]).unwrap(), 1);
    set("format", "0");
    nothing("index of another format");
    set("format", &format);
    set("root", "/elsewhere");
    nothing("index still holding another folder's graph");

    // If the earlier one cannot be used, the next worktree's index is copied.
    drop(indexed(&third));
    let placed = default_db(&other).unwrap();
    assert_eq!(meta_of(&placed, "root"), third.to_str().unwrap());
    remove_index(&placed);
    set("root", &root);
    let placed = default_db(&other).unwrap();
    assert_eq!(meta_of(&placed, "root"), main.to_str().unwrap(), "with the same checked-out commit, git's listing order decides");

    // If the name already exists, the file placed first stays. An index another process has open is not swapped out.
    let first = meta_of(&placed, "instance");
    let again = adopt(snapshot(&main_db, &main, &bench.dir.join("again.sqlite")).unwrap()).unwrap();
    place(again, &placed).unwrap();
    assert_eq!(meta_of(&placed, "instance"), first);
    assert!(!bench.dir.join("again.sqlite").exists());
}

#[test]
fn another_sqlite_file_opened_as_an_index_is_left_as_is() {
    let bench = Bench::new("foreign-sqlite");
    let cases = [
        "CREATE TABLE notes (text); INSERT INTO notes VALUES ('keep');",
        "CREATE TABLE meta (id, title); INSERT INTO meta VALUES (1, 'keep');",
        "CREATE TABLE meta (key, value); INSERT INTO meta VALUES ('owner', 'keep'); CREATE TABLE file (user_id);",
        "CREATE TABLE meta (key, value); INSERT INTO meta VALUES ('format', '14'); CREATE TABLE file (user_id);",
    ];
    for (at, sql) in cases.iter().enumerate() {
        let path = bench.dir.join(format!("foreign-{at}.sqlite"));
        Connection::open(&path).unwrap().execute_batch(sql).unwrap();
        let before = fs::read(&path).unwrap();
        let error = Index::open(&bench.repo, &path).err().expect("another SQLite file was opened");
        assert!(error.to_string().ends_with("is not an index file"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!path.with_extension("sqlite-wal").exists());
    }
}

#[test]
fn an_index_of_the_same_format_is_opened_in_wal_and_an_older_format_is_rebuilt() {
    let bench = Bench::new("index-journal");
    bench.write("a.ts", "export function f() {}\n");
    let path = bench.dir.join("kept.sqlite");
    drop(bench.open());
    let mode = |db: &Connection| db.query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0)).unwrap();
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode = DELETE;").unwrap();
    assert_eq!(mode(&db), "delete");
    let first = galpi::index::fingerprint(&db).unwrap();
    drop(db);

    let index = Index::open(&bench.repo, &path).unwrap();
    assert_eq!(mode(index.db()), "wal");
    assert_eq!(galpi::index::fingerprint(index.db()).unwrap(), first);
    index.db().execute_batch("DROP TABLE IF EXISTS typescript_input; UPDATE meta SET value = '14' WHERE key = 'format';").unwrap();
    drop(index);

    let mut rebuilt = Index::open(&bench.repo, &path).unwrap();
    assert_ne!(galpi::index::fingerprint(rebuilt.db()).unwrap(), first);
    rebuilt.sync(Scan::Everything).unwrap();
    settle(&mut rebuilt);
    assert_eq!(rebuilt.dump().unwrap(), rebuilt_at(&bench.repo, &bench.dir.join("fresh.sqlite")));
}

#[test]
fn indexing_and_querying_on_one_connection_can_use_an_in_memory_db() {
    let bench = Bench::new("memory-db");
    bench.write("a.ts", "export function f() {}\nexport function g() { f(); }\nexport function h() { f(); }\n");
    let mut index = Index::open(&bench.repo, Path::new(":memory:")).unwrap();
    index.sync(Scan::Everything).unwrap();
    assert!(index.settle(SETTLE, 1).unwrap());
    assert_eq!(callers_of(&index, "f", "a.ts"), ["a.ts:2 confirmed", "a.ts:3 confirmed"]);
}

fn ask(name: &str) -> Request {
    Request { name: Some(name.to_string()), file: None, limit: 100, cursor: None, source: true, snippets: true, ..Default::default() }
}

/// Whether the query refused with "not ready yet" without reading the graph.
fn refused_not_ready(answer: &serde_json::Value) -> bool {
    let shown = render(answer);
    let lines: Vec<&str> = shown.lines().skip(1).collect();
    answer["error"] == "not_ready" && lines == ["refreshing: all", "error not_ready: This worktree's graph is still being built. Ask again shortly."]
}

/// The first part of `fingerprint`. The value differs per index file.
fn instance(index: &Index) -> String {
    fingerprint(index.db()).unwrap().split_once('.').unwrap().0.to_string()
}

/// When a worktree folder is moved, the index inside it holds the old folder's graph. It does not answer until the first sync in the moved folder.
/// The first sync looks at every file even without notifications, so it ends equal to the graph indexed from scratch, including files edited during the move.
#[test]
fn the_index_of_a_moved_worktree_folder_equals_a_fresh_index_after_the_first_sync() {
    let (seed, _) = seed_and_steps();
    let (flavor, mut dice) = (typescript("moved"), Dice(seed));
    let bench = Bench::new(flavor.name);
    plant(&mut dice, &flavor, &bench.repo);
    fs::create_dir_all(bench.repo.join(".galpi")).unwrap();
    let mut index = Index::open(&bench.repo, &bench.repo.join(".galpi/index.sqlite")).unwrap();
    index.sync(Scan::Everything).unwrap();
    settle(&mut index);
    let before = instance(&index);
    drop(index);

    let moved = bench.dir.join("moved");
    fs::rename(&bench.repo, &moved).unwrap();
    // A file edited while no server is watching. No notification comes.
    write(&moved, "a/m0.ts", "export function alpha() { beta(); }\nexport function beta() {}\n");
    write(&moved, "c/m9.ts", "import { alpha } from '../a/m0';\nexport function arrived() { alpha(); }\n");
    let mut index = Index::open(&moved, &moved.join(".galpi/index.sqlite")).unwrap();
    let answer = find(index.db(), index.root(), &ask("alpha"), &Pending::default(), || {}).unwrap();
    assert!(refused_not_ready(&answer), "it does not answer from the old folder's graph: {answer}");

    let report = index.sync(Scan::Paths(&[])).unwrap();
    assert!(report.changed, "{report:?}");
    settle(&mut index);
    assert_ne!(instance(&index), before, "the snapshot after syncing does not accept a marker from before the move");
    let fresh = rebuilt_at(&moved, &bench.dir.join("fresh.sqlite"));
    assert_eq!(index.dump().unwrap(), fresh);
    both_ways(&index, "moved folder");
    let answer = find(index.db(), index.root(), &ask("arrived"), &Pending::default(), || {}).unwrap();
    assert!(answer.get("error").is_none() && answer["symbol"]["file"] == "c/m9.ts", "{answer}");
}

/// Answering "no such definition" from the empty graph before the first index is committed would be wrong. The answer is that it is not ready yet.
#[test]
fn before_the_first_index_finishes_it_answers_not_ready_instead_of_none() {
    let bench = Bench::new("first");
    bench.write("lib.ts", "export function target() {}\n");
    bench.write("app.ts", "import { target } from './lib';\nexport function main() { target(); }\n");
    let mut index = Index::open(&bench.repo, &bench.dir.join("kept.sqlite")).unwrap();
    let starting = Pending { all: true, ..Pending::default() };
    let answer = find(index.db(), index.root(), &ask("target"), &starting, || {}).unwrap();
    assert!(refused_not_ready(&answer), "{answer}");
    // Outside the first check, an empty graph really is empty.
    let idle = find(index.db(), index.root(), &ask("target"), &Pending::default(), || {}).unwrap();
    assert!(idle.get("error").is_none() && idle["similar"].is_array(), "{idle}");
    // Once the first index is committed, it answers even if the first check has not finished.
    index.sync(Scan::Everything).unwrap();
    let answer = find(index.db(), index.root(), &ask("target"), &starting, || {}).unwrap();
    assert!(answer.get("error").is_none() && answer["refreshing"]["scope"] == "all", "{answer}");
    assert_eq!(answer["total"]["confirmed_callers"], 1, "{answer}");
}

/// Applies one targeted edit on disk: deleting a definition other files call, changing a return type or the first argument's type, or adding a definition of a name other files call to yet another file.
/// The places to pick are found in the graph of `index`. None if there is nothing to target.
fn targeted_edit(dice: &mut Dice, flavor: &Flavor, index: &Index) -> Option<(&'static str, Vec<PathBuf>)> {
    let (db, root) = (index.db(), index.root());
    let mut across: Vec<_> = confirmed(db).unwrap().into_iter().filter(|edge| edge.0 != edge.4).collect();
    across.sort();
    let rows = |sql: &str| -> Vec<(String, usize, String)> {
        db.prepare(sql).unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let edit = |rel: &str, change: &dyn Fn(&str) -> Option<String>| -> Option<PathBuf> {
        let path = root.join(rel);
        let changed = change(&fs::read_to_string(&path).ok()?)?;
        fs::write(&path, changed).unwrap();
        Some(path)
    };
    match dice.roll(3) {
        0 if !across.is_empty() => {
            let (.., file, name, lines) = dice.pick(&across).clone();
            let span: (usize, usize) = match lines {
                Some(lines) => lines,
                None => db
                    .query_row(
                        "SELECT s.line, s.end_line FROM symbol s JOIN file f ON f.id = s.file WHERE f.path = ?1 AND s.name = ?2 AND s.binding = 'module'",
                        [&file, &name],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .ok()?,
            };
            let kept = |text: &str| Some(text.lines().enumerate().filter(|(at, _)| !(span.0..=span.1).contains(&(at + 1))).map(|(_, line)| format!("{line}\n")).collect());
            Some(("definition other files call deleted", vec![edit(&file, &kept)?]))
        }
        1 => {
            // Go's result is what its signature has after the parameters.
            let mut returning = rows(
                "SELECT f.path, s.line, s.returns FROM symbol s JOIN file f ON f.id = s.file WHERE s.returns IS NOT NULL AND s.kind NOT IN ('type', 'interface')
                 UNION ALL SELECT f.path, s.line, substr(s.written, instr(s.written, ')') + 1) AS result FROM symbol s JOIN file f ON f.id = s.file WHERE f.path LIKE '%.go' AND s.kind IN ('function', 'method') AND result <> ''
                 ORDER BY 1, 2, 3",
            );
            if let Some(end) = [("py", ':'), ("ts", ' ')].iter().find_map(|(ext, end)| (*ext == flavor.ext).then_some(*end)) {
                // The index has no column for the return types of these languages. The line of the definition has them.
                returning = rows("SELECT f.path, s.line, '' FROM symbol s JOIN file f ON f.id = s.file WHERE s.kind IN ('function', 'method') ORDER BY 1, 2");
                returning.retain_mut(|(path, line, returns)| {
                    let text = fs::read_to_string(root.join(path)).unwrap_or_default();
                    let written = text.lines().nth(*line - 1).and_then(|at| at.split_once(flavor.returns)?.1.split(end).next().map(str::to_string));
                    *returns = written.unwrap_or_default();
                    !returns.is_empty()
                });
            }
            if returning.is_empty() || dice.roll(2) == 0 {
                let typed = rows("SELECT path, 0, '' FROM file ORDER BY 1");
                let (from, to) = (flavor.retyped.0, *dice.pick(&flavor.retyped.1));
                let path = typed.iter().find_map(|(file, ..)| edit(file, &|text| text.contains(from).then(|| text.replacen(from, to, 1))))?;
                return Some(("first argument type changed", vec![path]));
            }
            let (file, line, returns) = dice.pick(&returning).clone();
            let (from, to) = (format!("{}{returns}", flavor.returns), format!("{}{}", flavor.returns, dice.pick(&RETURNED)));
            let retyped = |text: &str| {
                let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
                let at = lines.get_mut(line - 1).filter(|at| at.contains(&from) && from != to)?;
                *at = at.replacen(&from, &to, 1);
                Some(lines.join("\n") + "\n")
            };
            Some(("return type changed", vec![edit(&file, &retyped)?]))
        }
        2 if !across.is_empty() => {
            let (.., file, name, _) = dice.pick(&across).clone();
            let others: Vec<String> = rows("SELECT path, 0, '' FROM file ORDER BY 1").into_iter().map(|(path, ..)| path).filter(|path| *path != file).collect();
            if others.is_empty() {
                return None;
            }
            let added = |text: &str| Some(format!("{text}{}", (flavor.define)(&name)));
            Some(("definition of a name other files call added to yet another file", vec![edit(dice.pick(&others), &added)?]))
        }
        _ => None,
    }
}

/// Checks that two graphs are equal and fails showing the differing lines if not. A broken link is a failure too.
fn assert_same(got: &[String], want: &[String], what: &str) {
    if got != want {
        let only = |a: &[String], b: &[String]| a.iter().filter(|line| !b.contains(line)).cloned().collect::<Vec<_>>().join("\n  ");
        panic!("{what}: graphs differ\nonly in the refreshed one:\n  {}\nonly in the re-indexed one:\n  {}", only(got, want), only(want, got));
    }
    assert!(!got.iter().any(|line| line.contains("!broken")), "{what}: broken link");
}

/// Called right after applying (before judging again). Checks that it equals `want`, the graph of that worktree indexed from scratch.
/// With `touched`, also checks that the three query answers (before judging, after judging, judged on the spot) are equal. A side whose index and disk did not change equals the answer seen in the previous step.
fn agree(index: &mut Index, want: &[String], what: &str, touched: bool) {
    let unsettled = touched.then(|| answers(index, what));
    settle(index);
    if let Some(unsettled) = unsettled {
        assert_eq!(unsettled, both_ways(index, what), "{what}: answers before judging again differ from answers after");
    }
    assert_same(&index.dump().unwrap(), want, what);
}

/// Deletes B's index file and places it again with `default_db`. What is placed is A's index, and it does not answer from it before syncing.
fn reseed(b: &Path, a: &Path) -> Index {
    remove_index(&b.join(".galpi/index.sqlite"));
    let placed = default_db(b).unwrap();
    assert_eq!(meta_of(&placed, "root"), a.to_str().unwrap(), "A's index was placed instead of falling back to indexing from scratch");
    let index = Index::open(b, &placed).unwrap();
    let theirs = format!("{}.", meta_of(&a.join(".galpi/index.sqlite"), "instance"));
    for name in ["keep", "alpha"] {
        let answer = find(index.db(), index.root(), &ask(name), &Pending::default(), || {}).unwrap();
        assert!(refused_not_ready(&answer), "it does not answer from the copied graph: {answer}");
        assert!(!answer["revision"]["index"].as_str().unwrap().starts_with(&theirs), "the snapshot in the refusal is not A's either: {answer}");
    }
    index
}

/// The number of confirmed links in the copied index (A's graph) whose calling file is byte-identical in A and B but whose called definition is not in the graph of B indexed from scratch.
/// This is where dead links would remain. The first `sync` after copying must remove them all.
fn dead_links(copied: &Index, a: &Path, b: &Path, fresh: &Path) -> usize {
    let mut index = Index::open(b, fresh).unwrap();
    index.sync(Scan::Everything).unwrap();
    let defined: HashSet<(String, String)> = index
        .db()
        .prepare("SELECT f.path, s.name FROM symbol s JOIN file f ON f.id = s.file")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    drop(index);
    remove_index(fresh);
    let same = |file: &str| fs::read(a.join(file)).ok().is_some_and(|bytes| fs::read(b.join(file)).ok() == Some(bytes));
    confirmed(copied.db()).unwrap().into_iter().filter(|(file, .., to, name, _)| !defined.contains(&(to.clone(), name.clone())) && same(file)).count()
}

#[test]
fn a_new_worktree_starting_from_another_worktrees_index_equals_the_graph_indexed_from_scratch() {
    seeded_like_fresh(typescript("seeded"));
}

#[test]
fn a_python_worktree_starting_from_another_worktrees_index_equals_the_graph_indexed_from_scratch() {
    seeded_like_fresh(python("seeded-py"));
}

#[test]
fn a_go_worktree_starting_from_another_worktrees_index_equals_the_graph_indexed_from_scratch() {
    seeded_like_fresh(go("seeded-go"));
}

#[test]
fn a_java_worktree_starting_from_another_worktrees_index_equals_the_graph_indexed_from_scratch() {
    seeded_like_fresh(java("seeded-java"));
}

#[test]
fn a_rust_worktree_starting_from_another_worktrees_index_equals_the_graph_indexed_from_scratch() {
    seeded_like_fresh(rust("seeded-rust"));
}

/// The comparison test for copied indexes. Edits two worktrees (A, B) of one repository, switches B's branch, and copies B's index again from A's.
/// At every step both indexes equal the graph of their worktree indexed from scratch.
fn seeded_like_fresh(flavor: Flavor) {
    let (seed, steps) = seed_and_steps();
    let mut dice = Dice(seed);
    let bench = Bench::new(flavor.name);
    let pair = bench.dir.join("pair");
    plant(&mut dice, &flavor, &pair.join("main"));
    // Random edits touch only folders a, b and c. This file keeps A's index from being empty. An empty index is not copied.
    write(&pair.join("main"), &format!("keep.{}", flavor.ext), &format!("{}{}", flavor.head, (flavor.define)("keep")));
    let roots = worktrees(&pair, &[], &["other"]);
    let dbs: Vec<PathBuf> = roots.iter().map(|root| root.join(".galpi/index.sqlite")).collect();
    let fresh = [bench.dir.join("fresh-a.sqlite"), bench.dir.join("fresh-b.sqlite")];
    let mut a = indexed(&roots[0]);
    let mut b = reseed(&roots[1], &roots[0]);
    assert!(b.sync(Scan::Everything).unwrap().changed);
    // The graph of that worktree indexed from scratch. Rebuilt only at steps where files changed. If the files are the same, so is the graph indexed from scratch.
    let mut wants = [rebuilt_at(&roots[0], &fresh[0]), rebuilt_at(&roots[1], &fresh[1])];
    agree(&mut a, &wants[0], "A indexed first", true);
    agree(&mut b, &wants[1], "B copied first", true);
    let (mut hazards, mut reseeds, mut overlapped) = (0, 0, 0);
    let mut aimed: std::collections::BTreeMap<&str, usize> = Default::default();
    let done = AtomicBool::new(false);

    for step in 0..steps {
        let before = [&a, &b].map(|index| (fingerprint(index.db()).unwrap(), index.dump().unwrap()));
        let (mut once, mut touched) = (true, [false, true]);
        let what = match dice.roll(12) {
            0..=4 => {
                let mut did = Vec::new();
                touched = [false, false];
                for &side in [&[0][..], &[1], &[0, 1]][dice.roll(3)] {
                    let index = if side == 0 { &mut a } else { &mut b };
                    if let Some((what, events)) = random_edit(&mut dice, &flavor, &roots[side]) {
                        index.sync(Scan::Paths(&events)).unwrap();
                        did.push(format!("{} {what}", ["A", "B"][side]));
                        touched[side] = true;
                    }
                }
                did.join(", ")
            }
            5..=7 => {
                let side = dice.roll(2);
                let index = if side == 0 { &mut a } else { &mut b };
                let Some((what, events)) = targeted_edit(&mut dice, &flavor, index) else { continue };
                index.sync(Scan::Paths(&events)).unwrap();
                *aimed.entry(what).or_default() += 1;
                touched = [side == 0, side == 1];
                format!("{} {what}", ["A", "B"][side])
            }
            8 | 9 => {
                git(&roots[0], &["add", "-A"]);
                git(&roots[0], &["commit", "-q", "--allow-empty", "-m", &format!("step {step}")]);
                let commit = git(&roots[0], &["rev-parse", "HEAD"]).trim().to_string();
                match dice.roll(2) {
                    0 => git(&roots[1], &["checkout", "-q", "-f", "--detach", &commit]),
                    _ => git(&roots[1], &["checkout", "-q", "-f", "other"]),
                };
                b.sync(Scan::Everything).unwrap();
                "B switched branch".to_string()
            }
            _ if dice.roll(2) == 0 => {
                (once, reseeds) = (false, reseeds + 1);
                drop(b);
                b = reseed(&roots[1], &roots[0]);
                hazards += dead_links(&b, &roots[0], &roots[1], &fresh[1]);
                assert!(b.sync(Scan::Everything).unwrap().changed, "the first sync after copying advances the graph snapshot");
                "B copied again".to_string()
            }
            _ => {
                (once, reseeds, overlapped, touched) = (false, reseeds + 1, overlapped + 1, [true, true]);
                drop(b);
                remove_index(&dbs[1]);
                done.store(false, Ordering::Relaxed);
                let (index, seen) = std::thread::scope(|scope| {
                    let stop = Stop(&done);
                    let (a, done, roots, dbs, flavor) = (&mut a, &done, &roots, &dbs, &flavor);
                    let writer = scope.spawn(move || {
                        let mut dice = Dice(seed ^ (step as u64 + 1) << 8);
                        for _ in 0..3 {
                            if let Some((_, events)) = random_edit(&mut dice, flavor, &roots[0]) {
                                a.sync(Scan::Paths(&events)).unwrap();
                            }
                            settle(a);
                        }
                    });
                    let asking = |side: usize| {
                        scope.spawn(move || {
                            while !dbs[side].exists() && !done.load(Ordering::Relaxed) {
                                std::thread::yield_now();
                            }
                            let db = reader(&dbs[side]).unwrap();
                            let mut seen = Vec::new();
                            // Ask at least once. Nothing makes the scheduler run this thread before `done` is set; a loop that checks first can then ask nothing
                            // and fail the run on a busy machine without any fault of the engine.
                            loop {
                                let last = done.load(Ordering::Relaxed);
                                seen.push(find(&db, &roots[side], &ask("keep"), &Pending::default(), || {}).unwrap());
                                if last {
                                    break seen;
                                }
                            }
                        })
                    };
                    let (asked_a, asked_b) = (asking(0), asking(1));
                    let mut index = reseed(&roots[1], &roots[0]);
                    assert!(index.sync(Scan::Everything).unwrap().changed);
                    writer.join().unwrap();
                    drop(stop);
                    let seen_a = asked_a.join().unwrap();
                    (index, [seen_a, asked_b.join().unwrap()])
                });
                b = index;
                let mine = [instance(&a), instance(&b)];
                for (side, answers) in seen.iter().enumerate() {
                    assert!(!answers.is_empty());
                    for answer in answers {
                        assert_eq!(answer["worktree"], roots[side].to_str().unwrap());
                        // B refuses before syncing, and once it answers, the snapshot is after the sync. If it answered from the copied graph of A, it carries the copy's instance.
                        let ready = answer.get("error").is_none() && answer["revision"]["index"].as_str().unwrap().starts_with(&format!("{}.", mine[side]));
                        assert!(ready || (side == 1 && refused_not_ready(answer)), "{}: {answer}", ["A", "B"][side]);
                    }
                }
                "B copied again while A was edited and both worktrees were queried".to_string()
            }
        };
        let what = format!("seed {seed} step {step} {what}");
        for side in (0..2).filter(|&side| touched[side]) {
            wants[side] = rebuilt_at(&roots[side], &fresh[side]);
        }
        agree(&mut a, &wants[0], &format!("{what}: A"), touched[0]);
        agree(&mut b, &wants[1], &format!("{what}: B"), touched[1]);
        if once {
            for (index, (print, dump)) in [&a, &b].into_iter().zip(&before) {
                assert_eq!(fingerprint(index.db()).unwrap() != *print, index.dump().unwrap() != *dump, "{what}: fingerprint and graph changed separately");
            }
        }
    }
    eprintln!("seed {seed}: copy-again steps {reseeds} (steps editing A meanwhile {overlapped}), places where dead links would remain {hazards}, targeted edits {aimed:?}");
    // If the place where dead links would remain was never met, the test did not see that case. Checked only for the set seeds.
    assert!(std::env::var("SYNC_SEED").is_ok() || steps < 100 || hazards > 0, "never met a place where dead links would remain in a copied index");
    assert!(std::env::var("SYNC_SEED").is_ok() || steps < 100 || aimed.len() == 4, "some targeted edit was never made: {aimed:?}");
    if flavor.by_package {
        linked_by_package(&a, &format!("seed {seed} A"));
        linked_by_package(&b, &format!("seed {seed} B"));
    }
}

/// A fingerprint of the whole graph. The line list is reduced to a hash so every snapshot need not keep all lines.
fn graph_hash(index: &Index) -> u64 {
    let mut hasher = DefaultHasher::new();
    index.dump().unwrap().hash(&mut hasher);
    hasher.finish()
}

/// Turns on the stop flag when dropped. Even when an assertion fails and unwinds, threads running alongside end.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Copying another worktree's index (`adopt` after `snapshot`) makes a whole file even while that index is constantly edited, judged and checkpointed,
/// and that file's graph equals one of the snapshots that index committed.
#[test]
fn copying_an_index_being_written_yields_one_snapshot_that_index_committed() {
    let (seed, _) = seed_and_steps();
    let (flavor, mut dice) = (typescript("snapshot"), Dice(seed));
    let bench = Bench::new(flavor.name);
    plant(&mut dice, &flavor, &bench.repo);
    // Random edits touch only folders a, b and c. This file keeps the index from being empty. An empty index is not copied.
    bench.write("keep.ts", "export function keep() {}\n");
    let mut index = bench.open();
    let donor = bench.dir.join("kept.sqlite");
    // On every commit an automatic checkpoint copies the write-ahead log into the main file, so that it overlaps the copying.
    index.db().execute_batch("PRAGMA wal_autocheckpoint = 1;").unwrap();
    let committed = Mutex::new(HashSet::from([graph_hash(&index)]));
    let done = AtomicBool::new(false);
    let copies = 120;
    std::thread::scope(|scope| {
        let stop = Stop(&done);
        scope.spawn(|| {
            let mut dice = Dice(seed ^ 0x5eed);
            while !done.load(Ordering::Relaxed) {
                let Some((_, events)) = random_edit(&mut dice, &flavor, &bench.repo) else { continue };
                index.sync(Scan::Paths(&events)).unwrap();
                committed.lock().unwrap().insert(graph_hash(&index));
                index.settle(1 + dice.roll(SETTLE), SHARE).unwrap();
                committed.lock().unwrap().insert(graph_hash(&index));
            }
        });
        // Another connection that checkpoints without the write lock. It can copy pages into the main file during the copy.
        scope.spawn(|| {
            let db = Connection::open(&donor).unwrap();
            while !done.load(Ordering::Relaxed) {
                db.query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |_| Ok(())).unwrap();
            }
        });
        for n in 0..copies {
            std::thread::sleep(Duration::from_micros(dice.roll(3000) as u64));
            let adopted = adopt(snapshot(&donor, &bench.repo, &bench.dir.join("staged.sqlite")).unwrap()).unwrap();
            let copy = bench.dir.join(format!("copy-{n}.sqlite"));
            place(adopted, &copy).unwrap();
            assert!(!bench.dir.join("staged.sqlite").exists(), "no temporary name is left after placing");
            let checked: String = reader(&copy).unwrap().query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap();
            assert_eq!(checked, "ok", "copy {n}");
        }
        drop(stop);
    });
    let committed = committed.into_inner().unwrap();
    for n in 0..copies {
        let copy = Index::open(&bench.repo, &bench.dir.join(format!("copy-{n}.sqlite"))).unwrap();
        assert!(committed.contains(&graph_hash(&copy)), "copy {n} differs from every snapshot that index committed ({} snapshots committed)", committed.len());
    }
}

#[test]
fn an_update_finished_after_the_snapshot_check_is_not_visible_to_that_read() {
    let bench = Bench::new("between");
    let lib = bench.write("lib.ts", "export function target() {\n  return 1;\n}\n");
    let calls: String = (0..6).map(|n| format!("export function use{n}() {{ return target(); }}\n")).collect();
    let app = bench.write("app.ts", &format!("import {{ target }} from './lib';\n{calls}"));
    let mut index = bench.open();
    let root = index.root().to_path_buf();
    let db = reader(&bench.dir.join("kept.sqlite")).unwrap();
    let ask = |limit: usize, cursor: Option<&serde_json::Value>| Request {
        name: Some("target".to_string()),
        file: None,
        limit,
        cursor: cursor.map(|cursor| cursor.as_str().unwrap().to_string()),
        source: true,
        snippets: false,
        ..Default::default()
    };
    let callers = |answer: &serde_json::Value| answer["callers"].as_array().unwrap().clone();
    let idle = Pending::default();

    let whole = find(&db, &root, &ask(100, None), &idle, || {}).unwrap();
    let first = find(&db, &root, &ask(5, None), &idle, || {}).unwrap();
    assert_eq!((callers(&whole).len(), callers(&first).len()), (6, 2));

    // Right after the second page checks the snapshot, slip in an update that removes every call site.
    let second = find(&db, &root, &ask(100, Some(&first["cursor"])), &idle, || {
        fs::write(&app, "export const nothing = 1;\n").unwrap();
        assert!(index.sync(Scan::Paths(std::slice::from_ref(&app))).unwrap().changed);
    })
    .unwrap();
    assert_eq!(second["revision"], first["revision"]);
    assert_eq!([callers(&first), callers(&second)].concat(), callers(&whole), "the second page is the content of the checked snapshot");

    // After that read ends, it is a new snapshot. The old marker is refused.
    let after = find(&db, &root, &ask(100, None), &idle, || {}).unwrap();
    assert_ne!(after["revision"], first["revision"]);
    assert_eq!(callers(&after).len(), 0);
    let refused = find(&db, &root, &ask(100, Some(&first["cursor"])), &idle, || {}).unwrap();
    assert_eq!(refused["error"], "revision_changed");
    assert!(refused.get("callers").is_none());
    assert_eq!(render(&refused).lines().count(), 2, "a refusal is only the snapshot line and the refusal line");
    // An old-style marker lacking what it produced was not issued by this server.
    let old = json!(format!("5.{}.{}", after["revision"]["commit"].as_str().unwrap(), after["revision"]["index"].as_str().unwrap()));
    assert_eq!(find(&db, &root, &ask(100, Some(&old)), &idle, || {}).unwrap()["error"], "bad_cursor");

    // File content that changed after indexing is not shown as the current snapshot's source.
    fs::write(&lib, "export function target() {\n  return 2;\n}\n").unwrap();
    let stale = find(&db, &root, &ask(100, None), &idle, || {}).unwrap();
    assert!(stale["source"][0].get("text").is_none() && stale["source"][0].get("unavailable").is_some(), "{stale}");
    let shown = render(&stale);
    assert_eq!(shown.lines().skip(1).collect::<Vec<_>>(), ["lib.ts:1-3 function target", "1-3 unavailable: the file changed after it was indexed", "callers: 0 confirmed, 0 unconfirmed; other uses: 0"]);
    assert!(shown.ends_with("other uses: 0\n"), "every line ends with a newline and there are no blank lines: {shown:?}");

    // The range where the update has not finished is stated.
    let refreshing = |pending: &Pending| {
        let answer = find(&db, &root, &ask(100, None), pending, || {}).unwrap();
        (answer["refreshing"].clone(), render(&answer).lines().nth(1).unwrap().to_string())
    };
    let busy = Pending { all: false, files: [("lib.ts".to_string(), 1)].into() };
    assert_eq!(refreshing(&busy), (json!({ "scope": "files", "files": ["lib.ts"], "more": 0 }), "refreshing: 1 files: lib.ts".to_string()));
    let many = Pending { all: false, files: ["a.ts", "b.ts", "c.ts", "d.ts", "e.ts"].map(|path| (path.to_string(), 1)).into() };
    assert_eq!(refreshing(&many).1, "refreshing: 5 files: a.ts, b.ts, c.ts (+2 more)");
    let starting = Pending { all: true, ..Pending::default() };
    assert_eq!(refreshing(&starting), (json!({ "scope": "all" }), "refreshing: all".to_string()));
}

#[test]
fn a_name_in_a_few_files_is_answered_per_file_and_in_many_files_asks_to_pick() {
    let bench = Bench::new("matches");
    bench.write("a.ts", "export function run() {}\n");
    bench.write("b.ts", "export function run() {}\nexport class Job { run() { return run(); } }\n");
    bench.write("c.ts", "import { run } from './a';\nimport { Job } from './b';\nexport const go = (job: Job, loose: any) => { run(); job.run(); loose.run(); };\n");
    // hop is in four files and skip in five.
    for n in 1..=5 {
        bench.write(&format!("many/{n}.ts"), if n < 5 { "export function hop() {}\nexport function skip() {}\n" } else { "export function skip() {}\n" });
    }
    let index = bench.open();
    let query = |name: &str, file: Option<&str>, cursor: Option<&str>| {
        let request = Request { name: Some(name.to_string()), file: file.map(str::to_string), limit: 100, cursor: cursor.map(str::to_string), source: true, snippets: true, ..Default::default() };
        find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap()
    };
    let ask = |file: Option<&str>| query("run", file, None);
    let places = |answer: &serde_json::Value| -> Vec<String> {
        let callers = answer["callers"].as_array().unwrap().iter();
        callers.map(|caller| format!("{}:{} {}", caller["file"].as_str().unwrap(), caller["line"], caller["certainty"].as_str().unwrap())).collect()
    };

    // In two files there is one branch per file. A branch lists only sites confirmed to its own definition. Unconfirmed ones (loose.run()) are listed in no branch, and only their count is written per branch.
    let call = "3 go | export const go = (job: Job, loose: any) => { run(); job.run(); loose.run(); };";
    let several = render(&ask(None));
    // A marker's text is not fixed. Only the part before the marker is compared.
    assert_eq!(
        several.lines().skip(1).map(|line| line.split_once(" cursor ").map_or(line, |(before, _)| before)).collect::<Vec<_>>(),
        [
            "\"run\" is defined in 2 files",
            "a.ts:1-1 function run",
            "1| export function run() {}",
            "callers: 1 confirmed, 1 unconfirmed; other uses: 1 import",
            "c.ts",
            &format!("  {call}"),
            "import and export statements: c.ts:1",
            "more: 1 omitted; file a.ts",
            "b.ts:1-1 function run",
            "b.ts:2-2 method Job.run",
            "1| export function run() {}",
            "2| export class Job { run() { return run(); } }",
            "calls: here run:1",
            "callers: 2 confirmed, 1 unconfirmed; other uses: 0",
            "b.ts",
            "  2 Job.run | export class Job { run() { return run(); } }",
            "c.ts",
            &format!("  {call}"),
            "more: 1 omitted; file b.ts",
        ]
    );
    // Sending a branch's marker with its file continues what the branch did not list. So does sending it without.
    let cursor = several.lines().find_map(|line| line.strip_prefix("more: 1 omitted; file a.ts cursor ")).unwrap();
    assert_eq!(places(&query("run", Some("a.ts"), Some(cursor))), ["c.ts:3 unconfirmed"]);
    assert_eq!(places(&query("run", None, Some(cursor))), ["c.ts:3 unconfirmed"]);

    // Up to four files it answers per file; beyond that it gives only the list of definitions to pick from.
    let four = render(&query("hop", None, None));
    assert_eq!(four.lines().nth(1), Some("\"hop\" is defined in 4 files"));
    assert_eq!(four.lines().filter(|line| line.starts_with("callers: ")).count(), 4, "{four}");
    assert_eq!(
        render(&query("skip", None, None)).lines().skip(1).collect::<Vec<_>>(),
        ["\"skip\" is defined in 5 files; pass `file` to choose one; for a field or property of that name, ask as `Owner.name` or with `show: \"uses\"`", "many/1.ts:2-2 function", "many/2.ts:2-2 function", "many/3.ts:2-2 function", "many/4.ts:2-2 function", "many/5.ts:1-1 function"]
    );

    // run in a.ts: a site imported and called bare is confirmed, and a site called through a receiver of unknown type (loose.run()) is unconfirmed because which run is unknown.
    // A site called through a receiver with a declared type (job.run()) resolved to Job's run, so it does not appear here.
    let a = ask(Some("a.ts"));
    assert_eq!(places(&a), ["c.ts:3 confirmed", "c.ts:3 unconfirmed"]);
    assert_eq!(a["unconfirmed_candidates"]["count"], 3);
    // In text, unconfirmed sites are grouped after confirmed ones, with same-named definitions listed as candidates before them.
    assert_eq!(
        render(&a).lines().skip(3).collect::<Vec<_>>(),
        [
            "callers: 1 confirmed, 1 unconfirmed; other uses: 1 import",
            "c.ts",
            &format!("  {call}"),
            "import and export statements: c.ts:1",
            "unconfirmed: the receiver's type is unknown; 3 definitions are named run",
            "  candidate a.ts:1 function",
            "  candidate b.ts:1 function",
            "  candidate b.ts:2 method in Job",
            "c.ts",
            &format!("  {call}"),
        ]
    );
    // run in b.ts is two things, a function and a method. A bare call in the same file confirms to the function, and job.run() to the method.
    let b = ask(Some("b.ts"));
    assert_eq!(places(&b), ["b.ts:2 confirmed", "c.ts:3 confirmed", "c.ts:3 unconfirmed"]);
    assert_eq!(b["symbol"]["definitions"].as_array().unwrap().len(), 2);

    // If it is not in that file, definitions with similar names are given from any file.
    let nowhere = ask(Some("nowhere.ts"));
    assert!(nowhere.get("symbol").is_none() && nowhere.get("matches").is_none(), "{nowhere}");
    assert_eq!(nowhere["total"]["similar"], 3);
    assert_eq!(nowhere["similar"][2], json!({ "name": "run", "kind": "method", "file": "b.ts", "line": 2, "in": "Job" }));
}

#[test]
fn lines_of_files_changed_after_indexing_are_not_listed_in_call_sites() {
    let bench = Bench::new("snippets");
    bench.write("lib.ts", "export function target() {\n  return 1;\n}\n");
    bench.write("kept.ts", "import { target } from './lib';\nexport function kept() {\n    return target();  \n}\n");
    // Text whose characters take several bytes is included to check that length is counted in characters.
    let long = format!("export function long() {{ return [target(), \"{}\"]; }}", "가".repeat(200));
    bench.write("long.ts", &format!("import {{ target }} from './lib';\n{long}\n"));
    let edited = bench.write("edited.ts", "import { target } from './lib';\nexport function edited() { return target(); }\n");
    let index = bench.open();
    // Edit only the file on disk without applying it to the index. A call shifted down one line.
    fs::write(&edited, "// moved\nimport { target } from './lib';\nexport function edited() { return target(); }\n").unwrap();
    let ask = |snippets: bool| {
        let request = Request { name: Some("target".to_string()), file: None, limit: 100, cursor: None, source: false, snippets, ..Default::default() };
        find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap()
    };
    let texts = |answer: &serde_json::Value| -> Vec<(String, Option<String>)> {
        let callers = answer["callers"].as_array().unwrap().iter();
        callers.map(|caller| (format!("{}:{}", caller["file"].as_str().unwrap(), caller["line"]), caller["text"].as_str().map(str::to_string))).collect()
    };

    let answer = ask(true);
    let cut = format!("{}…", long.chars().take(160).collect::<String>());
    assert_eq!(answer["changed"], json!(["edited.ts"]));
    assert_eq!(texts(&answer), [("edited.ts:2".to_string(), None), ("kept.ts:3".to_string(), Some("return target();".to_string())), ("long.ts:2".to_string(), Some(cut.clone()))]);
    assert_eq!(
        render(&answer).lines().skip(2).collect::<Vec<_>>(),
        ["callers: 3 confirmed, 0 unconfirmed; other uses: 3 import", "edited.ts (changed since indexed)", "  2 edited", "kept.ts", "  3 kept", "    2| export function kept() {", "    3|     return target();  ", "    4| }", "long.ts", &format!("  2 long | {cut}"), "import and export statements: edited.ts:1, kept.ts:1, long.ts:1"]
    );

    // Without line source, the calling file is not read. Whether it changed is not stated either.
    let bare = ask(false);
    assert!(bare.get("changed").is_none(), "{bare}");
    assert_eq!(texts(&bare), [("edited.ts:2".to_string(), None), ("kept.ts:3".to_string(), None), ("long.ts:2".to_string(), None)]);
}

#[test]
fn long_source_lines_are_cut_by_character_count_and_the_cut_count_is_written() {
    let bench = Bench::new("wide");
    // A line's frame (indentation, name, quotes) is 15 characters. One line is filled with text whose characters take several bytes, to check that length is counted in characters.
    let line = |name: char, width: usize, fill: &str| format!("  const {name} = \"{}\";", fill.repeat(width - 15));
    let lines = [line('a', 400, "x"), line('b', 401, "x"), line('c', 1000, "x"), line('d', 515, "가")];
    bench.write("a.ts", &format!("export function wide() {{\n{}\n}}\n", lines.join("\n")));
    bench.write("b.ts", "export function wide() {}\n");
    let index = bench.open();
    let query = |file: Option<&str>, limit: usize, cursor: Option<&str>| {
        let request = Request { name: Some("wide".to_string()), file: file.map(str::to_string), limit, cursor: cursor.map(str::to_string), source: true, snippets: true, ..Default::default() };
        render(&find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap())
    };
    // Lines 2 to 5 of a.ts carried in the answer.
    let shown = |answer: &str| -> Vec<String> { answer.lines().filter(|line| ('2'..='5').any(|number| line.starts_with(&format!("{number}| ")))).map(str::to_string).collect() };
    // A line of 400 characters stays as is; a longer line gets the cut count after its first 400 characters. Indentation stays.
    let kept = |line: &str, left: usize| format!("{}…[+{left} chars]", line.chars().take(400).collect::<String>());
    let expected = [format!("2| {}", lines[0]), format!("3| {}", kept(&lines[1], 1)), format!("4| {}", kept(&lines[2], 600)), format!("5| {}", kept(&lines[3], 115))];

    // A one-file answer, a per-file branch and a continued page cut the same line the same way.
    assert_eq!(shown(&query(Some("a.ts"), 100, None)), expected);
    let several = query(None, 100, None);
    assert_eq!(several.lines().nth(1), Some("\"wide\" is defined in 2 files"));
    assert_eq!(shown(&several), expected);
    // If the first page stops at the definition's first line, all long lines come in the continued page.
    let first = query(Some("a.ts"), 1, None);
    assert!(shown(&first).is_empty(), "{first}");
    let cursor = first.lines().last().and_then(|line| line.split_once(" cursor ")).unwrap().1;
    assert_eq!(shown(&query(Some("a.ts"), 100, Some(cursor))), expected);
}

#[test]
fn asking_with_an_owner_answers_only_that_owners_definition_among_same_named_ones_in_a_file() {
    let bench = Bench::new("owner");
    bench.write("lib.ts", "export class A {\n  run() {}\n}\nexport class B {\n  run() {}\n}\n");
    bench.write("app.ts", "import { A, B } from './lib';\nexport function go(a: A, b: B, loose: any) {\n  a.run();\n  b.run();\n  loose.run();\n}\n");
    let index = bench.open();
    let ask = |name: &str| {
        let request = Request { name: Some(name.to_string()), file: None, limit: 100, cursor: None, source: true, snippets: false, ..Default::default() };
        find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap()
    };
    let places = |answer: &serde_json::Value| -> Vec<String> {
        let callers = answer["callers"].as_array().unwrap().iter();
        callers.map(|caller| format!("{}:{} {}", caller["file"].as_str().unwrap(), caller["line"], caller["certainty"].as_str().unwrap())).collect()
    };
    // Answers reading what was judged ahead and answers judged on the spot must be equal. What was judged ahead records only the file of the definition, so it cannot tell owners apart.
    for judged in [false, true] {
        if judged {
            index.db().execute("INSERT INTO stale (file, seed) VALUES (0, 0)", []).unwrap();
        }
        assert_eq!(places(&ask("run")), ["app.ts:3 confirmed", "app.ts:4 confirmed", "app.ts:5 unconfirmed"], "judged on the spot: {judged}");
        let a = ask("A.run");
        assert_eq!(places(&a), ["app.ts:3 confirmed", "app.ts:5 unconfirmed"], "judged on the spot: {judged}");
        assert_eq!(a["symbol"], json!({ "name": "run", "file": "lib.ts", "definitions": [{ "file": "lib.ts", "line": 2, "end_line": 2, "kind": "method", "in": "A" }] }));
        assert_eq!(a["total"], json!({ "source_lines": 1, "confirmed_callers": 1, "unconfirmed_callers": 1 }));
        assert_eq!(places(&ask("B.run")), ["app.ts:4 confirmed", "app.ts:5 unconfirmed"], "judged on the spot: {judged}");
        let none = ask("C.run");
        assert!(none.get("symbol").is_none(), "{none}");
        assert_eq!((&none["name"], &none["total"]["similar"]), (&json!("C.run"), &json!(2)));
    }
    index.db().execute("DELETE FROM stale WHERE file = 0", []).unwrap();
}

type Edge = (String, u64, String, String);

/// Every call linked as confirmed: (calling file, line, file of the definition, definition name). Also checks that collecting per definition equals extracting all at once.
fn confirmed_edges(index: &Index) -> Vec<Edge> {
    let db = index.db();
    let definitions: Vec<(String, String)> = db
        .prepare("SELECT DISTINCT f.path, s.name FROM symbol s JOIN file f ON f.id = s.file")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut asked: Vec<Edge> = Vec::new();
    for (file, name) in definitions {
        let mut request = Request { name: Some(name.clone()), file: Some(file.clone()), limit: 1000, cursor: None, source: true, snippets: false, ..Default::default() };
        loop {
            let answer = find(db, index.root(), &request, &Pending::default(), || {}).unwrap();
            for caller in answer["callers"].as_array().unwrap().iter().filter(|caller| caller["certainty"] == "confirmed") {
                asked.push((caller["file"].as_str().unwrap().to_string(), caller["line"].as_u64().unwrap(), file.clone(), name.clone()));
            }
            let Some(cursor) = answer["cursor"].as_str() else { break };
            assert_ne!(request.cursor.as_deref(), Some(cursor), "{answer}");
            request.cursor = Some(cursor.to_string());
        }
    }
    let mut dumped: Vec<Edge> = confirmed(db).unwrap().into_iter().map(|(file, line, _, _, to, name, _)| (file, line as u64, to, name)).collect();
    asked.sort();
    asked.dedup();
    dumped.sort();
    dumped.dedup();
    assert_eq!(asked, dumped);
    dumped
}

fn edge(file: &str, line: u64, to: &str, name: &str) -> Edge {
    (file.to_string(), line, to.to_string(), name.to_string())
}

/// Sites calling one definition: "file:line confirmed"
fn callers_of(index: &Index, name: &str, file: &str) -> Vec<String> {
    let request = Request { name: Some(name.to_string()), file: Some(file.to_string()), limit: 100, cursor: None, source: true, snippets: false, ..Default::default() };
    let answer = find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap();
    let callers = answer["callers"].as_array().unwrap().iter();
    callers.map(|caller| format!("{}:{} {}", caller["file"].as_str().unwrap(), caller["line"], caller["certainty"].as_str().unwrap())).collect()
}

/// How many calls of that name the answer leaves out because they are made on something from outside the repository.
fn outside_calls(index: &Index, name: &str, file: &str) -> u64 {
    let request = Request { name: Some(name.to_string()), file: Some(file.to_string()), limit: 100, ..Default::default() };
    find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap()["total"]["outside_calls"].as_u64().unwrap_or(0)
}

/// A call on something from outside the repository is of no definition here. It is counted, not listed as one that may be. A name every file has from outside is the repository's own once a file here defines it.
#[test]
fn calls_on_what_is_from_outside_are_counted_and_not_listed() {
    let mut bench = Bench::new("outside");
    bench.write("lib/check.ts", "export class Check { toBe(x: number) {} static make() { return new Check(); } }\n");
    bench.write("app/a.ts", "import { far } from 'far';\nexpect(1).toBe(2);\nfar.toBe(3); far.toBe(4);\nfar.toBe(5); given.toBe(6);\nfar(7).deep.toBe(8);\n");
    bench.write("app/b.ts", "import { Check } from '../lib/check';\nimport { far } from 'far';\nCheck.make().toBe(1);\nfar(Check).toBe(2);\nfar.toBe(Check.make().toBe(3));\n");
    let mut index = bench.open();
    let at = |index: &Index, wanted: &[&str], outside: u64| {
        let all = [&["app/b.ts:3 confirmed", "app/b.ts:5 confirmed"], wanted].concat();
        assert_eq!((callers_of(index, "toBe", "lib/check.ts"), outside_calls(index, "toBe", "lib/check.ts")), (all.iter().map(|line| line.to_string()).collect(), outside));
    };
    at(&index, &["app/a.ts:4 unconfirmed", "app/b.ts:4 unconfirmed"], 6);
    let own = bench.write("lib/expect.ts", "import { Check } from './check';\nexport function expect(x: number) { return new Check(); }\n");
    bench.check(&mut index, &[own.clone()], "a module defines the name: other files do not get it");
    at(&index, &["app/a.ts:4 unconfirmed", "app/b.ts:4 unconfirmed"], 6);
    bench.write("lib/expect.ts", "function expect(x: number) { return null; }\n");
    bench.check(&mut index, &[own.clone()], "a script gives every file the name");
    at(&index, &["app/a.ts:2 unconfirmed", "app/a.ts:4 unconfirmed", "app/b.ts:4 unconfirmed"], 5);
    fs::remove_file(&own).unwrap();
    bench.check(&mut index, &[own], "that file is gone");
    at(&index, &["app/a.ts:4 unconfirmed", "app/b.ts:4 unconfirmed"], 6);
    let far = bench.write("app/a.ts", "import { far } from './far';\nfar.toBe(3);\n");
    bench.check(&mut index, &[far], "the import leads to a file that is not there");
    at(&index, &["app/a.ts:2 unconfirmed", "app/b.ts:4 unconfirmed"], 1);
}

/// The same in Go, whose packages outside the repository are those of no module it has. What a type from outside gives back of a type argument may be of the repository.
#[test]
fn go_calls_on_what_is_from_outside_are_counted_and_not_listed() {
    let mut bench = Bench::new("outside-go");
    bench.write("go.mod", "module example.com/app\n\ngo 1.22\n");
    bench.write("set.go", "package app\n\ntype Set struct{}\n\nfunc (s *Set) Add(n int) {}\n");
    bench.write(
        "use.go",
        "package app\n\nimport (\n\t\"sync\"\n\n\t\"example.com/far\"\n)\n\ntype Group struct{ sync.WaitGroup }\n\n\
         func use(w *sync.WaitGroup, s *Set, f far.Thing, g Group, p *far.Held[Set]) {\n\tw.Add(1)\n\ts.Add(2)\n\tf.Add(3)\n\tfar.Add(4)\n\tg.Add(5)\n\tp.Get().Add(6)\n}\n",
    );
    let mut index = bench.open();
    let at = |index: &Index, wanted: &[&str], outside: u64| {
        assert_eq!((callers_of(index, "Add", "set.go"), outside_calls(index, "Add", "set.go")), (wanted.iter().map(|line| line.to_string()).collect(), outside));
    };
    at(&index, &["use.go:13 confirmed", "use.go:17 unconfirmed"], 4);
    let module = bench.write("far/go.mod", "module example.com/far\n");
    let far = bench.write("far/far.go", "package far\n\ntype Thing struct{}\n");
    bench.check(&mut index, &[module, far], "the repository has that module, which the build does not take from here");
    at(&index, &["use.go:13 confirmed", "use.go:14 unconfirmed", "use.go:15 unconfirmed", "use.go:17 unconfirmed"], 2);
}

/// The same in Java, where a type of a package the repository does not have is from outside.
#[test]
fn java_calls_on_what_is_from_outside_are_counted_and_not_listed() {
    let mut bench = Bench::new("outside-java");
    bench.write("lib/Line.java", "package lib;\npublic class Line { public void add(int x) {} }\n");
    bench.write(
        "app/Use.java",
        "package app;\nimport far.Box;\nimport java.util.List;\nimport lib.Line;\nclass Use extends Box {\n    void run(Line line, Box box, List<Integer> list, Use use) {\n        \
         line.add(1);\n        box.add(2);\n        list.add(3);\n        use.add(4);\n        box.line().add(5);\n    }\n}\n",
    );
    let mut index = bench.open();
    let at = |index: &Index, wanted: &[&str], outside: u64| {
        assert_eq!((callers_of(index, "add", "lib/Line.java"), outside_calls(index, "add", "lib/Line.java")), (wanted.iter().map(|line| line.to_string()).collect(), outside));
    };
    at(&index, &["app/Use.java:7 confirmed", "app/Use.java:11 unconfirmed"], 3);
    let far = bench.write("far/Box.java", "package far;\npublic class Box extends Missing { }\n");
    bench.check(&mut index, &[far], "the repository has that type, below one that is not here");
    at(&index, &["app/Use.java:7 confirmed", "app/Use.java:11 unconfirmed"], 3);
}

/// The same in Rust. Only what `Cargo.toml` says is another crate is from outside, and a trait of the repository may give its methods to any type.
#[test]
fn rust_calls_on_what_is_from_outside_are_counted_and_not_listed() {
    let mut bench = Bench::new("outside-rust");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\n";
    bench.write("Cargo.toml", &format!("{manifest}bytes = \"1\"\n"));
    bench.write("src/lib.rs", "mod line;\nmod run;\nmod more;\n");
    bench.write("src/more.rs", "\n");
    bench.write("src/line.rs", "pub struct Line;\nimpl Line {\n    pub fn push(&mut self, n: u8) {}\n    pub fn new() -> Line { Line }\n}\n");
    bench.write(
        "src/run.rs",
        "use crate::line::Line;\nuse bytes::BytesMut;\nfn run(line: &mut Line, vec: &mut Vec<u8>, bytes: &mut BytesMut, held: &mut bytes::Held<Line>, other: &mut Other) {\n    \
         line.push(1);\n    vec.push(2);\n    bytes.push(3);\n    held.get().push(4);\n    other.push(5);\n    let more = BytesMut::new();\n    let own = Line::new();\n}\n",
    );
    let mut index = bench.open();
    let at = |index: &Index, wanted: &[&str], outside: u64| {
        assert_eq!((callers_of(index, "push", "src/line.rs"), outside_calls(index, "push", "src/line.rs")), (wanted.iter().map(|line| line.to_string()).collect(), outside));
    };
    at(&index, &["src/run.rs:4 confirmed", "src/run.rs:7 unconfirmed", "src/run.rs:8 unconfirmed"], 2);
    assert_eq!((callers_of(&index, "new", "src/line.rs"), outside_calls(&index, "new", "src/line.rs")), (vec!["src/run.rs:10 confirmed".to_string()], 1));
    let more = bench.write("src/more.rs", "pub trait Pushes { fn push(&mut self, n: u8); }\n");
    bench.check(&mut index, &[more.clone()], "a trait may give the method to a type of another crate");
    at(&index, &["src/run.rs:4 confirmed", "src/run.rs:6 unconfirmed", "src/run.rs:7 unconfirmed", "src/run.rs:8 unconfirmed"], 1);
    bench.write("src/more.rs", "\n");
    bench.check(&mut index, &[more], "the trait is gone");
    at(&index, &["src/run.rs:4 confirmed", "src/run.rs:7 unconfirmed", "src/run.rs:8 unconfirmed"], 2);
    bench.write("Cargo.toml", manifest);
    let manifest = bench.repo.join("Cargo.toml");
    bench.check(&mut index, &[manifest], "no dependency says what the crate is");
    at(&index, &["src/run.rs:4 confirmed", "src/run.rs:6 unconfirmed", "src/run.rs:7 unconfirmed", "src/run.rs:8 unconfirmed"], 1);
}

/// The same in Python: what `rules/python-library.txt` lists, and modules no file or folder here is named like.
#[test]
fn python_calls_on_what_is_from_outside_are_counted_and_not_listed() {
    let mut bench = Bench::new("outside-python");
    bench.write("lib/line.py", "class Line:\n    def append(self, x): ...\n");
    bench.write(
        "app/use.py",
        "import far\nimport near.deep as near\nfrom far import sub\nfrom .gone import here\nfrom lib.line import Line\n\n\ndef run(line: Line, items: list, other, maybe: list | None):\n    \
         line.append(1)\n    far.append(2)\n    sub.deep.append(3)\n    items.append(4)\n    other.append(5)\n    far.make().append(6)\n    here.append(7)\n    near.append(8)\n    maybe.append(9)\n",
    );
    bench.write("tools/near/other.py", "");
    let mut index = bench.open();
    let at = |index: &Index, wanted: &[&str], outside: u64| {
        let mut all = vec!["app/use.py:9 confirmed".to_string()];
        all.extend(wanted.iter().map(|line| format!("app/use.py:{line} unconfirmed")));
        assert_eq!((callers_of(index, "append", "lib/line.py"), outside_calls(index, "append", "lib/line.py")), (all, outside));
    };
    at(&index, &["13", "14", "15", "16"], 4);
    let far = bench.write("tools/scripts/far.py", "def other(): ...\n");
    bench.check(&mut index, &[far.clone()], "a script here is named like the module");
    at(&index, &["10", "11", "13", "14", "15", "16"], 2);
    fs::remove_file(&far).unwrap();
    bench.check(&mut index, &[far], "it is gone");
    at(&index, &["13", "14", "15", "16"], 4);
}

/// The measurement (`measure/calls.sh`) extracts confirmed calls all at once and compares them with the compiler's answer. If the extract differs from the query's answer, the measurement measures the wrong thing.
#[test]
fn confirmed_calls_extracted_at_once_equal_the_confirmed_calls_the_query_answers() {
    let bench = Bench::new("confirmed");
    bench.write(
        "lib/util.ts",
        "export function work() { return helper(); }\nfunction helper() { return 1; }\n\
         export default function main() { return work(); }\n\
         export class Box { run() { return this.stop(); } stop() { return work(); } static make() { return new Box(); } }\n\
         export const made = helper;\nexport const tools = { cut() { return made(); } };\n",
    );
    bench.write("lib/index.ts", "export * from './util';\nexport { work as job, default as entry } from './util';\n");
    bench.write(
        "app/main.ts",
        "import first, { work, Box, tools as kit } from '../lib/util';\nimport { job, entry, helper, made } from '../lib';\n\
         import * as lib from '../lib';\n\
         export function go() { work(); job(); entry(); first(); new Box().run(); helper(); made(); }\n\
         export function members(box: Box) { lib.job(); lib.rest(); Box.make(); Box.run(); kit.cut(); box.stop(); new lib.Box(); }\n\
         function shadow(work: () => void, lib: any) { work(); lib.job(); }\n\
         function inner() { const job = () => 1; job(); shadow(job); }\n",
    );
    let index = bench.open();
    let dumped = confirmed_edges(&index);

    assert_eq!(
        dumped,
        [
            // An imported name, a name re-exported under another name, a name imported as default, and the variable made holding a value.
            // The unexported helper and the parameter work are not linked. A member of an instance made on the spot (new Box().run()) is linked.
            edge("app/main.ts", 4, "lib/util.ts", "Box"),
            edge("app/main.ts", 4, "lib/util.ts", "made"),
            edge("app/main.ts", 4, "lib/util.ts", "main"),
            edge("app/main.ts", 4, "lib/util.ts", "run"),
            edge("app/main.ts", 4, "lib/util.ts", "work"),
            // Calls through a namespace-imported name, and members of an imported class and object.
            // A call through the parameter box with a declared type (box.stop()) links to that type's member.
            // The missing name lib.rest, the instance method Box.run called by class name, and calls through the parameter lib of type any are not linked.
            edge("app/main.ts", 5, "lib/util.ts", "Box"),
            edge("app/main.ts", 5, "lib/util.ts", "cut"),
            edge("app/main.ts", 5, "lib/util.ts", "make"),
            edge("app/main.ts", 5, "lib/util.ts", "stop"),
            edge("app/main.ts", 5, "lib/util.ts", "work"),
            edge("app/main.ts", 7, "app/main.ts", "job"),
            edge("app/main.ts", 7, "app/main.ts", "shadow"),
            edge("lib/util.ts", 1, "lib/util.ts", "helper"),
            edge("lib/util.ts", 3, "lib/util.ts", "work"),
            // Calls through this link to that class's members.
            edge("lib/util.ts", 4, "lib/util.ts", "Box"),
            edge("lib/util.ts", 4, "lib/util.ts", "stop"),
            edge("lib/util.ts", 4, "lib/util.ts", "work"),
            edge("lib/util.ts", 6, "lib/util.ts", "made"),
        ]
    );

    // A call whose receiver was decided is not answered as an unconfirmed call of another definition that only shares the name.
    bench.write("app/other.ts", "export const tools = { cut() {} };\nexport function job() {}\nexport class Box { stop() {} }\n");
    let mut index = bench.open();
    index.sync(Scan::Everything).unwrap();
    // kit.cut() resolved to cut in lib/util.ts, lib.job() to work, and box.stop() to stop of Box in lib/util.ts.
    // Only lib.job() through the parameter of type any is unconfirmed.
    assert_eq!(callers_of(&index, "cut", "app/other.ts"), Vec::<String>::new());
    assert_eq!(callers_of(&index, "job", "app/other.ts"), ["app/main.ts:6 unconfirmed"]);
    assert_eq!(callers_of(&index, "stop", "app/other.ts"), Vec::<String>::new());
}

/// When the receiver's type is written in the source, the member is looked up in that type and its ancestors and confirmed.
#[test]
fn following_declared_types_links_through_to_members() {
    let bench = Bench::new("typed");
    bench.write(
        "lib/base.ts",
        "export class Base { shared() {} hidden() {} }\n\
         export interface Wide { open(): void }\n\
         export interface Port extends Wide { send(): void }\n",
    );
    bench.write(
        "lib/repo.ts",
        "import { Base } from './base';\n\
         export class Repo extends Base { find() {} hidden = 1; static pool: Repo; }\n\
         export const client = new Repo();\n\
         export default new Repo();\n",
    );
    bench.write("lib/index.ts", "export { Repo as Store, client } from './repo';\n");
    bench.write(
        "app/service.ts",
        "import main from '../lib/repo';\nimport { Store, client } from '../lib';\nimport { Base, type Port } from '../lib/base';\n\
         export class Service extends Base {\n\
           constructor(private repo: Store, plain: Store) { super(); plain.find(); }\n\
           run(port: Port, loose: any, Made: any) {\n\
             this.shared(); super.shared(); this.repo.find(); this.repo.shared();\n\
             port.send(); port.open(); client.find(); main.shared(); new Store().find();\n\
             this.repo.hidden(); this.pool.find(); loose.find(); new Made().find();\n\
             const made = new Store(); made.find(); function inner(made: Port) { made.send(); made.find(); }\n\
           }\n\
           find() {}\n\
         }\n",
    );
    // The ancestor is in another file. The type name of property repo (Store) is resolved in the file declaring the property.
    bench.write(
        "app/child.ts",
        "import { Service } from './service';\n\
         export class Child extends Service { go(self: Child) { this.repo.find(); this.run(); self.shared(); } }\n",
    );
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            // Properties and methods the ancestor (Service) declares, and a method of the ancestor's ancestor (Base).
            edge("app/child.ts", 2, "app/service.ts", "run"),
            edge("app/child.ts", 2, "lib/base.ts", "shared"),
            edge("app/child.ts", 2, "lib/repo.ts", "find"),
            // super() called in a constructor is not a call. The parameter plain with a declared type links to that type's member.
            edge("app/service.ts", 5, "lib/repo.ts", "find"),
            // A member of this missing from this class is looked up in ancestors. super is an ancestor too.
            // this.repo is a constructor parameter property whose type is Repo, re-exported under another name. shared, missing from Repo, is looked up in Repo's ancestors.
            // this.repo.find() is find of the property's type (Repo), not this class's find.
            edge("app/service.ts", 7, "lib/base.ts", "shared"),
            edge("app/service.ts", 7, "lib/repo.ts", "find"),
            // Methods of an interface and of its ancestor interface, imported variables (a value assigned with new, export default new), and an instance made on the spot.
            edge("app/service.ts", 8, "lib/base.ts", "open"),
            edge("app/service.ts", 8, "lib/base.ts", "send"),
            edge("app/service.ts", 8, "lib/base.ts", "shared"),
            edge("app/service.ts", 8, "lib/repo.ts", "Repo"),
            edge("app/service.ts", 8, "lib/repo.ts", "find"),
            // Line 9 is not linked. When Repo declares a property of the same name (hidden), the walk does not go up to the ancestor's method.
            // A static property (pool), a parameter of type any (loose), and a class held in a parameter (new Made()) are not linked either.
            // A variable in a function has the type of the value assigned with new. A name bound again in an inner scope follows the inner type. find, missing from Port, is not linked.
            edge("app/service.ts", 10, "lib/base.ts", "send"),
            edge("app/service.ts", 10, "lib/repo.ts", "Repo"),
            edge("app/service.ts", 10, "lib/repo.ts", "find"),
            edge("lib/repo.ts", 3, "lib/repo.ts", "Repo"),
            edge("lib/repo.ts", 4, "lib/repo.ts", "Repo"),
        ]
    );

    // A call resolved by following types is not answered as an unconfirmed call of another definition that only shares the name. Only unresolved calls are unconfirmed.
    bench.write("app/other.ts", "export class Other { find() {} hidden() {} shared() {} }\n");
    let mut index = bench.open();
    index.sync(Scan::Everything).unwrap();
    assert_eq!(callers_of(&index, "shared", "app/other.ts"), Vec::<String>::new());
    assert_eq!(callers_of(&index, "find", "app/other.ts"), ["app/service.ts:9 unconfirmed", "app/service.ts:10 unconfirmed"]);
    assert_eq!(callers_of(&index, "hidden", "app/other.ts"), ["app/service.ts:9 unconfirmed"]);
}

/// A static member a class lacks is looked up in its ancestors' static members: on the class name, imported or not, and on this inside a static member.
/// Instance members of the same name neither answer nor stop the climb, and calls on instances do not reach static members.
#[test]
fn static_members_are_looked_up_in_the_ancestors_of_the_class_called_on() {
    let mut bench = Bench::new("statics");
    bench.write("lib/base.ts", "export class Model { static create() {} static find() {} hide() {} }\n");
    bench.write(
        "lib/mid.ts",
        "import { Model } from './base';\nexport class Paranoid extends Model { static find() {} create() {} }\nexport class Plain { static create() {} }\n",
    );
    bench.write(
        "app/doc.ts",
        "import { Paranoid } from '../lib/mid';\n\
         export class Doc extends Paranoid {\n\
           static make() { this.create(); this.find(); this.hide(); }\n\
           run() { this.create(); this.find(); }\n\
         }\n\
         class Local extends Doc {}\n\
         export function go(doc: Doc) { Local.create(); Doc.find(); Doc.hide(); doc.create(); }\n",
    );
    bench.write("app/use.ts", "import { Doc } from './doc';\nimport { Plain } from '../lib/mid';\nexport function use() { Doc.create(); Doc.find(); Doc.make(); Plain.find(); }\n");
    let mut index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            // this in a static member is the class: create comes from Model past Paranoid's instance create, find from the nearer Paranoid. hide is an instance method.
            edge("app/doc.ts", 3, "lib/base.ts", "create"),
            edge("app/doc.ts", 3, "lib/mid.ts", "find"),
            // this in an instance method is an instance: create is Paranoid's instance method, and the static find is not its member.
            edge("app/doc.ts", 4, "lib/mid.ts", "create"),
            // A class of this file (Local) climbs through Doc. Doc.hide() is not linked, and doc.create() on an instance is the instance method.
            edge("app/doc.ts", 7, "lib/base.ts", "create"),
            edge("app/doc.ts", 7, "lib/mid.ts", "create"),
            edge("app/doc.ts", 7, "lib/mid.ts", "find"),
            // An imported class climbs the same way. Its own static member links through the class. Plain has no ancestor holding find.
            edge("app/use.ts", 3, "app/doc.ts", "make"),
            edge("app/use.ts", 3, "lib/base.ts", "create"),
            edge("app/use.ts", 3, "lib/mid.ts", "find"),
        ]
    );
    // Removing the nearer static member moves the calls to the ancestor's.
    let mid = bench.write("lib/mid.ts", "import { Model } from './base';\nexport class Paranoid extends Model { create() {} }\nexport class Plain { static create() {} }\n");
    bench.check(&mut index, &[mid], "a static member removed from the middle class");
    // this.find() on an instance and Plain.find() stay unconfirmed.
    assert_eq!(callers_of(&index, "find", "lib/base.ts"), ["app/doc.ts:3 confirmed", "app/doc.ts:7 confirmed", "app/use.ts:3 confirmed", "app/doc.ts:4 unconfirmed", "app/use.ts:3 unconfirmed"]);
}

/// A getter with a written return type is a property of that type. A static property or getter is the class's: reached on the class name, also through a subclass, and not on instances.
#[test]
fn getters_and_static_properties_are_followed_through_their_written_types() {
    let mut bench = Bench::new("getters");
    bench.write("lib/client.ts", "export class Client { send() {} }\n");
    bench.write(
        "lib/store.ts",
        "import { Client } from './client';\n\
         export class Store {\n\
           static get shared(): Client { return new Client(); }\n\
           static pool: Client;\n\
           get client(): Client { return new Client(); }\n\
           get clients(): Client[] { return []; }\n\
           run() { this.client.send(); this.clients[0].send(); this.pool.send(); }\n\
         }\n\
         export class Child extends Store {}\n",
    );
    bench.write(
        "app/use.ts",
        "import { Store, Child } from '../lib/store';\n\
         export function use(store: Store) { Store.shared.send(); Child.pool.send(); store.client.send(); store.shared.send(); }\n",
    );
    let mut index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            // Static ones on the class name and on a subclass's name, and the instance getter. store.shared on an instance is not linked.
            edge("app/use.ts", 2, "lib/client.ts", "send"),
            edge("lib/store.ts", 3, "lib/client.ts", "Client"),
            edge("lib/store.ts", 5, "lib/client.ts", "Client"),
            // The getter and the element of an array getter. this.pool in an instance method is not the static property.
            edge("lib/store.ts", 7, "lib/client.ts", "send"),
        ]
    );
    assert_eq!(callers_of(&index, "send", "lib/client.ts"), ["app/use.ts:2 confirmed", "lib/store.ts:7 confirmed", "app/use.ts:2 unconfirmed", "lib/store.ts:7 unconfirmed"]);
    // Making the static property an instance one moves Child.pool off it.
    let store = bench.write(
        "lib/store.ts",
        "import { Client } from './client';\nexport class Store {\n  pool: Client;\n  get client(): Client { return new Client(); }\n}\nexport class Child extends Store {}\n",
    );
    bench.check(&mut index, &[store], "a static property made an instance property");
    // Only store.client.send() stays confirmed; Store.shared, Child.pool and store.shared are unconfirmed calls on the same line.
    assert_eq!(callers_of(&index, "send", "lib/client.ts"), ["app/use.ts:2 confirmed", "app/use.ts:2 unconfirmed"]);
}

/// A method returning its class's type parameter returns, called through a subclass, the type argument the classes on the way pass in their extends clauses.
#[test]
fn a_type_parameter_returned_by_an_ancestor_is_filled_from_the_extends_clauses_climbed() {
    let mut bench = Bench::new("filled");
    bench.write("lib/model.ts", "export class Model { save() {} }\nexport class Doc extends Model { publish() {} }\n");
    let store = "import { Model } from './model';\n\
                 export abstract class Store<T extends Model> {\n\
                   get(id: string): T | undefined { return undefined; }\n\
                   add = (item: T): T => item;\n\
                   pick<T>(id: string): T { return undefined as any; }\n\
                 }\n";
    bench.write("lib/store.ts", &format!("{store}export abstract class Indexed<T extends Model, K = string> extends Store<T> {{}}\n"));
    bench.write(
        "app/docs.ts",
        "import { Indexed, Store } from '../lib/store';\nimport { Doc, Model } from '../lib/model';\n\
         export class Docs extends Indexed<Doc> {}\nexport class Models extends Store<Model> {}\n\
         export function use(docs: Docs, models: Models, store: Store<Doc>) {\n\
           const d = docs.get('a'); d.publish();\n\
           docs.add(new Doc()).save();\n\
           docs.pick('x').publish(); models.get('m').save(); store.get('s').publish();\n\
         }\n",
    );
    let mut index = bench.open();
    let at = |index: &Index, name: &str, file: &str| callers_of(index, name, file).into_iter().filter(|caller| caller.ends_with(" confirmed")).collect::<Vec<_>>();
    // Docs passes Doc to Indexed, which passes its own T on to Store. Models passes Model straight to Store, and the parameter store writes Doc itself.
    // Nothing says what pick's own type parameter is.
    assert_eq!(at(&index, "publish", "lib/model.ts"), ["app/docs.ts:6 confirmed", "app/docs.ts:8 confirmed"]);
    assert_eq!(at(&index, "save", "lib/model.ts"), ["app/docs.ts:7 confirmed", "app/docs.ts:8 confirmed"]);
    // Indexed now passes its second parameter, which Docs does not give.
    let edited = bench.write("lib/store.ts", &format!("{store}export abstract class Indexed<K, T extends Model = Model> extends Store<T> {{}}\n"));
    bench.check(&mut index, &[edited], "the type argument an intermediate class passes changed");
    assert_eq!(at(&index, "publish", "lib/model.ts"), ["app/docs.ts:8 confirmed"]);
    assert_eq!(at(&index, "save", "lib/model.ts"), ["app/docs.ts:7 confirmed", "app/docs.ts:8 confirmed"]);
}

/// A member called on a type alias naming several types is the definition all of them find, and nothing once one of them finds another.
#[test]
fn a_member_of_a_type_alias_naming_several_types_is_linked_to_what_each_of_them_has() {
    let mut bench = Bench::new("either");
    bench.write("lib/ext.ts", "export class Ext { bind() {} }\n");
    let mark = |body: &str| format!("import {{ Ext }} from './ext';\nexport class Mark extends Ext {{ {body} }}\n");
    bench.write("lib/mark.ts", &mark(""));
    bench.write("lib/node.ts", "import { Ext } from './ext';\nexport class Node extends Ext {}\n");
    bench.write("lib/types.ts", "import { Ext } from './ext';\nimport { Mark } from './mark';\nimport { Node } from './node';\nexport type Any = Ext | Mark | Node | null;\n");
    bench.write("app/use.ts", "import type { Any } from '../lib/types';\nexport function use(x: Any) {\n  x.bind();\n}\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "bind", "lib/ext.ts"), ["app/use.ts:3 confirmed"]);
    let edited = bench.write("lib/mark.ts", &mark("bind() {}"));
    bench.check(&mut index, &[edited], "one of the types now writes the member itself");
    assert_eq!(callers_of(&index, "bind", "lib/ext.ts"), ["app/use.ts:3 confirmed"]);
    assert_eq!(callers_of(&index, "bind", "lib/mark.ts"), ["app/use.ts:3 confirmed"]);
    let edited = bench.write("lib/mark.ts", &mark(""));
    bench.check(&mut index, &[edited], "all types have the same member again");
    assert_eq!(callers_of(&index, "bind", "lib/ext.ts"), ["app/use.ts:3 confirmed"]);
    // A type the engine cannot follow joins the alias.
    let edited = bench.write("lib/types.ts", "import { Ext } from './ext';\nimport { Mark } from './mark';\nexport type Any = Ext | Mark | string;\n");
    bench.check(&mut index, &[edited], "the alias names a type not read");
    assert_eq!(callers_of(&index, "bind", "lib/ext.ts"), ["app/use.ts:3 unconfirmed"]);
}

/// An imported top-level variable holding a call's value is followed through that call: the type it was called on, its properties, and what the method returns.
#[test]
fn an_imported_variable_made_by_a_call_is_followed_through_that_call() {
    let mut bench = Bench::new("held");
    bench.write("lib/model.ts", "export class Model { save() {} }\nexport class Doc extends Model { publish() {} }\n");
    let maker = |returns: &str| {
        format!(
            "import {{ Doc, Model }} from './model';\n\
             export class Maker {{ make(): {returns} {{ return new Doc(); }} get inner(): Maker {{ return this; }} }}\n"
        )
    };
    bench.write("lib/maker.ts", &maker("Doc"));
    // One variable made in the file declaring the class, two made from an imported one.
    bench.write(
        "lib/held.ts",
        "import { Maker } from './maker';\nconst maker = new Maker();\nexport const made = maker.make();\nexport const deep = maker.inner.make();\n",
    );
    bench.write("app/use.ts", "import { made, deep } from '../lib/held';\nexport function use() { made.publish(); deep.save(); }\n");
    let mut index = bench.open();
    let at = |index: &Index, name: &str| callers_of(index, name, "lib/model.ts");
    assert_eq!(at(&index, "publish"), ["app/use.ts:2 confirmed"]);
    assert_eq!(at(&index, "save"), ["app/use.ts:2 confirmed"]);
    // The method now returns Model, which has save and no publish. No call is named make, so widening goes by the path through make().
    let edited = bench.write("lib/maker.ts", &maker("Model"));
    bench.check(&mut index, &[edited], "the return type of the method that made the variable's value changed");
    assert_eq!(at(&index, "publish"), ["app/use.ts:2 unconfirmed"]);
    assert_eq!(at(&index, "save"), ["app/use.ts:2 confirmed"]);
    // The returned type itself loses save.
    let model = bench.write("lib/model.ts", "export class Model {}\nexport class Doc extends Model { publish() {} save() {} }\n");
    bench.check(&mut index, &[model], "the returned type lost the member");
    assert_eq!(callers_of(&index, "save", "lib/model.ts"), ["app/use.ts:2 unconfirmed"]);
}

/// A property written as a name alone in an exported object (`const factory = { ...common, asset }`) is called as what that name is, through the object and through an object spreading it.
#[test]
fn a_property_written_as_a_name_in_an_exported_object_links_to_what_the_name_is() {
    let mut bench = Bench::new("named-members");
    bench.write("lib/tag.ts", "export const tag = () => 1;\n");
    let common = |tail: &str| format!("import {{ tag }} from './tag';\nconst asset = () => 1;\nfunction user() {{}}\nclass Rng {{ next() {{}} }}\nconst rng = new Rng();\nexport const factory = {{ asset, user, tag, rng{tail} }};\n");
    bench.write("lib/common.ts", &common(""));
    bench.write("lib/unit.ts", "import { factory as common } from './common';\nconst user = () => 2;\nexport const factory = { ...common, user };\n");
    bench.write("app/a.ts", "import { factory } from '../lib/common';\nexport function a() {\n factory.asset();\n factory.user();\n factory.tag();\n factory.rng.next();\n}\n");
    bench.write("app/b.ts", "import { factory } from '../lib/unit';\nexport function b() {\n factory.asset();\n factory.user();\n}\n");
    let mut index = bench.open();
    let at = |index: &Index, name: &str, file: &str| callers_of(index, name, file);
    assert_eq!(at(&index, "asset", "lib/common.ts"), ["app/a.ts:3 confirmed", "app/b.ts:3 confirmed"]);
    assert_eq!(at(&index, "user", "lib/common.ts"), ["app/a.ts:4 confirmed"], "unit.ts writes its own user after the spread");
    assert_eq!(at(&index, "user", "lib/unit.ts"), ["app/b.ts:4 confirmed"]);
    assert_eq!(at(&index, "tag", "lib/tag.ts"), ["app/a.ts:5 confirmed"]);
    assert_eq!(at(&index, "next", "lib/common.ts"), ["app/a.ts:6 confirmed"]);
    // A value spread after a property may overwrite it.
    let edited = bench.write("lib/common.ts", &common(", ...other()"));
    bench.check(&mut index, &[edited], "a spread now follows the properties");
    assert_eq!(at(&index, "asset", "lib/common.ts"), ["app/a.ts:3 unconfirmed", "app/b.ts:3 unconfirmed"]);
    // The name leaves the file while the object still writes it.
    let edited = bench.write("lib/common.ts", &common("").replace("const asset = () => 1;\n", ""));
    bench.check(&mut index, &[edited], "the definition of the name is gone");
    assert_eq!(at(&index, "user", "lib/common.ts"), ["app/a.ts:4 confirmed"]);
}

/// A function that only returns the value of a call its own file cannot settle gives that call's value, and one returning a call on an instance of a class of the file gives that method's type.
#[test]
fn a_function_returning_an_imported_functions_value_is_followed_to_it() {
    let mut bench = Bench::new("relayed");
    let made = |of: &str| {
        format!(
            "export class Context {{ user() {{}} }}\nexport class Other {{}}\nexport const make = () => {{ const ctx = new {of}(); return {{ ctx }}; }};\n\
             export class Builder {{ static of() {{ return new Builder().add(); }} static two() {{ return new Builder().add().add(); }} add() {{ return this; }} done() {{}} }}\n"
        )
    };
    bench.write("lib/made.ts", &made("Context"));
    bench.write(
        "app/a.ts",
        "import { make, Builder } from '../lib/made';\nconst setup = () => { return make(); };\nconst again = () => setup();\nexport function a() {\n const { ctx } = setup();\n ctx.user();\n again().ctx.user();\n Builder.of().done();\n Builder.two().done();\n}\n",
    );
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "user", "lib/made.ts"), ["app/a.ts:6 confirmed", "app/a.ts:7 confirmed"]);
    assert_eq!(callers_of(&index, "done", "lib/made.ts"), ["app/a.ts:8 confirmed", "app/a.ts:9 confirmed"]);
    let edited = bench.write("lib/made.ts", &made("Other"));
    bench.check(&mut index, &[edited], "the returned object holds another class");
    assert_eq!(callers_of(&index, "user", "lib/made.ts"), ["app/a.ts:6 unconfirmed", "app/a.ts:7 unconfirmed"]);
}

/// An interface at a file's top level and a class of its name there are one type, so the class's members are followed. An interface of that name inside a function is another type.
#[test]
fn a_class_merged_with_an_interface_of_its_name_is_followed() {
    let mut bench = Bench::new("merged");
    let router = "export class Router { use() { return this; } get() {} }\n";
    bench.write("lib/router.ts", &format!("export interface Router {{ (req: string): void }}\n{router}"));
    bench.write("app/a.ts", "import { Router } from '../lib/router';\nexport function a(router: Router) {\n router.get();\n new Router().use().get();\n}\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "get", "lib/router.ts"), ["app/a.ts:3 confirmed", "app/a.ts:4 confirmed"]);
    let edited = bench.write("lib/router.ts", &format!("export function f() {{ interface Router {{ a: string }} return {{}} as Router; }}\n{router}"));
    bench.check(&mut index, &[edited], "the interface moved into a function");
    assert_eq!(callers_of(&index, "get", "lib/router.ts"), ["app/a.ts:3 confirmed", "app/a.ts:4 confirmed"]);
}

/// A function returning its own type parameter returns the type argument the call writes. Without one it returns the parameter's default type or bound, unless a parameter's type names it (then an argument sets it).
#[test]
fn a_function_returning_its_own_type_parameter_returns_what_the_call_or_the_default_says() {
    let mut bench = Bench::new("spare");
    let lib = |spare: &str| {
        format!(
            "export interface App {{ listen(): void }}\nexport interface Special extends App {{ special(): void }}\nexport interface Other {{ other(): void }}\n\
             export class Module {{\n app<T extends App = {spare}>(name?: string): T {{ return null as any; }}\n async bound<T extends App>(): Promise<T> {{ return null as any; }}\n\
             \x20of<T extends App = App>(from: {{ value: T }}): T {{ return from.value; }}\n second<A, T extends App = App>(): T {{ return null as any; }}\n point<T>(name: string): Point<T> {{ return null as any; }}\n}}\n\
             export class Point<T> {{ handle(of: T) {{}} }}\nexport const point = new Module().point<string>('a');\n"
        )
    };
    bench.write("lib/app.ts", &lib("App"));
    bench.write(
        "app/a.ts",
        "import { Module, Special, point } from '../lib/app';\nexport async function a(module: Module, from: any) {\n module.app().listen();\n (await module.bound()).listen();\n module.app<Special>().special();\n\
         \x20module.of(from).listen();\n module.second<string, Special>().listen();\n module.app<{ listen(): void }>().listen();\n point.handle('a');\n}\n",
    );
    let mut index = bench.open();
    // Line 8 calls the method its type argument writes there.
    assert_eq!(callers_of(&index, "listen", "lib/app.ts"), ["app/a.ts:3 confirmed", "app/a.ts:4 confirmed", "app/a.ts:7 confirmed", "app/a.ts:6 unconfirmed"]);
    assert_eq!(callers_of(&index, "special", "lib/app.ts"), ["app/a.ts:5 confirmed"]);
    // A type argument written to a function that returns a type of its own changes nothing.
    assert_eq!(callers_of(&index, "handle", "lib/app.ts"), ["app/a.ts:9 confirmed"]);
    let edited = bench.write("lib/app.ts", &lib("Other"));
    bench.check(&mut index, &[edited], "the default type changed");
    assert_eq!(callers_of(&index, "listen", "lib/app.ts"), ["app/a.ts:4 confirmed", "app/a.ts:7 confirmed", "app/a.ts:3 unconfirmed", "app/a.ts:6 unconfirmed"]);
}

/// A Python file in the same index does not make a type parameter bound by an interface with ancestors a Python type variable: the call on the value still links.
#[test]
fn a_type_parameter_bound_by_an_interface_with_ancestors_is_followed_next_to_python_files() {
    let bench = Bench::new("spare_next_to_python");
    bench.write("lib/app.ts", "export interface Base { close(): void }\nexport interface App extends Base { listen(): void }\nexport class Module {\n app<T extends App = App>(name?: string): T { return null as any; }\n}\n");
    bench.write("app/a.ts", "import { Module } from '../lib/app';\nexport function a(module: Module) {\n module.app().listen();\n}\n");
    bench.write("tools/a.py", "class A:\n    def go(self):\n        return self\n\ndef a():\n    A().go()\n");
    let index = bench.open();
    assert_eq!(callers_of(&index, "listen", "lib/app.ts"), ["app/a.ts:3 confirmed"]);
}

/// Overloads returning different types are told apart by the fewest arguments they need: a call giving no more than that means one of those needing no more, and is followed when they agree.
#[test]
fn a_call_with_the_fewest_arguments_picks_the_overloads_that_need_no_more() {
    let mut bench = Bench::new("fewest");
    let lib = |second: &str| {
        format!(
            "import {{ Other }} from './other';\nexport interface App {{ listen(): void }}\nexport interface Special extends App {{ special(): void }}\ntype From<A> = A extends {{ app: infer X }} ? X : Other;\n\
             export class Factory {{\n create<A extends object, T extends App = From<A>>(module: string, {second}: A): Promise<T>;\n create<T extends App = App>(module: string, options?: object): Promise<T>;\n\
             \x20async create(module: string, options?: object): Promise<any> {{}}\n}}\nexport const factory = new Factory();\n"
        )
    };
    bench.write("lib/other.ts", "export interface Other { listen(): void }\n");
    bench.write("lib/factory.ts", &lib("adapter"));
    bench.write(
        "app/a.ts",
        "import { factory, Special } from '../lib/factory';\nexport async function a(rest: [string, object]) {\n const one = await factory.create('m');\n one.listen();\n const two = await factory.create('m', {});\n two.listen();\n\
         \x20const written = await factory.create<Special>('m');\n written.special();\n const spread = await factory.create(...rest);\n spread.listen();\n}\n",
    );
    let mut index = bench.open();
    // How many arguments a spread gives is not read, so line 10 may call either overload.
    assert_eq!(callers_of(&index, "listen", "lib/factory.ts"), ["app/a.ts:4 confirmed", "app/a.ts:10 unconfirmed"]);
    assert_eq!(callers_of(&index, "listen", "lib/other.ts"), ["app/a.ts:6 confirmed", "app/a.ts:10 unconfirmed"]);
    assert_eq!(callers_of(&index, "special", "lib/factory.ts"), ["app/a.ts:8 confirmed"]);
    let edited = bench.write("lib/factory.ts", &lib("adapter?"));
    bench.check(&mut index, &[edited], "the first overload needs one argument too");
    assert_eq!(callers_of(&index, "listen", "lib/factory.ts"), ["app/a.ts:10 unconfirmed"]);
    assert_eq!(callers_of(&index, "listen", "lib/other.ts"), ["app/a.ts:4 confirmed", "app/a.ts:6 confirmed", "app/a.ts:10 unconfirmed"]);
    assert_eq!(callers_of(&index, "special", "lib/factory.ts"), ["app/a.ts:8 unconfirmed"]);
}

/// A method written in an object a function returns is a member of that function's value, called from another file too. One that a spread after it may overwrite is not.
#[test]
fn a_method_written_in_a_returned_object_is_followed_from_another_file() {
    let mut bench = Bench::new("returned_own");
    let lib = |rest: &str| format!("export function makeBuffer(rest: {{ push: number }}) {{\n return {{ push(item: string) {{}}, read: () => 1{rest} }};\n}}\n\
             export const typed: Outside = () => {{\n return {{ close() {{}} }};\n}};\n");
    bench.write("lib/buffer.ts", &lib(""));
    bench.write("app/a.ts", "import { makeBuffer, typed } from '../lib/buffer';\nexport function a() {\n const buffer = makeBuffer({ push: 1 });\n buffer.push('a');\n buffer.read();\n typed().close();\n}\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "push", "lib/buffer.ts"), ["app/a.ts:4 confirmed"]);
    assert_eq!(callers_of(&index, "read", "lib/buffer.ts"), ["app/a.ts:5 confirmed"]);
    // The type written on the variable holding the function comes first.
    assert_eq!(callers_of(&index, "close", "lib/buffer.ts"), ["app/a.ts:6 unconfirmed"]);
    let edited = bench.write("lib/buffer.ts", &lib(", ...rest"));
    bench.check(&mut index, &[edited], "a spread that has the property follows the methods");
    assert_eq!(callers_of(&index, "push", "lib/buffer.ts"), ["app/a.ts:4 unconfirmed"]);
}

/// Fields and methods with private names (`#user`) are read like the others.
#[test]
fn private_names_are_followed_like_other_members() {
    let mut bench = Bench::new("private_names");
    let lib = |method: &str| format!("export class User {{ {method}() {{}} }}\n");
    bench.write("lib/user.ts", &lib("build"));
    bench.write(
        "app/a.ts",
        "import { User } from '../lib/user';\nexport class Key {\n #user!: User;\n #users: User[] = [];\n #made = new User();\n a() {\n  this.#user.build();\n  this.#users[0].build();\n  this.#made.build();\n }\n}\n",
    );
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "build", "lib/user.ts"), ["app/a.ts:7 confirmed", "app/a.ts:8 confirmed", "app/a.ts:9 confirmed"]);
    let edited = bench.write("lib/user.ts", &lib("other"));
    bench.check(&mut index, &[edited], "the member is gone");
}

/// A function returning `InstanceType<T>` of its first argument, given a class name, returns an instance of that class. Only that written form with only a class name: not another type parameter defaulting to it, not a wrapper
/// around it, not a later parameter, and not a name that may hold any class.
#[test]
fn a_function_returning_an_instance_of_the_class_it_is_given_is_followed_to_that_class() {
    let mut bench = Bench::new("instance");
    let repo = "export class Repo { repo = 1; find() {} }\nexport class Other { other = 1; find() {} }\n";
    bench.write("lib/repo.ts", repo);
    bench.write("lib/held.ts", "import { Repo, Other } from './repo';\nexport const Picked = Math.random() ? Repo : Other;\n");
    let context = |gives: &str| {
        format!(
            "export class Context {{\n get<T extends Ctor>(key: T): {gives} {{ return null as any; }}\n mock<T extends Ctor, R = Mocked<InstanceType<T>>>(key: T): R {{ return null as any; }}\n\
             \x20wrapped<T extends Ctor>(key: T): Mocked<InstanceType<T>> {{ return null as any; }}\n later<T extends Ctor>(name: string, key: T): InstanceType<T> {{ return null as any; }}\n plain(key: any) {{ return null as any; }}\n}}\n\
             export const build = <T extends Ctor>(key: T): InstanceType<T> => new key() as InstanceType<T>;\n"
        )
    };
    bench.write("lib/context.ts", &context("InstanceType<T>"));
    bench.write(
        "app/a.ts",
        "import { Context, build } from '../lib/context';\nimport { Repo } from '../lib/repo';\nimport { Picked } from '../lib/held';\nclass Own { own = 1; find() {} }\nexport function a(ctx: Context, given: any) {\n\
         \x20ctx.get(Repo).find();\n const repo = ctx.get(Repo);\n repo.find();\n build(Repo).find();\n ctx.get(Own).find();\n\
         \x20ctx.mock(Repo).find();\n ctx.wrapped(Repo).find();\n ctx.later('a', Repo).find();\n ctx.plain(Repo).find();\n ctx.get(given).find();\n ctx.get(Picked).find();\n const which = given ? Repo : Own;\n ctx.get(which).find();\n ctx.get(repo).find();\n}\n",
    );
    let mut index = bench.open();
    let left = [11, 12, 14, 15, 19];
    let rest = |lines: &[u32]| lines.iter().map(|line| format!("app/a.ts:{line} unconfirmed")).collect::<Vec<_>>();
    let confirmed = |lines: &[u32]| lines.iter().map(|line| format!("app/a.ts:{line} confirmed")).collect::<Vec<_>>();
    let found = |index: &Index, path: &str| callers_of(index, "find", path).into_iter().filter(|line| line.ends_with(" confirmed")).collect::<Vec<_>>();
    let all_of_them = confirmed(&[6, 8, 9, 13, 16, 18]);
    assert_eq!(found(&index, "lib/repo.ts"), all_of_them);
    assert_eq!(found(&index, "app/a.ts"), confirmed(&[10, 18]));
    let all = callers_of(&index, "find", "lib/repo.ts");
    assert!(rest(&left).iter().all(|line| all.contains(line)), "{all:?}");
    let edited = bench.write("lib/repo.ts", "class Base { base = 1; find() {} }\nexport const Repo = Base;\nexport class Other { other = 1; find() {} }\n");
    bench.check(&mut index, &[edited], "the name passed is a variable holding the class now");
    assert_eq!(found(&index, "lib/repo.ts"), all_of_them);
    let edited = [bench.write("lib/repo.ts", repo), bench.write("lib/context.ts", &context("Mocked<InstanceType<T>>"))];
    bench.check(&mut index, &edited, "the method returns a wrapper from outside now");
    assert_eq!(found(&index, "lib/repo.ts"), confirmed(&[9, 13]));
}

/// A field written `InstanceType<S>`, S being its class's own type parameter, is an instance of the class the code passes for S: `extends Context<typeof Repo>`, or the first argument of a function that makes the class with it.
#[test]
fn a_field_holding_an_instance_of_the_class_given_to_its_class_is_followed() {
    let mut bench = Bench::new("given");
    bench.write("lib/repo.ts", "export class Repo { find() {} }\n");
    bench.write("lib/other.ts", "export class Other { find() {} }\n");
    let context = |made: &str| {
        format!(
            "export const make = <S extends Ctor>(Service: S, other: any) => {{\n const ctx = new Context({made}, 1);\n return {{ sut: ctx.sut, ctx }};\n}};\n\
             export class Context<S extends Ctor = Ctor> {{\n sut: InstanceType<S>;\n held: Mocked<InstanceType<S>>;\n constructor(Service: S, size: number) {{}}\n user() {{}}\n}}\n"
        )
    };
    bench.write("lib/context.ts", &context("Service"));
    let app = |of: &str| {
        format!(
            "import {{ Context, make }} from '../lib/context';\nimport {{ Repo }} from '../lib/repo';\nimport {{ Other }} from '../lib/other';\nclass RepoContext extends Context<typeof {of}> {{}}\nconst setup = () => make({of}, {{}});\n\
             const own = () => {{ const ctx = new RepoContext(Repo, 1); return {{ sut: ctx.sut }}; }};\nexport function a(ctx: Context<any>, which: any) {{\n new RepoContext(Repo, 1).sut.find();\n const {{ sut, ctx: made }} = setup();\n sut.find();\n\
             \x20made.user();\n own().sut.find();\n ctx.sut.find();\n new RepoContext(Repo, 1).held.find();\n make(which, 1).sut.find();\n}}\n"
        )
    };
    bench.write("app/a.ts", &app("Repo"));
    let mut index = bench.open();
    let found = |index: &Index, path: &str| callers_of(index, "find", path).into_iter().filter(|line| line.ends_with(" confirmed")).collect::<Vec<_>>();
    assert_eq!(callers_of(&index, "user", "lib/context.ts"), ["app/a.ts:11 confirmed"]);
    let lines = ["app/a.ts:8 confirmed", "app/a.ts:10 confirmed", "app/a.ts:12 confirmed"];
    assert_eq!(found(&index, "lib/repo.ts"), lines);
    let edited = bench.write("lib/context.ts", &context("other"));
    bench.check(&mut index, &[edited], "the class is made with another argument");
    assert_eq!(found(&index, "lib/repo.ts"), ["app/a.ts:8 confirmed", "app/a.ts:12 confirmed"]);
    let edited = [bench.write("lib/context.ts", &context("Service")), bench.write("app/a.ts", &app("Other"))];
    bench.check(&mut index, &edited, "another class is given");
    assert_eq!(found(&index, "lib/repo.ts"), [""; 0]);
    assert_eq!(found(&index, "lib/other.ts"), lines);
}

/// `new (mix())()` is a Y when mix is written to return X<Y> and the interface X<T> has a construct signature making its T. A construct signature making something else, an interface without one,
/// and a return type that is not one name inside X say nothing about it.
#[test]
fn an_instance_of_a_class_a_function_returned_is_followed_to_the_type_the_class_makes() {
    let mut bench = Bench::new("mixin");
    let types = |makes: &str| {
        format!(
            "export interface Type<T = any> extends Function {{ new (...args: any[]): {makes}; }}\nexport interface Fixed<T> {{ new (): Other; }}\nexport interface Holder<T> {{ make(): T; }}\n\
             export interface Other {{ size(): number; }}\n"
        )
    };
    bench.write("lib/type.ts", &types("T"));
    bench.write("lib/hook.ts", "export interface Hook { run(): void; }\nexport interface Later { run(): void; }\n");
    let mix = |of: &str| {
        format!(
            "import {{ Type, Fixed, Holder }} from './type';\nimport {{ Hook, Later }} from './hook';\nexport function mix(name: string): Type<{of}> {{ return class {{}} as any; }}\n\
             export const arrow = (): Type<Hook> => null as any;\nexport function fixed(): Fixed<Hook> {{ return null as any; }}\nexport function holder(): Holder<Hook> {{ return null as any; }}\n\
             export function wrapped(): Type<Partial<Hook>> {{ return null as any; }}\nexport function own<T>(key: T): Type<T> {{ return null as any; }}\n"
        )
    };
    bench.write("lib/mix.ts", &mix("Hook"));
    bench.write(
        "app/a.ts",
        "import { mix, arrow, fixed, holder, wrapped, own } from '../lib/mix';\nexport function a() {\n const made = new (mix('a'))();\n made.run();\n new (mix('b'))().run();\n new (arrow())().run();\n\
         \x20new (fixed())().run();\n new (holder())().run();\n new (wrapped())().run();\n new (own(1))().run();\n mix('c').run();\n}\n",
    );
    let mut index = bench.open();
    let found = |index: &Index| callers_of(index, "run", "lib/hook.ts").into_iter().filter(|line| line.ends_with(" confirmed")).collect::<Vec<_>>();
    assert_eq!(found(&index), ["app/a.ts:4 confirmed", "app/a.ts:5 confirmed", "app/a.ts:6 confirmed", "app/a.ts:9 confirmed"]);
    let edited = bench.write("lib/type.ts", &types("Other"));
    bench.check(&mut index, &[edited], "the construct signature makes another type");
    assert_eq!(found(&index), [""; 0]);
    let edited = [bench.write("lib/type.ts", &types("T")), bench.write("lib/mix.ts", &mix("Missing"))];
    bench.check(&mut index, &edited, "the function returns a class of another type");
    assert_eq!(found(&index), ["app/a.ts:6 confirmed", "app/a.ts:9 confirmed"]);
}

/// A function of an object written in a property of an object a top-level variable holds is called through the path of properties. A value spread after the property, or after the function, may overwrite it, and a variable
/// with a written type has that type's members.
#[test]
fn a_function_in_a_nested_object_is_called_through_its_path() {
    let mut bench = Bench::new("nested-objects");
    let lib = |tail: &str| {
        format!(
            "const other = () => ({{ covered: 1, errors: 2, lost: 3 }});\nexport const factory = {{\n errors: {{\n  invalid: () => 1,\n  deep: {{ worst() {{}} }},\n }},\n lost: {{ covered() {{}}, ...other(), kept() {{}} }}{tail}\n}};\n\
             export const typed: Shape = {{ errors: {{ hidden() {{}} }} }};\n"
        )
    };
    bench.write("lib/factory.ts", &lib(""));
    bench.write(
        "app/a.ts",
        "import { factory, typed } from '../lib/factory';\nexport function a() {\n factory.errors.invalid();\n factory.errors.deep.worst();\n factory.lost.covered();\n factory.lost.kept();\n typed.errors.hidden();\n\
         \x20factory.invalid();\n factory.other.invalid();\n}\n",
    );
    let mut index = bench.open();
    let found = |index: &Index, name: &str| callers_of(index, name, "lib/factory.ts").into_iter().filter(|line| line.ends_with(" confirmed")).collect::<Vec<_>>();
    assert_eq!(found(&index, "invalid"), ["app/a.ts:3 confirmed"]);
    assert_eq!(found(&index, "worst"), ["app/a.ts:4 confirmed"]);
    assert_eq!(found(&index, "kept"), ["app/a.ts:6 confirmed"]);
    for name in ["covered", "hidden"] {
        assert_eq!(found(&index, name), [""; 0], "{name}");
    }
    let edited = bench.write("lib/factory.ts", &lib(", ...other()"));
    bench.check(&mut index, &[edited], "a value spread after the properties");
    for name in ["invalid", "worst", "kept"] {
        assert_eq!(found(&index, name), [""; 0], "{name}");
    }
    let edited = bench.write("lib/factory.ts", &lib("").replace(" errors: {", " faults: {"));
    bench.check(&mut index, &[edited], "the property has another name");
    assert_eq!(found(&index, "invalid"), [""; 0]);
    assert_eq!(found(&index, "kept"), ["app/a.ts:6 confirmed"]);
}

/// When the receiver is a value a function returned, the member is looked up in the return type of the definition the producing call linked to, and confirmed.
#[test]
fn python_imports_and_types_are_followed_through_to_members() {
    let bench = Bench::new("python");
    bench.write("pkg/__init__.py", "from .core import Engine\n");
    bench.write(
        "pkg/core.py",
        "class Conn:\n    def __enter__(self): return self\n    def execute(self): ...\n\
         class Engine:\n    def connect(self) -> Conn: ...\n",
    );
    bench.write("pkg/root.py", "class Root:\n    def both(self): ...\n    def root(self): ...\n");
    bench.write("pkg/left.py", "from .root import Root\nclass A(Root): ...\n");
    bench.write("pkg/right.py", "from .root import Root\nclass B(Root):\n    def both(self): ...\n");
    // ns has no __init__.py. It is still a package.
    bench.write("ns/tools.py", "def helper(): ...\n");
    bench.write("app/__init__.py", "");
    bench.write("app/util.py", "def lazy():\n    from pkg.core import Engine\n    Engine().connect()\n");
    bench.write(
        "app/main.py",
        "import pkg.core\nfrom pkg import Engine\nfrom pkg.left import A\nfrom pkg.right import B\nfrom ns import tools\nfrom . import util\n\
         class Both(A, B):\n    client_class = Engine\n    def setup(self):\n        self.engine = self.client_class()\n\
         \x20   def go(self):\n        self.both(); self.root()\n        self.engine.connect()\n\
         \x20       with self.engine.connect() as conn:\n            conn.execute()\n\
         def run(engine: Engine, conn: pkg.core.Conn):\n    engine.connect().execute()\n    conn.execute()\n    tools.helper()\n    util.lazy()\n    Both().go()\n",
    );
    // Each function defines a local class of the same name. Both the class call and calls on its direct instance resolve to that scope's class and method (D25).
    bench.write(
        "app/local.py",
        "def one():\n    class Box:\n        def open(self): ...\n    Box().open()\n\
         def two():\n    class Box:\n        def open(self): ...\n    Box().open()\n",
    );
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            edge("app/local.py", 4, "app/local.py", "Box"),
            edge("app/local.py", 4, "app/local.py", "open"),
            edge("app/local.py", 8, "app/local.py", "Box"),
            edge("app/local.py", 8, "app/local.py", "open"),
            // both is in Root and B. The parent order followed is Both, A, B, Root, so it is B's. Going depth first in written order would give Root, which is wrong.
            edge("app/main.py", 12, "pkg/right.py", "both"),
            edge("app/main.py", 12, "pkg/root.py", "root"),
            // The property engine is the value of calling a property holding a class (client_class). Engine is a name the package's __init__.py re-exports.
            edge("app/main.py", 13, "pkg/core.py", "connect"),
            edge("app/main.py", 14, "pkg/core.py", "connect"),
            // A name received with `with` is the value __enter__ returned.
            edge("app/main.py", 15, "pkg/core.py", "execute"),
            edge("app/main.py", 17, "pkg/core.py", "connect"),
            edge("app/main.py", 17, "pkg/core.py", "execute"),
            // A dotted type (pkg.core.Conn).
            edge("app/main.py", 18, "pkg/core.py", "execute"),
            // The name imported from a package is a submodule: a folder without __init__.py (ns) and one with it (app).
            edge("app/main.py", 19, "ns/tools.py", "helper"),
            edge("app/main.py", 20, "app/util.py", "lazy"),
            edge("app/main.py", 21, "app/main.py", "Both"),
            edge("app/main.py", 21, "app/main.py", "go"),
            // A name imported inside a function.
            edge("app/util.py", 3, "pkg/core.py", "Engine"),
            edge("app/util.py", 3, "pkg/core.py", "connect"),
        ]
    );
}

/// Each line of these files that calls something ends with what its calls link to: the definitions by holder and name, with their count where it is not one. The other lines link nothing.
#[test]
fn python_calls_link_to_what_their_lines_say() {
    macro_rules! files {
        ($($path:literal)*) => { [$(($path, include_str!(concat!("python/", $path)))),*] };
    }
    const FILES: &[(&str, &str)] = &files![
        "shapes.py" "use.py" "inferred.py" "exports.py" "exported.py" "picked.py" "named.py" "bound.py" "later.py" "later_used.py" "itself.py" "itself_used.py" "decorated.py" "made.py" "checked.py" "tables.py"
        "outer.py" "pkg/__init__.py" "pkg/inner.py" "pkg/mapper.py" "pkg/tools.py" "pkg/settings.py" "pkg/loose.py"
        "conftest.py" "fixed.py" "suite/conftest.py" "suite/test_given.py" "suite/deep/test_deep.py"
    ];
    let bench = Bench::new("python-lines");
    for (path, text) in FILES {
        bench.write(path, text);
    }
    let index = bench.open();
    let mut found: std::collections::BTreeMap<(String, usize), std::collections::BTreeMap<String, usize>> = Default::default();
    for (from, line, _, _, to, name, lines) in confirmed(index.db()).unwrap() {
        let holder: Option<String> = lines.and_then(|(first, _)| {
            let sql = "SELECT s.container FROM symbol s JOIN file f ON f.id = s.file WHERE f.path = ?1 AND s.name = ?2 AND s.line = ?3";
            index.db().query_row(sql, rusqlite::params![to, name, first], |row| row.get(0)).unwrap()
        });
        *found.entry((from, line)).or_default().entry(holder.map_or(String::new(), |holder| holder + ".") + &name).or_default() += 1;
    }
    for (path, text) in FILES {
        for (at, line) in text.lines().enumerate() {
            let links = found.remove(&(path.to_string(), at + 1)).unwrap_or_default();
            let links: Vec<String> = links.into_iter().map(|(name, count)| if count == 1 { name } else { format!("{name}*{count}") }).collect();
            assert_eq!(links.join(" "), line.split_once("#> ").map_or("", |(_, said)| said), "{path}:{}: {line}", at + 1);
        }
    }
}

#[test]
fn python_values_without_written_types_are_followed_through_what_gives_them() {
    let bench = Bench::new("python-held");
    bench.write("lib/__init__.py", "");
    bench.write(
        "lib/base.py",
        "class registry:\n    def map(self): ...\nclass Session:\n    def query(self): ...\n    def close(self): ...\n\
         def open_session(flag=None):\n    if flag:\n        return None\n    s = Session()\n    return s\n",
    );
    bench.write(
        "lib/fixtures.py",
        "from contextlib import contextmanager\nfrom typing import Iterator\nfrom .base import registry, open_session, Session\nclass Fixture:\n\
         \x20   def setup(self):\n        self.mappers, self.other = self._make()\n        self.again = self.again\n\
         \x20   def _make(self):\n        made = registry()\n        return made, 1\n\
         \x20   def pair(self):\n        return open_session(), self.own()\n\
         \x20   def own(self): return self.mappers\n\
         \x20   @contextmanager\n    def opened(self):\n        with_it = open_session()\n        yield with_it\n\
         \x20   @contextmanager\n    def written(self) -> Iterator[Session]: ...\n",
    );
    bench.write(
        "app/test_it.py",
        "from lib.fixtures import Fixture\nfrom lib.base import open_session\nsess = None\nclass TestIt(Fixture):\n    def test(self):\n        self.mappers.map()\n        a, b = self.pair()\n        a.query()\n        b.map()\n\
         \x20       with self.opened() as c:\n            c.query()\n        with self.written() as d:\n            d.close()\n        self.again.map()\n\
         def start():\n    global sess\n    sess = open_session()\ndef use():\n    sess.close()\n    x, y = open_session(), 1\n    x.close()\n    y.close()\n",
    );
    let index = bench.open();
    let through: Vec<_> = confirmed_edges(&index).into_iter().filter(|found| found.0 == "app/test_it.py" && ["map", "query", "close"].contains(&found.3.as_str())).collect();
    assert_eq!(
        through,
        [
            // self.mappers is the first of the values _make returns, read through the ancestor that assigns it.
            edge("app/test_it.py", 6, "lib/base.py", "map"),
            edge("app/test_it.py", 8, "lib/base.py", "query"),
            edge("app/test_it.py", 9, "lib/base.py", "map"),
            // What a contextmanager function yields, read or written.
            edge("app/test_it.py", 11, "lib/base.py", "query"),
            edge("app/test_it.py", 13, "lib/base.py", "close"),
            // A name first bound to None and assigned through `global`. y (line 22) holds a number and self.again (line 14) only itself.
            edge("app/test_it.py", 19, "lib/base.py", "close"),
            edge("app/test_it.py", 21, "lib/base.py", "close"),
        ]
    );
}

#[test]
fn python_types_named_through_other_modules_aliases_and_type_variables_are_followed() {
    let mut bench = Bench::new("python-named");
    bench.write("pkg/__init__.py", "");
    bench.write("pkg/util/__init__.py", "from . import registry as registry\n");
    let registry = bench.write("pkg/util/registry.py", "from pkg import dml as _dml\ndml = _dml\n");
    bench.write("pkg/dml.py", "class Insert:\n    def values(self): ...\nclass Update:\n    def values(self): ...\n");
    bench.write("pkg/table.py", "from . import util\nclass Table:\n    def insert(self) -> util.registry.dml.Insert: ...\n");
    bench.write(
        "pkg/names.py",
        "from typing import TypeAlias, TypeVar\nfrom .dml import Insert\nclass Base:\n    def run(self): ...\nclass Sub(Base):\n    def run(self): ...\n\
         Ins: TypeAlias = Insert\nT = TypeVar(\"T\", bound=Base)\ndef held() -> Ins: ...\ndef plain(x: Insert) -> Insert: ...\ndef same(x: T) -> T: ...\n",
    );
    bench.write(
        "app/use.py",
        "from pkg.names import Sub, T, held, plain, same\nfrom pkg.table import Table\ndef use(t: Table, s: Sub):\n    t.insert().values()\n    held().values()\n    plain(held()).values()\n    same(s).run()\n\
         def bound(x: T):\n    x.run()\n",
    );
    let mut index = bench.open();
    let members = |index: &Index| -> Vec<_> { confirmed_edges(index).into_iter().filter(|found| ["values", "run"].contains(&found.3.as_str())).collect() };
    let (named, alias) = (edge("app/use.py", 4, "pkg/dml.py", "values"), edge("app/use.py", 5, "pkg/dml.py", "values"));
    // same(s) is a Sub (line 7). Inside a function, x: T has the members of the bound.
    let rest = [alias, edge("app/use.py", 6, "pkg/dml.py", "values"), edge("app/use.py", 7, "pkg/names.py", "run"), edge("app/use.py", 9, "pkg/names.py", "run")];
    assert_eq!(members(&index), [&[named][..], &rest].concat());
    // A name on the way to the type stops leading there.
    fs::write(&registry, "from pkg import dml as _dml\nother = _dml\n").unwrap();
    bench.check(&mut index, &[registry], "name between a type and its module renamed");
    assert_eq!(members(&index), rest);
}

#[test]
fn python_attributes_a_class_lacks_and_calls_of_its_values_are_followed() {
    let mut bench = Bench::new("python-lacking");
    bench.write("lib/__init__.py", "");
    let base = bench.write("lib/base.py", "class Root:\n    def shared(self): ...\n");
    bench.write(
        "lib/gen.py",
        "from typing import Generic, Type, TypeVar\nfrom .base import Root\nK = TypeVar(\"K\")\n\
         class Function:\n    def label(self): ...\nclass Known:\n    def over(self): ...\n\
         class Generator:\n    @property\n    def known(self) -> Type[Known]: ...\n    def __getattr__(self, name: str) -> \"Generator\": ...\n    def __call__(self, *c) -> Function: ...\n\
         func = Generator()\n\
         class Columns(Generic[K], Root):\n    def __getattr__(self, name: str) -> Function: ...\n    def keys(self): ...\n\
         class Wider(Columns[int]):\n    def label(self): ...\n\
         class Listed(dict):\n    def __getattr__(self, name: str) -> Function: ...\n\
         from elsewhere import Thing\nclass Outside(Thing):\n    def __getattr__(self, name: str) -> Function: ...\n",
    );
    bench.write(
        "app/use.py",
        "from lib.gen import Columns, Generator, Listed, Outside, Wider, func\ndef use(c: Columns, w: Wider, o: Outside, d: Listed):\n    func.anything(1).label()\n    func.deep.er(1).label()\n    func.known(1).over()\n    c.id.label()\n    w.id.label()\n\
         \x20   c.keys.label()\n    c.shared.label()\n    o.id.label()\n    make = Generator()\n    make().label()\n    d.id.label()\n",
    );
    let mut index = bench.open();
    let lines = |index: &Index, name: &str| -> Vec<u64> { confirmed_edges(index).into_iter().filter(|found| found.0 == "app/use.py" && found.3 == name).map(|found| found.1).collect() };
    // Not linked: keys is the class's own (line 8), shared an ancestor's (9), and what Thing has is not known (10). A dict has no id (13).
    assert_eq!(lines(&index, "label"), [3, 4, 6, 7, 12, 13]);
    assert_eq!(lines(&index, "over"), [5]);
    // An ancestor in another file gains the attribute.
    fs::write(&base, "class Root:\n    def shared(self): ...\n    def id(self): ...\n").unwrap();
    bench.check(&mut index, &[base], "an ancestor gains the attribute");
    assert_eq!(lines(&index, "label"), [3, 4, 12, 13]);
}

#[test]
fn python_names_assigned_again_and_members_of_several_ancestors_give_one_value() {
    let bench = Bench::new("python-again");
    bench.write("lib/__init__.py", "");
    bench.write("lib/plain.py", "class Compiled:\n    def params(self): ...\n");
    bench.write(
        "lib/kinds.py",
        "from typing import List, Tuple; from .plain import Compiled\nclass A:\n    def __enter__(self): return self\n    def run(self): ...\n    def next(self) -> \"B\": ...\n\
         class B:\n    def __enter__(self): return self\n    def run(self): ...\n\
         def parts() -> Tuple[A, List[int], B]: ...\ndef decorate(f): return f\n\
         \n\nclass Full(Compiled):\n    def params(self): ...\n\
         class Element:\n    def compile(self) -> Compiled: ...\nclass Query(Element):\n    def compile(self) -> Full: ...\n\
         class Rows(Query): ...\nclass Insert(Rows, Element): ...\n",
    );
    bench.write(
        "app/use.py",
        "from lib.kinds import A, B, Insert, decorate, parts\ndef twice(flag):\n    x = A()\n    x.run()\n    x = x.next()\n    x.run()\n    if flag:\n        x = A()\n        x.run()\n    x.run()\n\
         \x20   with A() as h:\n        h.run()\n    with B() as h:\n        h.run()\n    one, some, two = parts()\n    two.run()\n\
         def step(): ...\nstep = decorate(step)\nstep()\ndef full(i: Insert):\n    i.compile().params()\n",
    );
    let index = bench.open();
    let lines = |name: &str| -> Vec<(u64, usize)> {
        let (kinds, mut found) = (index.db(), Vec::new());
        for (from, line, called, _, to, _, at) in confirmed(kinds).unwrap() {
            if from == "app/use.py" && called == name {
                found.push((line as u64, if to == "lib/kinds.py" { at.map_or(0, |(first, _)| first) } else { 0 }));
            }
        }
        found.sort();
        found
    };
    // run is A's at line 4 of lib/kinds.py and B's at line 8. After the if, the name is either.
    assert_eq!(lines("run"), [(4, 4), (6, 8), (9, 4), (10, 4), (10, 8), (12, 4), (14, 8), (16, 8)]);
    // A function decorated under its own name is still that function.
    assert_eq!(lines("step").iter().map(|found| found.0).collect::<Vec<_>>(), [19]);
    // compile is Query's before Element's, so params is Full's (line 14) alone.
    assert_eq!(lines("params"), [(21, 14)]);
    // An answer worked out during the query drops Compiled's params as well.
    both_ways(&index, "members of several ancestors");
}

#[test]
fn the_same_import_string_resolves_differently_by_the_folder_above_the_writing_file() {
    let bench = Bench::new("python-script-folder");
    // A name not found from the root is looked up in the folder above the writing file. Results found from the root are worked out once per project, but this branch is checked per file.
    // Files that cannot find it come before and after. If the next file took the answer of the file resolved first as is, one of them would be wrong.
    bench.write("tools/0/run.py", "import helper\nhelper.aid()\n");
    bench.write("tools/a/helper.py", "def aid(): ...\n");
    bench.write("tools/a/run.py", "import helper\nhelper.aid()\n");
    bench.write("tools/b/run.py", "import helper\nhelper.aid()\n");
    let index = bench.open();
    assert_eq!(confirmed_edges(&index), [edge("tools/a/run.py", 2, "tools/a/helper.py", "aid")]);
}

#[test]
fn an_import_written_by_another_connection_reads_indirect_config_again() {
    let mut bench = Bench::new("shared-ts-inputs");
    bench.write("sub/tsconfig.json", r#"{ "extends": "./options.json", "include": ["*.ts"] }"#);
    bench.write("sub/a.ts", "export function target() {}\n");
    bench.write("sub/b.ts", "export function target() {}\n");
    bench.write("sub/use.ts", "export function use() {}\n");
    let mut watching = bench.open();
    let config = bench.write("sub/options.json", r#"{ "compilerOptions": { "paths": { "@impl": ["./a.ts"] } } }"#);
    watching.sync(Scan::Paths(std::slice::from_ref(&config))).unwrap();

    let changed = bench.write("sub/use.ts", "import { target } from '@impl';\nexport function use() { target(); }\n");
    let mut writer = Index::open(&bench.repo, &bench.dir.join("kept.sqlite")).unwrap();
    assert!(!writer.sync(Scan::Paths(std::slice::from_ref(&changed))).unwrap().structural);
    assert_eq!(callers_of(&watching, "target", "sub/a.ts"), ["sub/use.ts:2 confirmed"]);
    // The watcher gets a notification too, but another connection already committed this file's new hash and links.
    assert_eq!(watching.sync(Scan::Paths(&[changed])).unwrap().modified, 0);
    drop(writer);

    let config = bench.write("sub/options.json", r#"{ "compilerOptions": { "paths": { "@impl": ["./b.ts"] } } }"#);
    assert!(bench.check(&mut watching, &[config], "indirect config read by another connection").structural);
    assert!(callers_of(&watching, "target", "sub/a.ts").is_empty());
    assert_eq!(callers_of(&watching, "target", "sub/b.ts"), ["sub/use.ts:2 confirmed"]);
}

/// Where the imports of one file lead: `import string>path`, and an empty path for an unresolved one.
fn leads(index: &Index, file: &str) -> Vec<String> {
    let sql = "SELECT DISTINCT i.spec || '>' || COALESCE(t.path, i.other, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target WHERE f.path = ?1 ORDER BY 1";
    index.db().prepare(sql).unwrap().query_map([file], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
}

#[test]
fn an_import_naming_a_workspace_package_leads_to_its_source_before_an_install_and_a_build() {
    let mut bench = Bench::new("workspace-packages");
    let listed = bench.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n");
    bench.write(".gitignore", "dist/\n");
    // The config files name the output folder and the folder the sources start at. `src` is there too and is not the source of the entry.
    let base = bench.write("base.json", r#"{ "compilerOptions": { "outDir": "${configDir}/dist" } }"#);
    let config = bench.write("packages/b/tsconfig.json", "{ \"extends\": \"../../base.json\", // shared\n  \"compilerOptions\": { \"rootDir\": \"code\", } }");
    let entry = r#"{ "name": "@x/b", "types": "dist/index.d.ts", "main": "dist/index.js" }"#;
    let b = bench.write("packages/b/package.json", entry);
    bench.write("packages/b/code/index.ts", "export function helper() {}\n");
    bench.write("packages/b/src/index.ts", "export function helper() {}\n");
    // A bundle has a name of its own, and the stub that loads it stands next to the source. One subpath has a condition for the source, one is hand-written, one is closed.
    bench.write("packages/c/package.json", r#"{ "name": "@x/c", "version": "2.1.0", "exports": {
        ".": { "types": "./dist/c.d.ts", "default": "./index.js" }, "./sub/*": "./dist/esm/sub/*.mjs", "./live": { "development": "./lib/live.ts", "default": "./dist/live.js" },
        "./jsx": { "types": "./jsx/index.d.ts", "default": "./jsx/index.js" }, "./made": "./made/index.js", "./closed": null } }"#);
    bench.write("packages/c/index.js", "module.exports = require('./dist/c.js');\n");
    bench.write("packages/c/src/index.ts", "export function entry() {}\n");
    bench.write("packages/c/src/sub/one.ts", "export function one() {}\n");
    bench.write("packages/c/lib/live.ts", "export function live() {}\n");
    bench.write("packages/c/jsx/index.d.ts", "export function jsx(): void;\n");
    bench.write("packages/c/src/closed.ts", "export function closed() {}\n");
    bench.write("packages/a/package.json", r#"{ "name": "@x/a", "dependencies": { "@x/b": "workspace:*", "@x/c": "workspace:^" } }"#);
    let subpaths = ["closed", "jsx", "live", "made", "sub/one", "sub/two"].map(|name| format!("import {{ {} as i{} }} from '@x/c/{name}';\n", name.rsplit('/').next().unwrap(), name.len())).concat();
    let user = "packages/a/src/use.ts";
    bench.write(user, &format!("import {{ helper }} from '@x/b';\nimport {{ entry }} from '@x/c';\nimport {{ gone }} from '@x/gone';\nexport const use = () => helper(entry(gone()));\n{subpaths}"));
    let mut index = bench.open();
    // An import that finds nothing in its package has the path it asks for.
    let told = |b: &str, two: &str| {
        let c = ["@x/c/closed>packages/c/closed", "@x/c/jsx>packages/c/jsx/index.d.ts", "@x/c/live>packages/c/lib/live.ts", "@x/c/made>packages/c/made", "@x/c/sub/one>packages/c/src/sub/one.ts"];
        [vec![format!("@x/b>{b}")], c.map(String::from).to_vec(), vec![format!("@x/c/sub/two>{two}"), "@x/c>packages/c/src/index.ts".into(), "@x/gone>".into()]].concat()
    };
    assert_eq!(leads(&index, user), told("packages/b/code/index.ts", "packages/c/sub/two"));
    assert_eq!(callers_of(&index, "helper", "packages/b/code/index.ts"), ["packages/a/src/use.ts:4 confirmed"]);
    assert_eq!(callers_of(&index, "entry", "packages/c/src/index.ts"), ["packages/a/src/use.ts:4 confirmed"]);

    let two = bench.write("packages/c/src/sub/two.ts", "export function two() {}\n");
    bench.check(&mut index, &[two], "source of a subpath added");
    let after = |b: &str| told(b, "packages/c/src/sub/two.ts");
    assert_eq!(leads(&index, user), after("packages/b/code/index.ts"));
    bench.write("packages/b/package.json", r#"{ "name": "@x/b", "main": "src/index.ts" }"#);
    bench.check(&mut index, &[b.clone()], "entry changed");
    assert_eq!(leads(&index, user), after("packages/b/src/index.ts"));
    bench.write("packages/b/package.json", r#"{ "name": "@x/other", "main": "src/index.ts" }"#);
    bench.check(&mut index, &[b.clone()], "package renamed");
    assert_eq!(leads(&index, user), after(""));
    bench.write("packages/b/package.json", entry);
    bench.check(&mut index, &[b], "package name restored");
    assert_eq!(leads(&index, user), after("packages/b/code/index.ts"));
    let twin = bench.write("packages/twin/package.json", r#"{ "name": "@x/b", "main": "index.ts" }"#);
    bench.write("packages/twin/index.ts", "export function helper() {}\n");
    bench.check(&mut index, &[twin.parent().unwrap().to_path_buf()], "second package of the same name added");
    assert_eq!(leads(&index, user), after("packages/b"), "nothing tells the two apart");
    bench.write("pnpm-workspace.yaml", "packages:\n  - 'packages/*'\n  - '!packages/twin'\n");
    bench.check(&mut index, &[listed], "the workspace leaves the second one out");
    assert_eq!(leads(&index, user), after("packages/b/code/index.ts"));
    bench.write("packages/b/tsconfig.json", r#"{ "extends": "../../base.json", "compilerOptions": { "rootDir": "src" } }"#);
    bench.check(&mut index, &[config], "source folder changed");
    assert_eq!(leads(&index, user), after("packages/b/src/index.ts"));
    bench.write("base.json", r#"{ "compilerOptions": { "outDir": "${configDir}/dist", "rootDir": "${configDir}/code" } }"#);
    bench.write("packages/b/tsconfig.json", r#"{ "extends": "../../base.json" }"#);
    bench.check(&mut index, &[base, bench.repo.join("packages/b/tsconfig.json")], "source folder inherited");
    assert_eq!(leads(&index, user), after("packages/b/code/index.ts"));
    fs::remove_dir_all(bench.repo.join("packages/b")).unwrap();
    bench.check(&mut index, &[bench.repo.join("packages/b")], "package removed");
    assert_eq!(leads(&index, user), after(""));
}

#[cfg(unix)]
#[test]
fn links_builds_and_installed_copies_of_a_workspace_package_lead_to_what_the_compiler_takes() {
    let mut bench = Bench::new("workspace-built");
    bench.write("package.json", r#"{ "workspaces": ["packages/*"] }"#);
    bench.write(".gitignore", "node_modules/\ndist/\n");
    bench.write("packages/b/package.json", r#"{ "name": "@x/b", "version": "1.2.0", "main": "dist/index.js", "types": "dist/index.d.ts" }"#);
    bench.write("packages/b/src/index.ts", "export function helper() {}\n");
    bench.write("packages/b/dist/index.js", "exports.helper = function () {};\n");
    bench.write("packages/b/dist/index.d.ts", "export declare function helper(): void;\n");
    let a = bench.write("packages/a/package.json", r#"{ "name": "@x/a", "dependencies": { "@x/b": "^1.0.0" } }"#);
    let user = "import { helper } from '@x/b';\nexport const use = () => helper();\n";
    bench.write("packages/a/use.ts", user);
    // A sample outside the workspace, and a member that asks for a version the workspace does not have.
    bench.write("sample/package.json", r#"{ "dependencies": { "@x/b": "1.1.0" } }"#);
    bench.write("sample/use.ts", user);
    bench.write("packages/old/package.json", r#"{ "name": "@x/old", "dependencies": { "@x/b": "^0.9.0" } }"#);
    bench.write("packages/old/use.ts", user);
    let link = bench.repo.join("node_modules/@x/b");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("../../packages/b", &link).unwrap();
    let mut index = bench.open();
    let source = ["@x/b>packages/b/src/index.ts"];
    let all = |index: &Index| ["packages/a/use.ts", "sample/use.ts", "packages/old/use.ts"].map(|file| leads(index, file).concat());
    assert_eq!(all(&index), [source[0]; 3], "the member that asks for another version has not got it yet, and the compiler follows the link");

    fs::remove_dir_all(bench.repo.join("packages/b/dist")).unwrap();
    bench.check(&mut index, &[bench.repo.join("packages/b/dist")], "build removed");
    assert_eq!(all(&index), [source[0]; 3]);
    fs::remove_file(&link).unwrap();
    bench.check(&mut index, &[link.clone()], "link removed");
    assert_eq!(all(&index), [source[0], source[0], "@x/b>"]);

    // An installed copy of an outside package of that name is what the compiler takes. pnpm can put a copy of the workspace's own package there.
    bench.write("node_modules/@x/b/package.json", r#"{ "name": "@x/b", "version": "1.1.0", "types": "index.d.ts" }"#);
    bench.write("node_modules/@x/b/index.d.ts", "export declare function helper(): void;\n");
    bench.check(&mut index, &[link], "outside package installed");
    assert_eq!(all(&index), ["@x/b>"; 3]);
    bench.write("packages/a/package.json", r#"{ "name": "@x/a", "dependencies": { "@x/b": "workspace:^" } }"#);
    bench.check(&mut index, &[a], "the workspace's own package asked for");
    assert_eq!(all(&index), [source[0], "@x/b>", "@x/b>"]);
    fs::remove_dir_all(bench.repo.join("node_modules")).unwrap();
    bench.check(&mut index, &[bench.repo.join("node_modules")], "installed packages removed");
    assert_eq!(all(&index), [source[0], source[0], "@x/b>"]);

    // pnpm links only what a package.json asks for, so the sample outside the workspace gets nothing from it.
    let listed = bench.write("pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    bench.check(&mut index, &[listed], "pnpm installs the workspace");
    assert_eq!(all(&index), [source[0], "@x/b>", "@x/b>"]);
    // A version range gets the published package, unless pnpm is told to link members for it or did so already.
    let a = bench.write("packages/a/package.json", r#"{ "name": "@x/a", "dependencies": { "@x/b": "^1.0.0" } }"#);
    bench.check(&mut index, &[a], "version range under pnpm");
    assert_eq!(all(&index), ["@x/b>"; 3]);
    let listed = bench.write("pnpm-workspace.yaml", "packages:\n  - packages/*\nlinkWorkspacePackages: true # all\n");
    bench.check(&mut index, &[listed], "pnpm links members for version ranges");
    assert_eq!(all(&index), [source[0], "@x/b>", "@x/b>"]);
    let listed = bench.write("pnpm-workspace.yaml", "packages:\n  - packages/*\n");
    let link = bench.repo.join("packages/a/node_modules/@x/b");
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("../../../b", &link).unwrap();
    bench.check(&mut index, &[listed, link], "link made for a reason not read here");
    assert_eq!(all(&index), [source[0], "@x/b>", "@x/b>"]);
}

#[test]
fn a_package_outside_a_workspace_is_reached_by_its_folder_and_not_by_its_name() {
    let mut bench = Bench::new("package-by-folder");
    bench.write("fixture/package.json", r#"{ "name": "yaml", "version": "2.0.0", "main": "lib/index.js" }"#);
    bench.write("fixture/lib/index.ts", "export function parse() {}\n");
    let app = bench.write("app/package.json", r#"{ "name": "app", "exports": "./dist/main.js", "dependencies": { "yaml": "^2.0.0" } }"#);
    bench.write("app/src/main.ts", "import { parse } from 'yaml';\nexport function main() { parse(); }\n");
    bench.write("app/test/main.ts", "import { main } from 'app';\nmain();\n");
    let mut index = bench.open();
    assert_eq!(leads(&index, "app/src/main.ts"), ["yaml>"]);
    assert_eq!(leads(&index, "app/test/main.ts"), ["app>app/src/main.ts"], "a package with exports imports itself by name");
    bench.write("app/package.json", r#"{ "name": "app", "dependencies": { "yaml": "file:../fixture" } }"#);
    bench.check(&mut index, &[app], "package asked for by its folder");
    assert_eq!(leads(&index, "app/src/main.ts"), ["yaml>fixture/lib/index.ts"]);
    assert_eq!(leads(&index, "app/test/main.ts"), ["app>"]);

    // A process that starts with one edited file reads the packages too.
    let edited = bench.write("app/src/main.ts", "import { parse } from 'yaml';\nexport function main() { parse(); parse(); }\n");
    let mut writer = Index::open(&bench.repo, &bench.dir.join("kept.sqlite")).unwrap();
    assert!(!writer.sync(Scan::Paths(&[edited])).unwrap().structural);
    assert_eq!(leads(&writer, "app/src/main.ts"), ["yaml>fixture/lib/index.ts"]);
}

#[cfg(unix)]
#[test]
fn a_checkout_inside_another_one_uses_its_own_workspace_packages() {
    let mut bench = Bench::new("workspace-inside-another");
    // The outer checkout is installed, and `repo` is a checkout of the same repository inside it that is not.
    for checkout in ["", "repo/"] {
        write(&bench.dir, &format!("{checkout}package.json"), r#"{ "workspaces": ["packages/*"] }"#);
        write(&bench.dir, &format!("{checkout}packages/b/package.json"), r#"{ "name": "@x/b", "version": "1.0.0", "main": "index.ts" }"#);
        write(&bench.dir, &format!("{checkout}packages/b/index.ts"), "export function helper() {}\n");
    }
    fs::create_dir_all(bench.dir.join("node_modules/@x")).unwrap();
    std::os::unix::fs::symlink("../../packages/b", bench.dir.join("node_modules/@x/b")).unwrap();
    bench.write("packages/a/package.json", r#"{ "name": "@x/a", "dependencies": { "@x/b": "^1.0.0" } }"#);
    let user = bench.write("packages/a/use.ts", "import { helper } from '@x/b';\nexport const use = () => helper();\n");
    let mut index = bench.open();
    assert_eq!(leads(&index, "packages/a/use.ts"), ["@x/b>packages/b/index.ts"]);
    fs::write(&user, "import { helper } from '@x/b';\nexport const again = () => helper();\n").unwrap();
    bench.check(&mut index, &[user], "importer edited");
    assert_eq!(callers_of(&index, "helper", "packages/b/index.ts"), ["packages/a/use.ts:2 confirmed"]);
}

#[test]
fn a_package_entry_that_is_built_leads_to_the_one_file_that_fits() {
    let mut bench = Bench::new("package-entries");
    bench.write("package.json", r#"{ "workspaces": { "packages": ["packages/*"] } }"#);
    bench.write(".gitignore", "dist/\nlib/\n*.d.ts\n");
    // Per package: its package.json without the name, its files, and where its entry leads.
    let packages: [(&str, &str, &[&str], &str); 11] = [
        ("stub", r#""main": "dist/index.js""#, &["index.js", "src/index.js"], "src/index.js"),
        ("top", r#""main": "dist/index.js""#, &["index.ts", "src/other.ts"], "index.ts"),
        ("named", r#""main": "dist/main.js""#, &["src/main.ts"], "src/main.ts"),
        ("format", r#""exports": { "import": "./dist/esm/index.mjs", "require": "./dist/cjs/index.cjs" }"#, &["src/index.tsx"], "src/index.tsx"),
        ("either", r#""main": "dist/either.js""#, &["src/either.ts", "src/index.ts"], ""),
        ("typed", r#""types": "index.d.ts", "main": "index.js""#, &["index.js", "src/index.js"], "index.js"),
        ("folder", r#""main": "lib""#, &["src/index.ts"], "src/index.ts"),
        ("source", r#""main": "dist/index.js", "source": "app/start.ts""#, &["app/start.ts", "src/index.ts"], "app/start.ts"),
        ("nothing", r#""main": "dist/index.js""#, &["grammar.txt"], ""),
        ("generated", r#""main": "client/main.ts""#, &["src/index.ts"], ""),
        ("browser", r#""exports": { "browser": "./dist/web.js", "default": "./dist/main.js" }"#, &["src/web.ts", "src/main.ts"], "src/main.ts"),
    ];
    let mut wanted = Vec::new();
    let mut uses = String::new();
    for (name, entry, files, target) in packages {
        bench.write(&format!("packages/{name}/package.json"), &format!(r#"{{ "name": "@x/{name}", {entry} }}"#));
        for file in files {
            bench.write(&format!("packages/{name}/{file}"), "export function helper() {}\n");
        }
        uses += &format!("import {{ helper as {name} }} from '@x/{name}';\n");
        wanted.push(format!("@x/{name}>packages/{name}{}", if target.is_empty() { String::new() } else { format!("/{target}") }));
    }
    wanted.sort();
    bench.write("use.ts", &uses);
    let mut index = bench.open();
    assert_eq!(leads(&index, "use.ts"), wanted);

    // The entry of a package whose build the config file describes does not depend on names.
    let config = bench.write("packages/either/tsconfig.json", r#"{ "compilerOptions": { "outDir": "dist", "rootDir": "src" } }"#);
    bench.check(&mut index, &[config], "config file that tells the source of the entry");
    assert!(leads(&index, "use.ts").contains(&"@x/either>packages/either/src/either.ts".to_string()));
}

#[test]
fn a_python_package_is_found_in_the_folder_its_build_tool_is_told_about() {
    let mut bench = Bench::new("python-declared-folders");
    // Per project: what pyproject.toml says, and the package. `use.py` is in none of the projects.
    let projects = [
        ("setuptools_find", "[tool.setuptools.packages.find]\nwhere = [\"lib\"]\n", "lib"),
        ("setuptools_dir", "[tool.setuptools.package-dir]\n\"\" = \"lib\"\n", "lib"),
        ("uv_root", "[tool.uv.build-backend]\nmodule-root = \"lib\"\n", "lib"),
        ("maturin_source", "[tool.maturin]\npython-source = \"python\"\n", "python"),
        ("pdm_dir", "[tool.pdm.build]\npackage-dir = \"lib\"\n", "lib"),
        ("hatch_packages", "[tool.hatch.build.targets.wheel]\npackages = [\"lib/hatch_packages/\"]\n", "lib"),
        ("poetry_from", "[tool.poetry]\npackages = [{ include = \"other\" }, { include = \"poetry_from\", from = \"lib\" }]\n", "lib"),
    ];
    let mut uses = String::new();
    let mut wanted = Vec::new();
    for (package, declared, folder) in projects {
        bench.write(&format!("{package}-dist/pyproject.toml"), declared);
        bench.write(&format!("{package}-dist/{folder}/{package}/__init__.py"), "def helper(): ...\n");
        uses += &format!("import {package}\n");
        wanted.push(format!("{package}>{package}-dist/{folder}/{package}/__init__.py"));
    }
    wanted.sort();
    bench.write("use.py", &uses);
    let mut index = bench.open();
    assert_eq!(leads(&index, "use.py"), wanted);

    let config = bench.write("hatch_packages-dist/pyproject.toml", "[tool.hatch.build.targets.wheel]\npackages = [\"hatch_packages\"]\n");
    bench.check(&mut index, &[config], "hatch package folder changed");
    assert!(leads(&index, "use.py").contains(&"hatch_packages>".to_string()));
}

#[test]
fn a_rust_dependency_is_named_by_its_library_unless_it_is_renamed() {
    let mut bench = Bench::new("rust-library-names");
    bench.write("Cargo.toml", "[workspace]\nmembers = [\"*\"]\n[workspace.dependencies]\nshared-dist = { path = \"shared\" }\n");
    let library = bench.write("own/Cargo.toml", "[package]\nname = \"own-dist\"\nversion = \"0.1.0\"\n[lib]\nname = \"own\"\n");
    bench.write("own/src/lib.rs", "pub fn helper() {}\n");
    bench.write("shared/Cargo.toml", "[package]\nname = \"shared-dist\"\nversion = \"0.1.0\"\n[lib]\nname = \"shared\"\n");
    bench.write("shared/src/lib.rs", "pub fn helper() {}\n");
    bench.write(
        "app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[dependencies]\nown-dist = { path = \"../own\" }\nshared-dist.workspace = true\nrenamed = { path = \"../own\", package = \"own-dist\" }\n",
    );
    bench.write("app/src/lib.rs", "use own::helper as a;\nuse shared::helper as b;\nuse renamed::helper as c;\nuse own_dist::helper as d;\n");
    let mut index = bench.open();
    assert_eq!(leads(&index, "app/src/lib.rs"), ["own::helper>own/src/lib.rs", "own_dist::helper>", "renamed::helper>own/src/lib.rs", "shared::helper>shared/src/lib.rs"]);

    fs::write(&library, "[package]\nname = \"own-dist\"\nversion = \"0.1.0\"\n").unwrap();
    bench.check(&mut index, &[library], "library named like its package again");
    assert_eq!(leads(&index, "app/src/lib.rs"), ["own::helper>", "own_dist::helper>own/src/lib.rs", "renamed::helper>own/src/lib.rs", "shared::helper>shared/src/lib.rs"]);
}

#[test]
fn config_missing_when_read_is_not_recorded_if_it_is_recognized_by_name() {
    let bench = Bench::new("ts-inputs-kept");
    bench.write("sub/tsconfig.json", r#"{ "extends": "./options.json", "include": ["*.ts"] }"#);
    bench.write("sub/options.json", r#"{ "compilerOptions": { "paths": { "@impl": ["./a.ts"] } } }"#);
    bench.write("sub/a.ts", "export function target() {}\n");
    bench.write("sub/use.ts", "import { target } from '@impl';\nimport { other } from 'somewhere';\nexport function use() { target(); other(); }\n");
    let index = bench.open();
    let kept: Vec<String> =
        index.db().prepare("SELECT path FROM typescript_input ORDER BY path").unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    // The resolver tries reading package.json in every folder. Missing ones are recognized by name when they appear, so they are not recorded.
    assert!(kept.iter().all(|path| bench.repo.join(path).exists()), "{kept:?}");
    // Config pulled in under another name can be recognized only by path.
    assert!(kept.iter().any(|path| path == "sub/options.json"), "{kept:?}");
}

#[test]
fn following_a_value_a_function_returned_links_through_to_members() {
    let bench = Bench::new("returns");
    bench.write("lib/base.ts", "export class Base { save() {} }\n");
    bench.write(
        "lib/repo.ts",
        "import { Base } from './base';\n\
         export class Repo extends Base { find(): Row { return new Row(); } save() {} }\n\
         export class Row { id() {} again(): Row { return this; } }\n\
         export function open(): Repo { return new Repo(); }\n\
         export function same<T>(x: T): T { return x; }\n\
         export class Kit { static make() { return new Builder(); } }\n\
         export class Builder { build(): Promise<Repo> { return null as any; } wide(): Base { return new Repo(); } }\n",
    );
    bench.write("lib/index.ts", "export { open as connect, Kit } from './repo';\n");
    bench.write(
        "app/main.ts",
        "import { connect, Kit } from '../lib';\nimport * as repo from '../lib/repo';\nimport { same, Repo } from '../lib/repo';\n\
         export async function go(store: Repo) {\n\
           connect().find(); repo.open().find(); const r = connect(); r.save(); r.find().id();\n\
           const built = await Kit.make().build(); built.find(); Kit.make().wide().save();\n\
           same(store).find(); store.find().id(); missing().find();\n\
           store.find().again().id();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            // Values returned by an imported function (re-exported under another name) and by a function of a namespace-imported module, and variables holding those values.
            // save that Repo redefines is not the ancestor's (Base) save. A call made once more through a value a method returned (r.find().id()).
            edge("app/main.ts", 5, "lib/repo.ts", "find"),
            edge("app/main.ts", 5, "lib/repo.ts", "id"),
            edge("app/main.ts", 5, "lib/repo.ts", "open"),
            edge("app/main.ts", 5, "lib/repo.ts", "save"),
            // A value returned by an imported class's static method (made with new without a written return type). A value from awaiting Promise<T> is T.
            // When the return type is written as an ancestor (Base), it links to that ancestor's member.
            edge("app/main.ts", 6, "lib/base.ts", "save"),
            edge("app/main.ts", 6, "lib/repo.ts", "build"),
            edge("app/main.ts", 6, "lib/repo.ts", "find"),
            edge("app/main.ts", 6, "lib/repo.ts", "make"),
            edge("app/main.ts", 6, "lib/repo.ts", "wide"),
            // The value of calling a function returning its first argument's type (same) has the first argument's type. A value returned by a function with an unknown definition (missing) is not followed.
            edge("app/main.ts", 7, "lib/repo.ts", "find"),
            edge("app/main.ts", 7, "lib/repo.ts", "id"),
            edge("app/main.ts", 7, "lib/repo.ts", "same"),
            // A query asking for a name walks only the steps leading to that name. Skipping the call in between (again) would drop this line when asking for id.
            edge("app/main.ts", 8, "lib/repo.ts", "again"),
            edge("app/main.ts", 8, "lib/repo.ts", "find"),
            edge("app/main.ts", 8, "lib/repo.ts", "id"),
            edge("lib/repo.ts", 2, "lib/repo.ts", "Row"),
            edge("lib/repo.ts", 4, "lib/repo.ts", "Repo"),
            edge("lib/repo.ts", 6, "lib/repo.ts", "Builder"),
            edge("lib/repo.ts", 7, "lib/repo.ts", "Repo"),
        ]
    );

    // A call resolved by following return types is not answered as an unconfirmed call of another definition that only shares the name. Only unresolved calls are unconfirmed.
    bench.write("app/other.ts", "export class Other { find() {} id() {} save() {} build() {} }\n");
    let mut index = bench.open();
    index.sync(Scan::Everything).unwrap();
    assert_eq!(callers_of(&index, "find", "app/other.ts"), ["app/main.ts:7 unconfirmed"]);
    for name in ["id", "save", "build"] {
        assert_eq!(callers_of(&index, name, "app/other.ts"), Vec::<String>::new(), "{name}");
    }
}

/// The value of calling a function that returns the same type as its first argument has that argument's type.
/// Calling, in the same class, a property holding a value a function returned follows the call that produced the value.
#[test]
fn a_receiver_through_several_properties_links_through_to_members() {
    let bench = Bench::new("chain");
    bench.write(
        "lib/model.ts",
        "export class Scope { on(): void {} }\n\
         export interface Element { patch(): void; }\n\
         export interface Instance { scope: Scope; ce?: Element; root: Instance; kids: Instance[]; loose: any; }\n\
         export class Base { protected owner: Instance; }\n\
         export function current(): Instance { return null!; }\n\
         export const shared: Instance = null!;\n",
    );
    bench.write(
        "app/main.ts",
        "import { type Instance, Base, current, shared } from '../lib/model';\n\
         export class View extends Base {\n\
           run(i: Instance) { i.scope.on(); i.root.ce!.patch(); i.kids[0].root.scope.on(); }\n\
           more() { this.owner.scope.on(); this.owner.root.ce?.patch(); current().root.scope.on(); }\n\
           far() { shared.scope.on(); shared.root.ce.patch(); }\n\
           none(i: Instance) { i.loose.on(); i.scope.gone.on(); i.missing.scope.on(); }\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            // From a parameter with a declared type, through one property, two, and three via an element.
            edge("app/main.ts", 3, "lib/model.ts", "on"),
            edge("app/main.ts", 3, "lib/model.ts", "patch"),
            // A chain starting from an ancestor's (another file's) property, and a chain starting from a value a function returned.
            edge("app/main.ts", 4, "lib/model.ts", "current"),
            edge("app/main.ts", 4, "lib/model.ts", "on"),
            edge("app/main.ts", 4, "lib/model.ts", "patch"),
            // A chain starting from an imported variable.
            edge("app/main.ts", 5, "lib/model.ts", "on"),
            edge("app/main.ts", 5, "lib/model.ts", "patch"),
            // A chain through a property whose type is not written as one name, or through a missing property, is not linked (line 6).
        ]
    );
    assert_eq!(callers_of(&index, "on", "lib/model.ts"), ["app/main.ts:3 confirmed", "app/main.ts:4 confirmed", "app/main.ts:5 confirmed", "app/main.ts:6 unconfirmed"]);
}

#[test]
fn names_holding_values_and_array_elements_link_through_to_members() {
    let bench = Bench::new("held");
    bench.write(
        "lib/model.ts",
        "export class Scope { on(): void {} }\n\
         export interface Instance { scope: Scope; kids: Instance[]; all: Set<Instance>; }\n",
    );
    bench.write(
        "app/main.ts",
        "import { type Instance } from '../lib/model';\n\
         export function run(list: Instance[], one: Instance) {\n\
           for (const i of list) i.scope.on();\n\
           one.kids.forEach(k => k.scope.on());\n\
           const first = list[0]; const s = first.scope; s.on();\n\
           const { kids } = one; for (const k of kids) k.scope.on();\n\
           for (const x of one.all) x.scope.on(); one.all.forEach(y => y.scope.on());\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            edge("app/main.ts", 3, "lib/model.ts", "on"),
            edge("app/main.ts", 4, "lib/model.ts", "on"),
            edge("app/main.ts", 5, "lib/model.ts", "on"),
            edge("app/main.ts", 6, "lib/model.ts", "on"),
            edge("app/main.ts", 7, "lib/model.ts", "on"),
        ]
    );
}

#[test]
fn calls_to_destructured_names_and_values_of_calling_function_typed_properties_link() {
    let bench = Bench::new("split");
    bench.write(
        "lib/utils.ts",
        "export interface Page { evaluate(): void; session(): Promise<Session>; }\n\
         export interface Session { send(): void; }\n\
         export interface Utils { page: () => Page; reset(): void; }\n\
         export function setup(): Utils { return null!; }\n\
         export function page() {}\n",
    );
    bench.write(
        "app/main.ts",
        "import { setup } from '../lib/utils';\n\
         const { page, reset } = setup();\n\
         export async function run() {\n\
           page().evaluate();\n\
           reset();\n\
           const current = page(); current.evaluate();\n\
           const s = await page().session(); s.send();\n\
         }\n\
         export function other(u: Utils, { page: p, reset: r }: Utils) { u.page().evaluate(); p(); r(); }\n",
    );
    // A call to a destructured name equal to an imported name is not a call of the imported definition.
    bench.write("app/shadow.ts", "import { page, setup } from '../lib/utils';\nexport function run() { const { page } = setup(); page(); }\nexport function plain() { page(); }\n");
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            edge("app/main.ts", 2, "lib/utils.ts", "setup"),
            // The value of calling property page, written with a function type, is Page. page() itself does not link to a definition.
            edge("app/main.ts", 4, "lib/utils.ts", "evaluate"),
            // Calling the destructured name reset calls the member reset of Utils.
            edge("app/main.ts", 5, "lib/utils.ts", "reset"),
            edge("app/main.ts", 6, "lib/utils.ts", "evaluate"),
            edge("app/main.ts", 7, "lib/utils.ts", "send"),
            edge("app/main.ts", 7, "lib/utils.ts", "session"),
            // A function-typed property of a name with a declared type. Ones destructured under other names (p, r) are not linked. Utils is not imported by this file, so it does not link.
            edge("app/shadow.ts", 2, "lib/utils.ts", "setup"),
            edge("app/shadow.ts", 3, "lib/utils.ts", "page"),
        ]
    );
}

#[test]
fn properties_of_an_object_a_function_returned_are_followed_from_another_file_too() {
    let bench = Bench::new("handed");
    bench.write(
        "lib/factory.ts",
        "export class Context { newUser() {} get() {} }\n\
         export const newService = (name: string) => { const ctx = new Context(); return { sut: name, ctx }; };\n\
         export function helpers() { const stop = () => {}; return { stop }; }\n",
    );
    bench.write(
        "app/spec.ts",
        "import { newService, helpers } from '../lib/factory';\n\
         const setup = () => { const { ctx } = newService('a'); return { ctx, sut: ctx.get() }; };\n\
         export function run() {\n\
           const { ctx } = setup();\n\
           ctx.newUser();\n\
           newService('b').ctx.newUser();\n\
           const { stop } = helpers(); stop();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            // The ctx setup holds is newService()'s ctx, and that function returns ctx holding new Context().
            edge("app/spec.ts", 2, "lib/factory.ts", "get"),
            edge("app/spec.ts", 2, "lib/factory.ts", "newService"),
            edge("app/spec.ts", 4, "app/spec.ts", "setup"),
            edge("app/spec.ts", 5, "lib/factory.ts", "newUser"),
            edge("app/spec.ts", 6, "lib/factory.ts", "newService"),
            edge("app/spec.ts", 6, "lib/factory.ts", "newUser"),
            edge("app/spec.ts", 7, "lib/factory.ts", "helpers"),
            // The property an object pattern takes is written as a name, which is this function.
            edge("app/spec.ts", 7, "lib/factory.ts", "stop"),
            edge("lib/factory.ts", 2, "lib/factory.ts", "Context"),
        ]
    );
}

#[test]
fn calls_through_a_property_whose_type_was_not_read_do_not_link() {
    let bench = Bench::new("loose");
    bench.write(
        "lib/model.ts",
        "import { logger } from './log';\n\
         export class Scope { on() {} }\n\
         export const shared: Scope = new Scope();\n\
         export interface Instance { loose: any; pick: Scope | string; make: () => any; tight: Scope }\n",
    );
    bench.write("lib/log.ts", "export class Log { info() {} }\nexport const logger: Log = new Log();\n");
    bench.write(
        "app.ts",
        "import { Instance } from './lib/model';\n\
         export function run(i: Instance) {\n\
           i.loose.shared.on();\n\
           i.pick.shared.on();\n\
           i.loose.logger.info();\n\
           i.make().shared.on();\n\
           i.tight.on();\n\
         }\n",
    );
    let index = bench.open();
    // The types of loose, pick and make were not read. Reading the following shared and logger as top-level names of model.ts would link them wrongly to Scope.on and Log.info.
    assert_eq!(
        confirmed_edges(&index),
        [edge("app.ts", 7, "lib/model.ts", "on"), edge("lib/log.ts", 2, "lib/log.ts", "Log"), edge("lib/model.ts", 3, "lib/model.ts", "Scope")]
    );
}

#[test]
fn functions_returning_the_first_arguments_type_and_values_held_in_properties_link() {
    let bench = Bench::new("passes");
    bench.write(
        "lib/life.ts",
        "export class Disposable { protected _register<T extends Gone>(o: T): T { return o; } }\n\
         export interface Gone { dispose(): void; }\n\
         export class Store { add<T>(o: T): T { return o; } pick<T>(a: number, o: T): T { return o; } skip(o: unknown) {} keep<T>(o: T): Gone { return null!; } }\n",
    );
    bench.write("lib/emitter.ts", "export class Emitter<T> { fire(v?: T) {} }\n");
    bench.write(
        "app/main.ts",
        "import { Disposable, Store } from '../lib/life';\nimport { Emitter } from '../lib/emitter';\n\
         export class Model extends Disposable {\n\
           private readonly _changed = this._register(new Emitter<void>());\n\
           private readonly _store = new Store();\n\
           run(e: Emitter<number>) { this._changed.fire(); this._store.add(e).fire(1); this._store.pick(1, e).fire(2); }\n\
           more(e: Emitter<number>) { this._store.skip(e).fire(3); loose(e).fire(4); this._store.keep(e).fire(5); }\n\
           later() { const run = () => late.fire(6); const late = this._store.add(new Emitter<void>()); run(); }\n\
         }\n\
         export function loose(o: unknown) {}\n",
    );
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            // _register of the ancestor (another file) returns its first argument, so the property _changed is Emitter.
            edge("app/main.ts", 4, "lib/emitter.ts", "Emitter"),
            edge("app/main.ts", 4, "lib/life.ts", "_register"),
            edge("app/main.ts", 5, "lib/life.ts", "Store"),
            // A value passed a name with a declared type has that type too, whichever argument it is (pick).
            edge("app/main.ts", 6, "lib/emitter.ts", "fire"),
            edge("app/main.ts", 6, "lib/life.ts", "add"),
            edge("app/main.ts", 6, "lib/life.ts", "pick"),
            // Arguments passed to a function that does not return its first argument are not followed. keep takes the first argument's type but returns another type.
            edge("app/main.ts", 7, "app/main.ts", "loose"),
            edge("app/main.ts", 7, "lib/life.ts", "keep"),
            edge("app/main.ts", 7, "lib/life.ts", "skip"),
            // It links even when the call producing the value comes after the call through that value.
            edge("app/main.ts", 8, "app/main.ts", "run"),
            edge("app/main.ts", 8, "lib/emitter.ts", "Emitter"),
            edge("app/main.ts", 8, "lib/emitter.ts", "fire"),
            edge("app/main.ts", 8, "lib/life.ts", "add"),
        ]
    );
    assert_eq!(
        callers_of(&index, "fire", "lib/emitter.ts"),
        ["app/main.ts:6 confirmed", "app/main.ts:8 confirmed", "app/main.ts:7 unconfirmed"]
    );
}

/// Checks on a downloaded repository too that judged answers equal answers judged on the spot. Asks names called through receivers most often first.
/// Run with `GALPI_REPO=<folder> [GALPI_NAMES=300] cargo test --release --test sync downloaded -- --ignored --nocapture`.
#[test]
#[ignore]
fn downloaded_repository_judged_answers_equal_answers_judged_on_the_spot() {
    let repo = PathBuf::from(std::env::var("GALPI_REPO").expect("set GALPI_REPO to the folder to index"));
    let names: usize = std::env::var("GALPI_NAMES").ok().and_then(|text| text.parse().ok()).unwrap_or(300);
    let dir = std::env::temp_dir().join(format!("galpi-test-{}-real", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut index = Index::open(&repo, &dir.join("index.sqlite")).unwrap();
    index.sync(Scan::Everything).unwrap();
    let began = std::time::Instant::now();
    settle(&mut index);
    let settling = began.elapsed();
    let db = index.db();
    // Up to three files defining each name.
    let asked: Vec<(String, String)> = db
        .prepare(
            "WITH hot AS (SELECT name FROM call WHERE lexical = 0 GROUP BY name ORDER BY COUNT(*) DESC, name LIMIT ?1)
             SELECT h.name, f.path FROM hot h JOIN file f ON f.id IN (SELECT DISTINCT s.file FROM symbol s WHERE s.name = h.name ORDER BY s.file LIMIT 3)",
        )
        .unwrap()
        .query_map([names], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    // Ask the first page, the middle and the end. Only the position in the marker the server gave for that query is changed.
    let pages = |name: &str, file: &str| -> Vec<String> {
        let ask = |limit: usize, cursor: Option<String>| {
            let request = Request { name: Some(name.to_string()), file: Some(file.to_string()), limit, cursor, source: true, snippets: true, ..Default::default() };
            find(db, index.root(), &request, &Pending::default(), || {}).unwrap()
        };
        let first = ask(50, None);
        let mut found = vec![first.to_string()];
        if let Some((_, suffix)) = ask(1, None)["cursor"].as_str().and_then(|cursor| cursor.split_once(':')) {
            let definitions = first["symbol"]["definition_count"].as_u64().filter(|&count| count > 1).unwrap_or(0);
            let total = definitions + ["source_lines", "confirmed_callers", "unconfirmed_callers"].iter().map(|key| first["total"][key].as_u64().unwrap()).sum::<u64>();
            for at in [definitions + first["total"]["source_lines"].as_u64().unwrap() + first["total"]["confirmed_callers"].as_u64().unwrap() / 2, total / 2, total.saturating_sub(7)] {
                found.push(ask(20, Some(format!("{at}:{suffix}"))).to_string());
            }
        }
        found
    };
    let timed = |what: &str| -> (Vec<String>, std::time::Duration) {
        let began = std::time::Instant::now();
        let found: Vec<String> = asked.iter().flat_map(|(name, file)| pages(name, file)).collect();
        eprintln!("{what}: {} answers, {:.2} s", found.len(), began.elapsed().as_secs_f64());
        (found, began.elapsed())
    };
    let (kept, _) = timed("answers reading what was judged ahead");
    db.execute("INSERT INTO stale (file, seed) VALUES (0, 0)", []).unwrap();
    let (judged, _) = timed("answers judged on the spot");
    db.execute("DELETE FROM stale WHERE file = 0", []).unwrap();
    let (rows, loose): (i64, i64) = db.query_row("SELECT (SELECT COUNT(*) FROM tied) + (SELECT COUNT(*) FROM loose), (SELECT COUNT(*) FROM loose)", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    eprintln!("{}: asked {} definitions, judged rows {rows} (unconfirmed {loose}), judging took {:.2} s", repo.display(), asked.len(), settling.as_secs_f64());
    assert_eq!(kept.len(), judged.len());
    for (kept, judged) in kept.iter().zip(&judged) {
        assert_eq!(kept, judged, "answers judged ahead (left) differ from answers judged on the spot");
    }
    drop(index);
    let _ = fs::remove_dir_all(&dir);
}

/// A superclass written with its package (`extends p.A`) has no import row, so widening from A.java never reaches the subclass's file (`NAMING` in index.rs does).
/// Changing only A's own superclass changes its written types but no export or type name: the inherited call in the subclass moves from X.m to Y.m.
#[test]
fn java_qualified_superclass_whose_own_superclass_changes_moves_the_inherited_call() {
    const BASE: &str = "package p;\n\npublic class A extends X {\n}\n";
    let mut bench = Bench::new("java-qualified-ancestor-moves");
    let base = bench.write("lib/src/p/A.java", BASE);
    bench.write("lib/src/p/X.java", "package p;\n\npublic class X {\n    public void m() {}\n}\n");
    bench.write("lib/src/p/Y.java", "package p;\n\npublic class Y {\n    public void m() {}\n}\n");
    bench.write("app/src/q/B.java", "package q;\n\nclass B extends p.A {\n    void go() {\n        m();\n    }\n}\n");
    let mut index = bench.open();
    let first = vec![edge("app/src/q/B.java", 5, "lib/src/p/X.java", "m")];
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&base, BASE.replace("extends X", "extends Y")).unwrap();
    bench.check(&mut index, &[base.clone()], "change the superclass's superclass");
    assert_eq!(confirmed_edges(&index), [edge("app/src/q/B.java", 5, "lib/src/p/Y.java", "m")]);
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[base], "change it back");
    assert_eq!(confirmed_edges(&index), first);
}

#[test]
fn narrowed_widening_rejudges_only_affected_callers_across_ts_python_and_go() {
    let stale_paths = |index: &Index| -> Vec<String> {
        index
            .db()
            .prepare("SELECT f.path FROM stale s JOIN file f ON f.id = s.file ORDER BY f.path")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };

    // 1. TypeScript: hub class method edit, new exported function, and exported function return-type edit (including alias & barrel re-export).
    {
        let mut bench = Bench::new("narrow-ts");
        bench.write("box.ts", "export class BoxA { ping() {} }\nexport class BoxB { ping() {} }\n");
        let hub_src = "import { BoxA, BoxB } from './box';\nexport class Hub {\n  keep(): BoxA { return new BoxA(); }\n  move(): BoxA { return new BoxA(); }\n}\nexport function make(): BoxA { return new BoxA(); }\n";
        let hub = bench.write("hub.ts", hub_src);
        bench.write("barrel.ts", "export { make as makeAlias } from './hub';\n");
        bench.write("idle.ts", "import { Hub } from './hub';\nexport function idle(h: Hub) { h.keep().ping(); }\n");
        bench.write("mover.ts", "import { Hub } from './hub';\nexport function run(h: Hub) { h.move().ping(); }\n");
        bench.write("aliased.ts", "import { make as f } from './hub';\nexport function run() { f().ping(); }\n");
        bench.write("via_barrel.ts", "import { makeAlias } from './barrel';\nexport function run() { makeAlias().ping(); }\n");
        let mut index = bench.open();
        assert_eq!(index.dump().unwrap(), bench.rebuilt());

        // Adding a new unused exported function touches zero importers (hub itself settles inline).
        let with_extra = format!("{hub_src}export function unusedHelper(): BoxB {{ return new BoxB(); }}\n");
        fs::write(&hub, &with_extra).unwrap();
        index.sync(Scan::Paths(&[hub.clone()])).unwrap();
        assert!(stale_paths(&index).is_empty(), "adding unused export should settle inline without widening to importers");
        assert_eq!(index.dump().unwrap(), bench.rebuilt());

        // Changing Hub.move()'s return type marks the files that reach Hub (idle.ts and mover.ts), not aliased.ts / via_barrel.ts.
        let moved_method = with_extra.replace("move(): BoxA", "move(): BoxB");
        fs::write(&hub, &moved_method).unwrap();
        index.sync(Scan::Paths(&[hub.clone()])).unwrap();
        assert_eq!(stale_paths(&index), ["hub.ts", "idle.ts", "mover.ts"]);
        settle(&mut index);
        assert_eq!(index.dump().unwrap(), bench.rebuilt());

        // Changing exported function make()'s return type marks hub.ts, aliased.ts, and via_barrel.ts stale, not idle.ts / mover.ts.
        let moved_fn = moved_method.replace("make(): BoxA", "make(): BoxB");
        fs::write(&hub, &moved_fn).unwrap();
        index.sync(Scan::Paths(&[hub.clone()])).unwrap();
        assert_eq!(stale_paths(&index), ["aliased.ts", "hub.ts", "via_barrel.ts"]);
        settle(&mut index);
        assert_eq!(index.dump().unwrap(), bench.rebuilt());
    }

    // 2. Python: hub __init__.py adding a function and changing a method return type.
    {
        let mut bench = Bench::new("narrow-py");
        bench.write("pkg/boxes.py", "class BoxA:\n    def ping(self): pass\nclass BoxB:\n    def ping(self): pass\n");
        let hub_src = "from .boxes import BoxA, BoxB\nclass Hub:\n    def keep(self) -> BoxA: pass\n    def move(self) -> BoxA: pass\ndef make() -> BoxA: pass\n";
        let hub = bench.write("pkg/__init__.py", hub_src);
        bench.write("idle.py", "from pkg import Hub\ndef idle(h: Hub):\n    h.keep().ping()\n");
        bench.write("mover.py", "from pkg import Hub\ndef run(h: Hub):\n    h.move().ping()\n");
        bench.write("fn_user.py", "from pkg import make as m\ndef run():\n    m().ping()\n");
        let mut index = bench.open();
        assert_eq!(index.dump().unwrap(), bench.rebuilt());

        let with_extra = format!("{hub_src}def unused_helper() -> BoxB: pass\n");
        fs::write(&hub, &with_extra).unwrap();
        index.sync(Scan::Paths(&[hub.clone()])).unwrap();
        assert!(stale_paths(&index).is_empty(), "adding unused Python function should settle inline");
        assert_eq!(index.dump().unwrap(), bench.rebuilt());

        let moved_method = with_extra.replace("def move(self) -> BoxA", "def move(self) -> BoxB");
        fs::write(&hub, &moved_method).unwrap();
        index.sync(Scan::Paths(&[hub.clone()])).unwrap();
        assert_eq!(stale_paths(&index), ["mover.py", "pkg/__init__.py"]);
        settle(&mut index);
        assert_eq!(index.dump().unwrap(), bench.rebuilt());

        let moved_fn = moved_method.replace("def make() -> BoxA", "def make() -> BoxB");
        fs::write(&hub, &moved_fn).unwrap();
        index.sync(Scan::Paths(&[hub.clone()])).unwrap();
        assert_eq!(stale_paths(&index), ["fn_user.py", "pkg/__init__.py"]);
        settle(&mut index);
        assert_eq!(index.dump().unwrap(), bench.rebuilt());
    }

    // 3. Go: package function addition and sibling-file method return-type change.
    {
        let mut bench = Bench::new("narrow-go");
        bench.write("go.mod", "module example.com/m\n");
        bench.write("p/boxes.go", "package p\ntype BoxA struct{}\nfunc (*BoxA) Ping() {}\ntype BoxB struct{}\nfunc (*BoxB) Ping() {}\n");
        let hub_src = "package p\ntype Hub struct{}\nfunc (*Hub) Keep() *BoxA { return nil }\n";
        let hub = bench.write("p/hub.go", hub_src);
        let methods_src = "package p\nfunc (*Hub) Move() *BoxA { return nil }\n";
        let methods = bench.write("p/methods.go", methods_src);
        bench.write("q/idle.go", "package q\nimport \"example.com/m/p\"\nfunc Idle(h *p.Hub) { h.Keep().Ping() }\n");
        bench.write("q/mover.go", "package q\nimport \"example.com/m/p\"\nfunc Run(h *p.Hub) { h.Move().Ping() }\n");
        let mut index = bench.open();
        assert_eq!(index.dump().unwrap(), bench.rebuilt());

        fs::write(&hub, format!("{hub_src}func UnusedHelper() *BoxB {{ return nil }}\n")).unwrap();
        index.sync(Scan::Paths(&[hub.clone()])).unwrap();
        assert!(stale_paths(&index).is_empty(), "adding unused Go function should settle inline");
        assert_eq!(index.dump().unwrap(), bench.rebuilt());

        fs::write(&methods, methods_src.replace("*BoxA", "*BoxB")).unwrap();
        index.sync(Scan::Paths(&[methods.clone()])).unwrap();
        assert_eq!(stale_paths(&index), ["p/methods.go", "q/mover.go"]);
        settle(&mut index);
        assert_eq!(index.dump().unwrap(), bench.rebuilt());
    }
}

#[test]
fn ts_destructured_exports_nested_destructuring_and_export_forms_link_and_refresh() {
    let mut bench = Bench::new("ts-export-forms");
    bench.write("policy.ts", "const engine = { can: () => true };\nexport const { can } = engine;\n");
    bench.write("style.ts", "declare function styled<T>(s: TemplateStringsArray): () => void;\nexport default styled<{ ok?: boolean }>`color: red;`;\n");
    bench.write("base.ts", "export function flaky() {}\n");
    bench.write("reexport.ts", "import * as base from './base';\nexport import flaky = base.flaky;\n");
    bench.write("cjs.ts", "namespace tss {\n  export class Symbols {}\n}\nexport = tss;\n");
    bench.write("ops.ts", "export interface Ops { insert(): void }\nexport interface Internals { o: Ops }\n");
    let user = bench.write(
        "use.ts",
        "import { can } from './policy';\nimport GlobalStyle from './style';\nimport { flaky } from './reexport';\nimport { Symbols } from './cjs';\nimport { Internals } from './ops';\nexport function run(x: Internals) {\n  can();\n  GlobalStyle();\n  flaky();\n  new Symbols();\n  const { o: { insert } } = x;\n  insert();\n}\nexport function move({ o: { insert } }: Internals) {\n  insert();\n}\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), bench.rebuilt());

    let repo = bench.repo.clone();
    let callers = |index: &Index, name: &str, file: &str| {
        let ans = galpi::query::find(
            index.db(),
            &repo,
            &galpi::query::Request { name: Some(name.into()), file: Some(file.into()), limit: 60, cursor: None, source: false, snippets: false, ..Default::default() },
            &galpi::query::Pending::default(),
            || {},
        )
        .unwrap();
        ans["total"]["confirmed_callers"].as_u64().unwrap()
    };
    assert_eq!(callers(&index, "can", "policy.ts"), 1, "destructured export should link");
    assert_eq!(callers(&index, "default", "style.ts"), 1, "tagged-template export default should link");
    assert_eq!(callers(&index, "flaky", "base.ts"), 1, "export import alias = ns.member should link");
    assert_eq!(callers(&index, "Symbols", "cjs.ts"), 1, "namespace + export = should link");
    assert_eq!(callers(&index, "insert", "ops.ts"), 2, "2-level nested destructuring on param and local should link");

    // Incremental edit removing the calls keeps index equal to a fresh rebuild.
    fs::write(&user, "export function run() {}\n").unwrap();
    bench.check(&mut index, &[user], "remove calls to new ts export forms");
    assert_eq!(callers(&index, "can", "policy.ts"), 0);
    assert_eq!(callers(&index, "Symbols", "cjs.ts"), 0);
    assert_eq!(callers(&index, "insert", "ops.ts"), 0);
}

#[test]
fn java_overloads_crtp_static_imports_and_cross_file_args_link_and_refresh() {
    let mut bench = Bench::new("java-accuracy-pass");
    // Stub java.lang file must not break java.lang.String / java.lang.Class literals in overload resolution.
    bench.write("stub/java/lang/Module.java", "package java.lang;\npublic final class Module {}\n");
    // Static-imported overloaded assertions + Exception subclass + Suppliers + Builder returning CRTP @this.
    bench.write(
        "p/Assertions.java",
        "package p;\nimport java.util.function.Supplier;\npublic class Assertions {\n    public static void fail(String msg) {}\n    public static void fail(Throwable cause) {}\n    public static void fail(Supplier<String> supplier) {}\n    public static void assertTrue(boolean cond) {}\n    public static void assertTrue(Supplier<Boolean> cond) {}\n}\n",
    );
    bench.write(
        "p/MyErr.java",
        "package p;\npublic class MyErr extends Exception {\n    public static MyErr make(String msg) { return null; }\n    public static MyErr make(int code) { return null; }\n}\n",
    );
    bench.write(
        "p/Selector.java",
        "package p;\npublic interface Selector {}\n",
    );
    bench.write(
        "p/PkgSelector.java",
        "package p;\npublic class PkgSelector implements Selector {}\n",
    );
    let selectors = bench.write(
        "p/Selectors.java",
        "package p;\npublic class Selectors {\n    public static PkgSelector selectPkg(String p) { return null; }\n}\n",
    );
    bench.write(
        "p/BaseBuilder.java",
        "package p;\nimport java.util.List;\npublic abstract class BaseBuilder<B extends BaseBuilder<B>> {\n    public B with(Selector... ss) { return null; }\n    public B with(List<Selector> ss) { return null; }\n    public void finish() {}\n    protected void check(String msg) {}\n    protected void check(int code) {}\n}\n",
    );
    bench.write(
        "p/SubBuilder.java",
        "package p;\npublic class SubBuilder extends BaseBuilder<SubBuilder> {\n    public void subOnly() {}\n}\n",
    );
    bench.write(
        "p/Holder.java",
        "package p;\npublic class Holder {\n    public static final PkgSelector CONST = new PkgSelector();\n    public void pick(Selector s) {}\n    public void pick(String s) {}\n    public void pick(Class<?> c) {}\n    public void ping() {}\n}\n",
    );
    bench.write(
        "q/Use.java",
        "package q;\nimport p.*;\nimport static p.Assertions.*;\nimport static p.MyErr.make;\nimport static p.Selectors.selectPkg;\nimport java.util.*;\npublic class Use extends BaseBuilder<Use> {\n    void run(Object obj, Holder h) {\n        fail(\"boom\");\n        fail(() -> \"lazy\");\n        assertTrue(1 < 2);\n        assertTrue(() -> true);\n        make(\"err\");\n        check(\"protected-in-subclass\");\n        new SubBuilder().with(selectPkg(\"a\")).subOnly();\n        h.pick(Holder.CONST);\n        h.pick(Integer.TYPE);\n        if (obj instanceof String s) { fail(s); }\n        new Holder() {}.ping();\n        new Holder() { public void ping() {} }.ping();\n        Use.this.finish();\n    }\n}\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), bench.rebuilt());

    let repo = bench.repo.clone();
    let callers = |index: &Index, name: &str, file: &str| {
        let ans = galpi::query::find(
            index.db(),
            &repo,
            &galpi::query::Request { name: Some(name.into()), file: Some(file.into()), limit: 60, cursor: None, source: false, snippets: false, ..Default::default() },
            &galpi::query::Pending::default(),
            || {},
        )
        .unwrap();
        ans["total"]["confirmed_callers"].as_u64().unwrap()
    };
    assert_eq!(callers(&index, "fail", "p/Assertions.java"), 3, "fail(String), fail(lambda), fail(instanceof String) via outward static import");
    assert_eq!(callers(&index, "assertTrue", "p/Assertions.java"), 2, "assertTrue(1 < 2) and assertTrue(lambda)");
    assert_eq!(callers(&index, "make", "p/MyErr.java"), 1, "statically imported method on Exception subclass");
    assert_eq!(callers(&index, "check", "p/BaseBuilder.java"), 1, "protected overload across packages in subclass");
    assert_eq!(callers(&index, "with", "p/BaseBuilder.java"), 1, "cross-file argument call selectPkg -> PkgSelector picks with(Selector...)");
    assert_eq!(callers(&index, "subOnly", "p/SubBuilder.java"), 1, "CRTP @this preserves SubBuilder across BaseBuilder.with");
    assert_eq!(callers(&index, "pick", "p/Holder.java"), 2, "static field Holder.CONST and Integer.TYPE pick right overloads");
    assert_eq!(callers(&index, "ping", "p/Holder.java"), 1, "anonymous class non-overridden links, overridden does not");
    assert_eq!(callers(&index, "finish", "p/BaseBuilder.java"), 1, "qualified Outer.this links to inherited method");

    // Mutate Selectors.selectPkg return type to String: incremental sync must re-judge q/Use.java and keep parity with a fresh index.
    fs::write(&selectors, "package p;\npublic class Selectors {\n    public static String selectPkg(String p) { return null; }\n}\n").unwrap();
    bench.check(&mut index, &[selectors], "change return type of cross-file argument call");
    assert_eq!(callers(&index, "with", "p/BaseBuilder.java"), 0);
    // No with fits a String, but both return the builder (B), so the value with gives is a SubBuilder whichever Java would take.
    assert_eq!(callers(&index, "subOnly", "p/SubBuilder.java"), 1);
}

/// Python accuracy features:
/// - Function-body return inference for qualified constructor calls (`sess = orm.Session(); return sess`), factory functions (`def Table() -> schema.Table`),
///   and local-variable call forwarding (`obj = self._chain(); return obj` + `self.__class__(...)`).
/// - `@this` preservation for `-> Self`, PEP 484 `self: _S -> _S`, and `__enter__(self: _S) -> _S` across subclasses.
/// - Multi-return-type `@overload` sets (`Query` / `RowReturningQuery` subclass: shared methods confirm, overridden methods drop, unread external alternatives drop).
/// - Inherited class methods called through imported classes (`RedirectView.as_view()`) and module paths (`views.AuthorList.as_view()`, `pkg.sub.Sub.as_view()`).
/// - `super()` C3 MRO across multiple/diamond inheritance, `super(Cls, obj)`, and same-file class shadowing an imported class.
/// - D25 duplicate local classes climbing single-base chains within a file.
#[test]
fn python_super_mro_inherited_classmethods_self_overloads_and_local_classes_refresh() {
    let mut bench = Bench::new("py-track3");
    bench.write("pkg/__init__.py", "");
    bench.write(
        "pkg/orm.py",
        r#"from typing import TypeVar, Self, overload
_S = TypeVar('_S', bound='Session')
class BaseExec:
    def options(self) -> Self: ...
class Query(BaseExec):
    def filter(self) -> Self: ...
    def tuples(self): ...
    def all(self): ...
class RowQuery(Query):
    def tuples(self): ...
class Session:
    def __enter__(self: _S) -> _S:
        return self
    def keep(self: _S) -> _S:
        return self
    @overload
    def query(self, a: int) -> Query: ...
    @overload
    def query(self, a: str) -> RowQuery: ...
    def query(self, a) -> Query:
        return Query()
class SubSession(Session):
    def sub_only(self): ...
@overload
def mixed(x: int) -> Query: ...
@overload
def mixed(x: str) -> ExternalUnknown: ...
def mixed(x): ...
"#,
    );
    bench.write(
        "pkg/fixtures.py",
        r#"from . import orm
def fixture_session():
    sess = orm.Session()
    return sess
def Table() -> orm.Query:
    return orm.Query()
"#,
    );
    bench.write(
        "pkg/views.py",
        r#"class View:
    @classmethod
    def as_view(cls): ...
class RedirectView(View): ...
class AuthorList(View): ...
class QuerySet:
    def _clone(self):
        c = self.__class__()
        return c
    def _chain(self):
        if True:
            obj = self
        else:
            obj = self._clone()
        return obj
    def filter_qs(self):
        obj = self._chain()
        return obj
    def count_qs(self): ...
"#,
    );
    let mro_file = bench.write(
        "pkg/mro.py",
        r#"from .views import RedirectView
class Root:
    def pick(self): ...
class Mixin(Root): ...
class Right(Root):
    def pick(self): ...
class Diamond(Mixin, Right):
    def run(self):
        super().pick()
        super(Diamond, self).pick()
class RedirectView(Right):
    def call_super(self):
        super().pick()
"#,
    );
    bench.write(
        "pkg/use.py",
        r#"from .fixtures import fixture_session, Table
from .orm import SubSession, mixed
from .views import RedirectView, View, QuerySet
from . import views
import pkg.views
def run(qs: QuerySet):
    s = fixture_session()
    s.query(1).options().filter().all()
    s.query(1).tuples()
    mixed("").all()
    with SubSession() as sub:
        sub.keep().sub_only()
    t = Table()
    t.filter()
    RedirectView.as_view()
    views.AuthorList.as_view()
    pkg.views.AuthorList.as_view()
    qs.filter_qs().count_qs()
def test_a():
    class Index(View): ...
    Index.as_view()
def test_b():
    class Index(RedirectView): ...
    Index.as_view()
"#,
    );

    let mut index = bench.open();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), bench.rebuilt());

    let links: std::collections::BTreeSet<(String, usize, String, String)> = confirmed(index.db())
        .unwrap()
        .into_iter()
        .map(|(f, l, n, _, tf, ..)| (f, l, n, tf))
        .collect();
    // fixture_session() -> orm.Session -> query() (@overload Query/RowQuery) -> options() (@this) -> filter() (@this) -> all()
    assert!(links.contains(&("pkg/use.py".into(), 8, "query".into(), "pkg/orm.py".into())));
    assert!(links.contains(&("pkg/use.py".into(), 8, "options".into(), "pkg/orm.py".into())));
    assert!(links.contains(&("pkg/use.py".into(), 8, "filter".into(), "pkg/orm.py".into())));
    assert!(links.contains(&("pkg/use.py".into(), 8, "all".into(), "pkg/orm.py".into())));
    // The overload for an int gives a Query, whose tuples (line 7) is not RowQuery's.
    let tuples: Vec<usize> = confirmed(index.db()).unwrap().into_iter().filter(|(f, l, n, ..)| f == "pkg/use.py" && *l == 9 && n == "tuples").map(|(.., lines)| lines.unwrap().0).collect();
    assert_eq!(tuples, [7]);
    // The overload for a str gives what no file here declares -> must NOT confirm-link.
    assert!(!links.iter().any(|(f, l, n, _)| f == "pkg/use.py" && *l == 10 && n == "all"));
    // SubSession.__enter__ (@this) and keep (@this) preserve SubSession for sub_only().
    assert!(links.contains(&("pkg/use.py".into(), 12, "keep".into(), "pkg/orm.py".into())));
    assert!(links.contains(&("pkg/use.py".into(), 12, "sub_only".into(), "pkg/orm.py".into())));
    // Factory function `t = Table(); t.filter()` follows Table's return type `orm.Query`.
    assert!(links.contains(&("pkg/use.py".into(), 14, "filter".into(), "pkg/orm.py".into())));
    // Inherited classmethods through imported class, module import, and dotted module import.
    assert!(links.contains(&("pkg/use.py".into(), 15, "as_view".into(), "pkg/views.py".into())));
    assert!(links.contains(&("pkg/use.py".into(), 16, "as_view".into(), "pkg/views.py".into())));
    assert!(links.contains(&("pkg/use.py".into(), 17, "as_view".into(), "pkg/views.py".into())));
    // QuerySet._clone (self.__class__) -> _chain (branched obj=self / obj=self._clone) -> filter_qs -> count_qs.
    assert!(links.contains(&("pkg/use.py".into(), 18, "count_qs".into(), "pkg/views.py".into())));
    // D25 duplicate local classes both link Index.as_view() to View.as_view().
    assert!(links.contains(&("pkg/use.py".into(), 21, "as_view".into(), "pkg/views.py".into())));
    assert!(links.contains(&("pkg/use.py".into(), 24, "as_view".into(), "pkg/views.py".into())));
    // C3 MRO diamond super().pick() and super(Diamond, self).pick() both pick Right.pick (line 6), not Root.pick (line 3),
    // and shadowed class RedirectView's super().pick() uses local RedirectView(Right), not imported views.RedirectView.
    let mro_picks: Vec<(usize, usize)> = confirmed(index.db())
        .unwrap()
        .into_iter()
        .filter(|(f, _, n, ..)| f == "pkg/mro.py" && n == "pick")
        .map(|(_, l, _, _, _, _, lines)| (l, lines.unwrap().0))
        .collect();
    assert_eq!(mro_picks, vec![(9, 6), (10, 6), (13, 6)]);

    // Incremental edit: remove Right.pick -> all three super() calls fall through C3 MRO to Root.pick (line 3).
    let updated = fs::read_to_string(&mro_file).unwrap().replace("    def pick(self): ...\nclass Diamond", "    pass\nclass Diamond");
    fs::write(&mro_file, updated).unwrap();
    bench.check(&mut index, &[mro_file], "remove Right.pick so super() falls through C3 MRO to Root");
    let mro_picks_after: Vec<(usize, usize)> = confirmed(index.db())
        .unwrap()
        .into_iter()
        .filter(|(f, _, n, ..)| f == "pkg/mro.py" && n == "pick")
        .map(|(_, l, _, _, _, _, lines)| (l, lines.unwrap().0))
        .collect();
    assert_eq!(mro_picks_after, vec![(9, 3), (10, 3), (13, 3)]);
}

/// In Go, an interface embedding two interfaces that declare the same method name must not confirm-link to both methods,
/// while an interface embedding one in-repo interface alongside an external interface (io.Reader) or declaring the method itself still links.
#[test]
fn go_multi_embedded_interface_same_name_method_is_not_linked_to_both() {
    let mut bench = Bench::new("go-multi-iface");
    bench.write("go.mod", "module example.com/m\n");
    bench.write("p/a.go", "package p\n\ntype A interface {\n\tDo()\n}\n");
    let b = bench.write("p/b.go", "package p\n\ntype B interface {\n\tDo()\n}\n");
    bench.write(
        "p/use.go",
        "package p\n\nimport \"io\"\n\ntype C interface {\n\tA\n\tB\n}\n\ntype D interface {\n\tA\n\tio.Reader\n}\n\ntype E interface {\n\tDo()\n\tA\n}\n\nfunc use(c C, d D, e E) {\n\tc.Do()\n\td.Do()\n\te.Do()\n}\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), bench.rebuilt());

    let links = |index: &Index| -> Vec<(usize, String)> {
        let mut out: Vec<(usize, String)> = confirmed(index.db())
            .unwrap()
            .into_iter()
            .filter(|(f, _, n, ..)| f == "p/use.go" && n == "Do")
            .map(|(_, l, _, _, tf, ..)| (l, tf))
            .collect();
        out.sort();
        out
    };
    // Line 21 (c.Do) is NOT linked to both A.Do and B.Do; line 22 (d.Do) links to A; line 23 (e.Do) links to E.
    assert_eq!(links(&index), vec![(22, "p/a.go".into()), (23, "p/use.go".into())]);

    // Remove Do() from B: incremental sync re-judges p/use.go and c.Do() now links uniquely to A.Do().
    fs::write(&b, "package p\n\ntype B interface {\n\tOther()\n}\n").unwrap();
    bench.check(&mut index, &[b.clone()], "remove overlapping Do from B");
    assert_eq!(links(&index), vec![(21, "p/a.go".into()), (22, "p/a.go".into()), (23, "p/use.go".into())]);

    // Add Do() back to B: c.Do() drops back to unconfirmed.
    fs::write(&b, "package p\n\ntype B interface {\n\tDo()\n}\n").unwrap();
    bench.check(&mut index, &[b], "restore overlapping Do on B");
    assert_eq!(links(&index), vec![(22, "p/a.go".into()), (23, "p/use.go".into())]);
}

/// Rust workspace, module tree (`mod`, `#[path]`, inline `mod`), `pub use` re-exports, cross-file `impl Type`
/// and `impl Trait for Type`, inherent-vs-trait shadowing, `Option`/`Result` wrapper chaining, macro-argument calls,
/// and incremental refresh parity across Cargo.toml, `#[path]`, re-export, cross-file impl, and body-only edits.
#[test]
fn rust_cargo_modules_reexports_cross_file_impls_and_macros_refresh() {
    let mut bench = Bench::new("rust-refresh");
    bench.write("Cargo.toml", "[workspace]\nmembers = [\"crates/shape\", \"crates/app\"]\n");
    bench.write("crates/shape/Cargo.toml", "[package]\nname = \"shape\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let shape_lib = bench.write(
        "crates/shape/src/lib.rs",
        "pub mod geom;\nmod ext_impl;\n#[path = \"extra_a.rs\"]\npub mod extra;\npub use geom::{Circle, Shape};\npub use extra::helper;\n",
    );
    bench.write(
        "crates/shape/src/geom.rs",
        "pub trait Shape {\n    fn area(&self) -> f64;\n    fn label(&self) -> f64 { 0.0 }\n}\npub struct Circle { pub r: f64 }\nimpl Circle {\n    pub fn unit() -> Self { Circle { r: 1.0 } }\n    pub fn area(&self) -> f64 { self.r * self.r }\n}\nimpl Shape for Circle {\n    fn area(&self) -> f64 { 99.0 }\n}\n",
    );
    let ext_impl = bench.write(
        "crates/shape/src/ext_impl.rs",
        "use crate::geom::{Circle, Shape};\nimpl Circle {\n    pub fn radius(&self) -> f64 { self.r }\n}\n",
    );
    bench.write("crates/shape/src/extra_a.rs", "pub fn helper() -> f64 { 1.0 }\n");
    bench.write("crates/shape/src/extra_b.rs", "pub fn helper() -> f64 { 2.0 }\n");
    let app_toml = bench.write(
        "crates/app/Cargo.toml",
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nshape = { path = \"../shape\" }\n",
    );
    let app_main = bench.write(
        "crates/app/src/main.rs",
        "use shape::{Circle, Shape, helper};\nfn run(opt: Option<Circle>, items: &[Circle]) -> f64 {\n    let c = opt.unwrap();\n    let a = c.area();\n    let r = c.radius();\n    let l = c.label();\n    let m: Vec<f64> = items.iter().map(|x| x.radius()).collect();\n    let _ = vec![Circle::unit()];\n    a + r + l + helper() + m.len() as f64\n}\n",
    );

    let mut index = bench.open();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), bench.rebuilt());

    let confirmed_in_main = |index: &Index| -> Vec<(usize, String, String)> {
        let mut out: Vec<(usize, String, String)> = confirmed(index.db())
            .unwrap()
            .into_iter()
            .filter(|(f, ..)| f == "crates/app/src/main.rs")
            .map(|(_, line, name, _, to, ..)| (line, name, to))
            .collect();
        out.sort();
        out
    };
    let initial = confirmed_in_main(&index);
    assert!(initial.contains(&(4, "area".into(), "crates/shape/src/geom.rs".into())), "inherent area shadows trait impl: {initial:?}");
    assert!(initial.contains(&(5, "radius".into(), "crates/shape/src/ext_impl.rs".into())), "cross-file impl Circle::radius: {initial:?}");
    assert!(initial.contains(&(6, "label".into(), "crates/shape/src/geom.rs".into())), "default trait method Shape::label: {initial:?}");
    assert!(initial.contains(&(7, "radius".into(), "crates/shape/src/ext_impl.rs".into())), "slice.iter().map closure elem propagation: {initial:?}");
    assert!(initial.contains(&(8, "unit".into(), "crates/shape/src/geom.rs".into())), "macro-argument call vec![Circle::unit()]: {initial:?}");
    assert!(initial.contains(&(9, "helper".into(), "crates/shape/src/extra_a.rs".into())), "#[path = extra_a.rs] + pub use re-export: {initial:?}");

    // 1. Body-only edit settles inline with zero stale widening.
    let body_edit = fs::read_to_string(&app_main).unwrap().replace("let a = c.area();", "// body edit\n    let a = c.area();");
    fs::write(&app_main, body_edit).unwrap();
    bench.check(&mut index, &[app_main.clone()], "rust body-only edit");
    assert_eq!(bench.marked, [], "small rust body-only edit settles inline");

    // 2. Removing cross-file `impl Circle::radius` re-judges `crates/app/src/main.rs` via widening.
    fs::write(&ext_impl, "use crate::geom::Circle;\nimpl Circle {\n    pub fn diameter(&self) -> f64 { self.r * 2.0 }\n}\n").unwrap();
    bench.check(&mut index, &[ext_impl.clone()], "remove cross-file impl method");
    assert!(!confirmed_in_main(&index).iter().any(|(_, n, _)| n == "radius"));

    // 3. Restoring cross-file `impl Circle::radius` restores confirmed links.
    fs::write(&ext_impl, "use crate::geom::Circle;\nimpl Circle {\n    pub fn radius(&self) -> f64 { self.r }\n}\n").unwrap();
    bench.check(&mut index, &[ext_impl], "restore cross-file impl method");
    assert!(confirmed_in_main(&index).iter().any(|(_, n, to)| n == "radius" && to == "crates/shape/src/ext_impl.rs"));

    // 4. Switching `#[path = "extra_b.rs"]` moves `helper` from extra_a.rs to extra_b.rs.
    let switched = fs::read_to_string(&shape_lib).unwrap().replace("extra_a.rs", "extra_b.rs");
    fs::write(&shape_lib, switched).unwrap();
    bench.check(&mut index, &[shape_lib], "switch #[path] module target");
    assert!(confirmed_in_main(&index).iter().any(|(_, n, to)| n == "helper" && to == "crates/shape/src/extra_b.rs"));

    // 5. Removing dependency from Cargo.toml breaks cross-crate links cleanly and matches fresh index.
    fs::write(&app_toml, "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n").unwrap();
    bench.check(&mut index, &[app_toml.clone()], "remove Cargo.toml path dependency");
    assert!(confirmed_in_main(&index).is_empty(), "without dependency in Cargo.toml, cross-crate links must drop");

    // 6. Restoring dependency in Cargo.toml restores all links cleanly.
    fs::write(&app_toml, "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nshape = { path = \"../shape\" }\n").unwrap();
    bench.check(&mut index, &[app_toml], "restore Cargo.toml path dependency");
    assert!(confirmed_in_main(&index).iter().any(|(_, n, to)| n == "helper" && to == "crates/shape/src/extra_b.rs"));
}

/// Rules that only Rust needs must not reach TypeScript in the same graph. A TypeScript class with a static member of the same name still inherits the instance method,
/// and a call through an untyped receiver lists only candidates in its own language.
#[test]
fn rust_files_in_the_repository_do_not_change_typescript_answers() {
    let bench = Bench::new("rust-beside-ts");
    bench.write("Cargo.toml", "[package]\nname = \"core\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "pub struct Canvas;\nimpl Canvas { pub fn repaint(&self) -> u8 { 1 } }\npub fn later(v: Vec<Canvas>) -> u8 { v.into_iter().next().map(|c| c.repaint()).unwrap_or(0) }\n");
    bench.write(
        "web/edit.ts",
        "export class BaseEdit { compose(other: BaseEdit) { return other; } }\n\
         export class StringEdit extends BaseEdit { static compose(edits: StringEdit[]) { return edits[0]; } }\n\
         export function apply(a: StringEdit, b: StringEdit) { return a.compose(b); }\n\
         export class Viewer { repaint() { return 1; } }\n\
         export function draw(v: any) { return v.repaint(); }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "BaseEdit.compose", "web/edit.ts"), ["web/edit.ts:3 confirmed"]);
    assert_eq!(callers_of(&index, "Viewer.repaint", "web/edit.ts"), ["web/edit.ts:5 unconfirmed"]);
    assert_eq!(callers_of(&index, "Canvas.repaint", "src/lib.rs"), ["src/lib.rs:3 confirmed"]);
    let request = Request { name: Some("Viewer.repaint".into()), file: Some("web/edit.ts".into()), limit: 100, cursor: None, source: false, snippets: false, ..Default::default() };
    let answer = find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap();
    assert_eq!(answer["unconfirmed_candidates"]["count"], 1, "{answer}");
}

/// Import rows carry no block, so a local that two `use` declarations bind to different paths (one per function) is linked to neither.
#[test]
fn a_rust_alias_bound_differently_in_two_functions_links_to_neither() {
    let bench = Bench::new("rust-alias-blocks");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/lib.rs",
        "pub mod f {\n    pub fn one() -> u8 { 1 }\n    pub fn two() -> u8 { 2 }\n}\n\
         pub fn call_one() -> u8 {\n    use crate::f::one as pick;\n    pick()\n}\n\
         pub fn call_two() -> u8 {\n    use crate::f::two as pick;\n    pick()\n}\n\
         pub fn call_both() -> u8 {\n    use crate::f::one as only;\n    only() + crate::f::two()\n}\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "one", "src/lib.rs"), ["src/lib.rs:15 confirmed"]);
    assert_eq!(callers_of(&index, "two", "src/lib.rs"), ["src/lib.rs:15 confirmed"]);
}

/// A path through such a local (`mpsc::channel()`) is linked by the `use` of the block it is in. Elsewhere it is what the file's `use` names.
#[test]
fn a_rust_path_through_a_module_name_bound_differently_in_a_function_links_by_its_block() {
    let bench = Bench::new("rust-alias-paths");
    bench.write("Cargo.toml", "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/lib.rs",
        "pub mod sync {\n    pub mod mpsc {\n        pub fn channel() -> u8 { 1 }\n        pub struct Sender;\n        impl Sender {\n            pub fn send(&self) {}\n        }\n    }\n}\n",
    );
    bench.write(
        "tests/t.rs",
        "use std::sync::mpsc;\n\
         fn theirs() {\n    let _ = mpsc::channel::<u8>();\n}\n\
         fn ours() -> u8 {\n    use tool::sync::mpsc;\n    mpsc::channel()\n}\n\
         fn hold(tx: mpsc::Sender<u8>) {\n    tx.send(1).unwrap();\n}\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "channel", "src/lib.rs"), ["tests/t.rs:7 confirmed"]);
    assert_eq!(outside_calls(&index, "channel", "src/lib.rs"), 1);
    assert_eq!((callers_of(&index, "send", "src/lib.rs"), outside_calls(&index, "send", "src/lib.rs")), (vec![], 1));
}

/// A file that no `mod` names can still name what its package can: its library and its dependencies. `automod::dir!` names the files of a folder so.
#[test]
fn a_rust_file_no_module_names_links_through_its_packages_crates() {
    let mut bench = Bench::new("rust-no-module");
    let manifest = "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dev-dependencies]\nautomod = \"1\"\n";
    bench.write("Cargo.toml", manifest);
    bench.write("src/lib.rs", "pub struct Command;\nimpl Command {\n    pub fn new() -> Command { Command }\n    pub fn arg(self) -> Command { self }\n}\n");
    bench.write("tests/builder/main.rs", "automod::dir!(\"tests/builder\");\n");
    bench.write("tests/builder/help.rs", "use tool::Command;\nfn setup() {\n    Command::new().arg();\n}\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "new", "src/lib.rs"), ["tests/builder/help.rs:3 confirmed"]);
    assert_eq!(callers_of(&index, "arg", "src/lib.rs"), ["tests/builder/help.rs:3 confirmed"]);
    let manifest = bench.write("Cargo.toml", &manifest.replace("\"tool\"", "\"other\""));
    bench.check(&mut index, &[manifest], "the library is called something else");
    assert_eq!(callers_of(&index, "new", "src/lib.rs"), ["tests/builder/help.rs:3 unconfirmed"]);
}

/// A path whose first name a `use` binds (`use std::io; io::stderr()`) does not start at the crate's own module of that name.
#[test]
fn a_rust_path_through_a_used_name_does_not_fall_back_to_the_crates_module() {
    let bench = Bench::new("rust-used-head");
    bench.write("Cargo.toml", "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "pub mod io;\npub mod out;\n");
    bench.write("src/io/mod.rs", "pub fn stderr() -> u8 {\n    1\n}\n");
    bench.write("src/out.rs", "use std::io;\npub fn print() {\n    let _ = io::stderr();\n}\n");
    let index = bench.open();
    assert_eq!(callers_of(&index, "stderr", "src/io/mod.rs"), Vec::<String>::new());
}

/// A path ending in a name a module re-exports from a child module of the same name (`mod canonicalize; pub use self::canonicalize::canonicalize;`) is the item.
#[test]
fn a_rust_path_to_an_item_reexported_from_a_same_named_module_links_to_the_item() {
    let bench = Bench::new("rust-reexport-same-name");
    bench.write("Cargo.toml", "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "pub mod fs;\n");
    bench.write("src/fs/mod.rs", "mod canonicalize;\npub use self::canonicalize::canonicalize;\n");
    bench.write("src/fs/canonicalize.rs", "pub fn canonicalize() -> u8 {\n    1\n}\n");
    bench.write("tests/t.rs", "use tool::fs;\nfn run() -> u8 {\n    fs::canonicalize()\n}\n");
    let index = bench.open();
    assert_eq!(callers_of(&index, "canonicalize", "src/fs/canonicalize.rs"), ["tests/t.rs:3 confirmed"]);
}

/// Method calls on a closure parameter and a `match`/`if let` binding link through types another file writes.
#[test]
fn rust_receivers_bound_by_closures_patterns_and_iterators_link_across_files() {
    let bench = Bench::new("rust-receivers");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n    pub fn radius(&self) -> f64 { 1.0 }\n}\n\
         pub struct Bag {\n    pub items: Vec<Circle>,\n    pub one: Option<Circle>,\n}\n\
         impl Bag {\n    pub fn first(&self) -> Option<Circle> { None }\n}\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\nuse shape::Bag;\n\
         pub fn each(bag: &Bag) -> f64 {\n    bag.items.iter().map(|c| c.radius()).sum()\n}\n\
         pub fn option(bag: &Bag) -> bool {\n    bag.first().is_some_and(|c| c.radius() > 0.0)\n}\n\
         pub fn arm(bag: &Bag) -> f64 {\n    match bag.first() {\n        Some(c) => c.radius(),\n        None => 0.0,\n    }\n}\n\
         pub fn by_ref(bag: &Bag) -> f64 {\n    if let Some(ref c) = bag.one { c.radius() } else { 0.0 }\n}\n",
    );
    let index = bench.open();
    assert_eq!(
        callers_of(&index, "radius", "src/shape.rs"),
        ["src/lib.rs:4 confirmed", "src/lib.rs:7 confirmed", "src/lib.rs:11 confirmed", "src/lib.rs:16 confirmed"]
    );
}

/// Methods link on types written in an inline module, made by a macro call, and given an `impl` through a path.
#[test]
fn rust_methods_link_on_inline_macro_made_and_path_named_types() {
    let bench = Bench::new("rust-type-places");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub mod flat {\n\
         \x20   pub struct Square;\n\
         \x20   impl Square {\n\
         \x20       pub fn side(&self) -> f64 { 1.0 }\n\
         \x20   }\n\
         }\n\
         macro_rules! make { ($name:ident) => { pub struct $name; }; }\n\
         make!(Disc);\n\
         impl Disc {\n\
         \x20   pub fn width(&self) -> f64 { 1.0 }\n\
         }\n\
         pub struct Ring;\n",
    );
    bench.write(
        "src/more.rs",
        "use crate::shape;\n\
         impl shape::Ring {\n\
         \x20   pub fn gap(&self) -> f64 { 1.0 }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod more;\n\
         pub mod shape;\n\
         use shape::{flat, Disc, Ring};\n\
         pub fn all(s: &flat::Square, d: &Disc, r: &Ring) -> f64 {\n\
         \x20   let a = s.side();\n\
         \x20   let b = d.width();\n\
         \x20   a + b + r.gap()\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "side", "src/shape.rs"), ["src/lib.rs:5 confirmed"]);
    assert_eq!(callers_of(&index, "width", "src/shape.rs"), ["src/lib.rs:6 confirmed"]);
    assert_eq!(callers_of(&index, "gap", "src/more.rs"), ["src/lib.rs:7 confirmed"]);
}

/// A method the type does not have is looked up on the `Deref` target, but the type's own and derived methods come first.
#[test]
fn rust_methods_go_through_deref_after_the_types_own() {
    let bench = Bench::new("rust-deref");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         \x20   pub fn name(&self) -> u8 { 1 }\n\
         }\n\
         impl Clone for Circle {\n\
         \x20   fn clone(&self) -> Self { Circle }\n\
         }\n\
         #[derive(Clone)]\n\
         pub struct Guard {\n\
         \x20   inner: std::rc::Rc<Circle>,\n\
         }\n\
         impl Guard {\n\
         \x20   pub fn name(&self) -> u8 { 2 }\n\
         }\n\
         impl std::ops::Deref for Guard {\n\
         \x20   type Target = Circle;\n\
         \x20   fn deref(&self) -> &Circle { &self.inner }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Guard;\n\
         pub fn read(guard: &Guard) -> f64 {\n\
         \x20   guard.name();\n\
         \x20   let _copy = guard.clone();\n\
         \x20   guard.radius()\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:6 confirmed"]);
    assert_eq!(callers_of(&index, "clone", "src/shape.rs"), ["src/lib.rs:5 unconfirmed"]);
}

/// The value of a function that returns its type parameter has the type written in the turbofish.
#[test]
fn rust_turbofish_types_the_value_of_a_generic_function() {
    let bench = Bench::new("rust-turbofish");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         }\n\
         pub struct Bag;\n\
         impl Bag {\n\
         \x20   pub fn find<T>(&self) -> Option<T> { None }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::{Bag, Circle};\n\
         pub fn read(bag: &Bag) -> Option<f64> {\n\
         \x20   let circle = bag.find::<Circle>()?;\n\
         \x20   Some(circle.radius())\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:5 confirmed"]);
}

/// The value of `and_then`, `find_map` and a local closure is what the closure makes.
#[test]
fn rust_values_made_by_closures_link() {
    let bench = Bench::new("rust-closure-results");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         }\n\
         pub struct Bag;\n\
         impl Bag {\n\
         \x20   pub fn first(&self) -> Option<Circle> { None }\n\
         \x20   pub fn cast(from: u8) -> Option<Bag> { None }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Bag;\n\
         pub fn through(bag: Option<&Bag>) -> Option<f64> {\n\
         \x20   let circle = bag.and_then(|b| b.first())?;\n\
         \x20   Some(circle.radius())\n\
         }\n\
         pub fn path(ids: &[u8]) -> Option<f64> {\n\
         \x20   let bag = ids.iter().copied().find_map(Bag::cast)?;\n\
         \x20   let circle = bag.first()?;\n\
         \x20   Some(circle.radius())\n\
         }\n\
         pub fn local(bag: &Bag) -> Option<f64> {\n\
         \x20   let take = |b: &Bag| b.first();\n\
         \x20   let circle = take(bag)?;\n\
         \x20   Some(circle.radius())\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:5 confirmed", "src/lib.rs:10 confirmed", "src/lib.rs:15 confirmed"]);
}

/// Of the modules and functions `#[cfg]` writes twice, calls link to the ones a default linux build has.
#[test]
fn rust_cfg_picks_the_items_of_the_default_build() {
    let bench = Bench::new("rust-cfg");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/sync/mod.rs",
        "#[cfg(custom)]\n\
         mod fake;\n\
         #[cfg(custom)]\n\
         pub use self::fake::*;\n\
         #[cfg(not(custom))]\n\
         mod real;\n\
         #[cfg(not(custom))]\n\
         pub use self::real::*;\n",
    );
    bench.write(
        "src/sync/fake.rs",
        "pub struct Lock;\n\
         impl Lock {\n\
         \x20   pub fn take(&self) {}\n\
         }\n",
    );
    bench.write(
        "src/sync/real.rs",
        "pub struct Lock;\n\
         impl Lock {\n\
         \x20   pub fn take(&self) {}\n\
         \x20   #[cfg(target_os = \"windows\")]\n\
         \x20   pub fn wait(&self) {}\n\
         \x20   #[cfg(not(target_os = \"windows\"))]\n\
         \x20   pub fn wait(&self) {}\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod sync;\n\
         use sync::Lock;\n\
         pub fn run(lock: &Lock) {\n\
         \x20   lock.take();\n\
         \x20   lock.wait();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "take", "src/sync/real.rs"), ["src/lib.rs:4 confirmed"]);
    assert_eq!(callers_of(&index, "take", "src/sync/fake.rs"), [""; 0]);
}

/// A trait implemented for a type and for `Option` of it: the receiver's type says which one is called.
#[test]
fn rust_trait_methods_also_on_the_option_link_by_the_wrapper() {
    let bench = Bench::new("rust-wrapped-impl");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n",
    );
    bench.write(
        "src/ext.rs",
        "use crate::shape::Circle;\n\
         pub trait Named {\n\
         \x20   fn named(&self) -> bool;\n\
         }\n\
         impl Named for Circle {\n\
         \x20   fn named(&self) -> bool { true }\n\
         }\n\
         impl Named for Option<Circle> {\n\
         \x20   fn named(&self) -> bool { self.is_some() }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod ext;\n\
         pub mod shape;\n\
         use ext::Named;\n\
         use shape::Circle;\n\
         pub fn run(circle: &Circle, maybe: Option<Circle>) -> bool {\n\
         \x20   circle.named() && maybe.named()\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "named", "src/ext.rs"), ["src/lib.rs:6 confirmed"]);
}

/// A closure parameter has the type the called function writes in `impl FnOnce(&mut Circle)`, `F: Fn(&Self)` or a boxed closure.
#[test]
fn rust_closure_parameters_take_the_type_the_called_function_writes() {
    let bench = Bench::new("rust-handed");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         }\n\
         pub struct Bag;\n\
         impl Bag {\n\
         \x20   pub fn edit(&mut self, times: u8, change: impl FnOnce(&mut Circle)) {}\n\
         \x20   pub fn each<F>(&self, f: F) where F: for<'a> Fn(&'a Circle, u8) -> bool {}\n\
         \x20   pub fn later(&mut self, f: Box<dyn FnOnce(&mut Circle) + Send>) {}\n\
         \x20   pub fn with(f: impl Fn(&Circle)) {}\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Bag;\n\
         pub fn run(bag: &mut Bag) {\n\
         \x20   bag.edit(2, |circle| { circle.radius(); });\n\
         \x20   bag.each(|circle, _| circle.radius() > 0.0);\n\
         \x20   bag.later(Box::new(|circle| { circle.radius(); }));\n\
         \x20   Bag::with(|circle| { circle.radius(); });\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:4 confirmed", "src/lib.rs:5 confirmed", "src/lib.rs:6 confirmed", "src/lib.rs:7 confirmed"]);
}

/// The closure of `Option::map` gets the value itself, also where the type is read without `Option`. A type with its own `map` decides nothing.
#[test]
fn rust_option_map_hands_the_value_to_its_closure() {
    let bench = Bench::new("rust-option-map");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         }\n\
         pub struct Own;\n\
         impl Own {\n\
         \x20   pub fn map<T>(&self, f: impl Fn(u8) -> T) {}\n\
         \x20   pub fn side(&self) -> f64 { 1.0 }\n\
         }\n\
         pub struct Bag;\n\
         impl Bag {\n\
         \x20   pub fn first(&self) -> Option<Circle> { None }\n\
         \x20   pub fn own(&self) -> Own { Own }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Bag;\n\
         pub fn run(bag: &Bag) -> Option<f64> {\n\
         \x20   bag.own().map(|own| own.side());\n\
         \x20   bag.first().as_ref().map(|circle| circle.radius())\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:5 confirmed"]);
    // `own` is a u8.
    assert_eq!((callers_of(&index, "side", "src/shape.rs"), outside_calls(&index, "side", "src/shape.rs")), (vec![], 1));
}

/// Names bound by variants with several or named fields, by a struct pattern and by a variant named alone have the written field types.
#[test]
fn rust_names_bound_by_variant_and_struct_patterns_link() {
    let bench = Bench::new("rust-variants");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         }\n\
         pub enum Shape {\n\
         \x20   Pair(u8, Circle),\n\
         \x20   Named { inner: Box<Circle>, size: u8 },\n\
         }\n\
         pub struct Bag {\n\
         \x20   pub one: Circle,\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::{Bag, Circle, Shape};\n\
         pub enum Local { Alone(Circle), Empty }\n\
         pub fn arms(shape: &Shape) -> f64 {\n\
         \x20   match shape {\n\
         \x20       Shape::Pair(_, circle) => circle.radius(),\n\
         \x20       Shape::Named { ref inner, .. } => inner.radius(),\n\
         \x20   }\n\
         }\n\
         pub fn fields(bag: Bag) -> f64 {\n\
         \x20   let Bag { one } = bag;\n\
         \x20   one.radius()\n\
         }\n\
         pub fn alone(local: &Local) -> f64 {\n\
         \x20   use Local::*;\n\
         \x20   match local {\n\
         \x20       Alone(ref circle) => circle.radius(),\n\
         \x20       Empty => 0.0,\n\
         \x20   }\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:6 confirmed", "src/lib.rs:7 confirmed", "src/lib.rs:12 confirmed", "src/lib.rs:17 confirmed"]);
}

/// `self.field` written with a type parameter, and `**self` in an `impl` on a pointer, are what the `impl` bounds the parameter by.
#[test]
fn rust_bounds_of_an_impl_type_generic_fields_and_dereferenced_self() {
    let bench = Bench::new("rust-impl-bounds");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub trait Area {\n\
         \x20   fn area(&self) -> f64;\n\
         }\n\
         impl<A: Area> Area for Box<A> {\n\
         \x20   fn area(&self) -> f64 { (**self).area() }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Area;\n\
         pub struct Frame<T, S> {\n\
         \x20   tag: T,\n\
         \x20   inner: S,\n\
         }\n\
         impl<T, S: Area + Clone> Frame<T, S> {\n\
         \x20   pub fn total(&self) -> f64 {\n\
         \x20       self.inner.area()\n\
         \x20   }\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "area", "src/shape.rs"), ["src/lib.rs:9 confirmed", "src/shape.rs:5 confirmed"]);
}

/// `where P::Target: Reads` and `I: Iterator<Item = T>, T: Make` bound what an associated type gives, and the types of the library that wrap an iterator or a value are read as written.
#[test]
fn rust_bounds_of_associated_types_and_library_types_around_a_value() {
    let bench = Bench::new("rust-bounds-items");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/lib.rs",
        "use std::ops::{Deref, DerefMut};\n\
         use std::pin::Pin;\n\
         pub trait Reads { fn poll_read(self: Pin<&mut Self>, n: usize) -> usize; }\n\
         pub trait Make { fn make(n: usize) -> Self; fn show(&self) -> usize; }\n\
         pub trait Owns { type Owned; }\n\
         impl<P> Reads for Pin<P> where P: DerefMut, P::Target: Reads {\n\
         \x20   fn poll_read(self: Pin<&mut Self>, n: usize) -> usize { self.as_deref_mut().poll_read(n) }\n\
         }\n\
         pub fn owned<T: Owns>(n: usize) -> T::Owned where T::Owned: Make { T::Owned::make(n) }\n\
         pub fn items<I, T>(mut i: I) -> usize where I: Iterator<Item = T>, T: Make {\n\
         \x20   match i.next() { Some(one) => one.show(), None => 0 }\n\
         }\n\
         pub fn own<I>(mut i: I) -> usize where I: Iterator, I::Item: Make {\n\
         \x20   match i.next() { Some(one) => one.show(), None => 0 }\n\
         }\n\
         pub struct Held<I: Iterator> { one: std::iter::Fuse<I>, two: std::iter::Peekable<I>, three: std::num::Wrapping<Real> }\n\
         pub struct Real;\n\
         impl Real { pub fn go(&self) {} }\n\
         impl<I: Iterator<Item = Real>> Held<I> {\n\
         \x20   pub fn run(&mut self) { if let Some(a) = self.one.next() { a.go(); } if let Some(b) = self.two.peek() { b.go(); } self.three.0.go(); }\n\
         }\n\
         pub fn chain(all: Vec<Real>) { for (_, x) in all.iter().peekable().enumerate() { x.go(); } let mut p = all.iter().peekable(); while let Some(y) = p.next() { y.go(); p.peek().unwrap().go(); } }\n",
    );
    let index = bench.open();
    let lines = |name: &str| -> Vec<String> { callers_of(&index, name, "src/lib.rs").into_iter().filter(|caller| caller.ends_with(" confirmed")).collect() };
    assert_eq!(lines("poll_read"), ["src/lib.rs:7 confirmed"]);
    assert_eq!(lines("make"), ["src/lib.rs:9 confirmed"]);
    assert_eq!(lines("show"), ["src/lib.rs:11 confirmed", "src/lib.rs:14 confirmed"]);
    assert_eq!(lines("go"), ["src/lib.rs:20 confirmed", "src/lib.rs:22 confirmed"]);
}

/// Elements of a returned `Vec` and of a constant slice, `super::` in an inline module and functions called through a type alias link.
#[test]
fn rust_elements_super_paths_and_aliases_link() {
    let bench = Bench::new("rust-small");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn new() -> Circle { Circle }\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         }\n\
         pub trait Named {\n\
         \x20   fn label(&self) -> u8;\n\
         }\n\
         pub type Round = Circle;\n\
         pub const ALL: &[&dyn Named] = &[];\n\
         pub fn all() -> Vec<Circle> { Vec::new() }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::{all, Round, ALL};\n\
         pub fn run() -> f64 {\n\
         \x20   let circles = all();\n\
         \x20   for one in ALL { one.label(); }\n\
         \x20   Round::new();\n\
         \x20   circles[0].radius()\n\
         }\n\
         pub fn helper() {}\n\
         mod tests {\n\
         \x20   fn check() { super::helper(); }\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:7 confirmed"]);
    assert_eq!(callers_of(&index, "label", "src/shape.rs"), ["src/lib.rs:5 confirmed"]);
    assert_eq!(callers_of(&index, "new", "src/shape.rs"), ["src/lib.rs:6 confirmed"]);
    assert_eq!(outside_calls(&index, "new", "src/shape.rs"), 1);
    assert_eq!(callers_of(&index, "helper", "src/lib.rs"), ["src/lib.rs:11 confirmed"]);
}

/// Types keep their type arguments: through fields, returned values, closures, associated types, trait defaults and what a type dereferences to.
#[test]
fn rust_type_arguments_are_followed() {
    let bench = Bench::new("rust-type-arguments");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "use std::collections::HashMap;\n\
         use std::ops::Deref;\n\
         pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> u8 { 1 }\n\
         }\n\
         pub struct Square;\n\
         impl Square {\n\
         \x20   pub fn radius(&self) -> u8 { 2 }\n\
         }\n\
         pub struct Holder<T> { pub items: Vec<T>, pub named: HashMap<String, T> }\n\
         impl<T> Holder<T> {\n\
         \x20   pub fn first(&self) -> Option<&T> { self.items.first() }\n\
         \x20   pub fn each(&self, mut f: impl FnMut(&T)) { self.items.iter().for_each(|one| f(one)) }\n\
         }\n\
         pub struct Guard<T>(T);\n\
         impl<T> Deref for Guard<T> {\n\
         \x20   type Target = T;\n\
         \x20   fn deref(&self) -> &T { &self.0 }\n\
         }\n\
         pub trait Source {\n\
         \x20   type Item;\n\
         \x20   fn pull(&self) -> Self::Item;\n\
         \x20   fn again(&self) -> Self::Item { self.pull() }\n\
         }\n\
         impl Source for Square {\n\
         \x20   type Item = Circle;\n\
         \x20   fn pull(&self) -> Circle { Circle }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::{Circle, Guard, Holder, Source, Square};\n\
         pub fn run(circles: Holder<Circle>, squares: &Holder<Square>, guard: Guard<Circle>) {\n\
         \x20   circles.first().unwrap().radius();\n\
         \x20   squares.each(|one| { one.radius(); });\n\
         \x20   for (_, one) in &circles.named { one.radius(); }\n\
         \x20   squares.items.iter().map(|one| one.again()).for_each(|one| { one.radius(); });\n\
         \x20   guard.radius();\n\
         \x20   let pick = |at: usize| &squares.items[at];\n\
         \x20   pick(0).radius();\n\
         }\n\
         pub fn open<T>(one: T, other: &impl Source) {\n\
         \x20   other.pull().radius();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "Circle.radius", "src/shape.rs"), ["src/lib.rs:4 confirmed", "src/lib.rs:6 confirmed", "src/lib.rs:7 confirmed", "src/lib.rs:8 confirmed", "src/lib.rs:13 unconfirmed"]);
    assert_eq!(callers_of(&index, "Square.radius", "src/shape.rs"), ["src/lib.rs:5 confirmed", "src/lib.rs:10 confirmed", "src/lib.rs:13 unconfirmed"]);
}

/// A call depends on files its own file never names: the type a returned value holds, that type's fields, alias, `impl`s and traits. An edit of any of them judges the call again.
#[test]
fn rust_types_read_through_other_files_refresh() {
    let mut bench = Bench::new("rust-far-types");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "pub mod call;\npub mod make;\npub mod held;\npub mod part;\npub mod other;\npub mod ext;\n");
    bench.write(
        "src/call.rs",
        "use crate::ext::Named;\nuse crate::make::make;\npub fn run() {\n    make().inner.radius();\n    make().get().radius();\n    make().get().label();\n    make().each(|one| one.radius());\n}\n",
    );
    bench.write("src/make.rs", "use crate::held::Held;\nuse crate::part::Shape;\npub fn make() -> Held<Shape> { todo!() }\n");
    let held = bench.write(
        "src/held.rs",
        "pub struct Held<T> { pub inner: T }\nimpl<T> Held<T> {\n    pub fn get(&self) -> &T { &self.inner }\n    pub fn each(&self, f: impl Fn(&T)) {}\n}\n",
    );
    let part = bench.write("src/part.rs", "use crate::other::Circle;\npub type Shape = Circle;\npub struct Square;\nimpl Square { pub fn radius(&self) {} }\n");
    let other = bench.write("src/other.rs", "pub struct Circle;\nimpl Circle { pub fn radius(&self) {} }\n");
    let ext = bench.write("src/ext.rs", "use crate::other::Circle;\npub trait Named { fn label(&self) {} }\nimpl Named for Circle {}\n");
    let mut index = bench.open();
    settle(&mut index);
    let radius = |index: &Index, file: &str| callers_of(index, "radius", file);
    let every = ["src/call.rs:4 confirmed", "src/call.rs:5 confirmed", "src/call.rs:7 confirmed"];
    assert_eq!(radius(&index, "src/other.rs"), every);
    assert_eq!(callers_of(&index, "label", "src/ext.rs"), ["src/call.rs:6 confirmed"]);
    for (path, from, to) in [
        (&part, "pub type Shape = Circle;", "pub type Shape = Square;"),
        (&part, "pub type Shape = Square;", "pub type Shape = Circle;"),
        (&held, "pub inner: T", "pub inner: u8"),
        (&held, "pub inner: u8", "pub inner: T"),
        (&held, "-> &T", "-> u8"),
        (&held, "-> u8", "-> &T"),
        (&held, "impl Fn(&T)", "impl Fn(u8)"),
        (&held, "impl Fn(u8)", "impl Fn(&T)"),
        (&other, "pub fn radius(&self)", "pub fn area(&self)"),
        (&other, "pub fn area(&self)", "pub fn radius(&self)"),
        (&ext, "impl Named for Circle {}", ""),
        (&ext, "fn label(&self) {} }\n", "fn label(&self) {} }\nimpl<T> Named for T where T: Clone {}\n"),
        (&ext, "impl<T> Named for T where T: Clone {}", "impl Named for Circle {}"),
    ] {
        let text = fs::read_to_string(path).unwrap();
        assert!(text.contains(from), "{from}");
        fs::write(path, text.replacen(from, to, 1)).unwrap();
        bench.check(&mut index, &[path.clone()], &format!("{from} -> {to}"));
    }
    assert_eq!(radius(&index, "src/other.rs"), every);
    assert_eq!(callers_of(&index, "label", "src/ext.rs"), ["src/call.rs:6 confirmed"]);
}

/// What is given up: a trait not in scope, one of several `impl From`, and `and_then` of a type that has its own.
#[test]
fn rust_types_that_do_not_decide_give_no_link() {
    let bench = Bench::new("rust-undecided-types");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> u8 { 1 }\n\
         \x20   pub fn cast(from: u8) -> Option<Circle> { None }\n\
         \x20   pub fn and_then(self, f: fn(u8) -> Option<Circle>) -> u8 { 1 }\n\
         }\n\
         impl From<u8> for Circle {\n\
         \x20   fn from(of: u8) -> Self { Circle }\n\
         }\n\
         impl From<u16> for Circle {\n\
         \x20   fn from(of: u16) -> Self { Circle }\n\
         }\n\
         pub trait Named {\n\
         \x20   fn label(&self) {}\n\
         }\n\
         impl Named for Circle {}\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Circle;\n\
         pub fn run(circle: Circle, far: other::Thing) {\n\
         \x20   circle.label();\n\
         \x20   Circle::from(1).radius();\n\
         \x20   far.next().and_then(Circle::cast).unwrap().radius();\n\
         \x20   circle.and_then(Circle::cast).unwrap().radius();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "label", "src/shape.rs"), ["src/lib.rs:4 unconfirmed"]);
    assert_eq!(callers_of(&index, "from", "src/shape.rs"), ["src/lib.rs:5 unconfirmed"]);
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:5 confirmed", "src/lib.rs:6 confirmed", "src/lib.rs:7 unconfirmed"]);
}

/// A generic alias leads to its target, and an `impl` for an alias counts for the type arguments it writes.
#[test]
fn rust_generic_aliases_lead_to_their_target() {
    let bench = Bench::new("rust-generic-alias");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Pair<A, B> { pub a: A, pub b: B }\n\
         impl<A, B> Pair<A, B> {\n\
         \x20   pub fn swap(&self) {}\n\
         \x20   pub fn map(&self) {}\n\
         \x20   pub fn node(&self) {}\n\
         }\n\
         pub type Tagged<T> = Pair<u8, T>;\n\
         pub type Id<N> = Tagged<Vec<N>>;\n\
         impl<N> Id<N> {\n\
         \x20   pub fn node(&self) {}\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Tagged;\n\
         pub fn run(one: &Tagged<u16>) {\n\
         \x20   one.swap();\n\
         \x20   one.map();\n\
         \x20   one.node();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "swap", "src/shape.rs"), ["src/lib.rs:4 confirmed"]);
    assert_eq!(callers_of(&index, "map", "src/shape.rs"), ["src/lib.rs:5 confirmed"]);
    assert_eq!(callers_of(&index, "node", "src/shape.rs"), ["src/lib.rs:6 confirmed"]);
}

/// A type's own `map` that returns a `Result` of the type gives that type, not what its closure returns.
#[test]
fn rust_a_types_own_map_gives_what_it_returns() {
    let bench = Bench::new("rust-own-map");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         \x20   pub fn grown(&self) -> Result<Circle, u8> { Err(1) }\n\
         }\n\
         pub struct Frame { circle: Circle }\n\
         impl Frame {\n\
         \x20   pub fn total(&self) -> f64 { 2.0 }\n\
         \x20   pub fn map(&self, change: impl FnOnce(&Circle) -> Result<Circle, u8>) -> Result<Self, u8> { Err(1) }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Frame;\n\
         pub fn run(frame: &Frame) -> Result<f64, u8> {\n\
         \x20   let frame = frame.map(|circle| circle.grown())?;\n\
         \x20   Ok(frame.total())\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "total", "src/shape.rs"), ["src/lib.rs:5 confirmed"]);
}

/// Two calls of one name on a line are told apart, and `Arc::new(x)` is x, except for the `clone` of the `Arc`.
#[test]
fn rust_calls_of_one_name_on_a_line_and_owning_pointers() {
    let bench = Bench::new("rust-same-line");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn new() -> Circle { Circle }\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         \x20   pub fn clone(&self) -> Circle { Circle }\n\
         }\n\
         pub struct Bag;\n\
         impl Bag {\n\
         \x20   pub fn new(circle: Circle) -> Bag { Bag }\n\
         \x20   pub fn size(&self) -> u8 { 1 }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::{Bag, Circle};\n\
         use std::sync::Arc;\n\
         pub fn run() {\n\
         \x20   let bag = Bag::new(Circle::new());\n\
         \x20   bag.size();\n\
         \x20   let circle = Arc::new(Circle::new());\n\
         \x20   circle.radius();\n\
         \x20   let other = circle.clone();\n\
         \x20   other.radius();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "size", "src/shape.rs"), ["src/lib.rs:6 confirmed"]);
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:8 confirmed", "src/lib.rs:10 confirmed"]);
    assert_eq!(callers_of(&index, "clone", "src/shape.rs"), ["src/lib.rs:9 unconfirmed"]);
}

/// A `let` under a `cfg` hides no twin, so a call links as with the first one.
#[test]
fn rust_a_let_under_a_cfg_hides_no_other() {
    let bench = Bench::new("rust-cfg-let");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/lib.rs",
        "pub fn run() -> u8 {\n\
         \x20   #[cfg(debug_assertions)]\n\
         \x20   let error = || 1;\n\
         \x20   #[cfg(not(debug_assertions))]\n\
         \x20   let error = || 2;\n\
         \x20   error()\n\
         }\n",
    );
    let index = bench.open();
    let line: u32 = index.db().query_row("SELECT s.line FROM call c JOIN symbol s ON s.id = c.target WHERE c.name = 'error'", [], |row| row.get(0)).unwrap();
    assert_eq!(line, 3);
}

/// A `use` in a block gives a name its meaning in that block only.
#[test]
fn rust_a_use_in_a_block_counts_in_that_block() {
    let bench = Bench::new("rust-block-use");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/one.rs",
        "pub struct Part;\n\
         impl Part {\n\
         \x20   pub fn make() -> Part { Part }\n\
         \x20   pub fn first(&self) {}\n\
         }\n",
    );
    bench.write(
        "src/two.rs",
        "pub struct Part;\n\
         impl Part {\n\
         \x20   pub fn build() -> Part { Part }\n\
         \x20   pub fn second(&self) {}\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod one;\n\
         pub mod two;\n\
         use one::Part;\n\
         pub fn inner() {\n\
         \x20   use crate::two::Part;\n\
         \x20   let part = Part::build();\n\
         \x20   part.second();\n\
         }\n\
         pub fn outer() {\n\
         \x20   let part = Part::make();\n\
         \x20   part.first();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "second", "src/two.rs"), ["src/lib.rs:7 confirmed"]);
    assert_eq!(callers_of(&index, "first", "src/one.rs"), ["src/lib.rs:11 confirmed"]);
    assert_eq!(callers_of(&index, "make", "src/one.rs"), ["src/lib.rs:10 confirmed"]);
}

/// Two star imports of a parent go through one `use` (`ast`): the second is followed like the first. A name a `use` binds hides what a star import brings, also when it leads out of the repository.
#[test]
fn rust_star_imports_through_the_same_use_are_all_followed() {
    let bench = Bench::new("rust-stars");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "mod ast;\nmod prec;\n");
    bench.write("src/ast.rs", "pub enum Logic { And(u8) }\npub enum Arith { Add(u8) }\npub fn made() {}\npub fn kept() {}\n");
    bench.write("src/prec.rs", "mod tests;\nuse crate::ast;\nuse ast::Logic::*;\nuse ast::Arith::*;\nuse ast::*;\nuse outside::made;\n");
    bench.write("src/prec/tests.rs", "use super::*;\nfn run() {\n    And(1);\n    Add(2);\n    kept();\n    made();\n}\n");
    let index = bench.open();
    let callers = |name: &str| callers_of(&index, name, "src/ast.rs");
    assert_eq!(callers("And"), ["src/prec/tests.rs:3 confirmed"]);
    assert_eq!(callers("Add"), ["src/prec/tests.rs:4 confirmed"]);
    assert_eq!(callers("kept"), ["src/prec/tests.rs:5 confirmed"]);
    assert_eq!(callers("made"), [] as [&str; 0], "`use outside::made` hides the star import's");
}

/// A name used without a call gets an import row of its own. That row says nothing new about calls: a variant is no type, a star import does not hide `String`, `Outer.Item` imports no `Item`.
#[test]
fn names_used_without_a_call_do_not_move_call_links() {
    let bench = Bench::new("uses-links");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "mod found;\nmod shape;\nuse shape::Shape;\nfn run(sides: Option<u8>) {\n    let round = Shape::Round(1);\n    round.area();\n    sides.map(Shape::Round);\n}\n");
    bench.write(
        "src/shape.rs",
        "pub enum Shape { Round(u8) }\nimpl Shape {\n    pub fn area(&self) {}\n}\npub struct Round;\nimpl Round {\n    pub fn area(&self) {}\n}\n\
         pub struct String;\nimpl String {\n    pub fn copy(&self) {}\n}\n",
    );
    bench.write("src/found.rs", "const _: () = {\n    use crate::shape::*;\n};\nstruct Found { text: String }\nfn run(found: Found) {\n    found.text.copy();\n}\n");
    bench.write("src/main.rs", "mod held {\n    struct Held;\n    impl Held {\n        fn with(&self) {}\n        fn kept(&self) {}\n    }\n    thread_local! {\n        static HELD: Held = const { Held };\n    }\n    fn run() {\n        HELD.with(|held| held.kept());\n    }\n}\n");
    bench.write("java/a/Outer.java", "package a;\n\npublic class Outer {\n    public static class Item {}\n}\n");
    bench.write("java/b/Use.java", "package b;\n\nimport a.Outer;\nimport outside.Item;\n\nclass Use {\n    Outer.Item kept;\n    Object made() { return new Item(); }\n}\n");
    let index = bench.open();
    let confirmed = |name: &str, file: &str| callers_of(&index, name, file).into_iter().filter(|site| site.ends_with(" confirmed")).collect::<Vec<_>>();
    assert_eq!(confirmed("Shape.area", "src/shape.rs"), ["src/lib.rs:6 confirmed"]);
    assert_eq!(confirmed("Round.area", "src/shape.rs"), [] as [&str; 0], "`Shape::Round` is no type");
    assert_eq!(confirmed("String.copy", "src/shape.rs"), [] as [&str; 0], "`String` is the prelude's");
    assert_eq!(confirmed("Held.with", "src/main.rs"), [] as [&str; 0], "`with` is LocalKey's");
    assert_eq!(confirmed("Held.kept", "src/main.rs"), ["src/main.rs:11 confirmed"]);
    assert_eq!(confirmed("Outer.Item", "java/a/Outer.java"), [] as [&str; 0], "`Item` is imported from outside");
}

/// A file can use the package's type and hold another type of that name. What it writes in its own type is no member of the package's.
#[test]
fn members_of_a_nested_type_are_not_those_of_the_packages_type_of_that_name() {
    let bench = Bench::new("same-name");
    bench.write("java/p/Beta.java", "package p;\n\ninterface Beta {\n    void own();\n}\n");
    bench.write(
        "java/p/Wrap.java",
        "package p;\n\nclass Wrap implements Beta {\n    static class Beta extends Base {\n        void delta() {}\n        void own() {}\n        void run() { own(); }\n    }\n    public void own() {}\n}\nclass Other {\n    Beta kept;\n}\n",
    );
    bench.write("java/p/Base.java", "package p;\n\nclass Base {}\n");
    bench.write("java/p/Use.java", "package p;\n\nclass Use {\n    void use(Beta beta) {\n        beta.delta();\n        beta.own();\n    }\n}\n");
    // Opening compares the answers judged while indexing with those judged when asked.
    let index = bench.open();
    assert_eq!(callers_of(&index, "Beta.delta", "java/p/Wrap.java"), ["java/p/Use.java:5 unconfirmed"]);
    assert_eq!(callers_of(&index, "Beta.own", "java/p/Wrap.java"), ["java/p/Wrap.java:7 confirmed"]);
    assert_eq!(callers_of(&index, "Beta.own", "java/p/Beta.java"), ["java/p/Use.java:6 confirmed"]);
    // The package's type is used by the class that has it as an ancestor and by the field of the other class.
    assert_eq!(uses_of(&index, "Beta", "java/p/Beta.java"), ["java/p/Use.java:4 type", "java/p/Wrap.java:3 implements", "java/p/Wrap.java:12 type"]);
}

/// A path starts at a module `use super::*` brings in, and a blanket `impl` gives its trait to whatever has the bound.
#[test]
fn rust_star_imported_modules_and_blanket_impls_link() {
    let bench = Bench::new("rust-blanket");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/lib.rs",
        "mod grammar;\n\
         pub mod edit;\n\
         pub mod node;\n",
    );
    bench.write(
        "src/node.rs",
        "pub trait Node {\n\
         \x20   fn text(&self) -> u8;\n\
         }\n\
         pub struct Item;\n\
         impl Node for Item {\n\
         \x20   fn text(&self) -> u8 { 1 }\n\
         }\n",
    );
    bench.write(
        "src/edit.rs",
        "use crate::node::Node;\n\
         pub trait NodeExt: Node + Sized {\n\
         \x20   fn indent(&self) -> Self;\n\
         \x20   fn take(&self) {}\n\
         }\n\
         impl<N: Node> NodeExt for N {}\n",
    );
    bench.write(
        "src/grammar.rs",
        "mod args;\n\
         mod paths;\n\
         use crate::edit::NodeExt;\n\
         use crate::node::{Item, Node};\n",
    );
    bench.write(
        "src/grammar/paths.rs",
        "use super::*;\n\
         pub(super) fn parse() -> Item { Item }\n",
    );
    bench.write(
        "src/grammar/args.rs",
        "use super::*;\n\
         fn run() {\n\
         \x20   let item = paths::parse();\n\
         \x20   let item = item.indent();\n\
         \x20   item.text();\n\
         \x20   item.take();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "parse", "src/grammar/paths.rs"), ["src/grammar/args.rs:3 confirmed"]);
    assert_eq!(callers_of(&index, "indent", "src/edit.rs"), ["src/grammar/args.rs:4 confirmed"]);
    assert_eq!(callers_of(&index, "text", "src/node.rs"), ["src/grammar/args.rs:5 confirmed"]);
    assert_eq!(callers_of(&index, "take", "src/edit.rs"), ["src/grammar/args.rs:6 confirmed"]);
}

/// A returned tuple naming a type parameter still gives its other elements; the parameter's own element links nowhere.
#[test]
fn rust_a_returned_tuple_with_a_type_parameter_gives_its_other_elements() {
    let bench = Bench::new("rust-generic-tuple");
    bench.write("Cargo.toml", "[package]\nname = \"tool\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/editor.rs",
        "pub struct Editor;\n\
         impl Editor {\n    pub fn with<T>(root: &T) -> (Self, T) { todo!() }\n    pub fn replace(&self) {}\n}\n\
         pub struct Held<K>(K);\n\
         impl<K> Held<K> {\n    pub fn split(self) -> Option<(K, Editor)> { None }\n    pub fn text(&self) {}\n}\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod editor;\nuse editor::{Editor, Held};\n\
         pub fn run(node: Held<u8>) {\n    let (editor, root) = Editor::with(&node);\n    editor.replace();\n    root.text();\n    let (_key, other) = node.split().unwrap();\n    other.replace();\n}\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "replace", "src/editor.rs"), ["src/lib.rs:5 confirmed", "src/lib.rs:8 confirmed"]);
    assert_eq!(callers_of(&index, "text", "src/editor.rs"), ["src/lib.rs:6 confirmed"]);
}

/// A `let` whose value is a `match`, an `if` or a block has the type of a branch that is read.
#[test]
fn rust_a_branch_gives_the_type_of_the_value() {
    let bench = Bench::new("rust-branches");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Circle;\n\
         impl Circle {\n\
         \x20   pub fn radius(&self) -> f64 { 1.0 }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::Circle;\n\
         fn make() -> Circle { Circle }\n\
         pub fn run(found: Option<Circle>, big: bool) {\n\
         \x20   let one = match found {\n\
         \x20       Some(circle) => circle,\n\
         \x20       None => return,\n\
         \x20   };\n\
         \x20   one.radius();\n\
         \x20   let two = if big { make() } else { return };\n\
         \x20   two.radius();\n\
         \x20   let three = {\n\
         \x20       let made = make();\n\
         \x20       made\n\
         \x20   };\n\
         \x20   three.radius();\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:9 confirmed", "src/lib.rs:11 confirmed", "src/lib.rs:16 confirmed"]);
}

/// `Type::from(x)` links nowhere where a macro adds further `From`s, and is still a `Type`.
#[test]
fn rust_a_from_beside_ones_a_macro_makes_does_not_link() {
    let bench = Bench::new("rust-from");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub struct Big;\n\
         pub struct Small;\n\
         pub enum Any { Big(Big), Small(Small) }\n\
         impl From<Big> for Any {\n\
         \x20   fn from(it: Big) -> Self { Any::Big(it) }\n\
         }\n\
         impl_from!(Small for Any);\n\
         impl Any {\n\
         \x20   pub fn size(&self) -> u8 { 1 }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\n\
         use shape::{Any, Small};\n\
         pub fn run(small: Small) -> u8 {\n\
         \x20   Any::from(small).size()\n\
         }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "from", "src/shape.rs"), ["src/lib.rs:4 unconfirmed"]);
    assert_eq!(callers_of(&index, "size", "src/shape.rs"), ["src/lib.rs:4 confirmed"]);
}

/// Calls written inside expression macros (`assert_eq!`, `format!`, `vec!`) link like calls outside them.
#[test]
fn rust_calls_inside_expression_macros_link_like_other_calls() {
    let bench = Bench::new("rust-macro-args");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/shape.rs",
        "pub enum Kind {\n    Round(u8),\n}\npub struct Circle;\n\
         impl Circle {\n    pub fn radius(&self) -> f64 { 1.0 }\n    pub fn kind(&self) -> Kind { Kind::Round(1) }\n}\n\
         pub struct Bag {\n    pub one: Circle,\n}\n\
         impl Bag {\n    pub fn first(&self) -> Circle { Circle }\n}\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod shape;\nuse shape::{Bag, Kind};\n\
         pub fn check(bag: &Bag) -> String {\n    assert_eq!(bag.one.radius(), 1.0);\n    let c = bag.first();\n    let v = vec![c.radius()];\n\
             assert!(matches!(c.kind(), Kind::Round(_)));\n    format!(\"{} {}\", c.radius(), v.len())\n}\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "radius", "src/shape.rs"), ["src/lib.rs:4 confirmed", "src/lib.rs:6 confirmed", "src/lib.rs:8 confirmed"]);
    assert_eq!(callers_of(&index, "kind", "src/shape.rs"), ["src/lib.rs:7 confirmed"]);
}

/// Java and Rust keep what a call is made on in one column, each in its own format. In an index holding both, each language's calls are read by its own rules only.
#[test]
fn java_and_rust_calls_of_one_name_link_next_to_each_other() {
    let bench = Bench::new("java-next-to-rust");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/shape.rs", "pub struct Circle;\nimpl Circle {\n    pub fn size(&self) -> f64 { 1.0 }\n    pub fn twin(&self) -> Circle { Circle }\n}\n");
    bench.write("src/lib.rs", "pub mod shape;\nuse shape::Circle;\npub fn a(c: &Circle) -> f64 {\n    c.twin().size()\n}\n");
    bench.write("java/app/Circle.java", "package app;\npublic class Circle {\n    public double size() { return 1; }\n    public Circle twin() { return this; }\n}\n");
    bench.write("java/app/Use.java", "package app;\nimport java.util.List;\nclass Use {\n    double a(List<Circle> all) {\n        return all.get(0).twin().size();\n    }\n}\n");
    // Opening also compares every link worked out at once, for both languages together, with what was stored chunk by chunk.
    let index = bench.open();
    for name in ["size", "twin"] {
        assert_eq!(callers_of(&index, name, "src/shape.rs"), ["src/lib.rs:4 confirmed"]);
        assert_eq!(callers_of(&index, name, "java/app/Circle.java"), ["java/app/Use.java:5 confirmed"]);
    }
}

/// Functions a top-level namespace exports are called on its name from other files, also when an interface has the same name. What it does not export, and a function of the same name elsewhere, are not.
#[test]
fn functions_a_namespace_exports_link_through_its_name() {
    let mut bench = Bench::new("namespace");
    let event = |once: &str| {
        format!(
            "export interface Event<T> {{ (listener: (e: T) => unknown): void; }}\nexport class Handle {{ close() {{}} }}\nexport function once() {{}}\nexport namespace Event {{\n function hidden() {{}}\n\
             \x20export function {once}(): Handle {{ hidden(); return new Handle(); }}\n export function twice() {{ {once}(); }}\n}}\n"
        )
    };
    bench.write("lib/event.ts", &event("once"));
    bench.write("app/a.ts", "import { Event } from '../lib/event';\nEvent.once().close();\nEvent.twice();\nEvent.hidden();\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "once", "lib/event.ts"), ["app/a.ts:2 confirmed", "lib/event.ts:7 confirmed"]);
    assert_eq!(callers_of(&index, "close", "lib/event.ts"), ["app/a.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "twice", "lib/event.ts"), ["app/a.ts:3 confirmed"]);
    assert_eq!(callers_of(&index, "hidden", "lib/event.ts"), ["lib/event.ts:6 confirmed", "app/a.ts:4 unconfirmed"]);

    let changed = bench.write("lib/event.ts", &event("first"));
    bench.check(&mut index, &[changed], "a namespace's function renamed");
    assert_eq!(callers_of(&index, "close", "lib/event.ts"), ["app/a.ts:2 unconfirmed"]);
}

/// Which method a trait of the repository gives a value: an `impl` for every type that has a trait writes it for them, a type of another crate has it too, and what a `Pin` holds keeps it.
#[test]
fn rust_trait_methods_of_other_crates_types_and_blanket_impls() {
    let bench = Bench::new("rust-trait-values");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/ext.rs",
        "pub trait Shape {}\n\
         pub trait Area { fn area(&self) -> u8; fn twice(&self) -> u8; }\n\
         impl<T: Shape> Area for T {\n\
         \x20   fn area(&self) -> u8 { 1 }\n\
         \x20   fn twice(&self) -> u8 { 2 }\n\
         }\n\
         pub trait Mark { fn mark(self) -> u8; fn seen(&self) -> u8; }\n\
         pub struct Circle;\n\
         impl Shape for Circle {}\n\
         impl Mark for Circle {\n\
         \x20   fn mark(self) -> u8 { 1 }\n\
         \x20   fn seen(&self) -> u8 { 1 }\n\
         }\n\
         impl<T: Shape> Mark for &T {\n\
         \x20   fn mark(self) -> u8 { 2 }\n\
         \x20   fn seen(&self) -> u8 { 2 }\n\
         }\n\
         pub trait Size { fn size(&self) -> u8; }\n\
         impl Size for bytes::Bytes {\n\
         \x20   fn size(&self) -> u8 { self.size() }\n\
         }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod ext;\n\
         pub mod far;\n\
         use ext::{Area, Circle, Mark, Size};\n\
         pub fn run(circle: Circle, bytes: bytes::Bytes) {\n\
         \x20   circle.area();\n\
         \x20   circle.seen();\n\
         \x20   circle.mark();\n\
         \x20   bytes.size();\n\
         \x20   check! { circle => circle.area() };\n\
         }\n",
    );
    bench.write(
        "src/far.rs",
        "use crate::ext::Circle;\n\
         pub struct Square;\n\
         impl crate::ext::Shape for Square {}\n\
         impl crate::ext::Mark for Square { fn mark(self) -> u8 { 3 } fn seen(&self) -> u8 { Circle.seen() } }\n\
         pub fn run(circle: Circle) { circle.seen(); }\n",
    );
    let index = bench.open();
    assert_eq!(callers_of(&index, "area", "src/ext.rs"), ["src/lib.rs:5 confirmed", "src/lib.rs:9 confirmed"]);
    // `impl crate::ext::Mark for Square` brings `Mark` into scope in that `impl` only.
    assert_eq!(callers_of(&index, "Circle.seen", "src/ext.rs"), ["src/far.rs:4 confirmed", "src/lib.rs:6 confirmed", "src/far.rs:5 unconfirmed"]);
    // By value, `mark` is written for `&T` as well. The parameter's type says that `circle` is no reference.
    assert_eq!(callers_of(&index, "Circle.mark", "src/ext.rs"), ["src/lib.rs:7 confirmed"]);
    // `self.size()` in the `impl` is a method `Bytes` has of its own.
    assert_eq!(callers_of(&index, "size", "src/ext.rs"), ["src/lib.rs:8 confirmed", "src/ext.rs:20 unconfirmed"]);
}

/// Names a module gives on: a private `use` counts for every module inside, `#[cfg]` alternatives lead to the one the repository defines, and a name from another crate is that crate's under any path.
#[test]
fn rust_names_other_modules_import_lead_to_their_types() {
    let mut bench = Bench::new("rust-handed-names");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let root = bench.write(
        "src/lib.rs",
        "mod held;\n\
         mod outer;\n\
         mod sync {\n\
         \x20   #[cfg(feature = \"own\")]\n\
         \x20   pub use crate::held::Guard;\n\
         \x20   #[cfg(not(feature = \"own\"))]\n\
         \x20   pub use std::sync::MutexGuard as Guard;\n\
         }\n\
         use crate::held::Held;\n\
         pub use ropey::Rope;\n\
         #[cfg(unix)]\n\
         #[path = \"unix/mod.rs\"]\n\
         mod imp;\n\
         #[cfg(windows)]\n\
         #[path = \"windows.rs\"]\n\
         mod imp;\n",
    );
    bench.write("src/held.rs", "pub struct Held;\nimpl Held { pub fn hold(&self) {} }\npub struct Guard;\nimpl Guard { pub fn guard(&self) {} }\n");
    bench.write("src/outer.rs", "mod inner;\npub trait Lines { fn lines_of(&self); }\nimpl Lines for crate::Rope { fn lines_of(&self) {} }\n");
    bench.write(
        "src/outer/inner.rs",
        "use super::Lines;\n\
         use crate::Held;\n\
         use crate::sync::Guard;\n\
         fn run(held: Held, guard: Guard, rope: ropey::Rope, other: other::Rope) {\n\
         \x20   held.hold();\n\
         \x20   guard.guard();\n\
         \x20   rope.lines_of();\n\
         \x20   other.lines_of();\n\
         }\n",
    );
    bench.write("src/unix/mod.rs", "use crate::held::Held;\npub fn start(held: Held) { held.hold(); }\n");
    bench.write("src/windows.rs", "use crate::held::Held;\npub fn start(held: Held) { held.hold(); }\n");
    let mut index = bench.open();
    settle(&mut index);
    let hold = ["src/outer/inner.rs:5 confirmed", "src/unix/mod.rs:2 confirmed", "src/windows.rs:2 confirmed"];
    let lines = ["src/outer/inner.rs:7 confirmed", "src/outer/inner.rs:8 unconfirmed"];
    assert_eq!(callers_of(&index, "hold", "src/held.rs"), hold);
    assert_eq!(callers_of(&index, "guard", "src/held.rs"), ["src/outer/inner.rs:6 confirmed"]);
    assert_eq!(callers_of(&index, "lines_of", "src/outer.rs"), lines);
    for (from, to) in [
        ("pub use ropey::Rope;", "pub use other::Rope;"),
        ("pub use other::Rope;", "pub use ropey::Rope;"),
        ("use crate::held::Held;", "use crate::held::Guard as Held;"),
        ("use crate::held::Guard as Held;", "use crate::held::Held;"),
    ] {
        let text = fs::read_to_string(&root).unwrap();
        fs::write(&root, text.replacen(from, to, 1)).unwrap();
        bench.check(&mut index, &[root.clone()], &format!("{from} -> {to}"));
        if to.contains("other::Rope") {
            assert_eq!(callers_of(&index, "lines_of", "src/outer.rs"), ["src/outer/inner.rs:8 confirmed", "src/outer/inner.rs:7 unconfirmed"]);
        }
    }
    assert_eq!(callers_of(&index, "hold", "src/held.rs"), hold);
    assert_eq!(callers_of(&index, "lines_of", "src/outer.rs"), lines);
}

/// A trait of the repository given to everything that has another crate's trait (`impl<S: Stream> StreamExt for S`).
#[test]
fn rust_traits_for_what_has_another_crates_trait() {
    let mut bench = Bench::new("rust-outside-bounds");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let ext = bench.write(
        "src/ext.rs",
        "use futures_core::Stream;\n\
         pub trait StreamExt: Stream { fn next(&mut self) {} fn is_terminated(&self) {} }\n\
         impl<S: ?Sized> StreamExt for S where S: Stream {}\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod ext;\n\
         use ext::StreamExt;\n\
         use futures::stream::{FusedStream, Stream};\n\
         struct Ticks;\n\
         impl Stream for Ticks { type Item = u8; }\n\
         struct Plain;\n\
         fn own(mut ticks: Ticks) { ticks.next(); }\n\
         fn bound<S: Stream<Item = u8>>(mut s: S) { s.next(); }\n\
         fn above(mut s: impl FusedStream) { s.next(); }\n\
         fn pinned(s: Ticks) {\n\
         \x20   tokio::pin!(s);\n\
         \x20   s.next();\n\
         }\n\
         fn plain(mut p: Plain) { p.next(); }\n\
         fn more<S: Stream + other::Buffered>(mut s: S) { s.next(); }\n\
         fn theirs(s: impl FusedStream) { s.is_terminated(); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    let next = [7, 8, 9, 12].map(|line| format!("src/lib.rs:{line} confirmed")).into_iter().chain([14, 15].map(|line| format!("src/lib.rs:{line} unconfirmed"))).collect::<Vec<_>>();
    assert_eq!(callers_of(&index, "next", "src/ext.rs"), next);
    // `other::Buffered` may have a `next` of its own, and `FusedStream` has an `is_terminated`: a bound's methods come first.
    assert_eq!(callers_of(&index, "is_terminated", "src/ext.rs"), ["src/lib.rs:16 unconfirmed"]);
    let text = fs::read_to_string(&ext).unwrap();
    fs::write(&ext, text.replace("where S: Stream {}", "where S: other::Buffered {}")).unwrap();
    bench.check(&mut index, &[ext.clone()], "the trait goes to what has another trait");
    // Only the bound of line 15 has it now, and `Stream` is known to have no `next`.
    let confirmed: Vec<String> = callers_of(&index, "next", "src/ext.rs").into_iter().filter(|line| line.ends_with(" confirmed")).collect();
    assert_eq!(confirmed, ["src/lib.rs:15 confirmed"]);
    fs::write(&ext, text).unwrap();
    bench.check(&mut index, &[ext], "and back");
    assert_eq!(callers_of(&index, "next", "src/ext.rs"), next);
}

/// `pub use ropey::{self, Rope}` gives on a crate under its own name, and an `impl` for a star-imported type does not define that type where it stands.
#[test]
fn rust_names_given_on_beside_their_own_crate_and_impls() {
    let bench = Bench::new("rust-given-on");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/lib.rs",
        "mod user;\n\
         mod leaf;\n\
         pub use ropey::{self, Rope};\n\
         pub use self::shown::*;\n\
         pub use self::leaf::*;\n\
         mod shown {\n\
         \x20   use crate::leaf::*;\n\
         \x20   impl Leaf { pub fn span(&self) {} }\n\
         }\n",
    );
    bench.write("src/leaf.rs", "pub struct Leaf;\nimpl Leaf { pub fn text(&self) {} }\n");
    bench.write(
        "src/user.rs",
        "use crate::Leaf;\n\
         pub trait Lines { fn lines_of(&self); }\n\
         impl Lines for crate::Rope { fn lines_of(&self) {} }\n\
         fn run(rope: ropey::Rope, other: ropey::RopeSlice, leaf: Leaf) {\n\
         \x20   rope.lines_of();\n\
         \x20   other.lines_of();\n\
         \x20   leaf.text();\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    assert_eq!(callers_of(&index, "lines_of", "src/user.rs"), ["src/user.rs:5 confirmed", "src/user.rs:6 unconfirmed"]);
    assert_eq!(callers_of(&index, "text", "src/leaf.rs"), ["src/user.rs:7 confirmed"]);
}

/// A tuple variant built through any name of its enum: `Self`, an alias, an enum declared in the function.
#[test]
fn rust_variants_built_through_names_of_their_enum() {
    let mut bench = Bench::new("rust-variants-built");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/shape.rs", "pub enum Shape<T> {\n    Circle(T),\n    Square(T),\n}\n");
    let lib = bench.write(
        "src/lib.rs",
        "mod shape;\n\
         use shape::Shape;\n\
         type Flat = Shape<u8>;\n\
         impl From<u8> for Flat { fn from(r: u8) -> Self { Self::Circle(r) } }\n\
         fn alias() { Flat::Square(1); }\n\
         fn one() {\n\
         \x20   enum Local { Held(u8) }\n\
         \x20   Local::Held(1);\n\
         }\n\
         fn two() {\n\
         \x20   enum Local { Held(u16) }\n\
         \x20   Local::Held(2);\n\
         \x20   let again = || Local::Held(3);\n\
         }\n\
         fn neither() { Local::Held(4); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    assert_eq!(callers_of(&index, "Circle", "src/shape.rs"), ["src/lib.rs:4 confirmed"]);
    assert_eq!(callers_of(&index, "Square", "src/shape.rs"), ["src/lib.rs:5 confirmed"]);
    // (line of the call, line of the variant it builds)
    let held = |index: &Index| -> Vec<(i64, usize)> {
        confirmed_edges(index);
        let mut found: Vec<(i64, usize)> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "Held").map(|(_, line, _, _, _, _, at)| (line as i64, at.unwrap().0)).collect();
        found.sort();
        found
    };
    // Line 15 names no enum it can see.
    assert_eq!(held(&index), [(8, 7), (12, 11), (13, 11)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("fn neither() {", "enum Local { Held(u32) }\nfn neither() {")).unwrap();
    bench.check(&mut index, &[lib], "an enum of the file has the name too");
    assert_eq!(held(&index), [(8, 7), (12, 11), (13, 11), (16, 15)]);
}

/// A name that a `use` in an inline module binds, where the rest of the file means something else by it: the innermost `use` around counts.
#[test]
fn rust_names_an_inline_module_uses_for_itself() {
    let mut bench = Bench::new("rust-inline-module-uses");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    for name in ["near", "far"] {
        bench.write(&format!("src/{name}.rs"), "pub struct Circle;\nimpl Circle { pub fn make() -> Circle { Circle } pub fn area(&self) {} }\n");
    }
    let lib = bench.write(
        "src/lib.rs",
        "mod far;\n\
         mod near;\n\
         use near::Circle;\n\
         fn outside() { Circle::make().area(); }\n\
         mod inner {\n\
         \x20   use crate::far::Circle;\n\
         \x20   fn inside(given: Circle) { given.area(); }\n\
         \x20   fn made() { Circle::make().area(); }\n\
         \x20   fn deeper() { use crate::near::Circle; Circle::make().area(); }\n\
         }\n\
         mod other {\n\
         \x20   use elsewhere::Circle;\n\
         \x20   fn unknown(given: Circle) { given.area(); }\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    let linked = |index: &Index, file: &str| -> Vec<String> { callers_of(index, "area", file).into_iter().filter_map(|caller| Some(caller.strip_suffix(" confirmed")?.to_string())).collect() };
    assert_eq!(linked(&index, "src/near.rs"), ["src/lib.rs:4", "src/lib.rs:9"]);
    assert_eq!(linked(&index, "src/far.rs"), ["src/lib.rs:7", "src/lib.rs:8"]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("use elsewhere::Circle", "use crate::near::Circle")).unwrap();
    bench.check(&mut index, &[lib], "the last module uses a type of the crate");
    assert_eq!(linked(&index, "src/near.rs"), ["src/lib.rs:4", "src/lib.rs:9", "src/lib.rs:13"]);
}

/// What a macro of the same file makes is read as if it were written there. A name given to the macro keeps its line; what the macro itself writes has the lines of the call.
#[test]
fn rust_macros_of_the_same_file_are_written_out() {
    let mut bench = Bench::new("rust-macros-written-out");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let ids = bench.write(
        "src/ids.rs",
        "macro_rules! _ids {\n\
         \x20   ($($(#[$meta:meta])* $name:ident($of:ty)),* $(,)?) => { $(\n\
         \x20       $(#[$meta])*\n\
         \x20       pub struct $name($of);\n\
         \x20       raw!($name, $of);\n\
         \x20   )* };\n\
         }\n\
         macro_rules! raw {\n\
         \x20   ($name:ident, $of:ty) => { impl $name { pub fn raw(&self) -> &$of { self.seen(); &self.0 } fn seen(&self) {} } };\n\
         }\n\
         pub struct Name;\n\
         impl Name { pub fn shout(&self) {} }\n\
         #[rustfmt::skip]\n\
         ids! {\n\
         \x20   UserId(Name),\n\
         \x20   #[derive(Clone)] PostId(Vec<Vec<Name>>),\n\
         }\n\
         mod far { ids!(FarId(super::Name)); }\n\
         use _ids as ids;\n",
    );
    bench.write(
        "src/lib.rs",
        "mod ids;\n\
         use ids::{PostId, UserId};\n\
         fn user(id: UserId) { id.raw().shout(); }\n\
         fn post(id: PostId) { id.raw(); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    assert_eq!(callers_of(&index, "raw", "src/ids.rs"), ["src/lib.rs:3 confirmed", "src/lib.rs:4 confirmed"]);
    assert_eq!(callers_of(&index, "shout", "src/ids.rs"), ["src/lib.rs:3 confirmed"]);
    // Calls the macro writes are written in no place of their own. The module `far` does not see the name the `use` gives the file.
    assert_eq!(callers_of(&index, "seen", "src/ids.rs"), [""; 0]);
    let lines = |index: &Index| -> Vec<(String, usize, usize)> {
        let mut rows = index.db().prepare("SELECT s.name, s.line, s.end_line FROM symbol s JOIN file f ON f.id = s.file WHERE f.path = 'src/ids.rs' AND s.name IN ('UserId', 'PostId', 'raw') ORDER BY s.line, s.id").unwrap();
        rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let at = |name: &str, line, end_line| (name.to_string(), line, end_line);
    assert_eq!(lines(&index), [at("raw", 13, 17), at("raw", 13, 17), at("UserId", 15, 15), at("PostId", 16, 16)]);

    let text = fs::read_to_string(&ids).unwrap();
    fs::write(&ids, text.replace("ids! {\n", "ids! {\n    NoteId(Name),\n").replace("pub fn raw(&self)", "pub fn raw(self: &Self)")).unwrap();
    bench.check(&mut index, std::slice::from_ref(&ids), "one more is given");
    assert_eq!(lines(&index), [at("raw", 13, 18), at("raw", 13, 18), at("raw", 13, 18), at("UserId", 16, 16), at("PostId", 17, 17)]);
    fs::write(&ids, text.replace("macro_rules! raw {", "macro_rules! other {")).unwrap();
    bench.check(&mut index, &[ids], "no macro here is named raw");
    assert_eq!(lines(&index), [at("UserId", 15, 15), at("PostId", 16, 16)]);
}

/// Macros in the code of a function: an argument is used as the macro uses it, but the macro's own names stay its own. A macro of another file stays closed.
#[test]
fn rust_macros_written_out_keep_their_own_names() {
    let mut bench = Bench::new("rust-macros-own-names");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    // Without `#[macro_use]` the module keeps its macro.
    bench.write("src/elsewhere.rs", "macro_rules! grown { ($name:ident) => { impl $name { pub fn grown(&self) {} } }; }\n");
    let lib = bench.write(
        "src/lib.rs",
        "mod elsewhere;\n\
         struct Circle;\n\
         impl Circle { fn area(&self) {} fn edge(&self) {} }\n\
         struct Square;\n\
         impl Square { fn area(&self) {} fn edge(&self) {} }\n\
         macro_rules! call { ($on:expr, $by:ident) => { let got = $on; got.$by(); }; }\n\
         macro_rules! both { ($first:expr, $second:expr) => { let got = $first; $second; }; }\n\
         macro_rules! twice {\n\
         \x20   ($($test:tt)*) => {\n\
         \x20       mod one { $($test)* fn made() -> crate::Circle { crate::Circle } }\n\
         \x20       mod two { $($test)* fn made() -> crate::Square { crate::Square } }\n\
         \x20   };\n\
         }\n\
         macro_rules! sizes { ($first:expr) => { fn small() -> u8 { $first } fn large() -> u8 { $first } }; }\n\
         fn by_name(square: Square) { call!(square, area); }\n\
         fn other_name(got: Square) { both!(Circle, got.area()); }\n\
         twice! {\n\
         \x20   fn uses() {\n\
         \x20       made().edge();\n\
         \x20   }\n\
         }\n\
         #[cfg(windows)]\n\
         sizes!(1);\n\
         #[cfg(unix)]\n\
         sizes!(2);\n\
         fn size() { large(); }\n\
         grown!(Circle);\n\
         fn unknown(circle: Circle) { circle.grown(); }\n\
         fn after(got: Square) { call!(Circle, edge); got.area(); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, name, line of the definition)
    let found = |index: &Index| -> Vec<(i64, String, usize)> {
        let mut found: Vec<(i64, String, usize)> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, _, _, to, ..)| to == "src/lib.rs").map(|(_, line, name, _, _, _, at)| (line as i64, name, at.unwrap().0)).collect();
        found.sort();
        found
    };
    let link = |line, name: &str, to| (line, name.to_string(), to);
    assert_eq!(found(&index), [link(15, "area", 5), link(16, "area", 5), link(19, "edge", 3), link(19, "made", 17), link(26, "large", 24), link(29, "area", 5)]);
    let uses: i64 = index.db().query_row("SELECT count(*) FROM symbol WHERE name = 'uses'", [], |row| row.get(0)).unwrap();
    assert_eq!(uses, 1);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("grown!(Circle);", "macro_rules! grown { ($name:ident) => { impl $name { fn grown(&self) {} } }; }\ngrown!(Circle);")).unwrap();
    bench.check(&mut index, &[lib], "the file has the macro itself");
    assert!(found(&index).contains(&link(29, "grown", 28)));
}

/// A macro of another file is read where the code says which one is meant: by path, by `use`, from a module above that takes them with `#[macro_use]`. What calls it is read again when it changes.
#[test]
fn rust_macros_of_other_files_are_written_out_and_refresh() {
    let mut bench = Bench::new("rust-macros-of-other-files");
    bench.write("Cargo.toml", "[workspace]\nmembers = [\"shape\", \"app\"]\n");
    bench.write("shape/Cargo.toml", "[package]\nname = \"shape\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let manifest = "[package]\nname = \"app\"\nversion = \"0.1.0\"\nedition = \"2021\"\n[dependencies]\nround = { package = \"shape\", path = \"../shape\" }\n";
    let app = bench.write("app/Cargo.toml", manifest);
    let shape = "#[macro_use] mod macros;\nmod inner;\n\
         pub struct Circle;\nimpl Circle { pub fn area(&self) {} }\n\
         pub struct Square;\nimpl Square { pub fn area(&self) {} }\n\
         pub fn circle() -> Circle { Circle }\npub fn square() -> Square { Square }\n";
    let lib = bench.write("shape/src/lib.rs", shape);
    let rules = "#[macro_export] macro_rules! pick { () => { $crate::pick_one!() }; }\n\
         #[macro_export] macro_rules! pick_one { () => { $crate::circle() }; }\n\
         macro_rules! local { () => { crate::circle() }; }\n";
    let macros = bench.write("shape/src/macros.rs", rules);
    bench.write("shape/src/inner.rs", "fn above() { let one = local!(); one.area(); }\nfn by_path() { let one = crate::pick!(); one.area(); }\n");
    bench.write(
        "app/src/lib.rs",
        "mod far;\nmod star;\nuse round::pick;\n\
         fn by_use() { let one = pick!(); one.area(); }\n\
         fn by_path() { let one = round::pick!(); one.area(); }\n\
         fn another() { let one = other::pick!(); one.area(); }\n\
         fn not_handed_out() { let one = local!(); one.area(); }\n",
    );
    // The `use` of the crate root gives this file nothing.
    bench.write("app/src/far.rs", "fn far() { let one = pick!(); one.area(); }\n");
    bench.write("app/src/star.rs", "use round::*;\nfn star() { let one = pick!(); one.area(); }\n");
    let mut index = bench.open();
    settle(&mut index);
    // The callers of `area` of the circle and of the square.
    let callers = |index: &Index| {
        let of = |line: usize| -> Vec<String> {
            let mut found: Vec<String> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, _, to, _, at)| name == "area" && to == "shape/src/lib.rs" && at.as_ref().is_some_and(|at| at.0 == line)).map(|(file, at, ..)| format!("{file}:{at}")).collect();
            found.sort();
            found
        };
        (of(4), of(6))
    };
    let in_app = ["app/src/lib.rs:4", "app/src/lib.rs:5", "app/src/star.rs:2"].map(String::from);
    let in_shape = ["shape/src/inner.rs:1", "shape/src/inner.rs:2"].map(String::from);
    let all = [&in_app[..], &in_shape[..]].concat();
    assert_eq!(callers(&index), (all.clone(), vec![]));

    fs::write(&macros, rules.replace("$crate::circle()", "$crate::square()")).unwrap();
    bench.check(&mut index, &[macros.clone()], "a macro that the called one calls changes");
    assert_eq!(callers(&index), (in_shape[..1].to_vec(), [&in_app[..], &in_shape[1..]].concat()));
    fs::write(&macros, rules).unwrap();
    bench.check(&mut index, &[macros.clone()], "and changes back");
    assert_eq!(callers(&index), (all.clone(), vec![]));

    fs::write(&lib, shape.replace("#[macro_use] ", "")).unwrap();
    bench.check(&mut index, &[lib.clone()], "the module no longer hands its macros on");
    assert_eq!(callers(&index).0, [&in_app[..], &in_shape[1..]].concat());
    fs::write(&lib, shape).unwrap();
    bench.check(&mut index, &[lib], "and does again");

    fs::remove_file(&macros).unwrap();
    bench.check(&mut index, &[macros.clone()], "the macros are gone");
    assert_eq!(callers(&index), (vec![], vec![]));
    fs::write(&macros, rules).unwrap();
    bench.check(&mut index, &[macros], "and back");
    assert_eq!(callers(&index), (all.clone(), vec![]));

    fs::write(&app, manifest.replace("round =", "shape =")).unwrap();
    bench.check(&mut index, &[app.clone()], "the crate has another name");
    assert_eq!(callers(&index).0, in_shape);
    fs::write(&app, manifest).unwrap();
    bench.check(&mut index, &[app], "and its old one");

    let twin = bench.write("shape/src/twin.rs", "#[macro_export] macro_rules! pick { () => { $crate::square() }; }\n");
    bench.check(&mut index, &[twin.clone()], "two macros of one name");
    assert_eq!(callers(&index), (in_shape[..1].to_vec(), vec![]));
    fs::remove_file(&twin).unwrap();
    bench.check(&mut index, &[twin], "one again");
    assert_eq!(callers(&index), (all, vec![]));
}

/// On a reference, a trait's method that takes `&self` comes before the type's own that takes `self`, and what a trait of another crate has is not known.
#[test]
fn rust_methods_by_value_yield_to_unknown_traits_on_a_reference() {
    let bench = Bench::new("rust-by-value-on-a-reference");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/lib.rs",
        "pub struct Arg;\n\
         impl other::Arg for Arg {}\n\
         impl Arg { pub fn take(self) {} pub fn see(&self) {} }\n\
         pub struct Plain;\n\
         impl std::ops::Neg for Plain {}\n\
         impl Plain { pub fn take(self) {} }\n\
         fn value(arg: Arg) { arg.take(); }\n\
         fn reference(arg: &Arg) { arg.take(); }\n\
         fn sees(arg: &Arg) { arg.see(); }\n\
         fn listed(plain: &Plain) { plain.take(); }\n\
         fn slice(args: &[Arg]) { if let [one, ..] = args { one.take(); } }\n",
    );
    let index = bench.open();
    let mut found: Vec<(i64, usize)> = confirmed(index.db()).unwrap().into_iter().map(|(_, line, _, _, _, _, at)| (line as i64, at.unwrap().0)).collect();
    found.sort();
    assert_eq!(found, [(7, 3), (9, 3), (10, 6)]);
}

#[test]
fn rust_functions_held_by_locals_and_fields() {
    let mut bench = Bench::new("rust-held-functions");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let shapes = bench.write(
        "src/shapes.rs",
        "pub struct Circle;\n\
         impl Circle { pub fn area(&self) {} }\n\
         pub struct Square;\n\
         impl Square { pub fn area(&self) {} }\n\
         pub fn each(of: &Square, take: &mut dyn FnMut(&Circle)) {}\n\
         pub fn maker(count: u8) -> impl Fn(u8) -> Circle { move |_| Circle }\n",
    );
    bench.write(
        "src/lib.rs",
        "mod shapes;\n\
         use shapes::{Circle, Square, each, maker};\n\
         fn build(count: u8) -> Square { Square }\n\
         struct Shop { make: Box<dyn Fn(u8) -> Circle> }\n\
         impl Shop { fn sell(&self) { (self.make)(1).area(); } }\n\
         fn behind_a_reference(square: Square) { each(&square, &mut |one| one.area()); }\n\
         fn given<F: Fn(u8) -> Circle>(make: F) { make(1).area(); }\n\
         fn returned() { let make = maker(2); make(1).area(); }\n\
         fn at_once() { maker(3)(1).area(); }\n\
         fn own_name(build: &dyn Fn(u8) -> Circle) { build(1).area(); }\n\
         fn unknown() { let build = elsewhere::maker(); build(1).area(); }\n\
         fn no_function(build: Square) { build(1).area(); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(i64, usize)> {
        let mut found: Vec<(i64, usize)> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "area").map(|(_, line, _, _, _, _, at)| (line as i64, at.unwrap().0)).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(5, 2), (6, 2), (7, 2), (8, 2), (9, 2), (10, 2)]);
    let text = fs::read_to_string(&shapes).unwrap();
    fs::write(&shapes, text.replace("impl Fn(u8) -> Circle { move |_| Circle }", "impl Fn(u8) -> Square { move |_| Square }")).unwrap();
    bench.check(&mut index, &[shapes], "what the returned function gives");
    assert_eq!(found(&index), [(5, 2), (6, 2), (7, 2), (8, 4), (9, 4), (10, 2)]);
}

#[test]
fn rust_names_beside_a_test_of_that_name_and_a_macros_type() {
    let mut bench = Bench::new("rust-names-beside");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "pub mod task;\nmod file;\nmod mocks;\nmod other;\n");
    bench.write("src/task.rs", "pub struct Task;\nimpl Task { pub fn poll(&self) {} }\npub fn spawn() -> Task { Task }\n");
    bench.write("tests/task.rs", "use p::task;\nfn polls() { task::spawn().poll(); }\n");
    bench.write("tests/task/main.rs", "use p::*;\nfn polls_through_a_star() { task::spawn().poll(); }\n");
    let mocks = bench.write("src/mocks.rs", "mock! { pub File { pub fn make() -> Self; } }\n");
    bench.write("src/other.rs", "pub struct Link;\nimpl Link { pub fn make() -> Link { Link } pub fn sync(&self) {} }\n");
    bench.write(
        "src/file.rs",
        "pub struct File;\n\
         impl File { pub fn make() -> File { File } pub fn sync(&self) {} }\n\
         pub struct Link;\n\
         impl Link { pub fn make() -> Link { Link } pub fn sync(&self) {} }\n\
         mod tests;\n\
         fn in_a_block() { use crate::task; task::spawn().poll(); }\n",
    );
    bench.write(
        "src/file/tests.rs",
        "use super::*;\n\
         use crate::mocks::*;\n\
         use crate::other::*;\n\
         fn syncs() { File::make().sync(); }\n\
         fn declared_twice() { Link::make().sync(); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (file of the call, line, name)
    let found = |index: &Index| -> Vec<(String, i64, String)> {
        let mut found: Vec<(String, i64, String)> = confirmed(index.db()).unwrap().into_iter().map(|(from, line, name, ..)| (from, line as i64, name)).filter(|(.., name)| matches!(name.as_str(), "poll" | "sync")).collect();
        found.sort();
        found
    };
    let link = |from: &str, line, name: &str| (from.to_string(), line, name.to_string());
    let mut polls = vec![link("src/file.rs", 6, "poll"), link("src/file/tests.rs", 4, "sync"), link("tests/task.rs", 2, "poll"), link("tests/task/main.rs", 2, "poll")];
    assert_eq!(found(&index), polls);
    fs::write(&mocks, "pub struct File;\n").unwrap();
    bench.check(&mut index, &[mocks], "the other star import declares the type too");
    polls.remove(1);
    assert_eq!(found(&index), polls);
}

#[test]
fn rust_a_use_that_writes_a_name_hides_star_imports() {
    let mut bench = Bench::new("rust-use-hides-star");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/shapes.rs", "pub struct Kind;\nimpl Kind { pub fn area(&self) {} }\npub struct Size;\nimpl Size { pub fn area(&self) {} }\n");
    let given = bench.write("src/given.rs", "pub use outside::Kind;\npub use crate::shapes::*;\n");
    bench.write("src/lib.rs", "mod shapes;\nmod given;\nuse crate::given::{Kind, Size};\nfn outside(kind: Kind) { kind.area(); }\nfn inside(size: Size) { size.area(); }\n");
    let mut index = bench.open();
    settle(&mut index);
    let found = |index: &Index| -> Vec<(i64, usize)> {
        let mut found: Vec<(i64, usize)> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "area").map(|(_, line, _, _, _, _, at)| (line as i64, at.unwrap().0)).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(5, 4)]);
    fs::write(&given, "pub use crate::shapes::*;\n").unwrap();
    bench.check(&mut index, &[given], "the star import gives the name");
    assert_eq!(found(&index), [(4, 2), (5, 4)]);
}

#[test]
fn rust_self_is_what_its_type_says() {
    let mut bench = Bench::new("rust-self-type");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "use std::pin::Pin;\n\
         use std::sync::Arc;\n\
         struct Inner;\n\
         impl Inner { fn area(&self) {} }\n\
         struct Reader { inner: Inner }\n\
         impl Reader {\n\
         \x20   fn inner(self: Pin<&mut Self>) -> &mut Inner { &mut self.get_mut().inner }\n\
         \x20   fn size(&self) {}\n\
         \x20   fn pinned(mut self: Pin<&mut Self>) { self.as_mut().inner().area(); }\n\
         \x20   fn field(self: Pin<&mut Self>) { self.inner.area(); }\n\
         \x20   fn unpinned(self: Pin<&mut Self>) { self.get_mut().inner.area(); }\n\
         \x20   fn shared(self: Arc<Self>) { self.clone().inner.area(); }\n\
         }\n\
         struct Own;\n\
         impl Own {\n\
         \x20   fn as_mut(&mut self) -> &mut Inner { todo!() }\n\
         \x20   fn area(&self) {}\n\
         \x20   fn the_pins_method(mut self: Pin<&mut Self>) { self.as_mut().area(); }\n\
         \x20   fn its_method(&mut self) { self.as_mut().area(); }\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(i64, usize)> {
        let mut found: Vec<(i64, usize)> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "area").map(|(_, line, _, _, _, _, at)| (line as i64, at.unwrap().0)).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(9, 4), (10, 4), (11, 4), (12, 4), (18, 17), (19, 4)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("fn the_pins_method(mut self: Pin<&mut Self>)", "fn the_pins_method(&mut self)")).unwrap();
    bench.check(&mut index, &[lib], "self is a reference");
    assert!(found(&index).contains(&(18, 4)));
}

#[test]
fn rust_values_of_calls_a_macros_rule_writes() {
    let mut bench = Bench::new("rust-ruled-calls");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "struct Maker;\n\
         impl Maker { fn new() -> Maker { Maker } fn build(&self, of: u8) -> Reader { Reader } }\n\
         struct Reader;\n\
         impl Reader { fn size(&self) {} fn each(&self, of: u8, take: impl Fn(&Shape)) {} }\n\
         struct Shape;\n\
         impl Shape { fn size(&self) {} }\n\
         fn open() -> Reader { Reader }\n\
         fn shape(of: u8) -> Shape { Shape }\n\
         macro_rules! made { ($name:ident, $call:ident) => { fn $name() { let maker = Maker::new(); let reader = maker.build(1); reader.$call(); } }; }\n\
         made!(one, size);\n\
         macro_rules! opened { ($name:ident, $call:ident) => { fn $name() { open().$call(); } }; }\n\
         opened!(two, size);\n\
         macro_rules! handed { ($name:ident, $call:ident) => { fn $name() { open().each(1, |shape| shape.$call()); } }; }\n\
         handed!(three, size);\n\
         macro_rules! unknown { ($name:ident, $call:ident) => { fn $name() { elsewhere().$call(); } }; }\n\
         unknown!(four, size);\n\
         fn passed(of: Option<u8>) { of.map(shape).unwrap().size(); }\n\
         mod inside { use outside::shape; fn passed(of: Option<u8>) { of.map(shape).unwrap().size(); } }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(i64, usize)> {
        let mut found: Vec<(i64, usize)> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "size").map(|(_, line, _, _, _, _, at)| (line as i64, at.unwrap().0)).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(10, 4), (12, 4), (14, 6), (17, 6)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("fn open() -> Reader { Reader }", "fn open() -> Shape { Shape }")).unwrap();
    bench.check(&mut index, &[lib], "the function a rule calls gives another type");
    assert_eq!(found(&index), [(10, 4), (12, 6), (17, 6)]);
}

#[test]
fn rust_a_macro_given_one_function_writes_it() {
    let mut bench = Bench::new("rust-one-function");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "macro_rules! with { ($($item:item)*) => { $(#[inline] $item)* }; }\n\
         with! { pub fn one() {} }\n\
         macro_rules! twice { ($($item:item)*) => { mod a { $($item)* } mod b { $($item)* } }; }\n\
         twice! { pub fn two() {} }\n\
         fn call() { one(); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    let found = |index: &Index| -> Vec<(String, usize)> {
        let mut rows = index.db().prepare("SELECT name, line FROM symbol WHERE kind = 'function' ORDER BY line, name").unwrap();
        let found = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        found
    };
    // Written into two modules, `two` is still one function of the file.
    assert_eq!(found(&index), [("one".to_string(), 2), ("two".to_string(), 4), ("call".to_string(), 5)]);
    assert_eq!(confirmed(index.db()).unwrap().iter().map(|(_, line, name, ..)| (*line as i64, name.as_str())).collect::<Vec<_>>(), [(5, "one")]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("pub fn one() {}", "pub fn one() {} pub fn more() {}")).unwrap();
    bench.check(&mut index, &[lib], "the macro is given a second function");
    assert_eq!(found(&index).len(), 4);
}

#[test]
fn rust_macros_of_well_known_crates_are_written_out() {
    let mut bench = Bench::new("rust-listed-macros");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\nbitflags = \"2\"\npin-project-lite = \"0.2\"\n");
    bench.write("src/lib.rs", "mod flags;\nmod other;\nmod own;\nmod pinned;\nmod read;\n");
    let flags = bench.write(
        "src/flags.rs",
        "use bitflags::bitflags;\n\
         \n\
         bitflags! {\n\
         \x20   /// What a key does.\n\
         \x20   #[derive(Clone, Copy)]\n\
         \x20   pub struct Keys: u8 {\n\
         \x20       const UP = 1 << 0;\n\
         \x20       const DOWN = 1 << 1;\n\
         \x20   }\n\
         }\n\
         impl Keys { fn shown(self) {} }\n\
         fn of(keys: Keys) {\n\
         \x20   keys.contains(Keys::UP);\n\
         \x20   Keys::from_bits(3).unwrap().shown();\n\
         \x20   for key in keys.iter() { key.shown(); }\n\
         }\n",
    );
    // The same words for macros of another crate, and for one the file defines.
    bench.write("src/other.rs", "use elsewhere::bitflags;\nbitflags! { pub struct Keys: u8 { const UP = 1; } }\nfn of(keys: Keys) { keys.contains(Keys::UP); }\n");
    bench.write(
        "src/own.rs",
        "macro_rules! bitflags { (struct $name:ident) => { struct $name; impl $name { fn contains(&self) {} } }; }\n\
         bitflags! { struct Keys }\n\
         fn of(keys: Keys) { keys.contains(); keys.is_empty(); }\n",
    );
    bench.write(
        "src/read.rs",
        "use std::pin::Pin;\n\
         pub trait Reads { fn poll_it(self: Pin<&mut Self>); }\n\
         impl<T: ?Sized + Reads + Unpin> Reads for &mut T {\n\
         \x20   fn poll_it(self: Pin<&mut Self>) {}\n\
         }\n",
    );
    bench.write(
        "src/pinned.rs",
        "use crate::read::Reads;\n\
         use pin_project_lite::pin_project;\n\
         use std::pin::Pin;\n\
         pin_project! {\n\
         \x20   struct Both<'a, A, B: ?Sized> { #[pin] held: A, lent: &'a mut B, own: Plain }\n\
         }\n\
         pin_project! {\n\
         \x20   #[project = StepProj]\n\
         \x20   enum Step<A> where A: Reads { First { #[pin] held: A }, Last { own: Plain } }\n\
         }\n\
         struct Plain;\n\
         impl Plain { fn go(&self) {} }\n\
         impl<A: Reads, B: Reads + Unpin + ?Sized> Both<'_, A, B> {\n\
         \x20   fn run(mut self: Pin<&mut Self>) {\n\
         \x20       self.as_mut().project().held.poll_it();\n\
         \x20       let me = self.project();\n\
         \x20       me.own.go();\n\
         \x20       Pin::new(&mut *me.lent).poll_it();\n\
         \x20       Pin::new(me.lent).poll_it();\n\
         \x20   }\n\
         }\n\
         impl<A: Reads> Step<A> {\n\
         \x20   fn run(self: Pin<&mut Self>) {\n\
         \x20       match self.project() {\n\
         \x20           StepProj::First { held } => held.poll_it(),\n\
         \x20           StepProj::Last { own } => own.go(),\n\
         \x20       }\n\
         \x20   }\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, name, file and line of the definition)
    let found = |index: &Index, of: &str| -> Vec<(i64, String, String, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(from, ..)| *from == format!("src/{of}.rs")).map(|(_, line, name, _, to, _, at)| (line as i64, name.to_string(), to.trim_start_matches("src/").to_string(), at.unwrap().0)).collect();
        found.sort();
        found
    };
    let row = |line: i64, name: &str, to: &str, at: usize| (line, name.to_string(), to.to_string(), at);
    let of_flags = [row(13, "contains", "flags.rs", 3), row(14, "from_bits", "flags.rs", 3), row(14, "shown", "flags.rs", 11), row(15, "iter", "flags.rs", 3), row(15, "shown", "flags.rs", 11)];
    assert_eq!(found(&index, "flags"), of_flags);
    assert_eq!(found(&index, "other"), []);
    assert_eq!(found(&index, "own"), [row(3, "contains", "own.rs", 2)]);
    assert_eq!(
        found(&index, "pinned"),
        [
            row(15, "poll_it", "read.rs", 2),
            row(15, "project", "pinned.rs", 4),
            row(16, "project", "pinned.rs", 4),
            row(17, "go", "pinned.rs", 12),
            row(18, "poll_it", "read.rs", 4),
            row(19, "poll_it", "read.rs", 4),
            row(24, "project", "pinned.rs", 7),
            row(25, "poll_it", "read.rs", 2),
            row(26, "go", "pinned.rs", 12),
        ]
    );
    let text = fs::read_to_string(&flags).unwrap();
    fs::write(&flags, text.replace("use bitflags::bitflags;", "use elsewhere::bitflags;")).unwrap();
    bench.check(&mut index, &[flags.clone()], "the macro comes from another crate");
    assert_eq!(found(&index, "flags"), []);
    fs::write(&flags, text).unwrap();
    bench.check(&mut index, &[flags], "and from its own again");
    assert_eq!(found(&index, "flags"), of_flags);
}

#[test]
fn rust_types_and_functions_of_well_known_crates() {
    let mut bench = Bench::new("rust-listed-crates");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n[dependencies]\neither = \"1\"\nitertools = \"0.14\"\nrustc-hash = \"2\"\nsmallvec = \"1\"\n");
    bench.write("src/lib.rs", "mod iter;\nmod kinds;\nmod named;\nmod own;\nmod used;\n");
    bench.write(
        "src/kinds.rs",
        "pub struct One;\n\
         impl One { pub fn go(&self) {} pub fn next(&self) -> Option<One> { None } }\n\
         pub struct Two;\n\
         impl Two { pub fn go(&self) {} }\n",
    );
    let used = bench.write(
        "src/used.rs",
        "use crate::kinds::{One, Two};\n\
         use either::Either;\n\
         use itertools::Itertools;\n\
         use rustc_hash::FxHashMap;\n\
         use smallvec::SmallVec;\n\
         use std::iter::successors;\n\
         use std::{iter, mem};\n\
         fn either(of: Either<One, Two>) { match of { Either::Left(it) => it.go(), Either::Right(it) => it.go() } }\n\
         fn left(of: Either<One, Two>) { of.left().unwrap().go(); of.either(|it| it.go(), |it| it.go()); }\n\
         fn made(of: One) { match Either::Left(of) { Either::Left(it) => it.go(), Either::Right(it) => it.go() } }\n\
         fn map(of: FxHashMap<u8, One>) { of.get(&1).unwrap().go(); for it in of.values() { it.go(); } }\n\
         fn small(mut of: SmallVec<[Two; 4]>) { of.pop().unwrap().go(); of[0].go(); for it in of.iter() { it.go(); } }\n\
         fn after(of: One) { successors(Some(of), |it| it.next()).for_each(|it| it.go()); }\n\
         fn both(a: Vec<One>, b: Vec<Two>) { for (x, y) in iter::zip(a, b) { x.go(); y.go(); } }\n\
         fn taken(of: &mut Vec<One>) { for it in mem::take(of) { it.go(); } }\n\
         fn when(of: bool) { of.then(|| Two).unwrap().go(); }\n\
         fn every(of: Vec<One>) { of.into_iter().collect_vec()[0].go(); }\n",
    );
    // The repository's own names win: a trait with `collect_vec`, and a module `iter`.
    bench.write(
        "src/own.rs",
        "use crate::kinds::{One, Two};\n\
         use crate::iter;\n\
         trait Collects { fn collect_vec(&self) -> Two; }\n\
         impl<T: Iterator<Item = One>> Collects for T { fn collect_vec(&self) -> Two { Two } }\n\
         fn every(of: Vec<One>) { of.into_iter().collect_vec().go(); }\n\
         fn after(of: One) { iter::successors(Some(of), |it| it.next()).go(); }\n",
    );
    bench.write("src/iter.rs", "use crate::kinds::Two;\npub fn successors<T>(of: Option<T>, next: impl Fn(&T) -> Option<T>) -> Two { Two }\n");
    // A trait's method for a type of another crate that calls the type's own, and one that calls itself.
    bench.write(
        "src/named.rs",
        "use smallvec::SmallVec;\n\
         trait Empty { fn is_empty(&self) -> bool; }\n\
         impl<T> Empty for SmallVec<[T; 2]> { fn is_empty(&self) -> bool { self.is_empty() } }\n\
         enum Fault { Inner(Box<Fault>), Last }\n\
         impl Fault { fn last(&self) -> bool { match self { Fault::Inner(of) => of.last(), Fault::Last => true } } }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, name, file and line of the definition)
    let found = |index: &Index, of: &str| -> Vec<(i64, String, String, usize)> {
        let mut found: Vec<_> = confirmed(index.db())
            .unwrap()
            .into_iter()
            .filter(|(from, ..)| *from == format!("src/{of}.rs"))
            .filter_map(|(_, line, name, _, to, _, at)| Some((line as i64, name.to_string(), to.trim_start_matches("src/").to_string(), at?.0)))
            .collect();
        found.sort();
        found
    };
    let row = |line: i64, name: &str, to: &str, at: usize| (line, name.to_string(), to.to_string(), at);
    let (one, two) = (|line| row(line, "go", "kinds.rs", 2), |line| row(line, "go", "kinds.rs", 4));
    let next = |line| row(line, "next", "kinds.rs", 2);
    let of_used = [one(8), two(8), one(9), one(9), two(9), one(10), one(11), one(11), two(12), two(12), two(12), one(13), next(13), one(14), two(14), one(15), two(16), one(17)];
    assert_eq!(found(&index, "used"), of_used);
    assert_eq!(found(&index, "own"), [row(5, "collect_vec", "own.rs", 4), two(5), two(6), next(6)]);
    assert_eq!(found(&index, "named"), [row(5, "last", "named.rs", 5)]);
    let text = fs::read_to_string(&used).unwrap();
    fs::write(&used, text.replace("use std::iter::successors;", "use elsewhere::successors;")).unwrap();
    bench.check(&mut index, &[used], "the function comes from another crate");
    assert_eq!(found(&index, "used"), of_used.into_iter().filter(|(line, ..)| *line != 13).collect::<Vec<_>>());
}

#[test]
fn rust_braces_of_a_macro_are_read_as_a_block() {
    let mut bench = Bench::new("rust-brace-macros");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "use elsewhere::{choose, quote, wait, Node};\n\
         struct One;\n\
         impl One { fn go(&self) {} fn two(&self) -> Two { Two } }\n\
         struct Two;\n\
         impl Two { fn go(&self) {} }\n\
         fn arms(node: Node, of: One) { choose! { match node { Node::A(it) => of.go(), _ => of.two().go() } } }\n\
         fn value(node: Node, of: One) { let got = choose! { match node { Node::A(it) => of.two(), _ => Two } }; got.go(); }\n\
         fn shadowed(node: Node, it: One) { choose! { match node { Node::A(it) => it.go(), _ => {} } } }\n\
         fn quoted(of: One) { quote! { of.two().go() }; }\n\
         fn items(of: One) { wait! { struct Own; of.two().go() } }\n\
         fn no_block(of: One) { wait! { left = of.two().go() => {} } }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, name, line of the definition)
    let found = |index: &Index| -> Vec<(i64, String, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter_map(|(_, line, name, .., at)| Some((line as i64, name.to_string(), at?.0))).collect();
        found.sort();
        found
    };
    let row = |line: i64, name: &str, at: usize| (line, name.to_string(), at);
    // What an arm binds is up to the macro. Quoted code runs somewhere else. A call on a variable with a written type is linked in a closed macro as well.
    let closed = [row(9, "two", 3), row(10, "two", 3), row(11, "two", 3)];
    let read = [row(6, "go", 3), row(6, "go", 5), row(6, "two", 3), row(7, "go", 5), row(7, "two", 3)];
    assert_eq!(found(&index), [&read[..], &closed[..]].concat());
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("quote! {", "choose! {")).unwrap();
    bench.check(&mut index, &[lib], "the code is not quoted any more");
    assert_eq!(found(&index), [&read[..], &[row(9, "go", 5)], &closed[..]].concat());
}

#[test]
fn rust_a_matches_with_a_guard_binds_its_pattern() {
    let mut bench = Bench::new("rust-matches-guard");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "mod own;\nmod used;\n");
    let used = bench.write(
        "src/used.rs",
        "struct One;\n\
         impl One { fn go(&self) -> bool { true } }\n\
         struct Two;\n\
         impl Two { fn go(&self) -> bool { true } }\n\
         enum Kind { A(One), B { of: Two }, C }\n\
         fn guards(of: Kind, one: Two) -> bool {\n\
         \x20   matches!(of, Kind::A(one) if one.go())\n\
         \x20       || matches!(&of, Kind::B { of } if of.go() && one.go())\n\
         \x20       || matches!(of, Kind::C) && one.go()\n\
         }\n",
    );
    bench.write(
        "src/own.rs",
        "struct One;\n\
         impl One { fn go(&self) -> bool { true } }\n\
         macro_rules! matches { ($value:expr, $name:ident if $guard:expr) => { false }; }\n\
         fn guards(of: One) -> bool { matches!(1, of if of.go()) }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    let found = |index: &Index, of: &str| -> Vec<(i64, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(from, _, name, ..)| *from == format!("src/{of}.rs") && name == "go").filter_map(|(_, line, .., at)| Some((line as i64, at?.0))).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index, "used"), [(7, 2), (8, 4), (8, 4), (9, 4)]);
    // Its own `matches!` drops the guard.
    assert_eq!(found(&index, "own"), []);
    let text = fs::read_to_string(&used).unwrap();
    fs::write(&used, text.replace("Kind::A(one) if one.go()", "Kind::A(one)")).unwrap();
    bench.check(&mut index, &[used], "the guard is gone");
    assert_eq!(found(&index, "used"), [(8, 4), (8, 4), (9, 4)]);
}

#[test]
fn rust_an_argument_says_which_impl_of_a_trait_is_meant() {
    let mut bench = Bench::new("rust-impl-by-argument");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "use std::fmt;\n\
         pub struct Cat;\n\
         pub struct Dog;\n\
         pub struct Cow;\n\
         pub struct Any;\n\
         impl From<Cat> for Any { fn from(_: Cat) -> Any { Any } }\n\
         impl From<Dog> for Any { fn from(_: Dog) -> Any { Any } }\n\
         impl From<Vec<Cat>> for Any { fn from(_: Vec<Cat>) -> Any { Any } }\n\
         impl core::fmt::Display for Cat { fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }\n\
         impl fmt::Display for Dog { fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }\n\
         impl fmt::Debug for Dog { fn fmt(&self, _: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) } }\n\
         impl Ord for Cat { fn cmp(&self, _: &Self) -> std::cmp::Ordering { todo!() } }\n\
         struct Home<'a> { cat: Cat, dog: Dog, guest: &'a Cat }\n\
         impl fmt::Display for Home<'_> {\n\
         \x20   fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n\
         \x20       fmt::Display::fmt(&self.cat, f)?;\n\
         \x20       fmt::Display::fmt(&self.dog, f)?;\n\
         \x20       fmt::Display::fmt(&self.guest, f)\n\
         \x20   }\n\
         }\n\
         fn makes(cat: Cat, dog: Dog, cats: Vec<Cat>) { Any::from(cat); Any::from(dog); Any::from(cats); }\n\
         fn others(cow: Cow, dogs: Vec<Dog>) { Any::from(cow); Any::from(dogs); Any::from(elsewhere::cat()); }\n\
         fn pairs(mut pairs: Vec<(&Cat, u8)>) { pairs.sort_by(|(a, _), (b, _)| Ord::cmp(a, b)); }\n\
         fn alone(a: &Cat, b: &Cat) { Ord::cmp(a, b); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| ["from", "fmt", "cmp"].contains(&name.as_str())).filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    // The guest is a reference, so its line shows by the `impl` for references. So does a reference in a pair behind another.
    assert_eq!(found(&index), [(16, 9), (17, 10), (21, 6), (21, 7), (21, 8), (24, 12)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("impl From<Dog> for Any { fn from(_: Dog)", "impl From<Cow> for Any { fn from(_: Cow)")).unwrap();
    bench.check(&mut index, &[lib], "another type is taken");
    assert_eq!(found(&index), [(16, 9), (17, 10), (21, 6), (21, 8), (22, 7), (24, 12)]);
}

#[test]
fn rust_impls_for_a_reference_and_for_an_alias_of_another_crates_type() {
    let mut bench = Bench::new("rust-reference-impls");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "pub type Node = elsewhere::Node<u8>;\n\
         pub trait Part { fn part(self) -> u8; }\n\
         impl<P: Part + Clone> Part for &'_ P { fn part(self) -> u8 { 1 } }\n\
         impl Part for Node { fn part(self) -> u8 { 2 } }\n\
         pub struct Set;\n\
         impl IntoIterator for Set { type Item = u8; type IntoIter = std::vec::IntoIter<u8>; fn into_iter(self) -> Self::IntoIter { todo!() } }\n\
         impl<'a> IntoIterator for &'a Set { type Item = u8; type IntoIter = std::vec::IntoIter<u8>; fn into_iter(self) -> Self::IntoIter { todo!() } }\n\
         impl Set {\n\
         \x20   fn borrowed(&self) { self.into_iter(); }\n\
         \x20   fn whole(self) { self.into_iter(); }\n\
         \x20   fn same(&self) -> &Set { self }\n\
         }\n\
         struct Tree { node: Node }\n\
         impl Tree {\n\
         \x20   fn node(&self) -> &Node { &self.node }\n\
         \x20   fn own(&self) -> Node { todo!() }\n\
         \x20   fn maybe(&self) -> Option<Node> { todo!() }\n\
         \x20   fn seen(&self) -> Option<&Node> { todo!() }\n\
         \x20   fn any<T>(&self, of: T) -> T { of }\n\
         }\n\
         fn calls(tree: Tree, set: Set) -> Option<u8> {\n\
         \x20   tree.node().part();\n\
         \x20   tree.own().part();\n\
         \x20   tree.maybe()?.part();\n\
         \x20   tree.seen()?.part();\n\
         \x20   set.same().into_iter();\n\
         \x20   tree.any(&set).into_iter();\n\
         \x20   for (_, set) in [(1, &set)] { set.into_iter(); }\n\
         \x20   None\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "part" || name == "into_iter").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    // What `any` gives is a reference that its type does not show, and so is what the loop binds.
    assert_eq!(found(&index), [(9, 7), (10, 6), (22, 3), (23, 4), (24, 4), (25, 3), (26, 7)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("fn own(&self) -> Node", "fn own(&self) -> &Node")).unwrap();
    bench.check(&mut index, &[lib], "it gives a reference now");
    assert_eq!(found(&index), [(9, 7), (10, 6), (22, 3), (23, 3), (24, 4), (25, 3), (26, 7)]);
}

#[test]
fn rust_the_type_of_an_index_says_what_the_element_is() {
    let mut bench = Bench::new("rust-index-types");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "use std::ops::Index;\n\
         pub struct Row;\n\
         impl Row { fn show(&self) {} }\n\
         pub struct Cell;\n\
         impl Cell { fn show(&self) {} }\n\
         #[derive(Clone, Copy)]\n\
         pub struct RowId(u32);\n\
         #[derive(Clone, Copy)]\n\
         pub struct CellId(u32);\n\
         pub struct Table { first: RowId }\n\
         impl Index<RowId> for Table { type Output = Row; fn index(&self, _: RowId) -> &Row { todo!() } }\n\
         impl Index<CellId> for Table { type Output = Cell; fn index(&self, _: CellId) -> &Cell { todo!() } }\n\
         fn calls(table: &Table, row: RowId, cell: CellId) {\n\
         \x20   table[row].show();\n\
         \x20   table[cell].show();\n\
         \x20   table[table.first].show();\n\
         \x20   table[elsewhere::id()].show();\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(14, 3), (15, 5), (16, 3)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("first: RowId", "first: CellId")).unwrap();
    bench.check(&mut index, &[lib], "the field has another type");
    assert_eq!(found(&index), [(14, 3), (15, 5), (16, 5)]);
}

#[test]
fn rust_collect_fills_what_a_type_leaves_open() {
    let mut bench = Bench::new("rust-collect-open");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "use std::collections::HashMap;\n\
         use smallvec::SmallVec;\n\
         pub struct Key;\n\
         impl Key { fn show(&self) {} fn check(self) -> Result<Key, u8> { Ok(self) } }\n\
         pub struct Leaf;\n\
         impl Leaf { fn show(&self) {} fn is_empty(&self) -> bool { true } }\n\
         pub struct Own<T>(T);\n\
         impl<T> Own<T> { fn first(&self) -> &T { &self.0 } }\n\
         fn calls(keys: Vec<Key>, leaves: Vec<Leaf>, pairs: Vec<(Key, Leaf)>) -> Result<(), u8> {\n\
         \x20   let some: Vec<_> = leaves.iter().collect();\n\
         \x20   some[0].show();\n\
         \x20   let known: Result<Vec<_>, _> = keys.into_iter().map(|key| key.check()).collect();\n\
         \x20   known?[0].show();\n\
         \x20   let tried: Vec<_> = keys.into_iter().map(|key| key.check()).collect::<Result<_, _>>()?;\n\
         \x20   tried[0].show();\n\
         \x20   let by: HashMap<_, _> = pairs.iter().collect();\n\
         \x20   for (key, leaf) in &by { key.show(); leaf.show(); }\n\
         \x20   let few: SmallVec<_> = leaves.iter().collect();\n\
         \x20   few.is_empty();\n\
         \x20   for leaf in few { leaf.show(); }\n\
         \x20   let (left, right): (Vec<_>, Vec<_>) = pairs.iter().unzip();\n\
         \x20   left[0].show(); right[0].show();\n\
         \x20   let (yes, no): (Vec<_>, Vec<_>) = leaves.iter().partition(|leaf| leaf.is_empty());\n\
         \x20   yes[0].show(); no[0].show();\n\
         \x20   let own: Own<_> = leaves.iter().collect();\n\
         \x20   own.first().show();\n\
         \x20   let far: Vec<_> = elsewhere::leaves().collect();\n\
         \x20   far[0].show();\n\
         \x20   Ok(())\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show" || name == "is_empty").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    // `few.is_empty()` is the vector's. What `Own` makes of the items is up to its `FromIterator`.
    let mut wanted = [(11, 6), (13, 4), (15, 4), (17, 4), (17, 6), (20, 6), (22, 4), (22, 6), (23, 6), (24, 6), (24, 6)];
    assert_eq!(found(&index), wanted);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("leaves: Vec<Leaf>, pairs: Vec<(Key, Leaf)>", "leaves: Vec<Leaf>, pairs: Vec<(Leaf, Leaf)>")).unwrap();
    bench.check(&mut index, &[lib], "the pairs hold something else");
    (wanted[3], wanted[6]) = ((17, 6), (22, 6));
    assert_eq!(found(&index), wanted);
}

#[test]
fn rust_what_return_and_break_give_is_a_branch() {
    let mut bench = Bench::new("rust-return-branches");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "pub struct Leaf;\n\
         impl Leaf { fn show(&self) {} }\n\
         pub struct Twig;\n\
         impl Twig { fn show(&self) {} }\n\
         fn calls(leaves: Vec<Leaf>, twigs: Vec<Twig>, on: bool) -> Option<u8> {\n\
         \x20   leaves.iter().find_map(|leaf| { if on { return Some(leaf); } None }).unwrap().show();\n\
         \x20   let one = if on { None } else { Some(&twigs[0]) };\n\
         \x20   one?.show();\n\
         \x20   let two = match on { true => Err(1u8), false => Ok(&leaves[0]) };\n\
         \x20   two.unwrap().show();\n\
         \x20   let three = loop { if on { break twigs.pop()?; } };\n\
         \x20   three.show();\n\
         \x20   leaves.iter().map(|_| { fn inner(of: Twig) -> Twig { return of; } elsewhere::leaf() }).next()?.show();\n\
         \x20   let four = 'out: loop { let five = loop { break 'out twigs.pop()?; }; five.show(); };\n\
         \x20   let six = std::iter::once(1).map(|_| async { if on { return Leaf; } todo!() }).next()?;\n\
         \x20   async { six.await.show(); };\n\
         \x20   None\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    // The `return` of `inner` is no branch of the closure around it, and `break 'out` none of the loop it stands in.
    assert_eq!(found(&index), [(6, 2), (8, 4), (10, 2), (12, 4), (16, 2)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("break twigs.pop()?; } };", "break leaves.pop()?; } };")).unwrap();
    bench.check(&mut index, &[lib], "the loop gives something else");
    assert_eq!(found(&index), [(6, 2), (8, 4), (10, 2), (12, 2), (16, 2)]);
}

#[test]
fn rust_the_place_of_an_expression_says_what_is_asked_for() {
    let mut bench = Bench::new("rust-asked-types");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "pub struct Keys;\n\
         impl Default for Keys { fn default() -> Self { Keys } }\n\
         pub struct Home { keys: Keys, next: Option<Box<dyn Fn(&App)>>, size: u8 }\n\
         impl Default for Home { fn default() -> Self { todo!() } }\n\
         pub struct App;\n\
         impl App { fn show(&self) {} }\n\
         pub struct Far;\n\
         pub struct Near;\n\
         pub struct File;\n\
         impl AsRef<Far> for File { fn as_ref(&self) -> &Far { todo!() } }\n\
         impl AsRef<Near> for File { fn as_ref(&self) -> &Near { todo!() } }\n\
         pub enum Job { Now(Box<dyn FnOnce(&App) -> u8>), Later { call: fn(&App) } }\n\
         fn take(_: Keys, _: Option<&dyn Fn(&App)>, _: Vec<(u8, Option<&dyn Fn(&App)>)>) {}\n\
         fn any<T>(of: T) -> T { of }\n\
         fn places(mut home: Home, file: File, on: bool) {\n\
         \x20   let made = Home { keys: Default::default(), ..Default::default() };\n\
         \x20   take(Default::default(), Some(&|app| app.show()), vec![(1, Some(&|app| app.show()))]);\n\
         \x20   let job = Job::Now(Box::new(|app| { app.show(); 1 }));\n\
         \x20   let later = Job::Later { call: |app| app.show() };\n\
         \x20   home.next = if on { Some(Box::new(|app| app.show())) } else { None };\n\
         \x20   let near: &Near = file.as_ref();\n\
         \x20   let call: &dyn Fn(&App) = &|app| app.show();\n\
         }\n\
         fn far(file: &File) -> &Far { file.as_ref() }\n\
         fn open(file: File) {\n\
         \x20   any(Default::default());\n\
         \x20   any(|app| app.show());\n\
         \x20   let near = file.as_ref();\n\
         \x20   elsewhere::take(Default::default(), |app| app.show());\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| ["default", "show", "as_ref"].contains(&name.as_str())).filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    // In `open`, no place says which type it is.
    let mut wanted = [(16, 2), (16, 4), (17, 2), (17, 6), (17, 6), (18, 6), (19, 6), (20, 6), (21, 11), (22, 6), (24, 10)];
    assert_eq!(found(&index), wanted);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("let near: &Near", "let near: &Far")).unwrap();
    bench.check(&mut index, &[lib], "another type is asked for");
    wanted[8] = (21, 10);
    assert_eq!(found(&index), wanted);
}

#[test]
fn rust_what_is_done_with_a_local_later_says_its_type() {
    let mut bench = Bench::new("rust-open-locals");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "use std::collections::HashMap;\n\
         pub struct Circle;\n\
         impl Circle { fn area(&self) {} }\n\
         pub struct Square;\n\
         impl Square { fn area(&self) {} }\n\
         fn circle() -> Circle { Circle }\n\
         fn square() -> Square { Square }\n\
         fn take(_: &mut Vec<Circle>) {}\n\
         pub struct Sender<T>(T);\n\
         pub struct Receiver<T>(T);\n\
         impl<T> Sender<T> { fn send(&self, _: T) {} }\n\
         impl<T> Receiver<T> { fn receive(&self) -> T { todo!() } }\n\
         fn channel<T>() -> (Sender<T>, Receiver<T>) { todo!() }\n\
         fn pushed() { let mut all = Vec::new(); all.push(circle()); all[0].area(); }\n\
         fn keyed() { let mut map = HashMap::new(); map.entry(1).or_insert_with(Vec::new).push(square()); map[&1][0].area(); }\n\
         fn given() { let mut all = Vec::with_capacity(2); all[0].area(); take(&mut all); }\n\
         fn unset(on: bool) { let one; if on { one = circle(); } else { return; } one.area(); }\n\
         fn unlike() { let mut last = None; if last.is_some() { last.unwrap().area(); } last = Some(square()); }\n\
         fn paired() { let (tx, rx) = channel(); tx.send(circle()); rx.receive().area(); }\n\
         fn given_back() -> Vec<Square> { let mut all = Vec::new(); all[0].area(); all }\n\
         fn unsaid() { let mut all = Vec::new(); all.push(elsewhere::circle()); all[0].area(); }\n\
         fn hidden() { let mut all = Vec::new(); { let mut all = Vec::new(); all.push(circle()); } all[0].area(); }\n\
         fn round() { let mut one = Vec::new(); let mut other = Vec::new(); one.extend(other.iter()); other.extend(one.iter()); one[0].area(); }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "area").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    // `unsaid`, `hidden` and `round` do not say it.
    let mut wanted = [(14, 3), (15, 5), (16, 3), (17, 3), (18, 5), (19, 3), (20, 5)];
    assert_eq!(found(&index), wanted);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("all.push(circle()); all[0]", "all.push(square()); all[0]")).unwrap();
    bench.check(&mut index, &[lib], "another type is pushed");
    wanted[0] = (14, 5);
    assert_eq!(found(&index), wanted);
}

#[test]
fn rust_a_type_an_impl_gives_a_trait_is_no_type_of_the_file() {
    let mut bench = Bench::new("rust-associated-types");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/fault.rs", "pub struct Error;\nimpl Error { pub fn show(&self) {} }\npub struct Other;\nimpl Other { pub fn show(&self) {} }\n");
    let lib = bench.write(
        "src/lib.rs",
        "mod fault;\n\
         use fault::Error;\n\
         pub trait Read { type Error; fn read(&self) -> Self::Error; }\n\
         pub struct File;\n\
         impl Read for File { type Error = Error; fn read(&self) -> Self::Error { todo!() } }\n\
         fn fail() -> Error { Error }\n\
         fn run(file: File) {\n\
         \x20   fail().show();\n\
         \x20   file.read().show();\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(8, 2), (9, 2)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("type Error = Error;", "type Error = fault::Other;")).unwrap();
    bench.check(&mut index, &[lib], "the impl gives another type");
    assert_eq!(found(&index), [(8, 2), (9, 4)]);
}

/// What an edit reaches through many files is found after the edit is applied. Until then, answers that follow calls do not give what was kept for those files.
#[test]
fn answers_that_follow_calls_wait_for_what_an_edit_reaches_through_many_files() {
    let mut bench = Bench::new("far");
    let lib = bench.write("lib.ts", "export class One { run() {} }\nexport class Two { run() {} }\nexport type T0 = One;\n");
    for at in 1..=40 {
        let from = if at == 1 { "lib".to_string() } else { format!("t{}", at - 1) };
        bench.write(&format!("t{at}.ts"), &format!("import type {{ T{} }} from './{from}';\nexport type T{at} = T{};\n", at - 1, at - 1));
    }
    bench.write("use.ts", "import type { T40 } from './t40';\nexport function go(it: T40) { it.run(); }\n");
    let mut index = bench.open();
    settle(&mut index);
    let asked = |index: &Index, name: &str, show: Show| {
        let request = Request { name: Some(name.to_string()), limit: 100, show, ..Default::default() };
        render(&find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap())
    };
    assert!(asked(&index, "One.run", Show::Impact).contains("use.ts") && asked(&index, "go", Show::Calls).contains("One.run"));

    let text = fs::read_to_string(&lib).unwrap().replace("T0 = One", "T0 = Two");
    fs::write(&lib, text).unwrap();
    index.sync(Scan::Paths(&[lib.clone()])).unwrap();
    let left: i64 = index.db().query_row("SELECT COUNT(*) FROM moved WHERE done = 0", [], |row| row.get(0)).unwrap();
    assert!(left > 0, "the chain is too short: the edit was followed to its end at once");
    let before = [asked(&index, "One.run", Show::Impact), asked(&index, "Two.run", Show::Impact), asked(&index, "go", Show::Calls)];
    assert!(!before[0].contains("use.ts") && before[1].contains("use.ts") && before[2].contains("Two.run"), "{before:?}");
    bench.check(&mut index, &[lib], "a type many files lead to changed");
}

/// Which holder of a file a settled call reaches is kept with the call. When a member moves to another class of that file, calls in other files follow it.
#[test]
fn calls_follow_a_member_that_moves_to_another_class_of_its_file() {
    let mut bench = Bench::new("holder");
    bench.write("app/use.ts", "import { Low, High } from '../lib/both';\nexport function go(low: Low, high: High) {\n  low.run();\n  high.run(); low.run();\n}\n");
    let both = |low: &str, high: &str| format!("export class High {{ {high} }}\nexport class Low extends High {{ {low} }}\n");
    bench.write("lib/both.ts", &both("run() {}", "run() {}"));
    let mut index = bench.open();
    let confirmed = |index: &Index, name: &str| {
        let request = Request { name: Some(name.to_string()), limit: 100, ..Default::default() };
        let answer = find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap();
        let sites = answer["callers"].as_array().unwrap_or_else(|| panic!("{answer}")).iter().filter(|site| site["certainty"] == "confirmed").map(|site| site["line"].as_u64().unwrap()).collect::<Vec<_>>();
        (sites, answer["total"]["confirmed_callers"].as_u64().unwrap())
    };
    assert_eq!([confirmed(&index, "Low.run"), confirmed(&index, "High.run"), confirmed(&index, "run")], [(vec![3, 4], 2), (vec![4], 1), (vec![3, 4], 2)]);

    let changed = bench.write("lib/both.ts", &both("", "run() {}"));
    bench.check(&mut index, &[changed], "a member left to the ancestor");
    assert_eq!([confirmed(&index, "High.run"), confirmed(&index, "run")], [(vec![3, 4], 2), (vec![3, 4], 2)]);
}

/// A caller asked for before the index is settled is read without the calls before it in the chain.
#[test]
fn rust_a_long_chain_of_calls_is_read_the_same_before_and_after_settling() {
    let bench = Bench::new("rust-long-chain");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let steps = ".step()".repeat(90);
    bench.write(
        "src/lib.rs",
        &format!(
            "pub struct Chain;\n\
             impl Chain {{\n\
             \x20   pub fn step(self) -> Chain {{ self }}\n\
             \x20   pub fn end(self) {{}}\n\
             }}\n\
             fn run(of: Chain) {{ of{steps}.end(); }}\n"
        ),
    );
    let mut index = bench.open();
    let before = callers_of(&index, "end", "src/lib.rs");
    settle(&mut index);
    assert_eq!(before, callers_of(&index, "end", "src/lib.rs"));
    assert_eq!(before, ["src/lib.rs:6 confirmed"]);
}

/// Code in the middle of an edit may define things by themselves. Reading it ends, and what stands beside it is linked.
#[test]
fn rust_types_and_locals_that_go_round_are_read_to_an_end() {
    let bench = Bench::new("rust-going-round");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let all: Vec<String> = (0..12).map(|at| format!("all{at}")).collect();
    let made: String = all.iter().map(|name| format!("let mut {name} = Vec::new(); ")).collect();
    let mixed: String = all.iter().flat_map(|one| all.iter().filter(move |other| *other != one).map(move |other| format!("{one}.extend({other}.iter()); "))).collect();
    bench.write(
        "src/lib.rs",
        &format!(
            "pub struct Circle;\n\
             impl Circle {{ fn area(&self) {{}} }}\n\
             impl Default for Circle {{ fn default() -> Self {{ Circle }} }}\n\
             type One = (Other, Other, Other, Circle);\n\
             type Other = (One, One, One, Circle);\n\
             pub trait Shape {{ type Part; fn part(&self) -> Self::Part; }}\n\
             pub struct Wrap<T>(T);\n\
             impl<T> Shape for Wrap<T> {{ type Part = (<Wrap<Wrap<T>> as Shape>::Part, <Wrap<(T, T)> as Shape>::Part, Circle); fn part(&self) -> Self::Part {{ todo!() }} }}\n\
             fn many<A, B, C, D, E, F, G, H, I, J, K, L>(_: (A, B), _: (B, C), _: (C, D), _: (D, E), _: (E, F), _: (F, G), _: (G, H), _: (H, I), _: (I, J), _: (J, K), _: (K, L), _: (L, A)) {{}}\n\
             fn aliases(one: One) {{ one.3.area(); one.0.3.area(); }}\n\
             fn parts(of: Wrap<u8>) {{ of.part().2.area(); }}\n\
             fn asked() {{ many({}); }}\n\
             fn locals() {{ {made}{mixed} all0[0].area(); }}\n",
            ["Default::default()"; 12].join(", "),
        ),
    );
    let mut index = bench.open();
    settle(&mut index);
    let mut found: Vec<usize> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "area").map(|(_, line, ..)| line).collect();
    found.sort();
    assert_eq!(found, [10, 10, 11]);
}

/// The build that is read has every cargo feature and is one for x86-64 linux.
#[test]
fn rust_features_and_the_machine_say_which_of_two_is_meant() {
    let mut bench = Bench::new("rust-cfg-features");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "macro_rules! error_trait {\n\
         \x20   ($($above:tt)*) => { pub trait Error: $($above)* { fn custom(text: &str) -> Self; } };\n\
         }\n\
         #[cfg(feature = \"std\")]\n\
         error_trait!(Sized + std::error::Error);\n\
         #[cfg(not(feature = \"std\"))]\n\
         error_trait!(Sized + std::fmt::Debug);\n\
         #[cfg(target_arch = \"wasm32\")]\n\
         mod place { pub struct Spot; impl Spot { pub fn at(&self) {} } pub fn find() -> Spot { make() } fn make() -> Spot { Spot } }\n\
         #[cfg(target_pointer_width = \"64\")]\n\
         mod place { pub struct Spot; impl Spot { pub fn at(&self) {} } pub fn find() -> Spot { make() } fn make() -> Spot { Spot } }\n\
         pub struct Own;\n\
         #[cfg(feature = \"one\")]\n\
         impl Own { fn open(&self) {} }\n\
         #[cfg(feature = \"other\")]\n\
         impl Own { fn open(&self) {} }\n\
         fn calls<E: Error>(own: &Own, spot: &place::Spot) -> E {\n\
         \x20   spot.at();\n\
         \x20   place::find();\n\
         \x20   own.open();\n\
         \x20   Error::custom(\"\")\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, name, line of the definition)
    let found = |index: &Index| -> Vec<(usize, String, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter_map(|(_, line, name, .., at)| Some((line, name, at?.0))).collect();
        found.sort();
        found
    };
    let of = |line, name: &str, at| (line, name.to_string(), at);
    // What is left out calls what is left out with it. Features that exclude each other leave `open` undecided.
    assert_eq!(found(&index), [of(9, "make", 9), of(11, "make", 11), of(18, "at", 11), of(19, "find", 11), of(21, "custom", 4)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("wasm32", "x86_64").replace("\"64\"", "\"32\"").replace("feature = \"std\"", "windows")).unwrap();
    bench.check(&mut index, &[lib], "the other ones are built");
    assert_eq!(found(&index), [of(9, "make", 9), of(11, "make", 11), of(18, "at", 9), of(19, "find", 9), of(21, "custom", 6)]);
}

#[test]
fn rust_constants_of_a_block_a_module_and_a_thread_have_types() {
    let mut bench = Bench::new("rust-constants");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "pub struct Slot;\n\
         impl Slot { const fn new() -> Slot { Slot } fn show(&self) {} fn with(&self, _: impl Fn(&Slot)) {} }\n\
         pub struct Other;\n\
         impl Other { fn show(&self) {} }\n\
         fn block() {\n\
         \x20   ONCE.show();\n\
         \x20   static ONCE: Slot = Slot::new();\n\
         \x20   fn inner() { ONCE.show(); }\n\
         \x20   { const ONCE: Other = Other; ONCE.show(); }\n\
         \x20   ONCE.with(|slot| slot.show());\n\
         }\n\
         mod inside {\n\
         \x20   use super::Other;\n\
         \x20   static ONCE: Other = Other;\n\
         \x20   fn run() { ONCE.show(); }\n\
         }\n\
         fn outside() { ONCE.show(); }\n\
         thread_local! {\n\
         \x20   static HERE: Slot = const { Slot::new() };\n\
         \x20   static THERE: Other = Other;\n\
         }\n\
         fn threads() {\n\
         \x20   HERE.with(|slot| slot.show());\n\
         \x20   THERE.with(|other| other.show());\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, name, line of the definition)
    let found = |index: &Index| -> Vec<(usize, String, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show" || name == "with").filter_map(|(_, line, name, .., at)| Some((line, name, at?.0))).collect();
        found.sort();
        found
    };
    let of = |line, name: &str, at| (line, name.to_string(), at);
    // `HERE.with(..)` is the thread's own, not that of `Slot`.
    let expected = [of(6, "show", 2), of(8, "show", 2), of(9, "show", 4), of(10, "show", 2), of(10, "with", 2), of(15, "show", 4), of(23, "show", 2), of(24, "show", 4)];
    assert_eq!(found(&index), expected);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("static HERE: Slot", "static HERE: Other")).unwrap();
    bench.check(&mut index, &[lib], "the thread holds another type");
    assert_eq!(found(&index)[6..], [of(23, "show", 4), of(24, "show", 4)]);
}

#[test]
fn rust_a_type_of_an_inline_module_beside_a_use_of_its_name() {
    let mut bench = Bench::new("rust-inline-name");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/ser.rs", "pub trait Map { fn entry(&self) {} }\npub struct Cell;\nimpl Cell { pub fn entry(&self) {} }\n");
    let lib = bench.write(
        "src/lib.rs",
        "pub mod ser;\n\
         use crate::ser::{Cell, Map};\n\
         mod content {\n\
         \x20   pub struct Map;\n\
         \x20   impl Map { pub fn entry(&self) {} }\n\
         \x20   fn inside(map: &Map) { map.entry(); }\n\
         }\n\
         fn bound<M: Map>(map: &M) { map.entry(); }\n\
         fn path(map: &content::Map, cell: &Cell) {\n\
         \x20   map.entry();\n\
         \x20   cell.entry();\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, file and line of the definition)
    let found = |index: &Index| -> Vec<(usize, String, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "entry").filter_map(|(_, line, _, _, to, _, at)| Some((line, to, at?.0))).collect();
        found.sort();
        found
    };
    let of = |line, file: &str, at| (line, file.to_string(), at);
    assert_eq!(found(&index), [of(6, "src/lib.rs", 5), of(8, "src/ser.rs", 1), of(10, "src/lib.rs", 5), of(11, "src/ser.rs", 3)]);
    // Without the `use`, the name means nothing outside the module.
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("use crate::ser::{Cell, Map};", "use crate::ser::Cell;")).unwrap();
    bench.check(&mut index, &[lib], "one use less");
    assert_eq!(found(&index), [of(6, "src/lib.rs", 5), of(10, "src/lib.rs", 5), of(11, "src/ser.rs", 3)]);
}

#[test]
fn rust_a_trait_beside_the_macro_that_derives_it() {
    let mut bench = Bench::new("rust-derive-name");
    let package = |name: &str, more: &str| format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n{more}");
    bench.write("Cargo.toml", "[workspace]\nmembers = [\"made\", \"base\", \"app\"]\n");
    bench.write("made/Cargo.toml", &package("made", "[lib]\nproc-macro = true\n"));
    bench.write("made/src/lib.rs", "#[proc_macro_derive(Shown)]\npub fn derive_shown(input: TokenStream) -> TokenStream { input }\n");
    bench.write("base/Cargo.toml", &package("base", ""));
    let base = bench.write(
        "base/src/lib.rs",
        "pub trait Shown {\n\
         \x20   fn show(&self) {}\n\
         \x20   #[cfg(windows)]\n\
         \x20   fn place(&self);\n\
         \x20   #[cfg(not(windows))]\n\
         \x20   fn place(&self) {}\n\
         }\n",
    );
    bench.write("app/Cargo.toml", &package("app", "[dependencies]\nmade = { path = \"../made\" }\nbase = { path = \"../base\" }\n"));
    bench.write("app/src/lib.rs", "use base::Shown;\nuse made::Shown;\nfn run<T: Shown>(it: &T) {\n    it.show();\n    it.place();\n}\n");
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, file and line of the definition)
    let found = |index: &Index| -> Vec<(usize, String, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter_map(|(_, line, _, _, to, _, at)| Some((line, to, at?.0))).collect();
        found.sort();
        found
    };
    let of = |line, at| (line, "base/src/lib.rs".to_string(), at);
    assert_eq!(found(&index), [of(4, 2), of(5, 6)]);
    // Two traits of one name say nothing.
    let text = fs::read_to_string(&base).unwrap();
    let made = bench.write("made/src/lib.rs", "pub trait Shown { fn show(&self) {} }\n");
    bench.check(&mut index, &[made], "a trait instead of the macro");
    assert_eq!(found(&index), []);
    fs::write(&base, text.replace("windows", "unix")).unwrap();
    let made = bench.write("made/src/lib.rs", "#[proc_macro_derive(Shown)]\npub fn derive_shown(input: TokenStream) -> TokenStream { input }\n");
    bench.check(&mut index, &[base, made], "the macro again, and the other method is built");
    assert_eq!(found(&index), [of(4, 2), of(5, 4)]);
    // One crate gives both: `use all::Shown` brings the macro it names and the trait of its star.
    bench.write("all/Cargo.toml", &package("all", "[dependencies]\nmade = { path = \"../made\" }\nbase = { path = \"../base\" }\n"));
    let all = bench.write("all/src/lib.rs", "pub use base::*;\npub use made::{self, Shown};\n");
    let app = bench.write("app/Cargo.toml", &package("app", "[dependencies]\nall = { path = \"../all\" }\n"));
    let user = bench.write("app/src/lib.rs", "use all::Shown;\nstruct It;\nimpl Shown for It {}\nfn run<T: Shown>(it: &T) {\n    it.show();\n}\n");
    bench.check(&mut index, &[all, app, user], "a crate that exports both again");
    assert_eq!(found(&index), [of(5, 2)]);
    let made = bench.write("made/src/lib.rs", "pub fn derive_shown(input: TokenStream) -> TokenStream { input }\npub struct Shown;\n");
    bench.check(&mut index, &[made], "a struct has the name now, which hides the star's");
    assert_eq!(found(&index), []);
}

#[test]
fn rust_what_iterators_and_paths_give() {
    let mut bench = Bench::new("rust-iterators-paths");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/name.rs",
        "use proc_macro2::Ident;\n\
         use syn::LitStr;\n\
         pub struct Name;\n\
         impl From<&Ident> for Name { fn from(_: &Ident) -> Name { Name } }\n\
         impl From<&LitStr> for Name { fn from(_: &LitStr) -> Name { Name } }\n",
    );
    let lib = bench.write(
        "src/lib.rs",
        "pub mod name;\n\
         use crate::name::Name;\n\
         use syn::Ident;\n\
         pub trait Shown { fn show(&self); }\n\
         impl Shown for str { fn show(&self) {} }\n\
         impl Shown for std::path::Path { fn show(&self) {} }\n\
         pub struct Leaf;\n\
         impl Leaf { fn show(&self) {} }\n\
         fn calls(leaves: &[Leaf], path: &std::path::PathBuf, name: Ident) {\n\
         \x20   let all = leaves.iter().enumerate();\n\
         \x20   all.clone().for_each(|(_, leaf)| leaf.show());\n\
         \x20   path.file_name().unwrap().to_str().unwrap().show();\n\
         \x20   path.as_path().show();\n\
         \x20   path.elsewhere().show();\n\
         \x20   Name::from(&name);\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show" || name == "from").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(11, 8), (12, 5), (13, 6), (15, 4)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("use syn::Ident;", "use syn::LitStr as Ident;")).unwrap();
    bench.check(&mut index, &[lib], "another type of that crate");
    assert_eq!(found(&index), [(11, 8), (12, 5), (13, 6), (15, 5)]);
}

#[test]
fn rust_constants_of_an_impl_have_the_type_written_for_them() {
    let mut bench = Bench::new("rust-impl-constants");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let kind = bench.write(
        "src/kind.rs",
        "pub struct Leaf;\n\
         impl Leaf { pub fn show(&self) {} }\n\
         pub enum Kind { One, Two }\n\
         impl Kind {\n\
         \x20   pub const ALL: &'static [Kind] = &[Kind::One, Kind::Two];\n\
         \x20   pub const LEAF: Leaf = Leaf;\n\
         \x20   pub fn show(&self) {}\n\
         }\n\
         pub trait Held { const HELD: Leaf; }\n\
         impl Held for Kind { const HELD: Leaf = Leaf; }\n",
    );
    bench.write(
        "src/lib.rs",
        "pub mod kind;\n\
         use crate::kind::{Held, Kind};\n\
         fn calls() {\n\
         \x20   for kind in Kind::ALL { kind.show(); }\n\
         \x20   Kind::LEAF.show();\n\
         \x20   Kind::HELD.show();\n\
         \x20   Kind::ALL.show();\n\
         \x20   Kind::One.show();\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    // A slice has no `show`: `ALL` is no value of `Kind` itself.
    assert_eq!(found(&index), [(4, 7), (5, 2), (6, 2), (8, 7)]);
    let text = fs::read_to_string(&kind).unwrap();
    fs::write(&kind, text.replace("LEAF: Leaf = Leaf", "LEAF: Kind = Kind::One")).unwrap();
    bench.check(&mut index, &[kind], "a constant of another type");
    assert_eq!(found(&index), [(4, 7), (5, 7), (6, 2), (8, 7)]);
}

#[test]
fn rust_a_private_method_counts_where_its_module_reaches() {
    let mut bench = Bench::new("rust-private-methods");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write("src/lib.rs", "pub mod a;\nmod far;\n");
    let calls = "fn calls(leaf: &Leaf) {\n    leaf.own();\n    leaf.near();\n    leaf.within();\n    leaf.open();\n}\n";
    bench.write("src/a.rs", &format!("pub mod types;\nmod beside;\nuse types::{{Leaf, Shown}};\n{calls}"));
    let types = bench.write(
        "src/a/types.rs",
        "mod inner;\n\
         pub struct Leaf;\n\
         impl Leaf {\n\
         \x20   fn own(&self) {}\n\
         \x20   pub(super) fn near(&self) {}\n\
         \x20   pub(in crate::a) fn within(&self) {}\n\
         \x20   pub(crate) fn open(&self) {}\n\
         }\n\
         pub trait Shown {\n\
         \x20   fn own(&self) {}\n\
         \x20   fn near(&self) {}\n\
         \x20   fn within(&self) {}\n\
         \x20   fn open(&self) {}\n\
         }\n\
         impl Shown for Leaf {}\n",
    );
    bench.write("src/a/types/inner.rs", &format!("use super::{{Leaf, Shown}};\n{calls}"));
    bench.write("src/a/beside.rs", &format!("use super::types::{{Leaf, Shown}};\n{calls}"));
    bench.write("src/far.rs", &format!("use crate::a::types::{{Leaf, Shown}};\n{calls}"));
    // Another crate of the package.
    bench.write("tests/outside.rs", &format!("use p::a::types::{{Leaf, Shown}};\n{calls}"));
    let mut index = bench.open();
    settle(&mut index);
    // Per file, the line of the definition for each name.
    let found = |index: &Index| -> Vec<(String, String)> {
        let mut found: std::collections::BTreeMap<String, Vec<String>> = Default::default();
        for (from, _, name, _, _, _, at) in confirmed(index.db()).unwrap() {
            if let Some(at) = at {
                found.entry(from).or_default().push(format!("{name} {}", at.0));
            }
        }
        found.into_iter().map(|(from, mut names)| { names.sort(); (from, names.join(", ")) }).collect()
    };
    let of = |from: &str, names: &str| (from.to_string(), names.to_string());
    assert_eq!(
        found(&index),
        [
            of("src/a.rs", "near 5, open 7, own 10"),
            of("src/a/beside.rs", "near 5, open 7, own 10"),
            of("src/a/types/inner.rs", "near 5, open 7, own 4"),
            of("src/far.rs", "near 11, open 7, own 10"),
            of("tests/outside.rs", "near 11, open 7, own 10"),
        ]
    );
    let text = fs::read_to_string(&types).unwrap();
    fs::write(&types, text.replace("    fn own(&self) {}\n    pub(super)", "    pub fn own(&self) {}\n    pub(super)")).unwrap();
    bench.check(&mut index, &[types], "a method made public");
    assert_eq!(found(&index)[3], of("src/far.rs", "near 11, open 7, own 4"));
}

#[test]
fn rust_an_empty_vec_is_filled_by_what_is_pushed() {
    let mut bench = Bench::new("rust-empty-vec");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "use smallvec::{SmallVec, smallvec};\n\
         pub struct Leaf;\n\
         impl Leaf { pub fn show(&self) {} }\n\
         pub struct Other;\n\
         impl Other { pub fn show(&self) {} }\n\
         pub trait Held { fn hold(&self); }\n\
         impl Held for Vec<Leaf> { fn hold(&self) {} }\n\
         impl Held for SmallVec<[Leaf; 2]> { fn hold(&self) {} }\n\
         fn calls(leaf: Leaf, other: Other) {\n\
         \x20   let mut plain = vec![];\n\
         \x20   plain.push(leaf);\n\
         \x20   plain[0].show();\n\
         \x20   let mut stack: Vec<(_, SmallVec<[_; 2]>)> = vec![];\n\
         \x20   stack.push((1, smallvec![other]));\n\
         \x20   while let Some((_, ref mut few)) = stack.pop() {\n\
         \x20       few.pop().unwrap().show();\n\
         \x20   }\n\
         \x20   let unknown = vec![];\n\
         \x20   unknown[0].show();\n\
         \x20   vec![Leaf].hold();\n\
         \x20   smallvec![Leaf].hold();\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show" || name == "hold").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(12, 3), (16, 5), (20, 7), (21, 8)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("plain.push(leaf)", "plain.push(other)").replace("smallvec![other]", "smallvec![leaf]")).unwrap();
    bench.check(&mut index, &[lib], "other values pushed");
    assert_eq!(found(&index), [(12, 5), (16, 3), (20, 7), (21, 8)]);
}

#[test]
fn rust_a_function_given_by_its_path_returns_for_what_it_is_handed() {
    let mut bench = Bench::new("rust-function-values");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    let lib = bench.write(
        "src/lib.rs",
        "use either::Either;\n\
         pub struct Leaf;\n\
         impl Leaf { pub fn show(&self) {} }\n\
         pub struct Twig;\n\
         impl Twig { pub fn show(&self) {} }\n\
         pub struct Pair<T>(T, u32);\n\
         impl<T> Pair<T> { pub fn first(self) -> T { self.0 } }\n\
         pub enum Kind<T> { One(T), None }\n\
         fn calls(leaf: Option<Leaf>, twig: Option<Twig>, pair: Option<Pair<Twig>>, other: Option<Leaf>) {\n\
         \x20   match leaf.map(Either::Left).or_else(|| twig.map(Either::Right)).unwrap() {\n\
         \x20       Either::Left(one) => one.show(),\n\
         \x20       Either::Right(two) => two.show(),\n\
         \x20   }\n\
         \x20   pair.map(Pair::first).unwrap().show();\n\
         \x20   if let Some(Kind::One(one)) = other.map(Kind::One) { one.show(); }\n\
         \x20   other.map(elsewhere::made).unwrap().show();\n\
         }\n",
    );
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    assert_eq!(found(&index), [(11, 3), (12, 5), (14, 5), (15, 3)]);
    let text = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, text.replace("Option<Pair<Twig>>", "Option<Pair<Leaf>>").replace("other: Option<Leaf>", "other: Option<Twig>")).unwrap();
    bench.check(&mut index, &[lib], "other types handed");
    assert_eq!(found(&index), [(11, 3), (12, 5), (14, 3), (15, 5)]);
}

#[test]
fn rust_an_iterator_of_the_repository_has_what_crates_add_to_all() {
    let mut bench = Bench::new("rust-added-iterator-methods");
    bench.write("Cargo.toml", "[package]\nname = \"p\"\nversion = \"0.1.0\"\nedition = \"2021\"\n");
    bench.write(
        "src/rows.rs",
        "pub struct Leaf;\n\
         impl Leaf { pub fn show(&self) {} }\n\
         pub struct Twig;\n\
         impl Twig { pub fn show(&self) {} }\n\
         pub struct Rows;\n\
         impl Iterator for Rows { type Item = Leaf; fn next(&mut self) -> Option<Leaf> { None } }\n\
         pub trait Few { fn unique(&self) -> Twig { Twig } }\n\
         impl Few for Rows {}\n",
    );
    let calls = "fn calls(rows: Rows, all: impl Iterator<Item = Leaf>) {\n\
         \x20   for row in rows.sorted_by(|a, b| a.cmp(b)) { row.show(); }\n\
         \x20   let (one, _) = rows.collect_tuple().unwrap();\n\
         \x20   one.show();\n\
         \x20   let [_, two] = all.collect_array().unwrap();\n\
         \x20   two.show();\n\
         \x20   rows.unique().next().unwrap().show();\n\
         \x20   rows.unique().show();\n\
         }\n";
    let lib = bench.write("src/lib.rs", &format!("pub mod rows;\nuse rows::*;\n{calls}"));
    let mut index = bench.open();
    settle(&mut index);
    // (line of the call, line of the definition)
    let found = |index: &Index| -> Vec<(usize, usize)> {
        let mut found: Vec<_> = confirmed(index.db()).unwrap().into_iter().filter(|(_, _, name, ..)| name == "show").filter_map(|(_, line, .., at)| Some((line, at?.0))).collect();
        found.sort();
        found
    };
    // The trait of the repository is in scope and comes first.
    assert_eq!(found(&index), [(4, 2), (6, 2), (8, 2), (10, 4)]);
    fs::write(&lib, format!("pub mod rows;\nuse rows::{{Leaf, Rows}};\n{calls}")).unwrap();
    bench.check(&mut index, &[lib], "without the trait");
    assert_eq!(found(&index), [(4, 2), (6, 2), (8, 2), (9, 2)]);
}
