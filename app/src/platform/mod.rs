//! What differs between the desktop and Android: where data lives, the system bars, Bluetooth's
//! permissions, picking files, scanning codes, the clipboard, the Back key.

use freya::prelude::*;

#[cfg(target_os = "android")]
pub mod android;

/// Room taken by the system bars and the keyboard, in logical pixels. Zero on the desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

/// Sets up what the platform reports (the insets, on Android). Call once, at the root.
pub fn use_init_platform() {
    let insets = use_provide_context(|| State::create(Insets::default()));
    #[cfg(target_os = "android")]
    use_hook(move || android::watch_insets(insets));
    #[cfg(not(target_os = "android"))]
    let _ = insets;
}

pub fn use_insets() -> Insets {
    use_try_consume::<State<Insets>>()
        .map(|s| *s.read())
        .unwrap_or_default()
}

/// Where the app keeps its data: the app's own storage on Android, `DATA_DIR` or the platform's
/// data directory otherwise (app_core picks).
pub fn data_dir() -> Option<String> {
    #[cfg(target_os = "android")]
    return Some(android::files_dir().to_string_lossy().into_owned());
    #[cfg(not(target_os = "android"))]
    None
}

/// Whether to reach peers nearby over Bluetooth: on Android, once the user granted it (and the
/// system is new enough for blew); elsewhere unless `RIBOLITA_BLUETOOTH=0`, e.g. where there's
/// no adapter.
pub async fn bluetooth() -> bool {
    #[cfg(target_os = "android")]
    {
        let granted = matches!(android::request("bluetooth", &[]).await.as_deref(), Ok([1]));
        #[cfg(feature = "ble")]
        if granted {
            android::init_blew();
        }
        granted
    }
    #[cfg(not(target_os = "android"))]
    {
        std::env::var("RIBOLITA_BLUETOOTH").as_deref() != Ok("0")
    }
}

/// Lets the user pick a .wasm file: its name (without the extension) and contents.
pub async fn pick_program() -> Option<(String, Vec<u8>)> {
    #[cfg(target_os = "android")]
    {
        // the name's length (4 bytes, big endian), the name, the contents
        let data = android::request("pick_program", &[]).await.ok()?;
        let len = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let name = String::from_utf8_lossy(data.get(4..4 + len)?).into_owned();
        let wasm = data.get(4 + len..)?.to_vec();
        Some((name.trim_end_matches(".wasm").to_string(), wasm))
    }
    #[cfg(not(target_os = "android"))]
    {
        let file = rfd::AsyncFileDialog::new()
            .set_title("Import a program")
            .add_filter("WebAssembly program", &["wasm"])
            .pick_file()
            .await?;
        let name = std::path::Path::new(&file.file_name())
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "program".into());
        Some((name, file.read().await))
    }
}

/// Whether [`scan_code`] can do anything here.
pub fn can_scan() -> bool {
    cfg!(target_os = "android")
}

/// Scans a QR code with the camera: what it says, or why not ("cancelled" if the user
/// backed out).
pub async fn scan_code() -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        let data = android::request("scan", &[]).await?;
        Ok(String::from_utf8_lossy(&data).into_owned())
    }
    #[cfg(not(target_os = "android"))]
    Err("there's no camera to scan with here".into())
}

pub fn copy(text: String) {
    #[cfg(target_os = "android")]
    android::send("copy", text.as_bytes());
    #[cfg(not(target_os = "android"))]
    if let Err(err) = Clipboard::set(text) {
        log::warn!("couldn't copy: {err:?}");
    }
}

/// Whether a key is the system's Back (the Android back gesture or button).
pub fn is_back(key: &Key) -> bool {
    *key == Key::Named(NamedKey::BrowserBack)
}

/// What Back does when there's nowhere left to go back to: on Android, leave the app running
/// behind the others, like the system does.
pub fn leave() {
    #[cfg(target_os = "android")]
    android::send("move_to_back", &[]);
}
