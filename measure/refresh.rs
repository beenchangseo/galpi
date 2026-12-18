// 파일을 고친 뒤 그래프에 반영하는 데 걸리는 시간을 엔진으로 잰다(docs/design.md 5절).
// 사용: refresh <저장소 복사본> <색인 파일>
// 복사본의 파일을 실제로 고쳤다가 되돌린다. 내려받은 원본(.corpus/)에는 쓰지 않는다. measure/refresh.sh 가 복사본을 만든다.
// 고친 뒤의 그래프가 맞는지는 같은 상태에서 처음부터 다시 색인한 그래프와 한 줄씩 견주어 확인한다.
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use galpi::{
    index::{Index, Scan, reader},
    query::{Pending, Request, find},
};

const ROUNDS: usize = 10;

/// 파일 하나에 할 일. None 은 지우기다.
type Change = (PathBuf, Option<String>);

struct Edit {
    label: String,
    shown: String,
    apply: Vec<Change>,
    revert: Vec<Change>,
    /// 끝점에서 물어볼 (파일, 이름). 다른 파일이 이 이름을 쓰는 곳 수가 수정 뒤 0, 되돌린 뒤 처음 값이어야 한다.
    probe: Option<(String, String)>,
}

fn carry_out(changes: &[Change]) -> Vec<PathBuf> {
    for (path, content) in changes {
        match content {
            Some(content) => fs::write(path, content).expect("쓰기"),
            None => fs::remove_file(path).expect("지우기"),
        }
    }
    changes.iter().map(|(path, _)| path.clone()).collect()
}

/// `export <종류> <이름>` 선언을 찾아 이름만 바꾼 소스를 돌려준다.
/// 그런 선언이 없거나 둘 이상이면(함수 겹쳐 쓰기) None 이다. 하나만 바꾸면 그 이름이 여전히 내보내지기 때문이다.
fn rename_export(source: &str, name: &str) -> Option<String> {
    let found: Vec<usize> = ["class ", "abstract class ", "function ", "async function ", "const ", "interface ", "type ", "enum ", "const enum ", "namespace "]
        .iter()
        .flat_map(|kind| {
            let needle = format!("export {kind}{name}");
            source.match_indices(&needle).map(|(at, _)| at + needle.len()).collect::<Vec<_>>()
        })
        .filter(|end| !source[*end..].starts_with(|next: char| next.is_alphanumeric() || next == '_' || next == '$'))
        .collect();
    let [end] = found[..] else { return None };
    Some(format!("{}__renamed{}", &source[..end], &source[end..]))
}

fn ms(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1000.0)
}

fn median(times: &mut [Duration]) -> (Duration, Duration) {
    times.sort();
    (times[times.len() / 2], times[times.len() - 1])
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, db_path] = &args[..] else { panic!("사용: refresh <저장소 복사본> <색인 파일>") };
    assert!(!Path::new(dir).components().any(|part| part.as_os_str() == ".corpus"), "내려받은 원본은 고치지 않는다. 복사본을 준다");
    let db_path = PathBuf::from(db_path);
    let forget = |path: &Path| {
        for suffix in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{suffix}", path.display()));
        }
    };
    forget(&db_path);
    let name = Path::new(dir).file_name().expect("폴더 이름").to_string_lossy().to_string();

    let mut index = Index::open(Path::new(dir), &db_path).expect("색인 열기");
    let started = Instant::now();
    index.sync(Scan::Everything).expect("처음 색인");
    let cold = started.elapsed();
    // 대상을 거친 호출을 가려 둔다. 색인 명령이 처음 색인 끝에 하는 일이다.
    let started = Instant::now();
    index.settle_all().expect("호출 가리기");
    let settled = started.elapsed();
    let started = Instant::now();
    let again = index.sync(Scan::Everything).expect("전체 점검");
    let warm = started.elapsed();
    assert!(!again.changed, "바뀐 것이 없으면 그래프도 그대로다");
    let root = index.root().to_path_buf();
    let original = index.dump().expect("늘어놓기");
    let count = |table: &str| index.db().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get::<_, i64>(0)).expect("세기");
    println!("\n### {name}: 처음 색인\n");
    println!("| 코드 파일 | 정의 | 호출 | 가져오는 이름 | 처음 색인 (ms) | 호출 가리기 (ms) | 바뀐 것 없이 전체 점검 (ms) | 색인 파일 크기 (MB) |");
    println!("| --- | --- | --- | --- | --- | --- | --- | --- |");
    let size = fs::metadata(&db_path).map_or(0, |found| found.len()) + fs::metadata(format!("{}-wal", db_path.display())).map_or(0, |found| found.len());
    println!("| {} | {} | {} | {} | {} | {} | {} | {} |", count("file"), count("symbol"), count("call"), count("import"), ms(cold), ms(settled), ms(warm), size / 1_000_000);

    // 고칠 파일을 그래프에서 고른다.
    let top = |sql: &str| -> Vec<(String, String, i64)> {
        index.db().prepare(sql).expect("질의").query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).expect("질의").collect::<Result<_, _>>().expect("질의")
    };
    let read = |rel: &str| fs::read_to_string(root.join(rel)).ok();
    let renamable = |candidates: Vec<(String, String, i64)>| {
        candidates.into_iter().find_map(|(rel, name, uses)| Some((rename_export(&read(&rel)?, &name)?, rel, name, uses)))
    };
    let most_used = renamable(top(
        "SELECT f.path, i.def_name, COUNT(*) FROM import i JOIN file f ON f.id = i.def_file WHERE i.def_name NOT IN ('', '*', 'default')
          GROUP BY 1, 2 ORDER BY 3 DESC, 1, 2 LIMIT 50",
    ));
    let through_reexport = renamable(top(
        "SELECT f.path, i.def_name, COUNT(*) FROM import i JOIN file f ON f.id = i.def_file
          WHERE i.def_file != i.target AND i.def_name NOT IN ('', '*', 'default') GROUP BY 1, 2 ORDER BY 3 DESC, 1, 2 LIMIT 50",
    ));
    let paths: Vec<String> = index.db().prepare("SELECT path FROM file ORDER BY path").expect("질의").query_map([], |row| row.get(0)).expect("질의").collect::<Result<_, _>>().expect("질의");
    let largest = paths.iter().max_by_key(|rel| fs::metadata(root.join(rel)).map_or(0, |found| found.len())).expect("파일이 하나 이상").clone();
    let unused: Option<String> = top("SELECT path, '', 0 FROM file WHERE id NOT IN (SELECT target FROM import WHERE target IS NOT NULL) ORDER BY path LIMIT 1")
        .pop()
        .map(|(rel, _, _)| rel);
    // 가장 위에 있는 설정 파일.
    let config = ["tsconfig.json", "src/tsconfig.json"].into_iter().find(|rel| root.join(rel).is_file());

    let whole = |rel: &str, content: Option<String>| -> Vec<Change> { vec![(root.join(rel), content)] };
    let appended = |rel: &str, tail: &str| Some(format!("{}{tail}", read(rel).expect("읽기")));
    let mut edits: Vec<Edit> = Vec::new();
    if let Some((renamed, rel, name, uses)) = &most_used {
        edits.push(Edit {
            label: format!("가장 많이 쓰이는 내보내기의 이름을 바꿈 (`{name}`, 쓰는 곳 {uses})"),
            shown: rel.clone(),
            apply: whole(rel, Some(renamed.clone())),
            revert: whole(rel, read(rel)),
            probe: Some((rel.clone(), name.clone())),
        });
        edits.push(Edit {
            label: "같은 파일에서 내보내지 않는 함수만 더함".to_string(),
            shown: rel.clone(),
            apply: whole(rel, appended(rel, "\nfunction __added() { return 1; }\n")),
            revert: whole(rel, read(rel)),
            probe: None,
        });
    }
    if let Some((renamed, rel, name, uses)) = &through_reexport {
        edits.push(Edit {
            label: format!("다시 내보내기를 거쳐 가장 많이 쓰이는 이름을 바꿈 (`{name}`, 거쳐 쓰는 곳 {uses})"),
            shown: rel.clone(),
            apply: whole(rel, Some(renamed.clone())),
            revert: whole(rel, read(rel)),
            probe: Some((rel.clone(), name.clone())),
        });
    }
    edits.push(Edit {
        label: "가장 큰 파일에서 내보내지 않는 함수만 더함".to_string(),
        shown: largest.clone(),
        apply: whole(&largest, appended(&largest, "\nfunction __added() { return 1; }\n")),
        revert: whole(&largest, read(&largest)),
        probe: None,
    });
    if let Some(rel) = &unused {
        edits.push(Edit {
            label: "아무도 가져오지 않는 파일에 내보내기를 더함".to_string(),
            shown: rel.clone(),
            apply: whole(rel, appended(rel, "\nexport const __added = 1;\n")),
            revert: whole(rel, read(rel)),
            probe: None,
        });
    }
    if let Some(rel) = config {
        edits.push(Edit {
            label: "설정 파일을 고침 (뜻은 그대로, 빈 줄만 더함)".to_string(),
            shown: rel.to_string(),
            apply: whole(rel, appended(rel, "\n")),
            revert: whole(rel, read(rel)),
            probe: None,
        });
    }
    if let Some((_, rel, name, _)) = &most_used {
        let (folder, file) = rel.rsplit_once('/').unwrap_or(("", rel));
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        let added = if folder.is_empty() { "__added.ts".to_string() } else { format!("{folder}/__added.ts") };
        edits.push(Edit {
            label: "파일을 더함 (되돌리기는 그 파일 삭제)".to_string(),
            shown: added.clone(),
            apply: whole(&added, Some(format!("import {{ {name} }} from './{stem}';\nexport function __added() {{ return {name}; }}\n"))),
            revert: whole(&added, None),
            probe: None,
        });
        edits.push(Edit {
            label: "가장 많이 쓰이는 파일을 지움 (되돌리기는 그 파일 되살림)".to_string(),
            shown: rel.clone(),
            apply: whole(rel, None),
            revert: whole(rel, read(rel)),
            probe: Some((rel.clone(), name.clone())),
        });
    }

    let reading = reader(&db_path).expect("읽기 연결");
    // 끝점에서 묻는 것: 이 파일의 이 이름을 다른 파일 몇 곳이 쓰는가.
    let users = |rel: &str, name: &str| -> i64 {
        reading
            .query_row(
                "SELECT COUNT(*) FROM import i JOIN file f ON f.id = i.def_file WHERE f.path = ?1 AND i.def_name = ?2 AND i.file != f.id",
                [rel, name],
                |row| row.get(0),
            )
            .expect("질의")
    };
    let fresh_path = db_path.with_extension("fresh.sqlite");
    let rebuilt = |root: &Path| -> Vec<String> {
        forget(&fresh_path);
        let mut fresh = Index::open(root, &fresh_path).expect("색인 열기");
        fresh.sync(Scan::Everything).expect("다시 색인");
        fresh.settle_all().expect("호출 가리기");
        let lines = fresh.dump().expect("늘어놓기");
        drop(fresh);
        forget(&fresh_path);
        lines
    };

    println!("\n### {name}: 수정 뒤 반영 (수정과 되돌리기를 {ROUNDS}번씩, 시간은 ms)\n");
    println!("| 수정 | 파일 | 폴더를 다시 걸음 | 다시 맞춘 다른 파일의 연결 | 수정 반영 중앙값 | 최댓값 | 되돌리기 반영 중앙값 | 최댓값 | 질의 | 호출을 다시 가리기 중앙값 | 최댓값 | 다시 색인한 그래프와 같음 |");
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for edit in &edits {
        let before = edit.probe.as_ref().map(|(rel, name)| users(rel, name));
        let (mut there, mut back, mut asked, mut settling) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut correct, mut structural, mut relinked) = (true, false, 0);
        for round in 0..ROUNDS {
            for (changes, edited) in [(&edit.apply, true), (&edit.revert, false)] {
                let events = carry_out(changes);
                let started = Instant::now();
                let report = index.sync(Scan::Paths(&events)).expect("반영");
                (if edited { &mut there } else { &mut back }).push(started.elapsed());
                structural |= report.structural;
                relinked = relinked.max(report.relinked);
                // 끝점: 고치지 않은 파일에서 나가는 연결을 물어 답이 맞는지 본다.
                if let Some((rel, name)) = &edit.probe {
                    let started = Instant::now();
                    // 호출한 줄의 소스는 빼고 묻는다. 앞서 잰 값과 같은 일을 재려는 것이다.
                    let request = Request { name: Some(name.clone()), file: Some(rel.clone()), limit: 60, cursor: None, source: true, snippets: false };
                    find(&reading, &root, &request, &Pending::default(), || {}).expect("질의");
                    asked.push(started.elapsed());
                    let (found, expected) = (users(rel, name), if edited { 0 } else { before.expect("끝점이 있다") });
                    if found != expected {
                        eprintln!("  어긋남({}): 쓰는 곳이 {expected} 이어야 하는데 {found}", edit.label);
                        correct = false;
                    }
                }
                // 반영 뒤에 뒤에서 하는 일이다. 이것이 끝나기 전의 메서드 질의는 그 자리에서 가려 답이 같고 느리다.
                let started = Instant::now();
                index.settle_all().expect("호출 가리기");
                settling.push(started.elapsed());
                if round == 0 {
                    let want = if edited { rebuilt(&root) } else { original.clone() };
                    if index.dump().expect("늘어놓기") != want {
                        eprintln!("  어긋남({}): {} 뒤의 그래프가 다시 색인한 그래프와 다름", edit.label, if edited { "수정" } else { "되돌리기" });
                        correct = false;
                    }
                }
            }
        }
        let ((there, there_max), (back, back_max), (settle, settle_max)) = (median(&mut there), median(&mut back), median(&mut settling));
        println!(
            "| {} | `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            edit.label,
            edit.shown,
            if structural { "예" } else { "아니오" },
            relinked,
            ms(there),
            ms(there_max),
            ms(back),
            ms(back_max),
            if asked.is_empty() { "-".to_string() } else { ms(median(&mut asked).0) },
            ms(settle),
            ms(settle_max),
            if correct { "예" } else { "아니오" },
        );
    }
    drop(reading);
    drop(index);
    forget(&db_path);
}
