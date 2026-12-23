#!/bin/sh
# Measures galpi and other tools (CodeGraph, Gortex, SpannerCG, Madar) side by side on the same repositories: first-index time, peak memory, index size, query time, time to reflect an edit.
# Usage: GALPI=<binary> CODEGRAPH=<binary> GORTEX=<binary> [SPANNERCG=<binary>] [MADAR=<binary>] [TSGO=<folder containing tsgo>] [RUNS=5] [CAP=900] sh measure/perf.sh <output folder> [repository name...]
#   RUNS is how many times the first index is measured; CAP is the limit (seconds) for one tool run. Runs over the limit are killed and recorded as DNF.
#   With TSGO, Gortex is also measured with the TypeScript language server (tsgo) attached (gortex-lsp).
#   With GALPI_BASE=<binary of an earlier version>, that one is measured in the same rounds too (galpi-base), to compare versions under the same load.
#   TOOLS="galpi codegraph" measures only those tools (galpi, galpi-base, codegraph, gortex, gortex-lsp, spannercg, madar). SpannerCG answers from its local graph, without a Spanner instance.
#   SYMBOLS="name@file name@file" asks those instead of the preset symbols (when measuring one repository). QUERY_ONLY=1 stops after queries and skips edit reflection.
#   POLL_MS=2 polls a running server for edit reflection at that interval (default 20). If a tool's queries are short, the value depends on which 20ms slot they land in.
#   Without repository names, six are measured from smallest up. On vscode one tool can use tens of GB of memory and disk.
# Needs: node 24 (node:sqlite), macOS (/usr/bin/time -l) or Linux (/usr/bin/time -v), downloaded repositories (.corpus/ or CORPUS=<folder>). Fetch the tools beforehand; nothing is installed or built.
# Nothing is written to the downloaded repositories. Inside the output folder each tool gets a copy (work/) and an empty home folder (h/), and usage telemetry is turned off.
# Results are <output folder>/perf.md and perf.json. Tool output goes to logs/. Copies and indexes are deleted once a tool is fully measured.
# Times measured on a machine running other work are not used as results. The load (uptime) at start and end is written into the results.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
: "${GALPI:?}" "${CODEGRAPH:?}" "${GORTEX:?}"
out=${1:?pass an output folder}
shift
[ $# -gt 0 ] || set -- shadcn-admin vue-core nest-linked outline immich vscode
export CORPUS="${CORPUS:-$here/../.corpus}"
mkdir -p "$out"
node --no-warnings "$here/perf.mjs" --self-check
exec node --no-warnings --max-old-space-size=8192 "$here/perf.mjs" "$out" "$@"
