//! Follows calls outwards from a definition, one level after the other: what reaches it through other definitions, and which tests do.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    sync::LazyLock,
};

use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    diff::{count, some},
    hierarchy::Kin,
    lang::{self, Resolver},
    links::{Callers, full},
    list::{Item, List},
    query::Found,
};

/// A walk goes no further out once it has found this many callers. The nearest are found first, and an answer is seldom read further.
const MOST: usize = 1000;
/// The same for the line about tests in an answer that asks for no walk.
pub(crate) const FEW: usize = 200;
/// The same for a walk that looks for one definition: its answer is short however far that is.
const FAR: usize = 5000;
/// Calls named per test file: enough to find them, the file is what gets run.
const PLACES: usize = 4;
/// Callers per line of a file with many.
const PER_LINE: usize = 8;
/// Names given whose unconfirmed calls were not followed.
const NAMES: usize = 5;

/// A caller found by a walk: a definition, or the top level of a file.
pub(crate) struct Step {
    pub path: String,
    /// `Owner.name`. None at the top level of a file.
    pub name: Option<String>,
    /// Lines of the calls that made the walk come here.
    pub lines: Vec<usize>,
    /// What those calls call. None if that is the one definition asked about.
    pub to: Option<String>,
    /// The definition their first call reaches, and the step that is part of.
    reaches: i64,
    next: Option<usize>,
    /// How many calls away the definition asked about is.
    pub depth: usize,
    pub test: bool,
    /// Its first call is of a method that this one implements or overrides, and may run this one.
    over: Option<i64>,
    /// Some way from here only has calls that run what they name.
    sure: bool,
}

pub(crate) struct Walk {
    /// Nearest first, then by path and line.
    pub steps: Vec<Step>,
    /// It ended at `MOST` with callers left to follow. What is no further than the last step is complete.
    pub stopped: bool,
    /// The last step is a definition it was to reach, or `wrapped` is.
    reached: bool,
    /// It was to reach what the last step implements or overrides.
    stands: bool,
    /// A variable it was to reach, which stands for the last step or, without steps, for the definition the walk began at.
    wrapped: Option<i64>,
    /// Variables whose callers were asked for as they stand for a definition (`links::Wrapper`), with that definition.
    /// Each is asked for once, after what it stands for, so this has no circles even where two variables are made of each other.
    wrappers: HashMap<i64, i64>,
    /// Methods it followed the callers of because another one, given by it, implements or overrides them.
    over: HashMap<i64, i64>,
    /// Files whose calls through objects wait to be sorted out again and were left out.
    pub unsorted: usize,
    /// Names whose unconfirmed calls may be of something on the way, with how many. Those with the fewest definitions come first: their calls are the likeliest.
    pub unconfirmed: Vec<(String, usize)>,
    /// Ancestors outside the index of the methods asked about: calls through them are not seen.
    pub outside: BTreeSet<String>,
}

/// A definition calls are written in, and all the definitions whose callers run them, by the name they are called by.
struct Around {
    name: String,
    holder: Option<String>,
    symbols: Vec<(i64, String)>,
    /// The first of them that is not local.
    named: i64,
    /// Methods it implements or overrides, whose calls may run it, with which of `symbols` does.
    over: Vec<(i64, String, i64)>,
}

/// A local function runs as part of the function around it, and a constructor when its class is called: their callers count too.
/// Definitions of one name and holder in one file (overloads) are one.
fn around(db: &Connection, kin: &mut Kin, file: i64, symbol: i64) -> rusqlite::Result<Around> {
    let mut found = itself(db, file, symbol)?;
    for (symbol, _) in &found.symbols {
        for (over, name) in kin.over(*symbol)? {
            if found.over.iter().all(|known| known.0 != over) {
                found.over.push((over, name, *symbol));
            }
        }
    }
    Ok(found)
}

fn itself(db: &Connection, file: i64, symbol: i64) -> rusqlite::Result<Around> {
    let mut about = db.prepare_cached("SELECT name, kind, container, binding, line, end_line FROM symbol WHERE id = ?1")?;
    let mut alike = db.prepare_cached("SELECT id FROM symbol WHERE file = ?1 AND name = ?2 AND container IS ?3 AND binding <> 'local'")?;
    let mut outer = db.prepare_cached("SELECT id FROM symbol WHERE file = ?1 AND name = ?2 AND line <= ?3 AND end_line >= ?4 AND id <> ?5 ORDER BY line DESC, end_line LIMIT 1")?;
    type Row = (String, String, Option<String>, Option<String>, usize, usize);
    let mut read = |id: i64| about.query_row([id], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)));
    let mut row: Row = read(symbol)?;
    let mut found = Around { name: full(row.2.as_deref(), &row.0), holder: row.2.clone(), symbols: Vec::new(), named: symbol, over: Vec::new() };
    let mut at = symbol;
    let mut local = true;
    loop {
        let (name, kind, holder, binding, line, end_line) = &row;
        let called = full(holder.as_deref(), name);
        found.symbols.push((at, called.clone()));
        let inner = binding.as_deref().is_none_or(|binding| binding == "local");
        if local {
            (found.named, local) = (at, inner);
        }
        if !inner {
            for other in alike.query_map(params![file, name, holder], |row| row.get(0))? {
                found.symbols.push((other?, called.clone()));
            }
            if kind != "constructor" && name != lang::PYTHON_CONSTRUCTOR {
                return Ok(found);
            }
        }
        let Some(last) = holder.as_deref().and_then(|holder| holder.rsplit('.').next()) else { return Ok(found) };
        let Some(next) = outer.query_row(params![file, last, line, end_line, at], |row| row.get(0)).optional()? else { return Ok(found) };
        (at, row) = (next, read(next)?);
    }
}

/// The definition that `row` is part of: itself unless it is local.
pub(crate) fn named(db: &Connection, row: &Found) -> rusqlite::Result<i64> {
    if row.5.as_deref().is_some_and(|binding| binding != "local") { Ok(row.0) } else { Ok(itself(db, row.1, row.0)?.named) }
}

/// The direct callers of one definition, each with its first call and whether it is a test, and the number of unconfirmed calls of its name. Calls outside of definitions are one for each line.
/// One that only calls a variable that stands for the definition says so (`> default`).
pub(crate) fn direct(callers: &mut Callers, db: &Connection, row: &Found) -> rusqlite::Result<(Vec<(String, bool)>, usize)> {
    let mut path_of = db.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
    let mut about = db.prepare_cached("SELECT name, container FROM symbol WHERE id = ?1")?;
    let resolver = lang::of(&row.2).map(|lang| lang.resolver);
    let start = itself(db, row.1, row.0)?;
    let mut symbols: Vec<i64> = start.symbols.iter().map(|symbol| symbol.0).collect::<BTreeSet<_>>().into_iter().collect();
    let wrappers = callers.wrappers(resolver, &symbols)?;
    symbols.extend(wrappers.iter().map(|wrapper| wrapper.symbol));
    let through = |symbol: i64| wrappers.iter().find(|wrapper| wrapper.symbol == symbol).map_or(String::new(), |wrapper| format!(" > {}", wrapper.name));
    let mut calls: BTreeMap<(String, Option<String>, usize), (String, usize, bool)> = BTreeMap::new();
    for site in callers.of(resolver, &symbols)? {
        let holder: Option<(String, Option<String>)> = site.caller.map(|caller| about.query_row([caller], |row| Ok((row.get(0)?, row.get(1)?)))).transpose()?;
        let name = holder.as_ref().map(|(name, holder)| full(holder.as_deref(), name));
        if site.file == row.1 && name.as_ref() == Some(&start.name) {
            continue;
        }
        let path: String = path_of.query_row([site.file], |row| row.get(0))?;
        let test = is_test(&path, holder.and_then(|holder| holder.1).as_deref());
        let apart = if name.is_some() { 0 } else { site.line };
        let through = through(site.symbol);
        let first = calls.entry((path, name, apart)).or_insert_with(|| (through.clone(), site.line, test));
        // A call of the definition itself goes before one through a variable.
        if (through.is_empty(), std::cmp::Reverse(site.line)) > (first.0.is_empty(), std::cmp::Reverse(first.1)) {
            (first.0, first.1) = (through, site.line);
        }
    }
    let unconfirmed = callers.unconfirmed(&row.2, &[start.named])?.iter().map(|name| name.1).sum();
    Ok((calls.into_iter().map(|((path, name, _), (through, line, test))| (name.map_or_else(|| format!("{path}:{line}{through}"), |name| format!("{path} {name}:{line}{through}")), test)).collect(), unconfirmed))
}

/// Where to end a walk before there is nothing left to follow.
enum Until<'a> {
    /// At `MOST` callers.
    Most,
    /// At the first distance a test is found at, or `FEW` callers: what an answer about something else can wait for.
    Test,
    /// At a caller that is one of these definitions or inside one, or `FAR` callers.
    Reaches(&'a HashSet<i64>),
}

/// Everything that reaches the definitions `found` through confirmed calls. Callers in the files `inside` are part of what is asked about.
pub(crate) fn callers(db: &Connection, found: &[&Found], inside: &HashSet<i64>) -> rusqlite::Result<Walk> {
    let mut callers = Callers::new(db)?;
    let mut kin = Kin::new(db);
    let (mut walk, definitions) = follow(&mut callers, &mut kin, db, found, inside, Until::Most)?;
    walk.outside = kin.outside(found)?;
    let mut languages = Vec::new();
    for row in found {
        let language = lang::of(&row.2).map(|lang| lang.resolver);
        if !languages.contains(&language) {
            languages.push(language);
            walk.unconfirmed.extend(callers.unconfirmed(&row.2, &definitions)?);
        }
    }
    Ok(walk)
}

/// Where the nearest tests are, in one line, if none calls the definitions directly: a direct one is among the callers.
pub(crate) fn nearest_tests(db: &Connection, kin: &mut Kin, found: &[&Found]) -> rusqlite::Result<Option<String>> {
    let (walk, _) = follow(&mut Callers::new(db)?, kin, db, found, &HashSet::new(), Until::Test)?;
    let files: BTreeSet<&str> = walk.steps.iter().filter(|step| step.test).map(|step| step.path.as_str()).collect();
    let (Some(first), Some(last)) = (files.first(), walk.steps.last()) else { return Ok(None) };
    let more = if files.len() > 1 { format!(", {} more", files.len() - 1) } else { String::new() };
    let may = if walk.steps.iter().any(|step| step.test && step.sure) { "" } else { MAY };
    Ok((last.depth > 1).then(|| format!("{first}{more} ({} calls away{may})", last.depth)))
}

/// The walk from the definitions `found`, and every definition whose callers it asked for. If it ends at one it was to reach, that is the last step.
fn follow(callers: &mut Callers, kin: &mut Kin, db: &Connection, found: &[&Found], inside: &HashSet<i64>, until: Until) -> rusqlite::Result<(Walk, Vec<i64>)> {
    let mut path_of = db.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
    let mut paths: HashMap<i64, String> = HashMap::new();
    let mut arounds: HashMap<i64, Around> = HashMap::new();
    let mut walk = Walk { steps: Vec::new(), stopped: false, reached: false, stands: false, wrapped: None, wrappers: HashMap::new(), over: HashMap::new(), unsorted: 0, unconfirmed: Vec::new(), outside: BTreeSet::new() };
    let mut place: HashMap<(i64, Option<String>), usize> = HashMap::new();
    // Definitions whose callers have been or will be asked for, with their names and the step they are part of. No name for the one asked about.
    let mut asked: HashMap<i64, (Option<String>, Option<usize>)> = HashMap::new();
    // Calls are looked up a language at a time.
    let mut level: Vec<(Option<Resolver>, Vec<i64>)> = Vec::new();
    let add = |level: &mut Vec<(Option<Resolver>, Vec<i64>)>, path: &str, symbol: i64| {
        let resolver = lang::of(path).map(|lang| lang.resolver);
        match level.iter_mut().find(|part| part.0 == resolver) {
            Some(part) => part.1.push(symbol),
            None => level.push((resolver, vec![symbol])),
        }
    };
    let mut own: HashSet<(i64, String)> = HashSet::new();
    let starts = found.iter().map(|row| around(db, kin, row.1, row.0)).collect::<rusqlite::Result<Vec<_>>>()?;
    let several = starts.iter().any(|start| start.name != starts[0].name);
    for (row, start) in found.iter().zip(starts) {
        for (symbol, name) in start.symbols {
            if !asked.contains_key(&symbol) || walk.over.remove(&symbol).is_some() {
                asked.insert(symbol, ((several || name != start.name).then_some(name), None));
                add(&mut level, &row.2, symbol);
            }
        }
        for (symbol, name, by) in start.over {
            if !asked.contains_key(&symbol) {
                asked.insert(symbol, (Some(name), None));
                walk.over.insert(symbol, by);
                add(&mut level, &row.2, symbol);
            }
        }
        own.insert((row.1, start.name));
    }
    // Calls that run what they name, as the step they are in and the step they lead to.
    let mut sure: Vec<(usize, Option<usize>)> = Vec::new();
    let mut depth = 0;
    while !level.is_empty() {
        let (most, there) = match until {
            Until::Most => (MOST, false),
            Until::Test => (FEW, walk.steps.iter().any(|step| step.test)),
            Until::Reaches(_) => (FAR, false),
        };
        walk.stopped = !there && walk.steps.len() >= most;
        if there || walk.stopped {
            break;
        }
        depth += 1;
        let mut sites = Vec::new();
        for (resolver, mut definitions) in std::mem::take(&mut level) {
            // The callers of a variable that stands for one of them (`memo(F)`) run it too.
            for wrapper in callers.wrappers(resolver, &definitions)? {
                if asked.contains_key(&wrapper.symbol) {
                    continue;
                }
                let part = asked[&wrapper.of].1;
                asked.insert(wrapper.symbol, (Some(wrapper.name), part));
                walk.wrappers.insert(wrapper.symbol, wrapper.of);
                if matches!(&until, Until::Reaches(wanted) if wanted.contains(&wrapper.symbol)) {
                    walk.steps.truncate(part.map_or(0, |at| at + 1));
                    (walk.reached, walk.wrapped) = (true, Some(wrapper.symbol));
                    return Ok((walk, asked.into_keys().collect()));
                }
                definitions.push(wrapper.symbol);
            }
            sites.extend(callers.of(resolver, &definitions)?);
        }
        for site in &sites {
            if !paths.contains_key(&site.file) {
                paths.insert(site.file, path_of.query_row([site.file], |row| row.get(0))?);
            }
        }
        sites.sort_by(|a, b| (&paths[&a.file], a.line, a.symbol).cmp(&(&paths[&b.file], b.line, b.symbol)));
        for site in sites {
            // `super.f()` runs the method it names.
            if walk.over.contains_key(&site.symbol) && !kin.open(&site)? {
                continue;
            }
            let path = &paths[&site.file];
            let around = match site.caller {
                Some(caller) => {
                    if !arounds.contains_key(&caller) {
                        arounds.insert(caller, around(db, kin, site.file, caller)?);
                    }
                    arounds.get(&caller)
                }
                None => None,
            };
            let name = around.map(|around| around.name.clone());
            // A definition that calls itself is not another caller.
            if inside.contains(&site.file) || name.as_ref().is_some_and(|name| own.contains(&(site.file, name.clone()))) {
                continue;
            }
            let (to, next) = &asked[&site.symbol];
            let over = walk.over.get(&site.symbol).copied();
            let at = match place.get(&(site.file, name.clone())) {
                Some(&at) => {
                    let step = &mut walk.steps[at];
                    if step.depth == depth && step.to == *to && step.lines.last() != Some(&site.line) {
                        step.lines.push(site.line);
                    }
                    at
                }
                None => {
                    let test = is_test(path, around.and_then(|around| around.holder.as_deref()));
                    place.insert((site.file, name.clone()), walk.steps.len());
                    walk.steps.push(Step { path: path.clone(), name, lines: vec![site.line], to: to.clone(), reaches: site.symbol, next: *next, depth, test, over, sure: false });
                    walk.steps.len() - 1
                }
            };
            sure.extend(over.is_none().then_some((at, *next)));
            let Some(around) = around else { continue };
            for (symbol, name, by) in around.symbols.iter().map(|(symbol, name)| (symbol, name, None)).chain(around.over.iter().map(|(symbol, name, by)| (symbol, name, Some(*by)))) {
                if matches!(until, Until::Reaches(wanted) if wanted.contains(symbol)) {
                    walk.steps.truncate(at + 1);
                    walk.reached = true;
                    walk.stands = by.is_some();
                    if by.is_some() {
                        let step = &mut walk.steps[at];
                        step.name = step.name.take().map(|own| format!("{own} (may run for {name})"));
                    }
                    return Ok((walk, asked.into_keys().collect()));
                }
                // A method asked for because another overrides it is asked for again when it is met itself: then `super.f()` counts.
                if !asked.contains_key(symbol) || by.is_none() && walk.over.remove(symbol).is_some() {
                    asked.insert(*symbol, (Some(name.clone()), Some(at)));
                    walk.over.extend(by.map(|by| (*symbol, by)));
                    add(&mut level, path, *symbol);
                }
            }
        }
    }
    sure.sort_unstable_by_key(|(_, to)| *to);
    let mut next = vec![None];
    while let Some(to) = next.pop() {
        for (at, _) in sure[sure.partition_point(|(_, of)| *of < to)..].iter().take_while(|(_, of)| *of == to) {
            if !std::mem::replace(&mut walk.steps[*at].sure, true) {
                next.push(Some(*at));
            }
        }
    }
    walk.unsorted = callers.unsorted.len();
    Ok((walk, asked.into_keys().collect()))
}

/// The shortest way from the definitions `from` to the definitions `to` over confirmed calls, a line per call. A type stands for everything in it. `ends` are the names asked with.
pub(crate) fn way(db: &Connection, from: Vec<Found>, to: Vec<Found>, ends: (&str, &str)) -> rusqlite::Result<List> {
    let (mut callers, mut kin) = (Callers::new(db)?, Kin::new(db));
    let (from, to) = (with_members(db, from)?, with_members(db, to)?);
    let mut search = |from: &[Found], to: &[Found]| -> rusqlite::Result<Walk> {
        let wanted = from.iter().map(|row| row.0).collect();
        let (mut walk, definitions) = follow(&mut callers, &mut kin, db, &to.iter().collect::<Vec<_>>(), &HashSet::new(), Until::Reaches(&wanted))?;
        if !walk.reached {
            walk.unconfirmed = callers.unconfirmed(&to[0].2, &definitions)?;
        }
        Ok(walk)
    };
    let there = search(&from, &to)?;
    if there.reached {
        let (count, items) = there.last_way(db)?;
        return Ok(List { summary: format!("path: {} {} {} in {}", ends.0, there.reaches(), ends.1, calls(count)), note: None, groups: vec![(String::new(), items)] });
    }
    let (note, back) = (there.note(), search(&to, &from)?);
    if back.reached {
        let (count, items) = back.last_way(db)?;
        let summary = format!("path: no confirmed calls lead from {} to {}; {} {} {} in {}", ends.0, ends.1, ends.1, back.reaches(), ends.0, calls(count));
        return Ok(List { summary, note, groups: vec![(String::new(), items)] });
    }
    Ok(List { summary: format!("path: no confirmed calls lead from {} to {} or back", ends.0, ends.1), note, groups: Vec::new() })
}

fn calls(count: usize) -> String {
    format!("{count} call{}", if count == 1 { "" } else { "s" })
}

/// The definitions and, for types, what is defined in them.
fn with_members(db: &Connection, found: Vec<Found>) -> rusqlite::Result<Vec<Found>> {
    let inside = |files: &str| {
        format!(
            "SELECT s.id, f.id, f.path, s.kind, s.container, s.binding, s.line, s.end_line, f.hash FROM (SELECT t.*, COALESCE(container || '.', '') || name AS own FROM symbol t WHERE id = ?1) t CROSS JOIN file g ON g.id = t.file
               CROSS JOIN file f ON {files} CROSS JOIN symbol s ON s.file = f.id AND (s.container = t.own OR substr(s.container, 1, length(t.own) + 1) = t.own || '.')"
        )
    };
    let mut own_file = db.prepare_cached(&inside("f.id = g.id"))?;
    // Go defines the methods of a type in any file of its folder.
    let mut own_folder = db.prepare_cached(&inside("rtrim(f.path, replace(f.path, '/', '')) = rtrim(g.path, replace(g.path, '/', ''))"))?;
    let mut all = Vec::new();
    for row in found {
        if !matches!(row.3.as_str(), "function" | "method" | "constructor" | "variable") {
            let inside = if lang::of(&row.2).is_some_and(|lang| lang.resolver == Resolver::Go) { &mut own_folder } else { &mut own_file };
            for member in inside.query_map([row.0], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?)))? {
                all.push(member?);
            }
        }
        all.push(row);
    }
    Ok(all)
}

/// Files that import a definition, or what holds it.
pub(crate) struct Importing {
    /// What they import: the outermost holder of the definition or itself, or its file if that exports neither.
    pub what: String,
    pub paths: Vec<String>,
}

/// Which files import the definitions `found` (of one file). A file may use a definition in a way that is no call, or by a call that could not be settled.
pub(crate) fn importing(db: &Connection, found: &[&Found], name: &str) -> rusqlite::Result<Importing> {
    let mut by_name = db.prepare_cached(
        "SELECT DISTINCT f.path FROM export e CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name CROSS JOIN file f ON f.id = i.file WHERE e.file = ?1 AND e.local = ?2 AND e.from_name IS NULL AND i.file <> ?1 ORDER BY f.path",
    )?;
    let outermost: BTreeSet<&str> = found.iter().map(|row| row.4.as_deref().map_or(name, |holder| holder.split(['.', ':']).next().unwrap_or(holder))).collect();
    let mut paths = BTreeSet::new();
    let mut exported = db.prepare_cached("SELECT EXISTS (SELECT 1 FROM export WHERE file = ?1 AND local = ?2)")?;
    let mut any = false;
    for outer in &outermost {
        any |= exported.query_row(params![found[0].1, outer], |row| row.get::<_, bool>(0))?;
        for path in by_name.query_map(params![found[0].1, outer], |row| row.get::<_, String>(0))? {
            paths.insert(path?);
        }
    }
    if any {
        return Ok(Importing { what: outermost.into_iter().collect::<Vec<_>>().join(", "), paths: paths.into_iter().collect() });
    }
    // It may still be part of what an expression exports (`export default memo(f)`), or be reached through the whole module. What imports only other definitions of the file is left out.
    let mut whole = db.prepare_cached(
        "SELECT DISTINCT f.path FROM import i CROSS JOIN file f ON f.id = i.file
          WHERE i.target = ?1 AND i.file <> ?1 AND (i.def_file IS NULL OR i.def_file = ?1 AND NOT EXISTS (SELECT 1 FROM export e CROSS JOIN symbol s ON s.file = e.file AND s.name = e.local WHERE e.file = ?1 AND e.name = i.def_name AND e.name <> 'default'))
          ORDER BY f.path",
    )?;
    let paths = whole.query_map([found[0].1], |row| row.get(0))?.collect::<Result<_, _>>()?;
    Ok(Importing { what: found[0].2.clone(), paths })
}

impl Importing {
    /// Adds those that no step is in as a last group, only tests or only others, and says how many.
    fn beyond(self, steps: &[&Step], tests: bool, groups: &mut Vec<(String, Vec<Item>)>) -> String {
        let known: HashSet<&str> = steps.iter().map(|step| step.path.as_str()).collect();
        let others: Vec<Item> = self.paths.into_iter().filter(|path| is_test(path, None) == tests && !known.contains(path.as_str())).map(|text| Item { text, quote: None }).collect();
        if others.is_empty() {
            return String::new();
        }
        let more = format!("; {} more import {}", others.len(), self.what);
        groups.push((format!("import {}, no call found", self.what), others));
        more
    }
}

/// Added to a distance when the way there goes through a method that another one implements or overrides.
const MAY: &str = ", may run it";

impl Walk {
    /// How the last step reaches the definition the walk began at.
    fn reaches(&self) -> &'static str {
        let (mut at, mut may) = (self.steps.last(), self.stands);
        while let Some(step) = at {
            may |= step.over.is_some();
            at = step.next.map(|next| &self.steps[next]);
        }
        if may { "may reach" } else { "reaches" }
    }

    /// The calls from the last step to the definition the walk began at, in the order they run, and that definition, after how many calls they are. What stands for the definition a call reaches has a line of its own.
    fn last_way(&self, db: &Connection) -> rusqlite::Result<(usize, Vec<Item>)> {
        let mut about = db.prepare_cached("SELECT f.path, s.line, s.end_line, s.kind, s.container, s.name FROM symbol s JOIN file f ON f.id = s.file WHERE s.id = ?1")?;
        type Row = (String, usize, usize, String, Option<String>, String);
        let mut read = |symbol: i64| -> rusqlite::Result<Row> { about.query_row([symbol], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?))) };
        let (mut count, mut items, mut at) = (0, Vec::new(), self.steps.last());
        let (mut reached, mut ran) = (self.wrapped, None);
        loop {
            if let Some(mut symbol) = reached {
                let mut row = read(symbol)?;
                while let Some(&of) = self.wrappers.get(&symbol) {
                    let (path, line, .., name) = row;
                    items.push(Item { text: format!("{path}:{line} {name}"), quote: Some((path, line, String::new())) });
                    symbol = of;
                    row = read(symbol)?;
                }
                if at.is_none() {
                    // A call of a method that another one implements or overrides goes on in that one.
                    let (path, line, end_line, kind, holder, name) = ran.map_or(Ok(row), &mut read)?;
                    items.push(Item { text: format!("{path}:{line}-{end_line} {kind} {}", full(holder.as_deref(), &name)), quote: None });
                }
            }
            let Some(step) = at else { return Ok((count, items)) };
            count += 1;
            // A variable may go by another name where it is called (`default`).
            let called = if self.wrappers.contains_key(&step.reaches) { String::new() } else { read(step.reaches)?.5 };
            let through = step.to.as_ref().filter(|_| step.over.is_some()).map(|to| format!(" through {to}")).unwrap_or_default();
            items.push(Item { text: format!("{}:{} {}{through}", step.path, step.lines[0], step.name.as_deref().unwrap_or("-")), quote: Some((step.path.clone(), step.lines[0], called)) });
            (reached, ran, at) = (Some(step.reaches), step.over, step.next.map(|next| &self.steps[next]));
        }
    }

    /// Those of its steps that are `test` or not: the sure ones first, then the nearest. Also what to say of how many are not sure.
    fn split(&self, test: bool) -> (Vec<&Step>, String) {
        let (mut shown, may): (Vec<&Step>, Vec<&Step>) = self.steps.iter().filter(|step| step.test == test).partition(|step| step.sure);
        let known: HashSet<&str> = shown.iter().map(|step| step.path.as_str()).collect();
        // Tests are counted by file.
        let count = if test { may.iter().map(|step| step.path.as_str()).filter(|path| !known.contains(path)).collect::<HashSet<_>>().len() } else { may.len() };
        shown.extend(may);
        (shown, if count > 0 { format!("; {count} of them only through an interface or base class: may run it") } else { String::new() })
    }

    /// Callers outside of tests, nearest first, then the files that only import the definition.
    pub fn impact(&self, importing: Importing) -> List {
        let (shown, may) = self.split(false);
        let direct = shown.iter().filter(|step| step.depth == 1).count();
        let files = |test: bool| self.steps.iter().filter(|step| step.test == test).map(|step| &step.path).collect::<HashSet<_>>().len();
        let mut groups = Self::by_distance(&shown, None);
        let more = importing.beyond(&shown, false, &mut groups);
        List { summary: format!("impact: {direct} direct and {} indirect callers in {}, and {}{may}{more}", shown.len() - direct, count(files(false), "file"), count(files(true), "test file")), note: self.note(), groups }
    }

    /// Test files that reach the definition, each at its shortest distance, then those that only import it.
    /// `changed` are files that are part of what is asked about: tests among them are to be run too.
    pub fn tests(&self, importing: Importing, changed: &BTreeSet<String>) -> List {
        let (shown, may) = self.split(true);
        let mut nearest: HashMap<&str, (bool, usize)> = HashMap::new();
        let shown: Vec<&Step> = shown.into_iter().filter(|step| *nearest.entry(&step.path).or_insert((step.sure, step.depth)) == (step.sure, step.depth)).collect();
        let mut groups = Self::by_distance(&shown, Some(PLACES));
        let mut more = importing.beyond(&shown, true, &mut groups);
        let own: Vec<Item> = changed.iter().filter(|path| is_test(path, None) && !nearest.contains_key(path.as_str())).map(|path| Item { text: path.clone(), quote: None }).collect();
        if !own.is_empty() {
            more = format!("; {} more changed{more}", own.len());
            groups.insert(0, ("changed".to_string(), own));
        }
        List { summary: format!("tests: reached by calls from {}{may}{more}", count(nearest.len(), "file")), note: self.note(), groups }
    }

    /// Why there may be more than was found.
    fn note(&self) -> Option<String> {
        let mut left = Vec::new();
        if self.stopped {
            let depth = self.steps.last().map_or(0, |step| step.depth);
            left.push(format!("callers further than {depth} call{} away", if depth == 1 { "" } else { "s" }));
        }
        if self.unsorted > 0 {
            left.push(format!("calls through objects in {} files that wait to be sorted out after an edit", self.unsorted));
        }
        if !self.unconfirmed.is_empty() {
            let named: Vec<String> = self.unconfirmed.iter().take(NAMES).map(|(name, calls)| format!("{name} ({calls})")).collect();
            let more = if self.unconfirmed.len() > NAMES { format!(", {} more names", self.unconfirmed.len() - NAMES) } else { String::new() };
            left.push(format!("unconfirmed calls of {}{more}", named.join(", ")));
        }
        if !self.outside.is_empty() {
            left.push(format!("calls through {}, not in the index", some(&self.outside.iter().cloned().collect::<Vec<_>>(), NAMES)));
        }
        (!left.is_empty()).then(|| format!("not followed: {}", left.join("; ")))
    }

    /// A line per file under how far it is: `path name:line, name:line > what they call; ...`. With `most`, further places of a file are only counted.
    fn by_distance(steps: &[&Step], most: Option<usize>) -> Vec<(String, Vec<Item>)> {
        let mut groups: Vec<(String, Vec<Item>)> = Vec::new();
        for level in steps.chunk_by(|a, b| (a.sure, a.depth) == (b.sure, b.depth)) {
            let mut items = Vec::new();
            for file in level.chunk_by(|a, b| a.path == b.path) {
                let mut places: Vec<(Option<&str>, String)> = Vec::new();
                for step in file {
                    let to = step.to.as_deref();
                    match &step.name {
                        Some(name) => places.push((to, format!("{name}:{}", step.lines[0]))),
                        None => places.extend(step.lines.iter().map(|line| (to, line.to_string()))),
                    }
                }
                // Those that call the same thing stand together.
                let order: Vec<Option<&str>> = places.iter().map(|place| place.0).collect();
                places.sort_by_key(|place| order.iter().position(|to| *to == place.0));
                let (count, shown) = (places.len(), most.unwrap_or(usize::MAX));
                for (at, line) in places.chunks(most.unwrap_or(PER_LINE)).enumerate().take(shown.min(count).div_ceil(most.unwrap_or(PER_LINE))) {
                    let calls: Vec<String> = line
                        .chunk_by(|a, b| a.0 == b.0)
                        .map(|run| {
                            let names: Vec<&str> = run.iter().map(|place| place.1.as_str()).collect();
                            let to = run[0].0.map(|to| format!(" > {to}")).unwrap_or_default();
                            format!("{}{to}", names.join(", "))
                        })
                        .collect();
                    let more = if at == 0 && count > shown { format!("; {} more", count - shown) } else { String::new() };
                    items.push(Item { text: format!("{} {}{more}", file[0].path, calls.join("; ")), quote: None });
                }
            }
            let may = if level[0].sure { "" } else { MAY };
            groups.push((if level[0].depth == 1 { format!("directly{may}") } else { format!("{} calls away{may}", level[0].depth) }, items));
        }
        groups
    }
}

/// Whether the file, or the module `holder` in it, holds tests.
pub(crate) fn is_test(path: &str, holder: Option<&str>) -> bool {
    static PATTERNS: LazyLock<Vec<(&str, Option<&str>)>> =
        LazyLock::new(|| include_str!("../rules/tests.txt").lines().filter(|line| !line.is_empty() && !line.starts_with('#')).map(|line| line.split_once("::").map_or((line, None), |(file, module)| (file, Some(module)))).collect());
    fn like(pattern: &str, text: &str) -> bool {
        let Some((start, rest)) = pattern.split_once('*') else { return pattern == text };
        let Some(mut text) = text.strip_prefix(start) else { return false };
        let (middle, end) = rest.rsplit_once('*').unwrap_or(("", rest));
        for piece in middle.split('*') {
            let Some(at) = text.find(piece) else { return false };
            text = &text[at + piece.len()..];
        }
        text.ends_with(end)
    }
    PATTERNS.iter().any(|(file, module)| {
        let mut parts = path.rsplit('/');
        file.rsplit('/').all(|pattern| parts.next().is_some_and(|part| like(pattern, part))) && module.is_none_or(|module| holder.is_some_and(|holder| holder.split(['.', ':']).any(|part| part == module)))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_files_are_told_by_the_names_their_runners_look_for() {
        let tests = ["a/b.test.ts", "b.spec.tsx", "e2e/cats.e2e-spec.ts", "__tests__/util.js", "pkg/test/app.js", "tests/test_a.py", "a/tests.py", "x_test.go", "src/FooTest.java", "tests/all.rs"];
        for path in tests {
            assert!(is_test(path, None), "{path}");
        }
        for path in ["src/test.ts", "a/latest.ts", "src/testing.py", "test/helper.ts", "contest.go", "src/Contest.java", "src/tests/mod/all.rs", "src/lib.rs"] {
            assert!(!is_test(path, None), "{path}");
        }
        assert!(is_test("src/lib.rs", Some("inner::tests")) && !is_test("src/lib.rs", Some("tester")) && !is_test("a.ts", Some("tests")));
    }
}
