// 여러 도구의 호출 연결을 TypeScript 컴파일러의 답과 같은 잣대로 대조한다.
// 사용: node others-compare.mjs <정답 jsonl> <어긋난 사례를 쓸 폴더> <이름>=<연결 jsonl>[@근거,근거]...
//   @ 뒤에 근거를 적으면 도구가 그 근거를 붙인 연결만 센다. 도구가 확실하다고 표시한 연결만 따로 볼 때 쓴다.
//   정답은 calls-truth.mjs, 연결은 others-dump.mjs 가 낸 것이다.
// 도구마다 호출을 적는 줄과 단위가 달라, 호출하는 곳이 아니라 "파일 F 가 정의 D 를 부른다"를 한 건으로 센다.
//   정답 연결: 컴파일러가 파일 F 안의 호출을 저장소 안의 함수나 클래스 정의로 푼 것. 같은 심볼의 선언 여럿은 한 건이다.
//   도구의 연결: 도구가 파일 F 에서 정의 T 로 이은 것. 호출이 여러 번이어도 한 건이다.
//   모수는 도구와 상관없이 같다. 도구가 읽지 않은 파일의 연결은 그 도구에서 빠진 연결이 된다.
//   선언 파일(.d.ts)의 선언은 정의로 보지 않는다.
// 도구의 정의 T 가 선언 D 와 같다는 것은 파일이 같고 아래 둘 가운데 하나라는 뜻이다.
//   - 이름이 같고 줄 범위가 겹친다.
//   - D 가 변수나 속성이고 T 가 그 선언 안에서 시작해 같은 줄에서 끝난다. const A = wrap(function B() {}) 에서 B 로 이은 도구가 있다.
// 호출은 넷으로 나눠 센다. 한 연결에 섞였으면 앞의 것에 넣는다.
//   이름만으로 부른 호출, JSX, 대상을 거쳐 부른 호출, 값을 담은 변수를 부른 호출.
//   마지막은 컴파일러가 파일 맨 바깥의 변수로 풀었는데 그 변수가 함수를 바로 담지 않은 것이다(const A = memo(...)).
//   Go 의 정답(measure/truth-go)에서는 대상을 거쳐 부른 호출을 둘로 가른다. 정답이 선언의 종류를 적어서 가를 수 있다.
//     패키지 이름을 거쳐 부른 호출(p.X()): 선언이 패키지 맨 바깥의 함수, 타입, 변수다.
//     대상을 거쳐 부른 호출(v.M()): 선언이 메서드, 인터페이스에 적힌 메서드, 필드다. 정답이 저장소 안의 선언을 내지 않은 자리도 여기에 넣는다.
// 도구의 연결이 정답과 다를 때는 넷으로 가른다. 앞의 둘은 틀린 것이 확인된 것이고, 뒤의 둘은 컴파일러의 답으로 가릴 수 없는 것이다.
//   다른 정의: 컴파일러는 저장소 안의 다른 함수나 클래스 정의로 풀었다.
//   저장소 밖: 컴파일러는 저장소 밖의 선언으로 풀었다(내장 함수, 설치된 패키지).
//   풀지 못함: 컴파일러가 그 이름을 풀지 못했다(설치하지 않은 패키지).
//   값으로 풀림: 컴파일러는 함수를 바로 담지 않은 값(변수, 매개변수, 속성)으로 풀었다.
//     도구가 그 값에 담긴 함수를 따라간 것일 수도, 이름만 같은 정의로 이은 것일 수도 있다.
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const [truthPath, diffDir, ...specs] = process.argv.slice(2);
const read = (p) => readline.createInterface({ input: fs.createReadStream(p), crlfDelay: Infinity });
const pct = (n, d) => (d ? ((100 * n) / d).toFixed(2) + '%' : '-');
const LEXICAL = 1;
const JSX = 2;
const MEMBER = 4;
const DEFINED = 8; // 컴파일러가 저장소 안의 함수나 클래스 정의로 풀었다
const OUTSIDE = 16;
const HELD = 32; // 컴파일러가 저장소 안의 값(변수, 매개변수, 속성)으로 풀었다
const PACKAGE = 64;
const VALUE = 'value';
const sides = [
    [LEXICAL, '이름만으로 부른 호출', 'name'],
    [JSX, 'JSX', 'jsx'],
    [PACKAGE, '패키지 이름을 거쳐 부른 호출', 'package'],
    [MEMBER, '대상을 거쳐 부른 호출', 'member'],
];
const sideOf = (how) => sides.find(([bit]) => how & bit)[0];
const sideName = (how) => sides.find(([bit]) => how & bit)?.[2] ?? '-';
// 뒤의 Variable 은 Python 정답(calls-truth.py)이 파일 맨 바깥의 변수에 붙이는 종류다.
const holders = new Set(['VariableDeclaration', 'PropertyDeclaration', 'PropertyAssignment', 'ExportAssignment', 'Variable']);
const ambient = (file) => /\.d\.[cm]?ts$/.test(file);
// truth-go 만 이 종류 이름을 쓴다.
const viaPackage = (t) => t.d.length > 0 && t.d.every((d) => d[3] === 'Func' || d[3] === 'Type' || d[3] === 'Var');

// 정답: 파일 → { 심볼들, 이름 → 표시 }
const truth = new Map();
for await (const line of read(truthPath)) {
    const t = JSON.parse(line);
    if (!truth.has(t.f)) truth.set(t.f, { symbols: new Map(), names: new Map() });
    const here = truth.get(t.f);
    const how = t.x ? (t.j ? JSX : LEXICAL) : viaPackage(t) ? PACKAGE : MEMBER;
    for (const d of t.d) if (ambient(d[0])) d[4] = false;
    here.names.set(t.n, (here.names.get(t.n) ?? 0) | how | (t.d.some((d) => d[4]) ? DEFINED : t.d.length ? HELD : 0) | (t.o ? OUTSIDE : 0));
    if (!t.d.length) continue;
    const key = t.d.map((d) => `${d[0]}:${d[2]}:${d[1]}`).join('|');
    const symbol = here.symbols.get(key);
    if (symbol) symbol.how |= how;
    else here.symbols.set(key, { decls: t.d, how });
}

const same = (t, d) => {
    if (t[0] !== d[0]) return false;
    if (t[2] == null) return t[1] === d[1];
    if (t[1] === d[1] && t[2] <= d[6] && d[5] <= t[3]) return true;
    // export default function () {} 처럼 이름 없는 선언은 도구마다 이름을 다르게 붙인다. 시작 줄이 같으면 같은 정의다.
    if (d[1] == null && t[2] === d[5]) return true;
    return holders.has(d[3]) && d[5] <= t[2] && t[3] === d[6];
};

const rows = [];
for (const spec of specs) {
    const [label, source] = spec.split('=');
    const [edgesPath, only] = source.split('@');
    const kept = only && new Set(only.split(','));
    let files = null;
    const byFile = new Map(); // 호출한 파일 → 정의의 열쇠 → { t, names, kinds }
    for await (const line of read(edgesPath)) {
        const e = JSON.parse(line);
        if (e.files) {
            files = new Set(e.files);
            continue;
        }
        if (kept && !kept.has(e.k)) continue;
        if (!byFile.has(e.f)) byFile.set(e.f, new Map());
        const here = byFile.get(e.f);
        const key = e.t.join('\t');
        if (!here.has(key)) here.set(key, { t: e.t, names: new Set([e.t[1]]), kinds: new Set() });
        const target = here.get(key);
        if (e.n) target.names.add(e.n);
        target.kinds.add(e.k);
    }

    const tally = () => ({ truth: 0, found: 0, agree: 0, wrong: 0, outside: 0, unresolved: 0, held: 0 });
    const s = { both: 0, [LEXICAL]: tally(), [JSX]: tally(), [PACKAGE]: tally(), [MEMBER]: tally(), [VALUE]: tally(), local: 0, uncounted: 0 };
    const byKind = new Map();
    const diff = fs.createWriteStream(path.join(diffDir, `${label}.diff.txt`));
    for (const [f, here] of truth) {
        if (files.has(f)) s.both++;
        const all = [...(byFile.get(f)?.values() ?? [])];
        const targets = new Map(); // 정의의 파일 → 도구의 정의들
        for (const target of all) {
            if (!targets.has(target.t[0])) targets.set(target.t[0], []);
            targets.get(target.t[0]).push(target);
        }
        const declared = new Map(); // 선언의 파일 → [선언, 심볼]
        for (const symbol of here.symbols.values()) {
            for (const d of symbol.decls) {
                if (!declared.has(d[0])) declared.set(d[0], []);
                declared.get(d[0]).push([d, symbol]);
            }
            // 빠진 연결: 정답 연결인데 도구에 없다.
            let wanted = symbol.decls.filter((d) => d[4]);
            const side = wanted.length ? sideOf(symbol.how) : VALUE;
            if (!wanted.length) wanted = symbol.decls.filter((d) => d[7] && !ambient(d[0]));
            if (!wanted.length) continue;
            s[side].truth++;
            if (wanted.some((d) => (targets.get(d[0]) ?? []).some((target) => same(target.t, d)))) s[side].found++;
            else diff.write(`missing\t${side === VALUE ? VALUE : sideName(symbol.how)}\t${f}\t${wanted.map((d) => `${d[0]}:${d[2]}:${d[1]}(${d[3]})`).join('|')}\n`);
        }
        // 도구의 연결을 하나씩 정답과 견준다.
        for (const target of all) {
            const hits = (declared.get(target.t[0]) ?? []).filter(([d]) => same(target.t, d));
            let verdict;
            let side;
            let how = 0;
            if (hits.some(([d]) => d[4])) {
                verdict = 'agree';
                for (const [d, symbol] of hits) if (d[4]) how |= symbol.how;
                side = sideOf(how);
            } else if (hits.some(([d]) => d[7] && !ambient(d[0]))) {
                verdict = 'agree';
                side = VALUE;
            } else if (hits.length) verdict = 'local'; // 함수 안의 변수나 매개변수, 선언 파일의 선언에 일치
            else {
                for (const name of target.names) how |= here.names.get(name) ?? 0;
                verdict = !how ? 'uncounted' : how & DEFINED ? 'wrong' : how & OUTSIDE ? 'outside' : how & HELD ? 'held' : 'unresolved';
                if (how) side = sideOf(how);
            }
            if (side) s[side][verdict]++;
            else s[verdict]++;
            for (const kind of target.kinds) {
                if (!byKind.has(kind)) byKind.set(kind, { agree: 0, wrong: 0, outside: 0, unresolved: 0, held: 0, local: 0, uncounted: 0 });
                byKind.get(kind)[verdict]++;
            }
            if (verdict !== 'agree' && verdict !== 'local') diff.write(`${verdict}\t${sideName(how)}\t${f}\t${target.t.join(':')}\t${[...target.kinds].join(',')}\n`);
        }
    }
    await new Promise((done) => diff.end(done));
    rows.push({ label, s, byKind, files: files.size });
}

const row = (cells) => `| ${cells.join(' | ')} |`;
const table = (title, head, body) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${body.map(row).join('\n')}`);
const side = (title, which) =>
    table(
        title,
        ['도구', '정답 연결', '찾음', '빠진 연결', '도구의 연결 가운데 정답과 같음', '다른 정의', '저장소 밖', '풀지 못함', '값으로 풀림', '잘못된 연결', '가릴 수 없는 것까지 넣으면'],
        rows.map(({ label, s }) => {
            const t = s[which];
            const bad = t.wrong + t.outside;
            const open = t.unresolved + t.held;
            return [label, t.truth, t.found, pct(t.truth - t.found, t.truth), t.agree, t.wrong, t.outside, t.unresolved, t.held, pct(bad, t.agree + bad), pct(bad + open, t.agree + bad + open)];
        }),
    );
// 패키지 이름을 거친 갈래는 정답에 그 연결이 있는 언어(Go)에서만 낸다.
for (const [bit, title] of sides) if (bit !== PACKAGE || rows.some(({ s }) => s[bit].truth)) side(title, bit);
side('값을 담은 변수를 부른 호출', VALUE);
table(
    '넷을 합친 것',
    ['도구', '정답 연결', '찾음', '빠진 연결', '도구의 연결 가운데 정답과 같음', '다른 정의와 저장소 밖', '풀지 못함과 값으로 풀림', '잘못된 연결', '가릴 수 없는 것까지 넣으면'],
    rows.map(({ label, s }) => {
        const all = [LEXICAL, JSX, PACKAGE, MEMBER, VALUE].map((which) => s[which]);
        const sum = (field) => all.reduce((n, t) => n + t[field], 0);
        const bad = sum('wrong') + sum('outside');
        const open = sum('unresolved') + sum('held');
        return [label, sum('truth'), sum('found'), pct(sum('truth') - sum('found'), sum('truth')), sum('agree'), bad, open, pct(bad, sum('agree') + bad), pct(bad + open, sum('agree') + bad + open)];
    }),
);
table(
    '세지 않은 연결',
    ['도구', '도구가 읽은 파일', '컴파일러가 읽은 파일', '그 가운데 도구도 읽은 파일', '함수 안의 변수나 매개변수에 일치', '정답 쪽에 그 이름의 호출이 없음'],
    rows.map(({ label, s, files }) => [label, files, truth.size, s.both, s.local, s.uncounted]),
);
table(
    '도구가 붙인 근거별',
    ['도구', '근거', '같음', '다른 정의', '저장소 밖', '풀지 못함', '값으로 풀림', '잘못된 연결', '가릴 수 없는 것까지 넣으면'],
    rows.flatMap(({ label, byKind }) =>
        [...byKind]
            .sort(([a], [b]) => (a < b ? -1 : 1))
            .map(([kind, k]) => {
                const bad = k.wrong + k.outside;
                const open = k.unresolved + k.held;
                return [label, kind, k.agree, k.wrong, k.outside, k.unresolved, k.held, pct(bad, k.agree + bad), pct(bad + open, k.agree + bad + open)];
            }),
    ),
);
