// 다른 도구가 저장한 호출 연결을 한 꼴로 뽑는다. measure/others-compare.mjs 가 읽는다.
// 사용: node others-dump.mjs <codegraph|gortex|madar|galpi|galpi-all|galpi-one> <입력> <결과 jsonl> [저장소 폴더]
//   입력은 도구마다 다르다.
//     codegraph: 색인한 폴더의 .codegraph/codegraph.db
//     gortex:    gortex export --format graphml 이 낸 파일
//     madar:     madar generate 가 낸 out/graph.json (네 번째 인자로 색인한 폴더)
//     galpi:     galpi calls 가 낸 jsonl. 확정한 연결만 낸다
//     galpi-all: 같은 입력. 미확정으로 답하는 후보(대상을 거쳐 부른 이름과 이름이 같은 정의 전부)까지 낸다
//     galpi-one: 같은 입력. 미확정 가운데 후보가 하나뿐인 것까지 낸다
//   결과의 첫 줄은 {"files": [도구가 읽은 파일]} 이고, 그 뒤는 한 줄이 연결 하나다.
//     {"f": 호출한 파일, "l": 줄, "n": 호출한 자리의 이름(모르면 없음), "t": [정의의 파일, 이름, 첫 줄, 끝 줄], "k": 도구가 붙인 근거}
//   호출로 세는 것은 함수 호출, new, JSX, @F() 다. 도구가 다른 종류의 연결로 적었어도 이 넷이면 넣는다.
//   도구가 저장소 밖이나 못 푼 이름으로 이은 것은 넣지 않는다. 정의를 가리키지 않아서다.
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const [tool, input, outPath, rootArg] = process.argv.slice(2);
const out = fs.createWriteStream(outPath);
const emit = async (row) => {
    if (!out.write(JSON.stringify(row) + '\n')) await new Promise((drained) => out.once('drain', drained));
};
// 생성자로 이은 연결은 그 클래스로 옮긴다. 정답은 new F() 와 Python 의 F() 를 클래스 F 로 푼다.
// 정의는 [파일, 이름, 첫 줄, 끝 줄] 이고 classes 는 파일 → 그 파일의 클래스 정의들이다.
const owner = (classes, t) => {
    if (t[1] !== 'constructor' && t[1] !== '__init__' && t[1] !== '__new__') return t;
    let best = null;
    for (const c of classes.get(t[0]) ?? []) {
        if (c[2] <= t[2] && t[3] <= c[3] && (!best || c[2] >= best[2])) best = c;
    }
    return best ?? t;
};

if (tool === 'codegraph') {
    const { DatabaseSync } = await import('node:sqlite');
    const db = new DatabaseSync(input, { readOnly: true });
    await emit({ files: db.prepare('SELECT path FROM files').all().map((r) => r.path) });
    const classes = new Map();
    for (const r of db.prepare("SELECT file_path f, name n, start_line s, end_line e FROM nodes WHERE kind = 'class'").iterate()) {
        if (!classes.has(r.f)) classes.set(r.f, []);
        classes.get(r.f).push([r.f, r.n, r.s, r.e]);
    }
    // 호출을 뜻하는 연결은 calls, instantiates, decorates 다. @F() 는 decorates 로 적는다. JSX 는 calls 에 synthesizedBy=jsx-render 로 들어 있다.
    // 그 밖의 synthesizedBy 는 콜백 등록처럼 호출한 자리가 없는 연결이라 뺀다.
    const rows = db.prepare(`SELECT s.file_path f, e.line l, e.kind k, e.metadata m, t.file_path tf, t.name tn, t.kind tk, t.start_line ts, t.end_line te
        FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
        WHERE e.kind IN ('calls', 'instantiates', 'decorates') AND t.kind NOT IN ('import', 'file')`);
    for (const r of rows.iterate()) {
        const m = r.m ? JSON.parse(r.m) : {};
        if (m.synthesizedBy && m.synthesizedBy !== 'jsx-render') continue;
        await emit({ f: r.f, l: r.l, n: m.refName ?? m.via, t: owner(classes, [r.tf, r.tn, r.ts, r.te]), k: m.synthesizedBy ?? m.resolvedBy ?? r.k });
    }
} else if (tool === 'gortex') {
    // GraphML 은 한 줄에 항목 하나씩 적혀 있다. 통째로 읽지 않고 줄마다 읽는다.
    const text = (s) => s.replace(/&#(\d+);/g, (_, c) => String.fromCharCode(c)).replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, '&');
    const nodes = new Map();
    const edges = [];
    let cur = null;
    for await (const line of readline.createInterface({ input: fs.createReadStream(input) })) {
        let m;
        // 문서 제목에서 온 마디는 이름에 따옴표와 꺾쇠가 그대로 들어 있어, 줄 끝까지를 이름으로 읽는다.
        if ((m = /^\s*<node id="(.*)">\s*$/.exec(line))) cur = { node: text(m[1]) };
        else if ((m = /^\s*<edge id="[^"]*" source="(.*?)" target="(.*)">\s*$/.exec(line))) cur = { from: text(m[1]), to: text(m[2]) };
        else if ((m = /^\s*<data key="([^"]+)">(.*)<\/data>/.exec(line)) && cur) cur[m[1]] = text(m[2]);
        else if (/^\s*<\/node>/.test(line)) {
            nodes.set(cur.node, [cur.file_path, cur.name, Number(cur.start_line), Number(cur.end_line), cur.kind]);
            cur = null;
        } else if (/^\s*<\/edge>/.test(line)) {
            // await f() 는 spawns, JSX 는 renders_child 로 적는다. @F() 는 calls 에도 들어 있다.
            // annotated 는 넣지 않는다. 데코레이터의 정의가 아니라 이름마다 하나씩 만든 마디를 가리킨다.
            if (['calls', 'instantiates', 'renders_child', 'spawns'].includes(cur.edge_kind)) edges.push([cur.edge_file_path, Number(cur.edge_line), cur.to, cur.origin ?? '', cur.edge_kind]);
            cur = null;
        }
    }
    // 경로 앞에 저장소 이름이 붙어 있다.
    const strip = (p) => p.slice(p.indexOf('/') + 1);
    const files = [];
    const classes = new Map();
    for (const n of nodes.values()) {
        if (n[4] === 'file') files.push(strip(n[0]));
        if (n[4] === 'type' || n[4] === 'class') {
            const f = strip(n[0]);
            if (!classes.has(f)) classes.set(f, []);
            classes.get(f).push([f, n[1], n[2], n[3]]);
        }
    }
    await emit({ files });
    // 정의가 아닌 대상: 못 푼 이름, 저장소 밖, 내장 함수, 모듈과 파일.
    const unreal = new Set(['unresolved', 'external', 'builtin', 'module', 'import', 'file', 'doc', 'image', 'generic_param']);
    const skipped = new Map();
    for (const [f, l, to, origin, kind] of edges) {
        const t = nodes.get(to);
        // 다른 저장소의 정의로 이은 것도 뺀다. 한 서버가 저장소 여럿을 색인하고 있을 때 생긴다.
        const outside = t && f && t[0] && t[0].split('/')[0] !== f.split('/')[0];
        if (!t || unreal.has(t[4]) || !t[0] || !t[2] || !f || outside) {
            const why = !t ? 'no node' : outside ? 'other repo' : t[4];
            skipped.set(why, (skipped.get(why) ?? 0) + 1);
            continue;
        }
        await emit({ f: strip(f), l, t: owner(classes, [strip(t[0]), t[1], t[2], t[3]]), k: origin || kind });
    }
    console.error('gortex: 정의가 아닌 대상으로 이은 연결(뺌)', Object.fromEntries(skipped));
} else if (tool === 'madar') {
    const root = fs.realpathSync(rootArg);
    const rel = (p) => path.relative(root, p);
    const g = JSON.parse(fs.readFileSync(input, 'utf8'));
    await emit({ files: Object.keys(JSON.parse(fs.readFileSync(path.join(path.dirname(input), 'manifest.json'), 'utf8'))).map(rel) });
    const span = (s) => (/^L(\d+)(?:-L(\d+))?$/.exec(s ?? '') ?? []).slice(1).map(Number);
    const nodes = new Map();
    for (const n of g.nodes) {
        const [s, e] = span(n.source_location);
        // 저장소 밖의 함수를 부른 자리에 도구가 만들어 둔 마디는 정의가 아니다.
        if (n.id.endsWith('_external_call')) continue;
        if (n.source_file && s) nodes.set(n.id, [rel(n.source_file), n.label.replace(/\(\)$/, '').replace(/^\./, ''), s, e || s]);
    }
    const classes = new Map();
    for (const t of nodes.values()) {
        if (!classes.has(t[0])) classes.set(t[0], []);
        classes.get(t[0]).push(t);
    }
    for (const e of g.links) {
        if (e.relation !== 'calls' && e.relation !== 'renders') continue;
        const t = nodes.get(e.target);
        if (!t || !e.source_file) continue;
        await emit({ f: rel(e.source_file), l: span(e.source_location)[0], t: owner(classes, t), k: `${e.relation}:${e.confidence}` });
    }
} else if (tool === 'galpi' || tool === 'galpi-all' || tool === 'galpi-one') {
    const read = [];
    const byName = new Map(); // 이름 → 그 이름의 정의 전부
    for await (const line of readline.createInterface({ input: fs.createReadStream(input) })) {
        const row = JSON.parse(line);
        read.push(row);
        for (const [n, first, last] of row.symbols) {
            if (!byName.has(n)) byName.set(n, []);
            byName.get(n).push([row.file, n, first, last]);
        }
    }
    await emit({ files: read.map((row) => row.file) });
    // 다른 파일로 이은 확정에는 줄이 없다. 그 파일의 가장 바깥에 묶인 같은 이름의 정의가 대상이다(src/query.rs 의 confirmed).
    // 다른 도구와 같은 규칙으로 견주려고 그 정의의 줄 범위를 채운다. 다른 정의 안에 든 같은 이름(메서드)은 대상이 아니다.
    const symbolsOf = new Map(read.map((row) => [row.file, row.symbols]));
    const outer = ([file, name, first, last]) => {
        if (first != null) return [file, name, first, last];
        const all = symbolsOf.get(file) ?? [];
        const top = all.filter(([n, a, z]) => n === name && !all.some(([, a2, z2]) => a2 <= a && z <= z2 && (a2 < a || z < z2)));
        return top.length ? [file, name, Math.min(...top.map(([, a]) => a)), Math.max(...top.map(([, , z]) => z))] : [file, name, first, last];
    };
    for (const row of read) {
        const asked = new Set();
        for (const [l, n, lexical, targets] of row.calls) {
            for (const t of targets) await emit({ f: row.file, l, n, t: outer(t), k: 'confirmed' });
            if (tool === 'galpi' || lexical || targets.length || asked.has(n)) continue;
            asked.add(n);
            const named = byName.get(n) ?? [];
            if (tool === 'galpi-one' && named.length !== 1) continue;
            for (const t of named) await emit({ f: row.file, l, n, t, k: 'candidate' });
        }
    }
} else throw new Error(`모르는 도구: ${tool}`);
await new Promise((done) => out.end(done));
