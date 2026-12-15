//! A report's side (see [`rigatonn_common::report`] for the whole picture): the parameters it
//! takes, and a file made from their values, exported with [`report_app!`](crate::report_app):
//!
//! ```ignore
//! struct Totals;
//!
//! impl Report for Totals {
//!     fn params() -> Vec<Param> {
//!         vec![Param::month("month").label("Month").required()]
//!     }
//!
//!     fn report(params: &Params) -> Result<ReportFile, String> {
//!         let month = params.get("month").ok_or("which month?")?;
//!         let total: i64 = state_get(key_path!("months", month, "total")).unwrap_or(0);
//!         Ok(ReportFile::html(&format!("totals-{month}"), format!("<h1>{total}</h1>")))
//!     }
//! }
//!
//! rigatonn_wasm_shared::report_app!(Totals);
//! ```
//!
//! It reads the ledger's state through [`state_get`](crate::state_get), as state modules do, and
//! entries through [`entries`].

pub use rigatonn_common::report::{
    Choice, EntriesQuery, Param, ParamKind, Params, ReportFile, escape_html,
};
use rigatonn_common::{ROW_COUNT_BYTES, entry::Entry};
use serde::Serialize;
use std::alloc::{Layout, dealloc};

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn report_entries(ptr: *const u8, len: usize) -> *const u8;
    fn report_respond(ptr: *const u8, len: usize);
}

/// A report: the parameters it takes, and the file it makes from their values.
pub trait Report {
    /// The parameters it takes, which hosts ask for (none by default). They may come from the
    /// state: the months there are, as the choices of one.
    fn params() -> Vec<Param> {
        Vec::new()
    }

    /// The file it makes from `params`, the values given (with the defaults of those that
    /// weren't): or why it can't, said to whoever asked for it.
    fn report(params: &Params) -> Result<ReportFile, String>;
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
pub fn respond(answer: &impl Serialize) {
    let encoded = rmp_serde::to_vec_named(answer).unwrap_or_default();
    unsafe { report_respond(encoded.as_ptr(), encoded.len()) }
}

#[doc(hidden)]
/// Runs `R` with the parameters in the buffer the host allocated, and answers with the file.
///
/// # Safety
///
/// `ptr` and `len` must be a buffer the host allocated with our `malloc` for this call.
pub unsafe fn run<R: Report>(ptr: *mut u8, len: usize) {
    let bytes = unsafe { core::slice::from_raw_parts(ptr, len) };
    let parsed: Result<Params, _> = rmp_serde::from_slice(bytes);
    if len > 0 {
        // the host allocated it with our `malloc`, which uses an alignment of 1
        unsafe { dealloc(ptr, Layout::from_size_align_unchecked(len, 1)) };
    }
    let answer = match parsed {
        Err(err) => Err(format!("the parameters can't be read: {err}")),
        Ok(params) => {
            let wanted = R::params();
            let params = params.with_defaults(&wanted);
            match params.missing(&wanted).first() {
                Some(missing) => Err(format!("Say what {} is.", missing.shown())),
                None => R::report(&params),
            }
        }
    };
    respond(&answer);
}

/// Exports a type implementing [`Report`] as the report, with the `init` export (which sets up
/// the logger).
#[macro_export]
macro_rules! report_app {
    ($report:ty) => {
        mod __rigatonn_report {
            use super::*;

            static LOGGER: $crate::logger::Logger = $crate::logger::Logger;

            #[unsafe(no_mangle)]
            pub extern "C" fn init() {
                let _ = $crate::log::set_logger(&LOGGER);
                $crate::log::set_max_level($crate::log::LevelFilter::Info);
            }

            #[unsafe(no_mangle)]
            pub extern "C" fn report_params() {
                $crate::report::respond(&<$report as $crate::report::Report>::params());
            }

            /// # Safety
            ///
            /// `ptr` and `len` must be a buffer the host allocated for this call.
            #[unsafe(no_mangle)]
            pub unsafe extern "C" fn report(ptr: *mut u8, len: usize) {
                unsafe { $crate::report::run::<$report>(ptr, len) }
            }
        }
    };
}
