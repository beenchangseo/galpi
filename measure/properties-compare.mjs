// Compares `galpi properties` with the compiler (properties-truth.mjs) for names picked from the truth.
// Usage: node properties-compare.mjs <galpi> <repository folder> <index file> <truth jsonl> [number of names, 150]
//   missed: the compiler has a declaration in the repository and galpi confirms none of them. wrong: galpi confirms a declaration the compiler does not give.
//   Places the compiler finds nothing for are counted apart: whether they are right is not known. So are keys of literals it finds written for no type (own): galpi may say it does not know the type.
//   Of literals in one list the compiler keeps the first; galpi names all, which is not counted as wrong. SHOW=1 prints the first of each.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import readline from 'node:readline';

const [galpi, repo, db, truth, count = '150'] = process.argv.slice(2);
const byName = new Map();
const literals = new Set();
for await (const row of readline.createInterface({ input: fs.createReadStream(truth) })) {
    const site = JSON.parse(row);
    if (!byName.has(site.name)) byName.set(site.name, new Map());
    const places = byName.get(site.name);
    const key = `${site.file}\t${site.line}`;
    const place = places.get(key) ?? places.set(key, { d: new Set(), o: false, k: site.k }).get(key);
    site.d.forEach((d) => place.d.add(d.join('\t')));
    place.o ||= !!site.o;
    place.dark ||= !site.d.length && !site.o;
    // What the compiler says declares it is a literal.
    if (site.k === 'key' && site.d.some((d) => d[0] === site.file && d[1] === site.line)) literals.add(`${key}\t${site.name}`);
}
const hash = (text) => [...text].reduce((all, letter) => (Math.imul(all, 31) + letter.charCodeAt(0)) >>> 0, 7);
const names = [...byName].filter(([name, places]) => /^[\w$]+$/.test(name) && !(name in {}) && [...places.values()].some((place) => place.d.size)).map(([name]) => name).sort((a, b) => hash(a) - hash(b) || (a < b ? -1 : 1)).slice(0, Number(count));
const empty = () => ({ places: 0, missed: 0, confirmed: 0, wrong: 0, undecided: 0, unlisted: 0, own: 0 });
const totals = { use: empty(), key: empty(), attribute: empty() };
const times = [];
const show = { missed: [], wrong: [] };
for (const row of execFileSync(galpi, ['properties', '--root', repo, '--db', db, ...names], { encoding: 'utf8', maxBuffer: 1 << 30 }).trim().split('\n')) {
    const answer = JSON.parse(row);
    times.push(answer.ms);
    const ours = new Map();
    for (const place of answer.places) {
        const key = `${place.file}\t${place.line}`;
        const known = ours.get(key) ?? ours.set(key, new Set()).get(key);
        place.of?.forEach((of) => known.add(of.join('\t')));
    }
    for (const [key, place] of byName.get(answer.name)) {
        const known = ours.get(key);
        const total = totals[place.k];
        const literal = (d) => literals.has(`${d}\t${answer.name}`);
        // Of the literals of one list the compiler keeps the first for all of them.
        const itself = place.k === 'key' && place.d.size && (place.d.has(key) || known?.has(key)) && [...place.d].every(literal);
        if (itself) total.own++;
        else if (place.d.size) {
            total.places++;
            if (!known) total.unlisted++;
            if (![...place.d].some((d) => known?.has(d))) {
                total.missed++;
                show.missed.push(`${place.k}\t${key}\t${answer.name}\t-> ${[...place.d].join(' | ')}\tgalpi ${known ? [...known].join(' | ') || 'unknown' : 'not listed'}`);
            }
        }
        if (!known?.size) continue;
        total.confirmed++;
        const beside = [...place.d].some((d) => known.has(d) && literal(d));
        if (place.dark) total.undecided++;
        else if (!(itself && known.has(key)) && ![...known].every((d) => place.d.has(d) || (beside && literal(d)))) {
            total.wrong++;
            show.wrong.push(`${place.k}\t${key}\t${answer.name}\tgalpi ${[...known].join(' | ')}\tcompiler ${[...place.d].join(' | ') || 'outside'}`);
        }
    }
}
times.sort((a, b) => a - b);
const percent = (part, whole) => `${((100 * part) / Math.max(whole, 1)).toFixed(2)}%`;
for (const [kind, total] of Object.entries(totals)) console.log(`${kind}: ${total.places} places; missed ${total.missed} (${percent(total.missed, total.places)}), of them not listed ${total.unlisted}; confirmed ${total.confirmed}, wrong ${total.wrong} (${percent(total.wrong, total.confirmed - total.undecided)}), not decided by the compiler ${total.undecided}${total.own ? `; written for no type ${total.own}` : ''}`);
console.log(`${names.length} names; ms median ${times[times.length >> 1]}, 95% ${times[Math.floor(times.length * 0.95)]}, most ${times.at(-1)}`);
if (process.env.SHOW) for (const [kind, rows] of Object.entries(show)) console.log(`${kind}:\n${rows.sort((a, b) => hash(a) - hash(b)).slice(0, Number(process.env.SHOW) || 40).join('\n')}`);
