//! Finding definitions from words when no name is known: names are split at case and underscore and ranked by how well they match. Nothing is stored for it; one pass over the name index is enough.
use std::collections::{HashMap, hash_map::Entry};

use rusqlite::{Connection, ToSql, params_from_iter};

use crate::{
    list::{Item, List},
    walk::is_test,
};

// The numbers below hardly matter: halving or doubling each moves how often the wanted definition is among the first ten by at most two points (720 questions in six repositories). Only TEST does: at 0.9 it costs four points for words of a comment.
/// Words of a question that say little about a name. They count for less if there are others.
const EMPTY: &[&str] = &[
    "a", "an", "and", "are", "as", "at", "be", "by", "can", "do", "does", "find", "for", "from", "function", "how", "if", "in", "is", "it", "its", "method", "of", "on", "or", "that", "the", "this", "to", "what", "when", "where", "which", "with",
];
const LITTLE: f64 = 0.2;
/// Names on a page if no limit is asked for.
pub(crate) const FIRST: usize = 15;
/// Names looked at closer: those that match best by themselves.
const CLOSER: usize = 200;
/// Places shown for one name.
const PLACES: usize = 3;
/// What a word is worth when what holds the definition has it, and when the path has it, against 1 for the name.
const HOLDER: f64 = 0.6;
const PATH: f64 = 0.4;
/// What a definition in a test is worth against one elsewhere.
const TEST: f64 = 0.7;
/// Matches worth less than this part of the best are left out.
const WORTH: f64 = 0.5;
/// A word of at least this many letters is also looked for across the parts of a name: `websocket` in `WebSocketServer`.
const LONG: usize = 5;

/// `getHTTPUser_id2` is get, http, user, id2.
pub(crate) fn split(text: &str) -> Vec<String> {
    let letters: Vec<char> = text.chars().collect();
    let mut words: Vec<String> = Vec::new();
    let mut inside = false;
    for (at, letter) in letters.iter().enumerate() {
        if !letter.is_alphanumeric() {
            inside = false;
            continue;
        }
        let starts = letter.is_uppercase() && at > 0 && (!letters[at - 1].is_uppercase() || letters.get(at + 1).is_some_and(|next| next.is_lowercase()));
        if !inside || starts {
            words.push(String::new());
        }
        inside = true;
        words.last_mut().expect("just added").extend(letter.to_lowercase());
    }
    words
}

/// How much two words are one: 1 if equal, less for `parse` and `parsing` or `auth` and `authenticate`, 0 for others.
fn alike(a: &str, b: &str) -> f64 {
    if a == b {
        return 1.0;
    }
    let (short, long) = (a.len().min(b.len()), a.len().max(b.len()));
    let common = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
    let plural = common == short && long == short + 1 && (a.ends_with('s') || b.ends_with('s'));
    if plural {
        return 0.9;
    }
    if common >= 4.max(short - 1) { common as f64 / long as f64 } else { 0.0 }
}

fn best(word: &str, words: &[String]) -> f64 {
    words.iter().map(|other| alike(word, other)).fold(0.0, f64::max)
}

/// Names that match the words of `asked`, best first, each with where it is defined. With `inside` only what is in that file or folder. None if nothing matches.
pub(crate) fn find(db: &Connection, asked: &str, inside: Option<&str>) -> rusqlite::Result<Option<List>> {
    let mut wanted = split(asked);
    wanted.dedup();
    let telling: Vec<bool> = wanted.iter().map(|word| !EMPTY.contains(&word.as_str())).collect();
    let telling = if telling.contains(&true) { telling } else { vec![true; wanted.len()] };
    if wanted.is_empty() {
        return Ok(None);
    }
    // Whatever is alike has these letters, so most names are passed over without being split.
    let starts: Vec<&str> = wanted.iter().zip(&telling).filter(|word| *word.1).map(|(word, _)| word.char_indices().nth(4).map_or(word.strip_suffix('s').filter(|word| !word.is_empty()).unwrap_or(word), |(at, _)| &word[..at])).collect();
    let mut names: Vec<(String, Vec<f64>, usize)> = Vec::new();
    let (mut seen, mut having) = (0usize, vec![0usize; wanted.len()]);
    let mut all = db.prepare_cached("SELECT DISTINCT name FROM symbol")?;
    let mut rows = all.query([])?;
    let mut lower = String::new();
    while let Some(row) = rows.next()? {
        let name = row.get_ref(0)?.as_str()?;
        seen += 1;
        lower.clear();
        lower.extend(name.chars().map(|letter| letter.to_ascii_lowercase()));
        if !starts.iter().any(|start| lower.contains(start)) {
            continue;
        }
        let words = split(name);
        let matched: Vec<f64> = wanted.iter().map(|word| best(word, &words).max(if word.len() >= LONG && lower.contains(word) { 0.8 } else { 0.0 })).collect();
        // What `export default` makes a definition is no name.
        if name != "default" && matched.iter().zip(&telling).any(|(&much, telling)| much > 0.0 && *telling) {
            for (count, much) in having.iter_mut().zip(&matched) {
                *count += usize::from(*much > 0.0);
            }
            names.push((name.to_string(), matched, words.len()));
        }
    }
    // A word few names have says more than one that many have.
    let weight: Vec<f64> = having.iter().zip(&telling).map(|(&count, telling)| (1.0 + seen as f64 / (1.0 + count as f64)).ln() * if *telling { 1.0 } else { LITTLE }).collect();
    let whole: f64 = weight.iter().sum();
    let score = |matched: &[f64], words: usize| -> f64 {
        let found: f64 = matched.iter().zip(&weight).map(|(much, weight)| much * weight).sum::<f64>() / whole;
        let used = matched.iter().filter(|&&much| much > 0.0).count() as f64 / words.max(1) as f64;
        found * (0.7 + 0.3 * used.min(1.0))
    };
    let mut ranked: Vec<(f64, String, Vec<f64>, usize)> = names.into_iter().map(|(name, matched, words)| (score(&matched, words), name, matched, words)).collect();
    ranked.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked.truncate(CLOSER);

    let place = inside.map_or("", |_| " AND s.file IN (SELECT id FROM file WHERE path = ?2 OR substr(path, 1, length(rtrim(?2, '/')) + 1) = rtrim(?2, '/') || '/')");
    let mut defined = db.prepare_cached(&format!("SELECT s.file, s.container, s.kind, s.line FROM symbol s WHERE s.name = ?1{place} ORDER BY s.id"))?;
    // How well the words match a holder or a path. Common names (`id`) have thousands of definitions in fewer of either.
    let matches = |text: &str| -> Vec<f64> {
        let words = split(text);
        wanted.iter().map(|word| best(word, &words)).collect()
    };
    let (mut holders, mut paths): (HashMap<String, Vec<f64>>, HashMap<i64, (String, Vec<f64>, bool)>) = Default::default();
    let mut path_of = db.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
    let mut found: Vec<(f64, String)> = Vec::new();
    for (_, name, matched, words) in ranked {
        let given: Vec<&dyn ToSql> = std::iter::once(&name as &dyn ToSql).chain(inside.as_ref().map(|inside| inside as &dyn ToSql)).collect();
        let mut rows = defined.query(params_from_iter(given))?;
        // (worth, kind, file, line, holder)
        let mut places: Vec<(f64, String, i64, usize, Option<String>)> = Vec::new();
        while let Some(row) = rows.next()? {
            let (file, holder): (i64, Option<String>) = (row.get(0)?, row.get(1)?);
            // Overloads are one place.
            if places.last().is_some_and(|last| last.2 == file && last.4 == holder) {
                continue;
            }
            if let Entry::Vacant(place) = paths.entry(file) {
                let path: String = path_of.query_row([file], |row| row.get(0))?;
                place.insert((path.clone(), matches(&path), is_test(&path, None)));
            }
            let (_, in_path, test) = &paths[&file];
            let around = holder.as_ref().map(|holder| &*holders.entry(holder.clone()).or_insert_with(|| matches(holder)));
            let all: Vec<f64> = (0..wanted.len()).map(|at| matched[at].max(HOLDER * around.map_or(0.0, |around| around[at])).max(PATH * in_path[at])).collect();
            places.push((score(&all, words) * if *test { TEST } else { 1.0 }, row.get(2)?, file, row.get(3)?, holder));
        }
        places.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| paths[&a.2].0.cmp(&paths[&b.2].0)).then_with(|| a.3.cmp(&b.3)));
        let Some(much) = places.first().map(|place| place.0) else { continue };
        let more = if places.len() > PLACES { format!("; {} more", places.len() - PLACES) } else { String::new() };
        let shown: Vec<String> = places.iter().take(PLACES).map(|(_, kind, file, line, holder)| format!("{kind} {}:{line}{}", paths[file].0, holder.as_ref().map(|holder| format!(" in {holder}")).unwrap_or_default())).collect();
        found.push((much, format!("{name} {}{more}", shown.join("; "))));
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    let Some(least) = found.first().map(|best| best.0 * WORTH) else { return Ok(None) };
    let items = found.into_iter().take_while(|row| row.0 >= least).map(|(_, text)| Item { text, quote: None }).collect();
    let place = inside.map(|inside| format!(" in {inside}")).unwrap_or_default();
    Ok(Some(List { summary: format!("no definition named \"{asked}\"{place}; names that match its words, best first"), note: None, groups: vec![(String::new(), items)] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_split_at_case_and_underscore_and_words_of_one_stem_are_alike() {
        assert_eq!(split("getHTTPUser_id2 of-x"), ["get", "http", "user", "id2", "of", "x"]);
        assert_eq!(split("__init__"), ["init"]);
        for (a, b) in [("parse", "parsing"), ("user", "users"), ("id", "ids"), ("create", "creator"), ("auth", "authenticate")] {
            assert!(alike(a, b) > 0.0 && alike(a, b) < 1.0 && alike(a, b) == alike(b, a), "{a} {b}");
        }
        // `starts` in `find` relies on this: what is alike shares four letters, or all but a last `s`.
        for (a, b) in [("use", "user"), ("id", "idle"), ("internal", "interface"), ("limit", "line")] {
            assert_eq!(alike(a, b), 0.0, "{a} {b}");
        }
    }
}
