//! The lines of the worktree that have the asked name as a word and are not in the answer. Agents search for them before they change a definition, so the answer about its callers ends with them.
//!
//! Nobody searches again after this, so what is not sure to be of something else is written out.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
    thread,
};

use rusqlite::{Connection, OptionalExtension};

use crate::{
    diff::{count, git, some},
    hierarchy::resolver_of,
    index::{above, parent},
    lang::{self, Resolver},
    list::once,
    query::{Caller, Found, clip, followed, receiver_settled},
};

/// Lines the note asks for: with fewer it is put off to a longer answer. It takes more if they are free, as whoever gets a part of the lines searches for them all.
pub(crate) const LINES: usize = 11;
/// A word on more lines than this is a plain one (`of`). Only the lines that use it are listed, if those are not more.
const PLAIN: usize = 40;
/// Ends the count of lines that are too many to list.
const LEFT_OUT: &str = " (not listed)";
/// Ends an answer that has it all. Agents asked for each override again, or searched, to be sure of that.
pub(crate) const ENDS: &str = "complete: every line with the name and every override is listed or counted above";
/// Files named that are not read.
const NAMED: usize = 3;

type Lines = HashSet<(String, usize)>;
/// The file of a line, and how it is written out.
type Line<'a> = (&'a str, String);

/// Lines an answer has, lines with a use that it only counts, and the other definitions it tells of.
#[derive(Default)]
pub(crate) struct Given {
    pub printed: Lines,
    pub counted: Lines,
    pub methods: HashSet<i64>,
    /// All calls of the definition are among them, and all that overrides or implements it with its calls.
    pub whole: bool,
}

/// Whether `line`, the line `at` of the file at `path`, is nothing but a comment, which starts with `mark` in that language.
fn comment(path: &Path, at: usize, line: &str, mark: &str) -> bool {
    let line = line.trim_start();
    // A line of a longer comment. `*` is an operator too.
    let inside = || {
        let text = fs::read_to_string(path).unwrap_or_default();
        text.lines().take(at - 1).filter(|line| line.contains("/*") || line.contains("*/")).last().is_some_and(|line| line.trim_start().starts_with("/*") && !line.contains("*/"))
    };
    let ends = || line.find("*/").is_none_or(|end| line[end + 2..].trim().is_empty());
    line.starts_with(mark) || mark == "//" && (line.starts_with("/*") || line.starts_with('*') && inside()) && ends()
}

/// Whether `name` is written like something called or reached through a value: `name(`, `.name`, `::name`.
fn used(line: &str, name: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(name).any(|(at, _)| {
        let (before, after) = (&line[..at], &line[at + name.len()..]);
        !before.ends_with(word) && !after.starts_with(word) && (after.starts_with('(') || [".", "::", "->"].iter().any(|mark| before.ends_with(mark)))
    })
}

/// The line `at` of the file at `path`, `text`, which has the name. If it has nothing else (`"on_start",`), then with the two lines above and below: it is an argument or an entry, and agents searched again to see of what.
fn shown(path: &Path, at: usize, text: &str, name: &str) -> String {
    let bare = text.trim_matches(|c: char| !(c.is_alphanumeric() || c == '_')) == name;
    let file = if bare { fs::read_to_string(path).unwrap_or_default() } else { String::new() };
    let first = at.saturating_sub(2).max(1);
    let around: Vec<String> = file.lines().skip(first - 1).take(at + 3 - first).filter(|line| !line.trim().is_empty()).map(clip).collect();
    if around.len() > 1 { format!("{first}| {}", around.join(" … ")) } else { clip(text) }
}

/// The folders of the worktree that are git repositories: itself, and those inside it, which git does not search along with it.
fn repositories(db: &Connection, root: &Path) -> rusqlite::Result<Vec<String>> {
    let mut folders = BTreeSet::from([String::new()]);
    let mut paths = db.prepare_cached("SELECT path FROM file")?;
    let mut rows = paths.query([])?;
    while let Some(row) = rows.next()? {
        for folder in above(parent(row.get_ref(0)?.as_str()?)) {
            if folders.contains(folder) {
                break;
            }
            folders.insert(folder.to_string());
        }
    }
    folders.retain(|folder| folder.is_empty() || root.join(folder).join(".git").exists());
    Ok(folders.into_iter().collect())
}

/// The interface of a method `own` that a lambda or a method reference can stand for: the only one there without a body. They do not have its name, so no search finds them.
fn functional(db: &Connection, own: &[&Found]) -> rusqlite::Result<Option<String>> {
    let mut interface = db.prepare_cached(
        "SELECT o.name FROM symbol m JOIN symbol o ON o.file = m.file AND o.name = m.container AND o.kind = 'interface' WHERE m.id = ?1 AND substr(m.written, 1, 1) = '!'
            AND NOT EXISTS (SELECT 1 FROM symbol s WHERE s.file = m.file AND s.container = m.container AND s.id <> m.id AND substr(s.written, 1, 1) = '!' AND s.name <> 'equals')",
    )?;
    for row in own.iter().filter(|row| resolver_of(&row.2) == Some(Resolver::Java)) {
        if let Some(name) = interface.query_row([row.0], |row| row.get(0)).optional()? {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// A heading and the first lines, at most `room` in all, for the definitions `own`, how many lines had no room, how many calls are not linked to a definition, and what else may be of it. None if git cannot search here. `now` gives the number a line of a file will have when this is read.
pub(crate) fn note(db: &Connection, root: &Path, name: &str, own: &[&Found], given: &Given, room: usize, now: &dyn Fn(&str, usize) -> usize) -> rusqlite::Result<Option<(Vec<String>, usize, usize, Vec<String>)>> {
    if room == 0 {
        return Ok(None);
    }
    let folders = repositories(db, root)?;
    // Files with an attribute that keeps them out of diffs (generated code) are searched too.
    let search = |folder: &String| git(&root.join(folder), &["-c", "grep.fullName=false", "-c", "submodule.recurse=false", "grep", "--untracked", "--no-color", "--no-column", "-nwFaz", "-e", name]);
    let texts: Option<Vec<String>> = thread::scope(|scope| {
        let running: Vec<_> = folders.iter().map(|folder| scope.spawn(move || search(folder))).collect();
        running.into_iter().map(|search| search.join().ok().flatten()).collect()
    });
    let Some(texts) = texts else { return Ok(None) };
    let mut found: BTreeMap<(String, usize), &str> = BTreeMap::new();
    for (folder, text) in folders.iter().zip(&texts) {
        for line in text.lines() {
            let mut parts = line.splitn(3, '\0');
            let (Some(path), Some(at), Some(text)) = (parts.next(), parts.next().and_then(|at| at.parse().ok()), parts.next()) else { continue };
            found.insert((if folder.is_empty() { path.to_string() } else { format!("{folder}/{path}") }, at), text);
        }
    }

    // A definition starts at what is written above its name (`@Override`).
    let mut definitions: HashMap<String, Vec<(i64, usize, usize)>> = HashMap::new();
    // An object can be what an interface or a class asks for without saying so.
    let script = |path: &str| resolver_of(path) == Some(Resolver::Oxc);
    let member = own.iter().any(|row| row.5.as_deref() == Some("member") && script(&row.2));
    let mut literal = HashSet::new();
    let mut rows = db.prepare_cached("SELECT f.path, s.id, s.line, min(s.end_line, s.line + 5), s.binding IS NULL AND s.kind IN ('function', 'method') FROM symbol s JOIN file f ON f.id = s.file WHERE s.name = ?1")?;
    for row in rows.query_map([name], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?), row.get(4)?)))? {
        let (path, definition, object): (String, (i64, usize, usize), bool) = row?;
        literal.extend((object && member && script(&path)).then_some(definition.0));
        definitions.entry(path).or_default().push(definition);
    }
    // Lines with calls, and whether all of them are known to be of something else. A bare call of a name the file binds to one with another name is.
    let (followed, outside) = followed(db, name)?;
    let mut calls: HashMap<(String, usize), bool> = HashMap::new();
    let mut rows = db.prepare_cached(&format!(
        "SELECT f.path, c.line, k.container, k.name, (c.target IS NOT NULL OR {} OR c.lexical = 1 AND (c.receiver NOT IN ('', c.name) OR c.via > '=' AND c.via < '>')) IS TRUE,
                (SELECT i.def_file FROM import i WHERE c.lexical = 1 AND i.file = c.file AND i.local = c.name AND i.def_file IS NOT NULL)
           FROM call c JOIN file f ON f.id = c.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.name = ?1",
        receiver_settled()
    ))?;
    for row in rows.query_map([name], |row| Ok(((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?), row.get(4)?, row.get(5)?)))? {
        let (caller, linked, imported): (Caller, bool, Option<i64>) = row?;
        let known = linked || followed.contains(&caller) || imported.is_some_and(|file| own.iter().all(|row| row.1 != file));
        *calls.entry((caller.0, caller.1)).or_insert(true) &= known;
    }

    // A component goes by the name of its file, and a tag may write that in another way (`<my-card>`). Neither has the word.
    let component = |path: &str| lang::framework(path).is_some();
    // A repository around this folder may ignore files that are indexed. Then git has not searched them, and nothing is said.
    let searched: HashSet<&str> = found.keys().map(|(path, _)| path.as_str()).collect();
    if definitions.keys().chain(calls.keys().map(|(path, _)| path)).any(|path| !component(path) && !searched.contains(path.as_str())) {
        return Ok(None);
    }
    let tags = calls.iter().filter(|&(place, known)| !known && component(&place.0) && !found.contains_key(place));
    let tags: Vec<_> = tags.filter_map(|(place, _)| Some((place.clone(), fs::read_to_string(root.join(&place.0)).ok()?.lines().nth(place.1 - 1)?.to_string()))).collect();
    found.extend(tags.iter().map(|(place, text)| (place.clone(), text.as_str())));

    let (mut others, mut elsewhere, mut comments, mut uses, mut unread) = (0, 0, 0, 0, Vec::new());
    let (mut unlinked, mut objects, mut rest, mut told): (BTreeMap<&str, Vec<Line>>, Vec<Line>, Vec<(&str, usize, &str)>, Vec<Line>) = Default::default();
    for (place, text) in &found {
        let (path, at) = (place.0.as_str(), place.1);
        // The first line with the name is the definition's own.
        let mut here = Vec::new();
        if let Some(definitions) = definitions.get_mut(path) {
            here.extend(definitions.extract_if(.., |(_, first, last)| (*first..=*last).contains(&at)).map(|(id, ..)| id));
        }
        let plain = || (path, format!("{path}:{} | {}", now(path, at), clip(text)));
        if given.printed.contains(place) {
            continue;
        }
        match calls.get(place) {
            Some(false) => unlinked.entry(path).or_default().push(plain()),
            _ if !here.is_empty() => {
                here.retain(|id| !given.methods.contains(id) && own.iter().all(|row| row.0 != *id));
                let settled = here.iter().filter(|id| !literal.contains(id)).count();
                others += settled;
                objects.extend((settled < here.len()).then(plain));
            }
            Some(true) => elsewhere += 1,
            None if given.counted.contains(place) => uses += 1,
            None => match lang::of(path) {
                None => {
                    unread.push(path);
                    told.extend(used(text, name).then(plain));
                }
                Some(lang) if comment(&root.join(path), at, text, lang.comment) => comments += 1,
                Some(_) => rest.push((path, at, text)),
            },
        }
    }
    // Calls on values of types from outside the repository are known by their number in each file.
    unlinked.retain(|path, lines| {
        let known = outside.get(*path).is_some_and(|&count| lines.len() <= count);
        elsewhere += if known { lines.len() } else { 0 };
        !known
    });
    let unlinked: Vec<Line> = unlinked.into_values().flatten().collect();
    // Of a plain word, or of one in a file that is not indexed, the lines that use it.
    let (every, called) = (rest.len(), format!("`{name}(` or `.{name}`"));
    rest.retain(|(.., text)| every <= PLAIN || used(text, name));
    // Too many are not listed, so their files are not read.
    let read = rest.len() <= PLAIN;
    let rest: Vec<Line> = rest.into_iter().map(|(path, at, text)| (path, format!("{path}:{} | {}", now(path, at), if read { shown(&root.join(path), at, text, name) } else { String::new() }))).collect();

    let files: BTreeSet<&str> = unread.iter().copied().collect();
    let files: Vec<String> = files.into_iter().map(str::to_string).collect();
    let unlisted = |lines: &[Line]| if lines.len() > PLAIN { LEFT_OUT } else { "" };
    let listed = |lines: &[Line], of: usize| if lines.len() == of { unlisted(lines).to_string() } else { format!(", {} of them {called}{}", if lines.is_empty() { "none".to_string() } else { lines.len().to_string() }, unlisted(lines)) };
    let mut counts: Vec<String> = [
        (others, count(others, "other definition")),
        (elsewhere, format!("{} of something else", count(elsewhere, "call"))),
        (comments, count(comments, "comment line")),
        (uses, format!("{} (`show: \"uses\"`)", count(uses, "other use"))),
        (unread.len(), format!("{} in files that are not indexed ({}){}", unread.len(), some(&files, NAMED), listed(&told, unread.len()))),
    ]
    .into_iter()
    .filter_map(|(number, told)| (number > 0).then_some(told))
    .collect();
    let open = unlinked.len();
    if open > 0 {
        counts.push(format!("{} not linked to a definition{}", count(open, "call"), unlisted(&unlinked)));
    }
    let mut may = Vec::new();
    if !objects.is_empty() {
        let these = format!("{} with it", count(objects.len(), "object literal"));
        counts.push(format!("{these}, which may implement it{}", unlisted(&objects)));
        may.push(format!("the {these}, if any implements it"));
    }
    if every > 0 {
        counts.push(format!("{every} more{}", listed(&rest, every)));
    }
    if counts.is_empty() {
        counts.push("nothing".to_string());
    }
    let mut lines: Vec<Line> = [unlinked, objects, rest, told].into_iter().filter(|lines| lines.len() <= PLAIN).flatten().collect();
    let all = lines.len();
    lines.truncate(room - 1);
    let colon = if lines.is_empty() { String::new() } else if lines.len() < all { format!("; the first {}:", lines.len()) } else { ":".to_string() };
    let (left, mut last) = (all - lines.len(), None);
    let mut lines: Vec<String> = lines.iter().map(|(path, text)| format!("  {}", once(&mut last, path, text))).collect();
    let whole = given.whole && left == 0 && lines.len() + 1 < room && !counts.iter().any(|count| count.ends_with(LEFT_OUT));
    let lambdas = functional(db, own)?.map(|name| format!("lambdas and method references for `{name}`, which no search for the name finds"));
    lines.extend(whole.then(|| lambdas.iter().fold(ENDS.to_string(), |ends, lambdas| format!("{ends}, but not {lambdas}"))));
    may.extend(lambdas);
    Ok(Some(([vec![format!("`git grep --untracked -w {name}`, already done, finds besides these lines: {}{colon}", counts.join(", "))], lines].concat(), left, open, may)))
}

#[cfg(test)]
mod tests {
    use super::used;

    #[test]
    fn a_word_is_used_where_it_is_called_or_reached() {
        for line in ["prepare()", "x = a.prepare", "`Tool.prepare`", "S::prepare", "p->prepare;", "prepared, then prepare(1)"] {
            assert!(used(line, "prepare"), "{line}");
        }
        for line in ["prepare the food", "#prepare-tools", "a.prepare_tools()", "unprepare()", "\"prepare\": 1"] {
            assert!(!used(line, "prepare"), "{line}");
        }
    }
}
