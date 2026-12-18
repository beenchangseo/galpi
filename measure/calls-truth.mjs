// Truth side: emits which declaration the TypeScript compiler resolved each called name to (the call-link measurement).
// Usage: node calls-truth.mjs <repository folder> <output jsonl>
//   One line per call site: file, line, name, called by bare name (x), used only as JSX (j), declarations the compiler resolved (d).
//   A declaration is [file, name, line, kind, is a function or class definition, first line of the declaration, last line, is a top-level variable]; only in-repository ones are written.
//   Paths are relative to the repository folder. The last three are used by others-compare.mjs to match other tools' definitions.
// What counts as a call is the same as in the engine's rule files: f(), a.f(), new F(), new a.F(), f`..`, a.f`..`, <F />.
// If the called name is a destructured name (const { f } = x), the declaration of the property it took is written too: the destructuring site alone cannot tell which function was called.
// If it is a property of an object filled with shorthand properties ({ f }), that name's declaration is written too. In both places the syntax decides what value the declaration points at.
// When a file belongs to several config files (projects):
//   - bare-name calls collect the answers of all projects, because an import may resolve in one project and not another.
//   - calls through an operand use the first project's answer in path order, because they need type checking and doing it per project takes long.
//     Only sites where the first project found no declaration are checked again in the next project, so a file whose first config cannot resolve imports is not lost entirely.
// LOOSE=1 compiles with the bundler module resolution. Used only for auxiliary measurements.
//   node16 resolution treats extensionless relative imports as errors and does not resolve them. The engine links them if the file exists, since the file the import points at is really there.
//   Whether calls through such imports are right can only be decided with this setting's answer.
// The repository's code is only read, never run.
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';

// The compiler is the same version used to build the import truth (measure/truth-ts/package.json).
const ts = createRequire(new URL('./truth-ts/package.json', import.meta.url))('typescript');

const root = fs.realpathSync(path.resolve(process.argv[2]));
const outPath = path.resolve(process.argv[3]);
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

// Lines count only line feeds (\n), as the engine does. The compiler also counts lone \r and U+2028 as line breaks, shifting numbers in files that contain them.
const breaks = new WeakMap();
function lineAt(sf, pos) {
    let at = breaks.get(sf);
    if (!at) {
        at = [];
        for (let i = sf.text.indexOf('\n'); i !== -1; i = sf.text.indexOf('\n', i + 1)) at.push(i);
        breaks.set(sf, at);
    }
    let lo = 0;
    let hi = at.length;
    while (lo < hi) {
        const mid = (lo + hi) >> 1;
        if (at[mid] < pos) lo = mid + 1;
        else hi = mid;
    }
    return lo + 1;
}

const isFunction = (n) => !!n && (ts.isArrowFunction(n) || ts.isFunctionExpression(n) || ts.isClassExpression(n));
// Is it a function or class definition? Variables and properties count as definitions only when they hold a function or class directly.
function defines(d) {
    if (ts.isFunctionDeclaration(d) || ts.isMethodDeclaration(d) || ts.isMethodSignature(d) || ts.isClassDeclaration(d)) return true;
    if (ts.isFunctionExpression(d) || ts.isClassExpression(d)) return true;
    if (ts.isVariableDeclaration(d) || ts.isPropertyAssignment(d) || ts.isPropertyDeclaration(d)) return isFunction(d.initializer);
    // a.b = function () {} form (JavaScript)
    if (ts.isBinaryExpression(d)) return isFunction(d.right);
    return false;
}

// file → "line\tname\tcalled by bare name" → [flags, declaration ids...]. flags is RESOLVED plus OUTSIDE.
// Large repositories have millions of call sites, so only ids are stored, not objects.
const sites = new Map();
const RESOLVED = 1; // the compiler found a declaration
const OUTSIDE = 2; // there is a declaration outside the repository
const JSX = 4; // used as <F />
const CALLED = 8; // called as f(), new F(), f`..`
const declIds = new Map();
const decls = [];
const typed = new Set(); // files whose calls through an operand were already seen
const note = (site, fields) => {
    const decl = fields.join('\t');
    if (!declIds.has(decl)) {
        declIds.set(decl, decls.length);
        decls.push(decl);
    }
    const id = declIds.get(decl);
    if (!site.includes(id, 1)) site.push(id);
};
// Is it a top-level variable or an export default expression? If it does not hold a function directly, it is a "variable holding a value".
const holds = (d) => (ts.isVariableDeclaration(d) && ts.isSourceFile(d.parent?.parent?.parent ?? d)) || ts.isExportAssignment(d);
// The names passed as arguments in wrap(F) and a(b)(F) forms.
const wrapped = (e) => (ts.isCallExpression(e) ? [...wrapped(e.expression), ...e.arguments.flatMap((a) => (ts.isIdentifier(a) ? [a] : wrapped(a)))] : []);
let projects = 0;
const host = { ...ts.sys, onUnRecoverableConfigFileDiagnostic: () => {} };
for (const cfg of findConfigs(root).sort()) {
    const parsed = ts.getParsedCommandLineOfConfigFile(cfg, undefined, host);
    if (!parsed || parsed.fileNames.length === 0) continue;
    if (process.env.LOOSE) Object.assign(parsed.options, { moduleResolution: ts.ModuleResolutionKind.Bundler, module: ts.ModuleKind.ESNext });
    const program = ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options, projectReferences: parsed.projectReferences });
    const checker = program.getTypeChecker();
    let used = false;
    for (const sf of program.getSourceFiles()) {
        if (sf.isDeclarationFile || !inRepo(sf.fileName) || !/\.[cm]?[jt]sx?$/.test(sf.fileName)) continue;
        used = true;
        const file = rel(sf.fileName);
        const members = !typed.has(file);
        typed.add(file);
        if (!sites.has(file)) sites.set(file, new Map());
        const here = sites.get(file);
        const lineOf = (node) => lineAt(sf, node.getStart(sf));

        // export default wrap(F), const A = wrap(F) and const A = F are wrapped or renamed values, not definitions.
        // Other tools sometimes link such calls to F, so F's declaration is written too. If F is such a value again, follow it.
        const behind = (site, d, depth) => {
            const through = ts.isExportAssignment(d) ? d.expression : holds(d) && !defines(d) ? d.initializer : undefined;
            if (!through || depth > 4) return;
            for (const inner of ts.isIdentifier(through) ? [through] : wrapped(through)) {
                let target = checker.getSymbolAtLocation(inner);
                if (target && target.flags & ts.SymbolFlags.Alias) target = checker.getAliasedSymbol(target);
                for (const w of target?.declarations ?? []) {
                    const at = w.getSourceFile();
                    if (!inRepo(at.fileName)) continue;
                    const name = ts.getNameOfDeclaration(w);
                    note(site, [rel(at.fileName), name?.getText(at) ?? '', lineAt(at, (name ?? w).getStart(at)), ts.SyntaxKind[w.kind], 0, lineAt(at, w.getStart(at)), lineAt(at, w.getEnd()), 1]);
                    behind(site, w, depth + 1);
                }
            }
        };
        // If the property was filled in shorthand ({ f }), its declaration is not a definition. That name's declaration is written too.
        const filled = (d) => {
            if (!ts.isShorthandPropertyAssignment(d)) return [];
            let value = checker.getShorthandAssignmentValueSymbol(d);
            if (value && value.flags & ts.SymbolFlags.Alias) value = checker.getAliasedSymbol(value);
            return value?.declarations ?? [];
        };
        // The declaration of a destructured name (const { f } = x) is the destructuring site, not a definition. The declaration of the property it took is written too.
        const taken = (d) => {
            if (!ts.isBindingElement(d) || !ts.isObjectBindingPattern(d.parent) || d.dotDotDotToken) return [];
            const key = d.propertyName ?? d.name;
            if (!ts.isIdentifier(key)) return [];
            return (checker.getTypeAtLocation(d.parent).getProperty(key.text)?.declarations ?? []).flatMap((p) => [p, ...filled(p)]);
        };
        const add = (name, at, lexical, jsx = false) => {
            const key = `${lineOf(at)}\t${name.text}\t${lexical ? 1 : 0}`;
            // For calls through an operand, only sites where an earlier project found no declaration are checked again.
            if (!lexical && !members && (here.get(key)?.[0] ?? RESOLVED) & RESOLVED) return;
            if (!here.has(key)) here.set(key, [0]);
            const site = here.get(key);
            site[0] |= jsx ? JSX : CALLED;
            let symbol = checker.getSymbolAtLocation(name);
            if (symbol && symbol.flags & ts.SymbolFlags.Alias) symbol = checker.getAliasedSymbol(symbol);
            const declared = symbol?.declarations ?? [];
            for (const d of [...declared, ...declared.flatMap(filled), ...declared.flatMap(taken)]) {
                site[0] |= RESOLVED;
                const from = d.getSourceFile();
                if (!inRepo(from.fileName)) {
                    site[0] |= OUTSIDE;
                    continue;
                }
                const named = ts.getNameOfDeclaration(d);
                const line = lineAt(from, (named ?? d).getStart(from));
                note(site, [rel(from.fileName), named?.getText(from) ?? '', line, ts.SyntaxKind[d.kind], defines(d) ? 1 : 0, lineAt(from, d.getStart(from)), lineAt(from, d.getEnd()), holds(d) ? 1 : 0]);
                behind(site, d, 0);
            }
        };
        // Counted only when the callee is a single name or a.b form. The line matches the engine's: the line of a for new a.B(), otherwise the name's line.
        const callee = (e, isNew) => {
            if (ts.isIdentifier(e)) {
                if (isNew || e.text !== 'require') add(e, e, true);
            } else if (ts.isPropertyAccessExpression(e) && ts.isIdentifier(e.name)) add(e.name, isNew ? e : e.name, false);
        };
        const visit = (node) => {
            if (ts.isCallExpression(node)) callee(node.expression, false);
            else if (ts.isNewExpression(node)) callee(node.expression, true);
            else if (ts.isTaggedTemplateExpression(node)) callee(node.tag, false);
            else if ((ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) && ts.isIdentifier(node.tagName) && /^[A-Z]/.test(node.tagName.text)) {
                add(node.tagName, node.tagName, true, true);
            }
            ts.forEachChild(node, visit);
        };
        visit(sf);
    }
    if (used) projects++;
}

const out = fs.createWriteStream(outPath);
let rows = 0;
for (const [file, here] of [...sites].sort(([a], [b]) => (a < b ? -1 : 1))) {
    for (const [key, site] of here) {
        const [line, name, lexical] = key.split('\t');
        const found = site.slice(1).map((id) => {
            const [from, named, at, kind, isDefinition, first, last, top] = decls[id].split('\t');
            return [from, named || null, Number(at), kind, isDefinition === '1', Number(first), Number(last), Number(top)];
        });
        const row = { f: file, l: Number(line), n: name, x: Number(lexical), j: site[0] & JSX && !(site[0] & CALLED) ? 1 : 0, r: !!(site[0] & RESOLVED), o: !!(site[0] & OUTSIDE), d: found };
        if (!out.write(JSON.stringify(row) + '\n')) await new Promise((drained) => out.once('drain', drained));
        rows++;
    }
}
await new Promise((done) => out.end(done));
console.error(`${path.basename(root)}: ${projects} projects, ${sites.size} files, ${rows} call sites (typescript ${ts.version})`);
