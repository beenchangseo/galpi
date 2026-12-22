//! One query: finds a symbol by name and gives its source and call sites.
//!
//! The answer follows the evidence contract: it carries the graph snapshot, says whether each link is confirmed,
//! and gives a cursor for what the limit held back.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fmt::Write,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    path::Path,
    process::Command,
};

use rusqlite::{Connection, OptionalExtension, params};
use serde_json::{Value, json};

use crate::{
    extract::{EITHER, MADE, NESTED, SAME, SUPERCLASS, fits},
    index::{View, fingerprint, view},
    lang, overload,
};

/// Default number of answer lines given at once.
pub const DEFAULT_LIMIT: usize = 60;
const MAX_LIMIT: usize = 1000;
/// Even a small limit must fit the headers of four sections, the call count and the cursor.
pub const MIN_REPLY_LINES: usize = 20;
/// Length of the candidate list attached to an unconfirmed link.
const CANDIDATES: usize = 10;
/// The source of a calling line is cut at this many characters.
const SNIPPET: usize = 160;
/// One source line of a definition is cut at this many characters.
const SOURCE_LINE: usize = 400;
/// Number of refreshing files named in a text answer.
const REFRESHING: usize = 3;
/// If the same name is in up to this many files, answer per file instead of asking to choose.
pub const SEVERAL: usize = 4;

/// Links bare calls of a name another file imported to that name's definition. Only where the name is not bound again inside that file.
/// CROSS JOIN means look up in the order written. Starting from one export row is fast; starting from calls scans every call.
const IMPORTED: &str = "export e
    CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name
    CROSS JOIN call c ON c.file = i.file AND c.name = i.local";
/// A call of a destructured name (`const { f } = x; f()`) has an object even though it is a bare call. The name is bound again in this file, so it is not an imported name.
/// A Java super(...) keeps its superclass's name in `via` and matches only the row importing that superclass as `super` (`supers` in extract.rs).
/// A super(...) without that name (its class names no superclass, so it builds Object) matches none.
const IMPORTED_ONLY: &str = "e.from_name IS NULL AND c.lexical = 1 AND c.target IS NULL AND c.receiver IS NULL AND (c.via IS NULL AND i.local <> 'super' OR i.local = 'super' AND c.via = i.name) AND c.value IS NULL";
/// Links calls through a whole-module import name (`ns.f()`) to the definition of f. At index time the file is recorded as importing f under the name `ns.f`.
const THROUGH_MODULE: &str = "export e
    CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name
    CROSS JOIN call c ON c.file = i.file AND c.name = i.name AND i.local = c.receiver || '.' || c.name";
const THROUGH_MODULE_ONLY: &str = "e.from_name IS NULL AND c.target IS NULL";
/// Links calls through an imported class or object (`C.m()`) to that member. s is the member, e is the row that exports its holder.
const THROUGH_HOLDER: &str = "symbol s
    CROSS JOIN export e ON e.file = s.file AND e.local = s.container
    CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name
    CROSS JOIN call c ON c.file = i.file AND c.name = s.name AND c.receiver = i.local";
/// In a file with a package row (Java), the overload gate (`fits` in extract.rs, user decision: overloads are told apart by argument count): s must fit the call's argument count,
/// and no other member of that name in the holder may fit it. Without a count (an unread argument list) every method fits, so two of a name link nothing. RECEIVER_SETTLED does the same.
/// Methods in enum constant bodies (no binding) are not members of the enum.
/// A Java enum also has the compiler's values() and valueOf(String) and java.lang.Enum's valueOf(Class, String); a call that one of those fits does not link.
/// Go also writes package rows but has no static members and no counts. Languages without package rows (TypeScript overload signatures, Python redefinitions) keep linking all.
const THROUGH_HOLDER_ONLY: &str = "s.binding IN ('static', 'shared') AND e.from_name IS NULL AND c.lexical = 0 AND c.target IS NULL
    AND NOT (EXISTS (SELECT 1 FROM export g WHERE g.file = s.file AND g.name = '') AND (NOT (s.arity IS NULL OR c.arity IS NULL OR s.arity >= 0 AND s.arity = c.arity OR s.arity < 0 AND c.arity >= -s.arity - 1)
            OR EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.container = s.container AND o.name = s.name AND o.id <> s.id AND o.binding IN ('static', 'member') AND (o.arity IS NULL OR c.arity IS NULL OR o.arity >= 0 AND o.arity = c.arity OR o.arity < 0 AND c.arity >= -o.arity - 1))
            OR (s.name = 'values' AND (c.arity IS NULL OR c.arity = 0) OR s.name = 'valueOf' AND (c.arity IS NULL OR c.arity IN (1, 2)))
                AND EXISTS (SELECT 1 FROM symbol t WHERE t.file = s.file AND t.name = s.container AND t.kind = 'enum')))";
/// Same as `THROUGH_HOLDER_ONLY` plus a uniqueness guard for Rust files: if two or more static/shared impls
/// in the same `(file, container, name)` exist (e.g. generic impls or `#[cfg]` blocks), leave the call unconfirmed.
fn through_holder_only() -> String {
    let rust_like = lang::sql_like("rf.path", lang::Resolver::Rust);
    format!(
        "{THROUGH_HOLDER_ONLY} AND NOT (EXISTS (SELECT 1 FROM file rf WHERE rf.id = s.file AND {rust_like}) AND EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.container = s.container AND o.name = s.name AND o.id <> s.id AND o.binding IN ('static', 'shared')))"
    )
}
/// Links `new Inner()` written with one name to an imported member type (Java). s is the member type, e the export row of its top-level holder, g that file's package row.
/// - A single-type import (`import a.b.Outer.Inner`): its row points at the holder's file, and its def is the member type's export row (`Outer.Inner`) when there is one.
/// - A type star (`import a.b.Outer.*`, or static, which imports static member types only). A star-imported name is shadowed by the same package and by single-type imports,
///   so only calls whose name has no single-type import and no same-package or package-star hit link (`java_scope` in index.rs).
///   Two stars giving the same name is code javac rejects.
/// A holder that is not top-level (Outer.Mid.Inner) does not link. Member types inherited from ancestors are not read.
const MEMBER_TYPE: &str = "symbol s
    CROSS JOIN export e ON e.file = s.file AND e.local = s.container AND e.from_name IS NULL AND instr(e.name, '.') = 0
    CROSS JOIN export g ON g.file = s.file AND g.name = ''
    CROSS JOIN import i ON i.target = s.file AND (i.name = s.name AND i.spec = g.local || '.' || e.name || '.' || s.name
        OR i.name = '*' AND (i.spec = g.local || '.' || e.name || '.*' OR i.spec = 'static ' || g.local || '.' || e.name || '.*' AND s.binding = 'static'))
    CROSS JOIN call c ON c.file = i.file AND c.name = s.name";
const MEMBER_TYPE_ONLY: &str = "s.kind NOT IN ('method', 'constructor') AND s.binding IS NOT NULL AND c.lexical = 1 AND c.target IS NULL AND c.receiver IS NULL AND c.via IS NULL AND c.value IS NULL
    AND (i.name <> '*' OR NOT EXISTS (SELECT 1 FROM import u WHERE u.file = c.file AND u.local = c.name AND (u.spec <> '' OR u.def_file IS NOT NULL)))";
/// Links a bare call to a statically imported method (`m()` after `import static a.b.C.m;` or `import static a.b.C.*;`).
/// i is the import row. In its target file, s is the static method whose holder is the second-to-last part of the spec (C).
/// Only free calls (no enclosing or outer type has the name) qualify, because a member in scope shadows a static import.
const STATIC_IMPORTED: &str = "import i
    JOIN call c ON c.file = i.file AND (c.name = i.name OR i.name = '*')
    JOIN symbol s ON s.file = i.target AND s.name = c.name AND substr(i.spec, -length('.' || s.container || '.' || i.name)) = '.' || s.container || '.' || i.name";
/// Links only when every static import that can supply the name resolved to a type in the repository, and of the methods of that name those types hold, exactly one, s, fits the call's argument count.
/// - An unresolved import (outside the repository, or an ambiguous type) may supply anything.
/// - A class with a superclass (its ancestor row of rank `SUPERCLASS`, 4294967293) and an enum (java.lang.Enum) inherit static methods: no link,
///   unless the superclass is one class in the repository that names no superclass itself and has no method of that name fitting the count (`sup` is what the name resolves to).
///   Static methods of interfaces are not inherited, so interface ancestors do not count.
/// - Another method o of that name in any supplying holder that fits the count (`fits` in extract.rs) is an overload or a second import: nothing is chosen.
// ponytail: the superclass is climbed one level only; a holder two classes below Object links nothing. Climb further (as `inherited` does) if those calls matter.
macro_rules! static_imported_unique {
    () => {
        "NOT EXISTS (SELECT 1 FROM import j WHERE j.file = c.file AND j.spec LIKE 'static %' AND (j.name = c.name OR j.name = '*') AND (j.target IS NULL
        OR EXISTS (SELECT 1 FROM typed t WHERE t.file = j.target AND t.name = '' AND t.rank = 4294967293 AND substr(j.spec, -length('.' || t.holder || '.' || j.name)) = '.' || t.holder || '.' || j.name
            AND NOT EXISTS (WITH sup(file, name) AS (
                    SELECT e.file, e.local FROM import u CROSS JOIN export e ON e.file = u.def_file AND e.name = u.def_name AND e.from_name IS NULL AND e.local IS NOT NULL WHERE u.file = t.file AND u.local = t.type
                    UNION ALL SELECT d.file, d.name FROM symbol d WHERE d.file = t.file AND d.name = t.type AND d.kind = 'class' AND NOT EXISTS (SELECT 1 FROM import u WHERE u.file = t.file AND u.local = t.type))
                SELECT 1 FROM sup p WHERE (SELECT count(*) FROM sup) = 1
                    AND (SELECT count(*) FROM symbol k WHERE k.file = p.file AND k.name = p.name AND k.kind IN ('class', 'interface', 'enum', 'record', 'annotation')) = 1
                    AND EXISTS (SELECT 1 FROM symbol k WHERE k.file = p.file AND k.name = p.name AND k.kind = 'class')
                    AND NOT EXISTS (SELECT 1 FROM typed u WHERE u.file = p.file AND u.holder = p.name AND u.name = '' AND u.rank = 4294967293)
                    AND NOT EXISTS (SELECT 1 FROM symbol o WHERE o.file = p.file AND o.container = p.name AND o.name = c.name AND o.kind = 'method'
                        AND (o.arity IS NULL OR c.arity IS NULL OR o.arity >= 0 AND o.arity = c.arity OR o.arity < 0 AND c.arity >= -o.arity - 1))))
        OR EXISTS (SELECT 1 FROM symbol t WHERE t.file = j.target AND t.kind = 'enum' AND substr(j.spec, -length('.' || t.name || '.' || j.name)) = '.' || t.name || '.' || j.name)
        OR EXISTS (SELECT 1 FROM symbol o WHERE o.file = j.target AND o.name = c.name AND o.kind = 'method' AND o.id <> s.id AND (o.arity IS NULL OR c.arity IS NULL OR o.arity >= 0 AND o.arity = c.arity OR o.arity < 0 AND c.arity >= -o.arity - 1)
            AND substr(j.spec, -length('.' || o.container || '.' || j.name)) = '.' || o.container || '.' || j.name)))"
    };
}
const STATIC_IMPORTED_UNIQUE: &str = static_imported_unique!();
const STATIC_IMPORTED_ONLY: &str = concat!(
    "i.spec LIKE 'static %' AND c.free = 1 AND c.target IS NULL AND s.kind = 'method' AND s.binding IN ('static', 'shared') AND (s.arity IS NULL OR c.arity IS NULL OR s.arity >= 0 AND s.arity = c.arity OR s.arity < 0 AND c.arity >= -s.arity - 1)
    AND ",
    static_imported_unique!()
);
const _: () = assert!(SUPERCLASS == 4294967293, "STATIC_IMPORTED_ONLY writes the rank as a number");
/// A call whose object is an imported name that reaches a definition. Which definition it calls is settled, so it is not an unconfirmed call of another definition that only shares the name.
fn receiver_settled() -> String {
    let rust_like = lang::sql_like("rf.path", lang::Resolver::Rust);
    format!(
        "(c.receiver IS NOT NULL AND (EXISTS (SELECT 1 FROM import i WHERE i.file = c.file AND i.local = c.receiver || '.' || c.name AND i.def_file IS NOT NULL)
    OR EXISTS (SELECT 1 FROM import i CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL
        CROSS JOIN symbol s ON s.file = e.file AND s.container = e.local AND s.name = c.name AND s.binding IN ('static', 'shared')
        WHERE i.file = c.file AND i.local = c.receiver
          AND NOT (EXISTS (SELECT 1 FROM file rf WHERE rf.id = s.file AND {rust_like}) AND EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.container = s.container AND o.name = s.name AND o.id <> s.id AND o.binding IN ('static', 'shared')))
          AND NOT (EXISTS (SELECT 1 FROM export g WHERE g.file = s.file AND g.name = '') AND (NOT (s.arity IS NULL OR c.arity IS NULL OR s.arity >= 0 AND s.arity = c.arity OR s.arity < 0 AND c.arity >= -s.arity - 1)
            OR EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.container = s.container AND o.name = s.name AND o.id <> s.id AND o.binding IN ('static', 'member') AND (o.arity IS NULL OR c.arity IS NULL OR o.arity >= 0 AND o.arity = c.arity OR o.arity < 0 AND c.arity >= -o.arity - 1))
            OR (s.name = 'values' AND (c.arity IS NULL OR c.arity = 0) OR s.name = 'valueOf' AND (c.arity IS NULL OR c.arity IN (1, 2)))
                AND EXISTS (SELECT 1 FROM symbol t WHERE t.file = s.file AND t.name = s.container AND t.kind = 'enum'))))))"
    )
}

/// Links calls whose object has a written type to that type's member. `{calls}` are the calls to look at (alias c) and `{need}` the tables they use.
/// - A type name is resolved in the file where it is written. If that file imported the name, it is the defining file's; otherwise it is that file's.
/// - If the object is a property (`this.x.f()`), first find the class that declares the property, then go to the type written there.
///   Through several properties (`a.b.c.f()`), field is the dotted path (`b.c`). Each step resolves the first property and passes on the rest. `{first}` is that first property.
/// - If the object is a name not bound in this file (`client.f()`), it is an imported variable. Go to the type written on that variable in the defining file.
///   A step row whose name is '' means that file's top level, not a class, and field is the variable name.
///   Stop at a property whose type was not read (a row whose written type is ''). Going through that row would read the remaining path as that file's top-level names.
///   If that name is a whole imported module (`m.client.f()`), follow the remaining path from that module's top level.
/// - If the member is not in that class or interface, go up to the ancestors named with extends. Link to the nearest.
///   If several ancestors give the member in several places, `linear` picks. For that the step carries the class the climb started from (ofile, oname).
///   A class that declares a property of that name is not climbed further. The property holds a non-function value. The branches that look for properties and ancestors narrow the looked-up names to two (the first property, and the empty name meaning ancestors). Without that, every row written for the type is read.
/// - If the object is a value a function returned (`f().g()`), go to the return type of the definition the producing call is linked to. The return type name is resolved in the file of that definition.
///   If the producing call called a property written with a function type (`u.page().f()`, page: () => T), go to the type recorded under that property name followed by ().
///   The producing call was either settled without steps (made: the definition linking the call that received the value and the call that produced it. Same file, imported function, function of a whole imported module, static member of an imported class or object)
///   or settled by steps too (the last step).
///   When a name is asked, the last step links only calls of that name or calls whose produced value another call uses as its object (`{onward}`). From other calls the steps never reach a call of the asked name.
///   Narrowing to the table of calls to look at would find that table again at every step, which is slow, so it is filtered this way. The answer also gives only calls of the asked name (`{asked}`).
/// - A member can live outside the file that defines the type (a Go method may be written in any file of its package). `{sibling}` finds such members.
///   It goes where the answer is picked, into the branch that continues through the return type of the value a member returned, and where the step checks for the member here before climbing to ancestors (`{elsewhere}`).
///   Without the check before climbing, the step would skip the outer type's method written in another file and also find the same-named method of an embedded type.
///   It is not in the branch that continues through the type of the first argument. No language that records the rows that branch reads (whether a function returns its first argument's type) writes members in other files yet. Add it when one does.
///   The continuing branch looks for the call that continues (`c.value = w.call`) before `{sibling}`. With `{sibling}` first, every step reads every file where that type was found.
///   With it in those two branches, a refresh after editing one file in prometheus took 939ms rather than 615ms.
///   In the continuing branch, `{sibling}` and members written under an alias name (`{aliased}`) are joined in one IN. A recursive step reopens every table in its branches for every step row, so even a branch that finds nothing costs time.
///   A step through that branch carries a mark (far) to the end. If two files write one method and return different types, the member of that value is found once per type,
///   and a marked call that reaches two or more definitions is dropped from the answer (`through_type`). If the two files return the same type, the step stands on that one type and reaches one definition.
/// - An embedded ancestor (rank `NESTED`) is one level deeper than its holder. A step that climbs from a type with two or more such ancestors carries a mark (the second bit of far) (`{wide}`).
///   The step climbs every ancestor and finds every member, and `through_type` picks the shallowest one with `shallowest`.
///   When a marked step moves onto a property it found, or continues through a value a member it found returned, it has assumed that property or member is the shallowest.
///   The step records those assumptions and carries them to the end (trail): the type the climb started from, the name found, the type found it in, and for a member its definition (`{took}`, `{held}`). `through_type` drops a step if any of them is wrong.
///   A marked step does not continue through the value a property with a function type returned. No language that records such rows has embedded ancestors.
///   The step does not climb to an ancestor whose name was not read (a row whose written type is ''). Climbing would read the remaining path as that file's top-level names.
/// - A call on a class name whose class lacks the static member (`C.f()`) goes to the class's static side (`STATIC_CLASS`): the climb looks for static members instead of instance members.
/// - A type that is one of several (rows of rank `EITHER`, `type A = B | C`) is climbed only for the member called, not for a property, and only as the first climb. The step carries a mark (the fifth bit of far)
///   that `through_type` keeps only where each of the types finds the same one definition (`either`). A marked step does not continue through the value the member returned.
/// - The calls to look at are picked by starting from their table, not by `IN (table)`. With `IN`, the list was rebuilt over and over inside the steps, and `dispose` in vscode took 6 seconds.
const THROUGH_TYPE: &str = "WITH RECURSIVE {bridge}, {need}
    made(call, symbol) AS (
        SELECT c.id, k.target FROM {calls} CROSS JOIN call k ON k.id = c.value WHERE c.value IS NOT NULL AND k.target IS NOT NULL
        UNION
        SELECT c.id, s.id
          FROM {calls}
          CROSS JOIN call k ON k.id = c.value
          CROSS JOIN import i ON i.file = k.file AND i.local = CASE WHEN k.receiver IS NOT NULL THEN k.receiver || '.' || k.name WHEN k.lexical = 1 AND k.via IS NULL AND k.value IS NULL THEN k.name END
          CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL
          CROSS JOIN symbol s ON s.file = e.file AND s.name = e.local AND s.binding = 'module'
         WHERE c.value IS NOT NULL AND k.target IS NULL
        UNION
        SELECT c.id, s.id
          FROM {calls}
          CROSS JOIN call k ON k.id = c.value
          CROSS JOIN import i ON i.file = k.file AND i.local = k.receiver
          CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL
          CROSS JOIN symbol s ON s.file = e.file AND s.container = e.local AND s.name = k.name AND s.binding IN ('static', 'shared')
         WHERE c.value IS NOT NULL AND k.target IS NULL AND k.lexical = 0{gated}{imported}{rust_made}
    ),
    walk(call, member, file, name, field, ofile, oname, far, trail, apart) AS (
        SELECT c.id, c.name, {via_file}, {via_name}, c.field, NULL, NULL, 0, '', {via_apart}
          FROM {calls}
          LEFT JOIN import i ON i.file = c.file AND i.local = c.via
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL{factory_join}
         WHERE c.via IS NOT NULL AND c.target IS NULL{via_not_super}{py_super}
        UNION
        SELECT c.id, c.name, c.file, '', c.receiver, NULL, NULL, 0, '', 1 FROM {calls} WHERE c.receiver IS NOT NULL AND c.target IS NULL AND c.lexical = 0
        UNION
        SELECT c.id, c.name, CASE WHEN s.returns = '@this' OR (s.kind = 'class' AND s.returns = s.name) THEN s.file ELSE COALESCE(e.file, s.file) END, CASE WHEN s.returns = '@this' THEN s.container WHEN s.kind = 'class' AND s.returns = s.name THEN s.name ELSE COALESCE(e.local, s.returns) END, {made_field}, {held_from_seed}, {multi_ret}, '', CASE WHEN s.returns = '@this' THEN 1 WHEN s.kind = 'class' AND s.returns = s.name THEN {apart_of_self_class} ELSE {apart_of_returns} END
          FROM made m
          CROSS JOIN call c ON c.id = m.call
          CROSS JOIN symbol s ON s.id = m.symbol
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE s.returns IS NOT NULL AND (s.returns <> '@this' OR s.container IS NOT NULL) AND c.target IS NULL{multi_ret_ok}{given_ok}{passing_seed}{made_seed}{started}
        UNION
        SELECT w.call, w.member, e.file, '', CASE instr(w.field, '.') WHEN 0 THEN e.local ELSE e.local || substr(w.field, instr(w.field, '.')) END, NULL, NULL, w.far, w.trail, 1
          FROM walk w
          JOIN import i ON i.file = w.file AND i.local = {first}
          JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.name = ''
        UNION
        SELECT w.call, w.member, i.def_file, '', substr(w.field, instr(w.field, '.') + 1), NULL, NULL, w.far, w.trail, 1
          FROM walk w
          JOIN import i ON i.file = w.file AND i.local = {first} AND i.def_name = '*'
         WHERE w.name = '' AND instr(w.field, '.') > 0{py_dotted_star}{py_class}{static_class}{held_path}{held_value}{rust_type}
        UNION
        SELECT w.call, w.member, CASE WHEN t.type = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, t.file) END, CASE WHEN t.type = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, t.type) END, CASE WHEN t.name = '' THEN w.field WHEN instr(w.field, '.') > 0 THEN substr(w.field, instr(w.field, '.') + 1) END, CASE WHEN t.name = ''{held_type} THEN COALESCE(w.ofile, w.file) END, CASE WHEN t.name = ''{held_type} THEN COALESCE(w.oname, w.name) END, CASE WHEN t.name = '' THEN w.far | {wide} | 16 * (t.rank = {either}) ELSE w.far & 5 END, CASE WHEN t.name = '' THEN w.trail ELSE {held}0 || ';' END END, CASE WHEN t.type = '@this' THEN 1 ELSE {apart_of_type} END
          FROM walk w
          JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name IN ({first}, '') AND ((t.name = {first} AND t.type <> '') OR (t.name = '' AND t.type <> '' AND (t.rank <> {either} OR w.field IS NULL AND w.ofile IS NULL) AND NOT CASE
                WHEN w.field IS NULL AND (w.far & 8) <> 0 THEN EXISTS (SELECT 1 FROM symbol s WHERE s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding = 'static')
                    OR EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = ':' || w.member)
                WHEN w.field IS NULL THEN EXISTS (SELECT 1 FROM symbol s WHERE s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding IN ('member', 'shared'))
                    OR EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = w.member){elsewhere}{rust_elsewhere}
                ELSE EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = {first}){method_stop} END))
          LEFT JOIN import i ON i.file = t.file AND i.local = t.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE (w.apart OR (t.name = '' AND {agreed}))
        UNION
        SELECT c.id, c.name, CASE {filled_file}WHEN s.returns = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, {gives_file}) END, CASE {filled_name}WHEN s.returns = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, {gives}) END, c.field, {held_from_walk}, (w.far & 5) | {multi_ret}, {took}s.id || ';' END, CASE {filled_apart}WHEN s.returns = '@this' THEN 1 ELSE {apart_of_gives} END
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = w.member AND s.container = w.name AND CASE WHEN (w.far & 8) <> 0 THEN s.binding = 'static' ELSE s.binding IN ('member', 'shared'){rust_static} END
          CROSS JOIN call c ON c.value = w.call
          LEFT JOIN import i ON i.file = {gives_file} AND i.local = {gives}
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL{filled_join}
         WHERE w.field IS NULL AND w.apart AND (w.far & 16) = 0 AND {gives} IS NOT NULL AND c.target IS NULL{filled_ok}{given_ok}{multi_ret_ok}{onward}{cross_walk}
        UNION
        SELECT c.id, c.name, CASE WHEN t.type = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, t.file) END, CASE WHEN t.type = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, t.type) END, c.field, NULL, NULL, w.far, w.trail, CASE WHEN t.type = '@this' THEN 1 ELSE {apart_of_type} END
          FROM walk w
          CROSS JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name = w.member || '()'
          CROSS JOIN call c ON c.value = w.call
          LEFT JOIN import i ON i.file = t.file AND i.local = t.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND (w.far & 18) = 0 AND w.apart AND c.target IS NULL{onward}{passing_walk}{rust_walk}
    )
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far, w.trail, c.arity, c.args
      FROM walk w
      -- From the step go to the definition, then the call, then the file. Without a fixed order it scans the whole definition or call table, or scans the steps again per file.
      -- Java calls static methods on instances too (inherited f(), x.f()). Among languages with package rows, only Java has static (Go has none).
      -- The walk does not stop at a static method. A same-named method above it has a different signature (javac rejects an equal one), so `inherited` sees an overload and does not link.
      CROSS JOIN symbol s ON s.file = w.file AND s.name = w.member AND s.container = w.name
            AND CASE WHEN (w.far & 8) <> 0 THEN s.binding = 'static' ELSE s.binding IN ('member', 'shared') OR s.binding = 'static' AND EXISTS (SELECT 1 FROM export g WHERE g.file = s.file AND g.name = ''){rust_static} END
      CROSS JOIN call c ON c.id = w.call
      CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller
     WHERE w.field IS NULL AND w.apart{asked}{named_select}{cross_select}{rust_select}{opened}";

/// Judging a chunk walks twice when it has Python files: SQLite opens every table of every branch at each step, and the branches of HELD_VALUE are needed only after a step that stands at the path of a value.
/// The first walk leaves them out and also gives the rows standing at a path; the second starts from those rows with every branch. A walk only adds rows, so both together give what one walk with every branch gives.
const OPENED: &str = "\n    UNION ALL
    SELECT w.call, NULL, NULL, NULL, w.field, NULL, w.member, NULL, NULL, NULL, NULL, NULL, NULL, w.file, w.ofile, w.oname, w.name, w.far, w.trail, w.apart, NULL
      FROM walk w WHERE instr(w.name, '/') > 0 OR instr({first}, '()') > 0";

/// Python `super()` / `super(Cls, obj)` seed branch in `THROUGH_TYPE` (omitted completely on non-Python chunks).
const PY_SUPER: &str = "\n        UNION
        SELECT c.id, c.name, COALESCE(te.file, t.file), COALESCE(te.local, t.type), c.field, CASE WHEN sd.id IS NOT NULL THEN c.file ELSE COALESCE(e.file, c.file) END, CASE WHEN sd.id IS NOT NULL THEN c.via ELSE COALESCE(e.local, c.via) END, 0, '', {apart_of_super}
          FROM {calls}
          LEFT JOIN symbol sd ON sd.file = c.file AND sd.name = c.via AND sd.kind = 'class'
          LEFT JOIN import i ON sd.id IS NULL AND i.file = c.file AND i.local = c.via
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
          CROSS JOIN typed t ON t.file = CASE WHEN sd.id IS NOT NULL THEN c.file ELSE COALESCE(e.file, c.file) END AND t.holder = CASE WHEN sd.id IS NOT NULL THEN c.via ELSE COALESCE(e.local, c.via) END AND t.name = '' AND t.type <> '' AND instr(t.type, '/') = 0
          LEFT JOIN import ti ON ti.file = t.file AND ti.local = t.type
          LEFT JOIN export te ON te.file = ti.def_file AND te.name = ti.def_name AND te.from_name IS NULL AND te.local IS NOT NULL
         WHERE c.via IS NOT NULL AND c.target IS NULL AND c.lexical = 0 AND c.outer = 'super' AND ({apart_of_super_via} OR {agreed_of_super_via})";

/// Python dotted wildcard module import branch (`import pkg.sub`) in `THROUGH_TYPE`.
const PY_DOTTED_STAR: &str = "\n        UNION
        SELECT w.call, w.member, i.def_file, '', substr(w.field, length(i.local) + 2), NULL, NULL, w.far, w.trail, 1
          FROM walk w
          CROSS JOIN dotted_star i ON i.file = w.file AND substr(w.field, 1, length(i.local) + 1) = i.local || '.'
         WHERE w.name = '' AND instr(w.field, '.') > 0 AND instr(substr(w.field, instr(w.field, '.') + 1), '.') > 0";

/// Python class-receiver entry branch (`Cls.inherited_method()`, `Cls.attr.method()`) in `THROUGH_TYPE`.
const PY_CLASS: &str = "\n        UNION
        SELECT w.call, w.member, w.file, {first}, CASE instr(w.field, '.') WHEN 0 THEN NULL ELSE substr(w.field, instr(w.field, '.') + 1) END, NULL, NULL, w.far, w.trail, {apart_of_class}
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = {first} AND s.kind = 'class' AND s.binding = 'module' AND s.returns = s.name
          CROSS JOIN file pf ON pf.id = s.file AND {py_like_pf}
         WHERE w.name = '' AND (instr(w.field, '.') > 0 OR NOT EXISTS (SELECT 1 FROM symbol m WHERE m.file = s.file AND m.container = s.name AND m.name = w.member AND m.binding = 'shared') OR EXISTS (SELECT 1 FROM call c WHERE c.id = w.call AND (c.receiver IS NULL OR instr(c.receiver, '.') > 0)))";

/// A call on a class name (`C.f()`, `this.f()` in a static member) whose class lacks that static member: the walk goes on to the class's static side (the fourth bit of far, 8),
/// which climbs extends rows like instances do but stops at, and links only to, static members. Seeded from the receiver, which names a top-level class of the receiver's file
/// or an imported one (`climbs` in extract.rs). Only classes of files whose language marks classes this way (TypeScript, JavaScript) are taken; omitted on chunks without such files.
/// The class's own static member is linked through its holder (THROUGH_HOLDER, or in the same file at index time), so the branch starts only where the class lacks it.
/// A call through a static property (`C.p.f()`) goes to the static side with the property written as static rows are (':p', extract.rs), so the class and its ancestors are looked up for it.
/// A variable holding an object with properties written as names alone (`const factory = { ...common, asset }`, `Role::MemberNamed` in extract.rs) has a static side too: its rows are
/// (factory, ':asset', '.asset'), which goes on at the top-level name asset of that file (HELD_PATH, or NAMED_SELECT where asset itself is called), and (factory, '', common) for the spread, climbed like an ancestor.
const STATIC_CLASS: &str = "\n        UNION
        SELECT w.call, w.member, w.file, s.name, CASE instr(w.field, '.') WHEN 0 THEN NULL ELSE ':' || substr(w.field, instr(w.field, '.') + 1) END, NULL, NULL, w.far | 8, w.trail, {apart_of_static}
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = {first} AND s.binding = 'module'
                AND (s.kind = 'class' OR s.kind = 'variable' AND EXISTS (SELECT 1 FROM typed v WHERE v.file = s.file AND v.holder = s.name))
          CROSS JOIN file sf ON sf.id = s.file AND {oxc_like_sf}
         WHERE w.name = '' AND (instr(w.field, '.') > 0
           OR NOT EXISTS (SELECT 1 FROM symbol m WHERE m.file = s.file AND m.container = s.name AND m.name = w.member AND m.binding = 'static'))";

/// A call of a property written as a name alone (`factory.asset()` with `const factory = { asset }`): the top-level definition that name is in the file of the object, or the one it imports. See STATIC_CLASS.
const NAMED_SELECT: &str = "\n    UNION ALL
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far, w.trail, c.arity, c.args
      FROM walk w
      CROSS JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name = ':' || w.member AND t.type = '.' || w.member
      CROSS JOIN symbol s ON s.id IN (SELECT n.id FROM symbol n WHERE n.file = t.file AND n.name = w.member AND n.binding = 'module'
            UNION ALL SELECT n.id FROM import i CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL
            CROSS JOIN symbol n ON n.file = e.file AND n.name = e.local AND n.binding = 'module' WHERE i.file = t.file AND i.local = w.member) AND s.kind NOT IN ('interface', 'type')
      CROSS JOIN call c ON c.id = w.call
      CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller
     WHERE w.field IS NULL AND (w.far & 8) <> 0{asked}";

/// A member that returns its class's type parameter at position k returns '<k>' (`FILLED` in extract.rs). Reached by climbing from a subclass (the step's origin, ofile and oname),
/// the type is what the classes on the way pass there: from the origin up, each class's extends row names its parent and its '<k>' rows the type arguments it passes,
/// either a type written in that class's file (`^X` for `typeof X`, the class itself, which only GIVEN_WALK reads) or '<j>', its own parameter j, passed on from the class below. Only one type found counts. Omitted on chunks without TypeScript files.
const FILLED: &str = "\n          LEFT JOIN symbol fg ON fg.id = CASE WHEN {of} LIKE '<%' AND w.ofile IS NOT NULL THEN (WITH RECURSIVE
            chain(file, name, cfile, cname) AS (
              SELECT COALESCE(xe.file, xt.file), COALESCE(xe.local, xt.type), xt.file, xt.holder
                FROM typed xt
                LEFT JOIN import xi ON xi.file = xt.file AND xi.local = xt.type
                LEFT JOIN export xe ON xe.file = xi.def_file AND xe.name = xi.def_name AND xe.from_name IS NULL AND xe.local IS NOT NULL
               WHERE xt.file = w.ofile AND xt.holder = w.oname AND xt.name = '' AND xt.type <> ''
              UNION
              SELECT COALESCE(xe.file, xt.file), COALESCE(xe.local, xt.type), xt.file, xt.holder
                FROM chain h
                CROSS JOIN typed xt ON xt.file = h.file AND xt.holder = h.name AND xt.name = '' AND xt.type <> ''
                LEFT JOIN import xi ON xi.file = xt.file AND xi.local = xt.type
                LEFT JOIN export xe ON xe.file = xi.def_file AND xe.name = xi.def_name AND xe.from_name IS NULL AND xe.local IS NOT NULL
               WHERE NOT (h.file = w.file AND h.name = w.name)
            ),
            fill(file, name, pos, done) AS (
              SELECT w.file, w.name, {of}, 0
              UNION
              SELECT h.cfile, CASE WHEN xa.type LIKE '<%' THEN h.cname ELSE xa.type END, xa.type, xa.type NOT LIKE '<%'
                FROM fill xf
                CROSS JOIN chain h ON h.file = xf.file AND h.name = xf.name
                CROSS JOIN typed xa ON xa.file = h.cfile AND xa.holder = h.cname AND xa.name = xf.pos
               WHERE xf.done = 0
            )
            SELECT CASE WHEN COUNT(DISTINCT xg.file || ' ' || xg.name) = 1 THEN MIN(xg.id) END
              FROM fill xf
              LEFT JOIN import xi ON xi.file = xf.file AND xi.local = {arg}
              LEFT JOIN export xe ON xe.file = xi.def_file AND xe.name = xi.def_name AND xe.from_name IS NULL AND xe.local IS NOT NULL
              CROSS JOIN symbol xg ON xg.file = COALESCE(xe.file, xf.file) AND xg.name = COALESCE(xe.local, {arg}) AND xg.kind IN ({kinds})
             WHERE xf.done = 1) END";

/// A top-level variable holding the value of a call (`export const serializer = manager.serializer()`) has a row whose type is that call's path (`Role::ValuedHeld` in extract.rs):
/// `T.p.m()` goes on at type T, resolved in the variable's file, with the property path `p.m()`; `.x.p.m()` goes on at the top-level name path `x.p.m()` of that file.
/// A path segment ending in `()` calls that method of the step's type (METHOD_STEP): the walk goes on at the type it returns. The step's type holding that method stops the climb.
/// A member returning its own type parameter (`passes` 2 to 4) is not followed here: a path does not hold the type arguments and argument count its call writes.
/// Omitted on chunks without TypeScript or JavaScript files.
const HELD_PATH: &str = "\n        UNION
        SELECT w.call, w.member, CASE WHEN substr(t.type, 1, 1) = '.' THEN t.file ELSE COALESCE(e.file, t.file) END,
               CASE WHEN substr(t.type, 1, 1) = '.' THEN '' ELSE COALESCE(e.local, substr(t.type, 1, instr(t.type, '.') - 1)) END,
               substr(t.type, instr(t.type, '.') + 1) || CASE instr(w.field, '.') WHEN 0 THEN '' ELSE substr(w.field, instr(w.field, '.')) END,
               NULL, NULL, w.far & 5, w.trail, CASE WHEN substr(t.type, 1, 1) = '.' THEN 1 ELSE {apart_of_held} END
          FROM walk w
          CROSS JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name = {first} AND (t.type LIKE '%()' OR t.type LIKE '.%')
          LEFT JOIN import i ON i.file = t.file AND i.local = substr(t.type, 1, instr(t.type, '.') - 1)
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NOT NULL
        UNION
        SELECT w.call, w.member, CASE WHEN s.returns = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, s.file) END, CASE WHEN s.returns = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, s.returns) END,
               CASE instr(w.field, '.') WHEN 0 THEN NULL ELSE substr(w.field, instr(w.field, '.') + 1) END, NULL, NULL, w.far & 5, w.trail, CASE WHEN s.returns = '@this' THEN 1 ELSE {apart_of_returns} END
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.container = w.name AND s.name = substr({first}, 1, length({first}) - 2) AND s.binding IN ('member', 'shared') AND s.returns IS NOT NULL AND s.passes NOT IN (2, 3, 4)
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.name <> '' AND {first} LIKE '%()' AND w.apart";

/// A type or return type that is the path of a value (`path` in `structure`, extract.rs): a start, '/', and steps. The walk opens it in the file it is written in: at the class the climb came from (`@this`),
/// at a type written there, or at a top-level or imported name of that file. The steps go before what is left of the property path.
/// A name ending in '/' is a function's own list of values, whose rows take them out. Both keep the class the climb came from, for `@this` further on.
/// - `m()` on a type goes on at what its member m returns. The type holding m stops the climb (METHOD_STEP).
/// - `f()` at a file's top level goes on at what the function f returns, or at the class f. An imported f is looked up in its file.
/// - Values made from each other (`self.a = self.b.c`, `self.b = self.a.c`) make the path longer at every turn, so a path past a length no source writes is not opened.
/// - `C/*` is climbed to when class C lacks the member and has a method answering for properties it lacks. It gives that method's type if no class on the way up from where the climb started has the member either,
///   and each of them is read here or known to have none of its own (`PYTHON_PLAIN_BASES`). A method called there is the property's value called: the step `()` from that type.
/// Omitted on chunks without Python files.
const HELD_VALUE: &str = "\n        UNION
        SELECT w.call, w.member, CASE WHEN substr(w.name, 1, 6) = '@this/' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, w.file) END,
               CASE WHEN substr(w.name, 1, 6) = '@this/' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, {start}) END,
               substr(w.name, instr(w.name, '/') + 1) || COALESCE('.' || w.field, ''), NULL, NULL, w.far & 5, w.trail, CASE WHEN substr(w.name, 1, 6) = '@this/' OR substr(w.name, 1, 1) = '/' THEN 1 ELSE {apart_of_start} END
          FROM walk w
          LEFT JOIN import i ON i.file = w.file AND i.local = {start} AND substr(w.name, 1, 1) <> '/'
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE instr(w.name, '/') > 0 AND substr(w.name, -1) NOT IN ('/', '*') AND length(w.name) + COALESCE(length(w.field), 0) < 240
        UNION
        SELECT w.call, w.member, CASE WHEN s.returns = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, s.file) END, CASE WHEN s.returns = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, s.returns) END,
               CASE instr(w.field, '.') WHEN 0 THEN NULL ELSE substr(w.field, instr(w.field, '.') + 1) END, {held_from_walk}, (w.far & 5) | {multi_ret}, w.trail, CASE WHEN s.returns = '@this' THEN 1 ELSE {apart_of_returns} END
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.container = w.name AND s.name = substr({first}, 1, length({first}) - 2) AND s.binding = 'shared' AND s.returns IS NOT NULL
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.name <> '' AND {first} LIKE '%()' AND w.apart{multi_ret_ok}
        UNION
        SELECT w.call, w.member, COALESCE(e.file, s.file), COALESCE(e.local, s.returns), CASE instr(w.field, '.') WHEN 0 THEN NULL ELSE substr(w.field, instr(w.field, '.') + 1) END, NULL, NULL, w.far & 5, w.trail, {apart_of_returns}
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = substr({first}, 1, length({first}) - 2) AND s.binding = 'module' AND s.returns IS NOT NULL AND s.returns <> '@this' AND s.kind <> 'variable'
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns AND s.kind <> 'class'
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.name = '' AND {first} LIKE '%()'{multi_ret_ok}
        UNION
        SELECT w.call, w.member, e.file, '', e.local || '()' || CASE instr(w.field, '.') WHEN 0 THEN '' ELSE substr(w.field, instr(w.field, '.')) END, NULL, NULL, w.far, w.trail, 1
          FROM walk w
          CROSS JOIN import i ON i.file = w.file AND i.local = substr({first}, 1, length({first}) - 2)
          CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.name = '' AND {first} LIKE '%()'
        UNION
        SELECT COALESCE(c.id, w.call), COALESCE(c.name, w.member), COALESCE(e.file, t.file), COALESCE(e.local, t.type),
               CASE WHEN c.id IS NOT NULL THEN '()' || COALESCE('.' || c.field, '') WHEN {first} LIKE '%()' THEN '()' || substr(w.field, length({first}) + 1) WHEN instr(w.field, '.') > 0 THEN substr(w.field, instr(w.field, '.') + 1) END,
               NULL, NULL, w.far & 5, w.trail, {apart_of_type}
          FROM walk w
          CROSS JOIN typed t ON t.file = w.file AND t.holder = substr(w.name, 1, length(w.name) - 2) AND t.name = '*'
          LEFT JOIN call c ON w.field IS NULL AND c.value = w.call AND c.target IS NULL
          LEFT JOIN import i ON i.file = t.file AND i.local = t.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE substr(w.name, -2) = '/*' AND (w.field IS NOT NULL OR c.id IS NOT NULL) AND {lacking} GLOB '[A-Za-z_]*' AND substr({lacking}, 1, 2) <> '__' AND substr({lacking}, -1) <> ']' AND NOT EXISTS (
               WITH RECURSIVE up(file, name) AS (
                 SELECT w.ofile, w.oname
                 UNION
                 SELECT COALESCE(ue.file, ut.file), COALESCE(ue.local, ut.type)
                   FROM up
                   CROSS JOIN typed ut ON ut.file = up.file AND ut.holder = up.name AND ut.name = ''
                   LEFT JOIN import ui ON ui.file = ut.file AND ui.local = ut.type
                   LEFT JOIN export ue ON ue.file = ui.def_file AND ue.name = ui.def_name AND ue.from_name IS NULL AND ue.local IS NOT NULL
               )
               SELECT 1 FROM up WHERE instr(up.name, '/') = 0
                  AND (EXISTS (SELECT 1 FROM symbol us WHERE us.file = up.file AND us.container = up.name AND us.name = {lacking})
                    OR EXISTS (SELECT 1 FROM typed ux WHERE ux.file = up.file AND ux.holder = up.name AND ux.name IN ({lacking}, {lacking} || '()'))
                    OR up.name NOT IN ({plain}) AND NOT EXISTS (SELECT 1 FROM symbol ud WHERE ud.file = up.file AND ud.name = up.name AND ud.kind = 'class') AND NOT EXISTS (SELECT 1 FROM typed uv WHERE uv.file = up.file AND uv.holder = up.name AND uv.name = '')))";

/// TypeScript first-argument-type pass-through (`passes = 1`) seed and walk branches (omitted on non-TS chunks). The type argument a call writes (arg '<X>') comes first, and is the type a function
/// returning its own type parameter gives (`passes = 2`). For such a function the return type is the type of calls that write none (GIVEN_OK).
/// A function returning an instance of its first argument (`passes = 5`) is followed when that argument is a class (arg '^X', ARG_CLASS).
const PASSING_SEED: &str = "\n        UNION
        SELECT c.id, c.name, COALESCE(e.file, k.file), COALESCE(e.local, trim(k.arg, '<>^')), c.field, NULL, NULL, 0, '', {apart_of_arg}
          FROM made m
          CROSS JOIN call c ON c.id = m.call
          CROSS JOIN symbol s ON s.id = m.symbol
          CROSS JOIN call k ON k.id = c.value
          LEFT JOIN import i ON i.file = k.file AND i.local = trim(k.arg, '<>^')
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE (s.passes = 1 AND k.arg NOT LIKE '^%' OR (s.passes = 2 OR s.passes = 4 AND k.arity = -s.arity - 1) AND k.arg LIKE '<%' OR s.passes = 5 AND k.arg LIKE '^%' AND {arg_class}) AND k.arg <> '<>' AND c.target IS NULL";

const PASSING_WALK: &str = "\n        UNION
        SELECT c.id, c.name, COALESCE(e.file, k.file), COALESCE(e.local, trim(k.arg, '<>^')), c.field, NULL, NULL, w.far & 5, {took}s.id || ';' END, {apart_of_arg}
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding IN ('member', 'shared')
          CROSS JOIN call k ON k.id = w.call
          CROSS JOIN call c ON c.value = w.call
          LEFT JOIN import i ON i.file = k.file AND i.local = trim(k.arg, '<>^')
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND w.apart AND (s.passes = 1 AND k.arg NOT LIKE '^%' OR (s.passes = 2 OR s.passes = 4 AND k.arity = -s.arity - 1) AND k.arg LIKE '<%' OR s.passes = 5 AND k.arg LIKE '^%' AND {arg_class}) AND k.arg <> '<>' AND c.target IS NULL{onward}";

/// The name a call's first argument has is that of a top-level class where it is defined.
const ARG_CLASS: &str = "EXISTS (SELECT 1 FROM symbol a WHERE a.file = COALESCE(e.file, k.file) AND a.name = COALESCE(e.local, trim(k.arg, '<>^')) AND a.kind = 'class' AND a.binding = 'module')";

/// A property holding an instance of a class given to what holds it (`passes` 6 and 7), omitted where no row says so. In an object a function returned (type '^'), the class the producing call's first argument names.
/// The step '^' is an instance of the class a function returned: the type argument Y of its return type X<Y> (its row '^'), where X's construct signature makes its first type parameter (row '^', '<0>').
const GIVEN_SEED: &str = "\n        UNION
        SELECT c.id, c.name, COALESCE(e.file, {given_file}), COALESCE(e.local, {given}), CASE WHEN instr(c.field, '.') > 0 THEN substr(c.field, instr(c.field, '.') + 1) END, NULL, NULL, 0, '', {apart_of_given}
          FROM made m
          CROSS JOIN call c ON c.id = m.call
          CROSS JOIN symbol s ON s.id = m.symbol
          CROSS JOIN typed t ON t.file = s.file AND t.holder = s.name AND t.name = CASE instr(c.field, '.') WHEN 0 THEN c.field ELSE substr(c.field, 1, instr(c.field, '.') - 1) END AND '^' IN (t.type, t.name)
          CROSS JOIN call k ON k.id = c.value
          LEFT JOIN import i ON i.file = {given_file} AND i.local = {given}
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE s.binding IN ('module', 'local') AND c.target IS NULL AND CASE t.type WHEN '^' THEN k.arg LIKE '^%' AND {arg_class} ELSE
               EXISTS (SELECT 1 FROM typed g WHERE g.file = s.file AND g.holder = s.returns AND g.name = '^' AND g.type = '<0>')
               OR EXISTS (SELECT 1 FROM import gi CROSS JOIN export ge ON ge.file = gi.def_file AND ge.name = gi.def_name AND ge.from_name IS NULL
                          CROSS JOIN typed g ON g.file = ge.file AND g.holder = ge.local AND g.name = '^' AND g.type = '<0>' WHERE gi.file = s.file AND gi.local = s.returns) END";
/// The name of the class or type GIVEN_SEED goes on at, and the file it is written in.
const GIVEN: &str = "CASE t.type WHEN '^' THEN trim(k.arg, '<>^') ELSE t.type END";
const GIVEN_FILE: &str = "CASE t.type WHEN '^' THEN k.file ELSE t.file END";

/// In a class's instance (type '^<k>'), the class a subclass passes as type argument k (`extends B<typeof X>`), found like FILLED finds a member's return type.
const GIVEN_WALK: &str = "\n        UNION
        SELECT w.call, w.member, fg.file, fg.name, CASE WHEN instr(w.field, '.') > 0 THEN substr(w.field, instr(w.field, '.') + 1) END, NULL, NULL, w.far & 5, w.trail, {apart_of_filled}
          FROM walk w
          CROSS JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name = {first} AND t.type LIKE '^<%'{filled_class}
         WHERE w.field IS NOT NULL AND fg.id IS NOT NULL";

const GIVEN_OK: &str = " AND (s.passes NOT IN (2, 3, 4) OR NOT EXISTS (SELECT 1 FROM call g WHERE g.id = c.value AND (g.arg LIKE '<%' OR s.passes = 4 AND g.arity IS NOT -s.arity - 1)))";

/// Go calls through a top-level name of another file that holds a call's value (`var x = p.F()`, a row of rank `MADE` in `extract.rs`). Not a step: such a name is reached only from the call's own object.
/// The object is the receiver (`x.m()`), the first segment of the path after an empty via (`x.f.m()`), or another package's name moved to via (`p.X.m()`, `package_facts`). Its import row points to the defining file.
/// The row there names the called name as written in that file. It is that file's top-level definition, or the definition that file's import row of that name points to.
/// The step starts at that definition's return type with the rest of the path.
/// Only on chunks with Go files and an index with package rows (`cross_file`), like the other Go branches.
const MADE_SEED: &str = "\n        UNION
        SELECT c.id, c.name, COALESCE(e.file, s.file), COALESCE(e.local, s.returns), CASE WHEN c.receiver IS NOT NULL OR c.via <> '' THEN c.field WHEN instr(c.field, '.') > 0 THEN substr(c.field, instr(c.field, '.') + 1) END, NULL, NULL, 0, '', {apart_of_returns}
          FROM {calls}
          CROSS JOIN import i ON i.file = c.file AND i.spec = '' AND i.def_file IS NOT NULL
                AND i.local = CASE WHEN c.receiver IS NOT NULL THEN c.receiver WHEN c.via <> '' THEN c.via WHEN instr(c.field, '.') > 0 THEN substr(c.field, 1, instr(c.field, '.') - 1) ELSE c.field END
          CROSS JOIN export x ON x.file = i.def_file AND x.name = i.def_name AND x.from_name IS NULL
          CROSS JOIN typed t ON t.file = x.file AND t.holder = '' AND t.name = x.local AND t.rank = {made}
          CROSS JOIN symbol s ON s.id IN (SELECT d.id FROM symbol d WHERE d.file = t.file AND d.name = t.type AND d.binding = 'module'
                UNION ALL SELECT d.id FROM import k CROSS JOIN export y ON y.file = k.def_file AND y.name = k.def_name AND y.from_name IS NULL
                CROSS JOIN symbol d ON d.file = y.file AND d.name = y.local AND d.binding = 'module' WHERE k.file = t.file AND k.local = t.type)
          LEFT JOIN import ri ON ri.file = s.file AND ri.local = s.returns
          LEFT JOIN export e ON e.file = ri.def_file AND e.name = ri.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE (c.receiver IS NOT NULL OR c.via IS NOT NULL) AND c.target IS NULL AND c.lexical = 0 AND s.returns IS NOT NULL";

/// Rust cross-file `impl Type` methods, cross-file `impl Trait for Type` ancestors, and scoped exports (omitted completely on non-Rust chunks).
const RUST_CTES: &str = "rust_siblings(def_file, def_name, member, id, binding) AS MATERIALIZED (
        SELECT DISTINCT j.def_file, j.def_name, s.name, s.id, s.binding
          FROM file f
          CROSS JOIN symbol s ON s.file = f.id AND s.container IS NOT NULL AND s.binding IN ('member', 'shared', 'static')
          CROSS JOIN import j ON j.file = s.file AND j.local = s.container AND j.def_file IS NOT NULL AND j.def_file <> s.file
         WHERE {rust_like_f}
    ),
    rust_impl_bases(def_file, def_name, file, type, rank, holder) AS MATERIALIZED (
        SELECT DISTINCT j.def_file, j.def_name, t.file, t.type, t.rank, t.holder
          FROM file f
          CROSS JOIN typed t ON t.file = f.id AND t.name = '' AND t.type <> ''
          CROSS JOIN import j ON j.file = t.file AND j.local = t.holder AND j.def_file IS NOT NULL AND j.def_file <> t.file
         WHERE {rust_like_f}
    ), ";

const RUST_MADE: &str = "\n        UNION
        SELECT c.id, s.id
          FROM {calls}
          CROSS JOIN call k ON k.id = c.value
          CROSS JOIN import i ON i.file = k.file AND i.local = CASE WHEN k.receiver IS NOT NULL THEN k.receiver || '.' || k.name WHEN k.lexical = 1 AND k.via IS NULL AND k.value IS NULL THEN k.name END
          CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND instr(e.local, '::') > 0
          CROSS JOIN symbol s ON s.file = e.file AND s.binding = 'static' AND s.container || '::' || s.name = e.local
         WHERE c.value IS NOT NULL AND k.target IS NULL
        UNION
        SELECT c.id, rs.id
          FROM {calls}
          CROSS JOIN call k ON k.id = c.value
          CROSS JOIN import i ON i.file = k.file AND i.local = k.receiver
          CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL
          CROSS JOIN rust_siblings rs ON rs.def_file = e.file AND rs.def_name = e.local AND rs.member = k.name AND rs.binding IN ('static', 'shared')
         WHERE c.value IS NOT NULL AND k.target IS NULL AND k.lexical = 0";

/// A value made by a function given by its path (`and_then(ast::Expr::cast)`): the call holds the type (via) and `cast()` (field). A seed, not a step: such a path only starts a walk.
const RUST_PATH_MADE: &str = "\n        UNION
        SELECT c.id, s.id
          FROM {calls}
          LEFT JOIN import i ON i.file = c.file AND i.local = c.via
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
          CROSS JOIN symbol s ON s.id IN (
                SELECT o.id FROM symbol o WHERE o.file = COALESCE(e.file, c.file) AND o.container = COALESCE(e.local, c.via) AND o.name = substr(c.field, 1, length(c.field) - 2)
                UNION ALL SELECT rs.id FROM rust_siblings rs WHERE rs.def_file = COALESCE(e.file, c.file) AND rs.def_name = COALESCE(e.local, c.via) AND rs.member = substr(c.field, 1, length(c.field) - 2))
         WHERE c.via IS NOT NULL AND c.field LIKE '%()' AND c.target IS NULL";

const RUST_TYPE: &str = "\n        UNION
        SELECT w.call, w.member, w.file, {first}, NULL, NULL, NULL, w.far, w.trail, {apart_of_class}
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = {first} AND s.kind IN ('class', 'enum', 'interface', 'type') AND s.binding = 'module'
          CROSS JOIN file rf ON rf.id = s.file AND {rust_like_rf}
         WHERE w.name = '' AND instr(w.field, '.') = 0 AND NOT EXISTS (SELECT 1 FROM symbol m WHERE m.file = s.file AND m.container = s.name AND m.name = w.member AND m.binding IN ('static', 'shared'))";

// Only a Rust type stops the climb here. A TypeScript class with a static member of the same name still inherits the instance method (`StringEdit.compose` in vscode).
const RUST_ELSEWHERE: &str = " OR (EXISTS (SELECT 1 FROM file rf WHERE rf.id = w.file AND {rust_like_rf}) AND (EXISTS (SELECT 1 FROM symbol s WHERE s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding = 'static') OR EXISTS (SELECT 1 FROM import j CROSS JOIN symbol s ON s.file = j.file AND s.name = w.member AND s.container = j.local AND s.binding IN ('member', 'shared') WHERE j.def_file = w.file AND j.def_name = w.name AND j.file <> w.file)))";

const RUST_WALK: &str = "\n        UNION
        SELECT w.call, w.member, COALESCE(e.file, rb.file), COALESCE(e.local, rb.type), w.field, COALESCE(w.ofile, w.file), COALESCE(w.oname, w.name), w.far, w.trail, {apart_of_rb_type}
          FROM walk w
          CROSS JOIN rust_impl_bases rb ON rb.def_file = w.file AND rb.def_name = w.name
          LEFT JOIN import i ON i.file = rb.file AND i.local = rb.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.apart AND NOT CASE
                WHEN w.field IS NULL THEN EXISTS (SELECT 1 FROM symbol s WHERE s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding IN ('member', 'shared', 'static'))
                    OR EXISTS (SELECT 1 FROM import j CROSS JOIN symbol s ON s.file = j.file AND s.name = w.member AND s.container = j.local AND s.binding IN ('member', 'shared') WHERE j.def_file = w.file AND j.def_name = w.name AND j.file <> w.file)
                    OR EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = w.member)
                ELSE EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = {first}) END
            AND NOT EXISTS (SELECT 1 FROM typed x WHERE x.file = rb.file AND x.holder = rb.holder AND x.name = w.member AND x.type = '')
        UNION
        SELECT c.id, c.name, CASE WHEN s.returns = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, s.file) END, CASE WHEN s.returns = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, s.returns) END, c.field, NULL, NULL, w.far & 5, w.trail, CASE WHEN s.returns = '@this' THEN 1 ELSE {apart_of_returns} END
          FROM walk w
          CROSS JOIN call c ON c.value = w.call
          CROSS JOIN rust_siblings rs ON rs.def_file = w.file AND rs.def_name = w.name AND rs.member = w.member AND rs.binding IN ('member', 'shared')
          CROSS JOIN symbol s ON s.id = rs.id
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND w.apart AND s.returns IS NOT NULL AND c.target IS NULL AND {rust_yields}{onward}";

/// A method written in another file (`rust_siblings`) that may be a trait's (the file has an `impl Trait for Type`) counts only where the type's own file has none of that name:
/// an extension trait's method yields to the type's own. Without such an `impl` it is the type's own method too, and neither is picked.
const RUST_YIELDS: &str = "NOT (EXISTS (SELECT 1 FROM symbol o WHERE o.file = rs.def_file AND o.container = rs.def_name AND o.name = rs.member AND o.binding IN ('member', 'shared'))
                    AND EXISTS (SELECT 1 FROM typed rt WHERE rt.file = s.file AND rt.holder = s.container AND rt.name = '' AND rt.type <> ''))";

const RUST_SELECT: &str = "\n    UNION ALL
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far, w.trail, c.arity, c.args
      FROM walk w
      CROSS JOIN rust_siblings rs ON rs.def_file = w.file AND rs.def_name = w.name AND rs.member = w.member
      CROSS JOIN symbol s ON s.id = rs.id
      CROSS JOIN call c ON c.id = w.call
      CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller
     WHERE w.field IS NULL AND w.apart AND (rs.binding IN ('member', 'shared') OR (rs.binding = 'static' AND c.receiver IS NOT NULL AND c.via IS NULL AND c.value IS NULL)) AND {rust_yields}{asked}";

/// Go cross-file method and type-alias branches (omitted completely on non-Go chunks).
const CROSS_WALK: &str = "\n        UNION
        SELECT c.id, c.name, COALESCE(e.file, s.file), COALESCE(e.local, s.returns), c.field, NULL, NULL, 1 | (w.far & 4), {took}s.id || ';' END, {apart_of_returns}
          FROM walk w
          CROSS JOIN call c ON c.value = w.call
          CROSS JOIN symbol s ON s.id IN (SELECT s.id FROM (SELECT 1) {sibling} UNION ALL SELECT s.id FROM (SELECT 1) {aliased})
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND w.apart AND s.returns IS NOT NULL AND c.target IS NULL{onward}";

const CROSS_SELECT: &str = "\n    UNION ALL
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far | 1, w.trail, c.arity, c.args
      FROM walk w
      {sibling}
      CROSS JOIN call c ON c.id = w.call
      CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller
     WHERE w.field IS NULL AND w.apart{asked}
    UNION ALL
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far | 1, w.trail, c.arity, c.args
      FROM walk w
      {aliased}
      CROSS JOIN call c ON c.id = w.call
      CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller
     WHERE w.field IS NULL AND w.apart{asked}";

/// Members of the step's type (w.file, w.name) written outside the file that defines the type. These are methods written in other files of the same package.
/// Such a file records a row asking to find the type name in its package (an import with an empty path), and that row points to the file defining the type. Follow it back to that file's members.
/// A row written as `p.T` from another package differs from the holder's name (`T`) and does not match. In languages that never write empty-path imports, no row matches.
/// Those rows are read only when the file defining the type has a package row (an export with an empty name). Empty-path imports point only to files with a package row.
/// Without this condition, each step reads every row that imports the type before learning there is no empty-path row. Run that way on vscode, where 4,311 files import one class, the first index went from 60 seconds to 666 (measured with this branch in three places of the step).
/// With this condition, a step in a language without package rows looks up that one row and ends. Where the answer is picked, that cost did not show in the first index time of outline and vscode.
/// One more branch in the recursive step was different. Even a branch that finds nothing costs time on every step row; adding this to the branch that continues through return types made the first index of outline 4.5% longer (0.12 seconds over 38,460 step rows).
/// So in an index with no package rows, `0 AND` is written in place of `{packaged}` (`through_type`). A branch whose condition starts with 0 cost nothing in the steps.
/// In an index with package rows, the cost stays. The same goes for steps in repositories that mix files of other languages.
const SIBLING: &str = "CROSS JOIN export g ON {packaged}g.file = w.file AND g.name = ''
          CROSS JOIN import j ON j.def_file = w.file AND j.def_name = w.name AND j.spec = ''
          CROSS JOIN symbol s ON s.file = j.file AND s.name = w.member AND s.container = j.local AND s.binding = 'member'";
/// SIBLING inside the walk, on an index with package rows. Java writes an empty-spec import row for every same-package type a file names,
/// so SIBLING's import rows reach every same-package file of the walk's type on every walk row, and next to none of them holds a member by that name.
/// The pairs of such a row and a member held by its name are read once per query (`SIBLINGS`). The rows found are the same, one per pair as in SIBLING.
const SIBLINGS: &str = "siblings(def_file, def_name, member, id) AS MATERIALIZED (SELECT j.def_file, j.def_name, s.name, s.id FROM import j
          CROSS JOIN symbol s ON s.file = j.file AND s.container = j.local AND s.binding = 'member' WHERE j.spec = '' AND j.def_file IS NOT NULL)";
const SIBLING_KEPT: &str = "CROSS JOIN export g ON g.file = w.file AND g.name = ''
          CROSS JOIN siblings j ON j.def_file = w.file AND j.def_name = w.name AND j.member = w.member
          CROSS JOIN symbol s ON s.id = j.id";
/// Calls a chunk needs before the walk reads SIBLINGS. Reading it costs a fixed 30 ms on java-netty, which a refresh of one file's 114 calls paid in full.
// ponytail: fixed threshold from netty's leaf edit and first index; measure a mid-size chunk if it matters.
const GATHER: usize = 1_000;

/// Rows that lead to another name given to the step's type (w.file, w.name) (a Go alias `type A = T`). It is the row where the file declaring the alias imports the type under the alias name (`package_facts` in `extract.rs`).
/// j is that row (`BRIDGE`) and x is the row that found the alias in its package. SIBLING finds members of the alias-declaring file through j, so here members other files wrote under the alias name are found.
/// `hosts` and `settle_some` in `index.rs` also widen back through these rows.
const RENAMED: &str = "CROSS JOIN export g ON {packaged}g.file = w.file AND g.name = ''
          CROSS JOIN bridge j ON j.def_file = w.file AND j.def_name = w.name
          CROSS JOIN import x ON x.def_file = j.file AND x.def_name = j.local AND x.spec = ''";

/// The row where the file declaring an alias imports the type it points to under the alias name. Its path is empty, and the imported name differs from the name used inside the file and has no dot.
/// A row with just a name has the two equal, and a row naming another package's name (`p.T`) has a dot. An index holds only a few such rows.
/// A walk collects them once per query (`{kept}` is MATERIALIZED). Without that, every place that checks aliases reads every row importing the type before learning there is no such row.
const BRIDGE: &str = "bridge(file, local, def_file, def_name) AS {kept} (SELECT file, local, def_file, def_name FROM import WHERE spec = '' AND local <> name AND instr(local, '.') = 0)";

/// The condition for a member s written under the alias name by the file that row x of RENAMED points to. `func (A) M()` is a method of the type A points to. The alias, the method and the type may each be in a different file.
/// Wherever SIBLING is added, members are joined to RENAMED with this condition and added too. Leaving it out links to the same-named method of an embedded type instead of that method.
const HELD: &str = "s.file = x.file AND s.name = w.member AND s.container = x.local AND s.binding = 'member'";

/// Row x of an alias given to an alias (`type B = A`). HELD finds the members of the file declaring B, but members other files wrote as B are not followed.
/// So a type with such an alias is taken to have unknown members. It is not climbed to ancestors, and the places that pick by depth do not pick.
const RENAMED_AGAIN: &str = "x.local <> x.name AND instr(x.local, '.') = 0";

/// A step points to a type by (file, name). When a file has two or more classes of the same name and any of them is not at the file's top level
/// (a class defined inside a function, a class inside a class), the members and written types of that name cannot be told apart by class. Members and properties of such names are not read.
/// Several declarations of the same name at the top level are taken as one type (TypeScript declaration merging).
/// What this condition reads is also part of the fingerprint `shape` in `index.rs`.
// ponytail: among same-named classes, the one visible from the call site is not picked. Picking would need a type to point to one definition, not a (file, name).
/// Java's enum, record and annotation types count too. An enum counts only in a file with a package row (Java), so TypeScript enums change nothing (`shape` reads the same).
const APART: &str = "NOT EXISTS (SELECT 1 FROM symbol a CROSS JOIN symbol b ON b.file = a.file AND b.name = a.name AND b.id <> a.id
                        AND (b.kind IN ('class', 'interface', 'record', 'annotation') OR b.kind = 'enum' AND EXISTS (SELECT 1 FROM export g WHERE g.file = b.file AND g.name = ''))
                      WHERE a.file = w.file AND a.name = w.name AND COALESCE(a.binding, '') NOT IN ('module', 'type')
                        AND (a.kind IN ('class', 'interface', 'record', 'annotation') OR a.kind = 'enum' AND EXISTS (SELECT 1 FROM export g WHERE g.file = a.file AND g.name = '')))";

/// Steps still climb to ancestors from such names. A step climbs only when no class of that name has the member, so if every class has the same ancestors the answer is the same.
/// If a different ancestor is written at the same place (rank), the classes have different ancestors, so the step does not climb. Languages without order (rank 0) climb only when there is one ancestor.
// ponytail: classes that differ only in how many ancestors they name (A(X) and A(X, Y)) are not told apart. Members found in X give the same answer, and code calling a member only Y has from A(X) does not run.
const AGREED: &str = "NOT EXISTS (SELECT 1 FROM typed p CROSS JOIN typed q ON q.file = p.file AND q.holder = p.holder AND q.name = '' AND q.rank = p.rank AND q.type <> p.type
                       WHERE p.file = w.file AND p.holder = w.name AND p.name = '')";

/// The front of the text appended to trail when a marked step w (second bit of far) takes the name `{name}` found on its type as the shallowest. Its definition (0 for a property) and `;` follow, and END closes it.
const TOOK: &str = "CASE WHEN (w.far & 2) = 0 THEN w.trail ELSE w.trail || w.ofile || '|' || w.oname || '|' || {name} || '|' || w.file || '|' || w.name || '|' || ";

/// 2 (the second bit of far) if the ancestor row t the step climbs is an embedded ancestor and its holder also names another type as an ancestor. Otherwise 0.
const WIDE: &str = "2 * (t.rank = {nested} AND EXISTS (SELECT 1 FROM typed y WHERE y.file = t.file AND y.holder = t.holder AND y.name = '' AND y.type <> t.type))";

/// One call settled by following written types: the call, the linked definition, the (holder, name) of the definition enclosing the call, the form `confirmed` gives, the calling file, and the file of the definition.
type Typed = (i64, i64, Option<String>, Option<String>, Confirmed, i64, i64);

/// The range of calls to look at.
#[derive(Clone, Copy)]
enum Scope<'a> {
    Everything,
    /// Calls of this name, and the calls that produced the values those calls are made on.
    Named(&'a str),
    /// Calls in the files listed in the temporary table chunk. A call that produced an object value is in the same file, so the set is closed per file.
    Chunk,
}

/// Where the steps a walk starts from end in `THROUGH_TYPE`. For a chunk they are collected first, into temp.started: each step of the walk opens the cursors of every branch, and opening one passes over all cursors the
/// statement holds in the same database, those of the branches already done included.
const STARTED: &str = "/* started */";
/// Where they begin.
const WALK: &str = "walk(call, member, file, name, field, ofile, oname, far, trail, apart) AS (";
/// Ends a WITH list that has a comma after its last table.
const NONE: &str = "none(x) AS (SELECT NULL)";

/// The table from which `Scope::Chunk` picks calls.
const CHUNK: &str = "temp.chunk q CROSS JOIN call c ON c.file = q.file";

/// Calls settled by following written types.
fn through_type(db: &Connection, scope: Scope) -> rusqlite::Result<Vec<Typed>> {
    // Every overload choice and class chain below reads this snapshot; types read by an earlier call may be stale.
    overload::forget();
    READ.with(|read| read.take());
    // Calls without a written object (most bare calls) cannot start a walk. If they are not dropped up front, every branch that picks starting points reads them again.
    const NEED: &str = "need(id) AS (
        SELECT c.id FROM call c WHERE c.name = ?1 AND (c.value IS NOT NULL OR c.via IS NOT NULL OR c.receiver IS NOT NULL)
        UNION
        SELECT c.value FROM need n CROSS JOIN call c ON c.id = n.id WHERE c.value IS NOT NULL
    ),";
    const ONWARD: &str = " AND (c.name = ?1 OR EXISTS (SELECT 1 FROM call x WHERE x.value = c.id))";
    let (need, calls, onward, asked, name) = match scope {
        Scope::Named(name) => (NEED, "need n CROSS JOIN call c ON c.id = n.id", ONWARD, " AND w.member = ?1", Some(name)),
        Scope::Everything => ("", "call c", "", "", None),
        Scope::Chunk => ("", CHUNK, "", "", None),
    };
    const FIRST: &str = "CASE instr(w.field, '.') WHEN 0 THEN w.field ELSE substr(w.field, 1, instr(w.field, '.') - 1) END";
    // ponytail: in an index without package rows, every call scans all exported names (2ms in vscode). If that hurts, read it once per connection.
    // An index holding only those rows (`WHERE name = ''`) would avoid the scan, but with one the first index of outline was 1% longer.
    let packaged: bool = db.prepare_cached("SELECT EXISTS (SELECT 1 FROM export WHERE name = '')")?.query_row([], |row| row.get(0))?;
    // Check whether the index actually contains `passes = 1` (TypeScript generic pass-through) or `params` (Java overloads) before emitting those branches.
    // On single-symbol queries (`Scope::Named`), skip whole-table scans when `!packaged`.
    let named_scope = matches!(scope, Scope::Named(_));
    let (passes, java): (u8, bool) = match (packaged, named_scope) {
        (true, _) => db.prepare_cached("SELECT COALESCE(max(passes), 0), COALESCE(max(params IS NOT NULL), 0) FROM symbol")?.query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?,
        (false, false) => (db.prepare_cached("SELECT COALESCE(max(passes), 0) FROM symbol")?.query_row([], |row| row.get(0))?, false),
        (false, true) => (7, false),
    };
    // A chunk of files none of which is Java judges as an index without Java. Its calls cannot reach a Java file, so the Java-only parts of the walk below find nothing for them
    // (no gated static method in a file with a package row, `free` is set on Java calls only, and the trail's extra steps are read for Java callers only),
    // and `outward`, `holder_typed` and `imported_typed` keep Java callers only. vscode's two Java fixture files made every chunk judge as Java.
    // Similarly, only Go attaches methods to a type from sibling files (`SIBLING`) or declares package type aliases (`RENAMED`/`BRIDGE`).
    // A chunk with no Go files cannot reach Go types, so those branches and CTE materializations are skipped on pure Java and non-Go chunks.
    let (java_files, go_files, py_files, ts_files, rust_files, many) = match scope {
        Scope::Chunk => {
            let paths: Vec<String> = db
                .prepare_cached("SELECT f.path FROM temp.chunk q CROSS JOIN file f ON f.id = q.file")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<_, _>>()?;
            let java_files = paths.iter().any(|path| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java)));
            let go_files = paths.iter().any(|path| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Go)));
            let py_files = paths.iter().any(|path| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Python)));
            let ts_files = paths.iter().any(|path| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Oxc)));
            let rust_files = paths.iter().any(|path| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Rust)));
            let many = db.prepare_cached(&format!("SELECT count(*) > {GATHER} FROM {CHUNK}"))?.query_row([], |row| row.get(0))?;
            (java_files, go_files, py_files, ts_files, rust_files, many)
        }
        Scope::Everything => {
            let rust_like = lang::sql_like("path", lang::Resolver::Rust);
            let rust_files: bool = db.prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM file WHERE {rust_like})"))?.query_row([], |row| row.get(0))?;
            (true, true, true, true, rust_files, true)
        }
        Scope::Named(_) => {
            let rust_like = lang::sql_like("path", lang::Resolver::Rust);
            let rust_files: bool = db.prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM file WHERE {rust_like})"))?.query_row([], |row| row.get(0))?;
            (true, true, true, true, rust_files, false)
        }
    };
    let java = java && java_files;
    let passing = passes > 0 && (ts_files || rust_files);
    // Whether a call is dropped with the ancestor its value came from (`gone` below) is read from the rows of the call that made the value, so with Python files the asked name is picked out after that.
    let asked = if named_scope && db.prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM file WHERE {})", lang::sql_like("path", lang::Resolver::Python)))?.query_row([], |row| row.get(0))? { "" } else { asked };
    let cross_file = packaged && go_files;
    // Only pay for Python multi-return `@overload` checks, dotted wildcard imports, and uppercase factory functions when present.
    // On single-symbol queries (`Scope::Named`), skip whole-table scans and use inline/NOT MATERIALIZED lookups over the small `need` set instead.
    let has_multi_ret = py_files
        && !packaged
        && (named_scope
            || db
                .prepare_cached(
                    "SELECT EXISTS (SELECT 1 FROM symbol a CROSS JOIN symbol b ON b.file = a.file AND b.name = a.name AND b.container IS a.container AND b.binding IS a.binding AND b.returns IS NOT NULL AND b.returns <> a.returns WHERE a.kind IN ('function', 'method') AND a.params IS NULL AND a.returns IS NOT NULL)",
                )?
                .query_row([], |row| row.get::<_, bool>(0))?);
    let has_dotted_star = py_files
        && !packaged
        && (named_scope
            || db.prepare_cached("SELECT EXISTS (SELECT 1 FROM import WHERE def_name = '*' AND instr(local, '.') > 0)")?.query_row([], |row| row.get::<_, bool>(0))?);
    let has_factory = py_files
        && !packaged
        && (named_scope
            || db
                .prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE kind = 'function' AND binding = 'module' AND returns IS NOT NULL AND returns <> '@this' AND (substr(name, 1, 1) BETWEEN 'A' AND 'Z' OR substr(name, 1, 2) BETWEEN '_A' AND '_Z'))")?
                .query_row([], |row| row.get::<_, bool>(0))?);
    // With Java: a static method that a value came from (`X.f().g()`) passes the overload gate, as in THROUGH_HOLDER_ONLY.
    // Each step from a method's returned value is written into the trail (start, the call that made the value, the type the walk went on from), so `through_type` can check that the method Java chooses there returns that type.
    // The type is written because a field read on the value (`f().x.g()`) moves the walk to another type before the next step starts.
    // The method itself is not written: same-named overloads returning one type then stay one walk row (with it, commons-lang's fluent chains multiplied rows per overload).
    let gated = if java { format!(" AND {}", THROUGH_HOLDER_ONLY.replace("c.", "k.")) } else { String::new() };
    // With Java: a value from a statically imported method (`m().f()`) comes from the method that call links to (STATIC_IMPORTED), under the same conditions.
    let imported = match java {
        true => format!(
            "\n        UNION\n        SELECT c.id, s.id FROM {calls} CROSS JOIN call k ON k.id = c.value CROSS JOIN {}\n         WHERE c.value IS NOT NULL AND {}",
            STATIC_IMPORTED.replace("c.", "k.").replacen("import i\n    JOIN call c ON", "import i ON", 1),
            STATIC_IMPORTED_ONLY.replace("c.", "k.")
        ),
        false => String::new(),
    };
    let took = TOOK.replace("{name}", "w.member");
    let took = match java {
        true => took.replacen(
            "THEN w.trail ELSE",
            "THEN w.trail || COALESCE(w.ofile, w.file) || '|' || COALESCE(w.oname, w.name) || '|' || w.call || '|' \
             || CASE WHEN s.returns = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, s.file) END || '|' \
             || CASE WHEN s.returns = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, s.returns) END || ';' ELSE",
            1,
        ),
        false => took,
    };
    let sibling = SIBLING.replace("{packaged}", if cross_file { "" } else { "0 AND " });
    // SIBLINGS avoids scanning Java's dense same-package empty-spec imports on every walk row in mixed Go+Java chunks.
    // On pure Go chunks (no Java files), direct indexed SIBLING lookups via import_by_package are faster; on chunks with no Go files, cross_file is false and the branch is skipped.
    let (kept, siblings) = if cross_file && java && many { (SIBLING_KEPT.to_string(), format!("{SIBLINGS}, ")) } else { (sibling.clone(), String::new()) };
    let bridge = if cross_file { BRIDGE.replace("{kept}", "MATERIALIZED") } else { "bridge(file, local, def_file, def_name) AS (SELECT 0, '', 0, '' WHERE 0)".to_string() };
    let renamed = RENAMED.replace("{packaged}", if cross_file { "" } else { "0 AND " });
    let aliased = format!("{renamed}\n          CROSS JOIN symbol s ON {HELD}");
    // Before climbing to ancestors, also check whether the member is outside the file that defines the type. In chunks without Go files this condition is not written at all, so steps pay nothing for it.
    let elsewhere = if cross_file { format!(" OR EXISTS (SELECT 1 FROM (SELECT 1) {kept}) OR EXISTS (SELECT 1 FROM (SELECT 1) {renamed} WHERE {RENAMED_AGAIN} OR EXISTS (SELECT 1 FROM symbol s WHERE {HELD}))") } else { String::new() };
    // For Python `@overload` sets returning several types (e.g. Query / RowReturningQuery), bit 2 of `far` (`4`) marks steps through them,
    // and `multi_ret_ok` verifies every alternative return type resolves to an in-repo class (so unread/external alternatives never produce false positives).
    let (multi_ret, multi_ret_ok) = if !has_multi_ret {
        ("0", "")
    } else {
        (
            "4 * (s.params IS NULL AND EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.container IS s.container AND o.name = s.name AND o.binding IS s.binding AND o.returns IS NOT NULL AND o.returns <> s.returns))",
            " AND (s.params IS NOT NULL OR NOT EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.container IS s.container AND o.name = s.name AND o.binding IS s.binding AND o.returns IS NOT NULL AND o.returns <> s.returns AND o.returns <> '@this' AND NOT EXISTS (SELECT 1 FROM symbol d WHERE d.file = o.file AND d.name = o.returns AND d.kind = 'class') AND NOT EXISTS (SELECT 1 FROM import oi CROSS JOIN export oe ON oe.file = oi.def_file AND oe.name = oi.def_name AND oe.from_name IS NULL AND oe.local IS NOT NULL CROSS JOIN symbol d ON d.file = oe.file AND d.name = oe.local AND d.kind = 'class' WHERE oi.file = o.file AND oi.local = o.returns)))",
        )
    };
    // Python: a function returning a type variable its own parameter is written with (`passes`) gives back the type it was handed. What the variable is bound by (an ancestor row of a name that is no class) is only what that type descends from.
    let returned_ok = if py_files {
        format!("{multi_ret_ok} AND (s.passes = 0 OR NOT EXISTS (SELECT 1 FROM file y WHERE y.id = s.file AND {}) OR NOT EXISTS (SELECT 1 FROM typed v WHERE v.file = COALESCE(e.file, s.file) AND v.holder = COALESCE(e.local, s.returns) AND v.name = '' AND v.rank <> {SAME} AND NOT EXISTS (SELECT 1 FROM symbol d WHERE d.file = v.file AND d.name = v.holder AND d.kind = 'class')))", lang::sql_like("y.path", lang::Resolver::Python))
    } else {
        multi_ret_ok.to_string()
    };
    let factories_cte = match (has_factory, named_scope) {
        (true, false) => "factories(file, name, to_file, to_name) AS MATERIALIZED (SELECT s.file, s.name, COALESCE(e.file, s.file), COALESCE(e.local, s.returns) FROM symbol s LEFT JOIN import i ON i.file = s.file AND i.local = s.returns LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL WHERE s.kind = 'function' AND s.binding = 'module' AND s.returns IS NOT NULL AND s.returns <> '@this' AND (substr(s.name, 1, 1) BETWEEN 'A' AND 'Z' OR substr(s.name, 1, 2) BETWEEN '_A' AND '_Z')), ",
        (true, true) => "factories(file, name, to_file, to_name) AS NOT MATERIALIZED (SELECT s.file, s.name, COALESCE(e.file, s.file), COALESCE(e.local, s.returns) FROM symbol s LEFT JOIN import i ON i.file = s.file AND i.local = s.returns LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL WHERE s.kind = 'function' AND s.binding = 'module' AND s.returns IS NOT NULL AND s.returns <> '@this' AND (substr(s.name, 1, 1) BETWEEN 'A' AND 'Z' OR substr(s.name, 1, 2) BETWEEN '_A' AND '_Z')), ",
        (false, _) => "",
    };
    let dotted_star_cte = match (has_dotted_star, named_scope) {
        (true, false) => "dotted_star(file, local, def_file) AS MATERIALIZED (SELECT file, local, def_file FROM import WHERE def_name = '*' AND instr(local, '.') > 0), ",
        (true, true) => "dotted_star(file, local, def_file) AS NOT MATERIALIZED (SELECT file, local, def_file FROM import WHERE def_name = '*' AND instr(local, '.') > 0), ",
        (false, _) => "",
    };
    let (via_file, via_name, via_apart, factory_join) = if has_factory {
        (
            "COALESCE(fa.to_file, e.file, c.file)",
            "COALESCE(fa.to_name, e.local, c.via)",
            "CASE WHEN fa.to_file IS NOT NULL THEN {apart_of_factory} ELSE {apart_of_via} END",
            "\n          LEFT JOIN factories fa ON fa.file = COALESCE(e.file, c.file) AND fa.name = COALESCE(e.local, c.via)",
        )
    } else {
        ("COALESCE(e.file, c.file)", "COALESCE(e.local, c.via)", "{apart_of_via}", "")
    };
    let py_like_pf = lang::sql_like("pf.path", lang::Resolver::Python);
    let (via_not_super, py_super, py_class) = if py_files {
        (" AND NOT (c.lexical = 0 AND c.outer IS 'super')", PY_SUPER, PY_CLASS.replace("{py_like_pf}", &py_like_pf))
    } else {
        ("", "", String::new())
    };
    let py_dotted_star = if has_dotted_star { PY_DOTTED_STAR } else { "" };
    let (passing_seed, passing_walk) = if passing { (PASSING_SEED, if ts_files { PASSING_WALK } else { "" }) } else { ("", "") };
    let (given_seed, given_walk) = if passing && ts_files { (if passes >= 6 { GIVEN_SEED } else { "" }, if passes == 7 { GIVEN_WALK } else { "" }) } else { ("", "") };
    let given_ok = if passing { GIVEN_OK } else { "" };
    // Rust writes that type in the call (`x.find::<T>()`), and the step through what a member returned takes it from there: one more branch is paid on every step.
    let (gives_file, gives) = if passing && !ts_files {
        ("CASE WHEN s.passes = 1 THEN c.file ELSE s.file END", "CASE WHEN s.passes = 1 THEN (SELECT k.arg FROM call k WHERE k.id = w.call) ELSE s.returns END")
    } else {
        ("s.file", "s.returns")
    };
    let static_class = if ts_files { STATIC_CLASS.replace("{oxc_like_sf}", &lang::sql_like("sf.path", lang::Resolver::Oxc)) } else { String::new() };
    let named_select = if ts_files { NAMED_SELECT } else { "" };
    let (cross_walk, cross_select) = if cross_file { (CROSS_WALK, CROSS_SELECT) } else { ("", "") };
    let made_seed = if cross_file { MADE_SEED.replace("{made}", &MADE.to_string()) } else { String::new() };
    let rust_like_f = lang::sql_like("f.path", lang::Resolver::Rust);
    let rust_like_rf = lang::sql_like("rf.path", lang::Resolver::Rust);
    let (rust_ctes, rust_made, rust_type, rust_elsewhere, rust_walk, rust_select) = if rust_files {
        (
            RUST_CTES.replace("{rust_like_f}", &rust_like_f),
            format!("{RUST_MADE}{RUST_PATH_MADE}"),
            RUST_TYPE.replace("{rust_like_rf}", &rust_like_rf),
            RUST_ELSEWHERE.replace("{rust_like_rf}", &rust_like_rf),
            RUST_WALK.replace("{rust_yields}", RUST_YIELDS),
            RUST_SELECT.replace("{rust_yields}", RUST_YIELDS),
        )
    } else {
        (String::new(), String::new(), String::new(), String::new(), String::new(), String::new())
    };
    let (wide, held) = (WIDE.replace("{nested}", &NESTED.to_string()), TOOK.replace("{name}", "t.name"));
    // APART is evaluated once per step row for that row's type (apart). Evaluating it per branch costs as many times as there are branches for every step row.
    let apart_of = |file: &str, name: &str| APART.replace("w.file", file).replace("w.name", name);
    let apart_of_filled = apart_of("fg.file", "fg.name");
    // A chunk mixing in a few scripts (Django's admin) would pay the path branches on every step of its Python calls, so they are added only when some script holds such a path:
    // a variable's call (`T.p.m()`) or an object's property written as a name alone (`.x`, Role::MemberNamed).
    let has_held_path = ts_files
        && (named_scope
            || db
                .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM file f CROSS JOIN typed t ON t.file = f.id AND (t.holder = '' AND t.type LIKE '%()' OR t.type LIKE '.%') WHERE {})", lang::sql_like("f.path", lang::Resolver::Oxc)))?
                .query_row([], |row| row.get::<_, bool>(0))?);
    const START: &str = "substr(w.name, 1, instr(w.name, '/') - 1)";
    let (held_value, held_type, held_from_walk, held_from_seed) = if py_files {
        (
            HELD_VALUE.replace("{apart_of_start}", &apart_of("COALESCE(e.file, w.file)", &format!("COALESCE(e.local, {START})"))).replace("{start}", START)
                .replace("{plain}", &lang::PYTHON_PLAIN_BASES.iter().map(|base| format!("'{base}'")).collect::<Vec<_>>().join(", "))
                .replace("{lacking}", "COALESCE(CASE WHEN {first} LIKE '%()' THEN substr({first}, 1, length({first}) - 2) ELSE {first} END, w.member)"),
            " OR instr(t.type, '/') > 0",
            "CASE WHEN instr(s.returns, '/') > 0 THEN COALESCE(w.ofile, w.file) END, CASE WHEN instr(s.returns, '/') > 0 THEN COALESCE(w.oname, w.name) END",
            "CASE WHEN instr(s.returns, '/') > 0 THEN s.file END, CASE WHEN instr(s.returns, '/') > 0 THEN s.container END",
        )
    } else {
        (String::new(), "", "NULL, NULL", "NULL, NULL")
    };
    let (held_path, method_stop) = if has_held_path || py_files {
        (
            if !has_held_path { String::new() } else { HELD_PATH.replace("{apart_of_held}", &apart_of("COALESCE(e.file, t.file)", "COALESCE(e.local, substr(t.type, 1, instr(t.type, '.') - 1))")) },
            " OR {first} LIKE '%()' AND EXISTS (SELECT 1 FROM symbol m WHERE m.file = w.file AND m.container = w.name AND m.name = substr({first}, 1, length({first}) - 2) AND m.binding IN ('member', 'shared'))",
        )
    } else {
        (String::new(), "")
    };
    let (filled_join, filled_ok, filled_file, filled_name, filled_apart) = if ts_files {
        (FILLED.replace("{of}", "s.returns").replace("{arg}", "xf.name").replace("{kinds}", "'class', 'interface', 'type'"), " AND (fg.id IS NOT NULL OR s.returns NOT LIKE '<%')", "WHEN fg.id IS NOT NULL THEN fg.file ", "WHEN fg.id IS NOT NULL THEN fg.name ", format!("WHEN fg.id IS NOT NULL THEN {apart_of_filled} "))
    } else {
        (String::new(), "", "", "", String::new())
    };
    let super_file = "CASE WHEN sd.id IS NOT NULL THEN c.file ELSE COALESCE(e.file, c.file) END";
    let super_name = "CASE WHEN sd.id IS NOT NULL THEN c.via ELSE COALESCE(e.local, c.via) END";
    let agreed_of_super_via = AGREED.replace("w.file", super_file).replace("w.name", super_name);
    let twice = py_files && matches!(scope, Scope::Chunk);
    let fill = |held_value: &str, opened: &str| THROUGH_TYPE
        .replace("{opened}", opened)
        .replace("{via_file}", via_file)
        .replace("{via_name}", via_name)
        .replace("{via_apart}", via_apart)
        .replace("{factory_join}", factory_join)
        .replace("{via_not_super}", via_not_super)
        .replace("{py_super}", py_super)
        .replace("{py_dotted_star}", py_dotted_star)
        .replace("{py_class}", &py_class)
        .replace("{static_class}", &static_class)
        .replace("{filled_join}", &filled_join)
        .replace("{held_path}", &format!("{held_path}{given_walk}"))
        .replace("{filled_class}", &FILLED.replace("{of}", "substr(t.type, 2)").replace("{arg}", "substr(xf.name, 2)").replace("{kinds}", "'class'"))
        .replace("{apart_of_filled}", &apart_of_filled)
        .replace("{held_value}", held_value)
        .replace("{held_type}", held_type)
        .replace("{held_from_walk}", held_from_walk)
        .replace("{held_from_seed}", held_from_seed)
        .replace("{method_stop}", method_stop)
        .replace("{filled_ok}", filled_ok)
        .replace("{filled_file}", filled_file)
        .replace("{filled_name}", filled_name)
        .replace("{filled_apart}", &filled_apart)
        .replace("{given_ok}", given_ok)
        .replace("{passing_seed}", &format!("{passing_seed}{given_seed}"))
        .replace("{made_seed}", &made_seed)
        .replace("{passing_walk}", passing_walk)
        .replace("{started}", STARTED)
        .replace("{arg_class}", ARG_CLASS)
        .replace("{cross_walk}", cross_walk)
        .replace("{named_select}", named_select)
        .replace("{cross_select}", cross_select)
        .replace("{rust_made}", &rust_made)
        // `Alias::new()` climbs from the alias to the type that has the function. Only for a call written on a name: a value's method is never a static one.
        .replace("{rust_static}", &if rust_files { format!(" OR s.binding = 'static' AND EXISTS (SELECT 1 FROM call rk CROSS JOIN file rf ON rf.id = s.file AND {rust_like_rf} WHERE rk.id = w.call AND rk.receiver IS NOT NULL)") } else { String::new() })
        .replace("{made_field}", if rust_files { "CASE WHEN c.value IS NOT NULL THEN c.field END" } else { "c.field" })
        .replace("{rust_type}", &rust_type)
        .replace("{rust_elsewhere}", &rust_elsewhere)
        .replace("{rust_walk}", &rust_walk)
        .replace("{rust_select}", &rust_select)
        .replace("{bridge}", &format!("{factories_cte}{dotted_star_cte}{siblings}{rust_ctes}{bridge}"))
        .replace("{held}", &held)
        .replace("{elsewhere}", &elsewhere)
        .replace("{need}", need)
        .replace("{calls}", calls)
        .replace("{first}", FIRST)
        .replace("{onward}", onward)
        .replace("{asked}", asked)
        .replace("{sibling}", &kept)
        .replace("{aliased}", &aliased)
        .replace("{agreed}", AGREED)
        .replace("{agreed_of_super_via}", &agreed_of_super_via)
        .replace("{wide}", &wide)
        .replace("{either}", &EITHER.to_string())
        .replace("{took}", &took)
        .replace("{gated}", &gated)
        .replace("{imported}", &imported)
        .replace("{multi_ret}", multi_ret)
        .replace("{multi_ret_ok}", &returned_ok)
        .replace("{apart_of_via}", &apart_of("COALESCE(e.file, c.file)", "COALESCE(e.local, c.via)"))
        .replace("{apart_of_factory}", &apart_of("fa.to_file", "fa.to_name"))
        .replace("{apart_of_super_via}", &apart_of(super_file, super_name))
        .replace("{apart_of_super}", &apart_of("COALESCE(te.file, t.file)", "COALESCE(te.local, t.type)"))
        .replace("{apart_of_gives}", &apart_of(&format!("COALESCE(e.file, {gives_file})"), &format!("COALESCE(e.local, {gives})")))
        .replace("{gives_file}", gives_file)
        .replace("{gives}", gives)
        .replace("{apart_of_returns}", &apart_of("COALESCE(e.file, s.file)", "COALESCE(e.local, s.returns)"))
        .replace("{apart_of_self_class}", &apart_of("s.file", "s.name"))
        .replace("{apart_of_static}", &apart_of("s.file", "s.name"))
        .replace("{apart_of_given}", &apart_of(&format!("COALESCE(e.file, {GIVEN_FILE})"), &format!("COALESCE(e.local, {GIVEN})")))
        .replace("{given_file}", GIVEN_FILE)
        .replace("{given}", GIVEN)
        .replace("{apart_of_arg}", &apart_of("COALESCE(e.file, k.file)", "COALESCE(e.local, trim(k.arg, '<>^'))"))
        .replace("{apart_of_class}", &apart_of("w.file", FIRST))
        .replace("{apart_of_type}", &apart_of("COALESCE(e.file, t.file)", "COALESCE(e.local, t.type)"))
        .replace("{apart_of_rb_type}", &apart_of("COALESCE(e.file, rb.file)", "COALESCE(e.local, rb.type)"));
    // The walk of `sql` starting from the rows of a temporary table instead of its own.
    let start_from = |sql: &str, table: &str| {
        let (starts, steps) = sql.split_once(STARTED).expect("the starting rows end here");
        let (before, starts) = starts.split_once(WALK).expect("the walk starts here");
        (before.to_string(), starts.to_string(), format!("{before}{WALK}SELECT * FROM temp.{table}{steps}"))
    };
    let walks = |held_value: &str, opened: &str| -> rusqlite::Result<String> {
        let sql = fill(held_value, opened);
        if !matches!(scope, Scope::Chunk) {
            return Ok(sql);
        }
        let (before, starts, sql) = start_from(&sql, "started");
        db.prepare_cached("DELETE FROM temp.started")?.execute([])?;
        // All rows, in the order the walk would take them itself. The walk drops the repeated ones.
        db.prepare_cached(&format!("{before}{NONE} INSERT INTO temp.started {}", starts.replace("\n        UNION\n", "\n        UNION ALL\n")))?.execute([])?;
        Ok(sql)
    };
    // (settled call, class the climb started from, class where the member was found, the step's mark (far), what was taken as shallowest on the way (trail))
    // The first bit of the mark means a member found outside the file defining the type, or a value such a member returned; the second bit means a climb from a type with two or more embedded ancestors.
    // The last items are the call's argument count (Java's overload gate in `inherited`) and argument types (`overload.rs`).
    type Climbed = (Typed, Option<(i64, String)>, String, i64, Option<String>, Option<usize>, Option<String>);
    let climbed = |row: &rusqlite::Row| -> rusqlite::Result<Climbed> {
        let lines: (usize, usize) = (row.get(9)?, row.get(10)?);
        let confirmed = (row.get(2)?, row.get(3)?, row.get(6)?, row.get(11)?, row.get(7)?, row.get(8)?, Some(lines));
        let origin: Option<i64> = row.get(14)?;
        let typed = (row.get(0)?, row.get(1)?, row.get(4)?, row.get(5)?, confirmed, row.get(12)?, row.get(13)?);
        Ok((typed, origin.zip(row.get::<_, Option<String>>(15)?), row.get(16)?, row.get(17)?, row.get(18)?, row.get(19)?, row.get(20)?))
    };
    let mut rows: Vec<Climbed> = Vec::new();
    if twice {
        db.execute_batch("CREATE TEMP TABLE IF NOT EXISTS opened (call, member, file, name, field, ofile, oname, far, trail, apart); DELETE FROM opened;")?;
        let mut open = db.prepare_cached("INSERT INTO temp.opened VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)")?;
        let (mut some, mut first) = (false, db.prepare_cached(&walks("", OPENED)?)?);
        let mut found = first.query([])?;
        while let Some(row) = found.next()? {
            if row.get::<_, Option<i64>>(1)?.is_some() {
                rows.push(climbed(row)?);
                continue;
            }
            // (call, member, file, name, field, ofile, oname, far, trail, apart) as OPENED places them.
            open.execute(rusqlite::params_from_iter([0, 6, 13, 16, 4, 14, 15, 17, 18, 19].map(|at| row.get::<_, rusqlite::types::Value>(at)).into_iter().collect::<Result<Vec<_>, _>>()?))?;
            some = true;
        }
        if some {
            let (_, _, sql) = start_from(&fill(&held_value, ""), "opened");
            for row in db.prepare_cached(&sql)?.query_map([], climbed)? {
                rows.push(row?);
            }
        }
    } else {
        rows.extend(db.prepare_cached(&walks(&held_value, "")?)?.query_map(rusqlite::params_from_iter(name), climbed)?.collect::<Result<Vec<_>, _>>()?);
    }
    // For Java methods, keep only the one definition chosen by Java's rules (`inherited`), not what the walk found. With no type the climb started from, it started at the type the member was found in.
    let mut java: HashMap<i64, Option<&lang::Lang>> = HashMap::new();
    let mut picked: HashMap<((i64, String), String, Option<usize>), (Option<i64>, bool)> = HashMap::new();
    let mut typed_pick: HashMap<(((i64, String), String, Option<usize>), i64, usize, String), Option<i64>> = HashMap::new();
    let mut kept = Vec::with_capacity(rows.len());
    for (typed, origin, class, _, trail, given, args) in &rows {
        let Some(lang) = *java.entry(typed.6).or_insert_with(|| lang::of(&typed.4.4).filter(|lang| matches!(lang.resolver, lang::Resolver::Java))) else {
            kept.push(true);
            continue;
        };
        let start = origin.clone().unwrap_or_else(|| (typed.6, class.clone()));
        // Each step the walk took from a method's returned value (`{took}`, oldest first): the method Java chooses for the call that made the value must return the type the walk went on from.
        // Each step carries its call's argument types (file, line, types), for the choice below.
        let mut steps: Vec<(((i64, String), String, Option<usize>), Option<overload::Args>)> = Vec::new();
        let mut next: Vec<(i64, String)> = Vec::new();
        let mut whole = true;
        for step in trail.iter().flat_map(|trail| trail.split_terminator(';')) {
            let [ofile, oname, call, rfile, rname] = step.split('|').collect::<Vec<_>>()[..] else { continue };
            let (Ok(ofile), Ok(call), Ok(rfile)) = (ofile.parse(), call.parse::<i64>(), rfile.parse()) else {
                whole = false;
                continue;
            };
            next.push((rfile, rname.to_string()));
            let (name, given, file, line, types): (String, Option<usize>, i64, usize, Option<String>) = db
                .prepare_cached("SELECT name, arity, file, line, args FROM call WHERE id = ?1")?
                .query_row([call], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?;
            steps.push((((ofile, oname.to_string()), name, given), types.map(|types| overload::Args { file, line, types, origin: Some((ofile, oname.to_string())) })));
        }
        let last = args.as_ref().map(|types| overload::Args { file: typed.5, line: typed.4.1, types: types.clone(), origin: Some(start.clone()) });
        for ((key, call), then) in steps.into_iter().zip(next).chain([(((start.clone(), typed.4.5.clone(), *given), last), (0, String::new()))]) {
            if !whole {
                break;
            }
            if !picked.contains_key(&key) {
                let mut several = false;
                let pick = inherited(db, lang.implicit, &key.0, &key.1, key.2, &mut false, None, &mut several)?;
                picked.insert(key.clone(), (pick, several));
            }
            let mut pick = picked[&key].0;
            // Several signatures fit the argument count: the argument types may choose one (`overload.rs`). Chosen per call, since the types are the call's.
            if let ((None, true), Some(call)) = (picked[&key], call) {
                let again = (key.clone(), call.file, call.line, call.types.clone());
                if !typed_pick.contains_key(&again) {
                    let chosen = inherited(db, lang.implicit, &key.0, &key.1, key.2, &mut false, Some(&call), &mut false)?;
                    typed_pick.insert(again.clone(), chosen);
                }
                pick = typed_pick[&again];
            }
            let Some(pick) = pick else {
                whole = false;
                break;
            };
            // The last key is the call this row links: its method must be the one the walk found.
            whole &= if then.1.is_empty() {
                pick == typed.1
            } else {
                let ret = returned(db, pick)?;
                ret.contains(&then) || (ret.iter().any(|(_, n)| n == "@this") && key.0 == then)
            };
        }
        kept.push(whole);
    }
    let mut kept = kept.into_iter();
    rows.retain(|_| kept.next().unwrap_or(false));
    // A member found by climbing from a type with two or more embedded ancestors is kept only if it is the single one at the shallowest depth. A step that took anything wrongly as shallowest on the way (trail) is dropped too.
    // The pick is made once per (type the climb started from, name looked up).
    let mut nearest: HashMap<((i64, String), String), Option<((i64, String), Vec<i64>)>> = HashMap::new();
    let mut chosen = Vec::with_capacity(rows.len());
    for (typed, origin, _, far, trail, ..) in &rows {
        // (type the climb started from, name found, type found in (not checked if this step found the member), the member's definition, or 0 for a property)
        let mut took: Vec<((i64, String), String, Option<(i64, String)>, i64)> = Vec::new();
        let mut whole = trail.is_some();
        for step in trail.iter().flat_map(|trail| trail.split_terminator(';')) {
            let part: Vec<&str> = step.split('|').collect();
            match part[..] {
                [ofile, oname, name, file, at, id] => match (ofile.parse(), file.parse(), id.parse()) {
                    (Ok(ofile), Ok(file), Ok(id)) => took.push(((ofile, oname.to_string()), name.to_string(), Some((file, at.to_string())), id)),
                    _ => whole = false,
                },
                // Java's steps from a returned value, checked above.
                [_, _, _, _, _] => {}
                _ => whole = false,
            }
        }
        if let Some(origin) = origin.as_ref().filter(|_| far & 2 != 0) {
            took.push((origin.clone(), typed.4.2.clone(), None, typed.1));
        }
        for (origin, name, at, id) in took {
            let key = (origin, name);
            if !nearest.contains_key(&key) {
                let found = shallowest(db, &key.0, &key.1, &sibling, &aliased, &renamed)?;
                nearest.insert(key.clone(), found);
            }
            whole &= nearest[&key].as_ref().is_some_and(|(found, ids)| at.is_none_or(|at| at == *found) && if id == 0 { ids.is_empty() } else { ids.contains(&id) });
        }
        chosen.push(whole);
    }
    let mut chosen = chosen.into_iter();
    rows.retain(|_| chosen.next().unwrap_or(false));
    // A member found through a type that is one of several (fifth bit of far) is kept only if each of them finds that one definition.
    let mut agreed: HashMap<((i64, String), String), Option<i64>> = HashMap::new();
    let mut kept = Vec::with_capacity(rows.len());
    for (typed, origin, _, far, ..) in &rows {
        let Some(origin) = origin.as_ref().filter(|_| far & 16 != 0) else {
            kept.push(far & 16 == 0);
            continue;
        };
        let key = (origin.clone(), typed.4.5.clone());
        if !agreed.contains_key(&key) {
            let found = either(db, &key.0, &key.1)?;
            agreed.insert(key.clone(), found);
        }
        kept.push(agreed[&key] == Some(typed.1));
    }
    let mut kept = kept.into_iter();
    rows.retain(|_| kept.next().unwrap_or(false));
    // A call that, climbing from one class, found the member in two or more ancestors keeps only the earliest in the ancestor order.
    let mut found: HashMap<(i64, &(i64, String)), HashSet<(i64, &str)>> = HashMap::new();
    for (typed, origin, class, ..) in &rows {
        if let Some(origin) = origin {
            found.entry((typed.0, origin)).or_default().insert((typed.6, class));
        }
    }
    let mut orders: HashMap<(i64, String), Option<Vec<(i64, String)>>> = HashMap::new();
    for (&(_, origin), _) in found.iter().filter(|(_, classes)| classes.len() > 1) {
        if !orders.contains_key(origin) {
            let order = linear(db, origin, &mut Vec::new())?;
            orders.insert(origin.clone(), order);
        }
    }
    let mut first: HashMap<(i64, &(i64, String)), (i64, &str)> = HashMap::new();
    for (&(call, origin), classes) in found.iter().filter(|(_, classes)| classes.len() > 1) {
        let earliest = orders[origin].iter().flatten().find_map(|(file, name)| classes.iter().find(|class| **class == (*file, name.as_str())));
        if let Some(&class) = earliest {
            first.insert((call, origin), class);
        }
    }
    let mut stays: Vec<bool> = rows.iter().map(|(typed, origin, class, ..)| origin.as_ref().and_then(|origin| first.get(&(typed.0, origin))).is_none_or(|&first| first == (typed.6, class.as_str()))).collect();
    // The walk also went on from what the later ancestors' members return. A call made on that value goes with them, unless a member that stays returns the same type. (call, its definitions that went)
    let mut gone: HashMap<i64, HashSet<i64>> = HashMap::new();
    for (row, _) in rows.iter().zip(&stays).filter(|(_, stays)| !**stays) {
        gone.entry(row.0.0).or_default().insert(row.0.1);
    }
    while !gone.is_empty() {
        let mut left: HashMap<i64, HashSet<i64>> = HashMap::new();
        for (row, _) in rows.iter().zip(&stays).filter(|(row, stays)| **stays && gone.contains_key(&row.0.0)) {
            left.entry(row.0.0).or_default().insert(row.0.1);
        }
        let mut made_on: HashMap<i64, i64> = HashMap::new();
        for &value in gone.keys() {
            for call in db.prepare_cached("SELECT id FROM call WHERE value = ?1")?.query_map([value], |row| row.get::<_, i64>(0))? {
                made_on.insert(call?, value);
            }
        }
        let gives = |defs: Option<&HashSet<i64>>, start: &(i64, String)| -> rusqlite::Result<bool> {
            for &def in defs.into_iter().flatten() {
                if returned(db, def)?.contains(start) {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let mut next: HashMap<i64, HashSet<i64>> = HashMap::new();
        for (row, stays) in rows.iter().zip(&mut stays).filter(|(_, stays)| **stays) {
            let Some(value) = made_on.get(&row.0.0) else { continue };
            let start = row.1.clone().unwrap_or_else(|| (row.0.6, row.2.clone()));
            if gives(gone.get(value), &start)? && !gives(left.get(value), &start)? {
                *stays = false;
                next.entry(row.0.0).or_default().insert(row.0.1);
            }
        }
        gone = next;
    }
    let kept: Vec<&Climbed> = rows.iter().zip(&stays).filter(|(row, stays)| **stays && name.is_none_or(|name| row.0.4.2 == name)).map(|(row, _)| row).collect();
    // - Sibling/aliased Go calls (`far & 1 != 0`) are dropped when > 1 definition is reached (build-tag files).
    // - Rust calls reaching > 1 definition (generic impl specialization, `#[cfg]`, or overlapping trait impls) are dropped.
    // - Go calls (overlapping embedded interfaces) and calls stepping through multi-return-type Python `@overload` (`far & 4 != 0`)
    //   are kept only when all reached definitions belong to one `(def_file, container)`.
    // Skip allocation completely on chunks where neither cross-file Go, Rust, nor multi-return Python `@overload` can apply.
    let mut settled: Vec<Typed> = if !cross_file && !go_files && !rust_files && !has_multi_ret {
        kept.into_iter().map(|(typed, ..)| typed.clone()).collect()
    } else {
        let mut go_caller: HashMap<i64, bool> = HashMap::new();
        let mut rust_caller: HashMap<i64, bool> = HashMap::new();
        let mut reached: HashMap<i64, (HashSet<i64>, bool, HashSet<(i64, &str)>, bool)> = HashMap::new();
        for (typed, _, class, far, ..) in &kept {
            let is_go = go_files && *go_caller.entry(typed.5).or_insert_with(|| lang::of(&typed.4.0).is_some_and(|l| matches!(l.resolver, lang::Resolver::Go)));
            let is_rust = rust_files && *rust_caller.entry(typed.5).or_insert_with(|| lang::of(&typed.4.0).is_some_and(|l| matches!(l.resolver, lang::Resolver::Rust)));
            let check_owners = is_go || has_multi_ret;
            if !cross_file && !is_rust && !check_owners {
                continue;
            }
            let known = reached.entry(typed.0).or_default();
            if cross_file || is_rust {
                known.0.insert(typed.1);
                known.1 |= (far & 1 != 0) || is_rust;
            }
            if check_owners {
                known.2.insert((typed.6, class.as_str()));
                known.3 |= (far & 4 != 0) || is_go;
            }
        }
        kept.into_iter()
            .filter(|(typed, ..)| reached.get(&typed.0).is_none_or(|entry| (!entry.1 || entry.0.len() == 1) && (!entry.3 || entry.2.len() == 1)))
            .map(|(typed, ..)| typed.clone())
            .collect()
    };
    let linked: HashSet<i64> = settled.iter().map(|typed| typed.0).collect();
    if java_files {
        settled.extend(outward(db, scope, &linked)?);
        settled.extend(holder_typed(db, scope, &linked)?);
        settled.extend(imported_typed(db, scope)?);
        let linked: HashSet<i64> = settled.iter().map(|typed| typed.0).collect();
        settled.extend(valued(db, scope, &linked)?);
    }
    Ok(settled)
}

/// The one definition of `member` that every type `holder` is one of (rows of rank `EITHER`) finds, climbing all its ancestors as the walk resolves them (THROUGH_TYPE).
/// None if any of them finds none, two or more, or one another finds not. A type found again on the way is not climbed twice.
fn either(db: &Connection, holder: &(i64, String), member: &str) -> rusqlite::Result<Option<i64>> {
    const ONE_OF: &str = "SELECT COALESCE(e.file, t.file), COALESCE(e.local, t.type) FROM typed t
          LEFT JOIN import i ON i.file = t.file AND i.local = t.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE t.file = ?1 AND t.holder = ?2 AND t.name = '' AND t.rank = ?3";
    const FOUND: &str = "WITH RECURSIVE up(file, name) AS (
            SELECT ?1, ?2
            UNION
            SELECT COALESCE(e.file, t.file), COALESCE(e.local, t.type) FROM up u
              CROSS JOIN typed t ON t.file = u.file AND t.holder = u.name AND t.name = '' AND t.type <> ''
              LEFT JOIN import i ON i.file = t.file AND i.local = t.type
              LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL)
        SELECT DISTINCT s.id FROM up u CROSS JOIN symbol s ON s.file = u.file AND s.container = u.name AND s.name = ?3 AND s.binding IN ('member', 'shared')";
    let types: Vec<(i64, String)> = db.prepare_cached(ONE_OF)?.query_map(params![holder.0, holder.1, EITHER], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
    let mut agreed = None;
    for (file, name) in types {
        let found: Vec<i64> = db.prepare_cached(FOUND)?.query_map(params![file, name, member], |row| row.get(0))?.collect::<Result<_, _>>()?;
        match found[..] {
            [one] if agreed.is_none_or(|agreed| agreed == one) => agreed = Some(one),
            _ => return Ok(None),
        }
    }
    Ok(agreed)
}

/// Java calls made on another call's value (`T.f().g()`, `f().g()`, `f().x.g()`) that nothing above linked. The walk starts only from values whose method it settles itself,
/// so a value whose method only an overload choice by argument types, a lookup in an enclosing class's ancestors or a static import settles stops it.
/// The value's type is read from the call that makes it as `overload.rs` reads argument types (`value_type`), and the method is the one Java's rules choose there (`inherited`),
/// by argument types when several fit the count. These read only rows, so the answer does not depend on which calls are judged together.
fn valued(db: &Connection, scope: Scope, linked: &HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    // As in `outward`.
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    let (calls, asked, name) = match scope {
        Scope::Named(name) => ("call c", " AND c.name = ?1", Some(name)),
        Scope::Everything => ("call c", "", None),
        Scope::Chunk => (CHUNK, "", None),
    };
    let sql = format!(
        "SELECT c.id, c.file, f.path, c.line, c.value, c.field, c.name, c.arity, c.args FROM {calls} CROSS JOIN file f ON f.id = c.file
          WHERE c.lexical = 0 AND c.target IS NULL AND c.value IS NOT NULL AND c.receiver IS NULL AND c.via IS NULL{asked}"
    );
    type Row = (i64, i64, String, usize, i64, Option<String>, String, Option<usize>, Option<String>);
    let rows: Vec<Row> = db
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?)))?
        .collect::<Result<_, _>>()?;
    let mut java: HashMap<i64, Option<&lang::Lang>> = HashMap::new();
    let mut out = Vec::new();
    for (call, file, path, line, value, field, member, given, types) in rows {
        if linked.contains(&call) {
            continue;
        }
        let Some(lang) = *java.entry(file).or_insert_with(|| lang::of(&path).filter(|lang| matches!(lang.resolver, lang::Resolver::Java))) else { continue };
        let Some(origin) = overload::value_type(db, file, value, field.as_deref())? else { continue };
        let mut several = false;
        let mut def = inherited(db, lang.implicit, &origin, &member, given, &mut false, None, &mut several)?;
        if let (None, true, Some(types)) = (def, several, types) {
            let args = overload::Args { file, line, types, origin: Some(origin.clone()) };
            def = inherited(db, lang.implicit, &origin, &member, given, &mut false, Some(&args), &mut false)?;
        }
        let Some(def) = def else { continue };
        out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], |row| {
            let confirmed = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, Some((row.get(10)?, row.get(11)?)));
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, confirmed, row.get(12)?, row.get(13)?))
        })?);
    }
    Ok(out)
}

/// The types method `id` returns, resolved where it is declared as the walk resolves them (THROUGH_TYPE): (file, name) per row.
fn returned(db: &Connection, id: i64) -> rusqlite::Result<Vec<(i64, String)>> {
    db.prepare_cached(
        "SELECT COALESCE(e.file, s.file), COALESCE(e.local, s.returns) FROM symbol s
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE s.id = ?1 AND s.returns IS NOT NULL",
    )?
    .query_map([id], |row| Ok((row.get(0)?, row.get(1)?)))?
    .collect()
}

/// Java bare calls the walk left unlinked whose method is an enclosing class's. Java looks in the innermost class that has a method of that name, inherited ones included (JLS 15.12.1).
/// The extraction walk stopped at the first enclosing class with ancestors (the call's `via`). When `inherited` reads that class's whole chain and finds no method of that name, look in the class around it, and so on outward.
/// An unread class in the chain on the way means no link, as in `inherited`.
fn outward(db: &Connection, scope: Scope, linked: &HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    const AROUND: &str = "SELECT container FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation') AND line <= ?3 AND end_line >= ?3";
    const ONLY: &str = "SELECT id FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind = 'method'";
    // The type a name written in a file means: a type that file declares, or the one its import row resolves to. Two or more rows: not known.
    const ANONYMOUS: &str = "SELECT file, name FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation')
         UNION ALL SELECT e.file, e.local FROM import i CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL WHERE i.file = ?1 AND i.local = ?2";
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    let (calls, asked) = match scope {
        Scope::Named(_) => ("call c", " AND c.name = ?1"),
        Scope::Everything => ("call c", ""),
        Scope::Chunk => (CHUNK, ""),
    };
    let sql = format!(
        "SELECT c.id, c.file, f.path, c.line, c.via, c.name, c.arity, c.args, c.outer FROM {calls} CROSS JOIN file f ON f.id = c.file
          WHERE c.lexical = 1 AND c.target IS NULL AND c.receiver IS NULL AND c.via IS NOT NULL AND c.field IS NULL AND c.value IS NULL{asked}"
    );
    let name = match scope {
        Scope::Named(name) => Some(name),
        _ => None,
    };
    type Candidate = (i64, i64, String, usize, String, String, Option<usize>, Option<String>, Option<String>);
    let candidates: Vec<Candidate> = db
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?)))?
        .collect::<Result<_, _>>()?;
    let to_typed = |row: &rusqlite::Row| -> rusqlite::Result<Typed> {
        let confirmed = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, Some((row.get(10)?, row.get(11)?)));
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, confirmed, row.get(12)?, row.get(13)?))
    };
    let mut java: HashMap<i64, Option<&lang::Lang>> = HashMap::new();
    let mut looked: HashMap<((i64, String), String, Option<usize>), (Option<i64>, bool, bool)> = HashMap::new();
    let mut out = Vec::new();
    for (call, file, path, line, via, member, given, args, outer) in candidates {
        if linked.contains(&call) {
            continue;
        }
        let Some(lang) = *java.entry(file).or_insert_with(|| lang::of(&path).filter(|lang| matches!(lang.resolver, lang::Resolver::Java))) else { continue };
        // `via` must be a class around the call (a bare call's walk stops at one); a super(...) call names its superclass there.
        let mut at = via;
        // In an anonymous class body `via` is its T, resolved from this file. When T and all its ancestors were read and none has the name, Java looks in `outer` next.
        // An unread T (JDK, libraries) may have the name. The user's "only one" exception applies past it: link only to a method the class that has it declares alone under that name.
        // A name Object has is always the anonymous class's own.
        // `outer` lists the T of each further anonymous class around, then the class around the outermost one.
        let mut alone = false;
        if let Some(outer) = outer {
            let mut levels: Vec<String> = outer.split(' ').map(str::to_string).collect();
            let Some(class) = levels.pop() else { continue };
            let mut known = true;
            for of in std::iter::once(&at).chain(&levels) {
                let origins: Vec<(i64, String)> = db.prepare_cached(ANONYMOUS)?.query_map(params![file, of], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
                known &= match &origins[..] {
                    [] if !lang.implicit.iter().any(|&(of, called, _)| of.is_empty() && called == member) => {
                        alone = true;
                        true
                    }
                    [origin] => {
                        let key = (origin.clone(), member.clone(), given);
                        if !looked.contains_key(&key) {
                            let (mut absent, mut several) = (false, false);
                            let pick = inherited(db, lang.implicit, &key.0, &member, given, &mut absent, None, &mut several)?;
                            looked.insert(key.clone(), (pick, absent, several));
                        }
                        matches!(looked[&key], (None, true, _))
                    }
                    _ => false,
                };
            }
            if !known {
                continue;
            }
            at = class;
        }
        loop {
            let around: Vec<Option<String>> = db.prepare_cached(AROUND)?.query_map(params![file, at, line], |row| row.get(0))?.collect::<Result<_, _>>()?;
            let [up] = &around[..] else { break };
            let key = ((file, at.clone()), member.clone(), given);
            if !looked.contains_key(&key) {
                let (mut absent, mut several) = (false, false);
                let pick = inherited(db, lang.implicit, &key.0, &member, given, &mut absent, None, &mut several)?;
                looked.insert(key.clone(), (pick, absent, several));
            }
            let (mut pick, absent, several) = looked[&key];
            // Several signatures fit the argument count: the argument types may choose one (`overload.rs`).
            if let (None, true, Some(types)) = (pick, several, &args) {
                let call = overload::Args { file, line, types: types.clone(), origin: Some(key.0.clone()) };
                pick = inherited(db, lang.implicit, &key.0, &member, given, &mut false, Some(&call), &mut false)?;
            }
            match (pick, absent) {
                // At the class the walk stopped at, the walk has answered, unless it could not climb to the definition: an ancestor named by a member type it inherits (`inherited_type`).
                (Some(def), _) => {
                    if alone && db.prepare_cached(ONLY)?.query_map(params![file, at, member], |row| row.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()? != [def] {
                        break;
                    }
                    out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], to_typed)?);
                    break;
                }
                (None, false) => break,
                (None, true) => {}
            }
            // Every class out to the top-level one was read and has no method of that name, whatever its argument count (JLS 15.12.1): static imports are next.
            // Not past an unread anonymous T (`alone`): the "only one" exception needs a class that declares the method.
            let Some(up) = up else {
                if alone {
                    break;
                }
                if let Some(def) = imported_choose(db, call, file, line, &member, given, args.as_deref(), false)? {
                    out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], to_typed)?);
                }
                break;
            };
            at = up.clone();
        }
    }
    Ok(out)
}

/// Resolves a Java bare call to a statically imported method when static imports are reached (either directly for `free = 1` calls in `imported_typed`
/// or after every enclosing class lacks the method in `outward`).
/// - Single-static-import declarations (`import static A.m`) shadow static-import-on-demand declarations (`import static B.*`, JLS 6.4.1).
/// - Climbs each supplying class's superclass chain in the repository (static methods of interfaces are not inherited, enums inherit Enum's methods,
///   and superclasses in `lang::JAVA_STATICS_EMPTY` declare no static methods). Subclass static methods hide superclass methods with equal `params`.
/// - When one method fits `given`, returns it (for `free_call`, only when `STATIC_IMPORTED_ONLY` did not already handle it so `tied` stays disjoint).
/// - When several methods fit, uses `overload::choose` on `types` to pick one.
fn imported_choose(
    db: &Connection,
    call: i64,
    file: i64,
    line: usize,
    member: &str,
    given: Option<usize>,
    types: Option<&str>,
    free_call: bool,
) -> rusqlite::Result<Option<i64>> {
    const SUPPLIERS: &str = "SELECT j.spec, j.name, j.target FROM import j WHERE j.file = ?1 AND j.spec LIKE 'static %' AND (j.name = ?2 OR j.name = '*')";
    const KIND: &str = "SELECT kind FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation')";
    const STATICS: &str = "SELECT id, arity, params FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind = 'method' AND binding IN ('static', 'shared')";
    const SUPER: &str = "SELECT type FROM typed WHERE file = ?1 AND holder = ?2 AND name = '' AND rank = ?3";
    const SUPER_RESOLVE: &str = "SELECT e.file, e.local FROM import u CROSS JOIN export e ON e.file = u.def_file AND e.name = u.def_name AND e.from_name IS NULL AND e.local IS NOT NULL WHERE u.file = ?1 AND u.local = ?2
         UNION ALL SELECT d.file, d.name FROM symbol d WHERE d.file = ?1 AND d.name = ?2 AND d.kind = 'class' AND NOT EXISTS (SELECT 1 FROM import u WHERE u.file = ?1 AND u.local = ?2)";
    const EXPLICIT_IMP: &str = "SELECT spec FROM import WHERE file = ?1 AND local = ?2 AND name <> '*' AND spec NOT LIKE 'static %' AND spec <> ''";
    const SAME_FILE_TYPE: &str = "SELECT EXISTS (SELECT 1 FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation'))";
    let mut suppliers: Vec<(String, String, Option<i64>)> = db
        .prepare_cached(SUPPLIERS)?
        .query_map(params![file, member], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    if suppliers.is_empty() {
        return Ok(None);
    }
    // Single-static-import shadows static-import-on-demand (JLS 6.4.1).
    let mut shadowed_star = false;
    if suppliers.iter().any(|(_, name, _)| name == member) {
        let before = suppliers.len();
        suppliers.retain(|(_, name, _)| name == member);
        shadowed_star = suppliers.len() < before;
    }
    let mut ids: Vec<i64> = Vec::new();
    let mut used_super = false;
    for (spec, _, target) in suppliers {
        // static a.b.C.m or static a.b.C.*: the holder is C.
        let holder = spec.rsplit('.').nth(1).map(str::to_string);
        let (Some(target), Some(holder)) = (target, holder) else { return Ok(None) };
        let mut at = (target, holder);
        let mut seen: HashSet<(i64, String)> = HashSet::from([at.clone()]);
        let mut hidden: HashSet<Option<String>> = HashSet::new();
        loop {
            let kinds: Vec<String> = db.prepare_cached(KIND)?.query_map(params![at.0, at.1], |row| row.get(0))?.collect::<Result<_, _>>()?;
            let [kind] = kinds.as_slice() else { return Ok(None) };
            if kind == "enum" {
                return Ok(None);
            }
            let statics: Vec<(i64, Option<i64>, Option<String>)> = db
                .prepare_cached(STATICS)?
                .query_map(params![at.0, at.1, member], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
                .collect::<Result<_, _>>()?;
            let mut level_params: Vec<Option<String>> = Vec::new();
            for (id, arity, sig) in statics {
                if fits(arity, given) && (sig.is_none() || !hidden.contains(&sig)) {
                    ids.push(id);
                }
                level_params.push(sig);
            }
            for sig in level_params {
                if sig.is_some() {
                    hidden.insert(sig);
                }
            }
            let supers: Vec<String> = db.prepare_cached(SUPER)?.query_map(params![at.0, at.1, SUPERCLASS], |row| row.get(0))?.collect::<Result<_, _>>()?;
            match supers.as_slice() {
                [] => break,
                [sup] => {
                    let resolved: Vec<(i64, String)> = db.prepare_cached(SUPER_RESOLVE)?.query_map(params![at.0, sup], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
                    match &resolved[..] {
                        [next] if seen.insert(next.clone()) => {
                            used_super = true;
                            at = next.clone();
                        }
                        [next] if seen.contains(next) => break,
                        [] => {
                            // Unread superclass: allow only java.lang base classes known to declare zero static methods (`JAVA_STATICS_EMPTY`).
                            let short = sup.strip_prefix("java.lang.").unwrap_or(sup.as_str());
                            let empty_base = if sup.contains('.') {
                                sup.starts_with("java.lang.") && lang::JAVA_STATICS_EMPTY.contains(&short)
                            } else {
                                lang::JAVA_STATICS_EMPTY.contains(&short)
                                    && !db.prepare_cached(SAME_FILE_TYPE)?.query_row(params![at.0, sup], |row| row.get::<_, bool>(0))?
                                    && db
                                        .prepare_cached(EXPLICIT_IMP)?
                                        .query_map(params![at.0, sup], |row| row.get::<_, String>(0))?
                                        .collect::<Result<Vec<_>, _>>()?
                                        .iter()
                                        .all(|s| s == &format!("java.lang.{short}"))
                            };
                            if !empty_base {
                                return Ok(None);
                            }
                            used_super = true;
                            break;
                        }
                        _ => return Ok(None),
                    }
                }
                _ => return Ok(None),
            }
        }
    }
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Ok(None);
    }
    if let [only] = ids[..] {
        if !free_call {
            return Ok(Some(only));
        }
        // Keep `tied` disjoint from `STATIC_IMPORTED_ONLY`: only store a unique match here when `STATIC_IMPORTED_ONLY` did not handle it.
        if !shadowed_star && !used_super {
            return Ok(None);
        }
        let already: bool = db
            .prepare_cached(&format!("SELECT EXISTS (SELECT 1 FROM {STATIC_IMPORTED} WHERE c.id = ?1 AND {STATIC_IMPORTED_ONLY})"))?
            .query_row([call], |row| row.get(0))?;
        return Ok((!already).then_some(only));
    }
    let Some(types) = types else { return Ok(None) };
    let args = overload::Args { file, line, types: types.to_string(), origin: None };
    let Some(chosen) = overload::choose(db, &args, &ids, &[])? else { return Ok(None) };
    let mut picked = Vec::new();
    for &id in &ids {
        let params: Option<String> = db.prepare_cached("SELECT params FROM symbol WHERE id = ?1")?.query_row([id], |row| row.get(0))?;
        if params.as_deref() == Some(chosen.as_str()) {
            picked.push(id);
        }
    }
    Ok(match picked[..] {
        [def] => Some(def),
        _ => None,
    })
}

/// Java bare calls to a statically imported name that STATIC_IMPORTED_ONLY left unlinked because several static methods of that name fit the argument count,
/// or because a single-static-import shadowed a wildcard import or the holder inherits from a class chain.
fn imported_typed(db: &Connection, scope: Scope) -> rusqlite::Result<Vec<Typed>> {
    // As in `outward`.
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    let (calls, asked) = match scope {
        Scope::Named(_) => ("call c", " AND c.name = ?1"),
        Scope::Everything => ("call c", ""),
        Scope::Chunk => (CHUNK, ""),
    };
    let sql = format!(
        "SELECT c.id, c.file, f.path, c.line, c.name, c.arity, c.args FROM {calls} CROSS JOIN file f ON f.id = c.file
          WHERE c.lexical = 1 AND c.free = 1 AND c.target IS NULL{asked}
            AND EXISTS (SELECT 1 FROM import j WHERE j.file = c.file AND j.spec LIKE 'static %' AND (j.name = c.name OR j.name = '*'))"
    );
    let name = match scope {
        Scope::Named(name) => Some(name),
        _ => None,
    };
    type Row = (i64, i64, String, usize, String, Option<usize>, Option<String>);
    let rows: Vec<Row> = db
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    for (call, file, path, line, member, given, types) in rows {
        if !lang::of(&path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java)) {
            continue;
        }
        let Some(def) = imported_choose(db, call, file, line, &member, given, types.as_deref(), true)? else { continue };
        out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], |row| {
            let confirmed = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, Some((row.get(10)?, row.get(11)?)));
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, confirmed, row.get(12)?, row.get(13)?))
        })?);
    }
    Ok(out)
}

/// Java `T.f()` through a type the file imports (THROUGH_HOLDER) that the overload gate left unlinked: several methods of T fit the argument count.
/// The argument types may choose one (`overload.rs`) among the methods of T's class chain, as `inherited` collects them. Static methods of interfaces are not inherited,
/// so a choice that is an interface's method links only when that interface is T. The choice must be static: an instance method chosen here is code javac rejects (JLS 15.12.3).
fn holder_typed(db: &Connection, scope: Scope, linked: &HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    // As in `outward`.
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    const STATIC_IN: &str = "SELECT s.binding IN ('static', 'shared') AND (t.kind <> 'interface' OR s.file = ?2 AND s.container = ?3)
           FROM symbol s CROSS JOIN symbol t ON t.file = s.file AND t.name = s.container AND t.kind IN ('class', 'interface', 'enum', 'record', 'annotation') WHERE s.id = ?1";
    let (calls, asked) = match scope {
        Scope::Named(_) => ("call c", " AND c.name = ?1"),
        Scope::Everything => ("call c", ""),
        Scope::Chunk => (CHUNK, ""),
    };
    let settled_sql = receiver_settled();
    let sql = format!(
        "SELECT DISTINCT c.id, c.file, f.path, c.line, e.file, e.local, c.name, c.arity, c.args FROM {calls} CROSS JOIN file f ON f.id = c.file
           CROSS JOIN import i ON i.file = c.file AND i.local = c.receiver
           CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
          WHERE c.lexical = 0 AND c.target IS NULL AND c.args IS NOT NULL{asked}
            AND EXISTS (SELECT 1 FROM symbol s WHERE s.file = e.file AND s.container = e.local AND s.name = c.name AND s.binding IN ('static', 'shared')) AND NOT {settled_sql}"
    );
    let name = match scope {
        Scope::Named(name) => Some(name),
        _ => None,
    };
    type Row = (i64, i64, String, usize, i64, String, String, Option<usize>, String);
    let rows: Vec<Row> = db
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?)))?
        .collect::<Result<_, _>>()?;
    let mut java: HashMap<i64, Option<&lang::Lang>> = HashMap::new();
    let mut several: HashMap<((i64, String), String, Option<usize>), bool> = HashMap::new();
    let mut out = Vec::new();
    // A receiver name that two import rows give two types is not one holder.
    let mut holders: HashMap<i64, usize> = HashMap::new();
    for row in &rows {
        *holders.entry(row.0).or_default() += 1;
    }
    for (call, file, path, line, holder, local, member, given, types) in rows {
        if linked.contains(&call) || holders[&call] > 1 {
            continue;
        }
        let Some(lang) = *java.entry(file).or_insert_with(|| lang::of(&path).filter(|lang| matches!(lang.resolver, lang::Resolver::Java))) else { continue };
        let key = ((holder, local), member, given);
        if !several.contains_key(&key) {
            let mut many = false;
            let pick = inherited(db, lang.implicit, &key.0, &key.1, given, &mut false, None, &mut many)?;
            several.insert(key.clone(), pick.is_none() && many);
        }
        if !several[&key] {
            continue;
        }
        let args = overload::Args { file, line, types, origin: None };
        let Some(def) = inherited(db, lang.implicit, &key.0, &key.1, given, &mut false, Some(&args), &mut false)? else { continue };
        if db.prepare_cached(STATIC_IN)?.query_row(params![def, key.0.0, key.0.1], |row| row.get::<_, bool>(0)).optional()? != Some(true) {
            continue;
        }
        out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], |row| {
            let confirmed = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, Some((row.get(10)?, row.get(11)?)));
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, confirmed, row.get(12)?, row.get(13)?))
        })?);
    }
    Ok(out)
}

/// What the name `member`, found by climbing embedded ancestors from type `origin`, points to: the type that has it and, for a method, its definitions (empty for a field). None if it points to nothing.
/// This is Go's selector rule. The name is the one at the shallowest depth; if that depth has two or more, it is neither. Depth is the number of embedded ancestors (rank `NESTED`) passed through.
/// - Other ancestors (interfaces embedded in interfaces, types written on variables) are at the same depth. Types linked that way count as one group. An interface's methods include those of its embedded interfaces.
///   If two types in the group have the name, none is picked. A method written directly on the interface is the one, without looking at embedded interfaces.
/// - A field of the same name is also one at that depth. Then the name points to the field, not a method.
/// - If an unread type is at that depth or shallower, it is neither. Whether that type has the name is unknown.
///   These are types outside the repository, names not found in one file, and named types that are neither struct nor interface (types naming an ancestor whose name was not read).
///   In code that compiles, an unread type at the same depth does not have the name (if it did, there would be two and it would not compile). Code being edited may not compile, so it is blocked too.
/// - A type reached by two paths at one depth also counts as two. Types already seen at a shallower depth are not looked at again. That also ends mutually embedding types.
///
/// Reads the same rows as the walk under the same conditions. Members are looked up in the file defining the type and in other files of the same package (`sibling`), and ancestor names are resolved in the file where they are written.
/// Every row read from another file is in `shape` in `index.rs` (members, written types, exported names).
fn shallowest(db: &Connection, origin: &(i64, String), member: &str, sibling: &str, aliased: &str, renamed: &str) -> rusqlite::Result<Option<((i64, String), Vec<i64>)>> {
    // A type with an alias given to an alias yields 0. It means the type has unknown members (`RENAMED_AGAIN`).
    // Alias rows are not collected here. Each type is asked about separately.
    let bridge = BRIDGE.replace("{kept}", "NOT MATERIALIZED");
    let own = format!(
        "WITH {bridge} SELECT s.id FROM symbol s WHERE s.file = ?1 AND s.name = ?3 AND s.container = ?2 AND s.binding IN ('member', 'shared')
         UNION SELECT s.id FROM (SELECT ?1 AS file, ?2 AS name, ?3 AS member) w {sibling}
         UNION SELECT s.id FROM (SELECT ?1 AS file, ?2 AS name, ?3 AS member) w {aliased}
         UNION SELECT 0 FROM (SELECT ?1 AS file, ?2 AS name) w {renamed} WHERE {RENAMED_AGAIN}"
    );
    const FIELD: &str = "SELECT EXISTS (SELECT 1 FROM typed x WHERE x.file = ?1 AND x.holder = ?2 AND x.name = ?3)";
    // For each ancestor row: the row, whether it is embedded, the ancestor's type, and whether that type was read. If not an imported name, it was read when it is a top-level definition of that file.
    const ABOVE: &str = "SELECT t.rowid, t.rank = ?3, COALESCE(e.file, t.file), COALESCE(e.local, t.type),
                e.file IS NOT NULL OR (i.file IS NULL AND EXISTS (SELECT 1 FROM symbol d WHERE d.file = t.file AND d.name = t.type AND d.binding = 'module'))
           FROM typed t
           LEFT JOIN import i ON i.file = t.file AND i.local = t.type
           LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
          WHERE t.file = ?1 AND t.holder = ?2 AND t.name = ''";
    // level: the types at this depth, and whether a type was reached by two paths. unread: whether an unread type is at this depth or shallower.
    let (mut level, mut seen, mut unread) = (vec![(origin.clone(), false)], HashSet::new(), false);
    while !level.is_empty() {
        let (mut found, mut below, mut deeper): (Vec<Option<((i64, String), Vec<i64>)>>, BTreeMap<(i64, String), (usize, bool)>, bool) = Default::default();
        let mut stood: Vec<(i64, String)> = Vec::new();
        for (start, twice) in &level {
            let (mut todo, mut unit, mut hits) = (vec![start.clone()], HashSet::new(), Vec::new());
            while let Some(at) = todo.pop() {
                if seen.contains(&at) || !unit.insert(at.clone()) {
                    continue;
                }
                let mut ids: Vec<i64> = db.prepare_cached(&own)?.query_map(params![at.0, at.1, member], |row| row.get(0))?.collect::<Result<_, _>>()?;
                let again = ids.contains(&0);
                ids.retain(|&id| id != 0);
                unread |= again && ids.is_empty();
                if !ids.is_empty() || db.prepare_cached(FIELD)?.query_row(params![at.0, at.1, member], |row| row.get(0))? {
                    hits.push((at, ids));
                    continue;
                }
                let above: Vec<(i64, bool, (i64, String), bool)> = db
                    .prepare_cached(ABOVE)?
                    .query_map(params![at.0, at.1, NESTED], |row| Ok((row.get(0)?, row.get(1)?, (row.get(2)?, row.get(3)?), row.get(4)?)))?
                    .collect::<Result<_, _>>()?;
                for (line, nested, to, read) in &above {
                    // A name that resolved to two places is unread.
                    match (nested, *read && above.iter().filter(|other| other.0 == *line).count() == 1) {
                        (true, true) => {
                            let known = below.entry(to.clone()).or_default();
                            *known = (known.0 + 1, known.1 || *twice);
                        }
                        (true, false) => deeper = true,
                        (false, true) => todo.push(to.clone()),
                        (false, false) => unread = true,
                    }
                }
            }
            stood.extend(unit);
            match hits.len() {
                0 => {}
                1 if !twice => found.push(hits.pop()),
                _ => found.push(None),
            }
        }
        if !found.is_empty() {
            return Ok(match &mut found[..] {
                [only] if !unread => only.take(),
                _ => None,
            });
        }
        seen.extend(stood);
        unread |= deeper;
        level = below.into_iter().map(|(at, (paths, twice))| (at, twice || paths > 1)).collect();
    }
    Ok(None)
}

/// The definition that method `member`, called on an instance of type `origin`, refers to under Java's rules. None when it cannot be pinned to one.
/// - The class chain (origin, its superclass, that one's superclass, ...) comes first, interfaces after. The superclass is the ancestor row with rank `SUPERCLASS`.
/// - A class in the chain that the repository does not have means no link (the user's "chain" rule): it may have a same-named overload. Interfaces that cannot be read are skipped.
///   Exception (the user's "only one" rule): a call starting at a class whose own superclass is unread links to that class's method when the class declares exactly one method of that name and it fits.
/// - Collect the methods of that name from the chain and the interfaces that fit the call's argument count `given` (the overload gate, `fits` in extract.rs).
///   Equal written parameter types (`params`) are overrides and count as one signature. Two or more fitting signatures: no link.
///   A method whose parameter list could not be read counts as a signature different from every other.
/// - Methods a type has without declaring them (`Lang::implicit`) sit at the top of the chain (Object, Enum). Those taking no arguments share a signature with a parameterless method; equals shares one with a method taking one Object.
///   Any other is a different signature. If no type in the chain declares the shared signature, it is Object's or Enum's: no link.
/// - With one signature, take the nearest one in the chain. If only interfaces have it, take the one interface that descends from all the others. Two unrelated interfaces having it means no link.
///   An interface method is not followed to implementations; the walk only climbs from the receiver's type.
/// - A record has a compiler-made method per component. Starting at a record, link only methods the record declares.
/// - A name that is two or more types in one file is ambiguous: no link.
/// Rows read from other files (ancestors, parameter types of same-named methods, kinds of types) are all part of `shape` in index.rs.
/// - Java (user decision 2026-12-18): when two or more signatures fit the count, `several` is set, and with the call's argument types (`args`) `overload.rs` may choose one of them.
/// Ancestor rows of a type as `inherited` reads them: (is superclass, the type read, is outside the repository).
type Above = Vec<(bool, Option<(i64, String)>, bool)>;

thread_local! {
    /// What `inherited` read per type (its kind, its ancestor rows), kept on the thread until the next `through_type` starts, as `overload` keeps its types.
    /// The rows they come from do not change while calls are judged, and the same types are read for call after call.
    static READ: std::cell::RefCell<(HashMap<(i64, String), Option<String>>, HashMap<(i64, String), Above>)> = Default::default();
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn inherited(
    db: &Connection,
    implicit: &[(&str, &str, i64)],
    origin: &(i64, String),
    member: &str,
    given: Option<usize>,
    absent: &mut bool,
    args: Option<&overload::Args>,
    several: &mut bool,
) -> rusqlite::Result<Option<i64>> {
    // A dotted name (Outer.Inner) resolves its first segment like a plain name; the remaining segments are types nested in it (`NESTED_IN`).
    const ABOVE: &str = "SELECT t.rowid, t.rank, COALESCE(e.file, t.file), COALESCE(e.local, t.first), t.rest
           FROM (SELECT rowid, rank, file, type,
                        CASE instr(type, '.') WHEN 0 THEN type ELSE substr(type, 1, instr(type, '.') - 1) END AS first,
                        CASE instr(type, '.') WHEN 0 THEN '' ELSE substr(type, instr(type, '.') + 1) END AS rest
                   FROM typed WHERE file = ?1 AND holder = ?2 AND name = '') t
           LEFT JOIN import i ON i.file = t.file AND i.local = t.first
           LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL";
    const NESTED_IN: &str = "SELECT count(*) FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation')";
    const ANYWHERE: &str = "SELECT EXISTS (SELECT 1 FROM symbol WHERE name = ?1 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation'))";
    const PACKAGE: &str = "SELECT EXISTS (SELECT 1 FROM export WHERE name = '' AND local = ?1)";
    const QUALIFIED: &str = "SELECT p.file FROM export p CROSS JOIN export t ON t.file = p.file AND t.name = ?2 AND t.from_name IS NULL WHERE p.name = '' AND p.local = ?1";
    const KINDS: &str = "SELECT kind FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation')";
    const METHODS: &str = "SELECT id, params, arity FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind = 'method' AND binding IS NOT NULL";
    // Kind of a type. None unless exactly one type of that name is in that file.
    let kind = |at: &(i64, String)| -> rusqlite::Result<Option<String>> {
        if let Some(known) = READ.with(|read| read.borrow().0.get(at).cloned()) {
            return Ok(known);
        }
        let kinds: Vec<String> = db.prepare_cached(KINDS)?.query_map(params![at.0, at.1], |row| row.get(0))?.collect::<Result<_, _>>()?;
        let found = if kinds.len() == 1 { kinds.into_iter().next() } else { None };
        READ.with(|read| read.borrow_mut().0.insert(at.clone(), found.clone()));
        Ok(found)
    };
    // Per ancestor row: (is superclass, the type read, is outside the repository). A name resolving to two places, or a type that is not unique, is unread.
    // An unread name is outside the repository (JDK, libraries) when no repository type has its last segment as its name; otherwise it may be in the repository.
    // A package-qualified name (java.util.concurrent.Future) is outside the repository when the repository has no such package.
    // ponytail: a first segment starting lowercase is taken as a package (Java naming convention). Code naming a lowercase class as an ancestor reads that class as outside the repository.
    let above = |at: &(i64, String)| -> rusqlite::Result<Above> {
        if let Some(known) = READ.with(|read| read.borrow().1.get(at).cloned()) {
            return Ok(known);
        }
        let rows: Vec<(i64, u32, i64, String, String)> =
            db.prepare_cached(ABOVE)?.query_map(params![at.0, at.1], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?.collect::<Result<_, _>>()?;
        let mut out = Vec::new();
        for (line, rank, file, first, rest) in &rows {
            let mut to = Some((*file, first.clone())).filter(|_| rows.iter().filter(|other| other.0 == *line).count() == 1);
            let mut inners = rest.clone();
            // A package-qualified name (a.b.C, a.b.C.Inner) is the top-level type C of that package when exactly one file declares it.
            if first.starts_with(|c: char| c.is_ascii_lowercase()) && !rest.is_empty() {
                let whole = format!("{first}.{rest}");
                let parts: Vec<&str> = whole.split('.').collect();
                (to, inners) = (None, String::new());
                for end in 1..parts.len() {
                    let files: Vec<i64> = db.prepare_cached(QUALIFIED)?.query_map(params![parts[..end].join("."), parts[end]], |row| row.get(0))?.collect::<Result<_, _>>()?;
                    if let [only] = files[..] {
                        (to, inners) = (Some((only, parts[end].to_string())), parts[end + 1..].join("."));
                        break;
                    }
                }
            }
            for inner in inners.split('.').filter(|inner| !inner.is_empty()) {
                to = match to {
                    Some(outer) if db.prepare_cached(NESTED_IN)?.query_row(params![outer.0, outer.1, inner], |row| row.get::<_, i64>(0))? == 1 => Some((outer.0, inner.to_string())),
                    _ => None,
                };
            }
            let to = match to {
                Some(to) if kind(&to)?.is_some() => Some(to),
                // A simple name no import resolves may be a member type the classes around `at` inherit.
                Some(to) if to.0 == at.0 && rest.is_empty() && !first.starts_with(|c: char| c.is_ascii_lowercase()) => inherited_type(db, at, first)?,
                _ => None,
            };
            let last = rest.rsplit('.').next().filter(|last| !last.is_empty()).unwrap_or(first);
            let package = format!("{first}.{rest}").rsplit_once('.').map(|(package, _)| package.to_string()).filter(|_| !rest.is_empty() && first.starts_with(|c: char| c.is_ascii_lowercase()));
            let outside = to.is_none()
                && match package {
                    Some(package) => !db.prepare_cached(PACKAGE)?.query_row([package], |row| row.get::<_, bool>(0))?,
                    None => !db.prepare_cached(ANYWHERE)?.query_row([last], |row| row.get::<_, bool>(0))?,
                };
            out.push((*rank == SUPERCLASS, to, outside));
        }
        READ.with(|read| read.borrow_mut().1.insert(at.clone(), out.clone()));
        Ok(out)
    };
    let Some(origin_kind) = kind(origin)? else { return Ok(None) };
    // The class chain. An unread superclass means no link.
    let mut chain = vec![origin.clone()];
    let mut seen: HashSet<(i64, String)> = HashSet::from([origin.clone()]);
    loop {
        let parents: Vec<_> = above(chain.last().unwrap_or(origin))?.into_iter().filter(|(class, ..)| *class).collect();
        match &parents[..] {
            [] => break,
            [(_, Some(parent), _)] if seen.insert(parent.clone()) => chain.push(parent.clone()),
            [(_, Some(_), _)] => break,
            // The user's "only one" exception: a call, bare or through a receiver whose type is this class, links to the method the class declares when it declares exactly one method of that name
            // and it fits the argument count, even though the class's superclass is unread. A same-named overload there is the known risk (netty `Log4J2Logger.isEnabled`).
            [(_, None, _)] if chain.len() == 1 => {
                let own: Vec<(i64, Option<String>, Option<i64>)> = db.prepare_cached(METHODS)?.query_map(params![origin.0, origin.1, member], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
                return Ok(match own[..] {
                    [(id, _, arity)] if fits(arity, given) => Some(id),
                    _ => None,
                });
            }
            _ => return Ok(None),
        }
    }
    // Interfaces breadth first. Record each interface's direct parents to tell descendants apart.
    let mut interfaces: Vec<(i64, String)> = Vec::new();
    let mut parents: HashMap<(i64, String), Vec<(i64, String)>> = HashMap::new();
    let mut todo: std::collections::VecDeque<(i64, String)> = chain.iter().cloned().collect();
    while let Some(at) = todo.pop_front() {
        for (class, to, outside) in above(&at)? {
            if class {
                continue;
            }
            // An unread interface that may be in the repository may have the name; unknown.
            let Some(to) = to else {
                if outside {
                    continue;
                }
                return Ok(None);
            };
            parents.entry(at.clone()).or_default().push(to.clone());
            if seen.insert(to.clone()) {
                interfaces.push(to.clone());
                todo.push_back(to);
            }
        }
    }
    // (in chain, type, definition, signature)
    let mut found: Vec<(bool, (i64, String), i64, Option<String>)> = Vec::new();
    let (mut enumerated, mut named) = (false, false);
    for (in_chain, at) in chain.iter().map(|at| (true, at)).chain(interfaces.iter().map(|at| (false, at))) {
        enumerated |= kind(at)?.as_deref() == Some("enum");
        let methods: Vec<(i64, Option<String>, Option<i64>)> = db.prepare_cached(METHODS)?.query_map(params![at.0, at.1, member], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
        named |= !methods.is_empty();
        found.extend(methods.into_iter().filter(|(.., arity)| fits(*arity, given)).map(|(id, params, _)| (in_chain, at.clone(), id, params)));
    }
    // Two methods of one type with equal written parameter types differ in their type variables' bounds (their erasures): they are not one signature.
    if found.iter().enumerate().any(|(at, one)| found[..at].iter().any(|other| other.1 == one.1 && other.3 == one.3)) {
        return Ok(None);
    }
    let mut made: Vec<Option<&str>> = implicit
        .iter()
        .filter(|&&(of, called, arity)| called == member && (of.is_empty() || (of == "enum" && enumerated)) && fits(Some(arity), given))
        .map(|&(_, _, arity)| match (member, arity) {
            (_, 0) => Some(""),
            ("equals", 1) => Some("Object"),
            ("wait", 1) => Some("long"),
            ("wait", 2) => Some("long;int"),
            // An enum's compiler-made valueOf(String), and Enum's static valueOf(Class, String).
            ("valueOf", 1) => Some("String"),
            ("valueOf", 2) => Some("Class;String"),
            _ => None,
        })
        .collect();
    let distinct: HashSet<Option<&str>> = found.iter().map(|(.., params)| params.as_deref()).chain(made.iter().copied()).collect();
    if distinct.len() > 1 {
        *several = true;
        let ids: Vec<i64> = found.iter().map(|(_, _, id, _)| *id).collect();
        if let Some(chosen) = args.map(|args| overload::choose(db, args, &ids, &made)).transpose()?.flatten() {
            found.retain(|(.., params)| params.as_deref() == Some(chosen.as_str()));
            made.retain(|signature| *signature == Some(chosen.as_str()));
        }
    }
    let mut signatures: Vec<Option<&str>> = found.iter().map(|(.., params)| params.as_deref()).chain(made.iter().copied()).collect();
    signatures.sort();
    signatures.dedup();
    // An unread parameter list (None) differs from everything.
    if !matches!(signatures[..], [Some(_)]) {
        // No type in the chain or its interfaces has a method of that name, whatever its argument count, and every class in the chain was read.
        // A record's accessors are not written as methods, so a record never counts as having none.
        named |= implicit.iter().any(|&(of, called, _)| called == member && (of.is_empty() || (of == "enum" && enumerated)));
        *absent = !named && origin_kind != "record";
        return Ok(None);
    }
    // Object's methods reached from an interface are not linked. In an anonymous class, super.f() is Object's when T is an interface.
    if origin_kind == "interface" && !made.is_empty() {
        return Ok(None);
    }
    if let Some((_, at, id, _)) = found.iter().find(|(in_chain, ..)| *in_chain) {
        return Ok(Some(*id).filter(|_| origin_kind != "record" || at == origin));
    }
    if !made.is_empty() || origin_kind == "record" {
        return Ok(None);
    }
    // Only interfaces have it. Pick the one that has all the others among its ancestors.
    let ancestors = |from: &(i64, String)| {
        let (mut reached, mut todo) = (HashSet::new(), vec![from.clone()]);
        while let Some(at) = todo.pop() {
            for up in parents.get(&at).into_iter().flatten() {
                if reached.insert(up.clone()) {
                    todo.push(up.clone());
                }
            }
        }
        reached
    };
    let holders: Vec<&(bool, (i64, String), i64, Option<String>)> = found.iter().collect();
    let lowest: Vec<_> = holders.iter().filter(|(_, at, ..)| {
        let up = ancestors(at);
        holders.iter().all(|(_, other, ..)| other == at || up.contains(other))
    }).collect();
    Ok(match lowest[..] {
        [(_, _, id, _)] if holders.iter().filter(|(_, at, ..)| *at == lowest[0].1).count() == 1 => Some(*id),
        _ => None,
    })
}

/// The member type `name` that the classes around member type `holder` inherit from their ancestors (JLS 8.5), looked up from the nearest class around outward (JLS 6.4.1).
/// `holder`'s export path (`Outer.Mid.Holder`) names the classes around it; a type in a method or an anonymous class has none and gets no answer.
/// No answer either when `holder`'s file declares a type of that name: it may be one of the classes around, which comes first.
/// - At each class, the ancestors are climbed until one declares a member type of that name. One type found: that one. Code that compiles cannot inherit two, so an unread ancestor does not matter then.
/// - Two found: no answer. None found: the next class out, unless an ancestor was unread (it may have the type).
/// - Ancestors are resolved through import rows or as a type of the same file. Any other name (dotted, qualified, not found) is unread.
/// Rows read from other files are ancestor rows, exports and declared types (`shape` in index.rs).
fn inherited_type(db: &Connection, holder: &(i64, String), name: &str) -> rusqlite::Result<Option<(i64, String)>> {
    const PATH: &str = "SELECT name FROM export WHERE file = ?1 AND local = ?2 AND from_name IS NULL AND instr(name, '.') > 0";
    const ANCESTORS: &str = "SELECT t.rowid, t.type, COALESCE(e.file, t.file), COALESCE(e.local, t.type)
           FROM typed t
           LEFT JOIN import i ON i.file = t.file AND i.local = t.type
           LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
          WHERE t.file = ?1 AND t.holder = ?2 AND t.name = ''";
    const TYPES: &str = "SELECT count(*) FROM symbol WHERE file = ?1 AND name = ?2 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation')";
    const MEMBER: &str = "SELECT count(*) FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation')";
    let one = |sql: &str, args: &[&dyn rusqlite::ToSql]| -> rusqlite::Result<bool> { Ok(db.prepare_cached(sql)?.query_row(args, |row| row.get::<_, i64>(0))? == 1) };
    let paths: Vec<String> = db.prepare_cached(PATH)?.query_map(params![holder.0, holder.1], |row| row.get(0))?.collect::<Result<_, _>>()?;
    let [path] = &paths[..] else { return Ok(None) };
    if db.prepare_cached(TYPES)?.query_row(params![holder.0, name], |row| row.get::<_, i64>(0))? != 0 {
        return Ok(None);
    }
    let mut around: Vec<&str> = path.split('.').collect();
    around.pop();
    for level in around.into_iter().rev() {
        let start = (holder.0, level.to_string());
        if !one(TYPES, &[&start.0, &start.1])? {
            return Ok(None);
        }
        let (mut todo, mut seen, mut found, mut unread) = (vec![start.clone()], HashSet::from([start]), HashSet::new(), false);
        while let Some(at) = todo.pop() {
            let rows: Vec<(i64, String, i64, String)> = db.prepare_cached(ANCESTORS)?.query_map(params![at.0, at.1], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?.collect::<Result<_, _>>()?;
            for (line, written, file, local) in &rows {
                let to = (*file, local.clone());
                if written.contains('.') || rows.iter().filter(|other| other.0 == *line).count() != 1 || !one(TYPES, &[&to.0, &to.1])? {
                    unread = true;
                } else if seen.insert(to.clone()) {
                    // Climb no higher on this path: a member type hides those of its ancestors.
                    match one(MEMBER, &[&to.0, &to.1, &name])? {
                        true => drop(found.insert(to.0)),
                        false => todo.push(to),
                    }
                }
            }
        }
        match found.into_iter().collect::<Vec<_>>()[..] {
            [file] => return Ok(if one(TYPES, &[&file, &name])? { Some((file, name.to_string())) } else { None }),
            [] if !unread => continue,
            _ => return Ok(None),
        }
    }
    Ok(None)
}

/// The order in which members are looked up from class `class`: itself, then its ancestors. The order Python uses (C3 linearization).
/// None for a class in a language where ancestor order has no meaning (rank 0), or if no order can be made. Then nothing is picked.
/// Ancestor names are resolved in the file where they are written. If that file imported the name, it is the defining file's.
fn linear(db: &Connection, class: &(i64, String), above: &mut Vec<(i64, String)>) -> rusqlite::Result<Option<Vec<(i64, String)>>> {
    // A class that names itself as an ancestor has no order.
    if above.contains(class) {
        return Ok(None);
    }
    let bases: Vec<(i64, String, u32)> = db
        .prepare_cached(
            "SELECT COALESCE(e.file, t.file), COALESCE(e.local, t.type), t.rank
               FROM typed t
               LEFT JOIN import i ON i.file = t.file AND i.local = t.type
               LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
              WHERE t.file = ?1 AND t.holder = ?2 AND t.name = '' ORDER BY t.rank",
        )?
        .query_map(rusqlite::params![class.0, class.1], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?
        .collect::<Result<_, _>>()?;
    if bases.iter().any(|base| base.2 == 0 || base.2 == NESTED) {
        return Ok(None);
    }
    above.push(class.clone());
    let mut lists: Vec<Vec<(i64, String)>> = Vec::new();
    for (file, name, _) in &bases {
        let Some(list) = linear(db, &(*file, name.clone()), above)? else {
            above.pop();
            return Ok(None);
        };
        lists.push(list);
    }
    above.pop();
    lists.push(bases.into_iter().map(|(file, name, _)| (file, name)).collect());
    // Repeatedly take the first head among the remaining lists that is in no other list's tail.
    let mut order = vec![class.clone()];
    loop {
        lists.retain(|list| !list.is_empty());
        if lists.is_empty() {
            return Ok(Some(order));
        }
        let Some(head) = lists.iter().map(|list| &list[0]).find(|head| !lists.iter().any(|list| list[1..].contains(head))).cloned() else { return Ok(None) };
        lists.iter_mut().for_each(|list| list.retain(|class| *class != head));
        order.push(head);
    }
}

/// The condition for calls made through an object whose object could not be settled (`a.name()`). Calls settled by following written types are not excluded here.
const LOOSE: &str = "c.lexical = 0 AND c.target IS NULL";

/// Sorts out the calls in the files listed in the temporary table chunk. Rows returned are (called name, calling file, call, file of the confirmed definition); unconfirmed ones have no definition file.
/// Same conditions as when `find` sorts them on the spot, and calls of the same name on the same line in the same enclosing definition keep only one.
pub(crate) fn judge(db: &Connection) -> rusqlite::Result<Vec<(String, i64, i64, Option<i64>)>> {
    // The earliest call per (called name, calling file, definition file, line, holder and name of the enclosing definition).
    let mut first: BTreeMap<(String, i64, Option<i64>, usize, Option<String>, Option<String>), i64> = BTreeMap::new();
    let mut settled: HashSet<i64> = HashSet::new();
    for (call, _, container, within, (_, line, name, ..), file, def) in through_type(db, Scope::Chunk)? {
        settled.insert(call);
        first.entry((name, file, Some(def), line, container, within)).and_modify(|kept| *kept = call.min(*kept)).or_insert(call);
    }
    let settled_sql = receiver_settled();
    let mut loose = db.prepare_cached(&format!(
        "SELECT c.id, c.name, c.file, c.line, k.container, k.name FROM {CHUNK} LEFT JOIN symbol k ON k.id = c.caller WHERE {LOOSE} AND NOT {settled_sql}"
    ))?;
    let mut rows = loose.query([])?;
    while let Some(row) = rows.next()? {
        let call: i64 = row.get(0)?;
        if !settled.contains(&call) {
            first.entry((row.get(1)?, row.get(2)?, None, row.get(3)?, row.get(4)?, row.get(5)?)).and_modify(|kept| *kept = call.min(*kept)).or_insert(call);
        }
    }
    Ok(first.into_iter().map(|((name, file, def, ..), call)| (name, file, call, def)).collect())
}

/// One call site: calling file, line, and (holder, name) of the enclosing definition.
type Caller = (String, usize, Option<String>, Option<String>);
/// One call site within one file: line, and (holder, name) of the enclosing definition.
type Spot = (usize, Option<String>, Option<String>);

/// Call sites in one file. Those found by the query merged with those sorted out at index time.
#[derive(Default)]
struct Group {
    found: BTreeSet<Spot>,
    /// Files with sorted-out rows and their row counts. The rows are read when given out.
    kept: Option<(i64, usize)>,
    /// The count after merging both and removing overlaps. Counted by `seal`.
    count: usize,
}

/// List of call sites. In path order, and within a file in order of line and enclosing definition.
#[derive(Default)]
struct Listing(BTreeMap<String, Group>);

impl Listing {
    fn add(&mut self, (path, line, container, name): Caller) {
        self.0.entry(path).or_default().found.insert((line, container, name));
    }

    fn keep(&mut self, path: String, file: i64, count: usize) {
        self.0.entry(path).or_default().kept = Some((file, count));
    }

    /// Counts the sites per file and returns the total. Sorted-out rows are read and merged only when found and sorted-out rows share a file.
    fn seal(&mut self, mut read: impl FnMut(i64) -> rusqlite::Result<BTreeSet<Spot>>) -> rusqlite::Result<usize> {
        let mut total = 0;
        for group in self.0.values_mut() {
            group.count = match group.kept {
                Some((_, count)) if group.found.is_empty() => count,
                Some((file, _)) => {
                    group.found.extend(read(file)?);
                    group.kept = None;
                    group.found.len()
                }
                None => group.found.len(),
            };
            total += group.count;
        }
        Ok(total)
    }

    /// Counts how many items starting at `skip` fit within `max_items` and `max_lines`, charging one header
    /// line only when the file changes (`carry_path` is the file already opened on this page, if any).
    fn fit(&self, skip: usize, max_items: usize, max_lines: usize, carry_path: Option<&str>) -> (usize, usize) {
        let mut at = 0;
        let mut taken = 0;
        let mut used = 0;
        let mut last = carry_path;
        for (path, group) in &self.0 {
            if taken >= max_items || used >= max_lines {
                break;
            }
            let end = at + group.count;
            if end <= skip {
                at = end;
                continue;
            }
            let avail = (end - skip.max(at)).min(max_items - taken);
            let header = usize::from(last != Some(path.as_str()));
            if used + header + 1 > max_lines {
                break;
            }
            let room = max_lines - used - header;
            let take = avail.min(room);
            taken += take;
            used += header + take;
            last = Some(path.as_str());
            at = end;
            if take < avail {
                break;
            }
        }
        (taken, used)
    }

    /// The items at positions [from, to) of the list.
    fn slice(&self, from: usize, to: usize, mut read: impl FnMut(i64) -> rusqlite::Result<BTreeSet<Spot>>) -> rusqlite::Result<Vec<(&str, Spot)>> {
        let mut page = Vec::new();
        let mut at = 0;
        for (path, group) in &self.0 {
            if at >= to {
                break;
            }
            let (start, end) = (from.max(at), to.min(at + group.count));
            if start < end {
                let spots = match group.kept {
                    Some((file, _)) => read(file)?,
                    None => BTreeSet::new(),
                };
                let spots = if group.kept.is_some() { &spots } else { &group.found };
                page.extend(spots.iter().skip(start - at).take(end - start).map(|spot| (path.as_str(), spot.clone())));
            }
            at += group.count;
        }
        Ok(page)
    }
}

pub struct Request {
    /// The name to find. May be written as `Owner.name`. If absent, gives the definition list of `file`.
    pub name: Option<String>,
    /// Repository-relative path that picks one file when the same name is in several. A section's cursor is sent along with it.
    pub file: Option<String>,
    pub limit: usize,
    pub cursor: Option<String>,
    /// Give the definitions' source.
    pub source: bool,
    /// Give the source of each call site's line.
    pub snippets: bool,
}

/// Changes not yet in the graph.
#[derive(Default, Clone)]
pub struct Pending {
    /// The first index, or the full check right after the server started, has not finished.
    pub all: bool,
    /// Per file, the number of notifications not yet applied.
    pub files: BTreeMap<String, usize>,
}

/// The checked-out commit. "none" if not a git repository or there is no commit.
/// Called on every query, so `.git` is read directly. Forms it cannot read are asked of git. Starting git takes longer than one query.
pub fn head(root: &Path) -> String {
    // If GIT_DIR points elsewhere, what was found from the folder is not the answer.
    if std::env::var_os("GIT_DIR").is_some() {
        return ask_git(root);
    }
    let Some(dot) = root.ancestors().map(|dir| dir.join(".git")).find(|dot| dot.exists()) else { return "none".to_string() };
    read_head(&dot).unwrap_or_else(|| ask_git(root))
}

/// Reads the checked-out commit from `.git`. None if the repository stores refs another way (reftable) or there is no commit.
fn read_head(dot: &Path) -> Option<String> {
    let hash = |text: &str| Some(text.trim()).filter(|hash| matches!(hash.len(), 40 | 64) && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).map(str::to_string);
    // In worktrees and submodules, .git is a file naming the real folder.
    let dir = match fs::read_to_string(dot) {
        Ok(text) => dot.parent()?.join(text.strip_prefix("gitdir:")?.trim()),
        Err(_) => dot.to_path_buf(),
    };
    let head = fs::read_to_string(dir.join("HEAD")).ok()?;
    let Some(name) = head.trim().strip_prefix("ref: ") else { return hash(&head) };
    // Branches are in the shared folder, not in a per-worktree folder.
    let common = fs::read_to_string(dir.join("commondir")).map_or_else(|_| dir.clone(), |text| dir.join(text.trim()));
    if let Some(text) = [&dir, &common].iter().find_map(|dir| fs::read_to_string(dir.join(name)).ok()) {
        return hash(&text);
    }
    // Without a loose file, the ref is in packed refs. Lines are "hash name".
    let packed = fs::read_to_string(common.join("packed-refs")).ok()?;
    packed.lines().find_map(|line| line.strip_suffix(name)?.strip_suffix(' ')).and_then(hash)
}

fn ask_git(root: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map_or_else(|| "none".to_string(), |text| text.trim().to_string())
}

/// Content of a file unchanged since indexing. None if it changed or cannot be read as text.
fn unchanged(root: &Path, path: &str, hash: i64) -> Option<String> {
    let bytes = fs::read(root.join(path)).ok()?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    String::from_utf8(bytes).ok().filter(|_| hasher.finish() as i64 == hash)
}

/// Source of a calling line. Leading and trailing spaces are trimmed, and a long line is marked as cut.
fn clip(line: &str) -> String {
    let line = line.trim();
    match line.char_indices().nth(SNIPPET) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

/// One source line of a definition. Indentation is kept, and a long line records how many characters were cut. A line limit alone cannot bound the answer for a file with lines tens of thousands of characters long.
fn cut(line: &str) -> String {
    match line.char_indices().nth(SOURCE_LINE) {
        Some((cut, _)) => format!("{}…[+{} chars]", &line[..cut], line[cut..].chars().count()),
        None => line.to_string(),
    }
}

/// Refusal because this worktree has no graph yet. The graph's tables are an unread answer.
fn not_ready(mut answer: Value) -> Value {
    answer["refreshing"] = json!({ "scope": "all" });
    answer["error"] = json!("not_ready");
    answer["message"] = json!("This worktree's graph is still being built. Ask again shortly.");
    answer
}

fn build_profile(path: &str) -> Option<&'static str> {
    lang::of(path)?.build.as_ref().map(|build| build.label)
}

fn query_key(name: Option<&str>, file: Option<&str>) -> u64 {
    let mut key = DefaultHasher::new();
    (name, file).hash(&mut key);
    key.finish()
}

/// The limit minus the common headers and the headers and cursor room (reserved) the list or sections will use.
fn reply_room(answer: &Value, limit: usize, reserved: usize) -> usize {
    limit.max(MIN_REPLY_LINES) - 1 - usize::from(answer.get("refreshing").is_some()) - usize::from(answer.get("build_profile").is_some()) - reserved
}

/// Answers a query. `between` is called after the snapshot is checked and before the page is read. Tests use it to slip in a refresh in between.
pub fn find(db: &Connection, root: &Path, request: &Request, pending: &Pending, between: impl FnOnce()) -> rusqlite::Result<Value> {
    let commit = head(root);
    // From here on, everything read is the content of one snapshot. A refresh that ends after this is not visible to this read.
    let (tx, index) = match view(db, root)? {
        View::Mine(tx) => {
            let index = fingerprint(&tx)?;
            (Some(tx), index)
        }
        View::Foreign(index) => (None, index),
    };
    // The graph snapshot is a fingerprint of the worktree, the checked-out commit and the index state. Its leading part is fixed when this worktree's index is made.
    let now = format!("{commit}.{index}");
    let mut answer = json!({
        "worktree": root.to_string_lossy(),
        "revision": { "commit": commit, "index": index },
    });
    if pending.all {
        answer["refreshing"] = json!({ "scope": "all" });
    } else if !pending.files.is_empty() {
        let shown: Vec<&String> = pending.files.keys().take(20).collect();
        answer["refreshing"] = json!({ "scope": "files", "files": shown, "more": pending.files.len() - shown.len() });
    }
    // A graph matched to files in another folder (a copied index, a worktree moved as a folder) is not this worktree's content. Do not answer from it.
    let Some(tx) = tx else { return Ok(not_ready(answer)) };
    // The first index is not committed yet. Saying "not found" then would be wrong. To the agent it is the same state as matching a copied graph.
    if pending.all && !tx.query_row("SELECT EXISTS (SELECT 1 FROM file)", [], |row| row.get::<_, bool>(0))? {
        return Ok(not_ready(answer));
    }

    let (mut offset, mut source, mut snippets) = (0, request.source, request.snippets);
    if let Some(cursor) = &request.cursor {
        // The cursor is "position:what was given:query.snapshot". What to give follows what the first page decided.
        let parsed = cursor.split_once('.').and_then(|(place, seen)| {
            let (at, shown) = place.split_once(':')?;
            let (shown, key) = shown.split_once(':')?;
            let shown = match shown {
                "0" => (false, false),
                "1" => (true, false),
                "2" => (false, true),
                "3" => (true, true),
                _ => return None,
            };
            let at: usize = at.parse().ok()?;
            i64::try_from(at).ok()?;
            Some((at, shown, u64::from_str_radix(key, 16).ok()?, seen))
        });
        match parsed {
            Some((_, _, _, seen)) if seen != now => {
                answer["error"] = json!("revision_changed");
                answer["message"] = json!("The graph changed since the first page. Discard that page and query again without a cursor.");
                return Ok(answer);
            }
            Some((at, shown, key, _)) if key == query_key(request.name.as_deref(), request.file.as_deref()) => {
                (offset, (source, snippets)) = (at, shown);
            }
            Some(_) => {
                answer["error"] = json!("bad_cursor");
                answer["message"] = json!("This cursor belongs to a different query. Use the same name and file as the page that issued it.");
                return Ok(answer);
            }
            None => {
                answer["error"] = json!("bad_cursor");
                answer["message"] = json!("The cursor is not one this server issued.");
                return Ok(answer);
            }
        }
    }
    between();

    let limit = request.limit.clamp(1, MAX_LIMIT);
    // Given up to position `shown` of the list. If anything is left, say it was omitted and give a cursor.
    let rest = |answer: &mut Value, shown: usize, total: usize, file: Option<&str>| {
        if shown < total {
            let key = query_key(request.name.as_deref(), file);
            answer["omitted"] = json!(total - shown);
            answer["cursor"] = json!(format!("{shown}:{}:{key:016x}.{now}", u8::from(source) + 2 * u8::from(snippets)));
        }
    };

    let Some(asked) = &request.name else {
        // Asked without a name, the answer is that file's definition list.
        let path = request.file.as_deref().unwrap_or_default();
        let total: Option<usize> = tx
            .prepare_cached("SELECT (SELECT COUNT(*) FROM symbol s WHERE s.file = f.id) FROM file f WHERE f.path = ?1")?
            .query_row([path], |row| row.get(0))
            .optional()?;
        // No build condition is written for files not in the index. Nothing was decided by that condition.
        if let Some(profile) = total.and_then(|_| build_profile(path)) {
            answer["build_profile"] = json!(profile);
        }
        let limit = limit.min(reply_room(&answer, limit, 2));
        let page: Vec<Value> = tx
            .prepare_cached(
                "SELECT s.name, s.kind, s.container, s.line, s.end_line FROM symbol s JOIN file f ON f.id = s.file
                  WHERE f.path = ?1 ORDER BY s.line, s.id LIMIT ?2 OFFSET ?3",
            )?
            .query_map(params![path, limit, offset], |row| {
                Ok(json!({
                    "name": row.get::<_, String>(0)?,
                    "kind": row.get::<_, String>(1)?,
                    "in": row.get::<_, Option<String>>(2)?,
                    "line": row.get::<_, usize>(3)?,
                    "end_line": row.get::<_, usize>(4)?,
                }))
            })?
            .collect::<Result<_, _>>()?;
        answer["file"] = json!(path);
        if total.is_none() {
            answer["message"] = json!("This file is not in the index.");
        }
        answer["outline"] = json!(page);
        answer["total"] = json!({ "definitions": total.unwrap_or(0) });
        rest(&mut answer, offset + page.len(), total.unwrap_or(0), request.file.as_deref());
        return Ok(answer);
    };
    // Asked as `Owner.name`, only that holder's definitions are looked up.
    let (owner, name) = match asked.rsplit_once('.') {
        Some((owner, name)) => (Some(owner), name),
        None => (None, asked.as_str()),
    };

    let named: Vec<Found> = tx
        .prepare_cached(
            "SELECT s.id, f.id, f.path, s.kind, s.container, s.binding, s.line, s.end_line, f.hash
               FROM symbol s JOIN file f ON f.id = s.file
              WHERE s.name = ?1 AND (?2 IS NULL OR f.path = ?2) ORDER BY f.path, s.line, s.id",
        )?
        .query_map(params![name, request.file], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?))
        })?
        .collect::<Result<_, _>>()?;
    let owned = |container: Option<&str>| match owner {
        Some(owner) => container.is_some_and(|container| container == owner || container.strip_suffix(owner).is_some_and(|outer| outer.ends_with('.'))),
        None => true,
    };
    let found: Vec<&Found> = named.iter().filter(|row| owned(row.4.as_deref())).collect();

    let files: BTreeSet<&str> = found.iter().map(|row| row.2.as_str()).collect();
    // If a definition of a language split by one build was found, write that condition. In an answer mixed with sections of other languages, also say which file's condition it is.
    // ponytail: Go is the only language that writes a build condition. With two, write one line per language. Answers that give only a definition list (many files) do not name the file.
    let built: Vec<&str> = files.iter().copied().filter(|file| build_profile(file).is_some()).collect();
    if let Some(profile) = built.first().and_then(|file| build_profile(file)) {
        let mixed = built.len() < files.len() && files.len() <= SEVERAL;
        answer["build_profile"] = if mixed { json!(format!("{profile} for {}", built.join(", "))) } else { json!(profile) };
    }
    if files.is_empty() {
        let limit = limit.min(reply_room(&answer, limit, 3));
        let (total, page) = similar(&tx, name, limit, offset)?;
        answer["name"] = json!(asked);
        // Asked with a file chosen, the answer is that it is not in that file. Similar names are looked up in other files too.
        if let Some(file) = &request.file {
            answer["file"] = json!(file);
            if lang::of(file).is_none() {
                answer["unindexed_reason"] = json!(format!("{file} is not in an indexed language; galpi indexes TS/JS, Python, Go, Java and Rust"));
            }
        } else if total == 0 && !tx.query_row("SELECT EXISTS (SELECT 1 FROM file)", [], |row| row.get::<_, bool>(0))? {
            answer["unindexed_reason"] = json!("no TS/JS, Python, Go, Java or Rust files are indexed in this worktree");
        }
        answer["message"] = json!("No definition with this name in the indexed files.");
        answer["similar"] = json!(page);
        answer["total"] = json!({ "similar": total });
        rest(&mut answer, offset + page.len(), total, request.file.as_deref());
        return Ok(answer);
    }
    if files.len() > SEVERAL {
        // The same name is in many files. Give only the definition list and let the caller choose.
        let limit = limit.min(reply_room(&answer, limit, 2));
        let page: Vec<Value> = found.iter().skip(offset).take(limit).map(|row| describe(row)).collect();
        answer["name"] = json!(asked);
        answer["message"] = json!("Several files define this name. Call again with `file` set to one of them.");
        answer["matches"] = json!(page);
        answer["total"] = json!({ "definitions": found.len(), "files": files.len() });
        rest(&mut answer, offset + page.len(), found.len(), request.file.as_deref());
        return Ok(answer);
    }
    if files.len() > 1 {
        // If it is in only a few files, answer one section per file instead of asking again. Sections share the limit, and lines a section does not use pass to the next.
        let mut left = limit;
        let mut room = reply_room(&answer, limit, 1);
        let mut parts = Vec::new();
        for (at, file) in files.iter().enumerate() {
            let own: Vec<&Found> = found.iter().copied().filter(|row| row.2 == *file).collect();
            let remaining = files.len() - at;
            let window = Window { source, snippets, offset: 0, limit: left / remaining, lines: room / remaining, skip_unconfirmed: true };
            let mut part = json!({});
            let end = one_file(&tx, root, name, &named, &own, window, &mut part)?;
            left -= end.at;
            room -= end.lines;
            // A section's cursor is the position in the answer asked with that file chosen. Sent along with `file`, it continues from there.
            rest(&mut part, end.at, end.total, Some(file));
            parts.push(part);
        }
        answer["name"] = json!(asked);
        answer["parts"] = json!(parts);
        return Ok(answer);
    }
    let window = Window { source, snippets, offset, limit, lines: reply_room(&answer, limit, 0), skip_unconfirmed: false };
    let end = one_file(&tx, root, name, &named, &found, window, &mut answer)?;
    rest(&mut answer, end.at, end.total, request.file.as_deref());
    Ok(answer)
}

/// One definition of a name: definition, file, path, kind, holder, binding, first line, last line, file hash.
type Found = (i64, i64, String, String, Option<String>, Option<String>, usize, usize, i64);

fn describe((_, _, path, kind, container, _, line, end_line, _): &Found) -> Value {
    json!({ "file": path, "line": line, "end_line": end_line, "kind": kind, "in": container })
}

/// What one file's answer carries: up to `limit` items from `offset` in the list joining definitions, source and calls.
struct Window {
    source: bool,
    snippets: bool,
    offset: usize,
    limit: usize,
    /// This section's line count including headers, file paths, candidates and cursor.
    lines: usize,
    /// Stops before unconfirmed calls. Unconfirmed calls belong to the name, not the definition, so carrying them in a per-file answer would repeat them in every section.
    skip_unconfirmed: bool,
}

struct Page {
    skip: usize,
    limit: usize,
    lines: usize,
    shown: usize,
    full: bool,
}

impl Page {
    /// Picks what this page carries from one stretch of the joined list.
    fn take(&mut self, count: usize, lines_per_item: usize, heading: usize) -> Range<usize> {
        if self.full {
            return 0..0;
        }
        let first = self.skip.min(count);
        self.skip -= first;
        let shown = (count - first).min(self.limit).min(self.lines.saturating_sub(heading) / lines_per_item);
        self.limit -= shown;
        self.shown += shown;
        if shown > 0 {
            self.lines -= heading + shown * lines_per_item;
        }
        let end = first + shown;
        self.full = end < count;
        first..end
    }
}

struct PageEnd {
    at: usize,
    total: usize,
    /// Upper bound of lines this section used. Used to give the remaining limit to the next section.
    lines: usize,
}

/// Writes the answer for the definitions in one file (`found`) into `answer`: definitions, source, call sites, counts. `named` is every definition of that name.
// ponytail: in a per-file answer, what belongs to the name (unconfirmed count and candidates, sorting out calls not sorted at index time) is computed again for each section. If answers on a graph that was not sorted ahead are slow, compute once and pass it to the sections.
fn one_file(tx: &Connection, root: &Path, name: &str, named: &[Found], found: &[&Found], window: Window, answer: &mut Value) -> rusqlite::Result<PageEnd> {
    // A call can only reach a definition in its own language (TypeScript and JavaScript are one). Unconfirmed calls and candidates in other languages are left out.
    let family = |column: &str| lang::of(&found[0].2).map_or_else(|| "1".to_string(), |lang| lang::sql_like(column, lang.resolver));
    let (same_path, same_f) = (family("path"), family("f.path"));
    let Window { source, snippets, offset, limit, lines: line_limit, skip_unconfirmed } = window;
    let (file_id, path, hash) = (found[0].1, found[0].2.clone(), found[0].8);
    let ids: Vec<i64> = found.iter().map(|row| row.0).collect();
    let exported = found.iter().any(|row| row.5.as_deref() == Some("module"));

    // Call sites. Confirmed first, then unconfirmed. Each in path and line order.
    let (mut confirmed, mut unconfirmed) = (Listing::default(), Listing::default());
    let caller = |row: &rusqlite::Row| -> rusqlite::Result<Caller> { Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)) };
    const SHOWN: &str = "SELECT f.path, c.line, k.container, k.name";
    const PLACE: &str = "JOIN file f ON f.id = c.file LEFT JOIN symbol k ON k.id = c.caller";
    // Calls linked within the same file. Bare calls are linked by scope rules, calls through an object by the object's members.
    // Calls of this member through a class or object another file imported (`C.name()`) are also found per definition.
    let mut same_file = tx.prepare_cached(&format!("{SHOWN} FROM call c {PLACE} WHERE c.target = ?1"))?;
    let holder_only = through_holder_only();
    let mut through_holder = tx.prepare_cached(&format!("{SHOWN} FROM {THROUGH_HOLDER} {PLACE} WHERE s.id = ?1 AND {holder_only}"))?;
    let mut nested = tx.prepare_cached(&format!("{SHOWN} FROM {MEMBER_TYPE} {PLACE} WHERE s.id = ?1 AND {MEMBER_TYPE_ONLY}"))?;
    // For a fixed symbol s, STATIC_IMPORTED_UNIQUE depends only on (c.file, c.arity).
    // Grouping candidate calls by (c.file, c.arity) runs the correlated guard once per distinct pair
    // instead of once per call site, then expands matching calls back with `IS` so NULL arity still matches.
    let mut static_imported = tx.prepare_cached(&format!(
        "WITH target AS (
            SELECT id, file, name, container, arity FROM symbol
             WHERE id = ?1 AND kind = 'method' AND binding IN ('static', 'shared')
         ),
         groups AS MATERIALIZED (
            SELECT DISTINCT c.file, s.name, c.arity
              FROM target s
              CROSS JOIN import i ON i.target = s.file
                AND i.spec LIKE 'static %'
                AND (i.name = s.name OR i.name = '*')
                AND substr(i.spec, -length('.' || s.container || '.' || i.name)) = '.' || s.container || '.' || i.name
              CROSS JOIN call c ON c.file = i.file AND c.name = s.name
             WHERE c.free = 1 AND c.target IS NULL
               AND (s.arity IS NULL OR c.arity IS NULL OR s.arity >= 0 AND s.arity = c.arity OR s.arity < 0 AND c.arity >= -s.arity - 1)
         ),
         ok AS MATERIALIZED (
            SELECT c.file, c.arity
              FROM target s
              CROSS JOIN groups c
             WHERE {STATIC_IMPORTED_UNIQUE}
         )
         {SHOWN}
           FROM target s
           CROSS JOIN ok m
           CROSS JOIN call c ON c.file = m.file AND c.name = s.name AND c.arity IS m.arity
           {PLACE}
          WHERE c.free = 1 AND c.target IS NULL"
    ))?;
    for id in &ids {
        for statement in [&mut same_file, &mut through_holder, &mut nested, &mut static_imported] {
            let mut rows = statement.query([id])?;
            while let Some(row) = rows.next()? {
                confirmed.add(caller(row)?);
            }
        }
    }
    // Bare calls of this name imported by another file, and calls through this file imported as a whole module (`ns.name()`).
    // Rust enum variants (`Kind::Round`) and inline-mod items (`inner::foo`) are exported under `Container::name` with static binding.
    let mut export_locals: BTreeSet<String> = BTreeSet::new();
    if exported {
        export_locals.insert(name.to_string());
    }
    if lang::of(&path).is_some_and(|l| matches!(l.resolver, lang::Resolver::Rust)) {
        for row in found {
            if row.5.as_deref() == Some("static") {
                if let Some(container) = &row.4 {
                    export_locals.insert(format!("{container}::{name}"));
                }
            }
        }
    }
    for local in &export_locals {
        for (joined, only) in [(IMPORTED, IMPORTED_ONLY), (THROUGH_MODULE, THROUGH_MODULE_ONLY)] {
            let mut imported = tx.prepare_cached(&format!("{SHOWN} FROM {joined} {PLACE} WHERE e.file = ?1 AND e.local = ?2 AND {only}"))?;
            let mut rows = imported.query(params![file_id, local])?;
            while let Some(row) = rows.next()? {
                confirmed.add(caller(row)?);
            }
        }
    }
    // Calls through an object. Confirmed if following the written types linked them to a member of this definition; if linked to another definition, they are not this definition's calls.
    // Calls that could not be settled anywhere (`a.name()`) are unconfirmed. Without a type, which definition is unknown.
    // If what was sorted at index time is the current graph's, read it; if files remain to sort again, sort here. The answer is the same.
    // Sorted unconfirmed calls are only counted, and only the files on this page are read. A common name has unconfirmed calls in thousands of files.
    // Sorted confirmed calls record only the file of the definition. If a holder picked only some of that file's definitions, they cannot be split by that, so sort here.
    let whole = named.iter().filter(|row| row.1 == file_id).count() == found.len();
    let kept: Option<usize> = match whole && tx.prepare_cached("SELECT NOT EXISTS (SELECT 1 FROM stale)")?.query_row([], |row| row.get(0))? {
        true => Some(tx.prepare_cached(&format!("SELECT COALESCE(SUM(n), 0) FROM loose_file WHERE name = ?1 AND {same_path}"))?.query_row([name], |row| row.get(0))?),
        false => None,
    };
    if kept.is_some() {
        let mut tied = tx.prepare_cached(
            "SELECT f.path, g.file, g.n FROM (SELECT file, COUNT(*) AS n FROM tied WHERE def = ?2 AND name = ?1 GROUP BY file) g CROSS JOIN file f ON f.id = g.file",
        )?;
        let mut rows = tied.query(params![name, file_id])?;
        while let Some(row) = rows.next()? {
            confirmed.keep(row.get(0)?, row.get(1)?, row.get(2)?);
        }
    } else {
        let mut settled: HashSet<i64> = HashSet::new();
        for (call, symbol, container, within, (file, line, ..), ..) in through_type(tx, Scope::Named(name))? {
            settled.insert(call);
            if ids.contains(&symbol) {
                confirmed.add((file, line, container, within));
            }
        }
        let settled_sql = receiver_settled();
        let mut loose = tx.prepare_cached(&format!("{SHOWN}, c.id FROM call c {PLACE} WHERE c.name = ?1 AND {LOOSE} AND NOT {settled_sql} AND {same_f}"))?;
        let mut rows = loose.query([name])?;
        while let Some(row) = rows.next()? {
            if !settled.contains(&row.get(4)?) {
                unconfirmed.add(caller(row)?);
            }
        }
    }
    // Sorted rows are read only when they must be given. Confirmed rows are read first when they share a file with ones found here, to remove overlaps.
    const KEPT: &str = "CROSS JOIN call c ON c.id = h.call LEFT JOIN symbol k ON k.id = c.caller WHERE h.name = ?1 AND h.file = ?2";
    let mut kept_tied = tx.prepare_cached(&format!("SELECT c.line, k.container, k.name FROM tied h {KEPT} AND h.def = ?3"))?;
    let mut kept_loose = tx.prepare_cached(&format!("SELECT c.line, k.container, k.name FROM loose h {KEPT}"))?;
    let spot = |row: &rusqlite::Row| -> rusqlite::Result<Spot> { Ok((row.get(0)?, row.get(1)?, row.get(2)?)) };
    let mut read = |file: i64, tied: bool| -> rusqlite::Result<BTreeSet<Spot>> {
        if tied {
            kept_tied.query_map(params![name, file, file_id], spot)?.collect()
        } else {
            kept_loose.query_map(params![name, file], spot)?.collect()
        }
    };
    let callers_confirmed = confirmed.seal(|file| read(file, true))?;
    let callers_unconfirmed = match kept {
        Some(count) => count,
        None => unconfirmed.seal(|file| read(file, false))?,
    };

    // The first confirmed call site goes on the page first. With several same-named definitions, the first source line also gets room before the definition list.
    // With several same-named definitions, the definition lines are part of the list too. With one definition, its location heads every page.
    // Cursor positions are fixed by the indexed content. If a file changed and its source cannot be read, the positions stay.
    let source_lines: usize = found.iter().map(|row| row.7 - row.6 + 1).sum();
    let lead = if source { source_lines } else { 0 };
    let definitions = if found.len() > 1 { found.len() } else { 0 };
    let total = definitions + lead + callers_confirmed + callers_unconfirmed;
    let last = if skip_unconfirmed { total - callers_unconfirmed } else { total };
    let start = offset.min(last);
    // One line each for the definition's location (or the definition list summary), the call count and the cursor.
    let mut pagination = Page { skip: start, limit, lines: line_limit - 3, shown: 0, full: false };
    let priority = usize::from(callers_confirmed > 0);
    // Splitting lines across four sections can leave a single line. That line carries both the call location and the path.
    let inline_first = skip_unconfirmed && pagination.lines == 1 && priority > 0;
    let priority_page = pagination.take(priority, if inline_first { 1 } else { 2 }, 0);
    let opening = if definitions > 0 { lead.min(1) } else { 0 };
    let first_source = pagination.take(opening, 1, 0);
    let definitions_page = pagination.take(definitions, 1, 0);
    let rest_source = pagination.take(lead - opening, 1, 0);
    let source_start = if first_source.is_empty() { opening + rest_source.start } else { 0 };
    let source_page = source_start..opening + rest_source.end;
    // Pack confirmed call sites using exact per-file line counts: one line for a file path header only when
    // the file changes (carrying the file opened by `priority_page` when present), plus one line per site.
    let confirmed_page = {
        let rem = callers_confirmed - priority;
        if pagination.full {
            0..0
        } else {
            let first_rem = pagination.skip.min(rem);
            pagination.skip -= first_rem;
            let carry = (!priority_page.is_empty()).then(|| confirmed.0.keys().next().map(String::as_str)).flatten();
            let (shown, used) = confirmed.fit(priority + first_rem, (rem - first_rem).min(pagination.limit), pagination.lines, carry);
            pagination.limit -= shown;
            pagination.shown += shown;
            pagination.lines -= used;
            let end = first_rem + shown;
            pagination.full = end < rem;
            first_rem..end
        }
    };
    let first = if priority_page.is_empty() { priority + confirmed_page.start } else { priority_page.start };
    let past = first + priority_page.len() + confirmed_page.len();

    let (candidate_count, mut listed) = if callers_unconfirmed > 0 { candidates(tx, name, &same_f)? } else { (0, Vec::new()) };
    // One unconfirmed site needs at least four lines: description, candidates, file path, call. If the candidates do not fit, use a cursor.
    let shown_candidates = listed.len().min(pagination.lines.saturating_sub(3)).max(usize::from(!listed.is_empty()));
    let remaining_unconfirmed = if skip_unconfirmed { 0 } else { callers_unconfirmed };
    let unknown_page = pagination.take(remaining_unconfirmed, 2, 1 + shown_candidates);
    if !unknown_page.is_empty() {
        listed.truncate(shown_candidates);
    }

    let visible = if found.len() == 1 { found } else { &found[definitions_page] };
    answer["symbol"] = json!({
        "name": name, "file": path,
        "definitions": visible.iter().map(|row| describe(row)).collect::<Vec<_>>(),
    });
    if definitions > 0 {
        answer["symbol"]["definition_count"] = json!(definitions);
    }
    // Contents of files read for this answer. None for files changed since indexing. That content is not shown as if it were current.
    let mut texts: HashMap<String, Option<String>> = HashMap::new();
    if !source_page.is_empty() {
        let text = unchanged(root, &path, hash);
        let lines: Option<Vec<&str>> = text.as_ref().map(|text| text.lines().collect());
        let mut chunks = Vec::new();
        // Where this definition starts in the stream of the definitions' lines.
        let mut at = 0;
        for row in found {
            let (first, length) = (row.6, row.7 - row.6 + 1);
            let (start, end) = (source_page.start.max(at), source_page.end.min(at + length));
            at += length;
            if start >= end {
                continue;
            }
            // Lines on this page. In file line numbers, [first_line, past).
            let (first_line, past) = (first + start - (at - length), first + end - (at - length));
            chunks.push(match &lines {
                Some(lines) => json!({ "from_line": first_line, "text": lines.get(first_line - 1..past - 1).unwrap_or(&[]).iter().map(|line| cut(line)).collect::<Vec<_>>().join("\n") }),
                None => json!({ "from_line": first_line, "to_line": past - 1, "unavailable": "The file changed after it was indexed." }),
            });
        }
        answer["source"] = json!(chunks);
        texts.insert(path.clone(), text);
    }
    let mut page: Vec<(String, Spot, &str)> = Vec::new();
    for (path, spot) in confirmed.slice(first, past, |file| read(file, true))? {
        page.push((path.to_string(), spot, "confirmed"));
    }
    // Unconfirmed comes after confirmed. Among unconfirmed alone, the positions are [skip, stop).
    let (skip, stop) = (unknown_page.start, unknown_page.end);
    if kept.is_some() {
        // Read in path order and count positions by sites per file. Read call lines only for files on the page, and stop when the page is full.
        let mut files = tx.prepare_cached(&format!("SELECT path, file, n FROM loose_file WHERE name = ?1 AND {same_path} ORDER BY path"))?;
        let mut rows = files.query([name])?;
        let mut at = 0;
        while at < stop {
            let Some(row) = rows.next()? else { break };
            let count: usize = row.get(2)?;
            let (start, end) = (skip.max(at), stop.min(at + count));
            if start < end {
                let path: String = row.get(0)?;
                for spot in read(row.get(1)?, false)?.into_iter().skip(start - at).take(end - start) {
                    page.push((path.clone(), spot, "unconfirmed"));
                }
            }
            at += count;
        }
    } else {
        for (path, spot) in unconfirmed.slice(skip, stop, |file| read(file, false))? {
            page.push((path.to_string(), spot, "unconfirmed"));
        }
    }
    if snippets {
        // Each calling file is read only once per answer.
        let mut hash_of = tx.prepare_cached("SELECT hash FROM file WHERE path = ?1")?;
        for (path, ..) in &page {
            if !texts.contains_key(path) {
                let hash: i64 = hash_of.query_row([path], |row| row.get(0))?;
                texts.insert(path.clone(), unchanged(root, path, hash));
            }
        }
    }
    let lines: HashMap<&str, Vec<&str>> = texts.iter().filter(|_| snippets).filter_map(|(path, text)| Some((path.as_str(), text.as_deref()?.lines().collect()))).collect();
    let mut changed: BTreeSet<&str> = BTreeSet::new();
    let mut callers: Vec<Value> = Vec::new();
    for (at, (path, (line, container, within), certainty)) in page.iter().enumerate() {
        let within = match (container, within) {
            (Some(container), Some(within)) => Some(format!("{container}.{within}")),
            (None, Some(within)) => Some(within.clone()),
            _ => None,
        };
        let mut site = json!({ "file": path, "line": line, "in": within, "certainty": certainty });
        if inline_first && at == 0 {
            site["inline"] = json!(true);
        }
        if snippets {
            match lines.get(path.as_str()) {
                Some(lines) => {
                    if let Some(text) = lines.get(line.wrapping_sub(1)) {
                        site["text"] = json!(clip(text));
                    }
                }
                None => {
                    changed.insert(path);
                }
            }
        }
        callers.push(site);
    }
    answer["callers"] = json!(callers);
    if !changed.is_empty() {
        answer["changed"] = json!(changed);
    }
    answer["total"] = json!({ "source_lines": source_lines, "confirmed_callers": callers_confirmed, "unconfirmed_callers": callers_unconfirmed });
    if callers_unconfirmed > 0 {
        // Candidate definitions an unconfirmed link may point to. Every definition of the same name.
        answer["unconfirmed_candidates"] = json!({ "count": candidate_count, "definitions": listed });
    }
    Ok(PageEnd { at: start + pagination.shown, total, lines: line_limit - pagination.lines })
}

/// Turns the answer into text for agents and people. This is the only place that knows the text format.
pub fn render(answer: &Value) -> String {
    fn text(value: &Value) -> &str {
        value.as_str().unwrap_or_default()
    }
    fn list(value: &Value) -> &[Value] {
        value.as_array().map_or(&[], Vec::as_slice)
    }
    // The definition's name. `Owner.name` if it has a holder.
    let full = |container: &Value, name: &str| match container.as_str() {
        Some(container) => format!("{container}.{name}"),
        None => name.to_string(),
    };
    let within = |container: &Value| container.as_str().map(|container| format!(" in {container}")).unwrap_or_default();
    let mut out = String::new();
    macro_rules! line {
        ($($part:tt)*) => {{
            let start = out.len();
            write!(out, $($part)*).expect("writing to a String does not fail");
            // Even if an item such as a file path contains a line break, one item is written on one line.
            if out[start..].contains(['\n', '\r']) {
                let single = out[start..].replace('\n', "\\n").replace('\r', "\\r");
                out.truncate(start);
                out.push_str(&single);
            }
            out.push('\n');
        }};
    }

    if let Some(root) = answer["worktree"].as_str() {
        let revision = &answer["revision"];
        line!("worktree {root} @ {}.{}", text(&revision["commit"]).chars().take(12).collect::<String>(), text(&revision["index"]));
    }
    let refreshing = &answer["refreshing"];
    match text(&refreshing["scope"]) {
        "all" => line!("refreshing: all"),
        "files" => {
            let files = list(&refreshing["files"]);
            let count = files.len() + refreshing["more"].as_u64().unwrap_or(0) as usize;
            let shown: Vec<&str> = files.iter().take(REFRESHING).map(text).collect();
            let more = if count > shown.len() { format!(" (+{} more)", count - shown.len()) } else { String::new() };
            line!("refreshing: {count} files: {}{more}", shown.join(", "));
        }
        _ => {}
    }
    if let Some(code) = answer["error"].as_str() {
        line!("error {code}: {}", text(&answer["message"]));
        return out;
    }
    if let Some(profile) = answer["build_profile"].as_str() {
        line!("analysis: {profile}");
    }

    if let Some(outline) = answer["outline"].as_array() {
        let file = text(&answer["file"]);
        if answer["message"].is_string() {
            line!("{file} is not in the index");
            return out;
        }
        line!("{file}: {} definitions", answer["total"]["definitions"]);
        for row in outline {
            line!("{}-{} {} {}", row["line"], row["end_line"], text(&row["kind"]), full(&row["in"], text(&row["name"])));
        }
    } else if let Some(similar) = answer["similar"].as_array() {
        let reason = answer["unindexed_reason"].as_str().map(|r| format!(" ({r})")).unwrap_or_default();
        line!("no definition named \"{}\"{}{reason}", text(&answer["name"]), within(&answer["file"]));
        if !similar.is_empty() {
            line!("similar names:");
        }
        for row in similar {
            line!("{} {} {}:{}{}", text(&row["name"]), text(&row["kind"]), text(&row["file"]), row["line"], within(&row["in"]));
        }
    } else if let Some(matches) = answer["matches"].as_array() {
        line!("\"{}\" is defined in {} files; pass `file` to choose one", text(&answer["name"]), answer["total"]["files"]);
        for row in matches {
            line!("{}:{}-{} {}{}", text(&row["file"]), row["line"], row["end_line"], text(&row["kind"]), within(&row["in"]));
        }
    } else {
        // In a per-file answer each section, otherwise the whole answer, is one file's answer.
        let parts = answer["parts"].as_array();
        if let Some(parts) = parts {
            line!("\"{}\" is defined in {} files", text(&answer["name"]), parts.len());
        }
        for answer in parts.map_or(std::slice::from_ref(answer), Vec::as_slice) {
            let symbol = &answer["symbol"];
            let name = text(&symbol["name"]);
            let definitions = list(&symbol["definitions"]);
            let count = symbol["definition_count"].as_u64().unwrap_or(0);
            if (definitions.len() as u64) < count {
                line!("{}: {count} definitions named {name} ({} source lines)", text(&symbol["file"]), answer["total"]["source_lines"]);
            }
            for row in definitions {
                line!("{}:{}-{} {} {}", text(&row["file"]), row["line"], row["end_line"], text(&row["kind"]), full(&row["in"], name));
            }
            for chunk in list(&answer["source"]) {
                let from = chunk["from_line"].as_u64().unwrap_or(0);
                match chunk["text"].as_str() {
                    Some(source) => {
                        for (at, source) in source.split('\n').enumerate() {
                            line!("{}| {source}", from + at as u64);
                        }
                    }
                    None => line!("{from}-{} unavailable: the file changed after it was indexed", chunk["to_line"]),
                }
            }
            line!("callers: {} confirmed, {} unconfirmed", answer["total"]["confirmed_callers"], answer["total"]["unconfirmed_callers"]);
            let changed = list(&answer["changed"]);
            // The calling file's name is written once while that file's call sites continue. Unconfirmed sites are grouped apart from confirmed ones.
            let mut run: Option<(&str, &str)> = None;
            for site in list(&answer["callers"]) {
                let (file, certainty) = (text(&site["file"]), text(&site["certainty"]));
                if certainty == "unconfirmed" && run.is_none_or(|(_, certainty)| certainty != "unconfirmed") {
                    let candidates = &answer["unconfirmed_candidates"];
                    let listed = list(&candidates["definitions"]);
                    let shown = listed.len() as u64;
                    let partial = if shown < candidates["count"].as_u64().unwrap_or(0) { format!(" (showing {shown})") } else { String::new() };
                    line!("unconfirmed: the receiver's type is unknown; {} definitions are named {name}{partial}", candidates["count"]);
                    for row in listed {
                        line!("  candidate {}:{} {}{}", text(&row["file"]), row["line"], text(&row["kind"]), within(&row["in"]));
                    }
                }
                let snippet = site["text"].as_str().map(|snippet| format!(" | {snippet}")).unwrap_or_default();
                let changed = if changed.iter().any(|path| path == file) { " (changed since indexed)" } else { "" };
                let within = site["in"].as_str().unwrap_or("-");
                if site["inline"] == true {
                    line!("  call {file}:{} {within}{changed}{snippet}", site["line"]);
                } else {
                    if run != Some((file, certainty)) {
                        line!("{file}{changed}");
                    }
                    line!("  {} {within}{snippet}", site["line"]);
                }
                run = Some((file, certainty));
            }
            // A section's cursor is the position in the answer asked with that file chosen. The `file` to send with it is written alongside.
            if let (Some(_), Some(cursor)) = (parts, answer["cursor"].as_str()) {
                line!("more: {} omitted; file {} cursor {cursor}", answer["omitted"], text(&answer["symbol"]["file"]));
            }
        }
    }
    if let Some(cursor) = answer["cursor"].as_str() {
        line!("more: {} omitted; cursor {cursor}", answer["omitted"]);
    }
    out
}

/// One call linked as confirmed: calling file, line, called name, whether bare, definition file, definition name, and its line range when linked to one definition.
pub type Confirmed = (String, usize, String, bool, String, String, Option<(usize, usize)>);

/// Every call linked as confirmed. The same conditions as what `find` answers as confirmed. Used by measurements against compiler answers.
pub fn confirmed(db: &Connection) -> rusqlite::Result<Vec<Confirmed>> {
    let row = |row: &rusqlite::Row| -> rusqlite::Result<Confirmed> {
        let lines: (Option<usize>, Option<usize>) = (row.get(6)?, row.get(7)?);
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, lines.0.zip(lines.1)))
    };
    const SHOWN: &str = "SELECT f.path, c.line, c.name, c.lexical, d.path";
    const FILES: &str = "JOIN file f ON f.id = c.file JOIN file d ON d.id";
    let mut found: Vec<Confirmed> = db
        .prepare(&format!("{SHOWN}, t.name, t.line, t.end_line FROM call c JOIN symbol t ON t.id = c.target {FILES} = c.file"))?
        .query_map([], row)?
        .collect::<Result<_, _>>()?;
    // `find` answers calls on the importing side only when the definition whose name is bound at the outermost level is in that file,
    // or (for Rust) when a scoped export (`Enum::Variant`, `inline_mod::item`) points to a static item in that container.
    for (joined, only) in [(IMPORTED, IMPORTED_ONLY), (THROUGH_MODULE, THROUGH_MODULE_ONLY)] {
        let across = db
            .prepare(&format!(
                "{SHOWN}, e.local, NULL, NULL FROM {joined} {FILES} = e.file
                  WHERE {only} AND EXISTS (SELECT 1 FROM symbol s WHERE s.file = e.file AND s.name = e.local AND s.binding = 'module')"
            ))?
            .query_map([], row)?
            .collect::<Result<Vec<_>, _>>()?;
        found.extend(across);
        let scoped = db
            .prepare(&format!(
                "{SHOWN}, s.name, s.line, s.end_line FROM {joined} {FILES} = e.file
                  CROSS JOIN symbol s ON s.file = e.file AND s.binding = 'static' AND s.container || '::' || s.name = e.local
                  WHERE {only} AND instr(e.local, '::') > 0"
            ))?
            .query_map([], row)?
            .collect::<Result<Vec<_>, _>>()?;
        found.extend(scoped);
    }
    let holder_only = through_holder_only();
    let through = db
        .prepare(&format!("{SHOWN}, s.name, s.line, s.end_line FROM {THROUGH_HOLDER} {FILES} = s.file WHERE {holder_only}"))?
        .query_map([], row)?
        .collect::<Result<Vec<_>, _>>()?;
    found.extend(through);
    let nested = db
        .prepare(&format!("{SHOWN}, s.name, s.line, s.end_line FROM {MEMBER_TYPE} {FILES} = s.file WHERE {MEMBER_TYPE_ONLY}"))?
        .query_map([], row)?
        .collect::<Result<Vec<_>, _>>()?;
    found.extend(nested);
    let imported = db
        .prepare(&format!("{SHOWN}, s.name, s.line, s.end_line FROM {STATIC_IMPORTED} {FILES} = s.file WHERE {STATIC_IMPORTED_ONLY}"))?
        .query_map([], row)?
        .collect::<Result<Vec<_>, _>>()?;
    found.extend(imported);
    found.extend(through_type(db, Scope::Everything)?.into_iter().map(|typed| typed.4));
    Ok(found)
}

fn candidates(db: &Connection, name: &str, same: &str) -> rusqlite::Result<(usize, Vec<Value>)> {
    let count: usize = db
        .prepare_cached(&format!("SELECT COUNT(*) FROM symbol s JOIN file f ON f.id = s.file WHERE s.name = ?1 AND {same}"))?
        .query_row([name], |row| row.get(0))?;
    let listed = db
        .prepare_cached(&format!(
            "SELECT f.path, s.line, s.kind, s.container FROM symbol s JOIN file f ON f.id = s.file WHERE s.name = ?1 AND {same} ORDER BY f.path, s.line LIMIT ?2",
        ))?
        .query_map(params![name, CANDIDATES], |row| {
            Ok(json!({ "file": row.get::<_, String>(0)?, "line": row.get::<_, usize>(1)?, "kind": row.get::<_, String>(2)?, "in": row.get::<_, Option<String>>(3)? }))
        })?
        .collect::<Result<_, _>>()?;
    Ok((count, listed))
}

/// The number of definitions with similar names and those at positions [offset, offset + limit). Ordered: names differing only in case, names starting with it, names containing it.
// ponytail: scans the whole definition table. If many definitions make it slow, add an index that finds names by fragment.
fn similar(db: &Connection, name: &str, limit: usize, offset: usize) -> rusqlite::Result<(usize, Vec<Value>)> {
    if name.is_empty() {
        return Ok((0, Vec::new()));
    }
    // Makes characters LIKE treats specially match literally.
    let literal: String = name.chars().flat_map(|letter| matches!(letter, '%' | '_' | '\\').then_some('\\').into_iter().chain([letter])).collect();
    let (inside, leading) = (format!("%{literal}%"), format!("{literal}%"));
    let count = db.prepare_cached("SELECT COUNT(*) FROM symbol WHERE name LIKE ?1 ESCAPE '\\'")?.query_row([&inside], |row| row.get(0))?;
    let listed = db
        .prepare_cached(
            "SELECT s.name, s.kind, f.path, s.line, s.container FROM symbol s JOIN file f ON f.id = s.file
              WHERE s.name LIKE ?1 ESCAPE '\\'
              ORDER BY CASE WHEN s.name = ?2 COLLATE NOCASE THEN 0 WHEN s.name LIKE ?3 ESCAPE '\\' THEN 1 ELSE 2 END, length(s.name), s.name, f.path, s.line
              LIMIT ?4 OFFSET ?5",
        )?
        .query_map(params![inside, name, leading, limit, offset], |row| {
            Ok(json!({
                "name": row.get::<_, String>(0)?,
                "kind": row.get::<_, String>(1)?,
                "file": row.get::<_, String>(2)?,
                "line": row.get::<_, usize>(3)?,
                "in": row.get::<_, Option<String>>(4)?,
            }))
        })?
        .collect::<Result<_, _>>()?;
    Ok((count, listed))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Checks, for each repository layout, that reading `.git` directly gives git's answer. Falling back to asking git is only slower with the same answer, so the directly read value is checked.
    #[test]
    fn checked_out_commit_read_without_git_matches_git() {
        let git = |dir: &Path, args: &[&str]| {
            let done = Command::new("git")
                .current_dir(dir)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .args(["-c", "user.name=test", "-c", "user.email=test@example.invalid", "-c", "init.defaultBranch=main"])
                .args(args)
                .output()
                .unwrap();
            assert!(done.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&done.stderr));
        };
        let both = |dir: &Path, shape: &str| {
            let asked = ask_git(dir);
            assert_eq!(asked.len(), 40, "{shape}");
            assert_eq!(read_head(&dir.join(".git")), Some(asked.clone()), "{shape}");
            assert_eq!(head(dir), asked, "{shape}");
            asked
        };
        let base = std::env::temp_dir().join(format!("galpi-head-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (dir, other) = (base.join("main"), base.join("other"));
        fs::create_dir_all(dir.join("src")).unwrap();
        assert_eq!(head(&dir), "none", "folder that is not a git repository");
        git(&dir, &["init", "-q"]);
        assert_eq!(head(&dir), "none", "repository without commits");
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let first = both(&dir, "repository with loose branch files");
        assert_eq!(head(&dir.join("src")), first, "folder inside the repository");
        git(&dir, &["pack-refs", "--all"]);
        assert_eq!(both(&dir, "repository with packed branches"), first);
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "second"]);
        let second = both(&dir, "repository committed to after packing");
        assert_ne!(second, first, "loose files win over packed refs");
        git(&dir, &["worktree", "add", "-q", "-b", "side", other.to_str().unwrap(), &first]);
        assert_eq!(both(&other, "worktree with another branch checked out"), first);
        git(&other, &["checkout", "-q", "--detach", &second]);
        assert_eq!(both(&other, "worktree with a detached commit checked out"), second);
        git(&other, &["checkout", "-q", "side"]);
        git(&dir, &["pack-refs", "--all"]);
        assert_eq!(both(&other, "worktree with a packed branch checked out"), first);
        let _ = fs::remove_dir_all(&base);
    }

    /// Checks that the grouped STATIC_IMPORTED lookup in `find` matches direct STATIC_IMPORTED_ONLY
    /// across single/wildcard imports, NULL arity, overloads, superclasses, stale indexes, owner filters and pagination.
    #[test]
    fn static_imported_grouped_query_matches_direct_query_on_edge_cases() {
        let base = std::env::temp_dir().join(format!("galpi-static-imp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let base = fs::canonicalize(&base).unwrap();
        let write = |rel: &str, body: &str| {
            let at = base.join(rel);
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(at, body).unwrap();
        };
        write("p/BaseClean.java", "package p;\npublic class BaseClean { public static void other() {} }\n");
        write("p/BaseBusy.java", "package p;\npublic class BaseBusy { public static void ev(int x) {} }\n");
        write(
            "p/Helper.java",
            "package p;\npublic class Helper extends BaseClean {\n    public static void ev(String... xs) {}\n    public static void ov(int a) {}\n    public static void ov(int a, int b) {}\n}\nclass SameFileOther {\n    public static void ev(int a, int b) {}\n}\n",
        );
        write("p/BusySub.java", "package p;\npublic class BusySub extends BaseBusy {\n    public static void ev(String a) {}\n}\n");
        write(
            "q/SingleAndWild.java",
            "package q;\nimport static p.Helper.ev;\nimport static p.Helper.*;\npublic class SingleAndWild {\n    void run() {\n        ev();\n        ev(\"a\");\n        ev(\"a\", \"b\");\n        ev(\"a\", \"b\", \"c\");\n        ov(1);\n        ov(1, 2);\n    }\n}\n",
        );
        write(
            "q/Competing.java",
            "package q;\nimport static p.Helper.*;\nimport static external.Unknown.*;\npublic class Competing { void run() { ev(\"x\"); } }\n",
        );
        write(
            "q/SingleShadowsWild.java",
            "package q;\nimport static p.Helper.ev;\nimport static external.Unknown.*;\npublic class SingleShadowsWild { void run() { ev(\"x\"); } }\n",
        );
        write(
            "q/FromBusySub.java",
            "package q;\nimport static p.BusySub.ev;\npublic class FromBusySub { void run(Object x) { ev(\"x\"); ev(x.toString()); } }\n",
        );
        let db_path = base.join("index.sqlite");
        let mut idx = crate::index::Index::open(&base, &db_path).unwrap();
        idx.sync(crate::index::Scan::Everything).unwrap();
        idx.settle_all().unwrap();
        // Force one call's arity to NULL to verify `c.arity IS m.arity` handles NULL arity identically.
        let conn = Connection::open(&db_path).unwrap();
        conn.execute("UPDATE call SET arity = NULL WHERE name = 'ev' AND line = 6", []).unwrap();

        let direct = |sym_id: i64| -> BTreeSet<(String, usize)> {
            conn.prepare(&format!(
                "SELECT f.path, c.line FROM {STATIC_IMPORTED} JOIN file f ON f.id = c.file WHERE s.id = ?1 AND {STATIC_IMPORTED_ONLY}"
            ))
            .unwrap()
            .query_map([sym_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, usize>(1)?)))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
        };
        let collect_pages = |name: &str, file: &str, limit: usize| -> (usize, BTreeSet<(String, usize)>) {
            let mut cursor = None;
            let mut seen = BTreeSet::new();
            let mut total = 0;
            for _ in 0..20 {
                let req = Request {
                    name: Some(name.into()),
                    file: Some(file.into()),
                    limit,
                    cursor: cursor.clone(),
                    source: true,
                    snippets: false,
                };
                let ans = find(&conn, &base, &req, &Pending::default(), || {}).unwrap();
                total = ans["total"]["confirmed_callers"].as_u64().unwrap_or_else(|| panic!("unexpected answer: {ans}")) as usize;
                for c in ans["callers"].as_array().unwrap() {
                    if c["certainty"].as_str() == Some("confirmed") {
                        seen.insert((c["file"].as_str().unwrap().to_string(), c["line"].as_u64().unwrap() as usize));
                    }
                }
                cursor = ans["cursor"].as_str().map(str::to_string);
                if cursor.is_none() {
                    break;
                }
            }
            (total, seen)
        };

        // 1. Helper.ev (owner filter + NULL arity at line 6 + varargs + competing unresolved wildcard rejected + single-static-import shadows wildcard via tied + tight pagination)
        let helper_ev: i64 = conn
            .query_row("SELECT s.id FROM symbol s JOIN file f ON f.id = s.file WHERE f.path = 'p/Helper.java' AND s.container = 'Helper' AND s.name = 'ev'", [], |r| r.get(0))
            .unwrap();
        let expected_direct = direct(helper_ev);
        assert_eq!(expected_direct.len(), 4, "all 4 calls in SingleAndWild (including NULL arity at line 6), excluding Competing and SingleShadowsWild");
        let mut expected_ev = expected_direct;
        expected_ev.insert(("q/SingleShadowsWild.java".to_string(), 4));
        let (total_ev, got_ev) = collect_pages("Helper.ev", "p/Helper.java", 2);
        assert_eq!(total_ev, expected_ev.len());
        assert_eq!(got_ev, expected_ev);

        // 2. Helper.ov (two distinct arities in one file via wildcard import)
        let (total_ov, got_ov) = collect_pages("Helper.ov", "p/Helper.java", 60);
        assert_eq!(total_ov, 2);
        assert_eq!(got_ov.len(), 2);

        // 3. BusySub.ev (superclass has ev(int) matching arity 1: direct STATIC_IMPORTED_ONLY skips it,
        //    overload resolution links ev("x") by String argument type while leaving ev(x.toString()) with unknown arg unlinked)
        let busy_ev: i64 = conn
            .query_row("SELECT s.id FROM symbol s JOIN file f ON f.id = s.file WHERE f.path = 'p/BusySub.java' AND s.name = 'ev'", [], |r| r.get(0))
            .unwrap();
        assert!(direct(busy_ev).is_empty());
        let (total_busy, got_busy) = collect_pages("ev", "p/BusySub.java", 60);
        assert_eq!(total_busy, 1);
        assert_eq!(got_busy, BTreeSet::from([("q/FromBusySub.java".to_string(), 3)]));

        // 4. Stale index still returns the exact same static-imported callers.
        let file_id: i64 = conn.query_row("SELECT id FROM file WHERE path = 'q/SingleAndWild.java'", [], |r| r.get(0)).unwrap();
        conn.execute("INSERT OR IGNORE INTO stale (file, seed) VALUES (?1, 0)", [file_id]).unwrap();
        let (total_stale, got_stale) = collect_pages("Helper.ev", "p/Helper.java", 20);
        assert_eq!(total_stale, expected_ev.len());
        assert_eq!(got_stale, expected_ev);

        let _ = fs::remove_dir_all(&base);
    }
}
