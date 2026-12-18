#!/bin/sh
# 측정에 쓰는 공개 저장소를 고정한 커밋의 묶음 파일로 내려받아 푼다. git 기록은 받지 않는다.
# 사용: fetch-corpus.sh [받을 폴더] [목록 파일]   기본은 저장소 루트의 .corpus/ 와 이 폴더의 corpus.txt
set -eu
here=$(cd "$(dirname "$0")" && pwd)
dest=${1:-"$here/../../.corpus"}
list=${2:-"$here/corpus.txt"}
mkdir -p "$dest"
while read -r name repo sha link; do
  case "$name" in ''|'#'*) continue ;; esac
  d="$dest/$name"
  if [ -f "$d/.sha" ] && [ "$(cat "$d/.sha")" = "$sha" ]; then echo "있음 $name"; continue; fi
  mkdir -p "$d"
  # 에이전트 지침 파일은 풀지 않는다. 내려받은 코드는 읽기만 하는 자료다.
  curl -fsSL "https://codeload.github.com/$repo/tar.gz/$sha" |
    tar -xz -C "$d" --strip-components 1 --exclude 'CLAUDE.md' --exclude 'AGENTS.md' --exclude '.claude' --exclude '.cursor'
  [ "${link:-}" = link ] && node "$here/link-workspaces.mjs" "$d"
  echo "$sha" > "$d/.sha"
  echo "받음 $name $sha"
done < "$list"
