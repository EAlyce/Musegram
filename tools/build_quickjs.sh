#!/bin/sh
# Build the pinned QuickJS static library used by the kitt shim into
# vendor/quickjs/{include,lib}. The checked-in libquickjs.a is built
# for the VPS (linux aarch64, clang-19); rerun this on the target
# host to rebuild for another arch. No system install: everything
# stays under the destination directory.
#
# Usage: tools/build_quickjs.sh [dest-dir]   (default vendor/quickjs)
set -eu
VERSION="2025-04-26"
URL="https://bellard.org/quickjs/quickjs-${VERSION}.tar.xz"
SHA256="2f20074c25166ef6f781f381c50d57b502cb85d470d639abccebbef7954c83bf"
CC="${CC:-clang-19}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DEST="${1:-$ROOT/vendor/quickjs}"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
curl -fsSL -o "$WORK/quickjs.tar.xz" "$URL"
echo "$SHA256  $WORK/quickjs.tar.xz" | sha256sum -c -
mkdir -p "$WORK/src" "$WORK/build" "$DEST/include" "$DEST/lib"
tar -xJf "$WORK/quickjs.tar.xz" -C "$WORK/src" --strip-components=1
for f in quickjs cutils dtoa libregexp libunicode; do
    "$CC" -O2 -std=c11 -D_GNU_SOURCE -DCONFIG_VERSION="\"$VERSION\"" \
        -c "$WORK/src/$f.c" -o "$WORK/build/$f.o"
done
ar rcs "$DEST/lib/libquickjs.a" "$WORK/build"/*.o
cp "$WORK/src/quickjs.h" "$DEST/include/quickjs.h"
echo "quickjs $VERSION -> $DEST/lib/libquickjs.a"
