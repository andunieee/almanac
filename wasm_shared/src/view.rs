//! A view's side (see [`ribolita_common::view`] for the whole picture): a function from a
//! [`ViewRequest`] to a [`ViewResponse`], exported with [`view_app!`](crate::view_app):
//!
//! ```ignore
//! fn report(request: &ViewRequest) -> ViewResponse {
//!     let total: i64 = state_get(key_path!("all", "total")).unwrap_or(0);
//!     ViewResponse::html(format!("<h1>{total}</h1>"))
//! }
//!
//! ribolita_wasm_shared::view_app!(report);
//! ```
//!
//! It reads the state of the program it's set up with through [`state_get`](crate::state_get),
//! as programs do, and entries through [`entries`].

pub use ribolita_common::view::{EntriesQuery, ViewRequest, ViewResponse};
use ribolita_common::{ROW_COUNT_BYTES, entry::Entry};
use std::alloc::{Layout, dealloc};

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn view_entries(ptr: *const u8, len: usize) -> *const u8;
    fn view_respond(ptr: *const u8, len: usize);
}

/// The live entries `query` matches, in the order they're applied in.
pub fn entries(query: &EntriesQuery) -> Result<Vec<Entry>, String> {
    let encoded = rmp_serde::to_vec_named(query).map_err(|e| e.to_string())?;
    let ptr = unsafe { view_entries(encoded.as_ptr(), encoded.len()) };
    if (ptr as isize) <= 0 {
        return Err("the host couldn't read the entries".into());
    }
    // the host allocated `[u32 len][entries]` with our `malloc` and hands ownership to us
    unsafe {
        let len_bytes = core::slice::from_raw_parts(ptr, ROW_COUNT_BYTES);
        let len = u32::from_le_bytes(len_bytes.try_into().unwrap()) as usize;
        let bytes = core::slice::from_raw_parts(ptr.add(ROW_COUNT_BYTES), len);
        let result = rmp_serde::from_slice(bytes).map_err(|e| e.to_string());
        dealloc(
            ptr as *mut u8,
            Layout::from_size_align_unchecked(ROW_COUNT_BYTES + len, 1),
        );
        result
    }
}

#[doc(hidden)]
pub fn respond(response: &ViewResponse) {
    let encoded = rmp_serde::to_vec_named(response).unwrap_or_default();
    unsafe { view_respond(encoded.as_ptr(), encoded.len()) }
}

#[doc(hidden)]
/// # Safety
///
/// `ptr` and `len` must be a buffer the host allocated with our `malloc` for this call.
pub unsafe fn take(ptr: *mut u8, len: usize) -> Option<ViewRequest> {
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let parsed = rmp_serde::from_slice(bytes).ok();
    if len > 0 {
        // the host allocated it with our `malloc`, which uses an alignment of 1
        unsafe { dealloc(ptr, Layout::from_size_align_unchecked(len, 1)) };
    }
    parsed
}

/// Exports a function from `&ViewRequest` to `ViewResponse` as the view, with the `init` views
/// export (which sets up the logger).
#[macro_export]
macro_rules! view_app {
    ($handler:path) => {
        mod __ribolita_view {
            use super::*;

            static LOGGER: $crate::logger::Logger = $crate::logger::Logger;

            #[unsafe(no_mangle)]
            pub extern "C" fn init() {
                let _ = $crate::log::set_logger(&LOGGER);
                $crate::log::set_max_level($crate::log::LevelFilter::Info);
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn view(ptr: *mut u8, len: usize) {
                let response = match unsafe { $crate::view::take(ptr, len) } {
                    Some(request) => $handler(&request),
                    None => $crate::view::ViewResponse::text("Bad request").status(400),
                };
                $crate::view::respond(&response);
            }
        }
    };
}
