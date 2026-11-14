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

# where the app finds the program it has built in
program_env := "PROGRAM=" + target_dir / wasm_target / wasm_profile / "example_" + example + ".wasm PROGRAM_METADATA=" + justfile_directory() / "examples" / example / "metadata.json"

# Test the UI host, and the app headlessly with the counter built in (two on this machine sync too)
test-ui:
  cargo build --release -p example_counter --target {{wasm_target}}
  cargo test -p ribolita -p ribolita_common -p ribolita_node
  {{program_env}} cargo test -p app_core -p ribolita_app

# Run the desktop app with a program built in (its data under DATA_DIR, if set)
run-app example="counter":
  cargo build --release -p example_{{example}} --target {{wasm_target}}
  just example={{example}} _run-app

[private]
_run-app:
  {{program_env}} cargo run -p ribolita_app

# ABIs to build the Android library for, comma-separated (x86_64 for emulators)
android_abis := "arm64-v8a"
apk := "app/android/app/build/outputs/apk/debug/app-debug.apk"

# Build the Android APK (debug, with the Rust library in release) with a program built in
build-android example="counter":
  cd app/android && ./gradlew assembleDebug -Pexample={{example}} -Pabis={{android_abis}}
  @echo "APK: {{apk}}"

# Build the Android app, install it on every connected device and start it
run-android example="counter": (build-android example)
  #!/usr/bin/env bash
  set -euo pipefail
  for d in $(adb devices | awk 'NR > 1 && $2 == "device" {print $1}'); do
    adb -s "$d" install -r {{apk}}
    adb -s "$d" shell am start -n com.ribolita.app/ribolita.android.RibolitaActivity
  done

# Follow the Android app's log
android-logs:
  adb logcat -v color --pid=`adb shell pidof -s com.ribolita.app`
