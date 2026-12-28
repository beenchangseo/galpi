#!/bin/sh
# Builds the truth for one Go repository: call sites, imports, and the files the type checker read (format and counting contract are at the top of measure/truth-go/main.go).
# Usage: measure/truth-go.sh <repository folder> <output prefix>
#   Writes: <prefix>.truth.jsonl, <prefix>.imports.jsonl, <prefix>.files.jsonl, <prefix>.fields.jsonl (struct fields, for properties-compare.mjs), a summary on stderr
#           <prefix>.go.log lists every go command the truth tool ran during analysis.
# Needs: docker and the golang:1 image. The host does not need Go.
# The module cache and build cache live in TRUTH_GO_CACHE (default target/truth-go).
# TRUTH_GO_DOCKER holds extra arguments for docker run. Use it on small-memory machines for --memory, -e GOMEMLIMIT, -e TRUTH_GO_BATCH (packages loaded at once, default 40).
#
# The downloaded repository's code is never run and nothing is written to the repository (it is mounted read-only).
#   1. Fetch: with network on, only go mod download runs. Modules come from the proxy only; git is never run against repository URLs.
#   2. Analyze: with network off (--network none, GOPROXY=off), the truth tool is built and run. The module cache is read-only too.
#      - cgo is off (CGO_ENABLED=0) and no other toolchain is switched to (GOTOOLCHAIN=local). go.mod is not modified (-mod=readonly).
#      - The build configuration is linux/amd64 only.
#      - After the truth tool is built, the compiler, assembler, linker and cgo are replaced by shims that only answer their version. Calling them during analysis fails.
#      - The go command goes through a logging shim. If any command other than list and env runs, it fails.
# In repositories with go.work, the go command tries to rewrite go.work.sum (some repositories do not commit that file).
#   A copy with only the use paths made absolute is placed at /work in the container and pointed to by GOWORK, so writes go there.
#   ponytail: relative replace paths in go.work do not resolve. If such a repository comes up, rewrite the replace paths too.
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
      (cd "$(dirname "$mod")" && go mod download) || echo "could not fetch: $mod" >&2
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
    if [ -e /shim/built ]; then echo "build tools were called during analysis:" >&2; cat /shim/built >&2; exit 1; fi
    if grep -qv "^list \|^env " /shim/go.log; then echo "go commands other than list and env were called:" >&2; grep -v "^list \|^env " /shim/go.log >&2; exit 1; fi
    echo "  go commands: $(wc -l < /shim/go.log) (list and env only)" >&2
    exit $status'
echo "  $name: $(($(date +%s) - started))s" >&2
