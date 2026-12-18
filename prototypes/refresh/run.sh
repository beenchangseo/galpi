#!/bin/sh
# 시제품 2 를 돌린다: 처음 색인 → 파일 하나 수정과 되돌리기 → 다시 색인한 그래프와 대조. 끝에 변경 알림 시간을 잰다.
# 사용: run.sh [내려받은 저장소 폴더]   기본은 저장소 루트의 .corpus/ (먼저 ../import-resolve/fetch-corpus.sh)
# 필요: cargo. 내려받은 저장소의 파일은 고치지 않는다.
set -eu
here=$(cd "$(dirname "$0")" && pwd)
corpus=${1:-"$here/../../.corpus"}
out="$here/out"
mkdir -p "$out"
cargo build --release --quiet --manifest-path "$here/Cargo.toml"
for name in outline vscode; do
  "$here/target/release/refresh" "$corpus/$name" "$out/$name.sqlite"
done
echo
"$here/target/release/watch" "$out/watch-test"
