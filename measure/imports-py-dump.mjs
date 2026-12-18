// 엔진이 Python import 를 이은 파일을 시제품(prototypes/python-import)의 대조 도구가 읽는 꼴로 낸다.
// 사용: node imports-py-dump.mjs <색인 sqlite> <결과 jsonl>
//   그 대조 도구(compare.mjs)는 pyright 가 파일마다 이은 import 대상 파일과 견준다(docs/prototype-python.md).
//   엔진은 프로젝트별 뿌리만 쓰므로 basic 과 scoped 에 같은 값을 적는다.
import fs from 'node:fs';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';

const [dbPath, outPath] = process.argv.slice(2);
const db = new DatabaseSync(dbPath, { readOnly: true });
// 호출이나 타입 이름을 따라가려고 엔진이 덧붙인 줄(m.f 를 가져온 것으로 적은 줄)은 import 문이 아니다. 부르는 이름에 점이 있고 통째로 가져온 것이 아닌 줄이다.
const rows = db.prepare(`
    SELECT f.path AS file, i.spec, i.name, t.path AS target, i.other, d.path AS def, i.def_name
      FROM import i JOIN file f ON f.id = i.file LEFT JOIN file t ON t.id = i.target LEFT JOIN file d ON d.id = i.def_file
     WHERE f.path LIKE '%.py' AND NOT (instr(i.local, '.') > 0 AND i.name <> '*')
     ORDER BY f.path`).all();
const files = new Map(db.prepare("SELECT path FROM file WHERE path LIKE '%.py' ORDER BY path").all().map((r) => [r.path, { targets: new Set(), star: new Set(), unresolved: new Set(), imports: 0 }]));
for (const r of rows) {
    const here = files.get(r.file);
    here.imports++;
    // 색인하지 않는 파일(.pyi)도 이은 것이다. 이름 공유 패키지(폴더)는 파일이 아니라 뺀다.
    const target = r.target ?? (r.other && /\.pyi?$/.test(r.other) ? r.other : null);
    if (target) here.targets.add(target);
    else if (!r.other && !r.spec.startsWith('.')) here.unresolved.add(r.spec);
    // from 패키지 import 이름 에서 이름이 하위 모듈이면 그 모듈도 이은 것이다.
    if (r.def && r.def_name === '*' && r.name !== '*' && r.name !== '') here.targets.add(r.def);
    if (r.name === '*' && target && path.basename(target).startsWith('__init__.')) here.star.add(path.dirname(target));
}
const out = fs.createWriteStream(outPath);
for (const [file, here] of files) {
    const targets = [...here.targets].sort();
    out.write(JSON.stringify({ file, project: '', broken: false, basic: targets, scoped: targets, ambiguous: [], star_dirs: [...here.star], unresolved: [...here.unresolved], local_unresolved: [], by_path: 0, imports: here.imports }) + '\n');
}
out.end();
