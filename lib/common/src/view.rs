//! What a view and its host exchange. A view is a wasm module a server runs to answer HTTP
//! requests from what a ledger holds: it gets a [`ViewRequest`] and answers with a
//! [`ViewResponse`] of any kind (an HTML page, a CSV, a PDF…). It reads the state of the
//! program it's set up with, the way programs do, and asks for entries with an
//! [`EntriesQuery`]; it can't change anything.
//!
//! A view exports `memory`, `malloc`, `init()` and `view(ptr, len)`, which gets the request,
//! encoded with MessagePack, in a buffer the host allocated with its `malloc` (the view owns
//! it). It answers by calling `view_respond(ptr, len)` with the response, encoded the same way,
//! before it returns. It may call `view_entries(ptr, len)` with a query: the host answers with
//! `[u32 len][the matching entries, encoded]`, allocated with the view's `malloc`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::entry::Entry;

/// An HTTP request, as the view sees it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ViewRequest {
    /// `GET`, `POST`…
    pub method: String,
    /// the path under the view's own, starting with `/`: `/2026-12` for `/v/report/2026-12`
    pub path: String,
    /// the query string's parameters, decoded, in order (a name may repeat)
    pub query: Vec<(String, String)>,
    /// the request's headers, names in lowercase, but for those that carry credentials
    pub headers: Vec<(String, String)>,
    #[serde(with = "serde_bytes")]
    pub body: Vec<u8>,
    /// the view's settings, as its admin set them up
    pub params: BTreeMap<String, String>,
    /// who's asking, when the view is only for some users
    pub user: Option<String>,
    /// where the view is served, without a trailing slash (`/v/report`), to make links with
    pub base: String,
}

impl ViewRequest {
    /// The first query parameter called `name`.
    pub fn query(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }

    /// The parameter `name` of the view's settings.
    pub fn param(&self, name: &str) -> Option<&str> {
        self.params.get(name).map(String::as_str)
    }
}

/// What a view answers with.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ViewResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    #[serde(with = "serde_bytes")]
    pub body: Vec<u8>,
}

impl ViewResponse {
    /// A 200 with `body` of type `content_type`.
    pub fn new(content_type: &str, body: impl Into<Vec<u8>>) -> Self {
        ViewResponse {
            status: 200,
            headers: vec![("content-type".into(), content_type.into())],
            body: body.into(),
        }
    }

    pub fn html(body: impl Into<String>) -> Self {
        Self::new("text/html; charset=utf-8", body.into())
    }

    pub fn text(body: impl Into<String>) -> Self {
        Self::new("text/plain; charset=utf-8", body.into())
    }

    pub fn status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    pub fn header(mut self, name: &str, value: impl Into<String>) -> Self {
        self.headers.push((name.to_lowercase(), value.into()));
        self
    }

    /// Asks the browser to save the body as `filename` instead of showing it.
    pub fn download(self, filename: &str) -> Self {
        let filename = filename.replace(['"', '\\'], "");
        self.header(
            "content-disposition",
            format!("attachment; filename=\"{filename}\""),
        )
    }

    pub fn not_found() -> Self {
        Self::text("Not found").status(404)
    }
}

/// Which entries a view wants: those that happened at `since <= when < until` (seconds since
/// the unix epoch), of the given kinds (any if empty), in the order they're applied in. With a
/// `limit`, the oldest ones if `since` is given, the newest ones otherwise. Deleted entries
/// aren't there.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EntriesQuery {
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub limit: Option<usize>,
    pub kinds: Vec<String>,
}

/// The entries the host answers an [`EntriesQuery`] with: their versions in effect, without
/// signatures.
pub type Entries = Vec<Entry>;
