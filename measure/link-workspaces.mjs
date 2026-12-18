// Links the repository's own workspace packages into node_modules.
// Of the links a package manager makes on install, only those for in-repository packages are made. No outside package is fetched and no install script runs.
// Usage: node link-workspaces.mjs <repository folder>
// ponytail: handles only the "folder/*" form of workspaces in package.json. Widen it when adding a repository using pnpm-workspace.yaml or other forms.
import fs from 'node:fs';
import path from 'node:path';

const root = path.resolve(process.argv[2]);
const field = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')).workspaces ?? [];
let made = 0;
for (const pattern of Array.isArray(field) ? field : (field.packages ?? [])) {
    if (!/^[^*]+\/\*$/.test(pattern)) throw new Error(`unsupported workspaces form: ${pattern}`);
    const base = path.join(root, pattern.slice(0, -2));
    for (const entry of fs.readdirSync(base, { withFileTypes: true })) {
        const manifest = path.join(base, entry.name, 'package.json');
        if (!entry.isDirectory() || !fs.existsSync(manifest)) continue;
        const { name } = JSON.parse(fs.readFileSync(manifest, 'utf8'));
        if (!name) continue;
        const link = path.join(root, 'node_modules', name);
        if (fs.existsSync(link)) continue;
        fs.mkdirSync(path.dirname(link), { recursive: true });
        fs.symlinkSync(path.relative(path.dirname(link), path.join(base, entry.name)), link);
        made++;
    }
}
console.error(`${path.basename(root)}: ${made} workspace links`);
