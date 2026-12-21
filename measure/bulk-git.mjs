// Benchmarks galpi under bulk git branch switches (50 / 200 / 500 files modified, added, deleted, renamed at once)
// and ignored-folder file-event floods (.git, node_modules, target) while an MCP server is answering queries.
// Verifies graph parity (`galpi calls` and `galpi edges` byte-equal to a fresh index) after CLI sync and live server sync.
//
// Usage:
//   GALPI=<binary> [SCALES="50 200 500"] [FLOOD=2000] [POLL_MS=20] node --no-warnings measure/bulk-git.mjs <out dir> [repo...]
//   node --no-warnings measure/bulk-git.mjs --self-check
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
const POLL_MS = +(process.env.POLL_MS ?? 20);
const FLOOD = +(process.env.FLOOD ?? 2000);
const CAP_MS = +(process.env.CAP ?? 180) * 1000;

const PROBE_SYMBOL = {
    outline: ['errToString', 'shared/utils/error.ts'],
    'py-django': ['reverse', 'django/urls/base.py'],
    'go-prometheus': ['MustNewMatcher', 'model/labels/matcher.go'],
    'java-junit': ['event', 'junit-platform-testkit/src/main/java/org/junit/platform/testkit/engine/EventConditions.java'],
    'java-netty': ['cached', 'common/src/main/java/io/netty/util/AsciiString.java'],
    'go-cobra': ['WriteStringAndCheck', 'cobra.go'],
};

const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
const pct = (values, p) => {
    if (!values.length) return null;
    const s = [...values].sort((a, b) => a - b);
    const idx = Math.min(s.length - 1, Math.max(0, Math.ceil((p / 100) * s.length) - 1));
    return s[idx];
};
const fmt = (v) => (v == null ? '-' : v >= 100 ? v.toFixed(0) : v >= 10 ? v.toFixed(1) : v.toFixed(2));

const gitEnv = {
    ...process.env,
    GIT_CONFIG_GLOBAL: '/dev/null',
    GIT_CONFIG_NOSYSTEM: '1',
};
const git = (cwd, args) =>
    execFileSync(
        'git',
        ['-c', 'user.name=measure', '-c', 'user.email=measure@example.invalid', '-c', 'init.defaultBranch=main', '-c', 'core.hooksPath=/dev/null', '-c', 'core.fsmonitor=false', ...args],
        { cwd, env: gitEnv, stdio: ['ignore', 'pipe', 'pipe'], maxBuffer: 1 << 26 }
    ).toString();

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

const rssKbOf = async (pid) => {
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
        const stack = rss.has(pid) ? [pid] : [];
        while (stack.length) {
            const cur = stack.pop();
            if (seen.has(cur)) continue;
            seen.add(cur);
            stack.push(...(kids.get(cur) ?? []));
        }
        return [...seen].reduce((a, p) => a + (rss.get(p) ?? 0), 0);
    } catch {
        return 0;
    }
};

const appendProbe = (filePath, name) => {
    const ext = path.extname(filePath);
    if (ext === '.py') {
        fs.appendFileSync(filePath, `\n\ndef ${name}():\n    return 1\n`);
    } else if (ext === '.go') {
        fs.appendFileSync(filePath, `\nfunc ${name}() int {\n\treturn 1\n}\n`);
    } else if (ext === '.java') {
        const orig = fs.readFileSync(filePath, 'utf8');
        const next = orig.replace(/\}\s*$/, () => `\n    public static int ${name}() {\n        return 1;\n    }\n}\n`);
        fs.writeFileSync(filePath, next);
    } else {
        fs.appendFileSync(filePath, `\nexport function ${name}() {\n  return 1;\n}\n`);
    }
};

const writeNewFile = (root, templateRel, tag, symName) => {
    const ext = path.extname(templateRel);
    const dir = path.dirname(templateRel);
    if (ext === '.py') {
        const rel = path.join(dir, `bulk_added_${tag}.py`);
        fs.writeFileSync(path.join(root, rel), `def ${symName}():\n    return 1\n`);
        return rel;
    }
    if (ext === '.go') {
        const src = fs.readFileSync(path.join(root, templateRel), 'utf8');
        const pkg = /^package\s+([A-Za-z0-9_]+)/m.exec(src)?.[1] ?? 'main';
        const rel = path.join(dir, `bulk_added_${tag}.go`);
        fs.writeFileSync(path.join(root, rel), `package ${pkg}\n\nfunc ${symName}() int { return 1 }\n`);
        return rel;
    }
    if (ext === '.java') {
        const src = fs.readFileSync(path.join(root, templateRel), 'utf8');
        const pkg = /^(package\s+[A-Za-z0-9_.]+;)/m.exec(src)?.[1] ?? '';
        const cls = `BulkAdded_${tag}`;
        const rel = path.join(dir, `${cls}.java`);
        fs.writeFileSync(path.join(root, rel), `${pkg}\npublic class ${cls} {\n    public static int ${symName}() { return 1; }\n}\n`);
        return rel;
    }
    const rel = path.join(dir, `bulk-added-${tag}.ts`);
    fs.writeFileSync(path.join(root, rel), `export function ${symName}() { return 1; }\n`);
    return rel;
};

// Pure planner for bulk branch mutation counts (tested in --self-check)
const planBulkCounts = (requested, available) => {
    const total = Math.min(requested, Math.max(0, available - 1));
    if (total === 0) return { total: 0, modify: 0, del: 0, add: 0, rename: 0 };
    const del = Math.max(1, Math.floor(total * 0.1));
    const add = Math.max(1, Math.floor(total * 0.1));
    const rename = Math.max(1, Math.floor(total * 0.1));
    const modify = Math.max(1, total - del - add - rename);
    const existingNeeded = modify + del + rename;
    if (existingNeeded > available) {
        const scale = available / existingNeeded;
        const m = Math.max(1, Math.floor(modify * scale));
        const d = Math.max(0, Math.floor(del * scale));
        const rn = Math.max(0, available - m - d);
        return { total: m + d + add + rn, modify: m, del: d, add, rename: rn };
    }
    return { total: modify + del + add + rename, modify, del, add, rename };
};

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
    await req('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'bulk-git', version: '0' } });
    send({ method: 'notifications/initialized' });
    const call = async (name, args) => {
        const t0 = performance.now();
        const res = await req('tools/call', { name, arguments: args });
        const ms = performance.now() - t0;
        const failed = Boolean(res.error || res.result?.isError);
        const text = res.result?.content?.map((c) => c.text ?? '').join('\n') ?? JSON.stringify(res.error ?? res);
        return { ms, failed, text, parsed: failed ? { busy: false, found: false } : readAnswer(text) };
    };
    return { pid: proc.pid, call, close };
};

const checkParity = (bin, root, freshDb) => {
    for (const ext of ['', '-wal', '-shm']) fs.rmSync(freshDb + ext, { force: true });
    execFileSync(bin, ['index', '--root', root, '--db', freshDb], { stdio: 'ignore' });
    try {
        for (const cmd of ['calls', 'edges']) {
            const inc = execFileSync(bin, [cmd, '--root', root], { maxBuffer: 1 << 29 });
            const fresh = execFileSync(bin, [cmd, '--root', root, '--db', freshDb], { maxBuffer: 1 << 29 });
            if (!inc.equals(fresh)) return { ok: false, note: `${cmd} differs` };
        }
        return { ok: true, note: 'equal' };
    } catch (e) {
        return { ok: false, note: (e.stderr?.toString() || e.message).trim().split('\n').slice(-1)[0] };
    } finally {
        for (const ext of ['', '-wal', '-shm']) fs.rmSync(freshDb + ext, { force: true });
    }
};

const indexWallMs = (bin, root) => {
    const t0 = performance.now();
    execFileSync(bin, ['index', '--root', root], { stdio: 'pipe' });
    return performance.now() - t0;
};

const measureRepo = async (bin, corpusDir, outDir, repo, scales) => {
    const copy = path.join(outDir, 'work', repo);
    copyRepo(path.join(corpusDir, repo), copy);
    // Drop any existing git/index metadata so hooks and external gitdirs are never touched.
    fs.rmSync(path.join(copy, '.git'), { recursive: true, force: true });
    fs.rmSync(path.join(copy, '.galpi'), { recursive: true, force: true });
    git(copy, ['init', '-q']);
    git(copy, ['add', '-A']);
    git(copy, ['commit', '-q', '--allow-empty', '-m', 'base']);

    const codeFiles = git(copy, ['ls-files', '--', '*.ts', '*.tsx', '*.py', '*.go', '*.java'])
        .split('\n')
        .filter((f) => f && !f.endsWith('.d.ts') && !f.endsWith('_test.go') && !f.endsWith('package-info.java') && !f.endsWith('module-info.java'))
        .sort();
    const probe = PROBE_SYMBOL[repo] ?? [null, codeFiles[0]];

    const coldMs = indexWallMs(bin, copy);
    console.log(`${repo}: cold index ${fmt(coldMs)} ms (${codeFiles.length} editable code files)`);

    const scaleResults = [];
    for (const reqScale of scales) {
        const plan = planBulkCounts(reqScale, codeFiles.length);
        if (plan.total === 0) continue;
        const branch = `bulk-${plan.total}`;
        const sentinel = `BulkSentinel_${plan.total}`;
        git(copy, ['checkout', '-q', '-b', branch]);

        // 1. Modify files
        const toMod = codeFiles.slice(0, plan.modify);
        toMod.forEach((rel, i) => appendProbe(path.join(copy, rel), `BulkMod_${plan.total}_${i}`));
        // 2. Delete files
        const toDel = codeFiles.slice(plan.modify, plan.modify + plan.del);
        toDel.forEach((rel) => fs.rmSync(path.join(copy, rel), { force: true }));
        // 3. Rename files (skip Java class-name mismatch by renaming non-Java, or renaming with matching class for Java)
        const toRen = codeFiles.slice(plan.modify + plan.del, plan.modify + plan.del + plan.rename);
        let actualRenamed = 0;
        for (let i = 0; i < toRen.length; i++) {
            const rel = toRen[i];
            if (rel.endsWith('.java')) {
                // Keep Java file compilable/indexable by appending instead of breaking filename/class match
                appendProbe(path.join(copy, rel), `BulkRenSub_${plan.total}_${i}`);
            } else {
                const ext = path.extname(rel);
                const dstRel = rel.slice(0, -ext.length) + `_renamed_${plan.total}${ext}`;
                fs.renameSync(path.join(copy, rel), path.join(copy, dstRel));
                actualRenamed++;
            }
        }
        // 4. Add new files (first one defines sentinel)
        const templateRel = codeFiles[0];
        for (let i = 0; i < plan.add; i++) {
            const sym = i === 0 ? sentinel : `BulkNew_${plan.total}_${i}`;
            writeNewFile(copy, templateRel, `${plan.total}_${i}`, sym);
        }

        git(copy, ['add', '-A']);
        git(copy, ['commit', '-q', '-m', `bulk ${plan.total}`]);
        git(copy, ['checkout', '-q', 'main']);
        // Sync index back to clean main baseline
        indexWallMs(bin, copy);

        // --- A. CLI bulk checkout sync ---
        const coStart = performance.now();
        git(copy, ['checkout', '-q', branch]);
        const gitCheckoutMs = performance.now() - coStart;
        const cliSyncMs = indexWallMs(bin, copy);
        const cliParity = checkParity(bin, copy, path.join(outDir, 'work', `${repo}.cli-fresh.sqlite`));

        // Reset to main before live server test
        git(copy, ['checkout', '-q', 'main']);
        indexWallMs(bin, copy);

        // --- B. Live MCP server bulk checkout + revert ---
        const logPath = path.join(outDir, 'logs', `${repo}.bulk-${plan.total}.serve.log`);
        fs.mkdirSync(path.dirname(logPath), { recursive: true });
        const client = await connectMcp(bin, copy, logPath);
        let serverVisibleMs = null;
        let serverSettledMs = null;
        let revertSettledMs = null;
        let serverErrors = 0;
        const liveLatencies = [];
        try {
            // Wait for initial server readiness
            const readyDeadline = performance.now() + CAP_MS;
            while (performance.now() < readyDeadline) {
                const a = await client.call('find_symbol', probe[0] ? { name: probe[0], file: probe[1], snippets: false } : { file: probe[1] });
                if (!a.failed && !a.parsed.busy) break;
                await sleep(POLL_MS);
            }
            // Checkout bulk branch while server is watching
            git(copy, ['checkout', '-q', branch]);
            const t0 = performance.now();
            while (performance.now() - t0 < CAP_MS) {
                const a = await client.call('find_symbol', { name: sentinel, snippets: false });
                liveLatencies.push(a.ms);
                if (a.failed) serverErrors++;
                else if (a.parsed.found) {
                    serverVisibleMs ??= performance.now() - t0;
                    if (!a.parsed.busy) {
                        serverSettledMs = performance.now() - t0;
                        break;
                    }
                }
                await sleep(POLL_MS);
            }
            // Revert to main while server is watching
            git(copy, ['checkout', '-q', 'main']);
            const t1 = performance.now();
            while (performance.now() - t1 < CAP_MS) {
                const a = await client.call('find_symbol', { name: sentinel, snippets: false });
                liveLatencies.push(a.ms);
                if (a.failed) serverErrors++;
                else if (!a.parsed.found && !a.parsed.busy) {
                    revertSettledMs = performance.now() - t1;
                    break;
                }
                await sleep(POLL_MS);
            }
        } finally {
            await client.close();
        }
        const serverParity = checkParity(bin, copy, path.join(outDir, 'work', `${repo}.srv-fresh.sqlite`));

        scaleResults.push({
            requested: reqScale,
            changed_files: plan.total,
            breakdown: { modified: plan.modify, deleted: plan.del, added: plan.add, renamed: actualRenamed },
            git_checkout_ms: gitCheckoutMs,
            cli_sync_ms: cliSyncMs,
            speedup_vs_cold: coldMs / cliSyncMs,
            cli_parity: cliParity.ok,
            server_visible_ms: serverVisibleMs,
            server_settled_ms: serverSettledMs,
            revert_settled_ms: revertSettledMs,
            server_query_p50_ms: pct(liveLatencies, 50),
            server_query_p95_ms: pct(liveLatencies, 95),
            server_errors: serverErrors,
            server_parity: serverParity.ok,
        });
        console.log(
            `  ${repo} bulk-${plan.total}: cli=${fmt(cliSyncMs)}ms (${(coldMs / cliSyncMs).toFixed(1)}x), ` +
                `srv visible=${fmt(serverVisibleMs)}ms settled=${fmt(serverSettledMs)}ms revert=${fmt(revertSettledMs)}ms ` +
                `parity(cli=${cliParity.ok}, srv=${serverParity.ok})`
        );
    }

    // --- C. Ignored-folder event flood (.git, node_modules, gitignored target) ---
    git(copy, ['checkout', '-q', 'main']);
    const giPath = path.join(copy, '.gitignore');
    const giText = fs.existsSync(giPath) ? fs.readFileSync(giPath, 'utf8') : '';
    if (!/^\s*\/?target\/?\s*$/m.test(giText)) {
        fs.writeFileSync(giPath, giText + (giText && !giText.endsWith('\n') ? '\n' : '') + '/target/\n');
        git(copy, ['add', '.gitignore']);
        git(copy, ['commit', '-q', '-m', 'ignore target for flood test']);
    }
    indexWallMs(bin, copy);
    const floodLog = path.join(outDir, 'logs', `${repo}.flood.serve.log`);
    const floodClient = await connectMcp(bin, copy, floodLog);
    const floodDirs = [
        path.join(copy, '.git', 'galpi-flood-tmp'),
        path.join(copy, 'node_modules', 'galpi-flood-tmp'),
        path.join(copy, 'target', 'galpi-flood-tmp'),
    ];
    let floodResult;
    try {
        const readyDeadline = performance.now() + CAP_MS;
        while (performance.now() < readyDeadline) {
            const a = await floodClient.call('find_symbol', probe[0] ? { name: probe[0], file: probe[1], snippets: false } : { file: probe[1] });
            if (!a.failed && !a.parsed.busy) break;
            await sleep(POLL_MS);
        }
        floodDirs.forEach((d) => fs.mkdirSync(d, { recursive: true }));
        let flooding = true;
        let peakRssKb = await rssKbOf(floodClient.pid);
        const latencies = [];
        let errors = 0;
        let falseRefreshing = 0;

        const querier = (async () => {
            let i = 0;
            while (flooding) {
                const a = await floodClient.call('find_symbol', probe[0] ? { name: probe[0], file: probe[1], snippets: i % 2 === 1 } : { file: probe[1] });
                i++;
                latencies.push(a.ms);
                if (a.failed) errors++;
                else if (a.parsed.busy) falseRefreshing++;
                if (i % 10 === 0) peakRssKb = Math.max(peakRssKb, await rssKbOf(floodClient.pid));
                await sleep(10);
            }
            // Continue querying for 1s after flood ends to catch delayed debounce/watcher triggers
            const tailEnd = performance.now() + 1000;
            while (performance.now() < tailEnd) {
                const a = await floodClient.call('find_symbol', probe[0] ? { name: probe[0], file: probe[1], snippets: false } : { file: probe[1] });
                latencies.push(a.ms);
                if (a.failed) errors++;
                else if (a.parsed.busy) falseRefreshing++;
                await sleep(20);
            }
        })();

        const floodT0 = performance.now();
        for (let i = 0; i < FLOOD; i++) {
            const dir = floodDirs[i % floodDirs.length];
            const f = path.join(dir, `f_${i}.js`);
            fs.writeFileSync(f, `export function flood_${i}() { return ${i}; }\n`);
            if (i % 50 === 0) await sleep(1);
        }
        for (let i = 0; i < FLOOD; i++) {
            const dir = floodDirs[i % floodDirs.length];
            fs.rmSync(path.join(dir, `f_${i}.js`), { force: true });
            if (i % 100 === 0) await sleep(1);
        }
        const floodMs = performance.now() - floodT0;
        flooding = false;
        await querier;
        peakRssKb = Math.max(peakRssKb, await rssKbOf(floodClient.pid));
        floodResult = {
            flood_files: FLOOD,
            flood_ops: FLOOD * 2,
            flood_ms: floodMs,
            queries: latencies.length,
            errors,
            false_refreshing: falseRefreshing,
            query_p50_ms: pct(latencies, 50),
            query_p95_ms: pct(latencies, 95),
            query_max_ms: pct(latencies, 100),
            peak_rss_mb: peakRssKb / 1024,
        };
        console.log(
            `  ${repo} flood(${FLOOD} files): ${fmt(floodMs)}ms, queries=${latencies.length}, ` +
                `p50=${fmt(floodResult.query_p50_ms)}ms p95=${fmt(floodResult.query_p95_ms)}ms, ` +
                `false_refreshing=${falseRefreshing}, errors=${errors}, peak_rss=${fmt(floodResult.peak_rss_mb)}MB`
        );
    } finally {
        await floodClient.close();
        floodDirs.forEach((d) => fs.rmSync(d, { recursive: true, force: true }));
    }

    fs.rmSync(copy, { recursive: true, force: true });
    return { repo, editable_files: codeFiles.length, cold_index_ms: coldMs, bulk_switches: scaleResults, ignored_flood: floodResult };
};

const renderMd = (report) => {
    const lines = [
        `# Bulk Git Checkout & Ignored-Folder Event Flood Benchmark (${report.started})`,
        '',
        `- os: \`${report.os}\`, load: \`${report.load_start}\` -> \`${report.load_end}\``,
        `- scales: \`${report.scales.join(', ')}\` files, ignored flood: \`${report.flood}\` files (\`.git\`, \`node_modules\`, \`target\`)`,
        '',
        '## Bulk `git checkout` recovery',
        '',
        '| repository | cold index (ms) | changed files | CLI sync (ms) | speedup | server visible (ms) | server settled (ms) | revert settled (ms) | query p50/p95 during switch (ms) | errors | parity (CLI/srv) |',
        '| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- | ---: | :---: |',
    ];
    for (const r of report.repos) {
        for (const s of r.bulk_switches) {
            lines.push(
                `| \`${r.repo}\` | ${fmt(r.cold_index_ms)} | ${s.changed_files} | ${fmt(s.cli_sync_ms)} | ${s.speedup_vs_cold.toFixed(1)}x | ` +
                    `${fmt(s.server_visible_ms)} | ${fmt(s.server_settled_ms)} | ${fmt(s.revert_settled_ms)} | ` +
                    `${fmt(s.server_query_p50_ms)} / ${fmt(s.server_query_p95_ms)} | ${s.server_errors} | ${s.cli_parity ? 'ok' : 'DIFF'} / ${s.server_parity ? 'ok' : 'DIFF'} |`
            );
        }
    }
    lines.push(
        '',
        '## Ignored-folder event flood (`.git`, `node_modules`, `target`)',
        '',
        '| repository | flood files (create+delete) | flood duration (ms) | queries served | query p50 (ms) | query p95 (ms) | query max (ms) | false `refreshing` | errors | peak RSS (MB) |',
        '| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |'
    );
    for (const r of report.repos) {
        const f = r.ignored_flood;
        lines.push(
            `| \`${r.repo}\` | ${f.flood_files} (${f.flood_ops} ops) | ${fmt(f.flood_ms)} | ${f.queries} | ` +
                `${fmt(f.query_p50_ms)} | ${fmt(f.query_p95_ms)} | ${fmt(f.query_max_ms)} | ${f.false_refreshing} | ${f.errors} | ${fmt(f.peak_rss_mb)} |`
        );
    }
    return lines.join('\n') + '\n';
};

const selfCheck = () => {
    assert.deepEqual(planBulkCounts(50, 500), { total: 50, modify: 35, del: 5, add: 5, rename: 5 });
    assert.deepEqual(planBulkCounts(500, 100), { total: 99, modify: 72, del: 9, add: 9, rename: 9 });
    assert.equal(pct([10, 20, 30, 40, 50], 50), 30);
    assert.equal(pct([10, 20, 30, 40, 50], 95), 50);
    assert.equal(pct([], 50), null);
    console.log('bulk-git self-check ok');
};

if (process.argv[2] === '--self-check') {
    selfCheck();
} else {
    const [outArg, ...repos] = process.argv.slice(2);
    if (!outArg) throw new Error('pass output directory');
    const outDir = path.resolve(outArg);
    const bin = path.resolve(process.env.GALPI || path.join(HERE, '../target/release/galpi'));
    const corpusDir = path.resolve(process.env.CORPUS || path.join(HERE, '../.corpus'));
    const scales = (process.env.SCALES || '50 200 500').split(/\s+/).filter(Boolean).map(Number);
    const targets = repos.length ? repos : ['outline', 'go-prometheus', 'java-junit'];
    fs.mkdirSync(outDir, { recursive: true });

    const load = () => `${execFileSync('uptime').toString().trim()} (${os.cpus().length} cores)`;
    const report = {
        started: new Date().toISOString(),
        os: `${os.platform()} ${os.arch()}`,
        load_start: load(),
        load_end: '',
        scales,
        flood: FLOOD,
        repos: [],
    };
    for (const repo of targets) {
        report.repos.push(await measureRepo(bin, corpusDir, outDir, repo, scales));
    }
    report.load_end = load();
    fs.rmSync(path.join(outDir, 'work'), { recursive: true, force: true });
    const md = renderMd(report);
    fs.writeFileSync(path.join(outDir, 'bulk-git.json'), JSON.stringify(report, null, 2));
    fs.writeFileSync(path.join(outDir, 'bulk-git.md'), md);
    process.stdout.write(md);
}
