#!/bin/bash
# Manifest mode on open-source monorepos: each repo (scripts/manifest-oss-repos.tsv, pinned commits) cloned fresh,
# then init --manifest, install, deps fix, build and a local tag with the bitx binary given - and, once per repo, the
# repo's own toolchain building it (the baseline: what builds without bitx). Nothing is exported or pushed; clones
# live under $WORK only.
#
#   BIN=/path/to/bit LABEL=branch scripts/manifest-oss.sh [repo ...]
#
#   BIN     the bitx binary (required)
#   LABEL   a name for this binary's results (main, branch …)
#   WORK    where clones and results go (default /tmp/manifest-oss)
#   NO_BASELINE=1   skip the repos' own builds
#   PKG_TIMEOUT     seconds a package's own build may take in the baseline (default 600)
#   STEP_TIMEOUT    seconds a bitx step may take (default 7200)
# One run at a time per WORK: runs share the baselines.
#
# Results: $WORK/results/<label>.tsv (repo, step, status, detail) and each step's log beside it. Compare two labels
# with scripts/manifest-oss-compare.py.
set -u
: "${BIN:?set BIN to the bitx binary}"
LABEL=${LABEL:-run}
WORK=${WORK:-/tmp/manifest-oss}
HERE=$(cd "$(dirname "$0")" && pwd)
RES=$WORK/results
mkdir -p "$RES"
if ! mkdir "$WORK/.lock" 2>/dev/null; then echo "another run is using $WORK ($WORK/.lock)"; exit 1; fi
trap 'rmdir "$WORK/.lock"' EXIT
OUT=$RES/$LABEL.tsv
: >"$OUT"
export COREPACK_ENABLE_DOWNLOAD_PROMPT=0 CI=1

# run "$@" with a time limit (seconds): its whole process group killed when it's over (a dev server or watcher a
# build script starts never ends the run); exit 124 then, as timeout(1)
limit() {
  local secs=$1; shift
  perl -e '
    my $secs = shift @ARGV;
    my $pid = fork();
    if ($pid == 0) { setpgrp(0, 0); exec @ARGV or exit 127; }
    local $SIG{ALRM} = sub { kill "TERM", -$pid; sleep 2; kill "KILL", -$pid; exit 124; };
    alarm $secs;
    waitpid($pid, 0);
    exit($? >> 8);
  ' "$secs" "$@"
}

record() { printf '%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" >>"$OUT"; echo "$1 $2 $3 $4"; }

# a fresh clone at the pinned commit (shallow), reused from a cached pristine copy
fresh() {
  local name=$1 url=$2 commit=$3 dir=$4
  local cache=$WORK/cache/$name
  if [ ! -d "$cache/.git" ]; then
    mkdir -p "$cache" && git -C "$cache" init -q && git -C "$cache" remote add origin "$url" &&
      git -C "$cache" fetch -q --depth 1 origin "$commit" && git -C "$cache" checkout -q FETCH_HEAD || return 1
  fi
  mkdir -p "$(dirname "$dir")" && rm -rf "$dir" && cp -R "$cache" "$dir"
}

# package folders with a build script, workspace dependencies first (the order bitx build uses)
build_order() {
  python3 -I - "$1" <<'EOF'
import json, os, sys
root = sys.argv[1]
pkgs = {}
for d, subdirs, files in os.walk(root):
    subdirs[:] = [s for s in subdirs if s not in ("node_modules", ".git", "dist", "build") and not s.startswith(".")]
    if "package.json" in files and d != root:
        try:
            pj = json.load(open(os.path.join(d, "package.json"), encoding="utf-8-sig"))
        except Exception:
            continue
        if (pj.get("scripts") or {}).get("build"):
            pkgs[d] = pj
names = {pj.get("name"): d for d, pj in pkgs.items() if pj.get("name")}
deps = {d: {names[n] for f in ("dependencies", "devDependencies", "peerDependencies") for n in (pj.get(f) or {}) if n in names and names[n] != d} for d, pj in pkgs.items()}
done, order = set(), []
while len(order) < len(pkgs):
    ready = sorted(d for d in pkgs if d not in done and deps[d] <= done) or [sorted(d for d in pkgs if d not in done)[0]]
    for d in ready:
        done.add(d); order.append(d)
for d in order:
    print(os.path.relpath(d, root))
EOF
}

baseline() {
  local name=$1 dir=$2
  local log=$RES/baseline.$name
  [ -f "$log.done" ] && { cat "$log.done" >>"$OUT"; return; }
  : >"$log.tsv"
  local pm=npm
  [ -f "$dir/pnpm-lock.yaml" ] && pm=pnpm
  [ -f "$dir/yarn.lock" ] && pm=yarn
  (cd "$dir" && case $pm in
    pnpm) corepack pnpm install --frozen-lockfile ;;
    yarn) corepack yarn install --frozen-lockfile --ignore-engines 2>/dev/null || corepack yarn install --immutable ;;
    npm) npm ci --ignore-scripts ;;
  esac) >"$log.install.log" 2>&1
  local rc=$?
  printf '%s\t%s\t%s\t%s\n' "$name" baseline-install "$([ $rc = 0 ] && echo ok || echo fail)" "$pm" >>"$log.tsv"
  local ok=0 failed=0
  if [ $rc = 0 ]; then
    while read -r rel; do
      if (cd "$dir/$rel" && limit "${PKG_TIMEOUT:-600}" npm run build) >>"$log.build.log" 2>&1 </dev/null; then ok=$((ok + 1)); echo "ok $rel" >>"$log.packages"; else failed=$((failed + 1)); echo "fail $rel" >>"$log.packages"; fi
    done < <(build_order "$dir")
  fi
  printf '%s\t%s\t%s\t%s\n' "$name" baseline-build "$([ $failed = 0 ] && echo ok || echo fail)" "$ok built, $failed failed" >>"$log.tsv"
  cp "$log.tsv" "$log.done"
  cat "$log.tsv" >>"$OUT"
}

run_repo() {
  local name=$1 url=$2 commit=$3
  local dir=$WORK/$LABEL/$name
  if ! fresh "$name" "$url" "$commit" "$dir"; then record "$name" clone fail "$commit"; return; fi
  record "$name" clone ok "${commit:0:12}"
  if [ -z "${NO_BASELINE:-}" ]; then
    local bdir=$WORK/baseline/$name
    [ -f "$RES/baseline.$name.done" ] || fresh "$name" "$url" "$commit" "$bdir"
    baseline "$name" "$bdir"
  fi
  local L=$RES/$LABEL.$name
  step() { local s=$1; shift; (cd "$dir" && limit "${STEP_TIMEOUT:-7200}" "$@") >"$L.$s.log" 2>&1 </dev/null; echo $?; }

  local rc
  rc=$(step init "$BIN" init --manifest)
  record "$name" init "$([ "$rc" = 0 ] && echo ok || echo fail)" "rc=$rc"
  rc=$(step install "$BIN" install)
  local tracked
  tracked=$(cd "$dir" && git status --porcelain | grep -v '^??' | grep -v 'package.json$' | wc -l | tr -d ' ')
  record "$name" install "$([ "$rc" = 0 ] && echo ok || echo fail)" "rc=$rc tracked-files-changed=$tracked"
  rc=$(step fixdry "$BIN" deps fix --dry-run)
  local changes
  changes=$(grep -c 'package.json ·' "$L.fixdry.log" 2>/dev/null)
  record "$name" deps-fix-dry "$([ "$rc" = 0 ] && echo ok || echo fail)" "packages-to-change=${changes:-0}"
  rc=$(step fix "$BIN" deps fix)
  record "$name" deps-fix "$([ "$rc" = 0 ] && echo ok || echo fail)" "rc=$rc"
  rc=$(step install2 "$BIN" install)
  record "$name" reinstall "$([ "$rc" = 0 ] && echo ok || echo fail)" "rc=$rc"
  rc=$(step build "$BIN" build -u --skip-tests)
  local built failed
  built=$(grep -cE '^[[:space:]]+✓ .* build: ' "$L.build.log")
  failed=$(grep -cE '^[[:space:]]+✖ .* build: ' "$L.build.log")
  python3 -I -c 'import re,sys
for l in open(sys.argv[1], encoding="utf-8", errors="replace"):
    m = re.match(r"\s+(✓|✖) +(\S+) +build: ", re.sub(r"\x1b\[[0-9;]*[A-Za-z]", "", l))
    if m: print(("ok" if m.group(1) == "✓" else "fail"), m.group(2))' "$L.build.log" >"$L.packages"
  record "$name" build "$([ "$rc" = 0 ] && echo ok || echo fail)" "rc=$rc scripts-built=$built scripts-failed=$failed"
  rc=$(step tag "$BIN" tag --message "manifest-oss check")
  record "$name" tag "$([ "$rc" = 0 ] && echo ok || echo fail)" "rc=$rc"
}

want=("$@")
while IFS=$'\t' read -r name url commit shape; do
  case $name in '#'* | '') continue ;; esac
  if [ ${#want[@]} -gt 0 ] && [[ ! " ${want[*]} " =~ " $name " ]]; then continue; fi
  run_repo "$name" "$url" "$commit"
done <"$HERE/manifest-oss-repos.tsv"
echo "results: $OUT"
