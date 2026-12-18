// Measures, on one repository copy, the size of the answer for each name: answer bytes, call sites given with line numbers, bytes per site, response time.
// galpi is asked with default arguments and with snippets: false; CodeGraph with codegraph_explore and codegraph_callers (limit 60).
// Usage: GALPI=<binary> [CODEGRAPH=<binary>] node answer-size.mjs <repository copy> <name[@file]>...
//   Without CODEGRAPH only galpi is measured. CodeGraph's index (.codegraph/) must already exist in the copy; it is not built here.
// galpi's index (.galpi/) is created or updated in the copy. Never run this on the downloaded originals (.corpus/).
// Tool home folders live in a separate temporary folder and usage telemetry is off (same as measure/perf.mjs).
// CodeGraph starts after galpi is fully measured, because the galpi server notices the files CodeGraph writes in the copy (.codegraph/) as edits and adds a "refreshing" line to its answers.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import { readAnswer } from './answer.mjs';

const ASKS = 5;
const CAP_MS = 120_000;
const [given, ...specs] = process.argv.slice(2);
if (!given || !specs.length || !process.env.GALPI) {
    console.error('usage: GALPI=<binary> [CODEGRAPH=<binary>] node answer-size.mjs <repository copy> <name[@file]>...');
    process.exit(2);
}
const repo = fs.realpathSync(given);
if ([given, repo].some((dir) => path.resolve(dir).split(path.sep).includes('.corpus'))) throw new Error('never run on the downloaded originals; pass a copy');
const home = fs.mkdtempSync(path.join(os.tmpdir(), 'answer-size-'));
const env = { ...process.env, HOME: home, DO_NOT_TRACK: '1', CODEGRAPH_TELEMETRY: '0', CODEGRAPH_NO_UPDATE_CHECK: '1' };

const servers = [];
const connect = async (cmd, args) => {
    const server = spawn(cmd, args, { cwd: repo, env, stdio: ['pipe', 'pipe', 'ignore'] });
    servers.push(server);
    const waiting = new Map();
    readline.createInterface({ input: server.stdout }).on('line', (line) => {
        let message;
        try {
            message = JSON.parse(line);
        } catch {
            return;
        }
        waiting.get(message.id)?.(message);
        waiting.delete(message.id);
    });
    let next = 0;
    const send = (message) => server.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...message }) + '\n');
    const request = (method, params) => new Promise((resolve, reject) => {
        const id = ++next;
        const timer = setTimeout(() => (waiting.delete(id), reject(new Error(`${cmd}: no answer to ${method} within ${CAP_MS / 1000}s`))), CAP_MS);
        waiting.set(id, (message) => (clearTimeout(timer), resolve(message)));
        send({ id, method, params });
    });
    await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'measure', version: '0' } });
    send({ method: 'notifications/initialized' });
    return async (name, input) => {
        const answer = await request('tools/call', { name, arguments: input });
        if (answer.error || answer.result?.isError) throw new Error(`${name} ${JSON.stringify(input)}: ${JSON.stringify(answer.error ?? answer.result.content)}`);
        return answer.result.content.map((part) => part.text ?? '').join('\n');
    };
};

// The daemon CodeGraph started. serve keeps the daemon for 5 minutes after the client disconnects
const daemon = () => {
    try {
        const pid = JSON.parse(fs.readFileSync(path.join(repo, '.codegraph/daemon.pid'), 'utf8')).pid;
        return process.kill(pid, 0) && pid;
    } catch {
        return null;
    }
};
// Counts the sites in CodeGraph's answer given with line numbers. One line may list several line numbers (`a.ts:147, 248`), and import lines and lines in test files count as sites too
const codegraphSites = (text) => text.split('\n').filter((line) => line.startsWith('- ')).reduce((sum, line) => sum + (/:\s?`?(\d+(?:, \d+)*)/.exec(line)?.[1].split(', ').length ?? 0), 0);
const galpiSites = (text) => readAnswer(text).returned;

// Asks the questions for each name and collects the table rows. usable says whether the answer is worth measuring for size
const rows = new Map(specs.map((spec) => [spec, []]));
const measure = async (ask, questions, sites, usable = () => true) => {
    for (const spec of specs) {
        const [name, file] = spec.split('@');
        for (const [label, tool, input] of questions(name, file ? { file } : {})) {
            // The first answer is a warm-up request. Size is measured on that answer, time on the ASKS answers after it
            let text = await ask(tool, input);
            while (!usable(text)) {
                await new Promise((resolve) => setTimeout(resolve, 100));
                text = await ask(tool, input);
            }
            const times = [];
            for (let i = 0; i < ASKS; i++) {
                const started = performance.now();
                await ask(tool, input);
                times.push(performance.now() - started);
            }
            times.sort((a, b) => a - b);
            const [bytes, count] = [Buffer.byteLength(text), sites(text)];
            rows.get(spec).push(`| ${spec} | ${label} | ${bytes} | ${count} | ${count ? (bytes / count).toFixed(0) : '-'} | ${times[ASKS >> 1].toFixed(1)} |`);
        }
    }
};

const before = daemon();
try {
    const galpi = await connect(process.env.GALPI, ['serve', '--root', repo]);
    const asked = (name, at) => [
        ['galpi', 'find_symbol', { name, ...at }],
        ['galpi, snippets: false', 'find_symbol', { name, ...at, snippets: false }],
    ];
    await measure(galpi, asked, galpiSites, (text) => !readAnswer(text).busy);
    servers.pop().kill();
    if (process.env.CODEGRAPH) {
        const codegraph = await connect(process.env.CODEGRAPH, ['serve', '--mcp']);
        const asked = (name, at) => [
            ['codegraph_explore', 'codegraph_explore', { query: name }],
            ['codegraph_callers', 'codegraph_callers', { symbol: name, ...at, limit: 60 }],
        ];
        await measure(codegraph, asked, codegraphSites);
    }
    console.log('| name | question | answer (bytes) | call sites | per site (bytes) | median (ms) |\n| --- | --- | --- | --- | --- | --- |');
    for (const lines of rows.values()) console.log(lines.join('\n'));
} finally {
    for (const server of servers) server.kill();
    // Daemons that existed before this script started are not touched
    const pid = daemon();
    if (pid && pid !== before) process.kill(pid, 'SIGTERM');
    fs.rmSync(home, { recursive: true, force: true });
}
