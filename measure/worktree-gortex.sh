#!/bin/sh
# Checks, on a small repository, how Gortex answers in a linked worktree.
# Indexes main, then creates a worktree. Only in the worktree one function (target) is deleted and one (added) is added. The file calling target is byte-identical in both worktrees.
# Asks in the worktree: right after creation, plainly (as text, as JSON); right after creation with --require-fresh; after the overlay view is ready.
# If the view becomes ready while an earlier query runs, later queries get the ready answer, so the JSON and --require-fresh results can differ between runs.
# Usage: GORTEX=<binary> sh measure/worktree-gortex.sh <work folder>
#   Runs in an empty home folder with usage telemetry off, and stops the daemon it started. The work folder is deleted and recreated.
#   With a long work folder path Gortex cannot open its socket under the home folder (Unix socket paths are limited to 104 bytes).
set -eu
: "${GORTEX:?}"
work=${1:?pass a work folder}/worktree-gortex
rm -rf "$work"
mkdir -p "$work/home"
main=$work/main wt=$work/wt
g() { GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -c user.name=measure -c user.email=measure@example.invalid -c init.defaultBranch=main "$@"; }
gortex() { HOME=$work/home DO_NOT_TRACK=1 "$GORTEX" "$@"; }
# callers <name>: asks in the worktree for that name's callers and prints the answer and exit status. Remaining arguments go to gortex as is.
callers() {
  name=$1
  shift
  status=0
  (cd "$wt" && gortex --loading-wait 30s "$@" query callers "$name" --index "$wt" --format text 2> /dev/null) > "$work/answer" || status=$?
  grep -v store_sqlite "$work/answer" || true
  echo "(exit status $status)"
}

mkdir -p "$main/src"
printf 'export function target() {\n  return 1;\n}\nexport function kept() {\n  return 2;\n}\n' > "$main/src/lib.ts"
printf "import { target, kept } from './lib';\nexport function use() {\n  return target() + kept();\n}\n" > "$main/src/app.ts"
g -C "$main" init -q
g -C "$main" add -A
g -C "$main" commit -q -m measure

gortex daemon start --detach > /dev/null 2>&1
tries=0
until gortex daemon status 2> /dev/null | grep -Eq 'state[[:space:]]+ready'; do
  tries=$((tries + 1))
  [ "$tries" -lt 600 ] || { echo "gortex: daemon not ready within 60s"; exit 1; }
  sleep 0.1
done
gortex version | head -1
gortex track "$main" --wait --wait-timeout 2m > /dev/null 2>&1

g -C "$main" worktree add -q -b feature "$wt"
printf 'export function kept() {\n  return 2;\n}\nexport function added() {\n  return 3;\n}\n' > "$wt/src/lib.ts"
printf "import { added } from './lib';\nexport const more = () => added();\n" > "$wt/src/more.ts"
cmp -s "$main/src/app.ts" "$wt/src/app.ts"
gortex repos reconcile "$main" --index "$main" > /dev/null 2>&1

echo "== right after creation, plain query: callers of target (the worktree has no target)"
callers target
echo "== right after creation, the freshness field in the answer to the same query as JSON"
(cd "$wt" && gortex --loading-wait 30s query callers target --index "$wt" --format json 2> /dev/null) | sed -n '/"freshness"/,/}/p'
echo "== right after creation, with --require-fresh: callers of target"
callers target --require-fresh
tries=0
until gortex repos explain-view "$wt" --index "$main" 2> /dev/null | grep -q 'composed: true'; do
  tries=$((tries + 1))
  [ "$tries" -lt 300 ] || { echo "gortex: overlay view not ready within 60s"; gortex repos explain-view "$wt" --index "$main" 2>&1 | grep -v store_sqlite | sed -n '2,12p'; break; }
  sleep 0.2
done
for name in target kept added; do
  echo "== after the overlay view is ready: callers of $name"
  callers "$name"
done

pid=$(cat "$work/home/.gortex/cache/daemon.pid" 2> /dev/null || true)
gortex daemon stop > /dev/null 2>&1 || true
[ -z "$pid" ] || kill -9 "$pid" 2> /dev/null || true
rm -rf "$work"
