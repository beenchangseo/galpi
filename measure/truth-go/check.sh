#!/bin/sh
# Checks that the truth tool gives the same answers as the hand-written ones. Any difference fails.
# Usage: measure/truth-go/check.sh [output folder]   default: target/truth-go-check
#   fixture/ is a small Go module with one site per call shape; fixture/expected*.jsonl are the hand-written answers.
#   Never overwrite them with the tool's output. If a tool change alters the answers, read the source and fix them by hand.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-"$here/../../target/truth-go-check"}
# Runs once more with batch size 1. Then each package is loaded with other packages' function bodies stripped, so answers that depend on batch size diverge here.
for size in 40 1; do
  TRUTH_GO_DOCKER="${TRUTH_GO_DOCKER:-} -e TRUTH_GO_BATCH=$size" sh "$here/../truth-go.sh" "$here/fixture" "$out/fixture"
  diff "$here/fixture/expected.jsonl" "$out/fixture.truth.jsonl"
  diff "$here/fixture/expected.imports.jsonl" "$out/fixture.imports.jsonl"
  diff "$here/fixture/expected.files.jsonl" "$out/fixture.files.jsonl"
  diff "$here/fixture/expected.fields.jsonl" "$out/fixture.fields.jsonl"
done
echo "same: call sites $(wc -l < "$here/fixture/expected.jsonl" | tr -d ' ') lines, imports $(wc -l < "$here/fixture/expected.imports.jsonl" | tr -d ' ') lines, files $(wc -l < "$here/fixture/expected.files.jsonl" | tr -d ' ') lines, fields $(wc -l < "$here/fixture/expected.fields.jsonl" | tr -d ' ') lines"
