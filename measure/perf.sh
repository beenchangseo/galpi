#!/bin/sh
# galpi 와 다른 도구(CodeGraph, Gortex, Madar)의 성능을 같은 저장소에서 나란히 잰다: 처음 색인 시간, 최대 메모리, 색인 크기, 질의 시간, 수정 반영 시간.
# 사용: GALPI=<실행 파일> CODEGRAPH=<실행 파일> GORTEX=<실행 파일> MADAR=<실행 파일> [TSGO=<tsgo 가 든 폴더>] [RUNS=5] [CAP=900] sh measure/perf.sh <결과 폴더> [저장소 이름...]
#   RUNS 는 처음 색인을 재는 횟수, CAP 은 도구 실행 하나의 한도(초)다. 한도를 넘긴 실행은 죽이고 DNF 로 적는다.
#   TSGO 를 주면 Gortex 를 TypeScript 언어 서버(tsgo)를 붙인 구성(gortex-lsp)으로도 잰다.
#   GALPI_BASE=<앞 판의 실행 파일> 을 주면 그것도 같은 차례에 재서(galpi-base) 판 사이의 차이를 같은 부하에서 본다.
#   TOOLS="galpi madar" 처럼 주면 그 도구만 잰다(galpi, galpi-base, codegraph, gortex, gortex-lsp, madar).
#   SYMBOLS="이름@파일 이름@파일" 을 주면 정해 둔 기호 대신 그것을 묻는다(저장소 하나만 잴 때). QUERY_ONLY=1 이면 질의까지만 재고 수정 반영은 건너뛴다.
#   POLL_MS=2 처럼 주면 띄운 서버의 수정 반영을 그 간격으로 묻는다(기본 20). 도구의 질의가 짧으면 20ms 간격의 어느 칸에 걸리느냐로 값이 갈린다.
#   저장소 이름을 주지 않으면 여섯을 작은 것부터 잰다. vscode 는 도구 하나가 메모리와 디스크를 수십 GB 쓸 수 있다.
# 필요: node 24(node:sqlite), macOS(/usr/bin/time -l), 내려받은 저장소(.corpus/ 또는 CORPUS=<폴더>). 도구는 미리 받아 둔다. 설치도 빌드도 하지 않는다.
# 내려받은 저장소에는 쓰지 않는다. 결과 폴더 안에 도구마다 복사본(work/)과 빈 홈 폴더(h/)를 만들고, 사용 통계 전송은 끈다.
# 결과는 <결과 폴더>/perf.md 와 perf.json 이다. 도구가 낸 출력은 logs/ 에 둔다. 복사본과 색인은 도구 하나를 다 재면 지운다.
# 다른 일이 돌고 있는 기계에서 잰 시간은 결과로 쓰지 않는다. 시작과 끝의 부하(uptime)가 결과에 적힌다.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
: "${GALPI:?}" "${CODEGRAPH:?}" "${GORTEX:?}" "${MADAR:?}"
out=${1:?결과 폴더를 준다}
shift
[ $# -gt 0 ] || set -- shadcn-admin vue-core nest-linked outline immich vscode
export CORPUS="${CORPUS:-$here/../.corpus}"
mkdir -p "$out"
node --no-warnings "$here/perf.mjs" --self-check
exec node --no-warnings --max-old-space-size=8192 "$here/perf.mjs" "$out" "$@"
