// Compares the truth (TypeScript) with the Rust side's results and prints tables and mismatches.
// Usage: node imports-compare.mjs <output folder> <name>...
//   Reads: <name>.truth.jsonl (link truth), <name>.files.jsonl (membership truth), <name>.rust.jsonl (Rust resolver only, optional), <name>.pipeline.jsonl (Rust end to end)
//   Writes: <name>.diff.txt, <name>.pipeline.diff.txt
import fs from 'node:fs';
import path from 'node:path';

const [outDir, ...names] = process.argv.slice(2);
const read = (name, kind) => fs.readFileSync(path.join(outDir, `${name}.${kind}.jsonl`), 'utf8').split('\n').filter(Boolean).map((l) => JSON.parse(l));
// Is it a file TypeScript compiles? Otherwise (css, svg, json, vue and so on) it is counted separately as a "non-code file".
const isCode = (p) => /\.[cm]?[jt]sx?$/.test(p);
const pct = (n, d) => (d ? ((100 * n) / d).toFixed(2) + '%' : '-');
const row = (cells) => `| ${cells.join(' | ')} |`;
const print = (title, head, rows) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${rows.map(row).join('\n')}`);

// The verdict for one case. truths are the truth candidates (one if a project is specified, otherwise the answers of every project the file belongs to).
function judge(truths, got) {
    const real = truths.filter(Boolean);
    if (got && real.includes(got)) return 'same';
    if (got && real.length) return 'wrong';
    if (got) return isCode(got) ? 'extraCode' : 'extraOther';
    return real.length ? 'missing' : 'neither';
}
const tally = () => ({ same: 0, wrong: 0, missing: 0, extraCode: 0, extraOther: 0, neither: 0 });
// wrong links = resolved code links that differ from the truth. missing links = truth links not resolved.
const wrongRate = (t) => pct(t.wrong + t.extraCode, t.same + t.wrong + t.extraCode);
const missRate = (t) => pct(t.missing, t.same + t.wrong + t.missing);
const edgeCells = (t) => [t.same + t.wrong + t.missing, t.same, t.wrong, t.missing, t.extraCode, wrongRate(t), missRate(t)];

// Rust resolver only: resolves the (project, file, import string) triples the truth side gave.
function resolverOnly(name, truth) {
    const rust = read(name, 'rust');
    if (truth.length !== rust.length) throw new Error(`${name}: line counts differ ${truth.length} vs ${rust.length}`);
    const manual = tally();
    const diffs = [];
    const byImport = new Map(); // file + import string → { truths, auto }
    const projectsOfFile = new Map();
    truth.forEach((t, i) => {
        const r = rust[i];
        if (r.file !== t.file || r.spec !== t.spec || r.project !== t.project) throw new Error(`${name}: line ${i} does not match`);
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
    let split = 0; // imports whose truth differs by project
    let twoFiles = 0; // of those, resolved to different files. If not 0, storing one link per import (one config file per file) has to be reconsidered.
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

// Rust end to end: finding files, extracting imports, finding config files and resolving were all done in Rust.
function endToEnd(name, truth) {
    const tsProjects = new Map(); // file → projects that compiled it
    for (const { project, file } of read(name, 'files')) {
        if (!tsProjects.has(file)) tsProjects.set(file, new Set());
        tsProjects.get(file).add(project);
    }
    const tsSpecs = new Map(); // file → import string → the projects' answers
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
    print('Rust resolver only: resolved with the config file specified (per config file)',
        ['repository', 'project', 'truth links', 'same', 'different', 'missing', 'code TS did not resolve', 'other files TS did not resolve', 'wrong links', 'missing links'],
        only.map(({ name, only: o }) => [name, o.projects, o.manual.same + o.manual.wrong + o.manual.missing, o.manual.same, o.manual.wrong, o.manual.missing, o.manual.extraCode, o.manual.extraOther, wrongRate(o.manual), missRate(o.manual)]));
    print('Rust resolver only: resolved without specifying the config file (per file and import string)',
        ['repository', 'files', 'files in several projects', 'imports whose answer differs by project', 'of those, resolved to different files', 'truth links', 'same', 'different', 'missing', 'code TS did not resolve', 'wrong links', 'missing links'],
        only.map(({ name, only: o }) => [name, o.files, o.multi, o.split, o.twoFiles, ...edgeCells(o.auto)]));
}
const e2e = results.filter((r) => r.e2e);
if (e2e.length) {
    print('Rust end to end: files and membership',
        ['repository', 'files TS compiled', 'files Rust found', 'TS only', 'Rust only', 'same project', 'different project', 'no project', '(strict) same', '(strict) different', '(strict) none'],
        e2e.map(({ name, e2e: s }) => [name, s.tsFiles, s.rustFiles, s.tsOnly, s.rustOnly, s.auto.owner.same, s.auto.owner.other, s.auto.owner.none, s.strict.owner.same, s.strict.owner.other, s.strict.owner.none]));
    print('Rust end to end: import extraction',
        ['repository', 'imports TS extracted', 'missed by Rust', 'extracted only by Rust'],
        e2e.map(({ name, e2e: s }) => [name, s.tsSpecs, s.specMissing, s.specExtra]));
    for (const [mode, label] of [['auto', 'nearest config file applied'], ['strict', 'strict']]) {
        print(`Rust end to end: links (${label})`,
            ['repository', 'truth links', 'same', 'different', 'missing', 'code TS did not resolve', 'wrong links', 'missing links'],
            e2e.map(({ name, e2e: s }) => [name, ...edgeCells(s[mode].edges)]));
    }
}
