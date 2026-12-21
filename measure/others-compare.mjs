// Compares several tools' call links against the TypeScript compiler's answer with the same yardstick.
// Usage: node others-compare.mjs <truth jsonl> <folder for mismatches> <name>=<links jsonl>[@reason,reason]...
//   Reasons after @ restrict the count to links the tool tagged with those reasons. Used to look separately at links a tool marks as certain.
//   The truth comes from calls-truth.mjs, the links from others-dump.mjs.
// Tools record calls on different lines and in different units, so one count is "file F calls definition D", not one call site.
//   Truth link: the compiler resolved a call in file F to a function or class definition in the repository. Several declarations of one symbol count once.
//   Tool link: the tool linked file F to definition T. Several calls count once.
//   The denominator is the same for every tool. Links in files a tool did not read count as missing for that tool.
//   Declarations in declaration files (.d.ts) are not counted as definitions.
// A tool's definition T equals declaration D when the file is the same and one of these holds:
//   - same name and overlapping line ranges;
//   - D is a variable or property and T starts inside that declaration and ends on the same line. Some tools link const A = wrap(function B() {}) to B.
// Calls are counted in four groups. A link mixing groups goes to the earlier group:
//   bare-name calls, JSX, calls through an operand, calls of variables holding values.
//   The last is when the compiler resolved to a top-level variable that does not hold a function directly (const A = memo(...)).
//   With the Go truth (measure/truth-go), calls through an operand are split in two, since the truth records the declaration kind:
//     calls through a package name (p.X()): the declaration is a package-level function, type or variable.
//     calls through an operand (v.M()): the declaration is a method, a method written in an interface, or a field. Sites where the truth gave no in-repository declaration go here too.
//   With the Java truth (measure/truth-java), constructor calls (new T(), this(), super()) are counted on their own: every declaration at such a site is a constructor or a type.
//     Sites where the truth gave no in-repository declaration (outside, unresolved) cannot be told apart as new, so they go to bare-name calls or calls through an operand.
// Tool links that differ from the truth are split in four. The first two are confirmed wrong; the last two cannot be decided by the compiler's answer.
//   other definition: the compiler resolved to another function or class definition in the repository.
//   outside: the compiler resolved to a declaration outside the repository (built-ins, installed packages).
//   unresolved: the compiler could not resolve the name (packages not installed).
//   resolved to a value: the compiler resolved to a value that does not hold a function directly (variable, parameter, property).
//     The tool may have followed the function held in that value, or linked to a definition that only shares the name.
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';

// Partition huge edge dumps (e.g. vscode galpi+candidates) into contiguous truth-order shards on disk
// so peak V8 heap stays bounded while preserving bit-for-bit identical tables and diff files.
const SHARD_THRESHOLD_BYTES = 64 * 1024 * 1024;
const SHARD_COUNT = 64;

const [truthPath, diffDir, ...specs] = process.argv.slice(2);
const read = (p) => readline.createInterface({ input: fs.createReadStream(p), crlfDelay: Infinity });
const pct = (n, d) => (d ? ((100 * n) / d).toFixed(2) + '%' : '-');
const LEXICAL = 1;
const JSX = 2;
const MEMBER = 4;
const DEFINED = 8; // the compiler resolved to a function or class definition in the repository
const OUTSIDE = 16;
const HELD = 32; // the compiler resolved to a value in the repository (variable, parameter, property)
const PACKAGE = 64;
const CONSTRUCTOR = 128;
const VALUE = 'value';
// Earlier groups win. In Java, a link whose same-named new appears both at resolved and unresolved sites counts as a constructor call.
const sides = [
    [CONSTRUCTOR, 'constructor calls', 'constructor'],
    [LEXICAL, 'bare-name calls', 'name'],
    [JSX, 'JSX', 'jsx'],
    [PACKAGE, 'calls through a package name', 'package'],
    [MEMBER, 'calls through an operand', 'member'],
];
const sideOf = (how) => sides.find(([bit]) => how & bit)[0];
const sideName = (how) => sides.find(([bit]) => how & bit)?.[2] ?? '-';
// The trailing Variable is the kind the Python truth (calls-truth.py) gives top-level variables.
const holders = new Set(['VariableDeclaration', 'PropertyDeclaration', 'PropertyAssignment', 'ExportAssignment', 'Variable']);
const ambient = (file) => /\.d\.[cm]?ts$/.test(file);
// Only truth-go uses these kind names.
const viaPackage = (t) => t.d.length > 0 && t.d.every((d) => d[3] === 'Func' || d[3] === 'Type' || d[3] === 'Var');
// Kind names of truth-java. For a type that declares no constructor, the type itself is written (item 5 at the top of Truth.java).
const built = new Set(['Constructor', 'Class', 'Interface', 'Enum', 'Record', 'Annotation']);
const viaNew = (t) => t.f.endsWith('.java') && t.d.length > 0 && t.d.every((d) => built.has(d[3]));

// Truth: file → { symbols, name → flags }
const truth = new Map();
for await (const line of read(truthPath)) {
    const t = JSON.parse(line);
    if (!truth.has(t.f)) truth.set(t.f, { symbols: new Map(), names: new Map() });
    const here = truth.get(t.f);
    const how = viaNew(t) ? CONSTRUCTOR : t.x ? (t.j ? JSX : LEXICAL) : viaPackage(t) ? PACKAGE : MEMBER;
    for (const d of t.d) if (ambient(d[0])) d[4] = false;
    here.names.set(t.n, (here.names.get(t.n) ?? 0) | how | (t.d.some((d) => d[4]) ? DEFINED : t.d.length ? HELD : 0) | (t.o ? OUTSIDE : 0));
    if (!t.d.length) continue;
    const key = t.d.map((d) => `${d[0]}:${d[2]}:${d[1]}`).join('|');
    const symbol = here.symbols.get(key);
    if (symbol) symbol.how |= how;
    else here.symbols.set(key, { decls: t.d, how });
}

const same = (t, d) => {
    if (t[0] !== d[0]) return false;
    if (t[2] == null) return t[1] === d[1];
    if (t[1] === d[1] && t[2] <= d[6] && d[5] <= t[3]) return true;
    // Unnamed declarations such as export default function () {} are named differently by each tool. Same start line means the same definition.
    if (d[1] == null && t[2] === d[5]) return true;
    return holders.has(d[3]) && d[5] <= t[2] && t[3] === d[6];
};

const truthOrder = [...truth.keys()];

const writeLine = (stream, text) => {
    if (stream.write(text)) return null;
    return new Promise((resolve) => stream.once('drain', resolve));
};

const evaluateFile = (f, here, files, byFile, s, byKind, diff) => {
    if (files.has(f)) s.both++;
    const all = [...(byFile.get(f)?.values() ?? [])];
    const targets = new Map(); // definition file → the tool's definitions
    for (const target of all) {
        if (!targets.has(target.t[0])) targets.set(target.t[0], []);
        targets.get(target.t[0]).push(target);
    }
    const declared = new Map(); // declaration file → [declaration, symbol]
    for (const symbol of here.symbols.values()) {
        for (const d of symbol.decls) {
            if (!declared.has(d[0])) declared.set(d[0], []);
            declared.get(d[0]).push([d, symbol]);
        }
        // Missing link: a truth link the tool does not have.
        let wanted = symbol.decls.filter((d) => d[4]);
        const side = wanted.length ? sideOf(symbol.how) : VALUE;
        if (!wanted.length) wanted = symbol.decls.filter((d) => d[7] && !ambient(d[0]));
        if (!wanted.length) continue;
        s[side].truth++;
        if (wanted.some((d) => (targets.get(d[0]) ?? []).some((target) => same(target.t, d)))) s[side].found++;
        else diff.write(`missing\t${side === VALUE ? VALUE : sideName(symbol.how)}\t${f}\t${wanted.map((d) => `${d[0]}:${d[2]}:${d[1]}(${d[3]})`).join('|')}\n`);
    }
    // Compare the tool's links with the truth one by one.
    for (const target of all) {
        const hits = (declared.get(target.t[0]) ?? []).filter(([d]) => same(target.t, d));
        let verdict;
        let side;
        let how = 0;
        if (hits.some(([d]) => d[4])) {
            verdict = 'agree';
            for (const [d, symbol] of hits) if (d[4]) how |= symbol.how;
            side = sideOf(how);
        } else if (hits.some(([d]) => d[7] && !ambient(d[0]))) {
            verdict = 'agree';
            side = VALUE;
        } else if (hits.length) verdict = 'local'; // matches a variable or parameter inside a function, or a declaration in a declaration file
        else {
            for (const name of target.names) how |= here.names.get(name) ?? 0;
            verdict = !how ? 'uncounted' : how & DEFINED ? 'wrong' : how & OUTSIDE ? 'outside' : how & HELD ? 'held' : 'unresolved';
            if (how) side = sideOf(how);
        }
        if (side) s[side][verdict]++;
        else s[verdict]++;
        for (const kind of target.kinds) {
            if (!byKind.has(kind)) byKind.set(kind, { agree: 0, wrong: 0, outside: 0, unresolved: 0, held: 0, local: 0, uncounted: 0 });
            byKind.get(kind)[verdict]++;
        }
        if (verdict !== 'agree' && verdict !== 'local') diff.write(`${verdict}\t${sideName(how)}\t${f}\t${target.t.join(':')}\t${[...target.kinds].join(',')}\n`);
    }
};

const addEdge = (byFile, e) => {
    if (!byFile.has(e.f)) byFile.set(e.f, new Map());
    const here = byFile.get(e.f);
    const key = e.t.join('\t');
    if (!here.has(key)) here.set(key, { t: e.t, names: new Set([e.t[1]]), kinds: new Set() });
    const target = here.get(key);
    if (e.n) target.names.add(e.n);
    target.kinds.add(e.k);
};

const rows = [];
for (const spec of specs) {
    const [label, source] = spec.split('=');
    const [edgesPath, only] = source.split('@');
    const kept = only && new Set(only.split(','));
    const tally = () => ({ truth: 0, found: 0, agree: 0, wrong: 0, outside: 0, unresolved: 0, held: 0 });
    const s = { both: 0, [LEXICAL]: tally(), [JSX]: tally(), [PACKAGE]: tally(), [MEMBER]: tally(), [CONSTRUCTOR]: tally(), [VALUE]: tally(), local: 0, uncounted: 0 };
    const byKind = new Map();
    const diff = fs.createWriteStream(path.join(diffDir, `${label}.diff.txt`));
    let files = null;
    const size = fs.statSync(edgesPath).size;
    if (size <= SHARD_THRESHOLD_BYTES || truthOrder.length <= 1) {
        const byFile = new Map(); // calling file → definition key → { t, names, kinds }
        for await (const line of read(edgesPath)) {
            const e = JSON.parse(line);
            if (e.files) {
                files = new Set(e.files);
                continue;
            }
            if (!truth.has(e.f)) continue;
            if (kept && !kept.has(e.k)) continue;
            addEdge(byFile, e);
        }
        for (const [f, here] of truth) evaluateFile(f, here, files, byFile, s, byKind, diff);
    } else {
        const shardCount = Math.min(SHARD_COUNT, truthOrder.length);
        const perShard = Math.ceil(truthOrder.length / shardCount);
        const fileShard = new Map();
        const shardFiles = Array.from({ length: shardCount }, () => []);
        for (let i = 0; i < truthOrder.length; i++) {
            const shard = Math.floor(i / perShard);
            fileShard.set(truthOrder[i], shard);
            shardFiles[shard].push(truthOrder[i]);
        }
        const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), 'galpi-compare-'));
        try {
            const shardPaths = Array.from({ length: shardCount }, (_, i) => path.join(tmpDir, `s${i}.jsonl`));
            const writers = shardPaths.map((p) => fs.createWriteStream(p));
            for await (const line of read(edgesPath)) {
                const e = JSON.parse(line);
                if (e.files) {
                    files = new Set(e.files);
                    continue;
                }
                const shard = fileShard.get(e.f);
                if (shard === undefined) continue;
                if (kept && !kept.has(e.k)) continue;
                const wait = writeLine(writers[shard], `${line}\n`);
                if (wait) await wait;
            }
            await Promise.all(writers.map((w) => new Promise((done) => w.end(done))));
            for (let i = 0; i < shardCount; i++) {
                const byFile = new Map();
                for await (const line of read(shardPaths[i])) {
                    if (!line) continue;
                    addEdge(byFile, JSON.parse(line));
                }
                for (const f of shardFiles[i]) evaluateFile(f, truth.get(f), files, byFile, s, byKind, diff);
            }
        } finally {
            fs.rmSync(tmpDir, { recursive: true, force: true });
        }
    }
    await new Promise((done) => diff.end(done));
    rows.push({ label, s, byKind, files: files.size });
}

const row = (cells) => `| ${cells.join(' | ')} |`;
const table = (title, head, body) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${body.map(row).join('\n')}`);
const side = (title, which) =>
    table(
        title,
        ['tool', 'truth links', 'found', 'missing links', 'tool links matching truth', 'other definition', 'outside', 'unresolved', 'resolved to a value', 'wrong links', 'including undecidable'],
        rows.map(({ label, s }) => {
            const t = s[which];
            const bad = t.wrong + t.outside;
            const open = t.unresolved + t.held;
            return [label, t.truth, t.found, pct(t.truth - t.found, t.truth), t.agree, t.wrong, t.outside, t.unresolved, t.held, pct(bad, t.agree + bad), pct(bad + open, t.agree + bad + open)];
        }),
    );
// The package-name and constructor groups are printed only for languages whose truth has such links (Go, Java).
for (const [bit, title] of sides) if ((bit !== PACKAGE && bit !== CONSTRUCTOR) || rows.some(({ s }) => s[bit].truth)) side(title, bit);
side('calls of variables holding values', VALUE);
table(
    'all four combined',
    ['tool', 'truth links', 'found', 'missing links', 'tool links matching truth', 'other definition and outside', 'unresolved and resolved to a value', 'wrong links', 'including undecidable'],
    rows.map(({ label, s }) => {
        const all = [LEXICAL, JSX, PACKAGE, MEMBER, CONSTRUCTOR, VALUE].map((which) => s[which]);
        const sum = (field) => all.reduce((n, t) => n + t[field], 0);
        const bad = sum('wrong') + sum('outside');
        const open = sum('unresolved') + sum('held');
        return [label, sum('truth'), sum('found'), pct(sum('truth') - sum('found'), sum('truth')), sum('agree'), bad, open, pct(bad, sum('agree') + bad), pct(bad + open, sum('agree') + bad + open)];
    }),
);
table(
    'links not counted',
    ['tool', 'files the tool read', 'files the compiler read', 'of those, read by the tool too', 'matches a variable or parameter inside a function', 'no call of that name on the truth side'],
    rows.map(({ label, s, files }) => [label, files, truth.size, s.both, s.local, s.uncounted]),
);
table(
    'by reason the tool attached',
    ['tool', 'reason', 'same', 'other definition', 'outside', 'unresolved', 'resolved to a value', 'wrong links', 'including undecidable'],
    rows.flatMap(({ label, byKind }) =>
        [...byKind]
            .sort(([a], [b]) => (a < b ? -1 : 1))
            .map(([kind, k]) => {
                const bad = k.wrong + k.outside;
                const open = k.unresolved + k.held;
                return [label, kind, k.agree, k.wrong, k.outside, k.unresolved, k.held, pct(bad, k.agree + bad), pct(bad + open, k.agree + bad + open)];
            }),
    ),
);
