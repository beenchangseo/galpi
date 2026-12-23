//! Import cycles: files that import each other, directly or through others.
//! Only an import that loads the other file together with this one counts. One of types alone, or inside a function, is how a cycle is usually broken: with those the answer would list what was already repaired.
use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    path::Path,
};

use rusqlite::{Connection, params};

use crate::{
    extract::{DROPPED, LOADED},
    lang::{self, Resolver},
    list::{Item, List},
    typescript::{self, TypeScriptImports},
};

/// Cycles shown for each group when everything is asked for, and names shown for one import.
const FEW: usize = 5;
const NAMES: usize = 3;
/// Imports followed before the search for cycles stops. A group of 2,000 files with 10,000 imports uses all of it.
const STEPS: usize = 20_000_000;

/// What imports and is imported: files, and packages in a language that imports a folder.
struct Nodes {
    /// In order. A package's ends in `/`.
    paths: Vec<String>,
    /// Of each indexed file: where it is in `paths`, and how its language resolves imports.
    files: HashMap<i64, (usize, Resolver)>,
}

fn package(folder: &str) -> String {
    if folder.is_empty() { "./".to_string() } else { format!("{folder}/") }
}

impl Nodes {
    fn read(files: &[(i64, String)]) -> Nodes {
        let named: Vec<(i64, String, Resolver)> = files
            .iter()
            .filter_map(|(id, path)| {
                let resolver = lang::of(path)?.resolver;
                let node = if resolver == Resolver::Go { package(path.rsplit_once('/').map_or("", |(folder, _)| folder)) } else { path.clone() };
                Some((*id, node, resolver))
            })
            .collect();
        let paths: Vec<String> = named.iter().map(|(_, node, _)| node.clone()).collect::<BTreeSet<_>>().into_iter().collect();
        let files = named.into_iter().filter_map(|(id, node, resolver)| Some((id, (paths.binary_search(&node).ok()?, resolver)))).collect();
        Nodes { paths, files }
    }

    /// Hands each import statement of `file` (of all files if none is given) to `each`: importing, imported, the name it brings, and how it loads.
    fn imports(&self, db: &Connection, file: Option<i64>, mut each: impl FnMut(usize, usize, &str, u8)) -> rusqlite::Result<()> {
        let of = if file.is_some() { "file = ?1" } else { "?1 IS NULL" };
        // Rows for a name used through an imported one (`ns.f`) are no statements. `import a.b.c` has rows for a and a.b too. Python keeps an import inside a function as `module:name`.
        let mut rows = db.prepare_cached(&format!(
            "SELECT file, name, local, target, other, def_file, def_name, late, spec LIKE 'mod %' FROM import i
              WHERE {of} AND spec <> '' AND (name = '*' OR instr(substr(local, instr(local, ':') + 1), '.') = 0)
                AND NOT (name = '*' AND local = spec AND EXISTS (SELECT 1 FROM import l WHERE l.file = i.file AND l.local > i.spec || '.' AND l.local < i.spec || '/' AND l.local = l.spec))"
        ))?;
        let mut rows = rows.query([file])?;
        while let Some(row) = rows.next()? {
            let Some(&(from, resolver)) = self.files.get(&row.get(0)?) else { continue };
            let (name, local) = (row.get_ref(1)?.as_str()?, row.get_ref(2)?.as_str()?);
            let node = |id: Option<i64>| id.and_then(|id| self.files.get(&id)).map(|file| file.0);
            let mut to = node(row.get(3)?);
            match resolver {
                // `mod x;` makes x a part of this file.
                Resolver::Rust if row.get(8)? => continue,
                Resolver::Go => to = row.get_ref(4)?.as_str_or_null()?.and_then(|folder| self.paths.binary_search(&package(folder)).ok()),
                // `from package import module` is about the module.
                Resolver::Python if name != "*" && row.get_ref(6)?.as_str_or_null()? == Some("*") => {
                    let below = |module: &usize| {
                        let folder = to.map_or("", |package: usize| self.paths[package].rsplit_once('/').map_or("", |(folder, _)| folder));
                        let rest = self.paths[*module].strip_prefix(folder).map(|rest| rest.trim_start_matches('/'));
                        to.is_none() || rest.and_then(|rest| rest.strip_prefix(name)).is_some_and(|rest| rest.starts_with(['.', '/']))
                    };
                    to = node(row.get(5)?).filter(below).or(to);
                }
                _ => {}
            }
            let name = match name {
                "default" => local,
                "" => "*",
                name => name,
            };
            let how = row.get::<_, Option<u8>>(7)?.unwrap_or(LOADED);
            // What a package's tests import is no import of the package.
            if let Some(to) = to.filter(|&to| to != from && (resolver != Resolver::Go || how == LOADED)) {
                each(from, to, name, how);
            }
        }
        // Only here is `export … from` not an import too.
        let mut rows = db.prepare_cached(&format!("SELECT file, from_file, CASE from_name WHEN 'default' THEN name ELSE from_name END, late FROM export WHERE {of} AND from_file IS NOT NULL"))?;
        let mut rows = rows.query([file])?;
        while let Some(row) = rows.next()? {
            if let (Some(&(from, Resolver::Oxc)), Some(&(to, _))) = (self.files.get(&row.get(0)?), self.files.get(&row.get(1)?))
                && from != to
            {
                each(from, to, row.get_ref(2)?.as_str_or_null()?.unwrap_or("*"), row.get::<_, Option<u8>>(3)?.unwrap_or(LOADED));
            }
        }
        Ok(())
    }
}

/// The nodes each node imports, in order. Only those of `edges` that `counts` lets through.
fn next(nodes: usize, edges: &[(usize, usize, u8)], counts: impl Fn(usize, u8) -> bool) -> Vec<Vec<usize>> {
    let mut next = vec![Vec::new(); nodes];
    edges.iter().filter(|(from, _, how)| counts(*from, *how)).for_each(|&(from, to, _)| next[from].push(to));
    next
}

/// Groups of two and more nodes that all reach each other (Tarjan's algorithm), without recursion: a chain of imports can be as long as the repository has files.
fn groups(next: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let (mut met, mut low, mut done) = (vec![usize::MAX; next.len()], vec![0; next.len()], vec![false; next.len()]);
    let (mut count, mut open, mut found) = (0, Vec::new(), Vec::new());
    for start in 0..next.len() {
        let mut path = if met[start] == usize::MAX { vec![(start, 0)] } else { continue };
        while let Some((node, at)) = path.last_mut() {
            let node = *node;
            if *at == 0 {
                (met[node], low[node]) = (count, count);
                count += 1;
                open.push(node);
            }
            *at += 1;
            if let Some(&to) = next[node].get(*at - 1) {
                if met[to] == usize::MAX {
                    path.push((to, 0));
                } else if !done[to] {
                    low[node] = low[node].min(met[to]);
                }
                continue;
            }
            path.pop();
            if let Some(&(above, _)) = path.last() {
                low[above] = low[above].min(low[node]);
            }
            if low[node] == met[node] {
                let first = open.iter().rposition(|&other| other == node).unwrap_or(0);
                let mut group = open.split_off(first);
                group.iter().for_each(|&node| done[node] = true);
                group.sort();
                found.extend(Some(group).filter(|group| group.len() > 1));
            }
        }
    }
    found.sort_by_key(|group| (std::cmp::Reverse(group.len()), group[0]));
    found
}

/// For each import inside `group` the shortest cycle it is part of, each once, shortest first. Each starts at its first node. `steps` is what may still be followed.
fn cycles(next: &[Vec<usize>], group: &[usize], steps: &mut usize) -> Vec<Vec<usize>> {
    let place: HashMap<usize, usize> = group.iter().enumerate().map(|(at, &node)| (node, at)).collect();
    let next: Vec<Vec<usize>> = group.iter().map(|&node| next[node].iter().filter_map(|to| place.get(to).copied()).collect()).collect();
    let mut found = BTreeSet::new();
    for start in 0..next.len() {
        // The shortest way from `start` to every other node, by the node before.
        let mut before = vec![usize::MAX; next.len()];
        let mut queue = VecDeque::from([start]);
        before[start] = start;
        while let Some(node) = queue.pop_front() {
            for &to in &next[node] {
                *steps = steps.saturating_sub(1);
                if to == start {
                    let mut cycle: Vec<usize> = std::iter::successors(Some(node), |&node| (node != start).then(|| before[node])).collect();
                    cycle.reverse();
                    let first = cycle.iter().enumerate().min_by_key(|(_, node)| **node).map_or(0, |(at, _)| at);
                    cycle.rotate_left(first);
                    found.insert((cycle.len(), cycle));
                } else if before[to] == usize::MAX {
                    before[to] = node;
                    queue.push_back(to);
                }
            }
        }
        if *steps == 0 {
            break;
        }
    }
    found.into_iter().map(|(_, cycle)| cycle.into_iter().map(|at| group[at]).collect()).collect()
}

/// The folder all of `paths` are in, with a `/` at its end. "" for the top.
fn folder<'a>(paths: impl Iterator<Item = &'a str>) -> &'a str {
    let common = |a: &'a str, b: &'a str| {
        let same = a.bytes().zip(b.bytes()).take_while(|(a, b)| a == b).count();
        &a[..a.as_bytes()[..same].iter().rposition(|&byte| byte == b'/').map_or(0, |at| at + 1)]
    };
    paths.reduce(common).unwrap_or_default()
}

/// The import cycles that go through the file or folder `within` (`.` for all). None if nothing indexed is there.
pub(crate) fn listing(db: &Connection, root: &Path, within: &str) -> rusqlite::Result<Option<List>> {
    let files: Vec<(i64, String)> = db.prepare_cached("SELECT id, path FROM file")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
    let nodes = Nodes::read(&files);
    let everything = matches!(within, "" | "." | "./");
    let asked: Vec<&(i64, String)> = files.iter().filter(|(_, path)| everything || path.strip_prefix(within.trim_end_matches('/')).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))).collect();
    if asked.is_empty() {
        return Ok(None);
    }
    let inside: HashSet<usize> = asked.iter().filter_map(|(id, _)| Some(nodes.files.get(id)?.0)).collect();

    let mut edges: Vec<(usize, usize, u8)> = Vec::new();
    nodes.imports(db, None, |from, to, _, how| edges.push((from, to, how)))?;
    // Of several imports of one file, the one that loads soonest.
    edges.sort_unstable_by_key(|&(from, to, how)| (from, to, std::cmp::Reverse(how)));
    edges.dedup_by_key(|edge| (edge.0, edge.1));
    // The project's settings decide about an import whose names are only types. They are read where it matters.
    let perhaps: HashSet<usize> = groups(&next(nodes.paths.len(), &edges, |_, how| how >= DROPPED)).into_iter().flatten().collect();
    let typescript = TypeScriptImports::new(root);
    let mut keeps: HashMap<usize, u8> = HashMap::new();
    for &(from, to, how) in &edges {
        if (DROPPED..LOADED).contains(&how) && perhaps.contains(&from) && perhaps.contains(&to) {
            keeps.entry(from).or_insert_with(|| typescript.keeps(&root.join(&nodes.paths[from])));
        }
    }
    let loads = |from: usize, how: u8| how >= keeps.get(&from).copied().unwrap_or(LOADED);
    let loaded = next(nodes.paths.len(), &edges, loads);
    let here = |groups: Vec<Vec<usize>>| groups.into_iter().filter(|group| group.iter().any(|node| inside.contains(node))).collect::<Vec<_>>();
    let (found, all) = (here(groups(&loaded)), here(groups(&next(nodes.paths.len(), &edges, |_, _| true))));

    let mut names: HashMap<usize, HashMap<usize, BTreeSet<String>>> = HashMap::new();
    let mut brings = |from: usize, to: usize| -> rusqlite::Result<String> {
        if let std::collections::hash_map::Entry::Vacant(entry) = names.entry(from) {
            let mut brought: HashMap<usize, BTreeSet<String>> = HashMap::new();
            for (id, _) in nodes.files.iter().filter(|(_, file)| file.0 == from) {
                nodes.imports(db, Some(*id), |_, to, name, how| {
                    if loads(from, how) {
                        brought.entry(to).or_default().insert(name.to_string());
                    }
                })?;
            }
            entry.insert(brought);
        }
        let brought: Vec<&str> = names[&from].get(&to).into_iter().flatten().map(String::as_str).collect();
        let more = brought.len().saturating_sub(NAMES);
        Ok(if more > 0 { format!("{}, {more} more", brought[..NAMES].join(", ")) } else { brought.join(", ") })
    };
    let (mut steps, mut listed, mut total) = (STEPS, Vec::new(), 0);
    for group in &found {
        let top = folder(group.iter().map(|&node| nodes.paths[node].as_str()));
        let short = |node: usize| &nodes.paths[node][top.len()..];
        let every = cycles(&loaded, group, &mut steps);
        let through: Vec<&Vec<usize>> = every.iter().filter(|cycle| cycle.iter().any(|node| inside.contains(node))).collect();
        total += through.len();
        let shown = if everything && through.len() > FEW + 1 { FEW } else { through.len() };
        let mut items = Vec::with_capacity(shown + 1);
        for cycle in &through[..shown] {
            let mut line = Vec::new();
            for (at, &from) in cycle.iter().enumerate() {
                line.push(format!("{} ({})", short(from), brings(from, cycle[(at + 1) % cycle.len()])?));
            }
            items.push(Item { text: line.join(" > "), quote: None });
        }
        let mut heading = format!("{} files{}{}", group.len(), if top.is_empty() { "" } else { " in " }, top);
        if shown < through.len() {
            // The import most of them share is the first place to look.
            let mut shared: HashMap<(usize, usize), usize> = HashMap::new();
            through.iter().for_each(|cycle| cycle.iter().enumerate().for_each(|(at, &from)| *shared.entry((from, cycle[(at + 1) % cycle.len()])).or_default() += 1));
            if let Some(((from, to), count)) = shared.into_iter().max_by_key(|&(edge, count)| (count, std::cmp::Reverse(edge))) {
                heading.push_str(&format!(": {count} of {} cycles go through {} ({}) > {}", through.len(), short(from), brings(from, to)?, short(to)));
            }
            items.push(Item { text: format!("{} more, with a file or folder of these as `file`", through.len() - shown), quote: None });
        }
        listed.push((heading, items));
    }

    let size = |groups: &[Vec<usize>]| (groups.len(), groups.iter().map(Vec::len).sum::<usize>());
    let place = if everything { String::new() } else { format!(" through {within}") };
    let least = if steps == 0 { "at least " } else { "" };
    let summary = match size(&found) {
        (0, _) => format!("no import cycles{place}"),
        (groups, files) => format!(
            "import cycles{place}: {least}{total}, in {groups} group{} of files that import each other, {files} files. `a (x) > b (y)`: a imports x from b, b imports y from a",
            if groups == 1 { "" } else { "s" }
        ),
    };
    let mut notes = Vec::new();
    if size(&all) != size(&found) {
        let (groups, files) = size(&all);
        notes.push(format!("not counted: imports of types only, or run later (inside a function, `import()`); with those {groups} group{}, {files} files", if groups == 1 { "" } else { "s" }));
    }
    let holds = |resolver: Resolver| asked.iter().any(|(id, _)| nodes.files.get(id).is_some_and(|file| file.1 == resolver));
    notes.extend(holds(Resolver::Java).then(|| "not seen: uses inside one Java package, which need no import".to_string()));
    notes.extend(holds(Resolver::Rust).then(|| "not seen: Rust paths written out without `use`".to_string()));
    let mut bare = db.prepare_cached("SELECT NOT EXISTS (SELECT 1 FROM import WHERE file = ?1 AND spec <> '') AND NOT EXISTS (SELECT 1 FROM export WHERE file = ?1)")?;
    let mut scripts = 0;
    for (id, _) in asked.iter().filter(|(_, path)| typescript::script(Path::new(path))) {
        scripts += usize::from(bare.query_row(params![id], |row| row.get::<_, bool>(0))?);
    }
    if scripts > 0 {
        notes.push(format!("`require()` is not read: {scripts} JavaScript files have no import or export"));
    }
    Ok(Some(List { summary, note: (!notes.is_empty()).then(|| notes.join("; ")), groups: listed }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_import_of_a_group_is_in_a_shortest_cycle_and_no_other_node_is_in_a_group() {
        let mut dice = 7u64;
        for round in 0..300 {
            let size = 2 + round % 7;
            let mut next = vec![Vec::new(); size];
            for from in 0..size {
                for to in (0..size).filter(|&to| to != from) {
                    dice = dice.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                    if dice >> 61 == 0 || round % 3 == 0 && dice >> 62 == 0 {
                        next[from].push(to);
                    }
                }
            }
            // The number of imports from one node to another, by trying every length.
            let far = |from: usize, to: usize| {
                let mut at = HashSet::from([from]);
                (1..=size).find(|_| {
                    at = at.iter().flat_map(|&node| next[node].iter().copied()).collect();
                    at.contains(&to)
                })
            };
            let groups = groups(&next);
            let of = |node: usize| groups.iter().position(|group| group.contains(&node));
            for node in 0..size {
                assert_eq!(of(node).is_some(), far(node, node).is_some(), "{next:?}: {node}");
                for other in (0..size).filter(|&other| other != node) {
                    assert_eq!(of(node).is_some() && of(node) == of(other), far(node, other).is_some() && far(other, node).is_some(), "{next:?}: {node} and {other}");
                }
            }
            for group in &groups {
                let found = cycles(&next, group, &mut usize::MAX.clone());
                let steps = |cycle: &[usize]| cycle.iter().enumerate().map(|(at, &from)| (from, cycle[(at + 1) % cycle.len()])).collect::<Vec<_>>();
                assert!(found.iter().all(|cycle| cycle[0] == *cycle.iter().min().unwrap() && steps(cycle).iter().all(|(from, to)| next[*from].contains(to))), "{next:?}: {found:?}");
                for (from, to) in group.iter().flat_map(|&from| next[from].iter().map(move |&to| (from, to))).filter(|(_, to)| group.contains(to)) {
                    let shortest = found.iter().filter(|cycle| steps(cycle).contains(&(from, to))).map(Vec::len).min();
                    assert_eq!(shortest, far(to, from).map(|length| length + 1), "{next:?}: {from} > {to} in {found:?}");
                }
            }
        }
    }

    #[test]
    fn the_folder_of_paths_ends_at_a_whole_name() {
        assert_eq!(folder(["a/bc/x.ts", "a/bd/y.ts"].into_iter()), "a/");
        assert_eq!(folder(["a/b/x.ts", "a/b/xy.ts"].into_iter()), "a/b/");
        assert_eq!(folder(["a.ts", "b/a.ts"].into_iter()), "");
        assert_eq!(folder(["가/나.ts", "가/너.ts"].into_iter()), "가/");
    }
}
