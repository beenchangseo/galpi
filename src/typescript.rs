//! What only TypeScript needs: which config files import resolution read (for the refresh side), and which imports the compiler leaves in the file it writes.
use std::{
    borrow::Cow,
    collections::BTreeSet,
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
};

use tree_sitter::Node;

use oxc_resolver::{FileMetadata, FileSystem, FileSystemOs, ResolveError, ResolveOptions, ResolverGeneric, TsConfig, TsconfigDiscovery};

use crate::{
    extract::{DECORATED, DROPPED, LOADED},
    lang,
    node_packages::{Indexed, NodePackages},
};

type ReadPaths = Arc<Mutex<BTreeSet<String>>>;

struct TrackedFiles {
    root: PathBuf,
    reads: ReadPaths,
    os: FileSystemOs,
}

impl TrackedFiles {
    /// Records a config file the resolver tried to read. `found` says whether the file was read.
    /// Missing files whose name marks them as config (`lang::is_config`) are not recorded: if one appears, a notification for that name triggers re-resolution.
    /// The resolver tries `package.json` in every folder, so recording those would pile up one unused row per folder.
    fn record(&self, path: &Path, found: bool) {
        if !found && path.file_name().and_then(|name| name.to_str()).is_some_and(lang::is_config) {
            return;
        }
        if let Some(relative) = path.strip_prefix(&self.root).ok().and_then(Path::to_str) {
            self.reads.lock().unwrap().insert(relative.to_string());
        }
    }
}

impl FileSystem for TrackedFiles {
    fn new() -> Self {
        Self { root: PathBuf::new(), reads: ReadPaths::default(), os: FileSystemOs::new() }
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        // oxc_resolver reads package.json through this path.
        let read = self.os.read(path);
        self.record(path, read.is_ok());
        read
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        // tsconfig, and configs reached through extends and references, are read through this path.
        let read = self.os.read_to_string(path);
        self.record(path, read.is_ok());
        if let Ok(target) = self.os.canonicalize(path)
            && target != path
        {
            self.record(&target, true);
        }
        read
    }

    fn metadata(&self, path: &Path) -> io::Result<FileMetadata> {
        self.os.metadata(path)
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<FileMetadata> {
        self.os.symlink_metadata(path)
    }

    fn read_link(&self, path: &Path) -> Result<PathBuf, ResolveError> {
        self.os.read_link(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        self.os.canonicalize(path)
    }
}

pub(super) struct TypeScriptImports {
    resolver: ResolverGeneric<TrackedFiles>,
    reading: ReadPaths,
    /// The packages of this repository. None until the folders were walked in this process.
    pub(super) packages: Option<NodePackages>,
}

impl TypeScriptImports {
    pub(super) fn new(root: &Path) -> Self {
        let reading = ReadPaths::default();
        let fs = TrackedFiles { root: root.to_path_buf(), reads: reading.clone(), os: FileSystemOs::new() };
        let resolver = ResolverGeneric::new_with_file_system(fs, ResolveOptions {
            // Only a config file that actually lists the file counts as that file's config.
            tsconfig: Some(TsconfigDiscovery::AutoStrict),
            // ponytail: one import condition only. require() and node16 per-file conditions are not told apart.
            condition_names: vec!["import".into()],
            ..ResolveOptions::default()
        });
        Self { resolver, reading, packages: None }
    }

    pub(super) fn begin(&mut self) {
        self.resolver.clear_cache();
        self.reading.lock().unwrap().clear();
        self.packages.iter().for_each(NodePackages::begin);
    }

    /// The path by which a file is looked for in the tsconfig files. A component file belongs to the project its script would belong to, as its own language tools have it.
    fn project<'a>(&self, file: &'a Path) -> Cow<'a, Path> {
        if !file.to_str().is_some_and(lang::is_component) || matches!(self.resolver.find_tsconfig(file), Ok(Some(_))) {
            return Cow::Borrowed(file);
        }
        Cow::Owned(lang::script(file))
    }

    pub(super) fn resolve(&self, from: &Path, spec: &str, indexed: Indexed) -> rusqlite::Result<Option<PathBuf>> {
        let from = &*self.project(from);
        // The compiler knows no component files. A path to one means that file, and only without it `card.svelte.ts`.
        let component = lang::is_component(spec).then(|| self.resolver.resolve_file(from, spec).ok()).flatten().filter(|found| found.path().to_str().is_some_and(lang::is_component));
        let found = component.or_else(|| self.resolver.resolve_dts(from, spec).ok()).map(|resolution| resolution.path().to_path_buf());
        match &self.packages {
            Some(packages) => packages.resolve(self, from, spec, found, indexed),
            None => Ok(found),
        }
    }

    /// Where in the repository `root` an import that leads to no file would lead: next to the importing file, or by an alias, a base folder or a package of the repository. None for one from outside.
    pub(super) fn missing(&self, root: &Path, from: &Path, spec: &str) -> Option<PathBuf> {
        if spec.starts_with('.') {
            return within(from.strip_prefix(root).ok()?.parent()?, Path::new(spec));
        }
        let aliased = || {
            let paths = self.resolver.find_tsconfig(&*self.project(from)).ok()??.resolve_path_alias_or_base_url(spec);
            paths.iter().find_map(|path| {
                // A base folder and the alias `*` take the name of every package too: one of the repository begins with a folder that is there.
                let plain = path.ends_with(spec).then(|| path.ancestors().nth(Path::new(spec).components().count() - 1)).flatten();
                let path = path.strip_prefix(root).ok()?;
                (plain.is_none_or(Path::is_dir) && !path.iter().any(|part| part.to_str().is_none_or(lang::skips))).then(|| path.to_path_buf())
            })
        };
        aliased().or_else(|| self.packages.as_ref()?.missing(from, spec))
    }

    /// The folders a tsconfig writes its build to (`outDir`, `declarationDir`), and its `rootDir`.
    pub(super) fn build(&self, config: &Path) -> (Vec<PathBuf>, Option<PathBuf>) {
        let Ok(config) = self.resolver.resolve_tsconfig(config) else { return Default::default() };
        let options = &config.compiler_options;
        let outputs: Vec<PathBuf> = [&options.out_dir, &options.declaration_dir].into_iter().flatten().cloned().collect();
        if outputs.is_empty() {
            return Default::default();
        }
        // oxc_resolver leaves out `rootDir`. It is written and inherited like `outDir`, so the same text with that name in its place gives it.
        let from = std::iter::once(config.path()).chain(config.extended_paths().iter().map(PathBuf::as_path)).find_map(|path| {
            let text = fs::read_to_string(path).ok()?.replace("\"outDir\"", "\"\"").replace("\"rootDir\"", "\"outDir\"");
            TsConfig::parse(true, path, path, text.replace("${configDir}", config.directory().to_str()?)).ok()?.compiler_options.out_dir
        });
        (outputs, from)
    }

    /// From which of `extract::Late` on the project of `file` keeps an import in what it compiles to.
    pub(super) fn keeps(&self, file: &Path) -> u8 {
        let Ok(Some(config)) = self.resolver.find_tsconfig(&*self.project(file)) else { return LOADED };
        let options = &config.compiler_options;
        let on = |option: Option<bool>| option == Some(true);
        if on(options.verbatim_module_syntax) || on(options.preserve_value_imports) || options.imports_not_used_as_values.as_deref().is_some_and(|what| what != "remove") {
            DROPPED
        } else if on(options.emit_decorator_metadata) {
            DECORATED
        } else {
            LOADED
        }
    }

    pub(super) fn take_reads(&self) -> BTreeSet<String> {
        std::mem::take(&mut *self.reading.lock().unwrap())
    }
}

/// The path `spec` leads to from a folder of the repository. None if it leaves the repository.
fn within(folder: &Path, spec: &Path) -> Option<PathBuf> {
    let mut path = folder.to_path_buf();
    for part in spec.components() {
        match part {
            Component::Normal(name) => path.push(name),
            Component::ParentDir if !path.pop() => return None,
            _ => {}
        }
    }
    Some(path)
}

/// How the import of the name `local` loads: the compiler keeps it only if the name is used as a value somewhere.
pub(super) fn used(root: Node, source: &str, local: &str) -> u8 {
    let word = |c: char| c.is_alphanumeric() || matches!(c, '_' | '$');
    let mut how = DROPPED;
    for (at, _) in source.match_indices(local) {
        let end = at + local.len();
        if source[..at].ends_with(word) || source[end..].starts_with(word) {
            continue;
        }
        let Some(node) = root.descendant_for_byte_range(at, end).filter(|node| node.byte_range() == (at..end)) else { continue };
        match node.kind() {
            "identifier" | "shorthand_property_identifier" => {
                // `typeof a.b` and `a.b.T` are types too.
                let around = std::iter::successors(node.parent(), |node| node.parent()).find(|node| !matches!(node.kind(), "nested_identifier" | "member_expression"));
                if !around.is_some_and(|around| matches!(around.kind(), "import_specifier" | "import_clause" | "namespace_import" | "import_require_clause" | "type_query" | "nested_type_identifier")) {
                    return LOADED;
                }
            }
            "type_identifier" if how == DROPPED && decorated(node, source) => how = DECORATED,
            _ => {}
        }
    }
    how
}

/// Whether decorator metadata reads the type at `node`: of a decorated property, of a decorated method, or of the constructor of a decorated class. A decorated parameter counts for its method.
fn decorated(node: Node, source: &str) -> bool {
    let marked = |node: Node| node.children(&mut node.walk()).any(|child| child.kind() == "decorator");
    let within = ["generic_type", "type_annotation", "required_parameter", "optional_parameter"];
    let Some(place) = std::iter::successors(node.parent(), |node| node.parent()).find(|node| !within.contains(&node.kind())) else { return false };
    let method = match place.kind() {
        "public_field_definition" => return marked(place),
        "formal_parameters" if place.children(&mut place.walk()).any(marked) => return true,
        "formal_parameters" => place.parent(),
        _ => Some(place),
    };
    let Some(method) = method.filter(|method| method.kind() == "method_definition") else { return false };
    let class = method.parent().and_then(|body| body.parent());
    method.prev_sibling().is_some_and(|before| before.kind() == "decorator")
        || (method.child_by_field_name("name").is_some_and(|name| &source[name.byte_range()] == "constructor")
            && class.is_some_and(|class| marked(class) || class.parent().is_some_and(|around| around.kind() == "export_statement" && marked(around))))
}

/// Whether this is a JavaScript file, which may load others with `require()`.
pub(super) fn script(path: &Path) -> bool {
    oxc_span::SourceType::from_path(path).is_ok_and(|kind| !kind.is_typescript())
}
