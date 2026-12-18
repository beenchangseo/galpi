// Measures how long, and how slow, method queries are on a running server after a file edit.
// After applying an edit the server re-settles calls in the background. Queries meanwhile settle on the spot: same answers, slower.
// If the rows other files read are unchanged, only the edited file is re-settled; if they changed, files going through it are too. So two kinds of edit are measured.
// Usage: node settle-time.mjs <galpi binary> <repository copy> <index file> <file to edit> <name to ask@file>
// Appends an empty function to the end of a file in the copy and reverts it: once a non-exported function (body-only edit), once an exported one (changes rows other files read).
// The graph must change to know when the new graph answered. Never writes to the downloaded originals. Build the index first with `galpi index`.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { readAnswer } from './answer.mjs';

// If no slow query appears for this long (ms), everything is considered settled.
const QUIET = 1000;
const CAP = 180_000;
const [bin, root, db, file, spec] = process.argv.slice(2);
if (root.split(path.sep).includes('.corpus')) throw new Error('the downloaded originals are never edited; pass a copy');

const server = spawn(bin, ['serve', '--root', root, '--db', db], { stdio: ['pipe', 'pipe', 'inherit'] });
const waiting = new Map();
readline.createInterface({ input: server.stdout }).on('line', (line) => {
    const message = JSON.parse(line);
    waiting.get(message.id)?.(message);
    waiting.delete(message.id);
});
let next = 0;
const send = (message) => server.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
const request = (method, params) => new Promise((resolve) => {
    const id = ++next;
    waiting.set(id, resolve);
    send({ id, method, params });
});
const [name, at] = spec.split('@');
const ask = async () => {
    const started = performance.now();
    const answer = await request('tools/call', { name: 'find_symbol', arguments: { name, file: at, limit: 50 } });
    return [readAnswer(answer.result.content[0].text), performance.now() - started];
};
const middle = (times) => [...times].sort((a, b) => a - b)[Math.floor(times.length / 2)];
const ms = (n) => (n >= 100 ? n.toFixed(0) : n.toFixed(1));

await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'measure', version: '0' } });
send({ method: 'notifications/initialized' });
while ((await ask())[0].busy) await new Promise((resolve) => setTimeout(resolve, 100));
// The time of an answer from settled calls. Queries slower than four times this plus 0.5ms count as slow.
const calm = [];
for (let i = 0; i < 30; i++) calm.push((await ask())[1]);
const usual = middle(calm);
const slow = usual * 4 + 0.5;

const target = path.join(root, file);
const original = fs.readFileSync(target, 'utf8');
console.log(`\n### ${path.basename(root)}: \`${name}\` queries after editing \`${file}\` (MCP, times in ms)\n`);
console.log('| edit | usual query | until answered from the new graph | slow queries | slowest query | until fast again |');
console.log('| --- | --- | --- | --- | --- | --- |');
try {
    const edits = [
        ['append a non-exported function', `${original}\nfunction settleProbe(): void {}\n`],
        ['revert', original],
        ['append an exported function', `${original}\nexport function settleProbe(): void {}\n`],
        ['revert', original],
    ];
    for (const [label, content] of edits) {
        const before = (await ask())[0].revision;
        const saved = performance.now();
        fs.writeFileSync(target, content);
        let [reflected, count, worst, last] = [null, 0, 0, null];
        for (;;) {
            const [answer, took] = await ask();
            const now = performance.now() - saved;
            if (reflected === null && answer.revision !== before && !answer.busy) reflected = now;
            if (took > slow) [count, worst, last] = [count + 1, Math.max(worst, took), now];
            if (reflected !== null && now - (last ?? reflected) > QUIET) break;
            if (now > CAP) throw new Error(`did not finish within ${CAP / 1000}s`);
        }
        console.log(`| ${label} | ${ms(usual)} | ${ms(reflected)} | ${count} | ${count ? ms(worst) : '-'} | ${count ? ms(last) : '-'} |`);
    }
} finally {
    fs.writeFileSync(target, original);
    server.stdin.end();
}
