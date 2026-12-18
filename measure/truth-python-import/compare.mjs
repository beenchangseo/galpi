// Compares the truth (pyright) with the Rust side as per-file link sets and emits tables and mismatching cases.
// Usage: node compare.mjs <out folder> <name>...
//   Reads: <name>.truth.jsonl, <name>.rust.jsonl   Writes: <name>.diff.txt
import fs from 'node:fs';
import path from 'node:path';

const [outDir, ...names] = process.argv.slice(2);
const read = (name, kind) => fs.readFileSync(path.join(outDir, `${name}.${kind}.jsonl`), 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
const pct = (n, d) => (d ? ((100 * n) / d).toFixed(2) + '%' : '-');
const row = (cells) => `| ${cells.join(' | ')} |`;
const print = (title, head, rows) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${rows.map(row).join('\n')}`);
const tally = () => ({ same: 0, missing: 0, extra: 0, star: 0, fallback: 0 });
// pyright retries an unresolved absolute import by the same name in the file's folder and the folders above it.
// With external packages not installed, that links to a repository folder or file with the same name as the package. Is this truth link one of those?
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
        // The truth side links from package import * to every module in that package folder. That is not counted as missing.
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

print('Files', ['repository', 'projects', 'files compared', 'only in Rust', 'only in pyright', 'files with syntax errors', 'import statements'],
    results.map(({ name, s }) => [name, s.projects.size, s.files, s.rustOnly, s.truthOnly, s.broken, s.imports]));
for (const [mode, label] of [['scoped', 'per-project roots'], ['basic', 'repository folder as the only root']]) {
    print(`Links (${label})`, ['repository', 'truth links', 'same', 'missing', 'links pyright did not resolve', 'wrong links', 'missing links', 'left out of truth: wrongly linked to a folder with the same name', 'left out of truth: linked only through import *'],
        results.map(({ name, s }) => { const t = s[mode]; return [name, t.same + t.missing, t.same, t.missing, t.extra, pct(t.extra, t.same + t.extra), pct(t.missing, t.same + t.missing), t.fallback, t.star]; }));
}
print('Other', ['repository', 'relative import links resolved directly by file position', 'undecided links (name in several projects)', 'unresolved imports that may have missed a root'],
    results.map(({ name, s }) => [name, s.byPath, s.ambiguous, s.localUnresolved]));
