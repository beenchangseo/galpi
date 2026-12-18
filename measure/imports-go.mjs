// 엔진이 푼 Go 의 import 를 go/types 가 푼 결과와 대조한다(docs/design.md 3절 "측정", docs/decisions.md D8).
// 사용: node measure/imports-go.mjs <결과 폴더> <이름>...     measure/quality.sh 가 GO=1 일 때 부른다. D8 의 기준을 넘는 저장소가 있으면 1 로 끝난다.
//   읽는 것: <이름>.imports.jsonl, <이름>.files.jsonl (measure/truth-go.sh 가 쓴 정답), <이름>.edges.jsonl (galpi edges)
//   쓰는 것: <이름>.imports.diff.txt (같지 않은 줄)
// Go 의 import 는 폴더를 가리킨다. 저장소 폴더는 정답에서 "." 이고 엔진에서 "" 다.
// 정답이 읽은 파일(why 가 "")만 견준다. 정답이 읽지 않았는데 엔진이 읽은 Go 파일(빌드 조건으로 빠진 파일)은 세기만 한다.
// 정답이 읽었는데 엔진에 없는 파일(엔진은 링크를 따라가지 않는다)도 견주지 않는다. 그 파일의 정답 연결은 따로 센다.
// 비율의 분모는 prototypes/import-resolve/compare.mjs 와 같다.
//   잘못된 연결 = (다른 폴더 + 정답은 저장소 밖) / 엔진이 이은 연결(같음 + 다른 폴더 + 정답은 저장소 밖)
//   빠진 연결 = 빠짐 / 정답 연결(같음 + 다른 폴더 + 빠짐)
import fs from 'node:fs';
import path from 'node:path';

const [outDir, ...names] = process.argv.slice(2);
const read = (name, kind) => fs.readFileSync(path.join(outDir, `${name}.${kind}.jsonl`), 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
const share = (n, d) => (d ? (100 * n) / d : 0);
const pct = (n, d) => (d ? share(n, d).toFixed(2) + '%' : '-');
const row = (cells) => `| ${cells.join(' | ')} |`;
const print = (title, head, rows) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${rows.map(row).join('\n')}`);

function compare(name) {
    const files = read(name, 'files');
    const truthFiles = new Set(files.filter((f) => f.why === '').map((f) => f.file));
    const modules = new Set(files.map((f) => f.project).filter((p) => p != null));
    // 폴더가 속한 모듈의 폴더. 정답의 꼴("." 이 저장소 폴더)이다.
    const moduleOf = (folder) => {
        for (let at = folder; at !== '.'; at = path.posix.dirname(at)) if (modules.has(at)) return at;
        return modules.has('.') ? '.' : null;
    };
    const want = new Map(); // 파일 → import 경로 → 정답 줄
    for (const t of read(name, 'imports')) {
        if (!want.has(t.file)) want.set(t.file, new Map());
        want.get(t.file).set(t.spec, t);
    }
    const engine = new Map(read(name, 'edges').map((e) => [e.file, e]));
    const s = { truthFiles: truthFiles.size, truthOnly: 0, truthOnlyLinks: 0, engineOnly: files.filter((f) => f.why !== '' && engine.has(f.file)).length, specs: 0, specMissing: 0, specExtra: 0,
        same: 0, other: 0, missing: 0, wrong: 0, neither: 0, across: 0, acrossSame: 0 };
    const diffs = [];
    for (const file of truthFiles) {
        const e = engine.get(file);
        if (!e) {
            s.truthOnly++;
            s.truthOnlyLinks += [...(want.get(file)?.values() ?? [])].filter((t) => t.target !== null).length;
            diffs.push(`file 정답만\t${file}`);
            continue;
        }
        const truths = want.get(file) ?? new Map();
        const got = new Map(e.imports.map((i) => [i.spec, i.to]));
        s.specs += truths.size;
        for (const spec of truths.keys()) if (!got.has(spec)) (s.specMissing++, diffs.push(`spec 엔진이 놓침\t${file}\t${spec}`));
        for (const spec of got.keys()) if (!truths.has(spec)) (s.specExtra++, diffs.push(`spec 엔진만\t${file}\t${spec}`));
        for (const spec of new Set([...truths.keys(), ...got.keys()])) {
            const t = truths.get(spec);
            const target = t?.target ?? null;
            const to = got.get(spec) ?? null;
            const folder = to === '' ? '.' : to;
            const verdict = folder === null ? (target === null ? 'neither' : 'missing') : target === null ? 'wrong' : folder === target ? 'same' : 'other';
            s[verdict]++;
            if (target !== null && moduleOf(target) !== t.project) {
                s.across++;
                if (verdict === 'same') s.acrossSame++;
            }
            if (verdict !== 'same' && verdict !== 'neither') diffs.push(`edge ${verdict}\t${file}\t${spec}\t정답=${target}\t엔진=${folder}`);
        }
    }
    fs.writeFileSync(path.join(outDir, `${name}.imports.diff.txt`), diffs.sort().join('\n') + '\n');
    return { name, ...s, linked: s.same + s.other + s.wrong, real: s.same + s.other + s.missing };
}

const results = names.map(compare);
print('Go: 파일과 import 뽑기',
    ['저장소', '정답이 읽은 파일', '그 가운데 엔진에 없는 파일', '그 파일의 정답 연결(견주지 않음)', '엔진만 읽은 파일(견주지 않음)', '정답의 import', '엔진이 놓친 것', '엔진만 뽑은 것'],
    results.map((s) => [s.name, s.truthFiles, s.truthOnly, s.truthOnlyLinks, s.engineOnly, s.specs, s.specMissing, s.specExtra]));
print('Go: import 연결 (정답이 읽은 파일의 import 경로마다 한 줄)',
    ['저장소', '정답 연결', '엔진이 이은 연결', '같음', '다른 폴더', '빠짐', '정답은 저장소 밖', '잘못된 연결', '빠진 연결', '모듈을 넘는 정답 연결', '그 가운데 같음'],
    results.map((s) => [s.name, s.real, s.linked, s.same, s.other, s.missing, s.wrong, pct(s.other + s.wrong, s.linked), pct(s.missing, s.real), s.across, s.acrossSame]));
// 출시 기준(D8): 잘못된 연결 1% 이하, 빠진 연결 2% 이하, 둘 다 풀었는데 다른 곳을 가리킨 연결 0건.
const outside = results.filter((s) => share(s.other + s.wrong, s.linked) > 1 || share(s.missing, s.real) > 2 || s.other > 0).map((s) => s.name);
console.log(`\n${outside.length ? `D8 의 기준을 넘은 저장소: ${outside.join(', ')}` : 'D8 의 기준 안이다'}`);
process.exit(outside.length ? 1 : 0);
