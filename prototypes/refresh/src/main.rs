// 시제품 2: 파일 하나를 고친 뒤 그래프(SQLite)에 반영하는 데 걸리는 시간을 잰다. TypeScript, JavaScript 만 본다.
// 사용: refresh <저장소 폴더> <sqlite 파일>
// 그래프에 넣는 것: 파일이 내보내는 이름, 파일이 가져오는 이름, 그리고 가져온 이름이 실제로 정의된 파일(다시 내보내기를 따라간 끝).
// 저장소의 파일은 고치지 않는다. 고친 내용은 메모리(overlay)에만 두고, 색인이 디스크 내용 대신 그것을 읽는다.
// 고친 뒤의 그래프가 맞는지는 처음부터 다시 색인한 그래프와 한 줄씩 견주어 확인한다.
use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use import_resolve::{options, walk_files};
use oxc_allocator::Allocator;
use oxc_parser::Parser;
use oxc_resolver::{Resolver, TsconfigDiscovery};
use oxc_span::SourceType;
use oxc_syntax::module_record::{ExportExportName, ExportImportName, ImportImportName};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

const SCHEMA: &str = "
CREATE TABLE file (id INTEGER PRIMARY KEY, path TEXT NOT NULL UNIQUE, broken INTEGER NOT NULL);
-- 내보내는 이름. from_name 이 NULL 이면 이 파일에서 정의한 것, 아니면 from_file 에서 다시 내보내는 것. name '*' 는 export * from.
CREATE TABLE export (file INTEGER NOT NULL, name TEXT NOT NULL, from_file INTEGER, from_name TEXT);
CREATE INDEX export_by_file ON export (file, name);
CREATE INDEX export_by_from ON export (from_file);
-- 가져오는 이름. target 은 import 문자열이 가리키는 파일, def_file 과 def_name 은 다시 내보내기를 따라간 끝의 정의.
CREATE TABLE import (file INTEGER NOT NULL, spec TEXT NOT NULL, name TEXT NOT NULL, target INTEGER, def_file INTEGER, def_name TEXT);
CREATE INDEX import_by_file ON import (file);
CREATE INDEX import_by_target ON import (target);
CREATE INDEX import_by_def ON import (def_file, def_name);
";

/// 파일 하나에서 읽어 낸 것. 아직 import 문자열을 파일로 풀지 않았다.
#[derive(Default)]
struct Parsed {
    broken: bool,
    /// (import 문자열, 가져오는 이름). 이름 "" 은 파일만 불러오는 import, "*" 는 통째로 가져오는 import.
    imports: Vec<(String, String)>,
    /// (내보내는 이름, 다시 내보내는 출처의 (import 문자열, 그쪽 이름)). 이름 "*" 는 export * from.
    exports: Vec<(String, Option<(String, String)>)>,
}

fn parse(path: &Path, source: &str) -> Parsed {
    let Ok(source_type) = SourceType::from_path(path) else { return Parsed::default() };
    let allocator = Allocator::default();
    let parsed = Parser::new(&allocator, source, source_type).parse();
    let record = &parsed.module_record;

    let mut imports: Vec<(String, String)> = record
        .import_entries
        .iter()
        .map(|entry| {
            let name = match &entry.import_name {
                ImportImportName::Name(name) => name.name.as_str(),
                ImportImportName::Default(_) => "default",
                _ => "*",
            };
            (entry.module_request.name.as_str().to_string(), name.to_string())
        })
        .collect();
    for (spec, requests) in &record.requested_modules {
        if requests.iter().any(|request| request.is_import) && !imports.iter().any(|(s, _)| s == spec.as_str()) {
            imports.push((spec.as_str().to_string(), String::new()));
        }
    }
    // ponytail: import("글자") 만 본다. require() 와 변수로 넘긴 import() 는 보지 않는다.
    for dynamic in &record.dynamic_imports {
        let text = dynamic.module_request.source_text(source);
        if let Some(spec) = text.strip_prefix(['\'', '"']).and_then(|rest| rest.strip_suffix(['\'', '"'])) {
            imports.push((spec.to_string(), "*".to_string()));
        }
    }

    let exported = |name: &ExportExportName| match name {
        ExportExportName::Name(name) => Some(name.name.as_str().to_string()),
        ExportExportName::Default(_) => Some("default".to_string()),
        ExportExportName::Null => None,
    };
    let mut exports = Vec::new();
    for entry in &record.local_export_entries {
        exports.extend(exported(&entry.export_name).map(|name| (name, None)));
    }
    for entry in &record.indirect_export_entries {
        let (Some(name), Some(request)) = (exported(&entry.export_name), &entry.module_request) else { continue };
        let from = match &entry.import_name {
            ExportImportName::Name(name) => name.name.as_str().to_string(),
            _ => "*".to_string(),
        };
        exports.push((name, Some((request.name.as_str().to_string(), from))));
    }
    for entry in &record.star_export_entries {
        if let Some(request) = &entry.module_request {
            exports.push(("*".to_string(), Some((request.name.as_str().to_string(), "*".to_string()))));
        }
    }
    imports.sort();
    imports.dedup();
    exports.sort();
    exports.dedup();
    Parsed { broken: !parsed.diagnostics.is_empty(), imports, exports }
}

/// 읽어 내는 범위가 기대와 같은지 본다. 파서가 바뀌어 타입 내보내기를 빼먹으면 여기서 멈춘다.
fn self_check() {
    let source = "import q, { r as s } from './q'; import * as t from './t'; import './side';
        export interface A {} export type B = 1; export const c = 1; export function d() {} export class E {}
        export enum F {} export default 1; export { x as y } from './x'; export * from './z'; export * as ns from './w';";
    let parsed = parse(Path::new("check.ts"), source);
    let imports: Vec<String> = parsed.imports.iter().map(|(spec, name)| format!("{spec}:{name}")).collect();
    assert_eq!(imports, ["./q:default", "./q:r", "./side:", "./t:*"], "가져오는 이름");
    let exports: Vec<String> = parsed
        .exports
        .iter()
        .map(|(name, from)| match from {
            Some((spec, from)) => format!("{name}<{spec}:{from}"),
            None => name.clone(),
        })
        .collect();
    assert_eq!(exports, ["*<./z:*", "A", "B", "E", "F", "c", "d", "default", "ns<./w:*", "y<./x:x"], "내보내는 이름");
}

/// import 문자열까지 파일로 푼 결과. DB 에 넣는 모양이다.
struct Analyzed {
    broken: bool,
    /// (import 문자열, 이름, 가리키는 파일)
    imports: Vec<(String, String, Option<i64>)>,
    /// (이름, 다시 내보내는 출처 파일, 그쪽 이름)
    exports: Vec<(String, Option<i64>, Option<String>)>,
}

struct Repo {
    paths: Vec<PathBuf>,
    ids: HashMap<PathBuf, i64>,
    resolver: Resolver,
}

impl Repo {
    fn path(&self, id: i64) -> &Path {
        &self.paths[usize::try_from(id).expect("파일 번호") - 1]
    }

    fn source(&self, id: i64, overlay: &HashMap<i64, String>) -> String {
        overlay.get(&id).cloned().unwrap_or_else(|| fs::read_to_string(self.path(id)).unwrap_or_default())
    }

    /// 색인한 코드 파일로 풀리면 그 번호. 저장소 밖, 패키지, 선언 파일은 None.
    fn resolve(&self, from: &Path, spec: &str) -> Option<i64> {
        self.ids.get(self.resolver.resolve_dts(from, spec).ok()?.path()).copied()
    }

    /// 읽고 문법 분석한 시간과 import 를 푼 시간을 따로 돌려준다.
    fn analyze(&self, id: i64, overlay: &HashMap<i64, String>) -> (Analyzed, Duration, Duration) {
        let started = Instant::now();
        let path = self.path(id);
        let parsed = parse(path, &self.source(id, overlay));
        let parse_time = started.elapsed();
        let analyzed = Analyzed {
            broken: parsed.broken,
            imports: parsed
                .imports
                .into_iter()
                .map(|(spec, name)| {
                    let target = self.resolve(path, &spec);
                    (spec, name, target)
                })
                .collect(),
            exports: parsed
                .exports
                .into_iter()
                .map(|(name, from)| match from {
                    Some((spec, from_name)) => (name, self.resolve(path, &spec), Some(from_name)),
                    None => (name, None, None),
                })
                .collect(),
        };
        (analyzed, parse_time, started.elapsed() - parse_time)
    }
}

type Memo = HashMap<(i64, String), Option<(i64, String)>>;

/// `file` 이 내보내는 `name` 이 실제로 정의된 곳. 다시 내보내기를 따라간다. `seen` 은 돌고 도는 것을 막는다.
fn lookup(db: &Connection, file: i64, name: &str, seen: &mut HashSet<i64>) -> Option<(i64, String)> {
    if !seen.insert(file) {
        return None;
    }
    let direct: Option<(Option<i64>, Option<String>)> = db
        .prepare_cached("SELECT from_file, from_name FROM export WHERE file = ?1 AND name = ?2 ORDER BY from_file LIMIT 1")
        .expect("질의")
        .query_row(params![file, name], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()
        .expect("질의");
    match direct {
        Some((_, None)) => return Some((file, name.to_string())),
        // 저장소 밖에서 다시 내보내는 이름이다. 정의한 곳을 모른다.
        Some((None, Some(_))) => return None,
        Some((Some(from), Some(from_name))) if from_name == "*" => return Some((from, from_name)),
        Some((Some(from), Some(from_name))) => return lookup(db, from, &from_name, seen),
        None => {}
    }
    // export * from 은 default 를 넘기지 않는다.
    if name == "default" {
        return None;
    }
    let stars: Vec<i64> = db
        .prepare_cached("SELECT from_file FROM export WHERE file = ?1 AND name = '*' AND from_file IS NOT NULL ORDER BY from_file")
        .expect("질의")
        .query_map([file], |row| row.get(0))
        .expect("질의")
        .collect::<Result<_, _>>()
        .expect("질의");
    stars.into_iter().find_map(|from| lookup(db, from, name, seen))
}

/// 가져오는 이름 하나가 정의된 곳. 이름 없이 파일만 불러오거나 통째로 가져오면 그 파일이다.
fn define(db: &Connection, memo: &mut Memo, target: Option<i64>, name: &str) -> Option<(i64, String)> {
    let target = target?;
    if name.is_empty() || name == "*" {
        return Some((target, name.to_string()));
    }
    memo.entry((target, name.to_string())).or_insert_with(|| lookup(db, target, name, &mut HashSet::new())).clone()
}

fn put_exports(db: &Connection, id: i64, analyzed: &Analyzed) {
    let mut insert = db.prepare_cached("INSERT INTO export (file, name, from_file, from_name) VALUES (?1, ?2, ?3, ?4)").expect("질의");
    for (name, from_file, from_name) in &analyzed.exports {
        insert.execute(params![id, name, from_file, from_name]).expect("쓰기");
    }
}

fn put_imports(db: &Connection, memo: &mut Memo, id: i64, analyzed: &Analyzed) {
    let mut insert = db
        .prepare_cached("INSERT INTO import (file, spec, name, target, def_file, def_name) VALUES (?1, ?2, ?3, ?4, ?5, ?6)")
        .expect("질의");
    for (spec, name, target) in &analyzed.imports {
        let definition = define(db, memo, *target, name);
        let (def_file, def_name) = definition.map_or((None, None), |(file, name)| (Some(file), Some(name)));
        insert.execute(params![id, spec, name, target, def_file, def_name]).expect("쓰기");
    }
}

/// 처음부터 색인한다. 돌려주는 시간은 (읽기와 문법 분석, import 풀기, DB 쓰기)다.
fn build(repo: &Repo, overlay: &HashMap<i64, String>, db: &mut Connection) -> (Duration, Duration, Duration) {
    db.execute_batch(SCHEMA).expect("스키마");
    let (mut parse_time, mut resolve_time) = (Duration::ZERO, Duration::ZERO);
    let analyzed: Vec<Analyzed> = (1..=repo.paths.len() as i64)
        .map(|id| {
            let (analyzed, parse, resolve) = repo.analyze(id, overlay);
            parse_time += parse;
            resolve_time += resolve;
            analyzed
        })
        .collect();
    let started = Instant::now();
    let tx = db.transaction().expect("트랜잭션");
    // 내보내는 이름을 모두 넣은 뒤에야 가져오는 이름의 정의를 찾을 수 있다.
    for (index, analyzed) in analyzed.iter().enumerate() {
        let id = index as i64 + 1;
        tx.execute("INSERT INTO file (id, path, broken) VALUES (?1, ?2, ?3)", params![id, repo.path(id).to_string_lossy(), analyzed.broken])
            .expect("쓰기");
        put_exports(&tx, id, analyzed);
    }
    let mut memo = Memo::new();
    for (index, analyzed) in analyzed.iter().enumerate() {
        put_imports(&tx, &mut memo, index as i64 + 1, analyzed);
    }
    tx.commit().expect("커밋");
    (parse_time, resolve_time, started.elapsed())
}

#[derive(Default, Clone, Copy)]
struct Timing {
    parse: Duration,
    resolve: Duration,
    write: Duration,
    commit: Duration,
    /// 다시 따져 본 다른 파일의 연결 수와 그 가운데 바뀐 수
    examined: usize,
    updated: usize,
}

impl Timing {
    fn total(&self) -> Duration {
        self.parse + self.resolve + self.write + self.commit
    }
}

/// 고친 파일 하나를 그래프에 반영한다. 고치지 않은 다른 파일의 연결도 여기서 다시 맞춘다.
fn apply(repo: &Repo, overlay: &HashMap<i64, String>, db: &mut Connection, id: i64) -> Timing {
    let (analyzed, parse, resolve) = repo.analyze(id, overlay);
    let started = Instant::now();
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).expect("트랜잭션");
    let old_exports: Vec<(String, Option<i64>, Option<String>)> = tx
        .prepare_cached("SELECT name, from_file, from_name FROM export WHERE file = ?1 ORDER BY name, from_file, from_name")
        .expect("질의")
        .query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("질의")
        .collect::<Result<_, _>>()
        .expect("질의");
    let mut new_exports = analyzed.exports.clone();
    new_exports.sort();

    tx.execute("DELETE FROM export WHERE file = ?1", [id]).expect("쓰기");
    tx.execute("DELETE FROM import WHERE file = ?1", [id]).expect("쓰기");
    tx.execute("UPDATE file SET broken = ?2 WHERE id = ?1", params![id, analyzed.broken]).expect("쓰기");
    put_exports(&tx, id, &analyzed);
    let mut memo = Memo::new();
    put_imports(&tx, &mut memo, id, &analyzed);

    let (mut examined, mut updated) = (0, 0);
    // 내보내는 이름이 그대로면 다른 파일의 연결은 바뀌지 않는다.
    if old_exports != new_exports {
        // 이 파일을 가져오는 파일, 그리고 이 파일을 다시 내보내는 파일을 가져오는 파일의 연결을 다시 맞춘다.
        let rows: Vec<(i64, i64, String, Option<i64>, Option<String>)> = tx
            .prepare_cached(
                "WITH RECURSIVE through(id) AS (VALUES(?1) UNION SELECT e.file FROM export e JOIN through ON e.from_file = through.id)
                 SELECT i.rowid, i.target, i.name, i.def_file, i.def_name FROM import i JOIN through ON i.target = through.id
                 WHERE i.name NOT IN ('', '*')",
            )
            .expect("질의")
            .query_map([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))
            .expect("질의")
            .collect::<Result<_, _>>()
            .expect("질의");
        examined = rows.len();
        let mut update = tx.prepare_cached("UPDATE import SET def_file = ?2, def_name = ?3 WHERE rowid = ?1").expect("질의");
        for (rowid, target, name, def_file, def_name) in rows {
            let (new_file, new_name) =
                define(&tx, &mut memo, Some(target), &name).map_or((None, None), |(file, name)| (Some(file), Some(name)));
            if (new_file, &new_name) != (def_file, &def_name) {
                update.execute(params![rowid, new_file, new_name]).expect("쓰기");
                updated += 1;
            }
        }
    }
    let write = started.elapsed();
    tx.commit().expect("커밋");
    Timing { parse, resolve, write, commit: started.elapsed() - write, examined, updated }
}

/// 그래프 전체를 정해진 순서의 글자로 늘어놓는다. 두 그래프가 같은지 견주는 데 쓴다.
fn dump(db: &Connection) -> Vec<String> {
    let mut lines = Vec::new();
    for sql in [
        "SELECT 'file', id, broken, NULL, NULL, NULL, NULL FROM file ORDER BY id",
        "SELECT 'export', file, name, from_file, from_name, NULL, NULL FROM export ORDER BY file, name, from_file, from_name",
        "SELECT 'import', file, spec, name, target, def_file, def_name FROM import ORDER BY file, spec, name",
    ] {
        let mut statement = db.prepare(sql).expect("질의");
        let mut rows = statement.query([]).expect("질의");
        while let Some(row) = rows.next().expect("질의") {
            lines.push((0..7).map(|i| format!("{:?}", row.get_ref(i).expect("값"))).collect::<Vec<_>>().join("|"));
        }
    }
    lines
}

fn same_graph(label: &str, got: &[String], want: &[String]) -> bool {
    if got == want {
        return true;
    }
    let at = got.iter().zip(want).position(|(a, b)| a != b).unwrap_or(got.len().min(want.len()));
    eprintln!("  어긋남({label}): {}번째 줄, 반영한 그래프 {:?}, 다시 색인한 그래프 {:?}", at, got.get(at), want.get(at));
    false
}

/// `export <종류> <이름>` 선언을 찾아 이름만 바꾼 소스를 돌려준다.
/// 그런 선언이 없거나 둘 이상이면(함수 겹쳐 쓰기) None 이다. 하나만 바꾸면 그 이름이 여전히 내보내지기 때문이다.
fn rename_export(source: &str, name: &str) -> Option<String> {
    let found: Vec<usize> = ["class ", "abstract class ", "function ", "async function ", "const ", "interface ", "type ", "enum ", "const enum ", "namespace "]
        .iter()
        .flat_map(|kind| {
            let needle = format!("export {kind}{name}");
            let ends: Vec<usize> = source.match_indices(&needle).map(|(at, _)| at + needle.len()).collect();
            ends
        })
        .filter(|end| !source[*end..].starts_with(|next: char| next.is_alphanumeric() || next == '_' || next == '$'))
        .collect();
    let [end] = found[..] else { return None };
    Some(format!("{}__renamed{}", &source[..end], &source[end..]))
}

fn ms(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1000.0)
}

const ROUNDS: usize = 10;

fn main() {
    self_check();
    let args: Vec<String> = env::args().collect();
    let root = fs::canonicalize(&args[1]).expect("저장소 폴더");
    let name = root.file_name().and_then(|n| n.to_str()).unwrap_or("").to_string();
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(format!("{}{suffix}", args[2]));
    }

    let mut paths = Vec::new();
    walk_files(&root, &mut paths);
    paths.sort();
    let ids = paths.iter().enumerate().map(|(index, path)| (path.clone(), index as i64 + 1)).collect();
    // 어느 설정 파일에도 안 적힌 파일에는 설정을 적용하지 않는 방식이다(design.md 3절).
    let repo = Repo { paths, ids, resolver: Resolver::new(options(TsconfigDiscovery::AutoStrict)) };
    let rel = |id: i64| repo.path(id).strip_prefix(&root).expect("저장소 안").to_string_lossy().to_string();

    let mut db = Connection::open(&args[2]).expect("DB 열기");
    // 읽는 쪽이 쓰는 쪽을 기다리지 않는 방식(WAL)으로 연다(design.md 1절).
    db.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;").expect("설정");
    let started = Instant::now();
    let no_edits = HashMap::new();
    let (parse, resolve, write) = build(&repo, &no_edits, &mut db);
    let count = |sql: &str| db.query_row(sql, [], |row| row.get::<_, i64>(0)).expect("질의");
    println!(
        "\n### {name}: 처음 색인\n\n파일 {}개, 내보내는 이름 {}개, 가져오는 이름 {}개(그중 정의까지 이은 것 {}개). 읽기와 문법 분석 {}ms, import 풀기 {}ms, DB 쓰기 {}ms, 합계 {}ms.",
        repo.paths.len(),
        count("SELECT COUNT(*) FROM export"),
        count("SELECT COUNT(*) FROM import"),
        count("SELECT COUNT(*) FROM import WHERE def_file IS NOT NULL"),
        ms(parse),
        ms(resolve),
        ms(write),
        ms(started.elapsed()),
    );
    let original = dump(&db);

    // 고칠 파일을 그래프에서 고른다.
    let top = |sql: &str| -> Vec<(i64, String, i64)> {
        db.prepare(sql)
            .expect("질의")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .expect("질의")
            .collect::<Result<_, _>>()
            .expect("질의")
    };
    let renamable = |candidates: Vec<(i64, String, i64)>| {
        candidates.into_iter().find_map(|(id, name, uses)| {
            Some((id, rename_export(&repo.source(id, &no_edits), &name)?, name, uses))
        })
    };
    let most_used = renamable(top(
        "SELECT def_file, def_name, COUNT(*) FROM import WHERE def_file IS NOT NULL AND def_name NOT IN ('', '*', 'default')
         GROUP BY 1, 2 ORDER BY 3 DESC LIMIT 50",
    ));
    let through_reexport = renamable(top(
        "SELECT def_file, def_name, COUNT(*) FROM import WHERE def_file IS NOT NULL AND def_file != target AND def_name NOT IN ('', '*', 'default')
         GROUP BY 1, 2 ORDER BY 3 DESC LIMIT 50",
    ));
    let largest = (1..=repo.paths.len() as i64)
        .max_by_key(|id| fs::metadata(repo.path(*id)).map_or(0, |m| m.len()))
        .expect("파일이 하나 이상");
    let unused: Option<i64> = db
        .query_row("SELECT id FROM file WHERE id NOT IN (SELECT target FROM import WHERE target IS NOT NULL) ORDER BY id LIMIT 1", [], |row| row.get(0))
        .optional()
        .expect("질의");

    // 끝점에서 묻는 질의: 이 파일의 이 이름을 다른 파일 몇 곳이 쓰는가.
    let users = |db: &Connection, id: i64, name: &str| -> i64 {
        db.query_row("SELECT COUNT(*) FROM import WHERE def_file = ?1 AND def_name = ?2 AND file != ?1", params![id, name], |row| row.get(0))
            .expect("질의")
    };
    // (설명, 고칠 파일, 고친 내용, 끝점에서 물어볼 (이름, 고치기 전 쓰는 곳 수))
    let mut edits: Vec<(String, i64, String, Option<(String, i64)>)> = Vec::new();
    if let Some((id, source, name, uses)) = most_used {
        let body = format!("{}\nfunction __added() {{ return 1; }}\n", repo.source(id, &no_edits));
        let all = users(&db, id, &name);
        edits.push((format!("가장 많이 쓰이는 내보내기의 이름을 바꿈 (`{name}`, 쓰는 곳 {uses})"), id, source, Some((name, all))));
        edits.push(("같은 파일에서 내보내지 않는 함수만 더함".to_string(), id, body, None));
    }
    if let Some((id, source, name, uses)) = through_reexport {
        let all = users(&db, id, &name);
        edits.push((format!("다시 내보내기를 거쳐 가장 많이 쓰이는 이름을 바꿈 (`{name}`, 거쳐 쓰는 곳 {uses})"), id, source, Some((name, all))));
    }
    edits.push((
        "가장 큰 파일에서 내보내지 않는 함수만 더함".to_string(),
        largest,
        format!("{}\nfunction __added() {{ return 1; }}\n", repo.source(largest, &no_edits)),
        None,
    ));
    if let Some(id) = unused {
        edits.push((
            "아무도 가져오지 않는 파일에 내보내기를 더함".to_string(),
            id,
            format!("{}\nexport const __added = 1;\n", repo.source(id, &no_edits)),
            None,
        ));
    }

    println!("\n### {name}: 파일 하나 수정 뒤 반영 (수정과 되돌리기를 {ROUNDS}번씩, 시간은 ms)\n");
    println!("| 수정 | 파일 | 다시 따져 본 다른 파일의 연결 | 그중 바뀐 것 | 읽기와 문법 분석 | import 풀기 | DB 쓰기 | 커밋 | 질의 | 합계 중앙값 | 합계 최댓값 | 다시 색인한 그래프와 같음 |");
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    let mut overlay = HashMap::new();
    for (label, id, source, probe) in edits {
        let mut timings: Vec<(Timing, Duration)> = Vec::new();
        let mut correct = true;
        for round in 0..ROUNDS {
            for edited in [true, false] {
                if edited {
                    overlay.insert(id, source.clone());
                } else {
                    overlay.remove(&id);
                }
                let timing = apply(&repo, &overlay, &mut db, id);
                // 끝점: 고치지 않은 파일에서 나가는 연결을 물어 답이 맞는지 본다.
                let started = Instant::now();
                if let Some((name, uses)) = &probe {
                    let found = users(&db, id, name);
                    let expected = if edited { 0 } else { *uses };
                    if found != expected {
                        eprintln!("  어긋남({label}): 쓰는 곳이 {expected} 이어야 하는데 {found}");
                        correct = false;
                    }
                }
                timings.push((timing, started.elapsed()));
                if round == 0 {
                    let want = if edited {
                        let mut fresh = Connection::open_in_memory().expect("DB 열기");
                        build(&repo, &overlay, &mut fresh);
                        dump(&fresh)
                    } else {
                        original.clone()
                    };
                    correct &= same_graph(&label, &dump(&db), &want);
                }
            }
        }
        timings.sort_by_key(|(timing, query)| timing.total() + *query);
        let (median, query) = timings[timings.len() / 2];
        let (slowest, slowest_query) = timings[timings.len() - 1];
        let most = timings.iter().map(|(timing, _)| timing).max_by_key(|timing| timing.examined).expect("한 번 이상");
        println!(
            "| {label} | `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            rel(id),
            most.examined,
            most.updated,
            ms(median.parse),
            ms(median.resolve),
            ms(median.write),
            ms(median.commit),
            ms(query),
            ms(median.total() + query),
            ms(slowest.total() + slowest_query),
            if correct { "예" } else { "아니오" },
        );
    }
}
