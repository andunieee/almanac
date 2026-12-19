example := "counter"
wasm_target := "wasm32-unknown-unknown"
wasm_profile := "release"
# where cargo builds to (it may be configured outside the repo)
target_dir := `cargo metadata --format-version 1 --no-deps | sed -E 's/.*"target_directory":"([^"]*)".*/\1/'`
wasm_path := target_dir / wasm_target / wasm_profile / "state_" + example + ".wasm"
view_path := target_dir / wasm_target / wasm_profile / "view_" + example + ".wasm"
data_dir := "./tmp/almanac-test"

# Build the example's state module and its view
build:
  cargo build --release -p state_{{example}} -p view_{{example}} --target {{wasm_target}}

build-cli:
  cargo build --release -p almanac_cli

# A ledger running the example's state module and its view, in data_dir
ledger: build
  test -f {{data_dir}}/ledger.toml || cargo run -p almanac_cli -- init {{data_dir}}
  rm -f {{data_dir}}/*.rs
  cp {{wasm_path}} {{data_dir}}/state.wasm
  cp {{view_path}} {{data_dir}}/view_{{example}}.wasm
  cargo run -p almanac_cli -- -C {{data_dir}} apply

run kind="increase" data="amount=1": ledger
  cargo run -p almanac_cli -- -C {{data_dir}} add {{kind}} {{data}}

# Run the example's view in the terminal: prints its elements, reads commands from stdin
view: ledger
  cargo run -p almanac_cli -- -C {{data_dir}} view {{example}}

# Test the view host, and the app headlessly with the counter example, which the tests build
test-views:
  cargo test -p almanac -p almanac_common -p almanac_node
  cargo test -p almanac_app_core -p almanac_app

# Build every example state module, to found ledgers with, and their views and schemas, to add to
# them
examples:
  cargo build --release --target {{wasm_target}} $(ls wasm/states | sed 's/^/-p state_/') $(ls wasm/views | sed 's/^/-p view_/') $(ls wasm/schemas | sed 's/^/-p schema_/')
  @cd {{target_dir}}/{{wasm_target}}/{{wasm_profile}} && ls state_*.wasm view_*.wasm schema_*.wasm

# Build every example report, to add to ledgers or publish on a server from its dashboard
reports:
  cargo build --release --target {{wasm_target}} $(ls wasm/reports | sed 's/^/-p report_/')
  @ls {{target_dir}}/{{wasm_target}}/{{wasm_profile}}/report_*.wasm

# Run the desktop app (its data under DATA_DIR, if set)
run-app:
  cargo run --release -p almanac_app

# Build the admin app, with the wasm SDK it builds and embeds
build-admin:
  cargo build --release -p almanac_admin

# Run the admin app (its data under DATA_DIR, if set), with the wasm SDK it builds and embeds
run-admin:
  cargo run --release -p almanac_admin

# Test the admin app, with the wasm SDK it builds and embeds
test-admin:
  cargo test -p almanac_admin

# ABIs to build the Android library for, comma-separated (x86_64 for emulators)
android_abis := "arm64-v8a"
apk := "bin/app/android/app/build/outputs/apk/debug/app-debug.apk"

# Build the Android APK (debug, with the Rust library in release)
build-android:
  cd bin/app/android && ./gradlew assembleDebug -Pabis={{android_abis}}
  @echo "APK: {{apk}}"

# Copy the example state modules, views and schemas to every connected device's Download folder,
# to pick them in the app: `counter.wasm`, `counter-view.wasm`, `shop-schema.wasm`…
push-examples: examples
  #!/usr/bin/env bash
  set -euo pipefail
  for d in $(adb devices | awk 'NR > 1 && $2 == "device" {print $1}'); do
    for wasm in {{target_dir}}/{{wasm_target}}/{{wasm_profile}}/{state,view,schema}_*.wasm; do
      name=$(basename "$wasm" .wasm)
      case "$name" in
        state_*) name=${name#state_} ;;
        view_*) name=${name#view_}-view ;;
        schema_*) name=${name#schema_}-schema ;;
      esac
      adb -s "$d" push "$wasm" "/sdcard/Download/$name.wasm"
    done
  done

# Build the Android app, install it on every connected device and start it
run-android: build-android
  #!/usr/bin/env bash
  set -euo pipefail
  for d in $(adb devices | awk 'NR > 1 && $2 == "device" {print $1}'); do
    adb -s "$d" install -r {{apk}}
    adb -s "$d" shell am start -n com.almanac.app/almanac.android.AlmanacActivity
  done

# Follow the Android app's log
android-logs:
  adb logcat -v color --pid=`adb shell pidof -s com.almanac.app`

# where hyperb's sources are, for its web renderer
hyperb := "../hyperb"

# Build the server's pages into bin/server/web, which the server embeds when it's built next: the
# query view's app, and hyperb's web renderer, for the dashboard at /admin
server-web:
  #!/usr/bin/env bash
  set -euo pipefail
  target={{target_dir}}
  out=bin/server/web
  rm -rf "$out" && mkdir -p "$out/query/pkg" "$out/admin/pkg"
  # a wasm-bindgen CLI of the version a lockfile has, installed under target/ if it's not the one on the PATH
  bindgen() {
    local version=$(grep -A1 '^name = "wasm-bindgen"$' "$1" | sed -n 's/version = "\(.*\)"/\1/p')
    if [ "$(wasm-bindgen --version 2>/dev/null | cut -d' ' -f2)" = "$version" ]; then
      echo wasm-bindgen
    else
      [ -x "$target/tools/wasm-bindgen-$version/bin/wasm-bindgen" ] || cargo install --quiet wasm-bindgen-cli --version "$version" --locked --root "$target/tools/wasm-bindgen-$version" >&2
      echo "$target/tools/wasm-bindgen-$version/bin/wasm-bindgen"
    fi
  }

  # where a workspace builds to
  target_of() { cargo metadata --format-version 1 --no-deps --manifest-path "$1" | sed -E 's/.*"target_directory":"([^"]*)".*/\1/'; }

  # the query view
  cargo build --release --manifest-path bin/server/query/Cargo.toml --target {{wasm_target}}
  $(bindgen bin/server/query/Cargo.lock) --target web --no-typescript --out-dir "$out/query/pkg" "$(target_of bin/server/query/Cargo.toml)/{{wasm_target}}/release/almanac_query.wasm"
  cp bin/server/query/static/index.html "$out/query/"

  # hyperb's web renderer, as its GitHub Pages build does: the wasm bundle, then the page its
  # server renders, served under /admin
  web={{hyperb}}/crates/web
  hyperb_target=$(target_of "$web/Cargo.toml")
  cargo build --locked --release --manifest-path "$web/Cargo.toml" --lib --no-default-features --features hydrate --target {{wasm_target}}
  $(bindgen {{hyperb}}/Cargo.lock) --target web --no-typescript --out-dir "$out/admin/pkg" --out-name hyperb-web "$hyperb_target/{{wasm_target}}/release/hyperb_web.wasm"
  cp "$web/style/main.css" "$out/admin/pkg/hyperb-web.css"
  cp {{hyperb}}/assets/icon.svg "$out/admin/"
  cargo build --locked --release --manifest-path "$web/Cargo.toml" --bin hyperb-web
  LEPTOS_SITE_ADDR=127.0.0.1:3917 LEPTOS_RELOAD_PORT=3918 "$hyperb_target/release/hyperb-web" >/dev/null 2>&1 &
  server=$!
  trap 'kill $server 2>/dev/null' EXIT
  for _ in $(seq 1 30); do curl -sf http://127.0.0.1:3917/ > "$out/admin/index.html" && break; sleep 1; done
  test -s "$out/admin/index.html"
  sed -i -e 's#"/pkg/#"/admin/pkg/#g' -e 's#"/icon.svg#"/admin/icon.svg#g' \
    -e 's#("", "pkg", "hyperb-web", "hyperb-web_bg")#("/admin", "pkg", "hyperb-web", "hyperb-web_bg")#' "$out/admin/index.html"
  ls -R "$out" | head -20

# Build the SDK modules are compiled with (by the service, where a model writes them): the wasm32
# rlibs of wasm_shared and its dependencies, the proc-macros they use, the crates modules may
# name, and the rustc that built them. The admin app and `alm` build and embed their own (see
# lib/write/build.rs), or the one ALMANAC_WASM_SDK names.
wasm-sdk out="target/wasm-sdk":
  #!/usr/bin/env bash
  set -euo pipefail
  rm -rf "{{out}}" && mkdir -p "{{out}}"
  cargo build --release --target {{wasm_target}} -p almanac_wasm_shared --message-format=json-render-diagnostics |
  python3 -I -c '
  import json, os, shutil, sys
  out = sys.argv[1]
  # the crates a module may use, by their names in its source
  wanted = {"almanac_wasm_shared", "almanac_common", "serde", "serde_json", "rmpv", "rmp_serde", "log"}
  externs = {}
  for line in sys.stdin:
      msg = json.loads(line)
      if msg.get("reason") == "compiler-artifact":
          kind = msg["target"]["kind"]
          for f in msg["filenames"]:
              if kind == ["proc-macro"] or "/wasm32-unknown-unknown/" in f:
                  shutil.copy(f, out)
                  name = msg["target"]["name"]
                  # nightly rustc wants the rmeta beside a stub rlib: both are given
                  if name in wanted and f.endswith((".rlib", ".rmeta")):
                      externs.setdefault(name, []).append(os.path.basename(f))
      elif msg.get("reason") == "build-script-executed":
          for p in msg["linked_paths"]:
              d = p.split("=", 1)[-1]
              if os.path.isdir(d):
                  for f in os.listdir(d):
                      if f.endswith(".a"):
                          shutil.copy(os.path.join(d, f), out)
  with open(os.path.join(out, "externs"), "w") as f:
      for name, files in sorted(externs.items()):
          for file in files:
              f.write(f"{name}={file}\n")
  ' "{{out}}"
  rustc -vV > "{{out}}/rustc-version"
  echo "wasm SDK in {{out}} ($(head -1 {{out}}/rustc-version)): $(cut -d= -f1 {{out}}/externs | sort -u | tr '\n' ' ')"

# Build the service's pages into bin/service/site, which the service embeds when it's built next:
# the landing page and dashboard (bin/service/web), and the server's query view (served under each
# query view)
service-web:
  #!/usr/bin/env bash
  set -euo pipefail
  out=bin/service/site
  rm -rf "$out" && mkdir -p "$out/app/pkg" "$out/query/pkg"
  # a wasm-bindgen CLI of the version a lockfile has, installed under target/ if it's not the one on the PATH
  bindgen() {
    local version=$(grep -A1 '^name = "wasm-bindgen"$' "$1" | sed -n 's/version = "\(.*\)"/\1/p')
    if [ "$(wasm-bindgen --version 2>/dev/null | cut -d' ' -f2)" = "$version" ]; then
      echo wasm-bindgen
    else
      local target={{target_dir}}
      [ -x "$target/tools/wasm-bindgen-$version/bin/wasm-bindgen" ] || cargo install --quiet wasm-bindgen-cli --version "$version" --locked --root "$target/tools/wasm-bindgen-$version" >&2
      echo "$target/tools/wasm-bindgen-$version/bin/wasm-bindgen"
    fi
  }
  # where a workspace builds to
  target_of() { cargo metadata --format-version 1 --no-deps --manifest-path "$1" | sed -E 's/.*"target_directory":"([^"]*)".*/\1/'; }

  web=bin/service/web
  cargo build --release --manifest-path "$web/Cargo.toml" --target {{wasm_target}}
  $(bindgen "$web/Cargo.lock") --target web --no-typescript --out-dir "$out/app/pkg" "$(target_of "$web/Cargo.toml")/{{wasm_target}}/release/almanac_service_web.wasm"
  cp "$web/index.html" "$out/app/"

  query=bin/server/query
  cargo build --release --manifest-path "$query/Cargo.toml" --target {{wasm_target}}
  $(bindgen "$query/Cargo.lock") --target web --no-typescript --out-dir "$out/query/pkg" "$(target_of "$query/Cargo.toml")/{{wasm_target}}/release/almanac_query.wasm"
  cp "$query/static/index.html" "$out/query/"
  ls -R "$out" | head -20

# Run the service, with its data in ./data
run-service: service-web
  cargo run -p almanac_service

# Run the entries editor
run-entries:
  cargo run --release -p almanac_entries
