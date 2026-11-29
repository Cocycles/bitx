#!/bin/bash
# publish.sh <version> [--dry-run]: publish the npm tarballs release.sh packed for <version> - the platform
# packages first, then the launcher that depends on them. Run by hand, after `npm login`; asks before
# publishing. --dry-run: what would be published, nothing sent.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=${1:?usage: scripts/publish.sh <version> [--dry-run]}
DRY=${2:-}
OUT=target/release-dist/$VERSION
[ -d "$OUT" ] || { echo "no $OUT: run scripts/release.sh $VERSION first"; exit 1; }
cd "$OUT"
(shasum -a 256 -c SHA256SUMS >/dev/null) || { echo "SHA256SUMS doesn't match the files: rebuild"; exit 1; }
platforms=$(ls *.tgz | grep -E -- '-(darwin|linux|win32)-' || true)
launcher=$(ls *.tgz | grep -vE -- '-(darwin|linux|win32)-')
echo "to publish (version $VERSION):"
for t in $platforms $launcher; do echo "  $t"; done
if [ "$DRY" = "--dry-run" ]; then
  for t in $platforms $launcher; do npm publish --dry-run --access public "$t" 2>&1 | tail -2; done
  exit 0
fi
npm whoami >/dev/null 2>&1 || { echo "not logged in to npm: npm login"; exit 1; }
read -r -p "publish these to npm as $(npm whoami)? [y/N] " ok
[ "$ok" = y ] || [ "$ok" = Y ] || { echo "nothing published"; exit 1; }
for t in $platforms $launcher; do npm publish --access public "$t"; done
