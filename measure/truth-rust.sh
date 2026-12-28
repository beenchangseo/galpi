#!/bin/sh
# Builds the truth for one Rust repository: call sites, imports, the files the analyzer read, and the places fields are named (format and counting contract are at the top of measure/truth-rust/main.rs).
# Usage: measure/truth-rust.sh <repository folder> <output prefix>
#   Writes: <prefix>.truth.jsonl, <prefix>.imports.jsonl, <prefix>.files.jsonl, <prefix>.fields.jsonl, a summary on stderr
#           <prefix>.cargo.log lists every cargo, rustc and rustup command called during fetch and analysis.
# Needs: a Rust toolchain installed with rustup, curl, shasum. The toolchain is not modified (the rust-src component is not installed either).
# The cache lives in TRUTH_RUST_CACHE (default target/truth-rust): the truth tool's build output, downloaded crate sources, standard library sources, Cargo.lock copies.
# The configurations to analyze are set with TRUTH_RUST_CONFIGS (format at the top of main.rs). The default is the five below, with answers merged:
#   three targets (macOS, Linux, Windows) with test and all features on, default features with test on, and test off.
#   A single configuration cannot resolve calls in code disabled by cfg. The targets' standard libraries need not be installed (they are read as source).
#
# The downloaded repository's code is never run and nothing is written to the repository.
#   1. Fetch: with network on, only cargo fetch runs. Dependency crate sources are downloaded as data, never built.
#      The standard library source (rust-src) is downloaded from the URL in the toolchain's manifest (multirust-channel-manifest.toml) and checked against the hash listed there.
#   2. Analyze: with network off (CARGO_NET_OFFLINE=true, an unreachable proxy) the truth tool runs.
#      - The truth tool loads the analyzer without running build scripts and without starting the proc-macro server (LoadCargoConfig in main.rs).
#      - cargo, rustc, rustup and the proc-macro server, as called by the analyzer, are all logging shims.
#        Only cargo locate-project, metadata, config get and version queries, and rustc version and target-info queries (-vV, --print), are passed to the real tools.
#        Anything else fails. The proc-macro server shim fails as soon as it is called.
#      - cargo runs in an empty folder outside the repository. cargo looks for config files from the current folder upward, so it does not read the repository's .cargo/config.toml.
#        The compiler wrappers, linkers, runners and aliases that file picks have no way to be called. RUSTC and RUSTC_WRAPPER are pinned through environment variables too.
#      - The toolchain's binaries are called directly, not through rustup. Only rustup reads the repository's rust-toolchain(.toml), so it cannot be followed.
#      - A copy of Cargo.lock outside the repository is used (CARGO_RESOLVER_LOCKFILE_PATH), so cargo does not write a new Cargo.lock into repositories that lack one.
#   3. Check: no call was blocked by a shim, cargo's resolved config contains nothing from the repository, and the repository's file list (size, mtime, checksum)
#      and this machine's toolchain list are the same before and after. Any mismatch fails.
set -eu
here=$(cd "$(dirname "$0")/.." && pwd)
repo=$(cd "$1" && pwd -P)
mkdir -p "$(dirname "$2")"
out=$(cd "$(dirname "$2")" && pwd -P)
name=$(basename "$2")
cache=${TRUTH_RUST_CACHE:-"$here/target/truth-rust"}
mkdir -p "$cache"
cache=$(cd "$cache" && pwd -P)
configs=${TRUTH_RUST_CONFIGS:-"aarch64-apple-darwin,test aarch64-apple-darwin,test,all-features x86_64-unknown-linux-gnu,test,all-features x86_64-pc-windows-msvc,test,all-features aarch64-apple-darwin"}
started=$(date +%s)

# Toolchain: ask rustup for the default toolchain from outside the repository (/), then call only that folder's binaries directly.
rustup=$(command -v rustup || echo "$HOME/.cargo/bin/rustup")
real=$(cd / && RUSTUP_AUTO_INSTALL=0 "$rustup" which rustc)
real=${real%/bin/rustc}
version=$("$real/bin/rustc" -vV | sed -n 's/^release: //p')

run="$cache/run/$name.$$"
sysroot="$run/sysroot"
rm -rf "$run"
trap 'rm -rf "$run"' EXIT
mkdir -p "$run/home" "$run/tmp" "$run/neutral" "$run/path" "$sysroot/bin" "$sysroot/libexec" "$sysroot/lib/rustlib/src" \
  "$cache/locks" "$cache/cargo-home" "$cache/rust-src"

# Standard library source. Unpacked into the cache, not installed into the toolchain.
src="$cache/rust-src/rust-src-$version/rust-src/lib/rustlib/src/rust"
if [ ! -d "$src/library/core" ]; then
  field='/^\[pkg\.rust-src\.target\."\*"\]/ { on = 1; next } /^\[/ { on = 0 } on && $1 == key { gsub(/"/, "", $3); print $3 }'
  url=$(awk -v key=xz_url "$field" "$real/lib/rustlib/multirust-channel-manifest.toml")
  hash=$(awk -v key=xz_hash "$field" "$real/lib/rustlib/multirust-channel-manifest.toml")
  curl -fsSL -o "$cache/rust-src/rust-src-$version.tar.xz" "$url"
  echo "$hash  $cache/rust-src/rust-src-$version.tar.xz" | shasum -a 256 -c - > /dev/null
  tar -xJf "$cache/rust-src/rust-src-$version.tar.xz" -C "$cache/rust-src"
fi
ln -s "$src" "$sysroot/lib/rustlib/src/rust"

# The sysroot handed to the analyzer. Shims sit where the binaries would be.
cat > "$sysroot/bin/cargo" <<'EOF'
#!/bin/sh
# Only commands that read packages and targets are passed to the real cargo. fetch is passed only in the fetch stage.
sub='' manifest='' skip='' take=''
for arg in "$@"; do
  if [ -n "$take" ]; then manifest=$arg take=''; continue; fi
  if [ -n "$skip" ]; then skip=''; continue; fi
  case "$arg" in
    --manifest-path) take=1 ;;
    -Z|--config|--color|-C) [ -n "$sub" ] || skip=1 ;;
    -*) ;;
    *) [ -n "$sub" ] || sub=$arg ;;
  esac
done
label=${sub:-version query}
case "$sub" in
  locate-project|metadata) ;;
  config) case " $* " in *" config get "*) ;; *) sub=refuse ;; esac ;;
  fetch) [ -n "${TRUTH_RUST_FETCH:-}" ] || sub=refuse ;;
  '') case "$*" in -V|--version|-vV) ;; *) sub=refuse ;; esac ;;
  # cargo rustc --print asks for compiler settings. It is not passed on and answered with failure; the analyzer then asks rustc directly.
  rustc) case " $* " in *" --print "*) label='rustc --print not answered' ;; *) sub=refuse ;; esac ;;
  *) sub=refuse ;;
esac
echo "cargo[$label] $* (in $PWD)" >> "$TRUTH_RUST_LOG"
if [ "$sub" = refuse ]; then echo "cargo $*" >> "$TRUTH_RUST_REFUSED"; exit 1; fi
if [ "$sub" = rustc ]; then exit 1; fi
# Run in an empty folder outside the repository. Only the standard library source's Cargo.toml runs in its own folder, so its bundled config (vendor folder) is read.
case "$manifest" in
  "$TRUTH_RUST_SRC"/*) cd "$(dirname "$manifest")" ;;
  *) cd "$TRUTH_RUST_NEUTRAL" ;;
esac
if [ -n "$manifest" ] && [ "$sub" != locate-project ]; then
  root=$("$TRUTH_RUST_REAL/bin/cargo" locate-project --workspace --manifest-path "$manifest" --message-format plain 2> /dev/null) || root=$manifest
  dir=$(dirname "$root")
  lock="$TRUTH_RUST_LOCKS/$(printf %s "$dir" | tr / _)"
  mkdir -p "$lock"
  # The repository's Cargo.lock is copied afresh on every fetch. For repositories without one, the file cargo created at the copy location on the first fetch keeps being used.
  if [ -e "$dir/Cargo.lock" ] && { [ -n "${TRUTH_RUST_FETCH:-}" ] || [ ! -e "$lock/Cargo.lock" ]; }; then
    cp "$dir/Cargo.lock" "$lock/Cargo.lock"
  fi
  CARGO_RESOLVER_LOCKFILE_PATH="$lock/Cargo.lock"
  export CARGO_RESOLVER_LOCKFILE_PATH
fi
exec "$TRUTH_RUST_REAL/bin/cargo" "$@"
EOF
cat > "$sysroot/bin/rustc" <<'EOF'
#!/bin/sh
# Only version and target-info queries are passed to the real rustc. Receiving a source file, or asking nothing, fails.
echo "rustc $* (in $PWD)" >> "$TRUTH_RUST_LOG"
ask=''
for arg in "$@"; do
  case "$arg" in
    -vV|-V|--version|--print|--print=*) ask=1 ;;
    *.rs) ask=''; break ;;
  esac
done
if [ -z "$ask" ]; then echo "rustc $*" >> "$TRUTH_RUST_REFUSED"; exit 1; fi
cd "$TRUTH_RUST_NEUTRAL"
exec "$TRUTH_RUST_REAL/bin/rustc" "$@"
EOF
cat > "$sysroot/libexec/rust-analyzer-proc-macro-srv" <<'EOF'
#!/bin/sh
# The proc-macro server is never started. Calling it fails.
echo "rust-analyzer-proc-macro-srv $*" >> "$TRUTH_RUST_REFUSED"
exit 1
EOF
cat > "$run/path/rustup" <<'EOF'
#!/bin/sh
# The analyzer asks rustup where cargo is (which); the shim's location is answered. Commands that try to install toolchains or components fail.
echo "rustup $* (in $PWD)" >> "$TRUTH_RUST_LOG"
if [ "$#" = 2 ] && [ "$1" = which ]; then echo "$TRUTH_RUST_SYSROOT/bin/$2"; exit 0; fi
echo "rustup $*" >> "$TRUTH_RUST_REFUSED"
exit 1
EOF
chmod +x "$sysroot/bin/cargo" "$sysroot/bin/rustc" "$sysroot/libexec/rust-analyzer-proc-macro-srv" "$run/path/rustup"
ln -s "$sysroot/bin/cargo" "$sysroot/bin/rustc" "$run/path/"

# An environment where only the shims are visible. The real home folder and real CARGO_HOME are not visible.
guarded() {
  env -i HOME="$run/home" TMPDIR="$run/tmp" PATH="$run/path:/usr/bin:/bin" \
    CARGO_HOME="$cache/cargo-home" CARGO_TARGET_DIR="$run/target" CARGO_CACHE_RUSTC_INFO=0 \
    CARGO="$sysroot/bin/cargo" RUSTC="$sysroot/bin/rustc" RUSTC_WRAPPER= RUSTC_WORKSPACE_WRAPPER= \
    RUSTUP_TOOLCHAIN="$(basename "$real")" RUSTUP_AUTO_INSTALL=0 \
    TRUTH_RUST_LOG="$run/cargo.log" TRUTH_RUST_REFUSED="$run/refused" TRUTH_RUST_NEUTRAL="$run/neutral" \
    TRUTH_RUST_REAL="$real" TRUTH_RUST_LOCKS="$cache/locks" TRUTH_RUST_SRC="$sysroot/lib/rustlib/src/rust" \
    TRUTH_RUST_SYSROOT="$sysroot" "$@"
}
listing() { (cd "$repo" && find . -exec ls -ldn {} + && find . -type f -exec cksum {} +) | sort; }
toolchains() { ls "$real/.." "$real/lib/rustlib"; }
listing > "$run/before"
toolchains > "$run/host-before"
: > "$run/refused"
: > "$run/stamp"

# Build the truth tool: only our code and the analyzer crates.
(cd "$run/neutral" && env -i HOME="$run/home" PATH="$real/bin:/usr/bin:/bin" CARGO_HOME="$cache/cargo-home" \
  CARGO_TARGET_DIR="$cache/target" DYLD_FALLBACK_LIBRARY_PATH="$real/lib" \
  "$real/bin/cargo" build --release --locked --quiet --manifest-path "$here/measure/truth-rust/Cargo.toml")

# 1. Fetch. For each Cargo.toml ask for its workspace root, then fetch once per root.
echo "# fetch" >> "$run/cargo.log"
find "$repo" -name '.?*' -prune -o -name Cargo.toml -print | sort | while read -r manifest; do
  guarded "$sysroot/bin/cargo" locate-project --workspace --manifest-path "$manifest" --message-format plain 2> /dev/null \
    || echo "  workspace not found: ${manifest#"$repo"/}" >&2
done | sort -u | while read -r root; do
  guarded env TRUTH_RUST_FETCH=1 "$sysroot/bin/cargo" fetch --quiet --manifest-path "$root" 2> "$run/fetch.err" \
    || echo "  could not fetch: ${root#"$repo"/}: $(grep -m 1 . "$run/fetch.err")" >&2
done

# 2. Analyze.
echo "# analyze" >> "$run/cargo.log"
status=0
guarded env CARGO_NET_OFFLINE=true HTTP_PROXY=http://127.0.0.1:9 HTTPS_PROXY=http://127.0.0.1:9 ALL_PROXY=http://127.0.0.1:9 \
  "$cache/target/release/truth-rust" "$repo" "$out/$name" "$sysroot" "$configs" || status=$?

# 3. Check.
echo "# check" >> "$run/cargo.log"
# Ask cargo for its config from the repository folder, as the analyzer does. The shim moves it outside the repository, so the repository's config must not appear.
(cd "$repo" && guarded env RUSTC_BOOTSTRAP=1 "$sysroot/bin/cargo" -Z unstable-options config get --format toml --show-origin) > "$run/config" 2> /dev/null || :
cp "$run/cargo.log" "$out/$name.cargo.log"
if [ -s "$run/refused" ]; then echo "calls were blocked during analysis:" >&2; cat "$run/refused" >&2; exit 1; fi
if grep -qF "$repo" "$run/config"; then echo "cargo read the repository's config:" >&2; grep -F "$repo" "$run/config" >&2; exit 1; fi
listing > "$run/after"
if ! cmp -s "$run/before" "$run/after"; then echo "the repository changed:" >&2; diff "$run/before" "$run/after" >&2 || :; exit 1; fi
if [ -n "$(find "$repo" -newer "$run/stamp" | head -n 1)" ]; then echo "something new was written to the repository:" >&2; find "$repo" -newer "$run/stamp" >&2; exit 1; fi
toolchains > "$run/host-after"
if ! cmp -s "$run/host-before" "$run/host-after"; then echo "this machine's toolchain changed:" >&2; diff "$run/host-before" "$run/host-after" >&2 || :; exit 1; fi
chosen=$(cd "$repo" && find . -name .git -prune -o \( -name 'rust-toolchain*' -o -path '*/.cargo/config*' \) -print | sort | tr '\n' ' ')
echo "  commands called: $(sed -n 's/^\([a-z]*\)\(\[[^]]*\]\)\{0,1\} .*/\1\2/p' "$run/cargo.log" | sort | uniq -c | sed 's/^ *\([0-9]*\) \(.*\)/\2 \1/' | paste -sd, - | sed 's/,/, /g'). Blocked calls: 0" >&2
echo "  toolchain $(basename "$real") (rustc $version) binaries called directly. Repository config files not followed: ${chosen:-none}" >&2
echo "  $(grep -c . "$run/config" || :) config lines read by cargo, 0 from the repository. $(grep -c . "$run/before") repository file lines (size, mtime, checksum) the same before and after" >&2
echo "  $name: $(($(date +%s) - started))s" >&2
exit $status
