#!/bin/sh
# 엔진이 저장한 import 연결을 TypeScript 컴파일러가 푼 결과와 대조한다(docs/design.md 3절의 측정).
# 사용: measure/quality.sh [결과를 둘 폴더]
# 필요: node, cargo, 내려받은 저장소(.corpus/), 컴파일러의 답(prototypes/import-resolve/out/, 그 폴더의 run.sh 가 만든다)
# 내려받은 저장소에는 아무것도 쓰지 않는다. 색인 파일은 결과 폴더에 둔다.
# PYTHON=1 이면 Python 저장소를 pyright 가 푼 결과(prototypes/python-import/out/, 그 폴더의 run.sh 가 만든다)와 대조한다. 기본 결과 폴더는 target/measure-quality-python 이다.
# GO=1 이면 Go 저장소(prototypes/go-import/corpus.txt)를 go/types 가 푼 결과와 대조한다. 기본 결과 폴더는 target/measure-quality-go 다.
#   정답(<이름>.imports.jsonl, <이름>.files.jsonl)은 measure/truth-go.sh 가 결과 폴더에 만든다(docker 가 필요하다).
#   TRUTH=keep 이면 결과 폴더에 있는 정답을 그대로 쓴다. measure/calls.sh 의 결과 폴더를 주면 거기서 만든 정답을 쓴다.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
cargo build --release --quiet --manifest-path "$here/Cargo.toml"
names=""
if [ -n "${GO:-}" ]; then
  out=${1:-"$here/target/measure-quality-go"}
  mkdir -p "$out"
  while read -r name _; do
    case "$name" in ''|'#'*) continue ;; esac
    if [ "${TRUTH:-}" != keep ] || [ ! -s "$out/$name.imports.jsonl" ]; then
      "$here/measure/truth-go.sh" "$here/.corpus/$name" "$out/$name"
    fi
    rm -f "$out/$name.sqlite" "$out/$name.sqlite-wal" "$out/$name.sqlite-shm"
    "$here/target/release/galpi" index --root "$here/.corpus/$name" --db "$out/$name.sqlite"
    "$here/target/release/galpi" edges --root "$here/.corpus/$name" --db "$out/$name.sqlite" > "$out/$name.edges.jsonl"
    names="$names $name"
  done < "$here/prototypes/go-import/corpus.txt"
  # shellcheck disable=SC2086
  exec node "$here/measure/imports-go.mjs" "$out" $names
fi
if [ -n "${PYTHON:-}" ]; then
  truth="$here/prototypes/python-import/out"
  out=${1:-"$here/target/measure-quality-python"}
  mkdir -p "$out"
  while read -r name _; do
    case "$name" in ''|'#'*) continue ;; esac
    rm -f "$out/$name.sqlite" "$out/$name.sqlite-wal" "$out/$name.sqlite-shm"
    "$here/target/release/galpi" index --root "$here/.corpus/$name" --db "$out/$name.sqlite"
    cp "$truth/$name.truth.jsonl" "$out/"
    node "$here/measure/imports-py-dump.mjs" "$out/$name.sqlite" "$out/$name.rust.jsonl"
    names="$names $name"
  done < "$here/prototypes/python-import/corpus.txt"
  # shellcheck disable=SC2086
  exec node "$here/prototypes/python-import/compare.mjs" "$out" $names
fi
truth="$here/prototypes/import-resolve/out"
out=${1:-"$here/target/measure-quality"}
mkdir -p "$out"
while read -r name _; do
  case "$name" in ''|'#'*) continue ;; esac
  rm -f "$out/$name.sqlite" "$out/$name.sqlite-wal" "$out/$name.sqlite-shm"
  "$here/target/release/galpi" index --root "$here/.corpus/$name" --db "$out/$name.sqlite"
  "$here/target/release/galpi" edges --root "$here/.corpus/$name" --db "$out/$name.sqlite" > "$out/$name.edges.jsonl"
  cp "$truth/$name.truth.jsonl" "$truth/$name.files.jsonl" "$out/"
  # 대조 장치가 읽는 모양으로 옮긴다. 엔진은 연결을 한 벌만 저장하므로 두 칸에 같은 값을 넣는다.
  node -e '
    const fs = require("node:fs");
    const [from, to] = process.argv.slice(1);
    const lines = fs.readFileSync(from, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l));
    fs.writeFileSync(to, lines.map((l) => JSON.stringify({ file: l.file, auto_project: null, strict_project: null,
      imports: l.imports.map((i) => ({ spec: i.spec, auto: i.to, strict: i.to })) })).join("\n") + "\n");
    console.error(`${from}: ${lines.length} files, ${lines.filter((l) => l.unreadable).length} unreadable`);
  ' "$out/$name.edges.jsonl" "$out/$name.pipeline.jsonl"
  names="$names $name"
done < "$here/prototypes/import-resolve/corpus.txt"
# shellcheck disable=SC2086
node "$here/prototypes/import-resolve/compare.mjs" "$out" $names
