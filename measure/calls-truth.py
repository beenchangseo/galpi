#!/usr/bin/env python3
# Truth side (Python): emits which declaration pyright resolved each called name to (the call-link measurement).
# Usage: python3 calls-truth.py <repository folder> <output jsonl> [number of language servers]
#   Each output line has the same shape as calls-truth.mjs: file (f), line (l), name (n), called by bare name (x), declaration found (r), has a declaration outside the repository (o), declarations (d).
#   A declaration is [file, name, line, kind, is a function or class definition, first line of the declaration, last line, is a top-level variable]; only in-repository ones are written.
# Call sites are counted with Python's ast: call expressions whose callee is a single name (f()) or an attribute (a.f()). Decorators without parentheses are not call expressions and are not counted.
# Declarations come from asking the pyright language server "go to definition". The line is the line where the called name is written.
# Roots (folders where import lookup starts) are found by this script itself, with the same rule the engine uses, and given to pyright. The engine's roots are not used.
# The pyright config file is written to a work folder next to the output folder. Nothing is written to the repository, and its code is only read.
#
# Fields: python3 calls-truth.py <repository folder> <output jsonl> <number of language servers> fields
#   writes the places of class and instance attributes instead, in the form measure/properties-compare.mjs reads: file, line, name, k "use", the declarations [file, line] in the repository (d), whether one is outside it (o).
#   A place is an attribute access x.name (ast.Attribute, read, written or deleted) for which "go to definition" gives a declaration of an attribute: a name bound in a class body (x = v, x: T),
#   a name set through an object (self.x = v), or a name listed in __slots__. The line is that of the name, at the place and at the declaration. Each access is one row, also several of one name on a line.
#   What pyright resolves to a function, class, module or variable of a file's top level, and what it does not resolve, is not written. Of an access that resolves to both, only the attribute declarations are.
#   pyright gives the declarations of the first class in the order of ancestors that writes a type for the name, or else of the first that sets it: those with a written type, or else all of them.
#   Where the line of such an access also binds that name in a class body (id = Column(ForeignKey(Parent.id))), a second row without a declaration follows. The engine lists the binding as a place of its own class,
#   pyright is not asked about it (at the name it gives the class's own declarations, not the one an access resolves to), and the comparison knows places by line: it counts that line as not decided.
import ast
import json
import os
import subprocess
import sys
import threading
import tomllib
from concurrent.futures import ThreadPoolExecutor
from urllib.parse import unquote, urlparse

HERE = os.path.dirname(os.path.abspath(__file__))
SERVER = os.path.join(HERE, "truth-py", "node_modules", "pyright", "langserver.index.js")
SKIP = {"node_modules", "__pycache__"}
MARKERS = ("pyproject.toml", "setup.py", "setup.cfg")
WINDOW = 256  # how many requests may be outstanding at once


def walk(root):
    for folder, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if not d.startswith(".") and d not in SKIP)
        for name in sorted(files):
            if name.endswith(".py") and not name.startswith("."):
                yield os.path.join(folder, name)


def declared(project):
    """Source folders declared by pyproject.toml. Five places are read: setuptools packages.find.where, setuptools package-dir, pytest pythonpath, mypy mypy_path, pyright extraPaths."""
    try:
        with open(os.path.join(project, "pyproject.toml"), "rb") as f:
            tool = tomllib.load(f).get("tool", {})
    except (OSError, tomllib.TOMLDecodeError):
        return []
    setuptools = tool.get("setuptools", {})
    found = []
    where = setuptools.get("packages", {})
    where = where.get("find", {}).get("where", []) if isinstance(where, dict) else []
    found += where if isinstance(where, list) else [where]
    package_dir = setuptools.get("package-dir", {})
    found += list(package_dir.values()) if isinstance(package_dir, dict) else []
    for value in (
        tool.get("pytest", {}).get("ini_options", {}).get("pythonpath", []),
        tool.get("mypy", {}).get("mypy_path", []),
        tool.get("pyright", {}).get("extraPaths", []),
    ):
        found += value.replace(":", " ").split() if isinstance(value, str) else list(value)
    return [os.path.normpath(os.path.join(project, p)) for p in found if isinstance(p, str)]


def projects(root):
    """Per project, [folder, its own roots]. A project is a folder with a config file and no __init__.py. The repository folder is always a project."""
    found = []
    for folder, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if not d.startswith(".") and d not in SKIP]
        if folder == root or (any(m in files for m in MARKERS) and "__init__.py" not in files):
            roots = [folder]
            for extra in [os.path.join(folder, "src"), *declared(folder)]:
                if os.path.isdir(extra) and extra not in roots:
                    roots.append(extra)
            found.append((folder, roots))
    return found


def utf16(text):
    return len(text.encode("utf-16-le")) // 2


class Source:
    """Call sites and declarations read from one file."""

    def __init__(self, path):
        self.sites = {}  # (line, name, called by bare name) → (line, UTF-16 column)
        self.defs = {}  # line → [(name, kind, first line, last line)]
        self.tops = {}  # line → names bound at file top level
        self.uses = {}  # (line, UTF-16 column) of the name of an attribute access → name
        self.fields = set()  # (line, UTF-16 column) where an attribute is declared
        self.bound = set()  # (line, name) bound in a class body
        try:
            with open(path, "rb") as f:
                raw = f.read()
            self.text = raw.decode("utf-8")
            tree = ast.parse(raw)
        except (OSError, SyntaxError, ValueError, RecursionError):
            self.text = None
            return
        lines = raw.split(b"\n")
        column = lambda line, col: utf16(lines[line - 1][:col].decode("utf-8", "replace"))
        for node in ast.walk(tree):
            if isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                first = min([node.lineno, *(d.lineno for d in node.decorator_list)])
                self.defs.setdefault(node.lineno, []).append((node.name, type(node).__name__, first, node.end_lineno))
            elif isinstance(node, ast.Call):
                func = node.func
                if isinstance(func, ast.Name):
                    self.sites.setdefault((func.lineno, func.id, 1), (func.lineno, column(func.lineno, func.col_offset)))
                elif isinstance(func, ast.Attribute):
                    col = func.end_col_offset - len(func.attr.encode())
                    self.sites.setdefault((func.end_lineno, func.attr, 0), (func.end_lineno, column(func.end_lineno, col)))
            if isinstance(node, ast.Attribute):
                at = (node.end_lineno, column(node.end_lineno, node.end_col_offset - len(node.attr.encode())))
                self.uses[at] = node.attr
                if isinstance(node.ctx, ast.Store):
                    self.fields.add(at)
            elif isinstance(node, ast.ClassDef):
                # Names bound in the class body, not in the functions, classes and comprehensions inside it.
                todo = list(node.body)
                while todo:
                    inner = todo.pop()
                    if isinstance(inner, ast.Name) and isinstance(inner.ctx, ast.Store):
                        self.fields.add((inner.lineno, column(inner.lineno, inner.col_offset)))
                        self.bound.add((inner.lineno, inner.id))
                    if isinstance(inner, ast.Assign) and any(isinstance(t, ast.Name) and t.id == "__slots__" for t in inner.targets):
                        self.fields.update((s.lineno, column(s.lineno, s.col_offset)) for s in ast.walk(inner.value) if isinstance(s, ast.Constant))
                    if not isinstance(inner, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef, ast.Lambda, ast.ListComp, ast.SetComp, ast.DictComp, ast.GeneratorExp)):
                        todo.extend(ast.iter_child_nodes(inner))
        self._bind(tree.body)

    def _bind(self, body):
        """Names bound to values at file top level. Inside conditionals and try is still module scope; inside functions and classes is not."""
        for stmt in body:
            if isinstance(stmt, (ast.FunctionDef, ast.AsyncFunctionDef, ast.ClassDef)):
                continue
            targets = stmt.targets if isinstance(stmt, ast.Assign) else [stmt.target] if isinstance(stmt, (ast.AnnAssign, ast.AugAssign)) else []
            for target in targets:
                for name in ast.walk(target):
                    if isinstance(name, ast.Name):
                        self.tops.setdefault(name.lineno, set()).add(name.id)
            for block in ("body", "orelse", "finalbody"):
                self._bind(getattr(stmt, block, []))
            for handler in getattr(stmt, "handlers", []):
                self._bind(handler.body)

    def word(self, line, col):
        """The name starting at that position."""
        rows = self.text.split("\n")
        if line > len(rows):
            return ""
        row = rows[line - 1]
        # Columns are UTF-16 units. Convert to the character count before that point.
        at = 0
        while at < len(row) and utf16(row[:at]) < col:
            at += 1
        end = at
        while end < len(row) and (row[end].isalnum() or row[end] == "_"):
            end += 1
        return row[at:end]


class Server:
    """One pyright language server."""

    def __init__(self, work):
        self.proc = subprocess.Popen(
            ["node", "--max-old-space-size=8192", SERVER, "--stdio"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, cwd=work
        )
        self.next, self.waiting, self.lock = 0, {}, threading.Lock()
        threading.Thread(target=self._read, daemon=True).start()
        uri = "file://" + work
        self.ask(
            "initialize",
            {
                "processId": os.getpid(),
                "rootUri": uri,
                "workspaceFolders": [{"uri": uri, "name": "work"}],
                "capabilities": {"textDocument": {"definition": {"linkSupport": False}}, "workspace": {"configuration": True, "workspaceFolders": True}},
            },
        ).wait()
        self.tell("initialized", {})

    def _send(self, message):
        body = json.dumps(message).encode()
        with self.lock:
            self.proc.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
            self.proc.stdin.flush()

    def _read(self):
        out = self.proc.stdout
        while True:
            length = 0
            while (line := out.readline()) not in (b"\r\n", b""):
                if line.lower().startswith(b"content-length:"):
                    length = int(line.split(b":")[1])
            if not length:
                return
            message = json.loads(out.read(length))
            if "method" in message:
                # Requests from the server (configuration, capability registration) get empty answers. Settings live only in the config file.
                if "id" in message:
                    result = [None] * len(message["params"].get("items", [])) if message["method"] == "workspace/configuration" else None
                    self._send({"jsonrpc": "2.0", "id": message["id"], "result": result})
            elif message.get("id") in self.waiting:
                slot = self.waiting.pop(message["id"])
                slot.result = message.get("result")
                slot.set()

    def ask(self, method, params):
        slot = threading.Event()
        slot.result = None
        self.next += 1
        self.waiting[self.next] = slot
        self._send({"jsonrpc": "2.0", "id": self.next, "method": method, "params": params})
        return slot

    def tell(self, method, params):
        self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def close(self):
        self.proc.kill()


def main():
    root = os.path.realpath(sys.argv[1])
    out_path = os.path.abspath(sys.argv[2])
    servers = int(sys.argv[3]) if len(sys.argv) > 3 else 4
    fields = sys.argv[4:] == ["fields"]
    work = os.path.join(os.path.dirname(out_path), "pyright-calls", os.path.basename(root))
    os.makedirs(work, exist_ok=True)

    found = projects(root)
    every = [r for _, roots in found for r in roots]
    here = os.path.relpath(root, work)
    config = {
        "include": [here],
        "exclude": [f"{here}/**/node_modules", f"{here}/**/__pycache__", f"{here}/**/.*"],
        "typeCheckingMode": "off",
        # A file uses the environment of the innermost project containing it. pyright picks the first matching environment, so deeper folders come first.
        "executionEnvironments": [
            {"root": folder, "extraPaths": roots[1:] + [r for r in every if r not in roots]} for folder, roots in sorted(found, key=lambda p: -len(p[0]))
        ],
    }
    with open(os.path.join(work, "pyrightconfig.json"), "w") as f:
        json.dump(config, f, indent=2)

    files = list(walk(root))
    cache, cache_lock = {}, threading.Lock()

    def source(path):
        with cache_lock:
            if path not in cache:
                cache[path] = Source(path)
            return cache[path]

    rel = lambda path: os.path.relpath(path, root)
    inside = lambda path: path.startswith(root + os.sep) and not any(p.startswith(".") or p in SKIP for p in rel(path).split(os.sep))
    rows = {}

    def work_on(share):
        server = Server(work)
        for path in share:
            src = source(path)
            sites = {at: at for at in src.uses} if fields else src.sites
            if src.text is None or not sites:
                continue
            uri = "file://" + path
            server.tell("textDocument/didOpen", {"textDocument": {"uri": uri, "languageId": "python", "version": 1, "text": src.text}})
            keys = list(sites)
            answers = []
            for start in range(0, len(keys), WINDOW):
                asked = [
                    server.ask("textDocument/definition", {"textDocument": {"uri": uri}, "position": {"line": sites[k][0] - 1, "character": sites[k][1]}})
                    for k in keys[start : start + WINDOW]
                ]
                for slot in asked:
                    slot.wait()
                    answers.append(slot.result)
            server.tell("textDocument/didClose", {"textDocument": {"uri": uri}})
            here_rows = []
            for key, answer in zip(keys, answers):
                locations = answer if isinstance(answer, list) else [answer] if answer else []
                if fields:
                    outside, decls = False, []
                    for location in locations:
                        target, at = unquote(urlparse(location["uri"]).path), location["range"]["start"]
                        if (at["line"] + 1, at["character"]) not in source(target).fields:
                            continue
                        if target.endswith(".py") and inside(target):
                            decls.append([rel(target), at["line"] + 1])
                        else:
                            outside = True
                    if decls or outside:
                        unique = [list(d) for d in dict.fromkeys(tuple(d) for d in decls)]
                        here_rows.append({"file": rel(path), "line": key[0], "name": src.uses[key], "k": "use", "d": unique, "o": outside, "l": key[0], "n": src.uses[key], "x": key[1]})
                        if (key[0], src.uses[key]) in src.bound:
                            here_rows.append({**here_rows[-1], "d": [], "o": False, "x": -1})
                    continue
                line, name, lexical = key
                outside, decls = False, []
                for location in locations:
                    target = unquote(urlparse(location["uri"]).path)
                    at = location["range"]["start"]
                    if not target.endswith(".py") or not inside(target):
                        outside = True
                        continue
                    there = source(target)
                    if there.text is None:
                        continue
                    row, named = at["line"] + 1, there.word(at["line"] + 1, at["character"])
                    hit = [d for d in there.defs.get(row, []) if d[0] == named]
                    if hit:
                        decls += [[rel(target), d[0], row, d[1], True, d[2], d[3], 0] for d in hit]
                    else:
                        top = 1 if named in there.tops.get(row, ()) else 0
                        decls.append([rel(target), named or None, row, "Variable" if top else "Other", False, row, row, top])
                unique = [list(d) for d in dict.fromkeys(tuple(d) for d in decls)]
                here_rows.append({"f": rel(path), "l": line, "n": name, "x": lexical, "j": 0, "r": bool(locations), "o": outside, "d": unique})
            rows[path] = here_rows
        server.close()

    # Deal files round-robin in size order so large files do not pile up on one server.
    ordered = sorted(files, key=lambda p: -os.path.getsize(p))
    shares = [ordered[i::servers] for i in range(servers)]
    with ThreadPoolExecutor(servers) as pool:
        for done in [pool.submit(work_on, share) for share in shares if share]:
            done.result()

    count = 0
    with open(out_path, "w") as out:
        for path in files:
            for row in sorted(rows.get(path, []), key=lambda r: (r["l"], r["n"], r["x"])):
                if fields:
                    row = {k: row[k] for k in ("file", "line", "name", "k", "d", "o")}
                out.write(json.dumps(row, ensure_ascii=False, separators=(",", ":")) + "\n")
                count += 1
    what = "places of attributes" if fields else "call sites"
    print(f"{os.path.basename(root)}: {len(found)} projects, {len(files)} files, {count} {what} (pyright 1.1.414, {servers} language servers)", file=sys.stderr)


if __name__ == "__main__":
    main()
