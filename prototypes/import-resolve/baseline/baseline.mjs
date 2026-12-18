// 정답 쪽: TypeScript 컴파일러가 설정 파일(프로젝트)마다 실제로 푼 import 결과를 한 줄씩 낸다.
// 사용: node baseline.mjs <저장소 폴더> <연결 jsonl> <소속 jsonl>
//   연결: 프로젝트, 파일, import 문자열, 풀린 파일.  소속: 프로젝트와 그 프로젝트가 컴파일한 코드 파일(import 가 없는 파일 포함).
// 경로는 모두 저장소 폴더 기준 상대 경로로 낸다. 저장소 밖이거나 node_modules 안이면 target 은 null 이다.
import fs from 'node:fs';
import path from 'node:path';
import ts from 'typescript';

const root = fs.realpathSync(path.resolve(process.argv[2]));
const outPath = path.resolve(process.argv[3]);
const filesPath = path.resolve(process.argv[4]);
const rel = (p) => path.relative(root, p);
const inRepo = (p) => p.startsWith(root + '/') && !p.includes('/node_modules/');

function findConfigs(dir, acc = []) {
    for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
        if (e.isDirectory()) {
            if (e.name !== 'node_modules' && e.name !== '.git') findConfigs(path.join(dir, e.name), acc);
        } else if (/^tsconfig(\..+)?\.json$/.test(e.name)) acc.push(path.join(dir, e.name));
    }
    return acc;
}

const out = fs.createWriteStream(outPath);
const filesOut = fs.createWriteStream(filesPath);
const host = { ...ts.sys, onUnRecoverableConfigFileDiagnostic: () => {} };
let projects = 0, rows = 0;
for (const cfg of findConfigs(root).sort()) {
    const parsed = ts.getParsedCommandLineOfConfigFile(cfg, undefined, host);
    if (!parsed || parsed.fileNames.length === 0) continue;
    const program = ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options, projectReferences: parsed.projectReferences });
    let used = false;
    for (const sf of program.getSourceFiles()) {
        if (sf.isDeclarationFile || !inRepo(sf.fileName) || !/\.[cm]?[jt]sx?$/.test(sf.fileName)) continue;
        filesOut.write(JSON.stringify({ project: rel(cfg), file: rel(sf.fileName) }) + '\n');
        const seen = new Set();
        // sf.imports 는 컴파일러가 이 파일에서 모은 import, export from, import(), require() 의 문자열이다.
        for (const lit of sf.imports ?? []) {
            if (lit.pos < 0 || seen.has(lit.text)) continue; // pos < 0 은 컴파일러가 끼워 넣은 것(tslib, jsx 런타임)
            seen.add(lit.text);
            const r = program.getResolvedModuleFromModuleSpecifier(lit, sf)?.resolvedModule;
            const target = r && inRepo(r.resolvedFileName) ? rel(r.resolvedFileName) : null;
            out.write(JSON.stringify({ project: rel(cfg), file: rel(sf.fileName), spec: lit.text, target }) + '\n');
            rows++;
            used = true;
        }
    }
    if (used) projects++;
}
await new Promise((done) => out.end(done));
await new Promise((done) => filesOut.end(done));
console.error(`${path.basename(root)}: 프로젝트 ${projects}개, import ${rows}건 (typescript ${ts.version})`);
