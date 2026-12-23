// Emits the files the engine linked Python imports to, in the shape measure/truth-python-import/compare.mjs reads.
// Usage: node imports-py-dump.mjs <index sqlite> <output jsonl>
//   That comparison checks them against the import target files pyright linked per file.
//   The engine uses only per-project roots, so basic and scoped get the same value.
import fs from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';

const [dbPath, outPath] = process.argv.slice(2);
const db = new DatabaseSync(dbPath, { readOnly: true });
// Rows the engine added to follow calls and type names (rows recording m.f as imported) are not import statements: the called name has a dot and the row is not a whole-module import. An import inside a function is kept as 'module:name', so only a dot after the colon counts.
const rows = db.prepare(`
    SELECT f.path AS file, i.spec, i.name, t.path AS target, i.other, d.path AS def, i.def_name
      FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target LEFT JOIN file d ON d.id = i.def_file
     WHERE f.path LIKE '%.py' AND NOT (instr(substr(i.local, instr(i.local, ':') + 1), '.') > 0 AND i.name <> '*')
     ORDER BY f.path`).all();
const files = new Map(db.prepare("SELECT path FROM file WHERE path LIKE '%.py' ORDER BY path").all().map((r) => [r.path, { targets: new Set(), star: new Set(), unresolved: new Set(), imports: 0 }]));
for (const r of rows) {
    const here = files.get(r.file);
    here.imports++;
    // Unindexed files (.pyi) are linked too. Namespace packages (folders) are not files, so they are left out.
    const target = r.target ?? (r.other && /\.pyi?$/.test(r.other) ? r.other : null);
    if (target) here.targets.add(target);
    else if (!r.other && !r.spec.startsWith('.')) here.unresolved.add(r.spec);
    // In from package import name, if name is a submodule, that module is linked too.
    if (r.def && r.def_name === '*' && r.name !== '*' && r.name !== '') here.targets.add(r.def);
    if (r.name === '*' && target && path.basename(target).startsWith('__init__.')) here.star.add(path.dirname(target));
}
const out = fs.createWriteStream(outPath);
for (const [file, here] of files) {
    const targets = [...here.targets].sort();
    out.write(JSON.stringify({ file, project: '', broken: false, basic: targets, scoped: targets, ambiguous: [], star_dirs: [...here.star], unresolved: [...here.unresolved], local_unresolved: [], by_path: 0, imports: here.imports }) + '\n');
}
out.end();
