# galpi reference

## Try the example

Create these two files in a scratch Git worktree. Their line numbers match the [README example](../README.md#example).

`src/greeter.ts`

```typescript
export class Greeter {
  greet() {
    return "Hello, Galpi!";
  }
}

export class Logger {
  greet() {
    return "Greeting logged";
  }
}
```

`src/main.ts`

```typescript
import { Greeter } from "./greeter";

export function greetUser(greeter: Greeter) {
  return greeter.greet();
}

export function greetUnknown(greeter: any) {
  return greeter.greet();
}
```

From the worktree, run `galpi find Greeter.greet`. The typed receiver in `greetUser` links to `Greeter.greet`. The receiver in `greetUnknown` leaves both definitions as candidates.

## CLI

| Command | Purpose |
| --- | --- |
| `galpi find <name>` | Refresh the index and look up a symbol. Use `--file <path>` to select one file or use it on its own to list that file's definitions. |
| `galpi index` | Build or refresh the index. A running MCP server watches files and keeps its index current. |
| `galpi serve` | Start the MCP server over stdio. |
| `galpi status` | Inspect binary version, worktree index health, and agent registrations read-only (`--json` for machine output). Registrations are read from each agent's user-level config only; a plugin or a project `.mcp.json` that serves galpi is not shown. |
| `galpi install`, `galpi uninstall` | Change agent registration. See [installation](installation.md). |
| `galpi edges`, `galpi calls` | Dump import edges or definitions and calls as JSON Lines for measurement. |
| `galpi --version` | Print the binary version. |

`find`, `index`, `serve`, `status`, `edges`, and `calls` default to the enclosing Git worktree and `<worktree>/.galpi/index.sqlite`. Use `--root <dir>` to select an explicit root or `--db <file>` for an explicit index path. `status` opens the index read-only and never creates `.galpi/` or modifies agent configs.

`find` accepts `--limit`, `--cursor`, `--no-source`, and `--no-snippets`. These map to the MCP settings below. A CLI cursor needs a file-backed index. `serve --limit <n>` sets the limit for that server and overrides limits sent in requests.

## MCP tool

`find_symbol` is a read-only tool. Send `name`, `file`, or both.

| Argument | Type | Purpose |
| --- | --- | --- |
| `name` | string | Symbol name, optionally qualified as `Owner.name`. |
| `file` | string | Path relative to the worktree. Selects one file when paired with a name. On its own, lists definitions in that file. |
| `limit` | integer | Response line budget, default 60. Values below 20 cap content items within a 20-line reply. |
| `cursor` | string | Continue the previous reply at the same graph revision. |
| `source` | boolean | Include the definition's source. Defaults to `true`. |
| `snippets` | boolean | Include the calling lines. Defaults to `true`. |

When a name occurs in two to four files, the response has a section per file. When it occurs in more than four files, choose a definition from the list and query with its path. An absent name can return similar names.

Continue a paginated reply with its `cursor` and the same `name` and `file`. For a cursor printed in a per-file section, send the file in that section. If the graph revision changes, query again from the first page.

## Read an answer

| Line | Meaning |
| --- | --- |
| `worktree … @ …` | Worktree and graph revision. |
| `refreshing: …` | Changes are waiting to be indexed. |
| `error …` | The query could not be answered. See [query errors](#query-errors). |
| `analysis: …` | Go build used to compute the links. |
| `path:lines kind name` | Definition and location. |
| `call path:line …` | A confirmed call site can appear before the definition's source. |
| `number\| …` | Source line of the definition. |
| `callers: …` | Total confirmed and unconfirmed call sites. |
| A file path followed by numbered lines | Call sites in that file. A file that changed since indexing is marked as such. |
| `unconfirmed: …` and `candidate …` | Calls whose target could not be established. The answer shows up to 10 possible definitions, subject to the line budget. |
| `more: …` | Omitted items and the cursor to continue. |

### Query errors

| Signal | What to do |
| --- | --- |
| `no_project` or `no project` from the CLI | Start the agent inside a Git worktree or give `galpi find` an explicit `--root`. |
| `not_ready` | The first index is being built or a copied worktree index is being synced. Retry shortly or build it ahead of time with `galpi index`. |
| `revision_changed` | Query again without a cursor. |
| `bad_cursor` | Reuse the same name and file. For a per-file cursor, send the file printed alongside it. |
| Persistent `refreshing: all` | Check the server's stderr for `galpi: cannot watch`. |

## Language details

| Language | Indexed extensions | How calls are linked |
| --- | --- | --- |
| TypeScript and JavaScript | `.ts`, `.mts`, `.cts`, `.tsx`, `.js`, `.jsx`, `.mjs`, `.cjs` | Scopes, imports and receiver types visible in source. Includes capitalized JSX components. |
| Python | `.py` | Local scopes and imports, qualified receivers such as `self` and `cls`, and types visible in source. |
| Go | `.go` | Same-package and imported functions, and methods whose receiver type can be followed. |
| Java | `.java` | Package and type names, enclosing or inherited methods, constructors, static imports and typed receivers. |
| Rust | `.rs` | Crate and module trees, `use`/`pub use` re-exports, inherent and trait impls, typed receivers and macro-argument calls. |

- **TypeScript and JavaScript.** Import resolution follows tsconfig paths, inheritance, project references and package exports. Declaration files and installed modules are outside the index. Calls through inferred callback types, union or intersection types, and narrowing can differ from compiler results.
- **Python.** Import resolution uses relative imports and source roots from `pyproject.toml`, `setup.py`, or `setup.cfg`. C3 order is used for multiple inheritance. Python's installed packages, stub files and `__all__` behavior are outside this analysis.
- **Go.** Call links use one build, `linux/amd64` with `CGO_ENABLED=0`, shown in the reply as `analysis:`. Import resolution uses `go.mod` and `go.work`. Embedded methods are linked to a unique method at the shallowest depth. The index skips symbolic links.
- **Java.** Package declarations determine source roots. Overloads are resolved by argument count and known argument types. External ancestors and missing types can leave calls unconfirmed. Java build files are outside the analysis.
- **Rust.** Crate roots, workspace dependencies and `[patch.crates-io]` come from `Cargo.toml`. Module resolution follows `mod` declarations, `#[path]` overrides, `use`/`pub use` re-exports, `extern crate` and zero-argument item macros. Inherent methods shadow same-named trait-impl methods, and calls inside macro arguments are scanned as call sites. Build scripts (`build.rs`), procedural macro expansion, `#[cfg]` evaluation and external crates are outside this analysis.

See the [benchmark notes](../measure/README.md) for measurements and known differences from compiler or language server results.

## Index and refresh

The engine reads source with tree-sitter and language-specific rules under [`rules/`](../rules/). It resolves imports and stores definitions and call links in each worktree's SQLite index. The index directory contains a `.gitignore` so the generated files stay out of Git. The server batches file changes and reads from the same index. A new worktree can start from a sibling index and answer queries after syncing to its own files.
