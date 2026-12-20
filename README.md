<div align="center">

<img src="assets/logo.svg" width="92" height="92" alt="Galpi">

# galpi

Galpi is a local MCP server for finding symbol definitions and callers.

[Quick start](#quick-start) &nbsp; [Benchmarks](measure/README.md) &nbsp; [한국어](README.ko.md)

<a href="#example"><img src="docs/find-symbol.png" width="780" alt="Galpi looks up Greeter.greet and shows its definition, one confirmed caller, and the candidates for one unresolved call."></a>

</div>

## Quick start

Run this from the Git worktree you want to index. The installer supports macOS and Linux on arm64 and x86_64.

```sh
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
```

The installer registers Galpi with the agents it detects and checks the connection. Restart any running agent from this worktree.

### Claude Code plugin

To switch Claude Code to the marketplace plugin after installing Galpi, run the following commands. The plugin uses `galpi serve` from your `PATH`.

```sh
export PATH="$HOME/.local/bin:$PATH"
galpi uninstall --agent claude
claude plugin marketplace add beenchangseo/galpi
claude plugin install galpi@galpi
```

Run `claude` in the same shell and check Galpi in `/mcp`.

### Codex

The installer registers Galpi as a stdio MCP server when it detects Codex. After installing the binary, you can register just Codex and verify the entry.

```sh
~/.local/bin/galpi install --agent codex
codex mcp get galpi
```

Start Codex from this worktree and use `/mcp` to check that `galpi` is available.

In either agent, ask about a symbol in your code.

> Use Galpi to find where `Greeter.greet` is defined and what calls it.

## Example

The typed receiver in `greetUser` links to `Greeter.greet`. The untyped receiver in `greetUnknown` leaves two candidate definitions. [Try the two-file example](docs/reference.md#try-the-example).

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

Galpi indexes TypeScript, JavaScript, Python, Go, and Java. Each Git worktree has its own SQLite index at `.galpi/index.sqlite`. The MCP server updates that index as files change.

## Documentation

- [Installation, agent setup, and uninstall](docs/installation.md)
- [CLI, MCP, and language details](docs/reference.md)
- [Accuracy, performance, and how to reproduce the benchmarks](measure/README.md)
- [Contributing](CONTRIBUTING.md)

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
