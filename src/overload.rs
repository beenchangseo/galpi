//! Java: among same-named methods that fit a call's argument count, choose by the arguments' types.
//!
//! JLS 15.12.2: of the methods a call can reach, the applicable ones are found in three phases, strict (identity, widening primitive, widening reference),
//! loose (boxing and unboxing too) and variable arity; the first phase with an applicable method decides, and of its applicable methods the most specific one is chosen.
//! Every relation here is true, false or unknown. When an unknown one could change the answer, no method is chosen.
//! - Argument types come from the call (`call.args`, as `Call::args` in extract.rs reads them), parameter types from the methods (`symbol.accepts`).
//!   Names are resolved in the file that wrote them: a type that file declares, its import rows (single-type imports, the same package), else java.lang for the names `lang::JAVA_LANG` lists.
//! - A type in the repository is a subtype of what its ancestors (`typed` rows) reach. A type outside the repository is never a subtype of one in it.
//!   Of types outside the repository only java.lang's final classes are known (`lang::JAVA_FINAL`). Two other outside types are related only when they are the same qualified name.
//! - Type arguments: a parameter whose type arguments are kept (not all wildcards or type variables) takes only an argument of the same written type, or a raw one.
//! - A method the caller cannot access is not a candidate: private outside its top-level class, package access outside its package. Protected outside the package is unknown.
//! - A candidate that no phase can apply is out. If one candidate is left, it is chosen, as the argument count alone chooses when one method fits.
use std::cell::RefCell;
use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, params};

use crate::extract::fits;
use crate::lang::{JAVA_BOXES, JAVA_FINAL, JAVA_LANG, JAVA_LANG_INTERFACES, JAVA_LANG_SUPER, JAVA_STATICS_EMPTY};

/// A call's argument types and where it is.
pub(crate) struct Args {
    pub file: i64,
    pub line: usize,
    pub types: String,
    /// When choosing among methods on a class chain (`inherited`), the type that chain started from.
    /// Used for protected access checks (JLS 6.6.2): when `origin` is an enclosing type of the call, protected methods on its chain are accessible outside their package.
    pub origin: Option<(i64, String)>,
}

const PRIMITIVES: [&str; 8] = ["byte", "short", "char", "int", "long", "float", "double", "boolean"];
const TYPES: &str = "('class', 'interface', 'enum', 'record', 'annotation')";

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Base {
    Primitive(&'static str),
    Null,
    /// A lambda expression or method reference (`_func`): converts only to a functional interface (JLS 15.27.3, 15.13.2), never to a primitive, array, or class.
    Functional,
    /// A type in the repository: (file, name).
    Repo(i64, String),
    /// A type outside the repository, by qualified name.
    Outside(String),
    /// A type outside the repository brought in by an unresolved star import (exact package unknown, simple name known).
    OutsideUnknown(String),
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
struct Type {
    base: Base,
    dims: usize,
    /// Type arguments kept as written ("" when there are none or they were dropped).
    args: String,
    /// A parameter type whose erasure only is known (`^` from `erased` in extract.rs): an argument it rules out is ruled out, one it accepts is unknown.
    open: bool,
}

/// JLS 5.1.2 widening primitive conversion, which is also primitive subtyping (JLS 4.10.1).
pub(crate) fn widens(from: &str, to: &str) -> bool {
    let wider: &[&str] = match from {
        "byte" => &["short", "int", "long", "float", "double"],
        "short" | "char" => &["int", "long", "float", "double"],
        "int" => &["long", "float", "double"],
        "long" => &["float", "double"],
        "float" => &["double"],
        _ => &[],
    };
    from == to || wider.contains(&to)
}

fn and(all: impl IntoIterator<Item = Option<bool>>) -> Option<bool> {
    let mut known = Some(true);
    for one in all {
        match one {
            Some(false) => return Some(false),
            None => known = None,
            Some(true) => {}
        }
    }
    known
}

struct Types<'a> {
    db: &'a Connection,
    known: Known,
}

/// What `Types` has read. It depends only on the symbol, export, import and typed rows, which do not change while calls are judged,
/// so it is kept from one `choose` to the next on the same thread until `forget` (at the start of each `through_type` in query.rs).
#[derive(Default)]
struct Known {
    read: HashMap<(i64, String), Option<Type>>,
    /// (repository types reached, outside types reached, every ancestor was read)
    above: HashMap<(i64, String), (Vec<(i64, String)>, Vec<String>, bool)>,
    qualified: HashMap<String, Option<Base>>,
    /// Package name → its files, read once: `export` has no index by package.
    packages: Option<HashMap<String, Vec<i64>>>,
    /// Whether any type in the repository has this simple name.
    anywhere: HashMap<String, bool>,
    /// Whether every type named `(file, name)` in the repository is non-interface (class, enum, record, annotation).
    non_interface: HashMap<(i64, String), bool>,
    /// Whether `file` has at least one unresolved non-static star import (`import p.*;`).
    outside_star: HashMap<i64, bool>,
    /// Ordered call IDs per file (for resolving `@<ordinal>` argument call references without ROWID dependence).
    file_calls: HashMap<i64, Vec<i64>>,
    /// What a simple name written in a file means (`simple`).
    simple: HashMap<(i64, String), Option<Base>>,
    /// Resolved value type per call ID (`@<ordinal>` argument calls, and the calls whose values those are made on).
    call_type: HashMap<i64, Option<Type>>,
}

thread_local! {
    static KNOWN: RefCell<Known> = RefCell::default();
    /// How many call values are being read one inside another on this thread (`call_value`). Choosing a call's method reads its own arguments' values in a fresh `Types`,
    /// so the depth is kept here rather than in `Known`.
    static DEPTH: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Calls nest only inside each other's arguments and objects, so no code reaches this depth; the limit guards against a cycle.
const DEEPEST: usize = 64;

/// The repository type `(file, name)` of the value that call `call` in `file` makes (`Types::call_value`), then of each field of `field` read on it (`f().x.g()`).
/// None when it is not known, or is not a repository type.
pub(crate) fn value_type(db: &Connection, file: i64, call: i64, field: Option<&str>) -> rusqlite::Result<Option<(i64, String)>> {
    let mut types = Types { db, known: KNOWN.with(RefCell::take) };
    let found = types.call_value(file, call).and_then(|of| match (of, field) {
        (Some(Type { base: Base::Repo(at, name), dims: 0, .. }), None) => Ok(Some((at, name))),
        (Some(Type { base: Base::Repo(at, name), dims: 0, .. }), Some(path)) => types.field_path(at, name, path),
        _ => Ok(None),
    });
    KNOWN.with(|known| known.replace(types.known));
    found
}

/// Every package of the repository with its files.
pub(crate) fn packages(db: &Connection) -> rusqlite::Result<HashMap<String, Vec<i64>>> {
    let mut found: HashMap<String, Vec<i64>> = HashMap::new();
    for row in db.prepare_cached("SELECT local, file FROM export WHERE name = '' AND local IS NOT NULL")?.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))? {
        let (package, file): (String, i64) = row?;
        found.entry(package).or_default().push(file);
    }
    Ok(found)
}

/// The files among `among` that declare top-level type `name`.
pub(crate) fn declaring(db: &Connection, among: &[i64], name: &str) -> rusqlite::Result<Vec<i64>> {
    // From the name: few files declare one type, a package may have hundreds.
    let mut found: Vec<i64> = db
        .prepare_cached(&format!("SELECT e.file FROM symbol s CROSS JOIN export e ON e.file = s.file AND e.name = s.name AND e.from_name IS NULL WHERE s.name = ?1 AND s.kind IN {TYPES} GROUP BY e.rowid"))?
        .query_map([name], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    found.retain(|file| among.contains(file));
    Ok(found)
}

/// Drops what earlier `choose` calls on this thread read. Call before judging against rows that may have changed.
pub(crate) fn forget() {
    KNOWN.with(|known| known.take());
}

impl Types<'_> {
    /// The type a name written in `file` means. None when unknown.
    fn read(&mut self, file: i64, written: &str) -> rusqlite::Result<Option<Type>> {
        let key = (file, written.to_string());
        if let Some(known) = self.known.read.get(&key) {
            return Ok(known.clone());
        }
        let found = self.resolve(file, written)?;
        self.known.read.insert(key, found.clone());
        Ok(found)
    }

    fn resolve(&mut self, file: i64, written: &str) -> rusqlite::Result<Option<Type>> {
        if let Some(rest) = written.strip_prefix('@') {
            let Ok(ord) = rest.parse::<usize>() else { return Ok(None) };
            return self.call_return(file, ord);
        }
        if let Some(rest) = written.strip_prefix('&') {
            let Some((holder, field)) = rest.split_once('.') else { return Ok(None) };
            let Some(Base::Repo(tfile, tname)) = self.simple(file, holder)? else { return Ok(None) };
            let ftypes: Vec<String> = self
                .db
                .prepare_cached("SELECT type FROM typed WHERE file = ?1 AND holder = ?2 AND name = ?3 AND type <> ''")?
                .query_map(params![tfile, tname, field], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            return match ftypes.as_slice() {
                [only] => self.read(tfile, only),
                _ => Ok(None),
            };
        }
        let (written, open) = match written.strip_prefix('^') {
            Some(rest) => (rest, true),
            None => (written, false),
        };
        let core = written.trim_end_matches("[]");
        let dims = (written.len() - core.len()) / 2;
        let (name, args) = match core.find('<') {
            Some(at) => (&core[..at], &core[at..]),
            None => (core, ""),
        };
        let base = if let Some(&primitive) = PRIMITIVES.iter().find(|&&p| p == name) {
            Some(Base::Primitive(primitive))
        } else if name == "null" {
            Some(Base::Null)
        } else if name == "_func" && dims == 0 && args.is_empty() {
            Some(Base::Functional)
        } else if name.starts_with(|c: char| c.is_ascii_lowercase()) && name.contains('.') {
            self.qualified(name)?
        } else if name.contains('.') || name.is_empty() {
            // ponytail: a member type written through its holder (Outer.Inner) is not read.
            None
        } else {
            self.simple(file, name)?
        };
        Ok(base.map(|base| Type { base, dims, args: args.to_string(), open }))
    }

    /// A package-qualified name: the repository's type when exactly one file of that package declares it, else outside when the repository has no such package
    /// (or when it is a standard `java.lang` type no repository file declares, even if the repository holds stub files in `package java.lang`).
    fn qualified(&mut self, name: &str) -> rusqlite::Result<Option<Base>> {
        if let Some(known) = self.known.qualified.get(name) {
            return Ok(known.clone());
        }
        let Some((package, last)) = name.rsplit_once('.') else { return Ok(None) };
        if self.known.packages.is_none() {
            self.known.packages = Some(packages(self.db)?);
        }
        let among = self.known.packages.as_ref().and_then(|packages| packages.get(package));
        let package_known = among.is_some();
        let files = match among {
            Some(among) => declaring(self.db, among, last)?,
            None => Vec::new(),
        };
        let found = match files[..] {
            [only] => Some(Base::Repo(only, last.to_string())),
            [] if !package_known || (package == "java.lang" && JAVA_LANG.contains(&last)) => Some(Base::Outside(name.to_string())),
            _ => None,
        };
        self.known.qualified.insert(name.to_string(), found.clone());
        Ok(found)
    }

    /// Whether any type in the repository declares this simple name.
    fn exists_anywhere(&mut self, name: &str) -> rusqlite::Result<bool> {
        if let Some(&known) = self.known.anywhere.get(name) {
            return Ok(known);
        }
        let found: bool = self.db.prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM symbol WHERE name = ?1 AND kind IN {TYPES})"))?.query_row([name], |row| row.get(0))?;
        self.known.anywhere.insert(name.to_string(), found);
        Ok(found)
    }

    /// Whether `(file, name)` is known to be a non-interface type (class, enum, record, or annotation).
    fn is_non_interface(&mut self, file: i64, name: &str) -> rusqlite::Result<bool> {
        let key = (file, name.to_string());
        if let Some(&known) = self.known.non_interface.get(&key) {
            return Ok(known);
        }
        let kinds: Vec<String> = self
            .db
            .prepare_cached(&format!("SELECT kind FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN {TYPES}"))?
            .query_map(params![file, name], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let non_iface = !kinds.is_empty() && kinds.iter().all(|kind| kind != "interface");
        self.known.non_interface.insert(key, non_iface);
        Ok(non_iface)
    }

    /// Return type of an unlinked Java method call at 0-based ordinal `ord` in `file` (`@<ordinal>` in `call.args`).
    fn call_return(&mut self, file: i64, ord: usize) -> rusqlite::Result<Option<Type>> {
        if !self.known.file_calls.contains_key(&file) {
            let ids: Vec<i64> = self
                .db
                .prepare_cached("SELECT id FROM call WHERE file = ?1 ORDER BY id")?
                .query_map([file], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            self.known.file_calls.insert(file, ids);
        }
        let Some(&call_id) = self.known.file_calls[&file].get(ord) else { return Ok(None) };
        self.call_value(file, call_id)
    }

    /// The type of the value call `call_id` in `file` returns.
    /// Reads the return type when every repository candidate method that fits the call's arity agrees on one written `returns` type
    /// (covering `T.m(...)`, statically imported `m(...)`, and instance calls `obj.m(...)` whose receiver has a declared type).
    /// Otherwise, when the type the call is made on is known, the type the method Java's rules choose there returns (`member_return`):
    /// the type the receiver's declaration wrote, a field's written type (`this.x.m()`, `x.y.m()`), the value of another call (`a.b().m()`, read the same way),
    /// or, for a bare call looked up in the ancestors of its enclosing class, that class.
    /// Marks the returned `Type` with `open = true` since `symbol.returns` erases type arguments, so it never overrides an incompatible generic overload.
    fn call_value(&mut self, file: i64, call_id: i64) -> rusqlite::Result<Option<Type>> {
        if let Some(known) = self.known.call_type.get(&call_id) {
            return Ok(known.clone());
        }
        if DEPTH.get() >= DEEPEST {
            return Ok(None);
        }
        // Break any hypothetical cycle before recursing.
        self.known.call_type.insert(call_id, None);
        DEPTH.set(DEPTH.get() + 1);
        let found = self.call_value_read(file, call_id);
        DEPTH.set(DEPTH.get() - 1);
        let found = found?;
        self.known.call_type.insert(call_id, found.clone());
        Ok(found)
    }

    fn call_value_read(&mut self, file: i64, call_id: i64) -> rusqlite::Result<Option<Type>> {
        type Row = (String, bool, Option<i64>, Option<i64>, Option<String>, Option<String>, Option<String>, Option<usize>, Option<i64>, usize, Option<String>);
        let Some((name, lexical, free, target, receiver, via, field, arity, value, line, args)): Option<Row> = self
            .db
            .prepare_cached("SELECT name, lexical, free, target, receiver, via, field, arity, value, line, args FROM call WHERE id = ?1")?
            .query_row([call_id], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                ))
            })
            .optional()?
        else {
            return Ok(None);
        };
        let mut found: Option<Type> = None;
        let resolve_ret = |this: &mut Self, sfile: i64, ret: &str, receiver_type: Option<(i64, String)>| -> rusqlite::Result<Option<Type>> {
            let mut ty = if ret == "@this" {
                receiver_type.map(|(f, n)| Type { base: Base::Repo(f, n), dims: 0, args: String::new(), open: false })
            } else {
                this.read(sfile, ret)?
            };
            if let Some(t) = &mut ty {
                t.open = true;
            }
            Ok(ty)
        };
        if let Some(sym_id) = target {
            if let Some((sfile, Some(ret))) = self
                .db
                .prepare_cached("SELECT file, returns FROM symbol WHERE id = ?1")?
                .query_row([sym_id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?)))
                .optional()?
            {
                found = resolve_ret(self, sfile, &ret, None)?;
            }
        } else if !lexical && field.is_none() {
            if let Some(recv) = &receiver {
                // Static call through an imported or same-package type name (`T.m(...)`).
                if let Some(Base::Repo(tfile, tname)) = self.simple(file, &recv)? {
                    let is_enum: bool = self
                        .db
                        .prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND name = ?2 AND kind = 'enum')")?
                        .query_row(params![tfile, tname], |row| row.get(0))?;
                    if !is_enum || (name != "values" && name != "valueOf") {
                        let rows: Vec<(Option<i64>, Option<String>)> = self
                            .db
                            .prepare_cached("SELECT arity, returns FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind = 'method' AND binding IN ('static', 'shared')")?
                            .query_map(params![tfile, tname, name], |row| Ok((row.get(0)?, row.get(1)?)))?
                            .collect::<Result<_, _>>()?;
                        let matching: Vec<Option<String>> = rows.into_iter().filter(|(a, _)| fits(*a, arity)).map(|(_, r)| r).collect();
                        if !matching.is_empty() && matching.iter().all(|r| r.is_some() && *r == matching[0]) {
                            if let Some(ret) = &matching[0] {
                                found = resolve_ret(self, tfile, ret, None)?;
                            }
                        }
                    }
                }
            } else if let Some(v) = &via {
                // Instance call on a receiver with declared type (`obj.m(...)`). Check `v`'s repo class chain when all ancestors in chain are known.
                if let Some(Base::Repo(vfile, vname)) = self.simple(file, &v)? {
                    let (repo, _, whole) = self.ancestry(&(vfile, vname.clone()))?;
                    if whole || self.only_outside(vfile, &vname)? {
                        let mut matching: Vec<(i64, Option<String>)> = Vec::new();
                        for &(af, ref an) in &repo {
                            let rows: Vec<(Option<i64>, Option<String>)> = self
                                .db
                                .prepare_cached("SELECT arity, returns FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind = 'method' AND binding IN ('member', 'shared', 'static')")?
                                .query_map(params![af, an, name], |row| Ok((row.get(0)?, row.get(1)?)))?
                                .collect::<Result<_, _>>()?;
                            for (a, r) in rows {
                                if fits(a, arity) {
                                    matching.push((af, r));
                                }
                            }
                        }
                        if !matching.is_empty() && matching.iter().all(|(_, r)| r.is_some()) {
                            let mut resolved_all: Vec<Option<Type>> = Vec::new();
                            for (af, r) in matching {
                                resolved_all.push(resolve_ret(self, af, r.as_deref().unwrap_or(""), Some((vfile, vname.clone())))?);
                            }
                            if let Some(Some(first)) = resolved_all.first() {
                                if resolved_all.iter().all(|t| t.as_ref() == Some(first)) {
                                    found = Some(first.clone());
                                }
                            }
                        }
                    }
                }
            }
        } else if lexical && (free == Some(1) || via.is_some()) {
            // Statically imported bare call (`selectPackage(...)`, `uniqueId(...)`, `of(...)`).
            // When `free != 1`, verify that neither this file nor any ancestor of `via` declares a method of that name (and every ancestor of `via` is in the repository).
            let mut may_static = free == Some(1);
            if !may_static {
                if let Some(ref v) = via {
                    let has_local_method: bool = self
                        .db
                        .prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND name = ?2 AND kind = 'method')")?
                        .query_row(params![file, name], |row| row.get(0))?;
                    let top_level: bool = self
                        .db
                        .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND name = ?2 AND container IS NULL AND kind IN {TYPES})"))?
                        .query_row(params![file, v], |row| row.get(0))?;
                    if !has_local_method && top_level {
                        let (repo, _, whole) = self.ancestry(&(file, v.clone()))?;
                        if whole {
                            let mut inherited_hit = false;
                            for &(af, ref an) in &repo {
                                let has: bool = self
                                    .db
                                    .prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind = 'method')")?
                                    .query_row(params![af, an, name], |row| row.get(0))?;
                                if has {
                                    inherited_hit = true;
                                    break;
                                }
                            }
                            may_static = !inherited_hit;
                        }
                    }
                }
            }
            if may_static {
                let mut suppliers: Vec<(String, String, Option<i64>)> = self
                    .db
                    .prepare_cached("SELECT spec, name, target FROM import WHERE file = ?1 AND spec LIKE 'static %' AND (name = ?2 OR name = '*')")?
                    .query_map(params![file, name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                    .collect::<Result<_, _>>()?;
                if suppliers.iter().any(|(_, n, _)| n == &name) {
                    suppliers.retain(|(_, n, _)| n == &name);
                }
                let mut ok = !suppliers.is_empty();
                let mut matching: Vec<(i64, Option<String>)> = Vec::new();
                for (spec, _, tgt) in suppliers {
                    let holder = spec.rsplit('.').nth(1).map(str::to_string);
                    let (Some(tgt), Some(holder)) = (tgt, holder) else {
                        ok = false;
                        break;
                    };
                    let is_enum: bool = self
                        .db
                        .prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND name = ?2 AND kind = 'enum')")?
                        .query_row(params![tgt, holder], |row| row.get(0))?;
                    let supers: Vec<String> = self
                        .db
                        .prepare_cached("SELECT type FROM typed WHERE file = ?1 AND holder = ?2 AND name = '' AND rank = 4294967293")?
                        .query_map(params![tgt, holder], |row| row.get(0))?
                        .collect::<Result<_, _>>()?;
                    let safe_super = supers.is_empty() || matches!(supers.as_slice(), [s] if JAVA_STATICS_EMPTY.contains(&s.strip_prefix("java.lang.").unwrap_or(s.as_str())));
                    if is_enum || !safe_super {
                        ok = false;
                        break;
                    }
                    let rows: Vec<(Option<i64>, Option<String>)> = self
                        .db
                        .prepare_cached("SELECT arity, returns FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind = 'method' AND binding IN ('static', 'shared')")?
                        .query_map(params![tgt, holder, name], |row| Ok((row.get(0)?, row.get(1)?)))?
                        .collect::<Result<_, _>>()?;
                    for (a, r) in rows {
                        if fits(a, arity) {
                            matching.push((tgt, r));
                        }
                    }
                }
                if ok && !matching.is_empty() && matching.iter().all(|(_, r)| r.is_some()) {
                    let mut resolved_all: Vec<Option<Type>> = Vec::new();
                    for (af, r) in matching {
                        resolved_all.push(resolve_ret(self, af, r.as_deref().unwrap_or(""), None)?);
                    }
                    if let Some(Some(first)) = resolved_all.first() {
                        if resolved_all.iter().all(|t| t.as_ref() == Some(first)) {
                            found = Some(first.clone());
                        }
                    }
                }
            }
        }
        if found.is_none() && target.is_none() {
            // The type the call is made on, then the method Java chooses there.
            let on = match (lexical, &receiver, &via, &field, value) {
                (false, None, _, None, Some(value)) => self.call_value(file, value)?.map(|of| of.base),
                (false, None, Some(via), None, None) => self.simple(file, via)?,
                (false, None, Some(via), Some(field), None) => self.field_type(file, via, field)?,
                // A bare call stopped at an enclosing class that names ancestors (`via`); that class is declared in this file.
                (true, None, Some(via), None, None) => self.simple(file, via)?.filter(|base| matches!(base, Base::Repo(at, _) if *at == file)),
                _ => None,
            };
            if let Some(Base::Repo(on_file, on_name)) = on {
                found = self.member_return(file, line, (on_file, on_name), &name, arity, args)?;
            }
        }
        Ok(found)
    }

    /// The type returned by the method Java's rules choose for `name` called on an instance of `origin` (`inherited` in query.rs), with the call's argument types.
    fn member_return(&mut self, file: i64, line: usize, origin: (i64, String), name: &str, given: Option<usize>, args: Option<String>) -> rusqlite::Result<Option<Type>> {
        let Some(java) = crate::lang::LANGS.iter().find(|lang| matches!(lang.resolver, crate::lang::Resolver::Java)) else { return Ok(None) };
        let call = args.map(|types| Args { file, line, types, origin: Some(origin.clone()) });
        let (mut absent, mut several) = (false, false);
        // `inherited` may choose by argument types in a `Types` of its own: it gets what this one read, and this one gets back what it read.
        KNOWN.with(|known| known.replace(std::mem::take(&mut self.known)));
        let chosen = crate::query::inherited(self.db, java.implicit, &origin, name, given, &mut absent, call.as_ref(), &mut several);
        self.known = KNOWN.with(RefCell::take);
        let Some(id) = chosen? else { return Ok(None) };
        let Some((at, Some(ret))) = self.db.prepare_cached("SELECT file, returns FROM symbol WHERE id = ?1")?.query_row([id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<String>>(1)?))).optional()? else {
            return Ok(None);
        };
        let mut ty = if ret == "@this" { Some(Type { base: Base::Repo(origin.0, origin.1), dims: 0, args: String::new(), open: false }) } else { self.read(at, &ret)? };
        if let Some(t) = &mut ty {
            t.open = true;
        }
        Ok(ty)
    }

    /// The type of field path `field` (`x` or `x.y`) of an instance of the type `via` names in `file` (`field_path`).
    fn field_type(&mut self, file: i64, via: &str, field: &str) -> rusqlite::Result<Option<Base>> {
        let Some(Base::Repo(at, holder)) = self.simple(file, via)? else { return Ok(None) };
        Ok(self.field_path(at, holder, field)?.map(|(at, holder)| Base::Repo(at, holder)))
    }

    /// The repository type of field path `field` (`x` or `x.y`) of an instance of repository type `(at, holder)`. At each step the field the type declares,
    /// else the one its repository ancestors declare when every ancestor was read and exactly one declares it. None when a step is not known.
    fn field_path(&mut self, mut at: i64, mut holder: String, field: &str) -> rusqlite::Result<Option<(i64, String)>> {
        let declared = |this: &mut Self, at: i64, holder: &str, step: &str| -> rusqlite::Result<Vec<(i64, String)>> {
            let rows: Vec<String> = this.db.prepare_cached("SELECT type FROM typed WHERE file = ?1 AND holder = ?2 AND name = ?3")?.query_map(params![at, holder, step], |row| row.get(0))?.collect::<Result<_, _>>()?;
            Ok(rows.into_iter().map(|of| (at, of)).collect())
        };
        for step in field.split('.') {
            let mut written = declared(self, at, &holder, step)?;
            if written.is_empty() {
                let (repo, _, whole) = self.ancestry(&(at, holder.clone()))?;
                if !whole {
                    return Ok(None);
                }
                for (above, name) in repo.into_iter().skip(1) {
                    written.extend(declared(self, above, &name, step)?);
                }
            }
            // A field whose type was not read is written with an empty type.
            let [(of_file, of)] = &written[..] else { return Ok(None) };
            match self.read(*of_file, of)? {
                Some(Type { base: Base::Repo(next, name), dims: 0, .. }) if !of.is_empty() => (at, holder) = (next, name),
                _ => return Ok(None),
            }
        }
        Ok(Some((at, holder)))
    }

    /// A simple name: a type this file declares (one of that name), else its import row, else java.lang.
    fn simple(&mut self, file: i64, name: &str) -> rusqlite::Result<Option<Base>> {
        let key = (file, name.to_string());
        if let Some(known) = self.known.simple.get(&key) {
            return Ok(known.clone());
        }
        let found = self.simple_read(file, name)?;
        self.known.simple.insert(key, found.clone());
        Ok(found)
    }

    fn simple_read(&mut self, file: i64, name: &str) -> rusqlite::Result<Option<Base>> {
        let declared: i64 = self.db.prepare_cached(&format!("SELECT count(*) FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN {TYPES}"))?.query_row(params![file, name], |row| row.get(0))?;
        match declared {
            0 => {}
            1 => return Ok(Some(Base::Repo(file, name.to_string()))),
            _ => return Ok(None),
        }
        // (spec, defining file, its local name). A single-type import comes first; the empty-spec row is the same package or a star-imported package of the repository.
        let rows: Vec<(String, Option<i64>, Option<String>)> = self
            .db
            .prepare_cached(
                "SELECT i.spec, e.file, e.local FROM import i LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
                  WHERE i.file = ?1 AND i.local = ?2 AND i.name <> '*' AND i.spec NOT LIKE 'static %' ORDER BY i.spec = ''",
            )?
            .query_map(params![file, name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
            .collect::<Result<_, _>>()?;
        Ok(match rows.first() {
            Some((_, Some(at), Some(local))) => Some(Base::Repo(*at, local.clone())),
            // A single-type import no repository file answers: outside, unless the repository has that package (then it is a type it could not pick).
            Some((spec, None, _)) if !spec.is_empty() => self.qualified(spec)?.filter(|base| matches!(base, Base::Outside(_))),
            Some((_, Some(_), None)) => None,
            _ if JAVA_LANG.contains(&name) => Some(Base::Outside(format!("java.lang.{name}"))),
            _ => {
                // If this file has an unresolved outside star import (`import p.*;`) and no repo star-imported package or imported type's nested type supplies `name`,
                // then `name` is an outside type (exact package unknown, simple name `name`). Depends only on this file and its imports, keeping incremental sync invariant.
                let has_outside_star = match self.known.outside_star.get(&file) {
                    Some(&v) => v,
                    None => {
                        let v: bool = self
                            .db
                            .prepare_cached("SELECT EXISTS (SELECT 1 FROM import WHERE file = ?1 AND name = '*' AND spec NOT LIKE 'static %' AND target IS NULL AND other IS NULL)")?
                            .query_row([file], |row| row.get(0))?;
                        self.known.outside_star.insert(file, v);
                        v
                    }
                };
                if !has_outside_star {
                    None
                } else {
                    let from_repo_star: bool = self
                        .db
                        .prepare_cached(
                            "SELECT EXISTS (SELECT 1 FROM import s
                              CROSS JOIN export p ON p.name = '' AND p.local = s.other
                              CROSS JOIN export e ON e.file = p.file AND e.name = ?2 AND e.from_name IS NULL
                             WHERE s.file = ?1 AND s.name = '*' AND s.other IS NOT NULL)",
                        )?
                        .query_row(params![file, name], |row| row.get(0))?;
                    let nested_reachable: bool = from_repo_star
                        || self
                            .db
                            .prepare_cached(
                                "SELECT EXISTS (SELECT 1 FROM export e
                                 WHERE e.from_name IS NULL AND instr(e.name, '.') > 0 AND e.local = ?2
                                   AND (e.file = ?1 OR EXISTS (SELECT 1 FROM import u WHERE u.file = ?1 AND u.def_file = e.file)))",
                            )?
                            .query_row(params![file, name], |row| row.get(0))?;
                    (!nested_reachable).then(|| Base::OutsideUnknown(name.to_string()))
                }
            }
        })
    }

    /// Supertypes of a repository type: the repository types and outside types its ancestors reach, and whether every ancestor was read.
    /// Enums have java.lang.Enum's supertypes and records java.lang.Record's; every type has java.lang.Object.
    fn ancestry(&mut self, at: &(i64, String)) -> rusqlite::Result<(Vec<(i64, String)>, Vec<String>, bool)> {
        if let Some(known) = self.known.above.get(at) {
            return Ok(known.clone());
        }
        let (mut repo, mut outside, mut whole) = (vec![at.clone()], vec!["java.lang.Object".to_string()], true);
        let mut todo = vec![at.clone()];
        while let Some(at) = todo.pop() {
            let kinds: Vec<String> = self.db.prepare_cached(&format!("SELECT kind FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN {TYPES}"))?.query_map(params![at.0, at.1], |row| row.get(0))?.collect::<Result<_, _>>()?;
            match kinds.as_slice() {
                [kind] if kind == "enum" => outside.extend(["java.lang.Enum", "java.lang.Comparable", "java.io.Serializable", "java.lang.constant.Constable"].map(String::from)),
                [kind] if kind == "record" => outside.push("java.lang.Record".to_string()),
                [_] => {}
                _ => whole = false,
            }
            let written: Vec<String> = self.db.prepare_cached("SELECT type FROM typed WHERE file = ?1 AND holder = ?2 AND name = ''")?.query_map(params![at.0, at.1], |row| row.get(0))?.collect::<Result<_, _>>()?;
            for written in written {
                match self.read(at.0, &written)?.map(|up| up.base) {
                    Some(Base::Repo(file, name)) if !repo.contains(&(file, name.clone())) => {
                        repo.push((file, name.clone()));
                        todo.push((file, name));
                    }
                    Some(Base::Repo(..)) => {}
                    // An outside ancestor's own supertypes are not known, except java.lang's final classes (which no type extends).
                    Some(Base::Outside(name)) => {
                        outside.push(name);
                        whole = false;
                    }
                    _ => whole = false,
                }
            }
        }
        let found = (repo, outside, whole);
        self.known.above.insert(at.clone(), found.clone());
        Ok(found)
    }

    /// Whether reference type `from` is a subtype of reference type `to` (both without type arguments).
    fn subtype(&mut self, from: &Type, to: &Type) -> rusqlite::Result<Option<bool>> {
        if from.base == Base::Null || (from.base == to.base && from.dims == to.dims && !matches!(from.base, Base::OutsideUnknown(_))) {
            return Ok(Some(true));
        }
        let object = |of: &Type| of.dims == 0 && of.base == Base::Outside("java.lang.Object".to_string());
        if object(to) {
            return Ok(Some(true));
        }
        // An array's supertypes are Object, Cloneable and Serializable, and arrays of its element's supertypes (JLS 4.10.3). No other type is a subtype of an array.
        if from.dims > 0 || to.dims > 0 {
            if from.dims > 0 && to.dims == 0 {
                return Ok(Some(matches!(&to.base, Base::Outside(name) if name == "java.lang.Cloneable" || name == "java.io.Serializable")));
            }
            if from.dims == 0 {
                return Ok(Some(false));
            }
            let (inner, outer) = (Type { dims: from.dims - 1, ..from.clone() }, Type { dims: to.dims - 1, ..to.clone() });
            if matches!(inner.base, Base::Primitive(_)) && inner.dims == 0 || matches!(outer.base, Base::Primitive(_)) && outer.dims == 0 {
                return Ok(Some(inner == outer));
            }
            return self.subtype(&inner, &outer);
        }
        let final_supers = |name: &str| JAVA_FINAL.iter().find(|(of, _)| *of == name).map(|(_, supers)| *supers);
        fn short_of(qualified: &str) -> &str {
            qualified.rsplit('.').next().unwrap_or(qualified)
        }
        let lang_sub = |of: &str, target: &str| {
            let mut stack = vec![of];
            let mut visited = Vec::new();
            while let Some(cur) = stack.pop() {
                if cur == target {
                    return true;
                }
                if visited.contains(&cur) {
                    continue;
                }
                visited.push(cur);
                if let Some((_, supers)) = JAVA_LANG_SUPER.iter().find(|(k, _)| *k == cur) {
                    stack.extend_from_slice(supers);
                }
            }
            false
        };
        match (&from.base, &to.base) {
            (Base::Outside(of), Base::Outside(target)) => Ok(match (final_supers(of), final_supers(target)) {
                (Some(supers), _) => Some(supers.contains(&target.as_str())),
                // A final class has no subtype but itself.
                (None, Some(_)) => Some(false),
                _ if lang_sub(of, target) => Some(true),
                // Only Object is a supertype of every interface (JLS 4.10.2); other unrelated outside types are unknown.
                _ => None,
            }),
            (Base::Outside(of), Base::OutsideUnknown(u)) => Ok(match final_supers(of) {
                Some(supers) if short_of(of) != u && !supers.iter().any(|s| short_of(s) == u) => Some(false),
                _ => None,
            }),
            (Base::OutsideUnknown(u), Base::Outside(target)) => Ok(match final_supers(target) {
                Some(_) if short_of(target) != u => Some(false),
                _ => None,
            }),
            (Base::Outside(_) | Base::OutsideUnknown(_), Base::Repo(..)) => Ok(Some(false)),
            (Base::Repo(file, name), target) => {
                let (repo, outside, whole) = self.ancestry(&(*file, name.clone()))?;
                Ok(match target {
                    Base::Repo(at, named) if repo.contains(&(*at, named.clone())) => Some(true),
                    Base::Outside(named) if outside.iter().any(|up| up == named || lang_sub(up, named)) => Some(true),
                    Base::Outside(named) if final_supers(named).is_some() => Some(false),
                    // Unread ancestors outside the repository cannot reach a repository type; ones that may be in the repository can.
                    Base::Repo(..) if whole || self.only_outside(*file, name)? => Some(false),
                    _ if whole => Some(false),
                    _ => None,
                })
            }
            _ => Ok(None),
        }
    }

    /// Whether every ancestor a repository type reaches that is not a repository type is outside the repository
    /// (either resolved as `Base::Outside`, or an unread name not declared by any type in the repository).
    fn only_outside(&mut self, file: i64, name: &str) -> rusqlite::Result<bool> {
        let (repo, ..) = self.ancestry(&(file, name.to_string()))?;
        for at in repo {
            let written: Vec<String> = self.db.prepare_cached("SELECT type FROM typed WHERE file = ?1 AND holder = ?2 AND name = ''")?.query_map(params![at.0, at.1], |row| row.get(0))?.collect::<Result<_, _>>()?;
            for written in written {
                if self.read(at.0, &written)?.is_none() {
                    let core = written.split('<').next().unwrap_or(&written).trim_end_matches("[]");
                    let last = core.rsplit('.').next().unwrap_or(core);
                    if last.is_empty() || self.exists_anywhere(last)? {
                        return Ok(false);
                    }
                }
            }
        }
        Ok(true)
    }

    /// Whether an argument of type `from` can be passed to a parameter of type `to` in phase 1 (strict) or 2 (loose) (JLS 5.3).
    fn converts(&mut self, from: &Type, to: &Type, loose: bool) -> rusqlite::Result<Option<bool>> {
        if from.base == Base::Functional {
            if to.open {
                return Ok(None);
            }
            if to.dims > 0 {
                return Ok(Some(false));
            }
            return Ok(match &to.base {
                Base::Primitive(_) => Some(false),
                Base::Outside(name) => {
                    let is_class = JAVA_FINAL.iter().any(|(k, _)| k == name)
                        || name.strip_prefix("java.lang.").is_some_and(|short| JAVA_LANG.contains(&short) && !JAVA_LANG_INTERFACES.contains(&short));
                    if is_class { Some(false) } else { None }
                }
                Base::Repo(file, name) => if self.is_non_interface(*file, name)? { Some(false) } else { None },
                _ => None,
            });
        }
        let boxed = |primitive: &str| JAVA_BOXES.iter().find(|(p, _)| *p == primitive).map(|(_, boxed)| Type { base: Base::Outside(boxed.to_string()), dims: 0, args: String::new(), open: false });
        let known = match (&from.base, from.dims, &to.base, to.dims) {
            (Base::Primitive(of), 0, Base::Primitive(target), 0) => Some(widens(of, target)),
            (Base::Primitive(of), 0, _, _) => match (loose, boxed(of)) {
                (true, Some(boxed)) => self.subtype(&boxed, to)?,
                // A primitive `JAVA_BOXES` does not list has an unknown box.
                (true, None) => None,
                (false, _) => Some(false),
            },
            // Only the eight box types unbox (JLS 5.1.8).
            (_, _, Base::Primitive(target), 0) => Some(match (&from.base, from.dims) {
                (Base::Outside(name), 0) if loose => JAVA_BOXES.iter().any(|(primitive, boxed)| boxed == name && widens(primitive, target)),
                _ => false,
            }),
            _ => self.subtype(from, to)?,
        };
        // Generics are invariant: a parameter with type arguments takes an argument of other type arguments only if it is raw (unchecked conversion).
        // When `from.open` is set (erased return type from `symbol.returns`), a parameterized parameter cannot be confirmed true (only non-matching candidates can be ruled out).
        Ok(match known {
            Some(true) if to.open || (from.open && !to.args.is_empty()) || (!to.args.is_empty() && !from.args.is_empty() && (from.args != to.args || from.base != to.base)) => None,
            known => known,
        })
    }

    /// Whether parameter type `one` is at least as specific as `other` (JLS 15.12.2.5): a subtype, primitive subtyping included.
    fn specific(&mut self, one: &Type, other: &Type) -> rusqlite::Result<Option<bool>> {
        let object = other.dims == 0 && other.base == Base::Outside("java.lang.Object".to_string()) && !other.open;
        if (one.open || other.open || !one.args.is_empty() || !other.args.is_empty()) && !object {
            return Ok(None);
        }
        Ok(match (&one.base, one.dims, &other.base, other.dims) {
            (Base::Primitive(of), 0, Base::Primitive(target), 0) => Some(widens(of, target)),
            (Base::Primitive(_), 0, _, _) | (_, _, Base::Primitive(_), 0) => Some(false),
            _ => self.subtype(one, other)?,
        })
    }
}

/// A candidate: its parameter types as written in `accepts` (split), the file that wrote them, the last one varargs, its access mark.
struct Candidate {
    params: Option<String>,
    types: Vec<String>,
    file: Option<i64>,
    rest: bool,
}

/// Of the methods `ids` (the definitions a call can reach that fit its argument count) and the methods every type has (`made`, their `params` text as `inherited` writes it),
/// the signature (`params` text) the argument types select. None when they do not select one surely.
pub(crate) fn choose(db: &Connection, call: &Args, ids: &[i64], made: &[Option<&str>]) -> rusqlite::Result<Option<String>> {
    let mut types = Types { db, known: KNOWN.with(RefCell::take) };
    let chosen = choose_in(&mut types, call, ids, made);
    KNOWN.with(|known| known.replace(types.known));
    chosen
}

fn choose_in(types: &mut Types, call: &Args, ids: &[i64], made: &[Option<&str>]) -> rusqlite::Result<Option<String>> {
    let db = types.db;
    let given: Vec<&str> = if call.types.is_empty() { Vec::new() } else { call.types.split(';').collect() };
    let mut candidates: Vec<Candidate> = Vec::new();
    let package_of = |file: i64| -> rusqlite::Result<Option<String>> { db.prepare_cached("SELECT local FROM export WHERE file = ?1 AND name = ''")?.query_row([file], |row| row.get(0)).optional() };
    let caller_package = package_of(call.file)?;
    for &id in ids {
        let Some((params, accepts, file, line)) = db
            .prepare_cached("SELECT params, accepts, file, line FROM symbol WHERE id = ?1")?
            .query_row([id], |row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, Option<String>>(1)?, row.get::<_, i64>(2)?, row.get::<_, usize>(3)?)))
            .optional()?
        else {
            return Ok(None);
        };
        let Some(accepts) = accepts else { return Ok(None) };
        let (mark, list) = match accepts.chars().next() {
            Some(mark @ ('-' | '#' | '~')) => (Some(mark), &accepts[1..]),
            _ => (None, accepts.as_str()),
        };
        let same_package = package_of(file)? == caller_package;
        match mark {
            // Private: seen only inside the top-level class around its declaration (JLS 6.6.1).
            Some('-') => {
                let inside: bool = file == call.file
                    && db
                        .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND container IS NULL AND kind IN {TYPES} AND line <= min(?2, ?3) AND end_line >= max(?2, ?3))"))?
                        .query_row(params![file, line, call.line], |row| row.get(0))?;
                if !inside {
                    continue;
                }
            }
            Some('~') if !same_package => continue,
            // Protected outside the package: accessible when the receiver's type (`origin`) is an enclosing subclass of this call (JLS 6.6.2).
            Some('#') if !same_package => {
                let in_subclass = match &call.origin {
                    Some((ofile, oname)) if *ofile == call.file => db
                        .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN {TYPES} AND line <= ?3 AND end_line >= ?3)"))?
                        .query_row(params![call.file, oname, call.line], |row| row.get(0))?,
                    _ => false,
                };
                if !in_subclass {
                    return Ok(None);
                }
            }
            _ => {}
        }
        let types: Vec<String> = if list.is_empty() { Vec::new() } else { list.split(';').map(str::to_string).collect() };
        let rest = types.last().is_some_and(|last| last.ends_with("..."));
        let types = types.into_iter().map(|one| one.trim_end_matches("...").to_string()).collect();
        candidates.push(Candidate { params, types, file: Some(file), rest });
    }
    // Object's equals(Object), wait(long) and the parameterless methods every type has, and an enum's valueOf.
    for &made in made {
        match made {
            Some("") => candidates.push(Candidate { params: Some(String::new()), types: Vec::new(), file: None, rest: false }),
            // Parameter types are primitives or java.lang classes, written by simple name (`inherited` in query.rs).
            Some(list) => candidates.push(Candidate {
                params: Some(list.to_string()),
                types: list.split(';').map(|one| if PRIMITIVES.contains(&one) { one.to_string() } else { format!("java.lang.{one}") }).collect(),
                file: None,
                rest: false,
            }),
            None => return Ok(None),
        }
    }
    // Overrides (equal params) are one signature; they must compare alike.
    let mut signatures: Vec<Candidate> = Vec::new();
    for candidate in candidates {
        match signatures.iter().find(|known| known.params == candidate.params) {
            Some(known) if known.types != candidate.types || known.rest != candidate.rest => return Ok(None),
            Some(_) => {}
            None => signatures.push(candidate),
        }
    }
    let mut arguments: Vec<Option<Type>> = Vec::new();
    for one in &given {
        arguments.push(if one.starts_with('?') { None } else { types.read(call.file, one)? });
    }
    // Per signature and phase (strict, loose, variable arity): the parameter types the arguments meet, and whether they apply.
    let mut applies: Vec<[(Option<bool>, Vec<Option<Type>>); 3]> = Vec::new();
    for signature in &signatures {
        let mut read: Vec<Option<Type>> = Vec::new();
        for one in &signature.types {
            let of = if one.starts_with('?') { None } else { types.read(signature.file.unwrap_or(call.file), one)? };
            // A parameter of the methods every type has is a primitive or java.lang's, whatever the calling file names Object.
            let made = |one: &String| match PRIMITIVES.iter().find(|primitive| *primitive == one) {
                Some(primitive) => Base::Primitive(primitive),
                None => Base::Outside(one.clone()),
            };
            read.push(if signature.file.is_none() { Some(Type { base: made(one), dims: 0, args: String::new(), open: false }) } else { of });
        }
        let mut phases: [(Option<bool>, Vec<Option<Type>>); 3] = Default::default();
        for (phase, slot) in phases.iter_mut().enumerate() {
            let expected: Option<Vec<Option<Type>>> = match phase {
                0 | 1 => (read.len() == arguments.len()).then(|| read.clone()),
                _ if signature.rest && arguments.len() + 1 >= read.len() => {
                    let element = read.last().cloned().flatten().filter(|last| last.dims > 0).map(|last| Type { dims: last.dims - 1, ..last });
                    Some(read[..read.len() - 1].iter().cloned().chain(std::iter::repeat_n(element, arguments.len() + 1 - read.len())).collect())
                }
                _ => None,
            };
            let Some(expected) = expected else {
                *slot = (Some(false), Vec::new());
                continue;
            };
            let mut each = Vec::new();
            for (argument, parameter) in arguments.iter().zip(&expected) {
                each.push(match (argument, parameter) {
                    (Some(argument), Some(parameter)) => types.converts(argument, parameter, phase > 0)?,
                    _ => None,
                });
            }
            *slot = (and(each), expected);
        }
        applies.push(phases);
    }
    // A signature no phase can apply is out. One left is the method the code calls.
    let possible: Vec<usize> = (0..signatures.len()).filter(|&at| applies[at].iter().any(|(applies, _)| *applies != Some(false))).collect();
    if let [only] = possible[..] {
        return Ok(signatures[only].params.clone());
    }
    for phase in 0..3 {
        if possible.iter().any(|&at| applies[at][phase].0.is_none()) {
            return Ok(None);
        }
        let applicable: Vec<usize> = possible.iter().copied().filter(|&at| applies[at][phase].0 == Some(true)).collect();
        if applicable.is_empty() {
            continue;
        }
        // The most specific: at least as specific as every other applicable one in every parameter. Two distinct signatures cannot both be.
        let mut best = Vec::new();
        for &one in &applicable {
            let mut surely = true;
            for &other in applicable.iter().filter(|&&other| other != one) {
                let mut each = Vec::new();
                for (mine, theirs) in applies[one][phase].1.iter().zip(&applies[other][phase].1) {
                    each.push(match (mine, theirs) {
                        (Some(mine), Some(theirs)) => types.specific(mine, theirs)?,
                        _ => None,
                    });
                }
                surely &= and(each) == Some(true);
            }
            if surely {
                best.push(one);
            }
        }
        return Ok(match best[..] {
            [only] => signatures[only].params.clone(),
            _ => None,
        });
    }
    Ok(None)
}
