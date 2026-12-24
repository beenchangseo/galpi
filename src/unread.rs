//! Files that use definitions but are not read: templates with scripts in them (`lang::is_unread`). Their calls are not among the callers, so an answer says which of these files name what was asked about.
use std::{collections::HashSet, fs, path::Path, thread};

use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    diff::some,
    lang::{self, Resolver},
    query::Found,
    uses::{self, Uses},
};

/// Fewest files worth a thread of their own.
const SHARE: usize = 50;
/// Files that only have a member's name, and maybe another's, are counted unless they are this few.
const FEW: usize = 5;

/// How a definition would be written in another file.
#[derive(Default)]
pub(crate) struct Asked {
    /// The names it is exported by.
    exported: Vec<String>,
    /// If it is reached through something else: its name, what its file exports, and whether it is a member, which any object may have.
    within: Option<(String, Vec<String>, bool)>,
}

fn word(letter: char) -> bool {
    letter.is_alphanumeric() || matches!(letter, '_' | '$')
}

/// What is before and after each place where `name` is a word of its own.
fn places<'a>(text: &'a str, name: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    text.match_indices(name).map(move |(at, found)| (text[..at].trim_end(), &text[at + found.len()..], text[..at].ends_with(word))).filter(|(_, after, longer)| !longer && !after.starts_with(word)).map(|(before, after, _)| (before, after))
}

/// The names between `import` and `from`.
fn imported(text: &str) -> HashSet<&str> {
    let clauses = text.split("import").skip(1).filter(|rest| !rest.starts_with(word)).filter_map(|rest| rest.split_once(['\'', '"'])?.0.trim_end().strip_suffix("from"));
    clauses.flat_map(|clause| clause.split(|letter| !word(letter))).collect()
}

/// Whether `name` is called or a tag, and not declared there. It need not be imported where a framework does that by itself.
fn bare(text: &str, name: &str) -> bool {
    places(text, name).any(|(before, after)| before.ends_with('<') || after.trim_start().starts_with('(') && !before.ends_with(['.', '@']))
        && !places(text, name).any(|(before, _)| ["function", "const", "let", "var"].iter().any(|word| before.ends_with(word)))
}

/// Whether files that are not read use definitions of `path`.
fn used_there(path: &str) -> bool {
    lang::of(path).is_some_and(|lang| lang.resolver == Resolver::Oxc)
}

/// The names `file` exports, or those it gives `local`. A default export mostly goes by its own name.
fn exports(db: &Connection, file: i64, local: Option<&str>) -> rusqlite::Result<Vec<String>> {
    db.prepare_cached("SELECT DISTINCT CASE name WHEN 'default' THEN COALESCE(local, name) ELSE name END FROM export WHERE file = ?1 AND (?2 IS NULL OR local = ?2 AND from_name IS NULL) AND name <> ''")?
        .query_map(params![file, local], |row| row.get(0))?
        .collect()
}

impl Asked {
    /// The definitions `found` of one file, all named `name`. None if only their own file can name them, or if their language is not used in files that are not read.
    pub fn new(db: &Connection, name: &str, found: &[&Found]) -> rusqlite::Result<Option<Asked>> {
        if !used_there(&found[0].2) {
            return Ok(None);
        }
        let (outer, inner): (Vec<&Found>, Vec<&Found>) = found.iter().partition(|row| row.4.is_none() && row.5.as_deref() != Some("local"));
        let exported = if outer.is_empty() { Vec::new() } else { exports(db, found[0].1, Some(name))? };
        let member = inner.iter().any(|row| row.4.is_some());
        // A function of a scope leaves it only as a value (`return { load }`).
        let leaves = member || exported.is_empty() && uses::of(db, name, found)?.as_ref().is_some_and(Uses::any_value);
        let within = if leaves { Some((name.to_string(), exports(db, found[0].1, None)?, member)) } else { None };
        Ok((!exported.is_empty() || within.is_some()).then_some(Asked { exported, within }))
    }

    /// One that was in the file `path` and is no longer. `names` are what it was exported by, `file` is what is left of its file.
    pub fn gone(db: &Connection, path: &str, file: Option<i64>, name: &str, member: bool, names: &[String]) -> rusqlite::Result<Option<Asked>> {
        if !used_there(path) {
            return Ok(None);
        }
        let (holder, own) = name.rsplit_once('.').unwrap_or(("", name));
        let exported: Vec<String> = names.iter().map(|name| if name == "default" { own } else { name }.to_string()).collect();
        let within = if member { Some((own.to_string(), exports(db, file.unwrap_or_default(), None)?.into_iter().chain(Some(holder.to_string())).collect(), true)) } else { None };
        Ok((!exported.is_empty() || member).then_some(Asked { exported, within }))
    }

    /// Whether `text` uses it: `Some(true)` if it uses the name it is exported by, or its own next to something its file exports. `Some(false)` if it is a member and any object has one of that name.
    /// Other words are left out: `lang` is in every `<script lang="ts">`, `utils` in every path with such a folder.
    fn used(&self, text: &str) -> Option<bool> {
        let named = |name: &str| places(text, name).next().is_some();
        if !self.exported.iter().chain(self.within.iter().map(|within| &within.0)).any(|name| named(name)) {
            return None;
        }
        let imported = imported(text);
        let has = |names: &[String]| names.iter().any(|name| imported.contains(name.as_str()) || bare(text, name));
        let inner = self.within.as_ref().filter(|within| named(&within.0));
        if has(&self.exported) || inner.is_some_and(|within| has(&within.1)) {
            return Some(true);
        }
        inner.filter(|(name, _, member)| *member && places(text, name).any(|(before, _)| before.ends_with('.') && !before.ends_with(".."))).map(|_| false)
    }
}

/// The files that name something asked about.
#[derive(Default)]
pub(crate) struct Naming {
    /// First the `sure` ones, then those where only a member's name fits.
    paths: Vec<String>,
    sure: usize,
}

/// Looks for each of `asked`. The files are read as they are now: the index only keeps which there are.
pub(crate) fn naming(db: &Connection, root: &Path, asked: &[&[Asked]]) -> rusqlite::Result<Vec<Naming>> {
    let listed: Option<String> = db.prepare_cached("SELECT value FROM meta WHERE key = 'unread'")?.query_row([], |row| row.get(0)).optional()?;
    let paths: Vec<String> = listed.and_then(|listed| serde_json::from_str(&listed).ok()).unwrap_or_default();
    let threads = thread::available_parallelism().map_or(1, |cores| cores.get().min(8));
    let read = |path: &String| -> Vec<Option<bool>> {
        let text = fs::read(root.join(path)).unwrap_or_default();
        let text = String::from_utf8_lossy(&text);
        asked.iter().map(|asked| asked.iter().filter_map(|asked| asked.used(&text)).max()).collect()
    };
    let found: Vec<Vec<Option<bool>>> = if asked.iter().all(|asked| asked.is_empty()) {
        Vec::new()
    } else {
        thread::scope(|scope| {
            let parts: Vec<_> = paths.chunks(paths.len().div_ceil(threads).max(SHARE)).map(|part| scope.spawn(move || part.iter().map(read).collect::<Vec<_>>())).collect();
            parts.into_iter().flat_map(|part| part.join().expect("reading does not panic")).collect()
        })
    };
    let which = |at: usize, sure: bool| paths.iter().zip(&found).filter(move |(_, found)| found[at] == Some(sure)).map(|(path, _)| path.clone());
    Ok((0..asked.len()).map(|at| Naming { sure: which(at, true).count(), paths: which(at, true).chain(which(at, false)).collect() }).collect())
}

impl Naming {
    /// `not read: 13 .svelte files name F: a.svelte, b.svelte, 11 more`. None if there are none.
    pub fn told(&self, name: &str, most: usize) -> Option<String> {
        let mut kinds: Vec<&str> = self.paths.iter().filter_map(|path| path.rfind('.').map(|dot| &path[dot..])).collect();
        kinds.sort_unstable();
        kinds.dedup();
        let count = self.paths.len();
        let files = if count == 1 { "file names" } else { "files name" };
        let shown = if count <= FEW { count } else { self.sure }.min(most);
        let list = if shown > 0 { format!(": {}", some(&self.paths, shown)) } else { String::new() };
        (count > 0).then(|| format!("not read: {count} {} {files} {name}{list}", kinds.join("/")))
    }
}

/// What to say of the definitions `found`, with at most `most` files.
pub(crate) fn note(db: &Connection, root: &Path, name: &str, found: &[&Found], most: usize) -> rusqlite::Result<Option<String>> {
    let asked: Vec<Asked> = Asked::new(db, name, found)?.into_iter().collect();
    Ok(naming(db, root, &[&asked])?[0].told(name, most))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_counts_where_it_is_imported_called_or_reached_through_what_is_imported() {
        let exported = Asked { exported: vec!["load".into()], within: None };
        for text in ["import { save, load as get } from './a'", "import type {\n  load,\n} from \"./a\";", "import load from './a'", "import load, { x } from './a'", "{#await load(1)}", "<load />", "x = !load ()"] {
            assert_eq!(exported.used(text), Some(true), "{text}");
        }
        for text in ["reload()", "$load()", "loadé()", "a.load()", "{@load()}", "function load() {} load()", "const load = 1; load()", "import x from './load'", "<p load=\"load\">important load from</p>", "import { x } from './a'; load", ""] {
            assert_eq!(exported.used(text), None, "{text}");
        }

        let member = |member| Asked { exported: Vec::new(), within: Some(("load".into(), vec!["useA".into()], member)) };
        for text in ["import { useA } from './a'; const { load } = useA()", "const { load } = useA()"] {
            assert_eq!(member(false).used(text), Some(true), "{text}");
        }
        assert_eq!((member(true).used("a?.\n  load"), member(false).used("a.load()")), (Some(false), None));
        assert_eq!((member(true).used("{...load}"), member(true).used("load()"), member(true).used("useA().reload()")), (None, None, None));

        let told = |sure: usize, count: usize| Naming { paths: (0..count).map(|at| format!("{at}.vue")).collect(), sure }.told("load", 6).unwrap_or_default();
        assert_eq!((told(0, 0), told(0, 1)), (String::new(), "not read: 1 .vue file names load: 0.vue".to_string()));
        assert_eq!((told(0, 6), told(2, 6)), ("not read: 6 .vue files name load".to_string(), "not read: 6 .vue files name load: 0.vue, 1.vue, 4 more".to_string()));
        assert_eq!(told(9, 9), "not read: 9 .vue files name load: 0.vue, 1.vue, 2.vue, 3.vue, 4.vue, 5.vue, 3 more");
    }
}
