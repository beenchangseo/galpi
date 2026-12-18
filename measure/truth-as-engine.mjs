// 정답을 엔진의 답(galpi calls 의 출력) 꼴로 옮긴다. 채점기(calls-compare.mjs)가 정답 자신을 잘못된 연결 0, 빠진 연결 0 으로 채점하는지 볼 때 쓴다.
// 사용: node truth-as-engine.mjs <정답 jsonl> <결과 jsonl>
//   <폴더>/<이름>.truth.jsonl 을 <폴더>/<이름>.calls.jsonl 로 옮긴 뒤 node calls-compare.mjs <폴더> <이름> 을 돌린다.
// 정답 연결(정의이거나 맨 바깥의 변수인 선언)을 빠짐없이 확정한 엔진을 흉내 낸다. 그 선언들이 그 파일의 정의다.
import fs from 'node:fs';

const [truthPath, outPath] = process.argv.slice(2);
const files = new Map(); // 파일 → { symbols: 이름과 줄 범위 → [이름, 첫 줄, 끝 줄], calls: [줄, 이름, 이름만으로 불렀나, 이어진 정의들] }
const at = (file) => files.get(file) ?? files.set(file, { symbols: new Map(), calls: [] }).get(file);
for (const line of fs.readFileSync(truthPath, 'utf8').split('\n')) {
    if (!line) continue;
    const t = JSON.parse(line);
    const to = t.d.filter((d) => d[4] || d[7]).map((d) => [d[0], d[1], d[5], d[6]]);
    for (const [file, name, first, last] of to) at(file).symbols.set(`${name}\t${first}\t${last}`, [name, first, last]);
    at(t.f).calls.push([t.l, t.n, !!t.x, to]);
}
const rows = [...files].sort(([a], [b]) => (a < b ? -1 : 1)).map(([file, f]) => JSON.stringify({ file, symbols: [...f.symbols.values()], calls: f.calls }));
fs.writeFileSync(outPath, rows.join('\n') + '\n');
console.error(`${outPath}: 파일 ${rows.length}개`);
