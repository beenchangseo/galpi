#!/bin/sh
# Lightweight performance and index-parity regression gate comparing a candidate binary (GALPI) against a baseline (GALPI_BASE).
# Runs:
#   1. Harness and gate evaluator self-checks.
#   2. Row-level index parity (measure/same-index.py) on each selected repository (unless PARITY=skip).
#   3. Interleaved A/B benchmark (measure/perf.sh with TOOLS="galpi galpi-base").
#   4. Threshold check (measure/gate-check.py), writing <out>/gate.md and <out>/gate.json.
#
# Usage:
#   GALPI=<head binary> GALPI_BASE=<base binary> [RUNS=3] [CAP=300] [PARITY=strict|warn|skip] [GATE_MODE=fail|warn] [ALLOW_OVERLAP=0|1] \
#     sh measure/gate.sh [output folder] [repository name...]
# Default repositories (6 across all 5 languages): outline py-django go-prometheus java-junit java-netty rust-ripgrep
# Needs: node 24 (node:sqlite), python3, downloaded repositories (.corpus/ or CORPUS=<folder>).
set -eu

here=$(cd "$(dirname "$0")" && pwd)
root=$(cd "$here/.." && pwd)
GALPI=${GALPI:-"$root/target/release/galpi"}
: "${GALPI_BASE:?pass GALPI_BASE=<baseline binary>}"

out=${1:-"$root/target/measure-gate"}
[ $# -eq 0 ] || shift
if [ $# -eq 0 ]; then
  set -- outline py-django go-prometheus java-junit java-netty rust-ripgrep
fi

CORPUS=${CORPUS:-"$root/.corpus"}
RUNS=${RUNS:-3}
CAP=${CAP:-300}
PARITY=${PARITY:-strict}
GATE_MODE=${GATE_MODE:-fail}
ALLOW_OVERLAP=${ALLOW_OVERLAP:-0}

mkdir -p "$out"

# 1. Self-checks
node --no-warnings "$here/perf.mjs" --self-check
python3 -I "$here/gate-check.py" --self-check

# Verify target corpora are present before spending time running
for repo in "$@"; do
  if [ ! -d "$CORPUS/$repo" ]; then
    echo "missing corpus repository: $CORPUS/$repo (fetch with measure/fetch-corpus.sh)" >&2
    exit 2
  fi
done

# 2. Row-level index parity check (same-index.py)
parity_json="$out/parity.json"
if [ "$PARITY" != "skip" ]; then
  parity_dir="$out/parity"
  rm -rf "$parity_dir"
  mkdir -p "$parity_dir"
  python3 -I - "$parity_json" "$here/same-index.py" "$CORPUS" "$GALPI_BASE" "$GALPI" "$parity_dir" "$@" << 'EOF'
import json, os, subprocess, sys

out_json, same_py, corpus, base_bin, head_bin, work_dir, *repos = sys.argv[1:]
results = {}
for repo in repos:
    src = os.path.join(corpus, repo)
    b_db = os.path.join(work_dir, f"{repo}.base.sqlite")
    h_db = os.path.join(work_dir, f"{repo}.head.sqlite")
    for p in (b_db, h_db):
        for ext in ("", "-wal", "-shm"):
            if os.path.exists(p + ext):
                os.remove(p + ext)
    subprocess.run([base_bin, "index", "--root", src, "--db", b_db], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    subprocess.run([head_bin, "index", "--root", src, "--db", h_db], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    proc = subprocess.run(["python3", "-I", same_py, b_db, h_db], capture_output=True, text=True)
    output = (proc.stdout + proc.stderr).strip()
    summary = output.splitlines()[-1] if output else ""
    results[repo] = {"ok": proc.returncode == 0, "summary": summary, "output": output}
    print(f"parity {repo}: {'equal' if proc.returncode == 0 else 'DIFF'} ({summary})", flush=True)
    for p in (b_db, h_db):
        for ext in ("", "-wal", "-shm"):
            if os.path.exists(p + ext):
                os.remove(p + ext)

with open(out_json, "w", encoding="utf-8") as f:
    json.dump(results, f, indent=2)
EOF
  rm -rf "$parity_dir"
fi

# 3. Interleaved A/B performance measurement (galpi vs galpi-base)
GALPI="$GALPI" \
GALPI_BASE="$GALPI_BASE" \
CODEGRAPH=/bin/true \
GORTEX=/bin/true \
MADAR=/bin/true \
TOOLS="galpi galpi-base" \
CORPUS="$CORPUS" \
RUNS="$RUNS" \
CAP="$CAP" \
  sh "$here/perf.sh" "$out" "$@"

# 4. Evaluate regression gate and emit Markdown + JSON
set -- python3 -I "$here/gate-check.py" \
  --perf "$out/perf.json" \
  --parity-mode "$PARITY" \
  --mode "$GATE_MODE" \
  --md "$out/gate.md" \
  --json "$out/gate.json"
[ "$PARITY" = "skip" ] || set -- "$@" --parity "$parity_json"
[ "$ALLOW_OVERLAP" != "1" ] || set -- "$@" --allow-overlap
exec "$@"
