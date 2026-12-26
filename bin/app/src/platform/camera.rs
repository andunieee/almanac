//! The camera, for scanning QR codes on Android, drawn by the app.
//!
//! While it's open, the activity runs CameraX and hands each frame to `Native.cameraFrame`. The
//! frame is turned upright to be shown, and a decoder thread looks for a QR code in the latest
//! one. The contents of the first code found go to whom opened it, and the camera closes.

use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
    mpsc::{Receiver, SyncSender, TrySendError, sync_channel},
};

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use jni::{
    EnvUnowned,
    objects::{JByteBuffer, JClass, JString},
};

use super::{
    android,
    qr::{Frame, Luma, decode, upright},
};

/// What the camera saw.
pub enum Seen {
    /// a frame is waiting to be shown: take it with [`frame`]
    Frame,
    Code(String),
    /// why it can't be used
    Error(String),
}

/// Whom to tell what the camera sees, while it's open.
static OPEN: Mutex<Option<UnboundedSender<Seen>>> = Mutex::new(None);
/// The latest upright frame, waiting to be shown.
static FRAME: Mutex<Option<Frame>> = Mutex::new(None);
/// Whether [`Seen::Frame`] was told and the frame not taken yet.
static FRAME_TOLD: AtomicBool = AtomicBool::new(false);
/// Whether a code was found since the camera opened: later frames are ignored.
static FOUND: AtomicBool = AtomicBool::new(false);
/// Frames for the decoder thread. It holds one: when it's busy, newer frames skip decoding.
static DECODER: OnceLock<SyncSender<Luma>> = OnceLock::new();

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Opens the camera (asking for it first, if needed). What it sees comes on the receiver until
/// it's closed.
pub fn open() -> UnboundedReceiver<Seen> {
    let (tx, rx) = unbounded();
    *lock(&OPEN) = Some(tx);
    FOUND.store(false, Ordering::SeqCst);
    lock(&FRAME).take();
    FRAME_TOLD.store(false, Ordering::SeqCst);
    android::send("camera_open", &[]);
    rx
}

/// Closes the camera.
pub fn close() {
    lock(&OPEN).take();
    android::send("camera_close", &[]);
}

/// The frame to show, if one came since the last.
pub fn frame() -> Option<Frame> {
    FRAME_TOLD.store(false, Ordering::SeqCst);
    lock(&FRAME).take()
}

fn tell(seen: Seen) {
    if let Some(tx) = lock(&OPEN).as_ref() {
        let _ = tx.unbounded_send(seen);
    }
}

fn decoder() -> &'static SyncSender<Luma> {
    DECODER.get_or_init(|| {
        let (sender, frames) = sync_channel(1);
        std::thread::Builder::new()
            .name("qr-decoder".into())
            .spawn(move || decode_frames(frames))
            .expect("spawn the QR decoder");
        sender
    })
}

fn decode_frames(frames: Receiver<Luma>) {
    for luma in frames {
        if FOUND.load(Ordering::SeqCst) {
            continue;
        }
        if let Some(code) = decode(&luma)
            && !FOUND.swap(true, Ordering::SeqCst)
        {
            tell(Seen::Code(code));
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_almanac_android_Native_cameraFrame(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    buffer: JByteBuffer<'_>,
    width: i32,
    height: i32,
    row_stride: i32,
    rotation: i32,
) {
    let outcome = unowned_env.with_env(|env| -> jni::errors::Result<()> {
        if FOUND.load(Ordering::SeqCst) || lock(&OPEN).is_none() {
            return Ok(());
        }
        let (Ok(width), Ok(height), Ok(stride)) = (
            usize::try_from(width),
            usize::try_from(height),
            usize::try_from(row_stride),
        ) else {
            return Ok(());
        };
        let address = env.get_direct_buffer_address(&buffer)?;
        let capacity = env.get_direct_buffer_capacity(&buffer)?;
        if width == 0
            || height == 0
            || stride < width * 4
            || capacity < stride * (height - 1) + width * 4
        {
            return Ok(());
        }
        // SAFETY: the buffer is the frame's plane, which CameraX keeps until the analyzer returns
        let src = unsafe { std::slice::from_raw_parts(address, capacity) };
        let (frame, luma) = upright(src, width, height, stride, rotation.rem_euclid(360) as u32);
        *lock(&FRAME) = Some(frame);
        if !FRAME_TOLD.swap(true, Ordering::SeqCst) {
            tell(Seen::Frame);
        }
        if let Err(TrySendError::Disconnected(_)) = decoder().try_send(luma) {
            log::warn!("the QR decoder stopped");
        }
        Ok(())
    });
    outcome.resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_almanac_android_Native_cameraError(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    message: JString<'_>,
) {
    let outcome = unowned_env.with_env(|env| -> jni::errors::Result<()> {
        tell(Seen::Error(android::explained(&message.try_to_string(env)?)));
        Ok(())
    });
    outcome.resolve::<jni::errors::ThrowRuntimeExAndDefault>();
}
