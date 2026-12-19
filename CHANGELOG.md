# Changelog

Notable changes per release. An index written by an older storage format is rebuilt on first open, so no release needs a manual migration.

## 0.1.0

The first release.

- MCP server over stdio with one tool, `find_symbol`: a symbol's source and every call site, each marked confirmed or unconfirmed.
- TypeScript, JavaScript, Python, Go and Java are indexed, and their imports and calls are linked.
- One SQLite index per git worktree, refreshed as files change. A new worktree starts from a neighbouring worktree's index.
- `galpi install` registers the server with Claude Code, Codex, Cursor and Gemini CLI. `install.sh` downloads the binary, checks its SHA-256 and runs it.
- A Claude Code plugin, for registering through a plugin marketplace instead.
- Binaries for macOS and Linux on arm64 and x86_64, each with a build provenance attestation.
- Storage format 23.
