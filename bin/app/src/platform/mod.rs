//! What differs between the desktop and Android: where data lives, what the device is called,
//! the system bars, Bluetooth's permissions, VPNs, picking files, the camera, the microphone,
//! speech recognition, the clipboard, the Back key, and what becomes of reports' files.

use almanac_i18n::Language;
#[cfg(not(target_os = "android"))]
use almanac_i18n::t;
use freya::prelude::*;

#[cfg(target_os = "android")]
pub mod android;
#[cfg(target_os = "android")]
pub mod camera;
pub mod qr;
#[cfg(not(target_os = "android"))]
mod record;

/// Room taken by the system bars, in logical pixels, and the soft keyboard's height. Zero on
/// the desktop.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Insets {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
    /// the soft keyboard's height from the bottom of the window, 0 when it's hidden
    pub keyboard: f32,
}

/// How far to push the screen up so the field being edited stays above the soft keyboard: none
/// without one.
#[cfg(not(target_os = "android"))]
pub fn use_keyboard_pan(_insets: Insets) -> f32 {
    0.
}

#[cfg(target_os = "android")]
pub use android::use_keyboard_pan;

/// An invite's link the app was opened with, until it's joined with or put off.
#[derive(Clone, Copy, PartialEq)]
pub struct Opened(pub State<Option<String>>);

pub fn use_opened() -> State<Option<String>> {
    use_consume::<Opened>().0
}

/// Sets up what the platform reports (the insets and the links it's opened with, on Android).
/// Call once, at the root.
pub fn use_init_platform() {
    let insets = use_provide_context(|| State::create(Insets::default()));
    #[cfg(target_os = "android")]
    use_hook(move || android::watch_insets(insets));
    let opened = use_provide_context(|| Opened(State::create(None)));
    #[cfg(target_os = "android")]
    use_hook(move || android::watch_opened(opened.0));
    #[cfg(not(target_os = "android"))]
    let _ = (insets, opened);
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

/// What the device is called, which it goes by among peers until it's renamed: its name in the
/// system's settings on Android, the host's name and the app on it elsewhere ("bob (app)").
pub async fn device_name() -> String {
    #[cfg(target_os = "android")]
    {
        android::request("device_name", &[])
            .await
            .map(|name| String::from_utf8_lossy(&name).into_owned())
            .unwrap_or_default()
    }
    #[cfg(not(target_os = "android"))]
    {
        almanac_common::default_name(&gethostname::gethostname().to_string_lossy(), "app")
    }
}

/// The first of the languages the user prefers, as the system has them, that the app speaks.
pub async fn language() -> Language {
    #[cfg(target_os = "android")]
    {
        let locales = android::request("locales", &[]).await.unwrap_or_default();
        Language::first_of(String::from_utf8_lossy(&locales).split(','))
    }
    #[cfg(not(target_os = "android"))]
    Language::first_of(sys_locale::get_locales())
}

/// Whether a VPN carries this device's traffic: peers on the local network can't be found nor
/// reached then, unless the VPN lets the app's traffic out (on Android; never elsewhere).
pub async fn vpn() -> bool {
    #[cfg(target_os = "android")]
    {
        matches!(android::request("vpn", &[]).await.as_deref(), Ok([1]))
    }
    #[cfg(not(target_os = "android"))]
    false
}

/// Whether to reach peers nearby over Bluetooth: on Android, once the user granted it (and the
/// system is new enough for blew); elsewhere unless `ALMANAC_BLUETOOTH=0`, e.g. where there's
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
        std::env::var("ALMANAC_BLUETOOTH").as_deref() != Ok("0")
    }
}

/// Lets the user pick a .wasm file: its name (without the extension) and contents.
pub async fn pick_module() -> Option<(String, Vec<u8>)> {
    #[cfg(target_os = "android")]
    {
        // the name's length (4 bytes, big endian), the name, the contents
        let data = android::request("pick_module", &[]).await.ok()?;
        let len = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let name = String::from_utf8_lossy(data.get(4..4 + len)?).into_owned();
        let wasm = data.get(4 + len..)?.to_vec();
        Some((name.trim_end_matches(".wasm").to_string(), wasm))
    }
    #[cfg(not(target_os = "android"))]
    {
        let file = rfd::AsyncFileDialog::new()
            .set_title(t!("import-module"))
            .add_filter(t!("wasm-module"), &["wasm"])
            .pick_file()
            .await?;
        let name = std::path::Path::new(&file.file_name())
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "module".into());
        Some((name, file.read().await))
    }
}

/// Whether there's speech recognition of the system's to dictate with: Android has one.
pub fn can_listen() -> bool {
    cfg!(target_os = "android")
}

/// Listens to the user (asking for the microphone first, if needed) until they stop talking, or
/// [`stop_listening`] is called, and turns what they said into text.
pub async fn listen() -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        // in the language picked, or else the one the recognizer is set to
        let language = almanac_i18n::picked().map_or("", Language::tag);
        android::request("listen", language.as_bytes())
            .await
            .map(|said| String::from_utf8_lossy(&said).into_owned())
    }
    #[cfg(not(target_os = "android"))]
    Err(t!("no-speech-recognition"))
}

/// Stops listening, keeping what was heard so far.
pub fn stop_listening() {
    #[cfg(target_os = "android")]
    android::send("listen_stop", &[]);
}

/// Records the user (asking for the microphone first, if needed) until [`stop_recording`] is
/// called: the recording, and a name for its file that says its format.
pub async fn record() -> Result<(Vec<u8>, String), String> {
    #[cfg(target_os = "android")]
    {
        android::request("record", &[])
            .await
            .map(|audio| (audio, "said.m4a".into()))
    }
    #[cfg(not(target_os = "android"))]
    {
        record::record()
            .await
            .map(|audio| (audio, "said.wav".into()))
    }
}

/// Stops recording, keeping what was heard so far.
pub fn stop_recording() {
    #[cfg(target_os = "android")]
    android::send("record_stop", &[]);
    #[cfg(not(target_os = "android"))]
    record::stop();
}

/// Whether there's a camera to scan codes with (see `crate::scan`).
pub fn can_scan() -> bool {
    cfg!(target_os = "android")
}

pub fn copy(text: String) {
    #[cfg(target_os = "android")]
    android::send("copy", text.as_bytes());
    #[cfg(not(target_os = "android"))]
    {
        let write = Clipboard::set_text(text);
        spawn_global(async move {
            if let Err(err) = write.await {
                log::warn!("couldn't copy: {err}");
            }
        });
    }
}

/// What the clipboard has, as text.
pub async fn paste() -> Option<String> {
    #[cfg(target_os = "android")]
    {
        android::request("paste", &[])
            .await
            .ok()
            .map(|text| String::from_utf8_lossy(&text).into_owned())
    }
    #[cfg(not(target_os = "android"))]
    {
        Clipboard::get_text().await.ok()
    }
}

/// Whether the ledgers' reports are served for a browser here to open (see
/// `almanac_app_core::reports`): on the desktop. On Android their files are shared instead.
pub fn serves_reports() -> bool {
    !cfg!(target_os = "android")
}

/// Opens `address` in the system's browser.
pub fn open_address(address: &str) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        android::send("open_address", address.as_bytes());
        Ok(())
    }
    #[cfg(not(target_os = "android"))]
    {
        let mut command = if cfg!(target_os = "macos") {
            std::process::Command::new("open")
        } else if cfg!(windows) {
            let mut command = std::process::Command::new("cmd");
            command.args(["/C", "start", ""]);
            command
        } else {
            std::process::Command::new("xdg-open")
        };
        command
            .arg(address)
            .spawn()
            .map(|_| ())
            .map_err(|e| t!("cannot-open-browser", why = e.to_string(), address = address))
    }
}

/// Shares a report's file through the system's share menu (on Android).
pub async fn share(file: almanac_app_core::ReportFile) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        // the name and the media type, each after its length (4 bytes, big endian), then the
        // file
        let mut data = Vec::new();
        for part in [file.safe_name(), file.content_type.clone()] {
            data.extend_from_slice(&(part.len() as u32).to_be_bytes());
            data.extend_from_slice(part.as_bytes());
        }
        data.extend_from_slice(&file.body);
        android::request("share", &data).await.map(|_| ())
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = file;
        Err(t!("no-share-menu"))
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
