// 띄운 서버에 MCP 로 물어, 파일을 저장한 때부터 새 그래프로 답이 올 때까지 걸리는 시간을 잰다.
// docs/design.md 5절의 끝점을 에이전트가 보는 자리에서 잰 것이다: 변경 알림, 알림 모으기, 반영, 질의가 모두 든다.
// 사용: node served.mjs <galpi 실행 파일> <저장소 복사본> <색인 파일> <고칠 파일> <그 파일이 내보내는 이름>
// 복사본의 파일을 고쳤다가 되돌린다. 내려받은 원본에는 쓰지 않는다.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { readAnswer } from './answer.mjs';

const ROUNDS = 10;
// WAIT=500 이면 서버가 준비된 뒤 그만큼(ms) 기다렸다가 처음 고친다. 0 이면 준비된 직후라, 서버가 규칙을 엮는 시간과 첫 수정이 겹친다.
const WAIT = +(process.env.WAIT ?? 0);
const [bin, root, db, file, name] = process.argv.slice(2);
if (root.split(path.sep).includes('.corpus')) throw new Error('내려받은 원본은 고치지 않는다. 복사본을 준다');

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
const ask = async () => {
    const answer = await request('tools/call', { name: 'find_symbol', arguments: { name, file, limit: 1 } });
    return readAnswer(answer.result.content[0].text);
};
const ms = (n) => n.toFixed(1);
const middle = (times) => [...times].sort((a, b) => a - b)[Math.floor(times.length / 2)];

await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'measure', version: '0' } });
send({ method: 'notifications/initialized' });
const started = performance.now();
let answer = await ask();
while (answer.busy) {
    await new Promise((resolve) => setTimeout(resolve, 50));
    answer = await ask();
}
const ready = performance.now() - started;
if (!answer.found) throw new Error(`${file} 에 ${name} 정의가 없음`);

const target = path.join(root, file);
const original = fs.readFileSync(target, 'utf8');
const renamed = original.replace(new RegExp(`(export (?:abstract )?(?:class|function|const|interface|type|enum) ${name})\\b`), '$1__renamed');
if (renamed === original) throw new Error('이름을 바꿀 선언을 찾지 못함');

await new Promise((resolve) => setTimeout(resolve, WAIT));
const times = { 수정: [], 되돌리기: [] };
const asking = [];
try {
    for (let round = 0; round < ROUNDS; round++) {
        for (const [label, content, defined] of [['수정', renamed, false], ['되돌리기', original, true]]) {
            const before = answer.revision;
            const saved = performance.now();
            fs.writeFileSync(target, content);
            // 그래프 시점이 바뀌고 답이 고친 내용과 맞을 때까지 묻는다. 연결을 다시 맞추는 일은 같은 커밋에 들어 있다.
            do {
                const asked = performance.now();
                answer = await ask();
                asking.push(performance.now() - asked);
            } while (answer.revision === before || answer.found !== defined || answer.busy);
            times[label].push(performance.now() - saved);
        }
    }
} finally {
    fs.writeFileSync(target, original);
    server.stdin.end();
}

console.log(`\n### ${path.basename(root)}: 띄운 서버에서 파일 저장부터 새 답까지 (MCP, ${ROUNDS}번씩, 시간은 ms)\n`);
console.log('| 수정 | 파일 | 처음 색인이 끝나 답하기까지 | 수정 중앙값 | 최댓값 | 되돌리기 중앙값 | 최댓값 | 질의 한 번 중앙값 |');
console.log('| --- | --- | --- | --- | --- | --- | --- | --- |');
console.log(`| 내보내기 \`${name}\` 의 이름을 바꿈 | \`${file}\` | ${ms(ready)} | ${ms(middle(times.수정))} | ${ms(Math.max(...times.수정))} | ${ms(middle(times.되돌리기))} | ${ms(Math.max(...times.되돌리기))} | ${ms(middle(asking))} |`);
// SAMPLES=1 이면 낱개 값도 적는다. 있는 색인으로 띄운 서버의 첫 수정이 뒤의 것보다 느린지 볼 때 쓴다.
if (process.env.SAMPLES) console.log(`\n- 낱개 값(ms): 수정 ${times.수정.map(ms).join(', ')} / 되돌리기 ${times.되돌리기.map(ms).join(', ')}`);
