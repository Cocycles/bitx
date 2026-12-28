#!/bin/bash
# release-npm.sh: bitx's npm packages, built from HEAD and packed into dist/npm/. Publishes nothing unless
# --publish is given, and then only after an interactive confirmation.
#
#   scripts/release-npm.sh [--version V] [--targets "darwin-arm64 ..."] [--bins DIR]
#       build + pack (the default, a dry run): builds bitx for each target with cargo, stamps the version
#       into the package templates (npm/bitx, npm/bitx-<platform>), copies each binary into its platform
#       package and `npm pack`s them into dist/npm/ with SHA256SUMS. --build-only stops after building,
#       leaving dist/bin/<platform>/bitx[.exe] (a CI build job); --bins DIR skips building and takes
#       prebuilt binaries from such a DIR/<platform>/bitx[.exe] (the CI pack job).
#   scripts/release-npm.sh --publish [--npm-dry-run]
#       publishes the tarballs in dist/npm/: the five platform packages first, then @cocycles/bitx. Needs
#       all six, matching SHA256SUMS, `npm whoami`, and the version typed at the prompt (in CI, where
#       there's no terminal, BITX_PUBLISH_CONFIRM=<version> stands in for it; with 2FA, NPM_CONFIG_OTP=<code>
#       passes the one-time password, and a package already published is skipped, so a rerun finishes what an
#       expired code cut short; in GitHub Actions it publishes by npm trusted publishing, BITX_NPM_TAG=latest|next
#       choosing the dist-tag). --npm-dry-run: npm publish
#       --dry-run, nothing is sent.
#
# The version is the workspace's (Cargo.toml [workspace.package] version) unless --version is given; the
# templates carry 0.0.0-dev and are only stamped in the staging copies. Binaries are built from the commit
# (git archive HEAD), never from uncommitted changes in the working tree.
#
# What builds where: macOS builds darwin-arm64 and darwin-x64 (Apple's toolchain). A linux host builds its
# own arch (static, musl: needs musl-tools), a Windows host (Git Bash) win32-x64 (MSVC). Anything else
# needs cargo-zigbuild + zig on PATH, else it's skipped and reported: from a Mac without zig, linux-x64,
# linux-arm64 and win32-x64 need CI runners (.github/workflows/release-npm.yml).
set -euo pipefail
cd "$(dirname "$0")/.."
ROOT=$PWD
ALL_TARGETS="darwin-arm64 darwin-x64 linux-x64 linux-arm64 win32-x64"

VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
TARGETS=$ALL_TARGETS
BINS=
PUBLISH=
NPM_DRY=
BUILD_ONLY=
while [ $# -gt 0 ]; do
  case $1 in
    --version) VERSION=$2; shift 2 ;;
    --targets) TARGETS=$2; shift 2 ;;
    --bins) BINS=$(cd "$2" && pwd); shift 2 ;;
    --publish) PUBLISH=1; shift ;;
    --build-only) BUILD_ONLY=1; shift ;;
    --npm-dry-run) NPM_DRY=--dry-run; shift ;;
    -h|--help) sed -n '2,26p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "unknown argument: $1 (see --help)" >&2; exit 2 ;;
  esac
done
NAME=$(node -p 'require("./npm/bitx/package.json").name')
OUT=$ROOT/dist/npm

exe_name() { if [ "$1" = win32-x64 ]; then echo bitx.exe; else echo bitx; fi; }

# --- publish: a separate, explicit step ---------------------------------------------------------------
publish() {
  cd "$OUT" 2>/dev/null || { echo "no dist/npm: run scripts/release-npm.sh first" >&2; exit 1; }
  local scoped=${NAME#@}; scoped=${scoped/\//-}   # npm pack's tarball name: @cocycles/bitx -> cocycles-bitx
  local tarballs=() p t
  for p in $ALL_TARGETS; do tarballs+=("$scoped-$p-$VERSION.tgz"); done
  tarballs+=("$scoped-$VERSION.tgz")   # the launcher last: its optionalDependencies must resolve
  for t in "${tarballs[@]}"; do
    [ -f "$t" ] || { echo "missing $t: all six packages of $VERSION are needed (build every platform first)" >&2; exit 1; }
  done
  shasum -a 256 -c SHA256SUMS >/dev/null || { echo "SHA256SUMS doesn't match dist/npm: repack" >&2; exit 1; }
  local tag=latest
  # BITX_NPM_TAG: next instead (CI's trusted publishing can't move a tag after publishing)
  case ${BITX_NPM_TAG:-auto} in latest|next) tag=$BITX_NPM_TAG ;; esac
  echo "to publish: $NAME $VERSION (dist-tag $tag)"
  printf '  %s\n' "${tarballs[@]}"
  if [ -z "$NPM_DRY" ]; then
    # in GitHub Actions with id-token: write, npm publishes by trusted publishing: no login to check
    local who
    if [ -n "${ACTIONS_ID_TOKEN_REQUEST_URL:-}" ]; then
      who="GitHub Actions (trusted publishing)"
    else
      who=$(npm whoami 2>/dev/null) || { echo "not logged in to npm (npm login)" >&2; exit 1; }
    fi
    if [ "${BITX_PUBLISH_CONFIRM:-}" != "$VERSION" ]; then
      [ -r /dev/tty ] || { echo "no terminal to confirm on: set BITX_PUBLISH_CONFIRM=$VERSION" >&2; exit 1; }
      local ok; read -r -p "publish these to npm as $who? type the version ($VERSION) to confirm: " ok </dev/tty
      [ "$ok" = "$VERSION" ] || { echo "nothing published"; exit 1; }
    fi
  fi
  # resumable: a package already on npm at this version is skipped, so a run cut short (a one-time password that
  # ran out mid-way) finishes on the next one
  local names=() i
  for p in $ALL_TARGETS; do names+=("$NAME-$p"); done
  names+=("$NAME")
  for i in "${!tarballs[@]}"; do
    if [ -z "$NPM_DRY" ] && [ "$(npm view "${names[$i]}@$VERSION" version 2>/dev/null)" = "$VERSION" ]; then
      echo "already published: ${names[$i]}@$VERSION"
      continue
    fi
    npm publish $NPM_DRY --access public --tag "$tag" "./${tarballs[$i]}"
  done
}
if [ -n "$PUBLISH" ]; then publish; exit 0; fi

# --- build ----------------------------------------------------------------------------------------------
host_os() { case $(uname -s) in Darwin) echo darwin ;; Linux) echo linux ;; MINGW*|MSYS*|CYGWIN*) echo win32 ;; *) echo other ;; esac; }
host_arch() { case $(uname -m) in arm64|aarch64) echo arm64 ;; x86_64|amd64) echo x64 ;; *) echo other ;; esac; }
HOST="$(host_os)-$(host_arch)"

# the cargo command and target triple for platform $1 on this host, or nothing if it can't be built here
build_plan() {
  case $1 in
    darwin-arm64) [ "${HOST%-*}" = darwin ] && echo "cargo aarch64-apple-darwin" ;;
    darwin-x64) [ "${HOST%-*}" = darwin ] && echo "cargo x86_64-apple-darwin" ;;
    linux-x64|linux-arm64)
      local t=x86_64-unknown-linux-musl; [ "$1" = linux-arm64 ] && t=aarch64-unknown-linux-musl
      if [ "$HOST" = "$1" ]; then echo "cargo $t"
      elif command -v cargo-zigbuild >/dev/null; then echo "zigbuild $t"; fi ;;
    win32-x64)
      if [ "$HOST" = win32-x64 ]; then echo "cargo x86_64-pc-windows-msvc"
      elif command -v cargo-zigbuild >/dev/null; then echo "zigbuild x86_64-pc-windows-gnu"; fi ;;
  esac
  return 0
}

built=()
skipped=()
STAGE=$ROOT/target/npm-stage/$VERSION
rm -rf "$STAGE" && mkdir -p "$STAGE/bins"
if [ -n "$BINS" ]; then
  for p in $TARGETS; do
    if [ -f "$BINS/$p/$(exe_name "$p")" ]; then
      mkdir -p "$STAGE/bins/$p" && cp "$BINS/$p/$(exe_name "$p")" "$STAGE/bins/$p/"; built+=("$p")
    else skipped+=("$p (not in $BINS)"); fi
  done
else
  REV=$(git rev-parse --short HEAD)
  # the build's id (`bitx version --build`: <version>+<commit>): build.rs can't read it from the git archive copy,
  # which isn't a git checkout, so it's passed in (as the commit build.rs would take: 12 hex digits)
  BUILD_ID=$(git rev-parse --short=12 HEAD)
  SRC=$ROOT/target/release-src/$REV
  if [ ! -f "$SRC/Cargo.toml" ]; then
    rm -rf "$SRC" && mkdir -p "$SRC"
    git archive HEAD | tar -x -C "$SRC"
  fi
  # the workspace UI (`start --next`) is embedded in the binary: built once, for every target (it's platform-free)
  "$ROOT/scripts/build-ui.sh" "$SRC"
  for p in $TARGETS; do
    plan=$(build_plan "$p")
    [ -n "$plan" ] || { skipped+=("$p (needs a $p runner or cargo-zigbuild)"); continue; }
    tool=${plan%% *}; triple=${plan#* }
    rustup target add "$triple" >/dev/null 2>&1 || true
    cmd=(cargo build); [ "$tool" = zigbuild ] && cmd=(cargo zigbuild)
    echo "== $p: ${cmd[*]} --target $triple ($REV)"
    if ! (cd "$SRC" && BITX_BUILD_ID="$BUILD_ID" BITX_REQUIRE_UI=1 CARGO_TARGET_DIR="$ROOT/target/npm-build" "${cmd[@]}" --release --locked -p bit-cli --target "$triple"); then
      skipped+=("$p (build failed)"); continue
    fi
    src=$ROOT/target/npm-build/$triple/release/bit; [ "$p" = win32-x64 ] && src=$src.exe
    # a binary without its build id breaks CI's cache of Bit's runtime (keyed on it): fail, don't ship it. Checked
    # where the binary runs (the host's own platform; Rosetta runs darwin-x64 on an arm Mac too)
    if out=$("$src" version --build 2>/dev/null); then
      case $out in *"+$BUILD_ID") ;; *) echo "$p: \`bitx version --build\` printed '$out', not <version>+$BUILD_ID" >&2; exit 1 ;; esac
    fi
    mkdir -p "$STAGE/bins/$p" && cp "$src" "$STAGE/bins/$p/$(exe_name "$p")"
    built+=("$p")
  done
fi
[ ${#built[@]} -gt 0 ] || { echo "nothing built: ${skipped[*]}" >&2; exit 1; }
if [ -n "$BUILD_ONLY" ]; then
  mkdir -p "$ROOT/dist/bin" && cp -R "$STAGE/bins/." "$ROOT/dist/bin/"
  echo "built ${built[*]} -> dist/bin/"; [ ${#skipped[@]} -eq 0 ] || echo "skipped: ${skipped[*]}"
  exit 0
fi

# --- stamp + pack ---------------------------------------------------------------------------------------
# stamp(dir): the version into its package.json, and into the launcher's optionalDependencies on its
# platform packages (all five, always - npm skips the ones whose os/cpu don't match)
stamp() {
  node - "$1/package.json" "$VERSION" "$NAME" <<'EOF'
const fs = require('fs');
const [file, version, name] = process.argv.slice(2);
const pkg = JSON.parse(fs.readFileSync(file, 'utf8'));
if (pkg.scripts) throw new Error(`${file}: npm packages of bitx must not have scripts`);
pkg.version = version;
for (const dep of Object.keys(pkg.optionalDependencies || {})) {
  if (dep.startsWith(`${name}-`)) pkg.optionalDependencies[dep] = version;
}
fs.writeFileSync(file, JSON.stringify(pkg, null, 2) + '\n');
EOF
}

mkdir -p "$OUT" && rm -f "$OUT"/*.tgz "$OUT/SHA256SUMS"
for p in "${built[@]}"; do
  d=$STAGE/bitx-$p
  mkdir -p "$d/bin"
  cp "npm/bitx-$p/package.json" "npm/bitx-$p/README.md" LICENSE NOTICE "$d/"
  [ "$(node -p "require('$d/package.json').name")" = "$NAME-$p" ] || { echo "npm/bitx-$p: name must be $NAME-$p (bin/bitx.js resolves it so)" >&2; exit 1; }
  cp "$STAGE/bins/$p/$(exe_name "$p")" "$d/bin/" && chmod +x "$d/bin/$(exe_name "$p")"
  stamp "$d"
done
d=$STAGE/bitx
mkdir -p "$d/bin"
cp npm/bitx/package.json "$d/" && cp npm/bitx/bin/bitx.js "$d/bin/" && chmod +x "$d/bin/bitx.js"
cp README.md LICENSE NOTICE "$d/"   # the npm page is the repo's README; the Apache 2.0 text ships with every package
stamp "$d"
for d in "$STAGE"/bitx*/; do
  (cd "$d" && npm pack --ignore-scripts --silent --pack-destination "$OUT" >/dev/null)
done
# the packages carry the binary and nothing else: no source, no maps, no stray files from staging
for t in "$OUT"/*.tgz; do
  extra=$(tar -tzf "$t" | grep -vxE 'package/(package\.json|README\.md|LICENSE|NOTICE|bin/bitx(\.js|\.exe)?)' || true)
  [ -z "$extra" ] || { echo "$(basename "$t"): unexpected files in the package:" >&2; echo "$extra" >&2; exit 1; }
done
(cd "$OUT" && shasum -a 256 *.tgz > SHA256SUMS)

echo
echo "$NAME $VERSION -> dist/npm/"
echo "  built:   ${built[*]}"
[ ${#skipped[@]} -eq 0 ] || echo "  skipped: ${skipped[*]}"
(cd "$OUT" && ls -l *.tgz | awk '{ s = $5 >= 1048576 ? sprintf("%.1f MB", $5 / 1048576) : sprintf("%.1f KB", $5 / 1024); printf "  %-40s %10s\n", $NF, s }')
echo "nothing published. Publishing (all five platforms needed): scripts/release-npm.sh --publish --version $VERSION"
