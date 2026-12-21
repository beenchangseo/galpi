// Compares the engine's Rust import resolution (`use`, `pub use`, `mod`) with rust-analyzer's ground truth.
// Usage: node measure/imports-rust.mjs <output folder> <name>...     Called by measure/quality.sh with RUST=1.
//   Reads: <name>.imports.jsonl, <name>.files.jsonl (truth written by measure/truth-rust.sh), <name>.edges.jsonl (galpi edges)
//   Writes: <name>.imports.diff.txt (lines that differ)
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
    const want = new Map(); // file → spec → truth line
    for (const t of read(name, 'imports')) {
        if (!want.has(t.file)) want.set(t.file, new Map());
        want.get(t.file).set(t.spec, t);
    }
    const engine = new Map(read(name, 'edges').map((e) => [e.file, e]));
    const s = {
        truthFiles: truthFiles.size, truthOnly: 0, truthOnlyLinks: 0,
        engineOnly: files.filter((f) => f.why !== '' && engine.has(f.file)).length,
        specs: 0, specMissing: 0, specExtra: 0,
        same: 0, other: 0, missing: 0, wrong: 0, neither: 0,
    };
    const diffs = [];
    for (const file of truthFiles) {
        const e = engine.get(file);
        if (!e) {
            s.truthOnly++;
            s.truthOnlyLinks += [...(want.get(file)?.values() ?? [])].filter((t) => t.target !== null).length;
            diffs.push(`file truth only\t${file}`);
            continue;
        }
        const truths = want.get(file) ?? new Map();
        const got = new Map(e.imports.map((i) => [i.spec, i.to]));
        s.specs += truths.size;
        for (const spec of truths.keys()) if (!got.has(spec)) (s.specMissing++, diffs.push(`spec missed by engine\t${file}\t${spec}`));
        for (const spec of got.keys()) if (!truths.has(spec)) (s.specExtra++, diffs.push(`spec engine only\t${file}\t${spec}`));
        for (const spec of new Set([...truths.keys(), ...got.keys()])) {
            const t = truths.get(spec);
            const target = t?.target ?? null;
            const to = got.get(spec) ?? null;
            const verdict = to === null ? (target === null ? 'neither' : 'missing') : target === null ? 'wrong' : to === target ? 'same' : 'other';
            s[verdict]++;
            if (verdict !== 'same' && verdict !== 'neither') diffs.push(`edge ${verdict}\t${file}\t${spec}\ttruth=${target}\tengine=${to}`);
        }
    }
    fs.writeFileSync(path.join(outDir, `${name}.imports.diff.txt`), diffs.sort().join('\n') + '\n');
    return { name, ...s, linked: s.same + s.other + s.wrong, real: s.same + s.other + s.missing };
}

const results = names.map(compare);
print('Rust: files and import extraction',
    ['repository', 'files the truth read', 'of those, missing from the engine', 'their truth links (not compared)', 'files only the engine read (not compared)', 'truth imports', 'missed by the engine', 'extracted only by the engine'],
    results.map((s) => [s.name, s.truthFiles, s.truthOnly, s.truthOnlyLinks, s.engineOnly, s.specs, s.specMissing, s.specExtra]));
print('Rust: import links (one row per import path in files the truth read)',
    ['repository', 'truth links', 'engine links', 'same', 'other file', 'missing', 'truth is outside the repository', 'wrong links', 'missing links'],
    results.map((s) => [s.name, s.real, s.linked, s.same, s.other, s.missing, s.wrong, pct(s.other + s.wrong, s.linked), pct(s.missing, s.real)]));
const outside = results.filter((s) => share(s.other + s.wrong, s.linked) > 1 || share(s.missing, s.real) > 2 || s.other > 0).map((s) => s.name);
console.log(`\n${outside.length ? `repositories missing the release criteria: ${outside.join(', ')}` : 'within the release criteria'}`);
process.exit(outside.length ? 1 : 0);
