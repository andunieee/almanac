#!/usr/bin/env bash
# Builds the app's Rust library (the Freya UI and app_core, crate bin/app/) for Android with cargo-ndk
# into app/src/main/jniLibs, and copies blew's Kotlin Bluetooth layer (it ships inside the crate)
# next to the app. Run by Gradle; usable by hand too:
#   ./build-native.sh [debug|release] [abi ...]      (default: release arm64-v8a)
set -euo pipefail
cd "$(dirname "$0")"
profile=${1:-release}; shift || true
abis=("${@:-arm64-v8a}")
export ANDROID_HOME=${ANDROID_HOME:-/opt/android-sdk}
export ANDROID_NDK_HOME=${ANDROID_NDK_HOME:-$ANDROID_HOME/ndk/27.2.12479018}
# Freya's mundy (the system's light/dark preference) compiles a little Java against it.
export ANDROID_JAR=${ANDROID_JAR:-$(ls -d "$ANDROID_HOME"/platforms/android-*/android.jar | sort -V | tail -1)}

if ! command -v cargo-ndk >/dev/null; then
    echo "cargo-ndk is not installed; install it with: cargo install cargo-ndk" >&2
    exit 1
fi

repo=$(cd ../../.. && pwd)

out=app/src/main/jniLibs
targets=(); for abi in "${abis[@]}"; do targets+=(-t "$abi"); done
flags=(); [ "$profile" = release ] && flags+=(--release)
rm -rf "$out"
# Freya's skia compiles against API 26 (freya-skia-bindings hardcodes -D__ANDROID_API__=26). Keep
# this in step with minSdk in app/build.gradle.kts.
(cd "$repo" && cargo ndk "${targets[@]}" -P 26 -o "bin/app/android/$out" build -p rigatonn_app --lib "${flags[@]}")
# cargo-ndk copies every cdylib of the build; the app only loads its own
find "$out" -name '*.so' ! -name librigatonn_app.so -delete
"$ANDROID_NDK_HOME"/toolchains/llvm/prebuilt/*/bin/llvm-strip --strip-unneeded "$out"/*/librigatonn_app.so

# blew's Android Bluetooth layer is Kotlin shipped inside the crate; compile it into the app
# (minus the Tauri plugin class, which nothing else references)
blew_dir=$(cd "$repo" && cargo metadata --format-version 1 | python3 -c 'import json,sys; print(next(p["manifest_path"] for p in json.load(sys.stdin)["packages"] if p["name"]=="blew").rsplit("/",1)[0])')
rm -rf app/blew-kt && mkdir -p app/blew-kt
cp -r "$blew_dir/android/src/main/java/." app/blew-kt/
find app/blew-kt -name BlewPlugin.kt -delete
