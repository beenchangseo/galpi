#!/bin/sh
# 실험 실행기(run.mjs)와 보고서(report.mjs)를 돈을 쓰지 않고 처음부터 끝까지 돌려 본다. 에이전트 자리에 stub-agent.mjs 가 서고, 모델은 부르지 않는다.
# 사용: GALPI=<실행 파일> [CODEGRAPH=<실행 파일>] sh measure/experiment/dry-run.sh <작업 폴더>
#   작업 폴더 아래의 dry-run/ 에 만든다: tasks.example.jsonl 이 가리키는 작은 저장소(repos/example/toy), 가짜 에이전트가 적용할 패치, 결과 폴더(out/).
#   CODEGRAPH 를 주지 않으면 비교군 other 를 뺀다.
#   같은 작업 폴더로 다시 돌리면 끝난 행은 건너뛴다. 처음부터 하려면, 또는 실행 파일이나 비교군을 바꿨으면 dry-run/ 을 지우고 돌린다.
# 보는 것: 과제 둘을 비교군마다 두 번씩 돌린 결과 행, 패치, 예측 줄. 실행기가 쓴 MCP 설정으로 서버가 뜨는지. 쓰다 만 행을 다시 돌리는지.
#   끝난 행을 건너뛰는지. 남은 프로세스가 없는지. 가짜 자료로는 보고서가 문구를 내지 않는지. 하나라도 어긋나면 0 이 아닌 값으로 끝난다.
# 필요: node(24 에서 돌려 봤다), git.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
: "${GALPI:?GALPI=<실행 파일> 을 준다}"
mkdir -p "${1:?작업 폴더를 준다}"
work=$(cd "$1" && pwd -P)/dry-run
out="$work/out"
toy="$work/repos/example/toy"
rm -rf "$work/repos"
mkdir -p "$toy/src"

# 과제 파일이 커밋 이름으로 가리키므로, 누가 어디서 만들어도 같은 이름이 나오게 지은이와 시각을 고정한다
(
  cd "$toy"
  export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
  export GIT_AUTHOR_NAME=dry-run GIT_AUTHOR_EMAIL=dry-run@example.invalid GIT_AUTHOR_DATE=2026-01-01T00:00:00Z
  export GIT_COMMITTER_NAME=dry-run GIT_COMMITTER_EMAIL=dry-run@example.invalid GIT_COMMITTER_DATE=2026-01-01T00:00:00Z
  git init --quiet --initial-branch=main
  printf 'export function area(width: number, height: number) {\n  return width + height;\n}\n' > src/shape.ts
  printf "import { area } from './shape';\n\nexport function describe(width: number, height: number) {\n  return area(width, height);\n}\n" > src/app.ts
  git add . && git commit --quiet -m area
  printf 'export function greet(name: string) {\n  return "Hello " + name;\n}\n' > src/greet.ts
  git add . && git commit --quiet -m greet
  # 가짜 에이전트가 적용할 패치. 추적 중인 파일 하나를 고치고 새 파일 하나를 만든다
  printf 'export function area(width: number, height: number) {\n  return width * height;\n}\n' > src/shape.ts
  echo 'stub agent was here' > notes.md
  git add --all && git diff --cached > "$work/stub.patch"
)
for commit in $(git -C "$toy" rev-list HEAD); do
  grep -q "$commit" "$here/tasks.example.jsonl" || { echo "만든 저장소의 커밋 $commit 이 tasks.example.jsonl 에 없다" >&2; exit 1; }
done

arms="none graph-20 graph-60 graph-1000"
[ -z "${CODEGRAPH:-}" ] || arms="none other graph-20 graph-60 graph-1000"
run() {
  ARMS="$arms" REPS=2 KEEP_WORK='' REPO_BASE="$work/repos" STUB_PATCH="$work/stub.patch" TOOL_HINT='Use the structure tool first.' \
    AGENT_CMD="node '$here/stub-agent.mjs' {mcp_config} {prompt_file}" node "$here/run.mjs" "$here/tasks.example.jsonl" "$out"
}
check() {
  node -e '
    const assert = require("node:assert/strict");
    const fs = require("node:fs");
    const [out, arms] = [process.argv[1], process.argv[2].split(" ")];
    const lines = (file) => fs.readFileSync(file, "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
    const rows = lines(`${out}/results.jsonl`);
    assert.equal(rows.length, 2 * arms.length * 2, "과제 둘, 비교군마다, 두 번씩");
    assert.equal(new Set(rows.map((row) => `${row.instance_id} ${row.arm} ${row.rep}`)).size, rows.length, "같은 행이 둘 없다");
    for (const row of rows) {
      const at = `${row.instance_id} ${row.arm} r${row.rep}`;
      assert.deepEqual([row.exit_code, row.timed_out, row.stub, row.total_cost_usd, row.num_turns], [0, false, true, 0.01, 1], at);
      const patch = fs.readFileSync(`${out}/patches/${row.arm}/${row.instance_id}.${row.rep}.patch`, "utf8");
      assert.ok(patch.includes("+++ b/src/shape.ts") && patch.includes("+++ b/notes.md"), `${at}: 고친 파일과 새 파일이 패치에 있다`);
      assert.ok(!/\.galpi|\.codegraph/.test(patch), `${at}: 도구의 폴더는 패치에 없다`);
      assert.equal(row.patch_bytes, Buffer.byteLength(patch), at);
      const predicted = lines(`${out}/predictions/${row.arm}-r${row.rep}.jsonl`).filter((line) => line.instance_id === row.instance_id);
      assert.deepEqual(predicted, [{ instance_id: row.instance_id, model_name_or_path: `${row.arm}-r${row.rep}`, model_patch: patch }], `${at}: 예측 줄은 하나다`);
      const servers = lines(`${out}/logs/${row.arm}/${row.instance_id}.${row.rep}.out`).filter((line) => line.server);
      const [said] = lines(`${out}/logs/${row.arm}/${row.instance_id}.${row.rep}.out`).filter((line) => line.prompt_end);
      assert.equal(row.tool_hint, "Use the structure tool first.", at);
      assert.equal(said.prompt_end.endsWith(" Use the structure tool first."), row.arm !== "none", `${at}: 덧붙인 문장은 도구를 붙인 비교군의 글에만 있다`);
      const limit = /^graph-(\d+)$/.exec(row.arm)?.[1];
      assert.equal(servers.length, row.arm === "none" ? 0 : 1, `${at}: 가짜 에이전트가 MCP 설정으로 띄운 서버 수`);
      if (row.arm !== "none") assert.ok(servers[0].tools.length > 0, `${at}: 서버가 도구를 내놓는다`);
      if (limit) {
        assert.ok(servers[0].instructions.includes(`${out}/work/${row.instance_id}/${row.arm}-${row.rep}. `), `${at}: 서버가 작업 폴더에 묶였다`);
        assert.ok(servers[0].tools[0].inputSchema.properties.limit.description.includes(` ${limit} lines`), `${at}: 답 크기가 ${limit}줄로 고정됐다`);
      }
    }
    console.log(`행 ${rows.length}개 확인`);
  ' "$out" "$arms"
}
total=$((2 * $(echo "$arms" | wc -w) * 2))

echo "== 돌린다. 앞서 끝난 행은 건너뛴다"
run
check

echo "== 마지막 행을 쓰다 만 것처럼 자르고 다시 돌린다. 그 행의 예측 줄은 남아 있다"
node -e '
  const fs = require("node:fs");
  const text = fs.readFileSync(process.argv[1], "utf8");
  fs.writeFileSync(process.argv[1], text.slice(0, -40));
' "$out/results.jsonl"
run > "$work/again.log"
tail -n 1 "$work/again.log"
grep -q "^돌린 세션 1, 건너뛴 세션 $((total - 1))\." "$work/again.log"
check

echo "== 한 번 더 돌린다. 끝난 행은 모두 건너뛴다"
cp "$out/results.jsonl" "$work/results.before"
run > "$work/again.log"
tail -n 1 "$work/again.log"
grep -q "^돌린 세션 0, 건너뛴 세션 $total\." "$work/again.log"
cmp "$work/results.before" "$out/results.jsonl"

left=$(ps -axo pid=,command= | DIR="$work/" awk 'index($0, ENVIRON["DIR"])')
[ -z "$left" ] || { echo "남은 프로세스: $left" >&2; exit 1; }
[ ! -e "$out/work" ] || [ -z "$(find "$out/work" -type f)" ] || { echo "작업 폴더가 남았다" >&2; exit 1; }
echo "남은 프로세스와 작업 폴더 없음"

echo "== 보고서. 판정은 지어낸 것이다: 첫 반복은 모두 통과, 둘째 반복은 모두 실패"
node -e '
  const fs = require("node:fs");
  const rows = fs.readFileSync(process.argv[1], "utf8").split("\n").filter(Boolean).map((line) => JSON.parse(line));
  const verdicts = {};
  for (const row of rows) (verdicts[`${row.arm}-r${row.rep}`] ??= []).push(...(row.rep === 1 ? [row.instance_id] : []));
  fs.writeFileSync(process.argv[2], JSON.stringify(verdicts, null, 2) + "\n");
' "$out/results.jsonl" "$work/verdicts.json"
node "$here/report.mjs" "$out/results.jsonl" "$work/verdicts.json" > "$work/report.md"
cat "$work/report.md"
if grep -q '쓸 수 있음' "$work/report.md"; then
  echo "가짜 자료로 문구가 나왔다" >&2
  exit 1
fi
grep -q '^문구를 판정하지 않는다' "$work/report.md"
echo "dry-run ok: $work"
