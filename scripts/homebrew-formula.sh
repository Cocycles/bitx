#!/bin/sh
# homebrew-formula.sh VERSION SHA256SUMS: prints the Homebrew formula (Formula/bitx.rb of Cocycles/homebrew-tap) for
# release VERSION, its four macOS and Linux archives' checksums read from the release's SHA256SUMS. Fails if one is
# missing. The release workflow renders it after publishing and pushes it to the tap.
set -eu
v=${1:?usage: homebrew-formula.sh VERSION SHA256SUMS}
sums=${2:?usage: homebrew-formula.sh VERSION SHA256SUMS}
v=${v#v}
case $v in *[!A-Za-z0-9.+-]*|'') echo "not a version: $v" >&2; exit 1 ;; esac

sha() {
  f="bitx-$v-$1.tar.gz"
  s=$(awk -v f="$f" '{ n = $2; sub(/^\*/, "", n) } n == f { print $1; exit }' "$sums")
  case $s in
    [0-9a-f]*) [ ${#s} -eq 64 ] && { printf '%s' "$s"; return; } ;;
  esac
  echo "$sums has no sha256 for $f" >&2
  exit 1
}
mac_arm=$(sha aarch64-apple-darwin)
mac_intel=$(sha x86_64-apple-darwin)
linux_arm=$(sha aarch64-unknown-linux-musl)
linux_intel=$(sha x86_64-unknown-linux-musl)
url="https://github.com/Cocycles/bitx/releases/download/v$v"

cat <<EOF
# Rendered by Cocycles/bitx's release workflow (scripts/homebrew-formula.sh) for each release: don't edit by hand.
class Bitx < Formula
  desc "Native Bit CLI: software units, their APIs and dependents, in your Git repos"
  homepage "https://github.com/Cocycles/bitx"
  version "$v"
  license "Apache-2.0"

  on_macos do
    on_arm do
      url "$url/bitx-$v-aarch64-apple-darwin.tar.gz"
      sha256 "$mac_arm"
    end
    on_intel do
      url "$url/bitx-$v-x86_64-apple-darwin.tar.gz"
      sha256 "$mac_intel"
    end
  end

  on_linux do
    on_arm do
      url "$url/bitx-$v-aarch64-unknown-linux-musl.tar.gz"
      sha256 "$linux_arm"
    end
    on_intel do
      url "$url/bitx-$v-x86_64-unknown-linux-musl.tar.gz"
      sha256 "$linux_intel"
    end
  end

  def install
    bin.install "bitx"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/bitx --version")
  end
end
EOF
