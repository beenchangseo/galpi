// Extracts the call links other tools stored into one format. Read by measure/others-compare.mjs.
// Usage: node others-dump.mjs <codegraph|gortex|madar|galpi|galpi-all|galpi-one> <input> <output jsonl> [repository folder]
//   The input differs per tool:
//     codegraph: .codegraph/codegraph.db in the indexed folder
//     gortex:    the file gortex export --format graphml wrote
//     madar:     the out/graph.json madar generate wrote (the indexed folder as the fourth argument)
//     galpi:     the jsonl galpi calls wrote. Only resolved links
//     galpi-all: same input. Also the candidates answered as unresolved (every definition named like the name called through an operand)
//     galpi-one: same input. Also the unresolved ones with exactly one candidate
//   The first output line is {"files": [files the tool read]}; each following line is one link.
//     {"f": calling file, "l": line, "n": name at the call site (absent if unknown), "t": [definition file, name, first line, last line], "k": reason the tool attached}
//   Counted as calls: function calls, new, JSX, @F(). Included even if the tool recorded them as another link kind.
//   Links a tool made to names outside the repository or unresolved names are left out, since they do not point at a definition.
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const [tool, input, outPath, rootArg] = process.argv.slice(2);
const out = fs.createWriteStream(outPath);
const emit = async (row) => {
    if (!out.write(JSON.stringify(row) + '\n')) await new Promise((drained) => out.once('drain', drained));
};
// Links to a constructor are moved to its class. The truth resolves new F() and Python's F() to class F.
// A definition is [file, name, first line, last line]; classes maps a file to its class definitions.
const owner = (classes, t) => {
    if (t[1] !== 'constructor' && t[1] !== '__init__' && t[1] !== '__new__') return t;
    let best = null;
    for (const c of classes.get(t[0]) ?? []) {
        if (c[2] <= t[2] && t[3] <= c[3] && (!best || c[2] >= best[2])) best = c;
    }
    return best ?? t;
};

// SpannerCG is a fork of CodeGraph. Its local .spannercg/spannercg.db has the same nodes, edges and files tables.
if (tool === 'codegraph' || tool === 'spannercg') {
    const { DatabaseSync } = await import('node:sqlite');
    const db = new DatabaseSync(input, { readOnly: true });
    await emit({ files: db.prepare('SELECT path FROM files').all().map((r) => r.path) });
    const classes = new Map();
    for (const r of db.prepare("SELECT file_path f, name n, start_line s, end_line e FROM nodes WHERE kind = 'class'").iterate()) {
        if (!classes.has(r.f)) classes.set(r.f, []);
        classes.get(r.f).push([r.f, r.n, r.s, r.e]);
    }
    // Links meaning a call are calls, instantiates and decorates. @F() is recorded as decorates. JSX is in calls with synthesizedBy=jsx-render.
    // Other synthesizedBy values are links without a call site, such as callback registration, and are left out.
    const rows = db.prepare(`SELECT s.file_path f, e.line l, e.kind k, e.metadata m, t.file_path tf, t.name tn, t.kind tk, t.start_line ts, t.end_line te
        FROM edges e JOIN nodes s ON s.id = e.source JOIN nodes t ON t.id = e.target
        WHERE e.kind IN ('calls', 'instantiates', 'decorates') AND t.kind NOT IN ('import', 'file')`);
    for (const r of rows.iterate()) {
        const m = r.m ? JSON.parse(r.m) : {};
        if (m.synthesizedBy && m.synthesizedBy !== 'jsx-render') continue;
        await emit({ f: r.f, l: r.l, n: m.refName ?? m.via, t: owner(classes, [r.tf, r.tn, r.ts, r.te]), k: m.synthesizedBy ?? m.resolvedBy ?? r.k });
    }
} else if (tool === 'gortex') {
    // GraphML has one item per line. Read line by line instead of all at once.
    const text = (s) => s.replace(/&#(\d+);/g, (_, c) => String.fromCharCode(c)).replace(/&lt;/g, '<').replace(/&gt;/g, '>').replace(/&quot;/g, '"').replace(/&apos;/g, "'").replace(/&amp;/g, '&');
    const nodes = new Map();
    const edges = [];
    let cur = null;
    for await (const line of readline.createInterface({ input: fs.createReadStream(input) })) {
        let m;
    // Nodes from document titles carry quotes and angle brackets in their names, so the name is read to the end of the line.
        if ((m = /^\s*<node id="(.*)">\s*$/.exec(line))) cur = { node: text(m[1]) };
        else if ((m = /^\s*<edge id="[^"]*" source="(.*?)" target="(.*)">\s*$/.exec(line))) cur = { from: text(m[1]), to: text(m[2]) };
        else if ((m = /^\s*<data key="([^"]+)">(.*)<\/data>/.exec(line)) && cur) cur[m[1]] = text(m[2]);
        else if (/^\s*<\/node>/.test(line)) {
            nodes.set(cur.node, [cur.file_path, cur.name, Number(cur.start_line), Number(cur.end_line), cur.kind]);
            cur = null;
        } else if (/^\s*<\/edge>/.test(line)) {
            // await f() is recorded as spawns, JSX as renders_child. @F() is in calls too.
            // annotated is left out: it points to a node made per name, not to the decorator's definition.
            if (['calls', 'instantiates', 'renders_child', 'spawns'].includes(cur.edge_kind)) edges.push([cur.edge_file_path, Number(cur.edge_line), cur.to, cur.origin ?? '', cur.edge_kind]);
            cur = null;
        }
    }
    // Paths are prefixed with the repository name.
    const strip = (p) => p.slice(p.indexOf('/') + 1);
    const files = [];
    const classes = new Map();
    for (const n of nodes.values()) {
        if (n[4] === 'file') files.push(strip(n[0]));
        if (n[4] === 'type' || n[4] === 'class') {
            const f = strip(n[0]);
            if (!classes.has(f)) classes.set(f, []);
            classes.get(f).push([f, n[1], n[2], n[3]]);
        }
    }
    await emit({ files });
    // Targets that are not definitions: unresolved names, outside the repository, built-ins, modules and files.
    const unreal = new Set(['unresolved', 'external', 'builtin', 'module', 'import', 'file', 'doc', 'image', 'generic_param']);
    const skipped = new Map();
    for (const [f, l, to, origin, kind] of edges) {
        const t = nodes.get(to);
        // Links to definitions in another repository are left out too. That happens when one server indexes several repositories.
        const outside = t && f && t[0] && t[0].split('/')[0] !== f.split('/')[0];
        if (!t || unreal.has(t[4]) || !t[0] || !t[2] || !f || outside) {
            const why = !t ? 'no node' : outside ? 'other repo' : t[4];
            skipped.set(why, (skipped.get(why) ?? 0) + 1);
            continue;
        }
        // A Java constructor is named "<class>.<init>". The truth writes constructors by class name (item 5 at the top of Truth.java), so the name becomes that class name.
        await emit({ f: strip(f), l, t: owner(classes, [strip(t[0]), t[1].replace(/^([^.]+)\.<init>$/, '$1'), t[2], t[3]]), k: origin || kind });
    }
    console.error('gortex: links to targets that are not definitions (left out)', Object.fromEntries(skipped));
} else if (tool === 'madar') {
    const root = fs.realpathSync(rootArg);
    const rel = (p) => path.relative(root, p);
    const g = JSON.parse(fs.readFileSync(input, 'utf8'));
    await emit({ files: Object.keys(JSON.parse(fs.readFileSync(path.join(path.dirname(input), 'manifest.json'), 'utf8'))).map(rel) });
    const span = (s) => (/^L(\d+)(?:-L(\d+))?$/.exec(s ?? '') ?? []).slice(1).map(Number);
    const nodes = new Map();
    for (const n of g.nodes) {
        const [s, e] = span(n.source_location);
        // Nodes the tool made at calls to functions outside the repository are not definitions.
        if (n.id.endsWith('_external_call')) continue;
        if (n.source_file && s) nodes.set(n.id, [rel(n.source_file), n.label.replace(/\(\)$/, '').replace(/^\./, ''), s, e || s]);
    }
    const classes = new Map();
    for (const t of nodes.values()) {
        if (!classes.has(t[0])) classes.set(t[0], []);
        classes.get(t[0]).push(t);
    }
    for (const e of g.links) {
        if (e.relation !== 'calls' && e.relation !== 'renders') continue;
        const t = nodes.get(e.target);
        if (!t || !e.source_file) continue;
        await emit({ f: rel(e.source_file), l: span(e.source_location)[0], t: owner(classes, t), k: `${e.relation}:${e.confidence}` });
    }
} else if (tool === 'galpi' || tool === 'galpi-all' || tool === 'galpi-one') {
    const read = [];
    const byName = new Map(); // name → every definition with that name
    for await (const line of readline.createInterface({ input: fs.createReadStream(input) })) {
        const row = JSON.parse(line);
        read.push(row);
        for (const [n, first, last] of row.symbols) {
            if (!byName.has(n)) byName.set(n, []);
            byName.get(n).push([row.file, n, first, last]);
        }
    }
    await emit({ files: read.map((row) => row.file) });
    // Resolved links to another file carry no line. The target is the same-named definition bound at that file's top level (confirmed in src/query.rs).
    // Fill in that definition's line range to compare by the same rule as other tools. Same-named things inside other definitions (methods) are not targets.
    const symbolsOf = new Map(read.map((row) => [row.file, row.symbols]));
    const outer = ([file, name, first, last]) => {
        if (first != null) return [file, name, first, last];
        const all = symbolsOf.get(file) ?? [];
        const top = all.filter(([n, a, z]) => n === name && !all.some(([, a2, z2]) => a2 <= a && z <= z2 && (a2 < a || z < z2)));
        return top.length ? [file, name, Math.min(...top.map(([, a]) => a)), Math.max(...top.map(([, , z]) => z))] : [file, name, first, last];
    };
    for (const row of read) {
        const asked = new Set();
        for (const [l, n, lexical, targets] of row.calls) {
            for (const t of targets) await emit({ f: row.file, l, n, t: outer(t), k: 'confirmed' });
            if (tool === 'galpi' || lexical || targets.length || asked.has(n)) continue;
            asked.add(n);
            const named = byName.get(n) ?? [];
            if (tool === 'galpi-one' && named.length !== 1) continue;
            for (const t of named) await emit({ f: row.file, l, n, t, k: 'candidate' });
        }
    }
} else throw new Error(`unknown tool: ${tool}`);
await new Promise((done) => out.end(done));
