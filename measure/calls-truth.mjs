// 정답 쪽: TypeScript 컴파일러가 호출마다 부르는 이름을 어느 선언으로 풀었는지 낸다(docs/design.md 2절 "호출 연결"의 측정).
// 사용: node calls-truth.mjs <저장소 폴더> <결과 jsonl>
//   한 줄이 호출하는 곳 하나다: 파일, 줄, 이름, 이름만으로 불렀는지(x), JSX 로만 쓴 자리인지(j), 컴파일러가 푼 선언들(d).
//   선언은 [파일, 이름, 줄, 종류, 함수나 클래스의 정의인가, 선언의 첫 줄, 끝 줄, 파일 맨 바깥의 변수인가] 이고 저장소 안의 것만 적는다.
//   경로는 저장소 폴더 기준이다. 뒤의 셋은 others-compare.mjs 가 다른 도구의 정의와 맞춰 볼 때 쓴다.
// 호출로 세는 것은 엔진의 규칙 파일과 같다: f(), a.f(), new F(), new a.F(), f`..`, a.f`..`, <F />.
// 부른 이름이 나눠 담은 이름(const { f } = x)이면 그 이름이 꺼낸 속성의 선언도 적는다. 나눠 담은 자리만으로는 어느 함수를 불렀는지 가릴 수 없다.
// 속성을 이름만 적어 채운 객체({ f })의 속성이면 그 이름의 선언도 적는다. 둘 다 선언이 가리키는 값이 문법으로 정해지는 자리다.
// 한 파일이 설정 파일(프로젝트) 여럿에 들면
//   - 이름만으로 부른 호출은 모든 프로젝트의 답을 모은다. import 가 프로젝트에 따라 풀리기도 하고 안 풀리기도 해서다.
//   - 대상을 거쳐 부른 호출은 경로 순으로 첫 프로젝트의 답을 쓴다. 타입 검사가 필요해 프로젝트마다 하면 오래 걸린다.
//     첫 프로젝트가 선언을 찾지 못한 자리만 다음 프로젝트에서 다시 본다. import 를 풀지 못하는 설정이 먼저 걸린 파일이 통째로 빠지지 않게 하려는 것이다.
// LOOSE=1 이면 모듈 해석 방식을 bundler 로 바꿔 컴파일한다. 보조 측정에만 쓴다.
//   node16 방식은 확장자 없는 상대 import 를 오류로 보고 풀지 않는다. 엔진은 파일이 있으면 잇는다(docs/decisions.md D13).
//   그렇게 이은 import 를 거친 호출이 맞는지는 이 설정의 답으로만 가릴 수 있다.
// 저장소의 코드는 읽기만 하고 실행하지 않는다.
import fs from 'node:fs';
import path from 'node:path';
import { createRequire } from 'node:module';

// 컴파일러는 시제품 1 이 import 정답을 만들 때 쓴 판을 그대로 쓴다.
const ts = createRequire(new URL('../prototypes/import-resolve/baseline/package.json', import.meta.url))('typescript');

const root = fs.realpathSync(path.resolve(process.argv[2]));
const outPath = path.resolve(process.argv[3]);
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

// 줄은 엔진처럼 줄바꿈 문자(\n)만 센다. 컴파일러는 홀로 있는 \r 과 U+2028 도 줄로 세어, 그런 글자가 든 파일에서 번호가 밀린다.
const breaks = new WeakMap();
function lineAt(sf, pos) {
    let at = breaks.get(sf);
    if (!at) {
        at = [];
        for (let i = sf.text.indexOf('\n'); i !== -1; i = sf.text.indexOf('\n', i + 1)) at.push(i);
        breaks.set(sf, at);
    }
    let lo = 0;
    let hi = at.length;
    while (lo < hi) {
        const mid = (lo + hi) >> 1;
        if (at[mid] < pos) lo = mid + 1;
        else hi = mid;
    }
    return lo + 1;
}

const isFunction = (n) => !!n && (ts.isArrowFunction(n) || ts.isFunctionExpression(n) || ts.isClassExpression(n));
// 함수나 클래스의 정의인가. 변수나 속성은 함수나 클래스를 바로 담았을 때만 정의로 본다.
function defines(d) {
    if (ts.isFunctionDeclaration(d) || ts.isMethodDeclaration(d) || ts.isMethodSignature(d) || ts.isClassDeclaration(d)) return true;
    if (ts.isFunctionExpression(d) || ts.isClassExpression(d)) return true;
    if (ts.isVariableDeclaration(d) || ts.isPropertyAssignment(d) || ts.isPropertyDeclaration(d)) return isFunction(d.initializer);
    // a.b = function () {} 꼴(JavaScript)
    if (ts.isBinaryExpression(d)) return isFunction(d.right);
    return false;
}

// 파일 → "줄\t이름\t이름만으로 불렀나" → [표시, 선언 번호...]. 표시는 RESOLVED 와 OUTSIDE 를 더한 값이다.
// 큰 저장소에서는 호출하는 곳이 수백만이라 객체를 쌓지 않고 번호만 쌓는다.
const sites = new Map();
const RESOLVED = 1; // 컴파일러가 선언을 찾았다
const OUTSIDE = 2; // 저장소 밖의 선언이 있다
const JSX = 4; // <F /> 로 썼다
const CALLED = 8; // f(), new F(), f`..` 로 불렀다
const declIds = new Map();
const decls = [];
const typed = new Set(); // 대상을 거친 호출을 이미 본 파일
const note = (site, fields) => {
    const decl = fields.join('\t');
    if (!declIds.has(decl)) {
        declIds.set(decl, decls.length);
        decls.push(decl);
    }
    const id = declIds.get(decl);
    if (!site.includes(id, 1)) site.push(id);
};
// 파일 맨 바깥의 변수거나 export default 식인가. 함수를 바로 담지 않았으면 "값을 담은 변수"다.
const holds = (d) => (ts.isVariableDeclaration(d) && ts.isSourceFile(d.parent?.parent?.parent ?? d)) || ts.isExportAssignment(d);
// wrap(F), a(b)(F) 꼴에서 인자로 넘긴 이름들.
const wrapped = (e) => (ts.isCallExpression(e) ? [...wrapped(e.expression), ...e.arguments.flatMap((a) => (ts.isIdentifier(a) ? [a] : wrapped(a)))] : []);
let projects = 0;
const host = { ...ts.sys, onUnRecoverableConfigFileDiagnostic: () => {} };
for (const cfg of findConfigs(root).sort()) {
    const parsed = ts.getParsedCommandLineOfConfigFile(cfg, undefined, host);
    if (!parsed || parsed.fileNames.length === 0) continue;
    if (process.env.LOOSE) Object.assign(parsed.options, { moduleResolution: ts.ModuleResolutionKind.Bundler, module: ts.ModuleKind.ESNext });
    const program = ts.createProgram({ rootNames: parsed.fileNames, options: parsed.options, projectReferences: parsed.projectReferences });
    const checker = program.getTypeChecker();
    let used = false;
    for (const sf of program.getSourceFiles()) {
        if (sf.isDeclarationFile || !inRepo(sf.fileName) || !/\.[cm]?[jt]sx?$/.test(sf.fileName)) continue;
        used = true;
        const file = rel(sf.fileName);
        const members = !typed.has(file);
        typed.add(file);
        if (!sites.has(file)) sites.set(file, new Map());
        const here = sites.get(file);
        const lineOf = (node) => lineAt(sf, node.getStart(sf));

        // export default wrap(F), const A = wrap(F), const A = F 는 감싸거나 다시 이름 붙인 값이라 정의가 아니다.
        // 다른 도구는 이런 호출을 F 로 잇기도 해서, F 의 선언도 같이 적어 둔다. F 가 또 그런 값이면 따라간다.
        const behind = (site, d, depth) => {
            const through = ts.isExportAssignment(d) ? d.expression : holds(d) && !defines(d) ? d.initializer : undefined;
            if (!through || depth > 4) return;
            for (const inner of ts.isIdentifier(through) ? [through] : wrapped(through)) {
                let target = checker.getSymbolAtLocation(inner);
                if (target && target.flags & ts.SymbolFlags.Alias) target = checker.getAliasedSymbol(target);
                for (const w of target?.declarations ?? []) {
                    const at = w.getSourceFile();
                    if (!inRepo(at.fileName)) continue;
                    const name = ts.getNameOfDeclaration(w);
                    note(site, [rel(at.fileName), name?.getText(at) ?? '', lineAt(at, (name ?? w).getStart(at)), ts.SyntaxKind[w.kind], 0, lineAt(at, w.getStart(at)), lineAt(at, w.getEnd()), 1]);
                    behind(site, w, depth + 1);
                }
            }
        };
        // 속성을 이름만 적어 채웠으면({ f }) 그 속성의 선언은 정의가 아니다. 그 이름의 선언도 같이 적는다.
        const filled = (d) => {
            if (!ts.isShorthandPropertyAssignment(d)) return [];
            let value = checker.getShorthandAssignmentValueSymbol(d);
            if (value && value.flags & ts.SymbolFlags.Alias) value = checker.getAliasedSymbol(value);
            return value?.declarations ?? [];
        };
        // 나눠 담은 이름(const { f } = x)의 선언은 나눠 담은 자리고 정의가 아니다. 그 이름이 꺼낸 속성의 선언도 같이 적는다.
        const taken = (d) => {
            if (!ts.isBindingElement(d) || !ts.isObjectBindingPattern(d.parent) || d.dotDotDotToken) return [];
            const key = d.propertyName ?? d.name;
            if (!ts.isIdentifier(key)) return [];
            return (checker.getTypeAtLocation(d.parent).getProperty(key.text)?.declarations ?? []).flatMap((p) => [p, ...filled(p)]);
        };
        const add = (name, at, lexical, jsx = false) => {
            const key = `${lineOf(at)}\t${name.text}\t${lexical ? 1 : 0}`;
            // 대상을 거친 호출은 앞 프로젝트가 선언을 찾지 못한 자리만 다시 본다.
            if (!lexical && !members && (here.get(key)?.[0] ?? RESOLVED) & RESOLVED) return;
            if (!here.has(key)) here.set(key, [0]);
            const site = here.get(key);
            site[0] |= jsx ? JSX : CALLED;
            let symbol = checker.getSymbolAtLocation(name);
            if (symbol && symbol.flags & ts.SymbolFlags.Alias) symbol = checker.getAliasedSymbol(symbol);
            const declared = symbol?.declarations ?? [];
            for (const d of [...declared, ...declared.flatMap(filled), ...declared.flatMap(taken)]) {
                site[0] |= RESOLVED;
                const from = d.getSourceFile();
                if (!inRepo(from.fileName)) {
                    site[0] |= OUTSIDE;
                    continue;
                }
                const named = ts.getNameOfDeclaration(d);
                const line = lineAt(from, (named ?? d).getStart(from));
                note(site, [rel(from.fileName), named?.getText(from) ?? '', line, ts.SyntaxKind[d.kind], defines(d) ? 1 : 0, lineAt(from, d.getStart(from)), lineAt(from, d.getEnd()), holds(d) ? 1 : 0]);
                behind(site, d, 0);
            }
        };
        // 부르는 식이 이름 하나거나 a.b 꼴일 때만 센다. 줄은 엔진이 적는 줄과 맞춘다: new a.B() 는 a 의 줄, 나머지는 이름의 줄.
        const callee = (e, isNew) => {
            if (ts.isIdentifier(e)) {
                if (isNew || e.text !== 'require') add(e, e, true);
            } else if (ts.isPropertyAccessExpression(e) && ts.isIdentifier(e.name)) add(e.name, isNew ? e : e.name, false);
        };
        const visit = (node) => {
            if (ts.isCallExpression(node)) callee(node.expression, false);
            else if (ts.isNewExpression(node)) callee(node.expression, true);
            else if (ts.isTaggedTemplateExpression(node)) callee(node.tag, false);
            else if ((ts.isJsxOpeningElement(node) || ts.isJsxSelfClosingElement(node)) && ts.isIdentifier(node.tagName) && /^[A-Z]/.test(node.tagName.text)) {
                add(node.tagName, node.tagName, true, true);
            }
            ts.forEachChild(node, visit);
        };
        visit(sf);
    }
    if (used) projects++;
}

const out = fs.createWriteStream(outPath);
let rows = 0;
for (const [file, here] of [...sites].sort(([a], [b]) => (a < b ? -1 : 1))) {
    for (const [key, site] of here) {
        const [line, name, lexical] = key.split('\t');
        const found = site.slice(1).map((id) => {
            const [from, named, at, kind, isDefinition, first, last, top] = decls[id].split('\t');
            return [from, named || null, Number(at), kind, isDefinition === '1', Number(first), Number(last), Number(top)];
        });
        const row = { f: file, l: Number(line), n: name, x: Number(lexical), j: site[0] & JSX && !(site[0] & CALLED) ? 1 : 0, r: !!(site[0] & RESOLVED), o: !!(site[0] & OUTSIDE), d: found };
        if (!out.write(JSON.stringify(row) + '\n')) await new Promise((drained) => out.once('drain', drained));
        rows++;
    }
}
await new Promise((done) => out.end(done));
console.error(`${path.basename(root)}: 프로젝트 ${projects}개, 파일 ${sites.size}개, 호출하는 곳 ${rows}개 (typescript ${ts.version})`);
