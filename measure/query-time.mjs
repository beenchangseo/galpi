// 띄운 서버에 정의 몇 개를 다섯 번씩 물어 질의 한 번의 시간을 잰다. 저장소에는 쓰지 않는다.
// 사용: node query-time.mjs <galpi 실행 파일> <저장소> <색인 파일> <이름[@파일]...>
// 같은 이름이 여러 파일에 있으면 @ 뒤에 저장소 기준 경로를 붙여 하나를 고른다. 고르지 않으면 몇 파일까지는 파일마다 나눈 답이, 그보다 많으면 정의 목록만 온다.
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
// 처음 점검이 끝날 때까지 기다린다.
while (readAnswer(await ask(specs[0])).busy) await new Promise((resolve) => setTimeout(resolve, 100));
console.log('| 정의 | 중앙값 (ms) | 최댓값 (ms) | 응답 크기 (바이트) |\n| --- | --- | --- | --- |');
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
    const shown = several ? `${spec} (정의 목록)` : parts ? `${spec} (파일 ${parts}개의 답)` : spec;
    console.log(`| ${shown} | ${times[2].toFixed(1)} | ${times[4].toFixed(1)} | ${Buffer.byteLength(answer)} |`);
}
server.kill();
