#!/bin/bash
# test-setup.sh [home-dir]: prepare a dedicated HOME for the end-to-end suite (crates/bitx-e2e).
#
# Each e2e case runs with its own private HOME, and links Bit's runtime and bitx's package store from the HOME the
# test process runs with (~/.bitx/runtime, ~/.bitx/store), so no case downloads Bit. This script makes such a HOME:
# it installs Bit's runtime, the core templates and the default preview into it with the built bitx, the same way
# CI warms its runners (.github/workflows/ci.yml, "warm Bit's runtime and the core templates"), then writes
# <home-dir>/env.sh with the variables to export, and prints them.
#
#   home-dir       where to make it (default: <target>/e2e-home). Not under /tmp: a cleaned /tmp means
#                  downloading the runtime again.
#   BITX_E2E_BIN   the bitx binary to install with, and to test (default: <target>/release/bit, built if missing)
#   CARGO_TARGET_DIR  cargo's target directory (default: target)
#
# Needs Node.js on PATH and network access (npm's registry and bit.cloud's): the first run downloads about 1 GB.
# Running it again on the same home-dir is quick, and refreshes what's missing.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
TARGET=${CARGO_TARGET_DIR:-$ROOT/target}
case $TARGET in /*|[A-Za-z]:*) ;; *) TARGET=$ROOT/$TARGET ;; esac
EXE=; case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) EXE=.exe ;; esac

H=${1:-$TARGET/e2e-home}
mkdir -p "$H"
H=$(cd "$H" && pwd)
case $H in
  /tmp|/tmp/*|/private/tmp|/private/tmp/*|/var/tmp|/var/tmp/*)
    echo "test-setup: $H is under a temp directory, which gets cleaned: pick a directory elsewhere (default: target/e2e-home)" >&2
    exit 1 ;;
esac

command -v node >/dev/null 2>&1 || { echo "test-setup: Node.js is needed on PATH (22 recommended)" >&2; exit 1; }

BIN=${BITX_E2E_BIN:-$TARGET/release/bit$EXE}
if [ ! -x "$BIN" ]; then
  if [ -n "${BITX_E2E_BIN:-}" ]; then echo "test-setup: BITX_E2E_BIN=$BIN isn't an executable" >&2; exit 1; fi
  echo "test-setup: building bitx (cargo build --release -p bit-cli)"
  (cd "$ROOT" && CARGO_TARGET_DIR=$TARGET cargo build --release -p bit-cli)
fi
BIN=$(cd "$(dirname "$BIN")" && pwd)/$(basename "$BIN")

# cargo and rustup find themselves under HOME unless told otherwise: the real ones, for the suite run with HOME=$H
# (the cases build Cargo crates)
REAL_CARGO_HOME=${CARGO_HOME:-$HOME/.cargo}
REAL_RUSTUP_HOME=${RUSTUP_HOME:-$HOME/.rustup}

echo "test-setup: installing Bit's runtime into $H/.bitx with $BIN ($("$BIN" --version 2>/dev/null || echo '?'))"
W=$H/warm
# bitx run as if $H were the user's home, as CI runs it (CI=1, the runtime installed in the foreground: never
# BITX_RUNTIME=lazy), reaching bit.cloud (the templates are only on its registry), never the OS credential store
in_home() {
  env -u BITX_RUNTIME HOME="$H" USERPROFILE="$H" LOCALAPPDATA="$H/AppData/Local" CI=1 BITX_BIT_CLOUD=on BITX_NO_KEYCHAIN=1 \
    CARGO_HOME="$REAL_CARGO_HOME" RUSTUP_HOME="$REAL_RUSTUP_HOME" "$BIN" "$@"
}
# a fresh workspace each try: a registry that didn't answer once isn't a reason to give up
warm() {
  rm -rf "$W" && mkdir -p "$W" && cd "$W" &&
    in_home init --bitmap --default-scope warm.up &&
    in_home create react ui/button --env teambit.react/react &&
    in_home create module lib/util &&
    in_home install
}
for try in 1 2 3; do
  if warm; then break; fi
  if [ "$try" = 3 ]; then echo "test-setup: installing Bit's runtime failed 3 times (see $H/.bitx/logs/bitx.log)" >&2; exit 1; fi
  echo "test-setup: installing Bit's runtime failed (try $try of 3), trying again"
  sleep $((try * 10))
done
# a build warms the preview's runtime; whether this workspace builds isn't the suite's concern
in_home build --skip-tests >/dev/null 2>&1 || true
cd "$ROOT"
rm -rf "$W"

if [ -z "$(ls -A "$H/.bitx/runtime" 2>/dev/null)" ]; then
  echo "test-setup: $H/.bitx/runtime is empty after the install (see $H/.bitx/logs/bitx.log)" >&2
  exit 1
fi

cat >"$H/env.sh" <<EOF
# bitx e2e environment (written by scripts/test-setup.sh). Source it in a subshell: it sets HOME.
export CARGO_HOME="$REAL_CARGO_HOME"
export RUSTUP_HOME="$REAL_RUSTUP_HOME"
export BITX_E2E_BIN="$BIN"
export BITX_BIT_CLOUD=off
export BITX_NO_KEYCHAIN=1
export HOME="$H"
EOF

echo
echo "test-setup: ready. Bit's runtime in $H/.bitx/runtime:"
ls "$H/.bitx/runtime" | sed 's/^/  /'
echo
echo "Export these (or: source $H/env.sh), in a subshell since they set HOME:"
echo
sed -n 's/^export /  export /p' "$H/env.sh"
echo
echo "Then, from $ROOT:"
echo "  cargo test --release -p bitx-e2e --test e2e fork_legacy::   # one test file"
echo "  ./scripts/e2e.sh fork templates                       # files whose names contain these"
