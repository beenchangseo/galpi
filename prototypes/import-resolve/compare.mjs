// 정답(TypeScript)과 Rust 쪽 결과를 대조해 표와 어긋난 사례를 낸다.
// 사용: node compare.mjs <out 폴더> <이름>...
//   읽는 것: <이름>.truth.jsonl(연결 정답), <이름>.files.jsonl(소속 정답), <이름>.rust.jsonl(해석만 Rust), <이름>.pipeline.jsonl(끝까지 Rust)
//   쓰는 것: <이름>.diff.txt, <이름>.pipeline.diff.txt
import fs from 'node:fs';
import path from 'node:path';

const [outDir, ...names] = process.argv.slice(2);
const read = (name, kind) => fs.readFileSync(path.join(outDir, `${name}.${kind}.jsonl`), 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
// TypeScript 가 컴파일하는 파일인가. 아니면(css, svg, json, vue 등) "코드가 아닌 파일"로 따로 센다.
const isCode = (p) => /\.[cm]?[jt]sx?$/.test(p);
const pct = (n, d) => (d ? ((100 * n) / d).toFixed(2) + '%' : '-');
const row = (cells) => `| ${cells.join(' | ')} |`;
const print = (title, head, rows) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${rows.map(row).join('\n')}`);

// 한 건의 판정. truths 는 정답 후보(프로젝트를 지정하면 하나, 지정하지 않으면 그 파일이 속한 모든 프로젝트의 답).
function judge(truths, got) {
    const real = truths.filter(Boolean);
    if (got && real.includes(got)) return 'same';
    if (got && real.length) return 'wrong';
    if (got) return isCode(got) ? 'extraCode' : 'extraOther';
    return real.length ? 'missing' : 'neither';
}
const tally = () => ({ same: 0, wrong: 0, missing: 0, extraCode: 0, extraOther: 0, neither: 0 });
// 잘못된 연결 = 확정한 코드 연결 가운데 정답과 다른 것. 빠진 연결 = 정답 연결 가운데 확정하지 못한 것.
const wrongRate = (t) => pct(t.wrong + t.extraCode, t.same + t.wrong + t.extraCode);
const missRate = (t) => pct(t.missing, t.same + t.wrong + t.missing);
const edgeCells = (t) => [t.same + t.wrong + t.missing, t.same, t.wrong, t.missing, t.extraCode, wrongRate(t), missRate(t)];

// 해석만 Rust 로 한 결과: 정답 쪽이 준 (프로젝트, 파일, import 문자열)을 풀었다.
function resolverOnly(name, truth) {
    const rust = read(name, 'rust');
    if (truth.length !== rust.length) throw new Error(`${name}: 줄 수가 다름 ${truth.length} vs ${rust.length}`);
    const manual = tally();
    const diffs = [];
    const byImport = new Map(); // 파일 + import 문자열 → { truths, auto }
    const projectsOfFile = new Map();
    truth.forEach((t, i) => {
        const r = rust[i];
        if (r.file !== t.file || r.spec !== t.spec || r.project !== t.project) throw new Error(`${name}: ${i}번째 줄이 어긋남`);
        const verdict = judge([t.target], r.manual);
        manual[verdict]++;
        if (verdict !== 'same' && verdict !== 'neither') diffs.push(`manual ${verdict}\t${t.project}\t${t.file}\t${t.spec}\tts=${t.target}\trust=${r.manual}`);
        const key = `${t.file}\0${t.spec}`;
        if (!byImport.has(key)) byImport.set(key, { truths: new Set(), auto: r.auto, file: t.file, spec: t.spec });
        byImport.get(key).truths.add(t.target);
        if (!projectsOfFile.has(t.file)) projectsOfFile.set(t.file, new Set());
        projectsOfFile.get(t.file).add(t.project);
    });
    const auto = tally();
    let split = 0; // 프로젝트에 따라 정답이 갈리는 import
    let twoFiles = 0; // 그 가운데 서로 다른 파일로 풀린 것. 0 이 아니면 decisions.md D14 를 다시 본다.
    for (const e of byImport.values()) {
        const truths = [...e.truths];
        if (truths.length > 1) split++;
        if (truths.filter(Boolean).length > 1) twoFiles++;
        const verdict = judge(truths, e.auto);
        auto[verdict]++;
        if (verdict !== 'same' && verdict !== 'neither') diffs.push(`auto ${verdict}\t-\t${e.file}\t${e.spec}\tts=${truths.join('|')}\trust=${e.auto}`);
    }
    fs.writeFileSync(path.join(outDir, `${name}.diff.txt`), diffs.sort().join('\n') + '\n');
    const multi = [...projectsOfFile.values()].filter((s) => s.size > 1).length;
    return { projects: new Set(truth.map((t) => t.project)).size, files: projectsOfFile.size, multi, split, twoFiles, manual, auto };
}

// 끝까지 Rust 로 한 결과: 파일 찾기, import 뽑기, 설정 파일 찾기, 풀기를 모두 Rust 가 했다.
function endToEnd(name, truth) {
    const tsProjects = new Map(); // 파일 → 그 파일을 컴파일한 프로젝트들
    for (const { project, file } of read(name, 'files')) {
        if (!tsProjects.has(file)) tsProjects.set(file, new Set());
        tsProjects.get(file).add(project);
    }
    const tsSpecs = new Map(); // 파일 → import 문자열 → 프로젝트들의 답
    for (const t of truth) {
        if (!tsSpecs.has(t.file)) tsSpecs.set(t.file, new Map());
        const specs = tsSpecs.get(t.file);
        if (!specs.has(t.spec)) specs.set(t.spec, new Set());
        specs.get(t.spec).add(t.target);
    }
    const rust = new Map(read(name, 'pipeline').map((r) => [r.file, r]));
    const modes = ['auto', 'strict'];
    const s = { tsFiles: tsProjects.size, rustFiles: rust.size, tsOnly: 0, tsSpecs: 0, specMissing: 0, specExtra: 0 };
    for (const mode of modes) s[mode] = { owner: { same: 0, other: 0, none: 0 }, edges: tally() };
    const diffs = [];
    for (const [file, projects] of tsProjects) {
        const r = rust.get(file);
        if (!r) {
            s.tsOnly++;
            diffs.push(`file tsOnly\t${file}`);
            continue;
        }
        const want = tsSpecs.get(file) ?? new Map();
        const got = new Map(r.imports.map((i) => [i.spec, i]));
        s.tsSpecs += want.size;
        for (const spec of want.keys()) if (!got.has(spec)) (s.specMissing++, diffs.push(`spec missing\t${file}\t${spec}`));
        for (const spec of got.keys()) if (!want.has(spec)) (s.specExtra++, diffs.push(`spec extra\t${file}\t${spec}`));
        for (const mode of modes) {
            const owner = r[`${mode}_project`];
            const kind = owner == null ? 'none' : projects.has(owner) ? 'same' : 'other';
            s[mode].owner[kind]++;
            if (kind !== 'same') diffs.push(`owner ${mode} ${kind}\t${file}\trust=${owner}\tts=${[...projects].slice(0, 3).join('|')}`);
            for (const spec of new Set([...want.keys(), ...got.keys()])) {
                const truths = [...(want.get(spec) ?? [])];
                const target = got.get(spec)?.[mode] ?? null;
                const verdict = judge(truths, target);
                s[mode].edges[verdict]++;
                if (verdict !== 'same' && verdict !== 'neither') diffs.push(`edge ${mode} ${verdict}\t${file}\t${spec}\tts=${truths.join('|')}\trust=${target}`);
            }
        }
    }
    s.rustOnly = [...rust.keys()].filter((f) => !tsProjects.has(f)).length;
    fs.writeFileSync(path.join(outDir, `${name}.pipeline.diff.txt`), diffs.sort().join('\n') + '\n');
    return s;
}

const results = names.map((name) => {
    const truth = read(name, 'truth');
    const has = (kind) => fs.existsSync(path.join(outDir, `${name}.${kind}.jsonl`));
    return { name, only: has('rust') ? resolverOnly(name, truth) : null, e2e: has('pipeline') && has('files') ? endToEnd(name, truth) : null };
});

const only = results.filter((r) => r.only);
if (only.length) {
    print('해석만 Rust: 설정 파일을 지정해서 푼 결과 (설정 파일별)',
        ['저장소', '프로젝트', '정답 연결', '같음', '다름', '빠짐', 'TS 는 못 푼 코드', 'TS 는 못 푼 그 밖의 파일', '잘못된 연결', '빠진 연결'],
        only.map(({ name, only: o }) => [name, o.projects, o.manual.same + o.manual.wrong + o.manual.missing, o.manual.same, o.manual.wrong, o.manual.missing, o.manual.extraCode, o.manual.extraOther, wrongRate(o.manual), missRate(o.manual)]));
    print('해석만 Rust: 설정 파일을 지정하지 않고 푼 결과 (파일과 import 문자열별)',
        ['저장소', '파일', '프로젝트 여럿에 든 파일', '프로젝트에 따라 답이 갈리는 import', '그중 서로 다른 파일로 풀린 것', '정답 연결', '같음', '다름', '빠짐', 'TS 는 못 푼 코드', '잘못된 연결', '빠진 연결'],
        only.map(({ name, only: o }) => [name, o.files, o.multi, o.split, o.twoFiles, ...edgeCells(o.auto)]));
}
const e2e = results.filter((r) => r.e2e);
if (e2e.length) {
    print('끝까지 Rust: 파일과 소속',
        ['저장소', 'TS 가 컴파일한 파일', 'Rust 가 찾은 파일', 'TS 에만 있음', 'Rust 에만 있음', '소속 같음', '소속 다름', '소속 없음', '(엄격) 같음', '(엄격) 다름', '(엄격) 없음'],
        e2e.map(({ name, e2e: s }) => [name, s.tsFiles, s.rustFiles, s.tsOnly, s.rustOnly, s.auto.owner.same, s.auto.owner.other, s.auto.owner.none, s.strict.owner.same, s.strict.owner.other, s.strict.owner.none]));
    print('끝까지 Rust: import 뽑기',
        ['저장소', 'TS 가 뽑은 import', 'Rust 가 놓친 것', 'Rust 만 뽑은 것'],
        e2e.map(({ name, e2e: s }) => [name, s.tsSpecs, s.specMissing, s.specExtra]));
    for (const [mode, label] of [['auto', '가까운 설정 파일 적용'], ['strict', '엄격']]) {
        print(`끝까지 Rust: 연결 (${label})`,
            ['저장소', '정답 연결', '같음', '다름', '빠짐', 'TS 는 못 푼 코드', '잘못된 연결', '빠진 연결'],
            e2e.map(({ name, e2e: s }) => [name, ...edgeCells(s[mode].edges)]));
    }
}
