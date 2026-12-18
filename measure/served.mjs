// Asks a running server over MCP and measures the time from saving a file to an answer from the new graph.
// This is the refresh end point measured where the agent sees it: change notification, batching, applying and the query are all included.
// Usage: node served.mjs <galpi binary> <repository copy> <index file> <file to edit> <name that file exports>
// Edits a file in the copy and reverts it. Never writes to the downloaded originals.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { readAnswer } from './answer.mjs';

const ROUNDS = 10;
// With WAIT=500 the first edit waits that long (ms) after the server is ready. With 0 it comes right after, overlapping the server's rule compilation.
const WAIT = +(process.env.WAIT ?? 0);
const [bin, root, db, file, name] = process.argv.slice(2);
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
const ask = async () => {
    const answer = await request('tools/call', { name: 'find_symbol', arguments: { name, file, limit: 1 } });
    return readAnswer(answer.result.content[0].text);
};
const ms = (n) => n.toFixed(1);
const middle = (times) => [...times].sort((a, b) => a - b)[Math.floor(times.length / 2)];

await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'measure', version: '0' } });
send({ method: 'notifications/initialized' });
const started = performance.now();
let answer = await ask();
while (answer.busy) {
    await new Promise((resolve) => setTimeout(resolve, 50));
    answer = await ask();
}
const ready = performance.now() - started;
if (!answer.found) throw new Error(`no definition ${name} in ${file}`);

const target = path.join(root, file);
const original = fs.readFileSync(target, 'utf8');
const renamed = original.replace(new RegExp(`(export (?:abstract )?(?:class|function|const|interface|type|enum) ${name})\\b`), '$1__renamed');
if (renamed === original) throw new Error('found no declaration to rename');

await new Promise((resolve) => setTimeout(resolve, WAIT));
const times = { edit: [], revert: [] };
const asking = [];
try {
    for (let round = 0; round < ROUNDS; round++) {
        for (const [label, content, defined] of [['edit', renamed, false], ['revert', original, true]]) {
            const before = answer.revision;
            const saved = performance.now();
            fs.writeFileSync(target, content);
            // Ask until the graph snapshot changes and the answer matches the edited content. Re-linking is part of the same commit.
            do {
                const asked = performance.now();
                answer = await ask();
                asking.push(performance.now() - asked);
            } while (answer.revision === before || answer.found !== defined || answer.busy);
            times[label].push(performance.now() - saved);
        }
    }
} finally {
    fs.writeFileSync(target, original);
    server.stdin.end();
}

console.log(`\n### ${path.basename(root)}: running server, from saving a file to the new answer (MCP, ${ROUNDS} rounds each, times in ms)\n`);
console.log('| edit | file | first index done to answering | edit median | max | revert median | max | single query median |');
console.log('| --- | --- | --- | --- | --- | --- | --- | --- |');
console.log(`| rename export \`${name}\` | \`${file}\` | ${ms(ready)} | ${ms(middle(times.edit))} | ${ms(Math.max(...times.edit))} | ${ms(middle(times.revert))} | ${ms(Math.max(...times.revert))} | ${ms(middle(asking))} |`);
// SAMPLES=1 also prints the individual values. Used to see whether the first edit on a server started from an existing index is slower than later ones.
if (process.env.SAMPLES) console.log(`\n- individual values (ms): edit ${times.edit.map(ms).join(', ')} / revert ${times.revert.map(ms).join(', ')}`);
