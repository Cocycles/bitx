#!/bin/sh
# release-archives.sh BINS VERSION OUT: the GitHub release's assets, from the binaries the build jobs made
# (BINS/<platform>/bitx[.exe], as scripts/release-npm.sh --build-only leaves them):
#   bitx-<version>-<target>.tar.gz (.zip for Windows), each the binary (bitx, bitx.exe) with LICENSE, NOTICE, README.md
#   install.sh, install.ps1 (the installers: releases/latest/download/install.sh is always the latest one)
#   SHA256SUMS of all of them
# <target> is the Rust target triple the platform was built for. Fails unless all five platforms are there.
set -eu
bins=${1:?usage: release-archives.sh BINS VERSION OUT}
v=${2:?usage: release-archives.sh BINS VERSION OUT}
out=${3:?usage: release-archives.sh BINS VERSION OUT}
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$out"
out=$(cd "$out" && pwd)
stage=$(mktemp -d "${TMPDIR:-/tmp}/bitx-archives.XXXXXX")
trap 'rm -rf "$stage"' EXIT

for platform in darwin-arm64 darwin-x64 linux-x64 linux-arm64 win32-x64; do
  case $platform in
    darwin-arm64) target=aarch64-apple-darwin ;;
    darwin-x64) target=x86_64-apple-darwin ;;
    linux-x64) target=x86_64-unknown-linux-musl ;;
    linux-arm64) target=aarch64-unknown-linux-musl ;;
    win32-x64) target=x86_64-pc-windows-msvc ;;
  esac
  exe=bitx; [ "$platform" = win32-x64 ] && exe=bitx.exe
  [ -f "$bins/$platform/$exe" ] || { echo "missing $bins/$platform/$exe" >&2; exit 1; }
  d=$stage/$target
  mkdir -p "$d"
  cp "$bins/$platform/$exe" "$d/$exe"
  cp "$root/LICENSE" "$root/NOTICE" "$root/README.md" "$d/"
  name=bitx-$v-$target
  if [ "$platform" = win32-x64 ]; then
    (cd "$d" && zip -q -X "$out/$name.zip" "$exe" LICENSE NOTICE README.md)
  else
    chmod 755 "$d/$exe"
    tar -C "$d" -czf "$out/$name.tar.gz" "$exe" LICENSE NOTICE README.md
  fi
done
cp "$root/scripts/install.sh" "$root/scripts/install.ps1" "$out/"
chmod 755 "$out/install.sh"
cd "$out"
rm -f SHA256SUMS
if command -v sha256sum >/dev/null 2>&1; then sha256sum ./* >"$stage/sums"; else shasum -a 256 ./* >"$stage/sums"; fi
sed 's#  \./#  #' "$stage/sums" >SHA256SUMS
cat SHA256SUMS
