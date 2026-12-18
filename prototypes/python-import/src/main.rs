// Python import 를 ty_module_resolver 로 풀어 파일마다 어느 파일로 이어지는지 낸다. 정답 쪽 입력은 받지 않는다.
// 사용: python-import <저장소 폴더> <출력 jsonl> <뿌리 json>
//   basic  = 저장소 폴더와 그 아래 src 만 뿌리로 삼고, 못 풀면 부품이 스스로 위 폴더를 훑게 둔 결과
//   scoped = 프로젝트(pyproject.toml, setup.py, setup.cfg 가 있는 폴더)마다 자기 뿌리를 먼저, 다른 프로젝트의 뿌리를 뒤에 둔 결과
//            자기 뿌리는 프로젝트 폴더, 그 아래 src, pyproject.toml 이 선언한 소스 폴더다.
// 뿌리 json 은 정답 쪽(pyright)에 같은 뿌리를 알려 주는 데 쓴다.
use std::{
    collections::{BTreeSet, HashSet},
    env, fs,
    io::{BufWriter, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use ruff_db::{
    Db as SourceDb,
    files::{File, Files, system_path_to_file},
    system::{OsSystem, System, SystemPath, SystemPathBuf},
    vendored::VendoredFileSystem,
};
use ruff_python_ast::{
    PySourceType, PythonVersion, Stmt,
    statement_visitor::{StatementVisitor, walk_stmt},
};
use ruff_python_parser::parse_unchecked_source;
use serde::Serialize;
use ty_module_resolver::{
    ImportingFile, ModuleName, ResolverEnvironment, SearchPathSettings, UseDefaultStrategy, resolve_module,
};

// 부품이 요구하는 저장소 객체. 파일 시스템과 내장 표준 라이브러리 정보를 쥐고 있다.
#[salsa::db]
#[derive(Clone)]
struct Db {
    storage: salsa::Storage<Self>,
    files: Files,
    system: OsSystem,
    vendored: VendoredFileSystem,
}

#[salsa::db]
impl salsa::Database for Db {}

#[salsa::db]
impl SourceDb for Db {
    fn vendored(&self) -> &VendoredFileSystem {
        &self.vendored
    }
    fn system(&self) -> &dyn System {
        &self.system
    }
    fn files(&self) -> &Files {
        &self.files
    }
}

#[salsa::db]
impl ty_module_resolver::Db for Db {}

enum Import {
    /// import a.b.c 또는 import a.b.c as x
    Plain { name: String, alias: bool },
    /// from <점 level 개><module> import names
    From { module: Option<String>, level: u32, names: Vec<String> },
}

/// 파일 안의 모든 import 문을 모은다. 함수 안, if 안, try 안의 것도 포함한다.
struct Imports(Vec<Import>);

impl<'a> StatementVisitor<'a> for Imports {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Import(import) => {
                self.0.extend(import.names.iter().map(|alias| Import::Plain {
                    name: alias.name.as_str().to_string(),
                    alias: alias.asname.is_some(),
                }));
            }
            Stmt::ImportFrom(from) => self.0.push(Import::From {
                module: from.module.as_ref().map(|module| module.as_str().to_string()),
                level: from.level,
                names: from.names.iter().map(|alias| alias.name.as_str().to_string()).collect(),
            }),
            _ => walk_stmt(self, stmt),
        }
    }
}

struct Project {
    dir: PathBuf,
    /// 이 프로젝트의 뿌리: 프로젝트 폴더, 있으면 그 아래 src, 설정 파일이 선언한 소스 폴더
    roots: Vec<PathBuf>,
    files: Vec<PathBuf>,
}

#[derive(Serialize)]
struct ProjectOut {
    dir: String,
    roots: Vec<String>,
    other_roots: Vec<String>,
    nested: Vec<String>,
    files: usize,
}

#[derive(Serialize, Default)]
struct FileOut {
    file: String,
    project: String,
    /// 문법 오류가 있어 일부만 읽은 파일
    broken: bool,
    basic: BTreeSet<String>,
    scoped: BTreeSet<String>,
    /// 다른 프로젝트의 뿌리에서 풀렸는데 같은 이름이 다른 프로젝트 둘 이상에 있어 확정하지 않은 것
    ambiguous: BTreeSet<String>,
    /// from 패키지 import * 의 패키지 폴더. 정답 쪽이 그 폴더의 모듈을 모두 연결로 세는 것을 가려내는 데 쓴다.
    star_dirs: BTreeSet<String>,
    /// 못 푼 절대 import. 대부분 설치하지 않은 바깥 패키지다.
    unresolved: BTreeSet<String>,
    /// 그 가운데 첫 이름이 뿌리로 잡지 못한 폴더 바로 아래의 패키지나 모듈 이름과 같은 것. 뿌리를 놓쳤을 수 있다.
    local_unresolved: BTreeSet<String>,
    /// 부품이 못 풀어 파일 위치로 직접 푼 상대 import 의 연결 수
    by_path: usize,
    imports: usize,
}

const MARKERS: [&str; 3] = ["pyproject.toml", "setup.py", "setup.cfg"];

/// pyproject.toml 에서 소스 폴더를 선언하는 자리. 빌드 도구와 검사 도구마다 자리가 다르다.
// ponytail: 시험 자료에 나온 자리만 읽는다. hatch, poetry, uv, maturin, pdm 의 자리는 읽지 않는다.
const DECLARED: [&[&str]; 5] = [
    &["tool", "setuptools", "packages", "find", "where"],
    &["tool", "setuptools", "package-dir"],
    &["tool", "pytest", "ini_options", "pythonpath"],
    &["tool", "mypy", "mypy_path"],
    &["tool", "pyright", "extraPaths"],
];

/// 프로젝트 폴더의 pyproject.toml 이 선언한 소스 폴더 가운데 실제로 있는 것.
fn declared_roots(dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(dir.join("pyproject.toml")) else { return Vec::new() };
    let Ok(config) = text.parse::<toml::Table>() else { return Vec::new() };
    let mut found = Vec::new();
    for keys in DECLARED {
        let (last, parents) = keys.split_last().expect("키가 하나 이상");
        let value = parents
            .iter()
            .try_fold(&config, |table, key| table.get(*key)?.as_table())
            .and_then(|table| table.get(*last));
        // 값의 모양은 자리마다 다르다: 폴더 목록, 패키지 이름에서 폴더로 가는 표, 구분자로 이은 글자.
        let texts: Vec<&str> = match value {
            Some(toml::Value::Array(items)) => items.iter().filter_map(toml::Value::as_str).collect(),
            Some(toml::Value::Table(table)) => table.values().filter_map(toml::Value::as_str).collect(),
            Some(toml::Value::String(text)) => text.split([':', ',']).collect(),
            _ => Vec::new(),
        };
        for text in texts {
            let text = text.trim().trim_start_matches("$MYPY_CONFIG_FILE_DIR/");
            // 프로젝트 폴더 밖을 가리키는 선언은 쓰지 않는다.
            if let Ok(path) = fs::canonicalize(dir.join(text)) {
                if path.is_dir() && path.starts_with(dir) && !found.contains(&path) {
                    found.push(path);
                }
            }
        }
    }
    found
}

fn skip_dir(name: &str) -> bool {
    name.starts_with('.') || name == "node_modules" || name == "__pycache__"
}

/// 폴더를 걸어 .py 파일을 가장 가까운 프로젝트에 넣는다. `owner` 는 지금 폴더가 속한 프로젝트의 번호다.
/// `names` 에는 패키지가 아닌 폴더와 그 바로 아래에서 import 할 수 있는 이름을 모은다.
fn walk(dir: &Path, owner: usize, projects: &mut Vec<Project>, names: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    // __init__.py 가 있는 폴더는 패키지다. 그 안의 setup.py 는 표지가 아니라 setup 이라는 모듈이다.
    let marked = MARKERS.iter().any(|marker| dir.join(marker).is_file()) && !dir.join("__init__.py").is_file();
    let plain_dir = !dir.join("__init__.py").is_file();
    let owner = if projects.is_empty() || marked {
        let mut roots = vec![dir.to_path_buf()];
        for root in std::iter::once(dir.join("src")).chain(declared_roots(dir)) {
            if root.is_dir() && !roots.contains(&root) {
                roots.push(root);
            }
        }
        projects.push(Project { dir: dir.to_path_buf(), roots, files: Vec::new() });
        projects.len() - 1
    } else {
        owner
    };
    for entry in entries {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        // 링크는 따라가지 않는다.
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_dir() {
            if !skip_dir(&name) {
                if plain_dir && entry.path().join("__init__.py").is_file() {
                    names.push((dir.to_path_buf(), name.to_string()));
                }
                walk(&entry.path(), owner, projects, names);
            }
        } else if kind.is_file() {
            if let Some(stem) = name.strip_suffix(".py") {
                if plain_dir {
                    names.push((dir.to_path_buf(), stem.to_string()));
                }
                projects[owner].files.push(entry.path());
            }
        }
    }
}

/// 뿌리 바로 아래에서 import 할 수 있는 이름들.
fn top_names(root: &Path) -> HashSet<String> {
    let Ok(entries) = fs::read_dir(root) else { return HashSet::new() };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && !skip_dir(&name) => Some(name),
                Ok(kind) if kind.is_file() => {
                    name.strip_suffix(".pyi").or_else(|| name.strip_suffix(".py")).map(str::to_string)
                }
                _ => None,
            }
        })
        .collect()
}

/// 상대 import 를 파일 위치로 푼다. 부품은 파일의 모듈 이름을 거쳐 푸는데, 폴더나 파일 이름이
/// 파이썬 이름이 될 수 없으면(예: async 폴더, 하이픈이 든 파일) 모듈 이름을 만들지 못한다.
fn relative_by_path(file: &Path, level: u32, module: Option<&str>, names: &[String]) -> Vec<PathBuf> {
    let Some(mut base) = file.parent().map(Path::to_path_buf) else { return Vec::new() };
    for _ in 1..level {
        if !base.pop() {
            return Vec::new();
        }
    }
    base.extend(module.into_iter().flat_map(|module| module.split('.')));
    // 패키지 폴더가 같은 이름의 모듈 파일보다 먼저다. 타입 선언 파일(.pyi)이 .py 보다 먼저다.
    let module_file = |path: &Path, package_only: bool| {
        let mut candidates = vec![path.join("__init__.pyi"), path.join("__init__.py")];
        if !package_only {
            candidates.extend([path.with_extension("pyi"), path.with_extension("py")]);
        }
        candidates.into_iter().find(|candidate| candidate.is_file())
    };
    let mut found: Vec<PathBuf> = module_file(&base, module.is_none()).into_iter().collect();
    found.extend(names.iter().filter(|name| *name != "*").filter_map(|name| module_file(&base.join(name), false)));
    found
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let root = fs::canonicalize(&args[1]).expect("저장소 폴더");
    let mut out = BufWriter::new(fs::File::create(&args[2]).expect("출력 파일"));
    let started = Instant::now();

    // 0번 프로젝트는 저장소 폴더다. 표지 파일이 없어도 프로젝트로 본다.
    let mut projects = Vec::new();
    let mut plain_dir_names = Vec::new();
    walk(&root, 0, &mut projects, &mut plain_dir_names);
    // 뿌리로 잡지 못한 폴더 바로 아래의 이름들. 못 푼 import 가 여기 있으면 뿌리를 놓쳤을 수 있다.
    let missed_root_names: HashSet<String> = plain_dir_names
        .into_iter()
        .filter(|(dir, _)| !projects.iter().any(|project| project.roots.contains(dir)))
        .map(|(_, name)| name)
        .collect();

    let rel = |path: &Path| path.strip_prefix(&root).expect("저장소 안의 경로").to_string_lossy().to_string();
    let system_path = |path: &Path| SystemPathBuf::from_path_buf(path.to_path_buf()).expect("UTF-8 경로");

    // 뿌리마다 (프로젝트 번호, 바로 아래의 이름들). 다른 프로젝트에 같은 이름이 몇 개 있는지 세는 데 쓴다.
    let all_roots: Vec<(usize, &PathBuf, HashSet<String>)> = projects
        .iter()
        .enumerate()
        .flat_map(|(index, project)| project.roots.iter().map(move |r| (index, r, top_names(r))))
        .collect();
    let other_roots = |index: usize| all_roots.iter().filter(move |(owner, ..)| *owner != index);

    let roots_json: Vec<ProjectOut> = projects
        .iter()
        .enumerate()
        .map(|(index, project)| ProjectOut {
            dir: rel(&project.dir),
            roots: project.roots.iter().map(|r| rel(r)).collect(),
            other_roots: other_roots(index).map(|(_, r, _)| rel(r)).collect(),
            nested: projects
                .iter()
                .filter(|other| other.dir != project.dir && other.dir.starts_with(&project.dir))
                .map(|other| rel(&other.dir))
                .collect(),
            files: project.files.len(),
        })
        .collect();
    fs::write(&args[3], serde_json::to_string_pretty(&roots_json).expect("뿌리 json")).expect("뿌리 파일");

    let db = Db {
        storage: salsa::Storage::new(None),
        files: Files::default(),
        system: OsSystem::new(system_path(&root)),
        vendored: ty_vendored::file_system().clone(),
    };
    let environment = |roots: Vec<SystemPathBuf>| {
        let paths = SearchPathSettings::new(roots)
            .to_search_paths(db.system(), db.vendored(), &UseDefaultStrategy)
            .expect("탐색 경로");
        paths.try_register_static_roots(&db);
        ResolverEnvironment::new(&db, PythonVersion::default(), &paths)
    };
    let basic_env = environment(projects[0].roots.iter().map(|r| system_path(r)).collect());

    // 저장소 안의 파일이면 상대 경로. 표준 라이브러리, 저장소 밖, 숨긴 폴더는 None.
    let in_repo = |path: &SystemPath| {
        let rel = path.as_std_path().strip_prefix(&root).ok()?.to_str()?;
        (!rel.split('/').any(skip_dir)).then(|| rel.to_string())
    };

    let mut counts = (0usize, 0usize, 0usize); // 파일, import, 문법 오류 파일
    for (index, project) in projects.iter().enumerate() {
        let scoped_env = environment(
            project.roots.iter().chain(other_roots(index).map(|(_, r, _)| *r)).map(|r| system_path(r)).collect(),
        );
        let own_roots: HashSet<SystemPathBuf> = project.roots.iter().map(|r| system_path(r)).collect();
        let foreign_roots: HashSet<SystemPathBuf> = other_roots(index).map(|(_, r, _)| system_path(r)).collect();
        // 이 이름을 가진 다른 프로젝트의 뿌리가 둘 이상인가
        let crowded = |name: &ModuleName| {
            other_roots(index).filter(|(_, _, names)| names.contains(name.first_component())).count() > 1
        };

        for path in &project.files {
            let Ok(source) = fs::read_to_string(path) else { continue };
            let Ok(file) = system_path_to_file(&db, system_path(path)) else { continue };
            let parsed = parse_unchecked_source(&source, PySourceType::Python);
            let mut imports = Imports(Vec::new());
            imports.visit_body(parsed.suite());

            let mut line = FileOut {
                file: rel(path),
                project: rel(&project.dir),
                broken: parsed.has_invalid_syntax(),
                imports: imports.0.len(),
                ..FileOut::default()
            };
            counts.0 += 1;
            counts.1 += imports.0.len();
            counts.2 += usize::from(line.broken);

            for (scoped, env) in [(false, basic_env), (true, scoped_env)] {
                let importing = ImportingFile::File(file, env);
                // 모듈 이름 하나를 풀어 연결을 더한다. 풀렸으면(저장소 밖 포함) 그 모듈 파일을 돌려준다.
                let add = |line: &mut FileOut, name: &ModuleName, base: bool| -> Option<File> {
                    let Some(module) = resolve_module(&db, importing, name) else {
                        if scoped && base {
                            line.unresolved.insert(name.to_string());
                            if missed_root_names.contains(name.first_component()) {
                                line.local_unresolved.insert(name.to_string());
                            }
                        }
                        return None;
                    };
                    let target_file = module.file(&db)?;
                    let target = in_repo(target_file.path(&db).as_system_path()?)?;
                    if !scoped {
                        line.basic.insert(target);
                        return Some(target_file);
                    }
                    let from_root = module.search_path(&db).and_then(|p| p.as_system_path());
                    let foreign =
                        from_root.is_some_and(|p| foreign_roots.contains(p) && !own_roots.contains(p));
                    if foreign && crowded(name) {
                        line.ambiguous.insert(target);
                    } else {
                        line.scoped.insert(target);
                    }
                    Some(target_file)
                };
                for import in &imports.0 {
                    match import {
                        Import::Plain { name, alias } => {
                            // import a.b.c 는 이름 a 를 만들므로 a, a.b 로도 이어진다. as 가 붙으면 a.b.c 하나다.
                            // 실행할 때는 어느 쪽이든 a, a.b 를 불러오지만, 정답 쪽이 세는 방식에 맞춘다.
                            if let Some(name) = ModuleName::new(name) {
                                for ancestor in name.ancestors().take(if *alias { 1 } else { usize::MAX }) {
                                    add(&mut line, &ancestor, ancestor == name);
                                }
                            }
                        }
                        Import::From { module, level, names } => {
                            let base = ModuleName::from_identifier_parts(&db, importing, module.as_deref(), *level).ok();
                            if *level > 0 && !base.as_ref().is_some_and(|base| resolve_module(&db, importing, base).is_some()) {
                                for target in relative_by_path(path, *level, module.as_deref(), names) {
                                    if let Some(target) = SystemPath::from_std_path(&target).and_then(in_repo) {
                                        line.by_path += usize::from(scoped);
                                        if scoped { line.scoped.insert(target) } else { line.basic.insert(target) };
                                    }
                                }
                                continue;
                            }
                            let Some(base) = base else { continue };
                            let package = add(&mut line, &base, *level == 0);
                            for name in names {
                                if name == "*" {
                                    // 패키지의 __init__ 파일이 있는 폴더
                                    let dir = package
                                        .and_then(|file| file.path(&db).as_system_path())
                                        .filter(|p| p.file_stem() == Some("__init__"))
                                        .and_then(|p| p.parent())
                                        .and_then(in_repo);
                                    line.star_dirs.extend(dir);
                                } else if let Some(sub) = ModuleName::new(name) {
                                    // from 패키지 import 하위모듈 이면 하위 모듈 파일로도 이어진다.
                                    add(&mut line, &base.join(&sub), false);
                                }
                            }
                        }
                    }
                }
            }
            serde_json::to_writer(&mut out, &line).expect("쓰기");
            out.write_all(b"\n").expect("쓰기");
        }
    }
    out.flush().expect("쓰기");
    eprintln!(
        "{}: 프로젝트 {}개, 파일 {}개, import 문 {}개, 문법 오류가 난 파일 {}개, {:.2}초",
        root.file_name().and_then(|n| n.to_str()).unwrap_or(""),
        projects.iter().filter(|p| !p.files.is_empty()).count(),
        counts.0,
        counts.1,
        counts.2,
        started.elapsed().as_secs_f64()
    );
}
