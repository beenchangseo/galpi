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
    cycles,
    diff::{self, some},
    extract::{EITHER, MADE, NESTED, SUPERCLASS, fits},
    hierarchy,
    index::{View, fingerprint, view},
    go_types, java_types, lang,
    links::{self, Callers, Wrapper},
    list::{Item, List, quote},
    mentions::{self, Given},
    overview, properties, python_types, rust_types, several, ts_types,
    uses::{self, Uses},
    walk, words,
};

/// Default number of answer lines given at once.
pub const DEFAULT_LIMIT: usize = 60;
const MAX_LIMIT: usize = 1000;
/// If nobody asked for a limit, callers are given up to this many lines when those are all of them. Whoever changes a definition needs all, and another question costs more than the lines.
pub const WHOLE: usize = 200;
/// Even a small limit must fit the headers of four sections, the call count and the cursor.
pub const MIN_REPLY_LINES: usize = 20;
/// Length of the candidate list attached to an unconfirmed link.
const CANDIDATES: usize = 10;
/// Lines of uses that are not calls in an answer of `DEFAULT_LIMIT` lines that asks for callers. A longer answer has more of them.
const FIRST_USES: usize = 5;
/// The source of a calling line is cut at this many characters.
const SNIPPET: usize = 160;
/// One source line of a definition is cut at this many characters.
const SOURCE_LINE: usize = 400;
/// Fewest and most lines of code given for one call when an answer has lines left.
const AROUND: Range<usize> = 5..40;
/// Lines given of each long definition when its callers would have no room: the second try, and the first.
const BODY: Range<usize> = 8..30;
/// Number of refreshing files named in a text answer.
const REFRESHING: usize = 3;
/// A section with no more lines than this leaves out the line of what the definition calls.
const ROOM_FOR_CALLS: usize = 8;
/// If the same name is in up to this many files, answer per file instead of asking to choose.
pub const SEVERAL: usize = 4;

/// Links bare calls of a name another file imported to that name's definition. Only where the name is not bound again inside that file.
/// CROSS JOIN means look up in the order written. Starting from one export row is fast; starting from calls scans every call.
pub(crate) const IMPORTED: &str = "export e
    CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name
    CROSS JOIN call c ON c.file = i.file AND c.name = i.local";
/// A call of a destructured name (`const { f } = x; f()`) has an object even though it is a bare call. The name is bound again in this file, so it is not an imported name.
/// A Java super(...) keeps its superclass's name in `via` and matches only the row importing that superclass as `super` (`supers` in extract.rs).
/// A super(...) without that name (its class names no superclass, so it builds Object) matches none.
pub(crate) const IMPORTED_ONLY: &str = "e.from_name IS NULL AND c.lexical = 1 AND c.target IS NULL AND c.receiver IS NULL AND (c.via IS NULL AND i.local <> 'super' OR i.local = 'super' AND c.via = i.name) AND c.value IS NULL";
/// Links calls through a whole-module import name (`ns.f()`) to the definition of f. At index time the file is recorded as importing f under the name `ns.f`.
pub(crate) const THROUGH_MODULE: &str = "export e
    CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name
    CROSS JOIN call c ON c.file = i.file AND c.name = i.name AND i.local = c.receiver || '.' || c.name";
pub(crate) const THROUGH_MODULE_ONLY: &str = "e.from_name IS NULL AND c.target IS NULL";
/// Links calls through an imported class or object (`C.m()`) to that member. s is the member, e is the row that exports its holder.
pub(crate) const THROUGH_HOLDER: &str = "symbol s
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
pub(crate) fn through_holder_only() -> String {
    let rust_like = lang::sql_like("rf.path", lang::Resolver::Rust);
    format!(
        "{THROUGH_HOLDER_ONLY} AND NOT (EXISTS (SELECT 1 FROM file rf WHERE rf.id = s.file AND {rust_like}) AND EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.container = s.container AND o.name = s.name AND o.id <> s.id AND o.binding IN ('static', 'shared')))"
    )
}
/// Links `new Inner()` written with one name to an imported member type (Java). s is the member type, e the export row of its top-level holder, g that file's package row.
/// - A single-type import (`import a.b.Outer.Inner`): its row points at the holder's file, and its def is the member type's export row (`Outer.Inner`) when there is one.
///   A row under another name (`Outer.Inner`) stands for a type written that way in the file and imports nothing.
/// - A type star (`import a.b.Outer.*`, or static, which imports static member types only). A star-imported name is shadowed by the same package and by single-type imports,
///   so only calls whose name has no single-type import and no same-package or package-star hit link (`java_scope` in index.rs).
///   Two stars giving the same name is code javac rejects.
/// A holder that is not top-level (Outer.Mid.Inner) does not link. Member types inherited from ancestors are not read.
pub(crate) const MEMBER_TYPE: &str = "symbol s
    CROSS JOIN export e ON e.file = s.file AND e.local = s.container AND e.from_name IS NULL AND instr(e.name, '.') = 0
    CROSS JOIN export g ON g.file = s.file AND g.name = ''
    CROSS JOIN import i ON i.target = s.file AND (i.name = s.name AND i.local = i.name AND i.spec = g.local || '.' || e.name || '.' || s.name
        OR i.name = '*' AND (i.spec = g.local || '.' || e.name || '.*' OR i.spec = 'static ' || g.local || '.' || e.name || '.*' AND s.binding = 'static'))
    CROSS JOIN call c ON c.file = i.file AND c.name = s.name";
pub(crate) const MEMBER_TYPE_ONLY: &str = "s.kind NOT IN ('method', 'constructor') AND s.binding IS NOT NULL AND c.lexical = 1 AND c.target IS NULL AND c.receiver IS NULL AND c.via IS NULL AND c.value IS NULL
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
pub(crate) const STATIC_IMPORTED_UNIQUE: &str = static_imported_unique!();
pub(crate) const STATIC_IMPORTED_ONLY: &str = concat!(
    "i.spec LIKE 'static %' AND c.free = 1 AND c.target IS NULL AND s.kind = 'method' AND s.binding IN ('static', 'shared') AND (s.arity IS NULL OR c.arity IS NULL OR s.arity >= 0 AND s.arity = c.arity OR s.arity < 0 AND c.arity >= -s.arity - 1)
    AND ",
    static_imported_unique!()
);
const _: () = assert!(SUPERCLASS == 4294967293, "STATIC_IMPORTED_ONLY writes the rank as a number");
/// A call whose object is an imported name that reaches a definition. Which definition it calls is settled, so it is not an unconfirmed call of another definition that only shares the name.
pub(crate) fn receiver_settled() -> String {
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
///   The step carries the class the climb started from (ofile, oname).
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
         WHERE c.value IS NOT NULL AND k.target IS NULL AND k.lexical = 0{gated}{imported}
    ),
    walk(call, member, file, name, field, ofile, oname, far, trail, apart) AS (
        SELECT c.id, c.name, COALESCE(e.file, c.file), COALESCE(e.local, c.via), c.field, NULL, NULL, 0, '', {apart_of_via}
          FROM {calls}
          LEFT JOIN import i ON i.file = c.file AND i.local = c.via
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE c.via IS NOT NULL AND c.target IS NULL
        UNION
        SELECT c.id, c.name, c.file, '', c.receiver, NULL, NULL, 0, '', 1 FROM {calls} WHERE c.receiver IS NOT NULL AND c.target IS NULL AND c.lexical = 0
        UNION
        SELECT c.id, c.name, CASE WHEN s.returns = '@this' OR (s.kind = 'class' AND s.returns = s.name) THEN s.file ELSE COALESCE(e.file, s.file) END, CASE WHEN s.returns = '@this' THEN s.container WHEN s.kind = 'class' AND s.returns = s.name THEN s.name ELSE COALESCE(e.local, s.returns) END, c.field, NULL, NULL, 0, '', CASE WHEN s.returns = '@this' THEN 1 WHEN s.kind = 'class' AND s.returns = s.name THEN {apart_of_self_class} ELSE {apart_of_returns} END
          FROM made m
          CROSS JOIN call c ON c.id = m.call
          CROSS JOIN symbol s ON s.id = m.symbol
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE s.returns IS NOT NULL AND (s.returns <> '@this' OR s.container IS NOT NULL) AND c.target IS NULL{given_ok}{passing_seed}{made_seed}{started}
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
         WHERE w.name = '' AND instr(w.field, '.') > 0{static_class}{held_path}
        UNION
        SELECT w.call, w.member, CASE WHEN t.type = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, t.file) END, CASE WHEN t.type = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, t.type) END, CASE WHEN t.name = '' THEN w.field WHEN instr(w.field, '.') > 0 THEN substr(w.field, instr(w.field, '.') + 1) END, CASE WHEN t.name = '' THEN COALESCE(w.ofile, w.file) END, CASE WHEN t.name = '' THEN COALESCE(w.oname, w.name) END, CASE WHEN t.name = '' THEN w.far | {wide} | 16 * (t.rank = {either}) ELSE w.far & 1 END, CASE WHEN t.name = '' THEN w.trail ELSE {held}0 || ';' END END, CASE WHEN t.type = '@this' THEN 1 ELSE {apart_of_type} END
          FROM walk w
          JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name IN ({first}, '') AND ((t.name = {first} AND t.type <> '') OR (t.name = '' AND t.type <> '' AND (t.rank <> {either} OR w.field IS NULL AND w.ofile IS NULL) AND NOT CASE
                WHEN w.field IS NULL AND (w.far & 8) <> 0 THEN EXISTS (SELECT 1 FROM symbol s WHERE s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding = 'static')
                    OR EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = ':' || w.member)
                WHEN w.field IS NULL THEN EXISTS (SELECT 1 FROM symbol s WHERE s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding IN ('member', 'shared'))
                    OR EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = w.member){elsewhere}
                ELSE EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = {first}){method_stop} END))
          LEFT JOIN import i ON i.file = t.file AND i.local = t.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE (w.apart OR (t.name = '' AND {agreed}))
        UNION
        SELECT c.id, c.name, CASE {filled_file}WHEN s.returns = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, s.file) END, CASE {filled_name}WHEN s.returns = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, s.returns) END, c.field, NULL, NULL, w.far & 1, {took}s.id || ';' END, CASE {filled_apart}WHEN s.returns = '@this' THEN 1 ELSE {apart_of_returns} END
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = w.member AND s.container = w.name AND CASE WHEN (w.far & 8) <> 0 THEN s.binding = 'static' ELSE s.binding IN ('member', 'shared') END
          CROSS JOIN call c ON c.value = w.call
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL{filled_join}
         WHERE w.field IS NULL AND w.apart AND (w.far & 16) = 0 AND s.returns IS NOT NULL AND c.target IS NULL{filled_ok}{given_ok}{onward}{cross_walk}
        UNION
        SELECT c.id, c.name, CASE WHEN t.type = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, t.file) END, CASE WHEN t.type = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, t.type) END, c.field, NULL, NULL, w.far, w.trail, CASE WHEN t.type = '@this' THEN 1 ELSE {apart_of_type} END
          FROM walk w
          CROSS JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name = w.member || '()'
          CROSS JOIN call c ON c.value = w.call
          LEFT JOIN import i ON i.file = t.file AND i.local = t.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND (w.far & 18) = 0 AND w.apart AND c.target IS NULL{onward}{passing_walk}
    )
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far, w.trail, c.arity
      FROM walk w
      -- From the step go to the definition, then the call, then the file. Without a fixed order it scans the whole definition or call table, or scans the steps again per file.
      -- Java calls static methods on instances too (inherited f(), x.f()). Among languages with package rows, only Java has static (Go has none).
      -- The walk does not stop at a static method. A same-named method above it has a different signature (javac rejects an equal one), so `inherited` sees an overload and does not link.
      CROSS JOIN symbol s ON s.file = w.file AND s.name = w.member AND s.container = w.name
            AND CASE WHEN (w.far & 8) <> 0 THEN s.binding = 'static' ELSE s.binding IN ('member', 'shared') OR s.binding = 'static' AND EXISTS (SELECT 1 FROM export g WHERE g.file = s.file AND g.name = '') END
      CROSS JOIN call c ON c.id = w.call
      CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller
     WHERE w.field IS NULL AND w.apart{asked}{named_select}{cross_select}";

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
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far, w.trail, c.arity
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
               NULL, NULL, w.far & 1, w.trail, CASE WHEN substr(t.type, 1, 1) = '.' THEN 1 ELSE {apart_of_held} END
          FROM walk w
          CROSS JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name = {first} AND (t.type LIKE '%()' OR t.type LIKE '.%')
          LEFT JOIN import i ON i.file = t.file AND i.local = substr(t.type, 1, instr(t.type, '.') - 1)
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NOT NULL
        UNION
        SELECT w.call, w.member, CASE WHEN s.returns = '@this' THEN COALESCE(w.ofile, w.file) ELSE COALESCE(e.file, s.file) END, CASE WHEN s.returns = '@this' THEN COALESCE(w.oname, w.name) ELSE COALESCE(e.local, s.returns) END,
               CASE instr(w.field, '.') WHEN 0 THEN NULL ELSE substr(w.field, instr(w.field, '.') + 1) END, NULL, NULL, w.far & 1, w.trail, CASE WHEN s.returns = '@this' THEN 1 ELSE {apart_of_returns} END
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.container = w.name AND s.name = substr({first}, 1, length({first}) - 2) AND s.binding IN ('member', 'shared') AND s.returns IS NOT NULL AND s.passes NOT IN (2, 3, 4)
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.name <> '' AND {first} LIKE '%()' AND w.apart";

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
        SELECT c.id, c.name, COALESCE(e.file, k.file), COALESCE(e.local, trim(k.arg, '<>^')), c.field, NULL, NULL, w.far & 1, {took}s.id || ';' END, {apart_of_arg}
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
        SELECT w.call, w.member, fg.file, fg.name, CASE WHEN instr(w.field, '.') > 0 THEN substr(w.field, instr(w.field, '.') + 1) END, NULL, NULL, w.far & 1, w.trail, {apart_of_filled}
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
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far | 1, w.trail, c.arity
      FROM walk w
      {sibling}
      CROSS JOIN call c ON c.id = w.call
      CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller
     WHERE w.field IS NULL AND w.apart{asked}
    UNION ALL
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far | 1, w.trail, c.arity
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
    /// Calls that may be of a definition of this name, and the calls that produced the values those calls are made on.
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

/// Calls settled by following written types. `outside` takes those on values of types from outside the repository: they are of no definition here.
fn through_type(db: &Connection, scope: Scope, outside: &mut HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    // Every class chain below reads this snapshot; types read by an earlier call may be stale.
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
    let named_scope = matches!(scope, Scope::Named(_));
    // A chunk of files none of which is Java judges as an index without Java. Its calls cannot reach a Java file, so the Java-only parts of the walk below find nothing for them
    // (no gated static method in a file with a package row, `free` is set on Java calls only, and the trail's extra steps are read for Java callers only),
    // and `java_typed` takes Java callers only. vscode's two Java fixture files made every chunk judge as Java.
    // Similarly, only Go attaches methods to a type from sibling files (`SIBLING`) or declares package type aliases (`RENAMED`/`BRIDGE`).
    // A chunk with no Go files cannot reach Go types, so those branches and CTE materializations are skipped on pure Java and non-Go chunks.
    let (java_files, go_files, py_files, ts_files, rust_files, many) = match scope {
        Scope::Chunk => {
            let paths: Vec<String> = db
                .prepare_cached("SELECT f.path FROM temp.chunk q CROSS JOIN file f ON f.id = q.file")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<_, _>>()?;
            let has = |resolver| paths.iter().any(|path| lang::of(path).is_some_and(|lang| lang.resolver == resolver));
            let many = db.prepare_cached(&format!("SELECT count(*) > {GATHER} FROM {CHUNK}"))?.query_row([], |row| row.get(0))?;
            (has(lang::Resolver::Java), has(lang::Resolver::Go), has(lang::Resolver::Python), has(lang::Resolver::Oxc), has(lang::Resolver::Rust), many)
        }
        Scope::Everything | Scope::Named(_) => {
            let has = |of| format!("EXISTS (SELECT 1 FROM file WHERE {})", lang::sql_like("path", of));
            let [java, go, py, ts, rust] = [lang::Resolver::Java, lang::Resolver::Go, lang::Resolver::Python, lang::Resolver::Oxc, lang::Resolver::Rust].map(has);
            db.prepare_cached(&format!("SELECT {java}, {go}, {py}, {ts}, {rust}"))?
                .query_row([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, !named_scope)))?
        }
    };
    // Calls of these languages are linked by the types the code writes. The walk below does not keep them.
    let mut by_types = Vec::new();
    if go_files {
        by_types.extend(go_typed(db, scope, outside)?);
    }
    if rust_files {
        by_types.extend(rust_typed(db, scope, outside)?);
    }
    if py_files {
        by_types.extend(python_typed(db, scope, outside)?);
    }
    if ts_files {
        by_types.extend(ts_typed(db, scope, outside)?);
    }
    if !java_files {
        return Ok(by_types);
    }
    // shortcut: the walk below still has the branches of the languages linked above, switched off here. Take them out when the walk is next changed.
    let (cross_file, ts_files, passing, passes) = (false, false, false, 0);
    let java: bool = db.prepare_cached("SELECT EXISTS (SELECT 1 FROM symbol WHERE params IS NOT NULL)")?.query_row([], |row| row.get(0))?;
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
    let (passing_seed, passing_walk) = if passing { (PASSING_SEED, if ts_files { PASSING_WALK } else { "" }) } else { ("", "") };
    let (given_seed, given_walk) = if passing && ts_files { (if passes >= 6 { GIVEN_SEED } else { "" }, if passes == 7 { GIVEN_WALK } else { "" }) } else { ("", "") };
    let given_ok = if passing { GIVEN_OK } else { "" };
    let static_class = if ts_files { STATIC_CLASS.replace("{oxc_like_sf}", &lang::sql_like("sf.path", lang::Resolver::Oxc)) } else { String::new() };
    let named_select = if ts_files { NAMED_SELECT } else { "" };
    let (cross_walk, cross_select) = if cross_file { (CROSS_WALK, CROSS_SELECT) } else { ("", "") };
    let made_seed = if cross_file { MADE_SEED.replace("{made}", &MADE.to_string()) } else { String::new() };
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
    let (held_path, method_stop) = if has_held_path {
        (
            HELD_PATH.replace("{apart_of_held}", &apart_of("COALESCE(e.file, t.file)", "COALESCE(e.local, substr(t.type, 1, instr(t.type, '.') - 1))")),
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
    let sql = THROUGH_TYPE
        .replace("{static_class}", &static_class)
        .replace("{filled_join}", &filled_join)
        .replace("{held_path}", &format!("{held_path}{given_walk}"))
        .replace("{filled_class}", &FILLED.replace("{of}", "substr(t.type, 2)").replace("{arg}", "substr(xf.name, 2)").replace("{kinds}", "'class'"))
        .replace("{apart_of_filled}", &apart_of_filled)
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
        .replace("{bridge}", &format!("{siblings}{bridge}"))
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
        .replace("{wide}", &wide)
        .replace("{either}", &EITHER.to_string())
        .replace("{took}", &took)
        .replace("{gated}", &gated)
        .replace("{imported}", &imported)
        .replace("{apart_of_via}", &apart_of("COALESCE(e.file, c.file)", "COALESCE(e.local, c.via)"))
        .replace("{apart_of_returns}", &apart_of("COALESCE(e.file, s.file)", "COALESCE(e.local, s.returns)"))
        .replace("{apart_of_self_class}", &apart_of("s.file", "s.name"))
        .replace("{apart_of_static}", &apart_of("s.file", "s.name"))
        .replace("{apart_of_given}", &apart_of(&format!("COALESCE(e.file, {GIVEN_FILE})"), &format!("COALESCE(e.local, {GIVEN})")))
        .replace("{given_file}", GIVEN_FILE)
        .replace("{given}", GIVEN)
        .replace("{apart_of_arg}", &apart_of("COALESCE(e.file, k.file)", "COALESCE(e.local, trim(k.arg, '<>^'))"))
        .replace("{apart_of_type}", &apart_of("COALESCE(e.file, t.file)", "COALESCE(e.local, t.type)"))
        .replace("{apart_of_rb_type}", &apart_of("COALESCE(e.file, rb.file)", "COALESCE(e.local, rb.type)"));
    // A chunk's walk starts from the rows of a temporary table instead of its own.
    let sql = if matches!(scope, Scope::Chunk) {
        let (starts, steps) = sql.split_once(STARTED).expect("the starting rows end here");
        let (before, starts) = starts.split_once(WALK).expect("the walk starts here");
        db.prepare_cached("DELETE FROM temp.started")?.execute([])?;
        // All rows, in the order the walk would take them itself. The walk drops the repeated ones.
        db.prepare_cached(&format!("{before}{NONE} INSERT INTO temp.started {}", starts.replace("\n        UNION\n", "\n        UNION ALL\n")))?.execute([])?;
        format!("{before}{WALK}SELECT * FROM temp.started{steps}")
    } else {
        sql
    };
    // (settled call, class the climb started from, class where the member was found, the step's mark (far), what was taken as shallowest on the way (trail))
    // The first bit of the mark means a member found outside the file defining the type, or a value such a member returned; the second bit means a climb from a type with two or more embedded ancestors.
    // The last item is the call's argument count (Java's overload gate in `inherited`).
    type Climbed = (Typed, Option<(i64, String)>, String, i64, Option<String>, Option<usize>);
    let climbed = |row: &rusqlite::Row| -> rusqlite::Result<Climbed> {
        let lines: (usize, usize) = (row.get(9)?, row.get(10)?);
        let confirmed = (row.get(2)?, row.get(3)?, row.get(6)?, row.get(11)?, row.get(7)?, row.get(8)?, Some(lines));
        let origin: Option<i64> = row.get(14)?;
        let typed = (row.get(0)?, row.get(1)?, row.get(4)?, row.get(5)?, confirmed, row.get(12)?, row.get(13)?);
        Ok((typed, origin.zip(row.get::<_, Option<String>>(15)?), row.get(16)?, row.get(17)?, row.get(18)?, row.get(19)?))
    };
    let mut rows: Vec<Climbed> = db.prepare_cached(&sql)?.query_map(rusqlite::params_from_iter(name), climbed)?.collect::<Result<_, _>>()?;
    // For Java methods, keep only the one definition chosen by Java's rules (`inherited`), not what the walk found. With no type the climb started from, it started at the type the member was found in.
    let mut java: HashMap<i64, Option<&lang::Lang>> = HashMap::new();
    let mut picked: HashMap<((i64, String), String, Option<usize>), Option<i64>> = HashMap::new();
    let mut kept = Vec::with_capacity(rows.len());
    for (typed, origin, class, _, trail, given) in &rows {
        let Some(lang) = *java.entry(typed.6).or_insert_with(|| lang::of(&typed.4.4).filter(|lang| matches!(lang.resolver, lang::Resolver::Java))) else {
            kept.push(true);
            continue;
        };
        let start = origin.clone().unwrap_or_else(|| (typed.6, class.clone()));
        // Each step the walk took from a method's returned value (`{took}`, oldest first): the method Java chooses for the call that made the value must return the type the walk went on from.
        let mut steps: Vec<((i64, String), String, Option<usize>)> = Vec::new();
        let mut next: Vec<(i64, String)> = Vec::new();
        let mut whole = true;
        for step in trail.iter().flat_map(|trail| trail.split_terminator(';')) {
            let [ofile, oname, call, rfile, rname] = step.split('|').collect::<Vec<_>>()[..] else { continue };
            let (Ok(ofile), Ok(call), Ok(rfile)) = (ofile.parse(), call.parse::<i64>(), rfile.parse()) else {
                whole = false;
                continue;
            };
            next.push((rfile, rname.to_string()));
            let (name, given): (String, Option<usize>) = db.prepare_cached("SELECT name, arity FROM call WHERE id = ?1")?.query_row([call], |row| Ok((row.get(0)?, row.get(1)?)))?;
            steps.push(((ofile, oname.to_string()), name, given));
        }
        for (key, then) in steps.into_iter().zip(next).chain([((start.clone(), typed.4.5.clone(), *given), (0, String::new()))]) {
            if !whole {
                break;
            }
            if !picked.contains_key(&key) {
                let pick = inherited(db, lang.implicit, &key.0, &key.1, key.2)?;
                picked.insert(key.clone(), pick);
            }
            let Some(pick) = picked[&key] else {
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
    // Go calls are dropped when they reach more than one definition through sibling or aliased files (`far & 1`, build-tag files), or members of more than one type (overlapping embedded interfaces).
    let mut settled: Vec<Typed> = if !go_files {
        rows.into_iter().map(|(typed, ..)| typed).collect()
    } else {
        let mut go_caller: HashMap<i64, bool> = HashMap::new();
        let mut reached: HashMap<i64, (HashSet<i64>, bool, HashSet<(i64, &str)>)> = HashMap::new();
        for (typed, _, class, far, ..) in &rows {
            let is_go = *go_caller.entry(typed.5).or_insert_with(|| lang::of(&typed.4.0).is_some_and(|l| matches!(l.resolver, lang::Resolver::Go)));
            let known = reached.entry(typed.0).or_default();
            if cross_file {
                known.0.insert(typed.1);
                known.1 |= far & 1 != 0;
            }
            if is_go {
                known.2.insert((typed.6, class.as_str()));
            }
        }
        rows.iter()
            .filter(|(typed, ..)| reached.get(&typed.0).is_none_or(|(defs, aside, owners)| (!aside || defs.len() == 1) && owners.len() <= 1))
            .map(|(typed, ..)| typed.clone())
            .collect()
    };
    let linked: HashSet<i64> = settled.iter().map(|typed| typed.0).collect();
    settled.extend(java_typed(db, scope, &linked, outside)?);
    settled.retain(|typed| lang::of(&typed.4.0).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java)));
    settled.extend(by_types);
    Ok(settled)
}

/// TypeScript and JavaScript calls nothing above linked, by the types and values the code writes (`ts_types.rs`). A call has a row per definition: each overload, each member of a union.
fn ts_typed(db: &Connection, scope: Scope, outside: &mut HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    let ours = written_in(&scope, lang::Resolver::Oxc);
    let (calls, asked, name) = match scope {
        Scope::Named(name) => ("call c", " AND c.name = ?1", Some(name)),
        Scope::Everything => ("call c", "", None),
        Scope::Chunk => (CHUNK, "", None),
    };
    let rows: Vec<(i64, i64, String, String)> = db
        .prepare_cached(&format!("SELECT c.id, c.file, c.name, c.expr FROM {calls} WHERE c.target IS NULL AND c.expr IS NOT NULL{asked}{ours}"))?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
        .collect::<Result<_, _>>()?;
    // Calls other queries link through an imported name are theirs.
    let mut theirs = db.prepare_cached(&format!("SELECT {} FROM call c WHERE c.id = ?1", receiver_settled()))?;
    let mut out = Vec::new();
    for (call, defs) in ts_types::links(db, &rows)? {
        if theirs.query_row([call], |row| row.get(0))? {
            continue;
        }
        if defs.is_empty() {
            outside.insert(call);
        }
        for def in defs {
            out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], |row| {
                let confirmed = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, Some((row.get(10)?, row.get(11)?)));
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, confirmed, row.get(12)?, row.get(13)?))
            })?);
        }
    }
    Ok(out)
}

/// Rust calls by the types the code writes (`rust_types.rs`).
fn rust_typed(db: &Connection, scope: Scope, outside: &mut HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    let ours = written_in(&scope, lang::Resolver::Rust);
    let (calls, asked, name) = match scope {
        Scope::Named(name) => ("call c", " AND c.name = ?1", Some(name)),
        Scope::Everything => ("call c", "", None),
        Scope::Chunk => (CHUNK, "", None),
    };
    // Calls other queries link through an imported name are theirs.
    let rows: Vec<(i64, String)> = db
        .prepare_cached(&format!("SELECT c.id, c.name FROM {calls} WHERE c.target IS NULL AND (substr(c.expr, 1, 2) <> 'P(' OR instr(c.expr, '::')) AND c.lexical = 0{asked}{ours} AND NOT {}", receiver_settled()))?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    let mut rules = rust_types::Rules::new(db);
    let mut out = Vec::new();
    for (call, name) in rows {
        let Some(def) = rules.link(call, &name)? else {
            if rules.outside(call, &name)? {
                outside.insert(call);
            }
            continue;
        };
        out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], |row| {
            let confirmed = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, Some((row.get(10)?, row.get(11)?)));
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, confirmed, row.get(12)?, row.get(13)?))
        })?);
    }
    Ok(out)
}


/// Links Python calls by the values they are made on (`python_types.rs`). A value of several types links the definition of each.
fn python_typed(db: &Connection, scope: Scope, outside: &mut HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    let ours = written_in(&scope, lang::Resolver::Python);
    // The names files import a definition as, one renaming after another.
    const KNOWN: &str = "WITH RECURSIVE known(name) AS (SELECT ?1
           UNION SELECT i.local FROM known k CROSS JOIN import i INDEXED BY import_renamed ON i.name = k.name WHERE i.local <> i.name AND instr(i.local, '.') = 0 AND instr(i.local, ':') = 0) ";
    let (known, calls, asked, name) = match scope {
        Scope::Named(name) => (KNOWN, "call c", " AND c.name IN (SELECT name FROM known)", Some(name)),
        Scope::Everything => ("", "call c", "", None),
        Scope::Chunk => ("", CHUNK, "", None),
    };
    let mut rows: Vec<(i64, String)> = db
        .prepare_cached(&format!("{known}SELECT c.id, c.name FROM {calls} WHERE c.target IS NULL AND c.expr IS NOT NULL AND (c.lexical = 0 OR c.receiver IS NOT NULL OR NOT EXISTS (SELECT 1 FROM import i WHERE i.file = c.file AND i.local = c.name AND i.def_file IS NOT NULL)){asked}{ours}"))?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    // No row has the name a function or class imports a definition as. A call of such a name says what was imported (`&module:name`).
    if let Some(name) = name {
        let within = format!("{known}SELECT c.id, c.name FROM call c INDEXED BY call_by_other_name WHERE c.lexical = 1 AND c.receiver IS NOT NULL AND c.target IS NULL
              AND EXISTS (SELECT 1 FROM known k WHERE instr(c.receiver || c.expr, ':' || k.name) > 0){ours}");
        for row in db.prepare_cached(&within)?.query_map([name], |row| Ok((row.get(0)?, row.get(1)?)))? {
            rows.push(row?);
        }
    }
    let mut rules = python_types::Rules::new(db);
    let mut out = Vec::new();
    for (call, name) in rows {
        let (found, beyond) = rules.link(call, &name)?;
        if beyond {
            outside.insert(call);
        }
        for def in found {
            out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], |row| {
                let confirmed = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, Some((row.get(10)?, row.get(11)?)));
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, confirmed, row.get(12)?, row.get(13)?))
            })?);
        }
    }
    Ok(out)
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

/// Keeps to the calls of one language where a scope is not a chunk, whose files are of one language (`judge_some` in index.rs): Java and Rust both keep what a call is made on in `expr`, each in its own format.
fn written_in(scope: &Scope, resolver: lang::Resolver) -> String {
    match scope {
        Scope::Chunk => String::new(),
        Scope::Named(_) | Scope::Everything => format!(" AND EXISTS (SELECT 1 FROM file o WHERE o.id = c.file AND {})", lang::sql_like("o.path", resolver)),
    }
}

/// The row of a call that type rules link to a definition.
fn typed_to(db: &Connection, call: i64, def: i64) -> rusqlite::Result<Typed> {
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    db.prepare_cached(TYPED)?.query_row(params![call, def], |row| {
        let confirmed = (row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?, row.get(9)?, Some((row.get(10)?, row.get(11)?)));
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, confirmed, row.get(12)?, row.get(13)?))
    })
}

/// Go calls through a value by the types the code writes (`go_types.rs`).
fn go_typed(db: &Connection, scope: Scope, outside: &mut HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    let ours = written_in(&scope, lang::Resolver::Go);
    let (calls, asked, name) = match scope {
        Scope::Named(name) => ("call c", " AND c.name = ?1", Some(name)),
        Scope::Everything => ("call c", "", None),
        Scope::Chunk => (CHUNK, "", None),
    };
    let rows: Vec<(i64, i64, String, String)> = db
        .prepare_cached(&format!(
            "SELECT c.id, c.file, c.name, c.expr FROM {calls} WHERE c.target IS NULL AND c.expr IS NOT NULL{asked}{ours}"
        ))?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?
        .collect::<Result<_, _>>()?;
    let mut rules = go_types::Rules::new(db);
    let mut out = Vec::new();
    for (call, file, name, expr) in rows {
        match rules.link(file, &expr, &name)? {
            Some(Some(def)) => out.push(typed_to(db, call, def)?),
            Some(None) => drop(outside.insert(call)),
            None => {}
        }
    }
    // `p.X()` of a package outside the repository, which its row says (`scope` in index.rs).
    let beyond = format!("SELECT c.id FROM {calls} WHERE c.receiver IS NOT NULL AND EXISTS (SELECT 1 FROM import i INDEXED BY import_by_file WHERE i.file = c.file AND i.local = c.receiver || '.' || c.name AND i.spec = '' AND i.def_file IS NULL AND i.def_name IS NOT NULL){asked}{ours}");
    for call in db.prepare_cached(&beyond)?.query_map(rusqlite::params_from_iter(name), |row| row.get(0))? {
        outside.insert(call?);
    }
    Ok(out)
}

/// Java calls nothing above linked, by the types of their receivers and arguments with type arguments (`java_types.rs`).
fn java_typed(db: &Connection, scope: Scope, linked: &HashSet<i64>, outside: &mut HashSet<i64>) -> rusqlite::Result<Vec<Typed>> {
    let ours = written_in(&scope, lang::Resolver::Java);
    // `super(...)` makes the superclass its class names.
    let named = format!(" AND (c.name = ?1 OR c.name = 'super' AND EXISTS (SELECT 1 FROM typed t WHERE t.file = c.file AND t.name = '' AND t.rank = {SUPERCLASS} AND (t.type = ?1 OR substr(t.type, -length(?1) - 1) = '.' || ?1)))");
    let (calls, asked, name) = match scope {
        Scope::Named(name) => ("call c", &*named, Some(name)),
        Scope::Everything => ("call c", "", None),
        Scope::Chunk => (CHUNK, "", None),
    };
    /// The columns of a call that `settled_sql` and `made_sql` below read, and whether it is `new T()` or `super(...)`.
    type Asked = (i64, String, Option<String>, Option<String>, Option<i64>, Option<i64>, bool);
    let rows: Vec<(i64, Asked)> = db
        .prepare_cached(&format!("SELECT c.id, c.file, c.name, c.receiver, c.via, c.arity, c.free, substr(c.expr, 1, 2) = 'k(' FROM {calls} WHERE c.target IS NULL AND c.expr IS NOT NULL{asked}{ours}"))?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, (row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?))))?
        .collect::<Result<_, _>>()?;
    // Calls other queries link (THROUGH_HOLDER, STATIC_IMPORTED, and for `new T()` IMPORTED and MEMBER_TYPE) are theirs.
    let settled_sql = format!("SELECT {} OR EXISTS (SELECT 1 FROM import i JOIN symbol s ON s.file = i.target AND s.name = c.name AND substr(i.spec, -length('.' || s.container || '.' || i.name)) = '.' || s.container || '.' || i.name
           WHERE i.file = c.file AND (c.name = i.name OR i.name = '*') AND {STATIC_IMPORTED_ONLY}) FROM call c WHERE c.id = ?1", receiver_settled());
    // A plain JOIN: the call is known here, and those two start from the definition.
    let made_sql = format!("SELECT {} OR EXISTS (SELECT 1 FROM {} WHERE c.id = ?1 AND {IMPORTED_ONLY} AND EXISTS (SELECT 1 FROM symbol s WHERE s.file = e.file AND s.name = e.local AND s.binding = 'module'))
           OR EXISTS (SELECT 1 FROM {} WHERE c.id = ?1 AND {MEMBER_TYPE_ONLY}) FROM call c WHERE c.id = ?1",
        receiver_settled(), IMPORTED.replace("CROSS ", ""), MEMBER_TYPE.replace("CROSS ", ""));
    let mut rules = java_types::Rules::new(db);
    let mut settled: HashMap<Asked, bool> = HashMap::new();
    let mut out = Vec::new();
    for (call, asked) in rows {
        let made = asked.6;
        if linked.contains(&call) || made && asked.1 != "super" && !rules.has_type(&asked.1)? {
            continue;
        }
        let Some(def) = (if made || rules.has_method(&asked.1)? { rules.link(call)? } else { None }) else {
            if !made && rules.outside(call)? {
                outside.insert(call);
            }
            continue;
        };
        let theirs = match settled.get(&asked) {
            Some(&known) => known,
            None => {
                let found = db.prepare_cached(if made { &made_sql } else { &settled_sql })?.query_row([call], |row| row.get(0))?;
                settled.insert(asked, found);
                found
            }
        };
        if theirs {
            continue;
        }
        out.push(typed_to(db, call, def)?);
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
/// - An ancestor that is not one type of the repository means no link here: it may have a same-named overload. `java_types.rs` knows the JDK's, and has the user's rules for the others.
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
/// - Calls it leaves unlinked, two or more fitting signatures among them, go to `java_types.rs`.
/// Ancestor rows of a type as `inherited` reads them: (is superclass, the type read).
type Above = Vec<(bool, Option<(i64, String)>)>;

thread_local! {
    /// What `inherited` read per type (its kind, its ancestor rows), kept on the thread until the next `through_type` starts.
    /// The rows they come from do not change while calls are judged, and the same types are read for call after call.
    static READ: std::cell::RefCell<(HashMap<(i64, String), Option<String>>, HashMap<(i64, String), Above>)> = Default::default();
}

fn inherited(db: &Connection, implicit: &[(&str, &str, i64)], origin: &(i64, String), member: &str, given: Option<usize>) -> rusqlite::Result<Option<i64>> {
    // A dotted name (Outer.Inner) resolves its first segment like a plain name; the remaining segments are types nested in it (`NESTED_IN`).
    const ABOVE: &str = "SELECT t.rowid, t.rank, COALESCE(e.file, t.file), COALESCE(e.local, t.first), t.rest
           FROM (SELECT rowid, rank, file, type,
                        CASE instr(type, '.') WHEN 0 THEN type ELSE substr(type, 1, instr(type, '.') - 1) END AS first,
                        CASE instr(type, '.') WHEN 0 THEN '' ELSE substr(type, instr(type, '.') + 1) END AS rest
                   FROM typed WHERE file = ?1 AND holder = ?2 AND name = '') t
           LEFT JOIN import i ON i.file = t.file AND i.local = t.first
           LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL";
    const NESTED_IN: &str = "SELECT count(*) FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind IN ('class', 'interface', 'enum', 'record', 'annotation')";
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
    // Per ancestor row: (is superclass, the type read). A name resolving to two places, or a type that is not unique, is unread.
    // ponytail: a first segment starting lowercase is taken as a package (Java naming convention).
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
            out.push((*rank == SUPERCLASS, to));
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
            [(_, Some(parent))] if seen.insert(parent.clone()) => chain.push(parent.clone()),
            [(_, Some(_))] => break,
            _ => return Ok(None),
        }
    }
    // Interfaces breadth first. Record each interface's direct parents to tell descendants apart.
    let mut interfaces: Vec<(i64, String)> = Vec::new();
    let mut parents: HashMap<(i64, String), Vec<(i64, String)>> = HashMap::new();
    let mut todo: std::collections::VecDeque<(i64, String)> = chain.iter().cloned().collect();
    while let Some(at) = todo.pop_front() {
        for (class, to) in above(&at)? {
            if class {
                continue;
            }
            let Some(to) = to else { return Ok(None) };
            parents.entry(at.clone()).or_default().push(to.clone());
            if seen.insert(to.clone()) {
                interfaces.push(to.clone());
                todo.push_back(to);
            }
        }
    }
    // (in chain, type, definition, signature)
    let mut found: Vec<(bool, (i64, String), i64, Option<String>)> = Vec::new();
    let mut enumerated = false;
    for (in_chain, at) in chain.iter().map(|at| (true, at)).chain(interfaces.iter().map(|at| (false, at))) {
        enumerated |= kind(at)?.as_deref() == Some("enum");
        let methods: Vec<(i64, Option<String>, Option<i64>)> = db.prepare_cached(METHODS)?.query_map(params![at.0, at.1, member], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?.collect::<Result<_, _>>()?;
        found.extend(methods.into_iter().filter(|(.., arity)| fits(*arity, given)).map(|(id, params, _)| (in_chain, at.clone(), id, params)));
    }
    // Two methods of one type with equal written parameter types differ in their type variables' bounds (their erasures): they are not one signature.
    if found.iter().enumerate().any(|(at, one)| found[..at].iter().any(|other| other.1 == one.1 && other.3 == one.3)) {
        return Ok(None);
    }
    let made: Vec<Option<&str>> = implicit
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
    let mut signatures: Vec<Option<&str>> = found.iter().map(|(.., params)| params.as_deref()).chain(made.iter().copied()).collect();
    signatures.sort();
    signatures.dedup();
    // An unread parameter list (None) differs from everything.
    if !matches!(signatures[..], [Some(_)]) {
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

/// The condition for calls made through an object whose object could not be settled (`a.name()`). Calls settled by following written types are not excluded here.
const LOOSE: &str = "c.lexical = 0 AND c.target IS NULL";

/// What a call through an object is of.
pub(crate) enum Of {
    /// The definition's file, how many earlier rows count the same line for that file, and the definition's holder ('' for none).
    Here(i64, usize, String),
    /// Any definition of its name may be the one.
    Open,
    Outside,
}

/// One sorted-out call: called name, calling file, call, and what it is of.
pub(crate) type Judged = (String, i64, i64, Of);

/// Sorts out the calls in the files listed in the temporary table chunk. Unconfirmed ones have no definition.
/// Same conditions as when `find` sorts them on the spot, and calls of the same name on the same line in the same enclosing definition keep only one.
pub(crate) fn judge(db: &Connection) -> rusqlite::Result<Vec<Judged>> {
    // The earliest call per (name of the definition or else called name, calling file, definition file, line, holder and name of the enclosing definition), then per holder of the definition.
    type Place = (String, i64, Option<i64>, usize, Option<String>, Option<String>);
    let mut first: BTreeMap<(Place, String), i64> = BTreeMap::new();
    let (mut settled, mut outside): (HashSet<i64>, HashSet<i64>) = Default::default();
    let mut holders: HashMap<i64, String> = HashMap::new();
    let mut holder = db.prepare_cached("SELECT COALESCE(container, '') FROM symbol WHERE id = ?1")?;
    for (call, symbol, container, within, (_, line, _, _, _, name, _), file, def) in through_type(db, Scope::Chunk, &mut outside)? {
        settled.insert(call);
        if !holders.contains_key(&symbol) {
            holders.insert(symbol, holder.query_row([symbol], |row| row.get(0))?);
        }
        first.entry(((name, file, Some(def), line, container, within), holders[&symbol].clone())).and_modify(|kept| *kept = call.min(*kept)).or_insert(call);
    }
    let settled_sql = receiver_settled();
    let mut loose = db.prepare_cached(&format!(
        "SELECT c.id, c.name, c.file, c.line, k.container, k.name FROM {CHUNK} LEFT JOIN symbol k ON k.id = c.caller WHERE {LOOSE} AND NOT {settled_sql}"
    ))?;
    let mut judged = Vec::new();
    let mut rows = loose.query([])?;
    while let Some(row) = rows.next()? {
        let call: i64 = row.get(0)?;
        if outside.contains(&call) {
            judged.push((row.get(1)?, row.get(2)?, call, Of::Outside));
        } else if !settled.contains(&call) {
            let place = (row.get(1)?, row.get(2)?, None, row.get(3)?, row.get(4)?, row.get(5)?);
            first.entry((place, String::new())).and_modify(|kept| *kept = call.min(*kept)).or_insert(call);
        }
    }
    let mut last: Option<(Place, usize)> = None;
    judged.reserve(first.len());
    for ((place, holder), call) in first {
        let again = last.filter(|(last, _)| *last == place).map_or(0, |(_, again)| again + 1);
        judged.push((place.0.clone(), place.1, call, place.2.map_or(Of::Open, |def| Of::Here(def, again, holder))));
        last = Some((place, again));
    }
    Ok(judged)
}

/// Each call in the files of the chunk that following types leads to a definition: call, definition, calling file and line. `judge` keeps one of those on a line.
pub(crate) fn each(db: &Connection) -> rusqlite::Result<Vec<(i64, i64, i64, usize)>> {
    Ok(through_type(db, Scope::Chunk, &mut HashSet::new())?.into_iter().map(|(call, symbol, _, _, (_, line, ..), file, _)| (call, symbol, file, line)).collect())
}

/// One call site: calling file, line, and (holder, name) of the enclosing definition.
pub(crate) type Caller = (String, usize, Option<String>, Option<String>);

/// Where calls are linked to definitions called `name` by following types, and how many calls of that name in each file are on values of types from outside the repository.
/// Sorted calls keep one row per line, enclosing definition and definition (`judge`), so nothing finer is told when they are sorted here.
pub(crate) fn followed(db: &Connection, name: &str) -> rusqlite::Result<(HashSet<Caller>, HashMap<String, usize>)> {
    let files: HashSet<i64> = db.prepare_cached("SELECT DISTINCT file FROM symbol WHERE name = ?1")?.query_map([name], |row| row.get(0))?.collect::<Result<_, _>>()?;
    let (mut linked, mut outside) = (HashSet::new(), HashMap::new());
    if db.prepare_cached("SELECT NOT EXISTS (SELECT 1 FROM stale)")?.query_row([], |row| row.get(0))? {
        let mut tied = db.prepare_cached(
            "SELECT f.path, c.line, k.container, k.name FROM tied t CROSS JOIN call c ON c.id = t.call JOIN file f ON f.id = c.file LEFT JOIN symbol k ON k.id = c.caller WHERE t.def = ?1 AND t.name = ?2",
        )?;
        for file in files {
            for caller in tied.query_map(params![file, name], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))? {
                linked.insert(caller?);
            }
        }
        let mut counts = db.prepare_cached("SELECT path, outside FROM loose_file WHERE name = ?1 AND outside > 0")?;
        for count in counts.query_map([name], |row| Ok((row.get(0)?, row.get(1)?)))? {
            let (path, count) = count?;
            outside.insert(path, count);
        }
        return Ok((linked, outside));
    }
    let mut calls = HashSet::new();
    for (_, _, container, within, (path, line, _, _, _, of, _), _, file) in through_type(db, Scope::Named(name), &mut calls)? {
        if of == name && files.contains(&file) {
            linked.insert((path, line, container, within));
        }
    }
    let mut loose = db.prepare_cached(&format!("SELECT c.id, f.path FROM call c JOIN file f ON f.id = c.file WHERE c.name = ?1 AND {LOOSE} AND NOT {}", receiver_settled()))?;
    let mut rows = loose.query([name])?;
    while let Some(row) = rows.next()? {
        if calls.contains(&row.get(0)?) {
            *outside.entry(row.get(1)?).or_default() += 1;
        }
    }
    Ok((linked, outside))
}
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

/// What the calls are of, and the file they are in: 0 for the definition itself, else the number of a variable that stands for it (`links::Wrapper`).
type Place = (usize, String);

/// List of call sites. In path order, and within a file in order of line and enclosing definition. Those of variables that stand for the definition follow its own.
#[derive(Default)]
struct Listing(BTreeMap<Place, Group>);

/// Lines that open the call sites of a place on a page where those of `last` stand before them: the file, and before it what its calls go through.
fn headings(last: Option<&Place>, place: &Place) -> usize {
    if last == Some(place) { 0 } else { 1 + usize::from(place.0 > 0 && last.is_none_or(|last| last.0 != place.0)) }
}

impl Listing {
    fn add(&mut self, caller: Caller) {
        self.add_through(0, caller);
    }

    fn add_through(&mut self, wrapper: usize, (path, line, container, name): Caller) {
        self.0.entry((wrapper, path)).or_default().found.insert((line, container, name));
    }

    fn keep(&mut self, path: String, file: i64, count: usize) {
        self.0.entry((0, path)).or_default().kept = Some((file, count));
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

    /// Counts how many items starting at `skip` fit within `max_items` and `max_lines`, charging header
    /// lines only when the place changes (`carry` is the place already opened on this page, if any).
    fn fit(&self, skip: usize, max_items: usize, max_lines: usize, carry: Option<&Place>) -> (usize, usize) {
        let mut at = 0;
        let mut taken = 0;
        let mut used = 0;
        let mut last = carry;
        for (place, group) in &self.0 {
            if taken >= max_items || used >= max_lines {
                break;
            }
            let end = at + group.count;
            if end <= skip {
                at = end;
                continue;
            }
            let avail = (end - skip.max(at)).min(max_items - taken);
            let header = headings(last, place);
            if used + header + 1 > max_lines {
                break;
            }
            let room = max_lines - used - header;
            let take = avail.min(room);
            taken += take;
            used += header + take;
            last = Some(place);
            at = end;
            if take < avail {
                break;
            }
        }
        (taken, used)
    }

    /// The items at positions [from, to) of the list.
    fn slice(&self, from: usize, to: usize, mut read: impl FnMut(i64) -> rusqlite::Result<BTreeSet<Spot>>) -> rusqlite::Result<Vec<(&Place, Spot)>> {
        let mut page = Vec::new();
        let mut at = 0;
        for (place, group) in &self.0 {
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
                page.extend(spots.iter().skip(start - at).take(end - start).map(|spot| (place, spot.clone())));
            }
            at += group.count;
        }
        Ok(page)
    }
}

/// What to tell about a definition.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub enum Show {
    /// Its source and its callers.
    #[default]
    Callers,
    /// Where everything it calls is.
    Calls,
    /// What reaches it through other definitions.
    Impact,
    /// The test files that reach it.
    Tests,
    /// Files that import each other.
    Cycles,
    /// Where it is used without a call.
    Uses,
    /// What it extends, implements and overrides, and what does so to it.
    Hierarchy,
}

impl Show {
    /// The values the tool lists, in that order. Agents picked `impact` and `hierarchy` by the name alone to learn what to edit, which is what `callers` tells, and asked again.
    pub const ALL: [(&'static str, Show); 7] = [
        ("callers", Show::Callers),
        ("calls", Show::Calls),
        ("indirect_callers", Show::Impact),
        ("tests", Show::Tests),
        ("uses", Show::Uses),
        ("type_hierarchy", Show::Hierarchy),
        ("cycles", Show::Cycles),
    ];
    /// What two of them were called before 0.4.0. Still taken.
    const BEFORE: [(&'static str, Show); 2] = [("impact", Show::Impact), ("hierarchy", Show::Hierarchy)];

    pub fn of(name: &str) -> Option<Show> {
        Self::ALL.iter().chain(&Self::BEFORE).find(|(known, _)| *known == name).map(|(_, show)| *show)
    }
}

#[derive(Default, Clone)]
pub struct Request {
    /// The name to find. May be written as `Owner.name`. If absent, gives the definition list of `file`.
    pub name: Option<String>,
    /// Repository-relative path that picks one file when the same name is in several. A section's cursor is sent along with it.
    pub file: Option<String>,
    /// Of several definitions there, the one around this line. Asked for as `path:line`.
    pub line: Option<usize>,
    pub limit: usize,
    /// Nobody asked for that limit.
    pub stretch: bool,
    /// End an answer that has all callers with a text search for the name. It starts git.
    pub search: bool,
    pub cursor: Option<String>,
    /// Give the definitions' source.
    pub source: bool,
    /// At most this many lines of each definition's.
    pub body: Option<usize>,
    /// Give the source of each call site's line.
    pub snippets: bool,
    pub show: Show,
    /// Instead of a name: a commit or branch the files on disk are compared with. The question is about the definitions that differ.
    pub diff: Option<String>,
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
pub(crate) fn unchanged(root: &Path, path: &str, hash: i64) -> Option<String> {
    let bytes = fs::read(root.join(path)).ok()?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    String::from_utf8(bytes).ok().filter(|_| hasher.finish() as i64 == hash)
}

/// Source of a calling line. Leading and trailing spaces are trimmed, and a long line is marked as cut.
pub(crate) fn clip(line: &str) -> String {
    let line = line.trim();
    match line.char_indices().nth(SNIPPET) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

/// One source line of a definition. Indentation is kept, and a long line records how many characters were cut. A line limit alone cannot bound the answer for a file with lines tens of thousands of characters long.
pub(crate) fn cut(line: &str) -> String {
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

pub(crate) fn query_key(request: &Request, file: Option<&str>) -> u64 {
    let mut key = DefaultHasher::new();
    (&request.name, file, request.line, request.show, &request.diff).hash(&mut key);
    key.finish()
}

/// The limit minus the common headers and the headers and cursor room (reserved) the list or sections will use.
/// An answer that is a part of another has its lines set (`room`) and no first line of its own.
pub(crate) fn reply_room(answer: &Value, limit: usize, reserved: usize) -> usize {
    answer["room"].as_u64().map_or(limit.max(MIN_REPLY_LINES) - 1, |room| room as usize) - usize::from(answer.get("refreshing").is_some()) - usize::from(answer.get("build_profile").is_some()) - usize::from(answer.get("also").is_some()) - reserved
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

    let given = &on_line(request);
    let mut request = by_file(&tx, given)?;
    let (mut offset, mut source, mut snippets) = (0, request.source, request.snippets);
    if let Some(cursor) = request.cursor.clone() {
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
            Some((at, shown, key, _)) => match issuer(&tx, given, &request, key)? {
                Some(issuer) => (request, offset, (source, snippets)) = (issuer, at, shown),
                None => {
                    answer["error"] = json!("bad_cursor");
                    answer["message"] = json!("This cursor belongs to a different query. Use the same name, file and show as the page that issued it.");
                    return Ok(answer);
                }
            },
            None => {
                answer["error"] = json!("bad_cursor");
                answer["message"] = json!("The cursor is not one this server issued.");
                return Ok(answer);
            }
        }
    }
    let request = &request;
    between();
    if let Some(asked) = &request.diff {
        return diff::answer(&tx, root, request, asked, offset, (source, snippets), &now, answer);
    }
    let ask = |request: &Request| match request.name.as_deref().filter(|name| name.contains(',') || name.contains("->")) {
        Some(name) => several::answer(&tx, root, request, name, offset, (source, snippets), &now, answer.clone()),
        None => one_name(&tx, root, request, offset, (source, snippets), &now, answer.clone()),
    };
    let mut answer = ask(request)?;
    if request.stretch && offset == 0 && request.show == Show::Callers && ["callers", "parts", "answers"].iter().any(|key| answer[key].is_array()) && (spare(&answer, request.limit).is_none() || tight(&answer)) {
        // Callers and all that goes with them are worth more than the end of a long source.
        for body in [None, Some(BODY.end), Some(BODY.start)] {
            if body.is_some_and(|most| longest(&answer) <= most) {
                continue;
            }
            let all = ask(&Request { limit: WHOLE, stretch: false, body, ..request.clone() })?;
            if spare(&all, WHOLE).is_some() {
                answer = all;
                if !tight(&answer) {
                    break;
                }
            }
        }
    }
    if answer.get("refreshing").is_some() {
        unsure(&mut answer);
    }
    if snippets && offset == 0 {
        // Whoever asks for more lines wants all callers, not more code around each.
        widen(&tx, root, request.limit.min(DEFAULT_LIMIT), &mut answer)?;
    }
    Ok(answer)
}

/// While edits wait to be indexed, no part of `answer` can say that it has it all.
fn unsure(answer: &mut Value) {
    if let Some(lines) = answer.get_mut("mentions").and_then(Value::as_array_mut) {
        lines.retain(|line| !line.as_str().is_some_and(|line| line.starts_with(mentions::ENDS)));
    }
    ["answers", "parts"].iter().for_each(|key| answer.get_mut(key).and_then(Value::as_array_mut).into_iter().flatten().for_each(unsure));
}

/// Lines of `limit` that `answer` leaves free. None if there is more to the answer than what is on this page.
pub(crate) fn spare(answer: &Value, limit: usize) -> Option<usize> {
    fn whole(answer: &Value) -> bool {
        answer.get("cursor").is_none() && answer.get("left_out").is_none() && ["answers", "parts"].into_iter().filter_map(|key| answer[key].as_array()).flatten().all(whole)
    }
    let limit = answer["room"].as_u64().map_or(limit.clamp(MIN_REPLY_LINES, MAX_LIMIT), |room| room as usize);
    whole(answer).then(|| limit.saturating_sub(render(answer).lines().count()))
}

/// Lines of the longest definition in `answer`.
fn longest(answer: &Value) -> usize {
    let own = answer["symbol"]["definitions"].as_array().into_iter().flatten().map(|row| (row["end_line"].as_u64().unwrap_or(0) + 1).saturating_sub(row["line"].as_u64().unwrap_or(0)) as usize);
    own.chain(["answers", "parts"].into_iter().filter_map(|key| answer[key].as_array()).flatten().map(longest)).max().unwrap_or(0)
}

/// Whether the text search was put off in `answer` or a part of it, for want of lines.
fn tight(answer: &Value) -> bool {
    answer.get("tight").is_some() || ["answers", "parts"].into_iter().filter_map(|key| answer[key].as_array()).flatten().any(tight)
}

/// Ends an answer that has all callers with the text search. If its lines may not do and more can be had, that is left to the next try: git takes longer than the rest.
fn search(tx: &Connection, root: &Path, request: &Request, name: &str, found: &[&Found], given: Option<&Given>, answer: &mut Value) -> rusqlite::Result<()> {
    let Some(given) = given.filter(|_| request.search) else { return Ok(()) };
    let room = spare(answer, request.limit).unwrap_or(0);
    let note = if request.stretch && room < mentions::LINES { None } else { Some(mentions::note(tx, root, name, found, given, room, &|_, line| line)?) };
    match note {
        Some(note) if note.as_ref().is_none_or(|(_, left, ..)| *left == 0) => answer["mentions"] = json!(note.map(|(lines, ..)| lines)),
        Some(note) => (answer["mentions"], answer["tight"]) = (json!(note.map(|(lines, ..)| lines)), json!(true)),
        None => answer["tight"] = json!(true),
    }
    Ok(())
}

/// The lines of the definitions in `answer`.
fn printed_lines(answer: &Value) -> Vec<(String, usize)> {
    let file = answer["symbol"]["file"].as_str().unwrap_or_default();
    let from = |chunk: &Value| chunk["from_line"].as_u64().unwrap_or(0) as usize;
    answer["source"].as_array().into_iter().flatten().flat_map(|chunk| chunk["text"].as_str().into_iter().flat_map(str::lines).enumerate().map(move |(at, _)| (file.to_string(), from(chunk) + at))).collect()
}

/// Uses the lines the answer leaves free for the code around each call, so that the calling files need not be opened for it.
fn widen(db: &Connection, root: &Path, limit: usize, answer: &mut Value) -> rusqlite::Result<()> {
    fn callers<'a>(answer: &'a mut Value, seen: &mut HashSet<(String, usize)>, sites: &mut Vec<&'a mut Value>) {
        // Lines of the definitions are here already.
        seen.extend(printed_lines(answer));
        for (key, value) in answer.as_object_mut().into_iter().flatten() {
            match (key.as_str(), value) {
                ("callers", Value::Array(found)) => sites.extend(found),
                ("answers" | "parts", Value::Array(parts)) => parts.iter_mut().for_each(|part| callers(part, seen, sites)),
                _ => {}
            }
        }
    }
    let Some(spare) = spare(answer, limit) else { return Ok(()) };
    let (mut seen, mut sites) = (HashSet::new(), Vec::new());
    callers(answer, &mut seen, &mut sites);
    let share = (spare / sites.len().max(1)).min(AROUND.end);
    if share < AROUND.start {
        return Ok(());
    }
    let mut hash_of = db.prepare_cached("SELECT hash FROM file WHERE path = ?1")?;
    let mut around = db.prepare_cached(
        "SELECT s.line, s.end_line FROM symbol s JOIN file f ON f.id = s.file WHERE f.path = ?1 AND s.name = ?3 AND s.line <= ?2 AND s.end_line >= ?2 ORDER BY s.end_line - s.line LIMIT 1",
    )?;
    let mut texts: HashMap<String, Option<String>> = HashMap::new();
    for site in sites {
        let (Some(path), Some(line)) = (site["file"].as_str(), site["line"].as_u64()) else { continue };
        let (path, line) = (path.to_string(), line as usize);
        if !texts.contains_key(&path) {
            texts.insert(path.clone(), unchanged(root, &path, hash_of.query_row([&path], |row| row.get(0))?));
        }
        let Some(lines) = texts[&path].as_ref().map(|text| text.lines().collect::<Vec<_>>()) else { continue };
        let within = site["in"].as_str().map(|within| split_owner(within).1);
        let (first, last) = around.query_row(params![path, line, within], |row| Ok((row.get(0)?, row.get(1)?))).optional()?.unwrap_or((1, lines.len()));
        // The whole function if it is short enough, or else more of what follows the call than of what is before it.
        let last = last.min((line.saturating_sub(share / 3)).max(first) + share - 1).min(lines.len());
        let first = first.max((last + 1).saturating_sub(share));
        // Lines that an earlier call in the same place has brought are not repeated.
        let new: Vec<usize> = (first..=last).filter(|&at| !seen.contains(&(path.clone(), at))).collect();
        if new.len() > 1 {
            site["around"] = json!(new.iter().map(|&at| format!("{at}| {}", cut(lines[at - 1]))).collect::<Vec<_>>());
            seen.extend(new.into_iter().map(|at| (path.clone(), at)));
        }
    }
    Ok(())
}

/// Given up to position `shown` of the list. If anything is left, say it was omitted and give a cursor. `key` is what was asked.
pub(crate) fn rest(answer: &mut Value, shown: usize, total: usize, key: u64, (source, snippets): (bool, bool), now: &str) {
    if shown < total {
        answer["omitted"] = json!(total - shown);
        answer["cursor"] = json!(format!("{shown}:{}:{key:016x}.{now}", u8::from(source) + 2 * u8::from(snippets)));
    }
}

/// Splits `Owner.name`.
pub(crate) fn split_owner(asked: &str) -> (Option<&str>, &str) {
    asked.rsplit_once('.').map_or((None, asked), |(owner, name)| (Some(owner), name))
}

/// The definitions called `name`, in the file or folder `file` if one is given.
fn named(db: &Connection, name: &str, file: Option<&str>) -> rusqlite::Result<Vec<Found>> {
    db.prepare_cached(
        "SELECT s.id, f.id, f.path, s.kind, s.container, s.binding, s.line, s.end_line, f.hash
           FROM symbol s JOIN file f ON f.id = s.file
          WHERE s.name = ?1 AND (?2 IS NULL OR f.path = ?2 OR substr(f.path, 1, length(rtrim(?2, '/')) + 1) = rtrim(?2, '/') || '/') ORDER BY f.path, s.line, s.id",
    )?
    .query_map(params![name, file], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?, row.get(7)?, row.get(8)?)))?
    .collect()
}

/// Whether `container` is what was asked for before the name.
fn owned(owner: Option<&str>, container: Option<&str>) -> bool {
    owner.is_none_or(|owner| container.is_some_and(|container| container == owner || container.strip_suffix(owner).is_some_and(|outer| outer.ends_with('.'))))
}

/// The definitions asked for as `asked`, which may be written `Owner.name`.
pub(crate) fn definitions(db: &Connection, asked: &str, file: Option<&str>) -> rusqlite::Result<Vec<Found>> {
    let (owner, name) = split_owner(asked);
    Ok(named(db, name, file)?.into_iter().filter(|row| owned(owner, row.4.as_deref())).collect())
}

/// The indexed files whose path or name, with or without its ending, is `asked`, in the folder `within` if one is given.
fn files_called(db: &Connection, asked: &str, within: Option<&str>) -> rusqlite::Result<Vec<String>> {
    if !asked.contains(['.', '/']) {
        return Ok(Vec::new());
    }
    let asked = asked.trim_start_matches("./");
    let is = |path: &str| path.strip_suffix(asked).is_some_and(|before| before.is_empty() || before.ends_with('/'));
    let mut paths = db.prepare_cached("SELECT path FROM file ORDER BY path")?.query_map([], |row| row.get::<_, String>(0))?.collect::<Result<Vec<_>, _>>()?;
    paths.retain(|path| within.is_none_or(|within| within == path || path.strip_prefix(within.trim_end_matches('/')).is_some_and(|rest| rest.starts_with('/'))));
    paths.retain(|path| is(path) || path.rsplit_once('.').is_some_and(|(stem, _)| is(stem)));
    Ok(paths)
}

/// `path:line` as `file` picks the definition around that line.
fn on_line(request: &Request) -> Request {
    let place = request.file.as_deref().filter(|_| request.name.is_some()).and_then(|file| file.rsplit_once(':'));
    match place.and_then(|(path, line)| Some((path.to_string(), line.parse().ok()?))) {
        Some((path, line)) => Request { file: Some(path), line: Some(line), ..request.clone() },
        None => request.clone(),
    }
}

/// The question that gave the cursor with `key`: `request`, or one that `given`, as it was asked, is a part of or has as a part. Agents send a cursor back without the `name` or `file` printed before it.
fn issuer(db: &Connection, given: &Request, request: &Request, key: u64) -> rusqlite::Result<Option<Request>> {
    let gave = |request: &Request| query_key(request, request.file.as_deref()) == key;
    if gave(request) {
        return Ok(Some(request.clone()));
    }
    for name in given.name.iter().flat_map(|names| names.split(',')).map(str::trim) {
        let one = Request { name: Some(name.to_string()), ..given.clone() };
        let mut could = vec![by_file(db, &one)?];
        for row in definitions(db, name, given.file.as_deref())? {
            let full = row.4.map(|owner| format!("{owner}.{}", split_owner(name).1));
            could.extend([Some(name.to_string()), full].into_iter().flatten().map(|name| Request { name: Some(name), file: Some(row.2.clone()), ..one.clone() }));
        }
        if let Some(found) = could.into_iter().find(gave) {
            return Ok(Some(found));
        }
    }
    Ok(None)
}

/// `type_hierarchy` of a method is in its default answer, with the calls: agents that asked for one asked for the other next. A family too large for that answer, or one of overloads, is still listed alone.
/// A question whose `name` is that of one file and of no definition is about that file. One whose `name` is that of many methods that override or implement those of one file is about that file: its answer has the others and their calls.
pub(crate) fn by_file(db: &Connection, request: &Request) -> rusqlite::Result<Request> {
    let mut asked = request.clone();
    if let (Some(name), Show::Hierarchy, true) = (&request.name, request.show, request.stretch || request.limit >= WHOLE) {
        let found = definitions(db, name, request.file.as_deref())?;
        let found: Vec<&Found> = found.iter().filter(|row| request.line.is_none_or(|line| (row.6..=row.7).contains(&line))).collect();
        // The default answer names overloads once per type, the list names each.
        let mut types = HashSet::new();
        if !found.is_empty() && found.iter().all(|row| row.4.is_some() && row.3 == "method" && types.insert((&row.2, &row.4))) && hierarchy::listing(db, &found)?.groups.iter().map(|(_, items)| items.len()).sum::<usize>() <= WHOLE / 3 {
            asked.show = Show::Callers;
        }
    }
    if let (Some(name), None, None, Show::Callers | Show::Hierarchy) = (&request.name, &request.diff, &request.file, request.show) {
        let found = definitions(db, name, None)?;
        if found.len() > SEVERAL && found.iter().any(|row| row.2 != found[0].2) {
            let tops = hierarchy::Kin::new(db).tops(&found)?;
            if let Some(top) = tops.first().filter(|top| tops.iter().all(|row| row.2 == top.2)) {
                if let Some(owner) = top.4.as_ref().filter(|_| tops.iter().all(|row| row.4 == top.4)) {
                    asked.name = Some(format!("{owner}.{}", split_owner(name).1));
                }
                asked.file = Some(top.2.clone());
                return Ok(asked);
            }
        }
    }
    if let (Some(name), None) = (&request.name, &request.diff)
        && definitions(db, name, request.file.as_deref())?.is_empty()
        && let [path] = &files_called(db, name, request.file.as_deref())?[..]
    {
        (asked.name, asked.file) = (None, Some(path.clone()));
    }
    Ok(asked)
}

/// Answers about one name, or about a file if none is given. `now` is the snapshot cursors are bound to.
pub(crate) fn one_name(tx: &Connection, root: &Path, request: &Request, offset: usize, (source, snippets): (bool, bool), now: &str, mut answer: Value) -> rusqlite::Result<Value> {
    let limit = request.limit.clamp(1, MAX_LIMIT);
    let rest = |answer: &mut Value, shown: usize, total: usize, file: Option<&str>| rest(answer, shown, total, query_key(request, file), (source, snippets), now);
    let listed = |list: List, limit: usize, mut answer: Value| {
        let window = Window { source: 0, snippets, offset, limit, lines: reply_room(&answer, limit, 0), skip_unconfirmed: false };
        let end = list.write(tx, root, &window, &mut answer)?;
        rest(&mut answer, end.at, end.total, request.file.as_deref());
        Ok(answer)
    };

    let Some(asked) = &request.name else {
        // Asked without a name, the answer is that file's definition list.
        let path = request.file.as_deref().unwrap_or_default();
        let file: Option<(i64, usize)> = tx
            .prepare_cached("SELECT f.id, (SELECT COUNT(*) FROM symbol s WHERE s.file = f.id) FROM file f WHERE f.path = ?1")?
            .query_row([path], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        let list = match file {
            _ if request.show == Show::Cycles => cycles::listing(tx, root, path)?,
            None => overview::folder(tx, path, request.show)?,
            Some(_) if request.show == Show::Callers => None,
            Some((id, _)) => Some(overview::file(tx, id, path, request.show)?),
        };
        if let Some(list) = list {
            return listed(list, limit, answer);
        }
        let total = file.map(|file| file.1);
        if let Some((id, _)) = file {
            answer["used_by"] = json!(overview::file_used_by(tx, id, path)?);
        }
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
    let (owner, name) = split_owner(asked);
    let named = named(tx, name, request.file.as_deref())?;
    let mut found: Vec<&Found> = named.iter().filter(|row| owned(owner, row.4.as_deref())).collect();
    let around = |row: &&Found| request.line.is_some_and(|line| (row.6..=row.7).contains(&line));
    if let Some(&picked) = found.iter().find(|row| around(row)) {
        // Overloads in TypeScript and Python are one function.
        let one = lang::of(&picked.2).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Oxc | lang::Resolver::Python));
        found.retain(|row| around(row) || one && row.4 == picked.4);
    }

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
        // No name has a space in it: these are words.
        let phrase = asked.contains(char::is_whitespace);
        if !phrase {
            let within = request.file.as_deref();
            let list = match files_called(tx, asked, within)? {
                paths if paths.is_empty() => [uses::imported(tx, owner, name, asked, within)?, properties::listing(tx, root, owner, name, within)?.map(|found| found.0)].into_iter().flatten().reduce(List::and),
                paths => Some(List { summary: format!("{} files are called {asked}; pass `file` to choose one", paths.len()), note: None, groups: vec![(String::new(), paths.into_iter().map(|text| Item { text, quote: None }).collect())] }),
            };
            if let Some(list) = list {
                return listed(list, limit, answer);
            }
        }
        let (total, page) = if phrase { (0, Vec::new()) } else { similar(tx, name, limit, offset)? };
        if total == 0 && let Some(list) = words::find(tx, asked, request.file.as_deref())? {
            // Best first, so far down the list there is little worth its tokens unless more was asked for.
            let limit = if request.limit == DEFAULT_LIMIT { words::FIRST } else { limit };
            return listed(list, limit, answer);
        }
        answer["name"] = json!(asked);
        // Asked with a file chosen, the answer is that it is not in that file. Similar names are looked up in other files too.
        if let Some(file) = &request.file {
            answer["file"] = json!(file);
            let holds = "SELECT EXISTS (SELECT 1 FROM file WHERE substr(path, 1, length(rtrim(?1, '/')) + 1) = rtrim(?1, '/') || '/')";
            if lang::of(file).is_none() && !tx.query_row(holds, [file], |row| row.get::<_, bool>(0))? {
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
    // A property can have the name of a definition. A function in an object literal is one, and what only the function around it can name is as likely not what was meant.
    let bare = owner.is_none() && request.file.is_none();
    let local = found.iter().all(|row| matches!(row.5.as_deref(), None | Some("local")) && matches!(row.3.as_str(), "function" | "method" | "variable"));
    if bare
        && (request.show == Show::Uses || request.show == Show::Callers && local && offset == 0 && properties::cheap(tx)?)
        && let Some((mut list, 1..)) = properties::listing(tx, root, None, name, None)?
    {
        if request.show == Show::Uses {
            if files.len() == 1 && found.iter().all(|row| row.5.as_deref() == Some("module")) {
                list = uses::listing(tx, root, name, &found, &Window { source: 0, snippets, offset, limit, lines: 0, skip_unconfirmed: false })?.and(list);
            }
            list.also(Some(format!("defined in {}; pass `file` for the uses of one definition alone", some(&files.iter().map(|file| file.to_string()).collect::<Vec<_>>(), 3))));
            return listed(list, limit, answer);
        }
        answer["also"] = json!(format!("also a {}; `show: \"uses\"` lists its places", list.summary));
    }
    let body = if source { request.body.unwrap_or(usize::MAX) } else { 0 };
    // A part per file needs four lines.
    if files.len() > SEVERAL || files.len() > 1 && reply_room(&answer, limit, 1) < 4 * files.len() {
        // The same name is in many files. Give only the definition list and let the caller choose.
        let limit = limit.min(reply_room(&answer, limit, 2));
        let under = hierarchy::Kin::new(tx).among(&found.iter().map(|row| row.0).collect())?;
        let over = |row: &Found| under.get(&row.0).and_then(|over| found.iter().find(|row| row.0 == *over)?.4.as_deref());
        let page: Vec<Value> = found.iter().skip(offset).take(limit).map(|row| {
            let mut told = describe(row);
            told["over"] = json!(over(row));
            told
        }).collect();
        answer["name"] = json!(asked);
        answer["message"] = json!("Several files define this name. Call again with `file` set to one of them.");
        answer["matches"] = json!(page);
        answer["or"] = json!(if bare && answer.get("also").is_none() && found.iter().any(|row| lang::of(&row.2).is_some_and(|lang| lang.resolver == lang::Resolver::Oxc)) { "; for a field or property of that name, ask as `Owner.name` or with `show: \"uses\"`" } else { "" });
        answer["total"] = json!({ "definitions": found.len(), "files": files.len() });
        rest(&mut answer, offset + page.len(), found.len(), request.file.as_deref());
        return Ok(answer);
    }
    if files.len() > 1 {
        // If it is in only a few files, answer one section per file instead of asking again. Sections share the limit, and lines a section does not use pass to the next.
        let mut left = limit;
        let mut room = reply_room(&answer, limit, 1);
        let mut parts = Vec::new();
        let mut given = Some(Given::default());
        for (at, file) in files.iter().enumerate() {
            let own: Vec<&Found> = found.iter().copied().filter(|row| row.2 == *file).collect();
            let remaining = files.len() - at;
            let window = Window { source: body, snippets, offset: 0, limit: left / remaining, lines: room / remaining, skip_unconfirmed: true };
            let mut part = json!({});
            let end = section(tx, root, request.show, name, &named, &own, window, &mut part)?;
            left -= end.at;
            room -= end.lines;
            given = given.zip(end.given).map(|(given, more)| Given { whole: given.whole && more.whole, printed: &given.printed | &more.printed, counted: &given.counted | &more.counted, methods: &given.methods | &more.methods });
            // A section's cursor is the position in the answer asked with that file chosen. Sent along with `file`, it continues from there.
            rest(&mut part, end.at, end.total, Some(file));
            parts.push(part);
        }
        answer["name"] = json!(asked);
        answer["parts"] = json!(parts);
        search(tx, root, request, name, &found, given.as_ref(), &mut answer)?;
        return Ok(answer);
    }
    let window = Window { source: body, snippets, offset, limit, lines: reply_room(&answer, limit, 0), skip_unconfirmed: false };
    let end = section(tx, root, request.show, name, &named, &found, window, &mut answer)?;
    search(tx, root, request, name, &found, end.given.as_ref(), &mut answer)?;
    rest(&mut answer, end.at, end.total, request.file.as_deref());
    Ok(answer)
}

/// One definition of a name: definition, file, path, kind, holder, binding, first line, last line, file hash.
pub(crate) type Found = (i64, i64, String, String, Option<String>, Option<String>, usize, usize, i64);

fn describe((_, _, path, kind, container, _, line, end_line, _): &Found) -> Value {
    json!({ "file": path, "line": line, "end_line": end_line, "kind": kind, "in": container })
}

/// The names the export rows of their file give the definitions `found`, all named `name`.
/// Rust enum variants (`Kind::Round`) and inline-mod items (`inner::foo`) are exported under `Container::name` with static binding.
pub(crate) fn exported_as(name: &str, found: &[&Found]) -> BTreeSet<String> {
    let rust = lang::of(&found[0].2).is_some_and(|lang| lang.resolver == lang::Resolver::Rust);
    let held = found.iter().filter(|row| rust && row.5.as_deref() == Some("static")).filter_map(|row| Some(format!("{}::{name}", row.4.as_ref()?)));
    found.iter().filter(|row| row.5.as_deref() == Some("module")).map(|_| name.to_string()).chain(held).collect()
}

/// Answers what is asked about the definitions of one file (`found`). `named` is every definition of that name.
fn section(tx: &Connection, root: &Path, show: Show, name: &str, named: &[Found], found: &[&Found], mut window: Window, answer: &mut Value) -> rusqlite::Result<PageEnd> {
    let list = match show {
        Show::Callers => return one_file(tx, root, name, named, found, window, answer),
        Show::Cycles => cycles::listing(tx, root, found[0].2.as_str())?.unwrap_or_default(),
        Show::Calls => links::listing(tx, found)?,
        Show::Impact => walk::callers(tx, found, &HashSet::new())?.impact(walk::importing(tx, found, name)?),
        Show::Tests => walk::callers(tx, found, &HashSet::new())?.tests(walk::importing(tx, found, name)?, &BTreeSet::new()),
        Show::Uses => uses::listing(tx, root, name, found, &window)?,
        Show::Hierarchy => hierarchy::listing(tx, found)?,
    };
    // The definitions head the list: each, or how many when they would crowd it out.
    let heads = if found.len() <= SEVERAL { found } else { &[] };
    answer["symbol"] = json!({
        "name": name, "file": found[0].2, "definition_count": found.len(),
        "definitions": heads.iter().map(|row| describe(row)).collect::<Vec<_>>(),
    });
    answer["total"] = json!({ "source_lines": found.iter().map(|row| row.7 - row.6 + 1).sum::<usize>() });
    let heads = heads.len().max(1);
    window.lines = window.lines.saturating_sub(heads);
    let mut end = list.write(tx, root, &window, answer)?;
    end.lines += heads;
    Ok(end)
}

/// What one file's answer carries: up to `limit` items from `offset` in the list joining definitions, source and calls.
pub(crate) struct Window {
    /// Lines of source given of each definition at most.
    pub source: usize,
    pub snippets: bool,
    pub offset: usize,
    pub limit: usize,
    /// This section's line count including headers, file paths, candidates and cursor.
    pub lines: usize,
    /// Stops before unconfirmed calls. Unconfirmed calls belong to the name, not the definition, so carrying them in a per-file answer would repeat them in every section.
    pub skip_unconfirmed: bool,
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

pub(crate) struct PageEnd {
    pub at: usize,
    pub total: usize,
    /// Upper bound of lines this section used. Used to give the remaining limit to the next section.
    pub lines: usize,
    /// Set if these are all callers there are.
    pub given: Option<Given>,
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
    for id in &ids {
        for statement in [&mut same_file, &mut through_holder, &mut nested] {
            let mut rows = statement.query([id])?;
            while let Some(row) = rows.next()? {
                confirmed.add(caller(row)?);
            }
        }
    }
    let mut static_imported = tx.prepare_cached(&links::static_imported("f.path, c.line, k.container, k.name", PLACE))?;
    let mut rows = static_imported.query([json!(ids).to_string()])?;
    while let Some(row) = rows.next()? {
        confirmed.add(caller(row)?);
    }
    // Bare calls of this name imported by another file, and calls through this file imported as a whole module (`ns.name()`).
    for local in &exported_as(name, found) {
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
    // Sorted confirmed calls record the file and the holder of the definition. If an owner picked definitions of several holders but not all, a line that calls two of them cannot be told from two, so sort here.
    let whole = named.iter().filter(|row| row.1 == file_id).count() == found.len();
    let holders: BTreeSet<&str> = found.iter().map(|row| row.4.as_deref().unwrap_or_default()).collect();
    let picked = if whole { None } else { holders.first().copied() };
    // Calls of something outside the repository are counted, not listed.
    let mut left_out = 0;
    let kept: Option<usize> = match (whole || holders.len() == 1) && tx.prepare_cached("SELECT NOT EXISTS (SELECT 1 FROM stale)")?.query_row([], |row| row.get(0))? {
        true => {
            let mut counts = tx.prepare_cached(&format!("SELECT COALESCE(SUM(n), 0), COALESCE(SUM(outside), 0) FROM loose_file WHERE name = ?1 AND {same_path}"))?;
            let (open, outside) = counts.query_row([name], |row| Ok((row.get(0)?, row.get(1)?)))?;
            left_out = outside;
            Some(open)
        }
        false => None,
    };
    if kept.is_some() {
        let mut tied = tx.prepare_cached(
            "SELECT f.path, g.file, g.n FROM (SELECT file, COUNT(*) AS n FROM tied WHERE def = ?2 AND name = ?1 AND CASE WHEN ?3 IS NULL THEN again = 0 ELSE holder = ?3 END GROUP BY file) g CROSS JOIN file f ON f.id = g.file",
        )?;
        let mut rows = tied.query(params![name, file_id, picked])?;
        while let Some(row) = rows.next()? {
            confirmed.keep(row.get(0)?, row.get(1)?, row.get(2)?);
        }
    } else {
        let (mut settled, mut outside): (HashSet<i64>, HashSet<i64>) = Default::default();
        for (call, symbol, container, within, (file, line, ..), ..) in through_type(tx, Scope::Named(name), &mut outside)? {
            settled.insert(call);
            if ids.contains(&symbol) {
                confirmed.add((file, line, container, within));
            }
        }
        let settled_sql = receiver_settled();
        let mut loose = tx.prepare_cached(&format!("{SHOWN}, c.id FROM call c {PLACE} WHERE c.name = ?1 AND {LOOSE} AND NOT {settled_sql} AND {same_f}"))?;
        let mut rows = loose.query([name])?;
        while let Some(row) = rows.next()? {
            let call = row.get(4)?;
            if outside.contains(&call) {
                left_out += 1;
            } else if !settled.contains(&call) {
                unconfirmed.add(caller(row)?);
            }
        }
    }
    // Sorted rows are read only when they must be given. Confirmed rows are read first when they share a file with ones found here, to remove overlaps.
    const KEPT: &str = "CROSS JOIN call c ON c.id = h.call LEFT JOIN symbol k ON k.id = c.caller WHERE h.name = ?1 AND h.file = ?2";
    let mut kept_tied = tx.prepare_cached(&format!("SELECT c.line, k.container, k.name FROM tied h {KEPT} AND h.def = ?3 AND (?4 IS NULL OR h.holder = ?4)"))?;
    let mut kept_loose = tx.prepare_cached(&format!("SELECT c.line, k.container, k.name FROM loose h {KEPT}"))?;
    let spot = |row: &rusqlite::Row| -> rusqlite::Result<Spot> { Ok((row.get(0)?, row.get(1)?, row.get(2)?)) };
    let mut read = |file: i64, tied: bool| -> rusqlite::Result<BTreeSet<Spot>> {
        if tied {
            kept_tied.query_map(params![name, file, file_id, picked], spot)?.collect()
        } else {
            kept_loose.query_map(params![name, file], spot)?.collect()
        }
    };
    let others: HashSet<i64> = named.iter().filter(|row| row.1 == file_id && !ids.contains(&row.0) && found.iter().any(|own| own.4 == row.4)).map(|row| row.0).collect();
    if !others.is_empty() && lang::of(&path).is_some_and(|lang| lang.resolver == lang::Resolver::Java) {
        let mut kin = hierarchy::Kin::new(tx);
        let mut file_of = tx.prepare_cached("SELECT id FROM file WHERE path = ?1")?;
        for ((_, path), group) in &mut confirmed.0 {
            if let Some((file, _)) = group.kept.take() {
                group.found.extend(read(file, true)?);
            }
            let file: i64 = file_of.query_row([path], |row| row.get(0))?;
            for spot in std::mem::take(&mut group.found) {
                if !kin.names_others(file, spot.0, name, &others)? {
                    group.found.insert(spot);
                }
            }
        }
        confirmed.0.retain(|_, group| !group.found.is_empty());
    }
    // A call of a variable that stands for the definition (`export default memo(F)`) runs it as well, but calls something else: those follow its own calls, under the line that makes the variable.
    let uses = uses::of(tx, name, found)?;
    let mut wrappers: Vec<(String, Wrapper)> = Vec::new();
    if uses.as_ref().is_some_and(Uses::any_value) || found.iter().any(|row| row.5.as_deref() == Some("local") || row.3 == "class" && row.4.is_some()) {
        let resolver = lang::of(&path).map(|lang| lang.resolver);
        let mut callers = Callers::new(tx)?;
        let mut path_of = tx.prepare_cached("SELECT path FROM file WHERE id = ?1")?;
        for wrapper in callers.wrappers(resolver, &ids)? {
            wrappers.push((path_of.query_row([wrapper.file], |row| row.get(0))?, wrapper));
        }
        wrappers.sort_by(|(a, one), (b, other)| (*a != path, a, one.line, one.symbol).cmp(&(*b != path, b, other.line, other.symbol)));
        let mut holder = tx.prepare_cached("SELECT container, name FROM symbol WHERE id = ?1")?;
        for (number, (_, wrapper)) in wrappers.iter().enumerate() {
            for site in callers.of(resolver, &[wrapper.symbol])? {
                let (container, within) = site.caller.map_or(Ok((None, None)), |caller| holder.query_row([caller], |row| Ok((row.get(0)?, row.get(1)?))))?;
                confirmed.add_through(number + 1, (path_of.query_row([site.file], |row| row.get(0))?, site.line, container, within));
            }
        }
    }
    let callers_known = confirmed.seal(|file| read(file, true))?;
    // A member nothing calls may still be passed on or read.
    let (uses, unknown) = match uses {
        // Sections of several files would each look through all files.
        None if callers_known == 0 && !skip_unconfirmed && properties::cheap(tx)? => uses::of_member(tx, root, name, found)?.map_or((None, None), |(uses, note)| (Some(uses), note)),
        uses => (uses, None),
    };
    let callers_through: usize = confirmed.0.iter().filter(|(place, _)| place.0 > 0).map(|(_, group)| group.count).sum();
    let callers_confirmed = callers_known - callers_through;
    let callers_unconfirmed = match kept {
        Some(count) => count,
        None => unconfirmed.seal(|file| read(file, false))?,
    };

    // The first confirmed call site goes on the page first. With several same-named definitions, the first source line also gets room before the definition list.
    // With several same-named definitions, the definition lines are part of the list too. With one definition, its location heads every page.
    // Cursor positions are fixed by the indexed content. If a file changed and its source cannot be read, the positions stay.
    let source_lines: usize = found.iter().map(|row| row.7 - row.6 + 1).sum();
    let lead: usize = found.iter().map(|row| (row.7 - row.6 + 1).min(source)).sum();
    let definitions = if found.len() > 1 { found.len() } else { 0 };
    let total = definitions + lead + callers_known + callers_unconfirmed;
    let last = if skip_unconfirmed { total - callers_unconfirmed } else { total };
    let start = offset.min(last);
    // What the definition calls follows its source, on the first page.
    let calls = if source > 0 && offset == 0 && line_limit > ROOM_FOR_CALLS { links::summary(tx, found)? } else { None };
    // What it extends, implements and overrides too, and what does so to it. The calls of a method it overrides may run it as well.
    let mut kin = hierarchy::Kin::new(tx);
    let beneath = if offset == 0 { Some(kin.beneath(found, hierarchy::FEW)?) } else { None };
    let near = if offset == 0 && line_limit > ROOM_FOR_CALLS { kin.lines(root, found, snippets.then_some((line_limit - ROOM_FOR_CALLS) / 2), beneath.as_ref())? } else { hierarchy::Near::default() };
    if near.short {
        answer["tight"] = json!(true);
    }
    let mut relations = near.lines;
    relations.truncate(line_limit.saturating_sub(ROOM_FOR_CALLS));
    let through = if offset == 0 { kin.through(found, hierarchy::FEW)? } else { hierarchy::Through::default() };
    // So do the nearest tests, if the callers do not show one. A definition with very many callers is left alone: following them takes long.
    let tests = if source > 0 && offset == 0 && line_limit > ROOM_FOR_CALLS && (1..walk::FEW).contains(&(callers_known + through.count())) { walk::nearest_tests(tx, &mut kin, found)? } else { None };
    let unread = unknown.filter(|_| offset == 0);
    // One line each for the definition's location (or the definition list summary), the call count and the cursor.
    let mut pagination = Page { skip: start, limit, lines: line_limit - 3 - [&calls, &tests, &unread].into_iter().flatten().count() - relations.len(), shown: 0, full: false };
    let priority = usize::from(callers_known > 0);
    let opened = confirmed.0.keys().next();
    let first_lines = 1 + opened.map_or(0, |place| headings(None, place));
    // Splitting lines across four sections can leave too few. Then one line carries both the call location and the path.
    let inline_first = skip_unconfirmed && pagination.lines < first_lines && priority > 0;
    let priority_page = pagination.take(priority, if inline_first { 1 } else { first_lines }, 0);
    let opening = if definitions > 0 { lead.min(1) } else { 0 };
    let first_source = pagination.take(opening, 1, 0);
    let definitions_page = pagination.take(definitions, 1, 0);
    let rest_source = pagination.take(lead - opening, 1, 0);
    let source_start = if first_source.is_empty() { opening + rest_source.start } else { 0 };
    let source_page = source_start..opening + rest_source.end;
    // Pack confirmed call sites using exact per-file line counts: one line for a file path header only when
    // the file changes (carrying the file opened by `priority_page` when present), plus one line per site.
    let confirmed_page = {
        let rem = callers_known - priority;
        if pagination.full {
            0..0
        } else {
            let first_rem = pagination.skip.min(rem);
            pagination.skip -= first_rem;
            let carry = opened.filter(|_| !priority_page.is_empty());
            let (shown, used) = confirmed.fit(priority + first_rem, (rem - first_rem).min(pagination.limit), pagination.lines, carry);
            pagination.limit -= shown;
            pagination.shown += shown;
            pagination.lines -= used;
            let end = first_rem + shown;
            pagination.full = end < rem;
            first_rem..end
        }
    };
    // On the page the confirmed calls end on, the first calls through another method and the first uses that are not calls. They are no part of the paged list,
    // so they leave room for an unconfirmed call (`unknown_page` below): a page without anything of the list would end in the cursor it began with.
    let remaining_unconfirmed = if skip_unconfirmed { 0 } else { callers_unconfirmed };
    let there = !pagination.full && start <= definitions + lead + callers_known;
    let next = usize::from(remaining_unconfirmed > 0);
    let first_few = FIRST_USES.max(FIRST_USES * line_limit / DEFAULT_LIMIT);
    let (mut beside, mut used): (Vec<Value>, _) = (Vec::new(), Vec::new());
    let mut whole = near.whole && callers_unconfirmed == 0;
    for part in [0, 1] {
        // One line more than there is: these lists need none for a cursor.
        let few = Window { source, snippets, offset: 0, limit: pagination.limit.saturating_sub(next).min(first_few), lines: (pagination.lines + 1).saturating_sub(4 * next), skip_unconfirmed };
        let (lines, shown) = match (part, &uses) {
            (0, _) if there => {
                let (lines, shown) = through.first(tx, root, &path, &few)?;
                whole &= through.whole(shown);
                (lines, shown)
            }
            (1, Some(uses)) if there => {
                let (lines, shown);
                (lines, shown, used) = uses.first(tx, root, &few)?;
                (lines, shown)
            }
            _ => continue,
        };
        pagination.limit -= shown;
        pagination.lines -= lines.len();
        beside.extend(lines);
    }
    // Calls of what overrides it take the lines that are left, unless they cannot be all.
    if let Some(beneath) = beneath.as_ref().filter(|beneath| there && beneath.counted().is_some()) {
        // One line is kept for the count of those left out.
        let few = Window { source, snippets, offset: 0, limit: pagination.limit.saturating_sub(next).min(if beneath.more { first_few } else { usize::MAX }), lines: pagination.lines.saturating_sub(4 * next), skip_unconfirmed };
        let (lines, shown, short) = beneath.first(tx, root, &path, &few)?;
        whole &= shown == beneath.places().count() && !beneath.more;
        pagination.limit -= shown;
        pagination.lines -= lines.len();
        beside.extend(lines);
        if short {
            answer["tight"] = json!(true);
        }
    }
    // What the counts of callers leave out.
    let mut others = through.counted();
    others.extend(beneath.as_ref().and_then(|beneath| beneath.counted()));
    others.extend(uses.as_ref().map(|uses| format!("other uses: {}", uses.counted())));
    answer["others"] = json!(others);
    answer["beside"] = json!(beside);
    answer["relations"] = json!(relations);
    let first = if priority_page.is_empty() { priority + confirmed_page.start } else { priority_page.start };
    let past = first + priority_page.len() + confirmed_page.len();

    let (candidate_count, mut listed) = if callers_unconfirmed > 0 { candidates(tx, name, &same_f)? } else { (0, Vec::new()) };
    // One unconfirmed site needs at least four lines: description, candidates, file path, call. If the candidates do not fit, use a cursor.
    let shown_candidates = listed.len().min(pagination.lines.saturating_sub(3)).max(usize::from(!listed.is_empty()));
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
            let (first, length) = (row.6, (row.7 - row.6 + 1).min(source));
            let (start, end) = (source_page.start.max(at), source_page.end.min(at + length));
            at += length;
            if start >= end {
                continue;
            }
            // Lines on this page. In file line numbers, [first_line, past).
            let (first_line, past) = (first + start - (at - length), first + end - (at - length));
            let more = if past == first + length && past <= row.7 { format!("…[+{} lines]", row.7 + 1 - past) } else { String::new() };
            chunks.push(match &lines {
                Some(lines) => json!({ "from_line": first_line, "text": lines.get(first_line - 1..past - 1).unwrap_or(&[]).iter().map(|line| cut(line)).collect::<Vec<_>>().join("\n") + &more }),
                None => json!({ "from_line": first_line, "to_line": past - 1, "unavailable": "The file changed after it was indexed." }),
            });
        }
        answer["source"] = json!(chunks);
        texts.insert(path.clone(), text);
    }
    let mut page: Vec<(Place, Spot, &str)> = Vec::new();
    for (place, spot) in confirmed.slice(first, past, |file| read(file, true))? {
        page.push((place.clone(), spot, if place.0 > 0 { "through" } else { "confirmed" }));
    }
    // Unconfirmed comes after confirmed. Among unconfirmed alone, the positions are [skip, stop).
    let (skip, stop) = (unknown_page.start, unknown_page.end);
    if kept.is_some() {
        // Read in path order and count positions by sites per file. Read call lines only for files on the page, and stop when the page is full.
        let mut files = tx.prepare_cached(&format!("SELECT path, file, n FROM loose_file WHERE name = ?1 AND n > 0 AND {same_path} ORDER BY path"))?;
        let mut rows = files.query([name])?;
        let mut at = 0;
        while at < stop {
            let Some(row) = rows.next()? else { break };
            let count: usize = row.get(2)?;
            let (start, end) = (skip.max(at), stop.min(at + count));
            if start < end {
                let path: String = row.get(0)?;
                for spot in read(row.get(1)?, false)?.into_iter().skip(start - at).take(end - start) {
                    page.push(((0, path.clone()), spot, "unconfirmed"));
                }
            }
            at += count;
        }
    } else {
        for (place, spot) in unconfirmed.slice(skip, stop, |file| read(file, false))? {
            page.push((place.clone(), spot, "unconfirmed"));
        }
    }
    if snippets {
        // Each calling file is read only once per answer.
        let mut hash_of = tx.prepare_cached("SELECT hash FROM file WHERE path = ?1")?;
        let made = page.iter().filter_map(|((number, _), ..)| Some(&wrappers.get(number.checked_sub(1)?)?.0));
        for path in page.iter().map(|((_, path), ..)| path).chain(made) {
            if !texts.contains_key(path) {
                let hash: i64 = hash_of.query_row([path], |row| row.get(0))?;
                texts.insert(path.clone(), unchanged(root, path, hash));
            }
        }
    }
    let lines: HashMap<&str, Vec<&str>> = texts.iter().filter(|_| snippets).filter_map(|(path, text)| Some((path.as_str(), text.as_deref()?.lines().collect()))).collect();
    let mut changed: BTreeSet<&str> = BTreeSet::new();
    let mut callers: Vec<Value> = Vec::new();
    for (at, ((wrapper, path), (line, container, within), certainty)) in page.iter().enumerate() {
        let within = match (container, within) {
            (Some(container), Some(within)) => Some(format!("{container}.{within}")),
            (None, Some(within)) => Some(within.clone()),
            _ => None,
        };
        let mut site = json!({ "file": path, "line": line, "in": within, "certainty": certainty });
        if let Some((path, made)) = wrapper.checked_sub(1).map(|at| &wrappers[at]) {
            let text = |line: usize| Some(clip(lines.get(path.as_str())?.get(line - 1)?));
            let last = if made.at > made.line { text(made.at).map(|last| format!(" … {last}")) } else { None };
            let text = text(made.line).map(|first| format!(" | {first}{}", last.unwrap_or_default())).unwrap_or_default();
            site["through"] = json!(format!("{}: {path}:{}{text}", made.name, made.line));
        }
        if inline_first && at == 0 {
            site["inline"] = json!(true);
        }
        if snippets {
            match lines.get(path.as_str()) {
                Some(lines) => {
                    if let Some((_, text)) = quote(lines, *line, "") {
                        site["text"] = json!(text);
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
    answer["calls"] = json!(calls);
    answer["tests"] = json!(tests);
    answer["unread"] = json!(unread);
    answer["total"] = json!({ "source_lines": source_lines, "confirmed_callers": callers_confirmed, "unconfirmed_callers": callers_unconfirmed });
    if callers_through > 0 {
        answer["total"]["through_callers"] = json!(callers_through);
    }
    // Only a member is called through an object.
    if left_out > 0 && found.iter().any(|row| row.4.is_some()) {
        answer["total"]["outside_calls"] = json!(left_out);
    }
    let given = (offset == 0 && start + pagination.shown == total).then(|| {
        let mut printed: HashSet<(String, usize)> = page.iter().map(|((_, path), (line, ..), _)| (path.clone(), *line)).chain(used).collect();
        printed.extend(printed_lines(answer));
        printed.extend(through.places().chain(beneath.iter().flat_map(hierarchy::Beneath::places)));
        Given { printed, counted: uses.iter().flat_map(Uses::lines).map(|(path, line)| (path.clone(), line)).collect(), methods: near.methods.iter().copied().collect(), whole: whole && answer.get("changed").is_none() }
    });
    if callers_unconfirmed > 0 {
        // Candidate definitions an unconfirmed link may point to. Every definition of the same name.
        answer["unconfirmed_candidates"] = json!({ "count": candidate_count, "definitions": listed });
    }
    Ok(PageEnd { at: start + pagination.shown, total, lines: line_limit - pagination.lines, given })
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
    if let Some(also) = answer["also"].as_str() {
        line!("{also}");
    }

    // What to send along with a cursor of this answer when it is a part of another.
    let ask = answer["ask"].as_str().map(|ask| format!("{ask} ")).unwrap_or_default();
    if let Some(answers) = answer["answers"].as_array() {
        for answer in answers {
            out.push_str(&render(answer));
        }
        if let Some(names) = answer["left_out"].as_str() {
            line!("left out for lack of lines: {names}");
        }
    } else if let Some(outline) = answer["outline"].as_array() {
        let file = text(&answer["file"]);
        if answer["message"].is_string() {
            line!("{file} is not in the index");
            return out;
        }
        let used_by = answer["used_by"].as_str().map(|used_by| format!("; {used_by}")).unwrap_or_default();
        line!("{file}: {} definitions{used_by}", answer["total"]["definitions"]);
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
        line!("\"{}\" is defined in {} files; pass `file` to choose one{}{}", text(&answer["name"]), answer["total"]["files"], if matches.iter().any(|row| row["over"].is_string()) { ", and its answer has what overrides it too" } else { "" }, text(&answer["or"]));
        for row in matches {
            let over = row["over"].as_str().map(|over| format!(", overrides the one in {over}")).unwrap_or_default();
            line!("{}:{}-{} {}{}{over}", text(&row["file"]), row["line"], row["end_line"], text(&row["kind"]), within(&row["in"]));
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
            for text in list(&answer["relations"]).iter().map(text) {
                line!("{text}");
            }
            for about in ["calls", "tests"] {
                if let Some(text) = answer[about].as_str() {
                    line!("{about}: {text}");
                }
            }
            for text in list(&answer["lines"]).iter().map(text) {
                line!("{text}");
            }
            if answer["callers"].is_array() {
                let others: String = list(&answer["others"]).iter().map(|others| format!("; {}", text(others))).collect();
                let library = answer["total"]["outside_calls"].as_u64().map(|calls| format!("; {calls} more on library types")).unwrap_or_default();
                let through = answer["total"]["through_callers"].as_u64().map(|calls| format!("; {calls} through a wrapper")).unwrap_or_default();
                // A page of what several definitions have together is long for whoever asks about one.
                let one = definitions.first().filter(|_| count > 0 && parts.is_none() && answer["cursor"].is_string()).map(|row| format!("; of one definition alone: `file` with its line, `{}:{}`", text(&row["file"]), row["line"])).unwrap_or_default();
                line!("callers: {} confirmed, {} unconfirmed{through}{library}{others}{one}", answer["total"]["confirmed_callers"], answer["total"]["unconfirmed_callers"]);
                if let Some(unread) = answer["unread"].as_str() {
                    line!("{unread}");
                }
            }
            let changed = list(&answer["changed"]);
            // The calling file's name is written once while that file's call sites continue. Unconfirmed sites are grouped apart from confirmed ones, and so are those of each variable that stands for the definition.
            let mut run: Option<(&str, &str)> = None;
            let mut through = "";
            let callers = list(&answer["callers"]);
            let (confirmed, unconfirmed) = callers.split_at(callers.iter().position(|site| site["certainty"] == "unconfirmed").unwrap_or(callers.len()));
            for site in confirmed.iter().map(Some).chain([None]).chain(unconfirmed.iter().map(Some)) {
                let Some(site) = site else {
                    list(&answer["beside"]).iter().for_each(|beside| line!("{}", text(beside)));
                    continue;
                };
                let (file, certainty) = (text(&site["file"]), text(&site["certainty"]));
                let wrapper = text(&site["through"]);
                if wrapper != through && site["inline"] != true {
                    (run, through) = (None, wrapper);
                    if !wrapper.is_empty() {
                        line!("through {wrapper}");
                    }
                }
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
                let around = list(&site["around"]);
                // The code around the call has its line too, unless that is given further up.
                let own = format!("{}| ", site["line"]);
                let snippet = site["text"].as_str().filter(|_| !around.iter().any(|line| text(line).starts_with(&own))).map(|snippet| format!(" | {snippet}")).unwrap_or_default();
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
                for code in around {
                    line!("    {}", text(code));
                }
                run = Some((file, certainty));
            }
            // A section's cursor is the position in the answer asked with that file chosen. The `file` to send with it is written alongside.
            if let (Some(_), Some(cursor)) = (parts, answer["cursor"].as_str()) {
                line!("more: {} omitted; {ask}file {} cursor {cursor}", answer["omitted"], text(&answer["symbol"]["file"]));
            }
        }
    }
    list(&answer["mentions"]).iter().for_each(|mention| line!("{}", text(mention)));
    if let Some(cursor) = answer["cursor"].as_str() {
        line!("more: {} omitted; {ask}cursor {cursor}", answer["omitted"]);
    }
    out
}

/// One call linked as confirmed: calling file, line, called name, whether bare, definition file, definition name, and its line range when linked to one definition.
pub type Confirmed = (String, usize, String, bool, String, String, Option<(usize, usize)>);

/// Every call linked as confirmed. The same conditions as what `find` answers as confirmed. Used by measurements against compiler answers.
pub fn confirmed(db: &Connection) -> rusqlite::Result<Vec<Confirmed>> {
    confirmed_with(db, through_type(db, Scope::Everything, &mut HashSet::new())?.into_iter().map(|typed| typed.4).collect())
}

/// The calls of the chunk table linked by following types.
pub(crate) fn typed_links(db: &Connection) -> rusqlite::Result<Vec<Confirmed>> {
    Ok(through_type(db, Scope::Chunk, &mut HashSet::new())?.into_iter().map(|typed| typed.4).collect())
}

pub(crate) fn confirmed_with(db: &Connection, typed: Vec<Confirmed>) -> rusqlite::Result<Vec<Confirmed>> {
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
    found.extend(typed);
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
    if count == 0 {
        return Ok((0, Vec::new()));
    }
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
                    ..Default::default()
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
