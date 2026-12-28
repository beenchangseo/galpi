//! The call graph one step at a time: what some calls reach (`reached_by`), and which calls reach some definitions (`Callers`).
//! Both read one list of link kinds (`kinds`), the links `find` answers as confirmed callers. Every question that follows calls goes through here, so a new kind of link is added once.
use std::collections::{BTreeSet, HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;

use crate::{
    extract::{SUPERCLASS, fits},
    index::{SPREADING, judge_some, waiting},
    lang::{self, Resolver},
    list::{Item, List},
    query::{
        Found, IMPORTED, IMPORTED_ONLY, MEMBER_TYPE, MEMBER_TYPE_ONLY, Of, STATIC_IMPORTED_ONLY, STATIC_IMPORTED_UNIQUE, THROUGH_HOLDER, THROUGH_MODULE, THROUGH_MODULE_ONLY, through_holder_only,
    },
    ts_types::Rules,
    uses::passed_on,
};

/// Longest `calls:` line of an answer about something else. Every answer pays for it, so what does not fit is only counted.
pub(crate) const SUMMARY: usize = 160;

/// One kind of link kept in tables other than `tied`.
struct Kind {
    /// The tables that lead from the definition s to the call c, and what must hold.
    tables: String,
    only: String,
    /// It goes by name and holder: definitions that share both (overloads) are linked alike.
    alike: bool,
}

/// The kinds of links calls of a language can have.
fn kinds(resolver: Option<Resolver>) -> Vec<Kind> {
    let mut kinds = vec![Kind { tables: "symbol s CROSS JOIN call c ON c.target = s.id".to_string(), only: "1".to_string(), alike: false }];
    for (joined, only) in [(IMPORTED, IMPORTED_ONLY), (THROUGH_MODULE, THROUGH_MODULE_ONLY)] {
        let mut exported = |which: &str| kinds.push(Kind { tables: format!("symbol s CROSS JOIN {joined}"), only: format!("e.file = s.file AND {which} AND {only}"), alike: true });
        exported("e.local = s.name AND s.binding = 'module'");
        if resolver == Some(Resolver::Rust) {
            exported("instr(e.local, '::') > 0 AND e.local = s.container || '::' || s.name AND s.binding = 'static'");
        }
    }
    kinds.push(Kind { tables: THROUGH_HOLDER.to_string(), only: through_holder_only(), alike: false });
    if resolver == Some(Resolver::Java) {
        kinds.push(Kind { tables: MEMBER_TYPE.to_string(), only: MEMBER_TYPE_ONLY.to_string(), alike: false });
    }
    kinds
}

/// Java's calls of statically imported methods: the import row that supplies s to the file of c.
const STATIC_IMPORTED: &str = "symbol s
    CROSS JOIN import i ON i.target = s.file AND i.spec LIKE 'static %' AND (i.name = s.name OR i.name = '*') AND substr(i.spec, -length('.' || s.container || '.' || i.name)) = '.' || s.container || '.' || i.name
    CROSS JOIN call c ON c.file = i.file AND c.name = s.name";

/// The same link from the definitions in the JSON list ?1, giving `shown` of s and c (`joined` adds tables to it).
/// Whether a call links depends on its file, name and argument count only, so that is decided once for each. An argument count two overloads of one class take links nothing, which is cheap to see first.
pub(crate) fn static_imported(shown: &str, joined: &str) -> String {
    let fits = |method: &str, arity: &str| format!("({method}.arity IS NULL OR {arity} IS NULL OR {method}.arity >= 0 AND {method}.arity = {arity} OR {method}.arity < 0 AND {arity} >= -{method}.arity - 1)");
    let (own, other) = (fits("s", "a.arity"), fits("o", "a.arity"));
    let supplied = STATIC_IMPORTED.split_once("CROSS JOIN").expect("the tables start at s").1;
    format!(
        "WITH method AS MATERIALIZED (SELECT s.* FROM json_each(?1) q CROSS JOIN symbol s WHERE s.id = q.value AND s.kind = 'method' AND s.binding IN ('static', 'shared')),
         given AS MATERIALIZED (SELECT DISTINCT c.name, c.arity FROM (SELECT DISTINCT name FROM method) n CROSS JOIN call c ON c.name = n.name WHERE c.free = 1 AND c.target IS NULL),
         alone AS MATERIALIZED (SELECT s.*, a.arity AS given FROM method s CROSS JOIN given a ON a.name = s.name
             WHERE {own} AND NOT EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.name = s.name AND o.container = s.container AND o.kind = 'method' AND o.id <> s.id AND {other})),
         place AS MATERIALIZED (SELECT DISTINCT s.id, c.file, c.name, c.arity FROM alone s CROSS JOIN {supplied} AND c.arity IS s.given WHERE c.free = 1 AND c.target IS NULL),
         ok AS MATERIALIZED (SELECT c.id, c.file, c.arity FROM place c CROSS JOIN symbol s ON s.id = c.id WHERE {STATIC_IMPORTED_UNIQUE})
         SELECT {shown} FROM ok m CROSS JOIN symbol s ON s.id = m.id CROSS JOIN call c ON c.file = m.file AND c.name = s.name AND c.arity IS m.arity {joined} WHERE c.free = 1 AND c.target IS NULL"
    )
}

/// The same link read from the call: the tables in reverse, and what joins them as conditions. CROSS JOIN keeps SQLite to that order; left to choose, it starts at every definition of a called name.
fn reversed(kind: Kind) -> (String, String) {
    let (mut names, mut conditions) = (Vec::new(), vec![kind.only]);
    for table in kind.tables.split("CROSS JOIN") {
        let (name, on) = table.split_once(" ON ").unwrap_or((table, "1"));
        names.insert(0, name.trim());
        conditions.push(format!("({})", on.trim()));
    }
    (names.join(" CROSS JOIN "), conditions.join(" AND "))
}

/// What calls of one file reach.
#[derive(Default)]
pub(crate) struct Linked {
    /// (definition, call). A call that names several definitions of one holder (overloads) gives each.
    pub found: Vec<(i64, i64)>,
    /// Names and lines of the calls through an object nothing settles: any definition of that name may be the one called.
    pub open: HashSet<(String, usize)>,
}

/// What the calls `calls` of one file reach.
pub(crate) fn reached_by(db: &Connection, file: i64, resolver: Option<Resolver>, calls: &[i64]) -> rusqlite::Result<Linked> {
    let Linked { mut found, mut open } = Linked::default();
    // Calls written alike link alike, and one function often repeats a call: only the first of each is looked up.
    let mut alike: HashMap<String, Vec<i64>> = HashMap::new();
    let mut written = db.prepare_cached("SELECT json_array(name, lexical, target, receiver, via, value IS NOT NULL, arity, free) FROM call WHERE id = ?1")?;
    for call in calls {
        alike.entry(written.query_row([call], |row| row.get(0))?).or_default().push(*call);
    }
    let first: HashMap<i64, &Vec<i64>> = alike.values().map(|calls| (calls[0], calls)).collect();
    let asked = json!(first.keys().collect::<Vec<_>>()).to_string();
    let mut kinds = kinds(resolver);
    if resolver == Some(Resolver::Java) {
        kinds.push(Kind { tables: STATIC_IMPORTED.to_string(), only: STATIC_IMPORTED_ONLY.to_string(), alike: false });
    }
    for (tables, only) in kinds.into_iter().map(reversed) {
        let mut links = db.prepare_cached(&format!("SELECT s.id, c.id FROM json_each(?1) q CROSS JOIN {tables} WHERE c.id = q.value AND {only}"))?;
        for link in links.query_map([&asked], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))? {
            let (symbol, call) = link?;
            found.extend(first[&call].iter().map(|call| (symbol, *call)));
        }
    }
    // Calls sorted out ahead. If this file waits to be sorted again, sort it here: the answer is the same.
    let mut members = db.prepare_cached("SELECT id FROM symbol WHERE file = ?1 AND name = ?2 AND COALESCE(container, '') = ?3")?;
    let mut settled: Vec<(i64, i64, String, String)> = Vec::new();
    if db.prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM stale WHERE file = ?1) OR {SPREADING}"))?.query_row([file], |row| row.get(0))? {
        let calls: HashSet<i64> = calls.iter().copied().collect();
        let mut line = db.prepare_cached("SELECT line FROM call WHERE id = ?1")?;
        for (name, _, call, to) in judge_some(db, std::iter::once(&file))? {
            match to {
                Of::Here(def, _, holder) if calls.contains(&call) => settled.push((call, def, name, holder)),
                Of::Here(..) | Of::Outside => {}
                Of::Open => {
                    open.insert((name, line.query_row([call], |row| row.get(0))?));
                }
            }
        }
    } else {
        let calls = json!(calls).to_string();
        let mut tied = db.prepare_cached("SELECT call, def, name, holder FROM tied WHERE file = ?1 AND call IN (SELECT value FROM json_each(?2))")?;
        settled = tied.query_map(params![file, calls], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect::<Result<_, _>>()?;
        let mut loose = db.prepare_cached(
            "SELECT l.name, c.line FROM (SELECT DISTINCT c.name FROM json_each(?2) q CROSS JOIN call c ON c.id = q.value) n CROSS JOIN loose l ON l.name = n.name AND l.file = ?1 CROSS JOIN call c ON c.id = l.call",
        )?;
        open = loose.query_map(params![file, calls], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
    }
    for (call, def, name, holder) in settled {
        for symbol in members.query_map(params![def, name, holder], |row| row.get(0))? {
            found.push((symbol?, call));
        }
    }
    Ok(Linked { found, open })
}

/// One call that reaches a definition.
pub(crate) struct Site {
    /// The definition reached.
    pub symbol: i64,
    pub file: i64,
    pub line: usize,
    pub call: i64,
    /// The definition the call is written in. None at the top level of the file.
    pub caller: Option<i64>,
}

/// At most this many files are sorted out on the spot for one question.
const ON_THE_SPOT: usize = 64;

/// What calls some definitions, asked level after level by a walk.
pub(crate) struct Callers<'a> {
    db: &'a Connection,
    /// Files whose calls through objects wait to be sorted out again: their stored rows are not read.
    waiting: BTreeSet<i64>,
    /// Those of them this walk has not met yet.
    unmet: BTreeSet<i64>,
    /// Those it met and left out, because `ON_THE_SPOT` others came first.
    pub unsorted: BTreeSet<i64>,
    /// What it sorted out itself: calls by the file, name and holder they reach, and (name, file) of those that stay unconfirmed.
    sorted: HashMap<(i64, String, String), Vec<i64>>,
    loose: Vec<(String, i64)>,
    /// Reads what values are made of. Made when first needed.
    rules: Option<Rules<'a>>,
}

/// A variable that stands for a definition: what a call makes of it (`export default observer(F)`, `const A = connect(a)(F)`), or another name of it. Who calls the variable runs the definition.
pub(crate) struct Wrapper {
    pub symbol: i64,
    /// The definition, or the variable that stands for it in turn.
    pub of: i64,
    pub file: i64,
    pub name: String,
    pub line: usize,
    /// Where the definition is named in what makes the variable.
    pub at: usize,
}

impl<'a> Callers<'a> {
    pub fn new(db: &'a Connection) -> rusqlite::Result<Self> {
        let waiting = waiting(db)?;
        Ok(Self { db, unmet: waiting.clone(), waiting, unsorted: BTreeSet::new(), sorted: HashMap::new(), loose: Vec::new(), rules: None })
    }

    /// The variables that stand for the definitions `symbols`, which are of one language, and those that stand for these. Only for TypeScript the index keeps what values variables have.
    pub fn wrappers(&mut self, resolver: Option<Resolver>, symbols: &[i64]) -> rusqlite::Result<Vec<Wrapper>> {
        let mut found: Vec<Wrapper> = Vec::new();
        if resolver != Some(Resolver::Oxc) {
            return Ok(found);
        }
        let mut variable = self.db.prepare_cached("SELECT id, line, end_line FROM symbol WHERE file = ?1 AND name = ?2 AND kind = 'variable' AND binding = 'module'")?;
        let mut asked = self.db.prepare_cached("SELECT file, name, kind, container FROM symbol WHERE id = ?1 AND (binding = 'module' OR binding = 'local' OR kind = 'class')")?;
        let (mut seen, mut next, mut unsure): (HashSet<i64>, Vec<i64>, Vec<i64>) = (symbols.iter().copied().collect(), Vec::new(), Vec::new());
        for &symbol in symbols {
            let Some((file, name, kind, container)) = asked.query_row([symbol], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, Option<String>>(3)?))).optional()? else { continue };
            match (kind.as_str(), container) {
                ("variable", None) if !self.rules.get_or_insert_with(|| Rules::new(self.db)).runs(file, &name)? => unsure.push(symbol),
                ("variable" | "function" | "class", None) => next.push(symbol),
                // One written where it is wrapped has no name to look for: `export default memo(function F() {})`.
                ("function" | "class", Some(holder)) => {
                    for row in variable.query_map(params![file, holder], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, usize>(1)?)))? {
                        let (wrapper, line) = row?;
                        if !seen.contains(&wrapper) && self.rules.get_or_insert_with(|| Rules::new(self.db)).written_in(file, &holder)?.contains(&symbol) {
                            seen.insert(wrapper);
                            next.push(wrapper);
                            found.push(Wrapper { symbol: wrapper, of: symbol, file, name: holder.clone(), line, at: line });
                        }
                    }
                }
                _ => {}
            }
        }
        // An object, a list or a plain value is passed on as well, but nothing calls it.
        if !unsure.is_empty() {
            let called: HashSet<i64> = self.of(resolver, &unsure)?.into_iter().map(|site| site.symbol).collect();
            next.extend(unsure.into_iter().filter(|symbol| called.contains(symbol)));
        }
        // Only variables whose value names the definition are read: a file may use a definition in many places, and hubs are used in thousands of files.
        let mut naming = self.db.prepare_cached("SELECT name FROM typing WHERE file = ?1 AND name > '' AND instr(text, ?2) > 0 AND (substr(text, 1, 1) = 'V' OR instr(text, char(13) || 'V') > 0)")?;
        while !next.is_empty() {
            let known = found.len();
            for (of, file, given, lines) in passed_on(self.db, &next)? {
                let written = given.rsplit_once('.').map_or_else(|| format!("N{given};"), |(whole, member)| format!(".{member};N{whole};"));
                let names = naming.query_map(params![file, written], |row| row.get(0))?.collect::<Result<Vec<String>, _>>()?;
                for name in names {
                    for row in variable.query_map(params![file, name], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, usize>(1)?, row.get::<_, usize>(2)?)))? {
                        let (symbol, line, end_line) = row?;
                        // Most values that name it only call it, somewhere in a function they hold.
                        let Some(&at) = lines.get(lines.partition_point(|at| *at < line)).filter(|at| **at <= end_line) else { continue };
                        if !seen.contains(&symbol) && self.rules.get_or_insert_with(|| Rules::new(self.db)).stands_for(file, &name, &given)? {
                            seen.insert(symbol);
                            found.push(Wrapper { symbol, of, file, name: name.clone(), line, at });
                        }
                    }
                }
            }
            next = found[known..].iter().map(|at| at.symbol).collect();
        }
        Ok(found)
    }

    /// Every confirmed call of the definitions, which are of one language. A call of several that share name and holder may be given for one of them only.
    pub fn of(&mut self, resolver: Option<Resolver>, definitions: &[i64]) -> rusqlite::Result<Vec<Site>> {
        let asked = json!(definitions).to_string();
        // One of each name and holder, for the links that go by them.
        let mut alike = self.db.prepare_cached("SELECT json_group_array(id) FROM (SELECT MIN(s.id) AS id FROM json_each(?1) q CROSS JOIN symbol s WHERE s.id = q.value GROUP BY s.file, s.name, s.container)")?;
        let first: String = alike.query_row([&asked], |row| row.get(0))?;
        let site = |row: &rusqlite::Row| Ok(Site { symbol: row.get(0)?, file: row.get(1)?, line: row.get(2)?, caller: row.get(3)?, call: row.get(4)? });
        let mut sites: Vec<Site> = Vec::new();
        for Kind { tables, only, alike } in kinds(resolver) {
            let mut links = self.db.prepare_cached(&format!("SELECT s.id, c.file, c.line, c.caller, c.id FROM json_each(?1) q CROSS JOIN {tables} WHERE s.id = q.value AND {only}"))?;
            for found in links.query_map([if alike { &first } else { &asked }], site)? {
                sites.push(found?);
            }
        }
        if resolver == Some(Resolver::Java) {
            for found in self.db.prepare_cached(&static_imported("s.id, c.file, c.line, c.caller, c.id", ""))?.query_map([&asked], site)? {
                sites.push(found?);
            }
        }
        let mut tied = self.db.prepare_cached(
            "SELECT s.id, c.file, c.line, c.caller, c.id FROM json_each(?1) q CROSS JOIN symbol s CROSS JOIN tied h ON h.def = s.file AND h.name = s.name AND h.holder = COALESCE(s.container, '')
                CROSS JOIN call c ON c.id = h.call WHERE s.id = q.value",
        )?;
        for found in tied.query_map([&first], site)? {
            sites.extend(Some(found?).filter(|site| !self.waiting.contains(&site.file)));
        }
        if self.waiting.is_empty() {
            return Ok(sites);
        }
        self.sort_out(&first)?;
        let mut about = self.db.prepare_cached("SELECT file, name, COALESCE(container, '') FROM symbol WHERE id = ?1")?;
        let mut place = self.db.prepare_cached("SELECT ?1, file, line, caller, id FROM call WHERE id = ?2")?;
        for symbol in serde_json::from_str::<Vec<i64>>(&first).expect("the list just made") {
            let definition = about.query_row([symbol], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            for call in self.sorted.get(&definition).into_iter().flatten() {
                sites.push(place.query_row([symbol, *call], site)?);
            }
        }
        Ok(sites)
    }

    /// Sorts out the files met for the first time: those that wait and call a name of the asked definitions, a name one is imported as, or the constructor of a superclass named like one (Java's `super(...)`); then those with calls by a name that may stand for any other (`call_by_other_name`).
    fn sort_out(&mut self, asked: &str) -> rusqlite::Result<()> {
        let mut calling = self.db.prepare_cached(&format!(
            "WITH RECURSIVE n(name) AS (SELECT s.name FROM json_each(?1) q CROSS JOIN symbol s WHERE s.id = q.value
                 UNION SELECT i.local FROM n CROSS JOIN import i INDEXED BY import_renamed ON i.name = n.name WHERE i.local <> i.name AND instr(i.local, '.') = 0 AND instr(i.local, ':') = 0)
             SELECT file FROM (
                 SELECT w.value AS file, 0 AS later FROM json_each(?2) w CROSS JOIN n CROSS JOIN call c ON c.file = w.value AND c.name = n.name
                 UNION ALL SELECT w.value, 0 FROM json_each(?2) w CROSS JOIN typed t ON t.file = w.value AND t.name = '' AND +t.rank = {SUPERCLASS} CROSS JOIN n ON t.type = n.name OR substr(t.type, -length(n.name) - 1) = '.' || n.name
                 UNION ALL SELECT w.value, 1 FROM json_each(?2) w CROSS JOIN call c INDEXED BY call_by_other_name ON c.file = w.value WHERE c.lexical = 1 AND c.receiver IS NOT NULL)
              GROUP BY file ORDER BY MIN(later), file",
        ))?;
        let met: Vec<i64> = calling.query_map([asked, &json!(self.unmet).to_string()], |row| row.get(0))?.collect::<Result<_, _>>()?;
        let sorted = self.waiting.len() - self.unmet.len() - self.unsorted.len();
        let (now, over) = met.split_at(met.len().min(ON_THE_SPOT - sorted));
        for (name, file, call, to) in judge_some(self.db, now.iter())? {
            match to {
                Of::Here(def, _, holder) => self.sorted.entry((def, name, holder)).or_default().push(call),
                Of::Open => self.loose.push((name, file)),
                Of::Outside => {}
            }
        }
        self.unsorted.extend(over);
        self.unmet.retain(|file| !met.contains(file));
        Ok(())
    }

    /// The names of definitions given to `of` that unconfirmed calls in the language of `path` have, with the number of calls. The name with the fewest definitions comes first: its calls are the likeliest to be of them.
    pub fn unconfirmed(&self, path: &str, definitions: &[i64]) -> rusqlite::Result<Vec<(String, usize)>> {
        let language = lang::of(path).map(|lang| lang.resolver);
        let same = language.map_or_else(|| "1".to_string(), |resolver| lang::sql_like("l.path", resolver));
        let mut path_of = self.db.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
        let mut here: HashMap<&str, usize> = HashMap::new();
        for (name, file) in &self.loose {
            if lang::of(&path_of.query_row([file], |row| row.get::<_, String>(0))?).map(|lang| lang.resolver) == language {
                *here.entry(name).or_default() += 1;
            }
        }
        let mut named = self.db.prepare_cached(&format!(
            "SELECT n.name, (SELECT COALESCE(SUM(l.n), 0) FROM loose_file l WHERE l.name = n.name AND {same} AND l.file NOT IN (SELECT value FROM json_each(?2))), (SELECT COUNT(*) FROM symbol o WHERE o.name = n.name)
               FROM (SELECT DISTINCT s.name FROM json_each(?1) q CROSS JOIN symbol s WHERE s.id = q.value AND s.binding <> 'local') n",
        ))?;
        let mut found: Vec<(usize, usize, String)> = Vec::new();
        for row in named.query_map([json!(definitions).to_string(), json!(self.waiting).to_string()], |row| Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?, row.get::<_, usize>(2)?)))? {
            let (name, stored, defined) = row?;
            let calls = stored + here.get(name.as_str()).copied().unwrap_or(0);
            if calls > 0 {
                found.push((defined, calls, name));
            }
        }
        found.sort();
        Ok(found.into_iter().map(|(_, calls, name)| (name, calls)).collect())
    }
}

/// One definition that calls reach. Same-named definitions of one holder in one file are one.
pub(crate) struct Reached {
    pub path: String,
    pub holder: Option<String>,
    pub name: String,
    pub kind: String,
    pub line: usize,
    pub end_line: usize,
    /// Lines of the calls.
    pub at: Vec<usize>,
}

/// What the calls written in definitions reach.
pub(crate) struct Calls {
    /// In the order the calls are written.
    pub confirmed: Vec<Reached>,
    /// Calls that may reach a definition of the same name, as (name, lines). Names no indexed file defines, and names and objects from outside the repository, are not here.
    pub unconfirmed: Vec<(String, Vec<usize>)>,
}

/// Everything the definitions `found` (of one file) call. A whole file is a definition of all its lines.
pub(crate) fn calls(db: &Connection, found: &[&Found]) -> rusqlite::Result<Calls> {
    let file = found[0].1;
    let resolver = lang::of(&found[0].2).map(|lang| lang.resolver);
    // None when a whole file is asked about.
    let name: Option<String> = db.prepare_cached("SELECT name FROM symbol WHERE id = ?1")?.query_row([found[0].0], |row| row.get(0)).optional()?;
    let (first, last) = (found.iter().map(|row| row.6).min(), found.iter().map(|row| row.7).max());
    let mut order: Vec<(i64, usize, String, Option<usize>, bool)> = Vec::new();
    // The rows of one file's calls were written together, so reading them in a row is several times faster than fetching each through the index.
    let mut calls = db.prepare_cached(
        "WITH own(first, last) AS (SELECT MIN(id), MAX(id) FROM call WHERE file = ?1)
         SELECT c.id, c.line, c.name, c.arity, c.caller, c.lexical = 0 AND c.target IS NULL FROM own CROSS JOIN call c ON c.id BETWEEN own.first AND own.last WHERE c.file = ?1 AND c.line BETWEEN ?2 AND ?3",
    )?;
    // A definition of one line can share it with others (minified code). There a call of another definition of that line is not its own.
    let mut other = db.prepare_cached("SELECT container FROM symbol WHERE id = ?1 AND line = end_line")?;
    let mut rows = calls.query(params![file, first, last])?;
    while let Some(row) = rows.next()? {
        let (line, caller): (usize, Option<i64>) = (row.get(1)?, row.get(4)?);
        let mut inside = false;
        for at in found.iter().filter(|at| (at.6..=at.7).contains(&line)) {
            inside |= at.6 < at.7 || caller == Some(at.0) || {
                let holder: Option<Option<String>> = other.query_row([caller], |row| row.get(0)).optional()?;
                holder.is_none_or(|holder| holder.is_some_and(|holder| holder.rsplit('.').next() == name.as_deref()))
            };
        }
        if inside {
            order.push((row.get(0)?, line, row.get(2)?, row.get(3)?, row.get(5)?));
        }
    }
    order.sort_by_key(|call| (call.1, call.0));
    let mut linked: HashMap<i64, Vec<i64>> = HashMap::new();
    let Linked { found: links, open } = reached_by(db, file, resolver, &order.iter().map(|call| call.0).collect::<Vec<_>>())?;
    for (symbol, call) in links {
        linked.entry(call).or_default().push(symbol);
    }
    let mut about = db.prepare_cached("SELECT f.path, s.container, s.name, s.kind, s.line, s.end_line, s.arity, s.params IS NOT NULL FROM symbol s JOIN file f ON f.id = s.file WHERE s.id = ?1")?;
    let mut confirmed: Vec<Reached> = Vec::new();
    let mut place: HashMap<(String, Option<String>, String), usize> = HashMap::new();
    let mut known: HashSet<(usize, &str)> = HashSet::new();
    for (id, line, name, given, _) in &order {
        let Some(symbols) = linked.get(id) else { continue };
        known.insert((*line, name));
        let mut reached: Vec<(Reached, bool)> = Vec::new();
        for symbol in symbols {
            reached.push(about.query_row([symbol], |row| {
                let fitting = !row.get::<_, bool>(7)? || fits(row.get(6)?, *given);
                Ok((Reached { path: row.get(0)?, holder: row.get(1)?, name: row.get(2)?, kind: row.get(3)?, line: row.get(4)?, end_line: row.get(5)?, at: vec![*line] }, fitting))
            })?);
        }
        // Of overloads the longest is shown, which is the one with a body; of a value and a type of one name, the value. Where overloads are told apart by argument count, one that fits.
        reached.sort_by_key(|(at, fitting)| (!*fitting, matches!(at.kind.as_str(), "interface" | "type"), std::cmp::Reverse(at.end_line - at.line), at.line));
        for (at, _) in reached {
            let key = (at.path.clone(), at.holder.clone(), at.name.clone());
            match place.get(&key) {
                Some(&seen) => {
                    if confirmed[seen].at.last() != Some(line) {
                        confirmed[seen].at.push(*line);
                    }
                }
                None => {
                    place.insert(key, confirmed.len());
                    confirmed.push(at);
                }
            }
        }
    }
    let same = lang::of(&found[0].2).map_or_else(|| "1".to_string(), |lang| lang::sql_like("f.path", lang.resolver));
    let mut named = db.prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM symbol s CROSS JOIN file f ON f.id = s.file WHERE s.name = ?1 AND s.binding IS NOT NULL AND {same})"))?;
    let mut outside = db.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM call c CROSS JOIN import i ON i.file = c.file AND i.spec <> '' AND i.target IS NULL AND i.other IS NULL AND i.def_file IS NULL
            AND (i.local = COALESCE(c.receiver, c.name) OR i.name = '*' AND i.local = '' AND (i.spec = c.receiver OR i.spec LIKE '%/' || c.receiver)) WHERE c.id = ?1)",
    )?;
    let mut unconfirmed: Vec<(String, Vec<usize>)> = Vec::new();
    for (id, line, name, _, judged) in &order {
        if known.contains(&(*line, name.as_str())) || *judged && !open.contains(&(name.clone(), *line)) {
            continue;
        }
        if let Some(seen) = unconfirmed.iter_mut().find(|seen| seen.0 == *name) {
            if seen.1.last() != Some(line) {
                seen.1.push(*line);
            }
            continue;
        }
        if named.query_row([name], |row| row.get(0))? && !outside.query_row([id], |row| row.get::<_, bool>(0))? {
            unconfirmed.push((name.clone(), vec![*line]));
        }
    }
    Ok(Calls { confirmed, unconfirmed })
}

/// `Owner.name` if the definition has a holder.
pub(crate) fn full(holder: Option<&str>, name: &str) -> String {
    holder.map_or_else(|| name.to_string(), |holder| format!("{holder}.{name}"))
}

/// The calls of the definitions in one line: where each confirmed target is, by file, and how many are left out. None if they call nothing an indexed file could define.
pub(crate) fn summary(db: &Connection, found: &[&Found]) -> rusqlite::Result<Option<String>> {
    let calls = calls(db, found)?;
    let own = found[0].2.as_str();
    // What another file defines comes first: the source of this file is at hand.
    let (line, shown) = in_a_line(own, SUMMARY, calls.confirmed.iter().filter(|at| at.path != own).chain(calls.confirmed.iter().filter(|at| at.path == own)));
    let left: Vec<String> = [(calls.confirmed.len() - shown, "more"), (calls.unconfirmed.len(), "unconfirmed")].iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
    Ok(Some([line, left.join(", ")].iter().filter(|part| !part.is_empty()).cloned().collect::<Vec<_>>().join("; ")).filter(|line| !line.is_empty()))
}

/// Definitions in one line, by file, and how many of them it holds: the first always, others while they fit in `most` characters. `own` is the file asked about.
pub(crate) fn in_a_line<'a>(own: &str, most: usize, reached: impl Iterator<Item = &'a Reached>) -> (String, usize) {
    let (mut line, mut shown) = (String::new(), 0);
    'files: for (path, reached) in by_file(reached) {
        let mut last = None;
        for one in reached {
            let head = match last {
                None => format!("{}{}", if line.is_empty() { "" } else { "; " }, if path == own { "here" } else { path }),
                Some(_) => ",".to_string(),
            };
            // `.name` is another member of the holder written before it.
            let name = match &one.holder {
                Some(_) if last == Some(one.holder.as_ref()) => format!(".{}", one.name),
                holder => full(holder.as_deref(), &one.name),
            };
            let item = format!("{head} {name}:{}", one.line);
            if shown > 0 && line.chars().count() + item.chars().count() > most {
                break 'files;
            }
            line.push_str(&item);
            shown += 1;
            last = Some(one.holder.as_ref());
        }
    }
    (line, shown)
}

/// Definitions grouped by file, in the order the files first come.
fn by_file<'a>(reached: impl Iterator<Item = &'a Reached>) -> Vec<(&'a str, Vec<&'a Reached>)> {
    let mut files: Vec<(&str, Vec<&Reached>)> = Vec::new();
    for at in reached {
        match files.iter_mut().find(|file| file.0 == at.path) {
            Some(file) => file.1.push(at),
            None => files.push((&at.path, vec![at])),
        }
    }
    files
}

/// Everything the definitions call: each confirmed target by file with its first line, then the names that could not be settled.
pub(crate) fn listing(db: &Connection, found: &[&Found]) -> rusqlite::Result<List> {
    let calls = calls(db, found)?;
    let mut groups: Vec<(String, Vec<Item>)> = by_file(calls.confirmed.iter())
        .into_iter()
        .map(|(path, reached)| {
            let item = |at: &&Reached| Item { text: format!("{}-{} {}", at.line, at.end_line, full(at.holder.as_deref(), &at.name)), quote: Some((at.path.clone(), at.line, at.name.clone())) };
            (path.to_string(), reached.iter().map(item).collect())
        })
        .collect();
    let same = lang::of(&found[0].2).map_or_else(|| "1".to_string(), |lang| lang::sql_like("f.path", lang.resolver));
    let mut named = db.prepare_cached(&format!("SELECT COUNT(*) FROM symbol s JOIN file f ON f.id = s.file WHERE s.name = ?1 AND s.binding IS NOT NULL AND {same}"))?;
    let mut unknown = Vec::new();
    for (name, lines) in &calls.unconfirmed {
        let count: usize = named.query_row([name], |row| row.get(0))?;
        let lines: Vec<String> = lines.iter().map(usize::to_string).collect();
        unknown.push(Item { text: format!("{name} at {} ({count} definition{})", lines.join(", "), if count == 1 { "" } else { "s" }), quote: None });
    }
    if !unknown.is_empty() {
        groups.push(("unconfirmed: which of the definitions of that name is called is not known".to_string(), unknown));
    }
    Ok(List { summary: format!("calls: {} confirmed, {} unconfirmed", calls.confirmed.len(), calls.unconfirmed.len()), note: None, groups })
}
