#!/bin/sh
# 수정 뒤 반영 시간을 엔진으로 잰다(docs/design.md 5절): 처음 색인, 파일 수정, 설정 파일 수정, 파일 추가와 삭제.
# 그다음 서버를 띄워 MCP 로 물으며, 파일을 저장한 때부터 새 답이 올 때까지를 잰다.
# 사용: measure/refresh.sh [저장소 이름...]   기본은 outline vscode
# 필요: cargo, node, 내려받은 저장소(.corpus/). 원본은 고치지 않고 복사본(target/measure-refresh/)을 고친다. 끝나면 복사본을 지운다.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
work="$here/target/measure-refresh"
[ $# -gt 0 ] || set -- outline vscode
cargo build --release --quiet --example refresh --bin galpi --manifest-path "$here/Cargo.toml"
mkdir -p "$work"
for name in "$@"; do
  rm -rf "$work/$name"
  # APFS 에서는 -c 가 내용을 베끼지 않고 같은 블록을 가리키게 한다. 다른 파일 시스템에서는 보통 복사가 된다.
  cp -Rc "$here/.corpus/$name" "$work/$name" 2>/dev/null || cp -R "$here/.corpus/$name" "$work/$name"
  "$here/target/release/examples/refresh" "$work/$name" "$work/$name.sqlite"
  # 서버로 잴 때 고칠 파일과 이름. 위 표에서 가장 많이 쓰이는 내보내기로 나온 것이다. 저장소의 커밋을 고정해 두어 바뀌지 않는다.
  case "$name" in
    outline) probe="shared/styles/index.ts s" ;;
    vscode) probe="src/vs/base/common/uri.ts URI" ;;
    *) probe="" ;;
  esac
  if [ -n "$probe" ]; then
    # shellcheck disable=SC2086
    node "$here/measure/served.mjs" "$here/target/release/galpi" "$work/$name" "$work/$name.sqlite" $probe
  fi
  rm -f "$work/$name.sqlite" "$work/$name.sqlite-wal" "$work/$name.sqlite-shm"
  rm -rf "$work/$name"
done
