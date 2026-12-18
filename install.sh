#!/bin/sh
# Installs galpi: downloads the release binary for this machine, checks its SHA-256,
# puts it in a directory under $HOME, then runs `galpi install` to register it with
# the coding agents found on this machine.
#
#   curl -fsSL https://raw.githubusercontent.com/OWNER/galpi/main/install.sh | sh
#
# Environment:
#   GALPI_VERSION   release tag to install (default: the latest release)
#   GALPI_BIN_DIR   where the binary goes (default: $HOME/.local/bin)
#   GALPI_BASE_URL  where the release files are (default: this repository's GitHub releases)
#
# Needs curl or wget, tar, and shasum or sha256sum. Never uses sudo. macOS and Linux only.
set -eu

# The maintainer sets this once before publishing.
REPO="OWNER/galpi"

fail() {
    echo "galpi: $*" >&2
    exit 1
}

fetch() {
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL -o "$2" "$1"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$2" "$1"
    else
        fail "need curl or wget to download"
    fi
}

sha256() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1"
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1"
    else
        fail "need shasum or sha256sum to check the download"
    fi
}

# The whole script runs from this function, called on the last line,
# so a download cut off part-way runs nothing.
main() {
    case "$(uname -s)" in
        Darwin) os=apple-darwin ;;
        Linux) os=unknown-linux-musl ;;
        *) fail "unsupported system: $(uname -s) (macOS and Linux only)" ;;
    esac
    case "$(uname -m)" in
        arm64 | aarch64) cpu=aarch64 ;;
        x86_64 | amd64) cpu=x86_64 ;;
        *) fail "unsupported processor: $(uname -m)" ;;
    esac
    archive="galpi-$cpu-$os.tar.gz"

    if [ -n "${GALPI_BASE_URL:-}" ]; then
        base=$GALPI_BASE_URL
    elif [ -n "${GALPI_VERSION:-}" ]; then
        base="https://github.com/$REPO/releases/download/$GALPI_VERSION"
    else
        base="https://github.com/$REPO/releases/latest/download"
    fi
    bin_dir=${GALPI_BIN_DIR:-"$HOME/.local/bin"}

    tmp=$(mktemp -d)
    trap 'rm -rf "$tmp" "$bin_dir/.galpi.$$"' EXIT
    # Not every shell runs the EXIT trap when a signal ends it.
    trap 'exit 130' HUP INT TERM

    echo "galpi: downloading $base/$archive"
    fetch "$base/$archive" "$tmp/$archive" || fail "cannot download $base/$archive"
    fetch "$base/$archive.sha256" "$tmp/$archive.sha256" || fail "cannot download $base/$archive.sha256"

    read -r expected _ <"$tmp/$archive.sha256" || true
    actual=$(sha256 "$tmp/$archive")
    actual=${actual%% *}
    if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
        fail "checksum mismatch for $archive: expected ${expected:-nothing}, got $actual. Nothing was installed."
    fi

    tar -xzf "$tmp/$archive" -C "$tmp"
    [ -f "$tmp/galpi" ] || fail "$archive does not contain galpi"
    mkdir -p "$bin_dir"
    # Copy next to the destination, then rename: a running or half-written binary is never left in place.
    cp "$tmp/galpi" "$bin_dir/.galpi.$$"
    chmod 755 "$bin_dir/.galpi.$$"
    mv -f "$bin_dir/.galpi.$$" "$bin_dir/galpi"
    rm -rf "$tmp"
    echo "galpi: installed $bin_dir/galpi"

    case ":$PATH:" in
        *":$bin_dir:"*) echo "galpi: $bin_dir is on your PATH" ;;
        *) echo "galpi: $bin_dir is not on your PATH. The agents call the binary by its full path, so this matters only when you type galpi yourself." ;;
    esac

    # Its exit status is this script's exit status.
    "$bin_dir/galpi" install </dev/null
}

main "$@"
