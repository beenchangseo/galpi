English | [한국어](README.ko.md)

# galpi

Galpi is a local MCP server for finding symbol definitions and call sites by name. It shows the definition's source and the lines that call it. Unresolved calls include candidate definitions.

[![Release](https://img.shields.io/github/v/release/beenchangseo/galpi)](https://github.com/beenchangseo/galpi/releases/latest)
[![Tests](https://github.com/beenchangseo/galpi/actions/workflows/test.yml/badge.svg)](https://github.com/beenchangseo/galpi/actions/workflows/test.yml)

## Quick start

Run this from the Git worktree you want to index. The installer supports macOS and Linux on arm64 and x86_64.

```sh
curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
```

The installer registers `galpi` with the agents it detects and checks the connection. Restart your agent from that worktree and ask about a symbol in your code.

> Where is `Greeter.greet` defined, and where is it called?

## Example

The same lookup works from the terminal. This excerpt shows one confirmed call and one call whose receiver type is unknown. [Try the two-file example](docs/reference.md#try-the-example).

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

## Language support

Galpi indexes TypeScript, JavaScript, Python, Go, and Java. Each Git worktree has its own SQLite index at `.galpi/index.sqlite`. The MCP server updates that index as files change.

## Documentation

- [Installation, agent setup, and uninstall](docs/installation.md)
- [CLI, MCP, and language details](docs/reference.md)
- [Accuracy, performance, and how to reproduce the benchmarks](measure/README.md)
- [Contributing](CONTRIBUTING.md)

## License

[MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
