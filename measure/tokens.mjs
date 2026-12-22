// Quantitative LLM token efficiency benchmark for galpi.
// Measures:
//   1. Fixed per-turn MCP schema tax (`initialize.instructions` + `tools/list`) across galpi and optional peer tools.
//   2. Stratified symbol-lookup response efficiency across 5 real-world categories per repository:
//      focused, long_def, homonym (>4 files), hub (>=40 confirmed callers), unconfirmed (dynamic receiver).
//   3. Exact line-by-line token breakdown inside galpi's response (header / def / source / confirmed / unconfirmed / cursor).
//   4. Head-to-head comparison against `rg + Read` (deterministic code-only baseline) and optional CodeGraph (`codegraph_explore` + `codegraph_callers`).
//
// Usage:
//   GALPI=<binary> [CODEGRAPH=<bin>] [GORTEX=<bin>] [MADAR=<bin>] [CORPUS=<dir>] [PER_CAT=5] \
//     node measure/tokens.mjs <output dir> [repo...]
//   node measure/tokens.mjs --self-check
import assert from 'node:assert/strict';
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import { readAnswer } from './answer.mjs';

const CAP_MS = 120_000;
const DEFAULT_REPOS = ['outline', 'py-sqlalchemy', 'go-prometheus', 'java-junit'];
const CATEGORIES = ['focused', 'long_def', 'homonym', 'hub', 'unconfirmed'];

// Deterministic, dependency-free code-aware BPE token estimator.
// Splits on identifier subwords (camelCase / snake_case / length), 3-digit number groups,
// punctuation clusters, and indentation/newline runs. Correlates closely with cl100k/o200k on code.
export function estimateTokens(text) {
    if (!text) return 0;
    let tokens = 0;
    const re = /[ \t]{2,}|\r?\n|[A-Za-z]+|[0-9]+|[^\sA-Za-z0-9]+|[ \t]/g;
    let m;
    while ((m = re.exec(text)) !== null) {
        const s = m[0];
        const c = s.charCodeAt(0);
        if (c === 10 || c === 13) {
            tokens += 1;
        } else if (c === 32 || c === 9) {
            // Indentation runs collapse into 1 token per ~4 spaces in modern BPE vocabularies.
            tokens += Math.max(1, Math.ceil(s.length / 4));
        } else if (c >= 48 && c <= 57) {
            // cl100k_base / o200k_base chunk digits up to 3 at a time.
            tokens += Math.ceil(s.length / 3);
        } else if ((c >= 65 && c <= 90) || (c >= 97 && c <= 122)) {
            // Split camelCase segments; long segments > 8 chars split further.
            const parts = s.match(/[A-Z]?[a-z]+|[A-Z]+(?=[A-Z][a-z]|$)/g) ?? [s];
            for (const p of parts) {
                tokens += p.length <= 8 ? 1 : Math.ceil(p.length / 6);
            }
        } else {
            // Punctuation / operator clusters: 1-2 chars per token.
            tokens += Math.ceil(s.length / 2);
        }
    }
    return tokens;
}

// Dissects a `find_symbol` plain-text response into exact byte & token buckets.
export function dissectGalpiReply(text) {
    const buckets = {
        header: '',
        defHeader: '',
        source: '',
        confirmed: '',
        unconfirmed: '',
        cursor: '',
    };
    const lines = text.split('\n');
    let section = 'top';
    let inUnconfirmed = false;

    for (let i = 0; i < lines.length; i++) {
        const raw = lines[i];
        const chunk = i < lines.length - 1 ? `${raw}\n` : raw;
        if (!chunk) continue;

        if (i === 0 && raw.startsWith('worktree ')) {
            buckets.header += chunk;
            continue;
        }
        if (section === 'top' && (raw.startsWith('refreshing: ') || raw.startsWith('analysis: ') || raw.startsWith('error '))) {
            buckets.header += chunk;
            continue;
        }
        if (/^".*" is defined in \d+ files/.test(raw) || /^no definition named "/.test(raw) || raw === 'similar names:') {
            buckets.header += chunk;
            section = 'list';
            continue;
        }
        if (raw.startsWith('more: ') || raw.startsWith('cursor ') || /^\d+ omitted\b/.test(raw) || /^  \d+ omitted\b/.test(raw)) {
            buckets.cursor += chunk;
            continue;
        }
        if (raw.startsWith('callers: ')) {
            buckets.confirmed += chunk;
            section = 'callers';
            inUnconfirmed = false;
            continue;
        }
        if (raw.startsWith('unconfirmed: ')) {
            buckets.unconfirmed += chunk;
            section = 'callers';
            inUnconfirmed = true;
            continue;
        }
        if (inUnconfirmed && raw.startsWith('  candidate ')) {
            buckets.unconfirmed += chunk;
            continue;
        }
        if (/^\d+\| /.test(raw) || /^\d+-\d+ unavailable: /.test(raw)) {
            buckets.source += chunk;
            section = 'source';
            continue;
        }
        // Definition header line (`path:10-20 kind Name` or `path: N definitions named ...`)
        if (/^\S.*:\d+-\d+ \S+/.test(raw) || /^\S.*: \d+ definitions named /.test(raw)) {
            buckets.defHeader += chunk;
            section = 'def';
            inUnconfirmed = false;
            continue;
        }
        if (section === 'callers') {
            if (inUnconfirmed) buckets.unconfirmed += chunk;
            else buckets.confirmed += chunk;
            continue;
        }
        // Fallback (e.g. `matches` / `similar` entries)
        buckets.defHeader += chunk;
    }

    const out = {};
    for (const [k, v] of Object.entries(buckets)) {
        out[k] = { bytes: Buffer.byteLength(v), tokens: estimateTokens(v) };
    }
    return out;
}

// Extracts (file, line) pairs from CodeGraph's markdown-style caller/explore responses.
export function parseCodegraphSites(text) {
    const sites = [];
    for (const line of text.split('\n')) {
        if (!line.startsWith('- ')) continue;
        // Examples: `- `src/a.ts`:147, 248`, `- src/a.ts:42 (...)`, `- `foo` (src/a.ts:12)`
        const m1 = /^- `?([^\s`:()]+\.[A-Za-z0-9]+)`?:\s*`?(\d+(?:,\s*\d+)*)`?/.exec(line);
        if (m1) {
            for (const n of m1[2].split(/,\s*/)) sites.push([m1[1], Number(n)]);
            continue;
        }
        const m2 = /\(([^\s():]+\.[A-Za-z0-9]+):(\d+(?:,\s*\d+)*)\)/.exec(line);
        if (m2) {
            for (const n of m2[2].split(/,\s*/)) sites.push([m2[1], Number(n)]);
            continue;
        }
        // Fallback matching measure/answer-size.mjs
        const m3 = /:\s?`?(\d+(?:, \d+)*)/.exec(line);
        if (m3) {
            for (const n of m3[1].split(', ')) sites.push(['', Number(n)]);
        }
    }
    return sites;
}

// Extracts confirmed (file, line) pairs from galpi's plain-text reply.
export function parseGalpiConfirmedSites(text) {
    const sites = [];
    let currentFile = null;
    let inCallers = false;
    let inUnconfirmed = false;
    for (const raw of text.split('\n')) {
        if (raw.startsWith('callers: ')) {
            inCallers = true;
            inUnconfirmed = false;
            currentFile = null;
            continue;
        }
        if (raw.startsWith('unconfirmed: ')) {
            inUnconfirmed = true;
            currentFile = null;
            continue;
        }
        if (raw.startsWith('more: ') || raw.startsWith('cursor ') || /^\d+ omitted/.test(raw) || /^\S.*:\d+-\d+ \S+/.test(raw)) {
            inCallers = false;
            inUnconfirmed = false;
            currentFile = null;
            continue;
        }
        if (!inCallers || inUnconfirmed) continue;
        const inlineCall = /^  call (\S+):(\d+)\b/.exec(raw);
        if (inlineCall) {
            sites.push([inlineCall[1], Number(inlineCall[2])]);
            continue;
        }
        const siteLine = /^  (\d+)\s/.exec(raw);
        if (siteLine && currentFile) {
            sites.push([currentFile, Number(siteLine[1])]);
            continue;
        }
        if (raw && !raw.startsWith('  ')) {
            currentFile = raw.trim();
        }
    }
    return sites;
}

// Deterministic `rg -n '\b<name>\b'` + `Read(defFile)` simulation over indexed code files.
export function simulateRgAndRead(repoDir, indexedFiles, name, defFile, defStart, defEnd) {
    const escaped = name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
    const re = new RegExp(`\\b${escaped}\\b`);
    const matchedLines = [];
    const matchedFiles = new Set();

    for (const rel of indexedFiles) {
        let content;
        try {
            content = fs.readFileSync(path.join(repoDir, rel), 'utf8');
        } catch {
            continue;
        }
        if (!content.includes(name)) continue;
        const lines = content.split('\n');
        for (let i = 0; i < lines.length; i++) {
            if (re.test(lines[i])) {
                matchedFiles.add(rel);
                const clipped = lines[i].trim().slice(0, 200);
                matchedLines.push(`${rel}:${i + 1}:${clipped}`);
            }
        }
    }

    const fullText = matchedLines.join('\n');
    const cap200Text = matchedLines.slice(0, 200).join('\n');

    // Realistic Read of the definition file: at least an 80-line window covering [defStart-10, defEnd+10].
    let readText = '';
    try {
        const defLines = fs.readFileSync(path.join(repoDir, defFile), 'utf8').split('\n');
        const from = Math.max(0, defStart - 11);
        const to = Math.min(defLines.length, Math.max(defEnd + 10, from + 80));
        readText = defLines.slice(from, to).map((l, idx) => `${from + idx + 1}| ${l}`).join('\n');
    } catch {
        readText = '';
    }

    const rgTokensFull = estimateTokens(fullText);
    const rgTokensCap200 = estimateTokens(cap200Text);
    const readDefTokens = estimateTokens(readText);

    return {
        rgMatches: matchedLines.length,
        rgFiles: matchedFiles.size,
        rgBytesFull: Buffer.byteLength(fullText),
        rgTokensFull,
        rgBytesCap200: Buffer.byteLength(cap200Text),
        rgTokensCap200,
        readDefBytes: Buffer.byteLength(readText),
        readDefTokens,
        totalBytesCap200: Buffer.byteLength(cap200Text) + Buffer.byteLength(readText),
        totalTokensCap200: rgTokensCap200 + readDefTokens,
        totalTokensFull: rgTokensFull + readDefTokens,
    };
}

function selfCheck() {
    assert.ok(estimateTokens('hello world') >= 2);
    assert.ok(estimateTokens('src/vs/base/common/lifecycle.ts:120-145 method DisposableStore.add') > 10);

    const sample = [
        'worktree /tmp/repo @ 123456789abc.deadbeef.1',
        'src/a.ts:10-12 function greet',
        '10| export function greet(name: string) {',
        '11|   return `hi ${name}`;',
        '12| }',
        'callers: 2 confirmed, 1 unconfirmed',
        'src/b.ts',
        '  5 main | greet("world");',
        '  9 helper | greet("galpi");',
        'unconfirmed: the receiver\'s type is unknown; 2 definitions are named greet',
        '  candidate src/a.ts:10 function',
        '  candidate src/c.ts:4 method in Greeter',
        'src/d.ts',
        '  14 run | obj.greet();',
        'more: 3 omitted; cursor 5:3:abcd.1234',
    ].join('\n') + '\n';

    const d = dissectGalpiReply(sample);
    const sumBytes = Object.values(d).reduce((a, b) => a + b.bytes, 0);
    assert.equal(sumBytes, Buffer.byteLength(sample), 'dissectGalpiReply must account for every byte');
    assert.ok(d.header.bytes > 0 && d.defHeader.bytes > 0 && d.source.bytes > 0 && d.confirmed.bytes > 0 && d.unconfirmed.bytes > 0 && d.cursor.bytes > 0);

    const conf = parseGalpiConfirmedSites(sample);
    assert.deepEqual(conf, [['src/b.ts', 5], ['src/b.ts', 9]]);

    const cgSample = '- `src/b.ts`:5, 9\n- src/x.ts:22 (call)\n- `foo` (src/y.ts:7)\n';
    assert.deepEqual(parseCodegraphSites(cgSample), [['src/b.ts', 5], ['src/b.ts', 9], ['src/x.ts', 22], ['src/y.ts', 7]]);

    console.log('tokens.mjs self-check: OK');
}

if (process.argv.includes('--self-check')) {
    selfCheck();
    process.exit(0);
}

// --- Benchmark runner ---

const [outDirArg, ...repoArgs] = process.argv.slice(2);
if (!outDirArg || !process.env.GALPI) {
    console.error('usage: GALPI=<binary> [CODEGRAPH=<bin>] [GORTEX=<bin>] [MADAR=<bin>] node measure/tokens.mjs <output dir> [repo...]');
    process.exit(2);
}
const outDir = path.resolve(outDirArg);
fs.mkdirSync(outDir, { recursive: true });
const corpusDir = path.resolve(process.env.CORPUS || path.join(path.dirname(new URL(import.meta.url).pathname), '../.corpus'));
const repos = repoArgs.length ? repoArgs : DEFAULT_REPOS;
const perCat = Number(process.env.PER_CAT || 5);
const galpiBin = path.resolve(process.env.GALPI);
const codegraphBin = process.env.CODEGRAPH ? path.resolve(process.env.CODEGRAPH) : null;
const gortexBin = process.env.GORTEX ? path.resolve(process.env.GORTEX) : null;
const madarBin = process.env.MADAR || null;

function copyRepo(src, dst) {
    try {
        execFileSync('cp', ['-cR', src, dst], { stdio: 'ignore' });
    } catch {
        execFileSync('cp', ['-R', src, dst], { stdio: 'ignore' });
    }
}

async function connectMcp(cmd, args, cwd, env) {
    const proc = spawn(cmd, args, { cwd, env, stdio: ['pipe', 'pipe', 'pipe'] });
    const waiting = new Map();
    readline.createInterface({ input: proc.stdout }).on('line', (line) => {
        let msg;
        try {
            msg = JSON.parse(line);
        } catch {
            return;
        }
        if (msg.id !== undefined && waiting.has(msg.id)) {
            waiting.get(msg.id)(msg);
            waiting.delete(msg.id);
        }
    });
    let next = 0;
    const send = (msg) => proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...msg }) + '\n');
    const request = (method, params) => new Promise((resolve, reject) => {
        const id = ++next;
        const timer = setTimeout(() => {
            waiting.delete(id);
            reject(new Error(`${cmd} ${args.join(' ')}: timeout on ${method}`));
        }, CAP_MS);
        waiting.set(id, (msg) => {
            clearTimeout(timer);
            resolve(msg);
        });
        send({ id, method, params });
    });

    const init = await request('initialize', {
        protocolVersion: '2025-11-25',
        capabilities: {},
        clientInfo: { name: 'galpi-tokens-bench', version: '1.0' },
    });
    send({ method: 'notifications/initialized' });
    const toolsList = await request('tools/list', {});

    const call = async (name, input) => {
        const t0 = performance.now();
        const res = await request('tools/call', { name, arguments: input });
        const ms = performance.now() - t0;
        if (res.error || res.result?.isError) {
            throw new Error(`${name}(${JSON.stringify(input)}): ${JSON.stringify(res.error ?? res.result.content)}`);
        }
        const text = (res.result?.content ?? []).map((c) => c.text ?? '').join('\n');
        return { text, ms };
    };
    const close = () => {
        try { proc.kill('SIGTERM'); } catch {}
    };
    return {
        instructions: init.result?.instructions ?? '',
        tools: toolsList.result?.tools ?? [],
        call,
        close,
    };
}

function stopCodegraphDaemon(repoDir) {
    try {
        const pid = JSON.parse(fs.readFileSync(path.join(repoDir, '.codegraph/daemon.pid'), 'utf8')).pid;
        if (pid) process.kill(pid, 'SIGTERM');
    } catch {}
}

// Probe fixed schema tax (`initialize.instructions` + `tools/list`) on an empty temp git repo.
async function measureFixedTax(baseEnv) {
    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'gp-tax-'));
    const home = path.join(tmp, 'home');
    const repo = path.join(tmp, 'repo');
    fs.mkdirSync(home, { recursive: true });
    fs.mkdirSync(repo, { recursive: true });
    execFileSync('git', ['init', '-q'], { cwd: repo });
    const env = { ...baseEnv, HOME: home };

    const targets = [
        ['galpi', galpiBin, ['serve', '--root', repo]],
        ...(codegraphBin ? [['codegraph', codegraphBin, ['serve', '--mcp']]] : []),
        ...(gortexBin ? [['gortex', gortexBin, ['mcp']]] : []),
        ...(madarBin ? [['madar', madarBin, ['serve', '--stdio']]] : []),
    ];

    const results = [];
    for (const [label, cmd, args] of targets) {
        let client;
        try {
            client = await connectMcp(cmd, args, repo, env);
            const toolsJson = JSON.stringify(client.tools);
            const instrBytes = Buffer.byteLength(client.instructions);
            const toolsBytes = Buffer.byteLength(toolsJson);
            const instrTokens = estimateTokens(client.instructions);
            const toolsTokens = estimateTokens(toolsJson);
            results.push({
                tool: label,
                toolCount: client.tools.length,
                toolNames: client.tools.map((t) => t.name),
                instructionsBytes: instrBytes,
                instructionsTokens: instrTokens,
                toolsBytes,
                toolsTokens,
                totalBytes: instrBytes + toolsBytes,
                totalTokens: instrTokens + toolsTokens,
                tax20TurnsTokens: (instrTokens + toolsTokens) * 20,
            });
        } catch (err) {
            results.push({ tool: label, error: String(err.message || err) });
        } finally {
            client?.close();
            if (label === 'codegraph') stopCodegraphDaemon(repo);
        }
    }
    fs.rmSync(tmp, { recursive: true, force: true });
    return results;
}

// Queries `.galpi/index.sqlite` via built-in python3 sqlite3 to get indexed files and stratified symbol pools.
function sampleCandidates(dbPath, perCategory) {
    const py = `
import json, sqlite3, sys
db_path, per_cat = sys.argv[1], int(sys.argv[2])
con = sqlite3.connect(db_path)
files = [r[0] for r in con.execute("SELECT path FROM file ORDER BY path")]

# Gather per-(name, file) stats from indexed symbols and pre-settled tables.
# Also include direct call counts (same-file target + bare/imported call approximations via call_by_name)
# so candidate selection finds rich symbols across all languages before exact MCP verification.
rows = con.execute("""
WITH sym_agg AS (
    SELECT s.name, s.file, f.path,
           MIN(s.line) AS start_line, MAX(s.end_line) AS end_line,
           SUM(s.end_line - s.line + 1) AS src_lines,
           COUNT(*) AS defs_in_file,
           MIN(s.kind) AS kind,
           MIN(s.container) AS container
      FROM symbol s
      JOIN file f ON f.id = s.file
     WHERE length(s.name) >= 3
       AND s.name NOT IN ('constructor', 'init', '__init__', 'main', 'toString', 'equals', 'hashCode', 'get', 'set', 'run', 'close')
     GROUP BY s.name, s.file
),
name_files AS (
    SELECT name, COUNT(DISTINCT file) AS file_count FROM symbol GROUP BY name
),
tied_cnt AS (
    SELECT def AS file, name, COUNT(*) AS n FROM tied WHERE again = 0 GROUP BY def, name
),
same_cnt AS (
    SELECT s.file, s.name, COUNT(*) AS n
      FROM call c JOIN symbol s ON s.id = c.target
     GROUP BY s.file, s.name
),
imp_cnt AS (
    SELECT i.def_file AS file, i.def_name AS name, COUNT(DISTINCT i.file) AS n
      FROM import i
     WHERE i.def_file IS NOT NULL AND i.def_name IS NOT NULL
     GROUP BY i.def_file, i.def_name
),
loose_cnt AS (
    SELECT name, SUM(n) AS n FROM loose_file GROUP BY name
)
SELECT a.name, a.path, a.start_line, a.end_line, a.src_lines, a.kind, a.container,
       nf.file_count,
       COALESCE(t.n, 0) + COALESCE(sc.n, 0) + COALESCE(ic.n, 0) AS est_confirmed,
       COALESCE(lc.n, 0) AS est_unconfirmed
  FROM sym_agg a
  JOIN name_files nf ON nf.name = a.name
  LEFT JOIN tied_cnt t ON t.file = a.file AND t.name = a.name
  LEFT JOIN same_cnt sc ON sc.file = a.file AND sc.name = a.name
  LEFT JOIN imp_cnt ic ON ic.file = a.file AND ic.name = a.name
  LEFT JOIN loose_cnt lc ON lc.name = a.name
""").fetchall()

def to_obj(r):
    return {
        "name": r[0], "file": r[1], "startLine": r[2], "endLine": r[3],
        "srcLines": r[4], "kind": r[5], "container": r[6],
        "fileCount": r[7], "estConfirmed": r[8], "estUnconfirmed": r[9],
    }

objs = [to_obj(r) for r in rows]
pool = {}
# Pick generous pools (4x per_cat) so MCP verification can confirm exact category thresholds cleanly.
k = per_cat * 5
pool["focused"] = sorted(
    [o for o in objs if o["fileCount"] == 1 and o["srcLines"] <= 35 and 5 <= o["estConfirmed"] <= 30],
    key=lambda o: (o["estUnconfirmed"], abs(o["estConfirmed"] - 12), o["name"], o["file"])
)[:k]
pool["long_def"] = sorted(
    [o for o in objs if o["fileCount"] == 1 and o["srcLines"] >= 60 and o["estConfirmed"] >= 3],
    key=lambda o: (-min(o["srcLines"], 200), -o["estConfirmed"], o["name"], o["file"])
)[:k]
pool["homonym"] = sorted(
    [o for o in objs if o["fileCount"] >= 5 and o["estConfirmed"] >= 3],
    key=lambda o: (abs(o["fileCount"] - 10), -o["estConfirmed"], o["name"], o["file"])
)[:k]
pool["hub"] = sorted(
    [o for o in objs if o["fileCount"] == 1 and o["estConfirmed"] >= 40],
    key=lambda o: (-o["estConfirmed"], o["name"], o["file"])
)[:k]
pool["unconfirmed"] = sorted(
    [o for o in objs if o["fileCount"] <= 4 and o["estUnconfirmed"] >= 5 and o["estConfirmed"] >= 1],
    key=lambda o: (-min(o["estUnconfirmed"], 200), -o["estConfirmed"], o["name"], o["file"])
)[:k]

print(json.dumps({"files": files, "pool": pool}))
`;
    const raw = execFileSync('python3', ['-I', '-c', py, dbPath, String(perCategory)], { maxBuffer: 64 * 1024 * 1024 }).toString();
    return JSON.parse(raw);
}

function median(arr) {
    if (!arr.length) return 0;
    const s = [...arr].sort((a, b) => a - b);
    const mid = s.length >> 1;
    return s.length % 2 ? s[mid] : (s[mid - 1] + s[mid]) / 2;
}

function sum(arr) {
    return arr.reduce((a, b) => a + b, 0);
}

async function measureRepo(repoName, baseEnv) {
    const src = path.join(corpusDir, repoName);
    if (!fs.existsSync(src)) throw new Error(`missing corpus repo: ${src}`);

    const tmp = fs.mkdtempSync(path.join(os.tmpdir(), `gp-tok-${repoName}-`));
    const home = path.join(tmp, 'home');
    const copy = path.join(tmp, repoName);
    fs.mkdirSync(home, { recursive: true });
    copyRepo(src, copy);
    const env = { ...baseEnv, HOME: home };

    let galpiClient = null;
    let cgClient = null;
    try {
        console.error(`[${repoName}] indexing with galpi...`);
        execFileSync(galpiBin, ['index', '--root', copy], { cwd: copy, env, stdio: 'ignore' });
        const dbPath = path.join(copy, '.galpi/index.sqlite');
        const { files: indexedFiles, pool } = sampleCandidates(dbPath, perCat);

        galpiClient = await connectMcp(galpiBin, ['serve', '--root', copy], copy, env);
        // Wait for server readiness on first symbol.
        const firstProbe = pool.focused[0] || pool.hub[0] || pool.homonym[0];
        if (firstProbe) {
            for (let i = 0; i < 100; i++) {
                const { text } = await galpiClient.call('find_symbol', { name: firstProbe.name });
                if (!readAnswer(text).busy) break;
                await new Promise((r) => setTimeout(r, 100));
            }
        }

        // Select verified symbols per category (deduplicating symbol names within the repo).
        const selected = [];
        const usedNames = new Set();
        for (const cat of CATEGORIES) {
            let count = 0;
            for (const cand of pool[cat] || []) {
                if (count >= perCat) break;
                if (usedNames.has(cand.name)) continue;

                // Measure default galpi query (honestly accounting for 2 turns on homonym >4 files).
                let turn1 = null;
                let mainRes;
                if (cat === 'homonym') {
                    turn1 = await galpiClient.call('find_symbol', { name: cand.name });
                    if (!readAnswer(turn1.text).several) continue;
                    mainRes = await galpiClient.call('find_symbol', { name: cand.name, file: cand.file });
                } else {
                    mainRes = await galpiClient.call('find_symbol', { name: cand.name });
                }
                const parsed = readAnswer(mainRes.text);
                if (!parsed.found) continue;

                // Extract exact confirmed / unconfirmed totals from reply.
                const mTot = /callers: (\d+) confirmed, (\d+) unconfirmed/.exec(mainRes.text);
                const totalConfirmed = mTot ? Number(mTot[1]) : 0;
                const totalUnconfirmed = mTot ? Number(mTot[2]) : 0;

                if (cat === 'focused' && (totalConfirmed < 4 || totalConfirmed > 40)) continue;
                if (cat === 'long_def' && (parsed.sourceLines < 60 || totalConfirmed < 2)) continue;
                if (cat === 'hub' && totalConfirmed < 40) continue;
                if (cat === 'unconfirmed' && (totalUnconfirmed < 5 || totalConfirmed < 1)) continue;

                // Compact query (`source: false, snippets: false`)
                const compactArgs = cat === 'homonym'
                    ? { name: cand.name, file: cand.file, source: false, snippets: false }
                    : { name: cand.name, source: false, snippets: false };
                const compactRes = await galpiClient.call('find_symbol', compactArgs);

                // For hub symbols, also measure cursor pagination up to 15 pages (default vs compact).
                let hubDrain = null;
                if (cat === 'hub') {
                    const drain = async (firstText, baseArgs) => {
                        let pages = 1;
                        let capped = false;
                        let totalBytes = Buffer.byteLength(firstText);
                        let totalTokens = estimateTokens(firstText);
                        let headerCursorTokens = 0;
                        let curText = firstText;
                        while (true) {
                            const d = dissectGalpiReply(curText);
                            headerCursorTokens += d.header.tokens + d.cursor.tokens;
                            const cm = /^more: \d+ omitted; (?:file \S+ )?cursor (\S+)$/m.exec(curText);
                            if (!cm) break;
                            if (pages >= 15) {
                                capped = true;
                                break;
                            }
                            const next = await galpiClient.call('find_symbol', { ...baseArgs, cursor: cm[1] });
                            pages += 1;
                            curText = next.text;
                            totalBytes += Buffer.byteLength(curText);
                            totalTokens += estimateTokens(curText);
                        }
                        return { pages, capped, totalBytes, totalTokens, headerCursorTokens };
                    };
                    hubDrain = {
                        default: await drain(mainRes.text, { name: cand.name }),
                        compact: await drain(compactRes.text, { name: cand.name, source: false, snippets: false }),
                    };
                }

                // Breakdown & metrics
                const turn1Bytes = turn1 ? Buffer.byteLength(turn1.text) : 0;
                const turn1Tokens = turn1 ? estimateTokens(turn1.text) : 0;
                const mainBytes = Buffer.byteLength(mainRes.text);
                const mainTokens = estimateTokens(mainRes.text);
                const galpiBytes = turn1Bytes + mainBytes;
                const galpiTokens = turn1Tokens + mainTokens;
                const breakdown = dissectGalpiReply(mainRes.text);
                const confirmedSitesPage1 = parseGalpiConfirmedSites(mainRes.text);
                const compactBytes = turn1Bytes + Buffer.byteLength(compactRes.text);
                const compactTokens = turn1Tokens + estimateTokens(compactRes.text);
                const compactConfirmedPage1 = parseGalpiConfirmedSites(compactRes.text);

                // Deterministic rg + Read baseline
                const rg = simulateRgAndRead(copy, indexedFiles, cand.name, cand.file, cand.startLine, cand.endLine);

                usedNames.add(cand.name);
                count += 1;
                selected.push({
                    repo: repoName,
                    category: cat,
                    name: cand.name,
                    file: cand.file,
                    kind: cand.kind,
                    sourceLines: parsed.sourceLines,
                    fileCount: cand.fileCount,
                    totalConfirmed,
                    totalUnconfirmed,
                    galpi: {
                        turns: turn1 ? 2 : 1,
                        turn1Tokens,
                        bytes: galpiBytes,
                        tokens: galpiTokens,
                        ms: Number((mainRes.ms + (turn1?.ms ?? 0)).toFixed(2)),
                        confirmedPage1: confirmedSitesPage1.length,
                        confirmedSitesPage1,
                        returnedTotal: parsed.returned,
                        breakdown,
                        compactBytes,
                        compactTokens,
                        compactConfirmedPage1: compactConfirmedPage1.length,
                        hubDrain,
                    },
                    rg,
                    codegraph: null,
                });
            }
        }
        galpiClient.close();
        galpiClient = null;

        // Optional CodeGraph head-to-head on the exact same selected symbols.
        if (codegraphBin && selected.length) {
            console.error(`[${repoName}] indexing with CodeGraph (${selected.length} symbols)...`);
            execFileSync(codegraphBin, ['init', '-y'], { cwd: copy, env, stdio: 'ignore' });
            cgClient = await connectMcp(codegraphBin, ['serve', '--mcp'], copy, env);
            for (const item of selected) {
                try {
                    const explore = await cgClient.call('codegraph_explore', { query: item.name });
                    const callers = await cgClient.call('codegraph_callers', { symbol: item.name, file: item.file, limit: 60 });
                    const callersSites = parseCodegraphSites(callers.text);
                    const galpiSet = new Set(item.galpi.confirmedSitesPage1.map(([f, l]) => `${f}:${l}`));
                    // Count how many CodeGraph caller sites fall on confirmed files (rough overlap; exact oracle tested separately)
                    const galpiFiles = new Set(item.galpi.confirmedSitesPage1.map(([f]) => f));
                    const overlapLines = callersSites.filter(([f, l]) => galpiSet.has(`${f}:${l}`)).length;
                    const overlapFiles = callersSites.filter(([f]) => galpiFiles.has(f)).length;
                    item.codegraph = {
                        exploreBytes: Buffer.byteLength(explore.text),
                        exploreTokens: estimateTokens(explore.text),
                        exploreMs: Number(explore.ms.toFixed(2)),
                        callersBytes: Buffer.byteLength(callers.text),
                        callersTokens: estimateTokens(callers.text),
                        callersMs: Number(callers.ms.toFixed(2)),
                        callersSites: callersSites.length,
                        overlapConfirmedPage1Lines: overlapLines,
                        overlapConfirmedPage1Files: overlapFiles,
                    };
                } catch (err) {
                    item.codegraph = { error: String(err.message || err) };
                }
            }
            cgClient.close();
            cgClient = null;
            stopCodegraphDaemon(copy);
        }

        console.error(`[${repoName}] done: ${selected.length} symbols`);
        return { repo: repoName, indexedFiles: indexedFiles.length, symbols: selected };
    } finally {
        galpiClient?.close();
        cgClient?.close();
        stopCodegraphDaemon(copy);
        fs.rmSync(tmp, { recursive: true, force: true });
    }
}

function buildMarkdown(fixedTax, repoResults) {
    const all = repoResults.flatMap((r) => r.symbols);
    const lines = [];
    lines.push('# Galpi Quantitative Token Efficiency Benchmark');
    lines.push('');
    lines.push(`- Repositories: ${repoResults.map((r) => `\`${r.repo}\` (${r.symbols.length} symbols)`).join(', ')} — **${all.length} symbols total**`);
    lines.push('- Token counting: deterministic code-aware BPE estimator (exact UTF-8 bytes also reported in JSON).');
    lines.push('');

    lines.push('## 1. Fixed Context Tax (`initialize.instructions` + `tools/list`, paid every turn)');
    lines.push('');
    lines.push('| Tool | MCP tools | `instructions` (B / tok) | `tools/list` (B / tok) | Per-turn total (B / tok) | 20-turn session tax (tok) | Ratio vs galpi |');
    lines.push('| --- | ---: | ---: | ---: | ---: | ---: | ---: |');
    const galpiTax = fixedTax.find((t) => t.tool === 'galpi')?.totalTokens || 1;
    for (const t of fixedTax) {
        if (t.error) {
            lines.push(`| ${t.tool} | error | - | - | ${t.error} | - | - |`);
            continue;
        }
        lines.push(`| ${t.tool} | ${t.toolCount} | ${t.instructionsBytes} / ${t.instructionsTokens} | ${t.toolsBytes} / ${t.toolsTokens} | ${t.totalBytes} / **${t.totalTokens}** | **${t.tax20TurnsTokens.toLocaleString()}** | ${(t.totalTokens / galpiTax).toFixed(2)}x |`);
    }
    lines.push('');

    lines.push('## 2. Response Efficiency by Symbol Category (All Repositories Combined)');
    lines.push('');
    lines.push('| Category | N | galpi default med (tok) | galpi compact med (tok) | `rg+Read` cap200 med (tok) | `rg+Read` / galpi | CodeGraph explore med (tok) | CodeGraph callers med (tok) | galpi page-1 confirmed med | `rg` noise % med |');
    lines.push('| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |');
    for (const cat of [...CATEGORIES, 'ALL']) {
        const rows = cat === 'ALL' ? all : all.filter((s) => s.category === cat);
        if (!rows.length) continue;
        const gMed = median(rows.map((r) => r.galpi.tokens));
        const gcMed = median(rows.map((r) => r.galpi.compactTokens));
        const rgMed = median(rows.map((r) => r.rg.totalTokensCap200));
        const cgValid = rows.filter((r) => r.codegraph && !r.codegraph.error);
        const cgeMed = cgValid.length ? median(cgValid.map((r) => r.codegraph.exploreTokens)) : null;
        const cgcMed = cgValid.length ? median(cgValid.map((r) => r.codegraph.callersTokens)) : null;
        const confMed = median(rows.map((r) => r.galpi.confirmedPage1));
        const noiseMed = median(rows.map((r) => {
            const known = r.totalConfirmed + r.totalUnconfirmed + Math.max(1, r.fileCount);
            if (!r.rg.rgMatches) return 0;
            return Math.max(0, (r.rg.rgMatches - known) / r.rg.rgMatches) * 100;
        }));
        lines.push(`| ${cat === 'ALL' ? '**ALL**' : cat} | ${rows.length} | **${gMed.toFixed(0)}** | ${gcMed.toFixed(0)} | ${rgMed.toFixed(0)} | **${(rgMed / Math.max(1, gMed)).toFixed(2)}x** | ${cgeMed !== null ? cgeMed.toFixed(0) : '-'} | ${cgcMed !== null ? cgcMed.toFixed(0) : '-'} | ${confMed.toFixed(0)} | ${noiseMed.toFixed(1)}% |`);
    }
    lines.push('');

    lines.push('## 3. Galpi Internal Token Breakdown by Category (% of Page-1 Tokens)');
    lines.push('');
    lines.push('| Category | N | Header % | Def header % | Source % | Confirmed callers % | Unconfirmed + cand % | Cursor % | Turn-1 disambig % |');
    lines.push('| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |');
    for (const cat of [...CATEGORIES, 'ALL']) {
        const rows = cat === 'ALL' ? all : all.filter((s) => s.category === cat);
        if (!rows.length) continue;
        const tot = sum(rows.map((r) => r.galpi.tokens)) || 1;
        const pct = (fn) => `${((sum(rows.map(fn)) / tot) * 100).toFixed(1)}%`;
        lines.push(`| ${cat === 'ALL' ? '**ALL**' : cat} | ${rows.length} | ${pct((r) => r.galpi.breakdown.header.tokens)} | ${pct((r) => r.galpi.breakdown.defHeader.tokens)} | ${pct((r) => r.galpi.breakdown.source.tokens)} | ${pct((r) => r.galpi.breakdown.confirmed.tokens)} | ${pct((r) => r.galpi.breakdown.unconfirmed.tokens)} | ${pct((r) => r.galpi.breakdown.cursor.tokens)} | ${pct((r) => r.galpi.turn1Tokens)} |`);
    }
    lines.push('');

    lines.push('## 4. Per-Repository Summary (Sum & Median Tokens)');
    lines.push('');
    lines.push('| Repo | N | galpi sum (tok) | galpi compact sum (tok) | `rg+Read` cap200 sum (tok) | `rg+Read` full sum (tok) | CG explore sum (tok) | CG callers sum (tok) | galpi med (ms) | CG callers med (ms) |');
    lines.push('| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |');
    for (const rr of repoResults) {
        const rows = rr.symbols;
        const cgValid = rows.filter((r) => r.codegraph && !r.codegraph.error);
        lines.push(`| ${rr.repo} | ${rows.length} | ${sum(rows.map((r) => r.galpi.tokens)).toLocaleString()} | ${sum(rows.map((r) => r.galpi.compactTokens)).toLocaleString()} | ${sum(rows.map((r) => r.rg.totalTokensCap200)).toLocaleString()} | ${sum(rows.map((r) => r.rg.totalTokensFull)).toLocaleString()} | ${cgValid.length ? sum(cgValid.map((r) => r.codegraph.exploreTokens)).toLocaleString() : '-'} | ${cgValid.length ? sum(cgValid.map((r) => r.codegraph.callersTokens)).toLocaleString() : '-'} | ${median(rows.map((r) => r.galpi.ms)).toFixed(1)} | ${cgValid.length ? median(cgValid.map((r) => r.codegraph.callersMs)).toFixed(1) : '-'} |`);
    }
    lines.push('');

    const hubs = all.filter((r) => r.category === 'hub' && r.galpi.hubDrain);
    if (hubs.length) {
        lines.push('## 5. Hub Symbol Full-Drain Cursor Pagination Cost');
        lines.push('');
        lines.push('| Repo | Symbol | Confirmed | Default pages / tok (hdr+cur %) | Compact pages / tok (hdr+cur %) | `rg+Read` full tok |');
        lines.push('| --- | --- | ---: | --- | --- | ---: |');
        for (const h of hubs) {
            const d = h.galpi.hubDrain.default;
            const c = h.galpi.hubDrain.compact;
            const dPct = ((d.headerCursorTokens / Math.max(1, d.totalTokens)) * 100).toFixed(1);
            const cPct = ((c.headerCursorTokens / Math.max(1, c.totalTokens)) * 100).toFixed(1);
            const dCap = d.capped ? '+' : '';
            const cCap = c.capped ? '+' : '';
            lines.push(`| ${h.repo} | \`${h.name}\` | ${h.totalConfirmed} | ${d.pages}${dCap}p / ${d.totalTokens.toLocaleString()} (${dPct}%) | ${c.pages}${cCap}p / ${c.totalTokens.toLocaleString()} (${cPct}%) | ${h.rg.totalTokensFull.toLocaleString()} |`);
        }
        lines.push('');
    }

    const longDefs = all.filter((r) => r.category === 'long_def');
    if (longDefs.length) {
        lines.push('## 6. Long-Definition Page-1 Diagnostic (Does `source: true` crowd out callers?)');
        lines.push('');
        lines.push('| Repo | Symbol | Source lines | Total confirmed | Page-1 confirmed | Source % of page-1 | Confirmed % of page-1 |');
        lines.push('| --- | --- | ---: | ---: | ---: | ---: | ---: |');
        for (const l of longDefs) {
            const sPct = ((l.galpi.breakdown.source.tokens / Math.max(1, l.galpi.tokens)) * 100).toFixed(1);
            const cPct = ((l.galpi.breakdown.confirmed.tokens / Math.max(1, l.galpi.tokens)) * 100).toFixed(1);
            lines.push(`| ${l.repo} | \`${l.name}\` | ${l.sourceLines} | ${l.totalConfirmed} | ${l.galpi.confirmedPage1} | ${sPct}% | ${cPct}% |`);
        }
        lines.push('');
    }

    return lines.join('\n') + '\n';
}

const baseEnv = {
    ...process.env,
    DO_NOT_TRACK: '1',
    CODEGRAPH_TELEMETRY: '0',
    CODEGRAPH_NO_UPDATE_CHECK: '1',
};

const fixedTax = await measureFixedTax(baseEnv);
const repoResults = [];
for (const repo of repos) {
    repoResults.push(await measureRepo(repo, baseEnv));
}

const payload = {
    generatedAt: new Date().toISOString(),
    fixedTax,
    repos: repoResults,
};
fs.writeFileSync(path.join(outDir, 'tokens.json'), JSON.stringify(payload, null, 2));
const md = buildMarkdown(fixedTax, repoResults);
fs.writeFileSync(path.join(outDir, 'tokens.md'), md);
console.log(md);
