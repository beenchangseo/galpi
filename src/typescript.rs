//! TypeScript 와 JavaScript 가 import 를 풀며 읽은 설정을 갱신 쪽에 알려 준다.
use std::{
    collections::BTreeSet,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use oxc_resolver::{FileMetadata, FileSystem, FileSystemOs, ResolveError, ResolveOptions, ResolverGeneric, TsconfigDiscovery};

use crate::lang;

type ReadPaths = Arc<Mutex<BTreeSet<String>>>;

struct TrackedFiles {
    root: PathBuf,
    reads: ReadPaths,
    os: FileSystemOs,
}

impl TrackedFiles {
    /// 읽으려던 설정을 적는다. `found` 는 그 파일을 읽었는지다.
    /// 없는 파일 가운데 이름으로 알아보는 설정(`lang::is_config`)은 적지 않는다. 생기면 그 이름의 알림이 다시 풀게 한다.
    /// 해석기는 폴더마다 `package.json` 을 읽어 보므로, 적으면 폴더 수만큼 쓰이지 않는 줄이 쌓인다.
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
        // oxc_resolver 는 이 길로 package.json 을 읽는다.
        let read = self.os.read(path);
        self.record(path, read.is_ok());
        read
    }

    fn read_to_string(&self, path: &Path) -> io::Result<String> {
        // 이 길로 tsconfig 와 extends, references 로 닿은 설정을 읽는다.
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
}

impl TypeScriptImports {
    pub(super) fn new(root: &Path) -> Self {
        let reading = ReadPaths::default();
        let fs = TrackedFiles { root: root.to_path_buf(), reads: reading.clone(), os: FileSystemOs::new() };
        let resolver = ResolverGeneric::new_with_file_system(fs, ResolveOptions {
            // 파일을 실제로 적어 둔 설정 파일만 그 파일의 설정으로 본다(design.md 3절).
            tsconfig: Some(TsconfigDiscovery::AutoStrict),
            // ponytail: import 조건 하나만 쓴다. require() 와 node16 의 파일별 조건은 가르지 않는다.
            condition_names: vec!["import".into()],
            ..ResolveOptions::default()
        });
        Self { resolver, reading }
    }

    pub(super) fn begin(&mut self) {
        self.resolver.clear_cache();
        self.reading.lock().unwrap().clear();
    }

    pub(super) fn resolve(&self, from: &Path, spec: &str) -> Option<PathBuf> {
        self.resolver.resolve_dts(from, spec).ok().map(|resolution| resolution.path().to_path_buf())
    }

    pub(super) fn take_reads(&self) -> BTreeSet<String> {
        std::mem::take(&mut *self.reading.lock().unwrap())
    }
}
