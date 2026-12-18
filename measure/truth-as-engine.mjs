// Converts the truth into the engine's answer format (galpi calls output). Used to check that the grader (calls-compare.mjs) scores the truth itself with 0 wrong and 0 missing links.
// Usage: node truth-as-engine.mjs <truth jsonl> <output jsonl>
//   Convert <folder>/<name>.truth.jsonl to <folder>/<name>.calls.jsonl, then run node calls-compare.mjs <folder> <name>.
// Imitates an engine that resolved every truth link (declarations that are definitions or top-level variables). Those declarations are the file's definitions.
import fs from 'node:fs';

const [truthPath, outPath] = process.argv.slice(2);
const files = new Map(); // file → { symbols: name and line range → [name, first line, last line], calls: [line, name, called by bare name, linked definitions] }
const at = (file) => files.get(file) ?? files.set(file, { symbols: new Map(), calls: [] }).get(file);
for (const line of fs.readFileSync(truthPath, 'utf8').split('\n')) {
    if (!line) continue;
    const t = JSON.parse(line);
    const to = t.d.filter((d) => d[4] || d[7]).map((d) => [d[0], d[1], d[5], d[6]]);
    for (const [file, name, first, last] of to) at(file).symbols.set(`${name}\t${first}\t${last}`, [name, first, last]);
    at(t.f).calls.push([t.l, t.n, !!t.x, to]);
}
const rows = [...files].sort(([a], [b]) => (a < b ? -1 : 1)).map(([file, f]) => JSON.stringify({ file, symbols: [...f.symbols.values()], calls: f.calls }));
fs.writeFileSync(outPath, rows.join('\n') + '\n');
console.error(`${outPath}: ${rows.length} files`);
