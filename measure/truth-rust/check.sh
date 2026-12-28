#!/bin/sh
# Checks that the truth tool gives the same answers as the hand-written ones. Any difference fails.
# Usage: measure/truth-rust/check.sh [output folder]   default: target/truth-rust-check
#   fixture/ is a small workspace with one site per call shape; fixture/expected*.jsonl are the hand-written answers.
#   Never overwrite them with the tool's output. If a tool change alters the answers, read the source and fix them by hand.
#   fixture has three traps: a build script that leaves shape/ran-build if run (shape/build.rs),
#   a compiler wrapper that leaves .cargo/ran if cargo follows it (.cargo/config.toml), and a rust-toolchain.toml that picks a version this machine lacks.
#   If any of them fires, a file appears in fixture or the analysis fails, and truth-rust.sh catches it.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
out=${1:-"$here/../../target/truth-rust-check"}
# Runs once with a single configuration (expected.one.*) and once with the default configurations (expected.*).
# The defaults are several, and the answers of each configuration are merged. A wrong merge rule shows up in the second run.
TRUTH_RUST_CONFIGS=aarch64-apple-darwin,test sh "$here/../truth-rust.sh" "$here/fixture" "$out/one"
diff "$here/fixture/expected.one.jsonl" "$out/one.truth.jsonl"
diff "$here/fixture/expected.one.imports.jsonl" "$out/one.imports.jsonl"
diff "$here/fixture/expected.one.files.jsonl" "$out/one.files.jsonl"
diff "$here/fixture/expected.one.fields.jsonl" "$out/one.fields.jsonl"
(unset TRUTH_RUST_CONFIGS; sh "$here/../truth-rust.sh" "$here/fixture" "$out/fixture")
diff "$here/fixture/expected.jsonl" "$out/fixture.truth.jsonl"
diff "$here/fixture/expected.imports.jsonl" "$out/fixture.imports.jsonl"
diff "$here/fixture/expected.files.jsonl" "$out/fixture.files.jsonl"
diff "$here/fixture/expected.fields.jsonl" "$out/fixture.fields.jsonl"

# Checks that the traps are live: running cargo metadata unguarded inside a copy of fixture must call the wrapper the repository chose.
# If it is not called, the absence of .cargo/ran above proves nothing. rustup is not involved.
rm -rf "$out/unguarded"
cp -R "$here/fixture" "$out/unguarded"
cargo=$(cd / && RUSTUP_AUTO_INSTALL=0 rustup which cargo)
bin=$(dirname "$cargo")
(cd "$out/unguarded" && env -i HOME="$out" PATH="$bin:/usr/bin:/bin" CARGO_HOME="$out/cargo-home" \
  "$cargo" metadata --format-version 1 --offline --filter-platform "$("$bin/rustc" -vV | sed -n 's/^host: //p')" > /dev/null 2>&1) || :
if [ ! -s "$out/unguarded/.cargo/ran" ]; then echo "trap did not fire: unguarded cargo did not call the repository's wrapper" >&2; exit 1; fi
echo "same: call sites $(wc -l < "$here/fixture/expected.jsonl" | tr -d ' ') lines, imports $(wc -l < "$here/fixture/expected.imports.jsonl" | tr -d ' ') lines, files $(wc -l < "$here/fixture/expected.files.jsonl" | tr -d ' ') lines, field places $(wc -l < "$here/fixture/expected.fields.jsonl" | tr -d ' ') lines (both single and default configurations). Unguarded cargo called the wrapper $(wc -l < "$out/unguarded/.cargo/ran" | tr -d ' ') times"
