#!/bin/sh
# Writes the files a package manager needs for one release into the current folder: galpi.rb, a Homebrew formula.
# Usage: packages.sh <tag> <file with the checksum of every archive>
set -eu
tag=$1
sums=$2
url="https://github.com/beenchangseo/galpi/releases/download/$tag"

sum() {
    awk -v name="$1" '$2 == name { print $1; found = 1 } END { exit !found }' "$sums" || {
        echo "no checksum for $1 in $sums" >&2
        exit 1
    }
}
# Read before anything is written: a missing checksum ends the script here.
mac_arm=$(sum galpi-aarch64-apple-darwin.tar.gz)
mac_intel=$(sum galpi-x86_64-apple-darwin.tar.gz)
linux_arm=$(sum galpi-aarch64-unknown-linux-musl.tar.gz)
linux_intel=$(sum galpi-x86_64-unknown-linux-musl.tar.gz)

cat >galpi.rb <<END
class Galpi < Formula
  desc "MCP server that gives coding agents the structure of a codebase"
  homepage "https://github.com/beenchangseo/galpi"
  version "${tag#v}"
  license any_of: ["MIT", "Apache-2.0"]

  on_macos do
    on_arm do
      url "$url/galpi-aarch64-apple-darwin.tar.gz"
      sha256 "$mac_arm"
    end
    on_intel do
      url "$url/galpi-x86_64-apple-darwin.tar.gz"
      sha256 "$mac_intel"
    end
  end

  on_linux do
    on_arm do
      url "$url/galpi-aarch64-unknown-linux-musl.tar.gz"
      sha256 "$linux_arm"
    end
    on_intel do
      url "$url/galpi-x86_64-unknown-linux-musl.tar.gz"
      sha256 "$linux_intel"
    end
  end

  def install
    bin.install "galpi"
  end

  def caveats
    "Run \`galpi install\` in a Git worktree to register the server with the agents on this machine."
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/galpi --version")
  end
end
END
