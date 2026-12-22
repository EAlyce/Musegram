#!/bin/bash
# Build Musegram App APK (arm64-v8a only).
# Requires: JDK 17, Android SDK build-tools 34 + platform android-34, clang, zip.
# Env: ANDROID_SDK (default $ANDROID_HOME or ~/Android/Sdk), KEYSTORE, KEYSTORE_PASS.
set -euo pipefail
cd "$(dirname "$0")"
SDK="${ANDROID_SDK:-${ANDROID_HOME:-$HOME/Android/Sdk}}"
BT="$SDK/build-tools/34.0.0"
ANDROID_JAR="$SDK/platforms/android-34/android.jar"
KEYSTORE="${KEYSTORE:-debug.keystore}"
KEYSTORE_PASS="${KEYSTORE_PASS:-android}"
# APK version format: Musegram-<musegram-version>_<YYYYMMDDHHmm>.apk (Asia/Shanghai)
VERSION="$(sed -n 's/.*"version"[[:space:]]*:[[:space:]]*"\([^"]*\)".*/\1/p' ../package.json | head -1)"
[ -n "$VERSION" ] || VERSION="$(grep -o 'android:versionName="[^"]*"' AndroidManifest.xml | cut -d'"' -f2)"
BUILD_TS="${BUILD_TS:-$(TZ=Asia/Shanghai date +%Y%m%d%H%M)}"
VERSION_NAME="${VERSION}_${BUILD_TS}"
VERSION_CODE="$(( $(date +%s) / 60 ))"

rm -rf build && mkdir -p build/gen build/classes build/dex build/lib/arm64-v8a
sed -e "s/android:versionCode=\"[^\"]*\"/android:versionCode=\"$VERSION_CODE\"/" \
    -e "s/android:versionName=\"[^\"]*\"/android:versionName=\"$VERSION_NAME\"/" \
    AndroidManifest.xml > build/AndroidManifest.xml
"$BT/aapt2" compile --dir res -o build/res.zip
"$BT/aapt2" link -o build/unsigned.apk -I "$ANDROID_JAR" \
  --no-version-vectors --no-version-transitions --manifest build/AndroidManifest.xml --java build/gen build/res.zip
find src -name '*.java' > build/sources.txt
javac -g:none -encoding UTF-8 -source 17 -target 17 -cp "$ANDROID_JAR" \
  -d build/classes @build/sources.txt
"$BT/d8" --release --lib "$ANDROID_JAR" --output build/dex build/classes/com/ar/musegram/*.class

# arm64-v8a only marker lib: restricts install to arm64 devices
echo 'int musegram_abi_marker(void){return 64;}' > build/marker.c
clang -Os -ffunction-sections -fdata-sections --target=aarch64-linux-android26 -shared -nostdlib -Wl,--gc-sections -s \
  -o build/lib/arm64-v8a/libmusegram.so build/marker.c

cp build/dex/classes.dex build/classes.dex
(cd build && zip -q -9 unsigned.apk classes.dex lib/arm64-v8a/libmusegram.so)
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
echo "Built $OUT"
