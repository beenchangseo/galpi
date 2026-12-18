#!/bin/sh
# Gortex 가 연결된 worktree 에서 어떻게 답하는지 작은 저장소로 본다(docs/background.md 12절).
# main 을 색인해 두고 worktree 를 만든다. worktree 에서만 함수 하나(target)를 지우고 하나(added)를 더한다. target 을 부르는 파일은 두 worktree 에서 바이트까지 같다.
# worktree 에서 묻는다: 만든 직후에 그냥(글로, JSON 으로), 만든 직후에 --require-fresh 로, 덧씌운 뷰가 준비된 뒤에.
# 앞의 질의가 도는 사이에 뷰가 준비되면 뒤의 질의는 준비된 답을 받는다. 그래서 JSON 과 --require-fresh 의 결과는 돌릴 때마다 다를 수 있다.
# 사용: GORTEX=<실행 파일> sh measure/worktree-gortex.sh <작업 폴더>
#   빈 홈 폴더에서 사용 통계 전송을 끄고 돌리며, 띄운 데몬은 끝낸다. 작업 폴더는 지우고 새로 만든다.
#   작업 폴더의 경로가 길면 Gortex 가 홈 폴더 아래에 소켓을 열지 못한다(유닉스 소켓 경로 104바이트).
set -eu
: "${GORTEX:?}"
work=${1:?작업 폴더를 준다}/worktree-gortex
rm -rf "$work"
mkdir -p "$work/home"
main=$work/main wt=$work/wt
g() { GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -c user.name=measure -c user.email=measure@example.invalid -c init.defaultBranch=main "$@"; }
gortex() { HOME=$work/home DO_NOT_TRACK=1 "$GORTEX" "$@"; }
# callers <이름>: worktree 에서 그 이름을 부르는 곳을 묻고 답과 종료 상태를 찍는다. 남은 인자는 gortex 에 그대로 준다.
callers() {
  name=$1
  shift
  status=0
  (cd "$wt" && gortex --loading-wait 30s "$@" query callers "$name" --index "$wt" --format text 2> /dev/null) > "$work/answer" || status=$?
  grep -v store_sqlite "$work/answer" || true
  echo "(종료 상태 $status)"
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
  [ "$tries" -lt 600 ] || { echo "gortex: 데몬이 60초 안에 준비되지 않음"; exit 1; }
  sleep 0.1
done
gortex version | head -1
gortex track "$main" --wait --wait-timeout 2m > /dev/null 2>&1

g -C "$main" worktree add -q -b feature "$wt"
printf 'export function kept() {\n  return 2;\n}\nexport function added() {\n  return 3;\n}\n' > "$wt/src/lib.ts"
printf "import { added } from './lib';\nexport const more = () => added();\n" > "$wt/src/more.ts"
cmp -s "$main/src/app.ts" "$wt/src/app.ts"
gortex repos reconcile "$main" --index "$main" > /dev/null 2>&1

echo "== 만든 직후, 그냥 물음: target 을 부르는 곳 (worktree 에는 target 이 없다)"
callers target
echo "== 만든 직후, 같은 질의를 JSON 으로 받았을 때 답에 붙은 freshness 항목"
(cd "$wt" && gortex --loading-wait 30s query callers target --index "$wt" --format json 2> /dev/null) | sed -n '/"freshness"/,/}/p'
echo "== 만든 직후, --require-fresh 로 물음: target 을 부르는 곳"
callers target --require-fresh
tries=0
until gortex repos explain-view "$wt" --index "$main" 2> /dev/null | grep -q 'composed: true'; do
  tries=$((tries + 1))
  [ "$tries" -lt 300 ] || { echo "gortex: 덧씌운 뷰가 60초 안에 준비되지 않음"; gortex repos explain-view "$wt" --index "$main" 2>&1 | grep -v store_sqlite | sed -n '2,12p'; break; }
  sleep 0.2
done
for name in target kept added; do
  echo "== 덧씌운 뷰가 준비된 뒤: $name 을 부르는 곳"
  callers "$name"
done

pid=$(cat "$work/home/.gortex/cache/daemon.pid" 2> /dev/null || true)
gortex daemon stop > /dev/null 2>&1 || true
[ -z "$pid" ] || kill -9 "$pid" 2> /dev/null || true
rm -rf "$work"
