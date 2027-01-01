#!/bin/sh
# Release rehearsal build: four aarch64 binaries + install.sh +
# SHA256SUMS into dist/musegram-blood-<VERSION>-linux-aarch64/.
# Build only; publishes nothing. Run on the target-arch host with
# the pinned toolchain (toolchain.lock):
#   BLOOD_BIN=/path/to/blood BLOOD_CC=/usr/bin/clang-19 tools/build_release.sh
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
V="$(tr -d ' \n' < VERSION)"
BLOOD_BIN="${BLOOD_BIN:-blood}"
export BLOOD_CC="${BLOOD_CC:-/usr/bin/clang-19}"
tools/check_version.sh
tools/desensitize_scan.sh
OUT="dist/musegram-blood-$V-linux-aarch64"
rm -rf "$OUT"; mkdir -p "$OUT"
build() { # name dir
    echo "build $1"
    (cd "$2" && "$BLOOD_BIN" build -o "$ROOT/$OUT/$1")
}
if [ -f src/panel/package.blood ]; then
    build musegram-blood-core .
    build musegram-blood-mtproto src/mtproto
    build musegram-blood-panel src/panel
    build musegram-blood-panel-bot src/panel_bot
else
    # Merged single-package layout: one binary, installed under the
    # same four names so install.sh and service units stay stable.
    build musegram-blood-core .
    for b in musegram-blood-mtproto musegram-blood-panel musegram-blood-panel-bot; do
        cp "$OUT/musegram-blood-core" "$OUT/$b"
    done
fi
cp install.sh LICENSE THIRD_PARTY.md VERSION "$OUT/"
mkdir -p "$OUT/webapp"
cp src/panel/webapp/index.html src/panel/webapp/app.js \
   src/panel/webapp/styles.css src/panel/webapp/sw.js \
   src/panel/webapp/logo-circle.png "$OUT/webapp/"
cp src/panel/config.example.json "$OUT/panel-config.example.json"
cp src/panel_bot/config.example.json "$OUT/panel-bot-config.example.json"
(cd "$OUT" && sha256sum musegram-blood-* install.sh > SHA256SUMS && cat SHA256SUMS)
file "$OUT"/musegram-blood-* 2>/dev/null || true
echo "release rehearsal artifact: $OUT (not published)"
