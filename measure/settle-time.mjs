// 띄운 서버에서 파일을 고친 뒤 메서드 질의가 얼마 동안, 얼마나 느린지 잰다.
// 서버는 수정을 반영한 뒤에 호출을 뒤에서 다시 가려 둔다. 그동안의 질의는 그 자리에서 가려 답이 같고 느리다(docs/design.md 5절).
// 다른 파일이 읽는 줄이 그대로면 고친 파일만, 달라졌으면 그 파일을 거치는 파일까지 다시 가린다. 그래서 두 가지 수정을 잰다.
// 사용: node settle-time.mjs <galpi 실행 파일> <저장소 복사본> <색인 파일> <고칠 파일> <물을 이름@파일>
// 복사본의 파일 끝에 빈 함수 하나를 붙였다가 되돌린다. 한 번은 내보내지 않는 함수(본문만 고친 수정), 한 번은 내보내는 함수(다른 파일이 읽는 줄이 달라지는 수정)다.
// 그래프가 달라져야 새 그래프로 답한 때를 알 수 있다. 내려받은 원본에는 쓰지 않는다. 색인은 `galpi index` 로 미리 만들어 둔다.
import { spawn } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { readAnswer } from './answer.mjs';

// 느린 질의가 이만큼(ms) 안 나오면 다 가려 둔 것으로 본다.
const QUIET = 1000;
const CAP = 180_000;
const [bin, root, db, file, spec] = process.argv.slice(2);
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
const [name, at] = spec.split('@');
const ask = async () => {
    const started = performance.now();
    const answer = await request('tools/call', { name: 'find_symbol', arguments: { name, file: at, limit: 50 } });
    return [readAnswer(answer.result.content[0].text), performance.now() - started];
};
const middle = (times) => [...times].sort((a, b) => a - b)[Math.floor(times.length / 2)];
const ms = (n) => (n >= 100 ? n.toFixed(0) : n.toFixed(1));

await request('initialize', { protocolVersion: '2025-11-25', capabilities: {}, clientInfo: { name: 'measure', version: '0' } });
send({ method: 'notifications/initialized' });
while ((await ask())[0].busy) await new Promise((resolve) => setTimeout(resolve, 100));
// 가려 둔 것으로 답할 때의 시간. 이것의 네 배에 0.5ms 를 더한 것보다 오래 걸린 질의를 느린 것으로 센다.
const calm = [];
for (let i = 0; i < 30; i++) calm.push((await ask())[1]);
const usual = middle(calm);
const slow = usual * 4 + 0.5;

const target = path.join(root, file);
const original = fs.readFileSync(target, 'utf8');
console.log(`\n### ${path.basename(root)}: \`${file}\` 을 고친 뒤의 \`${name}\` 질의 (MCP, 시간은 ms)\n`);
console.log('| 수정 | 평소 질의 | 새 그래프로 답하기까지 | 느린 질의 수 | 가장 느린 질의 | 다시 빨라지기까지 |');
console.log('| --- | --- | --- | --- | --- | --- |');
try {
    const edits = [
        ['내보내지 않는 함수를 붙임', `${original}\nfunction settleProbe(): void {}\n`],
        ['되돌림', original],
        ['내보내는 함수를 붙임', `${original}\nexport function settleProbe(): void {}\n`],
        ['되돌림', original],
    ];
    for (const [label, content] of edits) {
        const before = (await ask())[0].revision;
        const saved = performance.now();
        fs.writeFileSync(target, content);
        let [reflected, count, worst, last] = [null, 0, 0, null];
        for (;;) {
            const [answer, took] = await ask();
            const now = performance.now() - saved;
            if (reflected === null && answer.revision !== before && !answer.busy) reflected = now;
            if (took > slow) [count, worst, last] = [count + 1, Math.max(worst, took), now];
            if (reflected !== null && now - (last ?? reflected) > QUIET) break;
            if (now > CAP) throw new Error(`${CAP / 1000}초 안에 끝나지 않음`);
        }
        console.log(`| ${label} | ${ms(usual)} | ${ms(reflected)} | ${count} | ${count ? ms(worst) : '-'} | ${count ? ms(last) : '-'} |`);
    }
} finally {
    fs.writeFileSync(target, original);
    server.stdin.end();
}
