example := "counter"
wasm_target := "wasm32-unknown-unknown"
wasm_profile := "release"
# where cargo builds to (it may be configured outside the repo)
target_dir := `cargo metadata --format-version 1 --no-deps | sed -E 's/.*"target_directory":"([^"]*)".*/\1/'`
wasm_path := target_dir / wasm_target / wasm_profile / "example_" + example + ".wasm"
data_dir := "./tmp/ribolita-test"

build:
  cargo build --release -p example_{{example}} --target {{wasm_target}}

build-cli:
  cargo build --release -p cli

run kind="increase" data="amount=1":
  mkdir -p {{data_dir}}
  cargo run -p cli -- --dir {{data_dir}} --filename {{wasm_path}} entry --kind {{kind}} --data {{data}}

# Run the program's UI in the terminal: prints its elements, reads commands from stdin
ui: build
  mkdir -p {{data_dir}}
  cargo run -p cli -- --dir {{data_dir}} --filename {{wasm_path}} ui

# Test the UI host, and the app's Rust side headlessly with the counter built in
test-ui:
  cargo build --release -p example_counter --target {{wasm_target}}
  cargo test -p ribolita -p ribolita_common
  PROGRAM={{target_dir}}/{{wasm_target}}/{{wasm_profile}}/example_counter.wasm PROGRAM_METADATA=$PWD/examples/counter/metadata.json cargo test -p app_ffi

lib_ext := if os() == "macos" { "dylib" } else { "so" }
# where the Kotlin UI finds the bindings to the app's library
bindings_dir := "kotlin_app/composeApp/build/generated/uniffi"

# Generate the Kotlin bindings from a built libapp_ffi (any platform's: they're the same)
[private]
bindings lib:
  rm -rf {{bindings_dir}}
  cargo run -q -p app_ffi --features bindgen --bin uniffi-bindgen -- generate --no-format \
    --library {{lib}} --language kotlin --out-dir {{bindings_dir}}

# Build the app's Rust library with a program built in, and the Kotlin bindings to it
build-kotlin example="counter":
  #!/usr/bin/env fish
  cargo build --release -p example_{{example}} --target {{wasm_target}}; or exit 1
  set -x PROGRAM {{target_dir}}/{{wasm_target}}/{{wasm_profile}}/example_{{example}}.wasm
  set -x PROGRAM_METADATA (realpath "examples/{{example}}/metadata.json")
  cargo build --release -p app_ffi --lib; or exit 1
  just bindings {{target_dir}}/release/libapp_ffi.{{lib_ext}}

# Run the Kotlin app with a program built in
run-kotlin example="counter": (build-kotlin example)
  cd kotlin_app && ./gradlew run -PrustLib={{target_dir}}/release

# Test the Kotlin UI, drawing the counter through the real library
test-kotlin: (build-kotlin "counter")
  cd kotlin_app && ./gradlew desktopTest -PrustLib={{target_dir}}/release

android_sdk := env("ANDROID_HOME", "/opt/android-sdk")
ndk_version := "27.2.12479018"
# ABIs to build the library for, comma-separated (x86_64 for emulators)
android_abis := "arm64-v8a"
jni_libs := "kotlin_app/androidApp/src/main/jniLibs"

# Build the Android APK (debug) with a program built in
build-android example="counter":
  #!/usr/bin/env fish
  cargo build --release -p example_{{example}} --target {{wasm_target}}; or exit 1
  set -x PROGRAM {{target_dir}}/{{wasm_target}}/{{wasm_profile}}/example_{{example}}.wasm
  set -x PROGRAM_METADATA (realpath "examples/{{example}}/metadata.json")
  set -x ANDROID_HOME {{android_sdk}}
  set -x ANDROID_NDK_HOME {{android_sdk}}/ndk/{{ndk_version}}
  rm -rf {{jni_libs}}
  cargo ndk -t {{replace(android_abis, ",", " -t ")}} -o {{jni_libs}} build --release -p app_ffi --lib; or exit 1
  # cargo-ndk copies whatever other libraries it finds next to it, which nothing loads
  find {{jni_libs}} -name '*.so' -not -name libapp_ffi.so -delete
  set -l libs (find {{jni_libs}} -name libapp_ffi.so)
  just bindings $libs[1]; or exit 1
  # after the bindings, which are generated from the symbols this drops
  $ANDROID_NDK_HOME/toolchains/llvm/prebuilt/*/bin/llvm-strip --strip-unneeded $libs; or exit 1
  cd kotlin_app; and ./gradlew :androidApp:assembleDebug; or exit 1
  echo "APK: kotlin_app/androidApp/build/outputs/apk/debug/androidApp-debug.apk"

# Build the Android app and install it on the connected device, then start it
run-android example="counter": (build-android example)
  adb install -r kotlin_app/androidApp/build/outputs/apk/debug/androidApp-debug.apk
  adb shell am start -n com.ribolita.app/ribolita.android.MainActivity
