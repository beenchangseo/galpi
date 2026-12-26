#!/bin/sh
# Installs galpi: downloads the release binary for this machine, checks its SHA-256,
# puts it in a directory under $HOME, then runs `galpi install` to register it with
# the coding agents found on this machine.
#
#   curl -fsSL https://raw.githubusercontent.com/beenchangseo/galpi/main/install.sh | sh
#
# Environment:
#   GALPI_VERSION   release tag to install (default: the latest release)
#   GALPI_BIN_DIR   where the binary goes (default: $HOME/.local/bin)
#   GALPI_BASE_URL  where the release files are (default: this repository's GitHub releases)
#
# Needs curl or wget, tar, and shasum or sha256sum. If gh is there and logged in, the build
# attestation is checked too. Never uses sudo. macOS and Linux only.
#
# `galpi upgrade` runs this script with one argument: `newest` only prints the tag of the
# newest release, `binary` replaces the binary and leaves the agents' configs alone.
set -eu

REPO="beenchangseo/galpi"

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

    if [ "${1:-}" = newest ]; then
        fetch "$base/version.txt" "$tmp/version.txt" || fail "cannot download $base/version.txt"
        cat "$tmp/version.txt"
        exit
    fi

    echo "galpi: downloading $base/$archive"
    fetch "$base/$archive" "$tmp/$archive" || fail "cannot download $base/$archive"
    fetch "$base/$archive.sha256" "$tmp/$archive.sha256" || fail "cannot download $base/$archive.sha256"

    read -r expected _ <"$tmp/$archive.sha256" || true
    actual=$(sha256 "$tmp/$archive")
    actual=${actual%% *}
    if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
        fail "checksum mismatch for $archive: expected ${expected:-nothing}, got $actual. Nothing was installed."
    fi

    # The checksum comes from the same place as the archive. The attestation shows that this repository's release workflow built it.
    if command -v gh >/dev/null 2>&1 && gh attestation verify --help 2>/dev/null | grep -q -e --hostname; then
        status=0
        gh attestation verify "$tmp/$archive" --hostname github.com --repo "$REPO" --signer-workflow "$REPO/.github/workflows/release.yml" >"$tmp/gh" 2>&1 || status=$?
        case $status in
            0) echo "galpi: gh verified the build attestation" ;;
            4) echo "galpi: gh is not logged in, so the build attestation was not checked" ;;
            *) fail "gh did not verify the build attestation of $archive: $(cat "$tmp/gh"). Nothing was installed." ;;
        esac
    fi

    tar -xzf "$tmp/$archive" -C "$tmp"
    [ -f "$tmp/galpi" ] || fail "$archive does not contain galpi"
    mkdir -p "$bin_dir"
    # Copy next to the destination, then rename: a running or half-written binary is never left in place.
    cp "$tmp/galpi" "$bin_dir/.galpi.$$"
    chmod 755 "$bin_dir/.galpi.$$"
    "$bin_dir/.galpi.$$" --version >/dev/null || fail "the downloaded galpi does not run on this machine. Nothing was installed."
    mv -f "$bin_dir/.galpi.$$" "$bin_dir/galpi"
    rm -rf "$tmp"
    echo "galpi: installed $bin_dir/galpi"
    [ "${1:-}" != binary ] || exit 0

    case ":$PATH:" in
        *":$bin_dir:"*) echo "galpi: $bin_dir is on your PATH" ;;
        *) echo "galpi: $bin_dir is not on your PATH. The agents call the binary by its full path, so this matters only when you type galpi yourself." ;;
    esac

    # Its exit status is this script's exit status.
    # This script may be on stdin, so what the installer asks is answered on the terminal, if there is one.
    if [ -t 2 ] && (: </dev/tty) 2>/dev/null; then
        "$bin_dir/galpi" install </dev/tty
    else
        "$bin_dir/galpi" install </dev/null
    fi
}

main "$@"
