#!/bin/sh
# Quantitative LLM token efficiency benchmark for galpi:
# measures fixed MCP schema tax (tools/list + instructions), stratified 5-category symbol responses,
# internal token breakdown, hub cursor pagination cost, and comparisons against `rg + Read` and optional peers.
# Usage: [GALPI=<binary>] [CODEGRAPH=<bin>] [GORTEX=<bin>] [MADAR=<bin>] [PER_CAT=5] sh measure/tokens.sh [output folder] [repo...]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
export GALPI="${GALPI:-$root/target/release/galpi}"
export CORPUS="${CORPUS:-$root/.corpus}"
out=${1:-"$root/target/measure-tokens"}
[ $# -eq 0 ] || shift
mkdir -p "$out"
node --no-warnings "$here/tokens.mjs" --self-check
exec node --no-warnings "$here/tokens.mjs" "$out" "$@"
