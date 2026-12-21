#!/bin/sh
# Multi-client concurrency, cold-init race, and soak stress benchmark for galpi.
# Usage: [GALPI=<binary>] [SERVERS=8] [CLIENTS=8] [DURATION_S=20] sh measure/stress.sh [output folder] [repository name...]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
export GALPI="${GALPI:-$root/target/release/galpi}"
export CORPUS="${CORPUS:-$root/.corpus}"
out=${1:-"$root/target/measure-stress"}
[ $# -eq 0 ] || shift
mkdir -p "$out"
node --no-warnings "$here/stress.mjs" --self-check
exec node --no-warnings "$here/stress.mjs" "$out" "$@"
