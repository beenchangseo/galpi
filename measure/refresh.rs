// Measures, through the engine, the time to reflect a file edit in the graph.
// Usage: refresh <repository copy> <index file>
// Really edits files in the copy and reverts them. Never writes to the downloaded originals (.corpus/). measure/refresh.sh makes the copy.
// Whether the graph after an edit is right is checked line by line against a graph re-indexed from scratch in the same state.
use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use galpi::{
    index::{Index, Scan, reader},
    query::{Pending, Request, find},
};

const ROUNDS: usize = 10;

/// What to do to one file. None means delete.
type Change = (PathBuf, Option<String>);

struct Edit {
    label: String,
    shown: String,
    apply: Vec<Change>,
    revert: Vec<Change>,
    /// (file, name) to ask at the end point. The number of other files using this name must be 0 after the edit and the original value after reverting.
    probe: Option<(String, String)>,
}

fn carry_out(changes: &[Change]) -> Vec<PathBuf> {
    for (path, content) in changes {
        match content {
            Some(content) => fs::write(path, content).expect("write"),
            None => fs::remove_file(path).expect("delete"),
        }
    }
    changes.iter().map(|(path, _)| path.clone()).collect()
}

/// Finds an `export <kind> <name>` declaration and returns the source with only that name changed.
/// None if there is no such declaration or more than one (function overloads), since renaming only one would leave the name exported.
fn rename_export(source: &str, name: &str) -> Option<String> {
    let found: Vec<usize> = ["class ", "abstract class ", "function ", "async function ", "const ", "interface ", "type ", "enum ", "const enum ", "namespace "]
        .iter()
        .flat_map(|kind| {
            let needle = format!("export {kind}{name}");
            source.match_indices(&needle).map(|(at, _)| at + needle.len()).collect::<Vec<_>>()
        })
        .filter(|end| !source[*end..].starts_with(|next: char| next.is_alphanumeric() || next == '_' || next == '$'))
        .collect();
    let [end] = found[..] else { return None };
    Some(format!("{}__renamed{}", &source[..end], &source[end..]))
}

fn ms(duration: Duration) -> String {
    format!("{:.1}", duration.as_secs_f64() * 1000.0)
}

fn median(times: &mut [Duration]) -> (Duration, Duration) {
    times.sort();
    (times[times.len() / 2], times[times.len() - 1])
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [dir, db_path] = &args[..] else { panic!("usage: refresh <repository copy> <index file>") };
    assert!(!Path::new(dir).components().any(|part| part.as_os_str() == ".corpus"), "the downloaded originals are never edited; pass a copy");
    let db_path = PathBuf::from(db_path);
    let forget = |path: &Path| {
        for suffix in ["", "-wal", "-shm"] {
            let _ = fs::remove_file(format!("{}{suffix}", path.display()));
        }
    };
    forget(&db_path);
    let name = Path::new(dir).file_name().expect("folder name").to_string_lossy().to_string();

    let mut index = Index::open(Path::new(dir), &db_path).expect("open index");
    let started = Instant::now();
    index.sync(Scan::Everything).expect("first index");
    let cold = started.elapsed();
    // Settle calls through operands. This is what the index command does at the end of the first index.
    let started = Instant::now();
    index.settle_all().expect("settle calls");
    let settled = started.elapsed();
    let started = Instant::now();
    let again = index.sync(Scan::Everything).expect("full check");
    let warm = started.elapsed();
    assert!(!again.changed, "nothing changed, so the graph stays the same");
    let root = index.root().to_path_buf();
    let original = index.dump().expect("dump");
    let count = |table: &str| index.db().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get::<_, i64>(0)).expect("count");
    println!("\n### {name}: first index\n");
    println!("| code files | definitions | calls | imported names | first index (ms) | settle calls (ms) | full check with no changes (ms) | index file size (MB) |");
    println!("| --- | --- | --- | --- | --- | --- | --- | --- |");
    let size = fs::metadata(&db_path).map_or(0, |found| found.len()) + fs::metadata(format!("{}-wal", db_path.display())).map_or(0, |found| found.len());
    println!("| {} | {} | {} | {} | {} | {} | {} | {} |", count("file"), count("symbol"), count("call"), count("import"), ms(cold), ms(settled), ms(warm), size / 1_000_000);

    // Pick the files to edit from the graph.
    let top = |sql: &str| -> Vec<(String, String, i64)> {
        index.db().prepare(sql).expect("query").query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).expect("query").collect::<Result<_, _>>().expect("query")
    };
    let read = |rel: &str| fs::read_to_string(root.join(rel)).ok();
    let renamable = |candidates: Vec<(String, String, i64)>| {
        candidates.into_iter().find_map(|(rel, name, uses)| Some((rename_export(&read(&rel)?, &name)?, rel, name, uses)))
    };
    let most_used = renamable(top(
        "SELECT f.path, i.def_name, COUNT(*) FROM import i JOIN file f ON f.id = i.def_file WHERE i.def_name NOT IN ('', '*', 'default')
          GROUP BY 1, 2 ORDER BY 3 DESC, 1, 2 LIMIT 50",
    ));
    let through_reexport = renamable(top(
        "SELECT f.path, i.def_name, COUNT(*) FROM import i JOIN file f ON f.id = i.def_file
          WHERE i.def_file != i.target AND i.def_name NOT IN ('', '*', 'default') GROUP BY 1, 2 ORDER BY 3 DESC, 1, 2 LIMIT 50",
    ));
    let paths: Vec<String> = index.db().prepare("SELECT path FROM file ORDER BY path").expect("query").query_map([], |row| row.get(0)).expect("query").collect::<Result<_, _>>().expect("query");
    let largest = paths.iter().max_by_key(|rel| fs::metadata(root.join(rel)).map_or(0, |found| found.len())).expect("at least one file").clone();
    let unused: Option<String> = top("SELECT path, '', 0 FROM file WHERE id NOT IN (SELECT target FROM import WHERE target IS NOT NULL) ORDER BY path LIMIT 1")
        .pop()
        .map(|(rel, _, _)| rel);
    // The topmost config file.
    let config = ["tsconfig.json", "src/tsconfig.json"].into_iter().find(|rel| root.join(rel).is_file());

    let whole = |rel: &str, content: Option<String>| -> Vec<Change> { vec![(root.join(rel), content)] };
    let appended = |rel: &str, tail: &str| Some(format!("{}{tail}", read(rel).expect("read")));
    let mut edits: Vec<Edit> = Vec::new();
    if let Some((renamed, rel, name, uses)) = &most_used {
        edits.push(Edit {
            label: format!("rename the most-used export (`{name}`, {uses} uses)"),
            shown: rel.clone(),
            apply: whole(rel, Some(renamed.clone())),
            revert: whole(rel, read(rel)),
            probe: Some((rel.clone(), name.clone())),
        });
        edits.push(Edit {
            label: "add only a non-exported function in the same file".to_string(),
            shown: rel.clone(),
            apply: whole(rel, appended(rel, "\nfunction __added() { return 1; }\n")),
            revert: whole(rel, read(rel)),
            probe: None,
        });
    }
    if let Some((renamed, rel, name, uses)) = &through_reexport {
        edits.push(Edit {
            label: format!("rename the most-used name through a re-export (`{name}`, {uses} uses through it)"),
            shown: rel.clone(),
            apply: whole(rel, Some(renamed.clone())),
            revert: whole(rel, read(rel)),
            probe: Some((rel.clone(), name.clone())),
        });
    }
    edits.push(Edit {
        label: "add only a non-exported function to the largest file".to_string(),
        shown: largest.clone(),
        apply: whole(&largest, appended(&largest, "\nfunction __added() { return 1; }\n")),
        revert: whole(&largest, read(&largest)),
        probe: None,
    });
    if let Some(rel) = &unused {
        edits.push(Edit {
            label: "add an export to a file nobody imports".to_string(),
            shown: rel.clone(),
            apply: whole(rel, appended(rel, "\nexport const __added = 1;\n")),
            revert: whole(rel, read(rel)),
            probe: None,
        });
    }
    if let Some(rel) = config {
        edits.push(Edit {
            label: "edit the config file (same meaning, only a blank line added)".to_string(),
            shown: rel.to_string(),
            apply: whole(rel, appended(rel, "\n")),
            revert: whole(rel, read(rel)),
            probe: None,
        });
    }
    if let Some((_, rel, name, _)) = &most_used {
        let (folder, file) = rel.rsplit_once('/').unwrap_or(("", rel));
        let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
        let added = if folder.is_empty() { "__added.ts".to_string() } else { format!("{folder}/__added.ts") };
        edits.push(Edit {
            label: "add a file (revert deletes it)".to_string(),
            shown: added.clone(),
            apply: whole(&added, Some(format!("import {{ {name} }} from './{stem}';\nexport function __added() {{ return {name}; }}\n"))),
            revert: whole(&added, None),
            probe: None,
        });
        edits.push(Edit {
            label: "delete the most-used file (revert restores it)".to_string(),
            shown: rel.clone(),
            apply: whole(rel, None),
            revert: whole(rel, read(rel)),
            probe: Some((rel.clone(), name.clone())),
        });
    }

    let reading = reader(&db_path).expect("read connection");
    // Asked at the end point: how many other files use this name of this file.
    let users = |rel: &str, name: &str| -> i64 {
        reading
            .query_row(
                "SELECT COUNT(*) FROM import i JOIN file f ON f.id = i.def_file WHERE f.path = ?1 AND i.def_name = ?2 AND i.file != f.id",
                [rel, name],
                |row| row.get(0),
            )
            .expect("query")
    };
    let fresh_path = db_path.with_extension("fresh.sqlite");
    let rebuilt = |root: &Path| -> Vec<String> {
        forget(&fresh_path);
        let mut fresh = Index::open(root, &fresh_path).expect("open index");
        fresh.sync(Scan::Everything).expect("re-index");
        fresh.settle_all().expect("settle calls");
        let lines = fresh.dump().expect("dump");
        drop(fresh);
        forget(&fresh_path);
        lines
    };

    println!("\n### {name}: reflecting edits ({ROUNDS} rounds each of edit and revert, times in ms)\n");
    println!("| edit | file | folders walked again | other files' links re-linked | edit reflection median | max | revert reflection median | max | query | call re-settling median | max | same as re-indexed graph |");
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    for edit in &edits {
        let before = edit.probe.as_ref().map(|(rel, name)| users(rel, name));
        let (mut there, mut back, mut asked, mut settling) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let (mut correct, mut structural, mut relinked) = (true, false, 0);
        for round in 0..ROUNDS {
            for (changes, edited) in [(&edit.apply, true), (&edit.revert, false)] {
                let events = carry_out(changes);
                let started = Instant::now();
                let report = index.sync(Scan::Paths(&events)).expect("apply");
                (if edited { &mut there } else { &mut back }).push(started.elapsed());
                structural |= report.structural;
                relinked = relinked.max(report.relinked);
                // End point: ask for links leaving an unedited file and check the answer.
                if let Some((rel, name)) = &edit.probe {
                    let started = Instant::now();
                    // Ask without the calling lines' source, to measure the same work as earlier values.
                    let request = Request { name: Some(name.clone()), file: Some(rel.clone()), limit: 60, cursor: None, source: true, snippets: false, ..Default::default() };
                    find(&reading, &root, &request, &Pending::default(), || {}).expect("query");
                    asked.push(started.elapsed());
                    let (found, expected) = (users(rel, name), if edited { 0 } else { before.expect("there is an end point") });
                    if found != expected {
                        eprintln!("  mismatch ({}): expected {expected} uses but found {found}", edit.label);
                        correct = false;
                    }
                }
                // This is background work after applying. Method queries before it ends settle on the spot: same answers, slower.
                let started = Instant::now();
                index.settle_all().expect("settle calls");
                settling.push(started.elapsed());
                if round == 0 {
                    let want = if edited { rebuilt(&root) } else { original.clone() };
                    if index.dump().expect("dump") != want {
                        eprintln!("  mismatch ({}): the graph after {} differs from the re-indexed graph", edit.label, if edited { "the edit" } else { "reverting" });
                        correct = false;
                    }
                }
            }
        }
        let ((there, there_max), (back, back_max), (settle, settle_max)) = (median(&mut there), median(&mut back), median(&mut settling));
        println!(
            "| {} | `{}` | {} | {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            edit.label,
            edit.shown,
            if structural { "yes" } else { "no" },
            relinked,
            ms(there),
            ms(there_max),
            ms(back),
            ms(back_max),
            if asked.is_empty() { "-".to_string() } else { ms(median(&mut asked).0) },
            ms(settle),
            ms(settle_max),
            if correct { "yes" } else { "no" },
        );
    }
    drop(reading);
    drop(index);
    forget(&db_path);
}
