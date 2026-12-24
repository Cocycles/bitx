#!/bin/bash
# `bitx impact` against TypeScript on real releases: rxjs 7.8.1 → 7.8.2 (`Subscriber.next`'s `value` now required)
# checked against five repositories and two packages that use rxjs, and two TanStack Query releases' own API changes
# (5.108.0 → 5.108.1, 5.108.5 → 5.108.6) against their wrappers. Every "breaks" bitx says should be an error tsc
# reports with the new release and not the old one; scripts/impact-precision-compare.py tells how many are.
#
#   BIN=/path/to/bit LABEL=after scripts/impact-precision.sh [setup] [bitx] [truth]   (all three by default)
#
#   BIN     the bitx binary (for `bitx`)
#   LABEL   a name for this binary's results (before, after …)
#   WORK    where the clones, packages and results go (default /tmp/impact-precision); each download in a
#           directory of its own (`<name>/src`), nothing installed runs its scripts (--ignore-scripts)
#
# Results: $WORK/results/<label>/*.json (bitx), $WORK/results/truth/*.txt (tsc), then
#   scripts/impact-precision-compare.py $WORK before after
set -u
WORK=${WORK:-/tmp/impact-precision}
LABEL=${LABEL:-run}
STEPS=${*:-setup bitx truth}
RES=$WORK/results
mkdir -p "$RES"
export CI=1 COREPACK_ENABLE_DOWNLOAD_PROMPT=0

# name, url, commit (or tag)
CONSUMERS="concurrently https://github.com/open-cli-tools/concurrently.git 5b7a92e956e11a7c0340f81f776a0ee25130ff39
config https://github.com/nestjs/config.git 966c27a93b9eaa66847f507f85b3a38ed8cd7cb7
nest https://github.com/nestjs/nest.git 4f555bf9f80a5ca229f84780bdea7d0196f8d514
ngx-formly https://github.com/ngx-formly/ngx-formly.git 2fe10b50516c10f63ea50d885729494dcd8c68e0
sass-embedded https://github.com/sass/embedded-host-node.git 30cdd0a83c2e576a7c5dabc303bc19728c99828a"
# published packages using rxjs, judged with --package
PACKAGES="@nestjs/core@12.7.6 @ngx-formly/core@11.4.1"
# TanStack Query: (base tag, release tag); its wrappers type-checked at each
QUERY_RELEASES="@tanstack/query-core@5.108.0:@tanstack/query-core@5.108.1 @tanstack/query-core@5.108.5:@tanstack/query-core@5.108.6"
QUERY_WRAPPERS="query-core query-persist-client-core react-query vue-query solid-query preact-query angular-query lit-query svelte-query"

clone() {
  local name=$1 url=$2 rev=$3 dir=$WORK/$1/src
  if [ ! -d "$dir/.git" ]; then
    mkdir -p "$dir" && git -C "$dir" init -q && git -C "$dir" remote add origin "$url" || return 1
  fi
  git -C "$dir" fetch -q --tags origin "$rev" 2>/dev/null || git -C "$dir" fetch -q origin "$rev" || return 1
  git -C "$dir" checkout -q -f FETCH_HEAD
}

# a published tarball, extracted into a directory of its own: $WORK/tarballs/<name>-<version>/package
tarball() {
  local name=$1 version=$2 dir=$WORK/tarballs/${1//\//+}-$2
  if [ ! -d "$dir/package" ]; then
    mkdir -p "$dir" && curl -fsSL "https://registry.npmjs.org/$name/-/${name##*/}-$version.tgz" -o "$dir/pkg.tgz" && tar -xzf "$dir/pkg.tgz" -C "$dir" || return 1
  fi
  echo "$dir/package"
}

setup() {
  # the library: rxjs at 7.8.2, the workspace's TypeScript 5.9.3
  clone rxjs https://github.com/ReactiveX/rxjs.git 7.8.2 && git -C "$WORK/rxjs/src" fetch -q origin tag 7.8.1
  (cd "$WORK/rxjs/src" && npm i --no-save --ignore-scripts --no-audit --no-fund typescript@5.9.3 >../install.log 2>&1)
  echo "$CONSUMERS" | while read -r name url rev; do
    clone "$name" "$url" "$rev" || { echo "$name: clone failed"; continue; }
    (cd "$WORK/$name/src" && npm i --ignore-scripts --legacy-peer-deps --no-audit --no-fund >../install.log 2>&1) || echo "$name: install failed ($WORK/$name/install.log)"
  done
  clone query https://github.com/TanStack/query.git "${QUERY_RELEASES##*:}" &&
    git -C "$WORK/query/src" fetch -q --tags origin &&
    (cd "$WORK/query/src" && pnpm install --ignore-scripts --frozen-lockfile >../install.log 2>&1) || echo "query: install failed"
  tarball rxjs 7.8.1 >/dev/null
}

bitx() {
  : "${BIN:?set BIN to the bitx binary}"
  local out=$RES/$LABEL
  mkdir -p "$out"
  git -C "$WORK/rxjs/src" checkout -q -f 7.8.2
  echo "$CONSUMERS" | while read -r name _; do
    local started=$(date +%s)
    (cd "$WORK/rxjs/src" && "$BIN" impact --base 7.8.1 --offline --json --repo "../../$name/src" >"$out/rxjs-$name.json" 2>"$out/rxjs-$name.log")
    echo "rxjs → $name: $(($(date +%s) - started)) s"
  done
  for spec in $PACKAGES; do
    local started=$(date +%s)
    (cd "$WORK/rxjs/src" && "$BIN" impact --base 7.8.1 --offline --json --package "$spec" >"$out/rxjs-${spec//\//+}.json" 2>"$out/rxjs-${spec//\//+}.log")
    echo "rxjs → $spec: $(($(date +%s) - started)) s"
  done
  for pair in $QUERY_RELEASES; do
    local base=${pair%%:*} tag=${pair##*:} started=$(date +%s)
    git -C "$WORK/query/src" checkout -q -f "$tag"
    (cd "$WORK/query/src" && "$BIN" impact --base "$base" --offline --json >"$out/query-${tag##*@}.json" 2>"$out/query-${tag##*@}.log")
    echo "query ${tag##*@}: $(($(date +%s) - started)) s"
  done
}

# tsc's errors: `<file>(<line>,<col>): error TS<code>: <message>`, one per line
tsc_errors() {
  "$1" -p "$2" --noEmit --pretty false 2>&1 | grep -E '^[^ ].*\([0-9]+,[0-9]+\): error TS[0-9]+' || true
}

truth() {
  local out=$RES/truth old
  mkdir -p "$out"
  old=$(tarball rxjs 7.8.1) || { echo "rxjs 7.8.1: download failed"; return 1; }
  # each consumer with its own TypeScript and tsconfig: rxjs 7.8.2 (installed), then 7.8.1 in its place
  echo "$CONSUMERS" | while read -r name _; do
    local dir=$WORK/$name/src
    [ -d "$dir/node_modules/rxjs" ] || { echo "$name: not installed"; continue; }
    (cd "$dir" && tsc_errors node_modules/.bin/tsc tsconfig.json >"$out/$name-7.8.2.txt")
    mv "$dir/node_modules/rxjs" "$dir/node_modules/.rxjs-7.8.2" && cp -R "$old" "$dir/node_modules/rxjs"
    (cd "$dir" && tsc_errors node_modules/.bin/tsc tsconfig.json >"$out/$name-7.8.1.txt")
    rm -rf "$dir/node_modules/rxjs" && mv "$dir/node_modules/.rxjs-7.8.2" "$dir/node_modules/rxjs"
    echo "$name: $(wc -l <"$out/$name-7.8.2.txt") errors with 7.8.2, $(wc -l <"$out/$name-7.8.1.txt") with 7.8.1"
  done
  # each package's declarations, checked (skipLibCheck off) beside each rxjs
  for spec in $PACKAGES; do
    local name=${spec%@*} version=${spec##*@} pkg dir=$WORK/pkgcheck/${spec//\//+}
    pkg=$(tarball "$name" "$version") || { echo "$spec: download failed"; continue; }
    for rx in 7.8.2 7.8.1; do
      rm -rf "$dir" && mkdir -p "$dir/node_modules/$(dirname "$name")"
      cp -R "$pkg" "$dir/node_modules/$name" && cp -R "$(tarball rxjs "$rx")" "$dir/node_modules/rxjs"
      printf "import * as p from '%s';\nexport const used = p;\n" "$name" >"$dir/index.ts"
      printf '{ "compilerOptions": { "strict": true, "skipLibCheck": false, "noEmit": true, "target": "es2022", "module": "commonjs", "moduleResolution": "node", "experimentalDecorators": true, "types": [] }, "files": ["index.ts"] }\n' >"$dir/tsconfig.json"
      (cd "$dir" && tsc_errors "$WORK/rxjs/src/node_modules/.bin/tsc" tsconfig.json | sed "s#^node_modules/$name/##" >"$out/${spec//\//+}-$rx.txt")
    done
    echo "$spec: $(wc -l <"$out/${spec//\//+}-7.8.2.txt") errors with 7.8.2, $(wc -l <"$out/${spec//\//+}-7.8.1.txt") with 7.8.1"
  done
  # TanStack: the wrappers at each base and release, with the repository's TypeScript
  for pair in $QUERY_RELEASES; do
    for tag in "${pair%%:*}" "${pair##*:}"; do
      git -C "$WORK/query/src" checkout -q -f "$tag"
      : >"$out/query-${tag##*@}.txt"
      for w in $QUERY_WRAPPERS; do
        [ -f "$WORK/query/src/packages/$w/tsconfig.json" ] || continue
        (cd "$WORK/query/src" && tsc_errors node_modules/.bin/tsc "packages/$w/tsconfig.json" >>"$out/query-${tag##*@}.txt")
      done
      echo "query ${tag##*@}: $(wc -l <"$out/query-${tag##*@}.txt") errors in the wrappers"
    done
  done
}

for step in $STEPS; do
  case $step in
    setup) setup ;;
    bitx) bitx ;;
    truth) truth ;;
    *) echo "unknown step: $step (setup, bitx, truth)"; exit 2 ;;
  esac
done
