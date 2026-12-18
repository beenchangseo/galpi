// Asks a running server about a few definitions five times each and measures single-query time. Writes nothing to the repository.
// Usage: node query-time.mjs <galpi binary> <repository> <index file> <name[@file]...>
// If the same name is in several files, append a repository-relative path after @ to pick one. Otherwise a few files give an answer split per file, and more give only a list of definitions.
import { spawn } from 'node:child_process';
import readline from 'node:readline';
import { readAnswer } from './answer.mjs';

const [bin, root, db, ...specs] = process.argv.slice(2);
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
const ask = async (spec) => {
    const [name, file] = spec.split('@');
    const answer = await request('tools/call', { name: 'find_symbol', arguments: { name, limit: 50, ...(file ? { file } : {}) } });
    return answer.result.content[0].text;
};

await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'measure', version: '0' } });
send({ method: 'notifications/initialized' });
// Wait until the first check finishes.
while (readAnswer(await ask(specs[0])).busy) await new Promise((resolve) => setTimeout(resolve, 100));
console.log('| definition | median (ms) | max (ms) | response size (bytes) |\n| --- | --- | --- | --- |');
for (const spec of specs) {
    const times = [];
    let answer;
    for (let i = 0; i < 5; i++) {
        const started = performance.now();
        answer = await ask(spec);
        times.push(performance.now() - started);
    }
    times.sort((a, b) => a - b);
    const { several, parts } = readAnswer(answer);
    const shown = several ? `${spec} (definition list)` : parts ? `${spec} (answer over ${parts} files)` : spec;
    console.log(`| ${shown} | ${times[2].toFixed(1)} | ${times[4].toFixed(1)} | ${Buffer.byteLength(answer)} |`);
}
server.kill();
