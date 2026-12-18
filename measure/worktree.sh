#!/bin/sh
# 새 worktree 가 옆 worktree 의 색인에서 시작할 때 준비 시간과 디스크를 잰다(docs/design.md 4절).
# 처음 색인(main), 같은 커밋의 새 worktree(same, 파일이 같음), 파일을 고친 새 worktree(edited: 정렬한 앞 20개 파일 끝에 내보내는 함수를 붙이고, 그다음 2개를 지우고, 1개를 더함)를 잰다.
# 옮겨 온 worktree 마다 같은 파일을 처음부터 따로(--db) 색인해 `galpi calls`, `galpi edges` 출력을 바이트까지 견준다. 다르거나 옮겨 오지 않았으면 0 이 아닌 값으로 끝나고 작업 폴더를 남긴다.
# 사용: GALPI=<실행 파일> [CODEGRAPH=<실행 파일>] [GORTEX=<실행 파일>] sh measure/worktree.sh <저장소 복사본> <작업 폴더>
#   CODEGRAPH, GORTEX 를 주면 그 도구가 새 worktree 를 답할 준비를 하는 시간도 잰다. 빈 홈 폴더에서 사용 통계 전송을 끄고 돌리며, 남긴 데몬은 끝낸다.
#   CodeGraph 는 same 에서 `codegraph init -y` 가 끝날 때까지다.
#   Gortex 는 main 을 먼저 색인해 둔다(`gortex track --wait`, 한도 CAP 기본 15m). 그 뒤에 만든 연결된 worktree 는 따로 색인하지 않고 main 의 그래프에 덧씌워 답한다(그 도구의 docs/worktrees.md).
#   그래서 worktree 를 새로 만들고(g-same 은 그대로, g-edited 는 edited 와 같은 수정) `gortex repos reconcile` 을 한 때부터 `--require-fresh` 로 물은 질의가 성공할 때까지를 잰다. 데몬을 띄우는 시간은 넣지 않는다.
#   galpi 도 같은 뜻으로 한 번 더 잰다. worktree 를 새로 만들고(s-same, s-edited) `galpi serve` 를 띄운 때부터 질의가 거절이 아닌 답을 줄 때까지다. 서버를 띄우는 시간이 든다.
# 필요: git, python3, macOS(cp -c) 또는 Linux(cp --reflink=auto). 저장소 복사본은 읽기만 한다. 그 안의 것은 실행하지도 고치지도 않는다.
# 결과의 "따로 쓰는 바이트" 는 그 색인 파일을 지우면 풀리는 바이트다. 블록을 복제한 다른 파일과 함께 쓰는 블록은 세지 않는다. APFS 에서만 읽는다(getattrlist 의 ATTR_CMNEXT_PRIVATESIZE). 세 worktree 를 다 색인한 뒤에 읽는다.
# "빈 공간" 은 색인 명령 앞뒤에 본 작업 폴더 볼륨의 빈 공간 차이다. 그 볼륨에 다른 일이 쓰지 않을 때만 뜻이 있고, 지운 파일의 블록이 늦게 풀리면 음수도 나온다.
set -eu
: "${GALPI:?}"
src=${1:?저장소 복사본을 준다}
work=${2:?작업 폴더를 준다}/worktree
rm -rf "$work"
mkdir -p "$work"
main=$work/main same=$work/same edited=$work/edited
# 복사본의 git 설정과 훅을 따르지 않는다. 받은 저장소의 훅은 실행하지 않는다.
g() { GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1 git -c user.name=measure -c user.email=measure@example.invalid -c init.defaultBranch=main -c core.hooksPath=/dev/null -c core.fsmonitor=false "$@"; }
# 블록 복제(cp -c)는 같은 볼륨 안에서만 된다. 다른 볼륨이면 통째로 베낀다.
if [ "$(uname)" != Darwin ]; then
  cp -R --reflink=auto "$src" "$main"
elif ! cp -c -R "$src" "$main" 2> /dev/null; then
  rm -rf "$main"
  cp -R "$src" "$main"
fi
# .git 이 파일이면 다른 곳의 저장소를 가리킨다. 적어 둔 다른 worktree 도 저장소 밖이다. 둘 다 건드리지 않으려고 버린다.
[ -d "$main/.git" ] || rm -f "$main/.git"
rm -rf "$main/.git/worktrees" "$main/.galpi" "$main/.codegraph"
[ -d "$main/.git" ] || g -C "$main" init -q
# 고친 채 커밋하지 않은 파일이 있어도 새 worktree 가 main 과 같은 파일을 갖게 지금 상태를 커밋한다.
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
# private <파일>: 그 파일만 쓰는 바이트. APFS 가 아니면 - 다.
private() {
  [ "$(uname)" = Darwin ] || { echo -; return; }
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
# index <이름> <worktree>: 기본 색인 자리에 색인하고 한 줄을 rows 에 더한다.
index() {
  before=$(free)
  /usr/bin/time -p "$GALPI" index --root "$2" 2> "$work/$1.log"
  after=$(free)
  grep -v -e '^real' -e '^user' -e '^sys' "$work/$1.log" >&2
  seconds=$(awk '/^real/ { print $2 }' "$work/$1.log")
  db=$2/.galpi/index.sqlite
  if [ "$1" = main ]; then differ=-; else differ=$(pages "$main/.galpi/index.sqlite" "$db"); fi
  rows="$rows$1 $seconds $(wc -c < "$db" | tr -d ' ') $differ $((before - after))
"
}
failed=0
# seeded <이름> <worktree>: 옮겨 왔는지 보고, 처음부터 따로 색인한 것과 출력을 견준다.
seeded() {
  if ! grep -q 'starting from the index of' "$work/$1.log"; then
    echo "$1: 옆 worktree 의 색인에서 시작하지 않았다" >&2
    failed=1
  fi
  "$GALPI" index --root "$2" --db "$work/$1-fresh.sqlite" 2> /dev/null
  for what in calls edges; do
    "$GALPI" "$what" --root "$2" > "$work/$1.$what"
    "$GALPI" "$what" --root "$2" --db "$work/$1-fresh.sqlite" > "$work/$1-fresh.$what"
    if cmp -s "$work/$1.$what" "$work/$1-fresh.$what"; then echo "$1: $what 처음부터 색인한 것과 같다"; else echo "$1: $what 다르다 ($work/$1.$what)"; failed=1; fi
  done
}

echo "부하: $(uptime)"
index main "$main"
g -C "$main" worktree add -q --detach "$same"
index same "$same"
g -C "$main" worktree add -q --detach "$edited"
# edit <worktree>: 정렬한 앞 20개 파일 끝에 내보내는 함수를 붙이고, 그다음 2개를 지우고, 1개를 더한다.
edit() {
  files=$(g -C "$1" ls-files -- '*.ts' '*.tsx' '*.py' | grep -v '\.d\.ts$' | LC_ALL=C sort)
  echo "$files" | head -20 | awk '{ print NR " " $0 }' | while read -r n rel; do
    case "$rel" in
      *.py) printf '\n\ndef measure_added_%s():\n    pass\n' "$n" ;;
      *) printf '\nexport function measureAdded%s() {}\n' "$n" ;;
    esac >> "$1/$rel"
  done
  echo "$files" | sed -n '21,22p' | while IFS= read -r rel; do rm "$1/$rel"; done
  case "$(echo "$files" | head -1)" in
    *.py) printf 'def measure_new():\n    pass\n' > "$1/measure_new.py" ;;
    *) printf 'export function measureNew() {}\n' > "$1/measure-new.ts" ;;
  esac
}
edit "$edited"
index edited "$edited"
echo "부하: $(uptime)"
printf '%-8s %8s %14s %16s %14s %12s\n' worktree 초 '색인 바이트' '따로 쓰는 바이트' '다른 4KiB 쪽' '빈 공간 KiB'
printf '%s' "$rows" | while read -r name seconds bytes differ freed; do
  printf '%-8s %8s %14s %16s %14s %12s\n' "$name" "$seconds" "$bytes" "$(private "$work/$name/.galpi/index.sqlite")" "$differ" "$freed"
done
echo "다른 4KiB 쪽은 main 의 색인 파일과 견준 것이다. 같은 내용을 다시 쓴 쪽은 세지 않으므로 따로 쓰는 블록의 하한이다."
seeded same "$same"
seeded edited "$edited"

# served <이름> <찾을 이름>: 새 worktree 에서 서버를 띄운 때부터 질의의 답까지다. 에이전트가 겪는 길이다. 색인 명령을 먼저 돌리지 않는다.
# 서버는 옆 worktree 의 색인을 옮겨 와 맞추는 동안 질의를 거절한다(not_ready). 거절이 아닌 첫 답까지와, 갱신 중 표시가 없는 첫 답까지를 적는다. 0.02초마다 다시 묻는다.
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
found = "있음" if any(name in line for line in lines[1:] if not line.startswith("no definition")) else "없음"
donor = [line.split(" of ", 1)[1].split(" (")[0].rsplit("/", 1)[1] for line in open(root + ".serve.log") if "starting from the index of" in line]
print(f"galpi 서버 ({root.rsplit('/', 1)[1]}): 거절이 아닌 첫 답 {answered:.2f} 초, 갱신 중 표시가 없는 답 {settled:.2f} 초(거절 {refused}번), 답에 {name} {found}, 옮겨 온 곳 {donor[0] if donor else '없음'}")
EOF
}
# 물을 이름은 edit 가 더하는 파일의 함수다. 고치지 않은 worktree 의 답에는 없어야 하고 고친 worktree 의 답에는 있어야 한다.
if [ -e "$edited/measure_new.py" ]; then added=measure_new; else added=measureNew; fi
g -C "$main" worktree add -q --detach "$work/s-same"
served s-same "$added"
g -C "$main" worktree add -q --detach "$work/s-edited"
edit "$work/s-edited"
served s-edited "$added"

if [ -n "${CODEGRAPH:-}" ]; then
  mkdir -p "$work/h-codegraph"
  HOME=$work/h-codegraph DO_NOT_TRACK=1 CODEGRAPH_TELEMETRY=0 CODEGRAPH_NO_UPDATE_CHECK=1 /usr/bin/time -p "$CODEGRAPH" init -y "$same" > "$work/codegraph.log" 2>&1 || echo "codegraph: 실패 ($work/codegraph.log)"
  echo "codegraph init (same): $(awk '/^real/ { print $2 }' "$work/codegraph.log") 초"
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
    [ "$tries" -lt 600 ] || { echo "gortex: 데몬이 60초 안에 준비되지 않음"; break; }
    sleep 0.1
  done
  HOME=$work/h-gortex DO_NOT_TRACK=1 /usr/bin/time -p "$GORTEX" track "$main" --wait --wait-timeout "${CAP:-15m}" > "$work/gortex.log" 2>&1 || echo "gortex: main 색인 실패 ($work/gortex.log)"
  echo "gortex track --wait (main): $(awk '/^real/ { print $2 }' "$work/gortex.log") 초, 저장소 $(stored) KiB"
  # fresh <이름> <찾을 이름>: 새 worktree 에서 --require-fresh 로 물은 질의가 성공할 때까지다. 준비가 덜 됐으면 그 질의는 종료 상태 4 로 돌아온다. 그러면 0.2초 쉬고 다시 묻는다(한도 5분). outline 에서 질의 한 번이 돌아오는 데 1~4초가 걸렸으므로(걸린 시간을 물은 횟수로 나눈 값) 잰 값의 눈금은 그만큼이다.
  # 그동안 --require-fresh 없이 물으면 main 의 그래프로 답한다(그 도구의 `gortex guide views`). 찾을 이름이 답에 있는지도 적는다.
  fresh() {
    before=$(stored)
    began=$(now)
    gortex repos reconcile "$main" --index "$main" > /dev/null 2>&1
    tries=0
    until (cd "$work/$1" && gortex --loading-wait 60s --require-fresh query symbol "$2" --index "$work/$1" > "$work/$1.gortex" 2>&1); do
      tries=$((tries + 1))
      [ "$tries" -lt 1500 ] || { echo "gortex: $1 이 5분 안에 준비되지 않음 ($work/$1.gortex)"; failed=1; break; }
      sleep 0.2
    done
    took=$(python3 -I -c 'import sys, time; print(f"{time.time() - float(sys.argv[1]):.2f}")' "$began")
    if grep -q "::$2 " "$work/$1.gortex"; then seen=있음; else seen=없음; fi
    echo "gortex 새 worktree ($1): $took 초(다시 물은 횟수 $tries), 답에 $2 $seen, 저장소 폴더가 는 양 $(($(stored) - before)) KiB"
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
  echo "작업 폴더를 남긴다: $work" >&2
  exit 1
fi
rm -rf "$work"
