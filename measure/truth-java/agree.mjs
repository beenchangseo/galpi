// Compares two truths of the same repository: one made with fewer library jars and one made with more.
// Usage: node measure/truth-java/agree.mjs <prefix with fewer> <prefix with more>
// The truth tool gives no answer (r=false) where an unknown type could change the answer (contract 9 in Truth.java).
// If that rule blocked everything, giving more jars keeps every answer already given, and answers appear only where there were none. Any changed answer is written out with its place.
import fs from 'node:fs';

const [less, more] = process.argv.slice(2);
const read = (file, key) => new Map(fs.readFileSync(file, 'utf8').split('\n').filter(Boolean).map((line) => [key(JSON.parse(line)), line]));
let failed = false;
for (const [kind, label, key] of [
    ['truth', '호출하는 곳', (t) => `${t.f}\t${t.l}\t${t.n}\t${t.x}`],
    ['imports', 'import', (t) => `${t.file}\t${t.spec}\t${t.target}`],
]) {
    const a = read(`${less}.${kind}.jsonl`, key);
    const b = read(`${more}.${kind}.jsonl`, key);
    const answered = (line) => line !== undefined && JSON.parse(line).r;
    const count = { same: 0, changed: 0, gained: 0, inside: 0, lost: 0, none: 0, missing: 0 };
    for (const [at, line] of a) {
        const other = b.get(at);
        if (other === undefined) count.missing++;
        else if (answered(line) && answered(other)) {
            if (line === other) count.same++;
            else if (count.changed++ < 20) console.log(`달라진 답 ${line}\n          ${other}`);
        } else if (answered(other)) {
            count.gained++;
            const row = JSON.parse(other);
            if (kind === 'truth' ? row.d.length : row.target !== null) count.inside++;
        } else if (answered(line)) {
            if (count.lost++ < 20) console.log(`사라진 답 ${line}`);
        } else count.none++;
    }
    for (const at of b.keys()) if (!a.has(at)) count.missing++;
    // For imports the target is part of the key. A line whose target was decided as an answer appeared counts as a line without a pair.
    console.error(`${label}: 둘 다 답이 있고 같음 ${count.same}, 둘 다 답이 있는데 다름 ${count.changed}, 답이 생김 ${count.gained}(저장소 안 ${count.inside}), 답이 사라짐 ${count.lost}, 둘 다 답 없음 ${count.none}, 한쪽에만 있는 줄 ${count.missing}`);
    if (count.changed || (kind === 'truth' && count.missing)) failed = true;
}
process.exit(failed ? 1 : 0);
