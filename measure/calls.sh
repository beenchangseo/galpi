#!/bin/sh
# Compares the engine's call links with the result the TypeScript compiler resolved (the "call links" measurement).
# Usage: measure/calls.sh [folder for results]
# Needs: node, cargo, downloaded repositories (.corpus/), the compiler (npm install --ignore-scripts in measure/truth-ts)
# Nothing is written to the downloaded repositories. Index files and truths go in the results folder.
# The truth does not depend on the engine. When measuring again after changing only rules, TRUTH=keep reuses the existing truth. ONLY="name name" measures only those repositories.
# PYTHON=1 compares Python repositories (measure/corpus/python.txt) with the result pyright resolved. The default results folder is target/measure-calls-python.
#   Needs: python3, pyright (npm install --ignore-scripts in measure/truth-py)
# GO=1 compares Go repositories (measure/corpus/go.txt) with the result go/types resolved (measure/truth-go.sh). The default results folder is target/measure-calls-go.
#   Needs: docker. The truth writes, along with the call sites, the list of files it read (<name>.files.jsonl). The comparison uses that list.
# JAVA=1 compares Java repositories (measure/corpus/java.txt) with the result javac resolved (measure/truth-java.sh). The default results folder is target/measure-calls-java.
#   Needs: docker. To give library jars, set TRUTH_JAVA_JARS (measure/truth-java.sh). Like Go, the truth writes the list of files it read.
# RUST=1 compares Rust repositories (measure/corpus/rust.txt) with the result rust-analyzer resolved (measure/truth-rust.sh). The default results folder is target/measure-calls-rust.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
if [ -n "${RUST:-}" ]; then list=rust suffix=-rust; elif [ -n "${JAVA:-}" ]; then list=java suffix=-java; elif [ -n "${GO:-}" ]; then list=go suffix=-go; elif [ -n "${PYTHON:-}" ]; then list=python suffix=-python; else list=typescript suffix=; fi
out=${1:-"$here/target/measure-calls$suffix"}
mkdir -p "$out"
cargo build --release --quiet --manifest-path "$here/Cargo.toml"
names=""
while read -r name _; do
  case "$name" in ''|'#'*) continue ;; esac
  case " ${ONLY:-$name} " in *" $name "*) ;; *) continue ;; esac
  # vscode loads 126 projects into the compiler one after another and type-checks them. The default memory limit is not enough.
  if [ "${TRUTH:-}" = keep ] && [ -s "$out/$name.truth.jsonl" ]; then
    :
  elif [ -n "${RUST:-}" ]; then
    "$here/measure/truth-rust.sh" "$here/.corpus/$name" "$out/$name"
  elif [ -n "${JAVA:-}" ]; then
    "$here/measure/truth-java.sh" "$here/.corpus/$name" "$out/$name"
  elif [ -n "${GO:-}" ]; then
    "$here/measure/truth-go.sh" "$here/.corpus/$name" "$out/$name"
  elif [ -n "${PYTHON:-}" ]; then
    # A script that reads downloaded code. Run with -I so it does not load files in that folder as modules.
    python3 -I "$here/measure/calls-truth.py" "$here/.corpus/$name" "$out/$name.truth.jsonl"
  else
    node --max-old-space-size=12288 "$here/measure/calls-truth.mjs" "$here/.corpus/$name" "$out/$name.truth.jsonl"
  fi
  rm -f "$out/$name.sqlite" "$out/$name.sqlite-wal" "$out/$name.sqlite-shm"
  "$here/target/release/galpi" index --root "$here/.corpus/$name" --db "$out/$name.sqlite"
  "$here/target/release/galpi" calls --root "$here/.corpus/$name" --db "$out/$name.sqlite" > "$out/$name.calls.jsonl"
  names="$names $name"
done < "$here/measure/corpus/$list.txt"
# shellcheck disable=SC2086
node "$here/measure/calls-compare.mjs" "$out" $names
