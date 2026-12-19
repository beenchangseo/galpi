//! 질의 하나: 이름으로 심볼을 찾아 그 소스와 호출하는 곳을 준다.
//!
//! 응답은 `docs/design.md` 2절의 증거 계약을 따른다. 그래프 시점을 담고, 연결마다 확정인지 밝히고,
//! 한도 때문에 미룬 것은 이어받기 표식으로 준다.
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
    extract::{NESTED, SUPERCLASS, fits},
    index::{View, fingerprint, view},
    lang, overload,
};

/// 한 번에 주는 응답의 줄 수 기본값. `초안` 이다.
pub const DEFAULT_LIMIT: usize = 60;
const MAX_LIMIT: usize = 1000;
/// 작은 한도에서도 네 갈래의 머리말, 호출 수와 이어받기 표식을 실을 수 있어야 한다.
pub const MIN_REPLY_LINES: usize = 20;
/// 미확정 연결에 붙이는 후보 목록의 길이. `초안` 이다.
const CANDIDATES: usize = 10;
/// 호출한 줄의 소스를 이 글자 수에서 자른다. `초안` 이다.
const SNIPPET: usize = 160;
/// 정의의 소스 한 줄을 이 글자 수에서 자른다. `초안` 이다.
const SOURCE_LINE: usize = 400;
/// 글로 낸 응답에 이름을 적는 갱신 중인 파일의 수. `초안` 이다.
const REFRESHING: usize = 3;
/// 같은 이름이 이 수까지의 파일에 있으면 고르게 하지 않고 파일마다 답한다. `초안` 이다.
pub const SEVERAL: usize = 4;

/// 다른 파일이 가져온 이름을 이름만으로 부른 호출을 그 이름의 정의까지 잇는다. 그 파일 안에서 같은 이름이 다시 묶이지 않은 것만이다.
/// CROSS JOIN 은 적은 순서대로 찾으라는 뜻이다. 내보내기 한 줄에서 시작해야 빠르고, 호출에서 시작하면 호출 전체를 훑는다.
const IMPORTED: &str = "export e
    CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name
    CROSS JOIN call c ON c.file = i.file AND c.name = i.local";
/// 나눠 담은 이름을 부른 호출(`const { f } = x; f()`)은 이름만으로 불렀어도 대상이 있다. 그 이름은 이 파일에서 다시 묶였으므로 가져온 이름이 아니다.
/// A Java super(...) keeps its superclass's name in `via` and matches only the row importing that superclass as `super` (`supers` in extract.rs).
/// A super(...) without that name (its class names no superclass, so it builds Object) matches none.
const IMPORTED_ONLY: &str = "e.from_name IS NULL AND c.lexical = 1 AND c.target IS NULL AND c.receiver IS NULL AND (c.via IS NULL AND i.local <> 'super' OR i.local = 'super' AND c.via = i.name) AND c.value IS NULL";
/// 통째로 가져온 이름을 거쳐 부른 호출(`ns.f()`)을 f 의 정의까지 잇는다. 색인할 때 그 파일이 f 를 `ns.f` 라는 이름으로 가져온 것으로 적어 둔다.
const THROUGH_MODULE: &str = "export e
    CROSS JOIN import i ON i.def_file = e.file AND i.def_name = e.name
    CROSS JOIN call c ON c.file = i.file AND c.name = i.name AND i.local = c.receiver || '.' || c.name";
const THROUGH_MODULE_ONLY: &str = "e.from_name IS NULL AND c.target IS NULL";
/// 가져온 클래스나 객체를 거쳐 부른 호출(`C.m()`)을 그 멤버까지 잇는다. s 가 멤버, e 는 그 주인을 내보내는 줄이다.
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
const STATIC_IMPORTED_ONLY: &str = "i.spec LIKE 'static %' AND c.free = 1 AND c.target IS NULL AND s.kind = 'method' AND s.binding IN ('static', 'shared') AND (s.arity IS NULL OR c.arity IS NULL OR s.arity >= 0 AND s.arity = c.arity OR s.arity < 0 AND c.arity >= -s.arity - 1)
    AND NOT EXISTS (SELECT 1 FROM import j WHERE j.file = c.file AND j.spec LIKE 'static %' AND (j.name = c.name OR j.name = '*') AND (j.target IS NULL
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
            AND substr(j.spec, -length('.' || o.container || '.' || j.name)) = '.' || o.container || '.' || j.name)))";
const _: () = assert!(SUPERCLASS == 4294967293, "STATIC_IMPORTED_ONLY writes the rank as a number");
/// 대상이 가져온 이름이고 그 이름이 정의까지 이어진 호출. 어느 정의의 호출인지 정해졌으므로 이름만 같은 다른 정의의 미확정 호출이 아니다.
const RECEIVER_SETTLED: &str = "(EXISTS (SELECT 1 FROM import i WHERE i.file = c.file AND i.local = c.receiver || '.' || c.name AND i.def_file IS NOT NULL)
    OR EXISTS (SELECT 1 FROM import i JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL
        JOIN symbol s ON s.file = e.file AND s.container = e.local AND s.name = c.name AND s.binding IN ('static', 'shared')
        WHERE i.file = c.file AND i.local = c.receiver
          AND NOT (EXISTS (SELECT 1 FROM export g WHERE g.file = s.file AND g.name = '') AND (NOT (s.arity IS NULL OR c.arity IS NULL OR s.arity >= 0 AND s.arity = c.arity OR s.arity < 0 AND c.arity >= -s.arity - 1)
            OR EXISTS (SELECT 1 FROM symbol o WHERE o.file = s.file AND o.container = s.container AND o.name = s.name AND o.id <> s.id AND o.binding IN ('static', 'member') AND (o.arity IS NULL OR c.arity IS NULL OR o.arity >= 0 AND o.arity = c.arity OR o.arity < 0 AND c.arity >= -o.arity - 1))
            OR (s.name = 'values' AND (c.arity IS NULL OR c.arity = 0) OR s.name = 'valueOf' AND (c.arity IS NULL OR c.arity IN (1, 2)))
                AND EXISTS (SELECT 1 FROM symbol t WHERE t.file = s.file AND t.name = s.container AND t.kind = 'enum')))))";

/// 대상의 타입이 적혀 있는 호출을 그 타입의 멤버까지 잇는다. `{calls}` 는 볼 호출(별칭 c)이고 `{need}` 는 그것이 쓰는 표다.
/// - 타입 이름은 적힌 파일에서 푼다. 그 파일이 가져온 이름이면 정의한 파일의 것이고, 아니면 그 파일의 것이다.
/// - 대상이 속성이면(`this.x.f()`) 먼저 그 속성을 선언한 클래스를 찾아 거기 적힌 타입으로 간다.
///   속성을 여럿 거쳤으면(`a.b.c.f()`) field 가 점으로 이은 길(`b.c`)이다. 걸음마다 맨 앞 속성 하나를 풀고 나머지를 넘긴다. `{first}` 가 그 맨 앞 속성이다.
/// - 대상이 이 파일에서 묶이지 않은 이름이면(`client.f()`) 가져온 변수다. 정의한 파일에서 그 변수에 적힌 타입으로 간다.
///   걸음의 name 이 '' 인 줄은 클래스가 아니라 그 파일의 맨 바깥을 뜻하고, field 가 변수 이름이다.
///   타입을 읽지 못한 속성(적힌 타입이 '' 인 줄)에서는 멈춘다. 그 줄을 거쳐 가면 남은 길을 그 파일의 맨 바깥 이름으로 읽게 된다.
///   그 이름이 통째로 가져온 모듈이면(`m.client.f()`) 그 모듈의 맨 바깥에서 남은 길을 따라간다.
/// - 멤버가 그 클래스나 인터페이스에 없으면 extends 로 적은 조상으로 올라간다. 가장 가까운 것으로 잇는다.
///   조상이 여럿이라 멤버를 여러 곳에서 찾았으면 `linear` 가 고른다. 그러려고 올라가기 시작한 클래스(ofile, oname)를 걸음에 싣는다.
///   그 이름의 속성을 선언한 클래스에서는 더 올라가지 않는다. 함수가 아닌 값을 담은 속성이다. 속성과 조상을 찾는 갈래는 찾는 이름을 둘(맨 앞 속성, 조상을 뜻하는 빈 이름)로 좁혀 적는다. 좁히지 않으면 그 타입에 적힌 줄을 모두 읽는다(`docs/engine-go.md` 14절).
/// - 대상이 함수가 돌려준 값이면(`f().g()`) 그 값을 낸 호출이 이어진 정의의 반환 타입으로 간다. 반환 타입 이름은 그 정의가 있는 파일에서 푼다.
///   값을 낸 호출이 함수 타입으로 적은 속성을 부른 것이면(`u.page().f()`, page: () => T) 그 속성 이름 뒤에 () 를 붙여 적어 둔 타입으로 간다.
///   값을 낸 호출은 걸음 없이 정해졌거나(made: 그 값을 받은 호출과 값을 낸 호출이 이어진 정의. 같은 파일, 가져온 함수, 통째로 가져온 모듈의 함수, 가져온 클래스나 객체의 static 멤버)
///   그 호출도 걸음으로 정해진다(마지막 걸음).
///   이름을 물었으면 마지막 걸음은 그 이름을 부른 호출이나, 낸 값을 다른 호출이 대상으로 쓰는 호출로만 잇는다(`{onward}`). 그 밖의 호출에서는 물은 이름의 호출에 닿지 못한다.
///   볼 호출의 표로 좁히면 걸음마다 그 표를 다시 찾느라 느려서 이렇게 가린다. 답도 물은 이름의 호출만 낸다(`{asked}`).
/// - 멤버는 타입을 정의한 파일 밖에도 있을 수 있다(Go 의 메서드는 그 패키지의 어느 파일에나 적는다). 그런 멤버는 `{sibling}` 이 찾는다.
///   답을 고르는 자리와, 멤버가 돌려준 값의 반환 타입으로 이어 가는 갈래와, 조상으로 올라가기 전에 여기 있는지 보는 자리(`{elsewhere}`)에 넣는다.
///   올라가기 전에 보지 않으면 다른 파일에 적은 바깥 타입의 메서드를 두고 끼워 넣은 타입의 같은 이름 메서드까지 찾는다.
///   첫 인자의 타입으로 이어 가는 갈래에는 넣지 않았다. 그 갈래가 읽는 줄(첫 인자의 타입을 돌려주는지)을 적는 언어 가운데 멤버를 다른 파일에 적는 언어가 아직 없다. 그 줄을 적게 되면 그때 넣는다.
///   이어 가는 갈래는 이어 받는 호출(`c.value = w.call`)을 `{sibling}` 보다 먼저 찾는다. `{sibling}` 을 먼저 두면 걸음마다 그 타입을 찾은 파일을 모두 읽는다.
///   그렇게 두 갈래에 넣은 판은 prometheus 에서 파일 하나를 고친 뒤의 갱신이 615ms 가 아니라 939ms 였다(`docs/engine-go.md` 12절).
///   이어 가는 갈래에서는 `{sibling}` 과 별칭 이름으로 적은 멤버(`{aliased}`)를 IN 하나로 묶는다. 되풀이하는 걸음은 걸음 한 줄마다 갈래에 적은 표를 모두 다시 열어, 아무것도 찾지 못하는 갈래도 값이 든다.
///   그 갈래를 거친 걸음은 표시(far)를 달고 끝까지 간다. 한 메서드를 두 파일이 적고 서로 다른 타입을 돌려주면 그 값의 멤버가 타입마다 하나씩 찾아지는데,
///   표시가 있는 호출이 정의 둘 이상에 닿으면 답에서 뺀다(`through_type`). 두 파일이 같은 타입을 돌려주면 걸음이 같은 타입에 서서 정의 하나에 닿는다.
/// - 끼워 넣은 조상(rank 가 `NESTED`)은 주인보다 한 겹 깊다. 그런 조상이 둘 이상인 타입에서 올라간 걸음은 표시(far 의 둘째 비트)를 단다(`{wide}`).
///   걸음은 조상마다 올라가 멤버를 모두 찾고, 그 가운데 깊이가 가장 얕은 하나는 `through_type` 이 `shallowest` 로 고른다.
///   표시가 있는 걸음이 찾은 속성으로 옮겨 서거나 찾은 멤버가 돌려준 값으로 이어 가면, 그 속성이나 멤버가 가장 얕은 것이라고 치고 간 것이다.
///   그렇게 친 것을 걸음에 적어 끝까지 싣는다(trail). 올라가기 시작한 타입, 찾은 이름, 찾은 타입, 멤버면 그 정의다(`{took}`, `{held}`). `through_type` 이 하나라도 틀린 걸음은 버린다.
///   함수 타입으로 적은 속성이 돌려준 값으로는 표시가 있는 걸음에서 이어 가지 않는다. 그 줄을 적는 언어에 끼워 넣은 조상이 없다.
///   이름을 읽지 못한 조상(적힌 타입이 '' 인 줄)으로는 올라가지 않는다. 올라가면 남은 길을 그 파일의 맨 바깥 이름으로 읽게 된다.
/// - 볼 호출은 `IN (표)` 가 아니라 그 표에서 출발해 고른다. `IN` 으로 쓰면 걸음 안에서 목록을 거듭 만들어 vscode 의 `dispose` 에 6초가 걸렸다.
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
        SELECT c.id, c.name, c.file, '', c.receiver, NULL, NULL, 0, '', {apart_of_file} FROM {calls} WHERE c.receiver IS NOT NULL AND c.target IS NULL AND c.lexical = 0
        UNION
        SELECT c.id, c.name, COALESCE(e.file, s.file), COALESCE(e.local, s.returns), c.field, NULL, NULL, 0, '', {apart_of_returns}
          FROM made m
          CROSS JOIN call c ON c.id = m.call
          CROSS JOIN symbol s ON s.id = m.symbol
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE s.returns IS NOT NULL AND c.target IS NULL
        UNION
        SELECT c.id, c.name, COALESCE(e.file, k.file), COALESCE(e.local, k.arg), c.field, NULL, NULL, 0, '', {apart_of_arg}
          FROM made m
          CROSS JOIN call c ON c.id = m.call
          CROSS JOIN symbol s ON s.id = m.symbol
          CROSS JOIN call k ON k.id = c.value
          LEFT JOIN import i ON i.file = k.file AND i.local = k.arg
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE {passing}s.passes = 1 AND k.arg IS NOT NULL AND c.target IS NULL
        UNION
        SELECT w.call, w.member, e.file, '', CASE instr(w.field, '.') WHEN 0 THEN e.local ELSE e.local || substr(w.field, instr(w.field, '.')) END, NULL, NULL, w.far, w.trail, {apart_of_module}
          FROM walk w
          JOIN import i ON i.file = w.file AND i.local = {first}
          JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.name = ''
        UNION
        SELECT w.call, w.member, i.def_file, '', substr(w.field, instr(w.field, '.') + 1), NULL, NULL, w.far, w.trail, {apart_of_whole}
          FROM walk w
          JOIN import i ON i.file = w.file AND i.local = {first} AND i.def_name = '*'
         WHERE w.name = '' AND instr(w.field, '.') > 0
        UNION
        SELECT w.call, w.member, COALESCE(e.file, t.file), COALESCE(e.local, t.type), CASE WHEN t.name = '' THEN w.field WHEN instr(w.field, '.') > 0 THEN substr(w.field, instr(w.field, '.') + 1) END, CASE WHEN t.name = '' THEN COALESCE(w.ofile, w.file) END, CASE WHEN t.name = '' THEN COALESCE(w.oname, w.name) END, CASE WHEN t.name = '' THEN w.far | {wide} ELSE w.far & 1 END, CASE WHEN t.name = '' THEN w.trail ELSE {held}0 || ';' END END, {apart_of_type}
          FROM walk w
          JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name IN ({first}, '') AND ((t.name = {first} AND t.type <> '') OR (t.name = '' AND t.type <> '' AND NOT CASE
                WHEN w.field IS NULL THEN EXISTS (SELECT 1 FROM symbol s WHERE s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding IN ('member', 'shared'))
                    OR EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = w.member){elsewhere}
                ELSE EXISTS (SELECT 1 FROM typed x WHERE x.file = w.file AND x.holder = w.name AND x.name = {first}) END))
          LEFT JOIN import i ON i.file = t.file AND i.local = t.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE (w.apart OR (t.name = '' AND {agreed}))
        UNION
        SELECT c.id, c.name, COALESCE(e.file, s.file), COALESCE(e.local, s.returns), c.field, NULL, NULL, w.far & 1, {took}s.id || ';' END, {apart_of_returns}
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding IN ('member', 'shared')
          CROSS JOIN call c ON c.value = w.call
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND w.apart AND s.returns IS NOT NULL AND c.target IS NULL{onward}
        UNION
        SELECT c.id, c.name, COALESCE(e.file, s.file), COALESCE(e.local, s.returns), c.field, NULL, NULL, 1, {took}s.id || ';' END, {apart_of_returns}
          FROM walk w
          CROSS JOIN call c ON c.value = w.call
          CROSS JOIN symbol s ON {packaged}s.id IN (SELECT s.id FROM (SELECT 1) {sibling} UNION ALL SELECT s.id FROM (SELECT 1) {aliased})
          LEFT JOIN import i ON i.file = s.file AND i.local = s.returns
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND w.apart AND s.returns IS NOT NULL AND c.target IS NULL{onward}
        UNION
        SELECT c.id, c.name, COALESCE(e.file, t.file), COALESCE(e.local, t.type), c.field, NULL, NULL, w.far, w.trail, {apart_of_type}
          FROM walk w
          CROSS JOIN typed t ON t.file = w.file AND t.holder = w.name AND t.name = w.member || '()'
          CROSS JOIN call c ON c.value = w.call
          LEFT JOIN import i ON i.file = t.file AND i.local = t.type
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND w.far < 2 AND w.apart AND c.target IS NULL{onward}
        UNION
        SELECT c.id, c.name, COALESCE(e.file, k.file), COALESCE(e.local, k.arg), c.field, NULL, NULL, w.far & 1, {took}s.id || ';' END, {apart_of_arg}
          FROM walk w
          CROSS JOIN symbol s ON s.file = w.file AND s.name = w.member AND s.container = w.name AND s.binding IN ('member', 'shared')
          CROSS JOIN call k ON k.id = w.call
          CROSS JOIN call c ON c.value = w.call
          LEFT JOIN import i ON i.file = k.file AND i.local = k.arg
          LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
         WHERE w.field IS NULL AND w.apart AND {passing}s.passes = 1 AND k.arg IS NOT NULL AND c.target IS NULL{onward}
    )
    SELECT c.id, s.id, f.path, c.line, k.container, k.name, c.name, d.path, s.name, s.line, s.end_line, c.lexical, c.file, s.file, w.ofile, w.oname, w.name, w.far, w.trail, c.arity, c.args
      FROM walk w
      -- 걸음에서 정의로, 그다음 호출로, 파일로 간다. 순서를 고정하지 않으면 정의 표나 호출 표 전체를 훑거나 파일마다 걸음을 다시 훑는다.
      -- Java calls static methods on instances too (inherited f(), x.f()). Among languages with package rows, only Java has static (Go has none).
      -- The walk does not stop at a static method. A same-named method above it has a different signature (javac rejects an equal one), so `inherited` sees an overload and does not link.
      CROSS JOIN symbol s ON s.file = w.file AND s.name = w.member AND s.container = w.name
            AND (s.binding IN ('member', 'shared') OR s.binding = 'static' AND EXISTS (SELECT 1 FROM export g WHERE g.file = s.file AND g.name = ''))
      CROSS JOIN call c ON c.id = w.call
      CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller
     WHERE w.field IS NULL AND w.apart{asked}
    UNION ALL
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

/// 걸음의 타입 (w.file, w.name) 의 멤버 가운데 그 타입을 정의한 파일 밖에 적힌 것. 같은 패키지의 다른 파일에 적은 메서드다.
/// 그 파일은 타입 이름을 패키지에서 찾으라는 줄(경로가 빈 import)을 적어 두었고, 그 줄이 타입을 정의한 파일을 가리킨다. 그 줄을 거슬러 그 파일의 멤버로 간다.
/// 다른 패키지에서 `p.T` 로 적은 줄은 주인의 이름(`T`)과 달라 걸리지 않는다. 경로가 빈 import 를 적지 않는 언어에서는 걸리는 줄이 없다.
/// 타입을 정의한 파일에 패키지 줄(이름이 빈 내보내는 이름)이 있을 때만 그 줄들을 읽는다. 경로가 빈 import 는 패키지 줄이 있는 파일만 가리킨다.
/// 이 조건이 없으면 그 타입을 가져온 줄을 걸음마다 모두 읽고서야 경로가 빈 줄이 없는 것을 안다. 한 클래스를 파일 4,311개가 가져온 vscode 에서 이 조건 없이 돌리면 처음 색인이 60초에서 666초가 됐다(이 갈래를 걸음의 세 자리에 넣은 판에서 잰 값이다).
/// 이 조건이 있으면 패키지 줄을 적지 않는 언어의 걸음은 그 줄 하나를 찾아보고 끝난다. 답을 고르는 자리에서는 그 값이 outline 과 vscode 의 처음 색인 시간에서 보이지 않았다(`docs/engine-go.md` 12절).
/// 되풀이하는 걸음에 갈래가 하나 늘면 달랐다. 아무것도 찾지 못하는 갈래도 걸음 한 줄마다 값이 들어, 반환 타입으로 이어 가는 갈래에 이것을 넣자 outline 의 처음 색인이 4.5% 길어졌다(걸음 38,460줄에 0.12초).
/// 그래서 패키지 줄이 하나도 없는 색인에서는 `{packaged}` 자리에 `0 AND` 를 적는다(`through_type`). 조건이 0 으로 시작하는 갈래는 걸음에서 값이 들지 않았다(`docs/engine-go.md` 13절).
/// 패키지 줄이 있는 색인에서는 그 값이 그대로 든다. 다른 언어의 파일이 섞인 저장소의 걸음도 같다.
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

/// 걸음의 타입 (w.file, w.name) 에 붙인 다른 이름(Go 의 별칭 `type A = T`)으로 가는 줄. 별칭을 적은 파일이 그 타입을 별칭 이름으로 가져온 줄이다(`extract.rs` 의 `package_facts`).
/// j 는 그 줄(`BRIDGE`)이고 x 는 그 별칭을 패키지에서 찾은 줄이다. 별칭을 적은 파일의 멤버는 SIBLING 이 j 로 찾으므로, 여기서는 그 밖의 파일이 별칭 이름으로 적은 멤버를 찾는다.
/// 이 줄들도 `index.rs` 의 `hosts` 와 `settle_some` 이 거슬러 넓힌다.
const RENAMED: &str = "CROSS JOIN export g ON {packaged}g.file = w.file AND g.name = ''
          CROSS JOIN bridge j ON j.def_file = w.file AND j.def_name = w.name
          CROSS JOIN import x ON x.def_file = j.file AND x.def_name = j.local AND x.spec = ''";

/// 별칭을 적은 파일이 가리키는 타입을 별칭 이름으로 가져온 줄. 경로가 비었고, 가져오는 이름과 그 파일 안에서 부르는 이름이 다르고 점이 없다.
/// 이름만 적은 줄은 둘이 같고, 다른 패키지의 이름을 적은 줄(`p.T`)은 점이 있다. 색인에 몇 줄 없다.
/// 걸음에서는 질의마다 한 번 모아 둔다(`{kept}` 가 MATERIALIZED). 모으지 않으면 별칭을 보는 자리마다 그 타입을 가져온 줄을 모두 읽고서야 이 줄이 없는 것을 안다.
const BRIDGE: &str = "bridge(file, local, def_file, def_name) AS {kept} (SELECT file, local, def_file, def_name FROM import WHERE spec = '' AND local <> name AND instr(local, '.') = 0)";

/// RENAMED 의 줄 x 가 가리키는 파일이 별칭 이름으로 적은 멤버 s 의 조건. `func (A) M()` 은 A 가 가리키는 타입의 메서드다. 별칭, 메서드, 타입이 저마다 다른 파일에 있을 수 있다.
/// SIBLING 을 넣은 자리마다 RENAMED 에 이 조건으로 멤버를 이어 같이 넣는다. 빠뜨리면 그 메서드를 두고 끼워 넣은 타입의 같은 이름 메서드로 잇는다.
const HELD: &str = "s.file = x.file AND s.name = w.member AND s.container = x.local AND s.binding = 'member'";

/// 별칭에 다시 붙인 별칭(`type B = A`)의 줄 x. B 를 적은 파일의 멤버는 HELD 가 찾지만, 그 밖의 파일이 B 로 적은 멤버까지는 따라가지 않는다.
/// 그래서 그런 별칭이 있는 타입에는 모르는 멤버가 있다고 본다. 조상으로 올라가지 않고, 깊이로 고르는 자리도 고르지 않는다.
const RENAMED_AGAIN: &str = "x.local <> x.name AND instr(x.local, '.') = 0";

/// 걸음은 타입을 (파일, 이름)으로 가리킨다. 한 파일에 이름이 같은 클래스가 둘 이상이고 그 가운데 하나라도 파일 맨 바깥의 것이 아니면
/// (함수 안에 정의한 클래스, 클래스 안의 클래스) 그 이름의 멤버와 적힌 타입이 어느 클래스의 것인지 가릴 수 없다. 그런 이름의 멤버와 속성은 읽지 않는다.
/// 맨 바깥에 같은 이름으로 여럿 적은 것은 한 타입으로 본다(TypeScript 의 선언 합치기).
/// 이 조건이 읽는 것도 `index.rs` 의 `shape` 가 지문에 넣는다.
// ponytail: 이름이 같은 클래스 가운데 호출한 자리에서 보이는 것을 고르지 않는다. 고르려면 타입을 (파일, 이름)이 아니라 정의 하나로 가리켜야 한다.
/// Java's enum, record and annotation types count too. An enum counts only in a file with a package row (Java), so TypeScript enums change nothing (`shape` reads the same).
const APART: &str = "NOT EXISTS (SELECT 1 FROM symbol a CROSS JOIN symbol b ON b.file = a.file AND b.name = a.name AND b.id <> a.id
                        AND (b.kind IN ('class', 'interface', 'record', 'annotation') OR b.kind = 'enum' AND EXISTS (SELECT 1 FROM export g WHERE g.file = b.file AND g.name = ''))
                      WHERE a.file = w.file AND a.name = w.name AND COALESCE(a.binding, '') <> 'module'
                        AND (a.kind IN ('class', 'interface', 'record', 'annotation') OR a.kind = 'enum' AND EXISTS (SELECT 1 FROM export g WHERE g.file = a.file AND g.name = '')))";

/// 그런 이름에서도 조상으로는 올라간다. 걸음은 그 이름의 어느 클래스도 찾는 멤버를 갖지 않을 때만 올라가므로, 클래스마다 조상이 같으면 답이 같다.
/// 같은 자리(rank)에 다른 조상이 적혀 있으면 클래스마다 조상이 다른 것이니 올라가지 않는다. 차례가 없는 언어(rank 0)는 조상이 하나일 때만 올라간다.
// ponytail: 조상을 적은 개수만 다른 클래스(A(X) 와 A(X, Y))는 가리지 못한다. X 에서 찾는 멤버는 답이 같고, Y 에만 있는 멤버를 A(X) 에서 부른 코드는 돌지 않는다.
const AGREED: &str = "NOT EXISTS (SELECT 1 FROM typed p CROSS JOIN typed q ON q.file = p.file AND q.holder = p.holder AND q.name = '' AND q.rank = p.rank AND q.type <> p.type
                       WHERE p.file = w.file AND p.holder = w.name AND p.name = '')";

/// 표시(far 의 둘째 비트)가 있는 걸음 w 가 선 타입에서 찾은 이름 `{name}` 을 가장 얕은 것이라고 치고 갈 때 trail 에 덧붙이는 글의 앞쪽. 뒤에 그 정의(속성이면 0)와 `;` 를 잇고 END 로 닫는다.
const TOOK: &str = "CASE WHEN w.far < 2 THEN w.trail ELSE w.trail || w.ofile || '|' || w.oname || '|' || {name} || '|' || w.file || '|' || w.name || '|' || ";

/// 걸음이 올라가는 조상 줄 t 가 끼워 넣은 조상이고, 그 주인이 다른 타입도 조상으로 적었으면 2 다(far 의 둘째 비트). 아니면 0 이다.
const WIDE: &str = "2 * (t.rank = {nested} AND EXISTS (SELECT 1 FROM typed y WHERE y.file = t.file AND y.holder = t.holder AND y.name = '' AND y.type <> t.type))";

/// 적힌 타입을 따라가 정해진 호출 하나: 호출, 이어진 정의, 호출을 감싼 정의의 (주인, 이름), `confirmed` 가 내는 꼴, 호출한 파일, 정의가 있는 파일.
type Typed = (i64, i64, Option<String>, Option<String>, Confirmed, i64, i64);

/// 볼 호출의 범위.
#[derive(Clone, Copy)]
enum Scope<'a> {
    Everything,
    /// 이 이름을 부른 호출과, 그 호출의 대상인 값을 낸 호출들.
    Named(&'a str),
    /// 임시 표 chunk 에 적힌 파일들의 호출. 대상인 값을 낸 호출은 같은 파일에 있으므로 파일 단위로 닫혀 있다.
    Chunk,
}

/// `Scope::Chunk` 가 호출을 고르는 표.
const CHUNK: &str = "temp.chunk q CROSS JOIN call c ON c.file = q.file";

/// 적힌 타입을 따라가 정해진 호출.
fn through_type(db: &Connection, scope: Scope) -> rusqlite::Result<Vec<Typed>> {
    // Every overload choice and class chain below reads this snapshot; types read by an earlier call may be stale.
    overload::forget();
    READ.with(|read| read.take());
    // 대상이 적히지 않은 호출(이름만으로 부른 호출 대부분)은 걸음의 출발점이 못 된다. 처음부터 빼 두지 않으면 출발점을 고르는 갈래마다 그 호출을 다시 읽는다.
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
    // ponytail: 패키지 줄이 없는 색인에서는 부를 때마다 내보내는 이름을 다 훑는다(vscode 에서 2ms). 걸리면 연결마다 한 번만 읽는다.
    // 그 줄만 든 색인(`WHERE name = ''`)을 두면 훑지 않지만, 둔 판은 outline 의 처음 색인이 1% 길었다.
    let packaged: bool = db.prepare_cached("SELECT EXISTS (SELECT 1 FROM export WHERE name = '')")?.query_row([], |row| row.get(0))?;
    // 첫 인자의 타입을 돌려주는 정의(passes)가 없는 색인에서는 그것을 읽는 두 갈래의 조건이 0 으로 시작한다(`{passing}`). 걸음에서 값이 들지 않는다.
    // 그 정의가 있는지는 정의를 다 훑어야 알아서 패키지 줄이 있는 색인에서만 본다. 다른 색인의 걸음은 전과 같다.
    // Java writes parameter types (`params`), and no other language does. Both answers come from one scan of the definitions.
    let (passing, java): (bool, bool) = match packaged {
        true => db.prepare_cached("SELECT COALESCE(max(passes = 1), 0), COALESCE(max(params IS NOT NULL), 0) FROM symbol")?.query_row([], |row| Ok((row.get(0)?, row.get(1)?)))?,
        false => (true, false),
    };
    // A chunk of files none of which is Java judges as an index without Java. Its calls cannot reach a Java file, so the Java-only parts of the walk below find nothing for them
    // (no gated static method in a file with a package row, `free` is set on Java calls only, and the trail's extra steps are read for Java callers only),
    // and `outward`, `holder_typed` and `imported_typed` keep Java callers only. vscode's two Java fixture files made every chunk judge as Java.
    let (java_files, many) = match scope {
        Scope::Chunk => (
            db.prepare_cached("SELECT f.path FROM temp.chunk q CROSS JOIN file f ON f.id = q.file")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?
                .iter()
                .any(|path| lang::of(path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java))),
            db.prepare_cached(&format!("SELECT count(*) > {GATHER} FROM {CHUNK}"))?.query_row([], |row| row.get(0))?,
        ),
        Scope::Everything => (true, true),
        Scope::Named(_) => (true, false),
    };
    let java = java && java_files;
    // With Java: a static method that a value came from (`X.f().g()`) passes the overload gate, as in THROUGH_HOLDER_ONLY.
    // Each step from a method's returned value is written into the trail (start, the call that made the value), so `through_type` can check that the method Java chooses there returns the type the walk went on from.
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
    let took = if java { took.replacen("THEN w.trail ELSE", "THEN w.trail || COALESCE(w.ofile, w.file) || '|' || COALESCE(w.oname, w.name) || '|' || w.call || ';' ELSE", 1) } else { took };
    let sibling = SIBLING.replace("{packaged}", if packaged { "" } else { "0 AND " });
    let (kept, siblings) = if packaged && many { (SIBLING_KEPT.to_string(), format!("{SIBLINGS}, ")) } else { (sibling.clone(), String::new()) };
    let renamed = RENAMED.replace("{packaged}", if packaged { "" } else { "0 AND " });
    let aliased = format!("{renamed}\n          CROSS JOIN symbol s ON {HELD}");
    // 조상으로 올라가기 전에 그 멤버가 타입을 정의한 파일 밖에 있는지도 본다. 패키지 줄이 없는 색인에서는 이 조건을 아예 적지 않는다. 걸음마다 드는 값이 없다.
    let elsewhere = if packaged { format!(" OR EXISTS (SELECT 1 FROM (SELECT 1) {kept}) OR EXISTS (SELECT 1 FROM (SELECT 1) {renamed} WHERE {RENAMED_AGAIN} OR EXISTS (SELECT 1 FROM symbol s WHERE {HELD}))") } else { String::new() };
    let (wide, held) = (WIDE.replace("{nested}", &NESTED.to_string()), TOOK.replace("{name}", "t.name"));
    // 걸음의 줄마다 그 줄의 타입에 APART 를 한 번 셈해 둔다(apart). 갈래마다 셈하면 걸음 한 줄마다 갈래 수만큼 든다.
    let apart_of = |file: &str, name: &str| APART.replace("w.file", file).replace("w.name", name);
    let sql = THROUGH_TYPE.replace("{bridge}", &format!("{siblings}{}", BRIDGE.replace("{kept}", "MATERIALIZED"))).replace("{held}", &held).replace("{elsewhere}", &elsewhere).replace("{need}", need).replace("{calls}", calls).replace("{first}", FIRST).replace("{onward}", onward).replace("{asked}", asked).replace("{sibling}", &kept).replace("{aliased}", &aliased).replace("{packaged}", if packaged { "" } else { "0 AND " }).replace("{passing}", if passing { "" } else { "0 AND " }).replace("{agreed}", AGREED).replace("{wide}", &wide).replace("{took}", &took).replace("{gated}", &gated).replace("{imported}", &imported)
        .replace("{apart_of_via}", &apart_of("COALESCE(e.file, c.file)", "COALESCE(e.local, c.via)"))
        .replace("{apart_of_file}", &apart_of("c.file", "''"))
        .replace("{apart_of_returns}", &apart_of("COALESCE(e.file, s.file)", "COALESCE(e.local, s.returns)"))
        .replace("{apart_of_arg}", &apart_of("COALESCE(e.file, k.file)", "COALESCE(e.local, k.arg)"))
        .replace("{apart_of_module}", &apart_of("e.file", "''"))
        .replace("{apart_of_whole}", &apart_of("i.def_file", "''"))
        .replace("{apart_of_type}", &apart_of("COALESCE(e.file, t.file)", "COALESCE(e.local, t.type)"));
    // (정해진 호출, 올라가기 시작한 클래스, 멤버를 찾은 클래스, 걸음의 표시(far), 가장 얕은 것이라고 치고 지나온 것들(trail))
    // 표시의 첫 비트는 타입을 정의한 파일 밖에서 찾은 멤버이거나 그런 멤버가 돌려준 값을 거친 것이고, 둘째 비트는 끼워 넣은 조상이 둘 이상인 타입에서 올라간 것이다.
    // The last items are the call's argument count (Java's overload gate in `inherited`) and argument types (`overload.rs`).
    type Climbed = (Typed, Option<(i64, String)>, String, i64, Option<String>, Option<usize>, Option<String>);
    let mut rows: Vec<Climbed> = db
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(name), |row| {
            let lines: (usize, usize) = (row.get(9)?, row.get(10)?);
            let confirmed = (row.get(2)?, row.get(3)?, row.get(6)?, row.get(11)?, row.get(7)?, row.get(8)?, Some(lines));
            let origin: Option<i64> = row.get(14)?;
            let typed = (row.get(0)?, row.get(1)?, row.get(4)?, row.get(5)?, confirmed, row.get(12)?, row.get(13)?);
            Ok((typed, origin.zip(row.get::<_, Option<String>>(15)?), row.get(16)?, row.get(17)?, row.get(18)?, row.get(19)?, row.get(20)?))
        })?
        .collect::<Result<_, _>>()?;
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
        // Each step the walk took from a method's returned value (`{took}`, oldest first): the method Java chooses for the call that made the value must return the type the next step started from.
        // Each step carries its call's argument types (file, line, types), for the choice below.
        let mut steps: Vec<(((i64, String), String, Option<usize>), Option<overload::Args>)> = Vec::new();
        let mut whole = true;
        for step in trail.iter().flat_map(|trail| trail.split_terminator(';')) {
            let [ofile, oname, call] = step.split('|').collect::<Vec<_>>()[..] else { continue };
            let (Ok(ofile), Ok(call)) = (ofile.parse(), call.parse::<i64>()) else {
                whole = false;
                continue;
            };
            let (name, given, file, line, types): (String, Option<usize>, i64, usize, Option<String>) = db
                .prepare_cached("SELECT name, arity, file, line, args FROM call WHERE id = ?1")?
                .query_row([call], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)))?;
            steps.push((((ofile, oname.to_string()), name, given), types.map(|types| overload::Args { file, line, types })));
        }
        let next: Vec<(i64, String)> = steps.iter().skip(1).map(|step| step.0.0.clone()).chain([start.clone()]).collect();
        let last = args.as_ref().map(|types| overload::Args { file: typed.5, line: typed.4.1, types: types.clone() });
        for ((key, call), then) in steps.into_iter().zip(next).chain([(((start, typed.4.5.clone(), *given), last), (0, String::new()))]) {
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
            whole &= if then.1.is_empty() { pick == typed.1 } else { returned(db, pick)?.contains(&then) };
        }
        kept.push(whole);
    }
    let mut kept = kept.into_iter();
    rows.retain(|_| kept.next().unwrap_or(false));
    // 끼워 넣은 조상이 둘 이상인 타입에서 올라가 찾은 멤버는 깊이가 가장 얕은 곳에 꼭 하나 있는 것만 남긴다. 지나오며 가장 얕다고 친 것(trail)이 하나라도 틀린 걸음도 버린다.
    // 고르는 것은 (올라가기 시작한 타입, 찾는 이름)마다 한 번이다.
    let mut nearest: HashMap<((i64, String), String), Option<((i64, String), Vec<i64>)>> = HashMap::new();
    let mut chosen = Vec::with_capacity(rows.len());
    for (typed, origin, _, far, trail, ..) in &rows {
        // (올라가기 시작한 타입, 찾은 이름, 찾은 타입(이 걸음이 찾은 멤버면 묻지 않는다), 멤버의 정의. 속성이면 0)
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
                [_, _, _] => {}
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
    // 한 클래스에서 올라가다 멤버를 둘 이상의 조상에서 찾은 호출은 조상의 차례에서 가장 앞선 것만 남긴다.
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
    let kept: Vec<&Climbed> = rows.iter().filter(|(typed, origin, class, ..)| origin.as_ref().and_then(|origin| first.get(&(typed.0, origin))).is_none_or(|&first| first == (typed.6, class.as_str()))).collect();
    // 타입을 정의한 파일 밖의 멤버(SIBLING)까지 쳐서 정의 둘 이상에 닿은 호출은 어느 쪽으로도 잇지 않는다. 한 메서드를 두 파일이 적었는데 빌드가 그 가운데 하나만 엮는 것을 색인이 가리지 못한 것이다.
    // 하나를 고르면 잘못된 연결이 된다. 그 호출은 미확정으로 남는다. 그런 멤버가 끼지 않은 호출은 전과 같다.
    // 그런 멤버가 돌려준 값으로 이어 간 걸음(far)이 닿은 정의도 그렇게 센다. 두 파일의 메서드가 서로 다른 타입을 돌려주면 그 값의 멤버는 타입마다 하나씩 찾아진다.
    let mut reached: HashMap<i64, (HashSet<i64>, bool)> = HashMap::new();
    for (typed, _, _, far, ..) in &kept {
        let known = reached.entry(typed.0).or_default();
        known.0.insert(typed.1);
        known.1 |= far & 1 != 0;
    }
    let mut settled: Vec<Typed> = kept.into_iter().filter(|(typed, ..)| !reached[&typed.0].1 || reached[&typed.0].0.len() == 1).map(|(typed, ..)| typed.clone()).collect();
    let linked: HashSet<i64> = settled.iter().map(|typed| typed.0).collect();
    if java_files {
        settled.extend(outward(db, scope, &linked)?);
        settled.extend(holder_typed(db, scope, &linked)?);
        settled.extend(imported_typed(db, scope)?);
    }
    Ok(settled)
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
    // A call no enclosing class answers may be a statically imported method, under the rule for free calls (`free` is unset when an enclosing class names ancestors).
    let imported = format!("SELECT DISTINCT s.id FROM {STATIC_IMPORTED} WHERE c.id = ?1 AND {}", STATIC_IMPORTED_ONLY.replace("c.free = 1 AND ", ""));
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
                let call = overload::Args { file, line, types: types.clone() };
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
                let defs: Vec<i64> = db.prepare_cached(&imported)?.query_map([call], |row| row.get(0))?.collect::<Result<_, _>>()?;
                if let [def] = defs[..] {
                    out.push(db.prepare_cached(TYPED)?.query_row(params![call, def], to_typed)?);
                }
                break;
            };
            at = up.clone();
        }
    }
    Ok(out)
}

/// Java bare calls to a statically imported name that STATIC_IMPORTED_ONLY left unlinked because several static methods of that name fit the argument count.
/// The argument types may choose one (`overload.rs`) among the static methods of that name in every type a static import of the name supplies (JLS 15.12.2.1),
/// under the same conditions as STATIC_IMPORTED_ONLY: every such import resolved to a type in the repository that has no superclass and is not an enum.
/// A chosen signature that two imported types both declare is not one method: no link.
fn imported_typed(db: &Connection, scope: Scope) -> rusqlite::Result<Vec<Typed>> {
    // As in `outward`.
    const TYPED: &str = "SELECT c.id, s.id, k.container, k.name, f.path, c.line, c.name, c.lexical, d.path, s.name, s.line, s.end_line, c.file, s.file
           FROM call c CROSS JOIN symbol s ON s.id = ?2 CROSS JOIN file f ON f.id = c.file CROSS JOIN file d ON d.id = s.file LEFT JOIN symbol k ON k.id = c.caller WHERE c.id = ?1";
    const SUPPLIERS: &str = "SELECT j.spec, j.target FROM import j WHERE j.file = ?1 AND j.spec LIKE 'static %' AND (j.name = ?2 OR j.name = '*')";
    const CLOSED: &str = "SELECT NOT EXISTS (SELECT 1 FROM typed t WHERE t.file = ?1 AND t.holder = ?2 AND t.name = '' AND t.rank = ?3)
           AND NOT EXISTS (SELECT 1 FROM symbol t WHERE t.file = ?1 AND t.name = ?2 AND t.kind = 'enum')";
    const STATICS: &str = "SELECT id, arity FROM symbol WHERE file = ?1 AND container = ?2 AND name = ?3 AND kind = 'method' AND binding IN ('static', 'shared')";
    let (calls, asked) = match scope {
        Scope::Named(_) => ("call c", " AND c.name = ?1"),
        Scope::Everything => ("call c", ""),
        Scope::Chunk => (CHUNK, ""),
    };
    let sql = format!(
        "SELECT c.id, c.file, f.path, c.line, c.name, c.arity, c.args FROM {calls} CROSS JOIN file f ON f.id = c.file
          WHERE c.lexical = 1 AND c.free = 1 AND c.target IS NULL AND c.args IS NOT NULL{asked}
            AND EXISTS (SELECT 1 FROM import j WHERE j.file = c.file AND j.spec LIKE 'static %' AND (j.name = c.name OR j.name = '*'))"
    );
    let name = match scope {
        Scope::Named(name) => Some(name),
        _ => None,
    };
    type Row = (i64, i64, String, usize, String, Option<usize>, String);
    let rows: Vec<Row> = db
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(name), |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?, row.get(6)?)))?
        .collect::<Result<_, _>>()?;
    let mut out = Vec::new();
    'calls: for (call, file, path, line, member, given, types) in rows {
        if !lang::of(&path).is_some_and(|lang| matches!(lang.resolver, lang::Resolver::Java)) {
            continue;
        }
        let suppliers: Vec<(String, Option<i64>)> = db.prepare_cached(SUPPLIERS)?.query_map(params![file, member], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
        let mut ids: Vec<i64> = Vec::new();
        for (spec, target) in suppliers {
            // static a.b.C.m or static a.b.C.*: the holder is C.
            let holder = spec.rsplit('.').nth(1).map(str::to_string);
            let (Some(target), Some(holder)) = (target, holder) else { continue 'calls };
            if !db.prepare_cached(CLOSED)?.query_row(params![target, holder, SUPERCLASS], |row| row.get::<_, bool>(0))? {
                continue 'calls;
            }
            let statics: Vec<(i64, Option<i64>)> = db.prepare_cached(STATICS)?.query_map(params![target, holder, member], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
            ids.extend(statics.into_iter().filter(|&(_, arity)| fits(arity, given)).map(|(id, _)| id));
        }
        ids.sort();
        ids.dedup();
        // One method that fits is STATIC_IMPORTED_ONLY's.
        if ids.len() < 2 {
            continue;
        }
        let args = overload::Args { file, line, types };
        let Some(chosen) = overload::choose(db, &args, &ids, &[])? else { continue };
        let mut picked = Vec::new();
        for &id in &ids {
            let params: Option<String> = db.prepare_cached("SELECT params FROM symbol WHERE id = ?1")?.query_row([id], |row| row.get(0))?;
            if params.as_deref() == Some(chosen.as_str()) {
                picked.push(id);
            }
        }
        let [def] = picked[..] else { continue };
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
    let sql = format!(
        "SELECT DISTINCT c.id, c.file, f.path, c.line, e.file, e.local, c.name, c.arity, c.args FROM {calls} CROSS JOIN file f ON f.id = c.file
           CROSS JOIN import i ON i.file = c.file AND i.local = c.receiver
           CROSS JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
          WHERE c.lexical = 0 AND c.target IS NULL AND c.args IS NOT NULL{asked}
            AND EXISTS (SELECT 1 FROM symbol s WHERE s.file = e.file AND s.container = e.local AND s.name = c.name AND s.binding IN ('static', 'shared')) AND NOT {RECEIVER_SETTLED}"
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
        let args = overload::Args { file, line, types };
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

/// 타입 `origin` 에서 끼워 넣은 조상을 올라가며 찾은 이름 `member` 가 가리키는 것: 그것을 가진 타입과, 메서드면 그 정의들(속성이면 비어 있다). 가리키는 것이 없으면 None 이다.
/// Go 의 선택 식 규칙이다. 깊이가 가장 얕은 곳의 것이 그 이름이고, 그 깊이에 둘 이상 있으면 어느 것도 아니다. 깊이는 끼워 넣은 조상(rank 가 `NESTED`)을 거친 수다.
/// - 그 밖의 조상(인터페이스에 끼워 넣은 인터페이스, 변수에 적힌 타입)은 같은 깊이다. 그렇게 이어진 타입들은 한 덩어리로 센다. 인터페이스의 메서드는 끼워 넣은 인터페이스의 것까지 그 인터페이스의 메서드다.
///   덩어리 안의 두 타입이 그 이름을 가졌으면 고르지 않는다. 인터페이스에 바로 적은 메서드는 끼워 넣은 인터페이스를 보지 않고 그것이다.
/// - 같은 이름의 필드도 그 깊이의 하나다. 그때 그 이름은 메서드가 아니라 필드를 가리킨다.
/// - 읽지 못한 타입이 그 깊이나 더 얕은 곳에 있으면 어느 것도 아니다. 그 타입이 그 이름을 가졌는지 모른다.
///   저장소 밖의 타입, 한 파일로 찾지 못한 이름, 구조체도 인터페이스도 아닌 타입에 이름을 붙인 것(이름을 읽지 못한 조상을 적은 타입)이다.
///   같은 깊이의 읽지 못한 타입은 엮이는 코드라면 그 이름을 갖지 않는다(가졌으면 둘이 되어 엮이지 않는다). 고치는 중인 코드는 엮이지 않을 수 있어 같이 막는다.
/// - 한 깊이에서 두 길로 닿은 타입의 것도 둘로 센다. 더 얕은 깊이에서 이미 본 타입은 다시 보지 않는다. 서로 끼워 넣은 타입에서도 그래서 끝난다.
///
/// 걸음과 같은 줄을 같은 조건으로 읽는다. 멤버는 그 타입을 정의한 파일과 같은 패키지의 다른 파일(`sibling`)에서 찾고, 조상의 이름은 적힌 파일에서 푼다.
/// 다른 파일에서 읽는 줄은 모두 `index.rs` 의 `shape` 에 든 것이다(멤버, 적힌 타입, 내보내는 이름).
fn shallowest(db: &Connection, origin: &(i64, String), member: &str, sibling: &str, aliased: &str, renamed: &str) -> rusqlite::Result<Option<((i64, String), Vec<i64>)>> {
    // 별칭에 다시 붙인 별칭이 있는 타입은 0 을 낸다. 그 타입에 모르는 멤버가 있다는 뜻이다(`RENAMED_AGAIN`).
    // 여기서는 별칭 줄을 모아 두지 않는다. 타입 하나를 볼 때마다 따로 묻는다.
    let bridge = BRIDGE.replace("{kept}", "NOT MATERIALIZED");
    let own = format!(
        "WITH {bridge} SELECT s.id FROM symbol s WHERE s.file = ?1 AND s.name = ?3 AND s.container = ?2 AND s.binding IN ('member', 'shared')
         UNION SELECT s.id FROM (SELECT ?1 AS file, ?2 AS name, ?3 AS member) w {sibling}
         UNION SELECT s.id FROM (SELECT ?1 AS file, ?2 AS name, ?3 AS member) w {aliased}
         UNION SELECT 0 FROM (SELECT ?1 AS file, ?2 AS name) w {renamed} WHERE {RENAMED_AGAIN}"
    );
    const FIELD: &str = "SELECT EXISTS (SELECT 1 FROM typed x WHERE x.file = ?1 AND x.holder = ?2 AND x.name = ?3)";
    // 조상 줄마다: 그 줄, 끼워 넣은 것인가, 조상의 타입, 그 타입을 읽었는가. 가져온 이름이 아니면 그 파일의 맨 바깥 정의일 때 읽은 것이다.
    const ABOVE: &str = "SELECT t.rowid, t.rank = ?3, COALESCE(e.file, t.file), COALESCE(e.local, t.type),
                e.file IS NOT NULL OR (i.file IS NULL AND EXISTS (SELECT 1 FROM symbol d WHERE d.file = t.file AND d.name = t.type AND d.binding = 'module'))
           FROM typed t
           LEFT JOIN import i ON i.file = t.file AND i.local = t.type
           LEFT JOIN export e ON e.file = i.def_file AND e.name = i.def_name AND e.from_name IS NULL AND e.local IS NOT NULL
          WHERE t.file = ?1 AND t.holder = ?2 AND t.name = ''";
    // level: 이 깊이에 선 타입과, 그 타입에 두 길로 닿았는가. unread: 이 깊이나 더 얕은 곳에 읽지 못한 타입이 있는가.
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
                    // 이름 하나가 두 곳으로 풀렸으면 읽지 못한 것이다.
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
fn inherited(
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

/// 클래스 `class` 에서 멤버를 찾는 차례: 자기, 그다음 조상들. Python 이 쓰는 차례(C3 선형화)다.
/// 조상을 적은 차례가 뜻이 없는 언어의 클래스거나(rank 0) 차례를 정할 수 없으면 None 이다. 그때는 고르지 않는다.
/// 조상의 이름은 적힌 파일에서 푼다. 그 파일이 가져온 이름이면 정의한 파일의 것이다.
fn linear(db: &Connection, class: &(i64, String), above: &mut Vec<(i64, String)>) -> rusqlite::Result<Option<Vec<(i64, String)>>> {
    // 자기를 조상으로 적은 클래스는 차례가 없다.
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
    // 남은 줄들의 머리 가운데 다른 줄의 꼬리에 없는 첫 머리를 차례로 뽑는다.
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

/// 대상을 거쳐 불렀는데 대상이 무엇인지 정하지 못한 호출(`a.name()`)의 조건. 적힌 타입을 따라가 정해진 호출은 여기서 빼지 않았다.
const LOOSE: &str = "c.lexical = 0 AND c.target IS NULL";

/// 임시 표 chunk 에 적힌 파일들의 호출을 가린다. 돌려주는 줄은 (부른 이름, 호출한 파일, 호출, 확정된 정의의 파일) 이고 미확정이면 정의의 파일이 없다.
/// `find` 가 그 자리에서 가릴 때와 같은 조건이고, 같은 줄과 감싼 정의에서 같은 이름을 부른 호출은 하나만 남긴다.
pub(crate) fn judge(db: &Connection) -> rusqlite::Result<Vec<(String, i64, i64, Option<i64>)>> {
    // (부른 이름, 호출한 파일, 정의의 파일, 줄, 감싼 정의의 주인과 이름) 마다 가장 앞선 호출.
    let mut first: BTreeMap<(String, i64, Option<i64>, usize, Option<String>, Option<String>), i64> = BTreeMap::new();
    let mut settled: HashSet<i64> = HashSet::new();
    for (call, _, container, within, (_, line, name, ..), file, def) in through_type(db, Scope::Chunk)? {
        settled.insert(call);
        first.entry((name, file, Some(def), line, container, within)).and_modify(|kept| *kept = call.min(*kept)).or_insert(call);
    }
    let mut loose = db.prepare_cached(&format!(
        "SELECT c.id, c.name, c.file, c.line, k.container, k.name FROM {CHUNK} LEFT JOIN symbol k ON k.id = c.caller WHERE {LOOSE} AND NOT {RECEIVER_SETTLED}"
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

/// 호출하는 곳 하나: 호출한 파일, 줄, 감싼 정의의 (주인, 이름).
type Caller = (String, usize, Option<String>, Option<String>);
/// 한 파일 안에서 호출하는 곳 하나: 줄, 감싼 정의의 (주인, 이름).
type Spot = (usize, Option<String>, Option<String>);

/// 파일 하나에서 호출하는 곳. 질의하며 찾은 것과 색인할 때 가려 둔 것을 합친 것이다.
#[derive(Default)]
struct Group {
    found: BTreeSet<Spot>,
    /// 가려 둔 줄이 있는 파일과 그 줄 수. 줄은 낼 때 읽는다.
    kept: Option<(i64, usize)>,
    /// 둘을 합치고 겹치는 것을 뺀 수. `seal` 이 센다.
    count: usize,
}

/// 호출하는 곳의 목록. 경로 순서이고 파일 안에서는 줄, 감싼 정의 순서다.
#[derive(Default)]
struct Listing(BTreeMap<String, Group>);

impl Listing {
    fn add(&mut self, (path, line, container, name): Caller) {
        self.0.entry(path).or_default().found.insert((line, container, name));
    }

    fn keep(&mut self, path: String, file: i64, count: usize) {
        self.0.entry(path).or_default().kept = Some((file, count));
    }

    /// 파일마다 몇 곳인지 세고 전체 수를 돌려준다. 찾은 것과 가려 둔 것이 한 파일에 같이 있을 때만 가려 둔 줄을 읽어 합친다.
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

    /// 목록의 [from, to) 자리에 있는 것.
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
    /// 찾을 이름. `주인.이름` 으로 적을 수 있다. 없으면 `file` 의 정의 목록을 준다.
    pub name: Option<String>,
    /// 같은 이름이 여러 파일에 있을 때 하나를 고르는 저장소 기준 경로. 갈래의 이어받기 표식은 이것과 함께 보낸다.
    pub file: Option<String>,
    pub limit: usize,
    pub cursor: Option<String>,
    /// 정의의 소스를 낸다.
    pub source: bool,
    /// 호출하는 곳마다 그 줄의 소스를 낸다.
    pub snippets: bool,
}

/// 아직 그래프에 반영하지 못한 변경.
#[derive(Default, Clone)]
pub struct Pending {
    /// 처음 색인이나 서버를 띄운 직후의 전체 점검이 끝나지 않았다.
    pub all: bool,
    /// 파일마다 아직 반영하지 못한 알림의 수.
    pub files: BTreeMap<String, usize>,
}

/// 체크아웃된 커밋. git 저장소가 아니거나 커밋이 없으면 "none".
/// 질의마다 불리므로 `.git` 을 직접 읽는다. 읽지 못한 꼴이면 git 에 묻는다. git 을 띄우는 데는 질의 하나보다 긴 시간이 든다.
pub fn head(root: &Path) -> String {
    // GIT_DIR 로 저장소를 따로 가리켰으면 폴더에서 찾은 것이 답이 아니다.
    if std::env::var_os("GIT_DIR").is_some() {
        return ask_git(root);
    }
    let Some(dot) = root.ancestors().map(|dir| dir.join(".git")).find(|dot| dot.exists()) else { return "none".to_string() };
    read_head(&dot).unwrap_or_else(|| ask_git(root))
}

/// `.git` 에서 체크아웃된 커밋을 읽는다. 참조를 다른 꼴로 둔 저장소(reftable)거나 커밋이 없으면 None 이다.
fn read_head(dot: &Path) -> Option<String> {
    let hash = |text: &str| Some(text.trim()).filter(|hash| matches!(hash.len(), 40 | 64) && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).map(str::to_string);
    // worktree 와 서브모듈에서는 .git 이 실제 폴더를 적은 파일이다.
    let dir = match fs::read_to_string(dot) {
        Ok(text) => dot.parent()?.join(text.strip_prefix("gitdir:")?.trim()),
        Err(_) => dot.to_path_buf(),
    };
    let head = fs::read_to_string(dir.join("HEAD")).ok()?;
    let Some(name) = head.trim().strip_prefix("ref: ") else { return hash(&head) };
    // 브랜치는 worktree 마다 따로 있는 폴더가 아니라 함께 쓰는 폴더에 있다.
    let common = fs::read_to_string(dir.join("commondir")).map_or_else(|_| dir.clone(), |text| dir.join(text.trim()));
    if let Some(text) = [&dir, &common].iter().find_map(|dir| fs::read_to_string(dir.join(name)).ok()) {
        return hash(&text);
    }
    // 낱개 파일이 없으면 묶어 둔 참조에 있다. 줄은 "해시 이름" 이다.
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

/// 색인한 뒤로 바뀌지 않은 파일의 내용. 바뀌었거나 글로 읽지 못하면 None 이다.
fn unchanged(root: &Path, path: &str, hash: i64) -> Option<String> {
    let bytes = fs::read(root.join(path)).ok()?;
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    String::from_utf8(bytes).ok().filter(|_| hasher.finish() as i64 == hash)
}

/// 호출한 줄의 소스. 앞뒤 공백을 떼고, 길면 잘랐다고 표시한다.
fn clip(line: &str) -> String {
    let line = line.trim();
    match line.char_indices().nth(SNIPPET) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

/// 정의의 소스 한 줄. 들여쓰기는 그대로 두고, 길면 잘라 낸 글자 수를 적는다. 줄 수 한도만으로는 한 줄이 수만 자인 파일의 답을 묶지 못한다.
fn cut(line: &str) -> String {
    match line.char_indices().nth(SOURCE_LINE) {
        Some((cut, _)) => format!("{}…[+{} chars]", &line[..cut], line[cut..].chars().count()),
        None => line.to_string(),
    }
}

/// 이 worktree 의 그래프가 아직 없다는 거절. 그래프의 표는 읽지 않은 답이다.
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

/// 공통 머리말과, 목록이나 갈래가 쓸 머리말 및 이어받기 자리(reserved)를 뺀 한도.
fn reply_room(answer: &Value, limit: usize, reserved: usize) -> usize {
    limit.max(MIN_REPLY_LINES) - 1 - usize::from(answer.get("refreshing").is_some()) - usize::from(answer.get("build_profile").is_some()) - reserved
}

/// 질의에 답한다. `between` 은 시점을 확인한 뒤 페이지를 읽기 전에 불린다. 시험이 그 사이에 갱신을 끼워 넣는 데 쓴다.
pub fn find(db: &Connection, root: &Path, request: &Request, pending: &Pending, between: impl FnOnce()) -> rusqlite::Result<Value> {
    let commit = head(root);
    // 여기서부터 읽는 것은 모두 한 시점의 내용이다. 그 뒤에 끝난 갱신은 이 읽기에 보이지 않는다.
    let (tx, index) = match view(db, root)? {
        View::Mine(tx) => {
            let index = fingerprint(&tx)?;
            (Some(tx), index)
        }
        View::Foreign(index) => (None, index),
    };
    // 그래프 시점은 worktree, 체크아웃된 커밋, 색인 상태의 지문이다. 지문의 앞부분은 이 worktree 의 색인을 만들 때 정한 값이다.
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
    // 다른 폴더의 파일로 맞춘 그래프(옮겨 온 색인, 폴더째 옮긴 worktree)는 이 worktree 의 내용이 아니다. 그것으로 답하지 않는다.
    let Some(tx) = tx else { return Ok(not_ready(answer)) };
    // 처음 색인이 아직 커밋되지 않았다. 그때 "없다"고 하면 틀린 답이다. 에이전트에게는 옮겨 온 그래프를 맞추는 중과 같은 상태다.
    if pending.all && !tx.query_row("SELECT EXISTS (SELECT 1 FROM file)", [], |row| row.get::<_, bool>(0))? {
        return Ok(not_ready(answer));
    }

    let (mut offset, mut source, mut snippets) = (0, request.source, request.snippets);
    if let Some(cursor) = &request.cursor {
        // 표식은 "자리:무엇을 냈나:질의.시점" 이다. 무엇을 낼지는 첫 페이지가 정한 대로 간다.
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
    // 목록의 `shown` 자리까지 냈다. 남은 것이 있으면 생략했다고 밝히고 이어받기 표식을 준다.
    let rest = |answer: &mut Value, shown: usize, total: usize, file: Option<&str>| {
        if shown < total {
            let key = query_key(request.name.as_deref(), file);
            answer["omitted"] = json!(total - shown);
            answer["cursor"] = json!(format!("{shown}:{}:{key:016x}.{now}", u8::from(source) + 2 * u8::from(snippets)));
        }
    };

    let Some(asked) = &request.name else {
        // 이름 없이 물었으면 그 파일의 정의 목록이다.
        let path = request.file.as_deref().unwrap_or_default();
        let total: Option<usize> = tx
            .prepare_cached("SELECT (SELECT COUNT(*) FROM symbol s WHERE s.file = f.id) FROM file f WHERE f.path = ?1")?
            .query_row([path], |row| row.get(0))
            .optional()?;
        // 색인에 없는 파일에는 빌드 조건을 적지 않는다. 그 조건으로 가른 것이 없다.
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
    // `주인.이름` 으로 물었으면 그 주인의 정의만 찾는다.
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
    // 빌드 하나로 가른 언어의 정의를 찾았으면 그 조건을 적는다. 다른 언어의 갈래와 섞인 답에는 어느 파일의 조건인지도 적는다.
    // ponytail: 빌드 조건을 적는 언어는 Go 하나다. 둘이 되면 언어마다 한 줄씩 적는다. 정의 목록만 주는 답(파일이 많을 때)에는 파일을 적지 않는다.
    let built: Vec<&str> = files.iter().copied().filter(|file| build_profile(file).is_some()).collect();
    if let Some(profile) = built.first().and_then(|file| build_profile(file)) {
        let mixed = built.len() < files.len() && files.len() <= SEVERAL;
        answer["build_profile"] = if mixed { json!(format!("{profile} for {}", built.join(", "))) } else { json!(profile) };
    }
    if files.is_empty() {
        let limit = limit.min(reply_room(&answer, limit, 3));
        let (total, page) = similar(&tx, name, limit, offset)?;
        answer["name"] = json!(asked);
        // 파일을 골라 물었으면 그 파일에 없다는 답이다. 비슷한 이름은 다른 파일에서도 찾는다.
        if let Some(file) = &request.file {
            answer["file"] = json!(file);
        }
        answer["message"] = json!("No definition with this name in the indexed files.");
        answer["similar"] = json!(page);
        answer["total"] = json!({ "similar": total });
        rest(&mut answer, offset + page.len(), total, request.file.as_deref());
        return Ok(answer);
    }
    if files.len() > SEVERAL {
        // 같은 이름이 많은 파일에 있다. 정의 목록만 주고 고르게 한다.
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
        // 몇 파일에만 있으면 다시 묻게 하지 않고 파일마다 한 갈래씩 답한다. 한도는 갈래들이 나눠 쓰고, 앞 갈래가 쓰지 않은 줄은 뒤 갈래로 넘어간다.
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
            // 갈래의 표식은 그 파일을 골라 물은 답의 자리다. `file` 과 함께 보내면 거기서 이어진다.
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

/// 이름이 같은 정의 하나: 정의, 파일, 경로, 종류, 주인, 묶인 자리, 첫 줄, 끝 줄, 파일의 해시.
type Found = (i64, i64, String, String, Option<String>, Option<String>, usize, usize, i64);

fn describe((_, _, path, kind, container, _, line, end_line, _): &Found) -> Value {
    json!({ "file": path, "line": line, "end_line": end_line, "kind": kind, "in": container })
}

/// 한 파일의 답에 실을 것. 정의, 소스와 호출을 이어 놓은 목록에서 `offset` 부터 최대 `limit` 항목이다.
struct Window {
    source: bool,
    snippets: bool,
    offset: usize,
    limit: usize,
    /// 머리말, 파일 경로, 후보, 표식을 포함한 이 갈래의 줄 수.
    lines: usize,
    /// 미확정 앞에서 멈춘다. 미확정은 정의가 아니라 이름에 딸린 것이라, 파일마다 나눠 답할 때 실으면 갈래마다 되풀이된다.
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
    /// 이어 붙인 목록의 한 구간에서 이번 페이지에 실을 범위를 고른다.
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
    /// 이 갈래가 쓴 줄의 상한. 다음 갈래에 남은 한도를 줄 때 쓴다.
    lines: usize,
}

/// 한 파일에 있는 정의들(`found`)의 답을 `answer` 에 적는다: 정의, 소스, 호출하는 곳, 수. `named` 는 그 이름의 정의 전부다.
// ponytail: 파일마다 나눠 답할 때 이름에 딸린 것(미확정의 수와 후보, 가려 두지 않은 호출 가리기)을 갈래마다 다시 구한다. 가려 두지 않은 그래프에서 답이 느리면 한 번만 구해 갈래에 넘긴다.
fn one_file(tx: &Connection, root: &Path, name: &str, named: &[Found], found: &[&Found], window: Window, answer: &mut Value) -> rusqlite::Result<PageEnd> {
    let Window { source, snippets, offset, limit, lines: line_limit, skip_unconfirmed } = window;
    let (file_id, path, hash) = (found[0].1, found[0].2.clone(), found[0].8);
    let ids: Vec<i64> = found.iter().map(|row| row.0).collect();
    let exported = found.iter().any(|row| row.5.as_deref() == Some("module"));

    // 호출하는 곳. 확정을 먼저, 그다음 미확정. 각각 경로와 줄 순서다.
    let (mut confirmed, mut unconfirmed) = (Listing::default(), Listing::default());
    let caller = |row: &rusqlite::Row| -> rusqlite::Result<Caller> { Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)) };
    const SHOWN: &str = "SELECT f.path, c.line, k.container, k.name";
    const PLACE: &str = "JOIN file f ON f.id = c.file LEFT JOIN symbol k ON k.id = c.caller";
    // 같은 파일 안에서 이어진 호출. 이름만으로 부른 호출은 범위 규칙으로, 대상을 거친 호출은 대상의 멤버로 이어졌다.
    // 다른 파일이 가져온 클래스나 객체를 거쳐 이 멤버를 부른 호출(`C.name()`)도 정의마다 찾는다.
    let mut same_file = tx.prepare_cached(&format!("{SHOWN} FROM call c {PLACE} WHERE c.target = ?1"))?;
    let mut through_holder = tx.prepare_cached(&format!("{SHOWN} FROM {THROUGH_HOLDER} {PLACE} WHERE s.id = ?1 AND {THROUGH_HOLDER_ONLY}"))?;
    let mut nested = tx.prepare_cached(&format!("{SHOWN} FROM {MEMBER_TYPE} {PLACE} WHERE s.id = ?1 AND {MEMBER_TYPE_ONLY}"))?;
    let mut static_imported = tx.prepare_cached(&format!("{SHOWN} FROM {STATIC_IMPORTED} {PLACE} WHERE s.id = ?1 AND {STATIC_IMPORTED_ONLY}"))?;
    for id in &ids {
        for statement in [&mut same_file, &mut through_holder, &mut nested, &mut static_imported] {
            let mut rows = statement.query([id])?;
            while let Some(row) = rows.next()? {
                confirmed.add(caller(row)?);
            }
        }
    }
    // 다른 파일이 이 이름을 가져와 이름만으로 부른 호출과, 이 파일을 통째로 가져와 그 이름을 거쳐 부른 호출(`ns.name()`).
    if exported {
        for (joined, only) in [(IMPORTED, IMPORTED_ONLY), (THROUGH_MODULE, THROUGH_MODULE_ONLY)] {
            let mut imported = tx.prepare_cached(&format!("{SHOWN} FROM {joined} {PLACE} WHERE e.file = ?1 AND e.local = ?2 AND {only}"))?;
            let mut rows = imported.query(params![file_id, name])?;
            while let Some(row) = rows.next()? {
                confirmed.add(caller(row)?);
            }
        }
    }
    // 대상을 거쳐 부른 호출. 적힌 타입을 따라가 이 정의의 멤버로 이어졌으면 확정이고, 다른 정의로 이어졌으면 이 정의의 호출이 아니다.
    // 어디로도 정하지 못한 호출(`a.name()`)은 미확정이다. 타입 없이는 어느 정의인지 알 수 없다.
    // 색인할 때 가려 둔 것이 지금 그래프의 것이면 그것을 읽고, 다시 가릴 파일이 남아 있으면 여기서 가린다. 답은 같다.
    // 가려 둔 미확정은 수만 세어 두고 이번 페이지에 드는 파일만 읽는다. 흔한 이름은 미확정이 수천 파일에 있다.
    // 가려 둔 확정은 정의가 있는 파일까지만 적혀 있다. 주인으로 그 파일의 정의 가운데 일부만 골랐으면 그것으로는 나눌 수 없어 여기서 가린다.
    let whole = named.iter().filter(|row| row.1 == file_id).count() == found.len();
    let kept: Option<usize> = match whole && tx.prepare_cached("SELECT NOT EXISTS (SELECT 1 FROM stale)")?.query_row([], |row| row.get(0))? {
        true => Some(tx.prepare_cached("SELECT COALESCE(SUM(n), 0) FROM loose_file WHERE name = ?1")?.query_row([name], |row| row.get(0))?),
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
        let mut loose = tx.prepare_cached(&format!("{SHOWN}, c.id FROM call c {PLACE} WHERE c.name = ?1 AND {LOOSE} AND NOT {RECEIVER_SETTLED}"))?;
        let mut rows = loose.query([name])?;
        while let Some(row) = rows.next()? {
            if !settled.contains(&row.get(4)?) {
                unconfirmed.add(caller(row)?);
            }
        }
    }
    // 가려 둔 줄은 내야 할 때만 읽는다. 확정은 여기서 찾은 것과 같은 파일에 있으면 겹치는 것을 빼려고 먼저 읽는다.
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

    // 처음 확정 호출 한 곳을 먼저 페이지에 넣는다. 동명 정의가 여럿이면 첫 소스 줄도 정의 목록보다 먼저 자리를 받는다.
    // 동명 정의가 여럿이면 정의 줄도 목록의 일부다. 정의가 하나면 매 페이지에 그 위치를 머리말로 쓴다.
    // 이어받는 자리는 색인한 내용으로 정한다. 파일이 바뀌어 소스를 못 읽어도 자리는 그대로다.
    let source_lines: usize = found.iter().map(|row| row.7 - row.6 + 1).sum();
    let lead = if source { source_lines } else { 0 };
    let definitions = if found.len() > 1 { found.len() } else { 0 };
    let total = definitions + lead + callers_confirmed + callers_unconfirmed;
    let last = if skip_unconfirmed { total - callers_unconfirmed } else { total };
    let start = offset.min(last);
    // 정의의 위치(또는 정의 목록 요약), 호출 수, 이어받기 표식에 한 줄씩 둔다.
    let mut pagination = Page { skip: start, limit, lines: line_limit - 3, shown: 0, full: false };
    let priority = usize::from(callers_confirmed > 0);
    // 네 갈래에 줄을 나누면 한 줄만 남을 수 있다. 그 줄에 호출 위치와 경로를 함께 적는다.
    let inline_first = skip_unconfirmed && pagination.lines == 1 && priority > 0;
    let priority_page = pagination.take(priority, if inline_first { 1 } else { 2 }, 0);
    let opening = if definitions > 0 { lead.min(1) } else { 0 };
    let first_source = pagination.take(opening, 1, 0);
    let definitions_page = pagination.take(definitions, 1, 0);
    let rest_source = pagination.take(lead - opening, 1, 0);
    let source_start = if first_source.is_empty() { opening + rest_source.start } else { 0 };
    let source_page = source_start..opening + rest_source.end;
    // 호출하는 곳은 호출한 줄 한 줄과, 파일이 달라졌을 때 경로 한 줄을 쓴다.
    let confirmed_page = pagination.take(callers_confirmed - priority, 2, 0);
    let first = if priority_page.is_empty() { priority + confirmed_page.start } else { priority_page.start };
    let past = first + priority_page.len() + confirmed_page.len();

    let (candidate_count, mut listed) = if callers_unconfirmed > 0 { candidates(tx, name)? } else { (0, Vec::new()) };
    // 미확정 한 곳은 설명, 후보, 파일 경로, 호출에 적어도 네 줄이 필요하다. 후보를 실을 수 없으면 이어받는다.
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
    // 이번 답에서 읽은 파일의 내용. 색인한 뒤에 바뀐 파일은 None 이다. 그 내용을 지금 시점의 것처럼 보여 주지 않는다.
    let mut texts: HashMap<String, Option<String>> = HashMap::new();
    if !source_page.is_empty() {
        let text = unchanged(root, &path, hash);
        let lines: Option<Vec<&str>> = text.as_ref().map(|text| text.lines().collect());
        let mut chunks = Vec::new();
        // 정의들의 줄을 이어 놓은 흐름에서 이 정의가 시작하는 자리.
        let mut at = 0;
        for row in found {
            let (first, length) = (row.6, row.7 - row.6 + 1);
            let (start, end) = (source_page.start.max(at), source_page.end.min(at + length));
            at += length;
            if start >= end {
                continue;
            }
            // 이번 페이지에 드는 줄. 파일의 줄 번호로 [first_line, past) 이다.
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
    // 미확정은 확정 뒤에 온다. 미확정만 놓고 보면 [skip, stop) 자리다.
    let (skip, stop) = (unknown_page.start, unknown_page.end);
    if kept.is_some() {
        // 경로 순서로 읽으며 파일마다 몇 곳인지로 자리를 센다. 페이지에 드는 파일만 호출 줄을 읽고, 페이지가 차면 그만 읽는다.
        let mut files = tx.prepare_cached("SELECT path, file, n FROM loose_file WHERE name = ?1 ORDER BY path")?;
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
        // 호출한 파일은 답 하나에 한 번만 읽는다.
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
        // 미확정 연결이 가리킬 수 있는 정의의 후보. 이름이 같은 정의 전부다.
        answer["unconfirmed_candidates"] = json!({ "count": candidate_count, "definitions": listed });
    }
    Ok(PageEnd { at: start + pagination.shown, total, lines: line_limit - pagination.lines })
}

/// 응답을 에이전트와 사람이 읽을 글로 바꾼다. 글의 형식을 아는 곳은 여기뿐이다.
pub fn render(answer: &Value) -> String {
    fn text(value: &Value) -> &str {
        value.as_str().unwrap_or_default()
    }
    fn list(value: &Value) -> &[Value] {
        value.as_array().map_or(&[], Vec::as_slice)
    }
    // 정의의 이름. 주인이 있으면 `주인.이름` 이다.
    let full = |container: &Value, name: &str| match container.as_str() {
        Some(container) => format!("{container}.{name}"),
        None => name.to_string(),
    };
    let within = |container: &Value| container.as_str().map(|container| format!(" in {container}")).unwrap_or_default();
    let mut out = String::new();
    macro_rules! line {
        ($($part:tt)*) => {{
            let start = out.len();
            write!(out, $($part)*).expect("String 에 쓰는 것은 실패하지 않는다");
            // 파일 경로 같은 항목에 줄바꿈이 있어도 한 항목은 한 줄로 낸다.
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
        line!("no definition named \"{}\"{}", text(&answer["name"]), within(&answer["file"]));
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
        // 파일마다 나눠 답했으면 갈래 하나하나가, 아니면 답 전체가 한 파일의 답이다.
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
            // 호출한 파일의 이름은 그 파일의 호출하는 곳이 이어지는 동안 한 번만 적는다. 미확정은 확정과 따로 묶는다.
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
            // 갈래의 표식은 그 파일을 골라 물은 답의 자리다. 함께 보낼 `file` 을 같이 적는다.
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

/// 확정으로 이어진 호출 하나: 호출한 파일, 줄, 부른 이름, 이름만으로 불렀나, 정의가 있는 파일, 정의의 이름, 정의 하나로 이어졌으면 그 줄 범위.
pub type Confirmed = (String, usize, String, bool, String, String, Option<(usize, usize)>);

/// 확정으로 이어진 호출 전부. `find` 가 확정으로 답하는 것과 같은 조건이다. 컴파일러의 답과 대조하는 측정에 쓴다.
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
    // `find` 는 이름이 가장 바깥에 묶인 정의가 그 파일에 있을 때만 가져온 쪽의 호출을 답한다.
    for (joined, only) in [(IMPORTED, IMPORTED_ONLY), (THROUGH_MODULE, THROUGH_MODULE_ONLY)] {
        let across = db
            .prepare(&format!(
                "{SHOWN}, e.local, NULL, NULL FROM {joined} {FILES} = e.file
                  WHERE {only} AND EXISTS (SELECT 1 FROM symbol s WHERE s.file = e.file AND s.name = e.local AND s.binding = 'module')"
            ))?
            .query_map([], row)?
            .collect::<Result<Vec<_>, _>>()?;
        found.extend(across);
    }
    let through = db
        .prepare(&format!("{SHOWN}, s.name, s.line, s.end_line FROM {THROUGH_HOLDER} {FILES} = s.file WHERE {THROUGH_HOLDER_ONLY}"))?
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

fn candidates(db: &Connection, name: &str) -> rusqlite::Result<(usize, Vec<Value>)> {
    let count: usize = db.prepare_cached("SELECT COUNT(*) FROM symbol WHERE name = ?1")?.query_row([name], |row| row.get(0))?;
    let listed = db
        .prepare_cached(
            "SELECT f.path, s.line, s.kind, s.container FROM symbol s JOIN file f ON f.id = s.file WHERE s.name = ?1 ORDER BY f.path, s.line LIMIT ?2",
        )?
        .query_map(params![name, CANDIDATES], |row| {
            Ok(json!({ "file": row.get::<_, String>(0)?, "line": row.get::<_, usize>(1)?, "kind": row.get::<_, String>(2)?, "in": row.get::<_, Option<String>>(3)? }))
        })?
        .collect::<Result<_, _>>()?;
    Ok((count, listed))
}

/// 이름이 비슷한 정의의 수와 그 가운데 [offset, offset + limit) 자리의 것. 대소문자만 다른 이름, 그 이름으로 시작하는 이름, 그 이름이 든 이름 순서다.
// ponytail: 정의 표를 통째로 훑는다. 정의가 많아 느리면 이름을 조각으로 찾는 색인을 둔다.
fn similar(db: &Connection, name: &str, limit: usize, offset: usize) -> rusqlite::Result<(usize, Vec<Value>)> {
    if name.is_empty() {
        return Ok((0, Vec::new()));
    }
    // LIKE 가 뜻을 달리 읽는 글자를 그 글자 그대로 찾게 한다.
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

    /// `.git` 을 직접 읽은 답이 git 의 답과 같은지를 저장소의 꼴마다 본다. git 에 되묻는 길로 빠지면 느려질 뿐 답은 같아서, 직접 읽은 값을 본다.
    #[test]
    fn 체크아웃된_커밋을_git_없이_읽은_답이_git_의_답과_같다() {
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
        assert_eq!(head(&dir), "none", "git 저장소가 아닌 폴더");
        git(&dir, &["init", "-q"]);
        assert_eq!(head(&dir), "none", "커밋이 없는 저장소");
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "first"]);
        let first = both(&dir, "브랜치를 낱개 파일로 둔 저장소");
        assert_eq!(head(&dir.join("src")), first, "저장소 안쪽 폴더");
        git(&dir, &["pack-refs", "--all"]);
        assert_eq!(both(&dir, "브랜치를 묶어 둔 저장소"), first);
        git(&dir, &["commit", "-q", "--allow-empty", "-m", "second"]);
        let second = both(&dir, "묶어 둔 뒤에 커밋한 저장소");
        assert_ne!(second, first, "낱개 파일이 묶어 둔 것보다 먼저다");
        git(&dir, &["worktree", "add", "-q", "-b", "side", other.to_str().unwrap(), &first]);
        assert_eq!(both(&other, "다른 브랜치를 체크아웃한 worktree"), first);
        git(&other, &["checkout", "-q", "--detach", &second]);
        assert_eq!(both(&other, "브랜치 없이 커밋을 체크아웃한 worktree"), second);
        git(&other, &["checkout", "-q", "side"]);
        git(&dir, &["pack-refs", "--all"]);
        assert_eq!(both(&other, "묶어 둔 브랜치를 체크아웃한 worktree"), first);
        let _ = fs::remove_dir_all(&base);
    }
}
