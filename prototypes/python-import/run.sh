#!/bin/sh
# 시제품 1b 를 처음부터 끝까지 돌린다: Rust 로 풀기 → 같은 뿌리로 pyright 돌리기 → 대조.
# 사용: run.sh [내려받은 저장소 폴더]   기본은 저장소 루트의 .corpus/
# 먼저: sh ../import-resolve/fetch-corpus.sh <.corpus 폴더> "$PWD/corpus.txt", baseline/ 에서 npm install --ignore-scripts
# 필요: node, cargo
set -eu
here=$(cd "$(dirname "$0")" && pwd)
corpus=${1:-"$here/../../.corpus"}
out="$here/out"
mkdir -p "$out"
cargo build --release --quiet --manifest-path "$here/Cargo.toml"
names=""
while read -r name _; do
  case "$name" in ''|'#'*) continue ;; esac
  "$here/target/release/python-import" "$corpus/$name" "$out/$name.rust.jsonl" "$out/$name.roots.json"
  node "$here/baseline/truth.mjs" "$corpus/$name" "$out/$name.roots.json" "$out/$name.truth.jsonl"
  names="$names $name"
done < "$here/corpus.txt"
# shellcheck disable=SC2086
node "$here/compare.mjs" "$out" $names
