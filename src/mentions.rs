//! The lines of the worktree that have the asked name as a word and are not in the answer. Agents search for them before they change a definition, so the answer about its callers ends with them.
use std::{collections::HashSet, path::Path};

use rusqlite::{Connection, params};

use crate::{diff::git, lang, query::clip};

/// Lines written out.
const SHOWN: usize = 10;
/// A word on more lines than this is a plain one (`of`). Its first lines say nothing.
const PLAIN: usize = 40;

/// Whether `name` first stands in a comment of its line, as far as that line tells.
fn comment(text: &str, name: &str) -> bool {
    let before = text.split(name).next().unwrap_or("").trim_start();
    before.starts_with(['*', '#']) || before.contains("//") || before.contains("/*")
}

/// A heading and the first lines, at most `room` in all. `given` are the lines the answer has or counts. None if git cannot search here.
pub(crate) fn note(db: &Connection, root: &Path, name: &str, given: &HashSet<(String, usize)>, room: usize) -> rusqlite::Result<Option<Vec<String>>> {
    let Some(found) = (if room == 0 { None } else { git(root, &["grep", "--untracked", "--no-color", "--no-column", "-nwFIz", "-e", name]) }) else { return Ok(None) };
    let called: HashSet<(String, usize)> =
        db.prepare_cached("SELECT f.path, c.line FROM call c JOIN file f ON f.id = c.file WHERE c.name = ?1")?.query_map(params![name], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
    // A definition starts at what is written above its name (`@Override`).
    let mut defined = db.prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol s JOIN file f ON f.id = s.file WHERE s.name = ?1 AND f.path = ?2 AND ?3 BETWEEN s.line AND min(s.end_line, s.line + 5))")?;
    let (mut calls, mut definitions, mut prose, mut rest) = (0, 0, 0, Vec::new());
    for line in found.lines() {
        let mut parts = line.splitn(3, '\0');
        let (Some(path), Some(at), Some(text)) = (parts.next(), parts.next().and_then(|at| at.parse().ok()), parts.next()) else { continue };
        let place = (path.to_string(), at);
        if given.contains(&place) {
            continue;
        }
        if called.contains(&place) {
            calls += 1;
        } else if defined.query_row(params![name, path, at], |row| row.get(0))? {
            definitions += 1;
        } else if lang::of(path).is_none() || comment(text, name) {
            prose += 1;
        } else {
            rest.push(format!("  {path}:{at} | {}", clip(text)));
        }
    }
    let shown = if rest.len() > PLAIN { 0 } else { rest.len().min(SHOWN).min(room - 1) };
    let mut counts: Vec<String> = [(definitions, "other definition", "other definitions"), (calls, "call of another", "calls of others"), (prose, "in a comment or a file that is not code", "in comments or files that are not code")]
        .into_iter()
        .filter(|(count, ..)| *count > 0)
        .map(|(count, one, many)| format!("{count} {}", if count == 1 { one } else { many }))
        .collect();
    if !rest.is_empty() || counts.is_empty() {
        counts.push(if rest.is_empty() { "nothing".to_string() } else { format!("{} more{}", rest.len(), if (1..rest.len()).contains(&shown) { format!(", the first {shown}") } else { String::new() }) });
    }
    let heading = format!("text search for the word {name}, already done, finds besides these lines: {}{}", counts.join(", "), if shown > 0 { ":" } else { "" });
    rest.truncate(shown);
    Ok(Some([vec![heading], rest].concat()))
}
