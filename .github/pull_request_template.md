## What changed

## Why

## Checks

- [ ] `cargo test --release` passes
- [ ] Refresh rules changed (`src/index.rs`): ran `tests/sync.rs` with several `SYNC_SEED` values
- [ ] Extraction rules changed (`rules/`, `src/extract.rs`): re-measured with `measure/calls.sh`
- [ ] Installer changed (`src/install.rs`, `install.sh`): ran `measure/install.sh`
- [ ] README numbers updated if this change moves them
