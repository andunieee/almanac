//! Embeds the program: `PROGRAM` points at its .wasm, and `PROGRAM_METADATA`, optionally, at a
//! metadata.json whose `name` names it (the .wasm's file name does otherwise). Without `PROGRAM`,
//! the counter example is built and embedded.

use std::{path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-env-changed=PROGRAM");
    println!("cargo:rerun-if-env-changed=PROGRAM_METADATA");
    let (wasm, metadata) = match std::env::var("PROGRAM") {
        Ok(wasm) => (PathBuf::from(wasm), std::env::var("PROGRAM_METADATA").ok()),
        Err(_) => build_counter(),
    };
    let wasm = std::fs::canonicalize(&wasm)
        .unwrap_or_else(|_| panic!("WASM file not found: {}", wasm.display()));
    println!("cargo:rerun-if-changed={}", wasm.display());

    let mut name = wasm
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "program".into());
    if let Some(metadata) = metadata {
        println!("cargo:rerun-if-changed={metadata}");
        let raw = std::fs::read_to_string(&metadata)
            .unwrap_or_else(|err| panic!("reading {metadata}: {err}"));
        let parsed: serde_json::Value = serde_json::from_str(&raw)
            .unwrap_or_else(|err| panic!("{metadata} isn't valid JSON: {err}"));
        if let Some(n) = parsed.get("name").and_then(|n| n.as_str()) {
            name = n.to_string();
        }
    }

    let out = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("embedded.rs");
    std::fs::write(
        out,
        format!(
            "/// The program, as built into the app.\npub static WASM: &[u8] = include_bytes!({wasm:?});\n\
             /// Its name, which is also what it's synced under (slugged).\npub const PROGRAM_NAME: &str = {name:?};\n"
        ),
    )
    .expect("failed to write embedded program");
}

/// Builds the counter example for WASM, in a target directory of its own (the outer build holds
/// the lock on the usual one), and returns its .wasm and metadata.json. The .wasm is wherever cargo
/// says it put it, as some builds of cargo don't take a target directory.
fn build_counter() -> (PathBuf, Option<String>) {
    let example = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../examples/counter")
        .canonicalize()
        .expect("examples/counter not found");
    println!("cargo:rerun-if-changed={}", example.join("src").display());
    println!(
        "cargo:rerun-if-changed={}",
        example.join("Cargo.toml").display()
    );
    let target_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("program");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let output = Command::new(cargo)
        .args(["build", "--release", "-p", "example_counter"])
        .arg("--message-format=json")
        .args(["--target", "wasm32-unknown-unknown", "--target-dir"])
        .arg(&target_dir)
        .current_dir(&example)
        // the outer build's settings are for the app's target, not WASM
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("CARGO_TARGET_DIR")
        .stderr(std::process::Stdio::inherit())
        .output()
        .expect("failed to run cargo to build the counter example");
    assert!(
        output.status.success(),
        "building the counter example failed; set PROGRAM to a .wasm to build in instead"
    );
    let wasm = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|message| message["reason"] == "compiler-artifact")
        .filter_map(|message| message["filenames"].as_array().cloned())
        .flatten()
        .filter_map(|file| file.as_str().map(PathBuf::from))
        .find(|file| file.extension().is_some_and(|ext| ext == "wasm"))
        .expect("cargo didn't say where it put the counter example's .wasm");
    let metadata = example.join("metadata.json").display().to_string();
    (wasm, Some(metadata))
}
