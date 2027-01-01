#!/bin/sh
# Musegram Blood installer (release rehearsal layout).
#
# Zero-config default path: install into $MUSEGRAM_HOME (default
# ~/musegram-blood), panel binds 127.0.0.1 only and is reached
# through the automatic tunnel the panel starts on first run; no
# domain, no public port, no account registration is required.
# A custom domain / public bind is an explicit opt-in afterwards
# (panel config publicBaseUrl + bindHost), never the default.
#
# Usage: ./install.sh [install-dir]
# Existing data under <install-dir>/data is never overwritten;
# binaries are replaced in place so a reinstall is an upgrade.
# This script does not log in to Telegram and does not start any
# service; first login is a separate, explicit step (see README).
set -eu
SRC="$(cd "$(dirname "$0")" && pwd)"
DEST="${1:-${MUSEGRAM_HOME:-$HOME/musegram-blood}}"
echo "installing Musegram Blood $(cat "$SRC/VERSION" 2>/dev/null || echo dev) -> $DEST"
mkdir -p "$DEST/bin" "$DEST/data/assets" "$DEST/webapp"
for b in musegram-blood-core musegram-blood-mtproto \
         musegram-blood-panel musegram-blood-panel-bot; do
    if [ -f "$SRC/$b" ]; then
        cp "$SRC/$b" "$DEST/bin/$b"; chmod +x "$DEST/bin/$b"
    else
        echo "missing binary: $b (build with tools/build_release.sh first)" >&2
        exit 1
    fi
done
cp "$SRC"/webapp/* "$DEST/webapp/" 2>/dev/null || true
# Example configs are copied only when no real config exists.
[ -f "$DEST/data/panel-config.json" ] || \
    cp "$SRC/panel-config.example.json" "$DEST/data/panel-config.example.json" 2>/dev/null || true
cat <<MSG
installed. Next steps (explicit, nothing was started):
  1. Panel (loopback + automatic tunnel by default):
       PANEL_ROOT=$DEST/data PANEL_CONFIG=$DEST/data/panel-config.json \\
         $DEST/bin/musegram-blood-panel
     First run generates its own session secret; open the tunnel
     URL it prints and set the owner id. No domain needed.
  2. Telegram login is separate and must not run while another
     Musegram instance holds the same session (no dual-open).
  3. Runtime data (session, plugin state, caches) lives under
     $DEST/data and is never part of a release artifact.
MSG
