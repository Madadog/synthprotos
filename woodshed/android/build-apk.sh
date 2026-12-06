#!/usr/bin/env bash
# Build Woodshed for Android: target/android/woodshed.apk
#
# Needs the Android SDK (build-tools and a platform) and NDK, and the Rust
# targets for the ABIs built:
#
#   sdkmanager "platforms;android-35" "build-tools;35.0.0" "ndk;28.2.13676358"
#   rustup target add aarch64-linux-android
#
# Environment:
#   ANDROID_HOME      the SDK (default ~/Android/Sdk)
#   ANDROID_NDK_HOME  the NDK (default: the newest in $ANDROID_HOME/ndk)
#   ABIS              ABIs to build, default "arm64-v8a"; also x86_64, armeabi-v7a
#   PROFILE           release (default) or dev
#   KEYSTORE, KEYSTORE_PASS, KEY_ALIAS
#                     the key to sign with. Without them a debug key is made
#                     (or reused) at ~/.android/debug.keystore. Android only
#                     installs an update signed with the same key as the
#                     installed app, so keep one key for releases.
set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
crate=$(dirname "$here")
cd "$crate"

: "${ANDROID_HOME:=${ANDROID_SDK_ROOT:-$HOME/Android/Sdk}}"
newest() { ls -d "$@" 2>/dev/null | sort -V | tail -1; }
ndk=${ANDROID_NDK_HOME:-$(newest "$ANDROID_HOME"/ndk/*)}
build_tools=$(newest "$ANDROID_HOME"/build-tools/*)
platform=$(newest "$ANDROID_HOME"/platforms/android-*)
for need in "$ndk" "$build_tools" "$platform"; do
    if [ ! -d "$need" ]; then
        echo "Android SDK or NDK not found (ANDROID_HOME=$ANDROID_HOME); see the top of $0" >&2
        exit 1
    fi
done

min_sdk=26 # AAudio, which the audio output uses, arrived in Android 8.0.
target_sdk=34
abis=${ABIS:-arm64-v8a}
profile=${PROFILE:-release}
profile_dir=$([ "$profile" = dev ] && echo debug || echo "$profile")

case "$(uname -s)" in
    Darwin) host=darwin-x86_64 ;;
    *) host=linux-x86_64 ;;
esac
toolchain=$ndk/toolchains/llvm/prebuilt/$host/bin

# The version, from Cargo.toml: 1.2.3 becomes version code 10203.
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
IFS=. read -r major minor patch <<<"${version%%-*}"
version_code=$((major * 10000 + minor * 100 + patch))
version_code=$((version_code > 0 ? version_code : 1))

out=target/android
work=$out/work
rm -rf "$work"
mkdir -p "$work/lib"

for abi in $abis; do
    case $abi in
        arm64-v8a) triple=aarch64-linux-android clang=aarch64-linux-android ;;
        armeabi-v7a) triple=armv7-linux-androideabi clang=armv7a-linux-androideabi ;;
        x86_64) triple=x86_64-linux-android clang=x86_64-linux-android ;;
        x86) triple=i686-linux-android clang=i686-linux-android ;;
        *) echo "unknown ABI $abi" >&2; exit 1 ;;
    esac
    echo "== building $abi ($triple, $profile)"
    upper=$(echo "$triple" | tr 'a-z-' 'A-Z_')
    export "CARGO_TARGET_${upper}_LINKER=$toolchain/$clang$min_sdk-clang"
    export "CC_${triple//-/_}=$toolchain/$clang$min_sdk-clang"
    export "AR_${triple//-/_}=$toolchain/llvm-ar"
    # The library is an rlib for the desktop program; here it is the shared
    # object the activity loads. 16 KB pages are required from Android 15.
    RUSTFLAGS="${RUSTFLAGS:-} -C link-arg=-Wl,-z,max-page-size=16384" \
        cargo rustc --lib --profile "$profile" --target "$triple" --crate-type cdylib
    mkdir -p "$work/lib/$abi"
    "$toolchain/llvm-strip" --strip-unneeded -o "$work/lib/$abi/libwoodshed.so" "target/$triple/$profile_dir/libwoodshed.so"
done

echo "== packaging"
"$build_tools/aapt2" compile --dir "$here/res" -o "$work/res.zip"
"$build_tools/aapt2" link -o "$work/unsigned.apk" \
    -I "$platform/android.jar" \
    --manifest "$here/AndroidManifest.xml" \
    --min-sdk-version "$min_sdk" --target-sdk-version "$target_sdk" \
    --version-code "$version_code" --version-name "$version" \
    "$work/res.zip"
(cd "$work" && zip -q -r unsigned.apk lib)
"$build_tools/zipalign" -P 16 -f 4 "$work/unsigned.apk" "$work/aligned.apk"

if [ -z "${KEYSTORE:-}" ]; then
    KEYSTORE=$HOME/.android/debug.keystore
    KEYSTORE_PASS=android
    KEY_ALIAS=androiddebugkey
    if [ ! -f "$KEYSTORE" ]; then
        mkdir -p "$(dirname "$KEYSTORE")"
        keytool -genkeypair -keystore "$KEYSTORE" -storepass android -keypass android -alias androiddebugkey \
            -keyalg RSA -keysize 2048 -validity 10000 -dname "CN=Android Debug,O=Android,C=US" >/dev/null
    fi
fi
"$build_tools/apksigner" sign --ks "$KEYSTORE" --ks-pass "pass:$KEYSTORE_PASS" --ks-key-alias "${KEY_ALIAS:-androiddebugkey}" \
    --out "$out/woodshed.apk" "$work/aligned.apk"
"$build_tools/apksigner" verify "$out/woodshed.apk"
echo "== $out/woodshed.apk ($(du -h "$out/woodshed.apk" | cut -f1))"
