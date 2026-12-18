#!/bin/sh
# 시제품 1 을 처음부터 끝까지 돌린다: 정답 만들기 → Rust 로 풀기(해석만, 끝까지) → 대조.
# 사용: run.sh [내려받은 저장소 폴더]   기본은 저장소 루트의 .corpus/ (먼저 fetch-corpus.sh)
# 필요: node, cargo. 처음 한 번 baseline/ 에서 npm install --ignore-scripts
set -eu
here=$(cd "$(dirname "$0")" && pwd)
corpus=${1:-"$here/../../.corpus"}
out="$here/out"
mkdir -p "$out"
cargo build --release --quiet --manifest-path "$here/Cargo.toml"
names=""
while read -r name _; do
  case "$name" in ''|'#'*) continue ;; esac
  # vscode 는 프로젝트 122개를 차례로 컴파일러에 올린다. 기본 메모리 한도로는 모자란다.
  node --max-old-space-size=8192 "$here/baseline/baseline.mjs" "$corpus/$name" "$out/$name.truth.jsonl" "$out/$name.files.jsonl"
  "$here/target/release/import-resolve" "$corpus/$name" "$out/$name.truth.jsonl" "$out/$name.rust.jsonl"
  "$here/target/release/pipeline" "$corpus/$name" "$out/$name.pipeline.jsonl"
  names="$names $name"
done < "$here/corpus.txt"
# shellcheck disable=SC2086
node "$here/compare.mjs" "$out" $names
