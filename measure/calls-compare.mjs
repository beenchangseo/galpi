// Compares the engine's call links with the TypeScript compiler's answer and writes tables and mismatched cases (the "call links" measurement).
// Usage: node calls-compare.mjs <folder> <name>...
//   Reads: <name>.truth.jsonl (ground truth from calls-truth.mjs), <name>.calls.jsonl (the engine's answer from galpi calls)
//                   If <name>.files.jsonl exists, the files the truth side read are the lines in that list with an empty reason (why) (Go). Otherwise they are the files with lines in the truth.
//   Writes: <name>.calls.diff.txt
// Call sites are told apart by file, line, name, and whether the call was bare. Only files both sides read are compared.
// A truth link is the compiler's called name resolved to a definition inside a file the engine indexed.
// Definitions are functions, classes and file top-level variables. When a variable wraps or renames a function, linking to that function counts as the same.
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const [dir, ...names] = process.argv.slice(2);
const lines = (name, kind) => readline.createInterface({ input: fs.createReadStream(path.join(dir, `${name}.${kind}.jsonl`)), crlfDelay: Infinity });
const pct = (n, d) => (d ? ((100 * n) / d).toFixed(2) + '%' : '-');
const row = (cells) => `| ${cells.join(' | ')} |`;
const print = (title, head, rows) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${rows.map(row).join('\n')}`);
const median = (sorted) => (sorted.length ? sorted[Math.floor((sorted.length - 1) / 2)] : '-');

async function compare(name) {
    // Engine: file → name → line ranges of definitions, call site → definitions linked as confirmed
    const symbols = new Map();
    const perName = new Map();
    const calls = new Map();
    for await (const line of lines(name, 'calls')) {
        const file = JSON.parse(line);
        const byName = new Map();
        for (const [symbol, first, last] of file.symbols) {
            if (!byName.has(symbol)) byName.set(symbol, []);
            byName.get(symbol).push([first, last]);
            perName.set(symbol, (perName.get(symbol) ?? 0) + 1);
        }
        symbols.set(file.file, byName);
        for (const [at, called, lexical, to] of file.calls) calls.set(`${file.file}\t${at}\t${called}\t${lexical ? 1 : 0}`, to);
    }
    const defined = ([file, symbol, at]) => symbols.get(file)?.get(symbol)?.some(([first, last]) => first <= at && at <= last);

    const group = () => ({ same: 0, otherDefinition: 0, otherFile: 0, missing: 0, extra: 0, neither: 0, missingWhy: {}, extraWhy: {} });
    const s = {
        tsFiles: 0, engineFiles: symbols.size, both: 0,
        // Confirmed links are counted separately for bare calls and calls through a receiver.
        lexical: group(), member: group(),
        // Candidate lists of calls made through a receiver and not confirmed
        memberListed: 0, memberNoCandidate: 0, memberUnread: 0, candidateCounts: [],
    };
    const count = (bag, key) => (bag[key] = (bag[key] ?? 0) + 1);
    const diffs = [];
    const seenFiles = new Set();
    const seenSites = new Set();
    const saw = (file) => {
        if (seenFiles.has(file)) return;
        seenFiles.add(file);
        s.tsFiles++;
        if (symbols.has(file)) s.both++;
    };
    // A file with no calls has no lines in the truth. If there is a list of read files, such files are counted too.
    if (fs.existsSync(path.join(dir, `${name}.files.jsonl`))) {
        for await (const line of lines(name, 'files')) {
            const read = JSON.parse(line);
            if (read.why === '') saw(read.file);
        }
    }
    for await (const line of lines(name, 'truth')) {
        const t = JSON.parse(line);
        saw(t.f);
        if (!symbols.has(t.f)) continue;
        const key = `${t.f}\t${t.l}\t${t.n}\t${t.x}`;
        seenSites.add(key);
        // Only function or class definitions inside files the engine indexed, and file top-level variables (and the functions they wrap), are truth links.
        const truths = t.d.filter(([file, , , , isDefinition, , , top]) => (isDefinition || top) && symbols.has(file));
        const show = () => `ts=${t.d.map((d) => `${d[0]}:${d[2]}:${d[1]}(${d[3]})`).join('|') || (t.r ? 'outside' : 'unresolved')}`;
        const to = calls.get(key) ?? [];
        const g = t.x ? s.lexical : s.member;
        const label = t.x ? '' : 'member ';
        if (to.length && truths.length) {
            // For each confirmed definition, the truth's declaration must lie inside its line range to match. When several are confirmed and any one is not in the truth, it is a mismatch.
            // A value written without a name after export default has no name on the compiler side. The engine calls it default.
            const hit = to.every(([file, symbol, first, last]) => truths.some((d) => d[0] === file && (d[1] ?? 'default') === symbol && (first == null || (first <= d[2] && d[2] <= last))));
            const verdict = hit ? 'same' : to.some(([file]) => truths.some((d) => d[0] === file)) ? 'otherDefinition' : 'otherFile';
            g[verdict]++;
            if (!hit) diffs.push(`${label}${verdict}\t${key}\tengine=${to.map((x) => `${x[0]}:${x[2] ?? ''}:${x[1]}`).join('|')}\t${show()}`);
        } else if (to.length) {
            g.extra++;
            // Why the truth has none: the compiler could not resolve it, outside the repository, not a definition (parameter, property and so on), a file the engine does not index
            const why = !t.r ? 'unresolved' : !t.d.length ? 'outside' : t.d.some((d) => symbols.has(d[0])) ? `value:${t.d[0][3]}` : 'unindexed';
            count(g.extraWhy, why);
            diffs.push(`${label}extra ${why}\t${key}\tengine=${to.map((x) => `${x[0]}:${x[2] ?? ''}:${x[1]}`).join('|')}\t${show()}`);
        } else if (!truths.length) g.neither++;
        else if (t.x) {
            g.missing++;
            // Why the engine did not link: no call recorded, a declaration not read as a definition, other (an import it could not follow and so on)
            const why = !calls.has(key) ? 'call not kept' : !truths.some(defined) ? `not a definition:${truths[0][3]}` : truths.some((d) => d[0] === t.f) ? 'same file' : 'other file';
            count(g.missingWhy, why);
            diffs.push(`missing ${why}\t${key}\t${show()}`);
        } else {
            // Called through a receiver and not confirmed. Answered as unconfirmed. Checks whether the candidate list holds the truth.
            g.missing++;
            if (!calls.has(key)) {
                s.memberUnread++;
                diffs.push(`member unread\t${key}\t${show()}`);
            } else if (truths.some(defined)) {
                s.memberListed++;
                s.candidateCounts.push(perName.get(t.n));
            } else {
                s.memberNoCandidate++;
                diffs.push(`member no candidate\t${key}\t${show()}`);
            }
        }
    }
    // Confirmed at sites only the engine read as calls. The truth side has no such site, so whether it is right cannot be told.
    s.unseen = 0;
    for (const [key, to] of calls) {
        if (!to.length || seenSites.has(key) || !seenFiles.has(key.slice(0, key.indexOf('\t')))) continue;
        s.unseen++;
        diffs.push(`engine only\t${key}\tengine=${to.map((x) => `${x[0]}:${x[2] ?? ''}:${x[1]}`).join('|')}`);
    }
    s.candidateCounts.sort((a, b) => a - b);
    fs.writeFileSync(path.join(dir, `${name}.calls.diff.txt`), diffs.sort().join('\n') + '\n');
    return s;
}

const results = [];
for (const name of names) results.push([name, await compare(name)]);
const why = (bag) => Object.entries(bag).sort((a, b) => b[1] - a[1]).map(([k, v]) => `${k} ${v}`).join(', ') || '-';

print('Files', ['repository', 'truth files', 'engine files', 'both'], results.map(([name, s]) => [name, s.tsFiles, s.engineFiles, s.both]));
// Wrong links = confirmed links that differ from the truth or have no truth. Missing links = truth links that were not confirmed.
// Sites the truth could not resolve (unresolved) cannot be judged right or wrong by the truth. The rate without them is given separately.
// Python's truth (pyright) cannot resolve many sites in packages that are not installed or in classes behind decorators.
const confirmed = (kind) => results.map(([name, s]) => {
    const g = s[kind];
    const wrong = g.otherDefinition + g.otherFile;
    const judged = g.extra - (g.extraWhy.unresolved ?? 0);
    return [name, g.same + wrong + g.missing, g.same, g.otherDefinition, g.otherFile, g.missing, g.extra,
        pct(wrong + g.extra, g.same + wrong + g.extra), pct(g.missing, g.same + wrong + g.missing), pct(wrong + judged, g.same + wrong + judged), ...(kind === 'lexical' ? [s.unseen] : [])];
});
const head = ['repository', 'truth links', 'same', 'other def in file', 'other file', 'missing', 'extra confirmed', 'wrong links', 'missing links', 'excluding unresolved'];
print('Bare calls', [...head, 'extra at unseen sites'], confirmed('lexical'));
print('Bare calls: mismatch reasons', ['repository', 'missing', 'extra confirmed'], results.map(([name, s]) => [name, why(s.lexical.missingWhy), why(s.lexical.extraWhy)]));
// Missing calls through a receiver are those answered as unconfirmed instead of confirmed.
print('Calls through a receiver: confirmed', head, confirmed('member'));
print('Calls through a receiver: extra confirmed reasons', ['repository', 'extra confirmed'], results.map(([name, s]) => [name, why(s.member.extraWhy)]));
print('Calls through a receiver: candidates for unconfirmed calls',
    ['repository', 'unconfirmed truth links', 'truth in candidates', 'truth not in candidates', 'not read as call', 'truth-in-candidates rate', 'median candidates', 'p90 candidates'],
    results.map(([name, s]) => [name, s.member.missing, s.memberListed, s.memberNoCandidate, s.memberUnread, pct(s.memberListed, s.member.missing),
        median(s.candidateCounts), s.candidateCounts.length ? s.candidateCounts[Math.floor(s.candidateCounts.length * 0.9)] : '-']));
