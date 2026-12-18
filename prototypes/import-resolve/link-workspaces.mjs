// 저장소 안 워크스페이스 패키지를 node_modules 에 링크한다.
// 패키지 관리자가 설치할 때 만드는 링크 가운데 저장소 안 패키지 것만 만든다. 바깥 패키지는 받지 않고 설치 스크립트도 돌리지 않는다.
// 사용: node link-workspaces.mjs <저장소 폴더>
// ponytail: package.json 의 workspaces 에서 "폴더/*" 꼴만 다룬다. pnpm-workspace.yaml 이나 다른 꼴의 저장소를 넣을 때 넓힌다.
import fs from 'node:fs';
import path from 'node:path';

const root = path.resolve(process.argv[2]);
const field = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')).workspaces ?? [];
let made = 0;
for (const pattern of Array.isArray(field) ? field : (field.packages ?? [])) {
    if (!/^[^*]+\/\*$/.test(pattern)) throw new Error(`다루지 않는 workspaces 꼴: ${pattern}`);
    const base = path.join(root, pattern.slice(0, -2));
    for (const entry of fs.readdirSync(base, { withFileTypes: true })) {
        const manifest = path.join(base, entry.name, 'package.json');
        if (!entry.isDirectory() || !fs.existsSync(manifest)) continue;
        const { name } = JSON.parse(fs.readFileSync(manifest, 'utf8'));
        if (!name) continue;
        const link = path.join(root, 'node_modules', name);
        if (fs.existsSync(link)) continue;
        fs.mkdirSync(path.dirname(link), { recursive: true });
        fs.symlinkSync(path.relative(path.dirname(link), path.join(base, entry.name)), link);
        made++;
    }
}
console.error(`${path.basename(root)}: 워크스페이스 링크 ${made}개`);
