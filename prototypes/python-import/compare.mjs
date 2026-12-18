// 정답(pyright)과 Rust 쪽 결과를 파일별 연결 집합으로 대조해 표와 어긋난 사례를 낸다.
// 사용: node compare.mjs <out 폴더> <이름>...
//   읽는 것: <이름>.truth.jsonl, <이름>.rust.jsonl   쓰는 것: <이름>.diff.txt
import fs from 'node:fs';
import path from 'node:path';

const [outDir, ...names] = process.argv.slice(2);
const read = (name, kind) => fs.readFileSync(path.join(outDir, `${name}.${kind}.jsonl`), 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
const pct = (n, d) => (d ? ((100 * n) / d).toFixed(2) + '%' : '-');
const row = (cells) => `| ${cells.join(' | ')} |`;
const print = (title, head, rows) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${rows.map(row).join('\n')}`);
const tally = () => ({ same: 0, missing: 0, extra: 0, star: 0, fallback: 0 });
// pyright 는 못 푼 절대 import 를 그 파일의 폴더와 위 폴더들에서 같은 이름으로 다시 찾는다(문서의 6번 규칙).
// 바깥 패키지를 설치하지 않은 상태에서는 그 패키지와 이름이 같은 저장소 폴더나 파일로 잘못 이어진다. 그런 정답 연결인가.
const viaFallback = (file, target, unresolved) => {
    for (let dir = path.dirname(file); ; dir = path.dirname(dir)) {
        const prefix = dir === '.' ? '' : dir + '/';
        if (unresolved.some((spec) => { const first = prefix + spec.split('.')[0]; return target.startsWith(first + '/') || target === first + '.py' || target === first + '.pyi'; })) return true;
        if (dir === '.') return false;
    }
};

const results = names.map((name) => {
    const truth = new Map(read(name, 'truth').map((t) => [t.file, new Set(t.targets)]));
    const rust = read(name, 'rust');
    const s = { files: 0, rustOnly: 0, truthOnly: 0, broken: 0, imports: 0, ambiguous: 0, localUnresolved: 0, byPath: 0, projects: new Set(), basic: tally(), scoped: tally() };
    const diffs = [];
    const seen = new Set();
    for (const r of rust) {
        seen.add(r.file);
        const want = truth.get(r.file);
        if (!want) { s.rustOnly++; continue; }
        s.files++;
        s.projects.add(r.project);
        s.broken += r.broken ? 1 : 0;
        s.imports += r.imports;
        s.ambiguous += r.ambiguous.length;
        s.localUnresolved += r.local_unresolved.length;
        s.byPath += r.by_path;
        for (const a of r.ambiguous) diffs.push(`ambiguous\t${r.file}\t${a}`);
        for (const u of r.local_unresolved) diffs.push(`unresolved\t${r.file}\t${u}`);
        // 정답 쪽은 from 패키지 import * 를 그 패키지 폴더의 모든 모듈로 잇는다. 그것은 빠짐으로 세지 않는다.
        const viaStar = (target) => r.star_dirs.some((dir) => path.dirname(target) === dir || path.dirname(path.dirname(target)) === dir && path.basename(target).startsWith('__init__.'));
        for (const mode of ['basic', 'scoped']) {
            const got = new Set(r[mode]);
            for (const target of want) {
                if (got.has(target)) s[mode].same++;
                else if (viaStar(target)) s[mode].star++;
                else if (viaFallback(r.file, target, r.unresolved)) { s[mode].fallback++; diffs.push(`${mode} fallback\t${r.file}\t${target}`); }
                else { s[mode].missing++; diffs.push(`${mode} missing\t${r.file}\t${target}`); }
            }
            for (const target of got) if (!want.has(target)) { s[mode].extra++; diffs.push(`${mode} extra\t${r.file}\t${target}`); }
        }
    }
    s.truthOnly = [...truth.keys()].filter((f) => !seen.has(f)).length;
    fs.writeFileSync(path.join(outDir, `${name}.diff.txt`), diffs.sort().join('\n') + '\n');
    return { name, s };
});

print('파일', ['저장소', '프로젝트', '대조한 파일', 'Rust 에만 있음', 'pyright 에만 있음', '문법 오류 파일', 'import 문'],
    results.map(({ name, s }) => [name, s.projects.size, s.files, s.rustOnly, s.truthOnly, s.broken, s.imports]));
for (const [mode, label] of [['scoped', '프로젝트별 뿌리'], ['basic', '저장소 폴더만 뿌리']]) {
    print(`연결 (${label})`, ['저장소', '정답 연결', '같음', '빠짐', 'pyright 는 못 푼 연결', '잘못된 연결', '빠진 연결', '정답에서 뺀 것: 이름이 같은 폴더로 잘못 이은 것', '정답에서 뺀 것: import * 로만 이어진 것'],
        results.map(({ name, s }) => { const t = s[mode]; return [name, t.same + t.missing, t.same, t.missing, t.extra, pct(t.extra, t.same + t.extra), pct(t.missing, t.same + t.missing), t.fallback, t.star]; }));
}
print('그 밖', ['저장소', '파일 위치로 직접 푼 상대 import 연결', '확정하지 않은 연결(이름이 여러 프로젝트에 있음)', '못 풀었는데 뿌리를 놓쳤을 수 있는 import'],
    results.map(({ name, s }) => [name, s.byPath, s.ambiguous, s.localUnresolved]));
