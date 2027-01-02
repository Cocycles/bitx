#!/bin/bash
# e2e.sh [filter…]: the end-to-end suite with its test files run in parallel, not one after another.
#
# `cargo test` runs the suite's ~240 test binaries one at a time (only a file's own tests run in parallel), so
# its wall time is the sum of every file's slowest stretch - an hour, most cores idle. Here each file is a job:
# JOBS files at once, slowest first (from the last run's timings), each with THREADS tests in parallel - the
# long single-test files start right away instead of trailing at the end.
#
#   BITX_E2E_BIN   the bitx binary under test (required, as for cargo test)
#   JOBS           files at once (default: half the cores)
#   THREADS        tests at once within a file (default 4)
#   SHARD          `i/n`: this job's share of the files, balanced by the last timings (CI splits the suite
#                  over n jobs per platform: each gets about 1/n of the time)
#   E2E_PACK       a directory: build the test binaries, copy them there with a list (bins.txt), and stop - CI's build
#                  job hands them to its shards
#   E2E_BINS       such a list: run its binaries instead of building (a shard of CI's)
#   BITX_E2E_REGISTRY_CACHE  the registry proxy's cache directory (default: a fresh one per run, removed after it)
#   BITX_E2E_REGISTRY_PROXY  `off`: the cases reach bit.cloud's and npm's registries directly
#   filter…        only the test files whose names contain one of these (`ci install_`)
#
# Each file's output goes to target/e2e-logs/<file>.log; timings to target/e2e-timings.tsv (the next run's
# order). Exits non-zero when any test failed, listing them.
set -uo pipefail
cd "$(dirname "$0")/.."
: "${BITX_E2E_BIN:?set BITX_E2E_BIN to the bitx binary under test}"
CORES=$(getconf _NPROCESSORS_ONLN 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 8)
JOBS=${JOBS:-$(( CORES / 2 > 1 ? CORES / 2 : 2 ))}
THREADS=${THREADS:-4}
TARGET=${CARGO_TARGET_DIR:-target}
LOGS=$TARGET/e2e-logs
TIMINGS=$TARGET/e2e-timings.tsv
# the last local run's timings, else the ones committed with the suite (CI: a fresh checkout has no target)
[ -f "$TIMINGS" ] || TIMINGS_IN=scripts/e2e-timings.tsv
TIMINGS_IN=${TIMINGS_IN:-$TIMINGS}
# and this platform's own, over those, when committed: Windows runs some files 50 times longer than Linux
# (build_task_cache: 41 s there, ~2,200 s on Windows), so its shards dealt out by Linux's seconds put ~7,000 s in one
# - past the 2-hour job limit - and under an hour in others
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) PLATFORM=windows ;; Darwin) PLATFORM=macos ;; *) PLATFORM=linux ;; esac
TIMINGS_PLATFORM=
[ "$TIMINGS_IN" = scripts/e2e-timings.tsv ] && [ -f "scripts/e2e-timings-$PLATFORM.tsv" ] && TIMINGS_PLATFORM=scripts/e2e-timings-$PLATFORM.tsv
# a Python that runs: python3, else python (Windows has a `python3` that only opens the Microsoft Store)
PY=
for c in python3 python; do
  if command -v "$c" >/dev/null 2>&1 && "$c" -c 'import sys' >/dev/null 2>&1; then PY=$c; break; fi
done
[ -n "$PY" ] || { echo "e2e.sh needs Python 3 (python3 or python)" >&2; exit 1; }
mkdir -p "$LOGS"
rm -f "$LOGS"/*.log "$LOGS"/*.time

# the test binaries, built once: "<file name> <executable>" - or a packed list's, built elsewhere
LIST=$(mktemp)
if [ -n "${E2E_BINS:-}" ]; then
  # (Git Bash: `pwd -W`'s D:/a/… - Python, which lists the binaries' tests, can't run a /d/a/… path)
  dir=$(cd "$(dirname "$E2E_BINS")" && { pwd -W 2>/dev/null || pwd; })
  while read -r name rel; do [ -n "$name" ] && echo "$name $dir/$rel"; done <"$E2E_BINS" >"$LIST"
else
# the e2e crates: bitx-e2e (the suite's one binary) and each area's own, crates/e2e/<area> = bitx-e2e-<area> (not
# crates/e2e/support, the harness they share: no tests)
PACKAGES=(-p bitx-e2e)
for d in crates/e2e/*/; do
  area=$(basename "$d")
  [ "$area" != support ] && [ -f "$d/Cargo.toml" ] && PACKAGES+=(-p "bitx-e2e-$area")
done
# (cargo's progress and errors to stderr, as they come: a build that fails says why)
cargo test --release "${PACKAGES[@]}" --no-run --message-format=json \
  | "$PY" -c '
import json, sys
for line in sys.stdin:
    try: m = json.loads(line)
    except ValueError: continue
    if m.get("reason") == "compiler-artifact" and m.get("executable") and "test" in m.get("target", {}).get("kind", []):
        # (forward slashes: xargs reads a backslash as an escape, and Windows takes either)
        print(m["target"]["name"], m["executable"].replace("\\", "/"))
' | tr -d '\r' >"$LIST"
fi
if [ ! -s "$LIST" ]; then
  echo "no test binaries built (cargo test --release ${PACKAGES[*]:-} --no-run)" >&2
  exit 1
fi
# E2E_PACK: the binaries and their list, for running elsewhere
if [ -n "${E2E_PACK:-}" ]; then
  mkdir -p "$E2E_PACK/bins"
  : >"$E2E_PACK/bins.txt"
  while read -r name exe; do
    ext=; case $exe in *.exe) ext=.exe ;; esac
    cp "$exe" "$E2E_PACK/bins/$name$ext"
    echo "$name bins/$name$ext" >>"$E2E_PACK/bins.txt"
  done <"$LIST"
  echo "packed $(wc -l <"$E2E_PACK/bins.txt" | tr -d ' ') test binaries into $E2E_PACK"
  exit 0
fi
# the suite is one binary (tests/main.rs) whose tests are named `<area>::<case>`: each area - a tests/<area>.rs - is
# still a job of its own, run as `<binary> --exact <its cases…>` (a plain `<area>::` filter matches substrings:
# `clone::` would run fresh_clone's too). AREAS/<area>.tests holds an area's case names; a binary whose tests have
# no area stays one job, run whole
AREAS=$TARGET/e2e-areas
rm -rf "$AREAS" && mkdir -p "$AREAS"
"$PY" - "$LIST" "$AREAS" <<'PY' | tr -d '\r' >"$LIST.a"
import os, subprocess, sys
for line in open(sys.argv[1]).read().splitlines():
    if not line.strip():
        continue
    name, exe = line.split(" ", 1)
    out = subprocess.run([exe, "--list", "--format", "terse"], capture_output=True, text=True, check=True).stdout
    cases = [l[: -len(": test")] for l in out.splitlines() if l.endswith(": test")]
    areas = {}
    for case in cases:
        if "::" in case:
            areas.setdefault(case.split("::", 1)[0], []).append(case)
    if not areas:
        print(name, exe)
        continue
    for area, names in sorted(areas.items()):
        # (\n even on Windows: a \r would end up in a case's name)
        with open(os.path.join(sys.argv[2], area + ".tests"), "w", newline="\n") as f:
            f.write("\n".join(names) + "\n")
        print(area, exe)
PY
mv "$LIST.a" "$LIST"
if [ $# -gt 0 ]; then
  grep -E "^\S*($(IFS='|'; echo "$*"))\S* " "$LIST" >"$LIST.f" || true
  mv "$LIST.f" "$LIST"
fi

# slowest first: the last run's seconds per file (unknown files first - they may be slow); with SHARD, this job's
# share - the files dealt out slowest first, each to the shard with the least time so far
ORDERED=$(mktemp)
# (Python on Windows ends its lines with \r\n: stripped, or each executable's path ends with a \r)
"$PY" - "$LIST" "$TIMINGS_IN" "${SHARD:-}" "$TIMINGS_PLATFORM" <<'PY' | tr -d '\r' >"$ORDERED"
import sys, os
binaries = [l.split(" ", 1) for l in open(sys.argv[1]).read().splitlines() if l.strip()]
times = {}
# (the platform's own seconds over the shared ones; a file it has none for yet keeps the shared one)
for path in sys.argv[2], sys.argv[4]:
    if path and os.path.exists(path):
        for l in open(path):
            n, t = l.rstrip("\n").split("\t")
            times[n] = float(t)
ordered = sorted(binaries, key=lambda b: (-times.get(b[0], 1e9), b[0]))
if sys.argv[3]:
    i, n = (int(x) for x in sys.argv[3].split("/"))
    load = [0.0] * n
    mine = []
    for b in ordered:
        k = min(range(n), key=lambda j: (load[j], j))
        load[k] += times.get(b[0], 60.0)
        if k == i - 1:
            mine.append(b)
    ordered = mine
for name, exe in ordered:
    print(name, exe)
PY

# the registries' answers, shared by every case of this run (crates/e2e/support/src/registry_proxy.rs): each URL of bit.cloud's
# and npm's registries is fetched once per run - a CI shard's, once per shard - not once per case. A fresh directory
# each run (absolute: the test binaries read it; Git Bash's `pwd -W` gives Windows' form), removed at the end
if [ -z "${BITX_E2E_REGISTRY_CACHE:-}" ]; then
  case $TARGET in /*|?:*) abs=$TARGET ;; *) abs="$(pwd -W 2>/dev/null || pwd)/$TARGET" ;; esac
  BITX_E2E_REGISTRY_CACHE=$abs/e2e-registry-cache
  rm -rf "$BITX_E2E_REGISTRY_CACHE"
  OWN_REGISTRY_CACHE=1
fi
mkdir -p "$BITX_E2E_REGISTRY_CACHE"
export BITX_E2E_REGISTRY_CACHE

N=$(wc -l <"$ORDERED" | tr -d ' ')
echo "e2e: $N test files${SHARD:+ (shard $SHARD)}, $JOBS at once, $THREADS tests each · logs in $LOGS"
START=$(date +%s)
# the CI the suite itself runs in stays out of its cases: bitx reads that CI's variables (GitHub's branch and sha,
# its `::add-mask::` and colors) into the output cases assert on - every case runs as it does locally, and one testing
# a CI sets that CI's variables itself. (`CI` stays: the cases set it.)
CI_UNSET=$(env | grep -oE '^(GITHUB_[A-Z0-9_]*|GITLAB_CI|CI_[A-Z0-9_]*|BUILD_[A-Z0-9_]*|SYSTEM_[A-Z0-9_]*|TF_BUILD|TEAMCITY_VERSION|BUILDKITE[A-Z0-9_]*|CIRCLECI|CIRCLE_[A-Z0-9_]*|BITBUCKET_[A-Z0-9_]*|JENKINS_URL|BITX_CI_FORMAT|FORCE_COLOR)=' | tr -d '=' | sort -u | sed 's/^/-u /' | tr '\n' ' ')
export LOGS THREADS CI_UNSET AREAS
# one job: run the file's cases (or a binary whole), keep its output and its time
run_one() {
  local name=$1 exe=$2 t0 t1 cases=()
  # (a read loop, not mapfile: macOS's bash is 3.2)
  if [ -f "$AREAS/$name.tests" ]; then
    cases=(--exact)
    while IFS= read -r c; do [ -n "$c" ] && cases+=("$c"); done <"$AREAS/$name.tests"
  fi
  t0=$(date +%s)
  # without the CI the suite itself runs in (see CI_VARS)
  # shellcheck disable=SC2086
  env $CI_UNSET "$exe" --test-threads "$THREADS" ${cases[@]+"${cases[@]}"} >"$LOGS/$name.log" 2>&1
  t1=$(date +%s)
  echo "$name	$((t1 - t0))" >"$LOGS/$name.time"
}
export -f run_one
xargs -P "$JOBS" -L 1 bash -c 'run_one "$0" "$1"' <"$ORDERED"
WALL=$(( $(date +%s) - START ))

cat "$LOGS"/*.time >"$TIMINGS" 2>/dev/null
ASKED=$(cat "$BITX_E2E_REGISTRY_CACHE/requests.log" 2>/dev/null | wc -l | tr -d ' ')
UPSTREAM=$(cat "$BITX_E2E_REGISTRY_CACHE/upstream.log" 2>/dev/null | wc -l | tr -d ' ')
echo "registry proxy: $ASKED requests from the cases, $UPSTREAM sent upstream"
# (a response the proxy couldn't send whole: the case that asked saw it cut off)
if [ -s "$BITX_E2E_REGISTRY_CACHE/errors.log" ]; then
  echo "registry proxy: $(wc -l <"$BITX_E2E_REGISTRY_CACHE/errors.log" | tr -d ' ') responses not sent whole:"
  head -20 "$BITX_E2E_REGISTRY_CACHE/errors.log" | sed 's/^/  /'
fi
[ -s "$BITX_E2E_REGISTRY_CACHE/errors.log" ] && cp "$BITX_E2E_REGISTRY_CACHE/errors.log" "$LOGS/registry-proxy-errors.txt"  # (not .log: those are test files)
[ -n "${OWN_REGISTRY_CACHE:-}" ] && rm -rf "$BITX_E2E_REGISTRY_CACHE"
"$PY" - "$LOGS" "$WALL" <<'PY'
import sys, os, re
logs, wall = sys.argv[1], int(sys.argv[2])
passed = failed = ignored = 0
failures, broken = [], []
for f in sorted(os.listdir(logs)):
    if not f.endswith(".log"):
        continue
    text = open(os.path.join(logs, f), errors="replace").read()
    results = re.findall(r"test result: \S+ (\d+) passed; (\d+) failed; (\d+) ignored", text)
    if not results:
        broken.append(f[:-4])
    for p, fl, ig in results:
        passed += int(p); failed += int(fl); ignored += int(ig)
    # (a case of the one binary is named `<area>::<case>` already)
    failures += [m if m.startswith(f[:-4] + "::") else f"{f[:-4]}::{m}" for m in re.findall(r"^test (\S+) \.\.\. FAILED$", text, re.M)]
print(f"passed {passed} · failed {failed} · ignored {ignored} · {wall // 60}m{wall % 60:02d}s")
for x in failures:
    print(f"  FAILED {x}")
for x in broken:
    print(f"  NO RESULT {x} (crashed or killed - see its log)")
sys.exit(1 if failed or broken else 0)
PY
