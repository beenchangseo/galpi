// 엔진의 호출 연결을 TypeScript 컴파일러의 답과 대조해 표와 어긋난 사례를 낸다(docs/design.md 2절 "호출 연결"의 측정).
// 사용: node calls-compare.mjs <폴더> <이름>...
//   읽는 것: <이름>.truth.jsonl(calls-truth.mjs 가 낸 정답), <이름>.calls.jsonl(galpi calls 가 낸 엔진의 답)
//           <이름>.files.jsonl 이 있으면 정답 쪽이 읽은 파일은 그 목록에서 까닭(why)이 빈 줄이다(Go). 없으면 정답에 줄이 있는 파일이다.
//   쓰는 것: <이름>.calls.diff.txt
// 호출하는 곳은 파일, 줄, 이름, 이름만으로 불렀는지로 가린다. 두 쪽이 모두 읽은 파일만 견준다.
// 정답 연결은 컴파일러가 부르는 이름을 엔진이 색인한 파일 안의 정의로 푼 것이다.
// 정의는 함수, 클래스, 그리고 파일 맨 바깥의 변수다. 변수가 함수를 감싸거나 다시 이름 붙인 것이면 그 함수로 이어도 같다고 본다.
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';

const [dir, ...names] = process.argv.slice(2);
const lines = (name, kind) => readline.createInterface({ input: fs.createReadStream(path.join(dir, `${name}.${kind}.jsonl`)), crlfDelay: Infinity });
const pct = (n, d) => (d ? ((100 * n) / d).toFixed(2) + '%' : '-');
const row = (cells) => `| ${cells.join(' | ')} |`;
const print = (title, head, rows) => console.log(`\n### ${title}\n\n${row(head)}\n${row(head.map(() => '---'))}\n${rows.map(row).join('\n')}`);
const median = (sorted) => (sorted.length ? sorted[Math.floor((sorted.length - 1) / 2)] : '-');

async function compare(name) {
    // 엔진: 파일 → 이름 → 정의의 줄 범위들, 호출하는 곳 → 확정으로 이어진 정의들
    const symbols = new Map();
    const perName = new Map();
    const calls = new Map();
    for await (const line of lines(name, 'calls')) {
        const file = JSON.parse(line);
        const byName = new Map();
        for (const [symbol, first, last] of file.symbols) {
            if (!byName.has(symbol)) byName.set(symbol, []);
            byName.get(symbol).push([first, last]);
            perName.set(symbol, (perName.get(symbol) ?? 0) + 1);
        }
        symbols.set(file.file, byName);
        for (const [at, called, lexical, to] of file.calls) calls.set(`${file.file}\t${at}\t${called}\t${lexical ? 1 : 0}`, to);
    }
    const defined = ([file, symbol, at]) => symbols.get(file)?.get(symbol)?.some(([first, last]) => first <= at && at <= last);

    const group = () => ({ same: 0, otherDefinition: 0, otherFile: 0, missing: 0, extra: 0, neither: 0, missingWhy: {}, extraWhy: {} });
    const s = {
        tsFiles: 0, engineFiles: symbols.size, both: 0,
        // 확정한 연결을 이름만으로 부른 호출과 대상을 거쳐 부른 호출로 나눠 센다.
        lexical: group(), member: group(),
        // 대상을 거쳐 불렀고 확정하지 않은 호출의 후보 목록
        memberListed: 0, memberNoCandidate: 0, memberUnread: 0, candidateCounts: [],
    };
    const count = (bag, key) => (bag[key] = (bag[key] ?? 0) + 1);
    const diffs = [];
    const seenFiles = new Set();
    const seenSites = new Set();
    const saw = (file) => {
        if (seenFiles.has(file)) return;
        seenFiles.add(file);
        s.tsFiles++;
        if (symbols.has(file)) s.both++;
    };
    // 호출이 하나도 없는 파일은 정답에 줄이 없다. 읽은 파일의 목록이 있으면 그런 파일도 센다.
    if (fs.existsSync(path.join(dir, `${name}.files.jsonl`))) {
        for await (const line of lines(name, 'files')) {
            const read = JSON.parse(line);
            if (read.why === '') saw(read.file);
        }
    }
    for await (const line of lines(name, 'truth')) {
        const t = JSON.parse(line);
        saw(t.f);
        if (!symbols.has(t.f)) continue;
        const key = `${t.f}\t${t.l}\t${t.n}\t${t.x}`;
        seenSites.add(key);
        // 엔진이 색인한 파일 안의 함수나 클래스 정의, 파일 맨 바깥의 변수(와 그 변수가 감싼 함수)만 정답 연결이다.
        const truths = t.d.filter(([file, , , , isDefinition, , , top]) => (isDefinition || top) && symbols.has(file));
        const show = () => `ts=${t.d.map((d) => `${d[0]}:${d[2]}:${d[1]}(${d[3]})`).join('|') || (t.r ? 'outside' : 'unresolved')}`;
        const to = calls.get(key) ?? [];
        const g = t.x ? s.lexical : s.member;
        const label = t.x ? '' : 'member ';
        if (to.length && truths.length) {
            // 확정한 정의마다 그 줄 범위 안에 정답의 선언이 있어야 같다. 여럿으로 확정해 하나라도 정답에 없으면 어긋난 것이다.
            // export default 뒤에 이름 없이 적은 값은 컴파일러 쪽에 이름이 없다. 엔진은 default 라고 부른다.
            const hit = to.every(([file, symbol, first, last]) => truths.some((d) => d[0] === file && (d[1] ?? 'default') === symbol && (first == null || (first <= d[2] && d[2] <= last))));
            const verdict = hit ? 'same' : to.some(([file]) => truths.some((d) => d[0] === file)) ? 'otherDefinition' : 'otherFile';
            g[verdict]++;
            if (!hit) diffs.push(`${label}${verdict}\t${key}\tengine=${to.map((x) => `${x[0]}:${x[2] ?? ''}:${x[1]}`).join('|')}\t${show()}`);
        } else if (to.length) {
            g.extra++;
            // 정답이 왜 없는가: 컴파일러가 못 풂, 저장소 밖, 정의가 아님(매개변수, 속성 등), 엔진이 색인하지 않는 파일
            const why = !t.r ? 'unresolved' : !t.d.length ? 'outside' : t.d.some((d) => symbols.has(d[0])) ? `value:${t.d[0][3]}` : 'unindexed';
            count(g.extraWhy, why);
            diffs.push(`${label}extra ${why}\t${key}\tengine=${to.map((x) => `${x[0]}:${x[2] ?? ''}:${x[1]}`).join('|')}\t${show()}`);
        } else if (!truths.length) g.neither++;
        else if (t.x) {
            g.missing++;
            // 엔진이 왜 못 이었나: 호출을 남기지 않음, 정의로 읽지 않은 선언, 그 밖(import 를 못 따라감 등)
            const why = !calls.has(key) ? 'call not kept' : !truths.some(defined) ? `not a definition:${truths[0][3]}` : truths.some((d) => d[0] === t.f) ? 'same file' : 'other file';
            count(g.missingWhy, why);
            diffs.push(`missing ${why}\t${key}\t${show()}`);
        } else {
            // 대상을 거쳐 불렀고 확정하지 않았다. 미확정으로 답한다. 후보 목록에 정답이 있는지 본다.
            g.missing++;
            if (!calls.has(key)) {
                s.memberUnread++;
                diffs.push(`member unread\t${key}\t${show()}`);
            } else if (truths.some(defined)) {
                s.memberListed++;
                s.candidateCounts.push(perName.get(t.n));
            } else {
                s.memberNoCandidate++;
                diffs.push(`member no candidate\t${key}\t${show()}`);
            }
        }
    }
    // 엔진만 호출로 읽은 자리에서 확정한 것. 정답 쪽에 그 자리가 없어 맞는지 가릴 수 없다.
    s.unseen = 0;
    for (const [key, to] of calls) {
        if (!to.length || seenSites.has(key) || !seenFiles.has(key.slice(0, key.indexOf('\t')))) continue;
        s.unseen++;
        diffs.push(`engine only\t${key}\tengine=${to.map((x) => `${x[0]}:${x[2] ?? ''}:${x[1]}`).join('|')}`);
    }
    s.candidateCounts.sort((a, b) => a - b);
    fs.writeFileSync(path.join(dir, `${name}.calls.diff.txt`), diffs.sort().join('\n') + '\n');
    return s;
}

const results = [];
for (const name of names) results.push([name, await compare(name)]);
const why = (bag) => Object.entries(bag).sort((a, b) => b[1] - a[1]).map(([k, v]) => `${k} ${v}`).join(', ') || '-';

print('파일', ['저장소', '정답 쪽이 읽은 파일', '엔진이 색인한 파일', '둘 다'], results.map(([name, s]) => [name, s.tsFiles, s.engineFiles, s.both]));
// 잘못된 연결 = 확정한 연결 가운데 정답과 다르거나 정답이 없는 것. 빠진 연결 = 정답 연결 가운데 확정하지 못한 것.
// 정답이 풀지 못한 자리(unresolved)는 정답으로 옳고 그름을 가릴 수 없다. 그것을 뺀 비율을 따로 낸다.
// Python 의 정답(pyright)은 설치하지 않은 패키지나 꾸밈을 거친 클래스에서 풀지 못하는 자리가 많다.
const confirmed = (kind) => results.map(([name, s]) => {
    const g = s[kind];
    const wrong = g.otherDefinition + g.otherFile;
    const judged = g.extra - (g.extraWhy.unresolved ?? 0);
    return [name, g.same + wrong + g.missing, g.same, g.otherDefinition, g.otherFile, g.missing, g.extra,
        pct(wrong + g.extra, g.same + wrong + g.extra), pct(g.missing, g.same + wrong + g.missing), pct(wrong + judged, g.same + wrong + judged), ...(kind === 'lexical' ? [s.unseen] : [])];
});
const head = ['저장소', '정답 연결', '같음', '같은 파일의 다른 정의', '다른 파일', '빠짐', '정답에 없는 확정', '잘못된 연결', '빠진 연결', '정답이 풀지 못한 자리를 빼면'];
print('이름만으로 부른 호출', [...head, '정답 쪽에 없는 자리의 확정'], confirmed('lexical'));
print('이름만으로 부른 호출: 어긋난 까닭', ['저장소', '빠짐', '정답에 없는 확정'], results.map(([name, s]) => [name, why(s.lexical.missingWhy), why(s.lexical.extraWhy)]));
// 대상을 거친 호출의 빠짐은 확정하지 않고 미확정으로 답한 것이다.
print('대상을 거쳐 부른 호출: 확정한 것', head, confirmed('member'));
print('대상을 거쳐 부른 호출: 정답에 없는 확정의 까닭', ['저장소', '정답에 없는 확정'], results.map(([name, s]) => [name, why(s.member.extraWhy)]));
print('대상을 거쳐 부른 호출: 미확정으로 답한 것의 후보',
    ['저장소', '미확정으로 답한 정답 연결', '후보에 정답이 있음', '후보에 정답이 없음', '엔진이 호출로 읽지 않음', '후보에 정답이 있는 비율', '후보 수 중앙값', '후보 수 90%'],
    results.map(([name, s]) => [name, s.member.missing, s.memberListed, s.memberNoCandidate, s.memberUnread, pct(s.memberListed, s.member.missing),
        median(s.candidateCounts), s.candidateCounts.length ? s.candidateCounts[Math.floor(s.candidateCounts.length * 0.9)] : '-']));
