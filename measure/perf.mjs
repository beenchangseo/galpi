// galpi 와 다른 도구(CodeGraph, Gortex, Madar)를 같은 저장소에서 재서 성능 표를 만든다. measure/perf.sh 가 부른다.
// 사용: node perf.mjs <결과 폴더> [저장소 이름...]     장치만 점검할 때는 node perf.mjs --self-check
// 재는 것은 저장소와 도구마다 여섯이다.
//   처음 색인: 색인이 없는 새 복사본에서 색인 명령을 띄운 때부터 끝날 때까지. 도구를 번갈아 RUNS 번 돌고, 차례는 실행마다 한 칸씩 민다(A,B,C,D 다음은 B,C,D,A)
//   최대 메모리: 색인하는 프로세스 묶음의 RSS
//   색인 크기: 색인이 끝난 직후 디스크의 파일 크기 합
//   한 일: 읽은 파일, 노드, 호출 연결, 오류 수. 실패하거나 한도(CAP)를 넘긴 실행은 시간으로 적지 않는다
//   질의: 서버를 띄워 둔 채 "누가 이 기호를 부르나"를 기호 셋에 ASKS 번씩 묻는다. 에이전트가 쓰는 길(MCP)로 묻는다
//   수정 반영: 파일 하나 끝에 함수 하나를 붙이고 그래프에 그 이름이 나올 때까지. 띄운 서버로 묻는 길과 갱신 명령을 따로 잰다
// 내려받은 저장소에는 쓰지 않는다. 도구마다 복사본을 만들어 그 안에 색인하게 하고, 도구의 홈 폴더도 결과 폴더 안에 따로 둔다.
// ponytail: macOS 에서만 돈다(/usr/bin/time -l, cp -c). Linux 에서 재려면 run() 의 time 인자와 RSS 단위를 바꾼다.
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

const LIMIT = 50; // 질의 한 번에 달라는 호출자 수. 도구마다 같은 값을 준다
const GALPI_MAX_LIMIT = 1000; // src/query.rs 의 MAX_LIMIT
const ASKS = 10;
const EDITS = 5;
const POLL_MS = +(process.env.POLL_MS ?? 20); // 띄운 서버에 다시 묻기까지 쉬는 시간. 줄이면 반영 시간이 덜 거칠게 나온다
const SAMPLE_MS = 200;
const QUIET_MS = 3000; // 서버 로그가 이만큼 조용하면 뒷일이 끝났다고 본다

// 저장소마다 물을 기호 셋과 고칠 파일 하나. 커밋을 고정해 두어 바뀌지 않는다(prototypes/import-resolve/corpus.txt).
// 기호는 시험 폴더 밖 .ts 파일의 export function 이고, 호출자가 많은 것과 적은 것을 섞었다.
// 고칠 파일은 시험과 선언 파일을 뺀 .ts 를 크기순으로 세웠을 때 한가운데 파일이다.
const REPOS = {
    'shadcn-admin': { edit: 'src/config/fonts.ts', symbols: ['cn@src/lib/utils.ts', 'getCookie@src/lib/cookies.ts', 'sleep@src/lib/utils.ts'] },
    'vue-core': { edit: 'packages/server-renderer/src/helpers/ssrRenderAttrs.ts', symbols: ['isReactive@packages/reactivity/src/reactive.ts', 'queueJob@packages/runtime-core/src/scheduler.ts', 'resolveComponent@packages/runtime-core/src/helpers/resolveAssets.ts'] },
    'nest-linked': { edit: 'packages/platform-node/interfaces/nest-node-body-parser.interface.ts', symbols: ['listenOnLoopback@integration/_support/listen-on-loopback.ts', 'markRejectedByPipes@packages/core/router/rejected-by-pipes.ts', 'getClassRef@packages/core/helpers/class-ref-registry.ts'] },
    outline: { edit: 'app/components/LazyLoad.ts', symbols: ['errToString@shared/utils/error.ts', 'settingsPath@shared/utils/routeHelpers.ts', 'pathToUrl@server/mcp/util.ts'] },
    immich: { edit: 'web/src/lib/utils/invocationTracker.ts', symbols: ['nonEmptyPartial@server/src/validation.ts', 'getFilenameExtension@server/src/utils/file.ts', 'mapPerson@server/src/dtos/person.dto.ts'] },
    vscode: { edit: 'src/vs/workbench/api/common/extHostDecorations.ts', symbols: ['toDisposable@src/vs/base/common/lifecycle.ts', 'assertNever@src/vs/base/common/assert.ts', 'createCancelablePromise@src/vs/base/common/async.ts'] },
    // Python 저장소(prototypes/python-import/corpus.txt). 기호는 시험, 문서, 예제 폴더 밖 .py 의 모듈 함수 가운데 이름이 저장소에 하나뿐인 것을
    // pyright 가 푼 호출 자리 수로 세웠을 때 첫째, 위에서 10% 자리, 한가운데 것이다. 고칠 파일은 같은 범위의 .py 를 크기순으로 세운 한가운데 파일이다.
    'py-flask': { edit: 'src/flask/json/tag.py', symbols: ['url_for@src/flask/helpers.py', 'jsonify@src/flask/json/__init__.py', 'prepare_import@src/flask/cli.py'] },
    'py-pytest': { edit: 'src/_pytest/assertion/util.py', symbols: ['raises@src/_pytest/raises.py', 'symlink_or_skip@src/_pytest/pathlib.py', 'get_optionflags@src/_pytest/doctest.py'] },
    'py-fastapi': { edit: 'fastapi/_compat/__init__.py', symbols: ['Depends@fastapi/param_functions.py', 'Cookie@fastapi/param_functions.py', 'get_typed_annotation@fastapi/dependencies/utils.py'] },
    'py-sqlalchemy': { edit: 'lib/sqlalchemy/__init__.py', symbols: ['select@lib/sqlalchemy/sql/_selectable_constructors.py', 'association_proxy@lib/sqlalchemy/ext/associationproxy.py', 'sort_tables_and_constraints@lib/sqlalchemy/sql/ddl.py'] },
    'py-django': { edit: 'django/contrib/admin/templatetags/base.py', symbols: ['reverse@django/urls/base.py', 'get_user_model@django/contrib/auth/__init__.py', 'strip_tags@django/utils/html.py'] },
    'py-langchain': { edit: 'libs/langchain/langchain_classic/callbacks/sagemaker_callback.py', symbols: ['create_importer@libs/langchain/langchain_classic/_api/module_import.py', 'loads@libs/core/langchain_core/load/load.py', 'merge_obj@libs/core/langchain_core/utils/_merge.py'] },
    'py-home-assistant': { edit: 'homeassistant/components/device_automation/entity.py', symbols: ['async_setup_component@homeassistant/setup.py', 'get_device_connection@homeassistant/components/lcn/helpers.py', 'async_text_to_speech@homeassistant/components/assist_pipeline/response_audio.py'] },
    // Go 저장소(prototypes/go-import/corpus.txt). 범위는 go/types 가 읽은 .go 가운데 시험 파일(_test.go)과 시험, 문서, 예제, vendor 폴더 밖의 것이다.
    // 기호는 그 범위의 패키지 맨 바깥 함수 가운데 이름이 저장소에 하나뿐인 것을 go/types 가 푼 호출 자리 수로 세웠을 때 첫째, 위에서 10% 자리, 한가운데 것이다.
    // 고칠 파일은 같은 범위의 .go 를 크기순으로 세운 한가운데 파일이다.
    'go-cobra': { edit: 'zsh_completions.go', symbols: ['WriteStringAndCheck@cobra.go', 'MaximumNArgs@args.go', 'ld@cobra.go'] },
    'go-gin': { edit: 'render/render.go', symbols: ['CreateTestContext@test_helpers.go', 'BytesToString@internal/bytesconv/bytesconv.go', 'BasicAuthForProxy@auth.go'] },
    'go-caddy': { edit: 'modules/logging/netwriter.go', symbols: ['RegisterModule@modules.go', 'specificity@caddyconfig/httpcaddyfile/httptype.go', 'configFileWithRespectToDefault@cmd/commandfuncs.go'] },
    'go-hugo': { edit: 'tpl/time/time.go', symbols: ['TestE@hugolib/integrationtest_builder.go', 'NewDecoder@resources/images/meta/meta.go', 'lexShortcodeQuotedParamVal@parser/pageparser/pagelexer_shortcode.go'] },
    'go-etcd': { edit: 'server/etcdserver/api/v3alarm/alarms.go', symbols: ['ExitWithError@pkg/cobrautl/error.go', 'NewDoubleBarrier@client/v3/experimental/recipes/double_barrier.go', 'readRaw@tools/etcd-dump-logs/raw.go'] },
    'go-prometheus': { edit: 'tsdb/ooo_head.go', symbols: ['MustNewMatcher@model/labels/matcher.go', 'newPool@storage/remote/intern.go', 'NewEmptyTargetRetriever@web/api/testhelpers/mocks.go'] },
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
// 단계 하나에 주는 한도. 남은 ms 를 낸다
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
// 파일과 폴더의 크기 합(바이트). 링크는 따라가지 않는다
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
// 뿌리 pid 들 아래에 있는 프로세스 전부와 그 RSS 합(KB)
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
// roots 는 재는 동안 늘어날 수 있는 배열이다. 멈추면 그동안 본 가장 큰 합(KB)을 낸다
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

// 명령 하나를 /usr/bin/time -l 아래에서 돌린다. 한도를 넘기면 프로세스 묶음째 죽이고 capped 로 낸다.
// 벽시계는 이 프로세스가 명령을 띄운 때부터 끝난 것을 안 때까지다. 도구가 스스로 적는 시간은 따로 읽는다.
const run = (cmd, args, { env, cwd, capMs, roots }) => new Promise((resolve) => {
    const started = performance.now();
    const began = Date.now();
    const child = spawn('/usr/bin/time', ['-l', cmd, ...args], { env, cwd, detached: true, stdio: ['ignore', 'pipe', 'pipe'] });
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
        // 남은 출력을 받는다. 뒤에 남은 프로세스가 파이프를 쥐고 있어도 오래 기다리지 않는다
        await Promise.race([new Promise((closed) => child.on('close', closed)), sleep(500)]);
        const rss = /(\d+)\s+maximum resident set size/.exec(text);
        // CPU 초를 벽시계로 나누면 코어를 몇 개 썼는지 보인다. 데몬이 일하는 Gortex 에서는 명령 쪽 값이라 뜻이 없다
        const cpu = /([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys/.exec(text);
        resolve({ exit, signal, capped, wall_ms, began, text, cpu_s: cpu ? +cpu[2] + +cpu[3] : null, rss_time_kb: rss ? +rss[1] / 1024 : 0, rss_tree_kb: stopRss?.() ?? 0 });
    });
});

// MCP 서버를 띄우고 도구를 부른다. 서버를 다루는 방식은 measure/query-time.mjs, measure/served.mjs 와 같다.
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
        const timer = setTimeout(() => (waiting.delete(id), reject(new Error('한도 안에 답이 없음'))), ms);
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

// ---- 도구마다 다른 부분 ----
// index: 색인 한 번을 재서 run() 의 결과를 낸다        counts: 한 일(파일, 노드, 호출 연결, 오류, 스스로 적은 시간)
// size: 색인 파일들의 크기                              up/down: 서버를 띄우고 내린다(없으면 아무것도 안 한다)
// serve: MCP 서버 명령                                  callers/read: 호출자를 묻는 요청과 답 읽기
// lookup/sees: 이름 하나가 그래프에 있는지 묻는 요청과 답 읽기
// sync/stored: 갱신 명령과, 그 뒤 저장된 색인에 이름이 있는지(질의가 스스로 갱신해 버리지 않게 저장 파일을 직접 본다)
const bin = (name) => process.env[name] ?? '';
const json = (text) => {
    try {
        return JSON.parse(text);
    } catch {
        return {};
    }
};

// 답을 글로 내기 전 판의 실행 파일(GALPI_BASE)은 JSON 으로 답한다. 판을 나란히 잴 수 있게 그 답도 같은 꼴로 읽는다.
const galpiAnswer = (text) => {
    if (!text.startsWith('{')) return readAnswer(text);
    const a = json(text);
    const total = a.total?.confirmed_callers === undefined ? null : a.total.confirmed_callers + a.total.unconfirmed_callers;
    return { returned: a.callers?.length ?? 0, total, busy: Boolean(a.refreshing), found: Boolean(a.symbol), sourceLines: a.total?.source_lines ?? 0 };
};

const galpiCallers = (symbol, limit) => ['find_symbol', { name: symbol.name, file: symbol.file, limit, snippets: false }];

// 데운 답을 시작으로 실제 호출자 수가 같아지는 줄 한도를 잰 시간 밖에서 찾는다. 예전 실행 파일도 실제 답으로 맞춘다.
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
        if (low > high) return { note: `줄 수 한도에서 호출자 ${target}곳을 실을 수 없음 (마지막 답 ${answer.returned}곳)` };
        limit = low <= guess && guess <= high ? guess : Math.floor((low + high) / 2);
        const next = await ask(galpiCallers(symbol, limit));
        answer = galpiAnswer(next.text);
        if (next.failed || answer.busy || answer.total !== total) return { note: '호출자 수를 맞추는 동안 그래프가 달라지거나 질의가 실패함' };
    }
    return { request: galpiCallers(symbol, limit), target };
};

// 앞 판의 실행 파일(GALPI_BASE)을 같은 차례에 번갈아 재려고 실행 파일의 자리를 인자로 받는다.
const galpiAt = (which) => ({
    done: '`galpi index` 프로세스가 끝남',
    memory: '`/usr/bin/time -l` 의 최대 RSS 와 `ps` 로 본 프로세스 묶음 RSS 합 가운데 큰 값',
    asks: 'MCP `find_symbol` (name, file, limit, snippets: false)',
    updates: '서버: `galpi serve` 의 파일 감시. 명령: `galpi index`',
    version: () => `sha256 ${crypto.createHash('sha256').update(fs.readFileSync(bin(which))).digest('hex').slice(0, 12)}`,
    index: (ctx, capMs) => run(bin(which), ['index', '--root', ctx.copy, '--db', ctx.db], { env: ctx.env, capMs }),
    counts: (ctx, ran) => {
        const m = /(\d+) files, (\d+) symbols, (\d+) calls, \d+ imports in (\d+) ms/.exec(ran.text);
        return m && { files: +m[1], nodes: +m[2], calls: +m[3], errors: sqlOne(ctx.db, 'SELECT count(*) FROM file WHERE unreadable'), self_ms: +m[4] };
    },
    size: (ctx) => bytes([ctx.db, `${ctx.db}-wal`]),
    serve: (ctx) => [bin(which), ['serve', '--root', ctx.copy, '--db', ctx.db]],
    // 호출한 줄의 소스는 빼고 묻는다. 그것까지 달라고 하면 호출한 파일을 읽는 시간이 들어, 앞서 잰 값과 다른 일을 재게 된다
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
    done: '`codegraph init -y` 프로세스가 끝남',
    memory: galpi.memory,
    asks: 'MCP `codegraph_callers` (symbol, file, limit). 기본 설정의 `codegraph serve --mcp` 는 이 도구를 목록에 내지 않지만 부르면 답한다',
    updates: '서버: `codegraph serve --mcp` 가 띄우는 데몬의 파일 감시. 명령: `codegraph sync`',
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
    // serve 가 띄운 데몬은 클라이언트가 끊겨도 5분 동안 남는다. 적어 둔 pid 로 끝낸다
    down: async (ctx) => {
        const pid = json(fs.readFileSync(path.join(ctx.copy, '.codegraph/daemon.pid'), 'utf8')).pid;
        if (pid && alive(pid)) process.kill(pid, 'SIGTERM');
        if (pid && !(await until(() => !alive(pid), 5000))) process.kill(pid, 'SIGKILL');
    },
    callers: (ctx, symbol) => ['codegraph_callers', { symbol: symbol.name, file: symbol.file, limit: LIMIT }],
    read: (answer) => ({ returned: answer.text.split('\n').filter((line) => line.startsWith('- ')).length, total: null, busy: false }),
    lookup: (ctx, probe) => ['codegraph_search', { query: probe, limit: 5 }],
    sees: (answer, probe) => ({ seen: answer.text.includes(`**${probe}** (function)`), busy: false }),
    sync: (ctx) => [bin('CODEGRAPH'), ['sync', ctx.copy]],
    stored: (ctx, probe) => sqlOne(codegraphDb(ctx), 'SELECT count(*) FROM nodes WHERE name = ?', probe) > 0,
};

const madarGraph = (ctx) => JSON.parse(fs.readFileSync(path.join(ctx.copy, 'out/graph.json'), 'utf8'));
const madar = {
    done: '`madar generate --no-html` 프로세스가 끝남',
    memory: galpi.memory,
    asks: 'MCP `impact` (node_id, depth 1, edge_types calls). node_id 는 재기 전에 graph.json 에서 파일과 이름으로 찾아 둔다',
    updates: '서버: 설치기가 적는 `madar serve --stdio --auto-refresh`. 명령: `madar generate --update --no-html`',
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
        const node = ctx.madarNodes.find((n) => n.label === `${symbol.name}()` && n.source_file?.endsWith(`/${symbol.file}`));
        return ['impact', { ...(node ? { node_id: node.id } : { label: symbol.name }), depth: 1, edge_types: ['calls'] }];
    },
    read: (answer) => {
        const callers = json(answer.text).direct_dependents?.filter((d) => d.relation === 'calls').length ?? 0;
        return { returned: callers, total: callers, busy: false };
    },
    lookup: (ctx, probe) => ['impact', { label: probe, depth: 1, edge_types: ['calls'] }],
    sees: (answer, probe) => ({ seen: json(answer.text).target === `${probe}()`, busy: false }),
    sync: (ctx) => [bin('MADAR'), ['generate', ctx.copy, '--update', '--no-html']],
    stored: (ctx, probe) => new RegExp(`"label":\\s*"${probe}\\(\\)"`).test(fs.readFileSync(path.join(ctx.copy, 'out/graph.json'), 'utf8')),
};

// Gortex 는 데몬이 색인을 쥔다. 실행마다 빈 홈 폴더에 데몬을 새로 띄워 저장소(~/.gortex/store)가 비어 있게 한다.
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
    if (!(await until(ready, 60000))) throw new Error('gortex 데몬이 60초 안에 준비되지 않음');
    daemons.add(gortexPid(ctx));
};
const gortexDown = async (ctx) => {
    if (!fs.existsSync(gortexHome(ctx, 'cache/daemon.pid'))) return;
    const pid = gortexPid(ctx);
    if (!pid || !alive(pid)) return;
    // 데몬이 띄운 언어 서버(tsgo)까지 적어 두고, 데몬이 내려간 뒤에도 남으면 죽인다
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
// 서버 로그가 QUIET_MS 동안 늘지 않을 때까지(길어도 1분) 기다린다. 그 뒤에 시작하는 뒷일은 잡지 못한다
const quiet = async (file) => {
    const started = Date.now();
    let size = bytes([file]);
    for (let still = started; Date.now() - still < QUIET_MS && Date.now() - started < 60000; await sleep(250)) {
        const now = bytes([file]);
        if (now !== size) [size, still] = [now, Date.now()];
    }
};
const gortex = (lsp) => ({
    done: '`gortex track --wait` 를 띄운 때부터 데몬 로그에 그 저장소의 `persisted file mtimes` 줄(색인의 마지막 줄)이 찍힌 때까지. track 명령은 1초쯤 간격으로 확인하고 돌아와서, 돌아온 때는 괄호에 따로 적는다. 데몬을 띄우는 시간은 넣지 않는다',
    memory: `\`ps\` 로 ${SAMPLE_MS} ms 마다 본 데몬 프로세스 묶음(데몬, 언어 서버, track 명령)의 RSS 합의 최댓값. track 부터 완료 뒤 로그가 조용해질 때까지 본다`,
    asks: 'MCP `relations` (operation callers, target.symbol, depth 1, limit)',
    updates: '서버: 데몬의 파일 감시. 명령: 없음',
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
            // 그 줄이 없으면(판이 바뀌어 로그가 달라지면) track 이 돌아온 때를 그대로 쓴다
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
            lsp: lspLine ? lspLine[1].trim() : '없음',
        };
    },
    size: (ctx) => bytes([gortexHome(ctx, 'store')]),
    // 다시 띄운 데몬은 저장된 그래프를 읽는다. 다 읽을 때까지 기다린다
    up: async (ctx) => {
        await gortexUp(ctx);
        gortexCli(ctx, ['--loading-wait', '120s', 'query', 'stats', '--index', ctx.copy, '--format', 'json']);
    },
    down: gortexDown,
    serve: () => [bin('GORTEX'), ['mcp']],
    callers: (ctx, symbol) => ['relations', { operation: 'callers', target: { symbol: `${ctx.repo}/${symbol.file}::${symbol.name}` }, options: { depth: 1, limit: LIMIT } }],
    read: (answer) => {
        const a = json(answer.text);
        const returned = a.edges?.filter((edge) => edge.kind === 'calls').length ?? 0;
        return { returned, total: a._original_count_edges ?? a.total_edges ?? returned, busy: false };
    },
    lookup: (ctx, probe) => ['search', { operation: 'symbols', query: probe, options: { limit: 5 } }],
    // 그래프에 없을 때 search 는 글자 검색 결과(content_matches)로 답한다. 기호 노드가 나올 때만 반영된 것으로 본다
    sees: (answer, probe) => ({ seen: Boolean(json(answer.text).results?.some((hit) => hit.name === probe)), busy: false }),
});

// ---- 재는 순서 ----
const daemons = new Set(); // 띄웠던 데몬과 그 자식의 pid. 끝에 남았는지 본다
const groups = new Set(); // 띄웠던 명령과 MCP 서버의 프로세스 묶음. 끝에 남았는지 본다
const down = async (tool, ctx) => {
    try {
        await tool.down?.(ctx);
    } catch {}
};

// 복사본과 색인을 지운다. Gortex 는 큰 저장소에서 홈 폴더 아래 저장소가 수십 GB 가 되므로, 다 쓴 것은 바로 지워 디스크를 비운다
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
        // APFS 에서는 -c 가 내용을 베끼지 않고 같은 블록을 가리키게 한다
        execFileSync('cp', ['-Rc', corpus, ctx.copy], { stdio: 'ignore' });
    } catch {
        execFileSync('cp', ['-R', corpus, ctx.copy]);
    }
    // 파일 캐시는 파일마다 따로라 원본을 읽어 둔 것으로는 복사본이 데워지지 않는다. 복사본을 한 번 읽고 잰다
    fingerprint(ctx.copy, true);
    const ran = await tool.index(ctx, capMs);
    fs.writeFileSync(ctx.log('index'), ran.text);
    const result = { status: ran.capped ? 'DNF' : ran.exit === 0 ? 'ok' : 'failed', exit: ran.exit ?? ran.signal, wall_ms: ran.wall_ms, cli_ms: ran.cli_ms ?? null, cpu_s: ran.cpu_s, after_ms: ran.after_ms ?? 0 };
    // 명령이 끝난 뒤에도 복사본을 쥔 프로세스가 있으면 뒷일이 남은 것이다
    result.left_procs = execFileSync('ps', ['-axo', 'command='], { maxBuffer: 1 << 26 }).toString().split('\n').filter((line) => line.includes(ctx.copy)).length;
    if (result.status === 'ok') {
        // 한 일을 묻는 명령이 색인 파일을 건드리기 전에 크기부터 잰다
        result.size_mb = tool.size(ctx) / 1048576;
        try {
            Object.assign(result, tool.counts(ctx, ran) || { status: 'failed', note: '색인은 끝났는데 한 일을 읽지 못함' });
            if (!(result.files > 0)) Object.assign(result, { status: 'failed', note: result.note ?? '읽은 파일이 0' });
        } catch (error) {
            Object.assign(result, { status: 'failed', note: `한 일을 읽다가 실패: ${error.message}` });
        }
        result.rss_time_mb = ran.rss_time_kb / 1024;
        result.rss_tree_mb = ran.rss_tree_kb / 1024;
        result.rss_mb = Math.max(result.rss_time_mb, result.rss_tree_mb);
    }
    await down(tool, ctx);
    if (result.status !== 'ok') await wipe(tool, ctx);
    return result;
};

const askAll = async (tool, ctx, client, symbols, capMs) => {
    // 서버가 색인을 읽는 동안에는 오류나 "갱신 중"으로 답한다. 첫 기호에 제대로 답할 때까지 기다린다
    // 기호가 없다는 답도 답이다. 그 기호는 아래에서 오류로 센다
    const left = budget(capMs);
    const first = async () => {
        const answer = await client.call(tool.callers(ctx, symbols[0]), left());
        return /not[ _]found/i.test(answer.text) || (!answer.failed && !tool.read(answer).busy);
    };
    if (!(await until(first, left()))) throw new Error('서버가 한도 안에 첫 질의에 답하지 못함');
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
                    note = `호출자 ${target}곳으로 맞춘 질의에서 ${seen.returned}곳을 받음${seen.busy ? ' (갱신 중)' : ''}`;
                    break;
                }
            }
        } catch (error) {
            // 한도가 다했다. 앞서 잰 기호는 남기고 여기서 멈춘다
            out.push({ symbol: symbol.spec, ok: false, note: error.message, returned: 0, total: null });
            break;
        }
        // 첫 번은 데우는 요청이라 따로 적고, 나머지 ASKS 번으로 중앙값을 낸다
        const [warmup_ms, ...rest] = times;
        const ok = failed === 0 && !note && seen.returned > 0;
        const measured = note ? {} : spread(rest);
        out.push({ symbol: symbol.spec, ok, note: note ?? (failed ? `오류 답 ${failed}번` : seen.returned > 0 ? null : '호출자 0'), warmup_ms, ...measured, returned: seen.returned, total: seen.total });
    }
    return out;
};

const probeText = (probe, file) =>
    file.endsWith('.py') ? `\ndef ${probe}():\n    return 1\n` : file.endsWith('.go') ? `\nfunc ${probe}() int {\n\treturn 1\n}\n` : `\nfunction ${probe}() {\n  return 1\n}\n`;

// 수정 반영을 EDITS 번 잰다. 한도가 먼저 다하면 그때까지 잰 것만 내고 note 에 적는다
const edits = async (ctx, file, capMs, once) => {
    const target = path.join(ctx.copy, file);
    const original = fs.readFileSync(target, 'utf8');
    const left = budget(capMs);
    const times = [];
    let note = null;
    try {
        for (let i = 1; i <= EDITS && !note; i++) note = await once(i, times, left, (probe) => fs.writeFileSync(target, probe ? original + probeText(probe, file) : original));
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
        const answer = await client.call(tool.lookup(ctx, probe), left());
        return answer.failed ? { seen: false, busy: false } : tool.sees(answer, probe);
    };
    if ((await look()).seen) return '고치기 전인데 이름이 이미 있음';
    const started = performance.now();
    write(probe);
    if (!(await until(async () => (({ seen, busy }) => seen && !busy)(await look()), left()))) return '한도 안에 그래프에 나오지 않음';
    times.push(performance.now() - started);
    write(null);
    if (!(await until(async () => (({ seen, busy }) => !seen && !busy)(await look()), left()))) return '되돌린 뒤 한도 안에 그래프에서 빠지지 않음';
    return null;
});

const editCommand = (tool, ctx, file, capMs) => {
    if (!tool.sync) return { none: '증분 갱신 명령이 없음' };
    const [cmd, args] = tool.sync(ctx);
    return edits(ctx, file, capMs, async (i, times, left, write) => {
        const probe = `__perf_probe_c${i}`;
        if (tool.stored(ctx, probe)) return '고치기 전인데 이름이 이미 있음';
        write(probe);
        const ran = await run(cmd, args, { env: ctx.env, capMs: left() });
        fs.writeFileSync(ctx.log('sync'), ran.text);
        if (ran.capped || ran.exit !== 0) return ran.capped ? '한도 초과' : `갱신 명령이 실패(exit ${ran.exit})`;
        if (!tool.stored(ctx, probe)) return '갱신 명령은 끝났는데 저장된 색인에 이름이 없음';
        times.push(ran.wall_ms);
        write(null);
        const back = await run(cmd, args, { env: ctx.env, capMs: left() });
        return back.exit !== 0 || tool.stored(ctx, probe) ? '되돌린 뒤 갱신했는데 이름이 남음' : null;
    });
};

const serveAndEdit = async (tool, ctx, plan, capMs) => {
    const out = {};
    if (!plan) return { query: { ok: false, note: '이 저장소에 정해 둔 기호가 없음' } };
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
    // 서버를 내린 뒤에 잰다. 떠 있으면 감시가 먼저 반영해 명령이 한 일이 아니게 된다
    try {
        out.command = await editCommand(tool, ctx, plan.edit, capMs);
    } catch (error) {
        out.command = { ok: false, note: error.message };
    }
    return out;
};

// 내려받은 저장소가 그대로인지 보는 값. read 면 내용까지 읽어 파일 캐시를 데운다(첫 도구만 디스크를 읽는 일이 없게)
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
    return `${sum.files} 파일, ${sum.bytes} 바이트, 최근 수정 ${new Date(sum.newest).toISOString()}`;
};
// 부하와 함께 결과 폴더가 있는 디스크의 여유를 적는다. 디스크가 차서 난 실패를 도구 탓으로 읽지 않게 한다
const load = (dir) => {
    const disk = fs.statfsSync(dir);
    return `${execFileSync('uptime').toString().trim()} (코어 ${os.cpus().length}, 디스크 여유 ${Math.round((disk.bavail * disk.bsize) / 2 ** 30)} GB)`;
};

// ---- 표 ----
const num = (value) => (value == null ? '-' : value >= 100 ? value.toFixed(0) : value.toFixed(1));
const range = (s) => (s?.median == null ? '-' : `${num(s.median)} (${num(s.min)}–${num(s.max)}, ${s.n}번)`);
const indexSummary = (runs, wanted) => {
    const bad = runs.find((r) => r.status !== 'ok');
    const last = runs.at(-1) ?? {};
    if (bad || runs.length < wanted) return { ok: false, status: bad?.status ?? 'failed', note: bad?.note ?? (bad?.status === 'DNF' ? '한도 초과' : `exit ${bad?.exit}`), tried: runs.length };
    const pick = (key) => spread(runs.map((r) => r[key]));
    const whole = (key) => (runs.every((r) => r[key] != null) ? pick(key).median : null);
    return { ok: true, status: 'ok', wall: pick('wall_ms'), rss: pick('rss_mb'), size: pick('size_mb'), after: pick('after_ms'), self: whole('self_ms'), cli: whole('cli_ms'), last };
};
// 견줄 칸. 값은 { median, min, max } 이고, 잰 값이 없으면 null 이다
const cells = (repo, tool) => {
    const t = repo.tools[tool];
    const idx = t?.index;
    const edit = (e) => (e?.ok ? e : null);
    return [
        ['처음 색인 (ms)', idx?.ok ? idx.wall : null],
        ['최대 메모리 (MB)', idx?.ok ? idx.rss : null],
        ['색인 크기 (MB)', idx?.ok ? idx.size : null],
        ...(repo.symbols ?? []).map((spec, i) => [`질의 ${spec.split('@')[0]} (ms)`, t?.query?.symbols?.[i]?.ok ? t.query.symbols[i] : null]),
        ['수정 반영, 띄운 서버 (ms)', edit(t?.served)],
        ['수정 반영, 갱신 명령 (ms)', edit(t?.command)],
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
                if (!ours) lines.push(`- ${name}, ${metric}: galpi 는 값이 없고 ${other} 는 ${num(theirs.median)}`);
                else if (ours.median > theirs.median) {
                    // 두 도구의 최소–최대가 겹치면 실행마다 흔들리는 폭 안의 차이다
                    const overlap = ours.min <= theirs.max ? ', 범위 겹침' : '';
                    lines.push(`- ${name}, ${metric}: galpi ${num(ours.median)} > ${other} ${num(theirs.median)} (${(ours.median / theirs.median).toFixed(2)}배${overlap})`);
                }
            });
        }
    }
    return lines;
};

const render = (data) => {
    const md = [`# 성능 표 (${data.started})`, ''];
    md.push(`- 시작할 때 부하: ${data.load_start}`, `- 끝날 때 부하: ${data.load_end}`);
    md.push(`- 실행 수 RUNS=${data.runs}, 한도 CAP=${data.cap_s} s, 질의는 기호마다 ${ASKS}번, 수정 반영은 ${EDITS}번, 호출자는 ${LIMIT}개까지 달라고 함`);
    md.push('- 처음 색인은 색인이 없는 새 복사본에서 잰다. 색인하기 전에 그 복사본의 파일을 한 번 읽어 파일 캐시를 데운다');
    md.push('- 도구의 차례는 실행마다 한 칸씩 민다(1번째는 A,B,C,D, 2번째는 B,C,D,A). 늘 같은 도구가 먼저 돌지 않게 한다');
    md.push(`- galpi 의 한도는 응답 전체의 줄 수다. 그래서 잰 시간 밖에서 한도를 바꿔 물어 호출자를 ${LIMIT}개(전체가 그보다 적으면 전체) 받는 한도를 찾고, 그 한도로 잰다. 답에는 소스도 들어 있다`);
    md.push('- 한 번 실패하거나 한도를 넘긴 도구는 그 저장소에서 더 돌리지 않는다. 그 칸은 시간이 아니라 실패나 DNF 로 적는다');
    md.push('- 질의, 수정 반영(서버), 수정 반영(명령)은 단계마다 한도가 CAP 하나다. 한도가 먼저 다하면 그때까지 잰 횟수만 적고 사유를 붙인다');
    md.push('- 색인 크기는 색인이 끝난 직후의 파일 크기 합이다. SQLite 는 `-wal` 을 넣고, Gortex 는 `~/.gortex/store`, Madar 는 `out/` 폴더 전체다');
    md.push('- 호출자 수의 단위는 도구마다 다르다(호출한 자리, 호출한 정의, 연결). 질의 칸의 괄호는 `돌려준 수/도구가 적은 전체` 다');
    md.push(`- 수정 반영(띄운 서버)은 파일을 쓴 때부터, 답을 받고 ${POLL_MS} ms 쉬었다 다시 묻기를 새 이름이 기호로 나올 때까지 한다. 묻는 시간이 들어 있다`);
    md.push('- 수정 반영(명령)은 서버를 내린 채 갱신 명령 하나가 끝날 때까지다. 끝난 뒤 저장된 색인 파일에 새 이름이 있는지 직접 본다');
    md.push(`- 완료 뒤 뒷일은 색인 완료를 알린 뒤에도 도구가 하던 일이다. Gortex 는 데몬 로그가 ${QUIET_MS / 1000}초 조용해질 때까지의 마지막 줄 시각으로, 나머지는 명령이 끝난 뒤 복사본을 쥔 프로세스가 남았는지로 본다`);
    md.push('', '## 도구', '', '| 도구 | 판 | 색인 완료로 본 것 | 최대 메모리를 잰 법 | 질의 | 수정 반영 |', '| --- | --- | --- | --- | --- | --- |');
    for (const [name, t] of Object.entries(data.tools)) md.push(`| ${name} | ${t.version} | ${t.done} | ${t.memory} | ${t.asks} | ${t.updates} |`);
    for (const [name, repo] of Object.entries(data.repos)) {
        const symbols = repo.symbols ?? [];
        md.push('', `## ${name}`, '', `고친 파일: \`${repo.edit ?? '-'}\``, '');
        md.push(`| 도구 | 상태 | 처음 색인 ms 중앙값 (최소–최대) | 도구가 적은 ms | 완료 뒤 뒷일 ms | 최대 메모리 MB | 색인 크기 MB | 파일 | 노드 | 호출 연결 | 오류 | ${symbols.map((s) => `질의 \`${s.split('@')[0]}\` ms (호출자)`).join(' | ')}${symbols.length ? ' | ' : ''}수정 반영(서버) ms 중앙값 (최소–최대) | 수정 반영(명령) ms 중앙값 (최소–최대) |`);
        md.push(`| ${Array(13 + symbols.length).fill('---').join(' | ')} |`);
        for (const [tool, t] of Object.entries(repo.tools)) {
            const idx = t.index;
            const edit = (e) => (!e ? '-' : e.none ? e.none : e.ok ? `${range(e)}${e.note ? `; ${e.note}` : ''}` : `실패: ${e.note}`);
            const asked = symbols.map((_, i) => {
                const q = t.query?.symbols?.[i];
                if (!q) return t.query?.note ? `실패: ${t.query.note}` : '-';
                return `${q.ok ? '' : `${q.note}: `}${num(q.median)} (${q.returned}${q.total == null ? '' : `/${q.total}`})`;
            });
            const row = idx.ok
                ? ['ok', `${range(idx.wall)}${idx.cli == null ? '' : ` (track 이 돌아온 때 ${num(idx.cli)})`}`, num(idx.self), `${num(idx.after.median)}${idx.last.left_procs ? ` (남은 프로세스 ${idx.last.left_procs})` : ''}`, num(idx.rss.median), num(idx.size.median), idx.last.files, idx.last.nodes, idx.last.calls, `${idx.last.errors ?? '-'}${idx.last.log_errors ? ` (로그 ${idx.last.log_errors})` : ''}`]
                : [`${idx.status} (${idx.tried}번 시도: ${idx.note})`, ...Array(9).fill('-')];
            md.push(`| ${[tool, ...row, ...asked, edit(t.served), edit(t.command)].join(' | ')} |`);
        }
        md.push('', `내려받은 저장소: 재기 전 ${repo.corpus_before}, 잰 뒤 ${repo.corpus_after}${repo.corpus_before === repo.corpus_after ? ' (그대로)' : ' (**달라짐**)'}`);
    }
    const lost = losing(data);
    md.push('', '## 끝난 뒤', '', `- 남은 프로세스: ${data.leftovers.length ? data.leftovers.join('; ') : '없음'}`);
    md.push('', '## galpi 가 지는 칸', '', '중앙값이 다른 도구보다 나쁜 칸이다. 상대 도구에 잰 값이 없는 칸(실패, DNF, 호출자 0)은 견주지 않는다.', '');
    md.push(...(lost.length ? lost : ['- 없음']));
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
    assert.deepEqual(losing(data), ['- r, 처음 색인 (ms): galpi 100 > fast 50.0 (2.00배)', '- r, 수정 반영, 갱신 명령 (ms): galpi 는 값이 없고 fast 는 300']);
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
    // 파일마다 나눠 준 답. 들여 쓴 호출한 줄과 소스 줄은 정의 줄의 꼴이어도 세지 않고, 미확정 2곳은 갈래마다 적혀 있어도 한 번만 센다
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
    console.log('self-check ok');
};

const main = async () => {
    const [outArg, ...names] = process.argv.slice(2);
    const out = path.resolve(outArg);
    const corpus = path.resolve(process.env.CORPUS);
    if (out.split(path.sep).includes('.corpus')) throw new Error('결과 폴더를 내려받은 저장소 안에 두지 않는다');
    const runs = +(process.env.RUNS ?? 5);
    const capMs = +(process.env.CAP ?? 900) * 1000;
    const every = { galpi, ...(process.env.GALPI_BASE ? { 'galpi-base': galpiAt('GALPI_BASE') } : {}), codegraph, gortex: gortex(false), ...(process.env.TSGO ? { 'gortex-lsp': gortex(true) } : {}), madar };
    const only = process.env.TOOLS?.split(/\s+/).filter(Boolean);
    const tools = only ? Object.fromEntries(Object.entries(every).filter(([name]) => only.includes(name))) : every;
    fs.mkdirSync(path.join(out, 'logs'), { recursive: true });
    const context = (tool, repo) => {
        const home = path.join(out, 'h', tool);
        fs.mkdirSync(home, { recursive: true });
        // 유닉스 소켓 경로는 104바이트를 넘지 못한다. Gortex 는 홈 폴더 아래에 소켓을 둔다
        if (tool.startsWith('gortex') && gortexHome({ home }, 'cache/daemon.sock').length > 103) throw new Error(`결과 폴더 경로가 길어 Gortex 가 소켓을 열 수 없다: ${out}`);
        const env = { ...process.env, HOME: home, DO_NOT_TRACK: '1', CODEGRAPH_TELEMETRY: '0', CODEGRAPH_NO_UPDATE_CHECK: '1' };
        if (tool === 'gortex-lsp') env.PATH = `${path.resolve(process.env.TSGO)}${path.delimiter}${env.PATH}`;
        const work = path.join(out, 'work', tool);
        return { repo, home, env, copy: path.join(work, repo), db: path.join(work, `${repo}.sqlite`), log: (what) => path.join(out, 'logs', `${repo}.${tool}.${what}.log`) };
    };
    const data = { started: new Date().toISOString(), load_start: load(out), load_end: '아직 재는 중', runs, cap_s: capMs / 1000, tools: {}, repos: {}, leftovers: ['아직 재는 중'] };
    for (const [name, tool] of Object.entries(tools)) data.tools[name] = { version: tool.version(context(name, '')), done: tool.done, memory: tool.memory, asks: tool.asks, updates: tool.updates };
    console.log(`시작: ${data.load_start}`);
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
            // SYMBOLS 를 주면 정해 둔 기호 대신 그것을 묻는다. 저장소 하나만 잴 때 쓴다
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
                    console.log(`${name} ${tool} 색인 ${i + 1}/${runs}: ${result.status === 'ok' ? `${num(result.wall_ms)} ms` : `${result.status} ${result.note ?? ''}`}`);
                }
            }
            for (const [tool, adapter] of Object.entries(tools)) {
                const index = { ...indexSummary(tries[tool], runs), runs: tries[tool] };
                repo.tools[tool] = { index, ...(index.ok ? await serveAndEdit(adapter, ctxs[tool], plan, capMs) : {}) };
                await wipe(adapter, ctxs[tool]);
                console.log(`${name} ${tool} ${index.ok ? '질의와 수정 반영 끝' : `질의와 수정 반영은 건너뜀(색인 ${index.status})`}`);
                save();
            }
            repo.corpus_after = fingerprint(source);
            await stop();
            save();
        }
    } finally {
        await stop();
        data.load_end = load(out);
        // 남은 것: 복사본이나 도구의 홈 폴더를 명령줄에 쥔 프로세스, 띄웠던 데몬, 띄웠던 프로세스 묶음에 아직 있는 프로세스
        const table = execFileSync('ps', ['-axo', 'pid=,pgid=,command='], { maxBuffer: 1 << 26 }).toString().split('\n').map((line) => /^\s*(\d+)\s+(\d+)\s+(.*)$/.exec(line)).filter(Boolean);
        const ours = (row) => [path.join(out, 'work'), path.join(out, 'h')].some((dir) => row[3].includes(dir)) || (daemons.has(+row[1]) && /gortex|tsgo/.test(row[3])) || groups.has(+row[2]);
        data.leftovers = table.filter(ours).map((row) => `${row[1]} ${row[3].slice(0, 80)}`);
        save();
        console.log(`끝: ${data.load_end}`);
        console.log(`남은 프로세스: ${data.leftovers.length ? data.leftovers.join('; ') : '없음'}`);
        console.log(`결과: ${path.join(out, 'perf.md')} ${path.join(out, 'perf.json')}`);
    }
};

if (process.argv[2] === '--self-check') await selfCheck();
else await main();
