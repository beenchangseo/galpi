# Changelog

Notable changes per release. An index written by an older storage format is rebuilt on first open, so no release needs a manual migration.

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
