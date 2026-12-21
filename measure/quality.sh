#!/bin/sh
# Compares the import links the engine stored with what the TypeScript compiler resolved.
# Usage: measure/quality.sh [output folder]
# Needs: node, cargo, downloaded repositories (.corpus/), the compiler (npm install --ignore-scripts in measure/truth-ts)
# Nothing is written to the downloaded repositories. Index files go in the output folder.
#   The truth (<name>.truth.jsonl, <name>.files.jsonl) is made in the output folder by measure/truth-ts/imports.mjs.
# With GO=1, compares Go repositories (measure/corpus/go.txt) with what go/types resolved. Default output folder: target/measure-quality-go.
#   The truth (<name>.imports.jsonl, <name>.files.jsonl) is made in the output folder by measure/truth-go.sh (needs docker).
# With RUST=1, compares Rust repositories (measure/corpus/rust.txt) with what rust-analyzer resolved. Default output folder: target/measure-quality-rust.
#   Passing target/measure-calls-rust with TRUTH=keep reuses the truth made by measure/calls.sh.
# With PYTHON=1, compares Python repositories (measure/corpus/python.txt) with what pyright resolved. Default output folder: target/measure-quality-python.
#   The truth is read from measure/truth-python-import/out/, which measure/truth-python-import/run.sh makes.
# TRUTH=keep reuses the truth already in the output folder. For GO=1, passing the output folder of measure/calls.sh uses the truth made there.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
cargo build --release --quiet --manifest-path "$here/Cargo.toml"
names=""
if [ -n "${RUST:-}" ]; then
  out=${1:-"$here/target/measure-quality-rust"}
  mkdir -p "$out"
  while read -r name _; do
    case "$name" in ''|'#'*) continue ;; esac
    case " ${ONLY:-$name} " in *" $name "*) ;; *) continue ;; esac
    if [ "${TRUTH:-}" != keep ] || [ ! -s "$out/$name.imports.jsonl" ]; then
      "$here/measure/truth-rust.sh" "$here/.corpus/$name" "$out/$name"
    fi
    rm -f "$out/$name.sqlite" "$out/$name.sqlite-wal" "$out/$name.sqlite-shm"
    "$here/target/release/galpi" index --root "$here/.corpus/$name" --db "$out/$name.sqlite"
    "$here/target/release/galpi" edges --root "$here/.corpus/$name" --db "$out/$name.sqlite" > "$out/$name.edges.jsonl"
    names="$names $name"
  done < "$here/measure/corpus/rust.txt"
  # shellcheck disable=SC2086
  exec node "$here/measure/imports-rust.mjs" "$out" $names
fi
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
  done < "$here/measure/corpus/go.txt"
  # shellcheck disable=SC2086
  exec node "$here/measure/imports-go.mjs" "$out" $names
fi
if [ -n "${PYTHON:-}" ]; then
  truth="$here/measure/truth-python-import/out"
  out=${1:-"$here/target/measure-quality-python"}
  mkdir -p "$out"
  while read -r name _; do
    case "$name" in ''|'#'*) continue ;; esac
    rm -f "$out/$name.sqlite" "$out/$name.sqlite-wal" "$out/$name.sqlite-shm"
    "$here/target/release/galpi" index --root "$here/.corpus/$name" --db "$out/$name.sqlite"
    cp "$truth/$name.truth.jsonl" "$out/"
    node "$here/measure/imports-py-dump.mjs" "$out/$name.sqlite" "$out/$name.rust.jsonl"
    names="$names $name"
  done < "$here/measure/corpus/python.txt"
  # shellcheck disable=SC2086
  exec node "$here/measure/truth-python-import/compare.mjs" "$out" $names
fi
out=${1:-"$here/target/measure-quality"}
mkdir -p "$out"
while read -r name _; do
  case "$name" in ''|'#'*) continue ;; esac
  rm -f "$out/$name.sqlite" "$out/$name.sqlite-wal" "$out/$name.sqlite-shm"
  "$here/target/release/galpi" index --root "$here/.corpus/$name" --db "$out/$name.sqlite"
  "$here/target/release/galpi" edges --root "$here/.corpus/$name" --db "$out/$name.sqlite" > "$out/$name.edges.jsonl"
  if [ "${TRUTH:-}" != keep ] || [ ! -s "$out/$name.truth.jsonl" ]; then
    # Large repositories load many projects into the compiler one after another. The default memory limit is not enough.
    node --max-old-space-size=8192 "$here/measure/truth-ts/imports.mjs" "$here/.corpus/$name" "$out/$name.truth.jsonl" "$out/$name.files.jsonl"
  fi
  # Convert to the shape the comparison reads. The engine stores one set of links, so both fields get the same value.
  node -e '
    const fs = require("node:fs");
    const [from, to] = process.argv.slice(1);
    const lines = fs.readFileSync(from, "utf8").split("\n").filter(Boolean).map((l) => JSON.parse(l));
    fs.writeFileSync(to, lines.map((l) => JSON.stringify({ file: l.file, auto_project: null, strict_project: null,
      imports: l.imports.map((i) => ({ spec: i.spec, auto: i.to, strict: i.to })) })).join("\n") + "\n");
    console.error(`${from}: ${lines.length} files, ${lines.filter((l) => l.unreadable).length} unreadable`);
  ' "$out/$name.edges.jsonl" "$out/$name.pipeline.jsonl"
  names="$names $name"
done < "$here/measure/corpus/typescript.txt"
# shellcheck disable=SC2086
node "$here/measure/imports-compare.mjs" "$out" $names
