// 엔진이 푼 Java 의 import 를 javac 가 푼 결과와 대조한다(docs/design.md 3절 "측정", docs/decisions.md D8, D26).
// 사용: node measure/imports-java.mjs <정답 폴더> <색인 폴더> <이름>...
//   읽는 것: <정답 폴더>/<이름>.imports.jsonl, <이름>.files.jsonl (measure/truth-java.sh 가 쓴 정답), <색인 폴더>/<이름>.sqlite (galpi index)
//   쓰는 것: <색인 폴더>/<이름>.imports.diff.txt (같지 않은 줄)
// 정답이 읽은 파일(why 가 "")만 견준다. 엔진은 디스크의 .java 파일을 모두 색인하므로 정답이 읽지 않은 파일은 세기만 한다.
// 정답은 패키지를 가리킨 import(import a.b.*)를 그 패키지의 파일이 든 폴더마다 한 줄로 적는다. 엔진은 패키지 이름 하나를 적으므로,
// 그 패키지를 package 문에 적었고 폴더가 그 이름과 맞는 Java 파일들의 폴더로 펴서 견준다. 폴더 하나가 연결 하나다.
// 정답의 r 이 false 인 import 는 javac 가 찾지 못했거나 찾은 답을 믿을 수 없는 것이다(Truth.java 의 judge). 대상이 없다.
//   엔진이 그런 import 를 이었으면 잘못된 연결로 세지 않고 따로 센다(D26). 넣어서 센 잘못된 연결도 같이 적는다.
// 비율의 분모는 measure/imports-go.mjs 와 같다.
//   잘못된 연결 = (다른 대상 + 정답은 저장소 밖) / 엔진이 이은 연결(같음 + 다른 대상 + 정답은 저장소 밖)
//   빠진 연결 = 빠짐 / 정답 연결(같음 + 다른 대상 + 빠짐)
// D8 의 기준은 수치를 내세우는 저장소(CLAIMED)에서만 본다. 그 가운데 기준을 넘는 저장소가 있으면 1 로 끝난다.
import fs from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';

const CLAIMED = new Set(['java-gson', 'java-junit', 'java-rxjava', 'java-netty']);
const [truthDir, indexDir, ...names] = process.argv.slice(2);
const read = (name, kind) => fs.readFileSync(path.join(truthDir, `${name}.${kind}.jsonl`), 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
const share = (n, d) => (d ? (100 * n) / d : 0);
const pct = (n, d) => (d ? share(n, d).toFixed(2) + '%' : '-');
const row = (cells) => `| ${cells.join(' | ')} |`;
const print = (title, head, rows) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${rows.map(row).join('\n')}`);
const folderOf = (file) => (file.includes('/') ? file.slice(0, file.lastIndexOf('/')) : '.');

function compare(name) {
    const files = read(name, 'files');
    const truthFiles = new Set(files.filter((f) => f.why === '').map((f) => f.file));
    const want = new Map(); // 파일 → spec → { targets, r }
    for (const t of read(name, 'imports')) {
        if (!want.has(t.file)) want.set(t.file, new Map());
        const specs = want.get(t.file);
        if (!specs.has(t.spec)) specs.set(t.spec, { targets: new Set(), r: t.r });
        if (t.target !== null) specs.get(t.spec).targets.add(t.target);
    }
    const db = new DatabaseSync(path.join(indexDir, `${name}.sqlite`), { readOnly: true });
    const indexed = new Set(db.prepare("SELECT path FROM file WHERE path LIKE '%.java'").all().map((r) => r.path));
    // 패키지 이름 → 그 패키지의 파일이 든 폴더. 폴더가 package 문과 맞는 파일만이다(엔진의 JavaTypes 와 같은 규칙).
    const folders = new Map();
    for (const { path: file, local } of db.prepare("SELECT f.path, e.local FROM export e JOIN file f ON f.id = e.file WHERE e.name = '' AND f.path LIKE '%.java'").all()) {
        const folder = folderOf(file);
        const tail = local.replaceAll('.', '/');
        if (!(folder === tail || folder.endsWith('/' + tail))) continue;
        if (!folders.has(local)) folders.set(local, new Set());
        folders.get(local).add(folder);
    }
    const got = new Map(); // 파일 → spec → 엔진이 가리킨 대상들
    for (const r of db.prepare(`SELECT f.path AS file, i.spec, t.path AS target, i.other FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target
                                 WHERE f.path LIKE '%.java' AND i.spec <> ''`).all()) { // rows with an empty spec are not import statements (type names looked up in the same package)
        if (!got.has(r.file)) got.set(r.file, new Map());
        const to = r.target !== null ? [r.target] : r.other !== null ? [...(folders.get(r.other) ?? [])] : [];
        got.get(r.file).set(r.spec, new Set(to));
    }
    const s = { truthFiles: truthFiles.size, truthOnly: 0, truthOnlyLinks: 0, engineOnlyFiles: [...indexed].filter((f) => !truthFiles.has(f)).length, specs: 0, specMissing: 0, specExtra: 0,
        same: 0, other: 0, missing: 0, wrong: 0, unjudged: 0, unsure: 0, unsureLinked: 0 };
    const diffs = [];
    for (const file of truthFiles) {
        const truths = want.get(file) ?? new Map();
        if (!indexed.has(file)) {
            s.truthOnly++;
            s.truthOnlyLinks += [...truths.values()].reduce((n, t) => n + t.targets.size, 0);
            diffs.push(`file 정답만\t${file}`);
            continue;
        }
        const engine = got.get(file) ?? new Map();
        s.specs += truths.size;
        for (const spec of truths.keys()) if (!engine.has(spec)) (s.specMissing++, diffs.push(`spec 엔진이 놓침\t${file}\t${spec}`));
        for (const spec of engine.keys()) if (!truths.has(spec)) (s.specExtra++, diffs.push(`spec 엔진만\t${file}\t${spec}`));
        for (const spec of new Set([...truths.keys(), ...engine.keys()])) {
            const t = truths.get(spec) ?? { targets: new Set(), r: true };
            const e = engine.get(spec) ?? new Set();
            const note = (verdict, n) => n && diffs.push(`edge ${verdict}\t${file}\t${spec}\t정답=${[...t.targets].join(',') || null}${t.r ? '' : '(r=false)'}\t엔진=${[...e].join(',') || null}`);
            if (!t.r) {
                s.unsure++;
                if (e.size) s.unsureLinked++;
            }
            const same = [...t.targets].filter((x) => e.has(x)).length;
            s.same += same;
            if (e.size === 0) {
                s.missing += t.targets.size;
                note('missing', t.targets.size);
            } else if (t.targets.size === 0) {
                if (t.r) (s.wrong += e.size, note('wrong', e.size));
                else (s.unjudged += e.size, note('unjudged', e.size));
            } else {
                const other = t.targets.size - same + [...e].filter((x) => !t.targets.has(x)).length;
                s.other += other;
                note('other', other);
            }
        }
    }
    db.close();
    fs.writeFileSync(path.join(indexDir, `${name}.imports.diff.txt`), diffs.sort().join('\n') + '\n');
    return { name, ...s, linked: s.same + s.other + s.wrong, real: s.same + s.other + s.missing };
}

const results = names.map(compare);
print('Java: 파일과 import 뽑기',
    ['저장소', '정답이 읽은 파일', '그 가운데 엔진에 없는 파일', '그 파일의 정답 연결(견주지 않음)', '엔진만 읽은 파일(견주지 않음)', '정답의 import', '엔진이 놓친 것', '엔진만 뽑은 것'],
    results.map((s) => [s.name, s.truthFiles, s.truthOnly, s.truthOnlyLinks, s.engineOnlyFiles, s.specs, s.specMissing, s.specExtra]));
print('Java: import 연결 (정답이 읽은 파일의 import 문마다, 패키지는 폴더마다 한 줄)',
    ['저장소', '정답 연결', '엔진이 이은 연결', '같음', '다른 대상', '빠짐', '정답은 저장소 밖', '잘못된 연결', '빠진 연결', '정답이 풀지 못한 import(r=false)', '그 가운데 엔진이 이은 것', '그것까지 넣은 잘못된 연결'],
    results.map((s) => [s.name, s.real, s.linked, s.same, s.other, s.missing, s.wrong, pct(s.other + s.wrong, s.linked), pct(s.missing, s.real), s.unsure, s.unjudged,
        pct(s.other + s.wrong + s.unjudged, s.linked + s.unjudged)]));
// 출시 기준(D8): 잘못된 연결 1% 이하, 빠진 연결 2% 이하, 둘 다 풀었는데 다른 곳을 가리킨 연결 0건.
const fails = (s) => share(s.other + s.wrong, s.linked) > 1 || share(s.missing, s.real) > 2 || s.other > 0;
const outside = results.filter((s) => CLAIMED.has(s.name) && fails(s)).map((s) => s.name);
const unclaimed = results.filter((s) => !CLAIMED.has(s.name) && fails(s)).map((s) => s.name);
if (unclaimed.length) console.log(`\n수치를 내세우지 않는 저장소 가운데 기준을 넘은 것: ${unclaimed.join(', ')}`);
console.log(`\n${outside.length ? `D8 의 기준을 넘은 저장소: ${outside.join(', ')}` : '수치를 내세우는 저장소는 D8 의 기준 안이다'}`);
process.exit(outside.length ? 1 : 0);
