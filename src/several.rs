//! Questions with more than one name: several names at once, and how one definition reaches another.
use std::path::Path;

use rusqlite::Connection;
use serde_json::{Value, json};

use crate::{
    query::{Request, Window, by_file, definitions, one_name, query_key, render, reply_room, rest},
    walk,
};

/// Fewest lines a name gets. What it is, its callers, one of them and a cursor fit in.
const SHARE: usize = 6;

/// Answers a `name` that is a list (`A, B`) or asks for a way (`A -> B`).
pub(crate) fn answer(tx: &Connection, root: &Path, request: &Request, asked: &str, offset: usize, shown: (bool, bool), now: &str, mut answer: Value) -> rusqlite::Result<Value> {
    let one = |name: &str| Request { name: Some(name.to_string()), file: request.file.clone(), limit: request.limit, show: request.show, stretch: request.stretch, search: request.search, body: request.body, ..Default::default() };
    if let Some((from, to)) = asked.split_once("->") {
        let mut ends = Vec::new();
        for name in [from.trim(), to.trim()] {
            // `file` picks among definitions of one name. The other end may well be elsewhere.
            let mut found = definitions(tx, name, request.file.as_deref())?;
            if found.is_empty() {
                found = definitions(tx, name, None)?;
            }
            if found.is_empty() {
                // A cursor goes back with this name alone.
                answer["ask"] = json!(format!("name {name}"));
                return one_name(tx, root, &Request { file: None, ..one(name) }, 0, shown, now, answer);
            }
            ends.push(found);
        }
        let (to_found, from_found) = (ends.pop().expect("two ends"), ends.pop().expect("two ends"));
        let list = walk::way(tx, from_found, to_found, (from.trim(), to.trim()))?;
        let window = Window { source: 0, snippets: shown.1, offset, limit: request.limit, lines: reply_room(&answer, request.limit, 0), skip_unconfirmed: false };
        let end = list.write(tx, root, &window, &mut answer)?;
        rest(&mut answer, end.at, end.total, query_key(request, request.file.as_deref()), shown, now);
        return Ok(answer);
    }
    let mut names: Vec<&str> = Vec::new();
    for name in asked.split(',').map(str::trim).filter(|name| !name.is_empty()) {
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let mut room = reply_room(&answer, request.limit, 0);
    let left = names.split_off(names.len().min((room - 1) / SHARE));
    if !left.is_empty() {
        answer["left_out"] = json!(left.join(", "));
        room -= 1;
    }
    // Short definitions are answered first: the lines they leave go to the long ones.
    let mut sizes = Vec::new();
    for (at, name) in names.iter().enumerate() {
        sizes.push((definitions(tx, name, request.file.as_deref())?.iter().map(|row| row.7 - row.6 + 1).sum::<usize>(), at));
    }
    sizes.sort();
    let mut parts = vec![Value::Null; names.len()];
    for (done, (_, at)) in sizes.iter().enumerate() {
        let share = room / (names.len() - done);
        let part = json!({ "room": share, "ask": format!("name {}", names[*at]) });
        let mut part = one_name(tx, root, &by_file(tx, &Request { limit: share, ..one(names[*at]) })?, 0, shown, now, part)?;
        // Said once for all parts. The line was in the share of the first that has it.
        if let Some(profile) = part.as_object_mut().and_then(|part| part.remove("build_profile")) {
            room -= usize::from(answer.get("build_profile").is_none());
            answer["build_profile"] = profile;
        }
        room -= render(&part).lines().count().min(room);
        parts[*at] = part;
    }
    answer["answers"] = json!(parts);
    Ok(answer)
}
