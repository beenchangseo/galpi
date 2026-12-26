//! What a change touches: from `git diff` to the definitions its lines are in, and from those to their callers and tests.
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    ops::Range,
    path::Path,
    process::Command,
    sync::{LazyLock, Mutex, PoisonError},
};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::{
    hierarchy::{self, Kin},
    extract::{Binding, Extractor, Facts, Symbol},
    lang::{self, Resolver},
    links::{Callers, full, reached_by},
    list::{Item, List},
    overview,
    rust_shared::Shared,
    query::{Found, Request, Show, Window, cut, query_key, reply_room, rest, spare, unchanged},
    unread::{self, Asked},
    walk::{self, Importing},
};

/// Files named in one line.
const FILES: usize = 3;
/// Lines of code given above and below a changed one.
const NEAR: usize = 3;
/// Calls by one name that are looked at for a definition that was taken out.
const CALLS: usize = 200;
/// What a call is made on, as its file names it. For Python only the call's expression has it: `translation.activate;'de'`, with `&` and the module before it where a function imports it, with `$` for the class around.
const MADE_ON: &str = "COALESCE(c.receiver, NULLIF(ltrim(substr(c.expr, 1, NULLIF(instr(c.expr, '.' || c.name || ';'), 0) - 1), '&$'), ''), c.via)";

/// A file that differs between a commit and the disk.
#[derive(Default)]
struct Change {
    /// Its path in the commit. Empty for a new file.
    old: String,
    /// Its path on disk. Empty for a deleted file.
    path: String,
    /// Its text in the commit. Empty if no line was taken out.
    before: String,
    /// The changed lines on disk, as (first, last). Where lines were only taken out, the lines around them and `true`.
    ranges: Vec<(usize, usize, bool)>,
    /// Where lines were taken out: the line on disk above them, and the least indentation they had.
    cuts: Vec<(usize, usize)>,
}

fn indentation(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// A definition the change touches. `name` has its holder.
enum Touched {
    Is { found: Found, name: String, new: bool },
    /// One that was in the file `path` and is no longer. `names` are what it could be imported by.
    Was { path: String, file: Option<i64>, kind: String, name: String, member: bool, names: Vec<String> },
}

impl Touched {
    /// How files that are not read would name it.
    fn asked(&self, db: &Connection, callers: &mut Callers) -> rusqlite::Result<Option<Asked>> {
        match self {
            Touched::Is { found, name, .. } => Asked::new(db, callers, last(name), &[found]),
            // Its own name comes last, whether it was exported or not.
            Touched::Was { path, file, name, member, names, .. } => Asked::gone(db, path, *file, name, *member, &names[..names.len() - 1]),
        }
    }
}

pub(crate) fn git(root: &Path, args: &[&str]) -> Option<String> {
    // git's own index is not written, and no diff program, converter or watcher that the configuration names is started.
    let output = Command::new("git").arg("-C").arg(root).args(["--no-optional-locks", "--literal-pathspecs", "-c", "core.fsmonitor=false", "-c", "core.quotePath=false"]).args(args).output().ok()?;
    // `git grep` ends with 1 if it finds nothing.
    (output.status.success() || args.contains(&"grep") && output.status.code() == Some(1)).then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// The files that differ from the commit `base`, new ones included.
fn changes(root: &Path, base: &str, within: &str) -> Option<Vec<Change>> {
    // With every line of a changed file around its changes, its old text comes along.
    let whole = ["diff", "--unified=100000000", "--no-color", "--no-ext-diff", "--no-textconv", "--submodule=short", "--find-renames", "--relative", "--src-prefix=a/", "--dst-prefix=b/", base, "--", within];
    let (diff, added) = std::thread::scope(|scope| {
        let added = scope.spawn(|| git(root, &["ls-files", "--others", "--exclude-standard", "-z", "--", within]));
        (git(root, &whole), added.join().ok().flatten())
    });
    let (mut changes, added) = (read(&diff?), added?);
    changes.extend(added.split('\0').filter(|path| !path.is_empty()).map(|path| Change { path: path.to_string(), ranges: vec![(1, usize::MAX, false)], ..Change::default() }));
    Some(changes)
}

/// Reads `git diff`. The lines of a hunk are counted: they may look like headers.
fn read(diff: &str) -> Vec<Change> {
    let mut changes: Vec<Change> = Vec::new();
    let mut lines = diff.lines();
    while let Some(line) = lines.next() {
        if line.starts_with("diff --git ") {
            changes.push(Change::default());
            continue;
        }
        let Some(change) = changes.last_mut() else { continue };
        // A name with a space in it is followed by a tab, one with a quote or a backslash is quoted.
        let named = |path: &str, side: &str| {
            let path = path.trim_end_matches('\t');
            let path = path.strip_prefix('"').and_then(|path| path.strip_suffix('"')).map_or_else(|| path.to_string(), |path| path.replace("\\\"", "\"").replace("\\\\", "\\"));
            if path == "/dev/null" { String::new() } else { path.strip_prefix(side).map(str::to_string).unwrap_or(path) }
        };
        if let Some(path) = line.strip_prefix("rename from ").or(line.strip_prefix("--- ")) {
            change.old = named(path, "a/");
        } else if let Some(path) = line.strip_prefix("rename to ").or(line.strip_prefix("+++ ")) {
            change.path = named(path, "b/");
        } else if let Some((old, new)) = line.strip_prefix("@@ -").and_then(|line| line.split_once(" @@")).and_then(|(ranges, _)| ranges.split_once(" +")) {
            let range = |range: &str| -> Option<(usize, usize)> { range.split_once(',').map_or_else(|| Some((range.parse().ok()?, 1)), |(first, count)| Some((first.parse().ok()?, count.parse().ok()?))) };
            let (Some((_, mut old)), Some((first, mut new))) = (range(old), range(new)) else { continue };
            // The number of the next line on disk, and whether lines were taken out right before it.
            let (mut at, mut cut) = (first.max(1), false);
            while old + new > 0 {
                let Some(line) = lines.next() else { break };
                match line.as_bytes().first() {
                    // "No newline at end of file"
                    Some(b'\\') => continue,
                    Some(b'+') => {
                        match change.ranges.last_mut().filter(|range| !range.2 && range.1 + 1 == at) {
                            Some(range) => range.1 = at,
                            None => change.ranges.push((at, at, false)),
                        }
                        (at, new, cut) = (at + 1, new.saturating_sub(1), false);
                        continue;
                    }
                    Some(b'-') => {
                        if !std::mem::replace(&mut cut, true) {
                            change.cuts.push((at - 1, usize::MAX));
                        }
                        if let Some((least, line)) = change.cuts.last_mut().map(|cut| &mut cut.1).zip(line.get(1..).filter(|line| !line.trim().is_empty())) {
                            *least = indentation(line).min(*least);
                        }
                    }
                    _ => {
                        if std::mem::take(&mut cut) {
                            change.ranges.push((at - 1, at, true));
                        }
                        (at, new) = (at + 1, new.saturating_sub(1));
                    }
                }
                old = old.saturating_sub(1);
                change.before.push_str(line.get(1..).unwrap_or_default());
                change.before.push('\n');
            }
            if cut {
                change.ranges.push((at - 1, at, true));
            }
            if change.cuts.is_empty() {
                change.before.clear();
            }
        }
    }
    // What has no name here has no lines either: a changed mode, or a file that is not text.
    changes.retain(|change| !change.old.is_empty() || !change.path.is_empty());
    changes
}

/// The definitions (first line, last line) that lines are in, as positions in `definitions`: for each changed line the innermost, for lines taken out the innermost that was around them. And whether some lines are in none.
fn touched(definitions: &[(usize, usize)], ranges: &[(usize, usize, bool)]) -> (BTreeSet<usize>, bool) {
    let last = definitions.iter().map(|at| at.1).max().unwrap_or(0);
    let mut order: Vec<usize> = (0..definitions.len()).collect();
    order.sort_by_key(|&at| std::cmp::Reverse(definitions[at].1 - definitions[at].0));
    let mut inside: Vec<Option<usize>> = vec![None; last + 1];
    for at in order {
        inside[definitions[at].0..=definitions[at].1].fill(Some(at));
    }
    let (mut found, mut outside) = (BTreeSet::new(), false);
    for &(first, end, removed) in ranges {
        if removed {
            let around = definitions.iter().enumerate().filter(|(_, at)| at.0 <= first && at.1 >= end).min_by_key(|(_, at)| at.1 - at.0);
            found.extend(around.map(|around| around.0));
            outside |= around.is_none();
            continue;
        }
        outside |= end > last;
        for line in first..=end.min(last) {
            match inside[line] {
                Some(at) => _ = found.insert(at),
                None => outside = true,
            }
        }
    }
    (found, outside)
}

/// Whether a definition that others can name may be gone: lines were taken out, and not only from the inside of functions that are still there and hold no such definitions. What is inside is indented deeper than the function. `text` is the file on disk.
fn may_lack(change: &Change, definitions: &[(Found, String)], text: &str) -> bool {
    let lines: Vec<&str> = text.lines().collect();
    let within = |outer: &Found, inner: &Found| outer.6 <= inner.6 && outer.7 >= inner.7 && outer.0 != inner.0;
    change.cuts.iter().any(|&(above, least)| {
        !definitions.iter().any(|(row, _)| {
            matches!(row.3.as_str(), "function" | "method" | "constructor")
                && row.6 <= above
                && row.7 > above
                && lines.get(row.6 - 1).is_some_and(|line| indentation(line) < least)
                && !definitions.iter().any(|(inner, _)| within(row, inner) && inner.5.as_deref().is_some_and(|binding| binding != "local"))
        })
    })
}

/// Reads the old text of files. Kept because compiling the rules takes longer than reading a few files.
static OLD: LazyLock<Mutex<Extractor>> = LazyLock::new(Mutex::default);

/// The definitions of one changed file: those its changed lines are in, then those that were taken out. And whether some changed lines are in none. `text` is the file on disk.
fn compare(db: &Connection, change: &Change, file: Option<i64>, definitions: &[(Found, String)], text: &str) -> rusqlite::Result<(Vec<Touched>, bool)> {
    let read = !change.before.is_empty() && may_lack(change, definitions, text);
    let before = if read {
        let mut old = OLD.lock().unwrap_or_else(PoisonError::into_inner);
        old.given = if lang::of(&change.old).is_some_and(|lang| matches!(lang.resolver, Resolver::Rust)) { Shared::load(db)?.given(&change.old, &change.before).0 } else { Default::default() };
        old.extract(Path::new(&change.old), &change.before)
    } else {
        Facts::default()
    };
    let was: HashSet<(Option<&str>, &str)> = before.symbols.iter().map(|symbol| (symbol.container.as_deref(), symbol.name.as_str())).collect();
    let is: HashSet<(Option<&str>, &str)> = definitions.iter().map(|(row, name)| (row.4.as_deref(), name.as_str())).collect();

    let (at, outside) = touched(&definitions.iter().map(|(row, _)| (row.6, row.7)).collect::<Vec<_>>(), &change.ranges);
    let named = at.into_iter().map(|at| walk::named(db, &definitions[at].0)).collect::<rusqlite::Result<BTreeSet<i64>>>()?;
    let mut rows: Vec<Touched> = Vec::new();
    for (row, name) in definitions.iter().filter(|(row, _)| named.contains(&row.0)) {
        // Where nothing can be gone, what is new has only added lines.
        let new = if !read { change.ranges.iter().any(|range| !range.2 && range.0 <= row.6 && range.1 >= row.7) } else { !was.contains(&(row.4.as_deref(), name)) };
        rows.push(Touched::Is { found: row.clone(), name: full(row.4.as_deref(), name), new });
    }
    // What was in a definition that is gone is gone with it.
    let gone: Vec<(String, &Symbol)> = before.symbols.iter().filter(|symbol| !is.contains(&(symbol.container.as_deref(), symbol.name.as_str()))).map(|symbol| (full(symbol.container.as_deref(), &symbol.name), symbol)).collect();
    let holders: HashSet<&str> = gone.iter().map(|(name, _)| name.as_str()).collect();
    let mut known: HashSet<&str> = HashSet::new();
    for (name, symbol) in &gone {
        let inside = symbol.container.as_deref().is_some_and(|holder| holders.contains(holder)) || gone.iter().any(|(_, outer)| outer.line <= symbol.line && outer.end_line >= symbol.end_line && outer.end_line - outer.line > symbol.end_line - symbol.line);
        if !inside && symbol.binding.is_some_and(|binding| binding != Binding::Local) && known.insert(name) {
            rows.push(Touched::Was {
                path: change.old.clone(),
                file,
                kind: symbol.kind.clone(),
                name: name.clone(),
                member: matches!(symbol.binding, Some(Binding::Member | Binding::Shared)),
                names: before.exports.iter().filter(|export| export.local.as_deref() == Some(&symbol.name)).map(|export| export.name.clone()).chain(Some(symbol.name.clone())).collect(),
            });
        }
    }
    Ok((rows, outside))
}

/// `a, b, c, 4 more`.
pub(crate) fn some(names: &[String], most: usize) -> String {
    let more = names.len().saturating_sub(most);
    names.iter().take(most).cloned().chain((more > 0).then(|| format!("{more} more"))).collect::<Vec<_>>().join(", ")
}

pub(crate) fn count(count: usize, what: &str) -> String {
    format!("{count} {what}{}", if count == 1 { "" } else { "s" })
}

/// The name of a definition without its holder.
fn last(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

fn refuse(mut answer: Value, message: String) -> rusqlite::Result<Value> {
    answer["error"] = json!("bad_diff");
    answer["message"] = json!(message);
    Ok(answer)
}

/// Answers `diff`: the definitions changed since a commit with their callers, or everything that reaches them.
pub(crate) fn answer(tx: &Connection, root: &Path, request: &Request, asked: &str, offset: usize, shown: (bool, bool), now: &str, mut answer: Value) -> rusqlite::Result<Value> {
    // An option is no commit, and the lines have to be those of the files on disk, so two commits cannot be compared.
    let commits = (!asked.starts_with(['-', '^']) && !asked.contains("..")).then(|| git(root, &["rev-parse", "--quiet", &format!("{asked}^{{commit}}"), "HEAD^{commit}"])).flatten().unwrap_or_default();
    let commits: Vec<&str> = commits.lines().filter(|id| id.bytes().all(|byte| byte.is_ascii_hexdigit())).collect();
    let &[commit, head] = commits.as_slice() else {
        return refuse(answer, format!("`diff` is one commit or branch to compare the files on disk with, such as `HEAD` or `main`. git finds no commit {asked:?} here."));
    };
    // What was changed on the other side since the two parted is not part of this change.
    let parted = (commit != head).then(|| git(root, &["merge-base", commit, head])).flatten();
    let base = parted.as_deref().map_or(commit, str::trim);
    let within = request.file.as_deref().unwrap_or(".");
    let Some(changes) = changes(root, base, within) else { return refuse(answer, "git could not compare the files.".to_string()) };
    if changes.is_empty() && !root.join(within).exists() {
        return refuse(answer, format!("There is no file or folder {within:?} here, and nothing by that name was deleted."));
    }

    let mut groups: Vec<(String, Vec<Touched>)> = Vec::new();
    let (mut outside, mut new, mut deleted, mut moved, mut unindexed, mut stale): (Vec<String>, Vec<String>, Vec<String>, Vec<String>, Vec<String>, Vec<String>) = Default::default();
    let mut importing: BTreeSet<String> = BTreeSet::new();
    let mut file_of = tx.prepare_cached("SELECT id, hash FROM file WHERE path = ?1")?;
    let mut inside = tx.prepare_cached("SELECT id, kind, container, binding, line, end_line, name FROM symbol WHERE file = ?1 ORDER BY line, id")?;
    for change in &changes {
        let mut definitions: Vec<(Found, String)> = Vec::new();
        let (mut file, mut text): (Option<i64>, String) = Default::default();
        if !change.path.is_empty() {
            let Some((id, hash)) = file_of.query_row([&change.path], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))).optional()? else {
                unindexed.push(change.path.clone());
                continue;
            };
            let Some(now) = unchanged(root, &change.path, hash) else {
                stale.push(change.path.clone());
                continue;
            };
            (file, text) = (Some(id), now);
            for row in inside.query_map([id], |row| Ok(((row.get(0)?, id, change.path.clone(), row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, hash), row.get(6)?)))? {
                definitions.push(row?);
            }
        }
        let (rows, loose) = compare(tx, change, file, &definitions, &text)?;
        if let Some(file) = file.filter(|_| loose && !change.old.is_empty()) {
            outside.push(change.path.clone());
            // A value that is no definition changed, or an import: whatever imports the file may see it.
            importing.extend(overview::users(tx, file, false)?.into_iter().map(|user| user.0));
        }
        let (heading, others, text) = match (change.old.as_str(), change.path.as_str()) {
            ("", path) => (format!("{path} (new)"), Some(&mut new), path.to_string()),
            (old, "") => (format!("{old} (deleted)"), Some(&mut deleted), old.to_string()),
            (old, path) if old != path => (format!("{path} (was {old})"), Some(&mut moved), format!("{old} to {path}")),
            (_, path) => (path.to_string(), None, String::new()),
        };
        if !rows.is_empty() {
            groups.push((heading, rows));
        } else if let Some(others) = others {
            others.push(text);
        }
    }
    groups.sort_by(|a, b| a.0.cmp(&b.0));

    let (mut found, mut gone, mut made): (Vec<(&Found, &str)>, Vec<String>, usize) = Default::default();
    for row in groups.iter().flat_map(|group| &group.1) {
        match row {
            Touched::Is { found: row, name, new } => {
                found.push((row, name));
                made += usize::from(*new);
            }
            Touched::Was { name, .. } => gone.push(name.clone()),
        }
    }
    let counts: Vec<String> = [(found.len() - made, "changed"), (made, "new"), (gone.len(), "taken out")].into_iter().filter(|count| count.0 > 0).map(|(count, what)| format!("{count} {what}")).collect();
    let short = &base[..base.len().min(12)];
    let since = if base == commit { format!("since {asked} ({short})") } else { format!("since this parted from {asked} ({short})") };
    let head = match (changes.is_empty(), counts.is_empty()) {
        (true, _) => format!("{since}: nothing changed{}", request.file.as_deref().map(|file| format!(" in {file}")).unwrap_or_default()),
        (_, true) => format!("{since}: no definition changed"),
        _ => format!("{since}: definitions {}, in {}", counts.join(", "), count(groups.len(), "file")),
    };
    let mut notes: Vec<String> = [("lines outside of definitions in", &outside), ("new", &new), ("deleted", &deleted), ("moved", &moved), ("not indexed", &unindexed), ("edited after they were indexed, ask again:", &stale)]
        .into_iter()
        .filter(|(_, names)| !names.is_empty())
        .map(|(what, names)| format!("{what} {}", some(names, FILES)))
        .collect();
    let mut list = match request.show {
        Show::Callers => List { groups: direct(tx, root, &groups, offset..offset.saturating_add(request.limit))?, ..List::default() },
        show => {
            for (row, name) in &found {
                importing.extend(walk::importing(tx, &[*row], last(name))?.paths);
            }
            if !gone.is_empty() {
                notes.push(format!("taken out, their callers are not here: {}", some(&gone, FILES)));
            }
            let changed: BTreeSet<String> = changes.iter().filter(|change| !change.path.is_empty()).map(|change| change.path.clone()).collect();
            let importing = Importing { what: "what changed".to_string(), paths: importing.difference(&changed).cloned().collect() };
            let walk = walk::callers(tx, &found.iter().map(|row| row.0).collect::<Vec<_>>(), &HashSet::new())?;
            let mut list = if show == Show::Tests { walk.tests(importing, &changed) } else { walk.impact(importing) };
            let (mut asked, mut callers) = (Vec::new(), Callers::new(tx)?);
            for row in groups.iter().flat_map(|group| &group.1) {
                asked.extend(row.asked(tx, &mut callers)?);
            }
            list.also(unread::naming(tx, root, &[&asked])?[0].told("what changed", request.limit));
            list
        }
    };
    list.summary = if list.summary.is_empty() { head } else { format!("{head}; {}", list.summary) };
    let own = list.note.take();
    list.also((!notes.is_empty()).then(|| format!("also {}", notes.join("; "))));
    list.also(own);
    let window = Window { source: false, snippets: shown.1, offset, limit: request.limit, lines: reply_room(&answer, request.limit, 0), skip_unconfirmed: false };
    let end = list.write(tx, root, &window, &mut answer)?;
    rest(&mut answer, end.at, end.total, query_key(request, request.file.as_deref()), shown, now);
    if shown.0 && offset == 0 && request.show == Show::Callers && let Some(spare) = spare(&answer, request.limit) {
        let code = code(root, &groups, &changes, spare);
        answer["lines"].as_array_mut().into_iter().for_each(|lines| lines.extend(code.iter().map(|line| json!(line))));
    }
    Ok(answer)
}

/// The changed lines of the definitions that are still here, with those around them, as far as `room` lines go: first of what was changed, then of what is new.
fn code(root: &Path, groups: &[(String, Vec<Touched>)], changes: &[Change], room: usize) -> Vec<String> {
    let (mut files, mut left, mut used): (BTreeMap<&str, BTreeMap<usize, String>>, usize, usize) = Default::default();
    // One line for the heading and one for what is left out.
    let room = room.saturating_sub(2);
    let is = |fresh: bool| groups.iter().flat_map(|group| &group.1).filter_map(move |row| if let Touched::Is { found, new, .. } = row { (*new == fresh).then_some(found) } else { None });
    for found in is(false).chain(is(true)) {
        let (Some(change), Some(text)) = (changes.iter().find(|change| change.path == found.2), unchanged(root, &found.2, found.8)) else { continue };
        let lines: Vec<&str> = text.lines().collect();
        let near = |at: &usize| change.ranges.iter().any(|&(first, end, _)| first.saturating_sub(NEAR) <= *at && *at <= end.saturating_add(NEAR));
        let known = files.get(found.2.as_str());
        let new: Vec<(usize, String)> = (found.6..=found.7.min(lines.len())).filter(near).filter(|at| known.is_none_or(|known| !known.contains_key(at))).map(|at| (at, cut(lines[at - 1]))).collect();
        let needed = new.len() + usize::from(known.is_none());
        if used + needed > room {
            left += 1;
        } else if !new.is_empty() {
            used += needed;
            files.entry(&found.2).or_default().extend(new);
        }
    }
    if files.is_empty() {
        return Vec::new();
    }
    let mut lines = vec!["code of what changed:".to_string()];
    for (path, code) in files {
        lines.push(path.to_string());
        lines.extend(code.into_iter().map(|(at, text)| format!("  {at}| {text}")));
    }
    lines.extend((left > 0).then(|| format!("no room for the code of {}; ask with `file`", count(left, "more definition"))));
    lines
}

/// One line for each definition: who calls it, or what still calls one that was taken out. Lines outside of `page` stay empty: they are only counted.
fn direct(db: &Connection, root: &Path, groups: &[(String, Vec<Touched>)], page: Range<usize>) -> rusqlite::Result<Vec<(String, Vec<Item>)>> {
    let rows: Vec<(&str, &Touched)> = groups.iter().flat_map(|(heading, rows)| rows.iter().map(|row| (heading.as_str(), row))).collect();
    // Few definitions leave room to name more callers of each.
    let most = (30 / rows.len().max(1)).clamp(FILES, 10);
    let (mut callers, mut kin) = (Callers::new(db)?, Kin::new(db));
    let mut asked = Vec::new();
    for (at, (_, row)) in rows.iter().enumerate() {
        asked.push(if page.contains(&at) { row.asked(db, &mut callers)? } else { None });
    }
    let unread = unread::naming(db, root, &asked.iter().map(Option::as_slice).collect::<Vec<_>>())?;
    let mut unmet: Option<BTreeMap<String, Vec<Unmet>>> = None;
    let mut lines = Vec::new();
    for (at, (_, row)) in rows.iter().enumerate() {
        let unread = unread[at].told("it", most).map(|unread| format!("; {unread}")).unwrap_or_default();
        lines.push(match row {
            _ if !page.contains(&at) => String::new(),
            Touched::Is { found, name, new } => {
                let (calls, unconfirmed) = walk::direct(&mut callers, db, found)?;
                let through = kin.through(&[found], hierarchy::FEW)?.told(most);
                let (tests, others): (Vec<_>, Vec<_>) = calls.into_iter().partition(|call| call.1);
                let places: Vec<String> = others.iter().chain(&tests).map(|call| call.0.clone()).collect();
                let calls = match (others.len(), tests.len()) {
                    (0, 0) => {
                        let users = walk::importing(db, &[found], last(name))?;
                        let users = if users.paths.is_empty() { String::new() } else { format!(", {} importing {}: {}", count(users.paths.len(), "file"), users.what, some(&users.paths, FILES)) };
                        format!("no {}caller found{users}", if through.is_empty() { "" } else { "direct " })
                    }
                    (others, 0) => format!("{}: {}", count(others, "caller"), some(&places, most)),
                    (0, tests) => format!("{} in tests: {}", count(tests, "caller"), some(&places, most)),
                    (others, tests) => format!("{} and {tests} in tests: {}", count(others, "caller"), some(&places, most)),
                };
                let unconfirmed = if unconfirmed > 0 { format!("; {}", count(unconfirmed, "unconfirmed call")) } else { String::new() };
                format!("{}-{} {}{} {name}: {calls}{unconfirmed}{}{unread}", found.6, found.7, if *new { "new " } else { "" }, found.3, through.iter().map(|line| format!("; {line}")).collect::<String>())
            }
            Touched::Was { kind, name, .. } => {
                let now = rows.iter().find(|(_, row)| matches!(row, Touched::Is { found, name: other, new: true } if other == name && found.3 == *kind));
                let now = if let Some((_, Touched::Is { found, .. })) = now { format!(", now in {}", found.2) } else { String::new() };
                let unmet = match &unmet {
                    Some(unmet) => unmet,
                    None => unmet.insert(imports_unmet(db)?),
                };
                format!("taken out: {kind} {name}{now}; {}{unread}", left(db, row, unmet, most)?)
            }
        });
    }
    let mut lines = lines.into_iter().map(|text| Item { text, quote: None });
    Ok(groups.iter().map(|(heading, rows)| (heading.clone(), lines.by_ref().take(rows.len()).collect())).collect())
}

/// An import or re-export that finds no definition.
struct Unmet {
    spec: String,
    name: String,
    local: String,
    /// The indexed file it names, if there is one, or a folder or another file.
    target: Option<i64>,
    other: Option<String>,
}

/// Those of each file.
fn imports_unmet(db: &Connection) -> rusqlite::Result<BTreeMap<String, Vec<Unmet>>> {
    let mut unmet: BTreeMap<String, Vec<Unmet>> = BTreeMap::new();
    let mut found = db.prepare_cached(
        "SELECT f.path, i.spec, i.name, i.local, i.target, i.other FROM import i CROSS JOIN file f ON f.id = i.file WHERE i.def_file IS NULL AND i.spec <> ''
          UNION ALL SELECT f.path, e.from_spec, e.from_name, e.name, e.from_file, e.from_other FROM export e CROSS JOIN file f ON f.id = e.file
          WHERE e.from_spec IS NOT NULL AND e.from_name IS NOT NULL AND NOT EXISTS (SELECT 1 FROM export x WHERE x.file = e.from_file AND x.name = e.from_name)",
    )?;
    let mut rows = found.query([])?;
    while let Some(row) = rows.next()? {
        let (spec, mut local): (String, String) = (row.get(1)?, row.get(3)?);
        // A package goes by the end of its path.
        if local.is_empty() {
            local = spec.rsplit('/').next().unwrap_or_default().to_string();
        }
        unmet.entry(row.get(0)?).or_default().push(Unmet { spec, name: row.get(2)?, local, target: row.get(4)?, other: row.get(5)? });
    }
    Ok(unmet)
}

/// Calls and imports that find no definition and may have meant `gone`.
fn left(db: &Connection, gone: &Touched, unmet: &BTreeMap<String, Vec<Unmet>>, most: usize) -> rusqlite::Result<String> {
    let Touched::Was { path, file, name, member, names, .. } = gone else { return Ok(String::new()) };
    let (holder, name) = name.rsplit_once('.').map_or((None, name.as_str()), |(holder, name)| (holder.rsplit('.').next(), name));
    let parts: Vec<&str> = path.split('/').map(|part| part.split('.').next().unwrap_or(part)).collect();
    // The file and its folder: what is reached through a module is reached by one of these names.
    let ends = &parts[parts.len().saturating_sub(2)..];
    let java = lang::of(path).is_some_and(|lang| lang.resolver == Resolver::Java);
    // An import that names no indexed file is known only by its text. It ends in the definition itself (Rust, Java), or in a file or folder, which then has to be gone. One of Java has the whole name of the class.
    let means = |by: &str, import: &Unmet| {
        let end = import.spec.rsplit(['/', '.', ':']).next().unwrap_or_default();
        match import.target {
            Some(target) => Some(target) == *file,
            None if java => format!("{}.", import.spec).contains(&format!("{}.", ends.join("."))),
            None if end == import.name && names.contains(&import.name) => by == path || parts.iter().any(|part| part.len() > 2 && import.spec.contains(part)),
            None => file.is_none() && (ends.contains(&end) || Path::new(&import.spec).file_stem().is_some_and(|stem| ends.iter().any(|end| stem == *end))),
        }
    };
    // Without its `__init__.py` a Python package is still a folder, so the import finds that. A TypeScript import has the path the file would have, mostly without its ending, or the folder of the package it names.
    let folder = Path::new(path).parent().map(|folder| folder.to_string_lossy());
    let means = |by: &str, import: &Unmet| match import.other.as_deref() {
        Some(other) => Some(other) == folder.as_deref() || path.strip_prefix(other).is_some_and(|rest| rest.is_empty() || rest.starts_with('.') || rest.starts_with("/index.") || rest.starts_with('/') && !import.spec.starts_with('.')),
        None => means(by, import),
    };
    let imported: Vec<&str> = unmet.iter().filter(|(by, imports)| imports.iter().any(|import| names.contains(&import.name) && means(by, import))).map(|(by, _)| by.as_str()).collect();
    // Whether a call's name, or the first name of what it is made on, was imported from outside the repository.
    let outside = |by: &str, on: &str| {
        let module = on.rfind(':').map_or(0, |at| at + 1);
        let first = on[module..].find('.').map_or(on, |at| &on[..module + at]);
        unmet.get(by).is_some_and(|imports| imports.iter().any(|import| [&import.local, &import.spec].iter().any(|name| *name == on || *name == first) && import.target.is_none() && import.other.is_none() && !means(by, import)))
    };

    // `near`: 2 when it is made on the holder, the module or something imported from there, 1 for a bare call that can reach the file. Those come first. Any other call through an object may still be one of it, and so may a bare call of a member or, in Java, of what a class inherits.
    let same = lang::of(path).map_or_else(|| "1".to_string(), |lang| lang::sql_like("f.path", lang.resolver));
    let mut called = db.prepare_cached(&format!(
        "SELECT c.id, c.file, f.path, c.line, CASE c.lexical WHEN 1 THEN c.name ELSE COALESCE({MADE_ON}, c.name) END,
                CASE WHEN EXISTS (SELECT 1 FROM json_each(?4) n WHERE {MADE_ON} = n.value OR {MADE_ON} LIKE '%.' || n.value OR {MADE_ON} LIKE '%:' || n.value)
                  OR EXISTS (SELECT 1 FROM import i WHERE i.file = c.file AND i.local = {MADE_ON} AND (i.target = ?2 OR i.def_file = ?2 OR i.other = ?7)) THEN 2
                WHEN c.lexical = 1 AND (c.file IS ?2 OR ?3 OR f.path IN (SELECT value FROM json_each(?8))) THEN 1 ELSE 0 END AS near, c.lexical = 0
           FROM call c CROSS JOIN file f ON f.id = c.file
          WHERE c.name = ?1 AND c.target IS NULL AND (near OR c.lexical = 0 OR ?5) AND {same} ORDER BY near > 0 DESC, f.path, c.line LIMIT ?6",
    ))?;
    let through = holder.map_or(ends.to_vec(), |holder| vec![holder]);
    let calls: Vec<(i64, i64, String, usize, String, i64, bool)> = called
        .query_map(params![name, file, holder.is_none(), json!(through).to_string(), *member || java, CALLS, folder, json!(imported).to_string()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?))
        })?
        .collect::<Result<_, _>>()?;
    // A member of a class that extends another may be called where the type's other names come from a library: `ts_types.rs` counts such a call as one of the library.
    let heir = match holder {
        Some(holder) if *member => db.prepare_cached("SELECT text FROM typing WHERE file = ?1 AND name = ?2")?.query_row(params![file, holder], |row| row.get::<_, String>(0)).optional()?.is_some_and(|text| extends(&text)),
        _ => false,
    };
    let (mut lost, mut open, mut library) = (Vec::new(), Vec::new(), Vec::new());
    let mut calling: HashSet<&str> = HashSet::new();
    for calls in calls.chunk_by(|a, b| a.1 == b.1) {
        let linked = reached_by(db, calls[0].1, lang::of(&calls[0].2).map(|lang| lang.resolver), &calls.iter().map(|call| call.0).collect::<Vec<_>>())?;
        let known: HashSet<i64> = linked.found.into_iter().map(|link| link.1).collect();
        for (id, _, by, line, on, near, object) in calls {
            if known.contains(id) || outside(by, on) {
                continue;
            }
            if *object && *near < 2 && !linked.open.contains(&(name.to_string(), *line)) {
                if heir {
                    library.push(format!("{by}:{line}"));
                }
                continue;
            }
            if *near > 0 {
                calling.insert(by);
            }
            let places = if *near > 0 && !member { &mut lost } else { &mut open };
            places.push(format!("{by}:{line}"));
        }
    }
    for places in [&mut lost, &mut open, &mut library] {
        places.dedup();
    }
    let importing: Vec<String> = imported.iter().filter(|by| !calling.contains(*by)).map(|by| by.to_string()).collect();
    // Only the last ones were cut.
    let least = |last: bool| if last && calls.len() == CALLS { "at least " } else { "" };
    let mut left = Vec::new();
    if !lost.is_empty() {
        let what = if lost.len() == 1 { "call of that name finds" } else { "calls of that name find" };
        left.push(format!("{}{} {what} no definition: {}", least(open.is_empty()), lost.len(), some(&lost, most)));
    }
    if !open.is_empty() {
        left.push(format!("{}{} of that name: {}", least(true), count(open.len(), "unconfirmed call"), some(&open, most)));
    }
    if !library.is_empty() {
        left.push(format!("{}{} of that name on library types or what extends them: {}", least(true), count(library.len(), "call"), some(&library, most)));
    }
    if !importing.is_empty() {
        left.push(format!("still imported by {}", some(&importing, most)));
    }
    // Calls that find another definition by that name, such as the one of a base class, are not told.
    Ok(if left.is_empty() { "no call or import of that name lost its definition, other uses are not known".to_string() } else { left.join("; ") })
}

/// Whether a class extends something, by its row in `typing` (`ts_read.rs`): `C<vars>#n;`, then `^Base` or `=value`.
fn extends(text: &str) -> bool {
    let head = text.lines().next().unwrap_or_default();
    head.starts_with('C') && head.match_indices([';']).any(|(at, _)| head[at + 1..].starts_with(['^', '=']) && head[..at].trim_end_matches(|c: char| c.is_ascii_digit()).ends_with('#'))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hunks_are_counted_and_lines_go_to_the_innermost_definition() {
        let diff = "diff --git a/a b.ts b/a b.ts\n--- a/a b.ts\t\n+++ b/a b.ts\t\n@@ -1,5 +1,6 @@ class A {\n one\n+++ b/not/a/file.ts\n+@@ -1 +1 @@\n two\n-  three\n four\n-five\n\\ No newline at end of file\n+5\ndiff --git \"a/q\\\"q.ts\" \"b/q\\\"q.ts\"\n--- \"a/q\\\"q.ts\"\n+++ \"b/q\\\"q.ts\"\n@@ -0,0 +1 @@\n+q\ndiff --git a/old.ts b/old.ts\n--- a/old.ts\n+++ /dev/null\n@@ -1 +0,0 @@\n-gone\ndiff --git a/new.ts b/new.ts\n--- /dev/null\n+++ b/new.ts\n@@ -0,0 +1 @@\n+new\ndiff --git a/x.ts b/y.ts\nsimilarity index 100%\nrename from x.ts\nrename to y.ts\ndiff --git a/mode.ts b/mode.ts\nold mode 100644\nnew mode 100755\n";
        let changes: Vec<_> = read(diff).into_iter().map(|change| (change.old, change.path, change.before, change.ranges, change.cuts)).collect();
        let change = |old: &str, path: &str, before: &str, ranges: &[(usize, usize, bool)], cuts: &[(usize, usize)]| (old.to_string(), path.to_string(), before.to_string(), ranges.to_vec(), cuts.to_vec());
        assert_eq!(
            changes,
            [
                change("a b.ts", "a b.ts", "one\ntwo\n  three\nfour\nfive\n", &[(2, 3, false), (4, 5, true), (6, 6, false)], &[(4, 2), (5, 0)]),
                change("q\"q.ts", "q\"q.ts", "", &[(1, 1, false)], &[]),
                change("old.ts", "", "gone\n", &[(0, 1, true)], &[(0, 0)]),
                change("", "new.ts", "", &[(1, 1, false)], &[]),
                change("x.ts", "y.ts", "", &[], &[]),
            ]
        );

        // A class on lines 1 to 20 with methods on 2 to 5 and 7 to 9, and a function on 30 to 31.
        let definitions = [(1, 20), (2, 5), (7, 9), (30, 31)];
        let at = |ranges: &[(usize, usize, bool)]| {
            let (found, outside) = touched(&definitions, ranges);
            (found.into_iter().collect::<Vec<_>>(), outside)
        };
        assert_eq!(at(&[(3, 3, false)]), (vec![1], false));
        assert_eq!(at(&[(5, 7, false)]), (vec![0, 1, 2], false));
        // Lines taken out inside a method, and a whole method taken out between two others.
        assert_eq!(at(&[(3, 4, true)]), (vec![1], false));
        assert_eq!(at(&[(5, 6, true)]), (vec![0], false));
        assert_eq!(at(&[(25, 26, true), (40, 41, false)]), (vec![], true));
        assert_eq!(at(&[(1, usize::MAX, false)]), (vec![0, 1, 2, 3], true));
    }
}
