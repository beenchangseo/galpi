# Contributing to galpi

Issues and pull requests are welcome. This page says what a change needs before it can merge.

## Build and test

You need a stable Rust toolchain. No other setup is required.

```sh
cargo build --release
cargo test --release
```

`cargo test --release` is the gate. CI runs it on Linux and macOS for every pull request, and it must pass before a merge.

## Checks that depend on what you changed

| You changed | Also run |
| --- | --- |
| Refresh rules (`src/index.rs`) | `SYNC_SEED=7 SYNC_STEPS=400 cargo test --release --test sync`, with several different seeds |
| Rules that read definitions, calls and scopes (`rules/`, `src/extract.rs`) | `sh measure/calls.sh`. Add `PYTHON=1`, `GO=1`, `JAVA=1` or `RUST=1` for that language |
| The installer (`src/install.rs`, `install.sh`) | `sh measure/install.sh` |

- The measurement scripts download the public repositories listed in `measure/corpus/` into `.corpus/`.
    - That folder is third-party code. Read it as measurement input only, and never install, build or run anything in it.
- `measure/install.sh` uses a temporary home folder. Never read or write your real agent configs while developing the installer.
- If a change moves a published benchmark number, say so in the pull request and update the [benchmark notes](measure/README.md) in the same change.

## Rules for code

- Language-specific rules go in the rule files under `rules/`, not in Rust code. Type inference that a rule file cannot express is the exception: `src/*_read.rs`, `src/java.rs` and `src/rust.rs` keep what the code writes, and `src/*_types.rs` give it a type.
- A rule that links calls must not link them wrongly. A call that cannot be pinned to one definition is answered as unconfirmed.
- Do not copy code from other tools. Write implementations from scratch.
- Use only public repositories and public names in code, docs and test data.
- Write code comments in English.
- If you change what the index stores, bump `FORMAT` in `src/index.rs`. An index in an older format is rebuilt on first open.

## Pull requests

- Open the pull request against `main`. Direct pushes to `main` are blocked.
- Keep one topic per pull request.
- Say what you changed, why, and which of the checks above you ran.
- Pull requests are squashed into one commit on merge, so the title becomes the commit subject.

## Reporting bugs

Open an issue with the galpi version or commit, your system, the language of the repository, and the smallest input that shows the problem. A wrong or missing call link is easiest to act on as a few lines of source plus the answer `galpi find <name>` gave.

Report security problems privately. See [SECURITY.md](SECURITY.md).

## License

Unless you state otherwise, any contribution you submit for inclusion in galpi is licensed under both [MIT](LICENSE-MIT) and [Apache-2.0](LICENSE-APACHE), without additional terms.
