#!/bin/sh
# Downloads the public repositories used for measurement as archives of pinned commits and unpacks them. No git history is fetched.
# Usage: [ONLY="name1 name2"] fetch-corpus.sh [destination folder] [list file]   default: .corpus/ at the repository root and measure/corpus/typescript.txt
set -eu
here=$(cd "$(dirname "$0")" && pwd)
dest=${1:-"$here/../.corpus"}
list=${2:-"$here/corpus/typescript.txt"}
mkdir -p "$dest"
while read -r name repo sha link; do
  case "$name" in ''|'#'*) continue ;; esac
  case " ${ONLY:-$name} " in *" $name "*) ;; *) continue ;; esac
  d="$dest/$name"
  if [ -f "$d/.sha" ] && [ "$(cat "$d/.sha")" = "$sha" ]; then echo "have $name"; continue; fi
  mkdir -p "$d"
  # Agent instruction files are not unpacked. Downloaded code is read-only material.
  curl -fsSL "https://codeload.github.com/$repo/tar.gz/$sha" |
    tar -xz -C "$d" --strip-components 1 --exclude 'CLAUDE.md' --exclude 'AGENTS.md' --exclude '.claude' --exclude '.cursor'
  [ "${link:-}" = link ] && node "$here/link-workspaces.mjs" "$d"
  echo "$sha" > "$d/.sha"
  echo "fetched $name $sha"
done < "$list"
