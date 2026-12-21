#!/usr/bin/env python3
"""Evaluates an interleaved A/B perf.json (galpi vs galpi-base) and optional same-index.py parity results.

Usage:
  python3 -I measure/gate-check.py --perf <perf.json> [--parity <parity.json>] [--md <gate.md>] [--json <gate.json>]
  python3 -I measure/gate-check.py --self-check

Exit status:
  0 when all checks pass (or under --mode warn)
  1 when any performance regression, status/caller mismatch, leftover process, or strict parity mismatch is found
"""
import argparse
import json
import os
import sys


def env_float(name, default):
    raw = os.environ.get(name)
    return float(raw) if raw not in (None, "") else default


def default_thresholds():
    return {
        "index_pct": env_float("MAX_INDEX_PCT", 10.0),
        "index_ms": env_float("MIN_INDEX_MS", 50.0),
        "rss_pct": env_float("MAX_RSS_PCT", 15.0),
        "rss_mb": env_float("MIN_RSS_MB", 10.0),
        "size_pct": env_float("MAX_SIZE_PCT", 10.0),
        "size_mb": env_float("MIN_SIZE_MB", 0.5),
        "cmd_pct": env_float("MAX_CMD_PCT", 15.0),
        "cmd_ms": env_float("MIN_CMD_MS", 25.0),
        "served_pct": env_float("MAX_SERVED_PCT", 25.0),
        "served_ms": env_float("MIN_SERVED_MS", 25.0),
        "query_pct": env_float("MAX_QUERY_PCT", 25.0),
        "query_ms": env_float("MIN_QUERY_MS", 0.5),
    }


def num(value):
    if value is None:
        return "-"
    if value >= 100:
        return f"{value:,.0f}"
    if value >= 10:
        return f"{value:.1f}"
    return f"{value:.2f}" if value < 1 else f"{value:.1f}"


def pct_str(base, head):
    if base is None or head is None or base == 0:
        return "-"
    delta = (head - base) / base * 100.0
    return f"{delta:+.1f}%"


def overlaps(base_stat, head_stat):
    b_max = base_stat.get("max")
    h_min = head_stat.get("min")
    return b_max is not None and h_min is not None and h_min <= b_max


def check_metric(failures, warnings, repo, label, unit, base_stat, head_stat, max_pct, min_abs, allow_overlap):
    if not base_stat or base_stat.get("median") is None:
        return
    if not head_stat or head_stat.get("median") is None:
        failures.append(f"{repo} / {label}: missing value (base {num(base_stat['median'])} {unit})")
        return
    base_v = float(base_stat["median"])
    head_v = float(head_stat["median"])
    diff = head_v - base_v
    if diff <= 0:
        return
    pct = (diff / base_v * 100.0) if base_v > 0 else float("inf")
    if pct <= max_pct or diff < min_abs:
        return
    ov = overlaps(base_stat, head_stat)
    note = " (ranges overlap)" if ov else ""
    msg = (
        f"{repo} / {label}: {num(base_v)} -> {num(head_v)} {unit} "
        f"({pct:+.1f}%, +{num(diff)} {unit}; limit +{max_pct:.0f}% & +{num(min_abs)} {unit}){note}"
    )
    if allow_overlap and ov:
        warnings.append(msg)
    else:
        failures.append(msg)


def evaluate(perf, parity=None, thresholds=None, parity_mode="strict", allow_overlap=False):
    th = thresholds or default_thresholds()
    failures = []
    warnings = []
    rows = []

    leftovers = perf.get("leftovers") or []
    if leftovers:
        failures.append(f"leftover processes after benchmark: {'; '.join(leftovers)}")

    parity_map = parity or {}
    if parity_mode != "skip":
        for repo, res in parity_map.items():
            if not res.get("ok"):
                msg = f"{repo} / same-index parity: differs from base ({res.get('summary') or res.get('output', '').strip()[:120]})"
                if parity_mode == "strict":
                    failures.append(msg)
                else:
                    warnings.append(msg)

    for repo, data in perf.get("repos", {}).items():
        tools = data.get("tools", {})
        base = tools.get("galpi-base")
        head = tools.get("galpi")
        if not base or not head:
            failures.append(f"{repo}: perf.json must contain both 'galpi' and 'galpi-base'")
            continue

        b_idx, h_idx = base.get("index") or {}, head.get("index") or {}
        if b_idx.get("ok") and not h_idx.get("ok"):
            failures.append(f"{repo} / index: head failed ({h_idx.get('status')} {h_idx.get('note') or ''})")
        elif b_idx.get("ok") and h_idx.get("ok"):
            check_metric(failures, warnings, repo, "first index", "ms", b_idx.get("wall"), h_idx.get("wall"), th["index_pct"], th["index_ms"], allow_overlap)
            check_metric(failures, warnings, repo, "peak RSS", "MB", b_idx.get("rss"), h_idx.get("rss"), th["rss_pct"], th["rss_mb"], False)
            check_metric(failures, warnings, repo, "index size", "MB", b_idx.get("size"), h_idx.get("size"), th["size_pct"], th["size_mb"], False)

        b_cmd, h_cmd = base.get("command") or {}, head.get("command") or {}
        if b_cmd.get("ok") and not h_cmd.get("ok"):
            failures.append(f"{repo} / edit (command): head failed ({h_cmd.get('note') or 'no value'})")
        elif b_cmd.get("ok") and h_cmd.get("ok"):
            check_metric(failures, warnings, repo, "edit (command)", "ms", b_cmd, h_cmd, th["cmd_pct"], th["cmd_ms"], allow_overlap)

        b_srv, h_srv = base.get("served") or {}, head.get("served") or {}
        if b_srv.get("ok") and not h_srv.get("ok"):
            failures.append(f"{repo} / edit (server): head failed ({h_srv.get('note') or 'no value'})")
        elif b_srv.get("ok") and h_srv.get("ok"):
            check_metric(failures, warnings, repo, "edit (server)", "ms", b_srv, h_srv, th["served_pct"], th["served_ms"], allow_overlap)

        b_q, h_q = base.get("query") or {}, head.get("query") or {}
        q_deltas = []
        if b_q.get("ok") and not h_q.get("ok"):
            failures.append(f"{repo} / query stage: head failed ({h_q.get('note') or 'no value'})")
        elif b_q.get("ok") and h_q.get("ok"):
            for bs, hs in zip(b_q.get("symbols", []), h_q.get("symbols", [])):
                sym = bs["symbol"].split("@")[0]
                if bs.get("ok") and not hs.get("ok"):
                    failures.append(f"{repo} / query `{sym}`: head failed ({hs.get('note') or 'failed'})")
                    q_deltas.append(f"`{sym}`: FAIL")
                elif bs.get("ok") and hs.get("ok"):
                    if parity_mode != "skip" and (bs.get("returned") != hs.get("returned") or bs.get("total") != hs.get("total")):
                        msg = (
                            f"{repo} / query `{sym}` callers changed: "
                            f"{bs.get('returned')}/{bs.get('total')} -> {hs.get('returned')}/{hs.get('total')}"
                        )
                        if parity_mode == "strict":
                            failures.append(msg)
                        else:
                            warnings.append(msg)
                    check_metric(failures, warnings, repo, f"query `{sym}`", "ms", bs, hs, th["query_pct"], th["query_ms"], allow_overlap)
                    q_deltas.append(f"`{sym}` {num(bs['median'])}->{num(hs['median'])}")
                elif hs.get("ok"):
                    q_deltas.append(f"`{sym}` ->{num(hs['median'])} (recovered)")

        p_state = "-"
        if repo in parity_map:
            p_state = "equal" if parity_map[repo].get("ok") else ("DIFF (warn)" if parity_mode == "warn" else "DIFF")

        rows.append({
            "repo": repo,
            "parity": p_state,
            "index_base": b_idx.get("wall", {}).get("median"),
            "index_head": h_idx.get("wall", {}).get("median"),
            "rss_base": b_idx.get("rss", {}).get("median"),
            "rss_head": h_idx.get("rss", {}).get("median"),
            "size_base": b_idx.get("size", {}).get("median"),
            "size_head": h_idx.get("size", {}).get("median"),
            "cmd_base": b_cmd.get("median") if b_cmd.get("ok") else None,
            "cmd_head": h_cmd.get("median") if h_cmd.get("ok") else None,
            "served_base": b_srv.get("median") if b_srv.get("ok") else None,
            "served_head": h_srv.get("median") if h_srv.get("ok") else None,
            "queries": ", ".join(q_deltas) if q_deltas else "-",
        })

    return {
        "ok": len(failures) == 0,
        "parity_mode": parity_mode,
        "allow_overlap": allow_overlap,
        "thresholds": th,
        "base_version": perf.get("tools", {}).get("galpi-base", {}).get("version", "-"),
        "head_version": perf.get("tools", {}).get("galpi", {}).get("version", "-"),
        "load_start": perf.get("load_start", "-"),
        "load_end": perf.get("load_end", "-"),
        "runs": perf.get("runs"),
        "rows": rows,
        "failures": failures,
        "warnings": warnings,
    }


def render_md(result):
    status = "PASS" if result["ok"] else "FAIL"
    if result["ok"] and result["warnings"]:
        status = "PASS (with warnings)"
    th = result["thresholds"]
    lines = [
        f"## Galpi Performance & Parity Gate: **{status}**",
        "",
        f"- base (`galpi-base`): `{result['base_version']}` | head (`galpi`): `{result['head_version']}` | runs: `{result['runs']}` | parity: `{result['parity_mode']}`",
        f"- load: `{result['load_start']}` -> `{result['load_end']}`",
        f"- thresholds: index `+{th['index_pct']:.0f}%` (`>={th['index_ms']:.0f}ms`), RSS `+{th['rss_pct']:.0f}%` (`>={th['rss_mb']:.0f}MB`), size `+{th['size_pct']:.0f}%` (`>={th['size_mb']:.1f}MB`), cmd edit `+{th['cmd_pct']:.0f}%` (`>={th['cmd_ms']:.0f}ms`), server edit `+{th['served_pct']:.0f}%` (`>={th['served_ms']:.0f}ms`), query `+{th['query_pct']:.0f}%` (`>={th['query_ms']:.1f}ms`)",
        "",
        "| repository | parity | first index ms (base -> head, Δ) | peak RSS MB | index MB | edit cmd ms | edit server ms | queries ms (base->head) |",
        "| --- | :---: | --- | --- | --- | --- | --- | --- |",
    ]
    for r in result["rows"]:
        idx_c = f"{num(r['index_base'])} -> {num(r['index_head'])} ({pct_str(r['index_base'], r['index_head'])})"
        rss_c = f"{num(r['rss_base'])} -> {num(r['rss_head'])} ({pct_str(r['rss_base'], r['rss_head'])})"
        sz_c = f"{num(r['size_base'])} -> {num(r['size_head'])}"
        cmd_c = f"{num(r['cmd_base'])} -> {num(r['cmd_head'])} ({pct_str(r['cmd_base'], r['cmd_head'])})"
        srv_c = f"{num(r['served_base'])} -> {num(r['served_head'])} ({pct_str(r['served_base'], r['served_head'])})"
        lines.append(f"| `{r['repo']}` | {r['parity']} | {idx_c} | {rss_c} | {sz_c} | {cmd_c} | {srv_c} | {r['queries']} |")

    if result["failures"]:
        lines.extend(["", "### Failures", ""])
        lines.extend(f"- {item}" for item in result["failures"])
    if result["warnings"]:
        lines.extend(["", "### Warnings", ""])
        lines.extend(f"- {item}" for item in result["warnings"])
    return "\n".join(lines) + "\n"


def self_check():
    def stat(med, lo=None, hi=None):
        return {"ok": True, "median": med, "min": med if lo is None else lo, "max": med if hi is None else hi, "n": 3}

    def tool(wall, rss=50.0, size=10.0, cmd=100.0, srv=70.0, q=(1.0, 0.2), q_ok=True, callers=(50, 100)):
        return {
            "index": {"ok": True, "wall": wall, "rss": stat(rss), "size": stat(size)},
            "command": stat(cmd),
            "served": stat(srv),
            "query": {
                "ok": True,
                "symbols": [
                    {**stat(q[0]), "symbol": "f@a.go", "ok": q_ok, "returned": callers[0], "total": callers[1], "note": None if q_ok else "failed"},
                    {**stat(q[1]), "symbol": "g@b.go", "ok": True, "returned": 5, "total": 5, "note": None},
                ],
            },
        }

    # 1. Clean improvement + sub-floor microsecond query jitter (0.10 -> 0.14 ms = +40% but < 0.5 ms floor) passes.
    perf_ok = {
        "runs": 3,
        "tools": {"galpi": {"version": "head"}, "galpi-base": {"version": "base"}},
        "leftovers": [],
        "repos": {
            "go-prometheus": {
                "tools": {
                    "galpi-base": tool(stat(4000, 3950, 4050), q=(1.0, 0.10)),
                    "galpi": tool(stat(3400, 3350, 3450), q=(0.9, 0.14)),
                }
            }
        },
    }
    res = evaluate(perf_ok, {"go-prometheus": {"ok": True}})
    assert res["ok"] and not res["failures"] and not res["warnings"], res

    # 2. Real +22.8% index & +27.3% command edit regression fails.
    perf_reg = {
        "runs": 3,
        "tools": {"galpi": {"version": "head"}, "galpi-base": {"version": "base"}},
        "leftovers": [],
        "repos": {
            "go-prometheus": {
                "tools": {
                    "galpi-base": tool(stat(4124, 4100, 4150), cmd=911),
                    "galpi": tool(stat(5064, 5050, 5100), cmd=1161),
                }
            }
        },
    }
    res = evaluate(perf_reg, {"go-prometheus": {"ok": True}})
    assert not res["ok"] and len(res["failures"]) == 2, res

    # 3. Query regression (1.0 -> 9.2 ms) and broken query fail.
    perf_q = {
        "runs": 3,
        "tools": {"galpi": {"version": "head"}, "galpi-base": {"version": "base"}},
        "leftovers": [],
        "repos": {
            "java-junit": {
                "tools": {
                    "galpi-base": tool(stat(2800), q=(1.0, 0.1)),
                    "galpi": tool(stat(2800), q=(9.2, 0.1)),
                }
            },
            "py-langchain": {
                "tools": {
                    "galpi-base": tool(stat(2500), q=(1.2, 0.2), q_ok=True),
                    "galpi": tool(stat(2500), q=(1.2, 0.2), q_ok=False),
                }
            },
        },
    }
    res = evaluate(perf_q)
    assert not res["ok"] and len(res["failures"]) == 2, res

    # 4. Caller count mismatch & same-index parity mismatch fail under strict, warn under warn.
    perf_callers = {
        "runs": 3,
        "tools": {"galpi": {"version": "head"}, "galpi-base": {"version": "base"}},
        "leftovers": [],
        "repos": {
            "outline": {
                "tools": {
                    "galpi-base": tool(stat(2400), callers=(50, 129)),
                    "galpi": tool(stat(2400), callers=(48, 127)),
                }
            }
        },
    }
    res_strict = evaluate(perf_callers, {"outline": {"ok": False, "summary": "call differs"}}, parity_mode="strict")
    assert not res_strict["ok"] and len(res_strict["failures"]) == 2, res_strict
    res_warn = evaluate(perf_callers, {"outline": {"ok": False, "summary": "call differs"}}, parity_mode="warn")
    assert res_warn["ok"] and len(res_warn["warnings"]) == 2, res_warn

    # 5. Overlapping timing spike downgrades to warning under allow_overlap=True, while RSS spike still fails.
    perf_ov = {
        "runs": 3,
        "tools": {"galpi": {"version": "head"}, "galpi-base": {"version": "base"}},
        "leftovers": [],
        "repos": {
            "outline": {
                "tools": {
                    "galpi-base": tool(stat(2400, 2350, 2900), rss=50.0),
                    "galpi": tool(stat(2800, 2700, 2950), rss=80.0),
                }
            }
        },
    }
    res_ov = evaluate(perf_ov, allow_overlap=True)
    assert not res_ov["ok"] and len(res_ov["warnings"]) == 1 and len(res_ov["failures"]) == 1, res_ov

    # 6. Leftover process fails.
    perf_left = {**perf_ok, "leftovers": ["123 galpi serve"]}
    assert not evaluate(perf_left)["ok"]
    print("gate-check self-check ok")


def main():
    ap = argparse.ArgumentParser(description="Check galpi A/B performance and index parity against regression thresholds.")
    ap.add_argument("--self-check", action="store_true")
    ap.add_argument("--perf", help="Path to perf.json produced by measure/perf.sh")
    ap.add_argument("--parity", help="Optional path to parity.json produced by measure/gate.sh")
    ap.add_argument("--parity-mode", choices=["strict", "warn", "skip"], default=os.environ.get("PARITY", "strict"))
    ap.add_argument("--mode", choices=["fail", "warn"], default=os.environ.get("GATE_MODE", "fail"))
    ap.add_argument("--allow-overlap", action="store_true", default=os.environ.get("ALLOW_OVERLAP", "") == "1")
    ap.add_argument("--md", help="Write Markdown report to this path")
    ap.add_argument("--json", help="Write structured JSON report to this path")
    args = ap.parse_args()

    if args.self_check:
        self_check()
        return 0

    if not args.perf:
        ap.error("--perf is required unless --self-check is set")

    perf = json.load(open(args.perf, encoding="utf-8"))
    parity = json.load(open(args.parity, encoding="utf-8")) if args.parity and os.path.exists(args.parity) else None
    result = evaluate(perf, parity=parity, parity_mode=args.parity_mode, allow_overlap=args.allow_overlap)
    md = render_md(result)
    sys.stdout.write(md)
    if args.md:
        with open(args.md, "w", encoding="utf-8") as f:
            f.write(md)
    if args.json:
        with open(args.json, "w", encoding="utf-8") as f:
            json.dump(result, f, indent=2)
    return 0 if (result["ok"] or args.mode == "warn") else 1


if __name__ == "__main__":
    sys.exit(main())
