#!/bin/sh
# Compares the call links of other tools (CodeGraph, Gortex, SpannerCG, Madar) against the same truth as galpi.
# Usage: CODEGRAPH=<binary> GORTEX=<binary> [SPANNERCG=<binary>] [MADAR=<binary>] [TSGO=<folder containing tsgo>] sh measure/others.sh [output folder] [repository name...]
#   Run measure/calls.sh first. The compiler's answers and galpi's answers (target/measure-calls/) are read from there.
#   Fetch the tools beforehand. With TSGO, Gortex is measured once more with the TypeScript language server (tsgo) attached.
#   PYTHON=1 measures the Python repositories (run PYTHON=1 measure/calls.sh first). The language-server configuration is given as PYRIGHT=<folder containing pyright-langserver>.
#   GO=1 measures the Go repositories (run GO=1 measure/calls.sh first). The language-server configuration is given as GOPLS=<folder containing gopls and go>.
#   JAVA=1 measures the Java repositories. The truth is target/measure-calls-java/<name>.truth.jsonl (measure/truth-java.sh). There is no language-server configuration.
#   RUST=1 measures the Rust repositories. The truth is target/measure-calls-rust/<name>.truth.jsonl (measure/truth-rust.sh). There is no language-server configuration.
#   A repository without galpi's answer (<name>.calls.jsonl) is measured for the other tools only. Add the answer later and rerun with DUMPS=keep to get the galpi column.
#   GORTEX_WAIT=<seconds> is how long to wait for Gortex's background resolution (default 60). DUMPS=keep reuses tool answers already extracted and only reprints the tables.
#   Afterwards, reading the tables with measure/others-cells.py counts the cells where the engine does worse than another tool.
# Nothing is written to the downloaded repositories. Each tool indexes its own copy.
# Tool settings and stores live in an empty home folder inside the output folder, and usage telemetry is off.
# On vscode one tool uses several GB of memory, so this script runs the tools one at a time.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
if [ -n "${RUST:-}" ]; then list=rust suffix=-rust lsp= server=
elif [ -n "${GO:-}" ]; then list=go suffix=-go lsp=${GOPLS:-} server=gopls
elif [ -n "${JAVA:-}" ]; then list=java suffix=-java lsp= server=
elif [ -n "${PYTHON:-}" ]; then list=python suffix=-python lsp=${PYRIGHT:-} server=pyright
else list=typescript suffix= lsp=${TSGO:-} server=tsgo; fi
calls="$root/target/measure-calls$suffix"
out=${1:-"$root/target/measure-others$suffix"}
[ $# -gt 0 ] && shift
names=${*:-$(grep -v '^#' "$root/measure/corpus/$list.txt" | awk 'NF && $1 != "nest" { print $1 }')}
mkdir -p "$out/home"
export DO_NOT_TRACK=1 CODEGRAPH_TELEMETRY=0 CODEGRAPH_NO_UPDATE_CHECK=1 GORTEX_TELEMETRY=0 SPANNERCG_NO_UPDATE_CHECK=1

copy() { # tool name, repository name
  [ -d "$out/$1/$2" ] || { mkdir -p "$out/$1" && cp -R "$root/.corpus/$2" "$out/$1/$2"; }
}
gortex() { # configuration name, repository names. Each configuration starts its own server.
  variant=$1; shift
  [ "${DUMPS:-}" != keep ] || return 0
  mkdir -p "$out/home-$variant"
  HOME="$out/home-$variant" "$GORTEX" daemon start --detach
  trap 'HOME="$out/home-$variant" "$GORTEX" daemon stop || true' EXIT # do not leave the server running if something fails midway
  for name in "$@"; do
    copy "$variant" "$name"
    # A server that has just started refuses track until ready. Retry for up to a minute.
    tries=0
    until HOME="$out/home-$variant" "$GORTEX" track "$out/$variant/$name"; do
      tries=$((tries + 1))
      [ "$tries" -lt 30 ] || exit 1
      sleep 2
    done
  done
  # ponytail: waits a fixed time for the language server's background resolution. If that is too short on big repositories, wait for the completion line in the server log instead.
  sleep "${GORTEX_WAIT:-60}"
  for name in "$@"; do
    HOME="$out/home-$variant" "$GORTEX" export "$out/$variant/$name" --repo "$name" --format graphml --out "$out/$variant/$name.graphml"
    node --max-old-space-size=8192 "$here/others-dump.mjs" gortex "$out/$variant/$name.graphml" "$out/$variant.$name.jsonl"
  done
  HOME="$out/home-$variant" "$GORTEX" daemon stop
  trap - EXIT
}

for name in $names; do
  if [ -s "$calls/$name.calls.jsonl" ]; then
    node --max-old-space-size=8192 "$here/others-dump.mjs" galpi "$calls/$name.calls.jsonl" "$out/galpi.$name.jsonl"
    node --max-old-space-size=8192 "$here/others-dump.mjs" galpi-all "$calls/$name.calls.jsonl" "$out/galpi-all.$name.jsonl"
  fi
  [ "${DUMPS:-}" != keep ] || continue
  copy codegraph "$name"
  HOME="$out/home" "$CODEGRAPH" init -y "$out/codegraph/$name"
  node --max-old-space-size=8192 "$here/others-dump.mjs" codegraph "$out/codegraph/$name/.codegraph/codegraph.db" "$out/codegraph.$name.jsonl"
  if [ -n "${SPANNERCG:-}" ]; then
    copy spannercg "$name"
    HOME="$out/home" "$SPANNERCG" index -q "$out/spannercg/$name"
    node --max-old-space-size=8192 "$here/others-dump.mjs" spannercg "$out/spannercg/$name/.spannercg/spannercg.db" "$out/spannercg.$name.jsonl"
  fi
  [ -n "${MADAR:-}" ] || continue
  copy madar "$name"
  # Madar 0.33.1 did not finish on vscode (default memory limit) or home-assistant (call stack limit). The rest is measured even if it fails.
  if HOME="$out/home" "$MADAR" generate "$out/madar/$name" --no-html; then
    node --max-old-space-size=8192 "$here/others-dump.mjs" madar "$out/madar/$name/out/graph.json" "$out/madar.$name.jsonl" "$out/madar/$name"
  fi
done
# shellcheck disable=SC2086
gortex gortex $names
# shellcheck disable=SC2086
[ -z "$lsp" ] || PATH="$lsp:$PATH" gortex gortex-lsp $names

sure=ast_resolved,lsp_resolved,lsp_dispatch
for name in $names; do
  mkdir -p "$out/diff-$name"
  # Tools that produced no answer are left out of the tables (unfinished index, or DUMPS=keep with nothing extracted).
  set --
  [ ! -s "$calls/$name.calls.jsonl" ] || set -- "galpi=$out/galpi.$name.jsonl" "galpi+candidates=$out/galpi-all.$name.jsonl"
  for tool in codegraph spannercg madar; do
    [ ! -s "$out/$tool.$name.jsonl" ] || set -- "$@" "$tool=$out/$tool.$name.jsonl"
  done
  [ ! -s "$out/gortex.$name.jsonl" ] || set -- "$@" "gortex=$out/gortex.$name.jsonl" "gortex(certain)=$out/gortex.$name.jsonl@$sure"
  [ -z "$lsp" ] || [ ! -s "$out/gortex-lsp.$name.jsonl" ] || set -- "$@" "gortex+$server=$out/gortex-lsp.$name.jsonl" "gortex+$server(certain)=$out/gortex-lsp.$name.jsonl@$sure"
  echo "## $name"
  node --max-old-space-size=8192 "$here/others-compare.mjs" "$calls/$name.truth.jsonl" "$out/diff-$name" "$@"
done
