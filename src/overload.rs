//! Java: choosing among same-named methods that fit a call's argument count by the arguments' types (user decision 2026-12-18, "인자 타입까지 봄").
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

use crate::lang::{JAVA_BOXES, JAVA_FINAL, JAVA_LANG};

/// A call's argument types and where it is.
pub(crate) struct Args {
    pub file: i64,
    pub line: usize,
    pub types: String,
}

const PRIMITIVES: [&str; 8] = ["byte", "short", "char", "int", "long", "float", "double", "boolean"];
const TYPES: &str = "('class', 'interface', 'enum', 'record', 'annotation')";

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Base {
    Primitive(&'static str),
    Null,
    /// A type in the repository: (file, name).
    Repo(i64, String),
    /// A type outside the repository, by qualified name.
    Outside(String),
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
fn widens(from: &str, to: &str) -> bool {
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
}

thread_local! {
    static KNOWN: RefCell<Known> = RefCell::default();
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

    /// A package-qualified name: the repository's type when exactly one file of that package declares it, else outside when the repository has no such package.
    fn qualified(&mut self, name: &str) -> rusqlite::Result<Option<Base>> {
        if let Some(known) = self.known.qualified.get(name) {
            return Ok(known.clone());
        }
        let Some((package, last)) = name.rsplit_once('.') else { return Ok(None) };
        let files: Vec<i64> = self
            .db
            .prepare_cached("SELECT p.file FROM export p CROSS JOIN export t ON t.file = p.file AND t.name = ?2 AND t.from_name IS NULL WHERE p.name = '' AND p.local = ?1")?
            .query_map(params![package, last], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        let package_known: bool = self.db.prepare_cached("SELECT EXISTS (SELECT 1 FROM export WHERE name = '' AND local = ?1)")?.query_row([package], |row| row.get(0))?;
        let found = match files[..] {
            [only] => Some(Base::Repo(only, last.to_string())),
            [] if !package_known => Some(Base::Outside(name.to_string())),
            _ => None,
        };
        self.known.qualified.insert(name.to_string(), found.clone());
        Ok(found)
    }

    /// A simple name: a type this file declares (one of that name), else its import row, else java.lang.
    fn simple(&mut self, file: i64, name: &str) -> rusqlite::Result<Option<Base>> {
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
            _ => JAVA_LANG.contains(&name).then(|| Base::Outside(format!("java.lang.{name}"))),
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
        if from.base == Base::Null || (from.base == to.base && from.dims == to.dims) {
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
        match (&from.base, &to.base) {
            (Base::Outside(of), Base::Outside(target)) => Ok(match (final_supers(of), final_supers(target)) {
                (Some(supers), _) => Some(supers.contains(&target.as_str())),
                // A final class has no subtype but itself.
                (None, Some(_)) => Some(false),
                // Only Object is a supertype of every interface (JLS 4.10.2); other unrelated outside types are unknown.
                _ => None,
            }),
            (Base::Outside(_), Base::Repo(..)) => Ok(Some(false)),
            (Base::Repo(file, name), target) => {
                let (repo, outside, whole) = self.ancestry(&(*file, name.clone()))?;
                Ok(match target {
                    Base::Repo(at, named) if repo.contains(&(*at, named.clone())) => Some(true),
                    Base::Outside(named) if outside.contains(named) => Some(true),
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

    /// Whether every ancestor a repository type reaches that is not a repository type is a known outside type.
    fn only_outside(&mut self, file: i64, name: &str) -> rusqlite::Result<bool> {
        let (repo, ..) = self.ancestry(&(file, name.to_string()))?;
        for at in repo {
            let written: Vec<String> = self.db.prepare_cached("SELECT type FROM typed WHERE file = ?1 AND holder = ?2 AND name = ''")?.query_map(params![at.0, at.1], |row| row.get(0))?.collect::<Result<_, _>>()?;
            for written in written {
                if self.read(at.0, &written)?.is_none() {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Whether an argument of type `from` can be passed to a parameter of type `to` in phase 1 (strict) or 2 (loose) (JLS 5.3).
    fn converts(&mut self, from: &Type, to: &Type, loose: bool) -> rusqlite::Result<Option<bool>> {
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
        Ok(match known {
            Some(true) if to.open || !to.args.is_empty() && !from.args.is_empty() && (from.args != to.args || from.base != to.base) => None,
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
            // Protected outside the package: seen from subclasses only; not read.
            Some('#') if !same_package => return Ok(None),
            _ => {}
        }
        let types: Vec<String> = if list.is_empty() { Vec::new() } else { list.split(';').map(str::to_string).collect() };
        let rest = types.last().is_some_and(|last| last.ends_with("..."));
        let types = types.into_iter().map(|one| one.trim_end_matches("...").to_string()).collect();
        candidates.push(Candidate { params, types, file: Some(file), rest });
    }
    // Object's equals(Object) and the parameterless methods every type has.
    for &made in made {
        match made {
            Some("") => candidates.push(Candidate { params: Some(String::new()), types: Vec::new(), file: None, rest: false }),
            Some("Object") => candidates.push(Candidate { params: Some("Object".to_string()), types: vec!["java.lang.Object".to_string()], file: None, rest: false }),
            _ => return Ok(None),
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
            // A parameter of the methods every type has is java.lang's whatever the calling file names Object.
            read.push(if signature.file.is_none() { Some(Type { base: Base::Outside(one.clone()), dims: 0, args: String::new(), open: false }) } else { of });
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
