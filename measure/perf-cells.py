# measure/perf.sh 가 낸 perf.json 을 docs/background.md 10절과 같은 꼴의 표로 옮기고, galpi 의 중앙값이 다른 도구보다 나쁜 칸을 센다.
# 사용: python3 measure/perf-cells.py <perf.json> [<perf.json> ...]   뒤의 파일이 같은 저장소와 도구의 값을 덮는다.
# 견주는 칸: 처음 색인 시간, 최대 메모리, 색인 크기, 수정 반영(띄운 서버, 명령), 기호마다의 질의 시간. 두 도구가 모두 값을 낸 칸만 센다.
import json
import sys

TOOLS = [("galpi", "galpi"), ("codegraph", "CodeGraph"), ("gortex", "Gortex"), ("madar", "Madar")]
repos = {}
for path in sys.argv[1:]:
    for name, repo in json.load(open(path))["repos"].items():
        kept = repos.setdefault(name, {"symbols": repo["symbols"], "tools": {}})
        kept["tools"].update(repo["tools"])


def num(value):
    if value >= 100:
        return f"{value:,.0f}"
    if value >= 10:
        return f"{value:.1f}"
    return f"{value:.2f}" if value < 1 else f"{value:.1f}"


def spread(stat):
    return f"{num(stat['median'])} ({num(stat['min'])}–{num(stat['max'])})"


def failed(part):
    return (part or {}).get("status") or (part or {}).get("note") or "값 없음"


def index_cell(tool, key, ranged):
    index = (tool or {}).get("index")
    if not index or not index.get("ok"):
        return failed(index)
    return spread(index[key]) if ranged else num(index[key]["median"])


def timed_cell(tool, key):
    part = (tool or {}).get(key)
    if part is None:
        return "명령 없음" if key == "command" and tool and tool.get("index", {}).get("ok") else failed((tool or {}).get("index"))
    if part.get("none"):
        return "명령 없음"
    if not part.get("ok") or part.get("median") is None:
        return part.get("note") or "값 없음"
    return spread(part)


def query_cell(tool):
    query = (tool or {}).get("query")
    if not query or not query.get("ok"):
        return failed((tool or {}).get("index")) if not query else (query.get("note") or "값 없음")
    return ", ".join(num(symbol["median"]) if symbol.get("ok") and symbol.get("median") is not None else (symbol.get("note") or "실패") for symbol in query["symbols"])


def files(repo):
    index = repo["tools"].get("galpi", {}).get("index", {})
    return f"{index['last']['files']:,}" if index.get("ok") else "-"


def table(title, first, cell):
    print(f"{title}\n")
    print(f"| 저장소 | {first[0]} | " + " | ".join(label for _, label in TOOLS) + " |")
    print("| --- | --- | " + " | ".join("---" for _ in TOOLS) + " |")
    for name, repo in repos.items():
        print(f"| {name.removeprefix('py-').removeprefix('go-')} | {first[1](repo)} | " + " | ".join(cell(repo["tools"].get(key)) for key, _ in TOOLS) + " |")
    print()


count = ("코드 파일", files)
table("처음 색인 시간 (ms)", count, lambda tool: index_cell(tool, "wall", True))
table("처음 색인의 최대 메모리 (MB)", count, lambda tool: index_cell(tool, "rss", False))
table("색인 크기 (MB)", count, lambda tool: index_cell(tool, "size", False))
table("수정 반영, 띄운 서버 (ms)", count, lambda tool: timed_cell(tool, "served"))
table("수정 반영, 명령 (ms)", count, lambda tool: timed_cell(tool, "command"))
table("질의 한 번 (ms, 기호 셋의 중앙값)", ("물은 기호", lambda repo: ", ".join(f"`{symbol.split('@')[0]}`" for symbol in repo["symbols"])), query_cell)

def callers_cell(tool):
    query = (tool or {}).get("query")
    if not query or not query.get("symbols"):
        return failed((tool or {}).get("index"))
    out = []
    for symbol in query["symbols"]:
        got, total = symbol.get("returned"), symbol.get("total")
        out.append("0" if not symbol.get("ok") and symbol.get("note") == "호출자 0" else ("-" if got is None else (f"{got}/{total}" if total is not None else str(got))))
    return ", ".join(out)


table("질의가 돌려준 호출자 수 (돌려준 수/도구가 적은 전체)", ("물은 기호", lambda repo: ", ".join(f"`{symbol.split('@')[0]}`" for symbol in repo["symbols"])), callers_cell)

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
                lost.append(f"{name} {key} {what}: {num(mine)} 대 {num(other)}")
print(f"견준 칸 {cells}, galpi 의 중앙값이 나쁜 칸 {worse}")
for line in lost:
    print(f"  {line}")

# engine-python.md 4절에 넣는 galpi 만의 표.
print("\ngalpi 만\n")
print("| 저장소 | 코드 파일 | 처음 색인 (ms) | 최대 메모리 (MB) | 색인 크기 (MB) | 질의 한 번 (ms, 기호 셋) | 수정 반영, 띄운 서버 (ms) | 수정 반영, 명령 (ms) |")
print("| --- | --- | --- | --- | --- | --- | --- | --- |")
for name, repo in repos.items():
    tool = repo["tools"].get("galpi")
    print(f"| {name.removeprefix('py-').removeprefix('go-')} | {files(repo)} | {index_cell(tool, 'wall', True)} | {index_cell(tool, 'rss', False)} | {index_cell(tool, 'size', False)} | {query_cell(tool)} | {timed_cell(tool, 'served')} | {timed_cell(tool, 'command')} |")
