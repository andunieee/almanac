//! The bridge to the Java side (`ribolita.android.RibolitaActivity`).
//!
//! Rust asks with `activity.request(op, id, data)` and Java answers, on its own time, through the
//! static native `Native.result(id, data, error)`. The activity also reports the window insets
//! through `Native`.

use std::{
    collections::HashMap,
    future::Future,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicI64, Ordering},
    },
};

use freya::prelude::*;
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
            state.set_if_modified(insets);
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_ribolita_android_Native_result(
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
            Err(error.try_to_string(env)?)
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
pub extern "system" fn Java_ribolita_android_Native_insets(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
) {
    let insets = Insets {
        left,
        top,
        right,
        bottom,
    };
    let mut slot = INSETS.lock().unwrap();
    slot.0 = Some(insets);
    if let Some(tx) = &slot.1 {
        let _ = tx.unbounded_send(insets);
    }
}
