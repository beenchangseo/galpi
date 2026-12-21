// Multi-client concurrency, cold-init race, and soak stress benchmark for galpi.
// Scenario A: N concurrent `galpi serve` processes initialize simultaneously on a fresh unindexed copy.
// Scenario B: C concurrent `galpi serve` clients hammering mixed queries (`snippets: false/true`, cursor pagination,
//             file outlines, unknown names) while a continuous file editor and periodic `galpi index` writer mutate the repo.
// Tracks SQLITE_BUSY/lock errors, p50/p95/p99/max latency, WAL peak vs settled size, RSS drift, open FD count, and final index parity.
//
// Usage:
//   GALPI=<binary> [SERVERS=8] [CLIENTS=8] [DURATION_S=20] node --no-warnings measure/stress.mjs <out dir> [repo...]
//   node --no-warnings measure/stress.mjs --self-check
import assert from 'node:assert/strict';
import { execFile, execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import { promisify } from 'node:util';
import { readAnswer } from './answer.mjs';

const ps = promisify(execFile);
const HERE = path.dirname(new URL(import.meta.url).pathname);
const SERVERS = +(process.env.SERVERS ?? 8);
const CLIENTS = +(process.env.CLIENTS ?? 8);
const DURATION_S = +(process.env.DURATION_S ?? 20);
const CAP_MS = +(process.env.CAP ?? 120) * 1000;

const REPO_CFG = {
    outline: {
        edit: 'app/components/LazyLoad.ts',
        symbols: [
            ['errToString', 'shared/utils/error.ts'],
            ['settingsPath', 'shared/utils/routeHelpers.ts'],
            ['pathToUrl', 'server/mcp/util.ts'],
        ],
    },
    'go-prometheus': {
        edit: 'tsdb/ooo_head.go',
        symbols: [
            ['MustNewMatcher', 'model/labels/matcher.go'],
            ['newPool', 'storage/remote/intern.go'],
            ['NewEmptyTargetRetriever', 'web/api/testhelpers/mocks.go'],
        ],
    },
    'java-junit': {
        edit: 'junit-vintage-engine/src/main/java/org/junit/vintage/engine/discovery/UniqueIdFilter.java',
        symbols: [
            ['event', 'junit-platform-testkit/src/main/java/org/junit/platform/testkit/engine/EventConditions.java'],
            ['getLocation', 'junit-platform-commons/src/main/java/org/junit/platform/commons/util/ClassLoaderUtils.java'],
            ['removeExtension', 'junit-platform-commons/src/main/java/org/junit/platform/commons/util/SearchPathUtils.java'],
        ],
    },
    'py-django': {
        edit: 'django/contrib/admin/templatetags/base.py',
        symbols: [
            ['reverse', 'django/urls/base.py'],
            ['get_user_model', 'django/contrib/auth/__init__.py'],
            ['strip_tags', 'django/utils/html.py'],
        ],
    },
};

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const pct = (values, p) => {
    if (!values.length) return null;
    const s = [...values].sort((a, b) => a - b);
    const idx = Math.min(s.length - 1, Math.max(0, Math.ceil((p / 100) * s.length) - 1));
    return s[idx];
};
const fmt = (v) => (v == null ? '-' : v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2));
const isLockError = (text) => /SQLITE_BUSY|SQLITE_LOCKED|database is locked|database table is locked/i.test(text);
const isExpectedRaceError = (text) => /error (?:not_ready|revision_changed)/i.test(text);
const isRevisionChanged = (text) => /error revision_changed/i.test(text);

const copyRepo = (src, dst) => {
    fs.rmSync(dst, { recursive: true, force: true });
    fs.mkdirSync(path.dirname(dst), { recursive: true });
    if (process.platform === 'darwin') {
        try {
            execFileSync('cp', ['-Rc', src, dst], { stdio: 'ignore' });
            return;
        } catch {}
    }
    execFileSync('cp', ['-R', src, dst], { stdio: 'ignore' });
};

const withProbe = (original, probe, rel) => {
    if (!probe) return original;
    if (rel.endsWith('.py')) return original + `\ndef ${probe}():\n    return 1\n`;
    if (rel.endsWith('.go')) return original + `\nfunc ${probe}() int {\n\treturn 1\n}\n`;
    if (rel.endsWith('.java')) return original.replace(/\}\s*$/, () => `\n    static int ${probe}() {\n        return 1;\n    }\n}\n`);
    return original + `\nexport function ${probe}() {\n  return 1;\n}\n`;
};

const treeRssKb = async (pids) => {
    try {
        const { stdout } = await ps('ps', ['-axo', 'pid=,ppid=,rss=']);
        const kids = new Map();
        const rss = new Map();
        for (const line of stdout.split('\n')) {
            const [p, pp, kb] = line.trim().split(/\s+/).map(Number);
            if (!p) continue;
            rss.set(p, kb);
            if (!kids.has(pp)) kids.set(pp, []);
            kids.get(pp).push(p);
        }
        const seen = new Set();
        const stack = pids.filter((p) => rss.has(p));
        while (stack.length) {
            const cur = stack.pop();
            if (seen.has(cur)) continue;
            seen.add(cur);
            stack.push(...(kids.get(cur) ?? []));
        }
        return [...seen].reduce((sum, p) => sum + (rss.get(p) ?? 0), 0);
    } catch {
        return 0;
    }
};

const countFds = async (pids) => {
    let total = 0;
    for (const pid of pids) {
        try {
            if (process.platform === 'linux') {
                total += fs.readdirSync(`/proc/${pid}/fd`).length;
            } else {
                const { stdout } = await ps('lsof', ['-nP', '-p', String(pid)]);
                total += Math.max(0, stdout.trim().split('\n').length - 1);
            }
        } catch {}
    }
    return total;
};

const walBytes = (dbPath) => fs.statSync(`${dbPath}-wal`, { throwIfNoEntry: false })?.size ?? 0;

const connectMcp = async (bin, root, logPath) => {
    const errFd = fs.openSync(logPath, 'a');
    const proc = spawn(bin, ['serve', '--root', root], { detached: true, stdio: ['pipe', 'pipe', errFd] });
    fs.closeSync(errFd);
    const waiting = new Map();
    let next = 0;
    readline.createInterface({ input: proc.stdout }).on('line', (line) => {
        let msg;
        try {
            msg = JSON.parse(line);
        } catch {
            return;
        }
        waiting.get(msg.id)?.(msg);
        waiting.delete(msg.id);
    });
    const send = (msg) => proc.stdin.write(JSON.stringify({ jsonrpc: '2.0', ...msg }) + '\n');
    const req = (method, params, ms = CAP_MS) =>
        new Promise((resolve, reject) => {
            const id = ++next;
            const t = setTimeout(() => {
                waiting.delete(id);
                reject(new Error(`timeout after ${ms}ms on ${method}`));
            }, ms);
            waiting.set(id, (msg) => {
                clearTimeout(t);
                resolve(msg);
            });
            send({ id, method, params });
        });
    const close = async () => {
        try {
            proc.stdin.end();
        } catch {}
        try {
            process.kill(-proc.pid, 'SIGTERM');
        } catch {}
        await Promise.race([new Promise((r) => proc.on('exit', r)), sleep(1500)]);
        try {
            process.kill(-proc.pid, 'SIGKILL');
        } catch {}
    };
    await req('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'stress', version: '0' } });
    send({ method: 'notifications/initialized' });
    const call = async (name, args) => {
        const t0 = performance.now();
        const res = await req('tools/call', { name, arguments: args });
        const ms = performance.now() - t0;
        const failed = Boolean(res.error || res.result?.isError);
        const text = res.result?.content?.map((c) => c.text ?? '').join('\n') ?? JSON.stringify(res.error ?? res);
        const cursor = /more: \d+ omitted;(?: file \S+)? cursor (\S+)/.exec(text)?.[1] ?? null;
        return { ms, failed, text, cursor, parsed: failed ? { revision: null, busy: false, found: false } : readAnswer(text) };
    };
    return { pid: proc.pid, call, close };
};

const runColdInitRace = async (bin, copy, cfg, logDir) => {
    fs.rmSync(path.join(copy, '.galpi'), { recursive: true, force: true });
    const [symName, symFile] = cfg.symbols[0];
    const started = performance.now();
    const clients = await Promise.all(
        Array.from({ length: SERVERS }, (_, i) => connectMcp(bin, copy, path.join(logDir, `init-${i}.log`)))
    );
    let peakRssKb = 0;
    const pids = clients.map((c) => c.pid);
    const sampler = setInterval(async () => {
        peakRssKb = Math.max(peakRssKb, await treeRssKb(pids));
    }, 200);

    let lockErrors = 0;
    let unexpectedErrors = 0;
    const revisions = new Set();
    const times = [];
    try {
        await Promise.all(
            clients.map(async (c) => {
                while (performance.now() - started < CAP_MS) {
                    const a = await c.call('find_symbol', { name: symName, file: symFile, limit: 30, snippets: false });
                    if (a.failed) {
                        if (isLockError(a.text)) lockErrors++;
                        else if (!isExpectedRaceError(a.text)) unexpectedErrors++;
                    } else if (!a.parsed.busy && a.parsed.found) {
                        times.push(performance.now() - started);
                        if (a.parsed.revision) revisions.add(a.parsed.revision);
                        return;
                    }
                    await sleep(25);
                }
                unexpectedErrors++;
            })
        );
    } finally {
        clearInterval(sampler);
        peakRssKb = Math.max(peakRssKb, await treeRssKb(pids));
        await Promise.all(clients.map((c) => c.close()));
    }
    return {
        servers: SERVERS,
        succeeded: times.length,
        lock_errors: lockErrors,
        unexpected_errors: unexpectedErrors,
        revisions_unique: revisions.size,
        first_answer_p50_ms: pct(times, 50),
        first_answer_max_ms: pct(times, 100),
        peak_rss_mb: peakRssKb / 1024,
    };
};

const runReadWriteStorm = async (bin, copy, cfg, logDir) => {
    const dbPath = path.join(copy, '.galpi/index.sqlite');
    execFileSync(bin, ['index', '--root', copy], { stdio: 'ignore' });
    const clients = await Promise.all(
        Array.from({ length: CLIENTS }, (_, i) => connectMcp(bin, copy, path.join(logDir, `storm-${i}.log`)))
    );
    const pids = clients.map((c) => c.pid);
    const editTarget = path.join(copy, cfg.edit);
    const original = fs.readFileSync(editTarget, 'utf8');

    // Wait for every server to finish initial startup scan
    const [sym0, file0] = cfg.symbols[0];
    await Promise.all(
        clients.map(async (c) => {
            const deadline = performance.now() + CAP_MS;
            while (performance.now() < deadline) {
                const a = await c.call('find_symbol', { name: sym0, file: file0, limit: 30, snippets: false });
                if (!a.failed && !a.parsed.busy) break;
                await sleep(25);
            }
        })
    );

    const rssStartKb = await treeRssKb(pids);
    const fdStart = await countFds(pids);
    let rssPeakKb = rssStartKb;
    let fdPeak = fdStart;
    let walPeak = walBytes(dbPath);
    let running = true;

    const sampler = setInterval(async () => {
        walPeak = Math.max(walPeak, walBytes(dbPath));
        rssPeakKb = Math.max(rssPeakKb, await treeRssKb(pids));
        fdPeak = Math.max(fdPeak, await countFds(pids));
    }, 500);

    const latNoSnip = [];
    const latSnip = [];
    let totalRequests = 0;
    let cursorPages = 0;
    let lockErrors = 0;
    let revisionChangedErrors = 0;
    let unexpectedErrors = 0;
    let cliSyncRuns = 0;
    let cliSyncErrors = 0;
    let editsApplied = 0;
    let lastProbe = null;

    const editor = (async () => {
        let step = 0;
        while (running) {
            step++;
            const probe = step % 2 === 1 ? `__stress_probe_${step}` : null;
            if (probe) lastProbe = probe;
            fs.writeFileSync(editTarget, withProbe(original, probe, cfg.edit));
            editsApplied++;
            await sleep(150);
        }
        fs.writeFileSync(editTarget, original);
    })();

    const cliWriter = (async () => {
        while (running) {
            await sleep(2500);
            if (!running) break;
            try {
                await new Promise((resolve, reject) => {
                    const p = spawn(bin, ['index', '--root', copy], { stdio: ['ignore', 'pipe', 'pipe'] });
                    let out = '';
                    p.stderr.on('data', (d) => (out += d));
                    p.on('exit', (code) => (code === 0 ? resolve() : reject(new Error(out || `exit ${code}`))));
                });
                cliSyncRuns++;
            } catch (e) {
                cliSyncErrors++;
                if (isLockError(e.message)) lockErrors++;
            }
        }
    })();

    const stormStart = performance.now();
    const workers = clients.map(async (c, idx) => {
        let i = idx;
        while (running) {
            i++;
            const mod = i % 20;
            const [name, file] = cfg.symbols[i % cfg.symbols.length];
            try {
                if (mod < 8) {
                    const a = await c.call('find_symbol', { name, file, limit: 40, snippets: false });
                    totalRequests++;
                    latNoSnip.push(a.ms);
                    if (a.failed) {
                        if (isLockError(a.text)) lockErrors++;
                        else if (!isExpectedRaceError(a.text)) unexpectedErrors++;
                    }
                } else if (mod < 13) {
                    const a = await c.call('find_symbol', { name, file, limit: 40, snippets: true });
                    totalRequests++;
                    latSnip.push(a.ms);
                    if (a.failed) {
                        if (isLockError(a.text)) lockErrors++;
                        else if (!isExpectedRaceError(a.text)) unexpectedErrors++;
                    }
                } else if (mod < 17) {
                    // Multi-page cursor walk (up to 4 pages)
                    let cursor = null;
                    for (let p = 0; p < 4 && running; p++) {
                        const args = cursor ? { name, file, limit: 25, cursor, snippets: false } : { name, file, limit: 25, snippets: false };
                        const a = await c.call('find_symbol', args);
                        totalRequests++;
                        latNoSnip.push(a.ms);
                        if (a.failed) {
                            if (isLockError(a.text)) lockErrors++;
                            else if (isRevisionChanged(a.text)) revisionChangedErrors++;
                            else if (!isExpectedRaceError(a.text)) unexpectedErrors++;
                            break;
                        }
                        cursorPages++;
                        cursor = a.cursor;
                        if (!cursor) break;
                    }
                } else if (mod < 19) {
                    const a = await c.call('find_symbol', { file, limit: 40 });
                    totalRequests++;
                    latNoSnip.push(a.ms);
                    if (a.failed && !isExpectedRaceError(a.text)) {
                        if (isLockError(a.text)) lockErrors++;
                        else unexpectedErrors++;
                    }
                } else {
                    const a = await c.call('find_symbol', { name: `__no_such_symbol_${i}` });
                    totalRequests++;
                    latNoSnip.push(a.ms);
                    if (a.failed && !isExpectedRaceError(a.text)) {
                        if (isLockError(a.text)) lockErrors++;
                        else unexpectedErrors++;
                    }
                }
            } catch (e) {
                unexpectedErrors++;
                if (isLockError(e.message)) lockErrors++;
            }
        }
    });

    await sleep(DURATION_S * 1000);
    running = false;
    await Promise.all([...workers, editor, cliWriter]);
    const elapsedS = (performance.now() - stormStart) / 1000;

    // Wait for live servers to finish reflecting the restored original file and settle WAL
    const settleDeadline = performance.now() + Math.min(30000, CAP_MS);
    while (performance.now() < settleDeadline) {
        const a = lastProbe
            ? await clients[0].call('find_symbol', { name: lastProbe, snippets: false })
            : await clients[0].call('find_symbol', { name: sym0, file: file0, limit: 30, snippets: false });
        if (!a.failed && !a.parsed.busy && (!lastProbe || !a.parsed.found)) break;
        await sleep(50);
    }
    await sleep(500);
    const walSettled = walBytes(dbPath);
    const rssEndKb = await treeRssKb(pids);
    const fdEnd = await countFds(pids);
    clearInterval(sampler);
    await Promise.all(clients.map((c) => c.close()));

    // Final graph parity check (`calls` + `edges` byte-equal to a fresh index on restored files)
    const freshDb = path.join(path.dirname(copy), `${path.basename(copy)}.stress-fresh.sqlite`);
    for (const ext of ['', '-wal', '-shm']) fs.rmSync(freshDb + ext, { force: true });
    execFileSync(bin, ['index', '--root', copy, '--db', freshDb], { stdio: 'ignore' });
    let parityOk = true;
    try {
        for (const cmd of ['calls', 'edges']) {
            const inc = execFileSync(bin, [cmd, '--root', copy], { maxBuffer: 1 << 29 });
            const fresh = execFileSync(bin, [cmd, '--root', copy, '--db', freshDb], { maxBuffer: 1 << 29 });
            if (!inc.equals(fresh)) {
                parityOk = false;
                break;
            }
        }
    } catch {
        parityOk = false;
    } finally {
        for (const ext of ['', '-wal', '-shm']) fs.rmSync(freshDb + ext, { force: true });
    }

    return {
        clients: CLIENTS,
        duration_s: elapsedS,
        edits_applied: editsApplied,
        cli_sync_runs: cliSyncRuns,
        cli_sync_errors: cliSyncErrors,
        total_requests: totalRequests,
        throughput_rps: totalRequests / elapsedS,
        cursor_pages: cursorPages,
        lock_errors: lockErrors,
        revision_changed_errors: revisionChangedErrors,
        unexpected_errors: unexpectedErrors,
        lat_no_snip_ms: { p50: pct(latNoSnip, 50), p95: pct(latNoSnip, 95), p99: pct(latNoSnip, 99), max: pct(latNoSnip, 100) },
        lat_snip_ms: { p50: pct(latSnip, 50), p95: pct(latSnip, 95), p99: pct(latSnip, 99), max: pct(latSnip, 100) },
        wal_peak_kb: walPeak / 1024,
        wal_settled_kb: walSettled / 1024,
        rss_start_mb: rssStartKb / 1024,
        rss_peak_mb: rssPeakKb / 1024,
        rss_end_mb: rssEndKb / 1024,
        rss_drift_mb: (rssEndKb - rssStartKb) / 1024,
        fd_start: fdStart,
        fd_peak: fdPeak,
        fd_end: fdEnd,
        final_parity: parityOk,
    };
};

const renderMd = (report) => {
    const lines = [
        `# Multi-Client Concurrency & Soak Stress Benchmark (${report.started})`,
        '',
        `- os: \`${report.os}\`, load: \`${report.load_start}\` -> \`${report.load_end}\``,
        `- config: cold-init \`SERVERS=${report.servers}\`, read/write storm \`CLIENTS=${report.clients}\`, \`DURATION_S=${report.duration_s}s\``,
        '',
        '## Scenario A: Concurrent cold-init race (empty index)',
        '',
        '| repository | servers | succeeded | lock errors | other errors | unique revisions | first answer p50 / max (ms) | peak group RSS (MB) |',
        '| --- | ---: | ---: | ---: | ---: | ---: | --- | ---: |',
    ];
    for (const r of report.repos) {
        const a = r.cold_init;
        lines.push(
            `| \`${r.repo}\` | ${a.servers} | ${a.succeeded}/${a.servers} | ${a.lock_errors} | ${a.unexpected_errors} | ${a.revisions_unique} | ` +
                `${fmt(a.first_answer_p50_ms)} / ${fmt(a.first_answer_max_ms)} | ${fmt(a.peak_rss_mb)} |`
        );
    }
    lines.push(
        '',
        '## Scenario B: Multi-client read/write storm + cursor pagination + soak',
        '',
        '| repository | requests (req/s) | edits / CLI sync | lock / rev-chg / other | `snippets:false` p50/p95/p99 (ms) | `snippets:true` p50/p95/p99 (ms) | WAL peak -> settled (KiB) | group RSS start -> end (drift MB) | FDs start -> end | final parity |',
        '| --- | ---: | --- | :---: | --- | --- | --- | --- | --- | :---: |'
    );
    for (const r of report.repos) {
        const b = r.storm;
        const ns = b.lat_no_snip_ms;
        const sp = b.lat_snip_ms;
        lines.push(
            `| \`${r.repo}\` | ${b.total_requests} (${b.throughput_rps.toFixed(0)}/s) | ${b.edits_applied} / ${b.cli_sync_runs} | ${b.lock_errors} / ${b.revision_changed_errors} / ${b.unexpected_errors} | ` +
                `${fmt(ns.p50)} / ${fmt(ns.p95)} / ${fmt(ns.p99)} | ${fmt(sp.p50)} / ${fmt(sp.p95)} / ${fmt(sp.p99)} | ` +
                `${fmt(b.wal_peak_kb)} -> ${fmt(b.wal_settled_kb)} | ${fmt(b.rss_start_mb)} -> ${fmt(b.rss_end_mb)} (${b.rss_drift_mb >= 0 ? '+' : ''}${fmt(b.rss_drift_mb)}) | ` +
                `${b.fd_start} -> ${b.fd_end} | ${b.final_parity ? 'equal' : 'DIFF'} |`
        );
    }
    return lines.join('\n') + '\n';
};

const selfCheck = () => {
    assert.equal(isLockError('SQLITE_BUSY: database is locked'), true);
    assert.equal(isLockError('error not_ready: still building'), false);
    assert.equal(isExpectedRaceError('error not_ready: still building'), true);
    assert.equal(isExpectedRaceError('error revision_changed: The graph changed since the first page.'), true);
    assert.equal(isExpectedRaceError('error bad_cursor: invalid'), false);
    assert.equal(isRevisionChanged('error revision_changed: The graph changed'), true);
    assert.equal(pct([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 95), 10);
    assert.equal(pct([1, 2, 3, 4, 5, 6, 7, 8, 9, 10], 50), 5);
    console.log('stress self-check ok');
};

if (process.argv[2] === '--self-check') {
    selfCheck();
} else {
    const [outArg, ...repos] = process.argv.slice(2);
    if (!outArg) throw new Error('pass output directory');
    const outDir = path.resolve(outArg);
    const bin = path.resolve(process.env.GALPI || path.join(HERE, '../target/release/galpi'));
    const corpusDir = path.resolve(process.env.CORPUS || path.join(HERE, '../.corpus'));
    const targets = repos.length ? repos : ['outline', 'go-prometheus'];
    fs.mkdirSync(outDir, { recursive: true });

    const load = () => `${execFileSync('uptime').toString().trim()} (${os.cpus().length} cores)`;
    const report = {
        started: new Date().toISOString(),
        os: `${os.platform()} ${os.arch()}`,
        load_start: load(),
        load_end: '',
        servers: SERVERS,
        clients: CLIENTS,
        duration_s: DURATION_S,
        repos: [],
    };
    let failed = false;
    for (const repo of targets) {
        const cfg = REPO_CFG[repo];
        if (!cfg) throw new Error(`no stress config for ${repo}; available: ${Object.keys(REPO_CFG).join(', ')}`);
        const copy = path.join(outDir, 'work', repo);
        const logDir = path.join(outDir, 'logs', repo);
        fs.mkdirSync(logDir, { recursive: true });
        copyRepo(path.join(corpusDir, repo), copy);
        const cold_init = await runColdInitRace(bin, copy, cfg, logDir);
        console.log(`${repo} cold-init(${SERVERS}): ok=${cold_init.succeeded}/${SERVERS}, lock_err=${cold_init.lock_errors}, p50=${fmt(cold_init.first_answer_p50_ms)}ms max=${fmt(cold_init.first_answer_max_ms)}ms`);
        const storm = await runReadWriteStorm(bin, copy, cfg, logDir);
        console.log(`${repo} storm(${CLIENTS}x${DURATION_S}s): req=${storm.total_requests} (${storm.throughput_rps.toFixed(0)}/s), lock_err=${storm.lock_errors}, err=${storm.unexpected_errors}, wal=${fmt(storm.wal_peak_kb)}->${fmt(storm.wal_settled_kb)}KiB, parity=${storm.final_parity}`);
        fs.rmSync(copy, { recursive: true, force: true });
        if (cold_init.lock_errors > 0 || cold_init.unexpected_errors > 0 || cold_init.succeeded !== SERVERS || storm.lock_errors > 0 || storm.unexpected_errors > 0 || !storm.final_parity) {
            failed = true;
        }
        report.repos.push({ repo, cold_init, storm });
    }
    report.load_end = load();
    fs.rmSync(path.join(outDir, 'work'), { recursive: true, force: true });
    const md = renderMd(report);
    fs.writeFileSync(path.join(outDir, 'stress.json'), JSON.stringify(report, null, 2));
    fs.writeFileSync(path.join(outDir, 'stress.md'), md);
    process.stdout.write(md);
    if (failed) process.exit(1);
}
