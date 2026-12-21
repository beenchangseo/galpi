#!/bin/sh
# Measures setup time and disk use when a new worktree starts from a sibling worktree's index.
# Measures the first index (main), a new worktree at the same commit (same, identical files), and a new worktree with edits (edited: an exported function appended to the first 20 files in sorted order, the next 2 deleted, 1 added).
# For each seeded worktree, the same files are indexed separately from scratch (--db) and the `galpi calls` and `galpi edges` outputs are compared byte for byte. If they differ or nothing was seeded, it exits non-zero and keeps the work folder.
# Usage: GALPI=<binary> [CODEGRAPH=<binary>] [GORTEX=<binary>] sh measure/worktree.sh <repository copy> <work folder>
#   With CODEGRAPH or GORTEX, the time that tool needs to get ready to answer in a new worktree is measured too. They run in an empty home folder with usage telemetry off, and leftover daemons are stopped.
#   For CodeGraph it is until `codegraph init -y` finishes in same.
#   Gortex indexes main first (`gortex track --wait`, limit CAP, default 15m). Linked worktrees created after that are not indexed separately; they are answered by overlaying main's graph (that tool's docs/worktrees.md).
#   So it measures from creating the worktree (g-same unchanged, g-edited with the same edits as edited) and running `gortex repos reconcile` until a query with `--require-fresh` succeeds. Daemon start-up is not included.
#   galpi is measured once more in the same sense: from creating the worktree (s-same, s-edited) and starting `galpi serve` until a query gets an answer that is not a refusal. Server start-up is included.
# Needs: git, python3, macOS (cp -c) or Linux (cp --reflink=auto). The repository copy is only read; nothing in it is run or modified.
# "private/alloc bytes": on macOS APFS, ATTR_CMNEXT_PRIVATESIZE (blocks shared with cloned files excluded); on Linux, allocated file blocks (`st_blocks * 512`) so non-CoW filesystems (ext4/overlayfs) show the real copy footprint.
# "free space" is the difference in free space on the work folder's volume before and after the index command. It means something only if nothing else writes to that volume, and can be negative when blocks of deleted files are freed late.
set -eu
: "${GALPI:?}"
src=${1:?pass a repository copy}
work=${2:?pass a work folder}/worktree
rm -rf "$work"
mkdir -p "$work"
main=$work/main same=$work/same edited=$work/edited
# Do not follow the copy's git config and hooks. Hooks of a downloaded repository are never run.
g() { GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -c user.name=measure -c user.email=measure@example.invalid -c init.defaultBranch=main -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"; }
fs_type() {
  if [ "$(uname)" = Darwin ]; then
    df -Y "$work" 2>/dev/null | awk 'NR == 2 { print $2 }' || echo darwin
  else
    stat -f -c %T "$work" 2>/dev/null || echo linux
  fi
}
# Block cloning (cp -c) only works within one volume. On another volume the whole copy is made.
if [ "$(uname)" != Darwin ]; then
  cp -R --reflink=auto "$src" "$main"
elif ! cp -c -R "$src" "$main" 2> /dev/null; then
  rm -rf "$main"
  cp -R "$src" "$main"
fi
# A .git file points to a repository elsewhere, and recorded other worktrees are outside the repository too. Both are dropped so neither is touched.
[ -d "$main/.git" ] || rm -f "$main/.git"
rm -rf "$main/.git/worktrees" "$main/.galpi" "$main/.codegraph"
[ -d "$main/.git" ] || g -C "$main" init -q
# Commit the current state, so the new worktrees have the same files as main even if there are uncommitted edits.
g -C "$main" add -A
g -C "$main" commit -q --allow-empty -m measure
free() { df -Pk "$work" | awk 'NR == 2 { print $4 }'; }
pages() {
  python3 -I -c '
import sys
a, b = (open(path, "rb") for path in sys.argv[1:3])
differ = 0
while True:
    x, y = a.read(4096), b.read(4096)
    if not x and not y:
        break
    differ += x != y
print(differ)' "$1" "$2"
}
# private <file>: APFS private bytes on macOS; allocated bytes (st_blocks * 512) on Linux.
private() {
  if [ "$(uname)" != Darwin ]; then
    python3 -I -c 'import os, sys; print(os.stat(sys.argv[1]).st_blocks * 512)' "$1"
    return
  fi
  python3 -I -c '
import ctypes, struct, sys
class AttrList(ctypes.Structure):
    _fields_ = [(name, kind) for name, kind in zip("bitmapcount reserved commonattr volattr dirattr fileattr forkattr".split(), [ctypes.c_ushort, ctypes.c_uint16] + [ctypes.c_uint32] * 5)]
want, buf = AttrList(5, 0, 0, 0, 0, 0, 0x8), ctypes.create_string_buffer(16)
if ctypes.CDLL(None).getattrlist(sys.argv[1].encode(), ctypes.byref(want), buf, 16, 0x20) != 0:
    print("-")
else:
    print(struct.unpack_from("=Iq", buf)[1])' "$1"
}
rows=""
# index <name> <worktree>: indexes at the default index location and adds one line to rows.
index() {
  before=$(free)
  if [ -x /usr/bin/time ]; then
    /usr/bin/time -p "$GALPI" index --root "$2" 2> "$work/$1.log"
    seconds=$(awk '/^real/ { print $2 }' "$work/$1.log")
  else
    seconds=$(python3 -I -c '
import subprocess, sys, time
t0 = time.monotonic()
with open(sys.argv[3], "w") as err:
    subprocess.run([sys.argv[1], "index", "--root", sys.argv[2]], check=True, stderr=err)
print(f"{time.monotonic() - t0:.2f}")' "$GALPI" "$2" "$work/$1.log")
  fi
  after=$(free)
  grep -v -e '^real' -e '^user' -e '^sys' "$work/$1.log" >&2 || true
  seed_ms=$(sed -n 's/.*starting from the index of .* (\([0-9]*\) ms).*/\1/p' "$work/$1.log" | head -n 1)
  [ -n "$seed_ms" ] || seed_ms=-
  db=$2/.galpi/index.sqlite
  if [ "$1" = main ]; then differ=-; else differ=$(pages "$main/.galpi/index.sqlite" "$db"); fi
  rows="$rows$1 $seconds $seed_ms $(wc -c < "$db" | tr -d ' ') $differ $((before - after))
"
}
failed=0
# seeded <name> <worktree>: checks that the index was seeded and compares output with a separate index built from scratch.
seeded() {
  if ! grep -q 'starting from the index of' "$work/$1.log"; then
    echo "$1: did not start from a sibling worktree's index" >&2
    failed=1
  fi
  "$GALPI" index --root "$2" --db "$work/$1-fresh.sqlite" 2> /dev/null
  for what in calls edges; do
    "$GALPI" "$what" --root "$2" > "$work/$1.$what"
    "$GALPI" "$what" --root "$2" --db "$work/$1-fresh.sqlite" > "$work/$1-fresh.$what"
    if cmp -s "$work/$1.$what" "$work/$1-fresh.$what"; then echo "$1: $what same as indexing from scratch"; else echo "$1: $what differs ($work/$1.$what)"; failed=1; fi
  done
}

echo "os: $(uname -s) $(uname -m), fs: $(fs_type)"
echo "load: $(uptime)"
index main "$main"
g -C "$main" worktree add -q --detach "$same"
index same "$same"
g -C "$main" worktree add -q --detach "$edited"
# edit <worktree>: appends an exported function to the first 20 files in sorted order, deletes the next 2, adds 1.
edit() {
  files=$(g -C "$1" ls-files -- '*.ts' '*.tsx' '*.py' '*.go' '*.java' | grep -v -e '\.d\.ts$' -e '_test\.go$' -e 'package-info\.java$' -e 'module-info\.java$' | LC_ALL=C sort)
  echo "$files" | head -20 | awk '{ print NR " " $0 }' | while read -r n rel; do
    case "$rel" in
      *.py) printf '\n\ndef measure_added_%s():\n    pass\n' "$n" >> "$1/$rel" ;;
      *.go) printf '\nfunc MeasureAdded%s() int { return %s }\n' "$n" "$n" >> "$1/$rel" ;;
      *.java)
        python3 -I -c '
import re, sys
p, n = sys.argv[1], sys.argv[2]
txt = open(p, encoding="utf-8", errors="replace").read()
out = re.sub(r"\}\s*$", f"\n    public static int measureAdded{n}() {{ return {n}; }}\n}}\n", txt, count=1)
open(p, "w", encoding="utf-8").write(out)' "$1/$rel" "$n" ;;
      *) printf '\nexport function measureAdded%s() {}\n' "$n" >> "$1/$rel" ;;
    esac
  done
  echo "$files" | sed -n '21,22p' | while IFS= read -r rel; do rm "$1/$rel"; done
  first=$(echo "$files" | head -1)
  case "$first" in
    *.py) printf 'def measure_new():\n    pass\n' > "$1/measure_new.py" ;;
    *.go)
      dir=$(dirname "$first")
      pkg=$(awk '/^package [A-Za-z0-9_]+/ { print $2; exit }' "$1/$first")
      printf 'package %s\n\nfunc MeasureNew() int { return 1 }\n' "${pkg:-main}" > "$1/$dir/measure_new.go" ;;
    *.java)
      dir=$(dirname "$first")
      pkg=$(sed -n 's/^\(package [A-Za-z0-9_.]*;\).*/\1/p' "$1/$first" | head -n 1)
      printf '%s\npublic class MeasureNewHost { public static int measureNew() { return 1; } }\n' "$pkg" > "$1/$dir/MeasureNewHost.java" ;;
    *) printf 'export function measureNew() {}\n' > "$1/measure-new.ts" ;;
  esac
}
edit "$edited"
index edited "$edited"
echo "load: $(uptime)"
printf '%-8s %8s %8s %14s %16s %14s %12s\n' worktree s 'seed ms' 'index bytes' 'private/alloc' 'differing 4KiB' 'free KiB'
printf '%s' "$rows" | while read -r name seconds seed_ms bytes differ freed; do
  printf '%-8s %8s %8s %14s %16s %14s %12s\n' "$name" "$seconds" "$seed_ms" "$bytes" "$(private "$work/$name/.galpi/index.sqlite")" "$differ" "$freed"
done
echo "differing 4KiB pages are compared with main's index file. Pages rewritten with the same content are not counted, so this is a lower bound on private blocks."
seeded same "$same"
seeded edited "$edited"

# served <name> <name to find>: from starting the server in a new worktree to the query's answer. This is the path an agent takes. No index command runs first.
# While the server copies in and syncs a sibling worktree's index it refuses queries (not_ready). Records the time to the first non-refusal answer and to the first answer without the refreshing mark. Asks again every 0.02s.
served() {
  python3 -I - "$GALPI" "$work/$1" "$2" << 'EOF'
import json, subprocess, sys, time
binary, root, name = sys.argv[1:]
began = time.time()
server = subprocess.Popen([binary, "serve"], cwd=root, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=open(root + ".serve.log", "w"), text=True)
def send(message):
    server.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
    server.stdin.flush()
def ask(number, method, params):
    send({"id": number, "method": method, "params": params})
    while True:
        message = json.loads(server.stdout.readline())
        if message.get("id") == number:
            return message["result"]
ask(0, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "measure", "version": "0"}})
send({"method": "notifications/initialized"})
asked, refused, answered = 0, 0, None
while True:
    asked += 1
    result = ask(asked, "tools/call", {"name": "find_symbol", "arguments": {"name": name}})
    lines = result["content"][0]["text"].splitlines()
    if result.get("isError"):
        if not any(line.startswith("error not_ready") for line in lines[:3]):
            sys.exit("\n".join(lines))
        refused += 1
    else:
        answered = answered or time.time() - began
        if not (len(lines) > 1 and lines[1].startswith("refreshing: ")):
            break
    time.sleep(0.02)
settled = time.time() - began
server.kill()
found = "yes" if any(name in line for line in lines[1:] if not line.startswith("no definition")) else "no"
donor = [line.split(" of ", 1)[1].split(" (")[0].rsplit("/", 1)[1] for line in open(root + ".serve.log") if "starting from the index of" in line]
print(f"galpi server ({root.rsplit('/', 1)[1]}): first non-refusal answer {answered:.2f}s, answer without refreshing mark {settled:.2f}s ({refused} refusals), {name} in answer: {found}, seeded from {donor[0] if donor else 'none'}")
EOF
}
# The name to ask for is the function in the file edit adds. It must be absent from the unedited worktree's answer and present in the edited one's.
if [ -e "$edited/measure_new.py" ]; then
  added=measure_new
elif [ -n "$(find "$edited" -name measure_new.go -print -quit)" ]; then
  added=MeasureNew
else
  added=measureNew
fi
g -C "$main" worktree add -q --detach "$work/s-same"
served s-same "$added"
g -C "$main" worktree add -q --detach "$work/s-edited"
edit "$work/s-edited"
served s-edited "$added"

if [ -n "${CODEGRAPH:-}" ]; then
  mkdir -p "$work/h-codegraph"
  HOME=$work/h-codegraph DO_NOT_TRACK=1 CODEGRAPH_TELEMETRY=0 CODEGRAPH_NO_UPDATE_CHECK=1 /usr/bin/time -p "$CODEGRAPH" init -y "$same" > "$work/codegraph.log" 2>&1 || echo "codegraph: failed ($work/codegraph.log)"
  echo "codegraph init (same): $(awk '/^real/ { print $2 }' "$work/codegraph.log")s"
  pid=$(sed -n 's/.*"pid": *\([0-9]*\).*/\1/p' "$same/.codegraph/daemon.pid" 2> /dev/null || true)
  [ -z "$pid" ] || kill "$pid" 2> /dev/null || true
fi
if [ -n "${GORTEX:-}" ]; then
  mkdir -p "$work/h-gortex"
  gortex() { HOME=$work/h-gortex DO_NOT_TRACK=1 "$GORTEX" "$@"; }
  stored() { du -sk "$work/h-gortex/.gortex/store" 2> /dev/null | awk '{ print $1 }'; }
  now() { python3 -I -c 'import time; print(time.time())'; }
  gortex daemon start --detach > /dev/null 2>&1
  tries=0
  until gortex daemon status 2> /dev/null | grep -Eq 'state[[:space:]]+ready'; do
    tries=$((tries + 1))
    [ "$tries" -lt 600 ] || { echo "gortex: daemon not ready within 60s"; break; }
    sleep 0.1
  done
  HOME=$work/h-gortex DO_NOT_TRACK=1 /usr/bin/time -p "$GORTEX" track "$main" --wait --wait-timeout "${CAP:-15m}" > "$work/gortex.log" 2>&1 || echo "gortex: indexing main failed ($work/gortex.log)"
  echo "gortex track --wait (main): $(awk '/^real/ { print $2 }' "$work/gortex.log")s, store $(stored) KiB"
  # fresh <name> <name to find>: until a query with --require-fresh succeeds in the new worktree. If not ready, that query returns exit status 4; then wait 0.2s and ask again (limit 5 minutes). On outline one query took 1-4s to return (elapsed time divided by attempts), so that is the resolution of the measured value.
  # Meanwhile, queries without --require-fresh are answered from main's graph (that tool's `gortex guide views`). Whether the name to find is in the answer is recorded too.
  fresh() {
    before=$(stored)
    began=$(now)
    gortex repos reconcile "$main" --index "$main" > /dev/null 2>&1
    tries=0
    until (cd "$work/$1" && gortex --loading-wait 60s --require-fresh query symbol "$2" --index "$work/$1" > "$work/$1.gortex" 2>&1); do
      tries=$((tries + 1))
      [ "$tries" -lt 1500 ] || { echo "gortex: $1 not ready within 5 minutes ($work/$1.gortex)"; failed=1; break; }
      sleep 0.2
    done
    took=$(python3 -I -c 'import sys, time; print(f"{time.time() - float(sys.argv[1]):.2f}")' "$began")
    if grep -q "::$2 " "$work/$1.gortex"; then seen=yes; else seen=no; fi
    echo "gortex new worktree ($1): $took s ($tries retries), $2 in answer: $seen, store folder grew by $(($(stored) - before)) KiB"
  }
  g -C "$main" worktree add -q --detach "$work/g-same"
  fresh g-same "$added"
  g -C "$main" worktree add -q --detach "$work/g-edited"
  edit "$work/g-edited"
  fresh g-edited "$added"
  pid=$(cat "$work/h-gortex/.gortex/cache/daemon.pid" 2> /dev/null || true)
  gortex daemon stop > /dev/null 2>&1 || true
  [ -z "$pid" ] || kill -9 "$pid" 2> /dev/null || true
fi

if [ "$failed" != 0 ]; then
  echo "keeping the work folder: $work" >&2
  exit 1
fi
rm -rf "$work"
