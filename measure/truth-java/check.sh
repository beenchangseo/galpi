#!/bin/sh
# Checks that the truth tool gives the same answers as the hand-written ones. Fails if any differs.
# Usage: measure/truth-java/check.sh [folder for results]   default is target/truth-java-check
#   fixture/ is a small Java source with one place per call form, and fixture/expected*.jsonl are the hand-written answers.
#   Do not overwrite them with the tool's output. If a tool change changes an answer, read the source and fix it by hand.
#   The lib package is left out on purpose. It checks the places that must have no answer when library jars are missing.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-"$here/../../target/truth-java-check"}
sh "$here/../truth-java.sh" "$here/fixture" "$out/fixture"
diff "$here/fixture/expected.jsonl" "$out/fixture.truth.jsonl"
diff "$here/fixture/expected.imports.jsonl" "$out/fixture.imports.jsonl"
diff "$here/fixture/expected.files.jsonl" "$out/fixture.files.jsonl"
diff "$here/fixture/expected.fields.jsonl" "$out/fixture.fields.jsonl"
echo "same: call sites $(wc -l < "$here/fixture/expected.jsonl" | tr -d ' ') lines, imports $(wc -l < "$here/fixture/expected.imports.jsonl" | tr -d ' ') lines, files $(wc -l < "$here/fixture/expected.files.jsonl" | tr -d ' ') lines, fields $(wc -l < "$here/fixture/expected.fields.jsonl" | tr -d ' ') lines"
