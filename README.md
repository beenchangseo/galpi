<div align="center">

<img src="assets/logo.svg" width="92" height="92" alt="Galpi">

# galpi

See who calls a function, what a change could affect, and which tests reach it.<br>
Galpi answers your coding agent through MCP, using a local index of your Git worktree.

<a href="#example"><img src="docs/galpi-teaser.gif" width="780" alt="Galpi demo showing the definition of Greeter.greet, one confirmed caller, and two candidates for one unconfirmed call."></a>

[Quick start](#quick-start) &nbsp; [Benchmarks](measure/README.md) &nbsp; [한국어](README.ko.md)

</div>

## Quick start

With Codex installed, run these commands from the Git worktree you want to index. Galpi supports macOS and Linux on arm64 and x86_64.

```sh
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
codex "Use Galpi to show a function definition and its confirmed callers."
```

For Claude Code, replace `codex` with `claude` on the second line. The installer registers Galpi with the agents it detects and checks the connection. Restart any running agent from this worktree.

## What you can ask

Agents ask through one tool, `find_symbol`. The same questions work in the terminal.

| To learn | In the terminal |
| --- | --- |
| Who calls a symbol | `galpi find Greeter.greet` |
| What a change to it can reach, callers of callers included | `galpi find Greeter.greet --show impact` |
| Which test files reach it | `galpi find Greeter.greet --show tests` |
| What it calls, and where that is defined | `galpi find greetUser --show calls` |
| How one symbol reaches another | `galpi find "greetUser -> Greeter.greet"` |
| What your changes since `main` touch | `galpi find --diff main` |

The [reference](docs/reference.md#questions) lists all questions and what galpi does not find.

## Code graph tools

| Tool | Where the index lives | Typical use |
| --- | --- | --- |
| Galpi | SQLite in each Git worktree | Trace a symbol's callers, the potential impact of a change, the tests that reach it, and call paths between symbols. Unconfirmed calls include candidate targets. |
| [CodeGraph](https://github.com/colbymchenry/codegraph#how-it-works) | SQLite in the local project | Explore source, call paths, change impact, and affected tests in a local project. |
| [SpannerCG](https://github.com/cloudspannerecosystem/spannercg#get-started) | Shared Cloud Spanner or local Spanner Omni | Query call paths, change impact, and affected tests across indexed repositories. |

## Agent setup

The installer recognizes [33 agents](docs/installation.md#agent-configuration) and registers Galpi with the ones it finds.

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
  4 greetUser | return greeter.greet();
unconfirmed: the receiver's type is unknown; 2 definitions are named greet
  candidate src/greeter.ts:2 method in Greeter
  candidate src/greeter.ts:8 method in Logger
src/main.ts
  8 greetUnknown | return greeter.greet();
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
