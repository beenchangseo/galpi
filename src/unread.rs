//! Files that use definitions but are not read: templates with scripts in them (`lang::is_unread`). Their calls are not among the callers, so an answer says which of these files name what was asked about.
//!
//! A name in such a file is the definition if the file imports it from where the definition can be imported. In Vue projects a framework may import by itself, so there a name that is used without being declared counts too.
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs,
    path::Path,
    thread,
};

use rusqlite::{Connection, params};
use serde_json::json;

use crate::{
    diff::some,
    lang::{self, Resolver},
    links::Callers,
    query::Found,
    uses::{self, Uses},
};

/// Fewest files worth a thread of their own.
const SHARE: usize = 50;
/// Files that only have a member's name, and maybe another's, are counted unless they are this few.
const FEW: usize = 5;

/// How another file gets at something.
#[derive(Default)]
struct Ways {
    /// The files it can be imported from, and by what name.
    doors: BTreeSet<(String, String)>,
    /// What it is called where a framework imports it. A default export mostly goes by its own name.
    names: Vec<String>,
}

/// How a definition would be written in another file.
#[derive(Default)]
pub(crate) struct Asked {
    itself: Ways,
    /// If it is reached through something else: its name, how to get at what its file exports, and whether it is a member, which any object may have.
    within: Option<(String, Ways, bool)>,
}

/// A name a file imports. `name` is `*` for a whole module and `(` for what `import()` gives.
#[derive(Debug, PartialEq)]
struct Import<'a> {
    name: &'a str,
    local: &'a str,
    spec: &'a str,
}

fn word(letter: char) -> bool {
    letter.is_alphanumeric() || matches!(letter, '_' | '$')
}

/// What is before and after each place where `name` is a word of its own.
fn places<'a>(text: &'a str, name: &str) -> impl Iterator<Item = (&'a str, &'a str)> {
    text.match_indices(name).map(move |(at, found)| (&text[..at], &text[at + found.len()..])).filter(|(before, after)| !before.ends_with(word) && !after.starts_with(word))
}

/// Whether `text` ends with one of these words.
fn ends(text: &str, words: &[&str]) -> bool {
    let text = text.trim_end();
    words.iter().any(|word| text.strip_suffix(word).is_some_and(|before| !before.ends_with(self::word)))
}

fn imports(text: &str) -> Vec<Import<'_>> {
    let mut found = Vec::new();
    for (_, after) in places(text, "import") {
        let Some((clause, rest)) = after.split_once(['\'', '"']) else { break };
        let spec = rest.split(['\'', '"']).next().unwrap_or("");
        if clause.trim() == "(" {
            found.push(Import { name: "(", local: "", spec });
        }
        // The word may be one of a text.
        let written = |clause: &&str| clause.chars().all(|letter| word(letter) || letter.is_whitespace() || "{},*".contains(letter)) && places(clause, "import").next().is_none();
        let Some(clause) = clause.trim_end().strip_suffix("from").filter(written) else { continue };
        // Before the bracket stands `plain, ` or `type `.
        let (whole, named) = clause.split_once('{').map_or((clause, ""), |(whole, named)| (whole.rsplit_once(',').map_or("", |(whole, _)| whole), named));
        for (part, alone) in whole.split(',').map(|part| (part, true)).chain(named.split([',', '}']).map(|part| (part, false))) {
            let words: Vec<&str> = part.split_whitespace().collect();
            // `type` may be a name as well: `{ type }`, `{ type as kind }`.
            found.extend(match words[usize::from(words.len() > 1 && words[0] == "type" && words[1] != "as")..] {
                [name, "as", local] => Some(Import { name, local, spec }),
                [local] => Some(Import { name: if alone { "default" } else { local }, local, spec }),
                _ => None,
            });
        }
    }
    found
}

/// What is before the bracket that is still open at the end of `text`, and that bracket.
fn opened(text: &str) -> Option<(&str, char)> {
    let mut within = 0;
    for (at, letter) in text.char_indices().rev() {
        match letter {
            ')' | ']' | '}' => within += 1,
            '(' | '[' | '{' if within == 0 => return Some((&text[..at], letter)),
            '(' | '[' | '{' => within -= 1,
            _ => {}
        }
    }
    None
}

/// What follows the bracket that closes one opened before `text`.
fn closed(text: &str) -> Option<&str> {
    let mut within = 0;
    for (at, letter) in text.char_indices() {
        match letter {
            '(' | '[' | '{' => within += 1,
            ')' | ']' | '}' if within == 0 => return Some(text[at + 1..].trim_start()),
            ')' | ']' | '}' => within -= 1,
            _ => {}
        }
    }
    None
}

/// Whether the text has `name` for something of its own: `const load`, `{ load }`, `load: () => void`, `(load) =>`, `load() {}`.
fn declares(text: &str, name: &str) -> bool {
    places(text, name).any(|(before, after)| {
        let after = after.trim_start();
        let method = after.strip_prefix('(').and_then(closed).is_some_and(|after| after.starts_with('{'));
        let inside = !after.starts_with('(')
            && match opened(before) {
                Some((outer, '{')) => !outer.ends_with('{') && before.trim_end().ends_with(['{', ',']),
                Some((outer, '[')) => ends(outer, &["const", "let", "var"]),
                Some(_) => closed(after).is_some_and(|after| after.starts_with("=>") || after.starts_with('{')),
                None => false,
            };
        method || inside || [":", "?:", "=>"].iter().any(|sign| after.starts_with(sign)) || ends(before.trim_end().trim_end_matches('*'), &["function", "const", "let", "var", "class", "interface", "type", "enum"])
    })
}

/// Whether `name` is called or a tag there, and nothing of the file's own.
fn bare(text: &str, name: &str) -> bool {
    let tag = |before: &str| before.strip_suffix('<').is_some_and(|before| !before.ends_with(word));
    // What has no name of its own goes by `default`, which is also what slots are called.
    name != "default" && places(text, name).any(|(before, after)| tag(before) || after.starts_with('(') && !before.trim_end().ends_with(['.', '@'])) && !declares(text, name)
}

/// The text without its styles: `translate(` and `.list` are no code there.
fn unstyled(text: &str) -> String {
    let mut parts = text.split("\n<style");
    parts.next().into_iter().chain(parts.map(|part| part.split_once("</style>").map_or(part, |(_, after)| after))).collect()
}

/// A path as import strings write it: without what they may leave out.
fn stem(path: &str) -> &str {
    let path = lang::of(path).and(path.rsplit_once('.')).map_or(path, |(before, _)| before);
    path.strip_suffix("index").filter(|folder| folder.is_empty() || folder.ends_with('/')).map_or(path, |folder| folder.trim_end_matches('/'))
}

/// The path a relative import string gives in the file `path`.
fn joined(path: &str, spec: &str) -> String {
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    for part in spec.split('/') {
        match part {
            "." | "" => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// Whether the import string `spec` leads from the file `path` to the file `door`. `known` are the files that are read and import it, each with where in the repository it led.
fn leads(path: &str, spec: &str, door: &str, known: &[(String, String)]) -> bool {
    if spec.starts_with('.') {
        return stem(&joined(path, spec)) == stem(door);
    }
    // One alias may mean another folder in each package.
    let near = |other: &str| path.split('/').zip(other.split('/')).take_while(|(one, other)| one == other).count();
    if let Some(nearest) = known.iter().map(|(from, _)| near(from)).max() {
        // A file that is gone has no ending there.
        return known.iter().any(|(from, to)| near(from) == nearest && stem(to) == stem(door));
    }
    // Nothing that is read says where it leads. An alias mostly is the end of a path: `@/utils/date`, `$lib/date`. One word alone is a package.
    let end = spec.trim_start_matches(['@', '~', '$', '#', '/']);
    (end != spec || end.contains('/')) && stem(door).strip_suffix(stem(end)).is_some_and(|before| before.is_empty() || before.ends_with('/'))
}

/// Whether there are such files, and definitions of `path` could be used in them.
fn used_there(db: &Connection, path: &str) -> rusqlite::Result<bool> {
    Ok(lang::of(path).is_some_and(|lang| lang.resolver == Resolver::Oxc) && !listed(db)?.is_empty())
}

fn listed(db: &Connection) -> rusqlite::Result<Vec<String>> {
    db.prepare_cached("SELECT j.value FROM meta m, json_each(m.value) j WHERE m.key = 'unread'")?.query_map([], |row| row.get(0))?.collect()
}

impl Ways {
    /// Adds what the file `id` exports, or only what of it is `local`.
    fn add(&mut self, db: &Connection, id: i64, local: Option<&str>) -> rusqlite::Result<()> {
        let mut exports = db.prepare_cached("SELECT name, CASE name WHEN 'default' THEN local ELSE name END FROM export WHERE file = ?1 AND from_name IS NULL AND local IS NOT NULL AND (?2 IS NULL OR local = ?2)")?;
        for row in exports.query_map(params![id, local], |row| Ok((row.get(0)?, row.get(1)?)))? {
            let (door, name) = row?;
            self.names.push(name);
            self.open(db, id, door)?;
        }
        Ok(())
    }

    /// Adds the file `id`, which exports it as `name`, and the files that export it from there.
    fn open(&mut self, db: &Connection, id: i64, name: String) -> rusqlite::Result<()> {
        let mut again = db.prepare_cached(
            "SELECT file, CASE name WHEN '*' THEN ?2 ELSE name END FROM export WHERE from_file = ?1 AND (from_name = ?2 OR name = '*' AND ?2 <> 'default')
             UNION SELECT e.file, e.name FROM import i CROSS JOIN export e ON e.file = i.file AND e.local = i.local AND e.from_name IS NULL WHERE i.def_file = ?1 AND i.def_name = ?2",
        )?;
        let mut path = db.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
        let mut next = vec![(id, name)];
        while let Some((id, name)) = next.pop() {
            if self.doors.insert((path.query_row([id], |row| row.get(0))?, name.clone())) {
                next.extend(again.query_map(params![id, name], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<Vec<(i64, String)>, _>>()?);
            }
        }
        Ok(())
    }
}

/// What one file says of one definition.
#[derive(Default)]
struct Seen {
    sure: bool,
    /// It uses the definition if one of these import strings leads to the file beside it.
    if_leads: Vec<(String, String)>,
    /// It is a member, and an object there has one of that name.
    member: bool,
}

impl Asked {
    /// The definitions `found` of one file, all named `name`. None if only their own file can name them, or if no file that is not read could use them.
    pub fn new(db: &Connection, callers: &mut Callers, name: &str, found: &[&Found]) -> rusqlite::Result<Option<Asked>> {
        if !used_there(db, &found[0].2)? {
            return Ok(None);
        }
        let (outer, inner): (Vec<&Found>, Vec<&Found>) = found.iter().partition(|row| row.4.is_none() && row.5.as_deref() != Some("local"));
        let mut itself = Ways::default();
        if !outer.is_empty() {
            itself.add(db, found[0].1, Some(name))?;
        }
        let member = inner.iter().any(|row| row.4.is_some());
        // A function of a scope leaves it only as a value (`return { load }`).
        let leaves = member || itself.doors.is_empty() && uses::of(db, name, found)?.as_ref().is_some_and(Uses::any_value);
        let mut within = None;
        if leaves {
            let mut ways = Ways::default();
            ways.add(db, found[0].1, None)?;
            within = Some((name.to_string(), ways, member));
        }
        // What stands for it is as good (`export const useUser = createSharedComposable(loadUser)`).
        for wrapper in callers.wrappers(Some(Resolver::Oxc), &found.iter().map(|row| row.0).collect::<Vec<_>>())? {
            itself.add(db, wrapper.file, Some(&wrapper.name))?;
        }
        Ok((!itself.doors.is_empty() || within.is_some()).then_some(Asked { itself, within }))
    }

    /// One that was in the file `path` and is no longer. `names` are what it was exported by, `file` is what is left of its file.
    pub fn gone(db: &Connection, path: &str, file: Option<i64>, name: &str, member: bool, names: &[String]) -> rusqlite::Result<Option<Asked>> {
        if !used_there(db, path)? {
            return Ok(None);
        }
        let (holder, own) = name.rsplit_once('.').unwrap_or(("", name));
        let was = |names: &[String]| -> rusqlite::Result<Ways> {
            let mut ways = Ways::default();
            for name in names {
                ways.names.push(if name == "default" { own.to_string() } else { name.clone() });
                match file {
                    Some(id) => ways.open(db, id, name.clone())?,
                    None => drop(ways.doors.insert((path.to_string(), name.clone()))),
                }
            }
            Ok(ways)
        };
        let mut within = None;
        if member {
            let mut ways = was(&[holder.to_string()])?;
            ways.add(db, file.unwrap_or_default(), None)?;
            within = Some((own.to_string(), ways, true));
        }
        Ok((!names.is_empty() || member).then_some(Asked { itself: was(names)?, within }))
    }

    /// What the file `path` says of it.
    fn seen(&self, path: &str, text: &str, imports: &[Import]) -> Seen {
        let mut seen = Seen::default();
        // Not a part of a path or of a longer word: `'./stores/list'`, `list-item`.
        let within = self.within.as_ref().filter(|(name, ..)| places(text, name).any(|(before, after)| !before.ends_with(['/', '-']) && !after.starts_with(['/', '-'])));
        for (ways, through) in [(&self.itself, false)].into_iter().chain(within.map(|(_, ways, _)| (ways, true))) {
            for (door, name) in &ways.doors {
                let used = |import: &&Import| match import.name {
                    "(" => through || name == "default" || places(text, name).next().is_some(),
                    "*" => through || places(text, name).any(|(before, _)| before.strip_suffix('.').is_some_and(|before| ends(before.trim_end_matches('?'), &[import.local]))),
                    other => other == name,
                };
                for import in imports.iter().filter(used) {
                    if !import.spec.starts_with('.') {
                        seen.if_leads.push((import.spec.to_string(), door.clone()));
                    } else if leads(path, import.spec, door, &[]) {
                        seen.sure = true;
                    }
                }
            }
            // In Svelte and Astro everything is imported.
            seen.sure |= path.ends_with(".vue") && ways.names.iter().any(|name| imports.iter().all(|import| import.local != name) && bare(text, name));
        }
        seen.member = within.is_some_and(|(name, _, member)| *member && places(text, name).any(|(before, _)| before.trim_end().ends_with('.') && !before.trim_end().ends_with("..")));
        seen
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
    if asked.iter().all(|asked| asked.is_empty()) {
        return Ok(asked.iter().map(|_| Naming::default()).collect());
    }
    let paths = listed(db)?;
    let threads = thread::available_parallelism().map_or(1, |cores| cores.get().min(8));
    let read = |path: &String| -> Vec<Vec<Seen>> {
        let text = unstyled(&String::from_utf8_lossy(&fs::read(root.join(path)).unwrap_or_default()));
        let imports = imports(&text);
        asked.iter().map(|asked| asked.iter().map(|asked| asked.seen(path, &text, &imports)).collect()).collect()
    };
    let found: Vec<Vec<Vec<Seen>>> = thread::scope(|scope| {
        let parts: Vec<_> = paths.chunks(paths.len().div_ceil(threads).max(SHARE)).map(|part| scope.spawn(move || part.iter().map(read).collect::<Vec<_>>())).collect();
        parts.into_iter().flat_map(|part| part.join().expect("reading does not panic")).collect()
    });
    let specs: HashSet<&str> = found.iter().flatten().flatten().filter(|seen| !seen.sure).flat_map(|seen| &seen.if_leads).map(|(spec, _)| spec.as_str()).collect();
    let mut known: HashMap<String, Vec<(String, String)>> = HashMap::new();
    if !specs.is_empty() {
        let mut rows = db.prepare_cached(
            "SELECT DISTINCT i.spec, f.path, COALESCE(t.path, i.other) FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target
              WHERE i.spec IN (SELECT value FROM json_each(?1)) AND COALESCE(i.target, i.other) IS NOT NULL",
        )?;
        for row in rows.query_map([json!(specs).to_string()], |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?))))? {
            let (spec, led): (String, _) = row?;
            known.entry(spec).or_default().push(led);
        }
    }
    let told = |path: &str, seen: &Seen| match seen.sure || seen.if_leads.iter().any(|(spec, door)| leads(path, spec, door, known.get(spec).map_or(&[], Vec::as_slice))) {
        true => Some(true),
        false => seen.member.then_some(false),
    };
    let which = |at: usize, sure: bool| {
        let told = &told;
        paths.iter().zip(&found).filter(move |(path, found)| found[at].iter().filter_map(|seen| told(path, seen)).max() == Some(sure)).map(|(path, _)| path.clone())
    };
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

/// The same of a property, whose name is all that is looked for.
pub(crate) fn of_name(db: &Connection, root: &Path, name: &str) -> rusqlite::Result<Option<String>> {
    let has = |path: &String| places(&unstyled(&String::from_utf8_lossy(&fs::read(root.join(path)).unwrap_or_default())), name).next().is_some();
    Ok(Naming { paths: listed(db)?.into_iter().filter(has).collect(), sure: 0 }.told(name, FEW))
}

/// The files that import something called `asked`, or from the package `asked`.
pub(crate) fn importing(db: &Connection, root: &Path, asked: &str) -> rusqlite::Result<Option<String>> {
    let does = |path: &String| {
        let text = String::from_utf8_lossy(&fs::read(root.join(path)).unwrap_or_default()).into_owned();
        text.contains(asked) && imports(&text).iter().any(|import| !import.spec.starts_with('.') && (import.name == asked || import.spec == asked || import.spec.strip_prefix(asked).is_some_and(|rest| rest.starts_with('/'))))
    };
    Ok(Naming { paths: listed(db)?.into_iter().filter(does).collect(), sure: 0 }.told(asked, FEW))
}

/// What to say of the definitions `found`, with at most `most` files.
pub(crate) fn note(db: &Connection, root: &Path, name: &str, found: &[&Found], most: usize) -> rusqlite::Result<Option<String>> {
    if !used_there(db, &found[0].2)? {
        return Ok(None);
    }
    let asked: Vec<Asked> = Asked::new(db, &mut Callers::new(db)?, name, found)?.into_iter().collect();
    Ok(naming(db, root, &[&asked])?[0].told(name, most))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imports_are_read_as_they_are_written() {
        let text = "// import nothing here
            import plain, { save, load as get, type Row, type as kind } from './a';
            import type { Item,\n } from \"@/b\";
            import type Kind from './c';
            import * as api from './d'
            import{importUsers}from'./e';
            import './style.css';
            <p title='x'>an import from the harbour of \"y\"</p>
            const { late } = await import('./f');";
        let found: Vec<String> = imports(text).iter().map(|import| format!("{} as {} from {}", import.name, import.local, import.spec)).collect();
        let want = [
            "default as plain from ./a",
            "save as save from ./a",
            "load as get from ./a",
            "Row as Row from ./a",
            "type as kind from ./a",
            "Item as Item from @/b",
            "default as Kind from ./c",
            "* as api from ./d",
            "importUsers as importUsers from ./e",
            "( as  from ./f",
        ];
        assert_eq!(found, want);
    }

    #[test]
    fn a_name_nobody_declares_is_one_a_framework_imports() {
        for text in ["load()", "x = !load()", "<load />", "<template><load>", "if (load()) { }", "f(load(1), 2)", "{{ load }} {{ load() }}", "const a = [load()]"] {
            assert!(bare(text, "load"), "{text}");
        }
        let own = [
            "function load() {}", "async function* load() {}", "const load = 1;", "class load {}", "const { load } = a();", "const { a, load: b } = c();", "let [one, load] = a();", "methods: { load(x) { return x; } }", "defineProps<{ load: () => void }>();",
            "defineProps<{ load?: () => void }>();", "a.map((one, load) => one);", "a.map(load => 1);", "function f(load) { }", "<List v-slot=\"{ load }\">",
        ];
        for text in own {
            assert!(!bare(&format!("{text} load() <load />"), "load"), "{text}");
        }
        for text in ["reload()", "$load()", "loadé()", "a.load()", "a?.\n load()", "{@load()}", "ref<load>()", "i < load", "load (all)", "load", ""] {
            assert!(!bare(text, "load"), "{text}");
        }
        assert_eq!(unstyled("<p/>\n<style scoped>\n.a { top: load(1); }\n</style>\n<i/>\n<style>"), "<p/>\n<i/>>");
    }

    #[test]
    fn an_import_string_leads_where_other_files_say_or_where_it_looks_like() {
        let known = [("a/src/x.ts".to_string(), "a/src/api".to_string()), ("b/src/x.ts".to_string(), "b/src/api.ts".to_string())];
        for (path, spec, door, known, want) in [
            ("src/pages/One.vue", "../api", "src/api.ts", &[][..], true),
            ("src/pages/One.vue", "../api.js", "src/api.ts", &[], true),
            ("src/pages/One.vue", "..", "src/index.tsx", &[], true),
            ("src/pages/One.vue", "./api", "src/api.ts", &[], false),
            ("One.vue", ".", "index.ts", &[], true),
            ("src/One.svelte", "./list.svelte", "src/list.svelte.ts", &[], true),
            ("src/One.svelte", "$lib/List.svelte", "src/lib/List.ts", &[], false),
            ("a/src/One.vue", "@/api", "a/src/api.ts", &known, true),
            ("a/src/One.vue", "@/api", "b/src/api.ts", &known, false),
            ("b/src/deep/One.vue", "@/api", "b/src/api.ts", &known, true),
            ("c/One.vue", "@/api", "c/src/api.ts", &[], true),
            ("c/One.vue", "$lib/api", "c/src/lib/api/index.ts", &[], true),
            ("c/One.vue", "/src/api", "src/api.ts", &[], true),
            ("c/One.vue", "@/api", "c/src/old-api.ts", &[], false),
            ("c/One.vue", "lodash/debounce", "c/src/debounce.ts", &[], false),
            ("c/One.vue", "~/api", "app/api/index.ts", &[], true),
            ("c/One.vue", "@sdk", "c/src/sdk/index.ts", &[], true),
            ("c/One.vue", "src/api", "c/src/api.ts", &[], true),
            ("c/One.vue", "~", "index.ts", &[], true),
            ("c/One.vue", "~", "c/index.ts", &[], false),
            ("c/One.vue", "path", "c/src/path.ts", &[], false),
            ("c/One.vue", "@mdi/js", "c/src/js/index.ts", &[], false),
        ] {
            assert_eq!(leads(path, spec, door, known), want, "{path} {spec} {door}");
        }
    }

    #[test]
    fn a_few_files_are_named_and_many_are_counted() {
        let told = |sure: usize, count: usize| Naming { paths: (0..count).map(|at| format!("{at}.vue")).collect(), sure }.told("load", 6).unwrap_or_default();
        assert_eq!((told(0, 0), told(0, 1)), (String::new(), "not read: 1 .vue file names load: 0.vue".to_string()));
        assert_eq!((told(0, 6), told(2, 6)), ("not read: 6 .vue files name load".to_string(), "not read: 6 .vue files name load: 0.vue, 1.vue, 4 more".to_string()));
        assert_eq!(told(9, 9), "not read: 9 .vue files name load: 0.vue, 1.vue, 2.vue, 3.vue, 4.vue, 5.vue, 3 more");
    }
}
