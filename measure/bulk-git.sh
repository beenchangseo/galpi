#!/bin/sh
# Measures galpi recovery under bulk git branch switches (50 / 200 / 500 files changed at once)
# and ignored-folder file-event floods (.git, node_modules, target), verifying graph parity (`galpi calls` and `galpi edges`).
# Usage: [GALPI=<binary>] [SCALES="50 200 500"] [FLOOD=2000] sh measure/bulk-git.sh [output folder] [repository name...]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
export GALPI="${GALPI:-$root/target/release/galpi}"
export CORPUS="${CORPUS:-$root/.corpus}"
out=${1:-"$root/target/measure-bulk-git"}
[ $# -eq 0 ] || shift
mkdir -p "$out"
node --no-warnings "$here/bulk-git.mjs" --self-check
exec node --no-warnings "$here/bulk-git.mjs" "$out" "$@"
