// Reads what the measurement scripts look at in the query tool's answer (text). The answer format is set by render in src/query.rs.
export const readAnswer = (text) => {
    const lines = text.split('\n');
    const head = /^worktree .* @ (\S+)$/.exec(lines[0] ?? '');
    const busy = Boolean(lines[1]?.startsWith('refreshing: '));
    const at = busy ? 2 : 1;
    const body = lines.slice(at).filter((line, index) => index > 1 || !/^(?:analysis: |also a property )/.test(line));
    // If the same name is in only a few files, the answer has one section per file. Each section has definition lines, source, count lines and call sites. A one-file answer has the shape of one such section
    const parts = +(/^".*" is defined in (\d+) files$/.exec(body[0] ?? '')?.[1] ?? 0);
    const totals = [...text.matchAll(/^callers: (\d+) confirmed, (\d+) unconfirmed(?:; (\d+) through a wrapper)?(?:; .+)?$/gm)];
    // The sum of the ranges in definition lines (<file>:<first>-<last> <kind> <name>) is the full source line count. The answer carries source lines only up to the limit
    // Source lines (<line>| ) and call sites (indented lines) are not definition lines even if their content looks like one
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
    // Lines under `other uses` look like call sites but are none
    let uses = false;
    let returned = 0;
    for (const line of lines) {
        if (line.startsWith('other uses')) uses = true;
        else if (/^(?:callers|unconfirmed): /.test(line)) uses = false;
        if (/^  call /.test(line) || (!uses && /^  \d+ /.test(line))) returned += 1;
    }
    return {
        revision: head?.[1] ?? null,
        busy,
        // Did it find the definition and give source and call sites? Either a one-file answer or an answer split per file
        found: totals.length > 0,
        // The number of files if the answer is split per file, otherwise 0
        parts,
        // Did it give only a list of definitions for the caller to choose a file?
        several: lines.some((line) => /^".*" is defined in \d+ files; /.test(line)),
        // Resolved counts belong to each section's own definition, so they are summed. Unresolved counts belong to the name and repeat in every section, so they count once
        total: totals.length ? totals.reduce((sum, part) => sum + +part[1] + +(part[3] ?? 0), 0) + +totals[0][2] : null,
        returned,
        sourceLines,
    };
};
