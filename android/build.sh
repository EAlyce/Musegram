#!/bin/bash
# Build Musegram App APK (arm64-v8a only).
# Requires: JDK 17, Android SDK (newest installed build-tools/platform; targetSdk 36), clang, zip, curl.
# Env: ANDROID_SDK (default $ANDROID_HOME or ~/Android/Sdk), KEYSTORE, KEYSTORE_PASS.
#
# Full FFmpeg: dev.ffmpegkit-maintained:ffmpeg-kit-full-gpl (maintained fork of
# the retired com.arthenica ffmpeg-kit; same com.arthenica.ffmpegkit API).
# full-gpl = all external libraries incl. x264/x265/libass/vid.stab, GPL-3.0.
# The AAR is downloaded at build time (pinned version + sha256, cached in
# build-cache/) and is NOT committed to the repo. Only jni/arm64-v8a/*.so are
# packaged. smart-exception-java is FFmpegKit's runtime dependency.
set -euo pipefail
cd "$(dirname "$0")"
SDK="${ANDROID_SDK:-${ANDROID_HOME:-$HOME/Android/Sdk}}"
# compileSdk: newest installed platform (37 > targetSdk 36 in manifest);
# build-tools: newest installed. Falls back to 34-era layout.
BT="$(ls -d "$SDK"/build-tools/*/ 2>/dev/null | sort -V | tail -1)"; BT="${BT%/}"
ANDROID_JAR="$(ls "$SDK"/platforms/android-*/android.jar 2>/dev/null | sort -V | tail -1)"
[ -n "$BT" ] && [ -n "$ANDROID_JAR" ] || { echo "Android SDK build-tools/platform not found under $SDK" >&2; exit 1; }
echo "SDK: $BT / $ANDROID_JAR"
KEYSTORE="${KEYSTORE:-debug.keystore}"
KEYSTORE_PASS="${KEYSTORE_PASS:-android}"
# APK version format: Musegram-<musegram-version>_<YYYYMMDDHHmm>.apk (Asia/Shanghai)
VERSION="$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' ../package.json | head -1)"
[ -n "$VERSION" ] || VERSION="$(grep -o 'android:versionName="[^"]*"' AndroidManifest.xml | cut -d'"' -f2)"
BUILD_TS="${BUILD_TS:-$(TZ=Asia/Shanghai date +%Y%m%d%H%M)}"
# 统一版本规则见 docs/VERSIONING.md：主版本跟仓库 package.json，
# 小版本为构建时间；versionName 与文件名逐字一致，versionCode 由
# BUILD_TS 确定性推导（分钟级 Unix 时间戳），三者永远对得上。
echo "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || { echo "主版本不是 SemVer: $VERSION" >&2; exit 1; }
echo "$BUILD_TS" | grep -Eq '^[0-9]{12}$' || { echo "BUILD_TS 必须是年月日时分 12 位: $BUILD_TS" >&2; exit 1; }
VERSION_NAME="${VERSION}_${BUILD_TS}"
VERSION_CODE="$(( $(TZ=Asia/Shanghai date -d "${BUILD_TS:0:4}-${BUILD_TS:4:2}-${BUILD_TS:6:2} ${BUILD_TS:8:2}:${BUILD_TS:10:2}" +%s) / 60 ))"
echo "Musegram $VERSION_NAME (versionCode $VERSION_CODE)"

FFMPEGKIT_VERSION="8.1.9"
FFMPEGKIT_AAR="ffmpeg-kit-full-gpl-${FFMPEGKIT_VERSION}.aar"
FFMPEGKIT_URL="https://repo1.maven.org/maven2/dev/ffmpegkit-maintained/ffmpeg-kit-full-gpl/${FFMPEGKIT_VERSION}/${FFMPEGKIT_AAR}"
FFMPEGKIT_SHA256="72094919ac812598ec3f77ba2631e5b2dbd50b1daa98dfa64e9fc565f2b52ede"
SMARTEX_VERSION="0.2.1"
SMARTEX_JAR="smart-exception-java-${SMARTEX_VERSION}.jar"
SMARTEX_URL="https://repo1.maven.org/maven2/com/arthenica/smart-exception-java/${SMARTEX_VERSION}/${SMARTEX_JAR}"
SMARTEX_SHA256="5b96aaa5f191dedbef72fb0c38f1a2b01807920afc0d92a75a2acd6e0cc7703c"
SMARTCOMMON_JAR="smart-exception-common-${SMARTEX_VERSION}.jar"
SMARTCOMMON_URL="https://repo1.maven.org/maven2/com/arthenica/smart-exception-common/${SMARTEX_VERSION}/${SMARTCOMMON_JAR}"
SMARTCOMMON_SHA256="1cad0fb4dfa01755a014331b5ed199281d2c3fab5aca5c9d7abd0b41d0ec3f7b"

fetch_pinned() { # url file sha256
  mkdir -p build-cache
  if [ ! -f "build-cache/$2" ] || ! echo "$3  build-cache/$2" | sha256sum -c - >/dev/null 2>&1; then
    echo "Downloading $2"
    curl -fL --retry 3 -o "build-cache/$2.tmp" "$1"
    echo "$3  build-cache/$2.tmp" | sha256sum -c -
    mv "build-cache/$2.tmp" "build-cache/$2"
  fi
}
fetch_pinned "$FFMPEGKIT_URL" "$FFMPEGKIT_AAR" "$FFMPEGKIT_SHA256"
fetch_pinned "$SMARTEX_URL" "$SMARTEX_JAR" "$SMARTEX_SHA256"
fetch_pinned "$SMARTCOMMON_URL" "$SMARTCOMMON_JAR" "$SMARTCOMMON_SHA256"

rm -rf build && mkdir -p build/gen build/classes build/dex build/lib/arm64-v8a build/ffmpeg
sed -e "s/android:versionCode=\"[^\"]*\"/android:versionCode=\"$VERSION_CODE\"/" \
    -e "s/android:versionName=\"[^\"]*\"/android:versionName=\"$VERSION_NAME\"/" \
    AndroidManifest.xml > build/AndroidManifest.xml
"$BT/aapt2" compile --dir res -o build/res.zip
"$BT/aapt2" link -o build/unsigned.apk -I "$ANDROID_JAR" \
  --no-version-vectors --no-version-transitions --manifest build/AndroidManifest.xml --java build/gen build/res.zip

# FFmpeg: classes.jar + arm64-v8a native libs only (x86_64 dropped for size)
unzip -o -q "build-cache/$FFMPEGKIT_AAR" classes.jar 'jni/arm64-v8a/*.so' -d build/ffmpeg
cp build/ffmpeg/jni/arm64-v8a/*.so build/lib/arm64-v8a/

find src -name '*.java' > build/sources.txt
javac -g:none -encoding UTF-8 -source 17 -target 17 \
  -cp "$ANDROID_JAR:build/ffmpeg/classes.jar" \
  -d build/classes @build/sources.txt
"$BT/d8" --release --lib "$ANDROID_JAR" --output build/dex \
  build/classes/com/ar/musegram/*.class \
  build/ffmpeg/classes.jar "build-cache/$SMARTEX_JAR" "build-cache/$SMARTCOMMON_JAR"

# arm64-v8a only marker lib: restricts install to arm64 devices
echo 'int musegram_abi_marker(void){return 64;}' > build/marker.c
clang -Os -ffunction-sections -fdata-sections --target=aarch64-linux-android26 -shared -nostdlib -Wl,--gc-sections -s \
  -o build/lib/arm64-v8a/libmusegram.so build/marker.c

cp build/dex/classes.dex build/classes.dex
(cd build && zip -q -9 unsigned.apk classes.dex lib/arm64-v8a/*.so)
"$BT/zipalign" -f -p 4 build/unsigned.apk build/aligned.apk

if [ ! -f "$KEYSTORE" ]; then
  keytool -genkeypair -keystore "$KEYSTORE" -storepass "$KEYSTORE_PASS" \
    -keypass "$KEYSTORE_PASS" -alias musegram -keyalg RSA -keysize 2048 \
    -validity 10000 -dname "CN=Musegram" >/dev/null 2>&1
fi
OUT="Musegram-${VERSION_NAME}.apk"
"$BT/apksigner" sign --ks "$KEYSTORE" --ks-pass "pass:$KEYSTORE_PASS" \
  --key-pass "pass:$KEYSTORE_PASS" --out "$OUT" build/aligned.apk
"$BT/apksigner" verify "$OUT"
echo "Built $OUT ($(stat -c%s "$OUT") bytes)"
