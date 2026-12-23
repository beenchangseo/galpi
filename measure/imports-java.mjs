// Compares the Java imports the engine resolved with the result javac resolved.
// Usage: node measure/imports-java.mjs <truth folder> <index folder> <name>...
//   Reads: <truth folder>/<name>.imports.jsonl, <name>.files.jsonl (truth written by measure/truth-java.sh), <index folder>/<name>.sqlite (galpi index)
//   Writes: <index folder>/<name>.imports.diff.txt (lines that differ)
// Only files the truth read (why is "") are compared. The engine indexes every .java file on disk, so files the truth did not read are only counted.
// The truth writes an import pointing at a package (import a.b.*) as one line per folder holding files of that package. The engine writes one package name, so
// it is expanded to the folders of Java files that write that package in their package statement and whose folder matches the name, and compared. One folder is one link.
// A truth import with r false is one javac did not find or whose answer cannot be trusted (judge in Truth.java). It has no target.
//     When the engine linked such an import it is counted separately, not as a wrong link. The wrong links counting them are written too.
// The rate denominators are the same as measure/imports-go.mjs.
//     wrong links = (other target + truth outside the repository) / links the engine made (same + other target + truth outside the repository)
//     missing links = missing / truth links (same + other target + missing)
// The release criteria are checked only on repositories whose numbers are claimed (CLAIMED). If any of them exceeds the criteria, it exits with 1.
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
    const want = new Map(); // file → spec → { targets, r }
    for (const t of read(name, 'imports')) {
        if (!want.has(t.file)) want.set(t.file, new Map());
        const specs = want.get(t.file);
        if (!specs.has(t.spec)) specs.set(t.spec, { targets: new Set(), r: t.r });
        if (t.target !== null) specs.get(t.spec).targets.add(t.target);
    }
    const db = new DatabaseSync(path.join(indexDir, `${name}.sqlite`), { readOnly: true });
    const indexed = new Set(db.prepare("SELECT path FROM file WHERE path LIKE '%.java'").all().map((r) => r.path));
    // package name → folders holding files of that package. Only files whose folder matches the package statement (the same rule as the engine's JavaTypes).
    const folders = new Map();
    for (const { path: file, local } of db.prepare("SELECT f.path, e.local FROM export e JOIN file f ON f.id = e.file WHERE e.name = '' AND f.path LIKE '%.java'").all()) {
        const folder = folderOf(file);
        const tail = local.replaceAll('.', '/');
        if (!(folder === tail || folder.endsWith('/' + tail))) continue;
        if (!folders.has(local)) folders.set(local, new Set());
        folders.get(local).add(folder);
    }
    const got = new Map(); // file → spec → targets the engine pointed at
    for (const r of db.prepare(`SELECT f.path AS file, i.spec, t.path AS target, i.other FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target
                                 WHERE f.path LIKE '%.java' AND i.spec <> '' AND instr(i.local, '.') = 0`).all()) { // rows with an empty spec (type names looked up in the same package) or a dot in local (types reached through an import, or written with their package) are not import statements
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
            diffs.push(`file truth only\t${file}`);
            continue;
        }
        const engine = got.get(file) ?? new Map();
        s.specs += truths.size;
        for (const spec of truths.keys()) if (!engine.has(spec)) (s.specMissing++, diffs.push(`spec engine missed\t${file}\t${spec}`));
        for (const spec of engine.keys()) if (!truths.has(spec)) (s.specExtra++, diffs.push(`spec engine only\t${file}\t${spec}`));
        for (const spec of new Set([...truths.keys(), ...engine.keys()])) {
            const t = truths.get(spec) ?? { targets: new Set(), r: true };
            const e = engine.get(spec) ?? new Set();
            const note = (verdict, n) => n && diffs.push(`edge ${verdict}\t${file}\t${spec}\ttruth=${[...t.targets].join(',') || null}${t.r ? '' : '(r=false)'}\tengine=${[...e].join(',') || null}`);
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
print('Java: files and extracted imports',
    ['repository', 'files the truth read', 'of which missing in the engine', 'their truth links (not compared)', 'files only the engine read (not compared)', 'truth imports', 'missed by the engine', 'extracted only by the engine'],
    results.map((s) => [s.name, s.truthFiles, s.truthOnly, s.truthOnlyLinks, s.engineOnlyFiles, s.specs, s.specMissing, s.specExtra]));
print('Java: import links (one row per import statement in files the truth read, one per folder for packages)',
    ['repository', 'truth links', 'engine links', 'same', 'other target', 'missing', 'truth outside the repository', 'wrong links', 'missed links', 'imports the truth could not resolve (r=false)', 'of which the engine linked', 'wrong links including those'],
    results.map((s) => [s.name, s.real, s.linked, s.same, s.other, s.missing, s.wrong, pct(s.other + s.wrong, s.linked), pct(s.missing, s.real), s.unsure, s.unjudged,
        pct(s.other + s.wrong + s.unjudged, s.linked + s.unjudged)]));
// Release criteria: wrong links at most 1%, missing links at most 2%, and 0 links where both resolved but pointed to different places.
const fails = (s) => share(s.other + s.wrong, s.linked) > 1 || share(s.missing, s.real) > 2 || s.other > 0;
const outside = results.filter((s) => CLAIMED.has(s.name) && fails(s)).map((s) => s.name);
const unclaimed = results.filter((s) => !CLAIMED.has(s.name) && fails(s)).map((s) => s.name);
if (unclaimed.length) console.log(`\nrepositories without claimed numbers that miss the criteria: ${unclaimed.join(', ')}`);
console.log(`\n${outside.length ? `repositories missing the release criteria (at most 1% wrong, 2% missed, 0 other targets): ${outside.join(', ')}` : 'repositories with claimed numbers are within the release criteria (at most 1% wrong, 2% missed, 0 other targets)'}`);
process.exit(outside.length ? 1 : 0);
