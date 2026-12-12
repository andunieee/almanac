//! What a server peer serves, shared by the servers that serve it (the single-admin
//! `rigatonn_server`, and hosted ones):
//!
//! - [`ledgers`]: the operations behind the HTTP API, on the ledgers a [`ledgers::Peer`] holds;
//! - [`views`]: wasm modules answering HTTP from a ledger, the built-in query view's JSON, and the
//!   cookies and links that say who may open them;
//! - [`compile`]: one file of Rust into a wasm module (a view or a state module), in a sandbox;
//! - [`writer`] and [`state modules`]: models writing views and state modules with tools, until
//! - they compile and work on real (or made up) data;
//! - [`assets`]: pages built into a server's binary.

pub mod agent;
pub mod assets;
pub mod compile;
pub mod error;
pub mod ledgers;
#[cfg(target_os = "linux")]
mod sandbox;
pub mod states;
pub mod views;
pub mod writer;

pub use error::ApiError;
pub use rigatonn_llm as llm;

use rand::{RngCore, rngs::OsRng};

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    OsRng.fill_bytes(&mut buf);
    rigatonn_common::entry::to_hex(&buf)
}

/// Whether `a` and `b` are the same, taking as long whatever they share.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
