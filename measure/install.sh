#!/bin/sh
# 한 줄 설치를 처음부터 끝까지 돌려 보고 걸린 시간을 잰다(docs/design.md 7절의 "60초", 8절의 설치기).
# 릴리스 워크플로와 같은 꼴로 실행 파일을 묶어 이 기계의 127.0.0.1 에서 내주고, 빈 홈 폴더와 저장소 복사본에서
#   curl -fsSL http://127.0.0.1:<포트>/install.sh | sh
# 를 그대로 돌린다. 재는 구간은 이 한 줄의 시작부터 끝까지다: 내려받기, 체크섬 확인, 에이전트 설정 쓰기, 처음 색인, 등록한 명령으로 띄운 서버에 MCP 첫 질의.
# 재는 구간에 들지 않는 것: 진짜 네트워크(파일을 이 기계에서 내준다), 에이전트 재시작.
# 사용: measure/install.sh [결과 폴더]          이 기계에서 돌린다. 기본 결과 폴더는 target/measure-install
#       measure/install.sh docker [결과 폴더]   Linux 컨테이너 안에서 cargo test --release 와 같은 측정을 돌린다. 결과 폴더(기본 target/measure-install-linux)에는 시험 기록 test.log 만 남는다
#   RUNS=5 는 재는 횟수, CORPUS=<폴더> 는 색인할 저장소(기본 .corpus/outline), IMAGE=<이미지> 는 컨테이너 이미지(기본 rust:1)다.
# 필요: cargo, git, curl, tar, python3(파일을 내주는 서버와 MCP 로 묻는 쪽), perl(시각). docker 는 둘째 꼴에만.
# 진짜 에이전트 설정은 읽지도 쓰지도 않는다. 설치기와 에이전트 CLI 는 환경 변수를 비우고(env -i) 결과 폴더 안의 홈에서만 돌린다.
# claude, codex 가 깔려 있으면 그 CLI 로 그 홈에 다른 서버를 먼저 등록해 두고, 설치 뒤에 그 CLI 가 우리 등록을 읽는지 본다. 모델은 부르지 않는다.
# 내려받은 저장소에는 쓰지 않는다. 복사본을 git 저장소로 만들어 쓴다.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd -P)
corpus=${CORPUS:-"$here/.corpus/outline"}
[ -d "$corpus" ] || { echo "색인할 저장소가 없다: $corpus (CORPUS=<폴더>)" >&2; exit 1; }

if [ "${1:-}" = docker ]; then
  out=${2:-"$here/target/measure-install-linux"}
  mkdir -p "$out"
  # 시험 하나는 읽기 전용 폴더에 쓰지 못하는 사용자여야 돈다. 설치할 것만 root 로 하고 나머지는 보통 사용자로 돌린다.
  exec docker run --rm -v "$here":/src:ro -v "$corpus":/corpus:ro -v "$out":/out -e RUNS="${RUNS:-5}" "${IMAGE:-rust:1}" sh -c '
    set -eu
    apt-get update -qq > /dev/null && apt-get install -y -qq musl-tools > /dev/null
    useradd -m dev
    mkdir /work && tar -C /src --exclude=./target --exclude=./.git --exclude=./.corpus -cf - . | tar -C /work -xf -
    chown -R dev /work /out
    exec setpriv --reuid=dev --regid=dev --init-groups env HOME=/home/dev sh -c "
      set -eu
      cd /work
      rustc --version
      grep PRETTY_NAME /etc/os-release
      target=\$(uname -m)-unknown-linux-musl
      rustup target add \$target > /dev/null 2>&1
      # 깔리는 것과 같은 실행 파일로 시험한다.
      tests=0
      cargo test --release --no-fail-fast --target \$target > /out/test.log 2>&1 || tests=1
      grep -E \"^(test result|test .* FAILED|error)\" /out/test.log || true
      # 호스트와 나눠 쓰는 폴더는 느리다. 재는 것은 컨테이너 안의 디스크에서 한다.
      CORPUS=/corpus sh measure/install.sh /home/dev/measure
      # 시험이 실패했으면 재는 것까지 돌린 뒤에 실패로 끝낸다.
      [ \$tests = 0 ] || { echo \"cargo test 가 실패로 끝났다\"; exit 1; }
    "
  '
fi

out=${1:-"$here/target/measure-install"}
runs=${RUNS:-5}
mkdir -p "$out"
rm -rf "$out/serve" "$out/template" "$out/home-template" "$out/repo" "$out/home" "$out/tmp"
mkdir -p "$out/serve/tampered"
out=$(cd "$out" && pwd -P)

fail() {
  echo "실패: $*" >&2
  exit 1
}
now() {
  perl -MTime::HiRes=time -e 'printf "%.3f\n", time'
}
# 환경 변수를 비우고 그 홈에서만 돌린다. 돌리는 사람의 CLAUDE_CONFIG_DIR, CODEX_HOME 이 새어 들어가면 진짜 설정을 고친다.
at_home() {
  home=$1
  shift
  case "$home" in "$out"/*) ;; *) fail "결과 폴더 밖의 홈: $home" ;; esac
  env -i HOME="$home" PATH="$PATH" "$@"
}

case "$(uname -m)" in arm64 | aarch64) cpu=aarch64 ;; *) cpu=x86_64 ;; esac
case "$(uname -s)" in
  Darwin)
    target="$cpu-apple-darwin"
    cargo build --release --quiet --manifest-path "$here/Cargo.toml"
    built="$here/target/release/galpi"
    ;;
  *)
    target="$cpu-unknown-linux-musl"
    cargo build --release --quiet --manifest-path "$here/Cargo.toml" --target "$target"
    built="$here/target/$target/release/galpi"
    ;;
esac

# .github/workflows/release.yml 과 같은 꼴로 묶는다.
tar -czf "$out/serve/galpi-$target.tar.gz" -C "$(dirname "$built")" galpi
(cd "$out/serve" && { shasum -a 256 "galpi-$target.tar.gz" 2>/dev/null || sha256sum "galpi-$target.tar.gz"; } > "galpi-$target.tar.gz.sha256")
cp "$here/install.sh" "$out/serve/"
cp "$out/serve/galpi-$target.tar.gz" "$out/serve/tampered/"
echo "0000000000000000000000000000000000000000000000000000000000000000  galpi-$target.tar.gz" > "$out/serve/tampered/galpi-$target.tar.gz.sha256"

port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
python3 -m http.server "$port" --bind 127.0.0.1 --directory "$out/serve" > "$out/server.log" 2>&1 &
server=$!
trap 'kill "$server" 2>/dev/null || true' EXIT
tries=0
until curl -fsS -o /dev/null "http://127.0.0.1:$port/install.sh" 2>/dev/null; do
  tries=$((tries + 1))
  [ "$tries" -lt 100 ] || fail "파일을 내주는 서버가 뜨지 않았다"
  sleep 0.1
done

# 색인할 저장소. 설치기는 git worktree 안에서만 색인한다.
cp -R "$corpus" "$out/template"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
git -C "$out/template" init -q
# 파일이 많으면 커밋 뒤에 git 이 뒤에서 객체를 묶는다. 복사하는 중에 폴더가 없어지지 않게 끈다.
git -C "$out/template" config gc.auto 0
git -C "$out/template" add -A
git -C "$out/template" -c user.name=measure -c user.email=measure@example.invalid commit -q -m snapshot

# 에이전트 둘이 다른 서버를 이미 등록해 둔 홈. CLI 가 있으면 CLI 가 쓴 파일이고 없으면 같은 꼴로 손으로 쓴다.
mkdir -p "$out/home-template/.codex" "$out/home-template/.claude"
if command -v claude > /dev/null 2>&1; then
  (cd "$out" && at_home "$out/home-template" claude mcp add --scope user other -- /bin/echo hi > /dev/null)
  # 설치 뒤의 연결 확인은 믿기로 한 폴더에서만 돈다. 믿는다는 표시를 이 홈의 설정에 미리 넣는다.
  python3 - "$out/home-template/.claude.json" "$out/repo" << 'EOF'
import json, sys
path, project = sys.argv[1:]
data = json.load(open(path))
data.setdefault("projects", {}).setdefault(project, {})["hasTrustDialogAccepted"] = True
json.dump(data, open(path, "w"), indent=2)
EOF
else
  printf '{\n  "mcpServers": {\n    "other": {\n      "type": "stdio",\n      "command": "/bin/echo",\n      "args": [\n        "hi"\n      ],\n      "env": {}\n    }\n  }\n}' > "$out/home-template/.claude.json"
fi
if command -v codex > /dev/null 2>&1; then
  (cd "$out" && at_home "$out/home-template" codex mcp add other -- /bin/echo hi > /dev/null)
else
  printf '[mcp_servers.other]\ncommand = "/bin/echo"\nargs = ["hi"]\n' > "$out/home-template/.codex/config.toml"
fi

# 저장소와 홈을 처음 상태로 되돌린다. 재는 구간 밖에서 한다.
fresh() {
  rm -rf "$out/repo" "$out/home"
  cp -R "$out/template" "$out/repo"
  cp -R "$out/home-template" "$out/home"
}
# 한 줄 설치를 그대로 돌린다. 돌려주는 것은 그 한 줄의 종료 상태다.
one_liner() {
  base=$1
  label=$2
  status=0
  (cd "$out/repo" && at_home "$out/home" GALPI_BASE_URL="$base" sh -c "curl -fsSL http://127.0.0.1:$port/install.sh | sh") > "$out/$label.out" 2> "$out/$label.err" || status=$?
  return "$status"
}

echo "기계: $(uname -sm), $(sysctl -n machdep.cpu.brand_string 2>/dev/null || grep -m1 'model name' /proc/cpuinfo 2>/dev/null || echo '프로세서 이름을 읽지 못함')"
echo "부하(시작): $(uptime)"
echo
echo "| 차례 | 한 줄 설치 전체 (초) | 그 가운데 처음 색인 (ms) | 색인한 파일 |"
echo "| --- | --- | --- | --- |"
times=""
run=1
while [ "$run" -le "$runs" ]; do
  fresh
  began=$(now)
  one_liner "http://127.0.0.1:$port" "run-$run" || fail "한 줄 설치가 실패로 끝났다: $(cat "$out/run-$run.out" "$out/run-$run.err")"
  ended=$(now)
  [ -x "$out/home/.local/bin/galpi" ] || fail "실행 파일이 깔리지 않았다"
  grep -qx "claude: registered" "$out/run-$run.out" || fail "claude 에 등록되지 않았다: $(cat "$out/run-$run.out")"
  grep -qx "codex: registered" "$out/run-$run.out" || fail "codex 에 등록되지 않았다: $(cat "$out/run-$run.out")"
  [ -f "$out/repo/.galpi/index.sqlite" ] || fail "색인이 만들어지지 않았다"
  grep -q "first query through each registered command" "$out/run-$run.err" || fail "첫 질의를 하지 않았다: $(cat "$out/run-$run.err")"
  took=$(perl -e 'printf "%.2f", $ARGV[1] - $ARGV[0]' "$began" "$ended")
  times="$times $took"
  indexed=$(sed -n 's/.*indexed .* (\([0-9]*\) files) in \([0-9]*\) ms.*/\2 | \1/p' "$out/run-$run.err")
  echo "| $run | $took | $indexed |"
  run=$((run + 1))
done
# shellcheck disable=SC2086
sorted=$(printf '%s\n' $times | sort -n)
echo
echo "- 중앙값 $(echo "$sorted" | sed -n "$(((runs + 1) / 2))p")초, 최소 $(echo "$sorted" | head -1)초, 최대 $(echo "$sorted" | tail -1)초 (${runs}번)"
echo "- 부하(끝): $(uptime)"

# 설치기의 보고와 따로, 설정 파일에 적힌 명령을 읽어 띄우고 MCP 로 첫 질의를 해 본다.
symbol=$(sed -n 's/.*find_symbol `\(.*\)`.*/\1/p' "$out/run-$runs.err")
(cd "$out/repo" && at_home "$out/home" python3 - "$out/home/.claude.json" "$symbol") << 'EOF'
import json, re, subprocess, sys
config, symbol = sys.argv[1:]
entry = json.load(open(config))["mcpServers"]["galpi"]
server = subprocess.Popen([entry["command"], *entry["args"]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
def ask(id, method, params):
    server.stdin.write(json.dumps({"jsonrpc": "2.0", "id": id, "method": method, "params": params}) + "\n")
    server.stdin.flush()
    while True:
        message = json.loads(server.stdout.readline())
        if message.get("id") == id:
            return message["result"]
ask(1, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "measure", "version": "0"}})
server.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
answer = ask(2, "tools/call", {"name": "find_symbol", "arguments": {"name": symbol}})["content"][0]["text"]
server.kill()
# 답은 글이다. 소스 줄은 "<줄 번호>| <내용>", 호출하는 곳은 파일 이름 아래에 들여 쓴 "<줄> <감싼 정의>" 줄이다.
lines = len(re.findall(r"^\d+\| ", answer, re.M))
assert lines > 0 and re.search(r"^callers: ", answer, re.M), answer
print(f"- 따로 띄운 MCP 질의: `{symbol}` 의 소스 {lines}줄과 호출하는 곳 {len(re.findall(r'^  [0-9]+ ', answer, re.M))}곳을 받음 ({entry['command']} {' '.join(entry['args'])})")
EOF

# 에이전트의 CLI 가 우리 등록을 읽는지 본다. claude 는 서버를 띄워 연결까지 해 본다.
if command -v claude > /dev/null 2>&1; then
  (cd "$out/repo" && at_home "$out/home" claude mcp get galpi) > "$out/claude-get.txt" 2>&1 || true
  grep -q "Connected" "$out/claude-get.txt" || fail "claude 가 서버에 연결하지 못했다: $(cat "$out/claude-get.txt")"
  echo "- claude mcp get galpi:"
  sed 's/^/    /' "$out/claude-get.txt"
else
  echo "- claude CLI 가 없어 그 CLI 로 읽어 보지 못함"
fi
if command -v codex > /dev/null 2>&1; then
  (cd "$out/repo" && at_home "$out/home" codex mcp get galpi) > "$out/codex-get.txt" 2>&1 || true
  grep -q "command: $out/home/.local/bin/galpi" "$out/codex-get.txt" || fail "codex 가 등록을 읽지 못했다: $(cat "$out/codex-get.txt")"
  echo "- codex mcp get galpi:"
  sed 's/^/    /' "$out/codex-get.txt"
else
  echo "- codex CLI 가 없어 그 CLI 로 읽어 보지 못함"
fi

# 체크섬이 다르면 아무것도 깔지 않는다.
fresh
if one_liner "http://127.0.0.1:$port/tampered" tampered; then
  fail "체크섬이 다른데도 설치가 성공으로 끝났다"
fi
grep -q "checksum mismatch" "$out/tampered.err" || fail "체크섬이 다르다고 알리지 않았다: $(cat "$out/tampered.err")"
[ ! -e "$out/home/.local" ] && [ ! -e "$out/repo/.galpi" ] || fail "체크섬이 다른데 무언가를 썼다"
cmp -s "$out/home/.claude.json" "$out/home-template/.claude.json" && cmp -s "$out/home/.codex/config.toml" "$out/home-template/.codex/config.toml" || fail "체크섬이 다른데 에이전트 설정을 바꿨다"
echo "- 체크섬이 다른 묶음: 종료 상태 $status, 깔린 것 없음. $(cat "$out/tampered.err")"

# 설치 스크립트의 다른 갈래. 고른 도구만 든 PATH 로 스크립트를 바로 돌린다. 임시 폴더는 성공해도 실패해도 남지 않아야 한다.
with_tools() {
  rm -rf "$out/bin"
  mkdir -p "$out/bin" "$out/tmp"
  for tool in sh uname rm tar gzip cp chmod mv mkdir git "$@"; do
    ln -s "$(command -v "$tool")" "$out/bin/$tool"
  done
  # macOS 의 mktemp 는 TMPDIR 을 따르지 않는다. 남는지 볼 수 있게 결과 폴더 안에 만들게 한다.
  printf '#!/bin/sh\nexec %s -d "%s/tmp/tmp.XXXXXX"\n' "$(command -v mktemp)" "$out" > "$out/bin/mktemp"
  chmod +x "$out/bin/mktemp"
}
direct() {
  label=$1
  fresh
  status=0
  (cd "$out/repo" && env -i HOME="$out/home" PATH="$out/bin:$out/home/.local/bin" GALPI_BASE_URL="http://127.0.0.1:$port" sh "$here/install.sh") > "$out/$label.out" 2> "$out/$label.err" || status=$?
  [ -z "$(ls -A "$out/tmp")" ] || fail "$label: 임시 폴더가 남았다"
}
with_tools curl sha256sum
direct sha256sum
[ "$status" = 0 ] && grep -qx "codex: registered" "$out/sha256sum.out" || fail "shasum 없이 sha256sum 으로 설치하지 못했다: $(cat "$out/sha256sum.err")"
grep -q "is on your PATH" "$out/sha256sum.out" || fail "PATH 에 있다고 알리지 않았다"
echo "- shasum 없이 sha256sum 으로: 설치됨"
if command -v wget > /dev/null 2>&1; then
  with_tools wget sha256sum
  direct wget
  [ "$status" = 0 ] && grep -qx "codex: registered" "$out/wget.out" || fail "curl 없이 wget 으로 설치하지 못했다: $(cat "$out/wget.err")"
  echo "- curl 없이 wget 으로: 설치됨"
else
  echo "- wget 이 없어 그 갈래는 돌리지 못함"
fi
with_tools sha256sum
direct no-download
[ "$status" != 0 ] && [ ! -e "$out/home/.local" ] || fail "내려받을 도구가 없는데 설치했다"
echo "- curl 도 wget 도 없을 때: 종료 상태 $status. $(cat "$out/no-download.err")"
with_tools curl sha256sum
rm "$out/bin/uname"
printf '#!/bin/sh\necho Plan9\n' > "$out/bin/uname"
chmod +x "$out/bin/uname"
direct unsupported
[ "$status" != 0 ] && [ ! -e "$out/home/.local" ] || fail "모르는 기계인데 설치했다"
echo "- 모르는 기계: 종료 상태 $status. $(cat "$out/unsupported.err")"

# 내려받다 끊긴 스크립트는 아무것도 하지 않는다. 마지막 줄(main 을 부르는 줄)이 오기 전의 모든 길이에서 그렇다.
size=$(($(wc -c < "$here/install.sh") - $(tail -1 "$here/install.sh" | wc -c)))
cut=1
while [ "$cut" -lt "$size" ]; do
  head -c "$cut" "$here/install.sh" | (cd "$out/repo" && at_home "$out/home" GALPI_BASE_URL="http://127.0.0.1:$port" sh) > /dev/null 2>&1 || true
  cut=$((cut + 61))
done
[ ! -e "$out/home/.local" ] && [ ! -e "$out/repo/.galpi" ] || fail "끊긴 스크립트가 무언가를 깔았다"
echo "- 끊긴 스크립트: 61바이트 간격의 모든 길이에서 깔린 것 없음"
