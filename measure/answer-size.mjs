// 저장소 복사본 하나에서 이름마다 답의 크기를 잰다: 답의 바이트, 줄 번호까지 나온 호출 자리 수, 자리마다 바이트, 응답 시간.
// galpi 는 기본 인자와 snippets: false 로, CodeGraph 는 codegraph_explore 와 codegraph_callers(limit 60)로 묻는다.
// 사용: GALPI=<실행 파일> [CODEGRAPH=<실행 파일>] node answer-size.mjs <저장소 복사본> <이름[@파일]>...
//   CODEGRAPH 를 주지 않으면 galpi 만 잰다. CodeGraph 의 색인(.codegraph/)은 복사본에 미리 만들어 둔다. 여기서는 만들지 않는다.
// 복사본에는 galpi 의 색인(.galpi/)이 생기거나 갱신된다. 내려받은 원본(.corpus/)에는 돌리지 않는다.
// 도구의 홈 폴더는 임시 폴더에 따로 두고 사용 통계 전송은 끈다(measure/perf.mjs 와 같다).
// galpi 를 다 잰 뒤에 CodeGraph 를 띄운다. CodeGraph 가 복사본 안에 쓰는 파일(.codegraph/)을 galpi 서버가 수정으로 알아채 답에 "갱신 중" 줄을 붙이기 때문이다.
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
    console.error('사용: GALPI=<실행 파일> [CODEGRAPH=<실행 파일>] node answer-size.mjs <저장소 복사본> <이름[@파일]>...');
    process.exit(2);
}
const repo = fs.realpathSync(given);
if ([given, repo].some((dir) => path.resolve(dir).split(path.sep).includes('.corpus'))) throw new Error('내려받은 원본에는 돌리지 않는다. 복사본을 준다');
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
        const timer = setTimeout(() => (waiting.delete(id), reject(new Error(`${cmd}: ${method} 에 ${CAP_MS / 1000}초 안에 답이 없음`))), CAP_MS);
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

// CodeGraph 가 띄운 데몬. serve 는 클라이언트가 끊겨도 데몬을 5분 동안 남긴다
const daemon = () => {
    try {
        const pid = JSON.parse(fs.readFileSync(path.join(repo, '.codegraph/daemon.pid'), 'utf8')).pid;
        return process.kill(pid, 0) && pid;
    } catch {
        return null;
    }
};
// CodeGraph 의 답에서 줄 번호까지 나온 자리를 센다. 한 줄에 줄 번호를 여럿 적기도 하고(`a.ts:147, 248`), import 한 줄과 시험 파일의 줄도 자리로 센다
const codegraphSites = (text) => text.split('\n').filter((line) => line.startsWith('- ')).reduce((sum, line) => sum + (/:\s?`?(\d+(?:, \d+)*)/.exec(line)?.[1].split(', ').length ?? 0), 0);
const galpiSites = (text) => readAnswer(text).returned;

// 이름마다 질문들을 하고 표의 줄을 모은다. usable 은 크기를 잴 만한 답인지다
const rows = new Map(specs.map((spec) => [spec, []]));
const measure = async (ask, questions, sites, usable = () => true) => {
    for (const spec of specs) {
        const [name, file] = spec.split('@');
        for (const [label, tool, input] of questions(name, file ? { file } : {})) {
            // 첫 답은 데우는 요청이다. 크기는 그 답으로 재고 시간은 그 뒤의 ASKS 번으로 잰다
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
    console.log('| 이름 | 질문 | 답 (바이트) | 호출 자리 | 자리마다 (바이트) | 중앙값 (ms) |\n| --- | --- | --- | --- | --- | --- |');
    for (const lines of rows.values()) console.log(lines.join('\n'));
} finally {
    for (const server of servers) server.kill();
    // 이 스크립트가 띄우기 전부터 있던 데몬은 건드리지 않는다
    const pid = daemon();
    if (pid && pid !== before) process.kill(pid, 'SIGTERM');
    fs.rmSync(home, { recursive: true, force: true });
}
