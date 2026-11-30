#!/bin/bash
# changelog-section.sh VERSION: prints CHANGELOG.md's section for VERSION (without its heading); exits 1 when the
# changelog has none - a release must be described before it's published.
set -euo pipefail
v=${1:?usage: changelog-section.sh VERSION}
f=$(dirname "$0")/../CHANGELOG.md
out=$(awk -v h="## [$v]" 'index($0, h) == 1 { on = 1; next } on && /^## \[/ { exit } on && /^\[[^]]+\]: / { exit } on { print }' "$f")
if [ -z "$(printf '%s' "$out" | tr -d '[:space:]')" ]; then
  echo "CHANGELOG.md has no section for $v: add \"## [$v] - <date>\" (move the Unreleased entries there) before releasing" >&2
  exit 1
fi
printf '%s\n' "$out" | sed -e '/./,$!d'
