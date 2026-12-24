// Measures galpi and other tools (CodeGraph, Gortex, Madar) on the same repositories and builds the performance tables. Called by measure/perf.sh.
// Usage: node perf.mjs <output folder> [repository name...]     To check only the harness: node perf.mjs --self-check
// Six things are measured per repository and tool:
//   first index: from starting the index command on a fresh copy without an index until it ends. Tools alternate for RUNS rounds, and the order rotates by one each round (A,B,C,D then B,C,D,A)
//   peak memory: RSS of the indexing process group
//   index size: total file size on disk right after indexing
//   work done: files read, nodes, call links, errors. Failed runs or runs over the limit (CAP) are not recorded as times
//   query: with the server running, asks "who calls this symbol" ASKS times for each of three symbols, through the path an agent uses (MCP)
//   edit reflection: from appending a function to one file until that name appears in the graph. Asking a running server and running the update command are measured separately
// Nothing is written to the downloaded repositories. Each tool indexes its own copy, and each tool's home folder lives separately inside the output folder.
// Supports macOS (/usr/bin/time -l, cp -Rc) and Linux (/usr/bin/time -v when present, cp -R).
import assert from 'node:assert/strict';
import { execFile, execFileSync, spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import readline from 'node:readline';
import { DatabaseSync } from 'node:sqlite';
import { promisify } from 'node:util';
import { readAnswer } from './answer.mjs';

const LIMIT = 50; // callers requested per query. Every tool gets the same value
const GALPI_MAX_LIMIT = 1000; // MAX_LIMIT in src/query.rs
const ASKS = 10;
const EDITS = 5;
const POLL_MS = +(process.env.POLL_MS ?? 20); // pause before asking a running server again. Smaller gives a finer reflection time
const SAMPLE_MS = 200;
const QUIET_MS = 3000; // if the server log stays quiet this long, background work is considered done

// Three symbols to ask and one file to edit per repository. Commits are pinned (measure/corpus/typescript.txt), so they do not change.
// Symbols are export functions in .ts files outside test folders, a mix of many and few callers.
// The file to edit is the middle file when .ts files, excluding tests and declaration files, are sorted by size.
const REPOS = {
    'shadcn-admin': { edit: 'src/config/fonts.ts', symbols: ['cn@src/lib/utils.ts', 'getCookie@src/lib/cookies.ts', 'sleep@src/lib/utils.ts'] },
    'vue-core': { edit: 'packages/server-renderer/src/helpers/ssrRenderAttrs.ts', symbols: ['isReactive@packages/reactivity/src/reactive.ts', 'queueJob@packages/runtime-core/src/scheduler.ts', 'resolveComponent@packages/runtime-core/src/helpers/resolveAssets.ts'] },
    'nest-linked': { edit: 'packages/platform-node/interfaces/nest-node-body-parser.interface.ts', symbols: ['listenOnLoopback@integration/_support/listen-on-loopback.ts', 'markRejectedByPipes@packages/core/router/rejected-by-pipes.ts', 'getClassRef@packages/core/helpers/class-ref-registry.ts'] },
    outline: { edit: 'app/components/LazyLoad.ts', symbols: ['errToString@shared/utils/error.ts', 'settingsPath@shared/utils/routeHelpers.ts', 'pathToUrl@server/mcp/util.ts'] },
    immich: { edit: 'web/src/lib/utils/invocationTracker.ts', symbols: ['nonEmptyPartial@server/src/validation.ts', 'getFilenameExtension@server/src/utils/file.ts', 'mapPerson@server/src/dtos/person.dto.ts'] },
    vscode: { edit: 'src/vs/workbench/api/common/extHostDecorations.ts', symbols: ['toDisposable@src/vs/base/common/lifecycle.ts', 'assertNever@src/vs/base/common/assert.ts', 'createCancelablePromise@src/vs/base/common/async.ts'] },
    // Python repositories (measure/corpus/python.txt). Symbols are module functions in .py files outside test, docs and example folders whose name is unique in the repository,
    // ranked by call sites pyright resolved: the first, the one at the top 10%, and the middle one. The file to edit is the middle .py of the same range sorted by size.
    'py-flask': { edit: 'src/flask/json/tag.py', symbols: ['url_for@src/flask/helpers.py', 'jsonify@src/flask/json/__init__.py', 'prepare_import@src/flask/cli.py'] },
    'py-pytest': { edit: 'src/_pytest/assertion/util.py', symbols: ['raises@src/_pytest/raises.py', 'symlink_or_skip@src/_pytest/pathlib.py', 'get_optionflags@src/_pytest/doctest.py'] },
    'py-fastapi': { edit: 'fastapi/_compat/__init__.py', symbols: ['Depends@fastapi/param_functions.py', 'Cookie@fastapi/param_functions.py', 'get_typed_annotation@fastapi/dependencies/utils.py'] },
    'py-sqlalchemy': { edit: 'lib/sqlalchemy/__init__.py', symbols: ['select@lib/sqlalchemy/sql/_selectable_constructors.py', 'association_proxy@lib/sqlalchemy/ext/associationproxy.py', 'sort_tables_and_constraints@lib/sqlalchemy/sql/ddl.py'] },
    'py-django': { edit: 'django/contrib/admin/templatetags/base.py', symbols: ['reverse@django/urls/base.py', 'get_user_model@django/contrib/auth/__init__.py', 'strip_tags@django/utils/html.py'] },
    'py-langchain': { edit: 'libs/langchain/langchain_classic/callbacks/sagemaker_callback.py', symbols: ['create_importer@libs/langchain/langchain_classic/_api/module_import.py', 'loads@libs/core/langchain_core/load/load.py', 'merge_obj@libs/core/langchain_core/utils/_merge.py'] },
    'py-home-assistant': { edit: 'homeassistant/components/device_automation/entity.py', symbols: ['async_setup_component@homeassistant/setup.py', 'get_device_connection@homeassistant/components/lcn/helpers.py', 'async_text_to_speech@homeassistant/components/assist_pipeline/response_audio.py'] },
    // Go repositories (measure/corpus/go.txt). The range is the .go files go/types read, excluding test files (_test.go) and test, docs, example and vendor folders.
    // Symbols are package-level functions in that range whose name is unique in the repository, ranked by call sites go/types resolved: the first, the one at the top 10%, and the middle one.
    // The file to edit is the middle .go of the same range sorted by size.
    'go-cobra': { edit: 'zsh_completions.go', symbols: ['WriteStringAndCheck@cobra.go', 'MaximumNArgs@args.go', 'ld@cobra.go'] },
    'go-gin': { edit: 'render/render.go', symbols: ['CreateTestContext@test_helpers.go', 'BytesToString@internal/bytesconv/bytesconv.go', 'BasicAuthForProxy@auth.go'] },
    'go-caddy': { edit: 'modules/logging/netwriter.go', symbols: ['RegisterModule@modules.go', 'specificity@caddyconfig/httpcaddyfile/httptype.go', 'configFileWithRespectToDefault@cmd/commandfuncs.go'] },
    'go-hugo': { edit: 'tpl/time/time.go', symbols: ['TestE@hugolib/integrationtest_builder.go', 'NewDecoder@resources/images/meta/meta.go', 'lexShortcodeQuotedParamVal@parser/pageparser/pagelexer_shortcode.go'] },
    'go-etcd': { edit: 'server/etcdserver/api/v3alarm/alarms.go', symbols: ['ExitWithError@pkg/cobrautl/error.go', 'NewDoubleBarrier@client/v3/experimental/recipes/double_barrier.go', 'readRaw@tools/etcd-dump-logs/raw.go'] },
    'go-prometheus': { edit: 'tsdb/ooo_head.go', symbols: ['MustNewMatcher@model/labels/matcher.go', 'newPool@storage/remote/intern.go', 'NewEmptyTargetRetriever@web/api/testhelpers/mocks.go'] },
    // Java repositories (measure/corpus/java.txt). The range is the .java files javac read, excluding test, docs, example and benchmark folders.
    // Symbols are static methods in that range whose name is unique in the repository, ranked by call sites javac resolved: the first, the one at the top 10%, and the middle one.
    // petclinic has fewer than three such methods, so non-static methods were counted too. The file to edit is the middle .java with a top-level class in the same range, sorted by size.
    'java-petclinic': { edit: 'src/main/java/org/springframework/samples/petclinic/owner/PetValidator.java', symbols: ['setName@src/main/java/org/springframework/samples/petclinic/model/NamedEntity.java', 'addPet@src/main/java/org/springframework/samples/petclinic/owner/Owner.java', 'setAddress@src/main/java/org/springframework/samples/petclinic/owner/Owner.java'] },
    'java-gson': { edit: 'gson/src/main/java/com/google/gson/internal/bind/EnumTypeAdapter.java', symbols: ['parseString@gson/src/main/java/com/google/gson/JsonParser.java', 'constructorToString@gson/src/main/java/com/google/gson/internal/reflect/ReflectionHelper.java', 'requiresOwnerType@gson/src/main/java/com/google/gson/internal/GsonTypes.java'] },
    'java-commons-lang': { edit: 'src/main/java/org/apache/commons/lang3/CharSetUtils.java', symbols: ['isJavaVersionAtLeast@src/main/java/org/apache/commons/lang3/SystemUtils.java', 'endsWithIgnoreCase@src/main/java/org/apache/commons/lang3/StringUtils.java', 'isValidAnnotationMemberType@src/main/java/org/apache/commons/lang3/AnnotationUtils.java'] },
    'java-junit': { edit: 'junit-vintage-engine/src/main/java/org/junit/vintage/engine/discovery/UniqueIdFilter.java', symbols: ['event@junit-platform-testkit/src/main/java/org/junit/platform/testkit/engine/EventConditions.java', 'getLocation@junit-platform-commons/src/main/java/org/junit/platform/commons/util/ClassLoaderUtils.java', 'removeExtension@junit-platform-commons/src/main/java/org/junit/platform/commons/util/SearchPathUtils.java'] },
    'java-rxjava': { edit: 'src/main/java/io/reactivex/rxjava3/internal/operators/completable/CompletableMergeArrayDelayError.java', symbols: ['throwIfFatal@src/main/java/io/reactivex/rxjava3/exceptions/Exceptions.java', 'isError@src/main/java/io/reactivex/rxjava3/internal/util/NotificationLite.java', 'isSubscription@src/main/java/io/reactivex/rxjava3/internal/util/NotificationLite.java'] },
    'rust-fd': { edit: 'src/dir_entry.rs', symbols: ['sanitize_string@src/sanitize.rs', 'remove_extension@src/fmt/input.rs', 'batch@src/exec/job.rs'] },
    'rust-ripgrep': { edit: 'crates/printer/src/jsont.rs', symbols: ['parse_low_raw@crates/core/flags/parse.rs', 'sparse@crates/regex/src/non_matching.rs', 'try_resolve_binary@crates/cli/src/decompress.rs'] },
    'rust-tokio': { edit: 'tokio-stream/src/stream_ext/chunks_timeout.rs', symbols: ['sleep@tokio/src/time/sleep.rs', 'get_state@tokio/src/sync/notify.rs', 'can_read_output@tokio/src/runtime/task/harness.rs'] },
    'rust-rust-analyzer': { edit: 'crates/ide-assists/src/handlers/replace_turbofish_with_explicit_type.rs', symbols: ['check_relevance@crates/ide-completion/src/render.rs', 'generic_args_sans_defaults@crates/hir-ide/src/display.rs', 'display_fmt_path@crates/hir-expand/src/mod_path.rs'] },
    'java-netty': { edit: 'codec-compression/src/main/java/io/netty/handler/codec/compression/Bzip2MoveToFrontTable.java', symbols: ['cached@common/src/main/java/io/netty/util/AsciiString.java', 'formatErrorMessage@codec-http2/src/main/java/io/netty/handler/codec/http2/Http2Exception.java', 'SSL_getTask@codec-classes-quic/src/main/java/io/netty/handler/codec/quic/BoringSSL.java'] },
};

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const median = (values) => {
    const sorted = [...values].sort((a, b) => a - b);
    const half = sorted.length >> 1;
    return sorted.length === 0 ? null : sorted.length % 2 ? sorted[half] : (sorted[half - 1] + sorted[half]) / 2;
};
const spread = (values) => ({ median: median(values), min: Math.min(...values), max: Math.max(...values), n: values.length });
const alive = (pid) => {
    try {
        return process.kill(pid, 0);
    } catch {
        return false;
    }
};
// The limit given to one stage. Returns the remaining ms
const budget = (capMs) => {
    const end = performance.now() + capMs;
    return () => Math.max(1, end - performance.now());
};
const until = async (check, capMs) => {
    const started = performance.now();
    while (!(await check())) {
        if (performance.now() - started > capMs) return false;
        await sleep(POLL_MS);
    }
    return true;
};
// Total size (bytes) of files and folders. Symlinks are not followed
const bytes = (paths) => {
    let sum = 0;
    for (const p of paths) {
        const stat = fs.lstatSync(p, { throwIfNoEntry: false });
        if (stat?.isDirectory()) sum += bytes(fs.readdirSync(p).map((name) => path.join(p, name)));
        else if (stat?.isFile()) sum += stat.size;
    }
    return sum;
};
const sqlOne = (file, query, ...params) => {
    const db = new DatabaseSync(file, { readOnly: true });
    try {
        return Object.values(db.prepare(query).get(...params) ?? {})[0] ?? null;
    } finally {
        db.close();
    }
};

const ps = promisify(execFile);
// Every process under the root pids and their RSS total (KB)
const tree = async (roots) => {
    const { stdout } = await ps('ps', ['-axo', 'pid=,ppid=,rss=']);
    const kids = new Map();
    const rss = new Map();
    for (const line of stdout.split('\n')) {
        const [pid, ppid, kb] = line.trim().split(/\s+/).map(Number);
        if (!pid) continue;
        rss.set(pid, kb);
        if (!kids.has(ppid)) kids.set(ppid, []);
        kids.get(ppid).push(pid);
    }
    const seen = new Set();
    const stack = roots.filter((pid) => rss.has(pid));
    while (stack.length) {
        const pid = stack.pop();
        if (seen.has(pid)) continue;
        seen.add(pid);
        stack.push(...(kids.get(pid) ?? []));
    }
    return { pids: [...seen], kb: [...seen].reduce((sum, pid) => sum + rss.get(pid), 0) };
};
// roots is an array that may grow while measuring. When stopped, returns the largest total (KB) seen meanwhile
const watchRss = (roots) => {
    let peak = 0;
    let busy = false;
    const timer = setInterval(async () => {
        if (busy) return;
        busy = true;
        peak = Math.max(peak, (await tree(roots).catch(() => ({ kb: 0 }))).kb);
        busy = false;
    }, SAMPLE_MS);
    return () => (clearInterval(timer), peak);
};

// Parses peak RSS (KB) and CPU time (seconds) from `/usr/bin/time -l` (macOS) or `/usr/bin/time -v` (Linux).
const parseTimeOutput = (text, platform = process.platform) => {
    if (platform === 'darwin') {
        const rss = /(\d+)\s+maximum resident set size/.exec(text);
        const cpu = /([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys/.exec(text);
        return { rss_time_kb: rss ? +rss[1] / 1024 : 0, cpu_s: cpu ? +cpu[2] + +cpu[3] : null };
    }
    const rss = /Maximum resident set size \(kbytes\):\s*(\d+)/i.exec(text);
    const user = /User time \(seconds\):\s*([\d.]+)/i.exec(text);
    const sys = /System time \(seconds\):\s*([\d.]+)/i.exec(text);
    return { rss_time_kb: rss ? +rss[1] : 0, cpu_s: user && sys ? +user[1] + +sys[1] : null };
};

const HAS_USR_TIME = fs.existsSync('/usr/bin/time');

// Runs one command under /usr/bin/time (-l on macOS, -v on Linux when installed). Over the limit, the whole process group is killed and reported as capped.
// Wall clock is from when this process started the command until it learned the command ended. Times the tool reports itself are read separately.
const run = (cmd, args, { env, cwd, capMs, roots }) => new Promise((resolve) => {
    const started = performance.now();
    const began = Date.now();
    const useTime = HAS_USR_TIME && (process.platform === 'darwin' || process.platform === 'linux');
    const spawnCmd = useTime ? '/usr/bin/time' : cmd;
    const spawnArgs = useTime ? [process.platform === 'darwin' ? '-l' : '-v', cmd, ...args] : args;
    const child = spawn(spawnCmd, spawnArgs, { env, cwd, detached: true, stdio: ['ignore', 'pipe', 'pipe'] });
    groups.add(child.pid);
    let text = '';
    let capped = false;
    child.stdout.on('data', (chunk) => (text += chunk));
    child.stderr.on('data', (chunk) => (text += chunk));
    const stopRss = roots ? (roots.push(child.pid), null) : watchRss([child.pid]);
    const timer = setTimeout(() => {
        capped = true;
        try {
            process.kill(-child.pid, 'SIGKILL');
        } catch {}
    }, capMs);
    child.on('exit', async (exit, signal) => {
        const wall_ms = performance.now() - started;
        clearTimeout(timer);
        // Collect the remaining output. Do not wait long even if a leftover process holds the pipe
        await Promise.race([new Promise((closed) => child.on('close', closed)), sleep(500)]);
        // CPU seconds divided by wall clock shows how many cores were used. Meaningless for Gortex, where the daemon does the work and this is the command's value
        const { rss_time_kb, cpu_s } = useTime ? parseTimeOutput(text) : { rss_time_kb: 0, cpu_s: null };
        resolve({ exit, signal, capped, wall_ms, began, text, cpu_s, rss_time_kb, rss_tree_kb: stopRss?.() ?? 0 });
    });
});

// Starts an MCP server and calls tools. Servers are handled the same way as in measure/query-time.mjs and measure/served.mjs.
const connect = async (cmd, args, { env, cwd, log, capMs }) => {
    const errors = fs.openSync(log, 'a');
    const server = spawn(cmd, args, { env, cwd, detached: true, stdio: ['pipe', 'pipe', errors] });
    fs.closeSync(errors);
    groups.add(server.pid);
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
    const request = (method, params, ms) => new Promise((resolve, reject) => {
        const id = ++next;
        const timer = setTimeout(() => (waiting.delete(id), reject(new Error('no answer within the limit'))), ms);
        waiting.set(id, (message) => (clearTimeout(timer), resolve(message)));
        send({ id, method, params });
    });
    const close = () => {
        server.stdin.end();
        try {
            process.kill(-server.pid, 'SIGKILL');
        } catch {}
    };
    try {
        await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'measure', version: '0' } }, capMs);
    } catch (error) {
        close();
        throw error;
    }
    send({ method: 'notifications/initialized' });
    const call = async ([name, input], ms) => {
        const answer = await request('tools/call', { name, arguments: input }, ms);
        const failed = Boolean(answer.error || answer.result?.isError);
        return { failed, text: answer.result?.content?.map((part) => part.text ?? '').join('\n') ?? JSON.stringify(answer.error ?? answer) };
    };
    return { call, close };
};

// ---- per-tool parts ----
// index: measures one index run and returns run()'s result        counts: work done (files, nodes, call links, errors, self-reported time)
// size: size of the index files                                    up/down: start and stop the server (do nothing if absent)
// serve: MCP server command                                        callers/read: request asking for callers and reading the answer
// lookup/sees: request asking whether a name is in the graph and reading the answer
// sync/stored: update command, and whether the name is in the stored index afterwards (the stored file is read directly so a query cannot update it itself)
const bin = (name) => process.env[name] ?? '';
const json = (text) => {
    try {
        return JSON.parse(text);
    } catch {
        return {};
    }
};

// Binaries from before answers became text (GALPI_BASE) answer in JSON. Read those answers into the same shape so versions can be compared.
const galpiAnswer = (text) => {
    if (!text.startsWith('{')) return readAnswer(text);
    const a = json(text);
    const total = a.total?.confirmed_callers === undefined ? null : a.total.confirmed_callers + a.total.unconfirmed_callers;
    return { returned: a.callers?.length ?? 0, total, busy: Boolean(a.refreshing), found: Boolean(a.symbol), sourceLines: a.total?.source_lines ?? 0 };
};

const galpiCallers = (symbol, limit) => ['find_symbol', { name: symbol.name, file: symbol.file, limit, snippets: false }];

// Starting from the warm-up answer, find the line limit that yields the real caller count, outside the measured time. Older binaries are matched by their real answer too.
const tuneGalpi = async (symbol, first, ask) => {
    let answer = galpiAnswer(first.text);
    const total = answer.total;
    if (total === null) return null;
    const target = Math.min(total, LIMIT);
    const guess = Math.min(GALPI_MAX_LIMIT, answer.sourceLines + 2 * target + 4);
    let limit = LIMIT;
    let low = 1;
    let high = GALPI_MAX_LIMIT;
    while (answer.returned !== target) {
        if (answer.returned < target) low = limit + 1;
        else high = limit - 1;
        if (low > high) return { note: `cannot fit ${target} callers within the line limit (last answer ${answer.returned})` };
        limit = low <= guess && guess <= high ? guess : Math.floor((low + high) / 2);
        const next = await ask(galpiCallers(symbol, limit));
        answer = galpiAnswer(next.text);
        if (next.failed || answer.busy || answer.total !== total) return { note: 'the graph changed or a query failed while matching the caller count' };
    }
    return { request: galpiCallers(symbol, limit), target };
};

// Takes the binary's location as an argument so an earlier version's binary (GALPI_BASE) can be measured in the same rounds.
const galpiAt = (which) => ({
    done: '`galpi index` process ends',
    memory: 'larger of `/usr/bin/time -l` max RSS and the process-group RSS total seen with `ps`',
    asks: 'MCP `find_symbol` (name, file, limit, snippets: false)',
    updates: 'server: file watching in `galpi serve`. command: `galpi index`',
    version: () => `sha256 ${crypto.createHash('sha256').update(fs.readFileSync(bin(which))).digest('hex').slice(0, 12)}`,
    index: (ctx, capMs) => run(bin(which), ['index', '--root', ctx.copy, '--db', ctx.db], { env: ctx.env, capMs }),
    counts: (ctx, ran) => {
        const m = /(\d+) files, (\d+) symbols, (\d+) calls, \d+ imports in (\d+) ms/.exec(ran.text);
        return m && { files: +m[1], nodes: +m[2], calls: +m[3], errors: sqlOne(ctx.db, 'SELECT count(*) FROM file WHERE unreadable'), self_ms: +m[4] };
    },
    size: (ctx) => bytes([ctx.db, `${ctx.db}-wal`]),
    serve: (ctx) => [bin(which), ['serve', '--root', ctx.copy, '--db', ctx.db]],
    // Ask without the calling lines' source. Asking for it adds the time to read the calling files and measures something other than earlier values
    callers: (ctx, symbol) => galpiCallers(symbol, LIMIT),
    tune: tuneGalpi,
    read: (answer) => (({ returned, total, busy }) => ({ returned, total, busy }))(galpiAnswer(answer.text)),
    lookup: (ctx, probe) => ['find_symbol', { name: probe }],
    sees: (answer) => (({ found, busy }) => ({ seen: found, busy }))(galpiAnswer(answer.text)),
    sync: (ctx) => [bin(which), ['index', '--root', ctx.copy, '--db', ctx.db]],
    stored: (ctx, probe) => sqlOne(ctx.db, 'SELECT count(*) FROM symbol WHERE name = ?', probe) > 0,
});
const galpi = galpiAt('GALPI');

const codegraphDb = (ctx) => path.join(ctx.copy, '.codegraph/codegraph.db');
const codegraph = {
    done: '`codegraph init -y` process ends',
    memory: galpi.memory,
    asks: 'MCP `codegraph_callers` (symbol, file, limit). `codegraph serve --mcp` with default settings does not list this tool but answers when called',
    updates: 'server: file watching in the daemon `codegraph serve --mcp` starts. command: `codegraph sync`',
    version: (ctx) => execFileSync(bin('CODEGRAPH'), ['--version'], { env: ctx.env }).toString().trim(),
    index: (ctx, capMs) => run(bin('CODEGRAPH'), ['init', '-y', ctx.copy], { env: ctx.env, capMs }),
    counts: (ctx, ran) => {
        const status = json(execFileSync(bin('CODEGRAPH'), ['status', '-j', ctx.copy], { env: ctx.env }).toString());
        if (status.index?.state !== 'complete') return null;
        const self = /in ([\d.]+)(ms|s)\b/.exec(ran.text);
        return {
            files: status.fileCount,
            nodes: status.nodeCount,
            calls: sqlOne(codegraphDb(ctx), "SELECT count(*) FROM edges WHERE kind = 'calls'"),
            errors: status.index.filesWithParseErrors,
            self_ms: self ? +self[1] * (self[2] === 's' ? 1000 : 1) : null,
        };
    },
    size: (ctx) => bytes([codegraphDb(ctx), `${codegraphDb(ctx)}-wal`]),
    serve: (ctx) => [bin('CODEGRAPH'), ['serve', '--mcp']],
    // The daemon serve starts stays for 5 minutes after the client disconnects. Stop it with the recorded pid
    down: async (ctx) => {
        const pid = json(fs.readFileSync(path.join(ctx.copy, '.codegraph/daemon.pid'), 'utf8')).pid;
        if (pid && alive(pid)) process.kill(pid, 'SIGTERM');
        if (pid && !(await until(() => !alive(pid), 5000))) process.kill(pid, 'SIGKILL');
    },
    callers: (ctx, symbol) => ['codegraph_callers', { symbol: symbol.name, file: symbol.file, limit: LIMIT }],
    read: (answer) => ({ returned: answer.text.split('\n').filter((line) => line.startsWith('- ')).length, total: null, busy: false }),
    lookup: (ctx, probe) => ['codegraph_search', { query: probe, limit: 5 }],
    // Java methods are written as (method)
    sees: (answer, probe) => ({ seen: answer.text.includes(`**${probe}** (function)`) || answer.text.includes(`**${probe}** (method)`), busy: false }),
    sync: (ctx) => [bin('CODEGRAPH'), ['sync', ctx.copy]],
    stored: (ctx, probe) => sqlOne(codegraphDb(ctx), 'SELECT count(*) FROM nodes WHERE name = ?', probe) > 0,
};

const spannercgDb = (ctx) => path.join(ctx.copy, '.spannercg/spannercg.db');
const spannercg = {
    ...codegraph,
    done: '`spannercg index -q` process ends (local graph only, no Spanner)',
    asks: 'MCP `spannercg_callers` (symbol, file, limit), listed with SPANNERCG_MCP_TOOLS',
    updates: 'server: file watching in the daemon `spannercg serve --mcp` starts. command: `spannercg sync`',
    version: (ctx) => execFileSync(bin('SPANNERCG'), ['--version'], { env: ctx.env }).toString().trim(),
    index: (ctx, capMs) => run(bin('SPANNERCG'), ['index', '-q', ctx.copy], { env: ctx.env, capMs }),
    counts: (ctx) => ({
        files: sqlOne(spannercgDb(ctx), 'SELECT count(*) FROM files'),
        nodes: sqlOne(spannercgDb(ctx), 'SELECT count(*) FROM nodes'),
        calls: sqlOne(spannercgDb(ctx), "SELECT count(*) FROM edges WHERE kind = 'calls'"),
        errors: null,
        self_ms: null,
    }),
    size: (ctx) => bytes([spannercgDb(ctx), `${spannercgDb(ctx)}-wal`]),
    serve: () => [bin('SPANNERCG'), ['serve', '--mcp']],
    down: async (ctx) => {
        const dir = path.join(ctx.home, '.spannercg/run');
        for (const name of fs.existsSync(dir) ? fs.readdirSync(dir) : []) {
            const file = path.join(dir, name, 'daemon.pid');
            const pid = fs.existsSync(file) && json(fs.readFileSync(file, 'utf8')).pid;
            if (!pid || !alive(pid)) continue;
            process.kill(pid, 'SIGTERM');
            if (!(await until(() => !alive(pid), 5000))) process.kill(pid, 'SIGKILL');
        }
    },
    callers: (ctx, symbol) => ['spannercg_callers', { symbol: symbol.name, file: symbol.file, limit: LIMIT }],
    lookup: (ctx, probe) => ['spannercg_search', { query: probe, limit: 5 }],
    sync: (ctx) => [bin('SPANNERCG'), ['sync', ctx.copy]],
    stored: (ctx, probe) => sqlOne(spannercgDb(ctx), 'SELECT count(*) FROM nodes WHERE name = ?', probe) > 0,
};

const madarGraph = (ctx) => JSON.parse(fs.readFileSync(path.join(ctx.copy, 'out/graph.json'), 'utf8'));
const madar = {
    done: '`madar generate --no-html` process ends',
    memory: galpi.memory,
    asks: 'MCP `impact` (node_id, depth 1, edge_types calls). node_id is looked up by file and name in graph.json before measuring',
    updates: 'server: `madar serve --stdio --auto-refresh` as the installer writes it. command: `madar generate --update --no-html`',
    version: (ctx) => execFileSync(bin('MADAR'), ['--version'], { env: ctx.env }).toString().trim(),
    index: (ctx, capMs) => run(bin('MADAR'), ['generate', ctx.copy, '--no-html'], { env: ctx.env, capMs }),
    counts: (ctx, ran) => {
        const files = /Extracted: (\d+) code file/.exec(ran.text);
        const failed = /Indexing: .*?(\d+) failed/.exec(ran.text);
        const graph = madarGraph(ctx);
        return files && { files: +files[1], nodes: graph.nodes.length, calls: graph.links.filter((link) => link.relation === 'calls').length, errors: failed ? +failed[1] : null, self_ms: null };
    },
    size: (ctx) => bytes([path.join(ctx.copy, 'out')]),
    serve: (ctx) => [bin('MADAR'), ['serve', '--stdio', '--auto-refresh']],
    callers: (ctx, symbol) => {
        ctx.madarNodes ??= madarGraph(ctx).nodes;
        // Java methods are written with a dot before the name (.name())
        const node = ctx.madarNodes.find((n) => (n.label === `${symbol.name}()` || n.label === `.${symbol.name}()`) && n.source_file?.endsWith(`/${symbol.file}`));
        return ['impact', { ...(node ? { node_id: node.id } : { label: symbol.name }), depth: 1, edge_types: ['calls'] }];
    },
    read: (answer) => {
        const callers = json(answer.text).direct_dependents?.filter((d) => d.relation === 'calls').length ?? 0;
        return { returned: callers, total: callers, busy: false };
    },
    // Java methods are found only when the label is given as written (.name())
    lookup: (ctx, probe, file) => ['impact', { label: file.endsWith('.java') ? `.${probe}()` : probe, depth: 1, edge_types: ['calls'] }],
    sees: (answer, probe) => ({ seen: [`${probe}()`, `.${probe}()`].includes(json(answer.text).target), busy: false }),
    sync: (ctx) => [bin('MADAR'), ['generate', ctx.copy, '--update', '--no-html']],
    stored: (ctx, probe) => new RegExp(`"label":\\s*"\\.?${probe}\\(\\)"`).test(fs.readFileSync(path.join(ctx.copy, 'out/graph.json'), 'utf8')),
};

// In Gortex the daemon holds the index. Each run starts a new daemon in an empty home folder so the store (~/.gortex/store) is empty.
const gortexHome = (ctx, ...parts) => path.join(ctx.home, '.gortex', ...parts);
const gortexPid = (ctx) => +fs.readFileSync(gortexHome(ctx, 'cache/daemon.pid'), 'utf8').trim();
const gortexCli = (ctx, args, options = {}) => execFileSync(bin('GORTEX'), args, { env: ctx.env, stdio: ['ignore', 'pipe', 'ignore'], ...options }).toString();
const gortexUp = async (ctx) => {
    if (fs.existsSync(gortexHome(ctx, 'cache/daemon.pid')) && alive(gortexPid(ctx))) return;
    execFileSync(bin('GORTEX'), ['daemon', 'start', '--detach'], { env: ctx.env, stdio: 'ignore' });
    const ready = () => {
        try {
            return /state\s+ready/.test(gortexCli(ctx, ['daemon', 'status']));
        } catch {
            return false;
        }
    };
    if (!(await until(ready, 60000))) throw new Error('gortex daemon not ready within 60s');
    daemons.add(gortexPid(ctx));
};
const gortexDown = async (ctx) => {
    if (!fs.existsSync(gortexHome(ctx, 'cache/daemon.pid'))) return;
    const pid = gortexPid(ctx);
    if (!pid || !alive(pid)) return;
    // Record the language server (tsgo) the daemon started too, and kill it if it remains after the daemon is down
    const { pids } = await tree([pid]);
    pids.forEach((p) => daemons.add(p));
    try {
        gortexCli(ctx, ['daemon', 'stop'], { timeout: 60000 });
    } catch {}
    await until(() => !alive(pid), 5000);
    for (const p of pids) {
        if (alive(p)) process.kill(p, 'SIGKILL');
    }
};
// Waits until the server log has not grown for QUIET_MS (at most a minute). Background work starting after that is not caught
const quiet = async (file) => {
    const started = Date.now();
    let size = bytes([file]);
    for (let still = started; Date.now() - still < QUIET_MS && Date.now() - started < 60000; await sleep(250)) {
        const now = bytes([file]);
        if (now !== size) [size, still] = [now, Date.now()];
    }
};
const gortex = (lsp) => ({
    done: 'from starting `gortex track --wait` until the daemon log prints that repository\'s `persisted file mtimes` line (the last line of indexing). The track command polls about every second before returning, so the time it returned is noted separately in parentheses. Daemon start-up is not included',
    memory: `maximum of the RSS total of the daemon process group (daemon, language server, track command) sampled with \`ps\` every ${SAMPLE_MS} ms, from track until the log goes quiet after completion`,
    asks: 'MCP `relations` (operation callers, target.symbol, depth 1, limit)',
    updates: 'server: the daemon\'s file watching. command: none',
    version: (ctx) => execFileSync(bin('GORTEX'), ['version'], { env: ctx.env, stdio: ['ignore', 'pipe', 'ignore'] }).toString().split('\n')[0].trim() + (lsp ? ' + tsgo' : ''),
    index: async (ctx, capMs) => {
        await gortexDown(ctx);
        fs.rmSync(ctx.home, { recursive: true, force: true });
        fs.mkdirSync(ctx.home, { recursive: true });
        await gortexUp(ctx);
        const roots = [gortexPid(ctx)];
        const stopRss = watchRss(roots);
        const ran = await run(bin('GORTEX'), ['track', ctx.copy, '--wait', '--wait-timeout', '0'], { env: ctx.env, capMs, roots });
        if (ran.exit === 0 && !ran.capped) {
            const log = gortexHome(ctx, 'cache/daemon.log');
            await quiet(log);
            const lines = fs.readFileSync(log, 'utf8').split('\n').map(json).filter((line) => line.ts);
            const done = lines.findLast((line) => line.msg === 'persisted file mtimes' && line.repo === ctx.repo);
            // Without that line (the log differs in another version), use the time track returned
            if (done && done.ts * 1000 > ran.began) Object.assign(ran, { cli_ms: ran.wall_ms, wall_ms: done.ts * 1000 - ran.began, after_ms: (lines.at(-1).ts - done.ts) * 1000 });
        }
        ran.rss_tree_kb = stopRss();
        return ran;
    },
    counts: (ctx, ran) => {
        const stats = json(gortexCli(ctx, ['--loading-wait', '60s', 'query', 'stats', '--index', ctx.copy, '--format', 'json']));
        const store = gortexHome(ctx, 'store/store.sqlite');
        const self = /index settled.*?\(([\d.]+)s\)/.exec(ran.text);
        const lspLine = /^\s*lsp\s+(.*)$/m.exec(gortexCli(ctx, ['daemon', 'status']));
        return stats.total_nodes > 0 && {
            files: sqlOne(store, 'SELECT count(*) FROM files'),
            nodes: stats.total_nodes,
            calls: sqlOne(store, "SELECT count(*) FROM edges WHERE kind = 'calls'"),
            errors: sqlOne(store, 'SELECT count(*) FROM file_index_failures'),
            log_errors: fs.readFileSync(gortexHome(ctx, 'cache/daemon.log'), 'utf8').split('\n').filter((line) => line.includes('"level":"error"')).length,
            self_ms: self ? +self[1] * 1000 : null,
            lsp: lspLine ? lspLine[1].trim() : 'none',
        };
    },
    size: (ctx) => bytes([gortexHome(ctx, 'store')]),
    // A restarted daemon reads the stored graph. Wait until it has read it all
    up: async (ctx) => {
        await gortexUp(ctx);
        gortexCli(ctx, ['--loading-wait', '120s', 'query', 'stats', '--index', ctx.copy, '--format', 'json']);
    },
    down: gortexDown,
    serve: () => [bin('GORTEX'), ['mcp']],
    // A Java method's node id sometimes carries the class name (Owner.addPet) and sometimes not (enum methods). Look the id up in the store (store.sqlite) before measuring
    callers: (ctx, symbol) => {
        const id = `${ctx.repo}/${symbol.file}`;
        const found = symbol.file.endsWith('.java') && sqlOne(gortexHome(ctx, 'store/store.sqlite'), "SELECT id FROM nodes WHERE file_path = ? AND name = ? AND kind = 'method' ORDER BY start_line LIMIT 1", id, symbol.name);
        return ['relations', { operation: 'callers', target: { symbol: found || `${id}::${symbol.name}` }, options: { depth: 1, limit: LIMIT } }];
    },
    read: (answer) => {
        const a = json(answer.text);
        const returned = a.edges?.filter((edge) => edge.kind === 'calls').length ?? 0;
        return { returned, total: a._original_count_edges ?? a.total_edges ?? returned, busy: false };
    },
    lookup: (ctx, probe) => ['search', { operation: 'symbols', query: probe, options: { limit: 5 } }],
    // If the name is not in the graph, search answers with text search results (content_matches). Only a symbol node counts as reflected
    sees: (answer, probe) => ({ seen: Boolean(json(answer.text).results?.some((hit) => hit.name === probe)), busy: false }),
});

// ---- measuring order ----
const daemons = new Set(); // pids of started daemons and their children. Checked for leftovers at the end
const groups = new Set(); // process groups of started commands and MCP servers. Checked for leftovers at the end
const down = async (tool, ctx) => {
    try {
        await tool.down?.(ctx);
    } catch {}
};

// Deletes copies and indexes. On large repositories Gortex's store under the home folder reaches tens of GB, so finished ones are deleted right away to free disk
const wipe = async (tool, ctx) => {
    await down(tool, ctx);
    for (const used of [ctx.copy, ctx.db, `${ctx.db}-wal`, `${ctx.db}-shm`, ctx.home]) fs.rmSync(used, { recursive: true, force: true });
    fs.mkdirSync(ctx.home, { recursive: true });
};

const indexOnce = async (tool, ctx, capMs, corpus) => {
    await down(tool, ctx);
    for (const used of [ctx.copy, ctx.db, `${ctx.db}-wal`, `${ctx.db}-shm`]) fs.rmSync(used, { recursive: true, force: true });
    fs.mkdirSync(path.dirname(ctx.copy), { recursive: true });
    try {
        // On APFS, -c makes the copy share blocks instead of copying content
        execFileSync('cp', ['-Rc', corpus, ctx.copy], { stdio: 'ignore' });
    } catch {
        execFileSync('cp', ['-R', corpus, ctx.copy]);
    }
    // The file cache is per file, so reading the original does not warm the copy. Read the copy once before measuring
    fingerprint(ctx.copy, true);
    const ran = await tool.index(ctx, capMs);
    fs.writeFileSync(ctx.log('index'), ran.text);
    const result = { status: ran.capped ? 'DNF' : ran.exit === 0 ? 'ok' : 'failed', exit: ran.exit ?? ran.signal, wall_ms: ran.wall_ms, cli_ms: ran.cli_ms ?? null, cpu_s: ran.cpu_s, after_ms: ran.after_ms ?? 0 };
    // A process still holding the copy after the command ended means background work remains
    result.left_procs = execFileSync('ps', ['-axo', 'command='], { maxBuffer: 1 << 26 }).toString().split('\n').filter((line) => line.includes(ctx.copy)).length;
    if (result.status === 'ok') {
        // Measure size before the command asking for work done touches the index files
        result.size_mb = tool.size(ctx) / 1048576;
        try {
            Object.assign(result, tool.counts(ctx, ran) || { status: 'failed', note: 'index finished but work done could not be read' });
            if (!(result.files > 0)) Object.assign(result, { status: 'failed', note: result.note ?? '0 files read' });
        } catch (error) {
            Object.assign(result, { status: 'failed', note: `failed while reading work done: ${error.message}` });
        }
        result.rss_time_mb = ran.rss_time_kb / 1024;
        result.rss_tree_mb = ran.rss_tree_kb / 1024;
        result.rss_mb = Math.max(result.rss_time_mb, result.rss_tree_mb);
    }
    await down(tool, ctx);
    if (result.status !== 'ok') await wipe(tool, ctx);
    return result;
};

// A successful answer is ready once it is no longer busy (refreshing). Only a failed answer is checked for "not found",
// so words like "not found" in returned source text cannot end the wait while the server is still refreshing.
const readyAnswer = (tool, answer) => (answer.failed ? /not[ _]found/i.test(answer.text) : !tool.read(answer).busy);

const askAll = async (tool, ctx, client, symbols, capMs) => {
    // While the server reads the index it answers with an error or "refreshing". Wait until it answers the first symbol properly
    // An answer saying the symbol does not exist is an answer too. That symbol is counted as an error below
    const left = budget(capMs);
    const first = async () => readyAnswer(tool, await client.call(tool.callers(ctx, symbols[0]), left()));
    if (!(await until(first, left()))) throw new Error('the server did not answer the first query within the limit');
    const out = [];
    for (const symbol of symbols) {
        const times = [];
        let request = tool.callers(ctx, symbol);
        let seen = { returned: 0, total: null };
        let failed = 0;
        let note = null;
        let target = null;
        try {
            for (let i = 0; i <= ASKS; i++) {
                const started = performance.now();
                const answer = await client.call(request, left());
                times.push(performance.now() - started);
                if (answer.failed) failed++;
                else seen = tool.read(answer);
                if (i === 0 && !answer.failed && tool.tune) {
                    const tuned = await tool.tune(symbol, answer, (request) => client.call(request, left()));
                    if (tuned?.note) {
                        note = tuned.note;
                        break;
                    }
                    if (tuned) ({ request, target } = tuned);
                } else if (target !== null && !answer.failed && (seen.busy || seen.returned !== target)) {
                    note = `got ${seen.returned} in a query matched to ${target} callers${seen.busy ? ' (refreshing)' : ''}`;
                    break;
                }
            }
        } catch (error) {
            // The limit ran out. Keep the symbols measured so far and stop here
            out.push({ symbol: symbol.spec, ok: false, note: error.message, returned: 0, total: null });
            break;
        }
        // The first ask is a warm-up and recorded separately; the median comes from the other ASKS asks
        const [warmup_ms, ...rest] = times;
        const ok = failed === 0 && !note && seen.returned > 0;
        const measured = note ? {} : spread(rest);
        out.push({ symbol: symbol.spec, ok, note: note ?? (failed ? `${failed} error answers` : seen.returned > 0 ? null : 'no callers'), warmup_ms, ...measured, returned: seen.returned, total: seen.total });
    }
    return out;
};

const probeText = (probe, file) =>
    file.endsWith('.rs') ? `\nfn ${probe}() -> i32 {\n    1\n}\n` : file.endsWith('.py') ? `\ndef ${probe}():\n    return 1\n` : file.endsWith('.go') ? `\nfunc ${probe}() int {\n\treturn 1\n}\n` : `\nfunction ${probe}() {\n  return 1\n}\n`;
// Java has no top-level functions. A static method goes before the file's last closing brace (the end of the top-level class)
const withProbe = (original, probe, file) =>
    file.endsWith('.java') ? original.replace(/\}\s*$/, () => `\n    static int ${probe}() {\n        return 1;\n    }\n}\n`) : original + probeText(probe, file);

// Measures edit reflection EDITS times. If the limit runs out first, returns only what was measured and says so in note
const edits = async (ctx, file, capMs, once) => {
    const target = path.join(ctx.copy, file);
    const original = fs.readFileSync(target, 'utf8');
    const left = budget(capMs);
    const times = [];
    let note = null;
    try {
        for (let i = 1; i <= EDITS && !note; i++) note = await once(i, times, left, (probe) => fs.writeFileSync(target, probe ? withProbe(original, probe, file) : original));
    } catch (error) {
        note = error.message;
    } finally {
        fs.writeFileSync(target, original);
    }
    return times.length ? { ok: true, times, ...spread(times), note } : { ok: false, note };
};

const editServed = (tool, ctx, client, file, capMs) => edits(ctx, file, capMs, async (i, times, left, write) => {
    const probe = `__perf_probe_s${i}`;
    const look = async () => {
        const answer = await client.call(tool.lookup(ctx, probe, file), left());
        return answer.failed ? { seen: false, busy: false } : tool.sees(answer, probe);
    };
    if ((await look()).seen) return 'the name exists before the edit';
    const started = performance.now();
    write(probe);
    if (!(await until(async () => (({ seen, busy }) => seen && !busy)(await look()), left()))) return 'did not appear in the graph within the limit';
    times.push(performance.now() - started);
    write(null);
    if (!(await until(async () => (({ seen, busy }) => !seen && !busy)(await look()), left()))) return 'not removed from the graph within the limit after reverting';
    return null;
});

const editCommand = (tool, ctx, file, capMs) => {
    if (!tool.sync) return { none: 'no incremental update command' };
    const [cmd, args] = tool.sync(ctx);
    return edits(ctx, file, capMs, async (i, times, left, write) => {
        const probe = `__perf_probe_c${i}`;
        if (tool.stored(ctx, probe)) return 'the name exists before the edit';
        write(probe);
        const ran = await run(cmd, args, { env: ctx.env, capMs: left() });
        fs.writeFileSync(ctx.log('sync'), ran.text);
        if (ran.capped || ran.exit !== 0) return ran.capped ? 'over the limit' : `update command failed (exit ${ran.exit})`;
        if (!tool.stored(ctx, probe)) return 'update command finished but the name is not in the stored index';
        times.push(ran.wall_ms);
        write(null);
        const back = await run(cmd, args, { env: ctx.env, capMs: left() });
        return back.exit !== 0 || tool.stored(ctx, probe) ? 'the name remains after reverting and updating' : null;
    });
};

const serveAndEdit = async (tool, ctx, plan, capMs) => {
    const out = {};
    if (!plan) return { query: { ok: false, note: 'no preset symbols for this repository' } };
    const symbols = plan.symbols.map((spec) => ({ spec, name: spec.split('@')[0], file: spec.split('@')[1] }));
    let client;
    try {
        await tool.up?.(ctx);
        const [cmd, args] = tool.serve(ctx);
        client = await connect(cmd, args, { env: ctx.env, cwd: ctx.copy, log: ctx.log('serve'), capMs });
        out.query = { ok: true, symbols: await askAll(tool, ctx, client, symbols, capMs) };
        if (process.env.QUERY_ONLY) return out;
        out.served = await editServed(tool, ctx, client, plan.edit, capMs);
    } catch (error) {
        Object.assign(out, { [out.query ? 'served' : 'query']: { ok: false, note: error.message } });
    } finally {
        client?.close();
        await down(tool, ctx);
    }
    // Measured after stopping the server. While it runs, its watching would reflect the edit first and it would not be the command's work
    try {
        out.command = await editCommand(tool, ctx, plan.edit, capMs);
    } catch (error) {
        out.command = { ok: false, note: error.message };
    }
    return out;
};

// A value showing whether the downloaded repository is unchanged. With read, contents are read too to warm the file cache (so only the first tool does not read from disk)
const fingerprint = (dir, read = false) => {
    const sum = { files: 0, bytes: 0, newest: 0 };
    const walk = (at) => {
        for (const entry of fs.readdirSync(at, { withFileTypes: true })) {
            const p = path.join(at, entry.name);
            if (entry.isDirectory()) walk(p);
            else if (entry.isFile()) {
                const stat = fs.statSync(p);
                sum.files++;
                sum.bytes += stat.size;
                sum.newest = Math.max(sum.newest, stat.mtimeMs);
                if (read) fs.readFileSync(p);
            }
        }
    };
    walk(dir);
    return `${sum.files} files, ${sum.bytes} bytes, last modified ${new Date(sum.newest).toISOString()}`;
};
// Records the load and the free space on the output folder's disk, so a failure from a full disk is not blamed on a tool
const load = (dir) => {
    const disk = fs.statfsSync(dir);
    return `${execFileSync('uptime').toString().trim()} (${os.cpus().length} cores, ${Math.round((disk.bavail * disk.bsize) / 2 ** 30)} GB disk free)`;
};

// ---- tables ----
const num = (value) => (value == null ? '-' : value >= 100 ? value.toFixed(0) : value.toFixed(1));
const range = (s) => (s?.median == null ? '-' : `${num(s.median)} (${num(s.min)}–${num(s.max)}, ${s.n} runs)`);
const indexSummary = (runs, wanted) => {
    const bad = runs.find((r) => r.status !== 'ok');
    const last = runs.at(-1) ?? {};
    if (bad || runs.length < wanted) return { ok: false, status: bad?.status ?? 'failed', note: bad?.note ?? (bad?.status === 'DNF' ? 'over the limit' : `exit ${bad?.exit}`), tried: runs.length };
    const pick = (key) => spread(runs.map((r) => r[key]));
    const whole = (key) => (runs.every((r) => r[key] != null) ? pick(key).median : null);
    return { ok: true, status: 'ok', wall: pick('wall_ms'), rss: pick('rss_mb'), size: pick('size_mb'), after: pick('after_ms'), self: whole('self_ms'), cli: whole('cli_ms'), last };
};
// Cells to compare. A value is { median, min, max }, or null if nothing was measured
const cells = (repo, tool) => {
    const t = repo.tools[tool];
    const idx = t?.index;
    const edit = (e) => (e?.ok ? e : null);
    return [
        ['first index (ms)', idx?.ok ? idx.wall : null],
        ['peak memory (MB)', idx?.ok ? idx.rss : null],
        ['index size (MB)', idx?.ok ? idx.size : null],
        ...(repo.symbols ?? []).map((spec, i) => [`query ${spec.split('@')[0]} (ms)`, t?.query?.symbols?.[i]?.ok ? t.query.symbols[i] : null]),
        ['edit reflection, running server (ms)', edit(t?.served)],
        ['edit reflection, update command (ms)', edit(t?.command)],
    ];
};
const losing = (data) => {
    const lines = [];
    for (const [name, repo] of Object.entries(data.repos)) {
        const mine = cells(repo, 'galpi');
        for (const other of Object.keys(repo.tools).filter((tool) => tool !== 'galpi')) {
            cells(repo, other).forEach(([metric, theirs], i) => {
                const ours = mine[i][1];
                if (!theirs) return;
                if (!ours) lines.push(`- ${name}, ${metric}: galpi has no value and ${other} has ${num(theirs.median)}`);
                else if (ours.median > theirs.median) {
                    // If the two tools' min–max ranges overlap, the difference is within run-to-run variation
                    const overlap = ours.min <= theirs.max ? ', ranges overlap' : '';
                    lines.push(`- ${name}, ${metric}: galpi ${num(ours.median)} > ${other} ${num(theirs.median)} (${(ours.median / theirs.median).toFixed(2)}x${overlap})`);
                }
            });
        }
    }
    return lines;
};

const render = (data) => {
    const md = [`# Performance tables (${data.started})`, ''];
    md.push(`- load at start: ${data.load_start}`, `- load at end: ${data.load_end}`);
    md.push(`- runs RUNS=${data.runs}, limit CAP=${data.cap_s} s, ${ASKS} queries per symbol, ${EDITS} edit reflections, up to ${LIMIT} callers requested`);
    md.push('- The first index is measured on a fresh copy without an index. Before indexing, the copy\'s files are read once to warm the file cache');
    md.push('- The tool order rotates by one each run (run 1 is A,B,C,D, run 2 is B,C,D,A), so the same tool does not always go first');
    md.push(`- galpi's limit is the line count of the whole response. So, outside the measured time, the limit is varied to find the one that returns ${LIMIT} callers (or all of them if fewer), and that limit is measured. The answer includes source too`);
    md.push('- A tool that fails or exceeds the limit once is not run again on that repository. That cell records failure or DNF instead of a time');
    md.push('- Queries, edit reflection (server) and edit reflection (command) each have one CAP as the limit per stage. If it runs out first, only the count measured so far is recorded, with the reason');
    md.push('- Index size is the total file size right after indexing finishes. For SQLite it includes `-wal`; for Gortex it is `~/.gortex/store`; for Madar the whole `out/` folder');
    md.push('- The unit of caller counts differs per tool (call sites, calling definitions, links). Parentheses in query cells are `returned/total the tool reports`');
    md.push(`- Edit reflection (running server) runs from writing the file, asking again ${POLL_MS} ms after each answer, until the new name appears as a symbol. Asking time is included`);
    md.push('- Edit reflection (command) is until one update command finishes with the server stopped. Afterwards the stored index file is read directly for the new name');
    md.push(`- Background work after completion is work a tool kept doing after reporting the index complete. For Gortex it is the time of the last line until the daemon log is quiet for ${QUIET_MS / 1000}s; for the others, whether a process still held the copy after the command ended`);
    md.push('', '## Tools', '', '| tool | version | what counts as index complete | how peak memory was measured | query | edit reflection |', '| --- | --- | --- | --- | --- | --- |');
    for (const [name, t] of Object.entries(data.tools)) md.push(`| ${name} | ${t.version} | ${t.done} | ${t.memory} | ${t.asks} | ${t.updates} |`);
    for (const [name, repo] of Object.entries(data.repos)) {
        const symbols = repo.symbols ?? [];
        md.push('', `## ${name}`, '', `edited file: \`${repo.edit ?? '-'}\``, '');
        md.push(`| tool | status | first index ms median (min–max) | ms reported by tool | background after completion ms | peak memory MB | index size MB | files | nodes | call links | errors | ${symbols.map((s) => `query \`${s.split('@')[0]}\` ms (callers)`).join(' | ')}${symbols.length ? ' | ' : ''}edit reflection (server) ms median (min–max) | edit reflection (command) ms median (min–max) |`);
        md.push(`| ${Array(13 + symbols.length).fill('---').join(' | ')} |`);
        for (const [tool, t] of Object.entries(repo.tools)) {
            const idx = t.index;
            const edit = (e) => (!e ? '-' : e.none ? e.none : e.ok ? `${range(e)}${e.note ? `; ${e.note}` : ''}` : `failed: ${e.note}`);
            const asked = symbols.map((_, i) => {
                const q = t.query?.symbols?.[i];
                if (!q) return t.query?.note ? `failed: ${t.query.note}` : '-';
                return `${q.ok ? '' : `${q.note}: `}${num(q.median)} (${q.returned}${q.total == null ? '' : `/${q.total}`})`;
            });
            const row = idx.ok
                ? ['ok', `${range(idx.wall)}${idx.cli == null ? '' : ` (track returned at ${num(idx.cli)})`}`, num(idx.self), `${num(idx.after.median)}${idx.last.left_procs ? ` (leftover processes ${idx.last.left_procs})` : ''}`, num(idx.rss.median), num(idx.size.median), idx.last.files, idx.last.nodes, idx.last.calls, `${idx.last.errors ?? '-'}${idx.last.log_errors ? ` (log ${idx.last.log_errors})` : ''}`]
                : [`${idx.status} (${idx.tried} tries: ${idx.note})`, ...Array(9).fill('-')];
            md.push(`| ${[tool, ...row, ...asked, edit(t.served), edit(t.command)].join(' | ')} |`);
        }
        md.push('', `downloaded repository: before ${repo.corpus_before}, after ${repo.corpus_after}${repo.corpus_before === repo.corpus_after ? ' (unchanged)' : ' (**changed**)'}`);
    }
    const lost = losing(data);
    md.push('', '## After the run', '', `- leftover processes: ${data.leftovers.length ? data.leftovers.join('; ') : 'none'}`);
    md.push('', '## Cells where galpi loses', '', 'Cells where the median is worse than another tool\'s. Cells where the other tool has no measured value (failure, DNF, no callers) are not compared.', '');
    md.push(...(lost.length ? lost : ['- none']));
    return md.join('\n') + '\n';
};

const selfCheck = async () => {
    assert.equal(median([3, 1, 2]), 2);
    assert.equal(median([4, 1, 2, 3]), 2.5);
    assert.equal(median([]), null);
    const s = (m, lo = m, hi = m) => ({ ok: true, median: m, min: lo, max: hi, n: 5 });
    const idx = (ms) => ({ ok: true, wall: s(ms, ms - 1, ms + 1), rss: s(10), size: s(1) });
    const data = { repos: { r: { symbols: ['f@a.ts'], tools: {
        galpi: { index: idx(100), query: { symbols: [s(5)] }, served: s(70), command: { ok: false, note: 'x' } },
        fast: { index: idx(50), query: { symbols: [{ ...s(1), ok: false }] }, served: s(80), command: s(300) },
        dnf: { index: { ok: false, status: 'DNF' } },
    } } } };
    assert.deepEqual(losing(data), ['- r, first index (ms): galpi 100 > fast 50.0 (2.00x)', '- r, edit reflection, update command (ms): galpi has no value and fast has 300']);
    assert.equal(galpi.read({ text: '{"callers":[1,2],"total":{"confirmed_callers":7,"unconfirmed_callers":1},"refreshing":{"scope":"all"}}' }).total, 8);
    const found = { text: 'worktree /r @ none.ab.1\nrefreshing: all\na.ts:3-5 function f\na.ts:9-9 function f\n3| function f() {\ncallers: 7 confirmed, 1 unconfirmed\nb.ts\n  4 g\n  9 -\nunconfirmed: the receiver\'s type is unknown; 2 definitions are named f\n  candidate a.ts:3 function\nc.ts\n  2 h\nmore: 5 omitted; cursor 4:1.none.ab.1\n' };
    assert.deepEqual(galpi.read(found), { returned: 3, total: 8, busy: true });
    assert.deepEqual(galpi.sees(found), { seen: true, busy: true });
    const symbol = { name: 'f', file: 'a.ts' };
    const textAt = (limit) => {
        const callers = Math.min(60, Math.max(0, Math.floor((limit - 14) / 2)));
        return { text: `worktree /r @ none.ab.1\na.ts:1-10 function f\ncallers: 60 confirmed, 0 unconfirmed\n${'  1 g\n'.repeat(callers)}` };
    };
    const tuned = await tuneGalpi(symbol, textAt(LIMIT), ([, args]) => textAt(args.limit));
    assert.equal(tuned.target, 50);
    assert.equal(galpi.read(textAt(tuned.request[1].limit)).returned, 50);
    assert.deepEqual(galpi.sees({ text: 'worktree /r @ none.ab.1\nno definition named "p"\n' }), { seen: false, busy: false });
    // Counts after the two, and lines that name the definition without calling it
    const used = 'worktree /r @ none.ab.1\na.ts:1-2 function f\ncalls: b.ts g:3\ncallers: 2 confirmed, 1 unconfirmed; 1 through a wrapper; 4 more on library types; other uses: 1 value, 1 import\nnot read: 2 .vue files name f: a.vue, b.vue\nb.ts\n  4 g\n  9 -\nthrough default: a.ts:9 | export default memo(f);\nd.ts\n  3 m\nother uses (1 of 2 lines; `show: "uses"` lists all):\nb.ts\n  7 value h\nunconfirmed: the receiver\'s type is unknown; 2 definitions are named f\n  candidate a.ts:1 function\nc.ts\n  2 k\n';
    assert.deepEqual(galpi.read({ text: used }), { returned: 4, total: 4, busy: false });
    assert.deepEqual(galpi.sees({ text: used }), { seen: true, busy: false });
    // An answer split per file. Indented calling lines and source lines are not counted even if they look like definition lines, and the 2 unconfirmed sites count once even though each section lists them
    const split = 'worktree /r @ none.ab.1\n"f" is defined in 2 files\na.ts:3-5 function f\n3| function f() {\ncallers: 1 confirmed, 2 unconfirmed\nb.ts\n  4 g | a.ts:1-9 function f\nmore: 4 omitted; file a.ts cursor 2:3.none.ab.1\nc.ts:1-2 function f\nc.ts:7-7 method K.f\n1| a.ts:1-9 function f\ncallers: 5 confirmed, 2 unconfirmed\nd.ts\n  2 h\n  8 -\nmore: 6 omitted; file c.ts cursor 3:3.none.ab.1\n';
    assert.deepEqual(readAnswer(split), { revision: 'none.ab.1', busy: false, found: true, parts: 2, several: false, total: 8, returned: 3, sourceLines: 6 });
    const capped = 'worktree /r @ none.ab.1\nanalysis: Go linux/amd64 (CGO_ENABLED=0)\n"f" is defined in 2 files\na.go: 4 definitions named f (30 source lines)\na.go:3-5 function f\ncallers: 1 confirmed, 0 unconfirmed\nb.go:1-2 function f\ncallers: 0 confirmed, 0 unconfirmed\n';
    assert.deepEqual(readAnswer(capped), { revision: 'none.ab.1', busy: false, found: true, parts: 2, several: false, total: 1, returned: 0, sourceLines: 32 });
    const withDecoys = split
        .replace('b.ts\n  4 g | a.ts:1-9 function f', '  call b.ts:4 g | // x: 9 definitions named f (999 source lines)')
        .replace('1| a.ts:1-9 function f', '1| // x: 9 definitions named f (999 source lines)');
    assert.deepEqual(readAnswer(withDecoys), readAnswer(split));
    assert.deepEqual((({ found, parts, several }) => ({ found, parts, several }))(readAnswer('worktree /r @ none.ab.1\n"f" is defined in 5 files; pass `file` to choose one\na.ts:1-1 function\n')), { found: false, parts: 0, several: true });
    assert.equal(codegraph.read({ text: '**Callers of f (2 found)**\n\n- a (function) - a.ts:1\n- b (function) - b.ts:2' }).returned, 2);
    assert.equal(gortex(false).sees({ text: '{"content_matches":{"count":1},"results":[]}' }, 'p').seen, false);
    assert.equal(madar.sees({ text: '{"status":"target_not_found"}' }, 'p').seen, false);
    // "not found" inside a refreshing answer's source text must not pass the readiness check, while a failed not-found error still does.
    const refreshingNotFound = { failed: false, text: 'worktree /r @ none.ab.1\nrefreshing: all\na.py:1-3 function f\n1| def f():\n2|     """fallback if not found"""\ncallers: 2 confirmed, 0 unconfirmed\nb.py\n  1 g\n' };
    assert.equal(readyAnswer(galpi, refreshingNotFound), false);
    assert.equal(readyAnswer(galpi, { failed: false, text: refreshingNotFound.text.replace('refreshing: all\n', '') }), true);
    assert.equal(readyAnswer(galpi, { failed: true, text: '{"error":"not_ready"}' }), false);
    assert.equal(readyAnswer(codegraph, { failed: true, text: 'Symbol f not found' }), true);
    assert.equal(readyAnswer(gortex(false), { failed: true, text: '{"error":"not_found"}' }), true);
    assert.equal(readyAnswer(madar, { failed: false, text: '{"status":"target_not_found"}' }), true);
    let calls = 0;
    const mockClient = {
        call: async ([, args]) => {
            calls++;
            if (calls === 1) return refreshingNotFound;
            const n = args.limit >= 10 ? 2 : 1;
            return { failed: false, text: `worktree /r @ none.ab.1\na.py:1-3 function f\n1| def f():\n2|     """fallback if not found"""\ncallers: 2 confirmed, 0 unconfirmed\nb.py\n${'  1 g\n'.repeat(n)}` };
        },
    };
    const [asked] = await askAll(galpi, {}, mockClient, [{ spec: 'f@a.py', name: 'f', file: 'a.py' }], 5000);
    assert.equal(asked.ok, true);
    assert.equal(asked.returned, 2);
    assert.equal(asked.total, 2);
    assert.deepEqual(parseTimeOutput('  2.50 real  3.10 user  0.40 sys\n  52428800  maximum resident set size\n', 'darwin'), { rss_time_kb: 51200, cpu_s: 3.5 });
    assert.deepEqual(parseTimeOutput('\tUser time (seconds): 3.10\n\tSystem time (seconds): 0.40\n\tMaximum resident set size (kbytes): 51200\n', 'linux'), { rss_time_kb: 51200, cpu_s: 3.5 });
    console.log('self-check ok');
};

const main = async () => {
    const [outArg, ...names] = process.argv.slice(2);
    const out = path.resolve(outArg);
    const corpus = path.resolve(process.env.CORPUS);
    if (out.split(path.sep).includes('.corpus')) throw new Error('do not put the output folder inside the downloaded repositories');
    const runs = +(process.env.RUNS ?? 5);
    const capMs = +(process.env.CAP ?? 900) * 1000;
    const every = { galpi, ...(process.env.GALPI_BASE ? { 'galpi-base': galpiAt('GALPI_BASE') } : {}), codegraph, ...(process.env.SPANNERCG ? { spannercg } : {}), gortex: gortex(false), ...(process.env.TSGO ? { 'gortex-lsp': gortex(true) } : {}), ...(process.env.MADAR ? { madar } : {}) };
    const only = process.env.TOOLS?.split(/\s+/).filter(Boolean);
    const tools = only ? Object.fromEntries(Object.entries(every).filter(([name]) => only.includes(name))) : every;
    fs.mkdirSync(path.join(out, 'logs'), { recursive: true });
    const context = (tool, repo) => {
        const home = path.join(out, 'h', tool);
        fs.mkdirSync(home, { recursive: true });
        // Unix socket paths cannot exceed 104 bytes. Gortex puts its socket under the home folder
        if (tool.startsWith('gortex') && gortexHome({ home }, 'cache/daemon.sock').length > 103) throw new Error(`the output folder path is too long for Gortex to open its socket: ${out}`);
        const env = { ...process.env, HOME: home, DO_NOT_TRACK: '1', CODEGRAPH_TELEMETRY: '0', CODEGRAPH_NO_UPDATE_CHECK: '1', GORTEX_TELEMETRY: '0', SPANNERCG_NO_UPDATE_CHECK: '1', SPANNERCG_MCP_TOOLS: 'explore,callers,search' };
        if (tool === 'gortex-lsp') env.PATH = `${path.resolve(process.env.TSGO)}${path.delimiter}${env.PATH}`;
        const work = path.join(out, 'work', tool);
        return { repo, home, env, copy: path.join(work, repo), db: path.join(work, `${repo}.sqlite`), log: (what) => path.join(out, 'logs', `${repo}.${tool}.${what}.log`) };
    };
    const data = { started: new Date().toISOString(), load_start: load(out), load_end: 'still measuring', runs, cap_s: capMs / 1000, tools: {}, repos: {}, leftovers: ['still measuring'] };
    for (const [name, tool] of Object.entries(tools)) data.tools[name] = { version: tool.version(context(name, '')), done: tool.done, memory: tool.memory, asks: tool.asks, updates: tool.updates };
    console.log(`start: ${data.load_start}`);
    const save = () => {
        fs.writeFileSync(path.join(out, 'perf.json'), JSON.stringify(data, null, 2));
        fs.writeFileSync(path.join(out, 'perf.md'), render(data));
    };
    let current = [];
    const stop = async () => {
        for (const [tool, ctx] of current) await down(tool, ctx);
    };
    for (const signal of ['SIGINT', 'SIGTERM']) process.on(signal, () => stop().finally(() => process.exit(1)));
    try {
        for (const name of names) {
            const source = path.join(corpus, name);
            // With SYMBOLS, ask those instead of the preset symbols. Used when measuring a single repository
            const plan = process.env.SYMBOLS ? { ...REPOS[name], symbols: process.env.SYMBOLS.split(/\s+/).filter(Boolean) } : REPOS[name];
            const repo = (data.repos[name] = { edit: plan?.edit, symbols: plan?.symbols, corpus_before: fingerprint(source, true), tools: {} });
            const ctxs = Object.fromEntries(Object.keys(tools).map((tool) => [tool, context(tool, name)]));
            current = Object.entries(tools).map(([tool, adapter]) => [adapter, ctxs[tool]]);
            const tries = Object.fromEntries(Object.keys(tools).map((tool) => [tool, []]));
            for (let i = 0; i < runs; i++) {
                const order = Object.entries(tools);
                for (const [tool, adapter] of [...order.slice(i % order.length), ...order.slice(0, i % order.length)]) {
                    if (tries[tool].some((r) => r.status !== 'ok')) continue;
                    const result = await indexOnce(adapter, ctxs[tool], capMs, source);
                    tries[tool].push(result);
                    console.log(`${name} ${tool} index ${i + 1}/${runs}: ${result.status === 'ok' ? `${num(result.wall_ms)} ms` : `${result.status} ${result.note ?? ''}`}`);
                }
            }
            for (const [tool, adapter] of Object.entries(tools)) {
                const index = { ...indexSummary(tries[tool], runs), runs: tries[tool] };
                repo.tools[tool] = { index, ...(index.ok ? await serveAndEdit(adapter, ctxs[tool], plan, capMs) : {}) };
                await wipe(adapter, ctxs[tool]);
                console.log(`${name} ${tool} ${index.ok ? 'queries and edit reflection done' : `queries and edit reflection skipped (index ${index.status})`}`);
                save();
            }
            repo.corpus_after = fingerprint(source);
            await stop();
            save();
        }
    } finally {
        await stop();
        data.load_end = load(out);
        // Leftovers: processes holding a copy or a tool's home folder on their command line, started daemons, processes still in started process groups
        const table = execFileSync('ps', ['-axo', 'pid=,pgid=,command='], { maxBuffer: 1 << 26 }).toString().split('\n').map((line) => /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line)).filter(Boolean);
        const ours = (row) => [path.join(out, 'work'), path.join(out, 'h')].some((dir) => row[3].includes(dir)) || (daemons.has(+row[1]) && /gortex|tsgo/.test(row[3])) || groups.has(+row[2]);
        data.leftovers = table.filter(ours).map((row) => `${row[1]} ${row[3].slice(0, 80)}`);
        save();
        console.log(`end: ${data.load_end}`);
        console.log(`leftover processes: ${data.leftovers.length ? data.leftovers.join('; ') : 'none'}`);
        console.log(`results: ${path.join(out, 'perf.md')} ${path.join(out, 'perf.json')}`);
    }
};

if (process.argv[2] === '--self-check') await selfCheck();
else await main();
