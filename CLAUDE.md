# galpi

A local tool that gives AI coding agents the structure of a codebase: a Rust MCP server and code-graph engine, plus an installer that registers it with agents. TypeScript/JavaScript, Python and Go are indexed and their imports and calls are linked. Java definitions, call sites and imports are read and imports are resolved, but calls are not linked yet.

- If you changed the engine (`src/`, `rules/`), `cargo test --release` must pass
    - If you changed the refresh rules (`src/index.rs`), also run `tests/sync.rs` several times with different `SYNC_SEED` values (`SYNC_STEPS` sets the number of steps)
    - If you changed the rules that read definitions, calls and scopes (`rules/`, `src/extract.rs`), measure call links again with `measure/calls.sh`. Set `PYTHON=1` for Python, `GO=1` for Go, `JAVA=1` for Java
    - If you changed the installer (`src/install.rs`, `install.sh`), run `measure/install.sh`. During development, never read or write real agent configs
- Language-specific rules go in the rule files under `rules/`, not in Rust code
- Do not copy code from other tools (Madar, CodeGraph, Gortex). Write implementations from scratch
- This is a public repository. Use only public repositories and public names in docs, code and test data
- The name galpi is provisional. Use it only for the binary, the config folder and the MCP server name, never in the storage format or in answer fields
- `.corpus/` holds downloaded third-party code. Read it only as measurement input and never execute code in it (no install, build or scripts)
- Write code comments in English
