#!/bin/bash
# test-publish-downloads.sh: runs scripts/publish-downloads.sh against a fake bucket served on loopback, with a fake
# gcloud that enforces the bucket's IAM model (create only; only latest, install.sh and install.ps1 at the root may be
# replaced; --if-generation-match=0 fails on an existing object). The assets are scripts/release-archives.sh's, built
# from fake binaries. Checks: a first publish (order, metadata, pointers), an install from the mirror's root
# install.sh with no flags, a re-run (identical files skipped), a next release (pointers untouched), changed bytes
# for a published version refused, a local checksum mismatch refused, no public URL (no pointers).
# Needs python3 (the server) and zip. CI runs it; locally: scripts/test-publish-downloads.sh
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
PUBLISH=$ROOT/scripts/publish-downloads.sh
T=$(mktemp -d "${TMPDIR:-/tmp}/bitx-publish-test.XXXXXX")
SERVER=
cleanup() { if [ -n "$SERVER" ]; then kill "$SERVER" 2>/dev/null || true; wait "$SERVER" 2>/dev/null || true; fi; rm -rf "$T"; }
trap cleanup EXIT

if command -v sha256sum >/dev/null; then sum() { sha256sum "$@" | awk '{print $1}'; }; else sum() { shasum -a 256 "$@" | awk '{print $1}'; }; fi
BUCKET=bitx-test-bucket
WWW=$T/www
mkdir -p "$WWW/$BUCKET" "$T/bin"

# --- the bucket, over HTTP: files by exact name (GET, HEAD, Range); a missing object or a "directory" is an error,
# nothing is listed - as GCS with public get and no list
cat >"$T/server.py" <<'EOF'
import http.server, os, re, sys
root, portfile = sys.argv[1], sys.argv[2]
class H(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a, **k): super().__init__(*a, directory=root, **k)
    def log_message(self, *a): pass
    def send_head(self):
        path = self.translate_path(self.path)
        if not os.path.isfile(path):
            self.send_error(403); return None
        size = os.path.getsize(path)
        f = open(path, "rb")
        m = re.match(r"bytes=(\d+)-(\d*)$", self.headers.get("Range", ""))
        if m:
            start = int(m.group(1)); end = min(int(m.group(2)) if m.group(2) else size - 1, size - 1)
            f.seek(start); self.left = end - start + 1
            self.send_response(206); self.send_header("Content-Range", "bytes %d-%d/%d" % (start, end, size))
        else:
            self.left = size; self.send_response(200)
        self.send_header("Content-Length", str(self.left)); self.send_header("Accept-Ranges", "bytes"); self.end_headers()
        return f
    def copyfile(self, src, dst): dst.write(src.read(self.left))
s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
open(portfile + ".tmp", "w").write(str(s.server_port)); os.rename(portfile + ".tmp", portfile)
s.serve_forever()
EOF
python3 -I "$T/server.py" "$WWW" "$T/port" &
SERVER=$!
# (up to 30s: a macOS runner's first python3 took past the 5s this waited, and the test failed on a missing port file)
for _ in $(seq 300); do [ -f "$T/port" ] && break; kill -0 "$SERVER" 2>/dev/null || break; sleep 0.1; done
[ -f "$T/port" ] || { echo "the fake bucket's server didn't start (python3 -I $T/server.py)" >&2; exit 1; }
port=$(cat "$T/port")
PUBLIC=http://127.0.0.1:$port/$BUCKET   # the CDN stands in for itself: the same files

# --- gcloud storage cp, writing into the served bucket - with the bucket's IAM model -------------------------------
cat >"$T/bin/gcloud" <<'EOF'
#!/bin/bash
set -euo pipefail
[ "${1:-} ${2:-}" = "storage cp" ] || { echo "fake gcloud: unsupported: $*" >&2; exit 2; }
src=$3 dst=$4
shift 4
gen= ct= cdisp= cc=
for a in "$@"; do
  case $a in
    --if-generation-match=*) gen=${a#*=} ;;
    --content-type=*) ct=${a#*=} ;;
    --content-disposition=*) cdisp=${a#*=} ;;
    --cache-control=*) cc=${a#*=} ;;
    *) echo "fake gcloud: unknown flag $a" >&2; exit 2 ;;
  esac
done
rest=${dst#gs://}
bucket=${rest%%/*}
obj=${rest#*/}
path=$FAKE_GCS_ROOT/$bucket/$obj
if [ -e "$path" ]; then
  [ "$gen" = 0 ] && { echo "fake gcloud: 412 precondition failed, $obj exists" >&2; exit 1; }
  case $obj in
    latest|install.sh|install.ps1) ;;   # the conditional delete grant
    *) echo "fake gcloud: 403 storage.objects.delete denied on $obj" >&2; exit 1 ;;
  esac
fi
mkdir -p "$(dirname "$path")"
cp "$src" "$path"
printf '%s|%s|%s|%s|%s\n' "$obj" "$ct" "$cdisp" "$cc" "$gen" >>"$FAKE_GCS_LOG"
EOF
chmod +x "$T/bin/gcloud"
export FAKE_GCS_ROOT=$WWW FAKE_GCS_LOG=$T/gcs.log
: >"$FAKE_GCS_LOG"

# --- release assets: release-archives.sh's, from fake binaries that print their version ---------------------------
assets() {  # VERSION OUT [MARK]: MARK changes the binaries' bytes
  local v=$1 out=$2 mark=${3:-} bins=$T/bins-$1${3:-} p exe
  for p in darwin-arm64 darwin-x64 linux-x64 linux-arm64 win32-x64; do
    exe=bitx; [ "$p" = win32-x64 ] && exe=bitx.exe
    mkdir -p "$bins/$p"
    printf '#!/bin/sh\necho "bitx %s%s"\n' "$v" "$mark" >"$bins/$p/$exe"
    chmod +x "$bins/$p/$exe"
  done
  sh "$ROOT/scripts/release-archives.sh" "$bins" "$v" "$out" >/dev/null
}

pass=0
ok() { pass=$((pass + 1)); echo "ok - $*"; }
fail() { echo "FAIL - $*" >&2; [ -f "$T/out" ] && sed 's/^/    /' "$T/out" >&2; exit 1; }
publish() {  # VERSION DIR [VAR=value ...]: runs publish-downloads.sh, output in $T/out
  local v=$1 d=$2
  shift 2
  env PATH="$T/bin:$PATH" BITX_DOWNLOADS_BUCKET=$BUCKET BITX_DOWNLOADS_ORIGIN="$PUBLIC" BITX_DOWNLOADS_URL="$PUBLIC" "$@" \
    bash "$PUBLISH" "$v" "$d" >"$T/out" 2>&1
}
obj() { echo "$WWW/$BUCKET/$1"; }
writes() { wc -l <"$FAKE_GCS_LOG" | tr -d ' '; }
log_line() { grep -n "^$1|" "$FAKE_GCS_LOG" | tail -1 | cut -d: -f1; }   # last write of an object (line number)

assets 1.0.0 "$T/rel-1.0.0"

# 1. a first publish: every file, SHA256SUMS after the archives, the pointers after it and latest last
publish 1.0.0 "$T/rel-1.0.0" || fail "publish 1.0.0"
while read -r h f; do
  [ "$(sum "$(obj "download/v1.0.0/$f")")" = "$h" ] || fail "download/v1.0.0/$f doesn't match SHA256SUMS"
done <"$T/rel-1.0.0/SHA256SUMS"
cmp -s "$T/rel-1.0.0/SHA256SUMS" "$(obj download/v1.0.0/SHA256SUMS)" || fail "SHA256SUMS published as is"
sums_at=$(log_line download/v1.0.0/SHA256SUMS)
while read -r _ f; do
  [ "$(log_line "download/v1.0.0/$f")" -lt "$sums_at" ] || fail "$f uploaded after SHA256SUMS"
done <"$T/rel-1.0.0/SHA256SUMS"
[ "$(log_line install.sh)" -gt "$sums_at" ] && [ "$(log_line install.ps1)" -gt "$sums_at" ] || fail "pointers before the version was complete"
[ "$(log_line latest)" -gt "$(log_line install.sh)" ] && [ "$(log_line latest)" -gt "$(log_line install.ps1)" ] || fail "latest not last"
[ "$(cat "$(obj latest)")" = 1.0.0 ] || fail "latest holds 1.0.0"
grep -q "HEAD, range, checksum ok" "$T/out" || fail "the CDN check ran"
ok "first publish: all files match, SHA256SUMS after the archives, pointers after, latest last, CDN checked"

# 1b. metadata: versioned files immutable and write-once, pointers not cached
grep -q "^download/v1.0.0/bitx-1.0.0-x86_64-unknown-linux-musl.tar.gz|application/gzip|attachment; filename=\"bitx-1.0.0-x86_64-unknown-linux-musl.tar.gz\"|public, max-age=31536000, immutable|0$" "$FAKE_GCS_LOG" || fail "tar.gz metadata"
grep -q "^download/v1.0.0/bitx-1.0.0-x86_64-pc-windows-msvc.zip|application/zip|attachment; " "$FAKE_GCS_LOG" || fail "zip metadata"
grep -q "^download/v1.0.0/SHA256SUMS|text/plain; charset=utf-8|inline; filename=\"SHA256SUMS\"|public, max-age=31536000, immutable|0$" "$FAKE_GCS_LOG" || fail "SHA256SUMS metadata"
if grep '^download/' "$FAKE_GCS_LOG" | grep -qv '|0$'; then fail "a versioned upload without --if-generation-match=0"; fi
grep -q "^latest|text/plain; charset=utf-8|inline; filename=\"latest\"|public, no-cache, max-age=0|$" "$FAKE_GCS_LOG" || fail "latest metadata"
ok "metadata: types, dispositions, immutable versions with a generation precondition, pointers not cached"

# 1c. the root installers default to the mirror; the versioned ones are the release's, byte for byte
grep -qF "RELEASES_URL=\${BITX_RELEASES_URL:-$PUBLIC}" "$(obj install.sh)" || fail "root install.sh defaults to the mirror"
grep -qF "'$PUBLIC'" "$(obj install.ps1)" || fail "root install.ps1 defaults to the mirror"
cmp -s "$ROOT/scripts/install.sh" "$(obj download/v1.0.0/install.sh)" || fail "versioned install.sh changed"
[ "$(diff "$ROOT/scripts/install.sh" "$(obj install.sh)" | grep -c '^[<>]')" = 2 ] || fail "root install.sh differs in more than its default URL"
ok "root installers default to the mirror (one line), versioned ones untouched"

# 2. curl <mirror>/install.sh | sh: no flags, no BITX_RELEASES_URL - latest read from the mirror, installed from it
case "$(uname -s)-$(uname -m)" in
  Darwin-*|Linux-x86_64|Linux-aarch64)
    mkdir -p "$T/home"
    curl -fsS "$PUBLIC/install.sh" | env -u BITX_RELEASES_URL -u BITX_VERSION HOME="$T/home" sh >"$T/out" 2>&1 || fail "install from the mirror"
    grep -q '^version=1.0.0$' "$T/home/.bitx/bin/.bitx-install" || fail "installed 1.0.0 (the mirror's latest)"
    grep -q "^source=$PUBLIC$" "$T/home/.bitx/bin/.bitx-install" || fail "installed from the mirror"
    [ "$("$T/home/.bitx/bin/bitx" --version)" = "bitx 1.0.0" ] || fail "the installed binary is 1.0.0's"
    ok "curl <mirror>/install.sh | sh installs the mirror's latest from the mirror"
    ;;
  *) echo "skip - no fake build for $(uname -s)-$(uname -m)" ;;
esac

# 3. a re-run: every versioned file skipped (identical), only the pointers written again
before=$(writes)
publish 1.0.0 "$T/rel-1.0.0" || fail "re-run 1.0.0"
[ "$(grep -c '^= download/v1.0.0/' "$T/out")" = 8 ] || fail "all 8 versioned files skipped as identical"
[ "$(sed -n "$((before + 1)),\$p" "$FAKE_GCS_LOG" | cut -d'|' -f1 | tr '\n' ' ')" = "install.sh install.ps1 latest " ] || fail "a re-run wrote more than the pointers"
ok "re-run: identical files skipped, nothing versioned rewritten"

# 4. a release on next: its files published, latest and the root installers left alone
assets 1.1.0 "$T/rel-1.1.0"
root_sh=$(sum "$(obj install.sh)")
publish 1.1.0 "$T/rel-1.1.0" BITX_DOWNLOADS_CHANNEL=next || fail "publish 1.1.0 on next"
[ -f "$(obj download/v1.1.0/SHA256SUMS)" ] || fail "1.1.0 published"
[ "$(cat "$(obj latest)")" = 1.0.0 ] || fail "next moved latest"
[ "$(sum "$(obj install.sh)")" = "$root_sh" ] || fail "next replaced the root install.sh"
grep -q "channel next" "$T/out" || fail "says the pointers were left alone"
ok "next: version published, latest and root installers untouched"

# 5. different bytes for a published version: refused, nothing written
assets 1.0.0 "$T/rel-1.0.0-changed" -changed
before=$(writes)
archive=$(obj download/v1.0.0/bitx-1.0.0-x86_64-unknown-linux-musl.tar.gz)
was=$(sum "$archive")
if publish 1.0.0 "$T/rel-1.0.0-changed"; then fail "changed bytes for 1.0.0 were published"; fi
grep -q "already published with different bytes" "$T/out" || fail "refusal message"
[ "$(writes)" = "$before" ] || fail "something was written"
[ "$(sum "$archive")" = "$was" ] || fail "the published archive changed"
ok "changed bytes for a published version refused, nothing written"

# 6. a local checksum mismatch: refused before any upload
assets 1.2.0 "$T/rel-1.2.0"
printf 'x' >>"$T/rel-1.2.0/install.ps1"
before=$(writes)
if publish 1.2.0 "$T/rel-1.2.0"; then fail "a checksum mismatch was published"; fi
grep -q "SHA256SUMS doesn't match" "$T/out" || fail "mismatch message"
[ "$(writes)" = "$before" ] || fail "something was written"
ok "local checksum mismatch refused before any upload"

# 7. no public URL yet: the version is published, the pointers aren't
assets 1.3.0 "$T/rel-1.3.0"
publish 1.3.0 "$T/rel-1.3.0" BITX_DOWNLOADS_URL= || fail "publish 1.3.0 without BITX_DOWNLOADS_URL"
[ -f "$(obj download/v1.3.0/SHA256SUMS)" ] || fail "1.3.0 published"
[ "$(cat "$(obj latest)")" = 1.0.0 ] || fail "latest moved without a public URL"
grep -q "BITX_DOWNLOADS_URL isn't set" "$T/out" || fail "says the pointers weren't updated"
ok "no BITX_DOWNLOADS_URL: version published, pointers untouched"

# 8. the fake bucket's IAM model itself: a versioned object can't be replaced even without a precondition
if PATH="$T/bin:$PATH" gcloud storage cp "$T/rel-1.3.0/SHA256SUMS" "gs://$BUCKET/download/v1.0.0/SHA256SUMS" >/dev/null 2>&1; then
  fail "the fake bucket let a versioned object be replaced"
fi
ok "a versioned object can't be replaced (the bucket's IAM model)"

echo "publish-downloads.sh: $pass passed"
