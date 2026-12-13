//! For tests: the examples' state modules, views and schemas, built for WASM on first use.

use std::{
    collections::HashMap,
    path::PathBuf,
    process::Command,
    sync::{Mutex, OnceLock},
};

/// The WASM of the state module `wasm/states/<name>`, built (once per process) in a target
/// directory of its own, so it doesn't wait on the build that runs the tests.
pub fn state(name: &str) -> Vec<u8> {
    built("states", &format!("state_{name}"), name)
}

/// The WASM of the view `wasm/views/<name>`, built as [`state`] is.
pub fn view(name: &str) -> Vec<u8> {
    built("views", &format!("view_{name}"), name)
}

/// The WASM of the schema `wasm/schemas/<name>`, built as [`state`] is.
pub fn schema(name: &str) -> Vec<u8> {
    built("schemas", &format!("schema_{name}"), name)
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
