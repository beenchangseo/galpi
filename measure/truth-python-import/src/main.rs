// Resolves Python imports with ty_module_resolver and emits which files each file links to. Takes no input from the truth side.
// Usage: python-import <repository folder> <output jsonl> <roots json>
//   basic  = only the repository folder and its src are roots; when resolution fails, the resolver is left to scan the folders above by itself
//   scoped = per project (a folder with pyproject.toml, setup.py or setup.cfg), its own roots first and other projects' roots after
//            A project's own roots are the project folder, its src, and the source folders pyproject.toml declares.
// The roots json is used to give the truth side (pyright) the same roots.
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

// The database object the resolver requires. It holds the file system and the bundled standard library information.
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
    /// import a.b.c or import a.b.c as x
    Plain { name: String, alias: bool },
    /// from <level dots><module> import names
    From { module: Option<String>, level: u32, names: Vec<String> },
}

/// Collects every import statement in a file, including those inside functions, if and try.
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
    /// This project's roots: the project folder, its src if present, and the source folders the config file declares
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
    /// Files read only in part because of syntax errors
    broken: bool,
    basic: BTreeSet<String>,
    scoped: BTreeSet<String>,
    /// Resolved through another project's root, but left undecided because the same name exists in two or more other projects
    ambiguous: BTreeSet<String>,
    /// Package folders of from package import *. Used to tell apart the truth side counting every module of that folder as a link.
    star_dirs: BTreeSet<String>,
    /// Unresolved absolute imports. Mostly external packages that are not installed.
    unresolved: BTreeSet<String>,
    /// Of those, the ones whose first name equals a package or module name directly under a folder not taken as a root. A root may have been missed.
    local_unresolved: BTreeSet<String>,
    /// Number of links of relative imports the resolver could not resolve and that were resolved directly by file position
    by_path: usize,
    imports: usize,
}

const MARKERS: [&str; 3] = ["pyproject.toml", "setup.py", "setup.cfg"];

/// Places in pyproject.toml that declare source folders. Each build and check tool uses a different place.
// ponytail: reads only the places that appeared in the test data. The places of hatch, poetry, uv, maturin and pdm are not read.
const DECLARED: [&[&str]; 5] = [
    &["tool", "setuptools", "packages", "find", "where"],
    &["tool", "setuptools", "package-dir"],
    &["tool", "pytest", "ini_options", "pythonpath"],
    &["tool", "mypy", "mypy_path"],
    &["tool", "pyright", "extraPaths"],
];

/// Source folders declared by the project folder's pyproject.toml that actually exist.
fn declared_roots(dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(dir.join("pyproject.toml")) else { return Vec::new() };
    let Ok(config) = text.parse::<toml::Table>() else { return Vec::new() };
    let mut found = Vec::new();
    for keys in DECLARED {
        let (last, parents) = keys.split_last().expect("at least one key");
        let value = parents
            .iter()
            .try_fold(&config, |table, key| table.get(*key)?.as_table())
            .and_then(|table| table.get(*last));
        // The value's shape differs per place: a folder list, a map from package name to folder, or a delimited string.
        let texts: Vec<&str> = match value {
            Some(toml::Value::Array(items)) => items.iter().filter_map(toml::Value::as_str).collect(),
            Some(toml::Value::Table(table)) => table.values().filter_map(toml::Value::as_str).collect(),
            Some(toml::Value::String(text)) => text.split([':', ',']).collect(),
            _ => Vec::new(),
        };
        for text in texts {
            let text = text.trim().trim_start_matches("$MYPY_CONFIG_FILE_DIR/");
            // Declarations pointing outside the project folder are not used.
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

/// Walks folders and puts .py files into the nearest project. `owner` is the index of the project the current folder belongs to.
/// `names` collects folders that are not packages and the importable names directly under them.
fn walk(dir: &Path, owner: usize, projects: &mut Vec<Project>, names: &mut Vec<(PathBuf, String)>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(fs::DirEntry::file_name);
    // A folder with __init__.py is a package. A setup.py inside it is not a marker but a module named setup.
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
        // Links are not followed.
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

/// The importable names directly under a root.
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

/// Resolves a relative import by file position. The resolver goes through the file's module name, but when a folder or file name
/// cannot be a Python name (for example an async folder, or a file name with a hyphen), it cannot build the module name.
fn relative_by_path(file: &Path, level: u32, module: Option<&str>, names: &[String]) -> Vec<PathBuf> {
    let Some(mut base) = file.parent().map(Path::to_path_buf) else { return Vec::new() };
    for _ in 1..level {
        if !base.pop() {
            return Vec::new();
        }
    }
    base.extend(module.into_iter().flat_map(|module| module.split('.')));
    // A package folder comes before a module file of the same name. A type stub (.pyi) comes before .py.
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
    let root = fs::canonicalize(&args[1]).expect("repository folder");
    let mut out = BufWriter::new(fs::File::create(&args[2]).expect("output file"));
    let started = Instant::now();

    // Project 0 is the repository folder. It counts as a project even without a marker file.
    let mut projects = Vec::new();
    let mut plain_dir_names = Vec::new();
    walk(&root, 0, &mut projects, &mut plain_dir_names);
    // Names directly under folders not taken as roots. If an unresolved import is here, a root may have been missed.
    let missed_root_names: HashSet<String> = plain_dir_names
        .into_iter()
        .filter(|(dir, _)| !projects.iter().any(|project| project.roots.contains(dir)))
        .map(|(_, name)| name)
        .collect();

    let rel = |path: &Path| path.strip_prefix(&root).expect("path inside the repository").to_string_lossy().to_string();
    let system_path = |path: &Path| SystemPathBuf::from_path_buf(path.to_path_buf()).expect("UTF-8 path");

    // Per root, (project index, names directly under it). Used to count how many other projects have the same name.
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
    fs::write(&args[3], serde_json::to_string_pretty(&roots_json).expect("roots json")).expect("roots file");

    let db = Db {
        storage: salsa::Storage::new(None),
        files: Files::default(),
        system: OsSystem::new(system_path(&root)),
        vendored: ty_vendored::file_system().clone(),
    };
    let environment = |roots: Vec<SystemPathBuf>| {
        let paths = SearchPathSettings::new(roots)
            .to_search_paths(db.system(), db.vendored(), &UseDefaultStrategy)
            .expect("search paths");
        paths.try_register_static_roots(&db);
        ResolverEnvironment::new(&db, PythonVersion::default(), &paths)
    };
    let basic_env = environment(projects[0].roots.iter().map(|r| system_path(r)).collect());

    // A relative path if the file is in the repository. None for the standard library, outside the repository, and hidden folders.
    let in_repo = |path: &SystemPath| {
        let rel = path.as_std_path().strip_prefix(&root).ok()?.to_str()?;
        (!rel.split('/').any(skip_dir)).then(|| rel.to_string())
    };

    let mut counts = (0usize, 0usize, 0usize); // files, imports, files with syntax errors
    for (index, project) in projects.iter().enumerate() {
        let scoped_env = environment(
            project.roots.iter().chain(other_roots(index).map(|(_, r, _)| *r)).map(|r| system_path(r)).collect(),
        );
        let own_roots: HashSet<SystemPathBuf> = project.roots.iter().map(|r| system_path(r)).collect();
        let foreign_roots: HashSet<SystemPathBuf> = other_roots(index).map(|(_, r, _)| system_path(r)).collect();
        // Whether two or more other projects' roots have this name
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
                // Resolve one module name and add the link. If resolved (including outside the repository), return that module file.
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
                            // import a.b.c binds the name a, so it also links to a and a.b. With as, only a.b.c.
                            // At run time both forms load a and a.b, but this follows how the truth side counts.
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
                                    // The folder holding the package's __init__ file
                                    let dir = package
                                        .and_then(|file| file.path(&db).as_system_path())
                                        .filter(|p| p.file_stem() == Some("__init__"))
                                        .and_then(|p| p.parent())
                                        .and_then(in_repo);
                                    line.star_dirs.extend(dir);
                                } else if let Some(sub) = ModuleName::new(name) {
                                    // from package import submodule also links to the submodule file.
                                    add(&mut line, &base.join(&sub), false);
                                }
                            }
                        }
                    }
                }
            }
            serde_json::to_writer(&mut out, &line).expect("write");
            out.write_all(b"\n").expect("write");
        }
    }
    out.flush().expect("write");
    eprintln!(
        "{}: {} projects, {} files, {} import statements, {} files with syntax errors, {:.2}s",
        root.file_name().and_then(|n| n.to_str()).unwrap_or(""),
        projects.iter().filter(|p| !p.files.is_empty()).count(),
        counts.0,
        counts.1,
        counts.2,
        started.elapsed().as_secs_f64()
    );
}
