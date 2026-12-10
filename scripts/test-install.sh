#!/bin/bash
# test-install.sh BITX_BINARY: runs scripts/install.sh against a fake release served on loopback (an archive of
# BITX_BINARY and SHA256SUMS, laid out like GitHub's releases), with HOME and the install dirs in a temp dir.
# Checks: install, upgrade in place, latest through the releases/latest redirect, a checksum mismatch refused, an
# unknown arch's error, the PATH line (and --modify-path), an npm install of bitx warned about, wget instead of curl,
# a mirror without the redirect (its releases/latest a file holding the version).
# Needs python3 (the server). INSTALL_SH_SHELL=dash runs install.sh with another shell (default sh). CI runs it after building bitx; locally: scripts/test-install.sh target/release/bit
set -euo pipefail
BIN=$(cd "$(dirname "${1:?usage: test-install.sh BITX_BINARY}")" && pwd)/$(basename "$1")
ROOT=$(cd "$(dirname "$0")/.." && pwd)
INSTALL_SH=$ROOT/scripts/install.sh
T=$(mktemp -d "${TMPDIR:-/tmp}/bitx-install-test.XXXXXX")
SERVER=
cleanup() { if [ -n "$SERVER" ]; then kill "$SERVER" 2>/dev/null || true; wait "$SERVER" 2>/dev/null || true; fi; rm -rf "$T"; }
trap cleanup EXIT

case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) target=aarch64-apple-darwin ;;
  Darwin-x86_64) target=x86_64-apple-darwin ;;
  Linux-x86_64) target=x86_64-unknown-linux-musl ;;
  Linux-aarch64) target=aarch64-unknown-linux-musl ;;
  *) echo "skipped: no bitx build for $(uname -s)-$(uname -m)"; exit 0 ;;
esac
# (under Rosetta the script picks the arm64 build)
if [ "$target" = x86_64-apple-darwin ] && [ "$(sysctl -n sysctl.proc_translated 2>/dev/null || true)" = 1 ]; then target=aarch64-apple-darwin; fi

# --- the fake releases: 1.0.0 and 1.1.0 (good), 6.6.6 (SHA256SUMS doesn't match its archive) ---------------------
if command -v sha256sum >/dev/null; then sum() { sha256sum "$@"; }; else sum() { shasum -a 256 "$@"; }; fi
rel() {
  local v=$1 d=$T/www/releases/download/v$1
  mkdir -p "$d" "$T/stage-$v"
  cp "$BIN" "$T/stage-$v/bitx" && cp "$ROOT/LICENSE" "$ROOT/README.md" "$T/stage-$v/"
  tar -C "$T/stage-$v" -czf "$d/bitx-$v-$target.tar.gz" bitx LICENSE README.md
  (cd "$d" && sum "bitx-$v-$target.tar.gz" >SHA256SUMS)
}
rel 1.0.0
rel 1.1.0
rel 6.6.6
sed -i.bak 's/^[0-9a-f]\{8\}/00000000/' "$T/www/releases/download/v6.6.6/SHA256SUMS"

cat >"$T/server.py" <<'EOF'
import http.server, os, sys
root, latest, portfile = sys.argv[1], sys.argv[2], sys.argv[3]
class H(http.server.SimpleHTTPRequestHandler):
    def __init__(self, *a, **k): super().__init__(*a, directory=root, **k)
    def log_message(self, *a): pass
    def route(self):
        if self.path == "/releases/latest":
            self.send_response(302); self.send_header("Location", "http://127.0.0.1:%d/releases/tag/v%s" % (self.server.server_port, latest))
            self.send_header("Content-Length", "0"); self.end_headers(); return True
        if self.path.startswith("/releases/tag/"):
            self.send_response(200); self.send_header("Content-Length", "2"); self.end_headers()
            if self.command == "GET": self.wfile.write(b"ok")
            return True
        return False
    def do_GET(self):
        if not self.route(): super().do_GET()
    def do_HEAD(self):
        if not self.route(): super().do_HEAD()
s = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
open(portfile + ".tmp", "w").write(str(s.server_port)); os.rename(portfile + ".tmp", portfile)
s.serve_forever()
EOF
python3 -I "$T/server.py" "$T/www" 1.1.0 "$T/port" &
SERVER=$!
# (up to 30s: a macOS runner's first python3 can take past 5s)
for _ in $(seq 300); do [ -f "$T/port" ] && break; kill -0 "$SERVER" 2>/dev/null || break; sleep 0.1; done
[ -f "$T/port" ] || { echo "the fake release server didn't start (python3 -I $T/server.py)" >&2; exit 1; }
port=$(cat "$T/port")
export BITX_RELEASES_URL="http://127.0.0.1:$port/releases"

export HOME=$T/home
mkdir -p "$HOME"
unset BITX_VERSION BITX_INSTALL_DIR BITX_MODIFY_PATH BITX_QUIET
BASE_PATH=/usr/bin:/bin:/usr/sbin:/sbin
pass=0
ok() { pass=$((pass + 1)); echo "ok - $*"; }
fail() { echo "FAIL - $*" >&2; [ -f "$T/out" ] && sed 's/^/    /' "$T/out" >&2; exit 1; }
# the shell that runs install.sh, found once: a case's restricted PATH (the wget-only one) doesn't have every shell
SH_BIN=$(command -v "${INSTALL_SH_SHELL:-sh}") || { echo "FAIL - no ${INSTALL_SH_SHELL:-sh} on PATH" >&2; exit 1; }
# (`RUN_PATH=x run` keeps RUN_PATH set after the call in some shells - bash's POSIX mode, macOS's sh - so run clears
# both, and each case's setting stays its own)
run() {
  PATH=${RUN_PATH:-$BASE_PATH} SHELL=${RUN_SHELL:-/bin/zsh} "$SH_BIN" "$INSTALL_SH" "$@" >"$T/out" 2>&1
  status=$?
  unset RUN_PATH RUN_SHELL
  return $status
}
DIR=$HOME/.bitx/bin

# 1. install a given version into the default dir; not on PATH: one line says how to add it
run --version 1.0.0 || fail "install 1.0.0"
[ -x "$DIR/bitx" ] || fail "no $DIR/bitx"
"$DIR/bitx" --version >/dev/null || fail "installed bitx doesn't run"
grep -q '^version=1.0.0$' "$DIR/.bitx-install" || fail "marker records 1.0.0"
grep -q '^method=installer$' "$DIR/.bitx-install" || fail "marker records the method"
grep -qF "to use bitx, add it to PATH (in $HOME/.zshrc): export PATH=\"$DIR:\$PATH\"" "$T/out" || fail "PATH line (zsh)"
[ "$(grep -c 'add it to PATH' "$T/out")" = 1 ] || fail "exactly one PATH line"
[ ! -e "$HOME/.zshrc" ] || fail "an rc file was written without --modify-path"
[ -z "$(find "$DIR" -mindepth 1 ! -name bitx ! -name .bitx-install)" ] || fail "leftovers in $DIR: $(find "$DIR" -mindepth 1)"
ok "installs 1.0.0, prints the PATH line, edits no rc file"

# 2. a second run (latest, through the releases/latest redirect) upgrades in place; on PATH: no PATH line
ln "$DIR/bitx" "$T/bitx-1.0.0"   # (a second link to the old file: a rename leaves it apart)
RUN_PATH=$DIR:$BASE_PATH run || fail "upgrade to latest"
grep -q '^version=1.1.0$' "$DIR/.bitx-install" || fail "latest resolved to 1.1.0"
grep -q '^upgraded: ' "$T/out" || fail "says upgraded"
! grep -q 'add it to PATH' "$T/out" || fail "PATH line printed though the dir is on PATH"
[ ! "$DIR/bitx" -ef "$T/bitx-1.0.0" ] || fail "binary replaced by a rename (new file)"
ok "second run upgrades in place to the latest release (redirect)"

# 3. a checksum mismatch is refused, and the installed binary stays
before=$(sum "$DIR/bitx" | awk '{print $1}')
if run --version 6.6.6; then fail "a checksum mismatch was installed"; fi
grep -q 'checksum mismatch' "$T/out" || fail "mismatch message"
[ "$(sum "$DIR/bitx" | awk '{print $1}')" = "$before" ] || fail "installed bitx changed"
grep -q '^version=1.1.0$' "$DIR/.bitx-install" || fail "marker changed"
ok "checksum mismatch refused, nothing installed"

# 4. an unknown arch: a clear error
mkdir -p "$T/fake-uname"
cat >"$T/fake-uname/uname" <<'EOF'
#!/bin/sh
case $1 in -m) echo riscv64 ;; *) echo Linux ;; esac
EOF
chmod +x "$T/fake-uname/uname"
if RUN_PATH=$T/fake-uname:$BASE_PATH run --version 1.0.0; then fail "riscv64 installed"; fi
grep -q 'no build for Linux on riscv64' "$T/out" || fail "unknown arch message"
ok "unknown arch: clear error"

# 5. an unknown version: a clear error
if run --version 9.9.9; then fail "9.9.9 installed"; fi
grep -q "couldn't download .*v9.9.9/SHA256SUMS" "$T/out" || fail "unknown version message"
ok "unknown version: clear error"

# 6. --dir, --modify-path (bash), --quiet; a rerun doesn't add the line twice
D2=$T/custom/bin
RUN_SHELL=/bin/bash run --version 1.0.0 --dir "$D2" --modify-path --quiet || fail "--dir --modify-path"
[ -x "$D2/bitx" ] || fail "no $D2/bitx"
rc=$HOME/.bashrc; [ "$(uname -s)" = Darwin ] && rc=$HOME/.bash_profile
grep -qF "export PATH=\"$D2:\$PATH\"" "$rc" || fail "rc file has the PATH line"
[ ! -s "$T/out" ] || fail "--quiet printed: $(cat "$T/out")"
RUN_SHELL=/bin/bash run --version 1.0.0 --dir "$D2" --modify-path || fail "rerun --modify-path"
[ "$(grep -cF "$D2" "$rc")" = 1 ] || fail "PATH line added twice"
grep -q '^already up to date: ' "$T/out" || fail "a rerun of the same version says already up to date"
ok "--dir, --modify-path (once), --quiet"

# 7. an npm install of bitx first on PATH: left alone, and warned about
NPM=$T/npm-prefix
mkdir -p "$NPM/lib/node_modules/@cocycles/bitx/bin" "$NPM/bin"
printf '#!/usr/bin/env node\n' >"$NPM/lib/node_modules/@cocycles/bitx/bin/bitx.js"
chmod +x "$NPM/lib/node_modules/@cocycles/bitx/bin/bitx.js"
ln -s ../lib/node_modules/@cocycles/bitx/bin/bitx.js "$NPM/bin/bitx"
RUN_PATH=$NPM/bin:$DIR:$BASE_PATH run --version 1.1.0 || fail "install with npm's bitx on PATH"
grep -q "warning: bitx from npm ($NPM/bin/bitx) comes first on PATH" "$T/out" || fail "npm-first warning"
[ -L "$NPM/bin/bitx" ] || fail "npm's bitx touched"
RUN_PATH=$DIR:$NPM/bin:$BASE_PATH run --version 1.1.0 || fail "install with npm's bitx later on PATH"
grep -q "warning: bitx from npm is installed too ($NPM/bin/bitx); $DIR/bitx comes first" "$T/out" || fail "npm-second warning"
ok "npm install left alone, which one wins is said"

# 8. wget instead of curl
if command -v wget >/dev/null; then
  W=$T/wget-only
  mkdir -p "$W"
  for t in sh uname awk sed tar gzip mkdir mktemp rm cp mv chmod grep dd basename dirname tr cat sysctl sha256sum shasum perl wget ls; do
    p=$(PATH=$BASE_PATH:/opt/homebrew/bin:/usr/local/bin command -v "$t" || true)
    [ -n "$p" ] && ln -s "$p" "$W/$t"
  done
  [ ! -e "$W/curl" ] || fail "curl in the wget-only PATH"
  RUN_PATH=$W run --dir "$T/wget/bin" || fail "install with wget"
  grep -q '^version=1.1.0$' "$T/wget/bin/.bitx-install" || fail "wget: latest resolved to 1.1.0"
  ok "wget: installs the latest"
else
  echo "skip - wget not installed"
fi

# 9. a mirror without GitHub's redirect (get.bit.dev): its releases/latest is a file holding the version
mkdir -p "$T/www/mirror"
cp -R "$T/www/releases/download" "$T/www/mirror/download"
printf '1.0.0\n' >"$T/www/mirror/latest"
github_releases=$BITX_RELEASES_URL
export BITX_RELEASES_URL="http://127.0.0.1:$port/mirror"
run --dir "$T/mirror/bin" || fail "install the latest from a mirror"
grep -q '^version=1.0.0$' "$T/mirror/bin/.bitx-install" || fail "mirror: latest read from its latest file (1.0.0)"
grep -q "^source=$BITX_RELEASES_URL$" "$T/mirror/bin/.bitx-install" || fail "mirror: installed from it"
rm "$T/www/mirror/latest"
if run --dir "$T/mirror2/bin"; then fail "installed with no latest on the mirror"; fi
grep -q "couldn't find the latest bitx release at $BITX_RELEASES_URL/latest" "$T/out" || fail "mirror without latest: clear error"
export BITX_RELEASES_URL=$github_releases
ok "mirror: latest read from its latest file; without one, a clear error"

# 10. no temp files left behind
[ -z "$(find "${TMPDIR:-/tmp}" -maxdepth 1 -name 'bitx-install.*' -newer "$T/port" 2>/dev/null)" ] || fail "temp dirs left behind"
ok "temp files cleaned up"

echo "install.sh: $pass passed"
