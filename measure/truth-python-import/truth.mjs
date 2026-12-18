// Truth side: emits the import target files pyright actually linked, per file.
// Usage: node truth.mjs <repository folder> <roots json> <output jsonl>
// Runs pyright once per project, with the project folder as the base and the other roots in the roots json as extra search paths.
// pyright config files are written in the output folder. Nothing is written to the downloaded repository.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

const root = fs.realpathSync(path.resolve(process.argv[2]));
const projects = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'));
const outPath = path.resolve(process.argv[4]);
const work = path.join(path.dirname(outPath), 'pyright', path.basename(root));
fs.mkdirSync(work, { recursive: true });
const pyright = fileURLToPath(new URL('../truth-py/node_modules/pyright/index.js', import.meta.url));
const abs = (rel) => path.join(root, rel);
const hidden = (rel) => rel.split('/').some((part) => part.startsWith('.') || part === 'node_modules' || part === '__pycache__');

const out = fs.createWriteStream(outPath);
let files = 0;
for (const [index, project] of projects.entries()) {
    if (project.files === 0) continue;
    const dir = abs(project.dir);
    const config = path.join(work, `${index}.json`);
    // include and exclude accept only paths relative to the config file.
    const here = path.relative(work, dir);
    fs.writeFileSync(config, JSON.stringify({
        include: [here],
        exclude: [...project.nested.map((n) => path.relative(work, abs(n))), `${here}/**/node_modules`, `${here}/**/__pycache__`, `${here}/**/.*`],
        typeCheckingMode: 'off',
        executionEnvironments: [{ root: dir, extraPaths: [...project.roots.slice(1), ...project.other_roots].map(abs) }],
    }, null, 2));
    const log = path.join(work, `${index}.txt`);
    const fd = fs.openSync(log, 'w');
    // The exit code is nonzero when there are diagnostics. Only the dependency output is used here.
    spawnSync(process.execPath, ['--max-old-space-size=8192', pyright, '--dependencies', '--verbose', '--level', 'error', '-p', config], { stdio: ['ignore', fd, fd] });
    fs.closeSync(fd);

    // Output shape:  <file path>\n Imports     N files\n    file:///...\n Imported by M files\n    file:///...
    let previous = '', file = null, collecting = false, targets = [];
    const flush = () => {
        if (!file) return;
        const rel = path.relative(root, file);
        // Emit only .py files belonging to this project. Files of inner projects are emitted when that project runs.
        const inside = (d) => d === '' ? !rel.startsWith('..') : rel.startsWith(d + '/');
        const mine = inside(project.dir) && rel.endsWith('.py') && !hidden(rel) && !project.nested.some(inside);
        if (mine) {
            const inRepo = targets.map((t) => path.relative(root, t)).filter((t) => !t.startsWith('..') && !hidden(t) && /\.pyi?$/.test(t));
            out.write(JSON.stringify({ file: rel, targets: [...new Set(inRepo)].sort() }) + '\n');
            files++;
        }
        file = null;
    };
    for await (const line of readline.createInterface({ input: fs.createReadStream(log) })) {
        if (line.startsWith(' Imports ')) {
            flush();
            file = path.resolve(work, previous);
            targets = [];
            collecting = true;
        } else if (line.startsWith(' Imported by ')) {
            collecting = false;
        } else if (collecting && line.startsWith('    file://')) {
            targets.push(fileURLToPath(line.trim()));
        } else if (!line.startsWith(' ')) {
            collecting = false;
        }
        previous = line;
    }
    flush();
}
await new Promise((done) => out.end(done));
console.error(`${path.basename(root)}: ${files} files seen by pyright`);
