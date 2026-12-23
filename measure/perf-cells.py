# Turns the perf.json written by measure/perf.sh into tables and counts the cells where galpi's median is worse than another tool's.
# Usage: python3 measure/perf-cells.py <perf.json> [<perf.json> ...]   Later files override values for the same repository and tool.
# Cells compared: first-index time, peak memory, index size, edit reflection (running server, command), query time per symbol. Only cells where both tools have a value count.
import json
import sys

NAMES = [("galpi", "galpi"), ("codegraph", "CodeGraph"), ("gortex", "Gortex"), ("spannercg", "SpannerCG"), ("madar", "Madar")]
repos = {}
for path in sys.argv[1:]:
    for name, repo in json.load(open(path))["repos"].items():
        kept = repos.setdefault(name, {"symbols": repo["symbols"], "tools": {}})
        kept["tools"].update(repo["tools"])
TOOLS = [(key, label) for key, label in NAMES if any(key in repo["tools"] for repo in repos.values())]


def num(value):
    if value >= 100:
        return f"{value:,.0f}"
    if value >= 10:
        return f"{value:.1f}"
    return f"{value:.2f}" if value < 1 else f"{value:.1f}"


def spread(stat):
    return f"{num(stat['median'])} ({num(stat['min'])}–{num(stat['max'])})"


def failed(part):
    return (part or {}).get("status") or (part or {}).get("note") or "no value"


def index_cell(tool, key, ranged):
    index = (tool or {}).get("index")
    if not index or not index.get("ok"):
        return failed(index)
    return spread(index[key]) if ranged else num(index[key]["median"])


def timed_cell(tool, key):
    part = (tool or {}).get(key)
    if part is None:
        return "no command" if key == "command" and tool and tool.get("index", {}).get("ok") else failed((tool or {}).get("index"))
    if part.get("none"):
        return "no command"
    if not part.get("ok") or part.get("median") is None:
        return part.get("note") or "no value"
    return spread(part)


def query_cell(tool):
    query = (tool or {}).get("query")
    if not query or not query.get("ok"):
        return failed((tool or {}).get("index")) if not query else (query.get("note") or "no value")
    return ", ".join(num(symbol["median"]) if symbol.get("ok") and symbol.get("median") is not None else (symbol.get("note") or "failed") for symbol in query["symbols"])


def files(repo):
    index = repo["tools"].get("galpi", {}).get("index", {})
    return f"{index['last']['files']:,}" if index.get("ok") else "-"


def table(title, first, cell):
    print(f"{title}\n")
    print(f"| repository | {first[0]} | " + " | ".join(label for _, label in TOOLS) + " |")
    print("| --- | --- | " + " | ".join("---" for _ in TOOLS) + " |")
    for name, repo in repos.items():
        print(f"| {name.removeprefix('py-').removeprefix('go-')} | {first[1](repo)} | " + " | ".join(cell(repo["tools"].get(key)) for key, _ in TOOLS) + " |")
    print()


count = ("code files", files)
table("First index time (ms)", count, lambda tool: index_cell(tool, "wall", True))
table("Peak memory of the first index (MB)", count, lambda tool: index_cell(tool, "rss", False))
table("Index size (MB)", count, lambda tool: index_cell(tool, "size", False))
table("Edit reflection, running server (ms)", count, lambda tool: timed_cell(tool, "served"))
table("Edit reflection, command (ms)", count, lambda tool: timed_cell(tool, "command"))
table("Single query (ms, median of three symbols)", ("symbols asked", lambda repo: ", ".join(f"`{symbol.split('@')[0]}`" for symbol in repo["symbols"])), query_cell)

def callers_cell(tool):
    query = (tool or {}).get("query")
    if not query or not query.get("symbols"):
        return failed((tool or {}).get("index"))
    out = []
    for symbol in query["symbols"]:
        got, total = symbol.get("returned"), symbol.get("total")
        out.append("0" if not symbol.get("ok") and symbol.get("note") == "no callers" else ("-" if got is None else (f"{got}/{total}" if total is not None else str(got))))
    return ", ".join(out)


table("Callers returned by the query (returned/total the tool reports)", ("symbols asked", lambda repo: ", ".join(f"`{symbol.split('@')[0]}`" for symbol in repo["symbols"])), callers_cell)

cells = worse = 0
lost = []
for name, repo in repos.items():
    ours = repo["tools"].get("galpi", {})
    for key, _ in TOOLS[1:]:
        theirs = repo["tools"].get(key, {})
        pairs = []
        for part in ("wall", "rss", "size"):
            if ours.get("index", {}).get("ok") and theirs.get("index", {}).get("ok"):
                pairs.append((f"index.{part}", ours["index"][part]["median"], theirs["index"][part]["median"]))
        for part in ("served", "command"):
            a, b = ours.get(part), theirs.get(part)
            if a and b and a.get("ok") and b.get("ok") and a.get("median") is not None and b.get("median") is not None:
                pairs.append((part, a["median"], b["median"]))
        a, b = ours.get("query"), theirs.get("query")
        if a and b and a.get("ok") and b.get("ok"):
            for x, y in zip(a["symbols"], b["symbols"]):
                if x.get("ok") and y.get("ok") and x.get("median") is not None and y.get("median") is not None:
                    pairs.append((f"query.{x['symbol'].split('@')[0]}", x["median"], y["median"]))
        for what, mine, other in pairs:
            cells += 1
            if mine > other:
                worse += 1
                lost.append(f"{name} {key} {what}: {num(mine)} vs {num(other)}")
print(f"cells compared {cells}, cells where galpi's median is worse {worse}")
for line in lost:
    print(f"  {line}")

# A galpi-only table.
print("\ngalpi only\n")
print("| repository | code files | first index (ms) | peak memory (MB) | index size (MB) | single query (ms, three symbols) | edit reflection, running server (ms) | edit reflection, command (ms) |")
print("| --- | --- | --- | --- | --- | --- | --- | --- |")
for name, repo in repos.items():
    tool = repo["tools"].get("galpi")
    print(f"| {name.removeprefix('py-').removeprefix('go-')} | {files(repo)} | {index_cell(tool, 'wall', True)} | {index_cell(tool, 'rss', False)} | {index_cell(tool, 'size', False)} | {query_cell(tool)} | {timed_cell(tool, 'served')} | {timed_cell(tool, 'command')} |")
