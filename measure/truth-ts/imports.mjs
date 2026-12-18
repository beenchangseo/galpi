// Truth side: emits, one line each, the imports the TypeScript compiler actually resolved per config file (project).
// Usage: node imports.mjs <repository folder> <links jsonl> <membership jsonl>
//   links: project, file, import string, resolved file.  membership: a project and the code files it compiled (including files without imports).
// All paths are relative to the repository folder. If outside the repository or inside node_modules, target is null.
import fs from 'node:fs';
import path from 'node:path';
import ts from 'typescript';

const root = fs.realpathSync(path.resolve(process.argv[2]));
const outPath = path.resolve(process.argv[3]);
const filesPath = path.resolve(process.argv[4]);
const rel = (p) => path.relative(root, p);
const inRepo = (p) => p.startsWith(root + '/') && !p.includes('/node_modules/');

function findConfigs(dir, acc = []) {
    for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
        if (e.isDirectory()) {
            if (e.name !== 'node_modules' && e.name !== '.git') findConfigs(path.join(dir, e.name), acc);
        } else if (/^tsconfig(\..+)?\.json$/.test(e.name)) acc.push(path.join(dir, e.name));
    }
    return acc;
}

const out = fs.createWriteStream(outPath);
const filesOut = fs.createWriteStream(filesPath);
const host = { ...ts.sys, onUnRecoverableConfigFileDiagnostic: () => {} };
let projects = 0, rows = 0;
for (const cfg of findConfigs(root).sort()) {
    const parsed = ts.getParsedCommandLineOfConfigFile(cfg, undefined, host);
    if (!parsed || parsed.fileNames.length === 0) continue;
    const program = ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options, projectReferences: parsed.projectReferences });
    let used = false;
    for (const sf of program.getSourceFiles()) {
        if (sf.isDeclarationFile || !inRepo(sf.fileName) || !/\.[cm]?[jt]sx?$/.test(sf.fileName)) continue;
        filesOut.write(JSON.stringify({ project: rel(cfg), file: rel(sf.fileName) }) + '\n');
        const seen = new Set();
        // sf.imports holds the strings of import, export from, import() and require() the compiler collected from this file.
        for (const lit of sf.imports ?? []) {
            if (lit.pos < 0 || seen.has(lit.text)) continue; // pos < 0 means the compiler inserted it (tslib, jsx runtime)
            seen.add(lit.text);
            const r = program.getResolvedModuleFromModuleSpecifier(lit, sf)?.resolvedModule;
            const target = r && inRepo(r.resolvedFileName) ? rel(r.resolvedFileName) : null;
            out.write(JSON.stringify({ project: rel(cfg), file: rel(sf.fileName), spec: lit.text, target }) + '\n');
            rows++;
            used = true;
        }
    }
    if (used) projects++;
}
await new Promise((done) => out.end(done));
await new Promise((done) => filesOut.end(done));
console.error(`${path.basename(root)}: ${projects} projects, ${rows} imports (typescript ${ts.version})`);
