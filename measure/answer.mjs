// 질의 도구의 답(글)에서 측정 스크립트들이 보는 것을 읽는다. 답의 형식은 src/query.rs 의 render 가 정한다.
export const readAnswer = (text) => {
    const lines = text.split('\n');
    const head = /^worktree .* @ (\S+)$/.exec(lines[0] ?? '');
    const busy = Boolean(lines[1]?.startsWith('refreshing: '));
    const at = busy ? 2 : 1;
    const body = lines.slice(lines[at]?.startsWith('analysis: ') ? at + 1 : at);
    // 같은 이름이 몇 파일에만 있으면 파일마다 한 갈래씩 답한다. 갈래마다 정의 줄, 소스, 수 줄, 호출하는 곳이 온다. 한 파일의 답은 그 갈래 하나와 같은 꼴이다
    const parts = +(/^".*" is defined in (\d+) files$/.exec(body[0] ?? '')?.[1] ?? 0);
    const totals = [...text.matchAll(/^callers: (\d+) confirmed, (\d+) unconfirmed$/gm)];
    // 정의 줄(<파일>:<첫 줄>-<끝 줄> <종류> <이름>)의 범위를 더한 것이 소스 전체의 줄 수다. 답에 실린 소스 줄은 한도만큼뿐이다
    // 소스 줄(<줄>| )과 호출하는 곳(들여 쓴 줄)은 내용이 정의 줄의 꼴이어도 정의 줄이 아니다
    let sourceLines = 0;
    let spans = 0;
    let full = null;
    for (const line of totals.length ? body : []) {
        const summary = /^(?!\d+\| )\S.*: \d+ definitions named .+ \((\d+) source lines\)$/.exec(line);
        if (summary) full = +summary[1];
        const span = /^(?!\d+\| )\S.*:(\d+)-(\d+) \S+ \S+$/.exec(line);
        if (span) spans += span[2] - span[1] + 1;
        if (line.startsWith('callers: ')) {
            sourceLines += full ?? spans;
            spans = 0;
            full = null;
        }
    }
    return {
        revision: head?.[1] ?? null,
        busy,
        // 정의를 찾아 소스와 호출하는 곳을 준 답인가. 한 파일의 답이거나 파일마다 나눠 준 답이다
        found: totals.length > 0,
        // 파일마다 나눠 준 답이면 그 파일 수, 아니면 0
        parts,
        // 정의 목록만 주고 파일을 고르게 한 답인가
        several: lines.some((line) => /^".*" is defined in \d+ files; /.test(line)),
        // 확정은 갈래마다 제 정의의 것이라 더한다. 미확정은 이름에 딸린 것이라 갈래마다 같은 수가 되풀이되므로 한 번만 센다
        total: totals.length ? totals.reduce((sum, part) => sum + +part[1], 0) + +totals[0][2] : null,
        returned: lines.filter((line) => /^  (?:\d+ |call )/.test(line)).length,
        sourceLines,
    };
};
