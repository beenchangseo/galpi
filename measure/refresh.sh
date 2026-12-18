#!/bin/sh
# Measures, through the engine, how long it takes to reflect edits: first index, file edit, config file edit, file add and delete.
# Then starts the server and asks over MCP, measuring from saving a file to receiving the new answer.
# Usage: measure/refresh.sh [repository name...]   default: outline vscode
# Needs: cargo, node, downloaded repositories (.corpus/). The originals are not edited; a copy (target/measure-refresh/) is. The copy is deleted at the end.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
work="$here/target/measure-refresh"
[ $# -gt 0 ] || set -- outline vscode
cargo build --release --quiet --example refresh --bin galpi --manifest-path "$here/Cargo.toml"
mkdir -p "$work"
for name in "$@"; do
  rm -rf "$work/$name"
  # On APFS, -c makes the copy share blocks instead of copying content. Other file systems do an ordinary copy.
  cp -Rc "$here/.corpus/$name" "$work/$name" 2>/dev/null || cp -R "$here/.corpus/$name" "$work/$name"
  "$here/target/release/examples/refresh" "$work/$name" "$work/$name.sqlite"
  # The file and name to edit when measuring through the server: the most-used export from the table above. The repository commit is pinned, so it does not change.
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
