#!/usr/bin/env bash
# Builds bitx's workspace UI (ui/workspace-ui -> dist/), which bit-core's build.rs embeds for `bitx start --next`.
#   scripts/build-ui.sh [ROOT] [--check-types]
# ROOT: the source tree to build in (default: this repo; the release scripts pass their `git archive` copy, which
# has no dist - it's gitignored). Builds that ship set BITX_REQUIRE_UI=1 so a binary without the app fails to build.
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
CHECK=
for a in "$@"; do
  case $a in
    --check-types) CHECK=1 ;;
    *) ROOT=$(cd "$a" && pwd) ;;
  esac
done
APP=$ROOT/ui/workspace-ui
command -v npm >/dev/null || { echo "build-ui: needs Node.js (npm) to build $APP" >&2; exit 1; }
cd "$APP"
echo "== workspace UI: npm ci ($APP)"
npm ci --ignore-scripts --no-audit --no-fund --loglevel=error
# esbuild's binary comes from its platform package (an optional dependency), not an install script
[ -n "$CHECK" ] && npm run --silent check-types
npm run --silent build
[ -f dist/index.html ] || { echo "build-ui: no dist/index.html after the build" >&2; exit 1; }
echo "== workspace UI: built ($(du -sk dist | cut -f1) KB)"
