// 측정 프로그램들이 같이 쓰는 해석 설정, 경로 판정, 파일 찾기.
use std::{
    fs,
    path::{Path, PathBuf},
};

use oxc_resolver::{ResolveOptions, TsconfigDiscovery};

pub fn options(tsconfig: TsconfigDiscovery) -> ResolveOptions {
    ResolveOptions {
        tsconfig: Some(tsconfig),
        // ponytail: import 조건 하나만 쓴다. require() 와 node16 의 파일별 조건은 가르지 않는다.
        // 저장소 안 연결만 재므로 지금은 영향이 작다. 패키지까지 재려면 파일별로 나눈다.
        condition_names: vec!["import".into()],
        ..ResolveOptions::default()
    }
}

/// 저장소 안의 파일이면 저장소 기준 상대 경로, 저장소 밖이거나 node_modules 안이면 None.
pub fn in_repo(root: &Path, resolved: &Path) -> Option<String> {
    let rel = resolved.strip_prefix(root).ok()?.to_str()?;
    (!rel.split('/').any(|part| part == "node_modules")).then(|| rel.to_string())
}

/// TypeScript 가 컴파일하는 코드 파일인가. 선언 파일(.d.ts)은 뺀다.
pub fn is_code(name: &str) -> bool {
    let declaration = [".d.ts", ".d.mts", ".d.cts"].iter().any(|end| name.ends_with(end));
    let code = ["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"]
        .iter()
        .any(|ext| name.rsplit_once('.').is_some_and(|(_, e)| e == *ext));
    code && !declaration
}

/// 폴더 아래의 코드 파일을 모은다. node_modules 와 .git 은 건너뛴다.
pub fn walk_files(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // 링크는 따라가지 않는다. 워크스페이스 링크로 같은 파일을 두 번 세지 않으려는 것이다.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if name != "node_modules" && name != ".git" {
                walk_files(&path, found);
            }
        } else if kind.is_file() && is_code(&name) {
            found.push(path);
        }
    }
}
