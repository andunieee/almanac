//! The bridge to the Java side (`almanac.android.AlmanacActivity`).
//!
//! Rust asks with `activity.request(op, id, data)` and Java answers, on its own time, through the
//! static native `Native.result(id, data, error)`. The activity also reports the window insets
//! through `Native`.

use std::{
    cell::RefCell,
    collections::HashMap,
    future::Future,
    rc::Rc,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicI64, Ordering},
    },
};

use almanac_i18n::t;
use freya::prelude::*;
use freya_winit::integration::is_ime_role;
use futures_channel::{mpsc, oneshot};
use futures_util::StreamExt;
use jni::{
    EnvUnowned, JValue, jni_sig, jni_str,
    objects::{JByteArray, JClass, JObject, JString},
};
use winit::platform::android::activity::AndroidApp;

use super::Insets;

static APP: OnceLock<AndroidApp> = OnceLock::new();
static NEXT_ID: AtomicI64 = AtomicI64::new(1);
type Pending = HashMap<i64, oneshot::Sender<Result<Vec<u8>, String>>>;
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);
static INSETS: Mutex<(Option<Insets>, Option<mpsc::UnboundedSender<Insets>>)> =
    Mutex::new((None, None));

static OPENED: Mutex<(Option<String>, Option<mpsc::UnboundedSender<String>>)> =
    Mutex::new((None, None));

/// Keeps the app handle for calls into Java; call first thing in `android_main`.
pub fn init(app: AndroidApp) {
    let _ = APP.set(app);
}

fn app() -> &'static AndroidApp {
    APP.get()
        .expect("android_main must call platform::android::init first")
}

/// The app's internal storage (`Context.getFilesDir()`).
pub fn files_dir() -> std::path::PathBuf {
    app().internal_data_path().expect("the app's data dir")
}

fn vm() -> jni::JavaVM {
    unsafe { jni::JavaVM::from_raw(app().vm_as_ptr() as *mut _) }
}

/// Hands blew (the Bluetooth library under iroh-ble-transport) the JVM. The app's context it
/// finds through ndk-context, which android-activity sets up.
#[cfg(feature = "ble")]
pub fn init_blew() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| blew::platform::android::init_jvm(vm()));
}

fn call_request(op: &str, id: i64, data: &[u8]) -> jni::errors::Result<()> {
    let activity = app().activity_as_ptr();
    vm().attach_current_thread(|env| -> jni::errors::Result<()> {
        let activity = unsafe { JObject::from_raw(env, activity as *mut _) };
        let op = env.new_string(op)?;
        let data = env.byte_array_from_slice(data)?;
        env.call_method(
            &activity,
            jni_str!("request"),
            jni_sig!("(Ljava/lang/String;J[B)V"),
            &[JValue::Object(&op), JValue::Long(id), JValue::Object(&data)],
        )?;
        Ok(())
    })
}

/// Asks the activity to do `op`; resolves with what it answers.
pub fn request(op: &str, data: &[u8]) -> impl Future<Output = Result<Vec<u8>, String>> + use<> {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    PENDING
        .lock()
        .unwrap()
        .get_or_insert_default()
        .insert(id, tx);
    let failed = call_request(op, id, data).err().map(|err| {
        PENDING.lock().unwrap().get_or_insert_default().remove(&id);
        log::error!("android request {op}: {err}");
        err.to_string()
    });
    async move {
        if let Some(err) = failed {
            return Err(err);
        }
        rx.await
            .unwrap_or_else(|_| Err("the activity went away".into()))
    }
}

/// Asks the activity to do `op` without waiting for it.
pub fn send(op: &str, data: &[u8]) {
    if let Err(err) = call_request(op, 0, data) {
        log::error!("android request {op}: {err}");
    }
}

/// What the activity says went wrong, in the user's language: it gives a code, and maybe a
/// detail after a colon.
pub(super) fn explained(error: &str) -> String {
    let (code, detail) = error.split_once(": ").unwrap_or((error, ""));
    match code {
        "nothing-heard" => t!("nothing-heard"),
        "no-speech-recognition" => t!("no-speech-recognition-device"),
        "microphone-denied" => t!("microphone-denied"),
        "microphone-failed" => t!("microphone-failed", why = detail),
        "recording-unreadable" => t!("recording-unreadable", why = detail),
        "speech-network" => t!("speech-network"),
        "speech-busy" => t!("speech-busy"),
        "speech-failed" => t!("speech-failed", code = detail),
        "camera-failed" => t!("camera-failed"),
        "no-camera" => t!("no-camera"),
        "camera-denied" => t!("camera-denied"),
        _ => error.to_string(),
    }
}

/// Room left between the field being edited and the soft keyboard.
const KEYBOARD_GAP: f32 = 12.;

/// The pan last applied, and the bottom of the field being edited as last seen, with the pan
/// it was laid out with.
#[derive(Default)]
struct Panned {
    pan: f32,
    seen: Option<(f64, f32)>,
}

/// How far to push the screen up so the field being edited stays above the soft keyboard, which
/// covers the bottom of the UI: like Android's `adjustPan`, only as much as needed.
pub fn use_keyboard_pan(insets: Insets) -> f32 {
    let panned = use_hook(|| Rc::new(RefCell::new(Panned::default())));
    let mut panned = panned.borrow_mut();
    let pan = if insets.keyboard > 0. {
        let window = Platform::get().current_window();
        let keyboard_top = window.root_size.read().height - insets.keyboard;
        let focused = window.focused_accessibility_node.read();
        let bottom = focused
            .bounds()
            .filter(|_| is_ime_role(focused.role()))
            // laid out in physical pixels, unlike the window's size
            .map(|bounds| bounds.y1 / *window.scale_factor.read());
        // The bounds are laid out with a pan already applied, so it's taken back out. Freya only
        // takes them again when the node changes, not when the pan moves it, so they keep the pan
        // of the layout they were taken from: the one applied when they first showed up.
        let pan = bottom.map(|bottom| {
            let base = match panned.seen {
                Some((seen, base)) if seen == bottom => base,
                _ => panned.pan,
            };
            panned.seen = Some((bottom, base));
            bottom as f32 + base + KEYBOARD_GAP - keyboard_top
        });
        pan.unwrap_or(0.).clamp(0., insets.keyboard)
    } else {
        0.
    };
    panned.pan = pan;
    pan
}

/// Feeds the insets the activity reports into `state`, for the life of the app.
pub(crate) fn watch_insets(mut state: State<Insets>) {
    let (tx, mut rx) = mpsc::unbounded();
    {
        let mut slot = INSETS.lock().unwrap();
        if let Some(insets) = slot.0 {
            state.set(insets);
        }
        slot.1 = Some(tx);
    }
    spawn_in_window(async move {
        while let Some(insets) = rx.next().await {
            // Android closes the keyboard by itself, on Back, and the field keeps the focus, so
            // the keyboard would come back: the field lets go of it before the render this causes.
            if state.peek().keyboard > 0. && insets.keyboard == 0. {
                release_text_focus();
            }
            state.set_if_modified(insets);
        }
    });
}

/// Feeds the invites' links the app is opened with into `state`, for the life of the app.
pub(crate) fn watch_opened(mut state: State<Option<String>>) {
    let (tx, mut rx) = mpsc::unbounded();
    {
        let mut slot = OPENED.lock().unwrap();
        if let Some(link) = slot.0.take() {
            state.set(Some(link));
        }
        slot.1 = Some(tx);
    }
    spawn_in_window(async move {
        while let Some(link) = rx.next().await {
            state.set(Some(link));
        }
    });
}

/// Takes the focus off the text field that has it, if one does: onto Freya's root node, which
/// leaves nothing focused.
fn release_text_focus() {
    let window = Platform::get().current_window();
    if is_ime_role(window.focused_accessibility_node.peek().role()) {
        window.send(WindowCommand::FocusAccessibilityNode(
            AccessibilityFocusStrategy::Node(AccessibilityId(0)),
        ));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_almanac_android_Native_result(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    id: i64,
    data: JByteArray<'_>,
    error: JString<'_>,
) {
    let outcome = unowned_env.with_env(|env| -> jni::errors::Result<()> {
        let result = if error.is_null() {
            Ok(if data.is_null() {
                vec![]
            } else {
                env.convert_byte_array(&data)?
            })
        } else {
            Err(explained(&error.try_to_string(env)?))
        };
        let tx = PENDING.lock().unwrap().get_or_insert_default().remove(&id);
        if let Some(tx) = tx {
            let _ = tx.send(result);
        }
        Ok(())
    });
    outcome.resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_almanac_android_Native_insets(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
    keyboard: f32,
) {
    let insets = Insets {
        left,
        top,
        right,
        bottom,
        keyboard,
    };
    let mut slot = INSETS.lock().unwrap();
    slot.0 = Some(insets);
    if let Some(tx) = &slot.1 {
        let _ = tx.unbounded_send(insets);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_almanac_android_Native_opened(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    link: JString<'_>,
) {
    let outcome = unowned_env.with_env(|env| -> jni::errors::Result<()> {
        let link = link.try_to_string(env)?;
        let mut slot = OPENED.lock().unwrap();
        match &slot.1 {
            Some(tx) => drop(tx.unbounded_send(link)),
            None => slot.0 = Some(link),
        }
        Ok(())
    });
    outcome.resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}
