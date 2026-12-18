#!/bin/sh
# Builds the Python import truth from start to end: resolve with Rust, run pyright with the same roots, compare.
# Usage: sh run.sh [folder of downloaded repositories]   Default: .corpus/ at the repository root
# First: sh measure/fetch-corpus.sh <.corpus folder> measure/corpus/python.txt, and npm install --ignore-scripts in measure/truth-py
# Needs: node, cargo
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
  node "$here/truth.mjs" "$corpus/$name" "$out/$name.roots.json" "$out/$name.truth.jsonl"
  names="$names $name"
done < "$here/../corpus/python.txt"
# shellcheck disable=SC2086
node "$here/compare.mjs" "$out" $names
