// Truth side for properties: which declarations the TypeScript compiler gives each place a property is written, read or called.
// Usage: node properties-truth.mjs <repository folder> <output jsonl>
//   One line per place: file, line, name, what the place is (k: `use`, `key` of an object literal, `attribute`), declarations [file, line] in the repository (d), whether it is declared outside it (o). Places the compiler finds nothing for have neither.
//   Places are x.name, x['name'], keys of object patterns, keys of object literals and JSX attributes. A key of a literal is of the property of the type the literal is written for; only when there is none does the literal declare it.
// A file of several projects is read in the first of them, in path order. The repository's code is only read, never run.
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';

const ts = createRequire(new URL('./truth-ts/package.json', import.meta.url))('typescript');
const root = fs.realpathSync(path.resolve(process.argv[2]));
const out = fs.createWriteStream(path.resolve(process.argv[3]));
const inRepo = (p) => p.startsWith(root + '/') && !p.includes('/node_modules/');

function configs(dir, found = []) {
    for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
        if (e.isDirectory()) {
            if (e.name !== 'node_modules' && e.name !== '.git') configs(path.join(dir, e.name), found);
        } else if (/^tsconfig(\..+)?\.json$/.test(e.name)) found.push(path.join(dir, e.name));
    }
    return found;
}

const seen = new Set();
for (const config of configs(root).sort()) {
    const parsed = ts.getParsedCommandLineOfConfigFile(config, undefined, { ...ts.sys, onUnRecoverableConfigFileDiagnostic: () => {} });
    if (!parsed || parsed.fileNames.length === 0 || parsed.fileNames.every((file) => seen.has(fs.realpathSync(file)))) continue;
    const program = ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options, projectReferences: parsed.projectReferences });
    const checker = program.getTypeChecker();
    const line = (node) => {
        const file = node.getSourceFile();
        // Line feeds alone end a line, as in the engine.
        return file.text.slice(0, node.getStart(file)).split('\n').length;
    };
    for (const file of program.getSourceFiles()) {
        if (file.isDeclarationFile || !inRepo(file.fileName) || !/\.[cm]?[jt]sx?$/.test(file.fileName) || seen.has(file.fileName)) continue;
        seen.add(file.fileName);
        const starts = [0];
        for (let i = file.text.indexOf('\n'); i !== -1; i = file.text.indexOf('\n', i + 1)) starts.push(i + 1);
        const lineHere = (at) => {
            let [low, high] = [0, starts.length];
            while (high - low > 1) {
                const middle = (low + high) >> 1;
                if (starts[middle] <= at) low = middle;
                else high = middle;
            }
            return low + 1;
        };
        const add = (k, key, symbols) => {
            const found = symbols.flatMap((symbol) => symbol?.declarations ?? []);
            const d = new Set();
            let o = 0;
            for (const one of found) {
                const at = one.getSourceFile().fileName;
                if (!inRepo(at) || /\.d\.[cm]?ts$/.test(at)) o = 1;
                else d.add(JSON.stringify([path.relative(root, at), line(ts.getNameOfDeclaration(one) ?? one)]));
            }
            out.write(JSON.stringify({ file: path.relative(root, file.fileName), line: lineHere(key.getStart(file)), name: key.text, k, d: [...d].map((one) => JSON.parse(one)), ...(o && { o }) }) + '\n');
        };
        const of = (type, name) => (type?.isUnion() ? type.types : [type]).map((one) => one && checker.getPropertyOfType(one, name)).filter(Boolean);
        // `({ a } = x)` is read as an object literal too.
        const assigned = (node) => (ts.isParenthesizedExpression(node.parent) ? assigned(node.parent) : (ts.isBinaryExpression(node.parent) && node.parent.operatorToken.kind === ts.SyntaxKind.EqualsToken && node.parent.left === node) || (ts.isForOfStatement(node.parent) && node.parent.initializer === node));
        const named = (node) => node && (ts.isIdentifier(node) || ts.isStringLiteral(node) || ts.isPrivateIdentifier(node));
        const visit = (node) => {
            if (ts.isPropertyAccessExpression(node)) add('use', node.name, [checker.getSymbolAtLocation(node.name)]);
            else if (ts.isElementAccessExpression(node) && ts.isStringLiteral(node.argumentExpression)) add('use', node.argumentExpression, [checker.getSymbolAtLocation(node.argumentExpression)]);
            else if (ts.isBindingElement(node) && ts.isObjectBindingPattern(node.parent) && !node.dotDotDotToken && named(node.propertyName ?? node.name)) {
                const key = node.propertyName ?? node.name;
                add('use', key, of(checker.getTypeAtLocation(node.parent), key.text));
            } else if (ts.isObjectLiteralElementLike(node) && ts.isObjectLiteralExpression(node.parent) && named(node.name) && !assigned(node.parent)) {
                const type = checker.getContextualType(node.parent);
                const wanted = of(type, node.name.text);
                // Written for a type that could not be read: it is not known what the key is of.
                const dark = type && !wanted.length && type.flags & ts.TypeFlags.Any;
                add('key', node.name, wanted.length || dark ? wanted : [node.symbol ?? checker.getSymbolAtLocation(node.name)]);
            } else if (ts.isJsxAttribute(node) && ts.isIdentifier(node.name)) add('attribute', node.name, of(checker.getContextualType(node.parent), node.name.text));
            ts.forEachChild(node, visit);
        };
        visit(file);
    }
}
out.end();
