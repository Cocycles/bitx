#!/usr/bin/env bash
# The differential verdict check: runs a corpus of API changes with a base bitx build and the current one and fails
# on any verdict the current one weakens - a component's bump, or a change the base judged breaking (review,
# feature) that the current build judges weaker - unless scripts/api-verdict-diff/allow.json explains it.
#
# The verdicts compared are what a tag bumps by: syntax's (after the soften passes), TypeScript's, the dependents'
# (`dependent_changes`, through `dependent_probes`/`import_probes`) and `api --diff --base`'s. Each build writes them
# as records when BITX_DEBUG_API_LOG names a directory (a debug hook with no user-facing behavior; a base that predates
# it gets it from scripts/api-verdict-diff/add-debug-hook.py, which only adds the records).
#
# The corpus:
#   - the e2e suites that tag, diff or judge APIs (SUITES below; api_verdict_corpus holds synthetic shapes for each
#     declaration-merging, inheritance and overload pattern) - run once per build, their assertions ignored (the
#     base fails the cases written for the new behavior; a case's records up to its failure still compare);
#   - a real release: zod v3.25.76 → its main (ZOD=<a zod clone>, skipped when not given), `api --diff --base` over
#     its packages, TypeScript linked in. (Its TypeScript pass - one worker over ~4-8k changes - runs out of memory in
#     both builds, even with a 16 GB heap: its verdicts compared are syntax's and what the probes leave.)
# TypeScript must be found (BITX_E2E_TYPESCRIPT, else $HOME/.bitx/runtime, else ~/.bitx/runtime): without it the
# TypeScript path doesn't run, and the check says so and fails unless ALLOW_NO_TYPESCRIPT=1.
#
# usage: scripts/api-verdict-diff.sh [options]
#   --base <rev>        the base revision (default: origin/main)
#   --base-bin <path>   a base binary already built with the debug records (skips building the base)
#   --new-bin <path>    the current binary (default: built from this tree into $CARGO_TARGET_DIR)
#   --suites "<a b>"    the e2e suites to run (default: SUITES)
#   --zod <dir>         a zod clone with the tag v3.25.76 (or ZOD=…)
#   --out <dir>         where the records and the report go (default: target/api-verdict-diff)
#   --jobs <n>          e2e test threads (default: 4)
# exits 1 on an unexplained weakening.
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
SUITES="api_bump_soundness api_diff_base api_diff_positions api_diff_typescript api_verdict_corpus ci_merge_api_bump impact_inferred impact_repo impact_repo_accuracy impact_repo_typescript tag_dependent_api"
BASE_REV=origin/main
BASE_BIN=""
NEW_BIN=""
OUT="$ROOT/target/api-verdict-diff"
JOBS=4
ZOD=${ZOD:-}
while [ $# -gt 0 ]; do
  case "$1" in
    --base) BASE_REV=$2; shift 2 ;;
    --base-bin) BASE_BIN=$2; shift 2 ;;
    --new-bin) NEW_BIN=$2; shift 2 ;;
    --suites) SUITES=$2; shift 2 ;;
    --zod) ZOD=$2; shift 2 ;;
    --out) OUT=$2; shift 2 ;;
    --jobs) JOBS=$2; shift 2 ;;
    -h|--help) sed -n '2,32p' "$0"; exit 0 ;;
    *) echo "unknown option $1" >&2; exit 2 ;;
  esac
done
mkdir -p "$OUT"
OUT=$(cd "$OUT" && pwd)

# TypeScript, as the e2e suites find it
ts_package() {
  if [ -n "${BITX_E2E_TYPESCRIPT:-}" ] && [ -f "$BITX_E2E_TYPESCRIPT/lib/typescript.js" ]; then echo "$BITX_E2E_TYPESCRIPT"; return; fi
  for home in "$HOME" "$(eval echo "~$(id -un)")"; do
    for v in 5 ""; do
      found=$(ls -d "$home"/.bitx/runtime/*/node_modules/.pnpm/typescript@$v*/node_modules/typescript 2>/dev/null | while read -r d; do [ -f "$d/lib/typescript.js" ] && echo "$d"; done | sort | tail -1)
      if [ -n "$found" ]; then echo "$found"; return; fi
    done
  done
}
TS=$(ts_package || true)
if [ -z "$TS" ]; then
  echo "*** SKIPPED: no TypeScript found (BITX_E2E_TYPESCRIPT, \$HOME/.bitx/runtime, ~/.bitx/runtime) - the TypeScript verdicts would not be compared ***" >&2
  [ "${ALLOW_NO_TYPESCRIPT:-}" = 1 ] || exit 1
else
  echo "TypeScript: $TS"
  export BITX_E2E_TYPESCRIPT=$TS
fi

# the base build: its source at BASE_REV, with the debug records added, in its own target directory
if [ -z "$BASE_BIN" ]; then
  src="$OUT/base-src"
  rm -rf "$src" && mkdir -p "$src"
  git -C "$ROOT" archive "$BASE_REV" | tar -x -C "$src"
  python3 "$ROOT/scripts/api-verdict-diff/add-debug-hook.py" "$src"
  (cd "$src" && CARGO_TARGET_DIR="${BASE_TARGET_DIR:-$ROOT/target/api-verdict-base}" cargo build --release -p bit-cli)
  BASE_BIN="${BASE_TARGET_DIR:-$ROOT/target/api-verdict-base}/release/bit"
fi
if [ -z "$NEW_BIN" ]; then
  (cd "$ROOT" && cargo build --release -p bit-cli)
  NEW_BIN="${CARGO_TARGET_DIR:-$ROOT/target}/release/bit"
fi
echo "base: $BASE_BIN"
echo "new:  $NEW_BIN"

# the e2e suite's test binary, built once (it runs whichever bitx BITX_E2E_BIN names): one binary, its cases named
# `<suite>::<case>` - a suite's cases are picked by their exact names (`impact_repo::` alone matches substrings)
(cd "$ROOT" && cargo test -p bitx-e2e --test e2e --no-run)
ALL_CASES=$(cd "$ROOT" && cargo test -q -p bitx-e2e --test e2e -- --list --format terse 2>/dev/null | sed -n 's/: test$//p')
suite_cases() { printf '%s\n' "$ALL_CASES" | grep "^$1::"; }

for side in base new; do
  bin=$([ $side = base ] && echo "$BASE_BIN" || echo "$NEW_BIN")
  rm -rf "$OUT/$side" && mkdir -p "$OUT/$side"
  for s in $SUITES; do
    echo "== $side: $s"
    (cd "$ROOT" && BITX_E2E_BIN="$bin" BITX_DEBUG_API_LOG="$OUT/$side/$s" cargo test -p bitx-e2e --test e2e -- --test-threads="$JOBS" --exact $(suite_cases "$s") > "$OUT/$side/$s.log" 2>&1) || echo "   ($s has failing cases with the $side build: $OUT/$side/$s.log)"
    grep -h "test result" "$OUT/$side/$s.log" | sed 's/^/   /' || true
    if grep -q "SKIPPED" "$OUT/$side/$s.log"; then echo "   *** $s skipped TypeScript cases ***"; fi
  done
  if [ -n "$ZOD" ]; then
    echo "== $side: zod v3.25.76 -> main"
    ws="$OUT/zod-$side"
    rm -rf "$ws" && cp -R "$ZOD" "$ws"
    # (a copied repository's index is stale: refreshed once, before bitx's own git commands read it)
    git -C "$ws" status > /dev/null
    rm -rf "$ws/.bit" "$ws/.bitmap" "$ws/workspace.jsonc"
    home="$OUT/home-$side" && rm -rf "$home" && mkdir -p "$home"
    if [ -n "$TS" ]; then mkdir -p "$ws/node_modules" && ln -sfn "$TS" "$ws/node_modules/typescript"; fi
    (cd "$ws" && HOME="$home" BITX_NO_KEYCHAIN=1 BITX_BIT_CLOUD=off "$bin" init --skip-interactive --default-scope oss.zod > "$OUT/$side/zod-init.log" 2>&1)
    (cd "$ws" && HOME="$home" BITX_NO_KEYCHAIN=1 BITX_BIT_CLOUD=off BITX_E2E_CASE=zod BITX_DEBUG_API_LOG="$OUT/$side/zod" "$bin" api --diff --base v3.25.76 --json > "$OUT/$side/zod.json" 2> "$OUT/$side/zod.err") || echo "   (zod failed with the $side build: $OUT/$side/zod.err)"
  fi
done

python3 "$ROOT/scripts/api-verdict-diff/compare.py" "$OUT/base" "$OUT/new" "$ROOT/scripts/api-verdict-diff/allow.json" --report "$OUT/report.json"
