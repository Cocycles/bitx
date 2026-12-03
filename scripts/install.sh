#!/bin/sh
# bitx installer for macOS and Linux (x64, arm64; the Linux binaries are static, so glibc and musl/Alpine both work).
#
#   curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh
#   curl -fsSL https://github.com/Cocycles/bitx/releases/latest/download/install.sh | sh -s -- --version 0.1.0
#
# Downloads the release archive for this OS and arch, checks it against the release's SHA256SUMS, and puts the
# `bitx` binary in ~/.bitx/bin (atomically: a running bitx keeps working). Running it again upgrades in place. It
# changes nothing else: no rc file is edited unless --modify-path is given, no prompts, no telemetry, and an npm
# install of bitx is left alone.
#
# Flags (each has an environment variable, for `curl ... | sh`):
#   --version V     a release, e.g. 0.1.0 (BITX_VERSION; default: the latest release)
#   --dir DIR       where the binary goes (BITX_INSTALL_DIR; default: ~/.bitx/bin)
#   --modify-path   add DIR to PATH in the shell's rc file (BITX_MODIFY_PATH=1)
#   --quiet         print errors and warnings only (BITX_QUIET=1)
# BITX_RELEASES_URL points at a mirror of https://github.com/Cocycles/bitx/releases (same layout; without GitHub's
# releases/latest redirect, the mirror's releases/latest is a file holding the version, as on https://get.bit.dev).
set -eu

RELEASES_URL=${BITX_RELEASES_URL:-https://github.com/Cocycles/bitx/releases}
VERSION=${BITX_VERSION:-}
INSTALL_DIR=${BITX_INSTALL_DIR:-}
MODIFY_PATH=${BITX_MODIFY_PATH:-}
QUIET=${BITX_QUIET:-}
TMP=

say() { [ -n "$QUIET" ] || printf '%s\n' "$*"; }
warn() { printf 'warning: %s\n' "$*" >&2; }
die() { printf 'error: %s\n' "$*" >&2; exit 1; }

usage() {
  cat <<'EOF'
install.sh: installs bitx into ~/.bitx/bin (a second run upgrades it)
  --version V     a release, e.g. 0.1.0 (BITX_VERSION; default: the latest release)
  --dir DIR       where the binary goes (BITX_INSTALL_DIR; default: ~/.bitx/bin)
  --modify-path   add DIR to PATH in the shell's rc file (BITX_MODIFY_PATH=1)
  --quiet         print errors and warnings only (BITX_QUIET=1)
EOF
}

while [ $# -gt 0 ]; do
  case $1 in
    --version) [ $# -ge 2 ] || die "--version needs a value"; VERSION=$2; shift 2 ;;
    --version=*) VERSION=${1#*=}; shift ;;
    --dir) [ $# -ge 2 ] || die "--dir needs a value"; INSTALL_DIR=$2; shift 2 ;;
    --dir=*) INSTALL_DIR=${1#*=}; shift ;;
    --modify-path) MODIFY_PATH=1; shift ;;
    --quiet|-q) QUIET=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) die "unknown argument: $1 (flags: --version V, --dir DIR, --modify-path, --quiet)" ;;
  esac
done
[ "$MODIFY_PATH" = 0 ] && MODIFY_PATH=
[ "$QUIET" = 0 ] && QUIET=
VERSION=${VERSION#v}

cleanup() { if [ -n "$TMP" ]; then rm -rf "$TMP"; fi; }
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# --- platform ---------------------------------------------------------------------------------------------------
os=$(uname -s)
arch=$(uname -m)
case $os in
  Darwin)
    # a shell under Rosetta reports x86_64 on Apple silicon: the native build is the right one
    if [ "$arch" = x86_64 ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then arch=arm64; fi
    case $arch in
      arm64|aarch64) target=aarch64-apple-darwin ;;
      x86_64|amd64) target=x86_64-apple-darwin ;;
      *) die "bitx has no build for macOS on $arch (builds: arm64, x86_64)" ;;
    esac ;;
  Linux)
    case $arch in
      x86_64|amd64) target=x86_64-unknown-linux-musl ;;
      aarch64|arm64) target=aarch64-unknown-linux-musl ;;
      *) die "bitx has no build for Linux on $arch (builds: x86_64, aarch64)" ;;
    esac ;;
  MINGW*|MSYS*|CYGWIN*|Windows_NT)
    die "on Windows, use PowerShell: irm https://github.com/Cocycles/bitx/releases/latest/download/install.ps1 | iex" ;;
  *) die "bitx has no build for $os (builds: macOS and Linux here, Windows through install.ps1)" ;;
esac

# --- tools ------------------------------------------------------------------------------------------------------
if command -v curl >/dev/null 2>&1; then
  fetch() { curl -fsSL --proto '=https,http,file' --retry 3 -o "$2" "$1"; }
  # the URL a redirect lands on (GitHub's releases/latest → releases/tag/v<version>)
  final_url() { curl -fsSL --retry 3 -o /dev/null -w '%{url_effective}' "$1"; }
  # a small text file, to stdout (a mirror's releases/latest: the version)
  fetch_text() { curl -fsSL --proto '=https,http,file' --retry 3 "$1"; }
elif command -v wget >/dev/null 2>&1; then
  fetch() { wget -q -O "$2" "$1"; }
  final_url() { wget -S --spider -q "$1" 2>&1 | tr -d '\r' | awk 'tolower($1) == "location:" { l = $2 } END { print l }'; }
  fetch_text() { wget -q -O - "$1"; }
else
  die "curl or wget is needed to download bitx"
fi
if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | awk '{ print $1 }'; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | awk '{ print $1 }'; }
else
  die "sha256sum or shasum is needed to verify the download (nothing installed)"
fi
command -v tar >/dev/null 2>&1 || die "tar is needed to unpack bitx"

# --- version ----------------------------------------------------------------------------------------------------
if [ -z "$VERSION" ]; then
  landed=$(final_url "$RELEASES_URL/latest" || true)
  case $landed in
    */tag/*) VERSION=${landed##*/tag/}; VERSION=${VERSION#v} ;;
    # no redirect: a mirror (get.bit.dev), whose releases/latest is a file holding the version
    *) VERSION=$(fetch_text "$RELEASES_URL/latest" 2>/dev/null | head -n 1 | tr -d ' \t\r') || VERSION= ;;
  esac
  case $VERSION in
    [0-9]*.[0-9]*) ;;
    *) die "couldn't find the latest bitx release at $RELEASES_URL/latest (pre-releases are never \"latest\"): pass --version; versions: $RELEASES_URL" ;;
  esac
fi
case $VERSION in
  *[!A-Za-z0-9.+-]*|'') die "not a version: $VERSION" ;;
esac

if [ -z "$INSTALL_DIR" ]; then
  [ -n "${HOME:-}" ] || die "HOME isn't set: pass --dir"
  INSTALL_DIR=$HOME/.bitx/bin
fi
case $INSTALL_DIR in
  "~"/*) INSTALL_DIR=$HOME/${INSTALL_DIR#"~/"} ;;
esac

# --- download and verify ----------------------------------------------------------------------------------------
archive=bitx-$VERSION-$target.tar.gz
base=$RELEASES_URL/download/v$VERSION
TMP=$(mktemp -d "${TMPDIR:-/tmp}/bitx-install.XXXXXX")

say "installing bitx $VERSION ($target) into $INSTALL_DIR"
fetch "$base/SHA256SUMS" "$TMP/SHA256SUMS" || die "couldn't download $base/SHA256SUMS (is $VERSION a bitx release? $RELEASES_URL)"
expected=$(awk -v f="$archive" '{ n = $2; sub(/^\*/, "", n) } n == f { print $1; exit }' "$TMP/SHA256SUMS")
[ -n "$expected" ] || die "release $VERSION has no $archive (builds for this platform start with the release that ships install.sh)"
fetch "$base/$archive" "$TMP/$archive" || die "couldn't download $base/$archive"
actual=$(sha256 "$TMP/$archive")
if [ "$actual" != "$expected" ]; then
  die "checksum mismatch for $archive: expected $expected, got $actual (nothing installed)"
fi

mkdir "$TMP/x"
tar -xzf "$TMP/$archive" -C "$TMP/x" || die "couldn't unpack $archive"
[ -f "$TMP/x/bitx" ] || die "$archive has no bitx binary"
chmod 755 "$TMP/x/bitx"
"$TMP/x/bitx" --version >/dev/null 2>&1 || die "the downloaded bitx doesn't run on this machine ($os $arch)"

# --- install (atomic: a rename within the directory) ------------------------------------------------------------
mkdir -p "$INSTALL_DIR" || die "couldn't create $INSTALL_DIR"
previous=
if [ -x "$INSTALL_DIR/bitx" ]; then previous=$("$INSTALL_DIR/bitx" --version 2>/dev/null || true); fi
# the release installed before (the marker this script writes), to tell a reinstall from an upgrade
previous_release=
if [ -f "$INSTALL_DIR/.bitx-install" ]; then previous_release=$(sed -n 's/^version=//p' "$INSTALL_DIR/.bitx-install" | head -n 1); fi
staged=$INSTALL_DIR/.bitx.tmp.$$
cp "$TMP/x/bitx" "$staged" || die "couldn't write to $INSTALL_DIR"
chmod 755 "$staged"
mv -f "$staged" "$INSTALL_DIR/bitx" || { rm -f "$staged"; die "couldn't replace $INSTALL_DIR/bitx"; }
# the install method, for `bitx version --verbose` (how to upgrade this copy)
printf 'method=installer\nversion=%s\ntarget=%s\nsource=%s\n' "$VERSION" "$target" "$RELEASES_URL" >"$INSTALL_DIR/.bitx-install"

now=$("$INSTALL_DIR/bitx" --version 2>/dev/null)
if [ -n "$previous" ] && [ "$previous_release" = "$VERSION" ] && [ "$previous" = "$now" ]; then
  say "already up to date: $now"
elif [ -n "$previous" ]; then
  say "upgraded: $previous -> $now"
else
  say "installed: $now"
fi

# --- PATH -------------------------------------------------------------------------------------------------------
set -f   # (PATH is split on :, its entries never globbed)
# the first bitx on PATH, as the shell would find it
first_on_path() {
  _old_ifs=$IFS; IFS=:
  for _d in $PATH; do
    if [ -n "$_d" ] && [ -f "$_d/bitx" ] && [ -x "$_d/bitx" ]; then IFS=$_old_ifs; printf '%s\n' "$_d/bitx"; return 0; fi
  done
  IFS=$_old_ifs
  return 1
}
# an npm install's `bitx`: a link (or shim) into node_modules/@cocycles/bitx
is_npm_bitx() {
  _t=$1
  if [ -L "$_t" ]; then _t=$(readlink "$_t" 2>/dev/null || true); fi
  case $_t in
    *node_modules/@cocycles/bitx/*) return 0 ;;
  esac
  # (a script shim only: a native binary may carry the string)
  [ "$(dd if="$1" bs=2 count=1 2>/dev/null)" = '#!' ] && grep -q 'node_modules/@cocycles/bitx/' "$1" 2>/dev/null
}

on_path=
case ":$PATH:" in
  *":$INSTALL_DIR:"*|*":$INSTALL_DIR/:"*) on_path=1 ;;
esac

# a shell's rc file, for the PATH line
shell_name=$(basename "${SHELL:-sh}")
case $shell_name in
  zsh) rc=${ZDOTDIR:-$HOME}/.zshrc; line="export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
  bash)
    if [ "$os" = Darwin ]; then rc=$HOME/.bash_profile; else rc=$HOME/.bashrc; fi
    line="export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
  fish) rc=${XDG_CONFIG_HOME:-$HOME/.config}/fish/config.fish; line="fish_add_path \"$INSTALL_DIR\"" ;;
  *) rc=$HOME/.profile; line="export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac

if [ -z "$on_path" ]; then
  if [ -n "$MODIFY_PATH" ]; then
    if [ -f "$rc" ] && grep -qF "$line" "$rc"; then
      say "$rc already adds $INSTALL_DIR to PATH: open a new shell to use bitx"
    else
      mkdir -p "$(dirname "$rc")"
      printf '\n# bitx\n%s\n' "$line" >>"$rc"
      say "added $INSTALL_DIR to PATH in $rc: open a new shell to use bitx"
    fi
  else
    # (always printed, even with --quiet: without it the install isn't usable)
    printf 'to use bitx, add it to PATH (in %s): %s\n' "$rc" "$line"
  fi
fi

# an npm install of bitx is left as it is; say which one a shell runs
if first=$(first_on_path); then
  if [ "$first" != "$INSTALL_DIR/bitx" ] && is_npm_bitx "$first"; then
    warn "bitx from npm ($first) comes first on PATH and runs instead of $INSTALL_DIR/bitx; remove it with \`npm uninstall -g @cocycles/bitx\`, or put $INSTALL_DIR before it in PATH"
  elif [ "$first" = "$INSTALL_DIR/bitx" ]; then
    _old_ifs=$IFS; IFS=:
    for _d in $PATH; do
      if [ -n "$_d" ] && [ "$_d/bitx" != "$INSTALL_DIR/bitx" ] && [ -x "$_d/bitx" ] && is_npm_bitx "$_d/bitx"; then
        warn "bitx from npm is installed too ($_d/bitx); $INSTALL_DIR/bitx comes first on PATH and is the one that runs"
        break
      fi
    done
    IFS=$_old_ifs
  fi
fi
