# Changelog

Notable changes per release. An index written by an older storage format is rebuilt on first open, so no release needs a manual migration.

## 0.4.0

Galpi can now make a change, not only tell where it goes: `change_signature` adds or removes a parameter in a definition, in everything that overrides or implements it and in every call. One answer holds what has to change along with a method: what implements or overrides it, and the calls that reach it through an interface or a base class. Vue, Svelte and Astro files are read, and fields can be asked for in every language. The storage format goes to 37, so an index of an older version is rebuilt on first open.

- **`change_signature`**, a second MCP tool, and `galpi change` in the terminal. It edits only calls the graph confirms, lists what it leaves alone, and writes nothing if a file would no longer parse. Tried without a model on 1,435 definitions picked at random in 16 public repositories, it edited 13,200 calls that the compilers link to the definition too, and none that turned out to be of something else. The compilers' answers do not cover 2,599 more, mostly Rust tests and examples. Object literals and Java lambdas that may implement the method are told, not edited. [How it decides](docs/reference.md#change-a-signature).
- **Check what your agent may do without asking.** Until 0.4.0 every galpi tool only read. If your agent may use the whole galpi server without asking, as with the rule `mcp__galpi__*` in Claude Code, that now covers a tool that edits files. Allow `mcp__galpi__find_symbol` alone to be asked before each change.
- **Tried with agents before the release**: a parameter is added to a method that several types implement, in 40 tasks from 20 public repositories that galpi had not been tried on (1,040 sessions). Galpi made that `54%` cheaper and `66%` faster with Haiku 5.5 than Claude Code alone, and `34%` and `51%` with Opus 5.6. Against CodeGraph, Gortex, Graphify and Serena it was at least `38%` and `53%`. Sessions with everything right went from `85.0` to `97.5%` with Haiku and stayed at `97.5%` with Opus. In several worktrees at once the result is much the same. It was the third attempt: twice before, without `change_signature`, the bar of 20% was missed. Nothing here shows a saving in other work. [Details and limits](measure/README.md#adding-a-parameter-to-a-method-that-several-types-implement).
- **Calls through interfaces and base classes.** The answer about a method names what it implements or overrides and what does so to it, with the code of each. Calls of the method it overrides, which may run it, and calls of the methods that override it are listed apart from its own and counted apart (`3 through Shape.area`, `5 of what overrides it`). `indirect_callers`, `tests`, `A -> B` and `diff` follow them. Against the compilers' answers, `97.7` to `99.9%` of them are found and `96.7` to `99.9%` of those listed are right, depending on the language. `show: "hierarchy"` answers for a type alone.
- **`.vue`, `.svelte` and `.astro` files are read**: their scripts, the expressions in the markup and the component tags. This takes the place of the `not read:` line. In repositories not looked at while it was built, `99.4` to `100%` of the callers in these files are found and `0` to `0.2%` are wrong (n8n, open-webui, astrowind).
- **Rust.** `macro_rules!` macros of other files are written out where they are called, files that no `mod` names are linked, and more receiver types are followed. Method calls missed go from `5.6` to `4.4%` in serde and to `2.2%` in helix.
- **Fields in every language.** A field can be asked for in Go, Java, Rust and Python as in TypeScript (`Order.status`, or `status` for those of every type): struct fields of Go and Rust, fields, record components and enum constants of Java, attributes of Python classes and the members of an `Enum`. The answer has where it is declared, written, read and called, told apart by the type that declares it. A place whose type is not known is listed as such, not guessed from the name. Against go/types, javac, rust-analyzer and pyright, `0.2` to `1.7%` of the places are missed per language and `0` to `0.1%` of those listed are of another declaration. In four repositories that were not looked at before (traefik, mybatis, clap, scrapy) it is `0` to `0.8%` and `0` to `0.8%` ([details](measure/README.md#fields-and-properties)). Nothing is stored for it, so the index is the same as without it: the files that have the name are read when it is asked for, `1` to `140 ms` for the middle name of a repository and `1.2 s` for the slowest in sqlalchemy. In home-assistant with its 21,183 files the commonest names (`hass`, `entity_id`) take `2.5` to `4.5 s`. This was not tried with agents.
- In Go, Java, Rust and Python too, calls on types from outside the repository are counted apart instead of being listed as unconfirmed.
- **One answer instead of several**, from watching agents work:
  - A name whose definitions all override those of one file is answered about that file. In other cases the list says which definition overrides which.
  - `file: "src/Store.java:27"` picks one overload, which then has only the calls that name it.
  - A call whose parentheses open at the end of a line comes with the next line. Long source gives way to the calls and ends in `…[+127 lines]`.
  - The text search lists all lines there is room for instead of ten. Of a word on many lines, and in files that are not indexed, it lists those that call it or reach it through a value.
  - An answer that leaves nothing out ends with `complete:`. The heading of what overrides or implements a method says that it names them all, with the line of the name instead of the annotation above it.
  - `impact` is now called `indirect_callers` and `hierarchy` is called `type_hierarchy`, as agents asked for them by name to learn what to edit. The old names still work. `type_hierarchy` of a method gives the default answer, which has it with the calls.
  - A line that has nothing but the name (`"on_start",`) comes with the two lines above and below.
  - The instructions, the tool description and the schema are shorter.
  - A cursor may come back without the file that was printed with it.
- Fixed: one file with code nested very deep ended the server while it indexed, and again after every restart: a chain of 800 method calls in Rust, or 3,000 `else if` in a row in TypeScript. 0.3.2 did the same. Such files are read now: we tried 14,000 deep in Rust and 20,000 in TypeScript. A Rust file nested 20,000 deep still ends it.
- **Speed.** Files are read on several threads. The first index takes `0.41` to `0.56` times as long as with 0.3.0 in nine repositories, on a machine with ten cores. It uses `1.20` to `1.74` times the processor time, so with few cores it gains less. After a member is added to a class that much depends on, the next answer takes `6.2 s` instead of `18.5 s` (`DisposableStore` in vscode). An index copied for a new worktree is ready in `2.9 s` instead of `6.7 s` in home-assistant.
- **What it costs**, against 0.3.3 on the same machine ([numbers](measure/README.md#speed-against-the-other-tools)):
  - The first index takes more memory at its peak in two of six repositories: `122 MB` instead of `90` in prometheus and `77` instead of `37` in ripgrep. In the other four it takes less (`182` instead of `291` in netty).
  - Tests are looked for through what overrides a method too, and that takes time: `22 ms` instead of `12` for `SSL_getTask` in netty.
  - After an edit in prometheus, a new function shows after `133 ms` instead of `99` with a server running, and after `116` instead of `98` by the command.
  - A name that is no symbol is looked for as a field in every file, in every language now: `0.40 s` instead of `0.18` in home-assistant with its 21,183 files, `34 ms` instead of `19` in netty, `14` instead of `10` in prometheus.

## 0.3.3

This release is about work on code, not only questions about it. When an agent changes a definition and all its calls, one answer now tells it every place. The storage format stays 36.

- `galpi install` asks whether to write instructions for Claude Code (`~/.claude/rules/galpi.md`) and Codex (`~/.codex/AGENTS.md`), so that they ask galpi before they search files. `--instructions` writes them without asking, `galpi uninstall` removes them, and `galpi upgrade` keeps them up to date from this version on. [Details](docs/installation.md#instructions-for-the-agent).
- An answer about callers is meant to hold every place to edit when the definition changes, so that nothing has to be searched again:
  - Without a `limit`, it is given whole if that takes up to 200 lines, instead of in pages of 60.
  - It ends with what a text search for the name finds besides its lines. Other definitions and their calls, comments and files that are not indexed are counted. Calls that could not be linked, and all other lines, are written out.
  - It names the import and export statements of the definition, up to 20.
  - A large `limit` no longer fills the answer with code around each call. That stops at 60 lines.
- The tool description and the guidance of the server, which are in every session, take `1,088` tokens instead of `1,390`.
- The text search is a `git grep` and makes these answers slower: `15` to `130 ms` instead of `1` to `2 ms` in repositories of 645 to 11,688 files, and about a second in one of 31,741.
- Tried with agents before the release: Claude Code changed one definition and all its calls, in 46 tasks from eight public repositories (643 sessions). With Opus 5.6, galpi made that `21%` cheaper (95% range 13 to 27) and `23%` faster (18 to 28). With Haiku 5.5 it was `14%` and `15%`, short of the 20% set as the bar beforehand. No session missed a call, with or without galpi. [Details and limits](measure/README.md#changing-a-definition-and-all-its-calls).

## 0.3.2

Two defects that kept an index from being finished or refreshed are fixed, and `find_symbol` answers more of what an agent would otherwise search for. The storage format stays 36, so an index of 0.3.1 is used as it is.

- Fixed: indexing a Rust crate whose modules star-import each other (`pub use button::*` in the root, `use super::*` in the modules) did not end. [Ray-lea/Argus](https://github.com/Ray-lea/Argus) did not finish in 21 minutes and 9.6 GB, and now takes `11 s` and `145 MB`. [anomalyco/rune](https://github.com/anomalyco/rune), 11,472 files, takes `116 s` and `430 MB`. The links in eight other Rust repositories are the same as before.
- Fixed: an edit to more than 500 Python files at once, such as a branch switch, failed and left the index as it was.
- A field or property of TypeScript and JavaScript can be asked for (`Order.status`, or `status` for all): where it is declared, written, read and called, told apart by the declaration it belongs to. Of the places the TypeScript compiler gives for names picked at random in six repositories, galpi misses `0.5` to `1.7%` in five and `13.6%` in vue-core, and `0` to `0.5%` of its own are wrong ([details](measure/README.md#questions-beyond-callers)). Nothing is stored for it: the files with the name are read when it is asked for, `35 ms` for the middle name in outline and up to `2.6 s` for the commonest names in vscode with its 17,044 files.
- `show: "uses"` answers for members of TypeScript and JavaScript classes too, instead of "not known for a member". What reads a getter, or passes a method on, is also told when nothing calls it, unless its name is defined in several files or the repository has more than 5,000 TypeScript and JavaScript files. There only `show: "uses"` looks for it. The slowest twentieth of the answers goes from `0.6` to `11 ms` in nest and from `1.1` to `2.2 ms` in outline. The middle one stays at `0.3 ms`.
- A library, or a name imported from one (`lodash`, `debounce`), is answered with the files that import it and the lines that use it, in all five languages. A file can be asked for by its name.
- When an answer is complete and leaves lines free, it gives the code around each call instead of the one line, up to the whole calling function. A `diff` answer gives the changed code of the definitions it lists. No answer gets longer than the 60 lines it could have before, but the mean answer is `6` to `40%` longer (nine repositories). `snippets: false` and `source: false` leave the code out.
- The guidance of the server, and the line the installer prints for `CLAUDE.md` or `AGENTS.md`, name `galpi find` for shells and for agents without the tool. The tool and the guidance together take `1,390` tokens per session instead of `1,209`.

None of this was tried with agents: whether it makes them open fewer files is not measured.

## 0.3.1

Galpi no longer answers "no callers" for a component that is only used through a wrapper, and it says which template files it has not read. Confirmed links are the same as in 0.3.0. Storage format goes to 36, so an index written by an older version is rebuilt on first open.

- Calls that reach a TypeScript or JavaScript definition through what another function makes of it (`export default observer(Avatar)`, `memo(Avatar)`, `styled(Avatar)`) or through another name for it are listed after the confirmed callers, under the line that makes it, and counted apart (`32 through a wrapper`). `impact`, `tests`, `A -> B` and `diff` follow them too. In `outline`, the answers about 221 wrapped functions now name 528 of the 542 files that call them instead of 108, and `impact` lists `100%` of the callers the compiler reaches instead of `68.4%` ([details](measure/README.md#questions-beyond-callers)).
- If `.vue`, `.svelte` or `.astro` files use a definition, the answer says how many and which: `not read: 13 .svelte files name getAssetBulkActions: …`. Galpi follows their imports for that. Their calls are still not read.
- `find_symbol` asks Claude Code to load it from the start instead of showing only its name. Its description, about 950 tokens, is then in every session. [How to switch that off](docs/installation.md#instructions-for-the-agent).
- `galpi install` ends with a line to add to `CLAUDE.md` or `AGENTS.md`, so that an agent asks galpi before it searches files. It does not edit those files.
- Answers about TypeScript and JavaScript take longer: `1.1 ms` instead of `0.8 ms` for the middle query in `outline`, `3.0 ms` instead of `0.4 ms` in `immich` with its 415 `.svelte` files, and `58 ms` instead of `25 ms` for `URI` in `vscode`, which thousands of files use ([numbers](measure/README.md#speed-against-the-other-tools)).

## 0.3.0

Galpi now follows the types and values the code writes to find what a call refers to, in all five languages, and answers more than who calls a symbol. Storage format goes to 35, so an index written by an older version is rebuilt on first open.

- Calls through an object are linked by type arguments, inferred results, overloads, callbacks, narrowing, containers and call chains. Of the 307,645 call links the compilers of the languages give for 28 public repositories, Galpi now misses `0.96%` instead of `11.30%`, and 391 of its own links are wrong instead of 395 ([every repository](measure/README.md#call-links-across-tools)). In five repositories the rules were not written against it misses `0.00–6.99%`, with `0.00–0.26%` wrong.
- `find_symbol` and `galpi find` take new [questions](docs/reference.md#questions): what a definition calls, everything that reaches it, the tests that reach it, where it is named without a call, how one symbol reaches another, several symbols at once, a symbol known only by words, what a folder holds, import cycles, what a change since a commit touches, and all of this in another worktree.
- TypeScript and JavaScript calls on types from outside the repository are counted apart (`120 more on library types`) and no longer listed as unconfirmed.
- Imports of the repository's own npm packages lead to their source, whether or not they are installed or built.
- `galpi install` knows 33 agents instead of 4, and keeps the comments in the configs of agents that read them.
- `galpi upgrade` replaces the binary with the newest release. To get from 0.2.1 or older to 0.3.0, run the one-line install once more.
- The checksum list of a release is signed with cosign, and `install.sh` checks the build attestation if `gh` is logged in. See [checking a release](SECURITY.md#checking-a-release).
- A running server refuses an index that another version has rebuilt. Servers of 0.2.1 and older write into it instead, so restart your agents after upgrading.
- Following types costs time and space: the first index takes `5` to `37%` longer than with 0.2.1, the index is `14` to `45%` larger, and indexing takes up to `82 MB` more memory. The exception for time is `rust-analyzer`, which is indexed in `6.6 s` instead of `9.8 s`, and a new function shows after `0.14 s` instead of `3.1 s`. After a TypeScript class gets a new member, the files that lean on it are judged again in the background, for `0.6 s` in `outline` and `18 s` in `vscode` ([all numbers](measure/README.md#speed-and-size)).
- The tool description no longer calls confirmed callers "compiler-resolved". Galpi runs no compiler.

## 0.2.1

Correctness fixes for repositories that mix Rust with other languages, and for Rust names that two blocks bind to different items. Storage format goes to 24, so an index written by 0.2.0 or older is rebuilt on first open and drops the links 0.2.0 settled wrongly.

- Fixed a Rust-only rule (a same-named `static` member stops the climb to ancestors) applying to TypeScript classes whenever a settle chunk held a Rust file. A fresh `vscode` index again gives 15 confirmed callers for the copilot `BaseEdit.compose` (0.2.0 gave 13), and its non-Rust confirmed links equal those of the same tree without `.rs` files.
- Unconfirmed callers and their candidate lists now stay within the definition's language family (TypeScript and JavaScript are one).
- A Rust name that `use` declarations bind to different items inside blocks (`use crate::f::one as pick;` in one function, `use crate::f::two as pick;` in another) is no longer confirmed to either. Wrong receiver links against `rust-analyzer` drop on `ripgrep` (`0.10% → 0.04%`), `helix` (`0.29% → 0.25%`) and `tokio` (`3.06% → 3.05%`), and 11 links that were right become unconfirmed.
- `galpi status` states that it reads each agent's user-level config only. A plugin or a project `.mcp.json` that serves galpi is not shown there.
- The perf gate's default repositories now include `rust-ripgrep`.

## 0.2.0

Adds Rust as Galpi's 5th indexed language. Storage format stays at 23, so existing indexes open without a rebuild and TypeScript, Python, Go, and Java graphs stay row-for-row identical.

- Added full Rust (`.rs`) indexing via `tree-sitter-rust`, including raw `r#` identifiers, nested `use`/`pub use`/`extern crate`, `mod`/`#[path]`/inline `mod` trees (with child `use super::*` visibility of parent private globs), `#[proc_macro_derive]`, `#[macro_export]`, zero-argument item macros (`crate_root!()`), inherent-vs-trait method shadowing, cross-file `impl Type` and `impl Trait for Type`, `Option`/`Result`/smart-pointer/iterator chaining, and macro-argument call scanning.
- Added `Cargo.toml` workspace resolution covering `[workspace.dependencies]`, `[patch.crates-io]`, explicit and auto-discovered targets (`auto* = false`), module trees, and `pub use` re-export chains, with full incremental sync and worktree-seeding parity.
- Locked SQLite join ordering in `receiver_settled()` (`CROSS JOIN` + `c.receiver IS NOT NULL`), accelerating Rust loose-call settling by 464x (`rust-rust-analyzer` first index `20.8 s → 7.9 s`) and trimming query latency across existing languages as well.
- Added Rust accuracy and peer-comparison benchmarks against `rust-analyzer` across six public repositories (`fd`, `ripgrep`, `serde`, `helix`, `tokio`, `rust-analyzer`: `0.00–1.08%` wrong links vs CodeGraph `1.63–16.07%` and Gortex `12.13–35.37%`) and updated English/Korean documentation and MCP instructions.

## 0.1.2

Major call-linking accuracy gains across TypeScript, Java, Python and Go, improved MCP routing and token efficiency, and read-only CLI diagnostics. Storage format stays at 23, so existing indexes open without a rebuild.

- Tuned MCP `initialize.instructions` and `find_symbol` descriptions for unprompted routing (including unsupported-language notices), packed confirmed callers by actual file-header changes (+56.5% page-1 callers on hubs), and added `measure/tokens.sh` quantitative token-efficiency benchmarks.
- Improved TypeScript and JavaScript call resolution for destructured exported variables, anonymous `export default` expressions, 2-level nested destructuring, and CJS/namespace exports (`outline` bare-call misses `1.55% → 0.01%`, `vue-core` `0.58% → 0.32%`, `vscode` `0.28% → 0.12%`).
- Improved Java call resolution with complete JDK 21 `java.lang` tables, stub-resilient resolution, JLS-sound argument typing and overload disambiguation, static-import superclass chains, CRTP return chaining, and stale-clearing on deleted static-import files (+18,994 confirmed calls; 4-repo combined misses `13.66% → 8.87%`, `java-junit` `19.80% → 6.66%`).
- Improved Python call resolution for qualified constructor assignments, factory functions, body return forwarding, concrete-subclass `Self` / PEP 484 `self: _T -> _T` / `__enter__`, sound multi-return `@overload` sets, inherited classmethods via imported classes, C3 `super()` MRO, and duplicate local class chains (+17,046 confirmed receiver calls; `py-sqlalchemy` `38.60% → 13.69%`, `py-django` `3.64% → 2.13%`), while omitting inactive language SQL walk branches to keep indexing speed at or faster than `v0.1.1`.
- Fixed Go overlapping embedded interfaces (`type C interface { A; B }`) so ambiguous same-name methods stay unconfirmed instead of linking to both owners, and refactored `measure/others-compare.mjs` to shard large edge dumps on disk.
- Added read-only `galpi status [--root <dir>] [--db <file>] [--json]` for inspecting binary, index health, and agent registrations without side effects, and added a 512×512 transparent `plugin/icon.png` so `claude plugin validate` passes with zero warnings.

## 0.1.1

Performance and server reliability improvements across all four indexed languages. Storage format stays at 23, so existing indexes open without a rebuild.

- Generalized name-narrowed widening from Java to TypeScript, JavaScript, Python and Go, so editing a hub file rejudges only files that actually import or call the changed names.
- Sped up Go and Java bulk call-linking (`settle_all`) by replacing repeated sibling CTE materialization with direct indexed lookups on non-Java chunks, skipping Go cross-file member branches when a chunk has no Go files, and lowering the parallel chunk threshold to 60,000 calls.
- Grouped static-import candidates by calling file and arity in `find_symbol`, cutting repeated correlated subqueries on large Java repositories.
- Filtered gitignored build outputs (such as `target/`, `build/`, `dist/`) and nested `node_modules/` in `galpi serve` before queuing watcher rescans, avoiding noisy event floods during builds or checkouts.
- Retried failed deferred `settle` batches in `galpi serve` with bounded exponential backoff while waking immediately on new file edits.
- Streamlined the English and Korean READMEs, added a CI performance and index-parity regression gate, added Linux non-CoW worktree, bulk checkout and concurrency benchmarks, translated remaining Korean output in `measure/`, and enforced `-D warnings` in CI.

## 0.1.0

The first release.

- MCP server over stdio with one tool, `find_symbol`: a symbol's source and every call site, each marked confirmed or unconfirmed.
- TypeScript, JavaScript, Python, Go and Java are indexed, and their imports and calls are linked.
- One SQLite index per git worktree, refreshed as files change. A new worktree starts from a neighbouring worktree's index.
- `galpi install` registers the server with Claude Code, Codex, Cursor and Gemini CLI. `install.sh` downloads the binary, checks its SHA-256 and runs it.
- A Claude Code plugin, for registering through a plugin marketplace instead.
- Binaries for macOS and Linux on arm64 and x86_64, each with a build provenance attestation.
- Storage format 23.
