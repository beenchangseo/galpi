"""The configs of every agent in tests/agents.jsonl, for measure/install.sh.

agents.py write <home>                     writes each config with another server in it, in the form the agent's documentation shows
agents.py check <home> <binary> <symbol>   reads our entry from each config, starts the server with it and asks a first question
"""
import json, pathlib, platform, re, subprocess, sys, tomllib

command, home = sys.argv[1], pathlib.Path(sys.argv[2])
rows = {}
for line in (pathlib.Path(__file__).parent.parent / "tests/agents.jsonl").read_text().splitlines():
    row = json.loads(line)
    if platform.system() == "Darwin":
        row |= row.get("macos", {})
    rows.setdefault(row["agent"], row)


def yaml_fields(text, name):
    """The fields of one entry, two steps deep and each a JSON value, as both this file and the installer write them."""
    block = re.search(rf"^  {name}:\n((?:    .*\n)+)", text, re.M).group(1)
    return {key: json.loads(value) for key, value in (line.strip().split(": ", 1) for line in block.splitlines())}


def entries(row, text):
    if row["file"].endswith(".yaml"):
        return {name: yaml_fields(text, name) for name in ("other", "galpi")}
    # The only comment is the one written below.
    return (tomllib.loads(text) if row["file"].endswith(".toml") else json.loads(text))[row["servers"]]


def documented(row, name, program, argument):
    entry = json.dumps(row["entry"]).replace('"@"', json.dumps(program)).replace('"serve"', json.dumps(argument)).replace('"galpi"', json.dumps(name))
    return json.loads(entry)


def ask(entry, symbol):
    words = entry["command"] if isinstance(entry.get("command"), list) else [entry.get("command") or entry["cmd"], *entry["args"]]
    server = subprocess.Popen(words, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)

    def request(id, method, params):
        server.stdin.write(json.dumps({"jsonrpc": "2.0", "id": id, "method": method, "params": params}) + "\n")
        server.stdin.flush()
        while True:
            message = json.loads(server.stdout.readline())
            if message.get("id") == id:
                return message["result"]

    request(1, "initialize", {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "measure", "version": "0"}})
    server.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
    answer = request(2, "tools/call", {"name": "find_symbol", "arguments": {"name": symbol}})["content"][0]["text"]
    server.kill()
    server.wait()
    # The answer is text. Source lines are "<line number>| <content>"; call sites are "<line> <enclosing definition>" lines indented under the file name.
    lines = len(re.findall(r"^\d+\| ", answer, re.M))
    assert lines > 0 and re.search(r"^callers: ", answer, re.M), answer
    return lines, len(re.findall(r"^  [0-9]+ ", answer, re.M))


if command == "write":
    for row in rows.values():
        path, other = home / row["file"], documented(row, "other", "/bin/echo", "hi")
        # The agent's own CLI may have written it already.
        if path.exists():
            continue
        path.parent.mkdir(parents=True, exist_ok=True)
        if path.suffix == ".toml":
            text = f"# kept\n[{row['servers']}.other]\n" + "".join(f"{key} = {json.dumps(value)}\n" for key, value in other.items())
        elif path.suffix == ".yaml":
            text = f"# kept\n{row['servers']}:\n  other:\n" + "".join(f"    {key}: {json.dumps(value)}\n" for key, value in other.items())
        else:
            text = json.dumps({"schema_version": 1, row["servers"]: {"other": other}}, indent=2)
        path.write_text(text)
else:
    binary, symbol = sys.argv[3:]
    for name, row in rows.items():
        found = entries(row, (home / row["file"]).read_text())
        assert found["galpi"] == documented(row, "galpi", binary, "serve"), (name, found)
        assert "other" in found, (name, found)
        lines, sites = ask(found["galpi"], symbol)
    print(f"- separately started MCP query, with the entry in the config of each of {len(rows)} agents: got {lines} source lines of `{symbol}` and {sites} call sites ({binary} serve)")
