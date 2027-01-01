#!/bin/sh
# Version single source: repo-root VERSION. The root package.blood,
# any subpackage package.blood still present, and every compiled-in
# VERSION constant must equal it.
# Known exception: src/core/env.blood `version` default is the
# simulated production version the .version reply mirrors (Rust
# 1.1.1 semantics, golden corpus); it is reported, not enforced,
# until the effectful layer wires the real build version.
set -eu
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
V="$(tr -d ' \n' < VERSION)"
fail=0
for f in package.blood src/mtproto/package.blood src/panel/package.blood \
         src/panel_bot/package.blood mtproto-poc/package.blood; do
    [ -f "$f" ] || continue
    got="$(sed -n 's/.*version: "\([^"]*\)".*/\1/p' "$f" | head -1)"
    if [ "$got" != "$V" ]; then echo "MISMATCH $f: $got != $V"; fail=1; fi
done
for f in src/panel/main.blood src/panel_bot/logic.blood; do
    [ -f "$f" ] || continue
    got="$(sed -n 's/.*const VERSION: str = "\([^"]*\)".*/\1/p' "$f" | head -1)"
    if [ "$got" != "$V" ]; then echo "MISMATCH $f VERSION: $got != $V"; fail=1; fi
done
echo "version: $V (exception, simulated production reply: $(sed -n 's/.*version: str = "\([^"]*\)".*/\1/p' src/core/env.blood | head -1))"
[ "$fail" = 0 ] && echo "check_version: OK" || { echo "check_version: FAIL"; exit 1; }
