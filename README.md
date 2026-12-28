<div align="center">

<img src="assets/logo.svg" width="72" height="72" alt="Galpi">

# galpi

**See who calls a function, what a change could affect, and which tests reach it.**

Local call-graph MCP server backed by per-worktree SQLite.<br>
When a receiver type is unknown, Galpi lists candidates instead of guessing.

`TypeScript` · `JavaScript` · `Python` · `Go` · `Java` · `Rust`

<sub>**Single Rust binary** · 2 MCP tools (`find_symbol`, `change_signature`) · 33 auto-detected agents · No cloud or API key</sub>

**0.03% missed · 0.04% wrong** median across 28 repos &nbsp;·&nbsp; **6.1× smaller responses** vs `rg + Read` &nbsp;·&nbsp; callers in **15–130 ms**, text search included<br>
<sub>Checked against 5 compilers ([accuracy](measure/README.md#call-links-across-tools)) · 1,153 vs 6,979 est. tokens, capped `rg + Read` ([tokens](measure/README.md#stratified-100-symbol-response-efficiency)) · 115–290 MB peak RAM ([speed](measure/README.md#speed-and-size))</sub>

[Quick start](#quick-start) &nbsp;·&nbsp; [What you can ask](#what-you-can-ask) &nbsp;·&nbsp; [Benchmarks](measure/README.md) &nbsp;·&nbsp; [한국어](README.ko.md)

<a href="#example"><img src="docs/galpi-teaser.gif" width="780" alt="Galpi demo showing the definition of Greeter.greet, one confirmed caller, and two candidates for one unconfirmed call."></a>

</div>

## Quick start

Run from the Git worktree you want to index (macOS and Linux on arm64 and x86_64). The installer auto-registers Galpi with [33 supported agents](docs/installation.md#agent-configuration) and verifies the connection.

```sh
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
```

<sub>Or install via Homebrew: `brew install beenchangseo/tap/galpi && galpi install`</sub>

Then ask from the same worktree (restart any already-running agent):

**Claude Code**

```sh
claude "Use Galpi to show a function definition, its confirmed callers, and affected tests."
```

**Codex**

```sh
codex "Use Galpi to show a function definition, its confirmed callers, and affected tests."
```

An agent seldom asks Galpi unless its instructions tell it to. For Claude Code and Codex the installer [offers to write that](docs/installation.md#instructions-for-the-agent). For another agent, add this line to its instructions, such as `AGENTS.md`.

```text
Before you search or read code files, use galpi's `find_symbol` tool, or `galpi find <name>` in a shell, to find definitions and their callers. The answer includes a text search for the name, so do not grep for it again. To add or remove a parameter, call `change_signature` first: it edits the definition, every override and every call.
```

## What you can ask

Agents ask through one tool, `find_symbol`. The same questions work in the terminal.

| To learn | In the terminal |
| --- | --- |
| Who calls a symbol | `galpi find Greeter.greet` |
| What a change to it can reach, callers of callers included | `galpi find Greeter.greet --show indirect_callers` |
| Which test files reach it | `galpi find Greeter.greet --show tests` |
| What it calls, and where that is defined | `galpi find greetUser --show calls` |
| How one symbol reaches another | `galpi find "greetUser -> Greeter.greet"` |
| Where a field or property is written and read (TypeScript and JavaScript) | `galpi find Order.status` |
| Which files use a library, or a name from it | `galpi find lodash` |
| What your changes since `main` touch | `galpi find --diff main` |

The [reference](docs/reference.md#questions) lists all questions and what galpi does not find.

## Change a signature everywhere

`change_signature`, or `galpi change` in the terminal, adds or removes a parameter in one step. It edits the definition, what overrides or implements it, and every call the graph confirms. Calls it cannot be sure of are listed and left alone, and nothing is written if a file would no longer parse. It is the only galpi tool that writes: if your agent may use the whole galpi server without asking, [it may now edit files without asking](docs/installation.md#agent-configuration).

```sh
galpi change Greeter.greet --parameter "origin: string" --argument "'web'" --position 0
```

[How it decides, and what it leaves to you](docs/reference.md#change-a-signature).

## Benchmarks at a glance

| Measured (default settings) | **galpi 0.3.0** | CodeGraph 1.6.7 | SpannerCG 0.1.19 | Gortex v0.64.14 |
| --- | ---: | ---: | ---: | ---: |
| Call links missed / wrong (median, 28 repos) | **0.03% / 0.04%** | 10.37% / 2.09% | 31.30% / 22.18% | 28.18% / 20.34% |
| `outline` (2,560 files) first index / peak RAM | **3.5 s / 115 MB** | 6.8 s / 1,609 MB | 5.1 s / 1,836 MB | 28.6 s / 3,658 MB |
| `outline` edit-to-answer (live server) | **80 ms** | 1,147 ms | 343 ms | 196 ms |
| Cold session first answer | **8–10 ms** | 425–703 ms | 263–427 ms | — |
| Fixed MCP schema tax per turn (tools) | **1,197 tok (1)** | 1,224 tok (1) | — | 4,863 tok (21) |

<sub>Measured 2026-12-23 on Apple M4 (24 GB) against compiler oracles (`tsc`, `pyright`, `go/types`, `javac`, `rust-analyzer`). Full 28-repo tables, 5 unseen holdout repos, and reproduction scripts: [measure/README.md](measure/README.md). Since 0.3.3 an answer about callers also runs a text search, which adds 15 to 130 ms in repositories of 645 to 11,688 files.</sub>

**In agent sessions.** Claude Code added a parameter to a method that several types implement, and to all of them and their calls, in 40 tasks from 20 public repositories that galpi had not been tried on (1,040 sessions).

| Galpi against | Haiku 5.5: cost / time | Opus 5.6: cost / time |
| --- | ---: | ---: |
| Claude Code alone | **-54% / -66%** | **-34% / -51%** |
| with CodeGraph 1.6.7 | -57% / -64% | -51% / -53% |
| with Gortex 0.64.14 | -84% / -80% | -74% / -79% |
| with Graphify 0.9.133 | -60% / -86% | -40% / -85% |
| with Serena 2.1.0 | -54% / -66% | -38% / -53% |

Everything was right in 97.5% of the sessions with galpi. Without it that was 85.0% with Haiku and 97.5% with Opus. This is the work `change_signature` is made for, and it was our third attempt: with `find_symbol` alone the bar of 20% was missed twice. In everyday sessions we have seen no saving. [Details and limits](measure/README.md#adding-a-parameter-to-a-method-that-several-types-implement).

## Code graph tools

| Tool | Where the index lives | Typical use |
| --- | --- | --- |
| **Galpi** | SQLite in each Git worktree | Trace callers, transitive change impact, affected tests, and call paths between symbols. Unconfirmed calls include candidate targets instead of guessing. |
| [CodeGraph](https://github.com/colbymchenry/codegraph#how-it-works) | SQLite in the local project | Explore source, call paths, change impact, and affected tests in a local project. |
| [Gortex](https://github.com/zzet/gortex) | Local daemon SQLite store (multi-repo) | Multi-repo code graph, semantic search, and broad MCP tool suite (with optional LSP). |
| [SpannerCG](https://github.com/cloudspannerecosystem/spannercg#get-started) | Shared Cloud Spanner or local Spanner Omni | Query call paths, change impact, and affected tests across indexed repositories. |
| [Graphify](https://github.com/Graphify-Labs/graphify) | Files in the project, no process kept | One graph of code, documents, PDFs and images. |
| [Serena](https://github.com/oraios/serena) | Language servers, one set per project | Look up and edit symbols through the language server of each language. |

### When another tool fits better

Galpi reads code in one repository at a time, in the languages listed above, and edits nothing but parameters. Stay with, or add, another tool if you need:

- **Renaming symbols, or editing more than parameters**: Serena or Gortex.
- **Contracts between repositories**, such as an HTTP API and its clients: Gortex.
- **Documents, PDFs and images** in the same graph as the code: Graphify.
- **Web routes** linked to the functions that serve them: CodeGraph.
- **Another language**: CodeGraph, Gortex, Graphify and Serena each cover more than 30.

Serena and Graphify answer other questions than Galpi and can run next to it. CodeGraph and Gortex answer mostly the same ones, and an agent with two such tools has to choose.

## Plugin & agent verification

`install.sh` recognizes [33 agents](docs/installation.md#agent-configuration) and registers Galpi with the ones it finds. Follow the steps below only if you prefer the Claude Code marketplace plugin or want to verify registration.

### Claude Code plugin

The plugin looks for `galpi` on your `PATH`. If `command -v galpi` returns no path or the installer already registered Galpi with Claude Code, follow the [plugin setup steps](docs/installation.md#claude-code-marketplace-plugin) first.

```sh
claude plugin marketplace add beenchangseo/galpi
claude plugin install galpi@galpi
```

Run `claude` from this worktree in the same shell and check for Galpi in `/mcp`.

### Codex

The installer registers Galpi as a stdio MCP server when it detects Codex. Check the registration with the Codex CLI.

```sh
codex mcp get galpi
```

If the entry is missing, [register Galpi with Codex](docs/installation.md#register-with-codex-only). Start Codex from this worktree and check for `galpi` in `/mcp`.

## Example

The typed receiver in `greetUser` links to `Greeter.greet`. The untyped receiver in `greetUnknown` leaves two candidate definitions. [Try the two-file example](docs/reference.md#try-the-example) · [Watch the terminal recording](docs/find-symbol.gif)

<details>
<summary>Full terminal output</summary>

```text
$ ~/.local/bin/galpi find Greeter.greet
src/greeter.ts:2-4 method Greeter.greet
2|   greet() {
3|     return "Hello, Galpi!";
4|   }
callers: 1 confirmed, 1 unconfirmed
src/main.ts
  4 greetUser
    3| export function greetUser(greeter: Greeter) {
    4|   return greeter.greet();
    5| }
unconfirmed: the receiver's type is unknown; 2 definitions are named greet
  candidate src/greeter.ts:2 method in Greeter
  candidate src/greeter.ts:8 method in Logger
src/main.ts
  8 greetUnknown
    7| export function greetUnknown(greeter: any) {
    8|   return greeter.greet();
    9| }
`git grep --untracked -w greet`, already done, finds besides these lines: 1 other definition
```

</details>

## Language support

Galpi indexes TypeScript, JavaScript, Python, Go, Java, and Rust. Each Git worktree has its own SQLite index at `.galpi/index.sqlite`. The MCP server updates that index as files change.

## Documentation

- [Installation, agent setup, and uninstall](docs/installation.md)
- [CLI, MCP, and language details](docs/reference.md)
- [Accuracy, performance, and how to reproduce the benchmarks](measure/README.md)
- [Contributing](CONTRIBUTING.md)

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
