// 공개 비교 실험(docs/experiment.md)의 실행기. 과제, 비교군, 반복마다 에이전트 세션 하나를 돌려 비용, 시간, 패치를 남긴다.
// 사용: AGENT_CMD='<에이전트 명령>' GALPI=<실행 파일> [CODEGRAPH=<실행 파일>] node run.mjs <과제 JSONL> <결과 폴더>
//   과제 파일은 SWE-bench 의 행(instance_id, repo, base_commit, problem_statement)을 한 줄에 하나씩 적은 것이다. 자료는 미리 받아 둔다. 여기서는 받지 않는다.
//   AGENT_CMD 는 작업 폴더에서 sh 로 돌린다. {workdir} {mcp_config} {prompt_file} 자리에 경로를 작은따옴표로 감싸 넣으므로 따옴표를 또 두르지 않는다.
//     에이전트와 모델은 운영자가 이 명령으로 정한다. 표준 출력에서 JSON 객체로 읽히는 마지막 줄을 결과로 읽는다(Claude Code 의 --output-format json 꼴).
//     예: 2026-12-14 의 소규모 실행에 쓴 명령이 docs/experiment.md "소규모 실행"에 있다. --output-format stream-json 의 마지막 줄도 같은 꼴이다.
//   ARMS="none graph-20" 은 돌릴 비교군(기본은 다섯 모두), REPS 는 반복 수(기본 3), TIMEOUT_S 는 세션 하나의 한도(초, 기본 1800. `초안` 이다)다.
//   REPO_BASE 는 저장소를 받아 올 곳이다(기본 https://github.com). 폴더를 주면 그 아래의 <repo> 를 받는다.
//   KEEP_WORK=1 이면 세션이 끝난 작업 폴더를 지우지 않는다.
//   TOOL_HINT 는 그래프 도구를 붙인 비교군의 과제 글 끝에만 덧붙이는 문장이다(기본은 없음). 도구 없는 비교군의 글은 그대로다. 행의 tool_hint 에 적는다.
// 비교군: none 은 MCP 서버 없음, other 는 CodeGraph, graph-20, graph-60, graph-1000 은 galpi 의 답 크기를 그 줄 수로 고정한 것(serve --limit)이다.
//   결과 파일에는 이 이름만 남긴다. 도구의 판은 versions 의 graph 와 other 에 적는다.
// 결과 폴더에 남는 것:
//   results.jsonl                                     세션마다 한 줄. 이미 있는 (과제, 비교군, 반복)은 다시 돌리지 않는다
//   patches/<비교군>/<instance_id>.<반복>.patch
//   predictions/<비교군>-r<반복>.jsonl                SWE-bench 하네스에 주는 꼴(instance_id, model_name_or_path, model_patch)
//   logs/<비교군>/<instance_id>.<반복>.{out,err,prep}  에이전트의 표준 출력, 표준 오류, 색인 명령의 출력
//   repos/ 저장소 캐시, work/ 작업 폴더, home/ 도구에 주는 빈 홈 폴더
// 채점은 여기서 하지 않는다. predictions 를 SWE-bench 공식 하네스로 채점하고 그 결과를 report.mjs 에 준다.
// 에이전트는 운영자의 환경 그대로 돈다(로그인이 있어야 한다). 도구는 빈 홈 폴더에서 돌리고 사용 통계 전송을 끈다(measure/perf.mjs 와 같다).
// ponytail: 같은 결과 폴더에 실행기 둘을 함께 띄우는 것은 막지 않는다. 그렇게 쓸 일이 생기면 잠금 파일을 둔다.
import { execFileSync, spawn } from 'node:child_process';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';

const INSTRUCTION = "Fix the issue described above by editing files in this repository. Do not run the repository's code or its tests. Stop when the fix is complete.";
// 도구가 작업 폴더에 만드는 폴더. 패치에 넣지 않는다
const TOOL_DIRS = ['.galpi', '.codegraph'];
// 에이전트의 결과 줄에서 읽는 것. 없거나 형이 다르면 null 로 적는다. 채워 넣지 않는다
const REPORTED = { total_cost_usd: 'number', num_turns: 'number', duration_ms: 'number', usage: 'object', is_error: 'boolean' };

const bin = (name) => {
    if (!process.env[name]) throw new Error(`${name}=<실행 파일> 을 준다`);
    return path.resolve(process.env[name]);
};
// MCP 서버 이름은 실행 파일 이름이다. 설치기가 에이전트에 등록하는 이름과 같다
const server = (name, args) => ({ [path.basename(bin(name))]: { command: bin(name), args } });
const graph = (lines) => ({
    prepare: (dir) => [bin('GALPI'), ['index', '--root', dir]],
    servers: (dir) => server('GALPI', ['serve', '--root', dir, '--limit', String(lines)]),
});
const ARMS = {
    none: {},
    other: {
        prepare: (dir) => [bin('CODEGRAPH'), ['init', '-y', dir]],
        servers: (dir) => server('CODEGRAPH', ['serve', '--mcp', '--path', dir, '--no-telemetry']),
    },
    'graph-20': graph(20),
    'graph-60': graph(60),
    'graph-1000': graph(1000),
};

const [tasksFile, outArg] = process.argv.slice(2);
if (!tasksFile || !outArg || !process.env.AGENT_CMD) {
    console.error("사용: AGENT_CMD='<에이전트 명령>' GALPI=<실행 파일> [CODEGRAPH=<실행 파일>] node run.mjs <과제 JSONL> <결과 폴더>");
    process.exit(2);
}
const out = path.resolve(outArg);
const arms = (process.env.ARMS ?? Object.keys(ARMS).join(' ')).split(/\s+/).filter(Boolean);
const reps = +(process.env.REPS ?? 3);
const capMs = +(process.env.TIMEOUT_S ?? 1800) * 1000;
const unknown = arms.filter((arm) => !ARMS[arm]);
if (unknown.length || !arms.length || !Number.isInteger(reps) || reps < 1 || !(capMs > 0)) throw new Error(`ARMS, REPS, TIMEOUT_S 를 읽을 수 없음: ${unknown.join(' ')}`);

const home = path.join(out, 'home');
const toolEnv = { HOME: home, DO_NOT_TRACK: '1', CODEGRAPH_TELEMETRY: '0', CODEGRAPH_NO_UPDATE_CHECK: '1' };
const env = { ...process.env, ...toolEnv };
// 운영자의 git 설정이 체크아웃한 파일과 패치의 꼴을 바꾸지 않게 한다
const gitEnv = { ...process.env, GIT_CONFIG_GLOBAL: '/dev/null', GIT_CONFIG_NOSYSTEM: '1' };
const git = (...args) => execFileSync('git', args, { env: gitEnv, stdio: ['ignore', 'pipe', 'inherit'] });
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const alive = (pid) => {
    try {
        return process.kill(pid, 0);
    } catch {
        return false;
    }
};
const readJsonl = (file) => fs.readFileSync(file, 'utf8').split('\n').filter(Boolean).map((line) => JSON.parse(line));
// 쓰다가 죽어도 반쯤 쓴 파일이 제자리에 남지 않게 옆에 쓰고 이름을 바꾼다
const replace = (file, text) => {
    fs.writeFileSync(`${file}.partial`, text);
    fs.renameSync(`${file}.partial`, file);
};

// 과제 파일의 값은 경로와 git 인자가 된다. 받은 대로 쓰지 않고 꼴을 확인한다
const tasks = readJsonl(tasksFile);
for (const task of tasks) {
    const named = (value) => typeof value === 'string' && value.split('/').every((part) => /^\w[\w.-]*$/.test(part));
    if (!named(task.instance_id) || task.instance_id.includes('/') || !named(task.repo) || task.repo.split('/').length !== 2 || !/^[0-9a-f]{40}$/.test(task.base_commit) || typeof task.problem_statement !== 'string') {
        throw new Error(`과제 행을 읽을 수 없음: ${JSON.stringify(task).slice(0, 200)}`);
    }
}
if (new Set(tasks.map((task) => task.instance_id)).size !== tasks.length) throw new Error('과제 파일에 같은 instance_id 가 둘 이상 있다');

// 도구가 스스로 밝히는 판. 엔진에는 판을 묻는 명령이 없어 MCP 첫인사로 읽고, 개발 중인 판은 번호가 같으므로 실행 파일의 지문을 붙인다
const graphVersion = () => {
    const hello = { jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'experiment', version: '0' } } };
    // 결과 폴더가 다른 저장소 안에 있어도 서버가 그 저장소에 묶여 색인을 만들지 않게 한다
    const said = execFileSync(bin('GALPI'), ['serve'], { cwd: home, env: { ...env, GIT_CEILING_DIRECTORIES: out }, input: JSON.stringify(hello) + '\n' });
    const digest = crypto.createHash('sha256').update(fs.readFileSync(bin('GALPI'))).digest('hex').slice(0, 12);
    return `${JSON.parse(said.toString().split('\n')[0]).result.serverInfo.version} sha256:${digest}`;
};

// 작업 폴더에 붙어 남은 프로세스를 끝낸다: CodeGraph 가 pid 를 적어 둔 데몬과, 명령줄에 작업 폴더가 든 것(MCP 서버, 데몬).
// 데몬은 뜨고 조금 뒤에야 pid 를 적는다. 그 전에 끝난 세션의 데몬은 명령줄로만 찾을 수 있다
const stopLeft = async (dir) => {
    const pids = new Set();
    try {
        pids.add(JSON.parse(fs.readFileSync(path.join(dir, '.codegraph/daemon.pid'), 'utf8')).pid);
    } catch {}
    for (const line of execFileSync('ps', ['-axo', 'pid=,command='], { maxBuffer: 1 << 26 }).toString().split('\n')) {
        const [, pid, command] = /^\s*(\d+)\s+(.*)$/.exec(line) ?? [];
        if (command?.includes(dir)) pids.add(+pid);
    }
    const left = () => [...pids].filter((pid) => Number.isInteger(pid) && pid !== process.pid && alive(pid));
    for (const signal of ['SIGTERM', 'SIGKILL']) {
        for (const pid of left()) process.kill(pid, signal);
        for (let waited = 0; left().length && waited < 5000; waited += 50) await sleep(50);
    }
    if (left().length) throw new Error(`끝나지 않는 프로세스: ${left().join(' ')}`);
};

// 저장소마다 한 번 받아 두는 캐시. 받다가 죽은 것이 캐시로 남지 않게 옆에 받아서 이름을 바꾼다
const cache = (repo) => {
    const dir = path.join(out, 'repos', `${repo.replace('/', '__')}.git`);
    if (!fs.existsSync(dir)) {
        fs.rmSync(`${dir}.partial`, { recursive: true, force: true });
        // 받는 데는 운영자의 git 설정(프록시, 인증)을 그대로 쓴다
        execFileSync('git', ['clone', '--quiet', '--bare', `${process.env.REPO_BASE ?? 'https://github.com'}/${repo}`, `${dir}.partial`], { stdio: ['ignore', 'inherit', 'inherit'] });
        fs.renameSync(`${dir}.partial`, dir);
    }
    return dir;
};

// base_commit 하나만 든 새 저장소를 만든다. 캐시를 통째로 베끼면 과제의 정답이 든 뒤 커밋까지 작업 폴더에 들어간다.
// 가지 끝이 아닌 커밋을 이름으로 받는 것은 git 의 기본 전송 방식(protocol v2)에서 된다. 옛 방식(v0)으로는 거절된다
const checkout = (task, dir) => {
    git('init', '--quiet', '--initial-branch=work', dir);
    git('-C', dir, 'fetch', '--quiet', '--depth', '1', cache(task.repo), task.base_commit);
    git('-C', dir, 'checkout', '--quiet', '--detach', 'FETCH_HEAD');
};

const quote = (text) => `'${text.replaceAll("'", "'\\''")}'`;
let running = null; // 지금 도는 세션의 프로세스 묶음
let stopping = false; // 실행기가 멈추라는 신호를 받았다
const stopped = () => new Error('멈추라는 신호를 받았다. 돌던 세션은 죽였고 결과로 적지 않는다');
const killGroup = (pid) => {
    try {
        process.kill(-pid, 'SIGKILL');
    } catch {}
};
const session = (command, dir, log) => new Promise((resolve, reject) => {
    if (stopping) return reject(stopped());
    const started = performance.now();
    const files = ['out', 'err'].map((kind) => fs.openSync(`${log}.${kind}`, 'w'));
    const child = spawn('/bin/sh', ['-c', command], { cwd: dir, detached: true, stdio: ['ignore', ...files] });
    running = child.pid;
    let timedOut = false;
    const timer = setTimeout(() => {
        timedOut = true;
        killGroup(child.pid);
    }, capMs);
    child.on('error', reject);
    child.on('close', (code, signal) => {
        clearTimeout(timer);
        // 에이전트가 끝났는데 같은 묶음에 남은 것(뒤에서 돌린 명령, MCP 서버)을 마저 끝낸다
        killGroup(child.pid);
        files.forEach((file) => fs.closeSync(file));
        running = null;
        if (stopping) return reject(stopped());
        resolve({ exit_code: code, signal, timed_out: timedOut, wall_ms: Math.round(performance.now() - started) });
    });
});
const lastJsonObjectLine = (text) => {
    for (const line of text.split('\n').reverse()) {
        try {
            const value = JSON.parse(line);
            if (value && typeof value === 'object' && !Array.isArray(value)) return value;
        } catch {}
    }
    return {};
};

const runOne = async (task, arm, rep) => {
    const dir = path.join(out, 'work', task.instance_id, `${arm}-${rep}`);
    const [mcpConfig, promptFile] = [`${dir}.mcp.json`, `${dir}.prompt.txt`];
    const log = path.join(out, 'logs', arm, `${task.instance_id}.${rep}`);
    const patch = path.join(out, 'patches', arm, `${task.instance_id}.${rep}.patch`);
    const predictions = path.join(out, 'predictions', `${arm}-r${rep}.jsonl`);
    for (const file of [dir, log, patch, predictions]) fs.mkdirSync(path.dirname(file), { recursive: true });
    // 앞 실행이 이 행을 돌리다 죽었으면 작업 폴더와 거기 붙은 프로세스가 남아 있다. 처음부터 다시 한다
    await stopLeft(dir);
    fs.rmSync(dir, { recursive: true, force: true });
    try {
        checkout(task, dir);
        const began = performance.now();
        if (ARMS[arm].prepare) {
            const [command, args] = ARMS[arm].prepare(dir);
            const file = fs.openSync(`${log}.prep`, 'w');
            execFileSync(command, args, { cwd: dir, env, stdio: ['ignore', file, file] });
            fs.closeSync(file);
        }
        const prepMs = Math.round(performance.now() - began);
        // 서버에 주는 환경에 PATH 를 넣는다. 적힌 환경만 주는 에이전트에서도 스크립트로 된 도구가 제 실행기를 찾는다
        const servers = Object.entries(ARMS[arm].servers?.(dir) ?? {}).map(([name, entry]) => [name, { type: 'stdio', ...entry, env: { ...toolEnv, PATH: process.env.PATH } }]);
        fs.writeFileSync(mcpConfig, JSON.stringify({ mcpServers: Object.fromEntries(servers) }, null, 2) + '\n');
        const hint = ARMS[arm].servers && setup.tool_hint ? ` ${setup.tool_hint}` : '';
        fs.writeFileSync(promptFile, `${task.problem_statement}\n\n${INSTRUCTION}${hint}\n`);
        const places = { workdir: dir, mcp_config: mcpConfig, prompt_file: promptFile };
        const startedAt = new Date().toISOString();
        const ran = await session(process.env.AGENT_CMD.replace(/\{(workdir|mcp_config|prompt_file)\}/g, (_, place) => quote(places[place])), dir, log);
        const said = lastJsonObjectLine(fs.readFileSync(`${log}.out`, 'utf8'));

        // 추적 중인 파일의 변경과 새 파일. 에이전트가 커밋을 했어도 base_commit 과 견준다
        git('-C', dir, 'add', '--all', '--', '.', ...TOOL_DIRS.map((name) => `:(exclude,top)${name}`));
        git('-C', dir, 'diff', '--cached', '--binary', '--no-ext-diff', `--output=${patch}`, task.base_commit);
        const patchText = fs.readFileSync(patch, 'utf8');
        // 같은 과제의 줄이 이미 있으면 앞 실행이 결과 행을 적기 전에 죽은 것이다. 그 줄을 바꿔 적는다
        const kept = fs.existsSync(predictions) ? readJsonl(predictions).filter((line) => line.instance_id !== task.instance_id) : [];
        const prediction = { instance_id: task.instance_id, model_name_or_path: `${arm}-r${rep}`, model_patch: patchText };
        replace(predictions, [...kept, prediction].map((line) => JSON.stringify(line) + '\n').join(''));

        return {
            instance_id: task.instance_id,
            repo: task.repo,
            arm,
            rep,
            ...Object.fromEntries(Object.entries(REPORTED).map(([field, type]) => [field, typeof said[field] === type ? said[field] : null])),
            ...(said.stub === true ? { stub: true } : {}),
            ...ran,
            prep_ms: prepMs,
            patch_bytes: Buffer.byteLength(patchText),
            started_at: startedAt,
            ...setup,
        };
    } finally {
        await stopLeft(dir);
        if (!process.env.KEEP_WORK) for (const used of [dir, mcpConfig, promptFile]) fs.rmSync(used, { recursive: true, force: true });
    }
};

fs.mkdirSync(home, { recursive: true });
const results = path.join(out, 'results.jsonl');
// 줄바꿈으로 끝나지 않은 꼬리는 쓰다가 죽은 행이다. 잘라 내고 그 행은 다시 돌린다
const written = fs.existsSync(results) ? fs.readFileSync(results, 'utf8') : '';
const whole = written.slice(0, written.lastIndexOf('\n') + 1);
if (whole !== written) fs.truncateSync(results, Buffer.byteLength(whole));
const before = whole.split('\n').filter(Boolean).map((line) => JSON.parse(line));
const key = (row) => `${row.instance_id} ${row.arm} ${row.rep}`;
const done = new Set(before.map(key));

// 빠진 실행 파일은 세션을 돌리기 전에 알린다
for (const arm of arms) ARMS[arm].prepare?.(out);
// 행마다 적는 실행 조건. 조건이 다른 행이 한 결과 파일에 섞이면 견줄 수 없으므로 이어 돌리지 않는다
const setup = {
    agent_cmd: process.env.AGENT_CMD,
    tool_hint: process.env.TOOL_HINT || null,
    versions: {
        graph: process.env.GALPI ? graphVersion() : null,
        other: process.env.CODEGRAPH ? execFileSync(bin('CODEGRAPH'), ['--version'], { env }).toString().trim() : null,
    },
};
const same = (row) => JSON.stringify([row.agent_cmd, row.tool_hint ?? null, row.versions.graph, row.versions.other]) === JSON.stringify([setup.agent_cmd, setup.tool_hint, setup.versions.graph, setup.versions.other]);
if (!before.every(same)) throw new Error(`${results} 의 행과 에이전트 명령, 덧붙인 문장, 도구의 판 가운데 다른 것이 있다. 결과 폴더를 새로 잡는다`);

// 신호를 받으면 돌던 세션만 죽인다. 남은 프로세스와 작업 폴더는 세션을 기다리던 쪽이 치우고 끝낸다
for (const signal of ['SIGINT', 'SIGTERM']) {
    process.on(signal, () => {
        stopping = true;
        if (running) killGroup(running);
    });
}

let [ran, skipped] = [0, 0];
for (const [at, task] of tasks.entries()) {
    for (let rep = 1; rep <= reps; rep++) {
        // 한 과제 안에서 비교군을 번갈아 돌리고, 차례는 과제와 반복마다 한 칸씩 민다. 시간에 따라 변하는 것(서비스 부하, 캐시)이 한 비교군에 몰리지 않게 한다
        const shift = (at + rep - 1) % arms.length;
        for (const arm of [...arms.slice(shift), ...arms.slice(0, shift)]) {
            if (done.has(key({ instance_id: task.instance_id, arm, rep }))) {
                skipped++;
                continue;
            }
            const row = await runOne(task, arm, rep);
            fs.appendFileSync(results, JSON.stringify(row) + '\n');
            ran++;
            const state = row.timed_out ? '한도 초과' : `끝남(${row.exit_code ?? row.signal})`;
            console.log(`${task.instance_id} ${arm} r${rep}: ${state}, ${row.total_cost_usd ?? '-'} USD, ${row.num_turns ?? '-'}턴, ${(row.wall_ms / 1000).toFixed(1)}초, 패치 ${row.patch_bytes}바이트`);
        }
    }
}
console.log(`돌린 세션 ${ran}, 건너뛴 세션 ${skipped}. 결과: ${results}`);
