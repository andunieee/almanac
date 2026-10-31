//! Embeds the program: `PROGRAM` points at its .wasm, and `PROGRAM_METADATA`, optionally, at a
//! metadata.json whose `name` names it (the .wasm's file name does otherwise).

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=PROGRAM");
    println!("cargo:rerun-if-env-changed=PROGRAM_METADATA");
    let wasm = PathBuf::from(
        std::env::var("PROGRAM").expect("PROGRAM env var must point to a .wasm file"),
    );
    let wasm = std::fs::canonicalize(&wasm)
        .unwrap_or_else(|_| panic!("WASM file not found: {}", wasm.display()));
    println!("cargo:rerun-if-changed={}", wasm.display());

    let mut name = wasm
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "program".into());
    if let Ok(metadata) = std::env::var("PROGRAM_METADATA") {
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
