// 실험 실행기(run.mjs)를 돈을 쓰지 않고 돌려 보는 가짜 에이전트. 모델을 부르지 않는다.
// 사용: node stub-agent.mjs <MCP 설정 파일> <과제 글 파일>     실행기가 하듯이 작업 폴더에서 돌린다
//   STUB_PATCH=<패치 파일> 을 주면 작업 폴더에 그 패치를 적용한다. 주지 않으면 아무것도 고치지 않는다.
//   STUB_SLEEP_MS=<ms> 는 끝내기 전에 쉬는 시간이다(기본 50). 실행기의 시간 한도를 볼 때 늘린다.
// MCP 설정에 적힌 서버를 에이전트가 하듯이 띄워 도구 목록을 받고, 서버마다 한 줄씩 적는다. 실행기가 쓴 설정으로 서버가 뜨는지는 이 줄로 본다.
// 마지막 줄은 Claude Code 의 --output-format json 결과와 같은 꼴이다. 값은 지어낸 것이고, 그 표시로 "stub": true 를 단다.
import { execFileSync, spawn } from 'node:child_process';
import fs from 'node:fs';
import readline from 'node:readline';

const CAP_MS = 30_000;
const [configFile, promptFile] = process.argv.slice(2);
if (!configFile || !promptFile) {
    console.error('사용: node stub-agent.mjs <MCP 설정 파일> <과제 글 파일>');
    process.exit(2);
}
const started = performance.now();
const prompt = fs.readFileSync(promptFile, 'utf8').trim();
if (!prompt) throw new Error(`과제 글이 비었다: ${promptFile}`);
// 실행기가 과제 글 끝에 무엇을 붙였는지 볼 수 있게 마지막 줄을 적는다
console.log(JSON.stringify({ stub: true, prompt_end: prompt.split('\n').at(-1) }));

const listTools = async (name, { command, args = [], env = {} }) => {
    const server = spawn(command, args, { env: { ...process.env, ...env }, stdio: ['pipe', 'pipe', 'inherit'] });
    const exited = new Promise((resolve) => server.on('close', resolve));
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
        const timer = setTimeout(() => reject(new Error(`${name}: ${method} 에 ${CAP_MS / 1000}초 안에 답이 없음`)), CAP_MS);
        server.on('error', reject);
        waiting.set(id, (message) => (clearTimeout(timer), resolve(message)));
        send({ id, method, params });
    });
    try {
        const hello = await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'stub-agent', version: '0' } });
        send({ method: 'notifications/initialized' });
        const listed = await request('tools/list', {});
        console.log(JSON.stringify({ stub: true, server: name, instructions: hello.result.instructions ?? null, tools: listed.result.tools }));
        server.stdin.end();
        await exited;
    } finally {
        server.kill();
    }
};

for (const [name, server] of Object.entries(JSON.parse(fs.readFileSync(configFile, 'utf8')).mcpServers)) await listTools(name, server);
if (process.env.STUB_PATCH) execFileSync('git', ['apply', process.env.STUB_PATCH], { stdio: ['ignore', 'inherit', 'inherit'] });
await new Promise((resolve) => setTimeout(resolve, +(process.env.STUB_SLEEP_MS ?? 50)));
console.log(JSON.stringify({
    type: 'result',
    stub: true,
    is_error: false,
    total_cost_usd: 0.01,
    num_turns: 1,
    duration_ms: Math.round(performance.now() - started),
    usage: { input_tokens: 0, output_tokens: 0 },
}));
