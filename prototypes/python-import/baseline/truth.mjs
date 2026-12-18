// 정답 쪽: pyright 가 파일마다 실제로 이은 import 대상 파일을 낸다.
// 사용: node truth.mjs <저장소 폴더> <뿌리 json> <출력 jsonl>
// 프로젝트마다 pyright 를 한 번 돌린다. 프로젝트 폴더를 기준으로 삼고, 뿌리 json 의 나머지 뿌리를 추가 탐색 경로로 준다.
// pyright 설정 파일은 출력 폴더에 쓴다. 내려받은 저장소에는 아무것도 쓰지 않는다.
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

const root = fs.realpathSync(path.resolve(process.argv[2]));
const projects = JSON.parse(fs.readFileSync(process.argv[3], 'utf8'));
const outPath = path.resolve(process.argv[4]);
const work = path.join(path.dirname(outPath), 'pyright', path.basename(root));
fs.mkdirSync(work, { recursive: true });
const pyright = fileURLToPath(new URL('./node_modules/pyright/index.js', import.meta.url));
const abs = (rel) => path.join(root, rel);
const hidden = (rel) => rel.split('/').some((part) => part.startsWith('.') || part === 'node_modules' || part === '__pycache__');

const out = fs.createWriteStream(outPath);
let files = 0;
for (const [index, project] of projects.entries()) {
    if (project.files === 0) continue;
    const dir = abs(project.dir);
    const config = path.join(work, `${index}.json`);
    // include 와 exclude 는 설정 파일 기준 상대 경로만 받는다.
    const here = path.relative(work, dir);
    fs.writeFileSync(config, JSON.stringify({
        include: [here],
        exclude: [...project.nested.map((n) => path.relative(work, abs(n))), `${here}/**/node_modules`, `${here}/**/__pycache__`, `${here}/**/.*`],
        typeCheckingMode: 'off',
        executionEnvironments: [{ root: dir, extraPaths: [...project.roots.slice(1), ...project.other_roots].map(abs) }],
    }, null, 2));
    const log = path.join(work, `${index}.txt`);
    const fd = fs.openSync(log, 'w');
    // 진단이 있으면 종료 코드가 0 이 아니다. 여기서는 의존 관계 출력만 쓴다.
    spawnSync(process.execPath, ['--max-old-space-size=8192', pyright, '--dependencies', '--verbose', '--level', 'error', '-p', config], { stdio: ['ignore', fd, fd] });
    fs.closeSync(fd);

    // 출력 모양:  <파일 경로>\n Imports     N files\n    file:///...\n Imported by M files\n    file:///...
    let previous = '', file = null, collecting = false, targets = [];
    const flush = () => {
        if (!file) return;
        const rel = path.relative(root, file);
        // 이 프로젝트에 속한 .py 파일만 낸다. 안쪽 프로젝트의 파일은 그 프로젝트를 돌릴 때 낸다.
        const inside = (d) => d === '' ? !rel.startsWith('..') : rel.startsWith(d + '/');
        const mine = inside(project.dir) && rel.endsWith('.py') && !hidden(rel) && !project.nested.some(inside);
        if (mine) {
            const inRepo = targets.map((t) => path.relative(root, t)).filter((t) => !t.startsWith('..') && !hidden(t) && /\.pyi?$/.test(t));
            out.write(JSON.stringify({ file: rel, targets: [...new Set(inRepo)].sort() }) + '\n');
            files++;
        }
        file = null;
    };
    for await (const line of readline.createInterface({ input: fs.createReadStream(log) })) {
        if (line.startsWith(' Imports ')) {
            flush();
            file = path.resolve(work, previous);
            targets = [];
            collecting = true;
        } else if (line.startsWith(' Imported by ')) {
            collecting = false;
        } else if (collecting && line.startsWith('    file://')) {
            targets.push(fileURLToPath(line.trim()));
        } else if (!line.startsWith(' ')) {
            collecting = false;
        }
        previous = line;
    }
    flush();
}
await new Promise((done) => out.end(done));
console.error(`${path.basename(root)}: pyright 가 본 파일 ${files}개`);
