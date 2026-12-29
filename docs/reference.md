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
| `galpi find <name>` | Refresh the index and look up a symbol. `--file`, `--show` and `--diff` ask the other [questions](#questions). |
| `galpi index` | Build or refresh the index. A running MCP server watches files and keeps its index current. |
| `galpi serve` | Start the MCP server over stdio. |
| `galpi status` | Inspect binary version, worktree index health, and agent registrations read-only (`--json` for machine output). Registrations are read from each agent's user-level config only; a plugin or a project `.mcp.json` that serves galpi is not shown. |
| `galpi install`, `galpi uninstall` | Change agent registration. See [installation](installation.md). |
| `galpi upgrade [--check]` | Replace the binary with the newest release, or only tell if there is one. See [upgrading](installation.md#upgrade). |
| `galpi edges`, `galpi calls`, `galpi uses` | Dump import edges, definitions and calls, or the uses that are no calls as JSON Lines for measurement. |
| `galpi --version` | Print the binary version. |

`find`, `index`, `serve`, `status`, `edges`, `calls`, and `uses` default to the enclosing Git worktree and `<worktree>/.galpi/index.sqlite`. Use `--root <dir>` to select an explicit root or `--db <file>` for an explicit index path. `status` opens the index read-only and never creates `.galpi/` or modifies agent configs.

`find` accepts `--limit`, `--cursor`, `--no-source`, and `--no-snippets`. These map to the MCP settings below. A CLI cursor needs a file-backed index. `serve --limit <n>` sets the limit for that server and overrides limits sent in requests.

## Questions

Every question goes to `galpi find` or to the MCP tool `find_symbol`. The middle column shows the command, the right one the arguments of the tool.

| To learn | `galpi find …` | MCP arguments |
| --- | --- | --- |
| What a symbol is and who calls it | `Greeter.greet` | `name: "Greeter.greet"` |
| The same for several symbols | `"make_response, jsonify"` | `name: "make_response, jsonify"` |
| What a type extends or implements, and what does so to it (for a method, the default answer has it) | `Flask --show type_hierarchy` | `show: "type_hierarchy"` |
| What it calls, and where that is defined | `dispatch_request --show calls` | `show: "calls"` |
| Callers of its callers | `dispatch_request --show indirect_callers` | `show: "indirect_callers"` |
| Which test files reach it | `dispatch_request --show tests` | `show: "tests"` |
| Where it is named without a call | `Flask --show uses` | `show: "uses"` |
| Where a field, a property or an enum constant is written, read and called | `Order.status`, or `status` for those of every type | `name: "Order.status"` |
| Which files import a library, or a name from it, and where they use it | `lodash`, `debounce` | `name: "lodash"` |
| How one symbol reaches another | `"wsgi_app -> dispatch_request"` | `name: "wsgi_app -> dispatch_request"` |
| A symbol whose name you do not know | `"request dispatch"` | `name: "request dispatch"` |
| What a file defines | `--file src/flask/ctx.py`, or `ctx.py` | `file: "src/flask/ctx.py"` |
| What a folder holds, most used first | `--file src/flask` | `file: "src/flask"`, or `"."` for the top |
| Import cycles | `--show cycles` | `show: "cycles"`, with a `file` those through it |
| What changed since a commit, and who calls it | `--diff main` | `diff: "main"` |
| Which tests to run for those changes | `--diff main --show tests` | `diff: "main", show: "tests"` |
| The same in another worktree | `--root <dir>` | `root: "<dir>"` |

- `indirect_callers`, `tests` and `->` follow confirmed calls and calls through a wrapper, such as `memo(Avatar)`. `->` lists the line that makes the wrapper and does not count it as a call. Unconfirmed calls they had to leave out are counted in a `not followed:` line.
- `uses` covers types, `extends` and `implements`, values passed or read, and imports. It answers for definitions that a file can name directly, and in TypeScript and JavaScript for members too. If a property or a field has the name that was asked for, its places follow.
- A property or field is found by the type of what stands before the dot, like a method call: properties of TypeScript and JavaScript, struct fields of Go, fields of Rust structs, unions and variants written with braces, fields, record components and enum constants of Java, and attributes of Python classes, the members of an `Enum` among them. In Java a name written alone is a field of the class around it or of one it inherits from. In Python the class that declares an attribute is the first in the order of ancestors that writes a type for it, or else the first that gives it a value. Places whose type is not known are listed apart (`of a type that is not known`), those on types of a library are counted. More than four declarations of a name are listed with their counts, and one is asked for as `Owner.name`. Nothing is stored for this: the files that have the name are read when it is asked for, which takes longer than other questions ([numbers](../measure/README.md#fields-and-properties)).
- If nothing calls a member of a TypeScript or JavaScript class, the default answer tells what reads it or passes it on, as `show: "uses"` does. If the name is defined in several files, or the repository has more than 5,000 indexed files, only `show: "uses"` does that.
- A name nothing in the index defines is looked for among the files, then among what files import from outside the index, then among properties. If it is none of these, similar names are listed.
- `cycles` counts an import only if it loads the other file when this one loads. Type-only imports and imports inside functions are named in a note.
- `diff` compares the files on disk with the commit. It goes with `file` and with `show` set to `callers`, `indirect_callers` or `tests`. With `callers` the changed code follows the list, as far as the line budget goes.
- Test files are told by their path or module, as listed in [`rules/tests.txt`](../rules/tests.txt).

## MCP tool

`find_symbol` is a read-only tool. Send `name`, `file`, or both, or `diff`.

| Argument | Type | Purpose |
| --- | --- | --- |
| `name` | string | Name of a symbol, a property, a library or a file, optionally qualified as `Owner.name`. `A, B` asks for several, `A -> B` for the calls between two, and words in any order for names made of them. |
| `file` | string | Path relative to the worktree. With a name, the file the definition is in; its callers in all files are listed. `src/Store.java:27` picks one of several definitions there, such as one overload. On its own, lists the definitions of that file or the files of that folder. |
| `show` | string | `callers` (default), `calls`, `indirect_callers`, `tests`, `uses`, `type_hierarchy` or `cycles`. See [questions](#questions). The names of 0.3, `impact` and `hierarchy`, still work for the third and the sixth. |
| `diff` | string | A commit or branch to compare the files on disk with. Takes the place of `name`. |
| `root` | string | Absolute path of another worktree of the same repository, or of any repository that already has an index. |
| `limit` | integer | Response line budget, default 60. Without it, an answer about callers that needs up to 200 lines is given whole. Values below 20 cap content items within a 20-line reply. |
| `cursor` | string | Continue the previous reply at the same graph revision. |
| `source` | boolean | Include the source of definitions, and with `diff` the changed code. Defaults to `true`. |
| `snippets` | boolean | Include the calling lines, and the code around them where the line budget has room. Defaults to `true`. |

When a name occurs in two to four files, the response has a section per file. When it occurs in more than four files, choose a definition from the list and query with its path. The list says which definitions override another one of them. If all of them override those of one file, the answer is about that file right away. An absent name can return similar names.

Continue a paginated reply with its `cursor` and the same `name`. The file may be left out if the reply printed it with the cursor. If the graph revision changes, query again from the first page.

## Change a signature

`change_signature` adds or removes a parameter and writes the files. In the terminal it is `galpi change`.

It is the only galpi tool that writes. If your agent may use the whole galpi server without asking, as with the rule `mcp__galpi__*` in Claude Code, that now covers a tool that edits files. Allow `mcp__galpi__find_symbol` alone to be asked before each change.

| Argument | Type | Purpose |
| --- | --- | --- |
| `name` | string | Function or method, optionally qualified as `Owner.name`. |
| `file` | string | Where it is defined: a path from the worktree root, or `path:line` for one of several there. |
| `parameter` | string | To add one: the parameter as the definition would write it, such as `origin: string`, `String origin` or `origin string`. |
| `argument` | string | What every call passes for it, as code. Without it, calls stay as they are, which suits a parameter with a default value. |
| `position` | integer | Which parameter, `0` is the first. `self` and receivers do not count. Without it, the last one that is no rest parameter. |
| `remove` | boolean | Takes the parameter at `position` out instead, with what calls pass for it. |
| `root` | string | Another worktree, as for `find_symbol`. |

```sh
galpi change Greeter.greet --parameter "origin: string" --argument "'web'" --position 0
galpi change Greeter.greet --remove --position 0
```

What is edited:

- The definition, its overloads in TypeScript and Python, what it overrides or implements, and everything that overrides or implements one of those.
- Every call of them that the graph confirms, in all files. Python calls get the argument by name (`origin="web"`) where it cannot stand in its place.

What is listed and left to you, under `not changed` or `not linked`:

- Calls whose target is not known, and calls that may be of another definition.
- Calls that pass a list of arguments before that position (`f(...all)`), or leave out arguments before it.
- Places where the function is passed on instead of called, definitions and calls written by a macro, and component files (`.vue`, `.svelte`, `.astro`).
- Object literals with a member of that name (TypeScript and JavaScript). Galpi does not know which of them stand for the interface or class.
- Lambdas and method references, if the method is the only one without a body in a Java interface. They are not listed, as they do not have the name, but the last line says so.
- What the body of the definition does with the parameter, comments and documentation.

The answer ends with `complete:` if nothing is left. Nothing is written if the name has several definitions and none was chosen, if a file changed since it was indexed, if a file would no longer parse, if the definition has a parameter of that name already, or if `argument` is a bare name that neither the files to change nor the index have, such as `audit` where `"audit"` was meant. Constructors are not changed. The edits are not staged or committed, so `git diff` shows them and `git checkout` takes them back.

## Read an answer

| Line | Meaning |
| --- | --- |
| `worktree … @ …` | Worktree and graph revision. |
| `refreshing: …` | Changes are waiting to be indexed. |
| `error …` | The query could not be answered. See [query errors](#query-errors). |
| `analysis: …` | Go build used to compute the links. |
| `path:lines kind name` | Definition and location. |
| `call path:line …` | A confirmed call site can appear before the definition's source. |
| `number\| …` | Source line of the definition. Where the callers would have no room, long source is cut and ends in `…[+127 lines]`. |
| `extends: …`, `implements: …`, `overrides: …` | What the definition is built on. Ancestors from outside the repository are named as `not in the index`. |
| `implemented by …`, `overridden by …` | What has to change along with a method. Each is on a line of its own with its code, as far as there is room. The heading says when the list is whole and whether the calls of each are in the answer too: `all there are, every call of their own is below`, `all there are, without calls of their own`. The line number is that of the name, below annotations such as `@Override`. |
| `callers: …` | Total confirmed and unconfirmed call sites. `N more on library types` counts calls of the same name that are known to be on a type or module from outside the repository. They are not listed. `N through a wrapper` counts calls of what another function makes of the definition, as in `export default observer(Avatar)` (TypeScript and JavaScript). `N through Shape.area` counts calls of the method it overrides or implements, which may run this one. `N of what overrides it` counts calls of the methods that override it. Both are listed under a line of their own. `other uses` counts the uses that are no calls. `of one definition alone: …` is there if the name has several definitions in the file. |
| A file path followed by numbered lines | Call sites in that file. A file that changed since indexing is marked as such. `f( … 11\| 4)` is a call that goes on in line 11. |
| `:80 …` below a line with a path | Another line of the same file. |
| `calls of X path:line, which …` | Calls of a method that X overrides or that overrides X. |
| `number\| …` below a call site | The code around the call: its whole function if that is short, up to 40 lines. It is there when the answer is complete and leaves lines free. |
| `property name; declared in …` | Where a property or field is declared, and how often it is written, read and called. The places follow, files that write it first. |
| `also a property …` | A property or field has the name of the definition that is shown. |
| `"name" is imported from outside the index …` | The files that import a library or a name from it, with the lines that use it. |
| `code of what changed:` | In an answer to `diff`: the changed lines of the definitions listed, with three lines around them. |
| `through name: path:line …` | The line where a wrapper takes the definition. The calls below it call `name`, not the definition itself. |
| `unconfirmed: …` and `candidate …` | Calls whose target could not be established. The answer shows up to 10 possible definitions, subject to the line budget. |
| `calls: …` | After the source, what the definition calls and where that is. `show: "calls"` lists all with their signatures. |
| `tests: …` | The nearest test files, if none of them calls the definition directly. |
| `imported or called by …` | How many other files import a file or a folder, or call something it defines. While a new index is still being linked, `calls through objects not counted yet` follows. |
| `other uses: …` | Lines that name the definition without calling it, each with its kind. |
| `import and export statements: …` | Where the definition is imported and exported again, up to 20 places. |
| `` `git grep --untracked -w …`, already done, … `` | What `git grep` finds for the name besides the lines of the answer. Counted: other definitions of that name, calls known to be of those, comment lines, uses the answer only counts, and lines in files that are not indexed, with the first three files. Written out, as far as there is room: calls that could not be linked to a definition of it, such as those behind an import that leads nowhere, object literals that have a member of that name and may stand for the interface or class (TypeScript and JavaScript), and every line that is none of these. A line that has nothing but the name comes with the two lines above and below it. Of a word on more than 40 such lines, and in files that are not indexed, only the lines that call it or reach it through a value (`name(`, `.name`) are written out. Repositories inside the worktree are searched too. It is there when the answer has all callers and a line left for it, unless git ignores files that are indexed. |
| `taken out: …` | In an answer to `diff`: a definition that is gone, with the calls that find no definition now, the unconfirmed calls of that name and the files that still import it. A call that reaches another definition now, such as the method of a base class, is not listed. |
| `complete: …` | Nothing is left out: the answer has all confirmed calls, no call is unconfirmed, all that overrides or implements the definition is named with its calls, and every other line of the worktree with the name is listed or counted. For the only method without a body in a Java interface it adds that lambdas and method references are not among them. Without this line one of these does not hold, or the answer had no room for it. |
| `more: …` | Omitted items and the cursor to continue. |

### Query errors

| Signal | What to do |
| --- | --- |
| `no_project` or `no project` from the CLI | Start the agent inside a Git worktree, name one with `root`, or give `galpi find` an explicit `--root`. Agents that start their servers outside a project, such as desktop apps, need `root` in every question and an index made with `galpi index` before. |
| `bad_root` | `root` is not in a Git worktree, or its repository has no index yet. The message says how to make one. |
| `not_ready` | The first index is being built or a copied worktree index is being synced. Retry shortly or build it ahead of time with `galpi index`. |
| `revision_changed` | Query again without a cursor. |
| `bad_cursor` | The cursor is of another question. Reuse the same name, or ask again without it. |
| Persistent `refreshing: all` | Check the server's stderr for `galpi: cannot watch`. |

## Language details

| Language | Indexed extensions | How calls are linked |
| --- | --- | --- |
| TypeScript and JavaScript | `.ts`, `.mts`, `.cts`, `.tsx`, `.js`, `.jsx`, `.mjs`, `.cjs`, `.vue`, `.svelte`, `.astro` | Scopes, imports and receiver types visible in source. Includes capitalized JSX components. |
| Python | `.py` | Local scopes and imports, qualified receivers such as `self` and `cls`, and types visible in source. |
| Go | `.go` | Same-package and imported functions, and methods whose receiver type can be followed. |
| Java | `.java` | Package and type names, enclosing or inherited methods, constructors, static imports and typed receivers. |
| Rust | `.rs` | Crate and module trees, `use`/`pub use` re-exports, inherent and trait impls, typed receivers and macro-argument calls. |

- **TypeScript and JavaScript.** Import resolution follows tsconfig paths, inheritance, project references and package exports, and leads imports of the repository's own packages to their source, installed or not. Types are followed through type arguments, unions, intersections, conditions, overloads and callback parameters. Declaration files and installed modules are outside the index.
- **Python.** Import resolution uses relative imports and source roots from `pyproject.toml`, `setup.py`, or `setup.cfg`. Types come from annotations and, where none is written, from the values the code gives: assignments, returns, containers, conditions, decorators and pytest fixtures. C3 order is used for multiple inheritance. Installed packages, stub files and `__all__` are outside this analysis.
- **Go.** Call links use one build, `linux/amd64` with `CGO_ENABLED=0`, shown in the reply as `analysis:`. Import resolution uses `go.mod` and `go.work`. Embedded methods are linked to a unique method at the shallowest depth. Type parameters are filled from the arguments of the call. The index skips symbolic links.
- **Java.** Package declarations determine source roots. Overloads are resolved by argument count and known argument types, lambdas and method references included. The public interface of the JDK, its desktop packages aside, and of a few test and logging libraries is built in. An ancestor from any other library can leave calls unconfirmed. Java build files are outside the analysis.
- **Rust.** Crate roots, workspace dependencies and `[patch.crates-io]` come from `Cargo.toml`. Module resolution follows `mod` declarations, `#[path]` overrides, `use`/`pub use` re-exports, `extern crate` and zero-argument item macros. Inherent methods shadow same-named trait-impl methods. `macro_rules!` macros of the repository are written out where they are called, also those of another file, and calls inside macro arguments are scanned as call sites. Of `#[cfg]` twins the one for x86-64 Linux with every feature counts. Macros of other crates, build scripts (`build.rs`), procedural macros and most external crates are outside this analysis.

### Known limits

- A call through an interface, a trait or a base class is linked to the method that type declares. An answer about one of its implementations lists such calls apart (`through Shape.area`), because which one runs is not known before. An ancestor from outside the repository is named, but calls through it are not known.
- Calls through a wrapper are found where a variable or a default export holds what the wrapper gives, and its value or a call shows that it can be called. Not followed are wrapped methods (`cache(UserService.load)`), `load.bind(null, 1)`, variables that get their value later or inside a function, `lazy(() => import("./Avatar"))`, `module.exports = memo(Avatar)` and wrapped components in objects or lists.
- What a wrapper gives need not call the definition: after `const stop = subscribe(listener)`, calls of `stop` are listed for `listener`. The `through` line shows how it was made.
- Of `.vue`, `.svelte` and `.astro` files the scripts, the expressions in the markup and the component tags are read. A tag of a component the file does not import, as Nuxt allows, is not linked. The text search lists it.
- Which files use a library is read from `import` and `export … from`. `require(…)` and `import(…)` are not looked at, and the answer says so.
- Without a class field for it, `this.count = 0` in a JavaScript constructor declares nothing: the uses of `count` are listed as of a type that is not known. Properties of imported JSON files are not known either.
- Not looked for as fields: fields of Rust without a name (`x.0`) and associated constants, `T.super.x` in Java, and what `setattr` sets in Python. A Java class with an ancestor outside the repository may inherit a name written alone in it, so that place is listed as of a type that is not known. A Go struct without a name is known where the file that declares it uses it, not through a named type around it.
- `callers: 0 confirmed, 0 unconfirmed` is not proof that code is unused. Check `other uses` and search for the name before removing anything.

See the [benchmark notes](../measure/README.md) for measurements and known differences from compiler or language server results.

## Index and refresh

The engine reads source with tree-sitter and language-specific rules under [`rules/`](../rules/). It resolves imports and stores definitions and call links in each worktree's SQLite index. The index directory contains a `.gitignore` so the generated files stay out of Git. The server batches file changes and reads from the same index. A new worktree can start from a sibling index and answer queries after syncing to its own files. An index written in another storage format is rebuilt on first open.
