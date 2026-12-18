// 공개 비교 실험(docs/experiment.md)의 보고서. 실행기(run.mjs)의 결과와 통과 판정을 읽어 비교군별 값과 과제별 비율을 내고,
// "말할 수 있는 범위"의 조건으로 쓸 수 있는 문구와 쓸 수 없는 문구를 가린다.
// 사용: node report.mjs <results.jsonl> <판정 파일>      장치만 점검할 때는 node report.mjs --check
//   판정 파일은 { "<비교군>-r<반복>": ["통과한 instance_id", ...] } 이다. 실행기가 쓴 predictions/<비교군>-r<반복>.jsonl 을
//   SWE-bench 공식 하네스로 채점하고, 통과한 과제를 운영자가 옮겨 적는다.
// 값을 내는 법:
//   통과율은 통과한 세션 / 돌린 세션, 통과 건당 비용은 그 비교군의 모든 세션 비용의 합 / 통과한 세션 수다.
//   시간은 실행기가 잰 세션 시간이다. 색인을 만든 시간은 거기 들지 않고 따로 적는다.
//   과제별 비율은 과제마다 반복한 값을 하나로 줄인 뒤 과제마다 (뒤 비교군 / 앞 비교군)을 낸 것이고, 표에는 그 가운데 값을 적는다.
//   줄이는 방법(가운데 값, 평균)은 문서가 정하지 않았다. 둘 다 내고, 문구는 두 방법에서 모두 조건을 채울 때만 쓸 수 있다고 한다.
//   "과제 사이 변동을 넘는다"는 과제별 비율의 가운데 값이 놓이는 95% 구간이 통째로 1 의 한쪽에 있다는 뜻으로 읽었다. 문서가 정한 계산은 아니다.
//   과제가 16개에 못 미치거나 세 번씩 돌리지 않은 비교군으로는 문구를 가리지 않는다(문서의 "표본").
//   galpi 를 다른 비교군과 견주는 문구(3, 4)는 기본 한도의 비교군 하나로만 가린다. 한도를 결과를 보고 고르지 않으려는 것이다.
// 문구는 조건을 채웠을 때만 적는다. 문서의 표에서 쓰지 않는다고 한 문구는 어떤 결과에서도 적지 않는다.
// 가짜 에이전트(stub-agent.mjs)의 행이 하나라도 있으면 문구를 가리지 않는다.
import assert from 'node:assert/strict';
import fs from 'node:fs';

const PASS_SAME = 0.05; // 같다고 보는 통과율 차이
const BETTER = 0.2; // 낫다고 말하는 개선이자 결론으로 쓰는 비율
const WORSE = 0.1; // 그때 다른 하나에 허용하는 악화
const MIN_TASKS = 16;
const MIN_REPS = 3;
const SLACK = 1e-9; // 0.55 - 0.5 가 0.05 보다 크게 나오는 계산 오차를 받아 준다
const SMALLER = '응답 한도를 줄이면 비용이 준다';
const RAISED = '시험한 구성에서 그래프 도구가 비용을 늘렸다';
// 기본 한도의 비교군. 엔진의 기본 한도(src/query.rs 의 DEFAULT_LIMIT)와 같은 줄 수여야 한다
const SHIPPED = 'graph-60';
const CHEAPER = { other: '시험한 구성에서 galpi 를 붙인 쪽이 CodeGraph 를 붙인 쪽보다 비용이 낮았다', none: '시험한 구성에서 galpi 를 붙인 쪽이 그래프 도구 없는 쪽보다 비용이 낮았다' };

const sum = (values) => values.reduce((total, value) => total + value, 0);
const mean = (values) => (values.length ? sum(values) / values.length : null);
const median = (values) => {
    const sorted = [...values].sort((a, b) => a - b);
    const half = sorted.length >> 1;
    return sorted.length === 0 ? null : sorted.length % 2 ? sorted[half] : (sorted[half - 1] + sorted[half]) / 2;
};
const REDUCERS = { '가운데 값': median, 평균: mean };
// 값이 없으면 채우지 못한 것이다. null 은 견줄 때 0 으로 읽히므로 따로 막는다
const atMost = (value, bound) => value !== null && value <= bound + SLACK;
const atLeast = (value, bound) => value !== null && value >= bound - SLACK;

// 작은 것부터 세운 값들의 가운데 값이 놓이는 95% 구간. 순서 통계량으로 잡고 이항 분포로 세므로 분포를 가정하지 않는다.
// 값이 5개 이하면 95% 구간이 없다
const interval = (sorted) => {
    let cut = 0;
    for (let term = 0.5 ** sorted.length, below = term; below <= 0.025; below += term) {
        cut++;
        term *= (sorted.length - cut + 1) / cut;
    }
    return cut ? [sorted[cut - 1], sorted[sorted.length - cut]] : null;
};

const limitOf = (arm) => /^graph-(\d+)$/.exec(arm)?.[1];
const show = (value, digits) => (value === null ? '-' : value.toFixed(digits));

// 보고서의 글과, 쓸 수 있다고 가린 문구들("문구 | 앞 비교군 | 뒤 비교군")
const report = (rows, verdicts) => {
    // 한도 없는 비교군을 앞에, 한도가 큰 것부터 세운다. 짝의 앞이 기준이 된다
    const arms = [...new Set(rows.map((row) => row.arm))].sort((a, b) => (limitOf(b) ?? Infinity) - (limitOf(a) ?? Infinity) || a.localeCompare(b));
    const of = (arm) => rows.filter((row) => row.arm === arm);
    const stats = Object.fromEntries(arms.map((arm) => {
        const passed = of(arm).map((row) => verdicts[`${arm}-r${row.rep}`]?.includes(row.instance_id) ?? null);
        const costs = of(arm).map((row) => row.total_cost_usd);
        const [judged, priced, pass] = [!passed.includes(null), !costs.includes(null), passed.filter(Boolean).length];
        return [arm, {
            runs: of(arm).length,
            tasks: new Set(of(arm).map((row) => row.instance_id)).size,
            reps: new Set(of(arm).map((row) => row.rep)).size,
            design: of(arm).map((row) => `${row.instance_id} ${row.rep}`).sort().join('\n'),
            priced,
            pass: judged ? pass : null,
            rate: judged ? pass / of(arm).length : null,
            perPass: judged && priced && pass ? sum(costs) / pass : null,
            turns: median(of(arm).map((row) => row.num_turns).filter((turns) => turns !== null)),
            time: median(of(arm).map((row) => row.wall_ms)),
            prep: median(of(arm).map((row) => row.prep_ms)),
        }];
    }));

    // 과제마다 반복한 값을 하나로 줄인다. 값이 빠진 세션이 있는 과제는 뺀다
    const perTask = (arm, field, reduce) => {
        const whole = [...Map.groupBy(of(arm), (row) => row.instance_id)].filter(([, runs]) => runs.every((row) => row[field] !== null));
        return new Map(whole.map(([task, runs]) => [task, reduce(runs.map((row) => row[field]))]));
    };
    // 과제별 비율(뒤 / 앞)을 작은 것부터
    const ratios = (from, to, field, reduce) => {
        const [base, other] = [perTask(from, field, reduce), perTask(to, field, reduce)];
        return [...base].filter(([task, value]) => value > 0 && other.has(task)).map(([task, value]) => other.get(task) / value).sort((a, b) => a - b);
    };
    const compare = (from, to, reduce) => {
        const cost = ratios(from, to, 'total_cost_usd', reduce);
        return { tasks: cost.length, cost: median(cost), between: interval(cost), time: median(ratios(from, to, 'wall_ms', reduce)) };
    };

    const stubs = rows.filter((row) => row.stub).length;
    const text = ['# 비교 실험 보고', '', `세션 ${rows.length}개, 과제 ${new Set(rows.map((row) => row.instance_id)).size}개. 비용은 USD, 시간은 초다.`];
    if (stubs) text.push('', `가짜 에이전트의 행이 ${stubs}개 있다. 아래 값은 지어낸 것이다.`);
    text.push('', '## 비교군별', '', '| 비교군 | 세션 | 통과 | 통과율 | 통과 건당 비용 | 턴 (가운데 값) | 시간 (가운데 값) | 색인 시간 (가운데 값) |', '| --- | --- | --- | --- | --- | --- | --- | --- |');
    for (const [arm, s] of Object.entries(stats)) {
        const rate = s.rate === null ? '-' : `${(s.rate * 100).toFixed(1)}%`;
        text.push(`| ${arm} | ${s.runs} | ${s.pass ?? '-'} | ${rate} | ${show(s.perPass, 4)} | ${s.turns ?? '-'} | ${show(s.time / 1000, 1)} | ${show(s.prep / 1000, 1)} |`);
    }
    text.push('', '## 과제별 비율 (뒤 / 앞)', '', '| 앞 | 뒤 | 반복을 줄이는 방법 | 과제 | 비용 비율 (가운데 값) | 그 95% 구간 | 시간 비율 (가운데 값) |', '| --- | --- | --- | --- | --- | --- | --- |');
    for (const [at, from] of arms.entries()) {
        for (const to of arms.slice(at + 1)) {
            for (const [how, reduce] of Object.entries(REDUCERS)) {
                const pair = compare(from, to, reduce);
                const between = pair.between ? `${pair.between[0].toFixed(2)} ~ ${pair.between[1].toFixed(2)}` : '-';
                text.push(`| ${from} | ${to} | ${how} | ${pair.tasks} | ${show(pair.cost, 2)} | ${between} | ${show(pair.time, 2)} |`);
            }
        }
    }

    text.push('', '## 문구', '');
    const claims = [];
    const setups = new Set(rows.map((row) => JSON.stringify([row.agent_cmd, row.versions, row.tool_hint ?? null])));
    const blocked = [
        stubs && '가짜 에이전트의 행이 있다',
        setups.size > 1 && '에이전트 명령, 덧붙인 문장, 도구의 판 가운데 다른 행이 섞여 있다',
        new Set(rows.map((row) => `${row.instance_id} ${row.arm} ${row.rep}`)).size !== rows.length && '같은 과제, 비교군, 반복의 행이 둘 이상 있다',
    ].filter(Boolean);
    if (blocked.length) {
        text.push(`문구를 판정하지 않는다: ${blocked.join(', ')}.`);
        return { text: text.join('\n') + '\n', claims };
    }

    // 두 비교군으로 문구를 가릴 수 없는 이유들
    const unfit = (from, to) => {
        const [a, b] = [stats[from], stats[to]];
        if (!a || !b) return ['비교군이 결과에 없음'];
        return [
            a.design !== b.design && '두 비교군이 돌린 과제와 반복이 다름',
            [a, b].some((s) => s.runs !== s.tasks * s.reps || s.tasks < MIN_TASKS || s.reps < MIN_REPS) && `과제 ${MIN_TASKS}개 이상을 ${MIN_REPS}번씩 돌린 표본이 아님`,
            !(a.priced && b.priced) && '비용을 읽지 못한 세션이 있음',
            (a.rate === null || b.rate === null) && '통과 판정이 없는 세션이 있음',
        ].filter(Boolean);
    };
    // conditions 는 줄이는 방법 하나에서 조건마다 채웠는지를 낸다. 두 방법에서 모두 채워야 문구를 적는다
    const judge = (label, sentence, from, to, conditions) => {
        const reasons = unfit(from, to);
        if (reasons.length) return text.push(`- ${label}: 판정하지 않음. ${reasons.join(', ')}`);
        const unmet = {};
        for (const [how, reduce] of Object.entries(REDUCERS)) {
            for (const [name, met] of Object.entries(conditions(reduce))) if (!met) (unmet[name] ??= []).push(how);
        }
        const failed = new Set(Object.values(unmet).flat()).size;
        const listed = Object.entries(unmet).map(([name, hows]) => `${name}(${hows.join(', ')})`).join(', ');
        if (!failed) {
            claims.push(`${sentence} | ${from} | ${to}`);
            text.push(`- ${label}: 쓸 수 있음. "${sentence}"`);
        } else if (failed < Object.keys(REDUCERS).length) {
            text.push(`- ${label}: 판정 보류. 반복을 줄이는 방법에 따라 갈린다. 못 채운 조건: ${listed}`);
        } else {
            text.push(`- ${label}: 쓸 수 없음. 못 채운 조건: ${listed}`);
        }
    };

    // 뒤 비교군이 앞 비교군보다 싸다고 말하는 조건. "낫다"와 "결론"의 조건을 함께 건다
    const cheaper = (from, to) => (reduce) => {
        const pair = compare(from, to, reduce);
        return {
            '통과율이 5%p 넘게 떨어지지 않음': stats[to].rate >= stats[from].rate - PASS_SAME - SLACK,
            '과제별 비용 비율이 20% 이상 낮음': atMost(pair.cost, 1 - BETTER),
            '시간 악화가 10% 이내': atMost(pair.time, 1 + WORSE),
            '과제 사이 변동을 넘음': pair.between !== null && pair.between[1] < 1,
        };
    };
    const limited = arms.filter(limitOf);
    if (limited.length < 2) text.push('- 문구 1: 판정하지 않음. 한도가 다른 비교군이 둘 이상 있어야 함');
    for (const [at, big] of limited.entries()) {
        for (const small of limited.slice(at + 1)) {
            judge(`문구 1 (한도 ${limitOf(big)}줄에서 ${limitOf(small)}줄로)`, SMALLER, big, small, cheaper(big, small));
        }
    }
    judge('문구 2 (none 과 other)', RAISED, 'none', 'other', (reduce) => {
        const pair = compare('none', 'other', reduce);
        return {
            '통과 건당 비용이 높음': stats.none.perPass !== null && stats.other.perPass !== null && stats.other.perPass > stats.none.perPass,
            '통과율이 5%p 넘게 좋지 않음': stats.other.rate - stats.none.rate <= PASS_SAME + SLACK,
            '과제별 비용 비율이 20% 이상 높음': atLeast(pair.cost, 1 + BETTER),
            '과제 사이 변동을 넘음': pair.between !== null && pair.between[0] > 1,
        };
    });
    for (const [at, from] of ['other', 'none'].entries()) judge(`문구 ${at + 3} (${from} 과 ${SHIPPED})`, CHEAPER[from], from, SHIPPED, cheaper(from, SHIPPED));
    if (claims.length) {
        const [command, versions, hint] = JSON.parse([...setups][0]);
        const tools = Object.entries(versions ?? {}).filter(([, version]) => version).map(([tool, version]) => `${tool} ${version}`).join(', ');
        text.push('', `문구에 붙일 것: 도구의 판(${tools}), 에이전트 명령(\`${command}\`), ${hint ? `도구를 붙인 비교군에 덧붙인 문장(\`${hint}\`), ` : ''}저장소(${[...new Set(rows.map((row) => row.repo))].join(', ')}). 도구의 이름과 모델은 결과 파일에 없다. 운영자가 적는다.`);
    }
    return { text: text.join('\n') + '\n', claims };
};

const check = () => {
    assert.deepEqual(interval([...Array(16).keys()]), [3, 12]);
    assert.deepEqual(interval([1, 2, 3, 4, 5, 6]), [1, 6]);
    assert.equal(interval([1, 2, 3, 4, 5]), null);

    // 비교군마다 cost, time, fail 이 (과제 번호, 반복)을 받아 그 세션의 값을 정한다. edit 은 만든 행들을 고친다
    const texts = [];
    const fake = (arms, { tasks = 16, reps = 3, edit = () => {} } = {}) => {
        const [rows, verdicts] = [[], {}];
        for (const [arm, { cost = () => 1, time = () => 100, fail = () => false }] of Object.entries(arms)) {
            for (let task = 0; task < tasks; task++) {
                for (let rep = 1; rep <= reps; rep++) {
                    rows.push({ instance_id: `t-${task}`, repo: 'owner/repo', arm, rep, total_cost_usd: cost(task, rep), num_turns: 5, wall_ms: time(task, rep), prep_ms: 10, agent_cmd: 'agent', versions: { graph: '1', other: '2' } });
                    (verdicts[`${arm}-r${rep}`] ??= []).push(...(fail(task, rep) ? [] : [`t-${task}`]));
                }
            }
        }
        edit(rows, verdicts);
        const made = report(rows, verdicts);
        texts.push(made.text);
        return made;
    };
    const limits = (small) => ({ 'graph-1000': {}, 'graph-20': small });
    const refused = (made, why) => {
        assert.deepEqual(made.claims, [], why);
        assert.ok(made.text.includes(why), `${why}\n${made.text}`);
    };

    const steady = fake({ 'graph-1000': {}, 'graph-60': { cost: () => 0.9 }, 'graph-20': { cost: () => 0.5 } });
    assert.deepEqual(steady.claims, [`${SMALLER} | graph-1000 | graph-20`, `${SMALLER} | graph-60 | graph-20`]);
    assert.ok(steady.text.includes('- 문구 1 (한도 1000줄에서 60줄로): 쓸 수 없음. 못 채운 조건: 과제별 비용 비율이 20% 이상 낮음(가운데 값, 평균)'), steady.text);
    assert.ok(steady.text.includes('문구에 붙일 것: 도구의 판(graph 1, other 2), 에이전트 명령(`agent`), 저장소(owner/repo)'), steady.text);

    refused(fake(limits({ cost: (task) => (task < 10 ? 0.5 : 1.5) })), '못 채운 조건: 과제 사이 변동을 넘음(가운데 값, 평균)');
    refused(fake(limits({ cost: () => 0.5, fail: (task) => task < 2 })), '못 채운 조건: 통과율이 5%p 넘게 떨어지지 않음(가운데 값, 평균)');
    refused(fake(limits({ cost: () => 0.5, time: () => 120 })), '못 채운 조건: 시간 악화가 10% 이내(가운데 값, 평균)');
    refused(fake(limits({ cost: (task, rep) => (rep === 3 ? 2.6 : 0.5) })), '판정 보류. 반복을 줄이는 방법에 따라 갈린다. 못 채운 조건: 과제별 비용 비율이 20% 이상 낮음(평균)');
    refused(fake(limits({ cost: () => 0.5 }), { tasks: 15 }), '판정하지 않음. 과제 16개 이상을 3번씩 돌린 표본이 아님');
    refused(fake(limits({ cost: () => 0.5 }), { reps: 2 }), '판정하지 않음. 과제 16개 이상을 3번씩 돌린 표본이 아님');
    refused(fake(limits({ cost: () => 0.5 }), { edit: (rows) => rows.pop() }), '판정하지 않음. 두 비교군이 돌린 과제와 반복이 다름');
    refused(fake(limits({ cost: () => 0.5 }), { edit: (rows) => (rows[0].total_cost_usd = null) }), '비용을 읽지 못한 세션이 있음');
    refused(fake({ 'graph-1000': { cost: () => 0 }, 'graph-20': { cost: () => 0 } }), '쓸 수 없음. 못 채운 조건: 과제별 비용 비율이 20% 이상 낮음(가운데 값, 평균)');
    refused(fake(limits({ cost: () => 0.5 }), { edit: (rows, verdicts) => delete verdicts['graph-20-r2'] }), '통과 판정이 없는 세션이 있음');
    refused(fake(limits({ cost: () => 0.5 }), { edit: (rows) => (rows[0].stub = true) }), '문구를 판정하지 않는다: 가짜 에이전트의 행이 있다.');
    refused(fake(limits({ cost: () => 0.5 }), { edit: (rows) => (rows[0].versions = { graph: '9', other: '2' }) }), '문구를 판정하지 않는다: 에이전트 명령, 덧붙인 문장, 도구의 판 가운데 다른 행이 섞여 있다.');
    refused(fake(limits({ cost: () => 0.5 }), { edit: (rows) => (rows[0].tool_hint = 'Use the tool.') }), '문구를 판정하지 않는다: 에이전트 명령, 덧붙인 문장, 도구의 판 가운데 다른 행이 섞여 있다.');
    refused(fake(limits({ cost: () => 0.5 }), { edit: (rows) => rows.push(rows[0]) }), '문구를 판정하지 않는다: 같은 과제, 비교군, 반복의 행이 둘 이상 있다.');

    assert.deepEqual(fake({ none: {}, other: { cost: () => 1.5 } }).claims, [`${RAISED} | none | other`]);
    refused(fake({ none: { fail: (task) => task < 2 }, other: { cost: () => 1.5 } }), '못 채운 조건: 통과율이 5%p 넘게 좋지 않음(가운데 값, 평균)');
    refused(fake({ none: {}, other: { cost: () => 1.1 } }), '못 채운 조건: 과제별 비용 비율이 20% 이상 높음(가운데 값, 평균)');
    refused(fake({ none: {}, other: { cost: (task) => (task < 10 ? 1.5 : 0.7) } }), '쓸 수 없음. 못 채운 조건: 과제 사이 변동을 넘음(가운데 값, 평균)');
    refused(fake({ none: {}, other: { cost: () => 0.5 } }), '못 채운 조건: 통과 건당 비용이 높음(가운데 값, 평균)');
    refused(fake({ none: {}, 'graph-20': { cost: () => 1.5 } }), '- 문구 2 (none 과 other): 판정하지 않음. 비교군이 결과에 없음');

    assert.deepEqual(fake({ other: {}, 'graph-60': { cost: () => 0.5 } }).claims, [`${CHEAPER.other} | other | graph-60`]);
    assert.deepEqual(fake({ none: {}, 'graph-60': { cost: () => 0.5 } }).claims, [`${CHEAPER.none} | none | graph-60`]);
    refused(fake({ other: {}, 'graph-60': { cost: () => 0.9 } }), '- 문구 3 (other 과 graph-60): 쓸 수 없음. 못 채운 조건: 과제별 비용 비율이 20% 이상 낮음(가운데 값, 평균)');
    refused(fake({ none: {}, 'graph-60': { cost: () => 0.5, fail: (task) => task < 2 } }), '- 문구 4 (none 과 graph-60): 쓸 수 없음. 못 채운 조건: 통과율이 5%p 넘게 떨어지지 않음(가운데 값, 평균)');
    // 기본 한도가 아닌 비교군이 싸도 이 문구는 쓰지 않는다
    refused(fake({ other: {}, 'graph-20': { cost: () => 0.5 } }), '- 문구 3 (other 과 graph-60): 판정하지 않음. 비교군이 결과에 없음');

    // 문구는 쓸 수 있다고 가린 줄에만 나오고, 문서가 쓰지 않는다고 한 문구는 어디에도 없다
    for (const line of texts.join('').split('\n')) {
        assert.ok(!line.includes('그래프 도구는 비용을 늘린다'), line);
        if ([SMALLER, RAISED, ...Object.values(CHEAPER)].some((sentence) => line.includes(sentence))) assert.match(line, /^- 문구 \d .*: 쓸 수 있음\. "/);
    }
    console.log(`check ok: 자료 ${texts.length}벌`);
};

if (process.argv[2] === '--check') {
    check();
} else {
    const [resultsFile, verdictsFile] = process.argv.slice(2);
    if (!resultsFile || !verdictsFile) {
        console.error('사용: node report.mjs <results.jsonl> <판정 파일>      장치만 점검할 때는 node report.mjs --check');
        process.exit(2);
    }
    const rows = fs.readFileSync(resultsFile, 'utf8').split('\n').filter(Boolean).map((line) => JSON.parse(line));
    process.stdout.write(report(rows, JSON.parse(fs.readFileSync(verdictsFile, 'utf8'))).text);
}
