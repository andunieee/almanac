//! Turns a view or a state module written as a single Rust file into a wasm module, with rustc and
//! a prebuilt SDK, in a sandbox (from nostr-relay's relayd).
//!
//! The SDK (`just wasm-sdk` makes one) holds the wasm32 rlibs of `rigatonn_wasm_shared` and its
//! dependencies, the proc-macros they use built for this machine, `externs` (the crates a module
//! may name, `<crate>=<file>` a line) and the `rustc -vV` of the compiler that built them: rlibs
//! only link with the exact rustc that made them, so it must compile modules too.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const TARGET: &str = "wasm32-unknown-unknown";
/// past this the compiler is killed, whatever its cpu time
const WALL_CLOCK: Duration = Duration::from_secs(180);

/// A rustc sysroot and an SDK built by it.
pub struct Toolchain {
    sysroot: PathBuf,
    sdk: PathBuf,
}

/// Why a module didn't compile, and what rustc said about it.
#[derive(Debug)]
pub struct Failed {
    pub reason: String,
    pub diagnostics: String,
}

impl Failed {
    pub fn new(reason: impl std::fmt::Display) -> Self {
        Failed {
            reason: reason.to_string(),
            diagnostics: String::new(),
        }
    }
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.diagnostics.is_empty() {
            f.write_str(&self.reason)
        } else {
            write!(f, "{}:\n{}", self.reason, self.diagnostics)
        }
    }
}

impl Toolchain {
    /// `$RUSTC` (or `rustc`), and the SDK in `sdk`.
    pub fn new(sdk: &Path) -> Result<Self, Failed> {
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        // the real sysroot, to run its rustc directly rather than a rustup proxy, which would
        // read the user's rustup settings from inside the sandbox
        let output = Command::new(&rustc)
            .args(["--print", "sysroot"])
            .output()
            .map_err(|e| Failed::new(format!("can't run {rustc}: {e}")))?;
        if !output.status.success() {
            return Err(Failed::new(format!("{rustc} --print sysroot failed")));
        }
        let sysroot = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        let sdk = std::path::absolute(sdk).map_err(Failed::new)?;
        if !sdk.join("externs").exists() {
            return Err(Failed::new(format!(
                "there's no wasm SDK in {}: make one with `just wasm-sdk`",
                sdk.display()
            )));
        }
        Ok(Toolchain { sysroot, sdk })
    }

    fn rustc(&self) -> PathBuf {
        self.sysroot.join("bin/rustc")
    }

    fn check_version(&self) -> Result<(), Failed> {
        let built_with = std::fs::read_to_string(self.sdk.join("rustc-version"))
            .map_err(|e| Failed::new(format!("the wasm SDK has no rustc-version: {e}")))?;
        let output = Command::new(self.rustc())
            .arg("-vV")
            .output()
            .map_err(Failed::new)?;
        let ours = String::from_utf8_lossy(&output.stdout);
        if ours.trim() != built_with.trim() {
            let first = |s: &str| s.lines().next().unwrap_or("").to_string();
            return Err(Failed::new(format!(
                "the wasm SDK was built by {} but this rustc is {}: make it again with `just wasm-sdk`",
                first(&built_with),
                first(&ours)
            )));
        }
        Ok(())
    }

    /// `(crate, file)` of the crates a module may use.
    fn externs(&self) -> Result<Vec<(String, PathBuf)>, Failed> {
        let list = std::fs::read_to_string(self.sdk.join("externs")).map_err(Failed::new)?;
        Ok(list
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, file)| (name.to_string(), self.sdk.join(file)))
            .collect())
    }
}

/// Compiles `code`, a view's or a state module's whole source, into a wasm module. Blocks while
/// rustc runs.
pub fn module(code: &str, toolchain: &Toolchain) -> Result<Vec<u8>, Failed> {
    if !cfg!(target_os = "linux") {
        return Err(Failed::new(
            "modules are only compiled on linux, where rustc can be sandboxed",
        ));
    }
    toolchain.check_version()?;
    let externs = toolchain.externs()?;
    let work = scratch_dir().map_err(Failed::new)?;
    let result = compile_in(&work, code, toolchain, &externs);
    let _ = std::fs::remove_dir_all(&work);
    result
}

fn compile_in(
    work: &Path,
    code: &str,
    toolchain: &Toolchain,
    externs: &[(String, PathBuf)],
) -> Result<Vec<u8>, Failed> {
    // the compiler sees this one file, never the directory it came from
    std::fs::write(work.join("module.rs"), code).map_err(Failed::new)?;
    let module = work.join("module.wasm");
    let diagnostics = work.join("diagnostics");
    let stderr = std::fs::File::create(&diagnostics).map_err(Failed::new)?;

    let mut cmd = Command::new(toolchain.rustc());
    cmd.env_clear()
        .env("TMPDIR", work)
        .current_dir(work)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "cdylib",
            "--crate-name",
            "module",
            "--error-format",
            "short",
        ])
        .arg("--sysroot")
        .arg(&toolchain.sysroot)
        .args(["--target", TARGET])
        .args(["-C", "opt-level=s", "-C", "strip=debuginfo"])
        .arg(format!("--remap-path-prefix={}=", work.display()))
        .arg("-L")
        .arg(format!("dependency={}", toolchain.sdk.display()))
        .arg("-L")
        .arg(format!("native={}", toolchain.sdk.display()));
    for (name, path) in externs {
        cmd.arg("--extern")
            .arg(format!("{name}={}", path.display()));
    }
    cmd.arg(work.join("module.rs")).arg("-o").arg(&module);

    #[cfg(target_os = "linux")]
    let sandbox = crate::sandbox::Sandbox::new(&[&toolchain.sysroot, &toolchain.sdk], work)
        .map_err(Failed::new)?;
    #[cfg(target_os = "linux")]
    sandbox.apply(&mut cmd);

    let mut child = cmd.spawn().map_err(Failed::new)?;
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().map_err(Failed::new)? {
            break status;
        }
        if started.elapsed() > WALL_CLOCK {
            let _ = child.kill();
            let _ = child.wait();
            return Err(Failed::new(format!(
                "it took longer than {WALL_CLOCK:?} to compile"
            )));
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if !status.success() {
        return Err(Failed {
            reason: "it didn't compile".into(),
            diagnostics: std::fs::read_to_string(&diagnostics).unwrap_or_default(),
        });
    }
    std::fs::read(&module).map_err(Failed::new)
}

/// A fresh directory under `$TMPDIR`.
fn scratch_dir() -> std::io::Result<PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "rigatonn-module-{}-{}",
        std::process::id(),
        crate::random_hex(6)
    ));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `just wasm-sdk` builds, if it was run.
    fn toolchain() -> Option<Toolchain> {
        let sdk = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sdk");
        match Toolchain::new(&sdk) {
            Ok(toolchain) => Some(toolchain),
            Err(err) => {
                eprintln!("skipped: {err}");
                None
            }
        }
    }

    #[test]
    fn compiles_modules_and_says_why_not() {
        let Some(toolchain) = toolchain() else {
            return;
        };
        let code = r#"
            use rigatonn_wasm_shared::{view::{ViewRequest, ViewResponse}, view_app};
            #[derive(serde::Deserialize, Default)]
            struct Tally { total: i64 }
            fn hello(request: &ViewRequest) -> ViewResponse {
                let tally: Tally = serde_json::from_str("{\"total\": 1}").unwrap_or_default();
                ViewResponse::text(format!("hello {} {}", request.path, tally.total))
            }
            view_app!(hello);
        "#;
        let wasm = module(code, &toolchain).unwrap();
        let host = rigatonn::ViewHost::new().unwrap();
        host.compile(&wasm).unwrap();

        let failed = module("fn main() { let x: u8 = \"no\"; }", &toolchain).unwrap_err();
        assert!(failed.diagnostics.contains("mismatched types"), "{failed}");

        // the source can't read what's outside the sandbox
        let snooping = module(
            r#"const KEY: &str = include_str!("/etc/hostname");"#,
            &toolchain,
        )
        .unwrap_err();
        assert!(!snooping.diagnostics.is_empty(), "{snooping}");
    }
}
