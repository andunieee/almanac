//! Embeds a wasm SDK when the `bundled-sdk` feature is on, for the binaries that ship without one
//! beside them: `sdk.rs` lists each file of the SDK, by its name in it. The SDK is the one
//! `RIGATONN_WASM_SDK` names, if it's set, or else one built here, as `just wasm-sdk` builds it:
//! so `cargo install` makes a binary that compiles modules, given the wasm32 target.

use std::{
    collections::BTreeMap,
    env, fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{BufRead, BufReader},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const WASM_TARGET: &str = "wasm32-unknown-unknown";
/// The crates a module may use, by their names in its source.
const WANTED: &[&str] = &[
    "rigatonn_wasm_shared",
    "rigatonn_common",
    "serde",
    "serde_json",
    "rmpv",
    "rmp_serde",
    "log",
];

fn main() {
    println!("cargo:rerun-if-env-changed=RIGATONN_WASM_SDK");
    if env::var_os("CARGO_FEATURE_BUNDLED_SDK").is_none() {
        return;
    }
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    let sdk = match env::var_os("RIGATONN_WASM_SDK") {
        Some(sdk) => {
            let sdk = PathBuf::from(sdk);
            println!("cargo:rerun-if-changed={}", sdk.display());
            if !sdk.join("externs").is_file() {
                panic!(
                    "RIGATONN_WASM_SDK says to embed the wasm SDK in {}, but there's none there",
                    sdk.display()
                );
            }
            sdk
        }
        None => build(&out.join("wasm-sdk")),
    };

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
    fs::write(out.join("sdk.rs"), code).unwrap();
}

/// Builds the SDK into `sdk`, as `just wasm-sdk` does: the wasm32 rlibs of `rigatonn_wasm_shared`
/// and its dependencies, the proc-macros they use, the static libraries their build scripts
/// link, `externs` (which file each crate a module may use is), and `rustc-version`.
fn build(sdk: &Path) -> PathBuf {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for watched in ["wasm/sdk", "lib/common", "Cargo.lock"] {
        println!("cargo:rerun-if-changed={}", root.join(watched).display());
    }
    let rustc = env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let installed = Command::new(&rustc)
        .args(["--print", "target-libdir", "--target", WASM_TARGET])
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .is_some_and(|dir| Path::new(dir.trim()).is_dir());
    if !installed {
        panic!(
            "this build embeds a wasm SDK, which needs the {WASM_TARGET} target: \
             `rustup target add {WASM_TARGET}`"
        );
    }

    let _ = fs::remove_dir_all(sdk);
    fs::create_dir_all(sdk).unwrap();
    // a target directory of its own, as the one this is built in is locked meanwhile
    let target_dir = sdk.with_file_name("wasm-sdk-target");
    let mut cargo = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cargo
        .current_dir(&root)
        .args([
            "build",
            "--profile",
            "wasm-sdk-build",
            "--locked",
            "--target",
            WASM_TARGET,
        ])
        .args(["-p", "rigatonn_wasm_shared"])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target_dir)
        .arg("--message-format=json-render-diagnostics")
        .stdout(Stdio::piped());
    // what cargo set for this build isn't for that one
    for var in [
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET",
        "RUSTC_WORKSPACE_WRAPPER",
    ] {
        cargo.env_remove(var);
    }
    let mut child = cargo
        .spawn()
        .unwrap_or_else(|e| panic!("can't run cargo to build the wasm SDK: {e}"));

    let mut externs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let copy = |file: &Path| {
        fs::copy(file, sdk.join(file.file_name().unwrap()))
            .unwrap_or_else(|e| panic!("can't copy {} into the SDK: {e}", file.display()));
    };
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line.unwrap()) else {
            continue;
        };
        match msg["reason"].as_str() {
            Some("compiler-artifact") => {
                let proc_macro = msg["target"]["kind"] == serde_json::json!(["proc-macro"]);
                let name = msg["target"]["name"].as_str().unwrap_or_default();
                for file in msg["filenames"].as_array().into_iter().flatten() {
                    let file = Path::new(file.as_str().unwrap_or_default());
                    let wasm = file.components().any(|c| c.as_os_str() == WASM_TARGET);
                    if !proc_macro && !wasm {
                        continue;
                    }
                    copy(file);
                    // nightly rustc wants the rmeta beside a stub rlib: both are given
                    let lib = file
                        .extension()
                        .is_some_and(|ext| ext == "rlib" || ext == "rmeta");
                    if WANTED.contains(&name) && lib {
                        let file = file.file_name().unwrap().to_string_lossy().into_owned();
                        externs.entry(name.to_string()).or_default().push(file);
                    }
                }
            }
            Some("build-script-executed") => {
                for linked in msg["linked_paths"].as_array().into_iter().flatten() {
                    let linked = linked.as_str().unwrap_or_default();
                    let dir = Path::new(linked.split_once('=').map_or(linked, |(_, dir)| dir));
                    for file in fs::read_dir(dir).into_iter().flatten().flatten() {
                        if file.path().extension().is_some_and(|ext| ext == "a") {
                            copy(&file.path());
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let status = child.wait().unwrap();
    if !status.success() {
        panic!("building the wasm SDK failed: {status}");
    }

    let mut list = String::new();
    for (name, files) in &externs {
        for file in files {
            list.push_str(&format!("{name}={file}\n"));
        }
    }
    fs::write(sdk.join("externs"), list).unwrap();
    let version = Command::new(&rustc)
        .arg("-vV")
        .output()
        .unwrap_or_else(|e| panic!("can't run {rustc}: {e}"));
    fs::write(sdk.join("rustc-version"), version.stdout).unwrap();
    sdk.to_path_buf()
}
