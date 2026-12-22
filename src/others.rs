//! Worktrees and repositories other than the one the server is bound to. One is opened when a question names it with `root`, and kept fresh from then on like the server's own.
//! A folder nobody made an index in is refused: a question does not leave one behind in some other repository. A worktree of the same repository is opened anyway, as a server started there would.
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use crate::{
    index::{default_db, default_db_path, siblings},
    serve::Bound,
};

/// How long the first question about a worktree waits for its index to be checked against the files.
const FIRST: Duration = Duration::from_secs(3);

// shortcut: each is followed until the server ends, one that was removed too, end the least used if sessions turn up that ask about dozens
#[derive(Default)]
pub(crate) struct Others(Mutex<HashMap<PathBuf, Arc<Bound>>>);

impl Others {
    /// The worktree that holds the folder `asked`. `ours` is the server's own. The error says why there is no answer about it.
    pub fn open(&self, ours: Option<&Arc<Bound>>, asked: &str) -> Result<Arc<Bound>, String> {
        let from = ours.map_or(Path::new(""), |ours| &ours.root);
        let folder = fs::canonicalize(from.join(asked)).ok().filter(|folder| folder.is_dir()).ok_or_else(|| format!("There is no folder {asked}."))?;
        let indexed = |root: &Path| default_db_path(root).is_file();
        let root = if indexed(&folder) { folder } else { top(&folder).ok_or_else(|| format!("{asked} is not in a git worktree."))? };
        if let Some(ours) = ours.filter(|ours| ours.root == root) {
            return Ok(ours.clone());
        }
        let mut others = self.0.lock().expect("one query at a time");
        if let Some(known) = others.get(&root).filter(|known| known.stands()) {
            return Ok(known.clone());
        }
        if !indexed(&root) && !ours.is_some_and(|ours| siblings(&ours.root, &root)) {
            return Err(format!("{0} has no index. To ask about it, run `{1} index --root {0}` first.", root.display(), env!("CARGO_PKG_NAME")));
        }
        let opened = default_db(&root).map_err(Into::into).and_then(|db| Bound::open(&root, &db));
        let opened = Arc::new(opened.map_err(|error| format!("The index of {} cannot be opened: {error}", root.display()))?);
        let began = Instant::now();
        while opened.pending.lock().expect("the refresh side has not died").all && began.elapsed() < FIRST {
            std::thread::sleep(Duration::from_millis(10));
        }
        others.insert(root, opened.clone());
        Ok(opened)
    }
}

/// The top folder of the git worktree `folder` is in.
fn top(folder: &Path) -> Option<PathBuf> {
    let output = Command::new("git").arg("-C").arg(folder).args(["rev-parse", "--show-toplevel"]).output().ok().filter(|output| output.status.success())?;
    fs::canonicalize(String::from_utf8(output.stdout).ok()?.trim_end_matches('\n')).ok()
}
