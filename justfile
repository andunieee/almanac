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

# Test the UI host, and the app headlessly with the counter example, which the tests build
test-ui:
  cargo test -p ribolita -p ribolita_common -p ribolita_node
  cargo test -p app_core -p ribolita_app

# Build every example program, to found ledgers with or add to them
examples:
  cargo build --release --target {{wasm_target}} $(ls examples | sed 's/^/-p example_/')
  @ls {{target_dir}}/{{wasm_target}}/{{wasm_profile}}/example_*.wasm

# Run the desktop app (its data under DATA_DIR, if set)
run-app:
  cargo run -p ribolita_app

# ABIs to build the Android library for, comma-separated (x86_64 for emulators)
android_abis := "arm64-v8a"
apk := "app/android/app/build/outputs/apk/debug/app-debug.apk"

# Build the Android APK (debug, with the Rust library in release)
build-android:
  cd app/android && ./gradlew assembleDebug -Pabis={{android_abis}}
  @echo "APK: {{apk}}"

# Copy the example programs to every connected device's Download folder, to pick them in the app
push-examples: examples
  #!/usr/bin/env bash
  set -euo pipefail
  for d in $(adb devices | awk 'NR > 1 && $2 == "device" {print $1}'); do
    for wasm in {{target_dir}}/{{wasm_target}}/{{wasm_profile}}/example_*.wasm; do
      name=$(basename "$wasm" .wasm)
      adb -s "$d" push "$wasm" "/sdcard/Download/${name#example_}.wasm"
    done
  done

# Build the Android app, install it on every connected device and start it
run-android: build-android
  #!/usr/bin/env bash
  set -euo pipefail
  for d in $(adb devices | awk 'NR > 1 && $2 == "device" {print $1}'); do
    adb -s "$d" install -r {{apk}}
    adb -s "$d" shell am start -n com.ribolita.app/ribolita.android.RibolitaActivity
  done

# Follow the Android app's log
android-logs:
  adb logcat -v color --pid=`adb shell pidof -s com.ribolita.app`
