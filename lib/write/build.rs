//! Embeds the wasm SDK `just wasm-sdk` builds when the `bundled-sdk` feature is on, for the
//! binaries that ship without `target/wasm-sdk` beside them: `sdk.rs` lists each file of the SDK,
//! by its name in it. The build fails without the SDK, so a release can't leave it out.

use std::{
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    path::{Path, PathBuf},
};

fn main() {
    println!("cargo:rerun-if-env-changed=RIGATONN_WASM_SDK");
    if env::var_os("CARGO_FEATURE_BUNDLED_SDK").is_none() {
        return;
    }
    let sdk = env::var_os("RIGATONN_WASM_SDK")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sdk"));
    println!("cargo:rerun-if-changed={}", sdk.display());
    if !sdk.join("externs").is_file() {
        panic!(
            "this build embeds a wasm SDK, but there's none in {}: run `just wasm-sdk` first, or \
             set RIGATONN_WASM_SDK to one.",
            sdk.display()
        );
    }

    let mut files: Vec<PathBuf> = fs::read_dir(&sdk)
        .unwrap_or_else(|e| panic!("can't read {}: {e}", sdk.display()))
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| path.is_file())
        .collect();
    files.sort();
    let names: Vec<String> = files
        .iter()
        .map(|file| file.file_name().unwrap().to_string_lossy().into_owned())
        .collect();

    let mut code = String::from("/// The files of the embedded wasm SDK, by their names in it.\n");
    code.push_str("static FILES: &[(&str, &[u8])] = &[\n");
    let mut stamp = DefaultHasher::new();
    for (name, file) in names.iter().zip(&files) {
        code.push_str(&format!(
            "    ({name:?}, include_bytes!({:?})),\n",
            file.display().to_string()
        ));
        name.hash(&mut stamp);
        fs::read(file).unwrap().hash(&mut stamp);
    }
    code.push_str("];\n");
    // what's there, so the SDK is only written out again when it changes
    code.push_str(&format!(
        "const STAMP: &str = {:?};\n",
        format!("{:016x}", stamp.finish())
    ));
    fs::write(
        Path::new(&env::var("OUT_DIR").unwrap()).join("sdk.rs"),
        code,
    )
    .unwrap();
}
