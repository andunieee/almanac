//! What a server peer serves, shared by the servers that serve it (the single-admin
//! `almanac_server`, and hosted ones):
//!
//! - [`ledgers`]: the operations behind the HTTP API, on the ledgers a [`ledgers::Peer`] holds;
//! - [`reports`]: wasm reports served over HTTP (their parameters from the query string, their
//!   files as responses), the built-in query view's JSON, and the cookies and links that say who
//!   may open them;
//! - [`assets`]: pages built into a server's binary.
//!
//! Models writing programs, and compiling them, are `almanac_write`'s, re-exported here for the
//! hosted service.

pub mod assets;
pub mod error;
pub mod ledgers;
pub mod reports;

pub use almanac_write::{self as write, compile, states};

pub use error::ApiError;
pub use almanac_llm as llm;

pub use almanac_write::random_hex;

/// Whether `a` and `b` are the same, taking as long whatever they share.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
