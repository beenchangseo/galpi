#!/bin/sh
# Runs the one-line install end to end and measures how long it takes.
# Packs the binary the same way as the release workflow, serves it on this machine's 127.0.0.1, and in an empty home folder and a repository copy runs
#   curl -fsSL http://127.0.0.1:<port>/install.sh | sh
# as is. The measured span is that one line from start to end: download, checksum check, writing agent configs, first index, first MCP query to the server started with the registered command.
# Not in the measured span: the real network (files are served from this machine) and agent restarts.
# Usage: measure/install.sh [output folder]          runs on this machine. Default output folder: target/measure-install
#       measure/install.sh docker [output folder]   runs cargo test --release and the same measurement in a Linux container. Only the test log test.log is left in the output folder (default target/measure-install-linux)
#   RUNS=5 is the number of runs, CORPUS=<folder> the repository to index (default .corpus/outline), IMAGE=<image> the container image (default rust:1).
# Needs: cargo, git, curl, tar, python3 (the file server and the MCP client), perl (timestamps). docker only for the second form.
# Real agent configs are never read or written. The installer and agent CLIs run with an emptied environment (env -i) and only in a home inside the output folder.
# Every agent in tests/agents.jsonl gets a config with another server in it. After install, our entry is read from each one and the server is started with it.
# If claude or codex is installed, its CLI writes that config itself, and after install checks that the CLI reads our entry. No model is called.
# Nothing is written to the downloaded repository. A copy is made into a git repository and used.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd -P)
corpus=${CORPUS:-"$here/.corpus/outline"}
[ -d "$corpus" ] || { echo "no repository to index: $corpus (CORPUS=<folder>)" >&2; exit 1; }

if [ "${1:-}" = docker ]; then
  out=${2:-"$here/target/measure-install-linux"}
  mkdir -p "$out"
  # One test only runs as a user who cannot write to read-only folders. Only installation runs as root; the rest runs as a regular user.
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
      # Test with the same binary that gets installed.
      tests=0
      cargo test --release --no-fail-fast --target \$target > /out/test.log 2>&1 || tests=1
      grep -E \"^(test result|test .* FAILED|error)\" /out/test.log || true
      # Folders shared with the host are slow. Measure on the container disk.
      CORPUS=/corpus sh measure/install.sh /home/dev/measure
      # If tests failed, finish the measurement first, then fail.
      [ \$tests = 0 ] || { echo \"cargo test failed\"; exit 1; }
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
  echo "failed: $*" >&2
  exit 1
}
now() {
  perl -MTime::HiRes=time -e 'printf "%.3f\n", time'
}
# Empty the environment and run only in that home. If the caller's CLAUDE_CONFIG_DIR or CODEX_HOME leaked in, real configs would be edited.
at_home() {
  home=$1
  shift
  case "$home" in "$out"/*) ;; *) fail "home outside the output folder: $home" ;; esac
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

# Packed the same way as .github/workflows/release.yml.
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
  [ "$tries" -lt 100 ] || fail "the file server did not start"
  sleep 0.1
done

# The repository to index. The installer indexes only inside a git worktree.
cp -R "$corpus" "$out/template"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
git -C "$out/template" init -q
# With many files git packs objects in the background after a commit. Turn that off so folders do not vanish while copying.
git -C "$out/template" config gc.auto 0
git -C "$out/template" add -A
git -C "$out/template" -c user.name=measure -c user.email=measure@example.invalid commit -q -m snapshot

# A home where every agent already has another server registered. If the CLI of claude or codex exists, it writes the file; the others are written in the documented form.
mkdir -p "$out/home-template/.codex" "$out/home-template/.claude"
if command -v claude > /dev/null 2>&1; then
  (cd "$out" && at_home "$out/home-template" claude mcp add --scope user other -- /bin/echo hi > /dev/null)
  # The connection check after install only runs in a trusted folder. Put the trust mark into this home's config beforehand.
  python3 - "$out/home-template/.claude.json" "$out/repo" << 'EOF'
import json, sys
path, project = sys.argv[1:]
data = json.load(open(path))
data.setdefault("projects", {}).setdefault(project, {})["hasTrustDialogAccepted"] = True
json.dump(data, open(path, "w"), indent=2)
EOF
fi
if command -v codex > /dev/null 2>&1; then
  (cd "$out" && at_home "$out/home-template" codex mcp add other -- /bin/echo hi > /dev/null)
fi
python3 "$here/measure/agents.py" write "$out/home-template"
agents=$(sed 's/.*"agent":"\([^"]*\)".*/\1/' "$here/tests/agents.jsonl" | sort -u)

# Reset the repository and home to their initial state. Done outside the measured span.
fresh() {
  rm -rf "$out/repo" "$out/home"
  cp -R "$out/template" "$out/repo"
  cp -R "$out/home-template" "$out/home"
}
# Runs the one-line install as is. Returns that line's exit status.
one_liner() {
  base=$1
  label=$2
  status=0
  (cd "$out/repo" && at_home "$out/home" GALPI_BASE_URL="$base" sh -c "curl -fsSL http://127.0.0.1:$port/install.sh | sh") > "$out/$label.out" 2> "$out/$label.err" || status=$?
  return "$status"
}

echo "machine: $(uname -sm), $(sysctl -n machdep.cpu.brand_string 2>/dev/null || grep -m1 'model name' /proc/cpuinfo 2>/dev/null || echo 'could not read the processor name')"
echo "load (start): $(uptime)"
echo
echo "| run | whole one-line install (s) | of which first index (ms) | files indexed |"
echo "| --- | --- | --- | --- |"
times=""
run=1
while [ "$run" -le "$runs" ]; do
  fresh
  began=$(now)
  one_liner "http://127.0.0.1:$port" "run-$run" || fail "the one-line install failed: $(cat "$out/run-$run.out" "$out/run-$run.err")"
  ended=$(now)
  [ -x "$out/home/.local/bin/galpi" ] || fail "the binary was not installed"
  for agent in $agents; do
    grep -qx "$agent: registered" "$out/run-$run.out" || fail "not registered with $agent: $(cat "$out/run-$run.out")"
  done
  [ -f "$out/repo/.galpi/index.sqlite" ] || fail "the index was not built"
  grep -q "first query through each registered command" "$out/run-$run.err" || fail "the first query was not made: $(cat "$out/run-$run.err")"
  took=$(perl -e 'printf "%.2f", $ARGV[1] - $ARGV[0]' "$began" "$ended")
  times="$times $took"
  indexed=$(sed -n 's/.*indexed .* (\([0-9]*\) files) in \([0-9]*\) ms.*/\2 | \1/p' "$out/run-$run.err")
  echo "| $run | $took | $indexed |"
  run=$((run + 1))
done
# shellcheck disable=SC2086
sorted=$(printf '%s\n' $times | sort -n)
echo
echo "- median $(echo "$sorted" | sed -n "$(((runs + 1) / 2))p")s, min $(echo "$sorted" | head -1)s, max $(echo "$sorted" | tail -1)s (${runs} runs)"
echo "- load (end): $(uptime)"

# Separately from the installer's report, read the command written in the config file, start it, and make a first MCP query.
symbol=$(sed -n 's/.*find_symbol `\(.*\)`.*/\1/p' "$out/run-$runs.err")
(cd "$out/repo" && at_home "$out/home" python3 "$here/measure/agents.py" check "$out/home" "$out/home/.local/bin/galpi" "$symbol")

# Check that the agents' CLIs read our entry. For claude, it also starts the server and connects.
if command -v claude > /dev/null 2>&1; then
  (cd "$out/repo" && at_home "$out/home" claude mcp get galpi) > "$out/claude-get.txt" 2>&1 || true
  grep -q "Connected" "$out/claude-get.txt" || fail "claude could not connect to the server: $(cat "$out/claude-get.txt")"
  echo "- claude mcp get galpi:"
  sed 's/^/    /' "$out/claude-get.txt"
else
  echo "- no claude CLI, so it was not read through that CLI"
fi
if command -v codex > /dev/null 2>&1; then
  (cd "$out/repo" && at_home "$out/home" codex mcp get galpi) > "$out/codex-get.txt" 2>&1 || true
  grep -q "command: $out/home/.local/bin/galpi" "$out/codex-get.txt" || fail "codex could not read the entry: $(cat "$out/codex-get.txt")"
  echo "- codex mcp get galpi:"
  sed 's/^/    /' "$out/codex-get.txt"
else
  echo "- no codex CLI, so it was not read through that CLI"
fi

# A second install changes no config, and uninstall gives back every one as it was. Only the kept originals and the binary are new.
fresh
one_liner "http://127.0.0.1:$port" first || fail "the one-line install failed: $(cat "$out/first.err")"
rm -rf "$out/home-once"
cp -R "$out/home" "$out/home-once"
for step in install:unchanged uninstall:removed; do
  (cd "$out/repo" && at_home "$out/home" "$out/home/.local/bin/galpi" "${step%:*}") > "$out/${step%:*}.out" 2>&1 || fail "${step%:*}: $(cat "$out/${step%:*}.out")"
  for agent in $agents; do
    grep -qx "$agent: ${step#*:}" "$out/${step%:*}.out" || fail "$agent is not ${step#*:}: $(cat "$out/${step%:*}.out")"
  done
  if [ "$step" = install:unchanged ]; then before=$out/home-once; else before=$out/home-template; fi
  diff -r -x .local -x '*.galpi-backup' "$before" "$out/home" || fail "${step%:*} changed something"
done
echo "- second install: nothing changed. uninstall: the config of each of $(echo "$agents" | wc -l | tr -d ' ') agents is back as it was"

# With a wrong checksum nothing is installed.
fresh
if one_liner "http://127.0.0.1:$port/tampered" tampered; then
  fail "install succeeded despite a wrong checksum"
fi
grep -q "checksum mismatch" "$out/tampered.err" || fail "the wrong checksum was not reported: $(cat "$out/tampered.err")"
[ ! -e "$out/home/.local" ] && [ ! -e "$out/repo/.galpi" ] || fail "something was written despite a wrong checksum"
diff -r "$out/home" "$out/home-template" || fail "agent configs changed despite a wrong checksum"
echo "- archive with a wrong checksum: exit status $status, nothing installed. $(cat "$out/tampered.err")"

# Other branches of the install script. Run the script directly with a PATH holding only the chosen tools. The temporary folder must not remain, on success or failure.
with_tools() {
  rm -rf "$out/bin"
  mkdir -p "$out/bin" "$out/tmp"
  for tool in sh uname rm tar gzip cp chmod mv mkdir git "$@"; do
    ln -s "$(command -v "$tool")" "$out/bin/$tool"
  done
  # macOS mktemp does not follow TMPDIR. Make it create inside the output folder so leftovers can be seen.
  printf '#!/bin/sh\nexec %s -d "%s/tmp/tmp.XXXXXX"\n' "$(command -v mktemp)" "$out" > "$out/bin/mktemp"
  chmod +x "$out/bin/mktemp"
}
direct() {
  label=$1
  fresh
  status=0
  (cd "$out/repo" && env -i HOME="$out/home" PATH="$out/bin:$out/home/.local/bin" GALPI_BASE_URL="http://127.0.0.1:$port" sh "$here/install.sh") > "$out/$label.out" 2> "$out/$label.err" || status=$?
  [ -z "$(ls -A "$out/tmp")" ] || fail "$label: the temporary folder remained"
}
with_tools curl sha256sum
direct sha256sum
[ "$status" = 0 ] && grep -qx "codex: registered" "$out/sha256sum.out" || fail "could not install with sha256sum and no shasum: $(cat "$out/sha256sum.err")"
grep -q "is on your PATH" "$out/sha256sum.out" || fail "did not report being on PATH"
echo "- with sha256sum and no shasum: installed"
if command -v wget > /dev/null 2>&1; then
  with_tools wget sha256sum
  direct wget
  [ "$status" = 0 ] && grep -qx "codex: registered" "$out/wget.out" || fail "could not install with wget and no curl: $(cat "$out/wget.err")"
  echo "- with wget and no curl: installed"
else
  echo "- no wget, so that branch was not run"
fi
with_tools sha256sum
direct no-download
[ "$status" != 0 ] && [ ! -e "$out/home/.local" ] || fail "installed without a download tool"
echo "- with neither curl nor wget: exit status $status. $(cat "$out/no-download.err")"
with_tools curl sha256sum
rm "$out/bin/uname"
printf '#!/bin/sh\necho Plan9\n' > "$out/bin/uname"
chmod +x "$out/bin/uname"
direct unsupported
[ "$status" != 0 ] && [ ! -e "$out/home/.local" ] || fail "installed on an unknown machine"
echo "- unknown machine: exit status $status. $(cat "$out/unsupported.err")"

# A script cut off mid-download does nothing, at every length before the last line (the line calling main) arrives.
size=$(($(wc -c < "$here/install.sh") - $(tail -1 "$here/install.sh" | wc -c)))
cut=1
while [ "$cut" -lt "$size" ]; do
  head -c "$cut" "$here/install.sh" | (cd "$out/repo" && at_home "$out/home" GALPI_BASE_URL="http://127.0.0.1:$port" sh) > /dev/null 2>&1 || true
  cut=$((cut + 61))
done
[ ! -e "$out/home/.local" ] && [ ! -e "$out/repo/.galpi" ] || fail "a cut-off script installed something"
echo "- cut-off script: nothing installed at every length in 61-byte steps"

# The one line on a terminal: the script is on stdin, so the question about the instructions is answered on the terminal itself.
for answer in y n; do
  fresh
  python3 - "$out/home" "$out/repo" "http://127.0.0.1:$port" "$answer" << 'EOF' > "$out/terminal-$answer.out" || fail "on a terminal, answer $answer: $(cat "$out/terminal-$answer.out")"
import os, pty, sys
home, repo, base, answer = sys.argv[1:]
pid, terminal = pty.fork()
if pid == 0:
    os.chdir(repo)
    os.execvpe("sh", ["sh", "-c", f"curl -fsSL {base}/install.sh | sh"], {"HOME": home, "PATH": os.environ["PATH"], "GALPI_BASE_URL": base})
said, asked = b"", False
while True:
    try:
        part = os.read(terminal, 4096)
    except OSError:
        break
    if not part:
        break
    said += part
    if not asked and b"[Y/n]" in said:
        asked = os.write(terminal, answer.encode() + b"\n") > 0
status = os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1])
print(said.decode(errors="replace"))
written = [os.path.exists(os.path.join(home, path)) for path in (".claude/rules/galpi.md", ".codex/AGENTS.md")]
sys.exit(not (status == 0 and asked and written == [answer == "y"] * 2))
EOF
done
echo "- on a terminal: asks about the instructions, writes them after y and not after n"
