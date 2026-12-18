#!/bin/sh
# 다른 도구(CodeGraph, Gortex, Madar)의 호출 연결을 galpi 와 같은 정답으로 대조한다(docs/background.md 9절).
# 사용: CODEGRAPH=<실행 파일> GORTEX=<실행 파일> MADAR=<실행 파일> [TSGO=<tsgo 가 든 폴더>] sh measure/others.sh [결과 폴더] [저장소 이름...]
#   먼저 measure/calls.sh 를 돌린다. 컴파일러의 답과 galpi 의 답(target/measure-calls/)을 거기서 읽는다.
#   도구는 미리 받아 둔다. TSGO 를 주면 Gortex 를 TypeScript 언어 서버(tsgo)를 붙인 구성으로도 한 번 더 잰다.
#   PYTHON=1 이면 Python 저장소를 잰다(먼저 PYTHON=1 measure/calls.sh). 언어 서버를 붙인 구성은 PYRIGHT=<pyright-langserver 가 든 폴더> 로 준다.
#   GO=1 이면 Go 저장소를 잰다(먼저 GO=1 measure/calls.sh). 언어 서버를 붙인 구성은 GOPLS=<gopls 와 go 가 든 폴더> 로 준다.
#   GORTEX_WAIT=<초> 는 Gortex 가 뒤에서 하는 확정을 기다리는 시간이다(기본 60). DUMPS=keep 이면 이미 뽑아 둔 도구의 답을 그대로 쓰고 표만 다시 낸다.
#   끝에 measure/others-cells.py 로 표를 읽으면 엔진이 다른 도구보다 나쁜 칸을 센다.
# 내려받은 저장소에는 쓰지 않는다. 도구마다 복사본을 만들어 그 안에 색인하게 한다.
# 도구의 설정과 저장소는 결과 폴더 안의 빈 홈 폴더에 두고, 사용 통계 전송은 끈다.
# vscode 는 도구 하나가 메모리를 몇 GB 씩 쓴다. 이 스크립트는 도구를 하나씩 차례로 돌린다.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
if [ -n "${GO:-}" ]; then list=go-import suffix=-go lsp=${GOPLS:-} server=gopls
elif [ -n "${PYTHON:-}" ]; then list=python-import suffix=-python lsp=${PYRIGHT:-} server=pyright
else list=import-resolve suffix= lsp=${TSGO:-} server=tsgo; fi
calls="$root/target/measure-calls$suffix"
out=${1:-"$root/target/measure-others$suffix"}
[ $# -gt 0 ] && shift
names=${*:-$(grep -v '^#' "$root/prototypes/$list/corpus.txt" | awk 'NF && $1 != "nest" { print $1 }')}
mkdir -p "$out/home"
export DO_NOT_TRACK=1 CODEGRAPH_TELEMETRY=0 CODEGRAPH_NO_UPDATE_CHECK=1

copy() { # 도구 이름, 저장소 이름
  [ -d "$out/$1/$2" ] || { mkdir -p "$out/$1" && cp -R "$root/.corpus/$2" "$out/$1/$2"; }
}
gortex() { # 구성 이름, 저장소 이름들. 구성마다 서버를 따로 띄운다.
  variant=$1; shift
  [ "${DUMPS:-}" != keep ] || return 0
  mkdir -p "$out/home-$variant"
  HOME="$out/home-$variant" "$GORTEX" daemon start --detach
  trap 'HOME="$out/home-$variant" "$GORTEX" daemon stop || true' EXIT # 중간에 실패해도 서버를 남기지 않는다
  for name in "$@"; do
    copy "$variant" "$name"
    # 서버가 막 떠서 준비가 덜 됐으면 track 을 거절한다. 될 때까지 1분 동안 다시 한다.
    tries=0
    until HOME="$out/home-$variant" "$GORTEX" track "$out/$variant/$name"; do
      tries=$((tries + 1))
      [ "$tries" -lt 30 ] || exit 1
      sleep 2
    done
  done
  # ponytail: 언어 서버가 뒤에서 하는 확정이 끝나기를 정해진 시간만 기다린다. 큰 저장소에서 모자라면 서버 로그의 완료 줄을 보고 기다리게 바꾼다.
  sleep "${GORTEX_WAIT:-60}"
  for name in "$@"; do
    HOME="$out/home-$variant" "$GORTEX" export "$out/$variant/$name" --repo "$name" --format graphml --out "$out/$variant/$name.graphml"
    node --max-old-space-size=8192 "$here/others-dump.mjs" gortex "$out/$variant/$name.graphml" "$out/$variant.$name.jsonl"
  done
  HOME="$out/home-$variant" "$GORTEX" daemon stop
  trap - EXIT
}

for name in $names; do
  node --max-old-space-size=8192 "$here/others-dump.mjs" galpi "$calls/$name.calls.jsonl" "$out/galpi.$name.jsonl"
  node --max-old-space-size=8192 "$here/others-dump.mjs" galpi-all "$calls/$name.calls.jsonl" "$out/galpi-all.$name.jsonl"
  [ "${DUMPS:-}" != keep ] || continue
  copy codegraph "$name"
  HOME="$out/home" "$CODEGRAPH" init -y "$out/codegraph/$name"
  node --max-old-space-size=8192 "$here/others-dump.mjs" codegraph "$out/codegraph/$name/.codegraph/codegraph.db" "$out/codegraph.$name.jsonl"
  copy madar "$name"
  # Madar 0.33.1 은 vscode 에서 기본 메모리 한도로, home-assistant 에서 호출 스택 한도로 끝나지 않았다. 실패해도 나머지를 잰다.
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
  # 답을 내지 못한 도구는 표에서 뺀다(끝나지 않은 색인, DUMPS=keep 인데 뽑아 둔 것이 없는 도구).
  set -- "galpi=$out/galpi.$name.jsonl" "galpi+후보=$out/galpi-all.$name.jsonl"
  for tool in codegraph madar; do
    [ ! -s "$out/$tool.$name.jsonl" ] || set -- "$@" "$tool=$out/$tool.$name.jsonl"
  done
  [ ! -s "$out/gortex.$name.jsonl" ] || set -- "$@" "gortex=$out/gortex.$name.jsonl" "gortex(확실)=$out/gortex.$name.jsonl@$sure"
  [ -z "$lsp" ] || [ ! -s "$out/gortex-lsp.$name.jsonl" ] || set -- "$@" "gortex+$server=$out/gortex-lsp.$name.jsonl" "gortex+$server(확실)=$out/gortex-lsp.$name.jsonl@$sure"
  echo "## $name"
  node --max-old-space-size=8192 "$here/others-compare.mjs" "$calls/$name.truth.jsonl" "$out/diff-$name" "$@"
done
