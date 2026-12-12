//! For tests: the examples' programs and UIs, built for WASM on first use.

use std::{
    collections::HashMap,
    path::PathBuf,
    process::Command,
    sync::{Mutex, OnceLock},
};

/// The WASM of the program `wasm/programs/<name>`, built (once per process) in a target
/// directory of its own, so it doesn't wait on the build that runs the tests.
pub fn example(name: &str) -> Vec<u8> {
    built("programs", &format!("example_{name}"), name)
}

/// The WASM of the UI `wasm/uis/<name>`, built as [`example`] is.
pub fn example_ui(name: &str) -> Vec<u8> {
    built("uis", &format!("ui_{name}"), name)
}

fn built(dir: &str, package: &str, name: &str) -> Vec<u8> {
    static BUILT: OnceLock<Mutex<HashMap<String, Vec<u8>>>> = OnceLock::new();
    let mut built = BUILT
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    built
        .entry(package.to_string())
        .or_insert_with(|| build(dir, package, name))
        .clone()
}

fn build(dir: &str, package: &str, name: &str) -> Vec<u8> {
    let workspace = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let output = Command::new(cargo)
        .args(["build", "--release", "-p", package])
        .arg("--message-format=json")
        .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
        .arg(workspace.join("target/examples"))
        .current_dir(workspace.join("wasm").join(dir).join(name))
        // the tests' settings are for their target, not WASM
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("CARGO_TARGET_DIR")
        .stderr(std::process::Stdio::inherit())
        .output()
        .expect("failed to run cargo to build an example");
    assert!(output.status.success(), "building example {name} failed");
    let wasm = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter_map(|message| message["filenames"].as_array().cloned())
        .flatten()
        .filter_map(|file| file.as_str().map(PathBuf::from))
        .find(|file| file.extension().is_some_and(|ext| ext == "wasm"))
        .expect("cargo didn't say where it put the example's .wasm");
    std::fs::read(wasm).expect("reading the example's .wasm")
}

/// Founds a ledger, `name`, running `wasm` with the UIs `uis` (their names and WASM), in the
/// data of an app that isn't open, which then leads it, as founding it in the app does.
pub fn found(data_dir: &std::path::Path, name: &str, wasm: Vec<u8>, uis: Vec<(&str, Vec<u8>)>) {
    use rigatonn_node::net;
    let secret = net::load_or_create_secret(data_dir).expect("the app's key");
    let (library, _) = crate::Library::open(&data_dir.join("ledgers"), net::author_of(&secret))
        .expect("the app's ledgers");
    let ledger = library.found(name, "", wasm).expect("founding the ledger");
    for (ui, wasm) in uis {
        library
            .set_module(&ledger.id, &rigatonn::Role::Ui(ui.into()), Some(wasm))
            .expect("adding a UI");
    }
}
