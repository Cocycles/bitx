#!/bin/bash
# release.sh [version]: bitx's release artifacts, built from HEAD, in target/release-dist/<version>/ - one binary per platform,
# the npm packages (the launcher package + one per platform, picked by npm through optionalDependencies)
# packed as tarballs, and SHA256SUMS. Nothing is published: scripts/publish.sh does that, run by hand.
#
#   BITX_NPM_NAME   the npm package (default @cocycles/bitx; platform packages: <name>-<platform>)
#   BITX_TARGETS    space-separated platforms (default: all five)
#
# macOS builds both darwin targets with Apple's toolchain; linux (static, musl) and windows need
# cargo-zigbuild (cargo install cargo-zigbuild, plus zig). A platform that can't be built here is reported
# and left out.
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
VERSION=${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}
NAME=${BITX_NPM_NAME:-@cocycles/bitx}
OUT=$ROOT/target/release-dist/$VERSION
TARGETS=${BITX_TARGETS:-darwin-arm64 darwin-x64 linux-x64 linux-arm64 win32-x64}
rm -rf "$OUT" && mkdir -p "$OUT/bin" "$OUT/npm"
# built from the commit (HEAD), never from uncommitted changes in the working tree
REV=$(git rev-parse --short HEAD)
SRC=$ROOT/target/release-src/$REV
if [ ! -f "$SRC/Cargo.toml" ]; then
  rm -rf "$SRC" && mkdir -p "$SRC"
  git archive HEAD | tar -x -C "$SRC"
fi
# the workspace UI (`start --next`), embedded in every target's binary
"$ROOT/scripts/build-ui.sh" "$SRC"

triple() {
  case $1 in
    darwin-arm64) echo aarch64-apple-darwin ;;
    darwin-x64) echo x86_64-apple-darwin ;;
    linux-x64) echo x86_64-unknown-linux-musl ;;
    linux-arm64) echo aarch64-unknown-linux-musl ;;
    win32-x64) echo x86_64-pc-windows-gnu ;;
  esac
}
npm_os() { echo "${1%%-*}"; }
npm_cpu() { echo "${1##*-}"; }

built=()
skipped=()
for p in $TARGETS; do
  t=$(triple "$p")
  exe=bit; [ "$p" = win32-x64 ] && exe=bit.exe
  case $p in
    darwin-*)
      [ "$(uname)" = Darwin ] || { skipped+=("$p (needs macOS)"); continue; }
      rustup target add "$t" >/dev/null 2>&1 || true
      build=(cargo build --release --locked -p bit-cli --target "$t") ;;
    *)
      command -v cargo-zigbuild >/dev/null || { skipped+=("$p (needs cargo-zigbuild and zig)"); continue; }
      rustup target add "$t" >/dev/null 2>&1 || true
      build=(cargo zigbuild --release --locked -p bit-cli --target "$t") ;;
  esac
  echo "== $p ($t)"
  if ! (cd "$SRC" && BITX_REQUIRE_UI=1 CARGO_TARGET_DIR="$ROOT/target/dist-build" "${build[@]}" 2>&1 | tail -3); then
    skipped+=("$p (build failed)"); continue
  fi
  src=$ROOT/target/dist-build/$t/release/$exe
  [ -f "$src" ] || { skipped+=("$p (no binary)"); continue; }
  bin_name=bitx; [ "$p" = win32-x64 ] && bin_name=bitx.exe
  cp "$src" "$OUT/bin/bitx-$VERSION-$p${exe#bit}"
  # the platform package: just the binary, for its os/cpu
  pdir=$OUT/npm/$p
  mkdir -p "$pdir/bin"
  cp "$src" "$pdir/bin/$bin_name"
  chmod +x "$pdir/bin/$bin_name"
  cat > "$pdir/package.json" <<EOF
{
  "name": "$NAME-$p",
  "version": "$VERSION",
  "description": "bitx binary for $p",
  "license": "Apache-2.0",
  "os": ["$(npm_os "$p")"],
  "cpu": ["$(npm_cpu "$p")"],
  "files": ["bin"],
  "preferUnplugged": true
}
EOF
  built+=("$p")
done

[ ${#built[@]} -gt 0 ] || { echo "nothing built: ${skipped[*]}"; exit 1; }

# the launcher package: its optionalDependencies are the platforms built here
mdir=$OUT/npm/bitx
mkdir -p "$mdir/bin"
cp npm/bitx/bin/bitx.js "$mdir/bin/bitx.js"
chmod +x "$mdir/bin/bitx.js"
[ -f README.md ] && cp README.md "$mdir/README.md"
cp LICENSE NOTICE "$mdir/"
optional=$(for p in "${built[@]}"; do printf '    "%s-%s": "%s",\n' "$NAME" "$p" "$VERSION"; done | sed '$ s/,$//')
cat > "$mdir/package.json" <<EOF
{
  "name": "$NAME",
  "version": "$VERSION",
  "description": "bitx: Bit's CLI, native - one binary",
  "license": "Apache-2.0",
  "bin": { "bitx": "bin/bitx.js" },
  "files": ["bin", "README.md", "LICENSE", "NOTICE"],
  "engines": { "node": ">=18" },
  "optionalDependencies": {
$optional
  }
}
EOF

# tarballs (npm pack: exactly what publish would upload) and checksums
for d in "$OUT"/npm/*/; do (cd "$d" && npm pack --silent --pack-destination "$OUT" >/dev/null); done
(cd "$OUT" && shasum -a 256 bin/* *.tgz > SHA256SUMS)

echo
echo "bitx $VERSION ($REV) → $OUT"
echo "  built:   ${built[*]}"
[ ${#skipped[@]} -eq 0 ] || echo "  skipped: ${skipped[*]}"
ls -1 "$OUT"/*.tgz | sed 's|.*/|  |'
echo "nothing published: scripts/publish.sh $VERSION publishes these (npm login first)"
