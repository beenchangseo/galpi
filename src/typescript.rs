//! Tells the refresh side which config files TypeScript and JavaScript import resolution read.
use std::{
    collections::BTreeSet,
    fs, io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use oxc_resolver::{FileMetadata, FileSystem, FileSystemOs, ResolveError, ResolveOptions, ResolverGeneric, TsConfig, TsconfigDiscovery};

use crate::{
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

    pub(super) fn resolve(&self, from: &Path, spec: &str, indexed: Indexed) -> rusqlite::Result<Option<PathBuf>> {
        let found = self.resolver.resolve_dts(from, spec).ok().map(|resolution| resolution.path().to_path_buf());
        match &self.packages {
            Some(packages) => packages.resolve(self, from, spec, found, indexed),
            None => Ok(found),
        }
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

    pub(super) fn take_reads(&self) -> BTreeSet<String> {
        std::mem::take(&mut *self.reading.lock().unwrap())
    }
}
