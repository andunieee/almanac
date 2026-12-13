//! A report's side (see [`rigatonn_common::report`] for the whole picture): a function from a
//! [`ReportRequest`] to a [`ReportResponse`], exported with [`report_app!`](crate::report_app):
//!
//! ```ignore
//! fn report(request: &ReportRequest) -> ReportResponse {
//!     let total: i64 = state_get(key_path!("all", "total")).unwrap_or(0);
//!     ReportResponse::html(format!("<h1>{total}</h1>"))
//! }
//!
//! rigatonn_wasm_shared::report_app!(report);
//! ```
//!
//! It reads the ledger's state through [`state_get`](crate::state_get), as state modules do, and
//! entries through [`entries`].

pub use rigatonn_common::report::{EntriesQuery, ReportRequest, ReportResponse};
use rigatonn_common::{ROW_COUNT_BYTES, entry::Entry};
use std::alloc::{Layout, dealloc};

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn report_entries(ptr: *const u8, len: usize) -> *const u8;
    fn report_respond(ptr: *const u8, len: usize);
}

/// The live entries `query` matches, in the order they're applied in.
pub fn entries(query: &EntriesQuery) -> Result<Vec<Entry>, String> {
    let encoded = rmp_serde::to_vec_named(query).map_err(|e| e.to_string())?;
    let ptr = unsafe { report_entries(encoded.as_ptr(), encoded.len()) };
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
pub fn respond(response: &ReportResponse) {
    let encoded = rmp_serde::to_vec_named(response).unwrap_or_default();
    unsafe { report_respond(encoded.as_ptr(), encoded.len()) }
}

#[doc(hidden)]
/// # Safety
///
/// `ptr` and `len` must be a buffer the host allocated with our `malloc` for this call.
pub unsafe fn take(ptr: *mut u8, len: usize) -> Option<ReportRequest> {
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let parsed = rmp_serde::from_slice(bytes).ok();
    if len > 0 {
        // the host allocated it with our `malloc`, which uses an alignment of 1
        unsafe { dealloc(ptr, Layout::from_size_align_unchecked(len, 1)) };
    }
    parsed
}

/// Exports a function from `&ReportRequest` to `ReportResponse` as the report, with the `init`
/// export (which sets up the logger).
#[macro_export]
macro_rules! report_app {
    ($handler:path) => {
        mod __rigatonn_report {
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
            // exported as `report`, which the handler may be called too
            #[unsafe(export_name = "report")]
            pub unsafe extern "C" fn __report(ptr: *mut u8, len: usize) {
                let response = match unsafe { $crate::report::take(ptr, len) } {
                    Some(request) => $handler(&request),
                    None => $crate::report::ReportResponse::text("Bad request").status(400),
                };
                $crate::report::respond(&response);
            }
        }
    };
}
