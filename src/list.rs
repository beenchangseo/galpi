//! A list of short lines under headings, given a page at a time. Every question other than a symbol's source and callers is answered as one.
use std::{collections::HashMap, ops::Range, path::Path};

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::query::{PageEnd, Window, clip, unchanged};

/// One line: its text, and the place in the source to quote after it: the first of the lines from there on that has the name (a definition may open with decorators).
pub(crate) struct Item {
    pub text: String,
    pub quote: Option<(String, usize, String)>,
}

/// How far below its first line a definition's name is looked for.
const OPENING: usize = 10;

#[derive(Default)]
pub(crate) struct List {
    /// What the whole list says in one line: its counts.
    pub summary: String,
    /// What was not looked at, in one line.
    pub note: Option<String>,
    /// Items by heading (a file, mostly). A heading may be empty.
    pub groups: Vec<(String, Vec<Item>)>,
}

/// Which items of each group fit from item `skip` on. A group's heading takes a line on every page it is on.
fn fit(groups: impl Iterator<Item = usize>, mut skip: usize, mut items: usize, mut lines: usize) -> Vec<(usize, Range<usize>)> {
    let mut page = Vec::new();
    for (at, count) in groups.enumerate() {
        let first = skip.min(count);
        skip -= first;
        if first == count {
            continue;
        }
        let shown = (count - first).min(items).min(lines.saturating_sub(1));
        if shown == 0 {
            break;
        }
        page.push((at, first..first + shown));
        (items, lines) = (items - shown, lines - shown - 1);
        if first + shown < count {
            break;
        }
    }
    page
}

impl List {
    /// Adds to what is said of what was not looked at.
    pub fn also(&mut self, note: Option<String>) {
        self.note = Some(self.note.take().into_iter().chain(note).collect::<Vec<_>>().join("; ")).filter(|note| !note.is_empty());
    }

    /// Both lists as one.
    pub fn and(mut self, other: List) -> List {
        self.summary = format!("{}; {}", self.summary, other.summary);
        self.also(other.note);
        self.groups.extend(other.groups);
        self
    }

    /// Writes the summary and the items that fit into `answer`. `window.lines` is what is left for them and the cursor.
    pub fn write(&self, db: &Connection, root: &Path, window: &Window, answer: &mut Value) -> rusqlite::Result<PageEnd> {
        let total = self.groups.iter().map(|group| group.1.len()).sum();
        let start = window.offset.min(total);
        let page = fit(self.groups.iter().map(|group| group.1.len()), start, window.limit, window.lines.saturating_sub(2 + usize::from(self.note.is_some())));
        let mut lines: Vec<String> = std::iter::once(&self.summary).chain(&self.note).cloned().collect();
        let mut texts: HashMap<&str, Option<String>> = HashMap::new();
        let mut hash_of = db.prepare_cached("SELECT hash FROM file WHERE path = ?1")?;
        let mut shown = 0;
        for (group, range) in page {
            let (heading, items) = &self.groups[group];
            lines.extend(Some(heading).filter(|heading| !heading.is_empty()).cloned());
            shown += range.len();
            for item in &items[range] {
                let mut line = format!("  {}", item.text);
                if let Some((path, at, name)) = item.quote.as_ref().filter(|_| window.snippets) {
                    if !texts.contains_key(path.as_str()) {
                        texts.insert(path, unchanged(root, path, hash_of.query_row([path], |row| row.get(0))?));
                    }
                    match &texts[path.as_str()] {
                        Some(text) => {
                            let opening = || text.lines().skip(at - 1);
                            line.extend(opening().take(OPENING).find(|line| line.contains(name)).or(opening().next()).map(|text| format!(" | {}", clip(text))));
                        }
                        None => line.push_str(" (changed since indexed)"),
                    }
                }
                lines.push(line);
            }
        }
        let used = lines.len() + usize::from(start + shown < total);
        answer["lines"] = json!(lines);
        Ok(PageEnd { at: start + shown, total, lines: used, given: None })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_of_a_grouped_list_give_every_item_once_and_stay_within_the_lines() {
        let groups = [3, 0, 1, 5, 2];
        for (items, lines) in [(100, 100), (2, 100), (100, 3), (4, 5), (1, 2)] {
            let (mut at, mut seen) = (0, vec![0; groups.len()]);
            while at < groups.iter().sum::<usize>() {
                let page = fit(groups.iter().copied(), at, items, lines);
                assert!(!page.is_empty(), "a page of {items} items and {lines} lines gives something at {at}");
                assert!(page.iter().map(|(_, range)| range.len() + 1).sum::<usize>() <= lines);
                for (group, range) in page {
                    assert_eq!(range.start, seen[group], "in order, without a gap");
                    (seen[group], at) = (range.end, at + range.len());
                }
            }
            assert_eq!(seen, groups);
        }
    }
}
