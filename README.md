English | [한국어](README.ko.md)

<div align="center">

<img src="assets/logo.svg" alt="galpi" width="112">

# galpi

### A code graph MCP server: ask for a name, get that symbol's source and every call site

Coding agents query a prebuilt graph instead of opening files one by one.<br>
Each call site comes with the calling line and is marked confirmed or unconfirmed.

**One binary, MCP over stdio, local SQLite index, one index per worktree**

<p>
<a href="https://github.com/beenchangseo/galpi/actions/workflows/test.yml"><img src="https://github.com/beenchangseo/galpi/actions/workflows/test.yml/badge.svg" alt="test"></a>
<a href="#license"><img src="https://img.shields.io/badge/license-MIT_OR_Apache--2.0-blue" alt="license MIT OR Apache-2.0"></a>
<a href="https://github.com/beenchangseo/galpi/releases/latest"><img src="https://img.shields.io/github/v/release/beenchangseo/galpi" alt="latest release"></a>
<br>
<img src="https://img.shields.io/badge/macOS-arm64_|_x86__64-black" alt="macOS arm64 | x86_64">
<img src="https://img.shields.io/badge/Linux_musl-arm64_|_x86__64-black" alt="Linux musl arm64 | x86_64">
<img src="https://img.shields.io/badge/Windows-not_supported-lightgrey" alt="Windows not supported">
<br>
<img src="https://img.shields.io/badge/TypeScript_|_JavaScript-linked-3178c6" alt="TypeScript | JavaScript linked">
<img src="https://img.shields.io/badge/Python-linked-3776ab" alt="Python linked">
<img src="https://img.shields.io/badge/Go-linked-00add8" alt="Go linked">
<img src="https://img.shields.io/badge/Java-linked-b07219" alt="Java linked">
<img src="https://img.shields.io/badge/Rust-not_started-lightgrey" alt="Rust not started">
</p>

</div>

## Contents

- [Quick start](#quick-start)
- [Why](#why)
- [Key features](#key-features)
- [Language support](#language-support)
- [How it works](#how-it-works)
- [Reference](#reference)
- [Troubleshooting](#troubleshooting)
- [Development](#development)
- [Contributing](#contributing)
- [License](#license)

---

## Quick start

```sh
cd <repository to index>   # inside a git worktree, so the install can index it
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
```

<sub>macOS and Linux, arm64 and x86_64. Never uses sudo.<br>
Needs `curl` or `wget`, `tar`, and `shasum` or `sha256sum`.</sub>

The install does three things.

1. **Download**: puts the binary for this machine at `~/.local/bin/galpi`.
    - The download's SHA-256 is checked first.
2. **Register**: adds an MCP server named `galpi` to the user config of each agent it finds.
    - Only that one entry of the config file changes.
    - The original is kept next to it, with `.galpi-backup` added to its name.
3. **Verify**: builds the index and asks a first `find_symbol` query.
    - The index goes to `.galpi/index.sqlite`.
    - The query runs through the registered command, the way an agent would start it.
    - If the query fails, that agent is reported as failed.

Restart the agent to load the server.

```text
galpi: indexed <worktree dir> (2 files) in <n> ms
galpi: first query through each registered command: find_symbol `greet`
galpi: restart running agents to load the server (that time is not part of the install)
claude: registered
codex: registered
cursor: not found
gemini: not found
```

<sub>Output of `galpi install` in a two-file repository with an empty home directory (2026-12-18).<br>
`<n> ms` stands for the time.<br>
`not found` means that agent has no config on this machine. It is not a failure.</sub>

The agent asks through `find_symbol`. The same query works from the command line.

```sh
galpi find <name>          # find a symbol by name: its source and its call sites
galpi find --file <path>   # list that file's definitions
galpi index                # sync the index with the disk. Not needed while the server runs
```

### Build from source

Needs the Rust toolchain (cargo) and git.

```sh
git clone https://github.com/beenchangseo/galpi
cd galpi && cargo build --release             # produces target/release/galpi
cd <repository to index>
<galpi dir>/target/release/galpi install      # register, index, run the first query
<galpi dir>/target/release/galpi find <name>  # a symbol's source and its call sites
```

<details>
<summary><strong>Register with an agent by hand</strong></summary>

This is what `galpi install` writes.<br>
The command is the absolute path of the binary and the argument is `serve`.

Claude Code, `~/.claude.json`

```json
{
  "mcpServers": {
    "galpi": {
      "type": "stdio",
      "command": "<absolute path>/galpi",
      "args": ["serve"]
    }
  }
}
```

Codex, `~/.codex/config.toml`

```toml
[mcp_servers.galpi]
command = "<absolute path>/galpi"
args = ["serve"]
```

<sub>Register once in the user config.<br>
The server finds the git worktree that contains the directory it was started in.</sub>

</details>

<details>
<summary><strong>Install script environment variables, and uninstalling</strong></summary>

| Variable | Meaning | Default |
| --- | --- | --- |
| `GALPI_VERSION` | Release tag to install | The latest release |
| `GALPI_BIN_DIR` | Where the binary goes | `$HOME/.local/bin` |
| `GALPI_BASE_URL` | Where the release files are | This repository's GitHub releases |

```sh
galpi uninstall                    # removes only the galpi entry from each agent's config
galpi uninstall --agent codex      # only the agents you name
```

<sub>`uninstall` does not delete the binary, the index (`.galpi/`) or the kept originals (`*.galpi-backup`).<br>
A kept original still contains whatever tokens the original had.</sub>

</details>

<details>
<summary><strong>Claude Code plugin</strong></summary>

The one-line install already registers galpi with Claude Code. The plugin is another way to register it, through a plugin marketplace.

```sh
claude plugin marketplace add beenchangseo/galpi
claude plugin install galpi@galpi
```

- The plugin holds no binary. It starts `galpi serve`, so `galpi` must be on your `PATH`.
- Use one of the two. If `galpi install` already registered Claude Code, run `galpi uninstall --agent claude` before adding the plugin.
- Codex, Cursor and Gemini CLI are registered by `galpi install`.

</details>

---

## Why

To learn who calls a function, an agent usually searches for the name and opens the files it finds.<br>
galpi reads that answer from a graph built ahead of time.

| | With file tools | With galpi |
| --- | --- | --- |
| **Call sites** | Text search by name.<br>Same-named definitions mix in. | Linked calls are `confirmed`.<br>The rest are `unconfirmed`. |
| **Reading** | Each file found is opened. | Source and calling lines in one answer.<br>The rest waits behind a `cursor`. |
| **After an edit** | Search again. | Only changed files are re-read.<br>Pending changes show as `refreshing:`. |
| **Worktrees** | Search again in each one. | One index per worktree.<br>The first line names the revision. |

> **No cost claim is made yet.**
> - Whether galpi lowers an agent's cost has not been measured.
> - The comparison experiment has its harness built, and only small trial runs were made (2026-12-14).
>     - Claude Code 2.1.346, `claude-sonnet-5-5`, SWE-bench Verified tasks.
>     - With no line in the prompt about the tool, none of 16 sessions with a graph tool attached called it.
>     - With one added sentence, every session with a graph tool attached called it (24 sessions).
>     - Two tasks and three runs each are too few to compare cost or pass rate.
> - The full experiment waits until all five target languages are in.

### Measured: call links against a ground truth

| Measured | TypeScript<br>JavaScript | Python | Go | Java |
| --- | ---: | ---: | ---: | ---: |
| Ground truth | TypeScript compiler | pyright | `go/types` | `javac` |
| Public repositories | 6 | 7 | 6 | 4 |
| Imports, wrong links | at most 0.64% | 0.00 to 0.25% | 0.00% | 0.00% |
| Imports, missed links | at most 0.11% | 0.00 to 0.50% | 0.00% | 0.00% |
| Bare calls `f()`, wrong links | at most 0.80% | at most 0.29% | 0.00% | at most 0.29% |
| Bare calls `f()`, missed links | at most 1.55% | at most 0.59% | 0.00% | at most 22.84% |

<sub>Measured 2026-12-11 to 19 on the public repositories listed under [Language support](#language-support).<br>
The release bar for imports is at most 1% wrong links and 2% missed links.<br>
Go compares the files both sides read, so 11 symbolic links in etcd are left out.<br>
Counted as missed, they would make etcd's missed imports 0.76%.<br>
Java leaves out petclinic and commons-lang, where the ground truth lacks library types.<br>
Java also leaves out 99 netty imports that the ground truth could not resolve.<br>
Counted as wrong, they would make netty's wrong imports 0.54%.<br>
Java wrong bare calls count 117 confirmed links at sites the ground truth could not resolve.<br>
Without them, Java's wrong bare calls are 0.00%.<br>
That 0.00% still holds 2 netty links the ground truth resolves outside the repository, under 0.01%.</sub>

### Measured: call links against other tools

All call kinds together, as missed links / wrong links, range over the repositories.

| Language (repositories) | galpi | CodeGraph<br>1.6.7 | Gortex<br>v0.64.13 | Madar<br>0.33.1 |
| --- | --- | --- | --- | --- |
| TypeScript (6) | 0.00–10.56%<br>0.00–0.07% | 0.00–16.11%<br>0.00–6.63% | 6.29–29.40%<br>0.60–20.27% | 14.72–84.59%<br>0.34–2.68% |
| Python (6) | 0.97–16.35%<br>0.00–0.35% | 5.59–29.48%<br>0.53–3.41% | 15.86–57.60%<br>10.67–21.78% | 67.17–83.94%<br>3.81–8.87% |
| Go (6) | 0.19–2.42%<br>0.00% | 2.99–10.72%<br>0.38–3.10% | 3.55–33.91%<br>7.86–28.16% | 24.67–57.74%<br>1.71–7.50% |
| Java (4) | 6.03–20.69%<br>0.00–0.07% | 9.41–18.43%<br>3.00–6.71% | 23.17–47.30%<br>23.58–26.75% | 85.48–95.11%<br>11.21–53.26% |

<sub>Upper line: missed links. Lower line: wrong links. One link is "file F calls definition D".<br>
TypeScript: nest, immich, outline, vue-core, vscode, shadcn-admin, against TypeScript 6.0.3 (2026-12-12).<br>
Gortex and Madar have no vscode value.<br>
Python: flask, pytest, fastapi, sqlalchemy, django, langchain, against pyright 1.1.414 (2026-12-13).<br>
Go: cobra, gin, caddy, hugo, etcd, prometheus, against `go/types` (other tools 2026-12-16, galpi 2026-12-17).<br>
Java: gson, junit, rxjava, netty, against `javac` from JDK 21 (2026-12-18 to 19).<br>
galpi counts only confirmed links, so an unconfirmed call counts as missed.<br>
All tools ran with default settings, and Gortex ran without a language server.<br>
Dependencies were not installed.<br>
These are this repository's measurements, not figures confirmed by the tools' authors.</sub>

### Measured: indexing and refresh

| Repository (files) | Measured | galpi | CodeGraph<br>1.6.7 | Gortex<br>v0.64.13 | Madar<br>0.33.1 |
| --- | --- | ---: | ---: | ---: | ---: |
| outline (2,560) | First index (ms) | 2,665 | 5,939 | 25,382 | 14,393 |
| | Peak memory (MB) | 43.1 | 1,629 | 3,494 | 2,387 |
| | Index size (MB) | 17.5 | 119 | 726 | 69.5 |
| | Edit to answer (ms) | 69.0 | 1,124 | 221 | 18,456 |
| vscode (16,907) | First index (ms) | 49,454 | 187,876 | over 900 s cap | failed (SIGABRT) |
| | Peak memory (MB) | 290 | 7,760 | - | - |
| | Index size (MB) | 406 | 2,577 | - | - |
| | Edit to answer (ms) | 68.4 | 32,352 | - | - |
| netty (3,686) | First index (ms) | 6,650 | 11,590 | 117,169 | 9,177 |
| | Peak memory (MB) | 253 | 2,415 | 4,373 | 2,084 |
| | Index size (MB) | 53.3 | 345 | 1,880 | 104 |
| | Edit to answer (ms) | 85.3 | 1,888 | 221 | not measured |

<sub>Medians on the public repositories outline and vscode (TypeScript) and netty (Java).<br>
Measured 2026-12-12 to 13 on an Apple M4 with 24 GB of memory, macOS 15.6, with galpi as of 2026-12-13.<br>
netty: the other tools on 2026-12-18, galpi on 2026-12-19, same machine.<br>
Madar's edit to answer on netty was not measured: its queries got no answer within the time limit.<br>
On five more Java repositories, Madar's first index was faster than galpi's on commons-lang (2.1 s against 3.9 s) and junit (3.6 s against 5.2 s).<br>
All tools ran with default settings, and Gortex ran without a language server.<br>
Edit to answer was measured on a running server.<br>
These are this repository's measurements, not figures confirmed by the tools' authors.<br>
The scripts are in `measure/` (`measure/perf.sh` for this table, `measure/others.sh` for the one above).</sub>

> **What is not claimed**
> - A call through a receiver (`a.f()`) is confirmed only when the receiver's type can be read from the source.
>     - Otherwise it is answered as unconfirmed, with every definition of that name as a candidate.
>     - Large repositories have many candidates.
> - Answers are not claimed to be smaller.
>     - Across 20 names the total was smaller than CodeGraph 1.6.7's `codegraph_explore` answers (2026-12-14).
>     - For 12 of those names galpi's default answer was larger.
>     - The answer format has changed since, and this was not measured again.
> - One machine was measured: an Apple M4 on macOS.
>     - On Linux only the tests and the install were run, in a container.
>     - CI is set to run the tests on Ubuntu 24.04 and macOS 15.
>     - x86_64 and Windows were not measured.

---

## Key features

| Feature | What it does |
| --- | --- |
| **One query** | The only MCP tool is `find_symbol`. It is annotated read-only.<br>Give a name or `Owner.name`; get the source and the call sites in one answer. |
| **Confirmed and unconfirmed** | A call is `confirmed` only when imports, scopes and written types link it.<br>The rest come under `unconfirmed:` with up to 10 candidate definitions. |
| **The calling line** | Each call site carries its line number, the calling function and the line.<br>A file changed since indexing shows `(changed since indexed)` instead. |
| **Size limit** | An answer is 60 lines by default, counting every line.<br>The first page puts one confirmed call site before the source.<br>What does not fit is not dropped. A `cursor` continues it. |
| **Graph revision** | Every answer starts with the worktree and the graph revision.<br>A `cursor` from another revision gets a `revision_changed` error. |
| **Worktree isolation** | One server is bound to one git worktree, with its own index.<br>A new worktree starts from a copy of a sibling's index.<br>Until it is synced to its own files it answers `not_ready`. |
| **File-watch refresh** | The server watches for changes and re-reads only the changed files.<br>Changes not yet in the graph are listed as `refreshing:`.<br>There is no need to run `galpi index` by hand. |
| **Inexact names** | An unknown name returns `similar names:`.<br>A name in up to 4 files is answered once per file.<br>A name in more files returns the list of definitions.<br>`file` alone lists that file's definitions. |
| **What the installer touches** | In an agent's config it changes only the `galpi` entry.<br>Everything else stays byte for byte.<br>The original is kept next to it as `.galpi-backup`. |
| **Rules live in files** | Per-language rules are in `rules/*.scm`.<br>A language is one row of the table in `src/lang.rs`. |

---

## Language support

| Language | Extensions | Read | Import<br>links | Call<br>links | Refresh | Status |
| --- | --- | :-: | :-: | :-: | :-: | --- |
| TypeScript<br>JavaScript | `.ts` `.mts` `.cts` `.tsx`<br>`.js` `.jsx` `.mjs` `.cjs` | Yes | Yes | Yes | Yes | All steps done |
| Python | `.py` | Yes | Yes | Yes | Yes | All steps done |
| Go | `.go` | Yes | Yes | Yes | Yes | All steps done |
| Java | `.java` | Yes | Yes | Yes | Yes | All steps done |
| Rust | - | - | - | - | - | Not in the engine |

<sub>Read means definitions and call sites are read. Refresh means edited files are re-read.</sub>

| Language | Ground-truth tool | Repositories | Checked |
| --- | --- | ---: | --- |
| TypeScript<br>JavaScript | TypeScript compiler | 6 | Import links, call links |
| Python | pyright | 7 | Import links, call links |
| Go | `go/types` | 6 | Reading, import links, call links |
| Java | `javac` | 6 | Reading, import links, call links |
| Rust | rust-analyzer | 6 | Nothing yet |

<sub>Repositories are public ones. Checked is what the engine was compared on.<br>
The repositories and their commits are listed in `measure/corpus/`.</sub>

- The first public release is meant to cover these five languages.
- They are added in the order Go, Java, Rust.
- For each language the ground truth is built first, with that language's official tool.
- The engine is checked against it before the language goes in.
- Values are under [Measured: call links against a ground truth](#measured-call-links-against-a-ground-truth).

<details>
<summary><strong>TypeScript, JavaScript</strong></summary>

- **Definitions**: functions, methods, classes, interfaces, types, enums, top-level variables.
    - An unnamed function, class, call or object after `export default` is named `default`.
- **Calls**: `f()`, `a.f()`, and JSX elements that start with a capital letter (`<Button />`).
- **Imports**: resolved by `oxc_resolver`.
    - It follows the path aliases, `extends` and project references of the file's tsconfig.
    - It follows package `exports`.
- **Confirmed calls**
    - `f()` linked to a definition through the file's scopes or an import.
    - `this.f()`, static members `C.f()`, namespace imports `ns.f()`.
    - Calls whose receiver type is written as a single name: `x: T`, `new T()`, `x as T`.
    - Calls on the value of a function whose return type is known: `f().g()`.
- **Answered as unconfirmed**: calls whose receiver type cannot be read as a single name.
    - Callback type inference, unions of several names, intersections and tuples are not followed.
- **May differ from the compiler**: type-narrowing checks are not followed.
    - A call after `instanceof` or `x is T` is still linked to the member of the written type.
- **Not read**
    - `require()` and `import()` in type positions.
    - Declaration files (`.d.ts` `.d.mts` `.d.cts`).
    - `node_modules` and files listed in `.gitignore`.
- **Measured on**: nest, immich, outline, vue-core, vscode, shadcn-admin.

</details>

<details>
<summary><strong>Python</strong></summary>

- **Definitions**: functions, classes, methods, top-level variables.
    - A decorated function's definition includes its decorators.
- **Calls**: bare calls and calls through a receiver.
    - A decorator without parentheses (`@f`) is not counted as a call.
- **Imports**: resolved by the engine: relative imports, and package roots inside the repository.
    - A directory with `pyproject.toml`, `setup.py` or `setup.cfg` is a project.
    - Its roots are that directory, `src` under it, and the source directories its config declares.
- **Confirmed calls**
    - Bare calls.
    - Calls through `self`, `cls` and `super()`.
    - Calls through a written type: `T`, `Optional[T]`, `T | None`.
    - A name assigned from a class call (`x = T()`), `with f() as x`, `@property`.
    - With several base classes, only the first in Python's order (C3 linearization) is linked.
- **Not read**: installed third-party packages and `__all__`.
    - Stub files (`.pyi`) are not indexed.
- **Measured on**: flask, pytest, fastapi, sqlalchemy, django, langchain, home-assistant.

</details>

<details>
<summary><strong>Go</strong></summary>

- **Definitions**: functions, methods, interfaces, named types, package-level variables.
    - A method's owner is the type written in its receiver.
- **Calls**: every call site, including calls after `go` and `defer`.
- **Imports**: resolved to package directories inside the repository, through `go.mod` and `go.work`.
- **One build**: files that linux/amd64 with cgo off would not compile are not linked to other files.
    - An answer about a Go definition names that build on an `analysis:` line.
- **Confirmed calls**
    - Bare calls, within the package and from packages brought in by a dot import.
    - Calls through a package name, `p.X()`.
    - Method calls, when the value's type can be read from the source.
    - That type comes from a receiver, parameter, local variable, struct field or package-level variable.
    - It also comes from a type written at the call, an element taken from a container, or a function value's result.
    - An alias is the type it names.
    - A method not on the type is looked up in embedded types, at the shallowest depth that has exactly one.
- **Checked against `go/types`** on 6 public repositories.
    - All 37,822 bare-call links and all 20,870 package-name call links were found, none wrong.
    - 65,339 of 66,937 method-call links (97.61%) were found, none wrong.
- **Differs from the ground truth**
    - Symbolic links are not followed.
- **Measured on**: cobra, gin, caddy, hugo, etcd, prometheus.

</details>

<details>
<summary><strong>Java</strong></summary>

- **Definitions**: classes, interfaces, enums, records, annotation types, methods, constructors.
- **Calls**: bare calls (`f()`, `this(...)`, `super(...)`, `new T()`) and calls through a receiver.
- **Imports**: resolved to the file that declares the type, or to a package name, inside the repository.
    - Source roots are found from each file's `package` statement. Build files are not read.
- **Confirmed calls**
    - Bare calls, looked up in the enclosing classes, their ancestors and static imports.
    - `new T()`, `this(...)` and `super(...)`, linked to the constructor.
    - Calls through a receiver whose type can be read from the source, including a type name (`T.f()`) and the value another call returned.
    - Overloads are chosen by argument count, then by argument types when those are known.
    - Inherited methods are looked up along the class chain.
    - A class in the chain that is not in the repository (a JDK or library class) stops the link.
    - The exception is a class that declares exactly one method of that name: the call links to it.
- **Answered as unconfirmed**: calls that cannot be pinned to one method.
- **Checked against `javac`** on 6 public repositories.
    - Of 590,508 call sites, the engine missed 3, all in one file with NUL bytes.
    - All 40,132 definitions the ground truth points to match in name and line range.
    - All 42,705 in-repository import links match.
    - On gson, junit, rxjava and netty, 95,372 of 105,424 bare-call links (90.47%) were found.
    - On the same four, 176,077 of 217,280 links through a receiver (81.04%) were found.
    - No confirmed link points to a repository definition other than the ground truth's.
    - All 41,203 links through a receiver answered as unconfirmed list the ground truth's definition among the candidates.
- **Differs from the ground truth**
    - 750 confirmed links sit at sites the ground truth could not resolve.
    - 57 confirmed links in netty sit at sites the ground truth resolves outside the repository.
- **Measured on**: spring-petclinic, gson, commons-lang, junit, rxjava, netty.

</details>

<details>
<summary><strong>Rust (ground-truth tool only)</strong></summary>

- The engine does not read Rust files yet.
- The ground-truth tool is `measure/truth-rust.sh`.
    - It calls rust-analyzer as a library.
    - Build scripts and procedural macros are not run.
- Ground truth was built for 6 public repositories: fd, ripgrep, serde, helix, rust-analyzer, tokio.

</details>

---

## How it works

```text
   source files                                     coding agent
   .ts .js .py .go .java                        (Claude Code, Codex)
          |                                              |
          v                                              |  MCP over stdio
+--------------------+    +--------------------+         v
| tree-sitter        |    | import resolution  |    +-----------------+
| + rules/*.scm      |--->| TS/JS oxc_resolver |    | galpi serve     |
| defs, calls, scope |    | others  built in   |    | find_symbol     |
+--------------------+    +---------+----------+    +--------+--------+
                                    | write                  | read
                                    v                        v
   file watcher (notify)    +----------------------------------------+
   changed files only ----->| <worktree>/.galpi/index.sqlite   (WAL) |
                            +----------------------------------------+
```

1. **Read**: each file's definitions, call sites, name scopes and imports are read.
    - tree-sitter and `rules/<language>.scm` do the reading (`src/extract.rs`).
2. **Link**: import strings are resolved to files, and calls are linked to definitions.
    - TypeScript and JavaScript are resolved by `oxc_resolver`.
    - Python, Go and Java are resolved by the engine.
    - Each call is marked confirmed or unconfirmed (`src/index.rs`, `src/query.rs`).
3. **Store**: everything goes into `<worktree>/.galpi/index.sqlite`.
    - It is opened in WAL mode, so readers do not wait for the writer.
4. **Answer and refresh**: `galpi serve` answers `find_symbol` over MCP on stdin and stdout.
    - Behind it, file-change events are batched and only the changed files are re-read (`src/serve.rs`).

<sub>`tests/sync.rs` checks that a refreshed graph equals a graph indexed from scratch.<br>
It is a randomized-edit test.</sub>

---

## Reference

### Commands

| Command | What it does |
| --- | --- |
| `galpi serve` | Runs the MCP server. Watches for file changes and keeps the index current. |
| `galpi index` | Builds the index or syncs it with the disk. |
| `galpi find` | The server's query, from the command line. |
| `galpi install` | Registers the server with the agents it finds, then asks a first query. |
| `galpi uninstall` | Removes that registration. |
| `galpi edges` | Prints each file's import edges, one JSON object per line. For measurement. |
| `galpi calls` | Prints each file's definitions and calls, one JSON object per line. For measurement. |
| `galpi --version` | Prints the version. |

```sh
galpi find <name>                     # ask by name
galpi find <name> --file <path>       # one file's definition in full, when several define the name
galpi find --file <path>              # list that file's definitions
galpi find <name> --limit 20          # change how many lines come back
galpi find <name> --cursor <cursor>   # get the next page of the previous answer
galpi find <name> --no-source         # leave out the definition's source
galpi find <name> --no-snippets       # leave out the calling lines
```

| Option | Meaning | Default |
| --- | --- | --- |
| `--root <dir>` | The directory to bind to | The git worktree around the current directory |
| `--db <file>` | The index file | `<root>/.galpi/index.sqlite` |
| `--limit <n>` | Lines per answer | 60 |
| `--agent <name>[,<name>]` | Agents to register or remove | All four agents |

- `--root` and `--db` are taken by every command except `install` and `uninstall`.
    - Agents start the server without a directory argument, so the install's self-check does too.
- `--limit` is taken by `find` and `serve`.
    - `serve --limit` fixes every answer at that many lines. A request's `limit` is ignored.
- `--agent` is taken by `install` and `uninstall`.
    - The names are in the table under [Agent registration](#agent-registration).

### MCP tool `find_symbol`

| Argument | Type | Meaning |
| --- | --- | --- |
| `name` | string | Name of a function, method, class, interface, type or enum.<br>May be qualified: `Class.method`. |
| `file` | string | Path from the worktree root.<br>Picks one file in full when several define the name.<br>Alone, lists that file's definitions. |
| `limit` | integer | Most lines to return, counting every line. Default 60.<br>Below 20, it caps the items and the answer stays within 20 lines. |
| `cursor` | string | The cursor of the previous answer, to get what it omitted.<br>Send it with the same `name` and `file`. |
| `source` | boolean | `false` leaves out the definition's source. Default `true`. |
| `snippets` | boolean | `false` leaves out the calling lines. Default `true`. |

<sub>Either `name` or `file` is required.</sub>

### Answer format

```text
$ galpi find errToString --limit 20
worktree <worktree dir> @ none.bf15e179199844ae.1
shared/utils/error.ts:17-19 function errToString
17| export function errToString(value: unknown): string {
18|   return value instanceof Error ? value.message : String(value);
19| }
callers: 129 confirmed, 0 unconfirmed
app/actions/definitions/shares.tsx
  175 saveShareExpiry | toast.error(errToString(err));
app/components/Collection/CollectionEdit.tsx
  27 CollectionEdit.CollectionEdit_ | toast.error(errToString(error));
app/components/Collection/CollectionNew.tsx
  30 CollectionNew.CollectionNew_ | toast.error(errToString(error));
app/components/CollectionDuplicateDialog.tsx
  41 CollectionDuplicateDialog | toast.error(errToString(err));
app/components/CommentDeleteDialog.tsx
  25 CommentDeleteDialog.handleSubmit | toast.error(errToString(err));
app/components/ConfirmMoveDialog.tsx
  54 ConfirmMoveDialog.handleSubmit | toast.error(errToString(err));
more: 123 omitted; cursor 9:3:43f12eb73214708f.none.bf15e179199844ae.1
```

<sub>Output from a copy of the public repository outline (2026-12-18). Only the directory on the first line is shortened.<br>
The copy has no commits, so the commit part reads `none`.</sub>

```text
$ galpi index
<worktree dir>: 2560 files, 14078 symbols, 114474 calls, 26104 imports in <n> ms (added 2560, removed 0, modified 0)

$ galpi find errToStrin
worktree <worktree dir> @ none.bf15e179199844ae.1
no definition named "errToStrin"
similar names:
errToString function shared/utils/error.ts:17

$ galpi find --file shared/utils/error.ts
worktree <worktree dir> @ none.bf15e179199844ae.1
shared/utils/error.ts: 3 definitions
7-9 function toError
17-19 function errToString
29-34 function errToId
```

<sub>`<n> ms` stands for the time: these outputs were captured on a busy machine and are not measurements.</sub>

A Go answer names the build its call links were computed for.

```text
$ galpi find WriteStringAndCheck --limit 20
worktree <worktree dir> @ none.1210cb7df6acfea0.1
analysis: Go linux/amd64 (CGO_ENABLED=0)
cobra.go:243-246 function WriteStringAndCheck
243| func WriteStringAndCheck(b io.StringWriter, s string) {
244| 	_, err := b.WriteString(s)
245| 	CheckErr(err)
246| }
callers: 61 confirmed, 0 unconfirmed
bash_completions.go
  37 writePreamble | WriteStringAndCheck(buf, fmt.Sprintf("# bash completion for %-36s -*- shell-script -*-\n", name))
  38 writePreamble | WriteStringAndCheck(buf, fmt.Sprintf(`
  406 writePostscript | WriteStringAndCheck(buf, fmt.Sprintf("__start_%s()\n", name))
  407 writePostscript | WriteStringAndCheck(buf, fmt.Sprintf(`{
  437 writePostscript | WriteStringAndCheck(buf, fmt.Sprintf(`if [[ $(type -t compopt) = "builtin" ]]; then
more: 56 omitted; cursor 9:3:fdcb9c7274e70204.none.1210cb7df6acfea0.1
```

<sub>Output from a copy of the public repository cobra (2026-12-18).</sub>

<details>
<summary><strong>What each line of an answer means</strong></summary>

| Line | Meaning |
| --- | --- |
| `worktree <dir> @ <commit>.<fingerprint>` | First line. Which worktree, at which graph revision.<br>The commit is cut to 12 characters. |
| `refreshing: all`<br>`refreshing: <n> files: …` | Only when changes are not yet in the graph.<br>Up to three file names are listed. |
| `error <kind>: <message>` | Only for a refusal. The answer ends there. |
| `analysis: <build>` | Only for Go. The build the call links were computed for. |
| `"<name>" is defined in <n> files` | The name is in 2 to 4 files. One part per file follows. |
| `<file>:<start>-<end> <kind> <name>` | The definition found. With an owner: `Owner.name`. |
| `  call <file>:<line> <function> \| <calling line>` | One confirmed call site, shown before the source. |
| `<number>\| <source>` | The definition's source. |
| `callers: <n> confirmed, <m> unconfirmed` | Total number of call sites. |
| `<file>`<br>`  <line> <function> \| <calling line>` | Call sites.<br>A file name is written once, above its calls. |
| `<file> (changed since indexed)` | The file changed after it was indexed.<br>No calling lines are shown under it. |
| `unconfirmed: …`<br>`  candidate <file>:<line> …` | Unconfirmed call sites follow.<br>Their possible definitions are listed first. |
| `more: <n> omitted; cursor <cursor>` | Last line. How many were left out, and the cursor.<br>In a part, it also names the `file` to send. |

<sub>The refusal kinds are `not_ready`, `revision_changed`, `bad_cursor` and `no_project`.</sub>

An answer with unconfirmed call sites continues like this.

```text
callers: 109 confirmed, 222 unconfirmed
...
unconfirmed: the receiver's type is unknown; 8 definitions are named post
  candidate app/models/User.test.ts:7 variable
  candidate app/models/base/Model.test.ts:8 variable
  candidate app/utils/ApiClient.ts:427 method in ApiClient
  ...
```

<sub>Part of the answer to `galpi find ApiClient.post` on the same copy of outline. `...` marks lines cut here.</sub>

</details>

### Agent registration

| Agent | `--agent` | Config file | Entry |
| --- | --- | --- | --- |
| Claude Code | `claude` | `~/.claude.json` | `mcpServers.galpi` |
| Codex | `codex` | `~/.codex/config.toml` | `[mcp_servers.galpi]` |
| Cursor | `cursor` | `~/.cursor/mcp.json` | `mcpServers.galpi` |
| Gemini CLI | `gemini` | `~/.gemini/settings.json` | `mcpServers.galpi` |

| Agent | Variable that relocates the config | Verified |
| --- | --- | --- |
| Claude Code | `CLAUDE_CONFIG_DIR` | `claude mcp get galpi` connects to the server |
| Codex | `CODEX_HOME` | `codex mcp get galpi` reads the entry |
| Cursor | none | Config file tests only. Unverified with the agent |
| Gemini CLI | `GEMINI_CLI_HOME` | Config file tests only. Unverified with the agent |

<sub>Verified with Claude Code 2.1.341 and codex-cli 0.174.0 (2026-12-13).<br>
An agent calling this tool during a conversation has not been tried with these commands.</sub>

### Files

| Path | Contents |
| --- | --- |
| `<worktree>/.galpi/index.sqlite` | The index, one per worktree.<br>A `.gitignore` inside the directory keeps it out of git. |
| `~/.local/bin/galpi` | The binary placed by the one-line install.<br>Change with `GALPI_BIN_DIR`. |
| `*.galpi-backup` | The original the installer keeps next to a config file.<br>Written once, at the first edit, and never overwritten. |

---

## Troubleshooting

- **`no project: run inside a git worktree or pass --root <dir>`**
    - Cause: the command ran outside a git worktree.
    - Fix: run it inside the repository, or pass the directory with `--root <dir>`.
- **`error no_project: Started outside a project. …`**
    - Cause: the agent started the server in a directory outside the repository.
    - Fix: start the agent in the repository directory.
- **`error not_ready: This worktree's graph is still being built. Ask again shortly.`**
    - Cause: the first index is running, or an index copied from a sibling worktree is being synced.
    - Fix: ask again shortly. To build it ahead of time, run `galpi index`.
- **`error revision_changed: The graph changed since the first page. …`**
    - Cause: the graph changed after the cursor was issued.
    - Fix: discard the first page and ask again without `cursor`.
- **`error bad_cursor: This cursor belongs to a different query. …`**
    - Cause: the cursor was sent with a different `name` or `file` than the page that issued it.
    - Fix: send the same `name` and `file`. A cursor printed after `file <path>` goes with that `file`.
- **``"<name>" is defined in <n> files; pass `file` to choose one``**
    - Cause: more than 4 files define the name.
    - Fix: pick one from the list and ask again with `--file <path>`.
- **`refreshing: all` never goes away**
    - Cause: the server could not set up the file watcher.
    - Check: look for a line starting with `galpi: cannot watch` on the server's stderr.
- **`galpi: checksum mismatch for <file>: … Nothing was installed.`**
    - Cause: the download's SHA-256 does not match. Nothing was installed.
    - Fix: run the install command again.
- **`galpi: unsupported system: <name> (macOS and Linux only)`**
    - Cause: Windows is not supported.
- **`<agent>: failed: <reason>`**
    - Cause: that agent's config could not be edited. Other agents are still registered.
        - JSON with comments and TOML with CRLF line endings are left untouched.
    - Fix: write the entry yourself, as in [Register with an agent by hand](#build-from-source).
- **`galpi: <dir> is not on your PATH. …`**
    - Cause: not a failure. Agents call the binary by its absolute path.
    - Fix: only to type `galpi` yourself, add one line to your shell profile.
        - `export PATH="$HOME/.local/bin:$PATH"`

---

## Development

```sh
cargo test --release                                          # gate tests
SYNC_SEED=7 SYNC_STEPS=400 cargo test --release --test sync   # after changing refresh rules
sh measure/calls.sh                                           # after changing extraction rules
sh measure/install.sh                                         # after changing the installer
```

- After changing refresh rules (`src/index.rs`), run the sync test with several `SYNC_SEED` values.
- After changing extraction rules (`rules/`, `src/extract.rs`), re-measure call links.
    - `measure/calls.sh` takes `PYTHON=1` for Python, `GO=1` for Go and `JAVA=1` for Java.
- Measurements download the public repositories listed in `measure/corpus/` into `.corpus/`.
- `measure/install.sh` neither reads nor writes real agent configs.
- Per-language rules go in the rule files under `rules/`, not in Rust code.
- No code is ported from other tools.

## Contributing

Issues and pull requests are welcome. [CONTRIBUTING.md](CONTRIBUTING.md) says what a change needs before it can merge.

- `cargo test --release` must pass.
- Language rules live in `rules/`, not in Rust code. After changing them, re-measure call links with `measure/calls.sh`.
- Report security problems privately, as [SECURITY.md](SECURITY.md) describes.

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

---

<div align="center">

<sub>[Report a bug](https://github.com/beenchangseo/galpi/issues) | [Request a feature](https://github.com/beenchangseo/galpi/issues)</sub>

</div>
