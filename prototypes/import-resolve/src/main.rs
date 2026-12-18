// Rust 쪽: 정답 파일의 (프로젝트, 파일, import 문자열)을 oxc_resolver 로 풀어 한 줄씩 낸다.
// 사용: import-resolve <저장소 폴더> <정답 jsonl> <출력 jsonl>
//   manual = 그 줄의 프로젝트 설정 파일을 지정해서 푼 결과
//   auto   = 설정 파일을 지정하지 않고 파일 위치에서 찾게 한 결과
// 경로는 저장소 폴더 기준 상대 경로다. 저장소 밖이거나 node_modules 안이면 null 이다.
use std::{
    collections::HashMap,
    env, fs,
    io::{BufRead, BufReader, BufWriter, Write},
    time::Instant,
};

use import_resolve::{in_repo, options};
use oxc_resolver::{Resolver, TsconfigDiscovery, TsconfigOptions, TsconfigReferences};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
struct Row {
    project: String,
    file: String,
    spec: String,
}

#[derive(Serialize)]
struct Out<'a> {
    project: &'a str,
    file: &'a str,
    spec: &'a str,
    manual: Option<String>,
    auto: Option<String>,
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let root = fs::canonicalize(&args[1]).expect("저장소 폴더");
    let rows: Vec<Row> = BufReader::new(fs::File::open(&args[2]).expect("정답 파일"))
        .lines()
        .map(|line| serde_json::from_str(&line.expect("줄 읽기")).expect("정답 줄 형식"))
        .collect();
    let mut out = BufWriter::new(fs::File::create(&args[3]).expect("출력 파일"));

    let started = Instant::now();
    let auto = Resolver::new(options(TsconfigDiscovery::Auto));
    let mut manual: HashMap<&str, Resolver> = HashMap::new();
    for row in &rows {
        let file = root.join(&row.file);
        let by_project = manual.entry(row.project.as_str()).or_insert_with(|| {
            auto.clone_with_options(options(TsconfigDiscovery::Manual(TsconfigOptions {
                config_file: root.join(&row.project),
                references: TsconfigReferences::Disabled,
            })))
        });
        let line = Out {
            project: &row.project,
            file: &row.file,
            spec: &row.spec,
            manual: by_project.resolve_dts(&file, &row.spec).ok().and_then(|r| in_repo(&root, r.path())),
            auto: auto.resolve_dts(&file, &row.spec).ok().and_then(|r| in_repo(&root, r.path())),
        };
        serde_json::to_writer(&mut out, &line).expect("쓰기");
        out.write_all(b"\n").expect("쓰기");
    }
    out.flush().expect("쓰기");
    eprintln!(
        "{}: import {}건을 두 방식으로 푸는 데 {:.2}초",
        root.file_name().and_then(|n| n.to_str()).unwrap_or(""),
        rows.len(),
        started.elapsed().as_secs_f64()
    );
}
