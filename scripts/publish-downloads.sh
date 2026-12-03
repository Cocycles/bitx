#!/usr/bin/env bash
# publish-downloads.sh VERSION DIR: the release assets (scripts/release-archives.sh's output: each platform's archive,
# install.sh, install.ps1, SHA256SUMS) uploaded to the download bucket served by https://get.bit.dev. The layout is
# GitHub's (download/v<version>/<asset>), so the installers take the mirror as is.
#
# Versioned files are write-once: the publisher may only create them, and every upload carries a generation-match-0
# precondition. Safe to re-run: a file already published with the same bytes is skipped; one with different bytes
# fails the run (a version's files never change). SHA256SUMS goes last - its presence means a complete version.
#
# Then, for a release on the latest channel (and once BITX_DOWNLOADS_URL is set), three pointers at the bucket's root,
# not cached: install.sh and install.ps1 (defaulting to the mirror, so `curl -fsSL https://get.bit.dev/install.sh | sh`
# installs from it) and, last, `latest` (the version, which the installers read when there's no GitHub redirect).
# These three are the only objects the publisher may replace.
#
# Environment:
#   BITX_DOWNLOADS_BUCKET   the bucket (required)
#   BITX_DOWNLOADS_URL      the public URL (https://get.bit.dev): enables the pointers and the CDN check
#   BITX_DOWNLOADS_CHANNEL  latest (default) or next - a release on next leaves the pointers alone
#   BITX_DOWNLOADS_ORIGIN   where the bucket is read back from (default https://storage.googleapis.com/<bucket>)
# Needs gcloud, authenticated (google-github-actions/auth).
set -euo pipefail

v=${1:?usage: publish-downloads.sh VERSION DIR}
dir=${2:?usage: publish-downloads.sh VERSION DIR}
bucket=${BITX_DOWNLOADS_BUCKET:?BITX_DOWNLOADS_BUCKET is not set (the GCP_DOWNLOADS_BUCKET repository variable)}
public=${BITX_DOWNLOADS_URL:-}
public=${public%/}
channel=${BITX_DOWNLOADS_CHANNEL:-latest}
# the bucket read directly (public read, no listing): what's already published, without the CDN's cache in between
origin=${BITX_DOWNLOADS_ORIGIN:-https://storage.googleapis.com/$bucket}
origin=${origin%/}

prefix=download/v$v
immutable='public, max-age=31536000, immutable'
no_cache='public, no-cache, max-age=0'
github_releases=https://github.com/Cocycles/bitx/releases

die() { echo "::error::$*" >&2; exit 1; }
# (sha256sum on Linux, shasum on macOS - the tests run on both)
if command -v sha256sum >/dev/null 2>&1; then sums() { sha256sum "$@"; }; else sums() { shasum -a 256 "$@"; }; fi
sha() { sums "$1" | awk '{ print $1 }'; }

case $v in
  *[!A-Za-z0-9.+-]*|'') die "not a version: $v" ;;
esac
case $channel in
  latest|next) ;;
  *) die "BITX_DOWNLOADS_CHANNEL must be latest or next, not $channel" ;;
esac
if [ -n "$public" ] && ! [[ $public =~ ^https?://[A-Za-z0-9.:/_-]+$ ]]; then
  die "BITX_DOWNLOADS_URL isn't a plain URL: $public"
fi

cd "$dir"
[ -f SHA256SUMS ] || die "no SHA256SUMS in $dir"
sums -c SHA256SUMS >/dev/null || die "SHA256SUMS doesn't match the files in $dir"
assets=()
while IFS= read -r a; do assets+=("$a"); done < <(awk '{ n = $2; sub(/^\*/, "", n); print n }' SHA256SUMS)
[ "$(printf '%s\n' "${assets[@]}" | grep -c "^bitx-$v-")" -eq 5 ] || die "expected 5 archives for $v in SHA256SUMS"

content_type() {
  case $1 in
    *.tar.gz) echo application/gzip ;;
    *.zip) echo application/zip ;;
    *) echo 'text/plain; charset=utf-8' ;;  # install.sh, install.ps1, SHA256SUMS, latest: readable, piped as is
  esac
}
content_disposition() {
  case $1 in
    *.tar.gz|*.zip) echo "attachment; filename=\"$1\"" ;;
    *) echo "inline; filename=\"$1\"" ;;
  esac
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# reads OBJECT from the bucket into $tmp/remote: 0 when it's there, 1 when it isn't. Without list permission, GCS
# answers a missing object with 403 (not 404), so both mean "not there".
remote() {
  local code
  code=$(curl -sS --retry 3 -o "$tmp/remote" -w '%{http_code}' "$origin/$1") || die "couldn't reach $origin/$1"
  case $code in
    200) return 0 ;;
    403|404) return 1 ;;
    *) die "unexpected HTTP $code reading $origin/$1" ;;
  esac
}

# 0: the bucket has these exact bytes at OBJECT; 1: no such object; dies when it has different bytes
published() {
  local file=$1 object=$2
  remote "$object" || return 1
  [ "$(sha "$tmp/remote")" = "$(sha "$file")" ] && return 0
  die "$object is already published with different bytes - refusing to replace it (a version's files never change; publish a new version)"
}

cp_object() {  # FILE OBJECT CACHE-CONTROL [gcloud flags...]
  local file=$1 object=$2 cache=$3
  shift 3
  gcloud storage cp "$file" "gs://$bucket/$object" "$@" \
    --content-type="$(content_type "$object")" \
    --content-disposition="$(content_disposition "${object##*/}")" \
    --cache-control="$cache"
}

upload() {  # a versioned file: write-once
  local f=$1 object=$prefix/$1
  if published "$f" "$object"; then
    echo "= $object (already published, identical)"
    return
  fi
  if cp_object "$f" "$object" "$immutable" --if-generation-match=0; then
    echo "+ $object"
    return
  fi
  # a concurrent or earlier attempt may have created it between the check and the upload
  published "$f" "$object" && { echo "= $object (published concurrently, identical)"; return; }
  die "uploading $object failed"
}

# --- the version ----------------------------------------------------------------------------------------------------
for f in "${assets[@]}"; do
  [ "$f" = SHA256SUMS ] || upload "$f"
done
upload SHA256SUMS

for f in "${assets[@]}" SHA256SUMS; do
  published "$f" "$prefix/$f" || die "$prefix/$f isn't readable from the bucket after upload"
done
echo "all $(( ${#assets[@]} + 1 )) files of $v are in gs://$bucket/$prefix and match SHA256SUMS"

# --- the CDN: HEAD, a range request (resumable downloads) and the checksum of one archive through it ---------------
if [ -n "$public" ]; then
  url=$public/$prefix
  archive=$(printf '%s\n' "${assets[@]}" | grep -m1 "^bitx-$v-.*linux-musl.tar.gz$")
  curl -fsSI --retry 3 "$url/$archive" >/dev/null || die "HEAD $url/$archive failed"
  code=$(curl -sS --retry 3 -r 0-99 -o "$tmp/range" -w '%{http_code}' "$url/$archive")
  [ "$code" = 206 ] && [ "$(wc -c < "$tmp/range" | tr -d ' ')" = 100 ] || die "range request to $url/$archive returned $code (want 206, 100 bytes)"
  curl -fsS --retry 3 -o "$tmp/cdn" "$url/$archive" || die "GET $url/$archive failed"
  [ "$(sha "$tmp/cdn")" = "$(sha "$archive")" ] || die "$url/$archive doesn't match SHA256SUMS"
  echo "$public serves $v (HEAD, range, checksum ok)"
fi

# --- the pointers: root installers, then latest -------------------------------------------------------------------
if [ "$channel" != latest ]; then
  echo "channel $channel: latest, install.sh and install.ps1 at the root left alone"
  exit 0
fi
if [ -z "$public" ]; then
  echo "::notice::BITX_DOWNLOADS_URL isn't set - latest, install.sh and install.ps1 at the root weren't updated"
  exit 0
fi

# the root installers default to the mirror: the one line naming GitHub's releases as the default, replaced
mkdir -p "$tmp/root"
sed "s#^RELEASES_URL=\${BITX_RELEASES_URL:-$github_releases}\$#RELEASES_URL=\${BITX_RELEASES_URL:-$public}#" install.sh >"$tmp/root/install.sh"
sed "/^ *\$releases = /s#'$github_releases'#'$public'#" install.ps1 >"$tmp/root/install.ps1"
[ "$(grep -cF "RELEASES_URL=\${BITX_RELEASES_URL:-$public}" "$tmp/root/install.sh")" = 1 ] \
  || die "install.sh: its default releases URL line wasn't found - update publish-downloads.sh"
[ "$(grep -cF "'$public'" "$tmp/root/install.ps1")" = 1 ] \
  || die "install.ps1: its default releases URL wasn't found - update publish-downloads.sh"
printf '%s\n' "$v" >"$tmp/root/latest"

# install.sh and install.ps1 first, latest last: a reader of the new latest always gets a complete version
for p in install.sh install.ps1 latest; do
  cp_object "$tmp/root/$p" "$p" "$no_cache" || die "updating $p failed"
  remote "$p" && [ "$(sha "$tmp/remote")" = "$(sha "$tmp/root/$p")" ] || die "$p in the bucket isn't what was uploaded"
  echo "^ $p"
done
echo "latest is $v; $public/install.sh installs it"
