//! `docs/design.md` 5절의 시험: 수정을 반영한 그래프는 같은 상태에서 처음부터 다시 색인한 그래프와 같다.
//! 2절의 시험 가운데 서버를 띄우지 않고 볼 수 있는 둘도 여기 있다: 시점 확인 뒤에 끼어든 갱신, 시점 식별값과 그래프의 대응.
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
    query::{Pending, Request, confirmed, find, render},
};
use rusqlite::Connection;
use serde_json::json;

/// 시험마다 따로 쓰는 임시 폴더. `repo` 가 색인할 폴더이고 색인 파일은 그 밖에 둔다.
struct Bench {
    dir: PathBuf,
    repo: PathBuf,
    fresh: usize,
    /// 마지막 `check` 가 반영을 끝낸 때 아직 다시 가려야 하는 파일과, 그 파일을 거치는 파일까지 넓히는지.
    /// 본문만 고친 작은 파일은 반영 안에서 가리므로 여기 남지 않는다.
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
        both_ways(&index, "처음 색인");
        index
    }

    /// 지금 디스크를 처음부터 색인한 그래프.
    fn rebuilt(&mut self) -> Vec<String> {
        self.fresh += 1;
        rebuilt_at(&self.repo, &self.dir.join(format!("fresh-{}.sqlite", self.fresh)))
    }

    /// 알림이 온 경로만 반영한 그래프가 다시 색인한 그래프와 같은지 본다.
    fn check(&mut self, index: &mut Index, events: &[PathBuf], what: &str) -> galpi::index::Report {
        settle(index);
        let before = (fingerprint(index.db()).unwrap(), index.dump().unwrap());
        let report = index.sync(Scan::Paths(events)).unwrap();
        self.marked = marked(index);
        // 반영한 직후에는 다시 가릴 파일이 남아 있다. 그때의 답도 다 가려 둔 뒤의 답과 같아야 한다.
        let unsettled = answers(index);
        settle(index);
        assert_eq!(unsettled, both_ways(index, what), "{what}: 다시 가리기 전의 답이 가린 뒤의 답과 다름");
        let (got, want) = (index.dump().unwrap(), self.rebuilt());
        // 색인 상태의 지문이 같으면 그래프가 같고, 그래프가 달라졌으면 지문도 달라졌다.
        assert_eq!(before.0 != fingerprint(index.db()).unwrap(), before.1 != got, "{what}: 지문과 그래프가 따로 바뀜");
        if got != want {
            let only = |a: &[String], b: &[String]| a.iter().filter(|line| !b.contains(line)).cloned().collect::<Vec<_>>().join("\n  ");
            panic!("{what}: 그래프가 다름\n갱신한 쪽에만:\n  {}\n다시 색인한 쪽에만:\n  {}", only(&got, &want), only(&want, &got));
        }
        assert!(!got.iter().any(|line| line.contains("!끊김")), "{what}: 끊긴 연결");
        report
    }
}

fn write(repo: &Path, rel: &str, text: &str) -> PathBuf {
    let path = repo.join(rel);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, text).unwrap();
    path
}

/// `root` 를 처음부터 `path` 에 색인한 그래프. 색인 파일은 지운다.
fn rebuilt_at(root: &Path, path: &Path) -> Vec<String> {
    let mut index = Index::open(root, path).unwrap();
    index.sync(Scan::Everything).unwrap();
    settle(&mut index);
    let lines = index.dump().unwrap();
    drop(index);
    remove_index(path);
    lines
}

/// 아직 다시 가려야 하는 파일과, 그 파일을 거치는 파일까지 넓히는지.
fn marked(index: &Index) -> Vec<(String, bool)> {
    let mut read = index.db().prepare("SELECT f.path, s.seed FROM stale s JOIN file f ON f.id = s.file ORDER BY 1").unwrap();
    read.query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap()
}

/// 미뤄 둔 호출 가리기를 끝까지 한다.
fn settle(index: &mut Index) {
    // 한 번 걸러 한 번은 파일마다 다른 연결에서 나눠 가린다. 나누든 안 나누든 적어 두는 것은 같아야 한다.
    static TURN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let share = if TURN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) % 2 == 0 { galpi::index::SHARE } else { 1 };
    while !index.settle(galpi::index::SETTLE, share).unwrap() {}
}

/// 정의마다 물은 답 전부. 작은 한도로 끝까지 넘겨 가며 모은다.
fn answers(index: &Index) -> Vec<String> {
    let db = index.db();
    let definitions: Vec<(String, String)> = db
        .prepare("SELECT DISTINCT f.path, s.name FROM symbol s JOIN file f ON f.id = s.file ORDER BY 1, 2")
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    let mut pages = Vec::new();
    for (file, name) in definitions {
        let mut cursor = None;
        loop {
            let request = Request { name: Some(name.clone()), file: Some(file.clone()), limit: 3, cursor, source: true, snippets: true };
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

/// 색인할 때 가려 둔 것을 읽은 답이, 질의하며 그 자리에서 가린 답과 같은지 본다. 다 가려 둔 색인에서 부른다.
/// 다시 가릴 파일이 남아 있으면 질의는 가려 둔 것을 쓰지 않는다. 없는 파일 번호를 적어 그렇게 만든다.
fn both_ways(index: &Index, what: &str) -> Vec<String> {
    // 가릴 파일이 남아 있으면 가려 둔 것을 읽지 않고 그 자리에서 가린다. 그러면 아래 비교가 같은 것끼리의 비교가 된다.
    let left: i64 = index.db().query_row("SELECT COUNT(*) FROM stale", [], |row| row.get(0)).unwrap();
    assert_eq!(left, 0, "{what}: 다 가렸는데 가릴 파일이 남음");
    let kept = answers(index);
    index.db().execute("INSERT INTO stale (file, seed) VALUES (0, 0)", []).unwrap();
    let judged = answers(index);
    index.db().execute("DELETE FROM stale WHERE file = 0", []).unwrap();
    for (kept, judged) in kept.iter().zip(&judged) {
        assert_eq!(kept, judged, "{what}: 가려 둔 답(왼쪽)이 그 자리에서 가린 답과 다름");
    }
    assert_eq!(kept.len(), judged.len(), "{what}: 답의 쪽수가 다름");
    kept
}

impl Drop for Bench {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn 정해_둔_수정을_반영한_그래프는_다시_색인한_그래프와_같다() {
    let mut bench = Bench::new("scripted");
    bench.write("tsconfig.json", r#"{ "compilerOptions": { "paths": { "@lib/*": ["./lib/*"] } } }"#);
    bench.write("lib/util.ts", "export function work() { return 1; }\nexport function rest() { return 2; }\n");
    bench.write("lib/index.ts", "export * from './util';\nexport { work as job } from './util';\n");
    bench.write("app/main.ts", "import { work, job } from '../lib';\nimport { rest } from '@lib/util';\nexport function main() { work(); job(); rest(); }\n");
    bench.write("app/side.ts", "import data from './data.json';\nimport { gone } from './later';\nexport const side = () => gone(data);\n");
    let mut index = bench.open();
    assert_eq!(index.dump().unwrap(), bench.rebuilt());

    let util = bench.write("lib/util.ts", "export function work() { return 10; }\nexport function rest() { return 2; }\n");
    let report = bench.check(&mut index, &[util.clone()], "본문만 수정");
    assert_eq!((report.modified, report.relinked, report.structural), (1, 0, false));

    bench.write("lib/util.ts", "export function labor() { return 10; }\nexport function rest() { return 2; }\n");
    let report = bench.check(&mut index, &[util.clone()], "내보내는 이름 변경");
    assert!(report.relinked > 0 && !report.structural, "다시 내보내기를 거쳐 가져온 파일까지 다시 맞춘다: {report:?}");

    bench.write("lib/util.ts", "export function work() { return 10; }\nexport function rest() { return 2; }\n");
    bench.check(&mut index, &[util.clone()], "이름 되돌림");

    let later = bench.write("app/later.ts", "export function gone(x: unknown) { return x; }\n");
    let report = bench.check(&mut index, &[later.clone()], "파일 추가");
    assert_eq!((report.added, report.structural), (1, true));

    let data = bench.write("app/data.json", "{}");
    bench.check(&mut index, &[data.clone()], "색인하지 않는 파일 추가");
    bench.write("app/data.json", "{ \"a\": 1 }");
    let report = bench.check(&mut index, &[data.clone()], "색인하지 않는 파일 수정");
    assert!(!report.structural && !report.changed, "이미 반영한 파일의 수정은 그래프를 건드리지 않는다: {report:?}");
    fs::remove_file(&data).unwrap();
    bench.check(&mut index, &[data], "색인하지 않는 파일 삭제");

    fs::remove_file(&later).unwrap();
    let report = bench.check(&mut index, &[later], "파일 삭제");
    assert_eq!(report.removed, 1);

    let moved = bench.repo.join("lib/tool.ts");
    fs::rename(&util, &moved).unwrap();
    bench.check(&mut index, &[util.clone(), moved.clone()], "파일 이름 변경");
    fs::rename(&moved, &util).unwrap();
    bench.check(&mut index, &[util, moved], "파일 이름 되돌림");

    let config = bench.write("tsconfig.json", r#"{ "compilerOptions": { "paths": { "@lib/*": ["./other/*"] } } }"#);
    bench.check(&mut index, &[config.clone()], "설정 파일의 경로 별칭 변경");
    bench.write("other/util.ts", "export function rest() { return 3; }\n");
    bench.check(&mut index, &[bench.repo.join("other")], "폴더 추가");
    fs::rename(bench.repo.join("lib"), bench.repo.join("core")).unwrap();
    bench.check(&mut index, &[bench.repo.join("lib"), bench.repo.join("core")], "폴더 이름 변경");
    fs::remove_file(&config).unwrap();
    bench.check(&mut index, &[config], "설정 파일 삭제");

    // 새 파일이, 자기를 다시 내보내는 파일을 거쳐 자기 이름을 가져온다. 새 파일을 쓸 때 찾아 둔 정의가 낡은 것이면 틀린다.
    let hub = bench.write("app/hub.ts", "export { late } from './late';\n");
    bench.check(&mut index, &[hub], "아직 없는 파일을 다시 내보내는 파일");
    let late = bench.write("app/late.ts", "import { late as again } from './hub';\nexport function late() { again(); }\n");
    bench.check(&mut index, &[late], "다시 내보내기가 가리키던 파일 추가");

    // 폴더가 통째로 옮겨지면 그 안의 색인하지 않는 파일은 알림이 따로 오지 않는다.
    let data = bench.write("app/data.json", "{}");
    bench.check(&mut index, &[data.clone()], "색인하지 않는 파일 다시 추가");
    let (app, old) = (bench.repo.join("app"), bench.repo.join("old"));
    fs::rename(&app, &old).unwrap();
    bench.check(&mut index, &[app.clone(), old.clone()], "색인하지 않는 파일이 든 폴더를 옮김");
    fs::remove_file(old.join("data.json")).unwrap();
    bench.check(&mut index, &[old.join("data.json")], "옮긴 폴더에서 그 파일 삭제");
    fs::rename(&old, &app).unwrap();
    bench.check(&mut index, &[old, app], "폴더를 되돌림");
    bench.write("app/data.json", "{}");
    bench.check(&mut index, &[data], "되돌린 폴더에 그 파일 추가");

    let ignore = bench.write(".gitignore", "other/\n");
    let report = bench.check(&mut index, &[ignore], "무시 목록에 폴더 추가");
    assert_eq!(report.removed, 1);

    let broken = bench.write("app/main.ts", "export function main( {\n");
    bench.check(&mut index, &[broken.clone()], "문법 오류");
    fs::write(&broken, [0xff, 0xfe, 0x00]).unwrap();
    bench.check(&mut index, &[broken], "글자로 읽을 수 없는 파일");

    // 알림을 놓쳤어도 전체 점검이 맞춘다.
    bench.write("app/missed.ts", "import { side } from './side';\nside();\n");
    index.sync(Scan::Everything).unwrap();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), bench.rebuilt());
    // 달라진 것이 없으면 그래프 시점도 그대로다.
    assert!(!index.sync(Scan::Everything).unwrap().changed);
}

/// 호출을 가려 둔 줄은 그 파일만이 아니라 타입을 따라가며 읽은 다른 파일에도 달려 있다. 그 파일이 달라지면 고치지 않은 파일의 호출도 다시 가려야 한다.
#[test]
fn 다른_파일의_타입이_달라지면_그_타입을_거친_호출을_다시_가린다() {
    let mut bench = Bench::new("depends");
    let kind = bench.write("lib/kind.ts", "export class Kind {\n  run() {}\n}\n");
    bench.write("lib/other.ts", "export class Kind {\n  run() {}\n  stop() {}\n}\n");
    let barrel = bench.write("lib/index.ts", "export { Kind } from './kind';\n");
    let user = bench.write("app/use.ts", "import { Kind } from '../lib';\nexport function use(k: Kind) { k.run(); k.stop(); }\n");
    // 같은 줄, 같은 감싼 정의에서 한 번은 같은 파일의 멤버로, 한 번은 적힌 타입을 따라가 같은 정의로 이어진다. 한 곳으로 센다.
    bench.write("app/twice.ts", "export class Twice {\n  go() {}\n  both(t: Twice) { this.go(); t.go(); }\n}\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "run", "lib/kind.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "stop", "lib/other.ts"), ["app/use.ts:2 unconfirmed"]);
    assert_eq!(callers_of(&index, "go", "app/twice.ts"), ["app/twice.ts:3 confirmed"]);

    // 고친 것은 타입을 정의한 파일뿐이다. 그 타입을 적은 파일의 호출이 미확정에서 확정으로 바뀐다.
    fs::write(&kind, "export class Kind {\n  run() {}\n  stop() {}\n}\n").unwrap();
    bench.check(&mut index, &[kind.clone()], "타입에 멤버를 더함");
    assert_eq!(callers_of(&index, "stop", "lib/kind.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "stop", "lib/other.ts"), [] as [&str; 0]);

    // 다시 내보내는 파일이 다른 정의를 가리키게 한다. 호출한 파일은 그 파일을 거쳐 가져올 뿐이고, 가져온 이름이 정의된 곳만 달라진다.
    fs::write(&barrel, "export { Kind } from './other';\n").unwrap();
    bench.check(&mut index, &[barrel.clone()], "다시 내보내는 곳을 바꿈");
    assert_eq!(callers_of(&index, "run", "lib/other.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "run", "lib/kind.ts"), [] as [&str; 0]);

    // 타입을 정의한 파일이 없어진다. 그 타입을 거친 호출은 다시 미확정이다.
    fs::remove_file(bench.repo.join("lib/other.ts")).unwrap();
    bench.check(&mut index, &[bench.repo.join("lib/other.ts")], "타입을 정의한 파일을 지움");
    assert_eq!(callers_of(&index, "run", "lib/kind.ts"), ["app/use.ts:2 unconfirmed"]);

    // 호출한 파일이 없어지면 가려 둔 줄도 없어진다.
    fs::remove_file(&user).unwrap();
    bench.check(&mut index, &[user], "호출한 파일을 지움");
    assert_eq!(callers_of(&index, "run", "lib/kind.ts"), [] as [&str; 0]);
}

/// 본문만 고친 파일은 그 파일의 호출만 다시 가린다. 호출이 적으면 반영 안에서 가려, 반영이 끝난 때 다시 가릴 파일이 남지 않는다.
/// 다른 파일이 그 파일에서 읽는 줄이 달라졌을 때만 그 파일을 거치는 파일까지 넓힌다.
/// 넓히지 않아도 되는지는 그래프가 다시 색인한 그래프와 같은지로 본다(`check`). 넓히지 않았는지는 반영을 끝낸 때 남은 표시로 본다.
#[test]
fn 다른_파일이_읽는_줄이_그대로면_고친_파일만_다시_가린다() {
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

    // 줄을 밀고, 메서드의 본문을 고치고, 내보내지 않는 함수를 더한다. 다른 파일이 읽는 줄은 그대로다.
    let body = "export class Mid extends Base { own(): Mid { helper(); return this; } }\nexport function make(): Mid { return new Mid(); }\nfunction helper() { make().own(); }\n";
    fs::write(&mid, format!("// moved\nimport {{ Base }} from './pick';\n{body}")).unwrap();
    bench.check(&mut index, &[mid.clone()], "본문만 수정");
    assert_eq!(bench.marked, [], "본문만 고친 작은 파일은 반영 안에서 가린다");
    assert_eq!(callers_of(&index, "own", "lib/mid.ts"), ["app/use.ts:2 confirmed", "lib/mid.ts:5 confirmed"]);

    // 본문에서만 쓰는 이름을 새로 가져온다. 다른 파일의 걸음은 이 파일에 적힌 타입 이름만 이 파일의 import 로 푼다.
    fs::write(&mid, format!("import {{ Base }} from './pick';\nimport {{ Base as Other }} from './b';\n{body}function more() {{ new Other().stop(); }}\n")).unwrap();
    bench.check(&mut index, &[mid.clone()], "본문에서만 쓰는 이름을 가져옴");
    assert_eq!(bench.marked, []);
    assert_eq!(callers_of(&index, "stop", "lib/b.ts"), ["lib/mid.ts:6 confirmed", "app/use.ts:2 unconfirmed"]);

    // 본문만 고쳤어도, 같은 반영에서 그 파일에 적힌 타입 이름이 다른 정의로 이어지면 넓힌다.
    // 다시 내보내는 파일을 거쳐 가져온 조상이 다른 파일의 것이 된다. 호출한 파일은 고친 두 파일 어느 쪽에서도 그 조상을 직접 가져오지 않는다.
    fs::write(&pick, "export { Base } from './b';\n").unwrap();
    fs::write(&mid, format!("// moved\nimport {{ Base }} from './pick';\n{class}")).unwrap();
    bench.check(&mut index, &[pick.clone(), mid.clone()], "본문만 고친 파일의 조상이 같은 반영에서 달라짐");
    assert_eq!(bench.marked, [("lib/mid.ts".to_string(), true), ("lib/pick.ts".to_string(), true)]);
    assert_eq!(callers_of(&index, "stop", "lib/b.ts"), ["app/use.ts:2 confirmed"]);
    assert_eq!(callers_of(&index, "run", "lib/a.ts"), ["app/use.ts:2 unconfirmed"]);

    // 호출이 많은 파일은 본문만 고쳐도 반영 안에서 가리지 않는다. 반영의 시간을 가리기가 쓰지 않게 하려는 것이다. 그 파일만 표시해 두고 뒤에서 가린다.
    // 호출을 한 줄에 몰아 둔다. 답은 줄마다 한 곳으로 세므로 질의의 쪽수가 늘지 않는다.
    let many = |extra: &str| format!("import {{ Mid }} from './mid';\nexport function big(m: Mid) {{\n  {}\n{extra}}}\n", "m.own(); ".repeat(galpi::index::SETTLE + 1));
    let big = bench.write("lib/big.ts", &many(""));
    bench.check(&mut index, &[big.clone()], "호출이 많은 파일을 더함");
    fs::write(&big, many("  m.own().own();\n")).unwrap();
    bench.check(&mut index, &[big.clone()], "호출이 많은 파일의 본문만 수정");
    assert_eq!(bench.marked, [("lib/big.ts".to_string(), false)]);

    // 미뤄 둔 것이 남아 있는 동안에는 작은 파일의 본문만 고쳐도 반영 안에서 가리지 않는다. 남은 것까지 반영 안에서 가리게 되기 때문이다.
    fs::write(&big, many("")).unwrap();
    index.sync(Scan::Paths(&[big.clone()])).unwrap();
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{class}")).unwrap();
    index.sync(Scan::Paths(&[mid.clone()])).unwrap();
    assert_eq!(marked(&index), [("lib/big.ts".to_string(), false), ("lib/mid.ts".to_string(), false)]);
    bench.check(&mut index, &[], "미뤄 둔 것을 마저 가림");

    // 넓혀야 하는 수정을 아직 가리지 않았는데 같은 파일의 본문만 또 고치면 넓히는 표시가 남는다.
    let wider = class.replace("own()", "stop() {} own()");
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{wider}")).unwrap();
    index.sync(Scan::Paths(&[mid.clone()])).unwrap();
    fs::write(&mid, format!("// moved\nimport {{ Base }} from './pick';\n{wider}")).unwrap();
    index.sync(Scan::Paths(&[mid.clone()])).unwrap();
    assert_eq!(marked(&index), [("lib/mid.ts".to_string(), true)]);
    bench.check(&mut index, &[], "넓히는 표시가 남은 채 본문만 고침");
    assert_eq!(callers_of(&index, "stop", "lib/mid.ts"), ["app/use.ts:2 confirmed"]);

    // 부르던 이름을 본문에서 지우면 그 이름으로 적어 둔 미확정 줄도 없어진다.
    // 가려 둔 미확정 줄은 그 파일이 부르는 이름으로 찾으므로, 파일을 다시 쓸 때 호출을 지우기 전에 지워야 한다.
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{wider}function lost(x) {{ x.vanish(); }}\n")).unwrap();
    bench.check(&mut index, &[mid.clone()], "미확정 호출을 더함");
    assert!(index.dump().unwrap().iter().any(|line| line.starts_with("'loose'") && line.contains("vanish")), "미확정으로 적어 둔 줄이 없음");
    fs::write(&mid, format!("import {{ Base }} from './pick';\n{wider}function lost(x) {{}}\n")).unwrap();
    bench.check(&mut index, &[mid.clone()], "미확정 호출을 지움");
    assert_eq!(bench.marked, []);
}

/// 다른 파일이 읽는 줄을 하나씩만 바꿔 본다. 그 줄이 지문에서 빠져 있으면 본문만 고친 것으로 보고 넘어가, 고치지 않은 파일의 가려 둔 줄이 낡는다.
/// 경우마다 고치지 않은 파일(app/use.ts)의 가려 둔 줄이 실제로 달라지는지도 본다. 달라지지 않는 경우는 아무것도 시험하지 않는다.
#[test]
fn 다른_파일이_읽는_줄이_하나라도_달라지면_그_파일을_거치는_파일까지_다시_가린다() {
    let mut bench = Bench::new("widen");
    bench.write("lib/a.ts", "export class Base { run() {} }\n");
    bench.write("lib/b.ts", "export class Base { stop() {} }\n");
    let pick = bench.write("lib/pick.ts", "export { Base } from './a';\n");
    // 줄마다 걸음 하나: 멤버의 반환 타입, 내보낸 함수의 반환 타입, static 멤버, 적힌 속성, 조상, 첫 인자를 돌려주는 함수, 가져온 변수, 멤버가 있는지, 다른 이름으로 내보낸 타입.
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
    // 타입 이름 Base 는 적힌 타입(조상, 변수)에만 나온다.
    const WHOLE: &str = "import { Base } from './pick';\n\
        export class Mid extends Base { p: Mid; only() {} own(): Mid { return this; } static of(): Mid { return new Mid(); } }\n\
        export function make(): Mid { return new Mid(); }\nexport function same<T>(o: T): T { return o; }\nexport const k: Base = new Base();\n\
        interface Ia { run(): void }\ninterface Ib { stop(): void }\nexport { Ia as I };\n";
    // 타입 이름 Base 가 반환 타입에만 나오는 파일.
    const RETURNS: &str = "import { Base } from './pick';\nexport class Mid { only() {} }\nexport function make(): Base { return null!; }\n\
        export function same<T>(o: T): T { return o; }\nexport const k = 1;\nexport interface I { run(): void }\n";
    let mid = bench.write("lib/mid.ts", WHOLE);
    let mut index = bench.open();
    // app/use.ts 의 호출을 가려 둔 줄.
    let leaning = |index: &Index| -> Vec<String> { index.dump().unwrap().into_iter().filter(|line| (line.starts_with("'tied'") || line.starts_with("'loose'")) && line.contains("'app/use.ts'")).collect() };

    // (무엇을 바꾸나, 고치기 전의 내용, 바꿀 글자, 바꾼 글자). 한 군데만 바꾼다.
    let one_line = [
        ("멤버의 반환 타입", "own(): Mid", "own(): Base"),
        ("내보낸 함수의 반환 타입", "make(): Mid", "make(): Base"),
        ("static 멤버의 반환 타입", "static of(): Mid", "static of(): Base"),
        ("static 멤버가 있는지", " static of(): Mid { return new Mid(); }", ""),
        ("속성에 적힌 타입", "p: Mid", "p: Base"),
        ("조상", " extends Base", ""),
        ("멤버가 있는지", "only() {}", "only() {} stop() {}"),
        ("첫 인자의 타입을 돌려주는지", "same<T>(o: T): T", "same<T>(n: number, o: T): T"),
        ("맨 바깥 변수에 적힌 타입", "k: Base = new Base()", "k: Mid = new Mid()"),
        ("내보낸 이름이 가리키는 이 파일 안의 이름", "export { Ia as I }", "export { Ib as I }"),
    ];
    for (what, from, to) in one_line {
        assert_eq!(WHOLE.matches(from).count(), 1, "{what}");
        fs::write(&mid, WHOLE).unwrap();
        bench.check(&mut index, &[mid.clone()], &format!("{what}: 고치기 전"));
        let before = leaning(&index);
        fs::write(&mid, WHOLE.replace(from, to)).unwrap();
        bench.check(&mut index, &[mid.clone()], what);
        assert_eq!(bench.marked, [("lib/mid.ts".to_string(), true)], "{what}");
        assert_ne!(leaning(&index), before, "{what}: 고치지 않은 파일의 가려 둔 줄이 그대로임");
    }

    // 본문만 고쳤는데, 같은 반영에서 그 파일에 적힌 타입 이름이 다른 정의로 이어지는 경우. 이름이 적힌 타입과 반환 타입 가운데 한 곳에만 나온다.
    for (what, text) in [("적힌 타입의 이름", WHOLE), ("반환 타입의 이름", RETURNS)] {
        fs::write(&pick, "export { Base } from './a';\n").unwrap();
        fs::write(&mid, text).unwrap();
        bench.check(&mut index, &[pick.clone(), mid.clone()], &format!("{what}: 고치기 전"));
        let before = leaning(&index);
        fs::write(&pick, "export { Base } from './b';\n").unwrap();
        fs::write(&mid, format!("{text}function extra() {{}}\n")).unwrap();
        bench.check(&mut index, &[pick.clone(), mid.clone()], what);
        assert_eq!(bench.marked, [("lib/mid.ts".to_string(), true), ("lib/pick.ts".to_string(), true)], "{what}");
        assert_ne!(leaning(&index), before, "{what}: 고치지 않은 파일의 가려 둔 줄이 그대로임");
        // 같은 내용에서 본문만 고치면 그 파일만 다시 가린다.
        fs::write(&mid, format!("// moved\n{text}function extra() {{ make(); }}\n")).unwrap();
        bench.check(&mut index, &[mid.clone()], &format!("{what}: 본문만"));
        assert_eq!(bench.marked, [], "{what}: 본문만");
    }
}

#[test]
fn 파이썬에서도_다른_파일이_읽는_줄이_달라지면_그_파일을_거치는_파일까지_다시_가린다() {
    let mut bench = Bench::new("widen-py");
    bench.write("lib/__init__.py", "");
    bench.write("lib/a.py", "class A:\n    def run(self): ...\n    def both(self): ...\n");
    bench.write("lib/b.py", "class B:\n    def both(self): ...\n");
    // 줄마다 걸음 하나: 부모가 여럿일 때 멤버를 고르는 차례, 조상의 멤버, with 로 받은 값, 클래스를 담은 속성을 부른 값.
    bench.write("app/use.py", "from lib.mid import Mid\ndef use(m: Mid):\n    m.both()\n    m.run()\n    with m as held:\n        held.run()\n    m.made().run()\n");
    const WHOLE: &str = "from .a import A\nfrom .b import B\nclass Mid(A, B):\n    made = A\n    def __enter__(self): return self\ndef helper():\n    class Other: ...\n";
    let mid = bench.write("lib/mid.py", WHOLE);
    let mut index = bench.open();
    let leaning = |index: &Index| -> Vec<String> { index.dump().unwrap().into_iter().filter(|line| (line.starts_with("'tied'") || line.starts_with("'loose'")) && line.contains("'app/use.py'")).collect() };
    assert_eq!(leaning(&index).iter().filter(|line| line.starts_with("'tied'")).count(), 4, "{:?}", leaning(&index));
    let one_line = [
        ("부모를 적은 차례", "class Mid(A, B)", "class Mid(B, A)"),
        ("with 로 받는 값의 타입", "    def __enter__(self): return self\n", ""),
        ("클래스를 담은 속성", "made = A", "made = B"),
        // 멤버가 없는 클래스다. 멤버나 적힌 타입의 줄은 그대로이고 이름이 겹치는지만 달라진다.
        ("이름이 같은 클래스가 함수 안에 또 있는지", "class Other:", "class Mid:"),
    ];
    for (what, from, to) in one_line {
        assert_eq!(WHOLE.matches(from).count(), 1, "{what}");
        fs::write(&mid, WHOLE).unwrap();
        bench.check(&mut index, &[mid.clone()], &format!("{what}: 고치기 전"));
        let before = leaning(&index);
        fs::write(&mid, WHOLE.replace(from, to)).unwrap();
        bench.check(&mut index, &[mid.clone()], what);
        assert_eq!(bench.marked, [("lib/mid.py".to_string(), true)], "{what}");
        assert_ne!(leaning(&index), before, "{what}: 고치지 않은 파일의 가려 둔 줄이 그대로임");
    }
    // 본문만 고치면 그 파일만 다시 가린다.
    fs::write(&mid, WHOLE).unwrap();
    bench.check(&mut index, &[mid.clone()], "본문만: 고치기 전");
    fs::write(&mid, format!("# moved\n{WHOLE}    helper()\n")).unwrap();
    bench.check(&mut index, &[mid.clone()], "본문만");
    assert_eq!(bench.marked, [], "본문만");
}

#[test]
fn 같은_이름을_두_곳에서_다시_내보내면_경로가_앞서는_쪽을_따른다() {
    // 파일 번호는 색인에 들어온 순서로 붙는다. 번호가 작은 쪽을 고르면 나중에 더한 파일이 낀 그래프가 다시 색인한 그래프와 달라진다.
    let mut bench = Bench::new("twice");
    bench.write("z/first.ts", "export function both() {}\n");
    bench.write("lib/named.ts", "export { missing as pick } from '../z/first';\nexport { real as pick } from '../a/second';\n");
    bench.write("lib/stars.ts", "export * from '../z/first';\nexport * from '../a/second';\n");
    bench.write("app/main.ts", "import { pick } from '../lib/named';\nimport { both } from '../lib/stars';\nexport function main() { pick(); both(); }\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "both", "z/first.ts"), ["app/main.ts:3 confirmed"]);

    let second = bench.write("a/second.ts", "export function real() {}\nexport function both() {}\n");
    bench.check(&mut index, &[second], "경로가 앞서는 파일을 나중에 더함");
    assert_eq!(callers_of(&index, "both", "a/second.ts"), ["app/main.ts:3 confirmed"]);
    assert_eq!(callers_of(&index, "both", "z/first.ts"), [] as [&str; 0]);
    assert_eq!(callers_of(&index, "real", "a/second.ts"), ["app/main.ts:3 confirmed"]);
}

#[test]
fn 다시_내보내던_파일을_지우면서_그것을_거쳐_가져오는_파일을_고쳐도_반영한다() {
    // 지운 파일을 가리키는 다시 내보내기는 연결을 다시 맞출 때까지 남는다. 같은 반영에서 고친 파일의 import 가 그 줄을 따라간다.
    let mut bench = Bench::new("gone");
    let real = bench.write("lib/real.ts", "export function work() {}\n");
    bench.write("lib/index.ts", "export { work } from './real';\n");
    bench.write("app/main.ts", "import { work } from '../lib';\nexport function main() { work(); }\n");
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "work", "lib/real.ts"), ["app/main.ts:2 confirmed"]);

    fs::remove_file(&real).unwrap();
    let main = bench.write("app/main.ts", "import { work } from '../lib';\nexport function main() { work(); work(); }\n");
    let report = bench.check(&mut index, &[real, main], "다시 내보내던 파일 삭제와 가져오는 파일 수정");
    assert_eq!((report.removed, report.modified), (1, 1));
}

#[test]
fn 다른_프로젝트_둘에_있어_잇지_못한_파이썬_모듈은_색인하지_않는_쪽이_없어지면_남은_쪽으로_잇는다() {
    // 같은 이름의 모듈이 다른 프로젝트 둘에 있으면 import 를 잇지 않는다. 색인하지 않는 쪽은 어느 import 도 가리키지 않지만, 없어지면 그 import 가 남은 쪽으로 이어진다.
    for (what, rival, ignored) in [("스텁 삭제", "b/m.pyi", ""), ("무시 목록에 든 모듈 삭제", "b/m.py", "b/m.py\n")] {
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

/// 폴더나 링크가 없어지면 알림은 그 경로 하나에만 온다. 그 아래에 색인한 파일이 없어도 그 아래를 보던 import 는 다시 푼다.
#[cfg(unix)]
#[test]
fn 색인한_파일이_없는_폴더나_링크가_없어져도_그_아래를_보던_import_를_다시_푼다() {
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
    bench.check(&mut index, &[folder], "스텁만 든 프로젝트 폴더를 저장소 밖으로 옮김");
    assert_eq!(callers_of(&index, "f", "c/m.py"), ["a/use.py:2 confirmed"]);

    let mut bench = Bench::new("link-gone");
    bench.write("real/x.ts", "export function f() {}\n");
    bench.write("app/main.ts", "import { f } from '../lib/x';\nf();\n");
    let link = bench.repo.join("lib");
    std::os::unix::fs::symlink("real", &link).unwrap();
    let mut index = bench.open();
    assert_eq!(callers_of(&index, "f", "real/x.ts"), ["app/main.ts:2 confirmed"]);
    fs::remove_file(&link).unwrap();
    bench.check(&mut index, &[link], "import 가 거치던 폴더 링크를 지움");
    assert_eq!(callers_of(&index, "f", "real/x.ts"), [] as [&str; 0]);
}

#[test]
fn go_의_모듈_파일을_고치면_import_가_가리키는_폴더를_다시_푼다() {
    let mut bench = Bench::new("go-modules");
    bench.write("main.go", "package main\n\nimport (\n\t\"example.com/x/a\"\n\t\"example.com/y\"\n\t\"fmt\"\n)\n");
    bench.write("a/a.go", "package a\n\nimport \"example.com/x\"\n");
    let only = bench.write("b/b.go", "package b\n");
    let mut index = bench.open();
    // 폴더로 풀린 import. "파일 경로>폴더" 이고 저장소 폴더는 빈 글자다.
    let pointed = |index: &Index| -> Vec<String> {
        let mut read = index.db().prepare("SELECT f.path || ' ' || i.spec || '>' || i.other FROM import i JOIN file f ON f.id = i.file WHERE i.other IS NOT NULL ORDER BY 1").unwrap();
        read.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    assert_eq!(pointed(&index), [] as [&str; 0], "모듈 파일이 없으면 풀지 않는다");

    let module = bench.write("go.mod", "module example.com/x\n");
    let report = bench.check(&mut index, &[module.clone()], "저장소 폴더에 모듈 파일을 둠");
    assert!(report.structural && report.relinked > 0, "{report:?}");
    assert_eq!(pointed(&index), ["a/a.go example.com/x>", "main.go example.com/x/a>a"]);

    let inner = bench.write("a/go.mod", "module example.com/x/a\n");
    bench.check(&mut index, &[inner], "폴더가 안쪽 모듈이 됨");
    assert_eq!(pointed(&index), [] as [&str; 0], "안쪽 모듈의 폴더는 바깥 모듈에서, 바깥 모듈의 폴더는 안쪽 모듈에서 풀리지 않는다");

    let workspace = bench.write("go.work", "use (\n\t.\n\t./a\n)\n");
    bench.check(&mut index, &[workspace.clone()], "두 모듈을 워크스페이스로 묶음");
    assert_eq!(pointed(&index), ["a/a.go example.com/x>", "main.go example.com/x/a>a"]);

    fs::remove_file(&workspace).unwrap();
    fs::write(&module, "module example.com/x\n\nreplace example.com/y => ./b\n").unwrap();
    let swapped = bench.write("b/go.mod", "module example.com/y\n");
    bench.check(&mut index, &[workspace, module, swapped], "워크스페이스를 지우고 다른 모듈을 상대 경로로 바꿔 끼움");
    assert_eq!(pointed(&index), ["main.go example.com/y>b"]);

    fs::remove_file(&only).unwrap();
    bench.check(&mut index, &[only], "가리키던 폴더의 마지막 Go 파일을 지움");
    assert_eq!(pointed(&index), [] as [&str; 0]);
}

/// Java 의 import 는 다른 파일이 적은 package 문과 맨 바깥 타입으로 풀린다. 그 파일을 더하고, 옮기고, 고치고, 지울 때마다 다시 푼다.
/// 고친 것이 package 문이나 맨 바깥 타입뿐이면 파일 구성은 그대로다. 그때도 고치지 않은 파일의 import 를 다시 풀어야 한다.
#[test]
fn java_의_import_는_타입을_적은_파일을_더하고_옮기고_고치고_지우면_다시_푼다() {
    let mut bench = Bench::new("java-imports");
    bench.write("app/src/x/Main.java", "package x;\n\nimport p.C;\nimport p.C.Inner;\nimport static p.C.m;\nimport p.*;\nimport java.util.List;\n\nclass Main {}\n");
    bench.write("app/src/x/Other.java", "package x;\n\nclass Other {}\n");
    let mut index = bench.open();
    // "spec>가리킨 곳". 타입은 파일 경로, 패키지는 패키지 이름이다.
    let pointed = |index: &Index| -> Vec<String> {
        let mut read = index
            .db()
            .prepare("SELECT i.spec || '>' || COALESCE(t.path, i.other, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target WHERE f.path = 'app/src/x/Main.java' ORDER BY 1")
            .unwrap();
        read.query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let unresolved = ["java.util.List>", "p.*>", "p.C.Inner>", "p.C>", "static p.C.m>"];
    assert_eq!(pointed(&index), unresolved, "타입을 적은 파일이 없다");

    let lib = bench.write("lib/src/p/C.java", "package p;\n\npublic class C { public static void m() {} public static class Inner {} }\n");
    bench.check(&mut index, &[lib.clone()], "가져온 타입을 적은 파일을 더함");
    let found = ["java.util.List>", "p.*>p", "p.C.Inner>lib/src/p/C.java", "p.C>lib/src/p/C.java", "static p.C.m>lib/src/p/C.java"];
    assert_eq!(pointed(&index), found);

    fs::write(&lib, "package p;\n\npublic class D { public static void m() {} public static class Inner {} }\n").unwrap();
    let report = bench.check(&mut index, &[lib.clone()], "그 파일의 맨 바깥 타입 이름을 바꿈");
    assert!(!report.structural && report.relinked > 0, "파일 구성은 그대로인데 import 를 다시 풀었다: {report:?}");
    assert_eq!(pointed(&index), ["java.util.List>", "p.*>p", "p.C.Inner>", "p.C>", "static p.C.m>"]);

    fs::write(&lib, "package p;\n\npublic class C { public static void m() {} public static class Inner {} }\n").unwrap();
    bench.check(&mut index, &[lib.clone()], "맨 바깥 타입 이름을 되돌림");
    assert_eq!(pointed(&index), found);

    fs::write(&lib, "package q;\n\npublic class C { public static void m() {} public static class Inner {} }\n").unwrap();
    bench.check(&mut index, &[lib.clone()], "제자리에서 package 문만 바꿔 폴더와 맞지 않게 됨");
    assert_eq!(pointed(&index), unresolved, "폴더가 package 문과 맞지 않는 파일은 찾지 않는다");

    fs::remove_file(&lib).unwrap();
    let moved = bench.write("lib/src/q/C.java", "package q;\n\npublic class C { public static void m() {} public static class Inner {} }\n");
    bench.check(&mut index, &[lib.clone(), moved.clone()], "다른 패키지로 옮김");
    assert_eq!(pointed(&index), unresolved);

    fs::remove_file(&moved).unwrap();
    bench.write("lib/src/p/C.java", "package p;\n\npublic class C {}\n");
    let twin = bench.write("test/src/p/C.java", "package p;\n\npublic class C {}\n");
    bench.check(&mut index, &[moved, lib.clone(), twin.clone()], "되돌려 옮기고 다른 소스 뿌리에 같은 타입을 하나 더 둠");
    assert_eq!(pointed(&index), ["java.util.List>", "p.*>p", "p.C.Inner>", "p.C>", "static p.C.m>"], "다른 뿌리 둘이 적은 타입은 고르지 않는다");

    let own = bench.write("app/src/p/C.java", "package p;\n\npublic class C {}\n");
    bench.check(&mut index, &[own.clone()], "가져온 파일과 같은 뿌리에 그 타입을 둠");
    assert_eq!(pointed(&index), ["java.util.List>", "p.*>p", "p.C.Inner>app/src/p/C.java", "p.C>app/src/p/C.java", "static p.C.m>app/src/p/C.java"], "같은 뿌리의 것을 고른다");

    for gone in [own, twin, lib] {
        fs::remove_file(&gone).unwrap();
        bench.check(&mut index, &[gone], "타입을 적은 파일을 지움");
    }
    assert_eq!(pointed(&index), unresolved);
}

/// A Java method call links to the one method in its enclosing types that fits the argument count. Changing a parameter count in the declaring file re-picks that file's calls.
/// A method of the same name in another file of the package is never picked.
#[test]
fn java_의_메서드의_매개변수_수를_바꾸면_그_파일의_호출을_다시_고른다() {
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
    bench.check(&mut index, &[a.clone()], "매개변수 하나인 메서드의 매개변수를 지움");
    assert_eq!(linked(&index), ["src/p/A.java:6 f>5", "src/p/B.java:4 f>5"], "인자 하나를 받는 메서드가 없어 f(1) 은 끊긴다");

    fs::write(&a, "package p;\n\nclass A {\n    void f(int... xs) {}\n    void f(int x, int y) {}\n    void g() { f(1); this.f(1, 2); }\n}\n").unwrap();
    bench.check(&mut index, &[a.clone()], "그 메서드를 가변 매개변수로 바꿈");
    assert_eq!(linked(&index), ["src/p/A.java:6 f>4", "src/p/B.java:4 f>5"], "인자 둘은 두 메서드가 다 받아 고르지 않는다");
}

/// The overload gate across files: a call in another file links to the one same-named method that fits its argument count, through a type name (A.f(1)),
/// an ancestor (f(1, 2), g(1, 2) in a subclass), a declared type (a.g(1)) and a static import (f(1) in C). Editing only a parameter count in the declaring file
/// (A.java) re-picks those calls; the shape of a file includes each method's parameter count (`shape` in index.rs).
#[test]
fn java_의_메서드의_매개변수_수를_바꾸면_다른_파일의_호출을_다시_고른다() {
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
/// The callers (Child.java, Use.java) stay as they are. A same-named overload in an ancestor, a superclass extending a class outside the repository, or a vanished ancestor means no link.
/// Use.java looks a member up in a type from another file (Child), the same path a call through a declared type (x.f()) takes.
#[test]
fn java_의_물려받은_메서드를_부른_호출은_조상을_적은_파일을_고치면_다시_가린다() {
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
    // go(int) does not fit go(), so the calls still link. Varargs go(int...) fits too, and then the argument types choose (`overload.rs`): go() applies without varargs, so it is the one.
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

    // The superclass extends a class outside the repository. Whether that class has a same-named overload is unknown, so nothing links,
    // except super.go(): its receiver's type is Base itself, which declares exactly one go (the user's "only one" rule).
    fs::write(&base, BASE.replace("implements Api", "extends java.util.ArrayList<String> implements Api")).unwrap();
    bench.check(&mut index, &[base.clone()], "superclass extends a class outside the repository");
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
fn java_의_타입을_적은_파일을_고치면_그_타입을_거친_호출을_다시_잇는다() {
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
fn java_의_대상에_적힌_타입을_거친_호출은_그_타입을_적은_파일을_고치면_다시_가린다() {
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

/// A Java call on a returned value (`b.one().go()`, `var r = b.one(); r.go()`, `new B().one().go()`) links to a member of the type the method Java chooses returns.
/// Editing only the file declaring that method (B.java) relinks the untouched caller: another return type moves the links, an overload of another count returning another type
/// leaves them (the count picks one()), a type parameter as return type drops them.
/// When the method the walk finds first (B.one(int)) is not the one Java chooses (the inherited A.one()), nothing links; neither does a value from a static method that does not fit (B.make(1)).
/// A value from a statically imported method (`made().go()`) follows that method's return type, and moves when only its file (H.java) changes.
#[test]
fn java_의_반환된_값을_거친_호출은_그_메서드를_적은_파일을_고치면_다시_가린다() {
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
fn java_의_super_호출은_파일마다_여러_조상의_생성자에_잇는다() {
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

/// A Java class whose superclass the repository does not have (`extends Exception`) links a bare call to its own method when it declares exactly one method of that name
/// and the argument count fits (the user's "only one" rule). A second method of that name in the class drops the link; removing it brings the link back.
#[test]
fn java_의_읽지_못한_조상이_있어도_감싼_클래스에_하나뿐인_메서드면_이름만으로_부른_호출을_잇는다() {
    const OWN: &str = "package p;\n\nclass Failure extends Exception {\n    private static String format(String fmt) { return fmt; }\n    static String make(String fmt) {\n        return format(fmt);\n    }\n}\n";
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

/// The "only one" rule holds for a call through a receiver too: `f.format(..)` on a parameter typed `Failure` (whose superclass `Exception` is unread) links to Failure's only format.
/// A receiver typed `Sub extends Failure` does not: Sub declares no format, and the rule covers only the class the receiver's type names.
/// A second format in Failure.java drops the link from the untouched Use.java; removing it brings the link back.
#[test]
fn java_의_읽지_못한_조상이_있어도_대상의_타입에_하나뿐인_메서드면_대상을_거친_호출을_잇는다() {
    const OWN: &str = "package p;\n\npublic class Failure extends Exception {\n    public String format(String fmt) { return fmt; }\n}\n";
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
/// A class whose superclass is unread (`extends RuntimeException`) may inherit one, so its call is not linked.
/// An overload added to the holder (Help.java) drops the link, and so does a method of that name, of any argument count, added to the superclass (Base.java).
#[test]
fn java_의_조상을_적은_클래스도_조상에_그_이름이_없으면_static_import_한_메서드에_잇는다() {
    const HELP: &str = "package p;\n\npublic class Help {\n    public static void check(String s) {}\n}\n";
    const BASE: &str = "package p;\n\npublic class Base {\n}\n";
    let mut bench = Bench::new("java-static-past-ancestors");
    let help = bench.write("lib/src/p/Help.java", HELP);
    let base = bench.write("lib/src/p/Base.java", BASE);
    bench.write("app/src/x/Use.java", "package x;\n\nimport static p.Help.check;\n\nimport p.Base;\n\nclass Use extends Base {\n    class In {\n        void go() {\n            check(\"a\");\n        }\n    }\n}\n");
    bench.write("app/src/x/Other.java", "package x;\n\nimport static p.Help.check;\n\nclass Other extends RuntimeException {\n    void go() {\n        check(\"b\");\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/x/Use.java", 10, "lib/src/p/Help.java", "check")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&help, HELP.replace("    public static void check(String s) {}", "    public static void check(String s) {}\n    public static void check(Object o) {}")).unwrap();
    bench.check(&mut index, &[help.clone()], "add an overload to the holder");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&help, HELP).unwrap();
    bench.check(&mut index, &[help], "remove it");
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&base, BASE.replace("{\n}", "{\n    void check(int a, int b) {}\n}")).unwrap();
    bench.check(&mut index, &[base.clone()], "add a method of that name to the superclass");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&base, BASE).unwrap();
    bench.check(&mut index, &[base], "remove that one");
    assert_eq!(confirmed_edges(&index), linked);
}

/// A statically imported method whose holder has a superclass links when that superclass is one class in the repository with no superclass of its own and no method of that name fitting the count.
/// A holder two classes below Object (Deep extends Mid extends Top) is not climbed, so its call is not linked.
/// A fitting method of that name added to the superclass (Parent.java) drops the link from the untouched Use.java; removing it brings the link back.
#[test]
fn java_의_static_import_한_메서드의_주인이_조상을_적었으면_그_조상까지_보고_잇는다() {
    const PARENT: &str = "package p;\n\npublic class Parent {\n}\n";
    let mut bench = Bench::new("java-static-holder-parent");
    let parent = bench.write("lib/src/p/Parent.java", PARENT);
    bench.write("lib/src/p/Holder.java", "package p;\n\npublic class Holder extends Parent {\n    public static Holder make(String s) { return null; }\n}\n");
    bench.write("lib/src/p/Top.java", "package p;\n\npublic class Top {\n}\n");
    bench.write("lib/src/p/Mid.java", "package p;\n\npublic class Mid extends Top {\n}\n");
    bench.write("lib/src/p/Deep.java", "package p;\n\npublic class Deep extends Mid {\n    public static Deep deep(String s) { return null; }\n}\n");
    bench.write("app/src/x/Use.java", "package x;\n\nimport static p.Deep.deep;\nimport static p.Holder.make;\n\nclass Use {\n    void go() {\n        make(\"a\");\n        deep(\"b\");\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/x/Use.java", 8, "lib/src/p/Holder.java", "make")];
    assert_eq!(confirmed_edges(&index), linked);
    fs::write(&parent, PARENT.replace("{\n}", "{\n    public static Parent make(Object o) { return null; }\n}")).unwrap();
    bench.check(&mut index, &[parent.clone()], "add a fitting make to the superclass");
    assert_eq!(confirmed_edges(&index), Vec::<Edge>::new());
    fs::write(&parent, PARENT).unwrap();
    bench.check(&mut index, &[parent], "remove it");
    assert_eq!(confirmed_edges(&index), linked);
}

/// A Java call through a static field written after a type name (`Codec.STRICT.encode()`) links to a member of that field's written type.
/// Editing only the file declaring the type and its field (Codec.java) relinks the untouched Use.java: a new field type moves the link, and renaming the method drops it.
#[test]
fn java_의_타입_이름_뒤_static_필드를_거친_호출은_그_필드를_적은_파일을_고치면_다시_가린다() {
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
fn java_의_한계를_하나_적은_타입_매개변수로_적은_매개변수의_호출은_그_한계의_멤버에_잇는다() {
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
/// A subclass (Sub extends Box<Api>) reads the field through its own type argument, so its call is not linked.
/// Editing only Api.java relinks the untouched Box.java: renaming run drops the link, restoring it brings the link back.
#[test]
fn java_의_한계를_하나_적은_타입_매개변수로_적은_필드의_호출은_그_클래스_안에서만_한계의_멤버에_잇는다() {
    const API: &str = "package p;\n\npublic interface Api {\n    void run();\n}\n";
    let mut bench = Bench::new("java-bound-field");
    let api = bench.write("lib/src/p/Api.java", API);
    bench.write("app/src/x/Box.java", "package x;\n\nimport p.Api;\n\nclass Box<T extends Api> {\n    T held;\n    void go() {\n        held.run();\n        this.held.run();\n    }\n}\n");
    bench.write("app/src/x/Sub.java", "package x;\n\nimport p.Api;\n\nclass Sub extends Box<Api> {\n    void s() {\n        held.run();\n    }\n}\n");
    let mut index = bench.open();
    let linked = vec![edge("app/src/x/Box.java", 8, "lib/src/p/Api.java", "run"), edge("app/src/x/Box.java", 9, "lib/src/p/Api.java", "run")];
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
fn java_의_안쪽_클래스에서_이름만으로_부른_호출은_조상에_없으면_바깥_클래스의_메서드에_잇는다() {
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
/// With T unread (Runnable), the user's "only one" exception applies: that call links only while the class around declares one method of that name,
/// while the calls under the read I keep choosing by argument count.
#[test]
fn java_의_익명_클래스에서_이름만으로_부른_호출은_t_에_없으면_감싼_클래스의_메서드에_잇는다() {
    const FACE: &str = "package p;\n\npublic interface I {\n    void run();\n}\n";
    const USE: &str = "package p;\n\nclass B {\n    void helper() {}\n    void go() {\n        new I() {\n            public void run() {\n                helper();\n                new I() {\n                    public void run() {\n                        helper();\n                    }\n                };\n            }\n        };\n        new Runnable() {\n            public void run() {\n                helper();\n            }\n        };\n    }\n}\n";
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
fn java_의_바깥_클래스가_물려받은_안쪽_타입을_조상으로_적은_클래스의_호출은_그_타입을_적은_파일을_고치면_다시_가린다() {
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

/// A Java class may name its superclass package-qualified (`extends p.A`) with no import row, so widening from A.java never reaches B.java.
/// The walk reaches I.m through the import of I; `inherited` reads A too. A method m added to A.java, which changes no type name, takes the call from I.m
/// (`outward` links what `inherited` picks when the walk cannot climb to it), and removing it gives the call back to I.m.
#[test]
fn java_의_패키지까지_적은_조상에_메서드를_더하면_물려받은_호출을_다시_가린다() {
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
fn java_의_안쪽_타입을_가져와_거친_호출은_그_타입을_적은_파일을_고치면_다시_가린다() {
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
/// from import rows, definitions and typed rows. No link when several static imports can supply the name, one resolves outside the repository,
/// the name has two methods, the holder has a superclass, or an enclosing type has the name.
#[test]
fn java_의_static_import_로_가져온_메서드를_적은_파일을_고치면_그_호출을_다시_잇는다() {
    let mut bench = Bench::new("java-static");
    let c = bench.write("lib/src/p/C.java", "package p;\n\npublic class C {\n    public static void m() {}\n}\n");
    bench.write("lib/src/p/D.java", "package p;\n\npublic class D {\n    public static void m() {}\n    public static void n() {}\n}\n");
    bench.write("app/src/x/One.java", "package x;\n\nimport static p.C.m;\n\nclass One {\n    void a() { m(); }\n}\n");
    bench.write("app/src/x/Star.java", "package x;\n\nimport static p.C.*;\nimport static p.D.n;\n\nclass Star {\n    void a() { m(); n(); }\n}\n");
    bench.write("app/src/x/Two.java", "package x;\n\nimport static p.C.m;\nimport static p.D.*;\n\nclass Two {\n    void a() { m(); }\n}\n");
    bench.write("app/src/x/Out.java", "package x;\n\nimport static p.C.*;\nimport static org.junit.Assert.*;\n\nclass Out {\n    void a() { m(); }\n}\n");
    bench.write("app/src/x/Own.java", "package x;\n\nimport static p.C.m;\n\nclass Own {\n    void m(int x) {}\n    class In { void a() { m(); } }\n}\n");
    let mut index = bench.open();
    // "caller file:line name>definition file:line"
    let linked = |index: &Index| -> Vec<String> {
        let mut found: Vec<String> = confirmed(index.db()).unwrap().into_iter().map(|(from, line, name, _, to, _, lines)| format!("{from}:{line} {name}>{to}:{}", lines.unwrap().0)).collect();
        found.sort();
        found
    };
    let both = ["app/src/x/One.java:6 m>lib/src/p/C.java:4", "app/src/x/Star.java:7 m>lib/src/p/C.java:4", "app/src/x/Star.java:7 n>lib/src/p/D.java:5"];
    let d_only = ["app/src/x/Star.java:7 n>lib/src/p/D.java:5"];
    assert_eq!(linked(&index), both, "no link for Two (D.* also supplies m), Out (a * outside the repository) or Own (an enclosing type has m)");

    for (text, what, want) in [
        // Overloads are told apart by argument count: m(int) does not fit m(), but varargs m(int...) does.
        ("public class C {\n    public static void m() {}\n    public static void m(int x) {}\n}", "add an overload with another count", &both[..]),
        // Varargs m(int...) fits m() too; then the argument types choose, and m() applies without varargs (`overload.rs`).
        ("public class C {\n    public static void m() {}\n    public static void m(int... xs) {}\n}", "add a varargs overload that also fits", &both),
        ("public class C {\n    public void m() {}\n}", "drop static", &d_only),
        // The superclass may supply n too, so Star's n() (which also imports C.*) is unlinked.
        ("public class C extends Base {\n    public static void m() {}\n}", "add a superclass", &[]),
        // C no longer has m, so the import of C.m supplies no method. Two's m() is then D's, supplied by D.* alone.
        ("public class C {\n    public static class Inner { public static void m() {} }\n}", "move into a nested type", &["app/src/x/Star.java:7 n>lib/src/p/D.java:5", "app/src/x/Two.java:7 m>lib/src/p/D.java:4"]),
        // The file set is unchanged but the imports stop resolving. An unresolved C.* may supply anything, so Star's n() is unlinked too.
        ("public class E {\n    public static void m() {}\n}", "rename the top-level type", &[]),
        ("public class C {\n    public static void m() {}\n}", "restore", &both),
    ] {
        fs::write(&c, format!("package p;\n\n{text}\n")).unwrap();
        bench.check(&mut index, &[c.clone()], what);
        assert_eq!(linked(&index), want, "{what}");
    }
    fs::remove_file(&c).unwrap();
    bench.check(&mut index, &[c.clone()], "delete the declaring file");
    assert_eq!(linked(&index), [] as [&str; 0]);
}

/// Java overloads that fit the argument count alike are chosen by the arguments' types (`overload.rs`, user decision 2026-12-18), and chosen again when only a file the choice reads changes:
/// the file declaring an argument's type (its ancestors), and the file declaring the methods (the imports that resolve its parameter types, which its shape does not hold,
/// including one outside the repository, read by its qualified name). The caller (Use.java) stays as it is. An argument whose type is not read (a method call's value) links nothing.
#[test]
fn java_의_메서드만_고친_파일에서는_그_이름을_부르는_파일만_다시_가린다() {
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

#[test]
fn java_의_인자_타입으로_고른_오버로드는_인자_타입의_조상이나_매개변수_타입을_푸는_import_를_고치면_다시_고른다() {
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
        "package x;\n\nimport a.Bar;\nimport a.Foo;\nimport p.D;\nimport p.E;\n\nclass Use {\n    void go(Foo foo, Bar bar, java.util.List xs) {\n        D.f(foo);\n        D.f(bar);\n        D.f(\"s\");\n        D.f(foo.toString());\n        E.g(xs);\n    }\n}\n",
    );
    let mut index = bench.open();
    // "caller line>line of the linked definition"
    let linked = |index: &Index| -> Vec<String> {
        let mut found: Vec<String> = confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 == "src/x/Use.java").map(|link| format!("{}>{}", link.1, link.6.unwrap().0)).collect();
        found.sort();
        found
    };
    // Foo picks f(Foo), the most specific; Bar is none of Foo and String, so f(Object); a String literal picks f(String). foo.toString() is not read: no link.
    // java.util.List is the List E imports, so g(List).
    let first = ["10>6", "11>7", "12>8", "14>6"];
    assert_eq!(linked(&index), first);

    fs::write(&bar, "package a;\n\npublic class Bar extends Foo {}\n").unwrap();
    bench.check(&mut index, &[bar.clone()], "the argument's type gets an ancestor");
    assert_eq!(linked(&index), ["10>6", "11>6", "12>8", "14>6"], "Bar is now a Foo, and f(Foo) is more specific than f(Object)");

    // D's text for the parameter type stays Foo; only its import moves to another Foo.
    fs::write(&d, D.replace("import a.Foo;", "import b.Foo;")).unwrap();
    bench.check(&mut index, &[d.clone()], "the parameter type's import changes");
    assert_eq!(linked(&index), ["10>7", "11>7", "12>8", "14>6"], "a.Foo is not b.Foo, so f(Object)");

    // Package c has no Foo, so the parameter type is not read and nothing is chosen.
    fs::write(&d, D.replace("import a.Foo;", "import c.Foo;")).unwrap();
    bench.check(&mut index, &[d.clone()], "the parameter type's import is not answered");
    assert_eq!(linked(&index), ["14>6"], "an unread parameter type may accept any argument");

    fs::write(&d, D).unwrap();
    fs::write(&bar, BAR).unwrap();
    bench.check(&mut index, &[d, bar], "restored");
    assert_eq!(linked(&index), first);

    // java.awt.List is another type outside the repository; whether java.util.List converts to it is not read.
    fs::write(&e, E.replace("java.util.List", "java.awt.List")).unwrap();
    bench.check(&mut index, &[e.clone()], "the parameter type's import moves to another type outside the repository");
    assert_eq!(linked(&index), ["10>6", "11>7", "12>8"]);
    fs::write(&e, E).unwrap();
    bench.check(&mut index, &[e], "restored");
    assert_eq!(linked(&index), first);
}

/// Go 는 같은 폴더에서 `package` 문의 이름이 같은 파일들이 한 패키지다. 이름만으로 부른 호출은 그 패키지에서 한 파일만 정의한 이름으로 잇는다.
/// 패키지 줄이나 맨 바깥의 이름이 달라지면, 고치지 않은 같은 폴더의 파일이 찾아 둔 정의도 다시 찾는다.
#[test]
fn go_의_이름만으로_부른_호출은_같은_패키지에서_한_파일만_정의한_이름으로_잇는다() {
    let mut bench = Bench::new("go-package");
    bench.write("p/a.go", "package p\n\nfunc A() {\n\tb()\n\town()\n\ttwice()\n\thelper()\n\tlen(nil)\n\tfmt.Print()\n}\nfunc own() {}\n");
    let b = bench.write("p/b.go", "package p\n\nfunc b() { A() }\nfunc twice() {}\n");
    let c = bench.write("p/c.go", "package p\n\nfunc twice() {}\n");
    let test = bench.write("p/a_test.go", "package p_test\n\nfunc helper() {}\nfunc T() {\n\tA()\n\thelper()\n}\n");
    let far = bench.write("q/a.go", "package p\n\nfunc far() { b() }\n");
    let mut index = bench.open();
    // 이름만으로 부른 호출을 패키지에서 찾으라고 적은 줄. "파일 이름>정의한 파일" 이고 잇지 못했으면 정의한 파일이 빈 글자다.
    // 호출의 대상 이름을 패키지의 변수로 찾으라는 줄은 `named` 가 따로 낸다.
    let rows = |index: &Index, named: &str| -> Vec<String> {
        let sql = format!(
            "SELECT f.path || ' ' || i.name || '>' || COALESCE(d.path, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file d ON d.id = i.def_file
              WHERE i.spec = '' AND i.local = i.name AND {named} EXISTS (SELECT 1 FROM call c WHERE c.file = i.file AND c.receiver = i.name) ORDER BY 1"
        );
        index.db().prepare(&sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let (asked, named) = (|index: &Index| rows(index, "NOT"), |index: &Index| rows(index, ""));
    // 이 파일이 정의한 이름(own)은 패키지에서 찾지 않는다. 가져오지 않은 이름을 거친 호출(fmt.Print)은 같은 패키지의 이름으로 찾지 않는다.
    // 두 파일이 정의한 이름(twice), 같은 폴더의 다른 패키지가 정의한 이름(p 에서 본 helper, p_test 에서 본 A), 다른 폴더의 같은 이름 패키지가 정의한 이름(q 에서 본 b)은 잇지 않는다.
    assert_eq!(asked(&index), ["p/a.go b>p/b.go", "p/a.go helper>", "p/a.go len>", "p/a.go twice>", "p/a_test.go A>", "p/b.go A>p/a.go", "q/a.go b>"]);
    // 그 호출의 대상 이름(fmt)은 이 파일이 가져온 패키지의 이름이 아니라서 같은 패키지의 다른 파일이 선언한 변수로 찾는다. 선언한 파일이 없다.
    assert_eq!(named(&index), ["p/a.go fmt>"]);
    let own = [edge("p/a.go", 5, "p/a.go", "own"), edge("p/a_test.go", 6, "p/a_test.go", "helper")];
    assert_eq!(confirmed_edges(&index), [vec![edge("p/a.go", 4, "p/b.go", "b")], own.to_vec(), vec![edge("p/b.go", 3, "p/a.go", "A")]].concat());
    assert_eq!(callers_of(&index, "twice", "p/b.go"), [] as [&str; 0]);

    fs::write(&b, "package other\n\nfunc b() { A() }\nfunc twice() {}\n").unwrap();
    let report = bench.check(&mut index, &[b.clone()], "package 문의 이름을 바꿈");
    assert!(report.relinked > 0 && !report.structural, "고치지 않은 파일의 연결을 다시 맞춘다: {report:?}");
    assert_eq!(asked(&index), ["p/a.go b>", "p/a.go helper>", "p/a.go len>", "p/a.go twice>p/c.go", "p/a_test.go A>", "p/b.go A>", "q/a.go b>"]);
    assert_eq!(confirmed_edges(&index), [vec![edge("p/a.go", 5, "p/a.go", "own"), edge("p/a.go", 6, "p/c.go", "twice")], own[1..].to_vec()].concat());

    fs::write(&b, "package p\n\nfunc twice() {}\n").unwrap();
    fs::write(&c, "package p\n\nfunc twice() {}\nfunc b() { A() }\n").unwrap();
    bench.check(&mut index, &[b.clone(), c.clone()], "함수를 같은 패키지의 다른 파일로 옮김");
    assert_eq!(asked(&index), ["p/a.go b>p/c.go", "p/a.go helper>", "p/a.go len>", "p/a.go twice>", "p/a_test.go A>", "p/c.go A>p/a.go", "q/a.go b>"]);

    fs::write(&b, "package p\n\nfunc twice() {}\nfunc b() {}\n").unwrap();
    let report = bench.check(&mut index, &[b.clone()], "다른 파일이 정의한 이름을 또 정의함");
    assert_eq!(report.relinked, 1, "{report:?}");
    assert_eq!(asked(&index)[0], "p/a.go b>", "두 파일이 정의한 이름은 어느 쪽으로도 잇지 않는다");
    assert_eq!(callers_of(&index, "b", "p/b.go"), [] as [&str; 0]);
    assert_eq!(callers_of(&index, "b", "p/c.go"), [] as [&str; 0]);
    fs::write(&b, "package p\n\nfunc twice() {}\n").unwrap();
    bench.check(&mut index, &[b.clone()], "또 정의한 것을 지움");
    assert_eq!(asked(&index)[0], "p/a.go b>p/c.go");
    assert_eq!(callers_of(&index, "b", "p/c.go"), ["p/a.go:4 confirmed"]);

    // 시험 패키지(p_test)가 같은 이름을 정의해도 p 의 이름과 겹치지 않는다. 그 패키지의 파일끼리는 잇는다.
    let more = bench.write("p/b_test.go", "package p_test\n\nfunc b() {}\nfunc U() { helper() }\n");
    let report = bench.check(&mut index, &[more.clone()], "시험 패키지의 파일을 더함");
    assert_eq!((report.added, report.relinked), (1, 0), "{report:?}");
    assert_eq!(asked(&index), ["p/a.go b>p/c.go", "p/a.go helper>", "p/a.go len>", "p/a.go twice>", "p/a_test.go A>", "p/b_test.go helper>p/a_test.go", "p/c.go A>p/a.go", "q/a.go b>"]);

    fs::remove_file(&test).unwrap();
    let report = bench.check(&mut index, &[test], "다른 파일이 부르는 이름을 정의한 파일을 지움");
    assert_eq!((report.removed, report.relinked), (1, 1), "{report:?}");
    assert_eq!(asked(&index)[4], "p/b_test.go helper>");
    fs::remove_file(&more).unwrap();
    bench.check(&mut index, &[more], "패키지의 마지막 파일을 지움");
    fs::remove_file(&far).unwrap();
    bench.check(&mut index, &[far], "폴더의 마지막 Go 파일을 지움");
    fs::remove_file(&c).unwrap();
    bench.check(&mut index, &[c], "두 파일이 정의하던 이름의 한쪽을 지움");
    assert_eq!(asked(&index), ["p/a.go b>", "p/a.go helper>", "p/a.go len>", "p/a.go twice>p/b.go"]);
    assert_eq!(confirmed_edges(&index), [edge("p/a.go", 5, "p/a.go", "own"), edge("p/a.go", 6, "p/b.go", "twice")]);
}

/// Go 는 패키지 이름을 거쳐 부른 호출(`p.X()`)을 p 라는 이름으로 가져온 폴더 하나에서 찾는다. 이름을 붙인 import 는 붙인 이름이 p 고,
/// 붙이지 않은 import 는 가져온 폴더의 `package` 문의 이름이 p 다. 점 import 로 들여온 이름은 이름만으로 부른 호출에서 찾는다.
/// 가져온 폴더의 패키지 줄이나 맨 바깥의 이름이 달라지면, 고치지 않은 가져온 쪽 파일이 찾아 둔 정의도 다시 찾는다.
#[test]
fn go_의_패키지_이름을_거쳐_부른_호출은_그_이름으로_가져온_폴더_하나에서_찾는다() {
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
    // 경로가 빈 줄. "파일 이 파일 안에서 부르는 이름>정의한 파일" 이고 잇지 못했으면 정의한 파일이 빈 글자다.
    // 호출의 대상 이름을 패키지의 변수로 찾으라는 줄은 `named` 가 따로 낸다.
    let rows = |index: &Index, named: &str| -> Vec<String> {
        let sql = format!(
            "SELECT f.path || ' ' || i.local || '>' || COALESCE(d.path, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file d ON d.id = i.def_file
              WHERE i.spec = '' AND {named} (i.local = i.name AND EXISTS (SELECT 1 FROM call c WHERE c.file = i.file AND c.receiver = i.name)) ORDER BY 1"
        );
        index.db().prepare(&sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    let (asked, named) = (|index: &Index| rows(index, "NOT"), |index: &Index| rows(index, ""));
    let linked = |index: &Index| -> Vec<String> { asked(index).into_iter().filter(|row| !row.ends_with('>')).collect() };
    // 이은 것: 이름을 붙이지 않은 import 는 폴더(client/v3)가 아니라 `package` 문의 이름(clientv3)으로, 이름을 붙인 import 는 붙인 이름(u)으로.
    // 시험 패키지(clientv3_test)가 제 폴더를 가져와 부른 것도 잇는다.
    // 잇지 않은 것: 경로의 마지막 마디(v3), 이름을 붙인 import 의 원래 이름(util), 두 파일이 정의한 이름(Twice), `package` 문의 이름이 둘인 폴더(mixed),
    // 같은 패키지의 다른 파일이 정의한 변수(sibling. 같은 이름의 폴더가 있어도 가져오지 않았다), 저장소 밖의 패키지(fmt),
    // 같은 이름(util)으로 가져온 폴더가 둘인 것(two.go. 한쪽만 정의한 이름도 잇지 않는다), 점 import 없이 이름만으로 부른 다른 폴더의 이름(dot.go),
    // 가져온 폴더가 정의했지만 소문자로 시작해 밖에서 보이지 않는 이름(u.min. dot.go 의 min 은 점 import 를 더한 뒤에도 미리 선언된 min 이다).
    let first = [
        "app/dot.go Dot>", "app/dot.go New>", "app/dot.go min>",
        "app/main.go clientv3.New>client/v3/api.go", "app/main.go clientv3.Twice>", "app/main.go fmt.Println>", "app/main.go mixed.F>", "app/main.go sibling.Run>",
        "app/main.go solo.One>solo/s.go", "app/main.go u.Dot>util/u.go", "app/main.go u.min>", "app/main.go util.Dot>", "app/main.go v3.New>",
        "app/two.go util.Dot>", "app/two.go util.Only>",
        "client/v3/api_test.go clientv3.New>client/v3/api.go",
    ];
    assert_eq!(asked(&index), first);
    // 대상 이름은 이 파일이 가져온 패키지의 이름으로 보이지 않을 때 패키지의 변수로도 찾는다. 가져온 패키지의 이름은 붙인 이름(u)이거나 경로의 마지막 마디(mixed, solo, fmt)로 본다.
    // 마지막 마디가 판 번호면 그 앞 마디(client)로 본다. 그래서 clientv3 과 v3, 붙인 이름에 가린 util 도 찾는다. 변수를 선언한 파일이 있는 것은 sibling 뿐이고, 그 변수의 타입은 읽지 않는 꼴이라 호출은 이어지지 않는다.
    assert_eq!(named(&index), ["app/main.go clientv3>", "app/main.go sibling>app/vars.go", "app/main.go util>", "app/main.go v3>", "client/v3/api_test.go clientv3>"]);
    let through = [edge("app/main.go", 12, "client/v3/api.go", "New"), edge("app/main.go", 15, "util/u.go", "Dot"), edge("app/main.go", 18, "solo/s.go", "One"), edge("client/v3/api_test.go", 5, "client/v3/api.go", "New")];
    assert_eq!(confirmed_edges(&index), through);
    // 다른 정의로 이어진 호출(clientv3.New)은 이름만 같은 정의의 확정하지 못한 호출로 싣지 않는다. 어디로도 잇지 못한 v3.New 만 싣는다.
    assert_eq!(callers_of(&index, "New", "util/u.go"), ["app/main.go:13 unconfirmed"]);
    assert_eq!(callers_of(&index, "New", "client/v3/api.go"), ["app/main.go:12 confirmed", "client/v3/api_test.go:5 confirmed", "app/main.go:13 unconfirmed"]);

    fs::write(&dot, "package main\n\nimport . \"example.com/m/util\"\n\nfunc dot() {\n\tDot()\n\tNew()\n\tmin()\n}\n").unwrap();
    bench.check(&mut index, &[dot.clone()], "점 import 를 더함");
    assert_eq!(linked(&index)[..2], ["app/dot.go Dot>util/u.go", "app/dot.go New>util/u.go"]);
    let dotted = [edge("app/dot.go", 6, "util/u.go", "Dot"), edge("app/dot.go", 7, "util/u.go", "New")];
    assert_eq!(confirmed_edges(&index), [&dotted[..], &through[..]].concat());

    fs::write(&main, MAIN.replace("\t\"example.com/m/client/v3\"", "\tv3 \"example.com/m/client/v3\"")).unwrap();
    bench.check(&mut index, &[main.clone()], "import 에 이름을 붙임");
    assert_eq!(linked(&index)[2..], ["app/main.go solo.One>solo/s.go", "app/main.go u.Dot>util/u.go", "app/main.go v3.New>client/v3/api.go", "client/v3/api_test.go clientv3.New>client/v3/api.go"]);
    fs::write(&main, MAIN).unwrap();
    bench.check(&mut index, &[main.clone()], "붙인 이름을 지움");
    let settled = [&["app/dot.go Dot>util/u.go", "app/dot.go New>util/u.go"][..], &first[2..]].concat();
    assert_eq!(asked(&index), settled);

    fs::write(&spare, "package util\n\nfunc Dot() {}\n").unwrap();
    let report = bench.check(&mut index, &[spare.clone()], "가져온 폴더의 다른 파일이 같은 이름을 또 정의함");
    assert!((report.relinked, report.structural) == (2, false), "고치지 않은 가져온 쪽 파일 둘의 연결을 다시 맞춘다: {report:?}");
    assert_eq!(linked(&index), ["app/dot.go New>util/u.go", "app/main.go clientv3.New>client/v3/api.go", "app/main.go solo.One>solo/s.go", "client/v3/api_test.go clientv3.New>client/v3/api.go"]);
    assert_eq!(callers_of(&index, "Dot", "util/u.go"), ["app/main.go:15 unconfirmed", "app/main.go:16 unconfirmed", "app/two.go:10 unconfirmed"]);
    fs::write(&spare, "package util\n").unwrap();
    let report = bench.check(&mut index, &[spare], "또 정의한 것을 지움");
    assert_eq!(report.relinked, 2, "{report:?}");
    assert_eq!(asked(&index), settled);

    fs::write(&api, "package v3\n\nfunc New() {}\nfunc Twice() {}\n").unwrap();
    let report = bench.check(&mut index, &[api.clone()], "가져온 폴더의 파일 하나가 package 문의 이름을 바꿈");
    assert!((report.relinked, report.structural) == (2, false), "{report:?}");
    assert_eq!(linked(&index)[2..], ["app/main.go solo.One>solo/s.go", "app/main.go u.Dot>util/u.go"], "package 문의 이름이 둘인 폴더는 어느 이름으로도 잇지 않는다");
    fs::write(&more, "package v3\n\nfunc Twice() {}\n").unwrap();
    let report = bench.check(&mut index, &[more.clone()], "나머지 파일도 package 문의 이름을 바꿈");
    assert_eq!(report.relinked, 1, "{report:?}");
    assert_eq!(linked(&index)[2..], ["app/main.go solo.One>solo/s.go", "app/main.go u.Dot>util/u.go", "app/main.go v3.New>client/v3/api.go"]);
    assert_eq!(callers_of(&index, "New", "client/v3/api.go"), ["app/main.go:13 confirmed", "app/main.go:12 unconfirmed", "client/v3/api_test.go:5 unconfirmed"]);
    fs::write(&api, "package clientv3\n\nfunc New() {}\nfunc Twice() {}\n").unwrap();
    fs::write(&more, "package clientv3\n\nfunc Twice() {}\n").unwrap();
    bench.check(&mut index, &[api, more], "package 문의 이름을 되돌림");
    assert_eq!(asked(&index), settled);

    fs::write(&module, "module example.com/n\n").unwrap();
    let report = bench.check(&mut index, &[module.clone()], "모듈 경로를 바꿈");
    assert!(report.structural && report.relinked > 0, "{report:?}");
    assert_eq!(linked(&index), [] as [&str; 0], "import 가 폴더로 풀리지 않으면 패키지 이름을 거친 호출도 점 import 의 이름도 잇지 않는다");
    assert_eq!(confirmed_edges(&index), []);
    fs::write(&module, "module example.com/m\n").unwrap();
    bench.check(&mut index, &[module], "모듈 경로를 되돌림");
    assert_eq!(asked(&index), settled);

    fs::remove_file(&solo).unwrap();
    bench.check(&mut index, &[solo.clone()], "가져온 폴더의 마지막 Go 파일을 지움");
    assert!(!linked(&index).iter().any(|row| row.contains("solo")));
    fs::write(&solo, "package solo\n\nfunc One() {}\n").unwrap();
    bench.check(&mut index, &[solo], "그 파일을 다시 둠");
    assert_eq!(asked(&index), settled);
    assert_eq!(confirmed_edges(&index), [&dotted[..], &through[..]].concat());
}

/// Go 는 빌드 하나(linux/amd64, cgo 끔)를 정해 두고, 그 빌드가 엮지 않는 파일이 정의한 이름을 다른 파일에 보이지 않는다.
/// 같은 이름을 정의한 파일이 빌드 조건으로 갈려 있으면 빌드에 남는 한 파일로 잇는다. 빠지는 파일의 정의와 그 파일 안의 호출은 그대로 색인에 있다.
/// 빠지는 파일은 다른 파일의 이름을 찾지도 않는다. 그 파일의 호출은 같은 파일의 정의로만 이어진다.
/// 빌드 줄이나 파일 이름을 고치면 그 파일의 내보내는 이름이 달라져, 고치지 않은 파일이 찾아 둔 정의도 다시 찾는다.
#[test]
fn go_의_빌드에서_빠지는_파일이_정의한_이름은_다른_파일에_보이지_않는다() {
    const OTHER: &str = "package p\n\nfunc twice() {}\nfunc Twice() {}\nfunc only() {}\nfunc inside() { only(); solo() }\n";
    const GENERATOR: &str = "package main\n\nfunc main() { Twice() }\n";
    let mut bench = Bench::new("go-build");
    bench.write("go.mod", "module example.com/m\n");
    bench.write("p/a.go", "package p\n\nfunc A() {\n\ttwice()\n\tonly()\n}\nfunc solo() {}\n");
    bench.write("p/b.go", "package p\n\nfunc twice() {}\nfunc Twice() {}\n");
    let other = bench.write("p/c.go", &format!("//go:build windows\n\n{OTHER}"));
    // 빌드에서 뺀 생성 스크립트다. `package` 문의 이름이 달라도 이 폴더를 가져오는 쪽이 보는 패키지 이름을 흐리지 않는다.
    let generator = bench.write("p/gen.go", &format!("//go:build ignore\n\n{GENERATOR}"));
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q() { p.Twice() }\n");
    let mut index = bench.open();
    // 경로가 빈 줄. "파일 이 파일 안에서 부르는 이름>정의한 파일" 이고 잇지 못했으면 정의한 파일이 빈 글자다.
    let asked = |index: &Index| -> Vec<String> {
        let sql = "SELECT f.path || ' ' || i.local || '>' || COALESCE(d.path, '') FROM import i JOIN file f ON f.id = i.file LEFT JOIN file d ON d.id = i.def_file WHERE i.spec = '' ORDER BY 1";
        index.db().prepare(sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap()
    };
    // 두 파일이 정의한 이름(twice, Twice)은 빌드에 남는 b.go 로 잇는다. 빠지는 파일만 정의한 이름(only)은 잇지 않는다.
    // 빠지는 파일(c.go, gen.go)은 경로가 빈 줄을 적지 않는다. c.go 가 부른 solo 는 남는 파일 하나만 정의했어도 잇지 않는다.
    let split = ["p/a.go only>", "p/a.go twice>p/b.go", "q/q.go p.Twice>p/b.go"];
    assert_eq!(asked(&index), split);
    let edges = [edge("p/a.go", 4, "p/b.go", "twice"), edge("p/c.go", 8, "p/c.go", "only"), edge("q/q.go", 5, "p/b.go", "Twice")];
    assert_eq!(confirmed_edges(&index), edges);
    // 빠지는 파일의 정의도 이름으로 물으면 나온다. 그 파일 안에서 부른 곳은 확정이고, 다른 파일이 이름만으로 부른 곳(a.go 의 5줄)은 그 정의의 호출로 싣지 않는다.
    assert_eq!(callers_of(&index, "only", "p/c.go"), ["p/c.go:8 confirmed"]);
    assert_eq!(callers_of(&index, "twice", "p/c.go"), [] as [&str; 0]);
    assert_eq!(callers_of(&index, "twice", "p/b.go"), ["p/a.go:4 confirmed"]);
    assert_eq!(callers_of(&index, "solo", "p/a.go"), [] as [&str; 0]);

    fs::write(&other, OTHER).unwrap();
    let report = bench.check(&mut index, &[other.clone()], "빌드 줄을 지움");
    assert!(report.relinked == 3 && !report.structural, "고치지 않은 파일 둘의 연결을 다시 맞춘다: {report:?}");
    // 이제 두 파일이 모두 빌드에 남아 twice 와 Twice 는 어느 쪽으로도 잇지 않는다. only 는 한 파일만 정의한 이름이 됐다.
    let both = ["p/a.go only>p/c.go", "p/a.go twice>", "p/c.go solo>p/a.go", "q/q.go p.Twice>"];
    assert_eq!(asked(&index), both);
    assert_eq!(confirmed_edges(&index), [edge("p/a.go", 5, "p/c.go", "only"), edge("p/c.go", 6, "p/a.go", "solo"), edge("p/c.go", 6, "p/c.go", "only")]);
    fs::write(&other, format!("//go:build windows\n\n{OTHER}")).unwrap();
    let report = bench.check(&mut index, &[other.clone()], "빌드 줄을 다시 적음");
    assert_eq!(report.relinked, 3, "{report:?}");
    assert_eq!(asked(&index), split);
    assert_eq!(confirmed_edges(&index), edges);

    fs::write(&generator, GENERATOR).unwrap();
    bench.check(&mut index, &[generator.clone()], "다른 패키지 이름을 적은 파일의 빌드 줄을 지움");
    assert_eq!(asked(&index), [&split[..2], &["p/gen.go Twice>", "q/q.go p.Twice>"]].concat(), "`package` 문의 이름이 둘인 폴더는 어느 이름으로도 잇지 않는다");
    fs::write(&generator, format!("//go:build ignore\n\n{GENERATOR}")).unwrap();
    bench.check(&mut index, &[generator], "그 빌드 줄을 다시 적음");
    assert_eq!(asked(&index), split);

    fs::write(&other, OTHER).unwrap();
    bench.check(&mut index, &[other.clone()], "빌드 줄을 다시 지움");
    assert_eq!(asked(&index), both);
    let named = bench.repo.join("p/c_windows.go");
    fs::rename(&other, &named).unwrap();
    bench.check(&mut index, &[other.clone(), named.clone()], "파일 이름의 끝에 다른 운영체제를 적음");
    assert_eq!(asked(&index), split);
    assert_eq!(callers_of(&index, "only", "p/c_windows.go"), ["p/c_windows.go:6 confirmed"]);
    fs::rename(&named, &other).unwrap();
    bench.check(&mut index, &[named, other.clone()], "파일 이름을 되돌림");
    assert_eq!(asked(&index), both);
    let skipped = bench.repo.join("p/_c.go");
    fs::rename(&other, &skipped).unwrap();
    bench.check(&mut index, &[other.clone(), skipped.clone()], "파일 이름의 앞에 밑줄을 적음");
    assert_eq!(asked(&index), split);
    fs::rename(&skipped, &other).unwrap();
    bench.check(&mut index, &[skipped, other.clone()], "파일 이름을 되돌림");
    assert_eq!(asked(&index), both);

    fs::write(&other, OTHER.replacen("\n\n", "\n\nimport \"C\"\n\n", 1)).unwrap();
    bench.check(&mut index, &[other], "C 를 가져옴");
    assert_eq!(asked(&index), split);
    assert_eq!(confirmed_edges(&index), edges);
}

/// 메서드는 타입을 정의한 파일 밖에도 적는다. 메서드를 적은 파일을 고치면, 고치지 않은 파일이 그 타입을 거쳐 부른 호출도 다시 가린다.
#[test]
fn go_의_타입에_단_메서드는_같은_패키지의_다른_파일에_적어도_잇는다() {
    const KIND: &str = "package p\n\ntype T struct{}\n\nfunc (t *T) Own() {}\n";
    const FAR: &str = "package p\n\nfunc (t *T) Far() {}\n";
    let mut bench = Bench::new("go-member");
    bench.write("go.mod", "module example.com/m\n");
    let kind = bench.write("p/t.go", KIND);
    let far = bench.write("p/far.go", FAR);
    bench.write("p/use.go", "package p\n\nfunc use(t *T) {\n\tt.Far()\n\tt.Own()\n}\nfunc (t *T) Mine() {\n\tt.Far()\n\tt.Mine()\n}\n");
    // 타입 매개변수 T 는 패키지의 T 가 아니다. 그 값으로 부른 Own 은 T 의 메서드로 이어지지 않는다.
    bench.write("p/gen.go", "package p\n\nfunc g[T any](x T) {\n\tx.Own()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(t *p.T) {\n\tt.Far()\n\tt.Own()\n}\n");
    let mut index = bench.open();
    // Far 를 적은 파일이 `far` 일 때의 확정 연결. None 이면 Far 로는 이어지지 않는다.
    // 타입을 찾지 못해도(`typed` 가 거짓) 호출한 파일이 그 이름의 타입에 단 메서드(Mine)로는 이어진다.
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
    bench.check(&mut index, &[far.clone(), near.clone()], "메서드를 같은 패키지의 다른 파일로 옮김");
    assert_eq!(confirmed_edges(&index), linked(Some("p/near.go"), true));
    fs::remove_file(&near).unwrap();
    fs::write(&far, FAR).unwrap();
    bench.check(&mut index, &[near, far.clone()], "메서드를 되돌림");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    fs::write(&far, "package p\n\nfunc helper() {}\n").unwrap();
    bench.check(&mut index, &[far.clone()], "다른 파일의 타입에 단 마지막 메서드를 지움");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    fs::write(&far, FAR).unwrap();
    bench.check(&mut index, &[far.clone()], "그 메서드를 다시 적음");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    // 메서드 하나의 이름만 바꾼다. 그 파일이 타입 이름을 찾던 줄은 그대로다. 그 파일에서 타입을 정의한 파일로 넓혀야 고치지 않은 파일의 호출을 다시 가린다.
    fs::write(&far, format!("{FAR}func (t *T) Other() {{}}\n")).unwrap();
    bench.check(&mut index, &[far.clone()], "같은 타입에 메서드를 하나 더 적음");
    fs::write(&far, format!("{}func (t *T) Other() {{}}\n", FAR.replace("Far", "Farther"))).unwrap();
    bench.check(&mut index, &[far.clone()], "두 메서드 가운데 하나의 이름을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    fs::write(&far, FAR).unwrap();
    bench.check(&mut index, &[far.clone()], "이름을 되돌림");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    // 빌드에서 빠지는 파일이 적은 메서드는 다른 파일에서 닿지 않는다. 타입 이름을 패키지에서 찾으라는 줄을 적지 않는다.
    let named = bench.repo.join("p/far_windows.go");
    fs::rename(&far, &named).unwrap();
    bench.check(&mut index, &[far.clone(), named.clone()], "메서드를 적은 파일 이름의 끝에 다른 운영체제를 적음");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    fs::rename(&named, &far).unwrap();
    bench.check(&mut index, &[named, far.clone()], "파일 이름을 되돌림");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    // 메서드만 적은 파일은 빌드 줄을 적어도 내보내는 이름과 정의가 그대로다. 달라지는 것은 타입 이름을 찾던 줄뿐이다.
    fs::write(&far, format!("//go:build windows\n\n{FAR}")).unwrap();
    bench.check(&mut index, &[far.clone()], "메서드만 적은 파일에 빌드 줄을 적음");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    fs::write(&far, FAR).unwrap();
    bench.check(&mut index, &[far.clone()], "그 빌드 줄을 지움");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    // 한 메서드를 두 파일이 적었고 색인이 읽는 빌드가 둘을 가르지 못한다. 어느 쪽으로도 잇지 않는다. 하나를 지우면 남은 쪽으로 다시 잇는다.
    let twin = bench.write("p/far_too.go", &format!("//go:build !tiny\n\n{FAR}"));
    bench.check(&mut index, &[twin.clone()], "같은 메서드를 적은 파일을 더함");
    assert_eq!(confirmed_edges(&index), linked(None, true));
    assert_eq!(callers_of(&index, "Far", "p/far.go"), ["p/use.go:4 unconfirmed", "p/use.go:8 unconfirmed", "q/q.go:6 unconfirmed"]);
    fs::remove_file(&twin).unwrap();
    bench.check(&mut index, &[twin], "그 파일을 지움");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    fs::remove_file(&kind).unwrap();
    bench.check(&mut index, &[kind.clone()], "타입을 정의한 파일을 지움");
    assert_eq!(confirmed_edges(&index), linked(None, false));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind], "그 파일을 다시 둠");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    // 빌드에 남는 두 파일이 정의한 타입 이름은 어느 파일로도 찾지 않는다.
    let again = bench.write("p/t_too.go", "package p\n\ntype T struct{}\n");
    bench.check(&mut index, &[again.clone()], "같은 타입을 정의한 파일을 더함");
    assert_eq!(confirmed_edges(&index), linked(None, false));
    fs::remove_file(&again).unwrap();
    bench.check(&mut index, &[again], "그 파일을 지움");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));

    // 메서드의 주인을 찾던 줄이, 그 줄을 적은 파일도 호출한 파일도 고치지 않았는데 다른 파일을 가리키게 된다. 그 줄이 가리키던 파일을 거쳐 온 호출을 다시 가린다.
    // Go 는 다른 패키지의 타입에 메서드를 달지 못한다. 색인은 적힌 대로 읽으므로, 점 import 로 들여온 타입에 메서드를 단 파일로도 갱신한 색인이 다시 색인한 것과 같아야 한다.
    let odd = [bench.write("e/odd.go", "package e\n\nimport . \"example.com/m/p\"\n\nfunc (t *T) Odd() {}\n"), bench.write("p/odd.go", "package p\n\nfunc odd(t *T) {\n\tt.Odd()\n}\n")];
    bench.check(&mut index, &odd, "점 import 로 들여온 타입에 메서드를 단 파일을 더함");
    let mut reached = linked(Some("p/far.go"), true);
    reached.insert(0, edge("p/odd.go", 4, "e/odd.go", "Odd"));
    assert_eq!(confirmed_edges(&index), reached);
    let nearer = bench.write("e/t.go", "package e\n\ntype T struct{}\n");
    bench.check(&mut index, &[nearer.clone()], "그 파일의 패키지가 같은 이름의 타입을 정의함");
    assert_eq!(confirmed_edges(&index), linked(Some("p/far.go"), true));
    fs::remove_file(&nearer).unwrap();
    bench.check(&mut index, &[nearer], "그 정의를 지움");
    assert_eq!(confirmed_edges(&index), reached);
}

/// Go 에서 반환 타입에 적은 패키지 이름이 가리키는 폴더가 바뀌면, 함수를 적은 파일이 다른 파일에 보이는 줄이 그대로여도 그 값을 거친 호출을 다시 가린다.
/// import 줄의 경로만 바꾼 수정이다. 맨 바깥의 이름과 반환 타입의 글자(`a.T`)는 그대로고, 그 이름이 이어지는 정의만 달라진다.
#[test]
fn go_의_반환_타입에_적은_패키지가_가리키는_폴더가_바뀌면_다시_가린다() {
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
    bench.check(&mut index, &[new.clone()], "import 줄의 경로만 바꿈");
    assert_eq!(confirmed_edges(&index), linked("b/t.go"));
}

/// Go 에서 그릇에서 꺼낸 원소를 거친 호출은 그 그릇을 적은 자리의 원소 타입을 따른다. 그릇을 적은 파일을 고치면 호출한 파일을 고치지 않아도 다시 가린다.
/// 그릇은 모두 hold.go 가 적는다. 필드, 이름 붙인 그릇, 맨 바깥의 변수, 맵을 돌려주는 함수, 채널을 돌려주는 함수다. 호출한 파일(use.go, q.go)은 한 번도 고치지 않는다.
#[test]
fn go_의_그릇에서_꺼낸_원소를_거친_호출은_그릇을_적은_파일을_고치면_다시_가린다() {
    const HOLD: &str = "package p\n\ntype S struct {\n\titems []*T\n}\n\ntype Ts []*T\n\nvar all = map[string]*T{}\n\nfunc Each() map[string]*T { return nil }\n\nfunc Feed() chan *T { return nil }\n";
    let mut bench = Bench::new("go-elements");
    bench.write("go.mod", "module example.com/m\n");
    bench.write("p/t.go", "package p\n\ntype T struct{}\n\nfunc (t *T) M() {}\n");
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u *U) M() {}\n");
    let hold = bench.write("p/hold.go", HOLD);
    bench.write("p/use.go", "package p\n\nfunc use(s *S, ts Ts) {\n\ts.items[0].M()\n\tfor _, x := range s.items {\n\t\tx.M()\n\t}\n\tts[0].M()\n\tall[\"k\"].M()\n\tfor _, x := range Each() {\n\t\tx.M()\n\t}\n\tx := <-Feed()\n\tx.M()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(s *p.S) {\n\tfor _, x := range p.Each() {\n\t\tx.M()\n\t}\n\ty := <-p.Feed()\n\ty.M()\n}\n");
    let mut index = bench.open();
    // 필드의 원소(field), 이름 붙인 그릇과 변수의 원소(named), 맵을 돌려준 값의 원소(each), 채널에서 받은 값(feed)의 M 을 정의한 파일일 때의 확정 연결.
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

    // 필드에 적은 그릇의 원소 타입을 바꾼다.
    fs::write(&hold, HOLD.replace("items []*T", "items []*U")).unwrap();
    bench.check(&mut index, &[hold.clone()], "필드에 적은 그릇의 원소 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(u, t, t, t));
    // 그릇이 아니게 바꾸면 원소를 꺼낸 호출은 이어지지 않는다. 원소를 읽지 못하는 그릇도 같다.
    for (written, what) in [("items *T", "필드를 그릇이 아니게 바꿈"), ("items []func() *T", "필드를 원소를 읽지 못하는 그릇으로 바꿈")] {
        fs::write(&hold, HOLD.replace("items []*T", written)).unwrap();
        bench.check(&mut index, &[hold.clone()], what);
        assert_eq!(confirmed_edges(&index), linked(None, t, t, t), "{what}");
    }
    // 이름 붙인 그릇과 변수에 적은 그릇의 원소 타입을 바꾼다. 겹을 더하면 한 번 꺼낸 것은 아직 그릇이다.
    fs::write(&hold, HOLD.replace("Ts []*T", "Ts []*U").replace("map[string]*T{}", "map[string]*U{}")).unwrap();
    bench.check(&mut index, &[hold.clone()], "이름 붙인 그릇과 변수의 원소 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(t, u, t, t));
    fs::write(&hold, HOLD.replace("Ts []*T", "Ts [][]*T").replace("map[string]*T{}", "map[string][]*T{}")).unwrap();
    bench.check(&mut index, &[hold.clone()], "이름 붙인 그릇과 변수의 그릇에 겹을 더함");
    assert_eq!(confirmed_edges(&index), linked(t, None, t, t));
    // 함수가 돌려주는 그릇을 바꾼다. 다른 패키지의 파일(q.go)도 다시 가린다. 채널을 슬라이스로 바꾸면 받아서 꺼낸 값은 이어지지 않는다.
    fs::write(&hold, HOLD.replace("func Each() map[string]*T", "func Each() []*U").replace("chan *T", "[]*T")).unwrap();
    bench.check(&mut index, &[hold.clone()], "함수가 돌려주는 그릇을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(t, t, u, None));
    fs::write(&hold, HOLD.replace("chan *T", "<-chan U")).unwrap();
    bench.check(&mut index, &[hold.clone()], "함수가 돌려주는 채널의 원소 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(t, t, t, u));
    fs::write(&hold, HOLD).unwrap();
    bench.check(&mut index, &[hold.clone()], "그릇을 모두 되돌림");
    assert_eq!(confirmed_edges(&index), first);
}

/// Go 에서 호출이 돌려준 값을 거친 호출은 그 값을 낸 정의의 반환 타입을 따른다. 그 타입이 달라지면 호출한 파일을 고치지 않아도 다시 가린다.
/// 호출한 파일(use.go)은 함수 G 만 이름으로 찾는다. G 가 돌려주는 타입 T, T 의 메서드 M, M 이 돌려주는 타입은 저마다 다른 파일에 있다.
#[test]
fn go_의_호출이_돌려준_값을_거친_호출은_반환_타입이_달라지면_다시_가린다() {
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
    // 타입을 적어 선언한 변수에서 출발한 호출. G 를 거치지 않는다.
    bench.write("p/lit.go", "package p\n\nfunc lit() {\n\tz := &T{}\n\tz.M().N()\n\tz.Own().N()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q() {\n\ty := p.G()\n\tx, ok := y.M(), true\n\tx.N()\n\tw := y.M()\n\tw.N()\n\tp.G().M().N()\n}\n");
    let mut index = bench.open();
    // G 를 정의한 파일이 g 고 G 가 T 를 돌려주는지(chained), M 을 확정한 파일이 m 이고, M 과 Own 이 돌려준 값의 N 을 정의한 파일이 n, own 일 때의 확정 연결.
    // 값을 둘 적은 선언(q.go 7줄)의 x 는 값을 받지 않는다. 그 줄의 M 은 이어지고 8줄의 N 은 어느 때도 이어지지 않는다.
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
            edges.extend(through("q/q.go", &[10, 11], n, "N"));
        }
        edges.sort();
        edges
    };
    let (g_at, m_at, u, v) = (Some("p/g.go"), Some("p/m.go"), Some("p/u.go"), Some("p/v.go"));
    let first = linked(g_at, true, m_at, u, u);
    assert_eq!(confirmed_edges(&index), first);
    assert_eq!(callers_of(&index, "N", "p/u.go"), ["p/lit.go:5 confirmed", "p/lit.go:6 confirmed", "p/use.go:6 confirmed", "p/use.go:7 confirmed", "q/q.go:10 confirmed", "q/q.go:11 confirmed", "q/q.go:8 unconfirmed"]);

    // 메서드가 타입을 정의한 파일 밖에 있다. 그 메서드가 돌려주는 타입을 바꾸면 세 파일 건너의 호출(use.go 는 G 만 찾고, G 는 g.go, T 는 t.go, M 은 m.go)도 다시 가린다.
    fs::write(&m, M.replace("*U", "*V")).unwrap();
    bench.check(&mut index, &[m.clone()], "타입을 정의한 파일 밖의 메서드가 돌려주는 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, v, u));
    fs::write(&m, M.replace("*U", "[]U")).unwrap();
    bench.check(&mut index, &[m.clone()], "그 메서드가 슬라이스를 돌려줌");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, None, u));
    fs::write(&m, M).unwrap();
    bench.check(&mut index, &[m.clone()], "그 메서드의 반환 타입을 되돌림");
    assert_eq!(confirmed_edges(&index), first);
    // 타입을 정의한 파일에 적은 메서드도 같다.
    fs::write(&kind, KIND.replace("*U", "(V, error)")).unwrap();
    bench.check(&mut index, &[kind.clone()], "타입을 정의한 파일의 메서드가 돌려주는 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, u, v));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "그 메서드의 반환 타입을 되돌림");

    // 함수가 돌려주는 타입을 바꾼다. 같은 패키지의 다른 파일(use.go)과 다른 패키지의 파일(q.go)이 그 값을 거친 호출을 다시 가린다. U 에는 M 이 없다.
    fs::write(&g, G.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[g.clone()], "함수가 돌려주는 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(g_at, false, m_at, u, u));
    fs::write(&g, G.replace("func G() *T", "func G[T any]() *T")).unwrap();
    bench.check(&mut index, &[g.clone()], "함수의 타입 매개변수가 반환 타입의 이름을 가림");
    assert_eq!(confirmed_edges(&index), linked(g_at, false, m_at, u, u));
    fs::write(&g, G).unwrap();
    bench.check(&mut index, &[g.clone()], "함수의 반환 타입을 되돌림");
    assert_eq!(confirmed_edges(&index), first);
    // 함수를 같은 패키지의 다른 파일로 옮긴다.
    let moved = bench.repo.join("p/g_moved.go");
    fs::write(&g, "package p\n").unwrap();
    fs::write(&moved, G).unwrap();
    bench.check(&mut index, &[g.clone(), moved.clone()], "함수를 같은 패키지의 다른 파일로 옮김");
    assert_eq!(confirmed_edges(&index), linked(Some("p/g_moved.go"), true, m_at, u, u));
    // 그 함수를 두 파일이 정의하면 어느 쪽으로도 잇지 않는다. 그 값을 거친 호출도 이어지지 않는다.
    fs::write(&g, G.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[g.clone()], "같은 함수를 다른 타입을 돌려주게 한 번 더 정의함");
    assert_eq!(confirmed_edges(&index), linked(None, false, m_at, u, u));
    fs::remove_file(&moved).unwrap();
    fs::write(&g, G).unwrap();
    bench.check(&mut index, &[moved, g.clone()], "함수를 되돌림");
    assert_eq!(confirmed_edges(&index), first);

    // 한 메서드를 두 파일이 적었고 색인이 읽는 빌드가 둘을 가르지 못한다(cgo 를 쓰는 파일과 쓰지 않는 파일). 두 메서드가 서로 다른 타입을 돌려주고 두 타입 모두 N 이 있다.
    // M 도, M 이 돌려준 값의 N 도 확정하지 않는다. 어느 파일이 빌드에 드는지 모르면 값의 타입도 모른다.
    let twin = bench.write("p/m_too.go", &format!("//go:build !tiny\n\n{}", M.replace("*U", "*V")));
    bench.check(&mut index, &[twin.clone()], "같은 메서드를 다른 타입을 돌려주게 적은 파일을 더함");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, None, None, u));
    assert_eq!(callers_of(&index, "N", "p/v.go"), ["p/lit.go:5 unconfirmed", "p/use.go:6 unconfirmed", "p/use.go:7 unconfirmed", "q/q.go:8 unconfirmed", "q/q.go:10 unconfirmed", "q/q.go:11 unconfirmed"]);
    // 두 메서드가 같은 타입을 돌려주면 값의 타입은 어느 파일이 빌드에 들든 같다. M 은 확정하지 않고 N 은 그 타입의 것으로 잇는다.
    fs::write(&twin, format!("//go:build !tiny\n\n{M}")).unwrap();
    bench.check(&mut index, &[twin.clone()], "두 파일의 메서드가 같은 타입을 돌려줌");
    let mut same = linked(g_at, true, None, None, u);
    same.extend(linked(g_at, true, m_at, u, u).into_iter().filter(|link| link.3 == "N"));
    same.sort();
    same.dedup();
    assert_eq!(confirmed_edges(&index), same);
    assert_eq!(callers_of(&index, "M", "p/m.go"), ["p/lit.go:5 unconfirmed", "p/use.go:5 unconfirmed", "p/use.go:7 unconfirmed", "q/q.go:7 unconfirmed", "q/q.go:9 unconfirmed", "q/q.go:11 unconfirmed"]);
    // 빌드에서 빠지는 파일이 적은 메서드에서는 이어 가지 않는다. 빌드에 남는 파일의 메서드만 본다.
    let aside = bench.repo.join("p/m_windows.go");
    fs::rename(&twin, &aside).unwrap();
    fs::write(&aside, M.replace("*U", "*V")).unwrap();
    bench.check(&mut index, &[twin, aside.clone()], "다른 타입을 돌려주는 메서드를 빌드에서 빠지는 파일에 적음");
    assert_eq!(confirmed_edges(&index), first);
    fs::write(&m, "package p\n").unwrap();
    bench.check(&mut index, &[m.clone()], "빌드에 남는 파일의 메서드를 지움");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, None, None, u));
    fs::remove_file(&aside).unwrap();
    fs::write(&m, M).unwrap();
    bench.check(&mut index, &[aside, m], "메서드를 되돌림");
    assert_eq!(confirmed_edges(&index), first);

    // M 이 돌려주는 타입의 메서드를 그 타입을 정의한 파일 밖으로 옮긴다. 그 파일을 고쳐도 세 파일 건너의 호출을 다시 가린다.
    let u_file = bench.repo.join("p/u.go");
    let n = bench.write("p/n.go", "package p\n\nfunc (u *U) N() {}\n");
    fs::write(&u_file, "package p\n\ntype U struct{}\n").unwrap();
    bench.check(&mut index, &[u_file, n.clone()], "값의 타입에 단 메서드를 다른 파일로 옮김");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, Some("p/n.go"), Some("p/n.go")));
    fs::write(&n, "package p\n\nfunc (u *U) Other() {}\n").unwrap();
    bench.check(&mut index, &[n], "그 메서드의 이름을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(g_at, true, m_at, None, None));
}

/// Go 에서 함수 값을 부른 값을 거친 호출은 그 함수 타입에 적힌 첫 결과의 타입을 따른다. 그 타입을 적은 파일(decl.go)을 고치면 호출한 파일을 고치지 않아도 다시 가린다.
/// 함수 타입을 적은 필드, 이름 붙인 함수 타입, 함수 리터럴을 담은 변수, sync.OnceValue 로 선언한 변수가 한 파일에 있고 같은 패키지와 다른 패키지가 부른다.
#[test]
fn go_의_함수_값을_부른_값을_거친_호출은_그_함수_타입을_적은_파일을_고치면_다시_가린다() {
    const DECL: &str = "package p\n\nimport \"sync\"\n\ntype F func() *T\n\ntype S struct {\n\tGet func() *T\n}\n\nvar Mk = func() *T { return nil }\n\nvar Once = sync.OnceValue(func() *T { return nil })\n";
    let mut bench = Bench::new("go-called");
    bench.write("go.mod", "module example.com/m\n");
    bench.write("p/t.go", "package p\n\ntype T struct{}\n\nfunc (t *T) M() {}\n");
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u *U) M() {}\n");
    // 메서드 값을 담은 변수를 부른 값. 끼워 넣은 타입에 같은 이름의 필드(이름 붙인 함수 타입)가 있어도 그 필드를 부른 값으로 잇지 않는다.
    bench.write("p/mv.go", "package p\n\ntype EV struct{ Get F }\ntype MV struct{ EV }\n\nfunc (MV) Get() *U { return nil }\n\nfunc mv(m MV) {\n\tg := m.Get\n\tg().M()\n}\n");
    // 표준 라이브러리의 sync 와 마지막 마디가 같은 패키지. 이 패키지의 OnceValue 는 받은 함수와 결과가 다른 함수를 돌려준다.
    bench.write("sync/sync.go", "package sync\n\nfunc OnceValue[A any](f func() A) func() int { return nil }\n");
    let decl = bench.write("p/decl.go", DECL);
    bench.write("p/use.go", "package p\n\nfunc use(s S, n F) {\n\ts.Get().M()\n\tn().M()\n\tMk().M()\n\tOnce().M()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(s p.S, n p.F) {\n\ts.Get().M()\n\tn().M()\n\tp.Mk().M()\n\tp.Once().M()\n}\n");
    let mut index = bench.open();
    // 필드, 이름 붙인 함수 타입, 리터럴을 담은 변수를 부른 값의 M 이 to 로, once 면 sync.OnceValue 로 선언한 변수를 부른 값의 M 도 to 로 이어진 확정 연결.
    let linked = |to: Option<&str>, once: bool| -> Vec<Edge> {
        let mut edges = vec![edge("p/use.go", 6, "p/decl.go", "Mk"), edge("p/use.go", 7, "p/decl.go", "Once"), edge("q/q.go", 8, "p/decl.go", "Mk"), edge("q/q.go", 9, "p/decl.go", "Once")];
        for to in to {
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
    bench.check(&mut index, &[decl.clone()], "함수 타입에 적힌 결과의 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(u, true));
    fs::write(&decl, DECL.replace("*T", "(error, *T)")).unwrap();
    bench.check(&mut index, &[decl.clone()], "그 타입을 둘째 결과로 적음");
    assert_eq!(confirmed_edges(&index), linked(None, false));
    fs::write(&decl, DECL).unwrap();
    bench.check(&mut index, &[decl.clone()], "결과의 타입을 되돌림");
    assert_eq!(confirmed_edges(&index), first);
    // sync 가 표준 라이브러리의 패키지가 아니면 그 변수를 부른 값은 읽지 않는다. 다른 이름을 붙여 가져온 것도 읽지 않는다.
    fs::write(&decl, DECL.replace("\"sync\"", "\"example.com/m/sync\"")).unwrap();
    bench.check(&mut index, &[decl.clone()], "sync 를 다른 경로의 패키지로 바꿈");
    let mut other = linked(t, false);
    other.insert(0, edge("p/decl.go", 13, "sync/sync.go", "OnceValue"));
    assert_eq!(confirmed_edges(&index), other);
    fs::write(&decl, DECL.replace("\"sync\"", "s \"sync\"").replace("sync.OnceValue", "s.OnceValue")).unwrap();
    bench.check(&mut index, &[decl.clone()], "sync 를 다른 이름으로 가져옴");
    assert_eq!(confirmed_edges(&index), linked(t, false));
    fs::write(&decl, DECL).unwrap();
    bench.check(&mut index, &[decl.clone()], "import 를 되돌림");
    assert_eq!(confirmed_edges(&index), first);
}

/// Go 에서 대상의 타입을 호출한 자리에 적은 호출(타입 단언, 리터럴, 타입 스위치의 case, 변환, 타입 인자를 적은 호출이 돌려준 값)은 그 타입을 선언한 파일을 따른다.
/// 호출한 파일(use.go, q.go)은 고치지 않는다. 타입을 선언한 파일(t.go)과 값을 낸 함수를 선언한 파일(make.go)만 고쳐도 그 호출을 다시 가린다.
#[test]
fn go_의_호출한_자리에_적힌_타입을_거친_호출은_그_타입을_선언한_파일을_고치면_다시_가린다() {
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
    // T 라는 이름을 정의한 파일이 t, 타입을 적은 호출의 M 을 정의한 파일이 typed, 변환한 값의 M 을 정의한 파일이 converted, Make 가 돌려준 값의 M 을 정의한 파일이 made 일 때의 확정 연결.
    // 이름 없는 인터페이스의 값을 거친 호출(use.go 20줄)은 언제나 그 인터페이스에 적힌 메서드(19줄)다. 타입을 여럿 적은 case 의 호출(11줄)은 어느 때도 이어지지 않는다.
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

    // 타입을 선언한 파일에서 메서드의 이름을 바꾼다. 그 타입을 적은 호출이 모두 떨어진다.
    fs::write(&kind, KIND.replace("M()", "N()")).unwrap();
    bench.check(&mut index, &[kind.clone()], "타입을 선언한 파일에서 메서드의 이름을 바꿈");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", None, None, None));
    // 타입이 같은 이름의 함수가 된다. T(z) 는 이제 변환이 아니라 호출이고, 그 값은 함수가 돌려준 타입 U 다. T 를 타입으로 적은 호출은 이어지지 않는다.
    fs::write(&kind, "package p\n\nfunc T(z struct{}) *U { return nil }\n").unwrap();
    bench.check(&mut index, &[kind.clone()], "타입이 같은 이름의 함수가 됨");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", None, u, None));
    // 타입이 별칭이 된다. 걸음은 별칭이 가리키는 타입으로 간다. 별칭은 자기 이름을 돌려준다고 적지 않아 변환한 값의 호출은 이어지지 않는다.
    fs::write(&kind, "package p\n\ntype T = U\n").unwrap();
    bench.check(&mut index, &[kind.clone()], "타입이 별칭이 됨");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", u, None, u));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "타입을 되돌림");
    assert_eq!(confirmed_edges(&index), first);

    // 타입 인자를 적어 부른 함수가 돌려주는 타입을 바꾼다. 그 값을 거친 호출만 다시 가려진다.
    fs::write(&make, MAKE.replace("*T", "*U")).unwrap();
    bench.check(&mut index, &[make.clone()], "타입 인자를 적어 부른 함수가 돌려주는 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", t, t, u));
    fs::write(&make, MAKE.replace("[K any](k K)", "[T any](k T)")).unwrap();
    bench.check(&mut index, &[make.clone()], "그 함수의 타입 매개변수가 반환 타입의 이름을 가림");
    assert_eq!(confirmed_edges(&index), linked("p/t.go", t, t, None));
    fs::write(&make, MAKE).unwrap();
    bench.check(&mut index, &[make], "그 함수를 되돌림");
    assert_eq!(confirmed_edges(&index), first);

    // 타입을 같은 패키지의 다른 파일로 옮긴다.
    let moved = bench.write("p/t_moved.go", KIND);
    fs::write(&kind, "package p\n").unwrap();
    bench.check(&mut index, &[kind, moved], "타입을 같은 패키지의 다른 파일로 옮김");
    let there = Some("p/t_moved.go");
    assert_eq!(confirmed_edges(&index), linked("p/t_moved.go", there, there, there));
}

/// Go 에서 필드를 거친 호출은 그 필드에 적힌 타입을, 끼워 넣은 타입의 메서드를 부른 호출은 그 타입을, 패키지 맨 바깥의 변수를 거친 호출은 그 변수에 적힌 타입을 따른다.
/// 그 타입을 적은 파일(s.go, vars.go)만 고쳐도 같은 패키지의 다른 파일(use.go, call.go)과 다른 패키지의 파일(q.go)의 호출을 다시 가린다.
/// 바깥 타입에 단 메서드는 같은 패키지의 어느 파일에 적어도 끼워 넣은 타입의 같은 이름 메서드를 가린다.
#[test]
fn go_의_필드와_끼워_넣은_타입과_패키지_변수를_거친_호출은_그_타입을_적은_파일을_고치면_다시_가린다() {
    const KIND: &str = "package p\n\ntype S struct {\n\tF *T\n\tBase\n}\n";
    const HELD: &str = "package p\n\nvar Held T\n";
    const OUTER: &str = "package p\n\nfunc (s *S) Own() {}\n";
    let mut bench = Bench::new("go-fields");
    bench.write("go.mod", "module example.com/m\n");
    let kind = bench.write("p/s.go", KIND);
    bench.write("p/t.go", "package p\n\ntype T struct{}\n\nfunc (t *T) M() {}\n");
    bench.write("p/u.go", "package p\n\ntype U struct{}\n\nfunc (u *U) M() {}\n");
    // 끼워 넣은 타입도 같은 이름의 필드(F)를 적었다. 바깥 타입의 F 가 가린다. 바깥의 F 가 타입을 읽지 못하는 꼴이어도 이 필드로 넘어가지 않는다.
    bench.write("p/base.go", "package p\n\ntype Base struct {\n\tF *U\n}\n\nfunc (b *Base) Own() {}\n");
    bench.write("p/other.go", "package p\n\ntype Other struct{}\n\nfunc (o *Other) Own() {}\n");
    bench.write("p/use.go", "package p\n\nfunc use(s *S) {\n\ts.F.M()\n\ts.Own()\n\ts.Base.Own()\n\tx := s.F\n\tx.M()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(s *p.S) {\n\ts.F.M()\n\ts.Own()\n\tp.Held.M()\n}\n");
    let held = bench.write("p/vars.go", HELD);
    bench.write("p/call.go", "package p\n\nfunc call() {\n\tHeld.M()\n}\n");
    // 변수의 이름을 이 파일이 묶었다. 매개변수나 지역 변수면 거기 적힌 타입을 따르고, import 에 붙인 이름이면 가져온 패키지의 것이라 같은 패키지의 변수로 찾지 않는다.
    bench.write("p/bound.go", "package p\n\nfunc bound(Held *U) {\n\tHeld.M()\n}\n\nfunc inner() {\n\tHeld := &U{}\n\tHeld.M()\n}\n");
    bench.write("p/imp.go", "package p\n\nimport Held \"example.com/m/q\"\n\nfunc imp() {\n\tHeld.M()\n}\n");
    // 같이 끼워 넣은 타입이 저장소 밖의 것이면 올라가지 않는다. 그 타입이 같은 깊이에서 같은 이름을 가졌는지 모른다. 끼워 넣은 타입의 이름을 적어 거친 호출은 잇는다.
    bench.write("p/w.go", "package p\n\nimport \"io\"\n\ntype W struct {\n\t*io.Reader\n\tBase\n}\n\nfunc useW(w *W) {\n\tw.Own()\n\tw.Base.Own()\n}\n");
    // 인터페이스에 끼워 넣은 인터페이스의 메서드.
    bench.write("p/i.go", "package p\n\ntype I interface {\n\tDo()\n}\n\ntype J interface {\n\tI\n}\n\nfunc useJ(j J) {\n\tj.Do()\n}\n");
    // 타입 매개변수 T 는 패키지의 T 가 아니다. 그 이름을 적은 필드와 끼워 넣은 것으로는 T 의 메서드에 닿지 않는다.
    bench.write("p/box.go", "package p\n\ntype Box[T any] struct {\n\tv T\n\tT\n}\n\nfunc useBox(b *Box[int]) {\n\tb.v.M()\n\tb.T.M()\n\tb.M()\n}\n");
    // 함수 안에서 선언한 구조체는 패키지의 같은 이름 구조체가 아니다. 그 타입의 값을 거친 호출은 잇지 않는다.
    bench.write("p/local.go", "package p\n\nfunc local() {\n\ttype S struct{ F *U }\n\tvar s S\n\ts.F.M()\n}\n");
    // 끼워 넣은 타입의 메서드 가운데 빌드에서 빠지는 파일에만 적은 것(Only)을 부른다. 그 파일이 생겨도 올라가 잇지 않는다.
    bench.write("p/only.go", "package p\n\nfunc only(s *S) {\n\ts.Only()\n}\n");
    let mut index = bench.open();
    // 필드 F 를 거친 M 을 정의한 파일이 m, S 의 값에서 부른 Own 을 정의한 파일이 own, 끼워 넣은 Base 의 이름을 거쳐 부른 Own 을 정의한 파일이 named, 변수 Held 를 거친 M 을 정의한 파일이 held 일 때의 확정 연결.
    let linked = |m: Option<&str>, own: Option<&str>, named: Option<&str>, held: Option<&str>| -> Vec<Edge> {
        let through = |sites: &[(&str, u64)], to: Option<&str>, name: &str| -> Vec<Edge> { to.into_iter().flat_map(|to| sites.iter().map(move |&(file, line)| edge(file, line, to, name))).collect() };
        let mut edges = vec![edge("p/bound.go", 4, "p/u.go", "M"), edge("p/bound.go", 9, "p/u.go", "M"), edge("p/w.go", 12, "p/base.go", "Own"), edge("p/i.go", 12, "p/i.go", "Do")];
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
    // 저장소 밖의 타입을 같이 끼워 넣은 구조체의 값에서 부른 호출(w.go 의 11줄)은 확정하지 않는다.
    assert_eq!(callers_of(&index, "Own", "p/base.go"), ["p/use.go:5 confirmed", "p/use.go:6 confirmed", "p/w.go:12 confirmed", "q/q.go:7 confirmed", "p/w.go:11 unconfirmed"]);

    // 필드에 적힌 타입을 바꾼다. 고친 것은 구조체를 정의한 파일뿐이다.
    fs::write(&kind, KIND.replace("F *T", "F *U")).unwrap();
    bench.check(&mut index, &[kind.clone()], "필드의 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(u, base, base, t));
    // 타입을 읽지 못하는 필드에서는 멈춘다. 끼워 넣은 타입의 같은 이름 필드(Base.F)로 넘어가 U 의 메서드로 잇지 않는다.
    fs::write(&kind, KIND.replace("F *T", "F []T")).unwrap();
    bench.check(&mut index, &[kind.clone()], "필드를 타입을 읽지 못하는 꼴로 바꿈");
    assert_eq!(confirmed_edges(&index), linked(None, base, base, t));
    // 바깥 타입에 그 필드가 없으면 끼워 넣은 타입의 필드다.
    fs::write(&kind, KIND.replace("\tF *T\n", "")).unwrap();
    bench.check(&mut index, &[kind.clone()], "필드를 지움");
    assert_eq!(confirmed_edges(&index), linked(u, base, base, t));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "필드를 되돌림");
    assert_eq!(confirmed_edges(&index), first);

    // 끼워 넣은 타입을 바꾼다. Base 라는 이름의 필드는 없어진다.
    fs::write(&kind, KIND.replace("\tBase\n", "\t*Other\n")).unwrap();
    bench.check(&mut index, &[kind.clone()], "끼워 넣은 타입을 바꿈");
    assert_eq!(confirmed_edges(&index), linked(t, other, None, t));
    // 둘을 끼워 넣었고 둘 다 Own 을 가졌다. 깊이가 같아 어느 쪽도 아니다. 이름을 적어 거친 호출은 그대로 잇는다.
    fs::write(&kind, KIND.replace("\tBase\n", "\tBase\n\tOther\n")).unwrap();
    bench.check(&mut index, &[kind.clone()], "타입을 하나 더 끼워 넣음");
    assert_eq!(confirmed_edges(&index), linked(t, None, base, t));
    // 둘 가운데 Own 을 가진 쪽이 하나뿐이면 그쪽이다.
    fs::write(&kind, KIND.replace("\tBase\n", "\tBase\n\tT\n")).unwrap();
    bench.check(&mut index, &[kind.clone()], "그 메서드가 없는 타입을 하나 더 끼워 넣음");
    assert_eq!(confirmed_edges(&index), first);
    // 같은 이름의 필드가 있으면 그 이름은 메서드가 아니라 함수를 담은 필드다. 끼워 넣은 타입의 메서드로 올라가지 않는다.
    fs::write(&kind, KIND.replace("\tBase\n", "\tBase\n\tOwn func()\n")).unwrap();
    bench.check(&mut index, &[kind.clone()], "메서드와 같은 이름의 함수 타입 필드를 적음");
    assert_eq!(confirmed_edges(&index), linked(t, None, base, t));
    fs::write(&kind, KIND).unwrap();
    bench.check(&mut index, &[kind.clone()], "구조체를 되돌림");
    assert_eq!(confirmed_edges(&index), first);

    // 바깥 타입에 같은 이름의 메서드를 다른 파일에 단다. 그 메서드가 끼워 넣은 타입의 메서드를 가린다. 호출한 파일도 구조체를 정의한 파일도 고치지 않았다.
    let outer = bench.write("p/outer.go", OUTER);
    bench.check(&mut index, &[outer.clone()], "바깥 타입의 메서드를 다른 파일에 적음");
    assert_eq!(confirmed_edges(&index), linked(t, Some("p/outer.go"), base, t));
    // 그 메서드를 두 파일이 적었으면 어느 쪽으로도 잇지 않는다. 끼워 넣은 타입으로 올라가지도 않는다.
    let twin = bench.write("p/outer_too.go", &format!("//go:build !tiny\n\n{OUTER}"));
    bench.check(&mut index, &[twin.clone()], "같은 메서드를 적은 파일을 더함");
    assert_eq!(confirmed_edges(&index), linked(t, None, base, t));
    fs::remove_file(&twin).unwrap();
    fs::remove_file(&outer).unwrap();
    bench.check(&mut index, &[twin, outer.clone()], "바깥 타입의 메서드를 지움");
    assert_eq!(confirmed_edges(&index), first);
    // 빌드에서 빠지는 파일이 적은 메서드는 가리지 않는다. 연결이 움직이지 않는다. 그 파일이 끼워 넣은 타입에 단 메서드(Only)로 올라가 잇지도 않는다.
    let aside = bench.write("p/outer_windows.go", &format!("{OUTER}\nfunc (b *Base) Only() {{}}\n"));
    bench.check(&mut index, &[aside.clone()], "바깥 타입의 메서드를 빌드에서 빠지는 파일에 적음");
    assert_eq!(confirmed_edges(&index), first);
    assert_eq!(callers_of(&index, "Only", "p/outer_windows.go"), ["p/only.go:4 unconfirmed"]);
    fs::write(&aside, format!("//go:build ignore\n\n{OUTER}\nfunc (b *Base) Only() {{}}\n")).unwrap();
    bench.check(&mut index, &[aside.clone()], "그 파일에 빌드 줄도 적음");
    assert_eq!(confirmed_edges(&index), first);
    fs::remove_file(&aside).unwrap();
    bench.check(&mut index, &[aside], "그 파일을 지움");
    assert_eq!(confirmed_edges(&index), first);

    // 변수에 적힌 타입을 바꾼다. 고친 것은 변수를 선언한 파일뿐이다. 값에 적힌 타입도 읽는다.
    for (written, to) in [("var Held U", u), ("var Held = &U{}", u), ("var Held = new(T)", t), ("var Held = U{}", u), ("var Held []T", None), ("var Held = make()", None)] {
        fs::write(&held, HELD.replace("var Held T", written)).unwrap();
        bench.check(&mut index, &[held.clone()], &format!("변수를 {written} 로 선언함"));
        assert_eq!(confirmed_edges(&index), linked(t, base, base, to), "{written}");
    }
    // 변수를 같은 패키지의 다른 파일로 옮긴다.
    let moved = bench.repo.join("p/vars_moved.go");
    fs::write(&held, "package p\n").unwrap();
    fs::write(&moved, HELD).unwrap();
    bench.check(&mut index, &[held.clone(), moved.clone()], "변수를 같은 패키지의 다른 파일로 옮김");
    assert_eq!(confirmed_edges(&index), first);
    // 두 파일이 선언한 변수는 어느 쪽으로도 찾지 않는다. 한쪽을 지우면 남은 쪽의 타입을 따른다.
    fs::write(&held, HELD.replace("var Held T", "var Held U")).unwrap();
    bench.check(&mut index, &[held.clone()], "같은 변수를 다른 타입으로 한 번 더 선언함");
    assert_eq!(confirmed_edges(&index), linked(t, base, base, None));
    assert_eq!(callers_of(&index, "M", "p/u.go"), ["p/bound.go:4 confirmed", "p/bound.go:9 confirmed", "p/box.go:9 unconfirmed", "p/box.go:10 unconfirmed", "p/box.go:11 unconfirmed", "p/call.go:4 unconfirmed", "p/imp.go:6 unconfirmed", "p/local.go:6 unconfirmed", "q/q.go:8 unconfirmed"]);
    fs::remove_file(&moved).unwrap();
    bench.check(&mut index, &[moved.clone()], "먼저 선언한 쪽을 지움");
    assert_eq!(confirmed_edges(&index), linked(t, base, base, u));
    // 빌드에서 빠지는 파일이 선언한 변수는 다른 파일에 보이지 않는다.
    let named = bench.repo.join("p/vars_windows.go");
    fs::rename(&held, &named).unwrap();
    bench.check(&mut index, &[held.clone(), named.clone()], "변수를 선언한 파일 이름의 끝에 다른 운영체제를 적음");
    assert_eq!(confirmed_edges(&index), linked(t, base, base, None));
    fs::remove_file(&named).unwrap();
    fs::write(&held, HELD).unwrap();
    bench.check(&mut index, &[named, held], "변수를 되돌림");
    assert_eq!(confirmed_edges(&index), first);
}

/// 끼워 넣은 타입이 둘 이상인 구조체의 값에서 부른 메서드는 깊이가 가장 얕은 곳에 꼭 하나 있을 때만 잇는다(Go 의 선택 식 규칙).
/// 답을 바꾸는 닮은 꼴마다 그 타입을 적은 파일만 고치고, 반영한 색인이 다시 색인한 것과 같은지와 확정 연결이 그 하나이거나 없는지를 본다. 호출한 파일은 한 번도 고치지 않는다.
#[test]
fn go_의_끼워_넣은_타입이_여럿이면_깊이가_가장_얕은_곳에_하나뿐인_메서드로_잇는다() {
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
    // B 의 메서드를 적는 파일. 어느 파일도 이 파일에서 이름을 찾지 않는다. 호출한 파일이 가져온 것은 p 고, p 가 r 에서 찾은 B 는 r/b.go 의 것이다.
    let (more, aside) = (bench.repo.join("r/b_more.go"), bench.repo.join("r/b_windows.go"));
    let mut index = bench.open();
    // 호출한 파일의 다섯 호출이 닿는 정의의 파일: s.M(), s.Get(), 그 값의 Do(), 필드 F 를 거친 Do(), s.Only().
    let linked = |m: Option<&str>, get: Option<&str>, after: Option<&str>, field: Option<&str>, only: Option<&str>| -> Vec<Edge> {
        let mut edges: Vec<Edge> = [(6, m, "M"), (7, get, "Get"), (7, after, "Do"), (8, field, "Do"), (9, only, "Only")].into_iter().filter_map(|(line, to, name)| Some(edge("q/use.go", line, to?, name))).collect();
        edges.sort();
        edges
    };
    let (pa, deep, t, u, rb, pi) = (Some("p/a.go"), Some("p/deep.go"), Some("p/t.go"), Some("r/u.go"), Some("r/b_more.go"), Some("p/i.go"));
    let (first, none) = (linked(pa, pa, t, t, None), linked(None, None, None, None, None));
    // M, Get, F 는 A 에만 있다. 끼워 넣은 것이 둘이어도 깊이 1 에 하나뿐이다.
    assert_eq!(confirmed_edges(&index), first);
    let only_a = "package p\n\ntype S struct {\n\tA\n}\n";
    let nested = "package p\n\ntype A struct {\n\tDeep\n}\n";
    let both = "package r\n\nfunc (b *B) M() {}\n\nfunc (b *B) Get() *U { return nil }\n";
    let held = "package r\n\ntype B struct {\n\tF *U\n}\n";
    let (twice, also) = (FACES.replace("\tJ\n", "\tJ\n\tK\n"), format!("{A}\nfunc (a *A) Only() {{}}\n"));
    let outside = "package p\n\nimport (\n\t\"io\"\n\n\t\"example.com/m/r\"\n)\n\ntype S struct {\n\tA\n\tr.B\n\tio.Reader\n}\n";
    // (고칠 파일과 내용. 내용이 없으면 지운다, 무엇을 했나, 그 뒤의 확정 연결)
    let turns: Vec<(Vec<(&PathBuf, Option<&str>)>, &str, Vec<Edge>)> = vec![
        // 같은 깊이의 두 타입이 같은 이름을 가지면 어느 쪽도 아니다.
        (vec![(&more, Some("package r\n\nfunc (b *B) M() {}\n"))], "다른 끼워 넣은 타입에 같은 메서드를, 아무도 이름을 찾지 않는 파일에 적음", linked(None, pa, t, t, None)),
        (vec![(&kind, Some(only_a))], "끼워 넣은 타입을 하나로 줄임", first.clone()),
        (vec![(&kind, Some(S))], "다시 둘을 끼워 넣음", linked(None, pa, t, t, None)),
        // 타입을 정의한 파일에 적어도 같다. 다른 파일에 적은 메서드가 끼어 정의 둘에 닿은 호출을 빼는 규칙과 따로 걸린다.
        (vec![(&more, None), (&b, Some("package r\n\ntype B struct{}\n\nfunc (b *B) M() {}\n"))], "그 메서드를 타입을 정의한 파일로 옮김", linked(None, pa, t, t, None)),
        // 값을 돌려주는 메서드가 둘이면 그 값의 메서드도 잇지 않는다. 한쪽이 돌려준 타입을 따라가면 안 된다.
        (vec![(&b, Some(B)), (&more, Some("package r\n\nfunc (b *B) Get() *U { return nil }\n"))], "값을 돌려주는 메서드를 다른 끼워 넣은 타입에도 적음", linked(pa, None, None, t, None)),
        (vec![(&more, None), (&b, Some(held))], "같은 이름의 필드를 다른 끼워 넣은 타입에도 적음", linked(pa, pa, t, None, None)),
        (vec![(&b, Some(B))], "그 필드를 지움", first.clone()),
        // 한 겹 더 깊은 곳에만 있으면 거기다. 더 얕은 곳에 같은 이름이 생기면 그쪽이다.
        (vec![(&a, Some(nested))], "메서드와 필드를 끼워 넣은 타입이 끼워 넣은 타입으로 옮김", linked(deep, deep, t, t, None)),
        (vec![(&more, Some(both))], "더 얕은 타입에 같은 메서드를 적음", linked(rb, rb, u, t, None)),
        (vec![(&b, Some(held))], "더 얕은 타입에 같은 필드를 적음", linked(rb, rb, u, u, None)),
        // 더 얕은 곳의 같은 이름이 함수 타입 필드면 그 이름은 메서드가 아니다.
        (vec![(&more, None), (&b, Some("package r\n\ntype B struct {\n\tM   func()\n\tGet func() *U\n}\n"))], "더 얕은 타입에 같은 이름의 함수 타입 필드를 적음", linked(None, None, None, t, None)),
        (vec![(&b, Some(B)), (&kind, Some("package p\n\nimport \"example.com/m/r\"\n\ntype S struct {\n\tA\n\tr.B\n\tM func()\n}\n"))], "바깥 구조체에 같은 이름의 함수 타입 필드를 적음", linked(None, deep, t, t, None)),
        // 읽지 못한 타입이 더 얕은 곳이나 같은 깊이에 있으면 어느 것도 아니다. 그 타입이 그 이름을 가졌는지 모른다. 더 깊은 곳에 있으면 상관없다.
        (vec![(&kind, Some(outside))], "저장소 밖의 타입을 더 얕은 깊이에 끼워 넣음", none.clone()),
        (vec![(&a, Some(A))], "메서드를 저장소 밖의 타입과 같은 깊이로 올림", none.clone()),
        (vec![(&kind, Some(S)), (&b, Some("package r\n\nimport \"io\"\n\ntype B struct {\n\tio.Reader\n}\n"))], "저장소 밖의 타입을 더 깊은 곳으로 옮김", first.clone()),
        // 구조체에 붙인 이름과 별칭은 밑 타입의 필드와 끼워 넣은 타입을 그대로 가진다. 그것은 읽지 않으므로 읽지 못한 타입이다. 메서드밖에 가질 수 없는 꼴은 읽은 것이다.
        (vec![(&b, Some("package r\n\ntype B Hidden\n\ntype Hidden struct {\n\tM func()\n}\n"))], "끼워 넣은 타입을 다른 구조체에 붙인 이름으로 바꿈", none.clone()),
        (vec![(&b, Some("package r\n\ntype B = Hidden\n\ntype Hidden struct {\n\tM func()\n}\n"))], "끼워 넣은 타입을 별칭으로 바꿈", none.clone()),
        (vec![(&b, Some("package r\n\ntype B []int\n"))], "끼워 넣은 타입을 슬라이스에 붙인 이름으로 바꿈", first.clone()),
        // 한 깊이에서 두 길로 닿은 타입의 것은 둘이다.
        (vec![(&b, Some(B)), (&a, Some("package p\n\ntype A struct {\n\t*Deep\n}\n")), (&kind, Some("package p\n\ntype S struct {\n\tA\n\tC\n}\n"))], "두 타입이 같은 타입을 끼워 넣음", none.clone()),
        // 서로 끼워 넣은 타입에서도 끝난다. 더 얕은 곳에서 이미 본 타입은 다시 보지 않는다.
        (vec![(&kind, Some(S)), (&a, Some("package p\n\ntype A struct {\n\t*S\n\tDeep\n}\n"))], "끼워 넣은 타입이 바깥 구조체를 끼워 넣음", linked(deep, deep, t, t, None)),
        // 끼워 넣은 인터페이스의 메서드는 그 인터페이스가 끼워 넣은 인터페이스의 것까지 같은 깊이다. 그 안에서 둘이 가졌거나 다른 끼워 넣은 타입도 가졌으면 어느 것도 아니다.
        (vec![(&a, Some(A)), (&kind, Some("package p\n\nimport \"example.com/m/r\"\n\ntype S struct {\n\tA\n\tr.B\n\tI\n}\n"))], "인터페이스를 같이 끼워 넣음", linked(pa, pa, t, t, pi)),
        (vec![(&faces, Some(&twice))], "그 인터페이스가 같은 메서드를 가진 인터페이스를 하나 더 끼워 넣음", first.clone()),
        (vec![(&faces, Some(FACES)), (&a, Some(&also))], "인터페이스의 메서드를 다른 끼워 넣은 타입에도 적음", first.clone()),
        // 빌드에서 빠지는 파일이 적은 메서드는 세지 않는다.
        (vec![(&a, Some(A)), (&kind, Some(S)), (&aside, Some("package r\n\nfunc (b *B) M() {}\n"))], "다른 끼워 넣은 타입의 같은 메서드를 빌드에서 빠지는 파일에 적음", first.clone()),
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

/// Go 에서 별칭 이름으로 적은 메서드(`type TA = U` 뒤의 `func (TA) M()`)는 별칭이 가리키는 타입의 메서드다. U 의 값에서 부른 M 은 U 가 끼워 넣은 타입의 M 이 아니라 그 메서드다.
/// 타입(t.go, v.go), 별칭(alias.go), 메서드(meth.go)가 저마다 다른 파일에 있다. 호출한 파일(cu.go, cv.go, q.go)은 별칭도 메서드를 적은 파일도 이름으로 찾지 않는다.
/// 별칭을 적은 파일만 고쳐도 그 호출들을 다시 가린다.
#[test]
fn go_의_별칭_이름으로_적은_메서드는_별칭이_가리키는_타입의_메서드다() {
    const KIND: &str = "package p\n\ntype Base struct{}\n\nfunc (Base) M() {}\n\nfunc (Base) Own() {}\n\ntype U struct {\n\tBase\n}\n";
    const ALIAS: &str = "package p\n\ntype TA = U\n";
    const METH: &str = "package p\n\nfunc (TA) M() {}\n";
    const EMPTY: &str = "package p\n";
    let mut bench = Bench::new("go-alias");
    bench.write("go.mod", "module example.com/m\n");
    let (kind, alias, meth) = (bench.write("p/t.go", KIND), bench.write("p/alias.go", ALIAS), bench.write("p/meth.go", METH));
    bench.write("p/v.go", "package p\n\ntype V struct {\n\tBase\n}\n\ntype X struct{}\n");
    // W 는 U 하나를, W2 는 둘을 끼워 넣는다. 둘을 끼워 넣은 타입에서는 깊이가 가장 얕은 것을 따로 고른다(`query.rs` 의 `shallowest`).
    bench.write("p/cu.go", "package p\n\ntype W struct {\n\tU\n}\n\ntype W2 struct {\n\tU\n\tX\n}\n\nfunc cu(u U, w W, w2 W2) {\n\tu.M()\n\tw.M()\n\tu.Own()\n\tw2.M()\n\tw2.Own()\n}\n");
    bench.write("p/cv.go", "package p\n\nfunc cv(v V) {\n\tv.M()\n}\n");
    bench.write("p/ca.go", "package p\n\nfunc ca(a TA) {\n\ta.M()\n\ta.Own()\n}\n");
    bench.write("q/q.go", "package q\n\nimport \"example.com/m/p\"\n\nfunc Q(u p.U, v *p.V) {\n\tu.M()\n\tv.M()\n}\n");
    let aside = bench.repo.join("p/alias_windows.go");
    let mut index = bench.open();
    // U 의 값(과 U 를 끼워 넣은 W, W2 의 값), V 의 값, 별칭 TA 의 값에서 부른 M 을 정의한 파일과, U 의 값(과 W2 의 값)과 TA 의 값에서 부른 Own 을 정의한 파일.
    let linked = |u: Option<&str>, v: Option<&str>, a: Option<&str>, own: (Option<&str>, Option<&str>)| -> Vec<Edge> {
        let m = [("p/cu.go", 13, u), ("p/cu.go", 14, u), ("p/cu.go", 16, u), ("q/q.go", 6, u), ("p/cv.go", 4, v), ("q/q.go", 7, v), ("p/ca.go", 4, a)];
        let mut edges: Vec<Edge> = m.into_iter().filter_map(|(file, line, to)| Some(edge(file, line, to?, "M"))).collect();
        edges.extend([("p/cu.go", 15, own.0), ("p/cu.go", 17, own.0), ("p/ca.go", 5, own.1)].into_iter().filter_map(|(file, line, to)| Some(edge(file, line, to?, "Own"))));
        edges.sort();
        edges
    };
    let (t, by, at) = (Some("p/t.go"), Some("p/meth.go"), Some("p/alias.go"));
    let first = linked(by, t, by, (t, t));
    // 별칭이 없을 때다. 별칭 이름으로 적은 메서드는 어느 타입의 것도 아니다.
    let gone = linked(t, t, None, (t, None));
    assert_eq!(confirmed_edges(&index), first);
    let on_kind = "package p\n\nfunc (U) M() {}\n";
    let (held, held_on_kind) = (format!("{ALIAS}\nfunc (TA) M() {{}}\n"), format!("{ALIAS}\nfunc (U) M() {{}}\n"));
    let with_alias = format!("{KIND}\ntype TA = U\n");
    // (고칠 파일과 내용. 내용이 없으면 지운다, 무엇을 했나, 그 뒤의 확정 연결)
    let turns: Vec<(Vec<(&PathBuf, Option<&str>)>, &str, Vec<Edge>)> = vec![
        (vec![(&alias, Some(EMPTY))], "별칭을 지움", gone.clone()),
        (vec![(&alias, Some(ALIAS))], "별칭을 다시 적음", first.clone()),
        (vec![(&alias, Some("package p\n\ntype TA = V\n"))], "별칭이 다른 파일의 타입을 가리킴", linked(t, by, by, (t, t))),
        (vec![(&alias, Some("package p\n\ntype (\n\tTA = *U\n)\n"))], "별칭이 포인터를 가리킴", first.clone()),
        // 별칭에 붙인 별칭으로 적은 메서드는 별칭을 적은 파일의 것만 찾는다. 그 밖의 파일에 적은 것(meth.go)은 찾지 않으므로 그 타입에는 모르는 메서드가 있다. 끼워 넣은 타입으로도 올라가지 않는다.
        (vec![(&alias, Some("package p\n\ntype TA = TB\n\ntype TB = U\n"))], "별칭에 별칭을 붙임", linked(None, t, by, (None, None))),
        (vec![(&alias, Some("package p\n\ntype TA = TB\n\ntype TB = U\n\nfunc (TA) Own() {}\n")), (&meth, Some(EMPTY))], "별칭에 붙인 별칭으로 그 파일에 다른 메서드를 적음", linked(None, t, None, (at, at))),
        (vec![(&alias, Some(ALIAS)), (&meth, Some(METH))], "별칭 하나로 되돌림", first.clone()),
        // 메서드를 타입의 이름으로 적어도, 별칭을 적은 파일에 적어도 같은 메서드다.
        (vec![(&meth, Some(on_kind))], "메서드를 타입의 이름으로 옮겨 적음", first.clone()),
        (vec![(&meth, Some(EMPTY)), (&alias, Some(&held))], "메서드를 별칭을 적은 파일로 옮김", linked(at, t, at, (t, t))),
        (vec![(&alias, Some(&held_on_kind))], "그 파일에서 메서드를 타입의 이름으로 옮겨 적음", linked(at, t, at, (t, t))),
        (vec![(&alias, Some(ALIAS))], "메서드를 지움", linked(t, t, t, (t, t))),
        (vec![(&meth, Some(METH))], "별칭 이름으로 적은 메서드를 다른 파일에 다시 적음", first.clone()),
        // 별칭을 타입을 정의한 파일로 옮기거나 파일째 지운다. 빌드에서 빠지는 파일의 별칭은 없는 것이다.
        (vec![(&alias, None), (&kind, Some(&with_alias))], "별칭을 타입을 정의한 파일로 옮김", first.clone()),
        (vec![(&kind, Some(KIND)), (&aside, Some(ALIAS))], "별칭을 빌드에서 빠지는 파일로 옮김", gone.clone()),
        (vec![(&aside, None), (&alias, Some(ALIAS))], "별칭을 빌드에 드는 파일로 되돌림", first.clone()),
        (vec![(&alias, None)], "별칭을 적은 파일을 지움", gone.clone()),
        (vec![(&alias, Some(ALIAS)), (&meth, None)], "별칭을 다시 적고 메서드를 적은 파일을 지움", linked(t, t, t, (t, t))),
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

/// 씨앗이 같으면 같은 수를 내는 난수.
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
/// Go 파일에 적는 이름. 대문자로 시작하는 이름만 다른 패키지에서 보인다.
const GO_NAMES: [&str; 4] = ["Alpha", "Beta", "gamma", "delta"];
/// Go 파일에서 값의 타입을 거친 호출에 쓰는 타입과 메서드의 이름. 다른 이름과 겹치지 않아서, 이 이름의 타입과 메서드와 호출은 `content_go` 가 한 줄에 하나씩 적는 꼴로만 생긴다.
const GO_TYPES: [&str; 2] = ["T0", "T1"];
const GO_METHODS: [&str; 2] = ["M0", "M1"];
/// 첫 결과의 타입을 적는 Go 의 함수와 메서드의 이름. 이것도 `content_go` 가 한 줄에 하나씩 적는 꼴로만 생긴다. 그 값을 받은 변수나 그 값을 바로 거쳐 메서드를 부른다.
const GO_FUNCS: [&str; 2] = ["F0", "F1"];
const GO_GIVERS: [&str; 2] = ["R0", "R1"];
/// 필드를 적고 타입을 끼워 넣는 구조체와 인터페이스의 이름, 패키지 맨 바깥에 선언하는 변수의 이름. 이것도 `content_go` 가 한 줄에 하나씩 적는 꼴로만 생긴다.
/// 변수 하나는 소문자로 시작해 다른 패키지에서 보이지 않는다.
const GO_STRUCTS: [&str; 2] = ["S0", "S1"];
const GO_FACES: [&str; 2] = ["J0", "J1"];
const GO_VARS: [&str; 2] = ["G0", "g1"];
/// 겨눈 수정이 반환 타입 자리에 바꿔 적는 이름. 어느 파일도 정의하지 않는다.
const RETURNED: [&str; 4] = ["C", "K", "alpha", "beta"];
/// 아무렇게나 고치는 시험이 쓰는 파일 이름. 처음에는 앞의 넷만 둔다.
const STEMS: [&str; 6] = ["m0", "m1", "m2", "m3", "m4", "m5"];
/// Go 는 이름의 끝에 운영체제를 적은 파일을 섞는다. 색인이 읽는 빌드(linux/amd64, cgo 끔)는 `_windows` 를 엮지 않고 `_linux` 를 엮는다.
const GO_STEMS: [&str; 6] = ["m0", "m1", "m2", "m3", "m4_windows", "m5_linux"];
/// Go 파일 맨 위에 적는 빌드 줄과, 색인이 읽는 빌드가 그 파일을 엮지 않는지. Go 의 규칙으로 손으로 적은 답이다. `set_aside` 가 엔진을 거치지 않고 이 답을 쓴다.
const GO_BUILDS: [(&str, bool); 8] = [
    ("//go:build windows\n\n", true),
    ("//go:build linux && !cgo\n\n", false),
    ("//go:build !linux || (darwin && amd64)\n\n", true),
    ("// +build windows darwin\n// +build amd64\n\n", true),
    ("// +build linux,amd64 windows\n\n", false),
    // 식을 적은 줄이 있으면 옛 줄은 읽지 않는다.
    ("//go:build linux\n// +build windows\n\n", false),
    // 뒤에 빈 줄이 없는 옛 줄과 블록 주석 안의 줄은 빌드 줄이 아니다.
    ("// +build windows\n", false),
    ("/*\n//go:build windows\n*/\n", false),
];

/// 색인이 읽는 빌드가 엮지 않는 Go 파일이면 그 까닭. 엔진이 적은 줄을 믿지 않고 경로와 내용에서 다시 구한다.
/// 시험이 만드는 꼴만 읽는다: 이름의 끝(`GO_STEMS`), 파일 맨 위의 빌드 줄(`GO_BUILDS`. `tinker_go` 가 그 앞에 주석 줄을 붙일 수 있다), `import "C"` 한 줄.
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

/// 파일 하나의 내용을 아무렇게나 만든다. 다른 파일을 상대 경로와 별칭으로 가져오고, 다시 내보내고, 이름만으로도 통째로 가져온 이름을 거쳐서도 부른다.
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
        // 셋에 하나는 메서드와 타입을 적은 속성을 둔 클래스다. 그 타입을 적은 대상을 거쳐 부른 호출이 다른 파일의 멤버로 이어진다.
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
    // 타입을 따라가는 걸음이 다른 파일로 넘어가는 꼴을 파일마다 넣는다. 난수로만 맞추면 그런 연결이 거의 생기지 않는다.
    // 클래스 C, 타입을 적은 변수 k, 반환 타입을 적은 maker, 첫 인자의 타입을 돌려주는 same 을 넷에 셋꼴로 내보내고, 다른 파일의 그것들을 가져와 거쳐 부른다.
    // 적힌 타입(typed 줄, 호출의 via 와 field), 반환 타입(symbol 의 returns), 함수가 돌려준 값을 거친 호출(call 의 value)이 모두 든다.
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
    let base = dice.pick(&kinds);
    lines.push(format!(
        "export class K extends {base} {{ x: C9; y: () => C9; go(a: C9) {{ this.x.{}(); a.{}(); super.{}(); this.{}(); new C9().{}(); this.y().{}(); C9.{}(); same9(a).{}(); }} }}",
        name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    lines.push(format!(
        "export async function chain() {{ k9.{}(); mk9().{}(); const v = mk9(); v.{}(); same9(new C9()).{}(); (await mk9()).{}().{}(); maker().{}(); }}",
        name(dice), name(dice), name(dice), name(dice), name(dice), name(dice), name(dice)
    ));
    lines.join("\n") + "\n"
}

/// 본문만 고친다. 줄을 밀고, 내보내지 않는 함수를 더해 그 안에서 가져온 이름을 거쳐 부른다. 다른 파일이 이 파일에서 읽는 줄은 그대로다.
fn tinker(dice: &mut Dice, text: &str) -> String {
    let head = if dice.roll(2) == 0 { "// moved\n" } else { "" };
    let extra = dice.roll(1000);
    format!("{head}{text}function extra{extra}() {{ k9.{}(); mk9().{}(); new C9().{}(); }}\n", dice.pick(&NAMES), dice.pick(&NAMES), dice.pick(&NAMES))
}

/// Python 파일 하나의 내용을 아무렇게나 만든다. 절대 import 와 상대 import, 패키지에서 가져온 하위 모듈, 함수 안 import, 부모가 여럿인 클래스가 든다.
fn content_py(dice: &mut Dice) -> String {
    if dice.roll(20) == 0 {
        return "def broken(:\n".to_string();
    }
    let mut lines = Vec::new();
    let mut callable = Vec::new();
    let mut spaces = vec!["obj".to_string()];
    // 점 없이 적은 이름(m3)은 뿌리가 어디냐에 따라 달리 풀린다. pyproject.toml 이 있는 폴더가 뿌리다.
    let module = |dice: &mut Dice| match dice.roll(4) {
        0 => format!(".m{}", dice.roll(6)),
        1 => format!("..{}.m{}", dice.pick(&FOLDERS), dice.roll(6)),
        2 => format!("m{}", dice.roll(6)),
        _ => format!("{}.m{}", dice.pick(&FOLDERS), dice.roll(6)),
    };
    for n in 0..dice.roll(4) {
        let (name, from) = (*dice.pick(&NAMES), module(dice));
        match dice.roll(6) {
            0 => lines.push(format!("from {from} import {name}")),
            1 => lines.push(format!("from {from} import *")),
            2 => lines.push(format!("from {from} import {name} as {}", dice.pick(&NAMES))),
            3 => {
                // 패키지에서 가져온 이름이 하위 모듈이다.
                lines.push(format!("from {} import m{} as ns{n}", [".", "..", "a", "b", "c"][dice.roll(5)], dice.roll(6)));
                spaces.push(format!("ns{n}"));
            }
            4 => {
                // import a.m0 뒤에는 a.m0.f() 로 부른다.
                let dotted = format!("{}.m{}", dice.pick(&FOLDERS), dice.roll(6));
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
                // 함수 안에서 가져온 이름은 그 함수 안에서만 보인다.
                (_, 2) => body += &format!(" from {} import {} as inner; inner();", module(dice), dice.pick(&NAMES)),
                _ => body += &format!(" {}.{}();", dice.pick(&spaces), dice.pick(&NAMES)),
            }
        }
        lines.push(format!("def {name}():{body}"));
    }
    // 타입을 따라가는 걸음이 다른 파일로 넘어가는 꼴을 파일마다 넣는다. 부모가 여럿인 클래스, with 로 받은 이름, 처음 담은 값으로 타입을 아는 속성이 든다.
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
    lines.join("\n") + "\n"
}

/// 본문만 고친다. 줄을 밀고, 마지막 함수(chain)의 본문에 가져온 이름을 거쳐 부르는 줄을 더한다. Python 은 모듈에 적은 이름이 모두 내보내는 이름이라 함수를 더하지 않는다.
fn tinker_py(dice: &mut Dice, text: &str) -> String {
    let head = if dice.roll(2) == 0 { "# moved\n" } else { "" };
    format!("{head}{text}    k9.{}(); mk9().{}(); C9().{}()\n", dice.pick(&NAMES), dice.pick(&NAMES), dice.pick(&NAMES))
}

fn config_ts(dice: &mut Dice, repo: &Path) -> PathBuf {
    let config = repo.join("tsconfig.json");
    match dice.roll(3) {
        0 => drop(fs::remove_file(&config)),
        n => fs::write(&config, format!(r#"{{ "compilerOptions": {{ "paths": {{ "@lib/*": ["./{}/*"] }} }} }}"#, FOLDERS[n])).unwrap(),
    }
    config
}

/// 패키지 표시(__init__.py)와 프로젝트 표시(pyproject.toml)를 넣었다 뺐다 한다. 폴더가 패키지인지, 어디가 뿌리인지가 달라진다.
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

/// Go 파일 하나의 내용을 아무렇게나 만든다. import(그냥, 붙인 이름, 점, 밑줄), 함수, 메서드, 인터페이스, 맨 바깥의 변수와,
/// 이름만으로 부른 호출, 선택 식을 거친 호출, go 와 defer 뒤의 호출, 타입 인자를 적은 호출이 든다.
/// 선택 식의 대상은 어느 import 의 이름도 아닌 것(obj), import 에 붙인 이름(ns0), 가져온 폴더의 `package` 문의 이름일 수 있는 것(a, b), 이 파일 맨 바깥의 이름이다.
/// `package` 문의 이름은 한쪽(a)으로 쏠리게 고른다. 폴더의 파일들이 같은 이름을 적어야 그 폴더를 그 이름으로 가져올 수 있다. 시험 패키지(a_test)도 섞는다.
/// 이 파일 맨 바깥의 이름과 같은 이름의 매개변수, 짧은 선언, range 변수도 든다. 그 범위에서 그 이름을 부른 호출은 남지 않고, 범위 밖에서 부른 호출은 맨 바깥의 정의로 이어진다.
/// 빌드 줄(`GO_BUILDS`)과 `import "C"` 도 섞는다. 색인이 읽는 빌드에서 빠지는 파일은 맨 바깥의 이름을 내보내지 않고 다른 파일의 이름을 찾지도 않는다.
/// 값의 타입을 거친 호출도 든다. 타입(`GO_TYPES`)과 그 메서드(`GO_METHODS`)를 따로 적고, 리시버나 매개변수에 그 타입을 적어 메서드를 부른다. 타입, 메서드, 호출이 저마다 다른 파일에 놓일 수 있다.
/// 함수 안에서 타입을 적어 선언한 변수와, 첫 결과의 타입을 적은 함수(`GO_FUNCS`)와 메서드(`GO_GIVERS`)가 돌려준 값을 거친 호출도 든다. 값을 낸 정의, 그 타입, 그 타입의 메서드가 저마다 다른 파일에 놓일 수 있다.
/// 필드를 적고 타입을 끼워 넣은 구조체(`GO_STRUCTS`)와 인터페이스(`GO_FACES`), 패키지 맨 바깥의 변수(`GO_VARS`)를 거친 호출도 든다. 필드의 타입, 끼워 넣은 타입, 변수가 저마다 다른 파일이나 다른 패키지에 놓일 수 있다.
/// import 경로는 `config_go` 가 적는 모듈 경로와 맞물린다. 모듈 아래의 폴더, 모듈의 맨 위 패키지(저장소 폴더의 모듈이면 저장소 폴더다),
/// 안쪽 모듈이 된 폴더를 가리킨다. 다른 언어의 길로 풀면 저장소 안의 파일(side.d.ts)에 닿는 것도 섞는다. 그쪽은 풀리면 안 된다.
fn content_go(dice: &mut Dice) -> String {
    if dice.roll(20) == 0 {
        return "package p\n\nfunc broken( {\n".to_string();
    }
    // 빌드 줄과 C 는 곁가지 난수로 고른다. 여기서 주사위를 더 굴리면 같은 씨앗에서 그 뒤의 수정이 모두 달라진다.
    let mut side = Dice(dice.0 ^ 0x9E37_79B9_7F4A_7C15);
    // 여섯에 하나는 빌드 줄을 적는다. 그 가운데 셋은 색인이 읽는 빌드에서 빠지는 줄이다. 더 자주 적으면 정해 둔 씨앗에서 잇는 줄의 종류(`GO_ROWS`)를 다 만나지 못한다.
    let build = if side.roll(6) == 0 { side.pick(&GO_BUILDS).0 } else { "" };
    let mut lines = vec![format!("{build}package {}", dice.pick(&["a", "a", "a", "a", "a", "a", "b", "a_test"]))];
    // cgo 를 끈 빌드에서는 C 를 가져온 파일이 빠진다.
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
        // 넷에 하나는 이 파일 맨 바깥의 이름을 매개변수로 받는다.
        let taken = if dice.roll(4) == 0 { format!("{} func()", hidden(dice)) } else { String::new() };
        for _ in 0..dice.roll(6) {
            match dice.roll(9) {
                0 => body += &format!(" {}();", name(dice)),
                1 => body += &format!(" go {}();", name(dice)),
                2 => body += &format!(" defer {}.{}();", dice.pick(&spaces), name(dice)),
                3 => body += &format!(" {}[int]({}());", name(dice), name(dice)),
                4 => body += &format!(" inner := func() {{ {}() }}; inner();", name(dice)),
                // 블록 안에서만 가린다. 블록 밖에서 같은 이름을 부르면 맨 바깥의 정의다.
                5 => {
                    let (local, after) = (hidden(dice), name(dice));
                    body += &format!(" {{ {local} := obj.{}; {local}() }}; {after}();", name(dice));
                }
                6 => {
                    let local = hidden(dice);
                    body += &format!(" for _, {local} := range obj.{}() {{ {local}(); {}() }};", name(dice), name(dice));
                }
                // 이 파일 맨 바깥의 이름을 거친 호출. 대상이 묶인 이름이라 패키지에서 찾지 않는다.
                7 => body += &format!(" {}.{}();", hidden(dice), name(dice)),
                _ => body += &format!(" {}.{}();", dice.pick(&spaces), name(dice)),
            }
        }
        // 셋에 하나는 타입과 그 메서드다. 리시버는 값이거나 포인터다.
        match dice.roll(3) {
            0 => lines.push(format!("type {defining} struct{{}}\nfunc (t {}{defining}) {}({taken}) {{{body} }}", ["", "*"][dice.roll(2)], name(dice))),
            _ => lines.push(format!("func {defining}({taken}) {{{body} }}")),
        }
    }
    if dice.roll(3) == 0 {
        lines.push(format!("type I interface {{\n\t{}()\n\t{}() int\n}}", name(dice), name(dice)));
    }
    // 값의 타입을 거친 호출. 타입, 그 메서드, 리시버나 매개변수를 거쳐 그 메서드를 부르는 함수를 한 줄에 하나씩 적는다. `typed_go` 가 이 꼴을 소스에서 다시 읽는다.
    // 메서드는 타입을 정의하지 않은 파일에도 적는다. 같은 패키지의 다른 파일이 정의한 타입의 메서드가 된다. 엔진이 타입을 읽지 않는 꼴(슬라이스, 가변 매개변수, 타입 매개변수에 가린 이름)도 섞는다.
    // 이것도 곁가지 난수로 고른다.
    for n in 0..side.roll(7) {
        let (of, method, star) = (*side.pick(&GO_TYPES), *side.pick(&GO_METHODS), ["", "*"][side.roll(2)]);
        let line = match side.roll(12) {
            0 | 1 => format!("type {of} struct{{}}"),
            2..=4 => format!("func (r9 {star}{of}) {method}() {{}}"),
            5 | 6 => format!("func (r9 {star}{of}) U{n}() {{ r9.{method}() }}"),
            7 | 8 => format!("func u{n}(v9 {star}{of}) {{ v9.{method}() }}"),
            // 다른 패키지의 타입. 둘에 하나는 그 패키지를 이름을 붙여 가져온다. 위에서 고른 import 의 이름만 쓰면 타입까지 닿는 일이 드물다.
            9 | 10 => {
                let named = side.roll(2) == 0;
                if named {
                    lines.insert(1, format!("import t{n} \"example.com/x/{}\"", side.pick(&FOLDERS)));
                }
                format!("func u{n}(v9 {star}{}.{of}) {{ v9.{method}() }}", if named { format!("t{n}") } else { side.pick(&spaces).clone() })
            }
            _ => format!("func u{n}{} {{ v9.{method}() }}", [format!("(v9 []{of})"), format!("(v9 ...{of})"), format!("[{of} any](v9 {star}{of})")][side.roll(3)]),
        };
        lines.push(line);
    }
    // 함수 안에서 선언한 변수와 호출이 돌려준 값을 거친 호출. 첫 결과의 타입을 적은 함수와 메서드, 그 값을 받은 변수나 그 값을 바로 거쳐 메서드를 부르는 함수를 한 줄에 하나씩 적는다. 이 꼴도 `typed_go` 가 다시 읽는다.
    // 엔진이 값이나 타입을 읽지 않는 꼴(왼쪽의 둘째 이름, 슬라이스, 타입 매개변수에 가린 결과)과 적힌 타입이 값보다 앞서는 꼴(var v9 T = F())도 섞는다. 이것도 곁가지 난수로 고른다.
    // 이름은 앞의 것으로 쏠리게 고른다. 고르게 고르면 값을 낸 정의, 그 타입, 그 타입의 메서드가 서로 맞물리는 일이 드물다.
    let skewed = |side: &mut Dice, names: &[&'static str; 2]| names[(side.roll(4) == 0) as usize];
    for n in 0..side.roll(12) {
        let (of, to, star) = (skewed(&mut side, &GO_TYPES), skewed(&mut side, &GO_TYPES), ["", "*"][side.roll(2)]);
        let (maker, giver) = (skewed(&mut side, &GO_FUNCS), skewed(&mut side, &GO_GIVERS));
        // 넷에 하나는 값을 돌려주는 메서드를 부른다.
        let method = if side.roll(4) == 0 { skewed(&mut side, &GO_GIVERS) } else { skewed(&mut side, &GO_METHODS) };
        // 셋에 하나는 다른 패키지의 타입과 함수다. 그 가운데 반은 그 패키지를 이름을 붙여 가져온다.
        let through = match side.roll(6) {
            0 => {
                lines.insert(1, format!("import s{n} \"example.com/x/{}\"", side.pick(&FOLDERS)));
                format!("s{n}.")
            }
            1 => format!("{}.", side.pick(&spaces)),
            _ => String::new(),
        };
        // 결과를 적는 꼴. 하나, 여럿의 첫째, 이름 붙인 것, 다른 패키지의 타입, 읽지 않는 슬라이스다.
        let result = [format!("{star}{to}"), format!("{to}"), format!("({star}{to}, error)"), format!("(z9 {star}{to})"), format!("{star}{through}{to}"), format!("[]{to}")][side.roll(6)].clone();
        let line = match side.roll(14) {
            // 여덟에 하나는 타입 매개변수가 결과의 이름을 가린다.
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
    // 필드, 끼워 넣은 타입, 패키지 맨 바깥의 변수를 거친 호출. 구조체와 인터페이스, 거기 단 메서드, 변수, 그것들을 거쳐 메서드를 부르는 함수를 한 줄에 하나씩 적는다. 이 꼴도 `typed_go` 가 다시 읽는다.
    // 엔진이 타입을 읽지 않는 필드(슬라이스, 함수 타입, 타입 매개변수에 가린 이름), 끼워 넣은 타입이 둘인 구조체, 변수의 이름을 묶는 매개변수와 import 도 섞는다.
    // 셋째 난수로 고른다. 앞의 두 난수를 더 굴리면 같은 씨앗에서 앞의 줄들이 달라진다.
    // 섞는 값(8)은 정해 둔 씨앗의 150걸음이 이 줄들에서 나오는 종류(`GO_ROWS`)를 다 만나는 값으로 골랐다. 열여섯 값을 돌려 다 만난 것은 둘이었다.
    let mut more = Dice(dice.0 ^ 8);
    let wide: Vec<&str> = GO_TYPES.into_iter().chain(GO_STRUCTS).collect();
    // 이 파일이 이미 묶은 변수 이름. 한 파일은 한 이름을 한 번만 선언하거나 import 에 붙인다.
    let mut bound: Vec<&str> = Vec::new();
    // 가져오는 폴더는 처음부터 파일을 두는 두 폴더로 쏠리게 고른다.
    let near = ["a", "a", "b", "b", "c"];
    for n in 0..more.roll(12) {
        let (of, star) = (skewed(&mut more, &GO_STRUCTS), ["", "*"][more.roll(2)]);
        // 필드와 변수의 타입은 메서드를 단 타입으로 쏠리게 고른다. 구조체를 고르게 섞으면 필드를 거쳐 메서드까지 닿는 일이 드물다.
        let to = if more.roll(3) == 0 { *more.pick(&wide) } else { skewed(&mut more, &GO_TYPES) };
        let (method, held) = (skewed(&mut more, &GO_METHODS), skewed(&mut more, &GO_VARS));
        // 여섯에 하나는 다른 패키지의 것이다. 그 패키지를 이름을 붙여 가져온다.
        let through = if more.roll(6) == 0 {
            lines.insert(1, format!("import e{n} \"example.com/x/{}\"", more.pick(&near)));
            format!("e{n}.")
        } else {
            String::new()
        };
        // 둘에 하나는 방금 적은 타입이나 변수를 거쳐 부르는 함수와, 거기서 닿을 타입과 메서드를 같은 파일에 같이 적는다. 따로 고른 줄끼리는 타입, 필드, 메서드가 맞물리는 일이 드물다.
        // 닿을 타입은 다른 쪽 구조체(peer)다. 이 파일이 정의한 타입은 다른 파일이 같은 이름을 정의해도 이 파일의 것이다.
        let (paired, peer) = (more.roll(2) == 0, GO_STRUCTS[(of == GO_STRUCTS[0]) as usize]);
        let reached = |lines: &mut Vec<String>, of: &str| lines.extend([format!("type {of} struct {{ g9 []{to} }}"), format!("func (r9 {of}) {method}() {{}}")]);
        let line = match more.roll(23) {
            0..=3 => {
                // 여덟에 하나는 타입 매개변수가 필드와 끼워 넣은 타입의 이름을 가린다.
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
                // 첫 멤버가 필드면 그 필드를 거치고, 끼워 넣은 타입이면 그 타입의 메서드를 바로 부르거나 그 타입의 메서드가 돌려준 값을 거친다.
                // 끼워 넣었을 때 넷에 하나는 같은 이름의 함수 타입 필드를 같이 적는다. 그 필드가 끼워 넣은 타입의 메서드를 가린다.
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
                // 이름은 앞의 것으로, 끼워 넣는 인터페이스는 뒤의 것으로 쏠리게 고른다. 그래야 끼워 넣은 인터페이스의 메서드까지 올라가는 일이 생긴다.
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
                // 여섯에 하나는 매개변수가 변수의 이름을 묶는다. 넷에 하나는 인터페이스 타입이다.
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
                // 호출로 선언한 변수는 같은 파일에서만 따라간다. 그 꼴이면 부르는 함수를 늘 같이 적는다.
                let at = more.roll(7);
                if paired {
                    reached(&mut lines, of);
                }
                lines.extend((paired || at > 4).then(|| format!("func z{n}p() {{ {held}.{method}() }}")));
                declared[at].clone()
            }
            // 변수의 이름을 import 에 붙인다. 그 이름을 거친 호출은 가져온 패키지의 것이라 변수로 찾지 않는다.
            15 if !bound.contains(&held) => {
                bound.push(held);
                lines.insert(1, format!("import {held} \"example.com/x/{}\"", more.pick(&near)));
                format!("func z{n}() {{ {held}.{method}() }}")
            }
            _ => {
                // 여덟에 하나는 가져온 적이 없을 수도 있는 이름을 앞에 붙이고, 여덟에 셋은 다른 패키지를 이름을 붙여 가져와 그 패키지의 변수를 거친다.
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
    lines.join("\n") + "\n"
}

/// 값이 어디서 왔나. 적힌 타입이거나(엔진이 읽지 않는 꼴이면 None), 함수를 부른 값이거나(부른 그대로: `F0`, `s3.F0`),
/// 이 함수가 묶지 않은 이름이다(적은 그대로: `G0`, `e3.G0`). 그 이름은 패키지 맨 바깥의 변수일 수 있다.
#[derive(Clone)]
enum Origin {
    Written(Option<String>),
    Made(String),
    Held(String),
}

/// 값을 거친 호출 하나: (줄, 대상의 값이 출발한 곳, 거기서부터 차례로 거친 메서드와 필드, 부른 이름, 대상을 적은 꼴). 거친 것이 필드면 앞에 점을 붙여 적는다(`.f9`).
type Reached = (usize, Origin, Vec<String>, String, &'static str);

/// `content_go` 가 구조체나 인터페이스 타입의 값에서 메서드를 부른 꼴들. `Reached` 의 마지막 칸에 적는다.
const WIDE: [&str; 4] = ["on a struct or interface", "through a field", "by a name declared from a field", "after a method of a struct or interface"];

/// `typed_go` 가 파일 하나에서 읽은 것. 정의는 적힌 차례다.
#[derive(Default)]
struct Typed {
    /// 맨 바깥에 정의한 타입.
    types: HashSet<String>,
    /// 메서드의 (주인, 이름, 첫 결과에 적힌 타입).
    methods: Vec<(String, String, Option<String>)>,
    /// 맨 바깥에 정의한 함수(`GO_FUNCS`)의 (이름, 첫 결과에 적힌 타입).
    funcs: Vec<(String, Option<String>)>,
    calls: Vec<Reached>,
    /// 필드의 (주인, 이름, 적힌 타입, 조상인가). 끼워 넣은 타입은 그 타입의 마지막 이름으로 부르는 필드면서 조상이다.
    /// 인터페이스에 끼워 넣은 인터페이스와, 타입을 읽은 맨 바깥 변수에 적힌 타입은 이름이 빈 조상으로 적는다. 엔진이 변수의 타입을 그 변수의 조상으로 적는다.
    fields: Vec<(String, String, Option<String>, bool)>,
    /// 인터페이스로 정의한 타입. 끼워 넣은 것이 여럿이어도 모두 조상이다.
    faces: HashSet<String>,
    /// 맨 바깥에 선언한 변수(`GO_VARS`)의 (이름, 값이 온 곳).
    vars: Vec<(String, Origin)>,
    /// 가져온 패키지의 이름으로 보이는 것. import 에 붙인 이름이거나 경로의 마지막 마디다.
    named: HashSet<String>,
}

/// `content_go` 가 한 줄에 하나씩 적은, 값의 타입을 거친 호출의 재료를 소스에서 다시 읽는다. 엔진이 적은 줄은 읽지 않는다.
/// 구조체의 필드와 끼워 넣은 타입, 인터페이스에 끼워 넣은 인터페이스, 맨 바깥의 변수에 적힌 타입, import 에 붙인 이름도 읽는다.
/// 적힌 타입은 엔진이 읽기로 한 꼴만 남긴다. `*` 하나는 벗긴다. 슬라이스, 가변 매개변수, 타입 매개변수에 가린 이름은 타입이 없다.
/// 결과는 첫 결과만 읽는다. 함수 안의 문은 차례로 읽어 이름마다 그 값이 어디서 왔는지를 적어 둔다. 선언에 타입을 적었으면 값을 같이 적어도 그 타입이고, 왼쪽의 둘째 이름은 값을 받지 않는다.
fn typed_go(text: &str) -> Typed {
    let mut read = Typed::default();
    let called = |body: &str, by: &str| body.split_once(&format!("{{ {by}.")).and_then(|(_, rest)| rest.split_once("()")).map(|(member, _)| member.to_string());
    let named = |written: &str| {
        let of = written.strip_prefix('*').unwrap_or(written);
        (!of.is_empty() && !of.starts_with(['[', '.', '*'])).then(|| of.to_string())
    };
    // 다른 파일이 읽는 자리(결과, 필드, 맨 바깥의 변수)에 적은 슬라이스는 적힌 글자 그대로가 타입이다. 그 타입에는 메서드가 없고, 패키지에서 찾는 것은 원소의 이름이다.
    let wide = |written: &str| named(written).or_else(|| written.starts_with("[]").then(|| written.to_string()));
    // 매개변수 목록 뒤에 적힌 첫 결과의 타입.
    let given = |after: &str| after.split_once(" {").and_then(|(written, _)| wide(written.trim_start_matches('(').split([',', ')']).next().unwrap().trim_start_matches("z9 ")));
    for (at, line) in text.lines().enumerate() {
        if let Some(name) = line.strip_prefix("type ").and_then(|rest| rest.strip_suffix(" struct{}")).filter(|name| GO_TYPES.contains(name)) {
            read.types.insert(name.to_string());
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
            read.funcs.push((name.to_string(), given(after).filter(|of| hidden != Some(of.trim_start_matches("[]")))));
        } else if let Some((name, members)) = line.strip_prefix("type ").and_then(|rest| rest.strip_suffix(" }")).and_then(|rest| rest.split_once(" struct { ")) {
            let (name, hidden) = name.split_once('[').map_or((name, None), |(name, bound)| (name, Some(bound.trim_end_matches(" any]"))));
            // 함수 타입은 읽지 않는다. 타입 매개변수에 가린 이름도 읽지 않는다.
            let seen = |written: &str| wide(written).filter(|of| !of.contains('(') && hidden != Some(of.trim_start_matches("[]")));
            read.types.insert(name.to_string());
            for member in members.split("; ") {
                read.fields.push(match member.split_once(' ') {
                    Some((field, written)) => (name.to_string(), field.to_string(), seen(written), false),
                    None => (name.to_string(), member.rsplit(['.', '*']).next().unwrap().to_string(), seen(member), seen(member).is_some()),
                });
            }
        } else if let Some((name, members)) = line.strip_prefix("type ").and_then(|rest| rest.strip_suffix(" }")).and_then(|rest| rest.split_once(" interface { ")) {
            read.types.insert(name.to_string());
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
            if let Origin::Written(Some(of)) = &origin {
                read.fields.push((name.to_string(), String::new(), Some(of.clone()), true));
            }
            read.vars.push((name.to_string(), origin));
        } else if let Some(rest) = line.strip_prefix("import ") {
            let (alias, path) = rest.split_once(' ').map_or((None, rest), |(alias, path)| (Some(alias), path));
            read.named.insert(alias.unwrap_or_else(|| path.trim_matches('"').rsplit('/').next().unwrap()).to_string());
        } else if let Some((taken, body)) = line.strip_prefix("func x").and_then(|rest| rest.split_once('(')).and_then(|(_, rest)| rest.split_once(") { ")) {
            let origin = Origin::Written(named(taken.split_once(' ').unwrap().1));
            // 필드 하나를 담아 선언한 이름을 거친 호출(y9 := v9.f9; y9.M0())은 그 필드를 거친 호출(v9.f9.M0())과 같다.
            let (chain, declared) = match body.trim_end_matches(" }").split_once("; y9.") {
                Some((declared, called)) => (format!("{}.{called}", declared.trim_start_matches("y9 := ")), true),
                None => (body.trim_end_matches(" }").to_string(), false),
            };
            let mut parts: Vec<&str> = chain.trim_end_matches("()").split('.').skip(1).collect();
            let member = parts.pop().unwrap();
            let mut over: Vec<String> = Vec::new();
            for part in parts {
                match part.strip_suffix("()") {
                    // 메서드가 돌려준 값을 거친다. 그 메서드를 부른 것도 호출 하나다.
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
            // 이름 → (값이 출발한 곳, 거친 메서드, 그 이름을 거친 호출을 부르는 말)
            let mut held: std::collections::HashMap<&str, (Origin, Vec<String>, &'static str)> = Default::default();
            if let Some(written) = taken.strip_prefix("a9 ") {
                held.insert("a9", (Origin::Written(named(written)), Vec::new(), "parameter"));
            }
            for statement in body.trim_end_matches(" }").split("; ") {
                let (names, value) = match statement.strip_prefix("var ") {
                    Some(rest) => rest.split_once(" = ").unwrap_or((rest, "")),
                    None => statement.split_once(" := ").unwrap_or(("", statement)),
                };
                // 값이 타입을 적은 식(리터럴, new, 타입 단언)이면 그 타입이고, 호출이면 그 호출이 돌려준 값이다. 사슬은 앞에서부터 값을 낸다.
                let literal = value.strip_suffix("{}").map(|of| of.trim_start_matches('&')).or_else(|| value.strip_prefix("new(").or_else(|| value.strip_prefix("a9.(")).and_then(|of| of.strip_suffix(')')));
                let made = match literal {
                    Some(of) => Some((Origin::Written(named(of)), Vec::new(), "local")),
                    None if value.is_empty() => None,
                    None => {
                        let mut parts = value.trim_end_matches("()").split("().");
                        let first = parts.next().unwrap();
                        // 사슬의 머리가 이름을 거친 것이면(a9.R0) 그 이름의 값에서 그 메서드를 부른 것이고, 아니면 함수를 부른 것이다(F0, s3.F0).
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
                // 타입을 적은 선언은 그 타입이다. 왼쪽의 첫 이름만 값을 받는다.
                let bound = match names.split_once(' ') {
                    Some((name, written)) if !name.ends_with(',') => Some((name, (Origin::Written(named(written)), Vec::new(), "local"))),
                    Some(("_,", name)) => Some((name, (Origin::Written(None), Vec::new(), "second name"))),
                    Some((name, _)) => made.map(|made| (name.trim_end_matches(','), made)),
                    None => made.filter(|_| !names.is_empty()).map(|made| (names, made)),
                };
                held.extend(bound);
            }
        }
    }
    // 변수의 이름을 import 에 붙였으면 그 이름은 가져온 패키지다. 그 이름 뒤의 첫 필드까지가 그 패키지에서 찾는 이름이다(G0.T0.M0() 의 G0.T0).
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

/// 줄을 밀고, 넷에 셋은 본문만 고친다. 이미 있는 함수 하나의 본문 끝에 호출 셋을 더한다. 맨 바깥의 이름과 멤버가 그대로라 다른 파일이 이 파일에서 읽는 줄은 그대로다.
/// 본문을 고치는 함수는 `content_go` 가 `GO_NAMES` 의 이름으로 적은 함수와 메서드, 앞선 수정이 더한 함수다. 값의 타입을 거친 호출을 적은 줄은 `typed_go` 가 꼴로 다시 읽으므로 건드리지 않는다.
/// 넷에 하나는 함수 하나의 이름을 바꾸고 함수를 하나 더한다. 본문을 고칠 함수가 없는 파일에도 함수를 더한다. Go 는 맨 바깥의 함수가 모두 내보내는 이름이라 그때는 파일의 모양이 바뀐다.
/// 이름을 바꾸면 그 이름을 부르던 이 파일의 호출과, 같은 패키지의 다른 파일이 이름만으로 부른 호출이 끊기거나 새로 이어진다.
fn tinker_go(dice: &mut Dice, text: &str) -> String {
    let head = if dice.roll(2) == 0 { "// moved\n" } else { "" };
    let (from, to) = (*dice.pick(&GO_NAMES), *dice.pick(&GO_NAMES));
    // 이름을 바꾸는 눈(1)은 정해 둔 씨앗의 150걸음에서, 다른 파일이 기대는 파일을 고른 걸음이 본문만 고치는 눈으로 골랐다. 그런 걸음은 하나뿐이고, 눈이 0 이면 그 걸음이 이름을 바꾼다.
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

/// 모듈 파일(go.mod), 워크스페이스 파일(go.work), 저장소 폴더의 패키지 파일(main.go) 가운데 하나를 넣었다 뺐다 한다.
/// 어느 모듈이 어디 있고 서로 가져올 수 있는지가 달라진다. 저장소 폴더의 모듈은 example.com/x 이고,
/// 폴더의 모듈은 example.com/y 이거나 저장소 폴더의 모듈 아래 경로(example.com/x/<폴더>)다.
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

/// Java 파일 하나의 내용을 아무렇게나 만든다. 클래스, 인터페이스, enum, record, 어노테이션 타입과 static 메서드, 인스턴스 메서드, 생성자,
/// 이름만으로 부른 호출, 대상을 거친 호출, new(이름 하나, 점을 적은 이름, 타입 인자), this(...) 와 super(...), 람다와 이름 없는 클래스 안의 호출, 메서드 참조가 든다.
/// package 문은 p, q 가운데 하나거나 없다. 파일이 놓인 폴더(`JAVA_STEMS`)와 맞으면 그 위 폴더(a, b, c)가 소스 뿌리라, 뿌리 여럿이 한 패키지를 나눠 갖는다.
/// import 는 다섯 꼴(타입, 안쪽 타입, static 멤버, static *, 패키지 *)과 타입 *, 저장소 밖의 것이고, 가리키는 타입은 다른 파일이 맨 바깥에 적을 수 있는 이름(Alpha 들)이다.
fn content_java(dice: &mut Dice) -> String {
    if dice.roll(20) == 0 {
        return "class Broken {\n    void run( {\n}\n".to_string();
    }
    let package = ["", "p", "q"][dice.roll(3)];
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
                // 넷에 하나는 다른 클래스 안에 넣는다. 안쪽 타입은 내보내는 이름이 아니다.
                lines.push(if dice.roll(4) == 0 { format!("class Wrap {{ static {text}\n}}") } else { text });
            }
        }
    }
    if owned {
        lines.push(format!("class Own{own} {{\n    static void own{own}(T0 v9) {{}}\n}}\nclass User{own} {{\n    void use(T0 v9) {{ own{own}(v9); }}\n}}"));
    }
    if dice.roll(3) == 0 {
        lines.push(format!("enum Kind {{\n    ONE(1),\n    TWO(2) {{ void {}() {{}} }};\n    Kind(int n) {{}}\n}}", name(dice)));
    }
    if dice.roll(4) == 0 {
        lines.push("@interface Tag {\n    String value() default \"\";\n}".to_string());
    }
    lines.join("\n") + "\n"
}

/// 줄을 밀고, 넷에 하나는 메서드 하나의 이름을 바꾸고, 클래스를 하나 더한다.
/// 그 밖에 제자리에서 다른 파일의 import 가 읽는 줄이나 이 파일의 import 를 고친다. 파일 구성은 그대로다.
/// package 문(p 를 q 로, q 를 없앰, 없으면 p 를 적음), 맨 바깥 타입의 이름, 맨 바깥 클래스를 다른 클래스 안으로 넣기, import 한 줄의 static, `.*`, 안쪽 타입.
fn tinker_java(dice: &mut Dice, text: &str) -> String {
    let head = if dice.roll(2) == 0 { "// moved\n" } else { "" };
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

/// 빌드 파일(pom.xml)을 넣었다 뺐다 한다. 엔진은 이 파일을 읽지 않는다.
fn config_java(dice: &mut Dice, repo: &Path) -> PathBuf {
    let path = repo.join(["", "a", "b", "c"][dice.roll(4)]).join("pom.xml");
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    match dice.roll(3) {
        0 => drop(fs::remove_file(&path)),
        n => fs::write(&path, format!("<project><artifactId>x{n}</artifactId></project>\n")).unwrap(),
    }
    path
}

/// 아무렇게나 고치는 시험이 언어마다 달리 쓰는 것.
struct Flavor {
    name: &'static str,
    ext: &'static str,
    content: fn(&mut Dice) -> String,
    tinker: fn(&mut Dice, &str) -> String,
    /// 설정을 아무렇게나 바꾸고 바꾼 경로를 돌려준다.
    config: fn(&mut Dice, &Path) -> PathBuf,
    /// 색인하지 않지만 import 가 가리킬 수 있는 파일의 이름.
    other: fn(&mut Dice) -> String,
    /// 반환 타입 앞에 적는 것.
    returns: &'static str,
    /// 맨 바깥에 내보내는 함수 하나의 정의.
    define: fn(&str) -> String,
    /// 파일 맨 위에 꼭 적어야 하는 것(Go 의 package 문).
    head: &'static str,
    /// 파일 이름 여섯. 확장자는 `ext` 다.
    stems: [&'static str; 6],
    /// 아무렇게나 고치기 전부터 두는 설정 파일의 (경로, 내용). Go 는 모듈 파일이 있어야 import 가 폴더로 풀린다. 없이 시작하면 걸음의 대부분에서 패키지 이름을 거친 호출이 하나도 이어지지 않는다.
    planted: &'static [(&'static str, &'static str)],
    /// 걸음마다 파일을 넘는 연결을 엔진이 적은 답을 믿지 않고 패키지 규칙으로 다시 구해 견주는 언어인가(`linked_by_package`). 그 규칙으로 잇는 언어는 Go 뿐이다.
    /// 죽은 연결, 겨눈 수정 넷, 다른 파일이 기대는 파일만 다시 가린 걸음을 만났는지는 이 값과 상관없이 모든 언어에서 본다.
    by_package: bool,
    /// 타입을 적은 자리 하나의 글자와, 겨눈 수정이 그 자리에 바꿔 적는 글자들. 그 타입을 거쳐 이어진 호출이 다른 정의로 가거나 끊긴다.
    retyped: (&'static str, [&'static str; 4]),
}

/// TypeScript 와 Python 이 첫 인자의 타입을 적는 꼴은 같다.
const RETYPED: (&str, [&str; 4]) = ("a: C9", ["a: C", "a: K", "a: alpha", "a: beta"]);

fn typescript(name: &'static str) -> Flavor {
    let define = |name: &str| format!("export function {name}() {{}}\n");
    Flavor { name, ext: "ts", content, tinker, config: config_ts, other: |_| "data.json".to_string(), returns: "): ", define, head: "", stems: STEMS, planted: &[], by_package: false, retyped: RETYPED }
}

fn python(name: &'static str) -> Flavor {
    let (other, define) = (|dice: &mut Dice| format!("m{}.pyi", dice.roll(6)), |name: &str| format!("def {name}(): pass\n"));
    Flavor { name, ext: "py", content: content_py, tinker: tinker_py, config: config_py, other, returns: "-> ", define, head: "", stems: STEMS, planted: &[], by_package: false, retyped: RETYPED }
}

/// Go 는 import 를 폴더로 풀고, 이름만으로 부른 호출을 같은 패키지의 다른 파일과 점 import 로 가져온 폴더까지, 패키지 이름을 거쳐 부른 호출을 그 이름으로 가져온 폴더까지 잇는다.
/// 값의 타입을 거친 호출(메서드)은 리시버, 매개변수, 함수 안에서 선언한 변수에 적힌 타입과 호출이 돌려준 첫 값의 타입으로 잇는다.
/// 구조체의 필드에 적힌 타입, 끼워 넣은 타입, 패키지 맨 바깥의 변수에 적힌 타입도 따라간다.
/// 그 연결을 걸음마다 소스에서 다시 구해 견주고(`by_package`), 다른 언어와 같이 죽은 연결, 겨눈 수정 넷, 다른 파일이 기대는 파일만 다시 가린 걸음도 만나야 한다.
fn go(name: &'static str) -> Flavor {
    let define = |name: &str| format!("func {name}() {{}}\n");
    // 바꿔 적을 자리는 포인터로 받는 꼴이다. 정해 둔 씨앗의 150걸음에서 겨눈 수정이 이 자리를 찾을 때 `(v9 T0)` 를 적은 파일은 한 번도 없다.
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

/// Java 의 파일 이름. 폴더 p 와 q 는 패키지의 폴더라, 그 package 문을 적은 파일은 그 위 폴더(a, b, c)를 소스 뿌리로 갖는다. m4 는 뿌리 폴더에 바로 놓여 package 문이 없을 때만 뿌리가 있다.
const JAVA_STEMS: [&str; 6] = ["p/m0", "p/m1", "q/m2", "p/m3", "m4", "q/m5"];

/// Whether generated content of this language links across files too rarely for the runs to meet a file other files lean on and a dead link, and the four aimed edits.
/// Java: type names repeat across the six files (four names), so most cross-file names are ambiguous and links through written types are rare (0 leaning steps and 0 dead links
/// at seeds 20261211 and 1). Every step still compares the graph with a fresh index.
fn few_links(flavor: &Flavor) -> bool {
    flavor.ext == "java"
}

/// Kinds of rows in a Java index, for the check that the random edits reach every kind once (`JAVA_ROWS`).
/// A call row's kind is (bare call, linked to a same-file definition); "call free" is a bare call no enclosing type answers, the only kind a static import can supply.
/// import 줄의 종류는 (static 인가, 끝이 `.*` 인가, 파일로 풀렸나, 패키지로 풀렸나, 정의가 있나)를 0 과 1 로 적은 것이고, 내보내는 이름은 패키지 줄인가다.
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

/// Java 파일을 아무렇게나 고치는 시험이 한 번은 색인에 넣어야 하는 줄의 종류.
/// import 는 타입(00101), 안쪽 타입(00100), static 멤버(10100), static *(11101), 타입 *(01101), 패키지 *(01010)로 풀린 것과 풀리지 않은 것(00000, 01000, 10000, 11000)이다.
/// Calls: through a target and bare, each both linked to a same-file definition (this.f(1), this(1)) and unlinked; free bare calls, one linked through a static import, one on a returned value.
const JAVA_ROWS: [&str; 31] = [
    "call 00", "call 01", "call 10", "call 11", "call free", "link static import", "link value", "export 0", "export 1", "import 00000", "import 00001", "import 00100", "import 00101", "import 01000",
    "import 01010", "import 01101", "import 10000", "import 10100", "import 11000", "import 11101", "symbol annotation module", "symbol class member", "symbol class module",
    "symbol class static", "symbol constructor static", "symbol enum module", "symbol interface module", "symbol method -", "symbol method member", "symbol method static", "symbol record module",
];

/// 엔진이 읽는 언어(`galpi::lang::LANGS`)마다 하나씩 둔다.
const FLAVORS: [fn(&'static str) -> Flavor; 4] = [typescript, python, go, java];

#[test]
fn 엔진이_읽는_언어마다_아무렇게나_고치는_시험의_재료가_있다() {
    for (row, lang) in galpi::lang::LANGS.iter().enumerate() {
        let covered = FLAVORS.iter().any(|flavor| galpi::lang::of(&format!("m0.{}", flavor("").ext)).is_some_and(|found| std::ptr::eq(found, lang)));
        assert!(covered, "src/lang.rs 의 {}번째 언어를 쓰는 Flavor 가 없다. Flavor 를 만들어 FLAVORS 에 넣고, 아무렇게나 고치는 시험 둘(random_edits, seeded_like_fresh)을 그 언어로도 돌린다", row + 1);
    }
}

#[test]
fn 아무렇게나_한_수정을_반영한_그래프는_다시_색인한_그래프와_같다() {
    random_edits(typescript("random"));
}

#[test]
fn 파이썬_파일을_아무렇게나_고쳐도_반영한_그래프는_다시_색인한_그래프와_같다() {
    random_edits(python("random-py"));
}

#[test]
fn go_파일을_아무렇게나_고쳐도_반영한_그래프는_다시_색인한_그래프와_같다() {
    random_edits(go("random-go"));
}

#[test]
fn java_파일을_아무렇게나_고쳐도_반영한_그래프는_다시_색인한_그래프와_같다() {
    random_edits(java("random-java"));
}

/// Go 의 색인이 지키는 것을 본다. 그 색인에 든 줄의 종류를 돌려준다.
/// - 정의로 이어진 import 는 경로가 빈 줄뿐이다. 그 줄은 이 파일에서 묶이지 않은 이름을 이름만으로 부른 호출의 이름마다 하나고, 묶이지 않은 이름을 거쳐 부른 호출의 대상과 이름의 짝마다 하나다.
///   이 파일 맨 바깥에 묶인 이름을 거친 호출에는 그 줄이 없다. 색인이 읽는 빌드가 엮지 않는 파일에는 그 줄이 하나도 없다.
/// - 그 줄의 답을 엔진이 적어 둔 것을 믿지 않고 내보내는 이름 줄과 통째로 가져온 줄에서 다시 구해 견준다.
///     - 이름만 적은 줄은 같은 폴더에서 패키지 줄의 이름이 같은 파일 가운데 그 이름을 내보내는 파일이 꼭 하나일 때 그 파일이다. 없으면 점 import 로 가져온 폴더 가운데 그 이름이 있는 폴더가 꼭 하나일 때 그 폴더에서 찾는다.
///     - `p.X` 줄은 이름을 p 로 붙여 가져온 폴더와, 이름을 붙이지 않고 가져온 폴더 가운데 가져올 수 있는 패키지 이름이 p 인 폴더가 모두 합쳐 꼭 하나일 때 그 폴더에서 찾는다.
///     - 폴더에서 가져올 수 있는 패키지 이름은 이름을 내보내는 파일들의 패키지 이름 가운데 `_test` 로 끝나지 않는 것이 꼭 하나일 때 그 이름이다. 그 패키지에서 그 이름을 내보내는 파일이 꼭 하나일 때 잇는다.
///     - 다른 폴더에서 찾는 이름은 대문자로 시작할 때만 보인다.
/// - 파일을 넘는 확정 연결은 그 줄이 가리키는 정의로 간다. 이름만으로 부른 호출은 이름만 적은 줄, 대상을 거친 호출은 `p.X` 줄이다. 다른 파일의 정의를 가리키는 줄마다 확정 연결이 있다.
/// - Go 파일마다 패키지 줄(이름이 빈 글자인 내보내는 이름)이 꼭 하나다. 시험이 만드는 Go 파일은 모두 package 문을 적는다. 그 밖의 내보내는 이름은 그 파일 맨 바깥에 묶인 정의의 이름이다.
/// - 색인이 읽는 빌드가 엮지 않는 파일은 이름을 하나도 내보내지 않고 경로가 빈 줄도 적지 않는다. 그 밖의 파일은 맨 바깥에 묶인 정의를 모두 내보내고, 묶이지 않은 이름을 부르거나 거친 호출마다 그 줄을 적는다.
///   어느 파일이 빠지는지는 디스크의 경로와 내용에서 다시 구한다(`set_aside`).
/// - import 가 가리키는 것은 색인한 Go 파일이 바로 든 폴더뿐이다. 다른 언어의 길로 풀어 닿은 파일(side.d.ts)이나 빈 폴더면 실패한다.
/// - 값의 타입을 거친 호출(`GO_TYPES` 의 타입, `GO_METHODS` 의 메서드)은 엔진이 적은 줄이 아니라 소스에서 다시 구해 견준다(`typed_go`). 타입 정의, 메서드, 호출, 빌드에서 빠지는지가 소스에서 온다.
///   앞 단계의 줄에서 가져오는 것은 둘뿐이다. import 가 가리키는 폴더와, 폴더를 가져올 수 있는 패키지 이름이다.
///     - 타입 이름을 패키지에서 찾으라는 줄은 빌드에 남는 파일이 적는다. 대상에 적힌 타입마다 하나, 메서드의 주인마다 하나고, 그 파일이 정의한 타입은 적지 않는다. 답은 함수 이름과 같은 규칙으로 찾는다.
///     - 호출은 그 타입을 정의한 파일의 메서드와, 그 타입을 같은 파일로 찾은 다른 파일의 메서드로 이어진다. 타입을 찾지 못했으면 호출한 파일에 그 이름의 타입에 단 메서드로 이어진다.
///     - 타입을 정의한 파일 밖의 메서드가 끼어 정의 둘 이상에 닿으면 어느 쪽으로도 이어지지 않는다.
///     - 함수 안에서 타입을 적어 선언한 변수는 그 타입에서 출발한다. 호출 하나로 선언한 변수와 호출이 돌려준 값을 바로 거친 호출은 그 호출이 이어진 정의의 첫 결과에 적힌 타입에서 출발한다.
///       함수는 이름만으로 부른 호출과 패키지 이름을 거친 호출의 규칙으로 찾고, 반환 타입의 이름은 그 함수를 정의한 파일에서 찾는다. 메서드가 돌려준 값이면 그 메서드를 적은 파일에서 찾는다.
///     - 메서드가 돌려준 값으로 이어 갈 때도 타입을 정의한 파일 밖의 메서드를 본다. 그런 메서드를 거친 값에서 정의 둘 이상에 닿으면 어느 쪽으로도 이어지지 않는다.
///     - 한 파일에서 이름이 같은 정의들이 서로 다른 타입을 돌려주면 그 값은 따라가지 않는다. 반환 타입 이름도 패키지에서 찾으라는 줄로 적는다.
///     - 필드를 거친 호출은 대상의 타입에서 필드마다 그 필드에 적힌 타입으로 옮겨 선다. 필드의 타입 이름은 그 구조체를 정의한 파일에서 찾는다. 타입을 읽지 못한 필드에서는 멈춘다.
///       끼워 넣은 타입은 그 타입의 마지막 이름으로 부르는 필드다. 필드 하나를 담아 선언한 이름을 거친 호출은 그 필드를 거친 호출과 같다.
///     - 메서드나 필드가 그 타입에 없으면 끼워 넣은 타입으로 올라간다. 구조체는 끼워 넣은 타입이 꼭 하나일 때만 올라가고, 인터페이스는 끼워 넣은 인터페이스마다 올라간다.
///       그 타입을 정의한 파일이나 같은 패키지의 다른 파일에 그 메서드가 있거나, 그 이름의 필드가 있으면 올라가지 않는다. 빌드에서 빠지는 파일의 메서드는 가리지 않는다.
///     - 묶이지 않은 대상 이름은 같은 패키지의 변수로 찾는다. 이 파일이 선언한 변수면 그 선언을 따르고(호출로 선언한 변수도 따른다), 다른 파일의 변수는 적힌 타입만 읽는다.
///       그 이름이 가져온 패키지의 이름으로 보이면(붙인 이름, 경로의 마지막 마디) 찾지 않는다. 그 이름 뒤에 적은 이름(`e3.G0`)은 그 패키지에서 타입 이름처럼 찾고, 찾은 것이 변수면 그 변수에 적힌 타입으로 올라간다.
///       그 이름들을 찾으라는 줄도 소스에서 구해 견준다. 두 파일이 선언한 변수는 어느 쪽으로도 찾지 않는다.
fn linked_by_package(index: &Index, what: &str) -> Vec<String> {
    use std::collections::{BTreeSet, HashMap};
    let count = |sql: &str| -> i64 { index.db().query_row(sql, [], |row| row.get(0)).unwrap() };
    assert_eq!(count("SELECT COUNT(*) FROM import WHERE target IS NOT NULL OR (def_file IS NOT NULL AND (spec <> '' OR def_name <> name))"), 0, "{what}: 패키지에서 찾은 이름이 아닌데 파일이나 정의로 이어진 import 가 있음");
    let unbound = "c.lexical = 1 AND c.target IS NULL";
    let asks = "i.file = c.file AND i.spec = '' AND i.name = c.name";
    // 묶이지 않은 이름을 부르거나 거쳤는데 패키지에서 찾으라는 줄이 없는 파일. 빌드에서 빠지는 파일만 그럴 수 있다. 어느 파일이 빠지는지 구한 뒤에 본다.
    let unasked = format!(
        "SELECT DISTINCT f.path FROM call c JOIN file f ON f.id = c.file WHERE ({unbound} AND NOT EXISTS (SELECT 1 FROM import i WHERE {asks} AND i.local = c.name))
            OR (c.receiver IS NOT NULL AND NOT EXISTS (SELECT 1 FROM import i WHERE {asks} AND i.local = c.receiver || '.' || c.name))"
    );
    // 타입 이름의 줄은 아래에서 소스에서 다시 구해 견준다. 겨눈 수정이 반환 타입 자리에 적는 이름(`RETURNED`)도 타입 이름이다.
    // 구조체와 인터페이스의 이름, 패키지 맨 바깥의 변수 이름을 찾으라는 줄도 같다.
    let type_names: Vec<&str> = GO_TYPES.into_iter().chain(RETURNED).chain(GO_STRUCTS).chain(GO_FACES).chain(GO_VARS).collect();
    // 이 파일이 정의하지 않은 타입에 단 메서드의 주인도 패키지에서 찾는다. 겨눈 수정이 타입 선언만 지우면 `GO_NAMES` 의 이름에도 그런 줄이 생긴다.
    let owner = "EXISTS (SELECT 1 FROM symbol s WHERE s.file = i.file AND s.binding = 'member' AND s.container = i.name AND i.local = i.name)";
    // 묶이지 않은 대상의 이름도 찾는다. 같은 패키지의 다른 파일이 선언한 변수일 수 있다. 필드를 거쳤으면 길의 맨 앞 이름이다.
    // 가져온 패키지의 이름 뒤에 필드를 거친 호출(p.x.M())은 `p.x` 를 그 패키지의 이름으로 찾는다. 그 줄은 호출이 대상의 타입으로 적은 이름(via)이다.
    let named = "i.local = i.name AND EXISTS (SELECT 1 FROM call c WHERE c.file = i.file AND (c.receiver = i.name OR (c.via = '' AND (c.field = i.name OR c.field LIKE i.name || '.%'))))";
    let through = "EXISTS (SELECT 1 FROM call c WHERE c.file = i.file AND c.via = i.local)";
    let uncalled = format!(
        "SELECT COUNT(*) FROM import i WHERE i.spec = '' AND i.name NOT IN ('{}') AND NOT {owner} AND NOT ({named}) AND NOT {through}
            AND NOT EXISTS (SELECT 1 FROM call c WHERE {asks} AND (({unbound} AND i.local = c.name) OR i.local = c.receiver || '.' || c.name))",
        type_names.join("', '")
    );
    assert_eq!(count(&uncalled), 0, "{what}: 묶이지 않은 채 부르거나 거친 적이 없고 이 파일이 단 메서드의 주인도 아닌 이름을 패키지에서 찾음");
    let bound = "SELECT COUNT(*) FROM import i JOIN export e ON e.file = i.file AND e.name <> '' AND i.local = e.name || '.' || i.name WHERE i.spec = ''";
    assert_eq!(count(bound), 0, "{what}: 이 파일 맨 바깥에 묶인 이름을 거친 호출을 패키지에서 찾음");
    let folder = |path: &str| path.rsplit_once('/').map_or("", |(folder, _)| folder).to_string();
    type Row = (String, String, Option<String>, Option<String>, Option<String>);
    let rows = |sql: &str| -> Vec<Row> {
        index.db().prepare(sql).unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))).unwrap().collect::<Result<_, _>>().unwrap()
    };
    // (폴더, 패키지 이름, 이름) → 그 이름을 내보내는 파일들
    let mut defined: HashMap<(String, String, String), Vec<String>> = Default::default();
    // 폴더 → 이름을 내보내는 파일들의 패키지 이름 가운데 `_test` 로 끝나지 않는 것
    let mut visible: HashMap<String, BTreeSet<String>> = Default::default();
    for (path, name, clause, ..) in rows("SELECT f.path, e.name, p.local, NULL, NULL FROM export e JOIN file f ON f.id = e.file JOIN export p ON p.file = e.file AND p.name = '' WHERE e.name <> ''") {
        let clause = clause.unwrap();
        if !clause.ends_with("_test") {
            visible.entry(folder(&path)).or_default().insert(clause.clone());
        }
        defined.entry((folder(&path), clause, name)).or_default().push(path);
    }
    // (폴더, 패키지 이름, 이름) → 그 이름을 맨 바깥에 정의한 파일 수. 빌드에서 빠지는 파일도 센다.
    let mut written: HashMap<(String, String, String), usize> = Default::default();
    for (path, name, clause, ..) in rows("SELECT DISTINCT f.path, s.name, p.local, NULL, NULL FROM symbol s JOIN file f ON f.id = s.file JOIN export p ON p.file = s.file AND p.name = '' WHERE s.binding = 'module'") {
        *written.entry((folder(&path), clause.unwrap(), name)).or_default() += 1;
    }
    let none: &[String] = &[];
    let importable = |folder: &str| visible.get(folder).filter(|clauses| clauses.len() == 1).and_then(|clauses| clauses.first());
    // 폴더의 가져올 수 있는 패키지에서 그 이름을 내보내는 파일들과, 그 가운데 폴더를 가져온 파일이 보는 것. 소문자로 시작하는 이름은 밖에서 보이지 않는다.
    let inside = |folder: &str, name: &str| importable(folder).and_then(|clause| defined.get(&(folder.to_string(), clause.clone(), name.to_string()))).map_or(none, Vec::as_slice);
    let seen = |folder: &str, name: &str| if name.starts_with(char::is_uppercase) { inside(folder, name) } else { none };
    // 파일 → 통째로 가져온 줄의 (이 파일 안에서 부르는 이름, 가리키는 폴더)
    let mut whole: HashMap<String, Vec<(String, Option<String>)>> = Default::default();
    for (path, local, other, ..) in rows("SELECT f.path, i.local, i.other, NULL, NULL FROM import i JOIN file f ON f.id = i.file WHERE i.spec <> ''") {
        whole.entry(path).or_default().push((local, other));
    }
    let files = |found: &[String]| ["no file", "one file", "several files"][found.len().min(2)];
    let shown = |folder: &str, name: &str| if seen(folder, name).is_empty() && !inside(folder, name).is_empty() { "a file that does not export it" } else { files(seen(folder, name)) };
    let mut kinds: HashSet<String> = HashSet::new();
    // 이름 through 로 부르는 import 인가. 붙인 이름이 그것이거나, 이름을 붙이지 않고 가져온 폴더의 패키지 이름이 그것이다.
    let carried = |through: &str, (local, other): &(String, Option<String>)| match local.as_str() {
        "" => other.as_ref().is_some_and(|folder| importable(folder).is_some_and(|clause| clause == through)),
        alias => alias == through,
    };
    // 타입 이름을 패키지에서 찾으라는 줄: (파일, 이 파일 안에서 부르는 이름, 정의한 파일)
    let mut typed_rows: BTreeSet<(String, String, Option<String>)> = BTreeSet::new();
    // (부른 파일, 대상을 거쳤나, 이름, 정의한 파일)
    let mut pointed: HashSet<(String, bool, String, String)> = HashSet::new();
    let asked = "SELECT f.path, i.name, p.local, d.path, i.local FROM import i JOIN file f ON f.id = i.file LEFT JOIN export p ON p.file = i.file AND p.name = '' LEFT JOIN file d ON d.id = i.def_file WHERE i.spec = ''";
    for (path, name, clause, got, local) in rows(asked) {
        let (clause, local) = (clause.unwrap(), local.unwrap());
        if type_names.contains(&name.as_str()) {
            typed_rows.insert((path, local, got));
            continue;
        }
        let imports = whole.get(&path).map_or(&[][..], Vec::as_slice);
        let through = local.strip_suffix(&name).and_then(|rest| rest.strip_suffix('.'));
        assert!(through.is_some() || local == name, "{what}: {path} 의 경로가 빈 줄이 {name} 을 {local} 로 부름");
        let own = (folder(&path), clause, name.clone());
        let (found, kind) = match through {
            None => match defined.get(&own) {
                Some(files_of) if written[&own] > files_of.len() => (&files_of[..], format!("asked, defined in {} and in files set aside", files(files_of))),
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
        assert_eq!(got, want, "{what}: {path} 가 {local} 로 부른 {name} 을 정의한 파일은 {found:?} 다({kind})");
        kinds.insert(kind);
        pointed.extend(got.map(|to| (path, through.is_some(), name, to)));
    }
    let mut across: HashSet<(String, bool, String, String)> = HashSet::new();
    // 메서드로 이어진 호출은 아래에서 따로 본다.
    let member = |name: &str| GO_METHODS.contains(&name) || GO_GIVERS.contains(&name);
    for (file, _, name, lexical, to, defined, _) in confirmed(index.db()).unwrap().into_iter().filter(|link| link.0 != link.4 && !member(&link.2)) {
        assert!(defined == name && pointed.contains(&(file.clone(), !lexical, name.clone(), to.clone())), "{what}: {file} 의 {name} 이 패키지에서 찾은 정의가 아닌 {to} 의 {defined} 로 이어짐");
        kinds.insert(format!("call across files {}", if lexical { "by name" } else { "through a package" }));
        across.insert((file, !lexical, name, to));
    }
    // 거꾸로도 본다. 다른 파일의 정의를 가리키는 줄마다 그 줄을 적게 한 호출이 확정 연결이다.
    let unconfirmed: Vec<_> = pointed.iter().filter(|link| link.0 != link.3 && !across.contains(*link)).collect();
    assert!(unconfirmed.is_empty(), "{what}: 패키지에서 정의를 찾았는데 확정 연결이 없음: {unconfirmed:?}");
    let packages = "SELECT COUNT(*) FROM file f WHERE f.path LIKE '%.go' AND (SELECT COUNT(*) FROM export e WHERE e.file = f.id AND e.name = '' AND e.local <> '') <> 1";
    assert_eq!(count(packages), 0, "{what}: 패키지 줄이 하나가 아닌 Go 파일이 있음");
    let strange = "SELECT COUNT(*) FROM export e WHERE e.local IS NULL OR e.from_spec IS NOT NULL OR e.from_file IS NOT NULL OR e.from_other IS NOT NULL OR e.from_name IS NOT NULL
                      OR (e.name <> '' AND (e.local <> e.name OR NOT EXISTS (SELECT 1 FROM symbol s WHERE s.file = e.file AND s.name = e.name AND s.binding = 'module')))";
    assert_eq!(count(strange), 0, "{what}: 이 파일 맨 바깥의 정의가 아닌 것을 내보냄");
    let texts = |sql: &str| -> HashSet<String> { index.db().prepare(sql).unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap() };
    let named = texts("SELECT f.path FROM export e JOIN file f ON f.id = e.file WHERE e.name <> ''");
    let unnamed = texts("SELECT f.path FROM symbol s JOIN file f ON f.id = s.file WHERE s.binding = 'module' AND NOT EXISTS (SELECT 1 FROM export e WHERE e.file = s.file AND e.name = s.name)");
    let mut aside: HashSet<String> = HashSet::new();
    // 파일 → (`package` 문의 이름, 빌드에 남나, `typed_go` 가 읽은 것)
    let mut sources: HashMap<String, (String, bool, Typed)> = Default::default();
    for path in texts("SELECT path FROM file WHERE path LIKE '%.go'") {
        let text = fs::read_to_string(index.root().join(&path)).unwrap();
        let clause = text.lines().find_map(|line| line.strip_prefix("package ")).unwrap().to_string();
        sources.insert(path.clone(), (clause, set_aside(&path, &text).is_none(), typed_go(&text)));
        match set_aside(&path, &text) {
            Some(why) => {
                assert!(!named.contains(&path), "{what}: 빌드에서 빠지는 {path} 가 이름을 내보냄");
                kinds.insert(format!("set aside by {why}"));
                aside.insert(path);
            }
            None => {
                assert!(!unnamed.contains(&path), "{what}: 빌드에 남는 {path} 의 맨 바깥 정의에 내보내는 이름이 없음");
                kinds.extend((text.contains("build ") || path.ends_with("_linux.go")).then(|| "kept under a build line or a name".to_string()));
            }
        }
    }
    let (asking, unasked) = (texts("SELECT f.path FROM import i JOIN file f ON f.id = i.file WHERE i.spec = ''"), texts(&unasked));
    assert!(asking.is_disjoint(&aside), "{what}: 빌드에서 빠지는 파일이 패키지에서 이름을 찾음: {:?}", asking.intersection(&aside).collect::<Vec<_>>());
    assert!(unasked.is_subset(&aside), "{what}: 빌드에 남는 파일이 묶이지 않은 이름을 부르거나 거쳤는데 패키지에서 찾으라는 줄이 없음: {:?}", unasked.difference(&aside).collect::<Vec<_>>());
    kinds.extend((!unasked.is_empty()).then(|| "set aside with an unbound call, no row".to_string()));
    // 이 파일이 맨 바깥에 정의한 타입이나 함수나 변수인가. 셋의 이름은 겹치지 않는다.
    let defines = |read: &Typed, name: &str| read.types.contains(name) || read.funcs.iter().any(|made| made.0 == name) || read.vars.iter().any(|held| held.0 == name);
    // (폴더, 패키지 이름, 이름) → 그 타입이나 함수나 변수를 정의한, 빌드에 남는 파일들
    let mut typed_in: HashMap<(String, String, String), Vec<&String>> = Default::default();
    for (path, (clause, _, read)) in sources.iter().filter(|(_, source)| source.1) {
        for name in read.types.iter().chain(read.funcs.iter().map(|made| &made.0)).chain(read.vars.iter().map(|held| &held.0)).collect::<BTreeSet<_>>() {
            typed_in.entry((folder(path), clause.clone(), name.clone())).or_default().push(path);
        }
    }
    let nowhere: &[&String] = &[];
    // 적힌 이름(T 나 p.T, F 나 p.F)을 파일 path 에서 찾으면 닿는 파일. 그 파일이 정의한 이름이면 그 파일이고, 아니면 패키지에서 찾으라는 줄의 답이다. 빠지는 파일은 그 줄을 적지 않는다.
    let reach = |path: &str, written: &str| -> Option<String> {
        let (clause, kept, read) = &sources[path];
        let (through, name) = written.split_once('.').map_or((None, written), |(through, name)| (Some(through), name));
        if through.is_none() && defines(read, name) {
            return Some(path.to_string());
        }
        let imports = whole.get(path).filter(|_| *kept).map_or(&[][..], Vec::as_slice);
        let within = |folder: &str, clause: &str| typed_in.get(&(folder.to_string(), clause.to_string(), name.to_string())).map_or(nowhere, Vec::as_slice);
        // 다른 폴더의 이름은 대문자로 시작할 때만 보인다.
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
    // 한 파일에서 이름이 같은 정의들이 첫 결과에 적은 타입이 꼭 한 가지일 때 그 타입. 엔진은 이름이 같은 정의들이 서로 다른 타입을 돌려주면 어느 쪽도 따라가지 않는다.
    fn one<'a>(given: impl Iterator<Item = &'a Option<String>>) -> Option<&'a String> {
        let of: BTreeSet<&String> = given.flatten().collect();
        if of.len() == 1 { of.into_iter().next() } else { None }
    }
    let declared = |file: &str, name: &str, member: &str| -> Vec<&Option<String>> { sources[file].2.methods.iter().filter(|method| method.0 == name && method.1 == member).map(|method| &method.2).collect() };
    // 걸음이 서는 자리: (파일, 타입 이름, 타입을 정의한 파일 밖의 메서드가 돌려준 값을 거쳤나). 타입을 찾았으면 정의한 파일의 그 이름이고, 못 찾았으면 적힌 파일의 적힌 그대로다.
    type Stand = (String, String, bool);
    let stand = |file: &str, of: &str, far: bool| -> Stand { reach(file, of).map_or((file.to_string(), of.to_string(), far), |found| (found, of.rsplit('.').next().unwrap().to_string(), far)) };
    // 그 자리의 타입에 메서드를 적는 파일과, 그 파일이 타입을 정의한 파일 밖인지. 밖의 파일은 그 타입 이름을 같은 파일로 찾은, 빌드에 남는 파일이다.
    let holders = |(file, name, _): &Stand| -> Vec<(String, bool)> {
        let beside = sources.iter().filter(|(other, source)| source.1 && !source.2.types.contains(name) && reach(other, name).as_ref() == Some(file));
        std::iter::once((file.clone(), false)).chain(beside.map(|(other, _)| (other.clone(), true))).collect()
    };
    // 그 자리의 타입에 적힌 그 이름의 필드들에 적힌 타입.
    let fields = |at: &Stand, name: &str| -> Vec<&Option<String>> { sources[&at.0].2.fields.iter().filter(|field| field.0 == at.1 && field.1 == name).map(|field| &field.2).collect() };
    // 그 자리의 타입이 조상으로 적은 타입 이름들과, 구조체에 끼워 넣은 것인지. 구조체에 끼워 넣은 타입은 한 겹 깊고, 인터페이스에 끼워 넣은 인터페이스와 변수에 적힌 타입은 같은 깊이다.
    let embedded = |at: &Stand| -> (BTreeSet<&String>, bool) {
        let read = &sources[&at.0].2;
        (read.fields.iter().filter(|field| field.0 == at.1 && field.3).filter_map(|field| field.2.as_ref()).collect(), !read.faces.contains(&at.1) && !read.vars.iter().any(|held| held.0 == at.1))
    };
    // Go 의 선택 식 규칙으로 자리 from 의 이름 member 가 가리키는 것을 가진 자리. 깊이가 가장 얕은 곳에 꼭 하나 있을 때만이다. 메서드와 필드를 같이 센다.
    // 같은 깊이로 이어진 타입들은 한 덩어리다. 한 깊이에서 두 길로 닿은 타입의 것은 둘이다. 패키지에서 찾지 못한 타입이 그 깊이나 더 얕은 곳에 있으면 가리키는 것이 없다.
    let nearest = |from: &Stand, member: &str| -> Option<(String, String)> {
        let has = |at: &Stand| !fields(at, member).is_empty() || holders(at).iter().any(|(holder, _)| !declared(holder, &at.1, member).is_empty());
        let (mut level, mut seen, mut unread): (Vec<(Stand, bool)>, BTreeSet<Stand>, bool) = (vec![((from.0.clone(), from.1.clone(), false), false)], Default::default(), false);
        while !level.is_empty() {
            let (mut found, mut below, mut deeper, mut stood): (Vec<Option<Stand>>, std::collections::BTreeMap<Stand, (usize, bool)>, bool, BTreeSet<Stand>) = Default::default();
            for (start, twice) in &level {
                let (mut todo, mut unit, mut hits): (Vec<Stand>, BTreeSet<Stand>, Vec<Stand>) = (vec![start.clone()], Default::default(), Vec::new());
                while let Some(at) = todo.pop() {
                    if seen.contains(&at) || !unit.insert(at.clone()) {
                        continue;
                    }
                    if has(&at) {
                        hits.push(at);
                        continue;
                    }
                    let (names, nested) = embedded(&at);
                    for of in names {
                        match (nested, reach(&at.0, of).is_some()) {
                            (true, true) => {
                                let known = below.entry(stand(&at.0, of, false)).or_default();
                                *known = (known.0 + 1, known.1 || *twice);
                            }
                            (true, false) => deeper = true,
                            (false, true) => todo.push(stand(&at.0, of, false)),
                            (false, false) => unread = true,
                        }
                    }
                }
                stood.extend(unit);
                found.extend(match hits.len() {
                    0 => None,
                    1 if !twice => Some(hits.pop()),
                    _ => Some(None),
                });
            }
            if !found.is_empty() {
                return found.pop().flatten().filter(|_| found.is_empty() && !unread).map(|at| (at.0, at.1));
            }
            seen.extend(stood);
            unread |= deeper;
            level = below.into_iter().map(|(at, (paths, twice))| (at, twice || paths > 1)).collect();
        }
        None
    };
    // 멤버를 찾을 자리까지 조상으로 올라간다. 그 타입이나 같은 패키지의 다른 파일에 그 메서드가 있거나 그 이름의 필드가 있으면 거기서 멈춘다. 필드를 찾을 때는 필드만 본다.
    // 끼워 넣은 타입이 둘 이상인 구조체를 지나 멈춘 자리는 `nearest` 가 가리키는 자리일 때만 남긴다. 출발한 자리마다 따로 올라간다. 같은 자리도 출발한 곳에 따라 답이 다르다.
    // 멈춘 자리마다 올라오기 시작한 타입이 무엇이었는지(올라오지 않았으면 빈 글자)를 달고, 올라가지 않은 까닭들을 같이 돌려준다.
    let settle = |from: &BTreeSet<Stand>, member: &str, field: bool| -> (Vec<(Stand, &'static str)>, Vec<&'static str>) {
        let (mut here, mut notes): (Vec<(Stand, &'static str)>, Vec<&'static str>) = Default::default();
        for origin in from {
            let (mut todo, mut seen): (Vec<(Stand, &'static str, bool)>, BTreeSet<(Stand, bool)>) = (vec![(origin.clone(), "", false)], Default::default());
            while let Some((at, climbed, wide)) = todo.pop() {
                if !seen.insert((at.clone(), wide)) {
                    continue;
                }
                let methods: Vec<bool> = holders(&at).into_iter().filter(|(holder, _)| !declared(holder, &at.1, member).is_empty()).map(|(_, beside)| beside).collect();
                let (names, nested) = embedded(&at);
                if (!field && !methods.is_empty()) || !fields(&at, member).is_empty() {
                    if !names.is_empty() && !field {
                        notes.extend(match methods[..] {
                            [] => Some("climb stopped by a field of that name"),
                            _ if methods.iter().all(|beside| *beside) => Some("climb stopped by a method in a sibling file"),
                            _ => None,
                        });
                    }
                    // 필드로 옮겨 서려면 그 이름이 가리키는 것이 메서드가 아니라 필드여야 한다.
                    if !wide || (nearest(origin, member).is_some_and(|(file, name)| (file, name) == (at.0.clone(), at.1.clone())) && !(field && !methods.is_empty())) {
                        notes.extend((wide && !field && !methods.is_empty()).then_some("several embedded types, the shallowest one taken"));
                        here.push((at, climbed));
                    } else {
                        notes.push(if nearest(origin, member).is_some() { "several embedded types, a shallower one hides it" } else { "several embedded types, none or several at the shallowest depth" });
                    }
                } else {
                    let read = &sources[&at.0].2;
                    let from = match climbed {
                        "" if read.faces.contains(&at.1) => "an interface to an embedded interface",
                        "" if read.vars.iter().any(|held| held.0 == at.1) => "a variable of another package to its type",
                        "" => "a struct to an embedded type",
                        climbed => climbed,
                    };
                    let wide = wide || (nested && names.len() > 1);
                    todo.extend(names.into_iter().map(|of| (stand(&at.0, of, at.2), from, wide)));
                }
            }
        }
        (here, notes)
    };
    // 값이 출발하는 자리와, 묶이지 않은 이름이면 그 이름의 변수를 어디서 찾았는지. 함수를 부른 값은 그 함수를 정의한 파일에서 반환 타입을 찾는다.
    // 이 파일이 정의한 함수를 이름만으로 불렀으면 먼저 적힌 정의로 이어진 것이고, 아니면 패키지에서 찾은 파일의 정의다.
    // 묶이지 않은 이름은 이 파일이 선언한 변수면 그 선언을 따른다. 아니면 가져온 패키지의 이름으로 보이지 않을 때 같은 패키지에서 찾는다. 다른 파일의 변수는 적힌 타입만 읽는다.
    // 가져온 패키지의 이름 뒤에 적은 이름(e3.G0)은 타입 이름과 같은 줄로 찾는다. 찾은 것이 변수면 그 변수의 조상으로 적힌 타입으로 올라간다.
    let start = |path: &str, origin: &Origin| -> (BTreeSet<Stand>, &'static str) {
        let made = |file: &str, called: &str| -> Vec<&Option<String>> { sources[file].2.funcs.iter().filter(|made| made.0 == called.rsplit('.').next().unwrap()).map(|made| &made.1).collect() };
        let from = |file: &str, origin: &Origin| -> Option<(String, String)> {
            match origin {
                Origin::Written(of) => of.clone().map(|of| (file.to_string(), of)),
                Origin::Made(called) => match made(file, called).first().filter(|_| !called.contains('.')) {
                    Some(first) => (*first).clone().filter(|_| one(made(file, called).into_iter()).is_some()).map(|of| (file.to_string(), of)),
                    None => reach(file, called).and_then(|file| one(made(&file, called).into_iter()).map(|of| (file.clone(), of.clone()))),
                },
                Origin::Held(_) => None,
            }
        };
        let (clause, _, read) = &sources[path];
        let (given, note) = match origin {
            Origin::Held(written) => match (written.rsplit_once('.'), read.vars.iter().find(|held| held.0 == *written)) {
                (None, Some(own)) => (from(path, &own.1), if matches!(own.1, Origin::Made(_)) { "declared from a call in its own file" } else { "in its own file" }),
                (None, None) if read.named.contains(written.as_str()) => (None, "whose name an import binds"),
                (None, None) => match reach(path, written) {
                    Some(file) => {
                        let declared = sources[&file].2.vars.iter().find(|held| held.0 == *written).map(|held| &held.1).filter(|origin| matches!(origin, Origin::Written(_)));
                        (declared.and_then(|origin| from(&file, origin)), if folder(&file) == folder(path) { "in a sibling file" } else { "in a package imported with a dot" })
                    }
                    None if typed_in.get(&(folder(path), clause.clone(), written.clone())).is_some_and(|files| files.len() > 1) => (None, "in several files"),
                    None => (None, "in no file"),
                },
                (Some((through, _)), _) if !read.named.contains(through) => (None, "behind a name no import carries"),
                (Some((_, name)), _) => {
                    let found = reach(path, written).map(|file| sources[&file].2.vars.iter().any(|held| held.0 == name));
                    (Some((path.to_string(), written.clone())), [Some("in another package"), Some("named like a type of another package"), None][found.map_or(2, |held| !held as usize)].unwrap_or("in no package"))
                }
            },
            origin => (from(path, origin), ""),
        };
        (given.into_iter().map(|(file, of)| stand(&file, &of, false)).collect(), note)
    };
    let (mut rows, mut links): (BTreeSet<(String, String, Option<String>)>, BTreeSet<(String, usize, String, String)>) = Default::default();
    for (path, (clause, kept, read)) in &sources {
        // 패키지에서 찾는 타입 이름: 대상에 적힌 타입, 메서드의 주인, 함수와 메서드가 돌려주는 타입, 필드와 끼워 넣은 타입과 변수에 적힌 타입. 이 파일이 정의한 타입은 적지 않는다.
        // 묶이지 않은 대상의 이름도 찾는다. 가져온 패키지의 이름으로 보이면 찾지 않고, 그 이름 뒤에 적은 이름(e3.G0)은 그 패키지에서 찾는다.
        // 메서드가 돌려준 값을 거친 호출은 대상의 타입을 적지 않는다. 필드만 거친 호출은 적는다.
        let asks = |written: &String| type_names.contains(&written.rsplit('.').next().unwrap()) && written.rsplit_once('.').map_or(!read.named.contains(written.as_str()), |(through, _)| read.named.contains(through));
        let via = read.calls.iter().filter(|call| call.2.iter().all(|hop| hop.starts_with('.'))).filter_map(|call| match &call.1 {
            Origin::Written(of) => of.as_ref(),
            Origin::Held(written) => Some(written).filter(|written| asks(written)),
            Origin::Made(_) => None,
        });
        let returned = read.funcs.iter().filter_map(|made| one(read.funcs.iter().filter(|other| other.0 == made.0).map(|other| &other.1)));
        let returned = returned.chain(read.methods.iter().filter_map(|method| one(declared(path, &method.0, &method.1).into_iter())));
        let written = via.chain(read.methods.iter().map(|method| &method.0)).chain(returned).chain(read.fields.iter().filter_map(|field| field.2.as_ref()));
        rows.extend(written.map(|of| of.trim_start_matches("[]")).filter(|of| *kept && !defines(read, of)).map(|of| (path.clone(), of.to_string(), reach(path, of))));
        for (line, origin, over, member, by) in &read.calls {
            let (mut stands, held) = start(path, origin);
            let mut notes: Vec<&'static str> = Vec::new();
            for hop in over {
                stands = match hop.strip_prefix('.') {
                    // 필드를 거친다. 그 이름의 필드가 적힌 타입까지 올라가 거기 적힌 타입으로 옮겨 선다. 타입을 읽지 못한 필드에서는 멈춘다.
                    Some(name) => {
                        let (here, _) = settle(&stands, name, true);
                        let next: BTreeSet<Stand> = here.iter().flat_map(|(at, _)| fields(at, name).into_iter().flatten().map(|of| stand(&at.0, of, at.2)).collect::<Vec<_>>()).collect();
                        notes.extend((!here.is_empty() && next.is_empty()).then_some("stopped at a field whose type is not read"));
                        next
                    }
                    // 거친 메서드마다 그 메서드가 돌려주는 타입으로 옮겨 선다. 타입을 정의한 파일 밖의 메서드를 거치면 그 표시를 달고 간다.
                    None => {
                        let (here, _) = settle(&stands, hop, false);
                        here.iter().flat_map(|(at, _)| holders(at).into_iter().filter_map(|(holder, beside)| one(declared(&holder, &at.1, hop).into_iter()).map(|of| stand(&holder, of, beside || at.2))).collect::<Vec<_>>()).collect()
                    }
                };
            }
            // 선 자리마다 그 타입의 메서드를 찾는다. 없으면 조상으로 올라가 찾는다. 타입을 정의한 파일 밖의 메서드나 그런 메서드가 돌려준 값을 거친 것이 끼어 정의 둘 이상에 닿으면 어느 쪽으로도 잇지 않는다.
            let (here, stops) = settle(&stands, member, false);
            notes.extend(stops);
            // 닿은 정의는 (파일, 주인, 그 파일에서 몇째)로 센다. 한 파일에 있어도 주인이 다르면 다른 정의다.
            let (mut found, mut beside, mut flagged, mut climbed): (BTreeSet<(String, String, usize)>, bool, bool, Option<&str>) = Default::default();
            for (at, from) in &here {
                for (holder, outside) in holders(at) {
                    let count = declared(&holder, &at.1, member).len();
                    found.extend((0..count).map(|nth| (holder.clone(), at.1.clone(), nth)));
                    beside |= count > 0 && outside;
                    flagged |= count > 0 && (outside || at.2);
                    climbed = climbed.or(Some(*from).filter(|from| count > 0 && !from.is_empty()));
                }
            }
            let to: BTreeSet<&String> = found.iter().map(|(file, ..)| file).filter(|_| !flagged || found.len() == 1).collect();
            links.extend(to.iter().map(|to| (path.clone(), *line, member.clone(), (*to).clone())));
            let outcome = if !to.is_empty() { "linked" } else if found.len() > 1 { "held back" } else { "not linked" };
            kinds.extend(notes.iter().map(|note| note.to_string()));
            kinds.extend(climbed.filter(|_| !to.is_empty()).map(|from| format!("climbed from {from}, linked")));
            let kind = match (origin, over.is_empty()) {
                (Origin::Held(_), _) => format!("package variable {held}, {outcome}"),
                _ if WIDE.contains(by) => format!("call {by}, {outcome}"),
                (Origin::Written(None), true) if *by == "second name" => "value call by the second name of a declaration, no value read".to_string(),
                (Origin::Written(None), true) => "typed call, no type read".to_string(),
                (Origin::Written(Some(of)), true) => {
                    let at = stands.first().unwrap();
                    let lost = sources.iter().any(|(other, source)| !source.1 && folder(other) == folder(&at.0) && !declared(other, &at.1, member).is_empty());
                    match to.first() {
                        Some(to) if *to == path => format!("typed call by a {by}, method in the same file"),
                        Some(_) if of.contains('.') => format!("typed call by a {by}, method in another package"),
                        Some(_) => format!("typed call by a {by}, method in a sibling file"),
                        None if beside => "typed call held back, method in several files".to_string(),
                        None if !of.contains('.') && typed_in.get(&(folder(path), clause.clone(), of.clone())).is_some_and(|files| files.len() > 1) => "typed call, type in several files".to_string(),
                        None if lost => "typed call, method only in a file set aside".to_string(),
                        None => "typed call, no method".to_string(),
                    }
                }
                _ => {
                    let far = stands.iter().any(|at| at.2);
                    if !to.is_empty() && matches!(origin, Origin::Made(called) if called.contains('.')) {
                        kinds.insert("value call linked, the function in another package".to_string());
                    }
                    kinds.extend((far && !to.is_empty()).then(|| "value call linked after a method written beside its type".to_string()));
                    kinds.extend((far && to.is_empty() && found.len() > 1).then(|| "value call held back after a method written beside its type".to_string()));
                    let outcome = if !to.is_empty() { "linked" } else if found.len() > 1 { "held back" } else if stands.is_empty() { "no value" } else { "no method" };
                    format!("value call {by}, {outcome}")
                }
            };
            kinds.insert(kind);
        }
    }
    assert_eq!(typed_rows, rows, "{what}: 타입 이름을 패키지에서 찾으라는 줄이 소스에서 구한 것과 다름");
    let through_types: BTreeSet<_> = confirmed(index.db()).unwrap().into_iter().filter(|link| member(&link.2)).map(|(file, line, name, _, to, ..)| (file, line, name, to)).collect();
    // 다르면 그 호출이 적힌 줄을 같이 보인다.
    let differing: Vec<String> = through_types.symmetric_difference(&links).map(|(file, line, ..)| format!("{file}:{line} {}", fs::read_to_string(index.root().join(file)).unwrap().lines().nth(line - 1).unwrap_or_default())).collect();
    assert_eq!(through_types, links, "{what}: 값의 타입을 거쳐 이어진 호출이 소스에서 구한 것과 다름: {differing:?}");
    let packages: HashSet<String> = texts("SELECT path FROM file WHERE path LIKE '%.go'").iter().map(|path| folder(path)).collect();
    let pointed = texts("SELECT other FROM import WHERE other IS NOT NULL");
    let stray: Vec<&String> = pointed.difference(&packages).collect();
    assert!(stray.is_empty(), "{what}: import 가 Go 파일이 바로 든 폴더가 아닌 곳을 가리킴: {stray:?}");
    let read = "SELECT 'symbol ' || kind FROM symbol UNION SELECT 'bound ' || binding FROM symbol WHERE binding IS NOT NULL
                UNION SELECT 'call ' || lexical FROM call UNION SELECT 'call to ' || t.binding FROM call c JOIN symbol t ON t.id = c.target
                UNION SELECT 'export ' || CASE name WHEN '' THEN 'package' ELSE 'name' END FROM export
                UNION SELECT 'import ' || CASE WHEN local IN ('', '.', '_') THEN local ELSE 'alias' END FROM import WHERE spec <> ''
                UNION SELECT 'import to ' || CASE other WHEN '' THEN 'root' ELSE 'folder' END FROM import WHERE other IS NOT NULL";
    kinds.into_iter().chain(texts(read)).collect()
}

/// Go 파일을 아무렇게나 고치는 시험이 한 번은 색인에 넣어야 하는 줄의 종류. 폴더로 풀린 import 와 저장소 폴더로 풀린 import 가 든다.
/// 묶인 곳 셋, 맨 바깥의 정의와 함수 안의 정의로 이어진 호출, 패키지 줄과 이름을 적은 내보내는 이름도 든다.
/// 패키지에서 찾은 이름은 정의한 파일이 없는 것, 하나인 것, 여럿인 것이 모두 들고, 파일을 넘는 확정 연결이 든다.
/// 패키지 이름을 거쳐 찾은 이름은 `package` 문의 이름으로 찾은 것과 import 에 붙인 이름으로 찾은 것(정의한 파일이 없는 것, 하나인 것, 여럿인 것)이 든다.
/// 어느 import 의 이름도 아닌 것, 두 import 의 이름인 것, 저장소 밖의 패키지에 붙인 이름인 것과, 점 import 로 찾은 이름, 대상을 거친 호출의 파일을 넘는 확정 연결도 든다.
/// 가져온 폴더가 정의했지만 소문자로 시작해 밖에서 보이지 않는 이름은 점 import 로 찾은 것이 든다.
/// 패키지 이름을 거쳐 찾은 그런 이름은 들지 않는다. 빌드에서 빠지는 파일이 줄을 적지 않게 된 뒤로 정해 둔 씨앗의 150걸음에서는 만나지 못한다(400걸음에서는 만난다).
/// 색인이 읽는 빌드에서 빠지는 파일은 이름, 빌드 줄, C 를 가져온 것으로 빠지는 것이 모두 들고, 빌드 줄이나 운영체제 이름을 적고도 남는 파일이 든다.
/// 빠지는 파일과 남는 한 파일이 같이 정의해 남는 파일로 이어진 이름과, 빠지는 파일만 정의해 이어지지 않은 이름도 든다.
/// 빠지는 파일이 묶이지 않은 이름을 부르거나 거치고도 패키지에서 찾으라는 줄을 적지 않은 것도 든다.
/// 값의 타입을 거친 호출은 리시버와 매개변수를 거친 것이 저마다 같은 파일의 메서드와 같은 패키지의 다른 파일의 메서드로 이어진 것, 매개변수에 적은 다른 패키지의 타입을 거쳐 이어진 것이 든다.
/// 이어지지 않은 것도 든다. 메서드를 두 파일이 적어 확정하지 않은 것, 타입을 두 파일이 정의한 것, 메서드가 빌드에서 빠지는 파일에만 있는 것, 메서드가 없는 것, 엔진이 타입을 읽지 않는 꼴이다.
/// 함수 안에서 타입을 적어 선언한 변수를 거친 호출은 같은 파일의 메서드와 같은 패키지의 다른 파일의 메서드로 이어진 것이 든다.
/// 호출이 돌려준 값을 거친 호출은 네 꼴이 든다. 함수나 메서드가 돌려준 값을 받은 이름을 거친 것과, 그 값을 바로 거친 것이다. 꼴마다 이어진 것, 메서드가 없는 것, 값의 타입을 모르는 것이 든다.
/// 다른 패키지의 함수가 돌려준 값을 거쳐 이어진 것, 타입을 정의한 파일 밖의 메서드가 돌려준 값을 거쳐 이어진 것과 그런 메서드가 둘이라 확정하지 않은 것, 선언의 둘째 이름이라 값을 받지 않은 것도 든다.
/// 구조체나 인터페이스 타입의 값에서 부른 호출은 바로 부른 것, 필드를 거친 것, 필드를 담아 선언한 이름을 거친 것, 메서드가 돌려준 값을 거친 것이 이어진 것으로 든다.
/// 끼워 넣은 타입으로 올라가 이어진 것(구조체, 인터페이스, 다른 패키지의 변수), 같은 패키지의 다른 파일에 적은 메서드나 같은 이름의 필드가 올라가지 못하게 한 것,
/// 끼워 넣은 타입이 둘 이상인 구조체에서 올라가 깊이가 가장 얕은 하나로 이어진 것과 그런 하나가 없어 잇지 않은 것, 타입을 읽지 못한 필드에서 멈춘 것도 든다.
/// 패키지 맨 바깥의 변수를 거친 호출은 그 변수가 같은 파일, 같은 패키지의 다른 파일, 다른 패키지에 있어 이어진 것과 같은 파일에서 호출로 선언해 이어진 것이 든다.
/// 두 파일이 선언한 것, 어느 파일도 선언하지 않은 것, 그 이름을 import 가 묶은 것, 가져오지 않은 이름 뒤에 적은 것은 이어지지 않은 것으로 든다.
/// import 를 하나도 풀지 못하거나 이름을 묶지 않거나 다른 파일로 잇지 않는 엔진은 여기서 걸린다.
const GO_ROWS: [&str; 94] = [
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
    "typed call held back, method in several files", "typed call, method only in a file set aside", "typed call, no method", "typed call, no type read", "typed call, type in several files",
    "typed call by a local, method in a sibling file", "typed call by a local, method in the same file",
    "value call by a name declared from a function, linked", "value call by a name declared from a function, no method", "value call by a name declared from a function, no value",
    "value call by a name declared from a method, held back", "value call by a name declared from a method, linked", "value call by a name declared from a method, no method", "value call by a name declared from a method, no value",
    "value call on a function's result, linked", "value call on a function's result, no method", "value call on a function's result, no value",
    "value call on a method's result, linked", "value call on a method's result, no method", "value call on a method's result, no value",
    "value call by the second name of a declaration, no value read", "value call linked, the function in another package",
    "value call linked after a method written beside its type", "value call held back after a method written beside its type",
    "call on a struct or interface, linked", "call on a struct or interface, not linked", "call on a struct or interface, held back",
    "call through a field, linked", "call through a field, not linked", "call by a name declared from a field, linked", "call after a method of a struct or interface, linked",
    "climbed from a struct to an embedded type, linked", "climbed from an interface to an embedded interface, linked", "climbed from a variable of another package to its type, linked",
    "climb stopped by a method in a sibling file", "climb stopped by a field of that name", "several embedded types, the shallowest one taken", "several embedded types, none or several at the shallowest depth", "stopped at a field whose type is not read",
    "package variable in its own file, linked", "package variable in a sibling file, linked", "package variable in another package, linked",
    "package variable declared from a call in its own file, linked", "package variable in several files, not linked", "package variable in no file, not linked",
    "package variable whose name an import binds, not linked", "package variable behind a name no import carries, not linked",
];

/// 씨앗과 걸음 수. 환경 변수로 바꿀 수 있다. 실패하면 씨앗과 걸음을 알려 준다.
fn seed_and_steps() -> (u64, usize) {
    let seed: u64 = std::env::var("SYNC_SEED").ok().and_then(|text| text.parse().ok()).unwrap_or(20261211);
    let steps: usize = std::env::var("SYNC_STEPS").ok().and_then(|text| text.parse().ok()).unwrap_or(150);
    (seed, steps)
}

/// 아무렇게나 고치기 전의 파일 여덟 개와 그 언어가 처음부터 두는 설정 파일.
fn plant(dice: &mut Dice, flavor: &Flavor, repo: &Path) {
    for (path, text) in flavor.planted {
        write(repo, path, text);
    }
    for folder in ["a", "b"] {
        for stem in &flavor.stems[..4] {
            write(repo, &format!("{folder}/{stem}.{}", flavor.ext), &(flavor.content)(dice));
        }
    }
}

/// 수정 하나를 아무렇게나 골라 디스크에 하고, 무엇을 했는지와 알림이 올 경로를 돌려준다. 할 수 없는 수정을 골랐으면 None 이다.
fn random_edit(dice: &mut Dice, flavor: &Flavor, repo: &Path) -> Option<(&'static str, Vec<PathBuf>)> {
    let (ext, content, tinker) = (flavor.ext, flavor.content, flavor.tinker);
    // 아래 폴더의 파일까지 고른다. Java 는 패키지 폴더(a/p)에 둔다.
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
            fs::write(&path, content(dice)).unwrap();
            ("내용 수정", vec![path])
        }
        4 if !existing.is_empty() => {
            let path = dice.pick(&existing).clone();
            fs::remove_file(&path).unwrap();
            ("파일 삭제", vec![path])
        }
        5 if !existing.is_empty() => {
            let path = dice.pick(&existing).clone();
            fs::create_dir_all(target.parent().unwrap()).unwrap();
            fs::rename(&path, &target).unwrap();
            ("파일 이름 변경", vec![path, target])
        }
        6 => ("설정 파일 변경", vec![(flavor.config)(dice, repo)]),
        7 => {
            let data = repo.join(format!("{}/{}", dice.pick(&FOLDERS), (flavor.other)(dice)));
            if fs::remove_file(&data).is_err() && data.parent().unwrap().is_dir() {
                fs::write(&data, "{}").unwrap();
            }
            ("색인하지 않는 파일 생성 또는 삭제", vec![data])
        }
        8 => {
            let (from, to) = (repo.join(dice.pick(&FOLDERS)), repo.join(dice.pick(&FOLDERS)));
            if !from.is_dir() || to.exists() {
                return None;
            }
            fs::rename(&from, &to).unwrap();
            ("폴더 이름 변경", vec![from, to])
        }
        9 => {
            let ignore = repo.join(".gitignore");
            match dice.roll(2) {
                0 => drop(fs::remove_file(&ignore)),
                _ => fs::write(&ignore, format!("{}/\n", dice.pick(&FOLDERS))).unwrap(),
            }
            ("무시 목록 변경", vec![ignore])
        }
        10 | 11 if !existing.is_empty() => {
            let path = dice.pick(&existing).clone();
            let text = fs::read_to_string(&path).unwrap();
            fs::write(&path, tinker(dice, &text)).unwrap();
            ("본문만 수정", vec![path])
        }
        12 if !existing.is_empty() => {
            // 본문만 고친 파일이 가져오는 이름이, 같이 고친 다른 파일 때문에 같은 반영에서 다른 곳으로 이어질 수 있다.
            let (one, other) = (dice.pick(&existing).clone(), dice.pick(&existing).clone());
            let text = fs::read_to_string(&one).unwrap();
            fs::write(&one, tinker(dice, &text)).unwrap();
            fs::write(&other, content(dice)).unwrap();
            ("본문만 고친 파일과 내용을 고친 파일", vec![one, other])
        }
        _ => {
            write(repo, target.strip_prefix(repo).unwrap().to_str().unwrap(), &content(dice));
            ("파일 추가 또는 덮어쓰기", vec![target])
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
    let (mut tinkered, mut narrowed, mut leaned) = (0, 0, 0);
    let (mut edits, mut rows): (std::collections::BTreeMap<&str, usize>, HashSet<String>) = Default::default();

    for step in 0..steps {
        let Some((what, events)) = random_edit(&mut dice, &flavor, &bench.repo) else { continue };
        // 넷에 하나는 다 가리지 않은 채로 다음 수정을 얹는다. 파일 하나만 가리거나 하나도 가리지 않는다.
        if dice.roll(4) == 0 {
            index.sync(Scan::Paths(&events)).unwrap();
            if dice.roll(2) == 0 {
                index.settle(1, galpi::index::SHARE).unwrap();
            }
            continue;
        }
        bench.check(&mut index, &events, &format!("씨앗 {seed} 걸음 {step} {what}"));
        *edits.entry(what).or_default() += 1;
        if flavor.by_package {
            rows.extend(linked_by_package(&index, &format!("씨앗 {seed} 걸음 {step} {what}")));
        }
        if flavor.ext == "java" {
            rows.extend(java_rows(&index));
        }
        // 본문만 고친 걸음에서 그 파일만 다시 가렸는지, 그때 다른 파일의 가려 둔 줄이 그 파일을 가리키고 있었는지 센다.
        if what == "본문만 수정" {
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
    eprintln!("씨앗 {seed}: 본문만 고친 걸음 {tinkered}, 그 파일만 다시 가린 걸음 {narrowed}, 그 가운데 다른 파일의 가려 둔 줄이 그 파일을 가리키던 걸음 {leaned}");
    // 그 파일만 다시 가리는 길이 한 번도 시험되지 않았으면 시험이 낡은 것이다. 정해 둔 씨앗에서만 본다. 다른 씨앗에서는 그런 걸음이 우연히 없을 수 있다.
    eprintln!("씨앗 {seed}: 대조한 수정 {edits:?}");
    assert!(few_links(&flavor) || std::env::var("SYNC_SEED").is_ok() || steps < 100 || leaned > 0, "본문만 고친 걸음에서, 다른 파일이 기대는 파일만 다시 가린 적이 없음");
    // Java checks the kinds of rows it read. If the generated content lacks a shape, the path that updates that row is not tested.
    let unread: Vec<&str> = JAVA_ROWS.into_iter().filter(|kind| !rows.contains(*kind)).collect();
    assert!(flavor.ext != "java" || std::env::var("SYNC_SEED").is_ok() || steps < 100 || unread.is_empty(), "한 번도 색인에 들지 않은 줄: {unread:?}");
    // 패키지 규칙으로 다시 구하는 언어는 읽은 줄의 종류를 본다. 만든 내용에 메서드나 import, 이어지는 호출이 빠지면 그 줄을 갱신하는 길이 시험되지 않는다.
    let unseen: Vec<&str> = GO_ROWS.into_iter().filter(|kind| !rows.contains(*kind)).collect();
    if flavor.by_package {
        let shown = ["asked", "through", "call across", "typed", "value", "call on", "call by", "call through", "call after", "package variable", "climb", "several", "stopped"];
        let mut seen: Vec<&String> = rows.iter().filter(|kind| shown.iter().any(|head| kind.starts_with(head))).collect();
        seen.sort();
        eprintln!("씨앗 {seed}: 패키지에서 찾은 줄의 종류 {seen:?}");
    }
    assert!(!flavor.by_package || std::env::var("SYNC_SEED").is_ok() || steps < 100 || unseen.is_empty(), "한 번도 색인에 들지 않은 줄: {unseen:?}");
}

/// 사용자의 git 설정을 읽지 않는 git(`tests/mcp.rs` 와 같다). 표준 출력을 돌려준다.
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

/// `main` 에 `files` 를 쓰고 커밋한 저장소와, 그 옆에 `git worktree add` 로 만든 worktree 들. 첫째가 `main` 이다.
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

/// 색인 파일과 그 옆의 SQLite 파일을 지운다.
fn remove_index(db: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", db.display()));
    }
}

/// 색인 파일의 `meta` 값.
fn meta_of(db: &Path, key: &str) -> String {
    reader(db).unwrap().query_row("SELECT value FROM meta WHERE key = ?1", [key], |row| row.get(0)).unwrap()
}

/// 색인을 기본 자리에 처음부터 만들거나 맞추고 다 가린다.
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

/// 옮겨 올 색인이 없거나 쓸 수 없으면 아무것도 놓지 않고, 그 worktree 는 처음부터 색인한다. 쓸 수 없는 것은 건너뛰고 다음 것을 본다.
#[test]
fn 옮겨_올_색인이_없거나_쓸_수_없으면_건너뛰고_없으면_처음부터_색인한다() {
    let bench = Bench::new("fallback");
    let solo = &worktrees(&bench.dir.join("solo"), &TWO_FILES, &[])[0];
    let db = default_db(solo).unwrap();
    assert!(!db.exists(), "다른 worktree 가 없으면 놓을 것이 없다");
    drop(indexed(solo));

    let empty = worktrees(&bench.dir.join("empty"), &[("README.md", "nothing to index\n")], &["second"]);
    drop(indexed(&empty[0]));
    // 다른 프로세스가 지금 옮기는 임시 파일은 수정 시각이 오래됐어도 지우지 않는다. 블록 복제(clonefile)는 원본의 수정 시각을 물려받는다.
    let moving = write(&empty[1], ".galpi/index.sqlite.seed-1", "");
    fs::File::options().write(true).open(&moving).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
    assert!(!default_db(&empty[1]).unwrap().exists(), "빈 색인은 옮기지 않는다");
    assert!(moving.exists(), "오래된 수정 시각만으로 남의 임시 파일을 지우지 않는다");

    let [main, other, third] = <[PathBuf; 3]>::try_from(worktrees(&bench.dir.join("three"), &TWO_FILES, &["other", "third"])).unwrap();
    drop(indexed(&main));
    let (main_db, other_db) = (main.join(".galpi/index.sqlite"), other.join(".galpi/index.sqlite"));
    let nothing = |why: &str| assert!(!default_db(&other).unwrap().exists(), "{why}: 아무것도 놓지 않는다");

    let mut holder = Connection::open(&main_db).unwrap();
    let held = holder.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate).unwrap();
    let began = std::time::Instant::now();
    nothing("쓰기 잠금을 오래 쥔 색인");
    assert!(began.elapsed() >= galpi::index::DONOR_WAIT, "쓰기가 끝나기를 기다렸다가 건너뛴다");
    drop(held);
    let mut index = Index::open(&other, &other_db).unwrap();
    index.sync(Scan::Everything).unwrap();
    settle(&mut index);
    assert_eq!(index.dump().unwrap(), rebuilt_at(&other, &bench.dir.join("fresh.sqlite")));
    drop(index);
    remove_index(&other_db);

    let stray = write(&other, ".galpi/index.sqlite-wal", "left behind");
    nothing("쓰기 기록만 남은 자리");
    fs::remove_file(stray).unwrap();

    let (format, root) = (meta_of(&main_db, "format"), meta_of(&main_db, "root"));
    let set = |key: &str, value: &str| assert_eq!(holder.execute("UPDATE meta SET value = ?2 WHERE key = ?1", [key, value]).unwrap(), 1);
    set("format", "0");
    nothing("형식이 다른 색인");
    set("format", &format);
    set("root", "/elsewhere");
    nothing("아직 다른 폴더의 그래프인 색인");

    // 앞의 것을 쓸 수 없으면 다음 worktree 의 색인을 옮긴다.
    drop(indexed(&third));
    let placed = default_db(&other).unwrap();
    assert_eq!(meta_of(&placed, "root"), third.to_str().unwrap());
    remove_index(&placed);
    set("root", &root);
    let placed = default_db(&other).unwrap();
    assert_eq!(meta_of(&placed, "root"), main.to_str().unwrap(), "체크아웃된 커밋이 같으면 git 이 적은 차례다");

    // 이름이 이미 있으면 먼저 놓인 파일이 그대로 남는다. 다른 프로세스가 열어 둔 색인을 갈아 치우지 않는다.
    let first = meta_of(&placed, "instance");
    let again = adopt(snapshot(&main_db, &main, &bench.dir.join("again.sqlite")).unwrap()).unwrap();
    place(again, &placed).unwrap();
    assert_eq!(meta_of(&placed, "instance"), first);
    assert!(!bench.dir.join("again.sqlite").exists());
}

#[test]
fn 다른_sqlite_파일은_색인으로_열어도_그대로_남는다() {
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
        let error = Index::open(&bench.repo, &path).err().expect("다른 SQLite 파일을 열었다");
        assert!(error.to_string().ends_with("is not an index file"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert!(!path.with_extension("sqlite-wal").exists());
    }
}

#[test]
fn 색인의_형식이_같아도_wal로_열고_이전_형식도_다시_만든다() {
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
fn 한_연결에서_색인하고_질의할_때는_메모리_db를_쓸_수_있다() {
    let bench = Bench::new("memory-db");
    bench.write("a.ts", "export function f() {}\nexport function g() { f(); }\nexport function h() { f(); }\n");
    let mut index = Index::open(&bench.repo, Path::new(":memory:")).unwrap();
    index.sync(Scan::Everything).unwrap();
    assert!(index.settle(SETTLE, 1).unwrap());
    assert_eq!(callers_of(&index, "f", "a.ts"), ["a.ts:2 confirmed", "a.ts:3 confirmed"]);
}

fn ask(name: &str) -> Request {
    Request { name: Some(name.to_string()), file: None, limit: 100, cursor: None, source: true, snippets: true }
}

/// 질의가 그래프를 읽지 않고 "아직 준비 중"으로 거절했는지.
fn refused_not_ready(answer: &serde_json::Value) -> bool {
    let shown = render(answer);
    let lines: Vec<&str> = shown.lines().skip(1).collect();
    answer["error"] == "not_ready" && lines == ["refreshing: all", "error not_ready: This worktree's graph is still being built. Ask again shortly."]
}

/// `fingerprint` 의 앞부분. 색인 파일마다 다른 값이다.
fn instance(index: &Index) -> String {
    fingerprint(index.db()).unwrap().split_once('.').unwrap().0.to_string()
}

/// worktree 폴더를 옮기면 그 안의 색인은 옛 폴더의 그래프다. 옮긴 폴더에서 처음 맞추기 전에는 답하지 않는다.
/// 처음 맞출 때는 알림이 없어도 모든 파일을 보므로, 옮기는 동안 고친 파일까지 처음부터 색인한 그래프와 같아진다.
#[test]
fn 폴더째_옮긴_worktree_의_색인은_처음_맞출_때_새로_색인한_그래프와_같아진다() {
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
    // 지켜보는 서버가 없는 동안 고친 파일이다. 알림이 오지 않는다.
    write(&moved, "a/m0.ts", "export function alpha() { beta(); }\nexport function beta() {}\n");
    write(&moved, "c/m9.ts", "import { alpha } from '../a/m0';\nexport function arrived() { alpha(); }\n");
    let mut index = Index::open(&moved, &moved.join(".galpi/index.sqlite")).unwrap();
    let answer = find(index.db(), index.root(), &ask("alpha"), &Pending::default(), || {}).unwrap();
    assert!(refused_not_ready(&answer), "옛 폴더의 그래프로 답하지 않는다: {answer}");

    let report = index.sync(Scan::Paths(&[])).unwrap();
    assert!(report.changed, "{report:?}");
    settle(&mut index);
    assert_ne!(instance(&index), before, "맞춘 뒤의 시점은 옮기기 전의 표식을 받지 않는다");
    let fresh = rebuilt_at(&moved, &bench.dir.join("fresh.sqlite"));
    assert_eq!(index.dump().unwrap(), fresh);
    both_ways(&index, "옮긴 폴더");
    let answer = find(index.db(), index.root(), &ask("arrived"), &Pending::default(), || {}).unwrap();
    assert!(answer.get("error").is_none() && answer["symbol"]["file"] == "c/m9.ts", "{answer}");
}

/// 처음 색인이 커밋되기 전의 빈 그래프로 "그런 정의는 없다"고 답하면 틀린 답이다. 아직 준비 중이라고 답한다.
#[test]
fn 처음_색인이_끝나기_전에는_없다고_하지_않고_준비_중이라고_답한다() {
    let bench = Bench::new("first");
    bench.write("lib.ts", "export function target() {}\n");
    bench.write("app.ts", "import { target } from './lib';\nexport function main() { target(); }\n");
    let mut index = Index::open(&bench.repo, &bench.dir.join("kept.sqlite")).unwrap();
    let starting = Pending { all: true, ..Pending::default() };
    let answer = find(index.db(), index.root(), &ask("target"), &starting, || {}).unwrap();
    assert!(refused_not_ready(&answer), "{answer}");
    // 처음 점검 중이 아니면 빈 그래프는 정말 비어 있는 것이다.
    let idle = find(index.db(), index.root(), &ask("target"), &Pending::default(), || {}).unwrap();
    assert!(idle.get("error").is_none() && idle["similar"].is_array(), "{idle}");
    // 처음 색인이 커밋되면 처음 점검이 끝나지 않았어도 답한다.
    index.sync(Scan::Everything).unwrap();
    let answer = find(index.db(), index.root(), &ask("target"), &starting, || {}).unwrap();
    assert!(answer.get("error").is_none() && answer["refreshing"]["scope"] == "all", "{answer}");
    assert_eq!(answer["total"]["confirmed_callers"], 1, "{answer}");
}

/// 겨눈 수정 하나를 디스크에 한다. 다른 파일이 부르는 정의 삭제, 반환 타입이나 첫 인자의 타입 변경, 다른 파일이 부르는 이름의 정의를 또 다른 파일에 더하기다.
/// 고를 곳은 `index` 의 그래프에서 찾는다. 겨눌 곳이 없으면 None 이다.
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
            Some(("다른 파일이 부르는 정의 삭제", vec![edit(&file, &kept)?]))
        }
        1 => {
            // Go 의 타입 정의도 자기 이름을 돌려준다고 적힌다(변환). 그 줄에는 고칠 반환 타입이 없어 고르지 않는다.
            let returning = rows("SELECT f.path, s.line, s.returns FROM symbol s JOIN file f ON f.id = s.file WHERE s.returns IS NOT NULL AND s.kind NOT IN ('type', 'interface') ORDER BY 1, 2, 3");
            if returning.is_empty() || dice.roll(2) == 0 {
                let typed = rows("SELECT path, 0, '' FROM file ORDER BY 1");
                let (from, to) = (flavor.retyped.0, *dice.pick(&flavor.retyped.1));
                let path = typed.iter().find_map(|(file, ..)| edit(file, &|text| text.contains(from).then(|| text.replacen(from, to, 1))))?;
                return Some(("첫 인자의 타입 변경", vec![path]));
            }
            let (file, line, returns) = dice.pick(&returning).clone();
            let (from, to) = (format!("{}{returns}", flavor.returns), format!("{}{}", flavor.returns, dice.pick(&RETURNED)));
            let retyped = |text: &str| {
                let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
                let at = lines.get_mut(line - 1).filter(|at| at.contains(&from) && from != to)?;
                *at = at.replacen(&from, &to, 1);
                Some(lines.join("\n") + "\n")
            };
            Some(("반환 타입 변경", vec![edit(&file, &retyped)?]))
        }
        2 if !across.is_empty() => {
            let (.., file, name, _) = dice.pick(&across).clone();
            let others: Vec<String> = rows("SELECT path, 0, '' FROM file ORDER BY 1").into_iter().map(|(path, ..)| path).filter(|path| *path != file).collect();
            if others.is_empty() {
                return None;
            }
            let added = |text: &str| Some(format!("{text}{}", (flavor.define)(&name)));
            Some(("다른 파일이 부르는 이름의 정의를 또 다른 파일에 더함", vec![edit(dice.pick(&others), &added)?]))
        }
        _ => None,
    }
}

/// 두 그래프가 같은지 보고, 다르면 다른 줄을 보이며 실패한다. 끊긴 연결도 실패다.
fn assert_same(got: &[String], want: &[String], what: &str) {
    if got != want {
        let only = |a: &[String], b: &[String]| a.iter().filter(|line| !b.contains(line)).cloned().collect::<Vec<_>>().join("\n  ");
        panic!("{what}: 그래프가 다름\n갱신한 쪽에만:\n  {}\n다시 색인한 쪽에만:\n  {}", only(got, want), only(want, got));
    }
    assert!(!got.iter().any(|line| line.contains("!끊김")), "{what}: 끊긴 연결");
}

/// 반영한 직후(다시 가리기 전)에 부른다. 그 worktree 를 처음부터 색인한 그래프 `want` 와 같은지 본다.
/// `touched` 면 질의의 답 셋(가리기 전, 가린 뒤, 그 자리에서 가린 답)이 같은지도 본다. 색인도 디스크도 그대로인 쪽은 앞 걸음에서 본 답과 같다.
fn agree(index: &mut Index, want: &[String], what: &str, touched: bool) {
    let unsettled = touched.then(|| answers(index));
    settle(index);
    if let Some(unsettled) = unsettled {
        assert_eq!(unsettled, both_ways(index, what), "{what}: 다시 가리기 전의 답이 가린 뒤의 답과 다름");
    }
    assert_same(&index.dump().unwrap(), want, what);
}

/// B 의 색인 파일을 지우고 `default_db` 로 다시 놓는다. 놓인 것은 A 의 색인이고, 맞추기 전에는 그것으로 답하지 않는다.
fn reseed(b: &Path, a: &Path) -> Index {
    remove_index(&b.join(".galpi/index.sqlite"));
    let placed = default_db(b).unwrap();
    assert_eq!(meta_of(&placed, "root"), a.to_str().unwrap(), "처음부터 색인하는 쪽으로 빠지지 않고 A 의 색인을 놓았다");
    let index = Index::open(b, &placed).unwrap();
    let theirs = format!("{}.", meta_of(&a.join(".galpi/index.sqlite"), "instance"));
    for name in ["keep", "alpha"] {
        let answer = find(index.db(), index.root(), &ask(name), &Pending::default(), || {}).unwrap();
        assert!(refused_not_ready(&answer), "옮겨 온 그래프로 답하지 않는다: {answer}");
        assert!(!answer["revision"]["index"].as_str().unwrap().starts_with(&theirs), "거절에 실린 시점도 A 의 것이 아니다: {answer}");
    }
    index
}

/// 옮겨 온 색인(A 의 그래프)의 확정 연결 가운데, 부르는 파일은 A 와 B 에서 바이트까지 같은데 부르는 정의가 B 를 처음부터 색인한 그래프에 없는 것의 수.
/// `design.md` 4절이 말하는 죽은 연결이 남을 자리다. 옮겨 온 뒤의 첫 `sync` 가 그 연결을 모두 지워야 한다.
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
fn 새_worktree_는_다른_worktree_의_색인에서_시작해도_처음부터_색인한_그래프와_같다() {
    seeded_like_fresh(typescript("seeded"));
}

#[test]
fn 파이썬_worktree_도_다른_worktree_의_색인에서_시작해도_처음부터_색인한_그래프와_같다() {
    seeded_like_fresh(python("seeded-py"));
}

#[test]
fn go_worktree_도_다른_worktree_의_색인에서_시작해도_처음부터_색인한_그래프와_같다() {
    seeded_like_fresh(go("seeded-go"));
}

#[test]
fn java_worktree_도_다른_worktree_의_색인에서_시작해도_처음부터_색인한_그래프와_같다() {
    seeded_like_fresh(java("seeded-java"));
}

/// `design.md` 4절의 대조 시험. 한 저장소의 worktree 둘(A, B)을 고치고, B 의 브랜치를 바꾸고, B 의 색인을 A 의 것에서 다시 옮겨 온다.
/// 걸음마다 두 색인 모두 그 worktree 를 처음부터 색인한 그래프와 같다.
fn seeded_like_fresh(flavor: Flavor) {
    let (seed, steps) = seed_and_steps();
    let mut dice = Dice(seed);
    let bench = Bench::new(flavor.name);
    let pair = bench.dir.join("pair");
    plant(&mut dice, &flavor, &pair.join("main"));
    // 아무렇게나 고치는 수정은 a, b, c 폴더만 건드린다. 이 파일이 있어 A 의 색인이 비지 않는다. 빈 색인은 옮기지 않는다.
    write(&pair.join("main"), &format!("keep.{}", flavor.ext), &format!("{}{}", flavor.head, (flavor.define)("keep")));
    let roots = worktrees(&pair, &[], &["other"]);
    let dbs: Vec<PathBuf> = roots.iter().map(|root| root.join(".galpi/index.sqlite")).collect();
    let fresh = [bench.dir.join("fresh-a.sqlite"), bench.dir.join("fresh-b.sqlite")];
    let mut a = indexed(&roots[0]);
    let mut b = reseed(&roots[1], &roots[0]);
    assert!(b.sync(Scan::Everything).unwrap().changed);
    // 그 worktree 를 처음부터 색인한 그래프. 파일이 달라진 걸음에서만 다시 만든다. 파일이 그대로면 처음부터 색인한 그래프도 그대로다.
    let mut wants = [rebuilt_at(&roots[0], &fresh[0]), rebuilt_at(&roots[1], &fresh[1])];
    agree(&mut a, &wants[0], "처음 색인한 A", true);
    agree(&mut b, &wants[1], "처음 옮겨 온 B", true);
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
                "B 브랜치 전환".to_string()
            }
            _ if dice.roll(2) == 0 => {
                (once, reseeds) = (false, reseeds + 1);
                drop(b);
                b = reseed(&roots[1], &roots[0]);
                hazards += dead_links(&b, &roots[0], &roots[1], &fresh[1]);
                assert!(b.sync(Scan::Everything).unwrap().changed, "옮겨 온 뒤의 첫 sync 는 그래프 시점을 올린다");
                "B 다시 옮겨 옴".to_string()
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
                        // B 는 맞추기 전에는 거절하고, 답했으면 맞춘 뒤의 시점이다. 옮겨 온 A 의 그래프로 답한 것이면 옮긴 것의 instance 를 단다.
                        let ready = answer.get("error").is_none() && answer["revision"]["index"].as_str().unwrap().starts_with(&format!("{}.", mine[side]));
                        assert!(ready || (side == 1 && refused_not_ready(answer)), "{}: {answer}", ["A", "B"][side]);
                    }
                }
                "B 다시 옮겨 옴, 그동안 A 를 고치고 두 worktree 에 물음".to_string()
            }
        };
        let what = format!("씨앗 {seed} 걸음 {step} {what}");
        for side in (0..2).filter(|&side| touched[side]) {
            wants[side] = rebuilt_at(&roots[side], &fresh[side]);
        }
        agree(&mut a, &wants[0], &format!("{what}: A"), touched[0]);
        agree(&mut b, &wants[1], &format!("{what}: B"), touched[1]);
        if once {
            for (index, (print, dump)) in [&a, &b].into_iter().zip(&before) {
                assert_eq!(fingerprint(index.db()).unwrap() != *print, index.dump().unwrap() != *dump, "{what}: 지문과 그래프가 따로 바뀜");
            }
        }
    }
    eprintln!("씨앗 {seed}: 다시 옮겨 온 걸음 {reseeds}(그동안 A 를 고친 걸음 {overlapped}), 죽은 연결이 남을 자리 {hazards}, 겨눈 수정 {aimed:?}");
    // 죽은 연결이 남을 자리를 한 번도 만나지 않았으면 시험이 그 경우를 보지 못한 것이다. 정해 둔 씨앗에서만 본다.
    assert!(few_links(&flavor) || std::env::var("SYNC_SEED").is_ok() || steps < 100 || hazards > 0, "옮겨 온 색인에서 죽은 연결이 남을 자리를 만나지 못함");
    assert!(few_links(&flavor) || std::env::var("SYNC_SEED").is_ok() || steps < 100 || aimed.len() == 4, "겨눈 수정 가운데 한 번도 하지 못한 것이 있음: {aimed:?}");
    if flavor.by_package {
        linked_by_package(&a, &format!("씨앗 {seed} A"));
        linked_by_package(&b, &format!("씨앗 {seed} B"));
    }
}

/// 그래프 전체의 지문. 시점마다 줄을 다 들고 있지 않으려고 줄 목록을 해시로 줄인다.
fn graph_hash(index: &Index) -> u64 {
    let mut hasher = DefaultHasher::new();
    index.dump().unwrap().hash(&mut hasher);
    hasher.finish()
}

/// 놓일 때 멈춤 표시를 켠다. 단언이 실패해 풀려도 함께 도는 스레드가 끝나게 한다.
struct Stop<'a>(&'a AtomicBool);

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// 다른 worktree 의 색인을 옮기는 길(`snapshot` 뒤 `adopt`)은, 그 색인이 쉬지 않고 고쳐지고 가려지고 체크포인트되는 동안에도
/// 온전한 파일을 만들고, 그 파일의 그래프는 그 색인이 커밋한 시점 가운데 하나와 같다.
#[test]
fn 쓰는_중인_색인을_옮겨도_옮긴_것은_그_색인이_커밋한_한_시점이다() {
    let (seed, _) = seed_and_steps();
    let (flavor, mut dice) = (typescript("snapshot"), Dice(seed));
    let bench = Bench::new(flavor.name);
    plant(&mut dice, &flavor, &bench.repo);
    // 아무렇게나 고치는 수정은 a, b, c 폴더만 건드린다. 이 파일이 있어 색인이 비지 않는다. 빈 색인은 옮기지 않는다.
    bench.write("keep.ts", "export function keep() {}\n");
    let mut index = bench.open();
    let donor = bench.dir.join("kept.sqlite");
    // 커밋마다 자동 체크포인트가 쓰기 기록을 본 파일에 옮겨 적는다. 옮기는 일과 겹치게 하려는 것이다.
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
        // 쓰기 잠금 없이 체크포인트를 하는 다른 연결. 옮기는 동안 본 파일에 페이지를 옮겨 적을 수 있다.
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
            assert!(!bench.dir.join("staged.sqlite").exists(), "놓은 뒤에는 임시 이름이 남지 않는다");
            let checked: String = reader(&copy).unwrap().query_row("PRAGMA integrity_check", [], |row| row.get(0)).unwrap();
            assert_eq!(checked, "ok", "옮긴 것 {n}");
        }
        drop(stop);
    });
    let committed = committed.into_inner().unwrap();
    for n in 0..copies {
        let copy = Index::open(&bench.repo, &bench.dir.join(format!("copy-{n}.sqlite"))).unwrap();
        assert!(committed.contains(&graph_hash(&copy)), "옮긴 것 {n} 이 그 색인이 커밋한 어느 시점과도 다름 (커밋한 시점 {} 개)", committed.len());
    }
}

#[test]
fn 시점을_확인한_뒤에_끝난_갱신은_그_읽기에_보이지_않는다() {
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
    };
    let callers = |answer: &serde_json::Value| answer["callers"].as_array().unwrap().clone();
    let idle = Pending::default();

    let whole = find(&db, &root, &ask(100, None), &idle, || {}).unwrap();
    let first = find(&db, &root, &ask(5, None), &idle, || {}).unwrap();
    assert_eq!((callers(&whole).len(), callers(&first).len()), (6, 2));

    // 둘째 페이지가 시점을 확인한 직후에, 호출하는 곳을 모두 없애는 갱신을 끼워 넣는다.
    let second = find(&db, &root, &ask(100, Some(&first["cursor"])), &idle, || {
        fs::write(&app, "export const nothing = 1;\n").unwrap();
        assert!(index.sync(Scan::Paths(std::slice::from_ref(&app))).unwrap().changed);
    })
    .unwrap();
    assert_eq!(second["revision"], first["revision"]);
    assert_eq!([callers(&first), callers(&second)].concat(), callers(&whole), "둘째 페이지는 확인한 시점의 내용이다");

    // 그 읽기가 끝난 뒤에는 새 시점이다. 옛 표식은 거절된다.
    let after = find(&db, &root, &ask(100, None), &idle, || {}).unwrap();
    assert_ne!(after["revision"], first["revision"]);
    assert_eq!(callers(&after).len(), 0);
    let refused = find(&db, &root, &ask(100, Some(&first["cursor"])), &idle, || {}).unwrap();
    assert_eq!(refused["error"], "revision_changed");
    assert!(refused.get("callers").is_none());
    assert_eq!(render(&refused).lines().count(), 2, "거절은 시점 줄과 거절 줄뿐이다");
    // 무엇을 냈는지가 빠진 옛 꼴의 표식은 이 서버가 준 것이 아니다.
    let old = json!(format!("5.{}.{}", after["revision"]["commit"].as_str().unwrap(), after["revision"]["index"].as_str().unwrap()));
    assert_eq!(find(&db, &root, &ask(100, Some(&old)), &idle, || {}).unwrap()["error"], "bad_cursor");

    // 색인한 뒤에 바뀐 파일의 내용을 지금 시점의 소스처럼 보여 주지 않는다.
    fs::write(&lib, "export function target() {\n  return 2;\n}\n").unwrap();
    let stale = find(&db, &root, &ask(100, None), &idle, || {}).unwrap();
    assert!(stale["source"][0].get("text").is_none() && stale["source"][0].get("unavailable").is_some(), "{stale}");
    let shown = render(&stale);
    assert_eq!(shown.lines().skip(1).collect::<Vec<_>>(), ["lib.ts:1-3 function target", "1-3 unavailable: the file changed after it was indexed", "callers: 0 confirmed, 0 unconfirmed"]);
    assert!(shown.ends_with("unconfirmed\n"), "줄마다 줄바꿈으로 끝나고 빈 줄은 없다: {shown:?}");

    // 갱신이 끝나지 않은 범위를 밝힌다.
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
fn 같은_이름이_몇_파일에_있으면_파일마다_답하고_많은_파일에_있으면_고르게_한다() {
    let bench = Bench::new("matches");
    bench.write("a.ts", "export function run() {}\n");
    bench.write("b.ts", "export function run() {}\nexport class Job { run() { return run(); } }\n");
    bench.write("c.ts", "import { run } from './a';\nimport { Job } from './b';\nexport const go = (job: Job, loose: any) => { run(); job.run(); loose.run(); };\n");
    // hop 은 네 파일에, skip 은 다섯 파일에 있다.
    for n in 1..=5 {
        bench.write(&format!("many/{n}.ts"), if n < 5 { "export function hop() {}\nexport function skip() {}\n" } else { "export function skip() {}\n" });
    }
    let index = bench.open();
    let query = |name: &str, file: Option<&str>, cursor: Option<&str>| {
        let request = Request { name: Some(name.to_string()), file: file.map(str::to_string), limit: 100, cursor: cursor.map(str::to_string), source: true, snippets: true };
        find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap()
    };
    let ask = |file: Option<&str>| query("run", file, None);
    let places = |answer: &serde_json::Value| -> Vec<String> {
        let callers = answer["callers"].as_array().unwrap().iter();
        callers.map(|caller| format!("{}:{} {}", caller["file"].as_str().unwrap(), caller["line"], caller["certainty"].as_str().unwrap())).collect()
    };

    // 두 파일에 있으면 파일마다 한 갈래다. 갈래는 제 정의로 확정된 곳만 싣는다. 미확정(loose.run())은 어느 갈래에도 싣지 않고 수만 갈래마다 적는다.
    let call = "3 go | export const go = (job: Job, loose: any) => { run(); job.run(); loose.run(); };";
    let several = render(&ask(None));
    // 표식의 글자는 정해진 것이 아니다. 표식 앞까지만 견준다.
    assert_eq!(
        several.lines().skip(1).map(|line| line.split_once(" cursor ").map_or(line, |(before, _)| before)).collect::<Vec<_>>(),
        [
            "\"run\" is defined in 2 files",
            "a.ts:1-1 function run",
            "1| export function run() {}",
            "callers: 1 confirmed, 1 unconfirmed",
            "c.ts",
            &format!("  {call}"),
            "more: 1 omitted; file a.ts",
            "b.ts:1-1 function run",
            "b.ts:2-2 method Job.run",
            "1| export function run() {}",
            "2| export class Job { run() { return run(); } }",
            "callers: 2 confirmed, 1 unconfirmed",
            "b.ts",
            "  2 Job.run | export class Job { run() { return run(); } }",
            "c.ts",
            &format!("  {call}"),
            "more: 1 omitted; file b.ts",
        ]
    );
    // 갈래의 표식을 그 파일과 함께 보내면 갈래가 싣지 않은 것이 이어진다. 파일 없이 보내면 그 표식은 쓸 수 없다.
    let cursor = several.lines().find_map(|line| line.strip_prefix("more: 1 omitted; file a.ts cursor ")).unwrap();
    assert_eq!(places(&query("run", Some("a.ts"), Some(cursor))), ["c.ts:3 unconfirmed"]);
    let refused = query("run", None, Some(cursor));
    assert_eq!(refused["error"], "bad_cursor", "{refused}");

    // 네 파일까지는 파일마다 답하고, 그보다 많으면 정의 목록만 주고 고르게 한다.
    let four = render(&query("hop", None, None));
    assert_eq!(four.lines().nth(1), Some("\"hop\" is defined in 4 files"));
    assert_eq!(four.lines().filter(|line| line.starts_with("callers: ")).count(), 4, "{four}");
    assert_eq!(
        render(&query("skip", None, None)).lines().skip(1).collect::<Vec<_>>(),
        ["\"skip\" is defined in 5 files; pass `file` to choose one", "many/1.ts:2-2 function", "many/2.ts:2-2 function", "many/3.ts:2-2 function", "many/4.ts:2-2 function", "many/5.ts:1-1 function"]
    );

    // a.ts 의 run: 가져와서 이름만으로 부른 곳은 확정이고, 타입을 모르는 대상을 거쳐 부른 곳(loose.run())은 어느 run 인지 모르니 미확정이다.
    // 타입을 적은 대상을 거쳐 부른 곳(job.run())은 Job 의 run 으로 정해졌으므로 여기 나오지 않는다.
    let a = ask(Some("a.ts"));
    assert_eq!(places(&a), ["c.ts:3 confirmed", "c.ts:3 unconfirmed"]);
    assert_eq!(a["unconfirmed_candidates"]["count"], 3);
    // 글로는 미확정을 확정 뒤에 따로 묶고, 그 앞에 이름이 같은 정의를 후보로 적는다.
    assert_eq!(
        render(&a).lines().skip(3).collect::<Vec<_>>(),
        [
            "callers: 1 confirmed, 1 unconfirmed",
            "c.ts",
            &format!("  {call}"),
            "unconfirmed: the receiver's type is unknown; 3 definitions are named run",
            "  candidate a.ts:1 function",
            "  candidate b.ts:1 function",
            "  candidate b.ts:2 method in Job",
            "c.ts",
            &format!("  {call}"),
        ]
    );
    // b.ts 의 run 은 함수와 메서드 둘이다. 같은 파일 안에서 이름만으로 부른 곳은 함수로, job.run() 은 메서드로 확정된다.
    let b = ask(Some("b.ts"));
    assert_eq!(places(&b), ["b.ts:2 confirmed", "c.ts:3 confirmed", "c.ts:3 unconfirmed"]);
    assert_eq!(b["symbol"]["definitions"].as_array().unwrap().len(), 2);

    // 그 파일에 없으면 이름이 비슷한 정의를 어느 파일의 것이든 준다.
    let nowhere = ask(Some("nowhere.ts"));
    assert!(nowhere.get("symbol").is_none() && nowhere.get("matches").is_none(), "{nowhere}");
    assert_eq!(nowhere["total"]["similar"], 3);
    assert_eq!(nowhere["similar"][2], json!({ "name": "run", "kind": "method", "file": "b.ts", "line": 2, "in": "Job" }));
}

#[test]
fn 색인한_뒤에_바뀐_파일의_줄은_호출하는_곳에_싣지_않는다() {
    let bench = Bench::new("snippets");
    bench.write("lib.ts", "export function target() {\n  return 1;\n}\n");
    bench.write("kept.ts", "import { target } from './lib';\nexport function kept() {\n    return target();  \n}\n");
    // 길이를 글자로 세는지 보려고 한 글자가 여러 바이트인 글을 넣는다.
    let long = format!("export function long() {{ return [target(), \"{}\"]; }}", "가".repeat(200));
    bench.write("long.ts", &format!("import {{ target }} from './lib';\n{long}\n"));
    let edited = bench.write("edited.ts", "import { target } from './lib';\nexport function edited() { return target(); }\n");
    let index = bench.open();
    // 색인에 반영하지 않고 디스크의 파일만 고친다. 호출이 한 줄 밀렸다.
    fs::write(&edited, "// moved\nimport { target } from './lib';\nexport function edited() { return target(); }\n").unwrap();
    let ask = |snippets: bool| {
        let request = Request { name: Some("target".to_string()), file: None, limit: 100, cursor: None, source: false, snippets };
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
        ["callers: 3 confirmed, 0 unconfirmed", "edited.ts (changed since indexed)", "  2 edited", "kept.ts", "  3 kept | return target();", "long.ts", &format!("  2 long | {cut}")]
    );

    // 줄의 소스를 빼면 호출한 파일을 읽지 않는다. 바뀌었는지도 말하지 않는다.
    let bare = ask(false);
    assert!(bare.get("changed").is_none(), "{bare}");
    assert_eq!(texts(&bare), [("edited.ts:2".to_string(), None), ("kept.ts:3".to_string(), None), ("long.ts:2".to_string(), None)]);
}

#[test]
fn 긴_소스_줄은_글자_수로_자르고_잘라_낸_글자_수를_적는다() {
    let bench = Bench::new("wide");
    // 줄의 틀(들여쓰기, 이름, 따옴표)이 15자다. 길이를 글자로 세는지 보려고 한 줄은 한 글자가 여러 바이트인 글로 채운다.
    let line = |name: char, width: usize, fill: &str| format!("  const {name} = \"{}\";", fill.repeat(width - 15));
    let lines = [line('a', 400, "x"), line('b', 401, "x"), line('c', 1000, "x"), line('d', 515, "가")];
    bench.write("a.ts", &format!("export function wide() {{\n{}\n}}\n", lines.join("\n")));
    bench.write("b.ts", "export function wide() {}\n");
    let index = bench.open();
    let query = |file: Option<&str>, limit: usize, cursor: Option<&str>| {
        let request = Request { name: Some("wide".to_string()), file: file.map(str::to_string), limit, cursor: cursor.map(str::to_string), source: true, snippets: true };
        render(&find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap())
    };
    // 답에 실린 a.ts 의 2~5줄.
    let shown = |answer: &str| -> Vec<String> { answer.lines().filter(|line| ('2'..='5').any(|number| line.starts_with(&format!("{number}| ")))).map(str::to_string).collect() };
    // 400자인 줄은 그대로고, 넘는 줄은 앞 400자 뒤에 잘라 낸 글자 수가 온다. 들여쓰기는 남는다.
    let kept = |line: &str, left: usize| format!("{}…[+{left} chars]", line.chars().take(400).collect::<String>());
    let expected = [format!("2| {}", lines[0]), format!("3| {}", kept(&lines[1], 1)), format!("4| {}", kept(&lines[2], 600)), format!("5| {}", kept(&lines[3], 115))];

    // 한 파일의 답, 파일마다 나눠 답한 갈래, 이어받은 페이지가 같은 줄을 같게 자른다.
    assert_eq!(shown(&query(Some("a.ts"), 100, None)), expected);
    let several = query(None, 100, None);
    assert_eq!(several.lines().nth(1), Some("\"wide\" is defined in 2 files"));
    assert_eq!(shown(&several), expected);
    // 첫 페이지가 정의의 첫 줄에서 멈추면 긴 줄은 모두 이어받은 페이지에 온다.
    let first = query(Some("a.ts"), 1, None);
    assert!(shown(&first).is_empty(), "{first}");
    let cursor = first.lines().last().and_then(|line| line.split_once(" cursor ")).unwrap().1;
    assert_eq!(shown(&query(Some("a.ts"), 100, Some(cursor))), expected);
}

#[test]
fn 주인을_붙여_물으면_같은_파일의_이름이_같은_정의_가운데_그_주인의_것만_답한다() {
    let bench = Bench::new("owner");
    bench.write("lib.ts", "export class A {\n  run() {}\n}\nexport class B {\n  run() {}\n}\n");
    bench.write("app.ts", "import { A, B } from './lib';\nexport function go(a: A, b: B, loose: any) {\n  a.run();\n  b.run();\n  loose.run();\n}\n");
    let index = bench.open();
    let ask = |name: &str| {
        let request = Request { name: Some(name.to_string()), file: None, limit: 100, cursor: None, source: true, snippets: false };
        find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap()
    };
    let places = |answer: &serde_json::Value| -> Vec<String> {
        let callers = answer["callers"].as_array().unwrap().iter();
        callers.map(|caller| format!("{}:{} {}", caller["file"].as_str().unwrap(), caller["line"], caller["certainty"].as_str().unwrap())).collect()
    };
    // 가려 둔 것을 읽을 때와 그 자리에서 가릴 때의 답이 같아야 한다. 가려 둔 것은 정의가 있는 파일까지만 적혀 있어 주인을 나누지 못한다.
    for judged in [false, true] {
        if judged {
            index.db().execute("INSERT INTO stale (file, seed) VALUES (0, 0)", []).unwrap();
        }
        assert_eq!(places(&ask("run")), ["app.ts:3 confirmed", "app.ts:4 confirmed", "app.ts:5 unconfirmed"], "그 자리에서 가렸나: {judged}");
        let a = ask("A.run");
        assert_eq!(places(&a), ["app.ts:3 confirmed", "app.ts:5 unconfirmed"], "그 자리에서 가렸나: {judged}");
        assert_eq!(a["symbol"], json!({ "name": "run", "file": "lib.ts", "definitions": [{ "file": "lib.ts", "line": 2, "end_line": 2, "kind": "method", "in": "A" }] }));
        assert_eq!(a["total"], json!({ "source_lines": 1, "confirmed_callers": 1, "unconfirmed_callers": 1 }));
        assert_eq!(places(&ask("B.run")), ["app.ts:4 confirmed", "app.ts:5 unconfirmed"], "그 자리에서 가렸나: {judged}");
        let none = ask("C.run");
        assert!(none.get("symbol").is_none(), "{none}");
        assert_eq!((&none["name"], &none["total"]["similar"]), (&json!("C.run"), &json!(2)));
    }
    index.db().execute("DELETE FROM stale WHERE file = 0", []).unwrap();
}

type Edge = (String, u64, String, String);

/// 확정으로 이어진 호출 전부: (호출한 파일, 줄, 정의가 있는 파일, 정의의 이름). 정의마다 물어 모은 것과 한꺼번에 뽑은 것이 같은지도 본다.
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
        let mut request = Request { name: Some(name.clone()), file: Some(file.clone()), limit: 1000, cursor: None, source: true, snippets: false };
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

/// 정의 하나를 부르는 곳: "파일:줄 확정인가"
fn callers_of(index: &Index, name: &str, file: &str) -> Vec<String> {
    let request = Request { name: Some(name.to_string()), file: Some(file.to_string()), limit: 100, cursor: None, source: true, snippets: false };
    let answer = find(index.db(), index.root(), &request, &Pending::default(), || {}).unwrap();
    let callers = answer["callers"].as_array().unwrap().iter();
    callers.map(|caller| format!("{}:{} {}", caller["file"].as_str().unwrap(), caller["line"], caller["certainty"].as_str().unwrap())).collect()
}

/// 측정(`measure/calls.sh`)은 확정 호출을 한꺼번에 뽑아 컴파일러의 답과 대조한다. 뽑은 것이 질의의 답과 다르면 측정이 엉뚱한 것을 잰다.
#[test]
fn 한꺼번에_뽑은_확정_호출은_질의가_답하는_확정_호출과_같다() {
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
            // 가져온 이름, 다른 이름으로 다시 내보낸 이름, default 로 가져온 이름, 값을 담은 변수 made.
            // 내보내지 않는 helper, 매개변수 work 는 잇지 않는다. 바로 만든 인스턴스의 멤버(new Box().run())는 잇는다.
            edge("app/main.ts", 4, "lib/util.ts", "Box"),
            edge("app/main.ts", 4, "lib/util.ts", "made"),
            edge("app/main.ts", 4, "lib/util.ts", "main"),
            edge("app/main.ts", 4, "lib/util.ts", "run"),
            edge("app/main.ts", 4, "lib/util.ts", "work"),
            // 통째로 가져온 이름을 거친 호출, 가져온 클래스와 객체의 멤버.
            // 타입을 적은 매개변수 box 를 거친 호출(box.stop())은 그 타입의 멤버로 잇는다.
            // 없는 이름 lib.rest, 클래스 이름으로 부른 인스턴스 메서드 Box.run, 타입이 any 인 매개변수 lib 을 거친 호출은 잇지 않는다.
            edge("app/main.ts", 5, "lib/util.ts", "Box"),
            edge("app/main.ts", 5, "lib/util.ts", "cut"),
            edge("app/main.ts", 5, "lib/util.ts", "make"),
            edge("app/main.ts", 5, "lib/util.ts", "stop"),
            edge("app/main.ts", 5, "lib/util.ts", "work"),
            edge("app/main.ts", 7, "app/main.ts", "job"),
            edge("app/main.ts", 7, "app/main.ts", "shadow"),
            edge("lib/util.ts", 1, "lib/util.ts", "helper"),
            edge("lib/util.ts", 3, "lib/util.ts", "work"),
            // this 를 거친 호출은 그 클래스의 멤버로 잇는다.
            edge("lib/util.ts", 4, "lib/util.ts", "Box"),
            edge("lib/util.ts", 4, "lib/util.ts", "stop"),
            edge("lib/util.ts", 4, "lib/util.ts", "work"),
            edge("lib/util.ts", 6, "lib/util.ts", "made"),
        ]
    );

    // 대상이 무엇인지 정한 호출은 이름만 같은 다른 정의의 미확정 호출로 답하지 않는다.
    bench.write("app/other.ts", "export const tools = { cut() {} };\nexport function job() {}\nexport class Box { stop() {} }\n");
    let mut index = bench.open();
    index.sync(Scan::Everything).unwrap();
    // kit.cut() 은 lib/util.ts 의 cut 으로, lib.job() 은 work 로, box.stop() 은 lib/util.ts 의 Box 의 stop 으로 정해졌다.
    // 타입이 any 인 매개변수를 거친 lib.job() 만 미확정이다.
    assert_eq!(callers_of(&index, "cut", "app/other.ts"), Vec::<String>::new());
    assert_eq!(callers_of(&index, "job", "app/other.ts"), ["app/main.ts:6 unconfirmed"]);
    assert_eq!(callers_of(&index, "stop", "app/other.ts"), Vec::<String>::new());
}

/// `docs/design.md` 2절: 대상의 타입이 소스에 적혀 있으면 그 타입과 조상에서 멤버를 찾아 확정한다.
#[test]
fn 적힌_타입을_따라가_멤버까지_잇는다() {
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
    // 조상이 다른 파일에 있다. 속성 repo 의 타입 이름(Store)은 속성을 선언한 파일에서 푼다.
    bench.write(
        "app/child.ts",
        "import { Service } from './service';\n\
         export class Child extends Service { go(self: Child) { this.repo.find(); this.run(); self.shared(); } }\n",
    );
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            // 조상(Service)이 선언한 속성과 메서드, 조상의 조상(Base)의 메서드.
            edge("app/child.ts", 2, "app/service.ts", "run"),
            edge("app/child.ts", 2, "lib/base.ts", "shared"),
            edge("app/child.ts", 2, "lib/repo.ts", "find"),
            // 생성자 안에서 부른 super() 는 호출이 아니다. 타입을 적은 매개변수 plain 은 그 타입의 멤버로 잇는다.
            edge("app/service.ts", 5, "lib/repo.ts", "find"),
            // this 의 멤버가 이 클래스에 없으면 조상에서 찾는다. super 도 조상이다.
            // this.repo 는 생성자 매개변수 속성이고 타입은 다른 이름으로 다시 내보낸 Repo 다. Repo 에 없는 shared 는 Repo 의 조상에서 찾는다.
            // this.repo.find() 는 이 클래스의 find 가 아니라 속성의 타입(Repo)의 find 다.
            edge("app/service.ts", 7, "lib/base.ts", "shared"),
            edge("app/service.ts", 7, "lib/repo.ts", "find"),
            // 인터페이스의 메서드와 그 조상 인터페이스의 메서드, 가져온 변수(new 로 담은 값, export default new), 바로 만든 인스턴스.
            edge("app/service.ts", 8, "lib/base.ts", "open"),
            edge("app/service.ts", 8, "lib/base.ts", "send"),
            edge("app/service.ts", 8, "lib/base.ts", "shared"),
            edge("app/service.ts", 8, "lib/repo.ts", "Repo"),
            edge("app/service.ts", 8, "lib/repo.ts", "find"),
            // 9줄은 잇지 않는다. Repo 가 같은 이름의 속성(hidden)을 선언했으면 조상의 메서드로 올라가지 않는다.
            // static 속성(pool), 타입이 any 인 매개변수(loose), 매개변수에 든 클래스(new Made())도 잇지 않는다.
            // 함수 안의 변수는 new 로 담은 값의 타입이다. 안쪽에서 다시 묶은 이름은 안쪽의 타입을 따른다. Port 에 없는 find 는 잇지 않는다.
            edge("app/service.ts", 10, "lib/base.ts", "send"),
            edge("app/service.ts", 10, "lib/repo.ts", "Repo"),
            edge("app/service.ts", 10, "lib/repo.ts", "find"),
            edge("lib/repo.ts", 3, "lib/repo.ts", "Repo"),
            edge("lib/repo.ts", 4, "lib/repo.ts", "Repo"),
        ]
    );

    // 타입을 따라가 정해진 호출은 이름만 같은 다른 정의의 미확정 호출로 답하지 않는다. 정하지 못한 호출만 미확정이다.
    bench.write("app/other.ts", "export class Other { find() {} hidden() {} shared() {} }\n");
    let mut index = bench.open();
    index.sync(Scan::Everything).unwrap();
    assert_eq!(callers_of(&index, "shared", "app/other.ts"), Vec::<String>::new());
    assert_eq!(callers_of(&index, "find", "app/other.ts"), ["app/service.ts:9 unconfirmed", "app/service.ts:10 unconfirmed"]);
    assert_eq!(callers_of(&index, "hidden", "app/other.ts"), ["app/service.ts:9 unconfirmed"]);
}

/// `docs/design.md` 2절: 대상이 함수가 돌려준 값이면 그 값을 낸 호출이 이어진 정의의 반환 타입에서 멤버를 찾아 확정한다.
#[test]
fn 파이썬의_import_와_타입을_따라가_멤버까지_잇는다() {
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
    // ns 에는 __init__.py 가 없다. 그래도 패키지다.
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
    // 이름이 같은 클래스를 함수마다 정의했다. 클래스를 부른 호출은 범위로 가려 잇고, 그 값의 멤버는 어느 클래스의 것인지 가리지 못해 잇지 않는다.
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
            edge("app/local.py", 8, "app/local.py", "Box"),
            // both 는 Root 와 B 에 있다. 부모를 따라가는 차례는 Both, A, B, Root 라서 B 의 것이다. 적힌 차례대로 깊이 먼저 가면 Root 가 되어 틀린다.
            edge("app/main.py", 12, "pkg/right.py", "both"),
            edge("app/main.py", 12, "pkg/root.py", "root"),
            // 속성 engine 은 클래스를 담은 속성(client_class)을 부른 값이다. Engine 은 패키지의 __init__.py 가 다시 내보낸 이름이다.
            edge("app/main.py", 13, "pkg/core.py", "connect"),
            edge("app/main.py", 14, "pkg/core.py", "connect"),
            // with 로 받은 이름은 __enter__ 가 돌려준 값이다.
            edge("app/main.py", 15, "pkg/core.py", "execute"),
            edge("app/main.py", 17, "pkg/core.py", "connect"),
            edge("app/main.py", 17, "pkg/core.py", "execute"),
            // 점으로 적은 타입(pkg.core.Conn).
            edge("app/main.py", 18, "pkg/core.py", "execute"),
            // 패키지에서 가져온 이름이 하위 모듈이다. __init__.py 가 없는 폴더(ns)와 있는 폴더(app).
            edge("app/main.py", 19, "ns/tools.py", "helper"),
            edge("app/main.py", 20, "app/util.py", "lazy"),
            edge("app/main.py", 21, "app/main.py", "Both"),
            edge("app/main.py", 21, "app/main.py", "go"),
            // 함수 안에서 가져온 이름.
            edge("app/util.py", 3, "pkg/core.py", "Engine"),
            edge("app/util.py", 3, "pkg/core.py", "connect"),
        ]
    );
}

#[test]
fn 같은_import_문자열도_적은_파일의_위_폴더에_따라_다르게_푼다() {
    let bench = Bench::new("python-script-folder");
    // 뿌리에서 찾지 못한 이름은 적은 파일의 위 폴더에서 찾는다. 뿌리에서 찾은 결과는 프로젝트에서 한 번만 구하지만, 이 갈래는 파일마다 본다.
    // 찾지 못하는 파일이 앞뒤에 있다. 먼저 푼 파일의 답을 다음 파일이 그대로 받으면 어느 한쪽이 틀린다.
    bench.write("tools/0/run.py", "import helper\nhelper.aid()\n");
    bench.write("tools/a/helper.py", "def aid(): ...\n");
    bench.write("tools/a/run.py", "import helper\nhelper.aid()\n");
    bench.write("tools/b/run.py", "import helper\nhelper.aid()\n");
    let index = bench.open();
    assert_eq!(confirmed_edges(&index), [edge("tools/a/run.py", 2, "tools/a/helper.py", "aid")]);
}

#[test]
fn 다른_연결이_쓴_import도_간접_설정을_다시_읽는다() {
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
    // 감시 쪽에도 알림은 오지만, 다른 연결이 이미 이 파일의 새 해시와 연결을 커밋했다.
    assert_eq!(watching.sync(Scan::Paths(&[changed])).unwrap().modified, 0);
    drop(writer);

    let config = bench.write("sub/options.json", r#"{ "compilerOptions": { "paths": { "@impl": ["./b.ts"] } } }"#);
    assert!(bench.check(&mut watching, &[config], "다른 연결이 읽은 간접 설정").structural);
    assert!(callers_of(&watching, "target", "sub/a.ts").is_empty());
    assert_eq!(callers_of(&watching, "target", "sub/b.ts"), ["sub/use.ts:2 confirmed"]);
}

#[test]
fn 읽으려다_없던_설정은_이름으로_알아보는_것이면_적어_두지_않는다() {
    let bench = Bench::new("ts-inputs-kept");
    bench.write("sub/tsconfig.json", r#"{ "extends": "./options.json", "include": ["*.ts"] }"#);
    bench.write("sub/options.json", r#"{ "compilerOptions": { "paths": { "@impl": ["./a.ts"] } } }"#);
    bench.write("sub/a.ts", "export function target() {}\n");
    bench.write("sub/use.ts", "import { target } from '@impl';\nimport { other } from 'somewhere';\nexport function use() { target(); other(); }\n");
    let index = bench.open();
    let kept: Vec<String> =
        index.db().prepare("SELECT path FROM typescript_input ORDER BY path").unwrap().query_map([], |row| row.get(0)).unwrap().collect::<Result<_, _>>().unwrap();
    // 해석기는 폴더마다 package.json 을 읽어 본다. 없는 것은 생길 때 이름으로 알아보므로 적지 않는다.
    assert!(kept.iter().all(|path| bench.repo.join(path).exists()), "{kept:?}");
    // 다른 이름으로 끌어 쓴 설정은 경로로만 알아볼 수 있다.
    assert!(kept.iter().any(|path| path == "sub/options.json"), "{kept:?}");
}

#[test]
fn 함수가_돌려준_값을_거쳐_멤버까지_잇는다() {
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
            // 가져온 함수(다른 이름으로 다시 내보낸 것), 통째로 가져온 모듈의 함수가 돌려준 값. 그 값을 담은 변수.
            // Repo 가 다시 정의한 save 는 조상(Base)의 save 가 아니다. 메서드가 돌려준 값을 거쳐 한 번 더 부른 호출(r.find().id()).
            edge("app/main.ts", 5, "lib/repo.ts", "find"),
            edge("app/main.ts", 5, "lib/repo.ts", "id"),
            edge("app/main.ts", 5, "lib/repo.ts", "open"),
            edge("app/main.ts", 5, "lib/repo.ts", "save"),
            // 가져온 클래스의 static 메서드가 돌려준 값(반환 타입을 적지 않고 new 로 만든 값). Promise<T> 를 await 한 값은 T 다.
            // 반환 타입을 조상(Base)으로 적었으면 그 조상의 멤버로 잇는다.
            edge("app/main.ts", 6, "lib/base.ts", "save"),
            edge("app/main.ts", 6, "lib/repo.ts", "build"),
            edge("app/main.ts", 6, "lib/repo.ts", "find"),
            edge("app/main.ts", 6, "lib/repo.ts", "make"),
            edge("app/main.ts", 6, "lib/repo.ts", "wide"),
            // 첫 인자와 같은 타입을 돌려주는 함수(same)를 부른 값은 첫 인자의 타입이다. 정의를 모르는 함수(missing)가 돌려준 값은 따라가지 않는다.
            edge("app/main.ts", 7, "lib/repo.ts", "find"),
            edge("app/main.ts", 7, "lib/repo.ts", "id"),
            edge("app/main.ts", 7, "lib/repo.ts", "same"),
            // 이름을 물은 질의는 그 이름으로 이어지는 걸음만 걷는다. 사이에 낀 호출(again)을 건너뛰면 id 를 물었을 때 이 줄이 빠진다.
            edge("app/main.ts", 8, "lib/repo.ts", "again"),
            edge("app/main.ts", 8, "lib/repo.ts", "find"),
            edge("app/main.ts", 8, "lib/repo.ts", "id"),
            edge("lib/repo.ts", 2, "lib/repo.ts", "Row"),
            edge("lib/repo.ts", 4, "lib/repo.ts", "Repo"),
            edge("lib/repo.ts", 6, "lib/repo.ts", "Builder"),
            edge("lib/repo.ts", 7, "lib/repo.ts", "Repo"),
        ]
    );

    // 반환 타입을 따라가 정해진 호출은 이름만 같은 다른 정의의 미확정 호출로 답하지 않는다. 정하지 못한 호출만 미확정이다.
    bench.write("app/other.ts", "export class Other { find() {} id() {} save() {} build() {} }\n");
    let mut index = bench.open();
    index.sync(Scan::Everything).unwrap();
    assert_eq!(callers_of(&index, "find", "app/other.ts"), ["app/main.ts:7 unconfirmed"]);
    for name in ["id", "save", "build"] {
        assert_eq!(callers_of(&index, name, "app/other.ts"), Vec::<String>::new(), "{name}");
    }
}

/// `docs/design.md` 2절: 첫 인자와 같은 타입을 돌려주는 함수를 부른 값은 그 인자의 타입이다.
/// 함수가 돌려준 값을 담은 속성을 같은 클래스에서 부르면 그 값을 낸 호출을 따라간다.
#[test]
fn 속성을_여러_번_거친_대상을_멤버까지_잇는다() {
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
            // 타입을 적은 매개변수에서 속성을 하나, 둘, 원소를 거쳐 셋.
            edge("app/main.ts", 3, "lib/model.ts", "on"),
            edge("app/main.ts", 3, "lib/model.ts", "patch"),
            // 조상(다른 파일)의 속성에서 시작한 사슬과, 함수가 돌려준 값에서 시작한 사슬.
            edge("app/main.ts", 4, "lib/model.ts", "current"),
            edge("app/main.ts", 4, "lib/model.ts", "on"),
            edge("app/main.ts", 4, "lib/model.ts", "patch"),
            // 가져온 변수에서 시작한 사슬.
            edge("app/main.ts", 5, "lib/model.ts", "on"),
            edge("app/main.ts", 5, "lib/model.ts", "patch"),
            // 타입을 이름 하나로 적지 않은 속성, 없는 속성을 거친 사슬은 잇지 않는다(6번째 줄).
        ]
    );
    assert_eq!(callers_of(&index, "on", "lib/model.ts"), ["app/main.ts:3 confirmed", "app/main.ts:4 confirmed", "app/main.ts:5 confirmed", "app/main.ts:6 unconfirmed"]);
}

#[test]
fn 값을_담은_이름과_배열의_원소를_거쳐_멤버까지_잇는다() {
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
    // 배열로 적은 것의 원소만 잇는다. Set 의 원소(7번째 줄)는 잇지 않는다.
    assert_eq!(
        confirmed_edges(&index),
        [
            edge("app/main.ts", 3, "lib/model.ts", "on"),
            edge("app/main.ts", 4, "lib/model.ts", "on"),
            edge("app/main.ts", 5, "lib/model.ts", "on"),
            edge("app/main.ts", 6, "lib/model.ts", "on"),
        ]
    );
}

#[test]
fn 나눠_담은_이름을_부른_호출과_함수_타입_속성을_부른_값을_잇는다() {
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
    // 가져온 이름과 같은 이름을 나눠 담아 부른 호출은 가져온 정의의 호출이 아니다.
    bench.write("app/shadow.ts", "import { page, setup } from '../lib/utils';\nexport function run() { const { page } = setup(); page(); }\nexport function plain() { page(); }\n");
    let index = bench.open();
    assert_eq!(
        confirmed_edges(&index),
        [
            edge("app/main.ts", 2, "lib/utils.ts", "setup"),
            // 함수 타입으로 적은 속성 page 를 부른 값은 Page 다. page() 자체는 정의로 이어지지 않는다.
            edge("app/main.ts", 4, "lib/utils.ts", "evaluate"),
            // 나눠 담은 이름 reset 을 부른 것은 Utils 의 멤버 reset 을 부른 것이다.
            edge("app/main.ts", 5, "lib/utils.ts", "reset"),
            edge("app/main.ts", 6, "lib/utils.ts", "evaluate"),
            edge("app/main.ts", 7, "lib/utils.ts", "send"),
            edge("app/main.ts", 7, "lib/utils.ts", "session"),
            // 타입을 적은 이름의 함수 타입 속성. 다른 이름으로 나눠 담은 것(p, r)은 잇지 않는다. Utils 는 이 파일이 가져오지 않아 이어지지 않는다.
            edge("app/shadow.ts", 2, "lib/utils.ts", "setup"),
            edge("app/shadow.ts", 3, "lib/utils.ts", "page"),
        ]
    );
}

#[test]
fn 함수가_돌려준_객체의_속성을_다른_파일에서도_따라간다() {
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
            // setup 이 담은 ctx 는 newService() 의 ctx 이고, 그 함수는 new Context() 를 담은 ctx 를 돌려준다.
            edge("app/spec.ts", 2, "lib/factory.ts", "get"),
            edge("app/spec.ts", 2, "lib/factory.ts", "newService"),
            edge("app/spec.ts", 4, "app/spec.ts", "setup"),
            edge("app/spec.ts", 5, "lib/factory.ts", "newUser"),
            edge("app/spec.ts", 6, "lib/factory.ts", "newService"),
            edge("app/spec.ts", 6, "lib/factory.ts", "newUser"),
            // 다른 파일의 함수가 돌려준 객체에 담은 정의(stop)는 잇지 않는다. 같은 파일일 때만 잇는다.
            edge("app/spec.ts", 7, "lib/factory.ts", "helpers"),
            edge("lib/factory.ts", 2, "lib/factory.ts", "Context"),
        ]
    );
}

#[test]
fn 타입을_읽지_못한_속성을_거친_호출은_잇지_않는다() {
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
    // loose, pick, make 의 타입은 읽지 못했다. 그 뒤의 shared 와 logger 를 model.ts 의 맨 바깥 이름으로 읽으면 Scope.on 과 Log.info 로 잘못 이어진다.
    assert_eq!(
        confirmed_edges(&index),
        [edge("app.ts", 7, "lib/model.ts", "on"), edge("lib/log.ts", 2, "lib/log.ts", "Log"), edge("lib/model.ts", 3, "lib/model.ts", "Scope")]
    );
}

#[test]
fn 첫_인자의_타입을_돌려주는_함수와_속성에_담은_값을_거쳐_잇는다() {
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
            // 조상(다른 파일)의 _register 가 첫 인자를 돌려주므로 속성 _changed 는 Emitter 다.
            edge("app/main.ts", 4, "lib/emitter.ts", "Emitter"),
            edge("app/main.ts", 4, "lib/life.ts", "_register"),
            edge("app/main.ts", 5, "lib/life.ts", "Store"),
            // 타입을 적은 이름을 넘긴 값도 그 타입이다. 첫 인자가 아닌 인자의 타입을 돌려주는 함수(pick)는 따라가지 않는다.
            edge("app/main.ts", 6, "lib/emitter.ts", "fire"),
            edge("app/main.ts", 6, "lib/life.ts", "add"),
            edge("app/main.ts", 6, "lib/life.ts", "pick"),
            // 첫 인자를 돌려주지 않는 함수에 넘긴 인자는 따라가지 않는다. keep 은 첫 인자의 타입을 받지만 다른 타입을 돌려준다.
            edge("app/main.ts", 7, "app/main.ts", "loose"),
            edge("app/main.ts", 7, "lib/life.ts", "keep"),
            edge("app/main.ts", 7, "lib/life.ts", "skip"),
            // 값을 낸 호출이 그 값을 거친 호출보다 뒤에 있어도 잇는다.
            edge("app/main.ts", 8, "app/main.ts", "run"),
            edge("app/main.ts", 8, "lib/emitter.ts", "Emitter"),
            edge("app/main.ts", 8, "lib/emitter.ts", "fire"),
            edge("app/main.ts", 8, "lib/life.ts", "add"),
        ]
    );
    assert_eq!(
        callers_of(&index, "fire", "lib/emitter.ts"),
        ["app/main.ts:6 confirmed", "app/main.ts:8 confirmed", "app/main.ts:6 unconfirmed", "app/main.ts:7 unconfirmed"]
    );
}

/// 내려받은 저장소에서도 가려 둔 답이 그 자리에서 가린 답과 같은지 본다. 대상을 거쳐 가장 많이 불린 이름부터 묻는다.
/// `GALPI_REPO=<폴더> [GALPI_NAMES=300] cargo test --release --test sync 내려받은 -- --ignored --nocapture` 로 돌린다.
#[test]
#[ignore]
fn 내려받은_저장소에서도_가려_둔_답이_그_자리에서_가린_답과_같다() {
    let repo = PathBuf::from(std::env::var("GALPI_REPO").expect("GALPI_REPO 에 색인할 폴더를 준다"));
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
    // 이름마다 그 이름을 정의한 파일 셋까지.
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
    // 첫 쪽, 가운데, 끝을 묻는다. 서버가 그 질의에 준 표식에서 자리만 바꾼다.
    let pages = |name: &str, file: &str| -> Vec<String> {
        let ask = |limit: usize, cursor: Option<String>| {
            let request = Request { name: Some(name.to_string()), file: Some(file.to_string()), limit, cursor, source: true, snippets: true };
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
        eprintln!("{what}: 답 {}개, {:.2}초", found.len(), began.elapsed().as_secs_f64());
        (found, began.elapsed())
    };
    let (kept, _) = timed("가려 둔 것을 읽은 답");
    db.execute("INSERT INTO stale (file, seed) VALUES (0, 0)", []).unwrap();
    let (judged, _) = timed("그 자리에서 가린 답");
    db.execute("DELETE FROM stale WHERE file = 0", []).unwrap();
    let (rows, loose): (i64, i64) = db.query_row("SELECT (SELECT COUNT(*) FROM tied) + (SELECT COUNT(*) FROM loose), (SELECT COUNT(*) FROM loose)", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
    eprintln!("{}: 정의 {}개를 물음, 가려 둔 줄 {rows}(미확정 {loose}), 가리는 데 {:.2}초", repo.display(), asked.len(), settling.as_secs_f64());
    assert_eq!(kept.len(), judged.len());
    for (kept, judged) in kept.iter().zip(&judged) {
        assert_eq!(kept, judged, "가려 둔 답(왼쪽)이 그 자리에서 가린 답과 다름");
    }
    drop(index);
    let _ = fs::remove_dir_all(&dir);
}
