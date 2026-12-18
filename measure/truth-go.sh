#!/bin/sh
# Go 저장소 하나의 정답을 만든다: 호출하는 곳, import, 타입 검사기가 읽은 파일(measure/truth-go/main.go 맨 위에 꼴과 세는 계약이 있다).
# 사용: measure/truth-go.sh <저장소 폴더> <결과 앞머리>
#   쓰는 것: <앞머리>.truth.jsonl, <앞머리>.imports.jsonl, <앞머리>.files.jsonl, 표준 오류에 요약
#           <앞머리>.go.log 는 분석 중에 정답 도구가 부른 go 명령 전부다.
# 필요: docker, golang:1 이미지. 호스트에는 Go 가 없어도 된다.
# 모듈 캐시와 빌드 캐시는 TRUTH_GO_CACHE(기본 target/truth-go)에 둔다.
# TRUTH_GO_DOCKER 는 docker run 에 덧붙일 인자다. 메모리가 작은 장비에서 --memory, -e GOMEMLIMIT, -e TRUTH_GO_BATCH(한 번에 올리는 패키지 수, 기본 40)를 줄 때 쓴다.
#
# 내려받은 저장소의 코드는 실행하지 않고, 저장소에는 아무것도 쓰지 않는다(읽기 전용으로 붙인다).
#   1. 받기: 네트워크를 켜고 go mod download 만 한다. 프록시에서만 받고 저장소 주소로 git 을 돌리지 않는다.
#   2. 분석: 네트워크를 끄고(--network none, GOPROXY=off) 정답 도구를 짓고 돌린다. 모듈 캐시도 읽기 전용이다.
#      - cgo 를 끄고(CGO_ENABLED=0) 다른 툴체인으로 갈아타지 않는다(GOTOOLCHAIN=local). go.mod 는 고치지 않는다(-mod=readonly).
#      - 빌드 설정은 linux/amd64 하나다.
#      - 정답 도구를 지은 뒤 컴파일러, 어셈블러, 링커, cgo 를 판 번호만 답하는 껍데기로 바꾼다. 분석 중에 불리면 실패한다.
#      - go 명령은 기록하는 껍데기를 거친다. list 와 env 밖의 명령이 불렸으면 실패한다.
# go.work 가 있는 저장소에서는 go 명령이 go.work.sum 을 고쳐 쓰려 한다(그 파일을 커밋하지 않는 저장소가 있다).
#   컨테이너 안 /work 에 use 경로만 절대 경로로 바꾼 사본을 두고 GOWORK 로 가리켜, 그쪽에 쓰게 한다.
#   ponytail: go.work 의 replace 가 상대 경로면 풀리지 않는다. 그런 저장소가 나오면 replace 경로도 같이 바꾼다.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$1" && pwd -P)
mkdir -p "$(dirname "$2")"
out=$(cd "$(dirname "$2")" && pwd -P)
name=$(basename "$2")
cache=${TRUTH_GO_CACHE:-"$here/target/truth-go"}
mkdir -p "$cache/mod" "$cache/build"
started=$(date +%s)
workspace='
    set -eu
    if [ -f /repo/go.work ]; then
      mkdir /work
      cp /repo/go.work /work/go.work
      if [ -f /repo/go.work.sum ]; then cp /repo/go.work.sum /work/go.work.sum; fi
      for use in $(go work edit -json /work/go.work | sed -n "s/.*\"DiskPath\": \"\(.*\)\".*/\1/p"); do
        case "$use" in
          /*) continue ;;
          .) to=/repo ;;
          *) to="/repo/${use#./}" ;;
        esac
        go work edit -dropuse="$use" -use="$to" /work/go.work
      done
      export GOWORK=/work/go.work
    fi'

# shellcheck disable=SC2086
docker run --rm ${TRUTH_GO_DOCKER:-} \
  -v "$repo":/repo:ro -v "$here/measure/truth-go":/tool:ro -v "$cache/mod":/go/pkg/mod \
  -e GOFLAGS=-modcacherw -e GOPROXY=https://proxy.golang.org -e GOTOOLCHAIN=local -e CGO_ENABLED=0 \
  golang:1 sh -c "$workspace"'
    cd /tool && GOWORK=off go mod download
    find /repo -name ".?*" -prune -o -name go.mod -print | sort | while read -r mod; do
      (cd "$(dirname "$mod")" && go mod download) || echo "받지 못함: $mod" >&2
    done'

# shellcheck disable=SC2086
docker run --rm --network none ${TRUTH_GO_DOCKER:-} \
  -v "$repo":/repo:ro -v "$here/measure/truth-go":/tool:ro -v "$cache/mod":/go/pkg/mod:ro -v "$cache/build":/root/.cache/go-build -v "$out":/out \
  -e GOFLAGS=-mod=readonly -e GOPROXY=off -e GOSUMDB=off -e GOTOOLCHAIN=local -e CGO_ENABLED=0 -e GOPACKAGESDRIVER=off -e NAME="$name" \
  golang:1 sh -c "$workspace"'
    cd /tool && GOWORK=off go build -o /usr/local/bin/truth-go .
    tools=$(go env GOTOOLDIR)
    mkdir -p /shim/real
    for tool in compile asm link cgo; do
      mv "$tools/$tool" /shim/real/
      printf "#!/bin/sh\n[ \"\$*\" = -V=full ] && exec /shim/real/%s -V=full\necho \"\$0 \$*\" >> /shim/built\nexit 1\n" "$tool" > "$tools/$tool"
      chmod +x "$tools/$tool"
    done
    printf "#!/bin/sh\necho \"\$*\" >> /shim/go.log\nexec %s \"\$@\"\n" "$(command -v go)" > /shim/go
    chmod +x /shim/go
    status=0
    : > /shim/go.log
    PATH=/shim:$PATH GOOS=linux GOARCH=amd64 truth-go /repo "/out/$NAME" || status=$?
    cp /shim/go.log "/out/$NAME.go.log"
    if [ -e /shim/built ]; then echo "분석 중에 빌드 도구가 불렸다:" >&2; cat /shim/built >&2; exit 1; fi
    if grep -qv "^list \|^env " /shim/go.log; then echo "list, env 밖의 go 명령이 불렸다:" >&2; grep -v "^list \|^env " /shim/go.log >&2; exit 1; fi
    echo "  go 명령 $(wc -l < /shim/go.log)번(list, env 뿐)" >&2
    exit $status'
echo "  $name: $(($(date +%s) - started))초" >&2
