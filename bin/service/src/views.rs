//! Users' views, at `/v/<id>`: the built-in query view of one of their ledgers, one of the
//! reports a ledger's config names (see `programs`), or a wasm module a model wrote here before
//! ledgers had programs. A view is open to anyone, to anyone with its link
//! (`/v/<id>#<token>`), or only to its owner, signed in to the dashboard. What a view burns is
//! its owner's, and a view whose owner reached their limit answers 402 until they raise it.

use crate::{
    auth,
    billing::Metric,
    db::{Access, View, ViewKind},
    state::AppState,
    web,
};
use axum::{
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use rigatonn_serve::reports::{self as served, ledger_of};
use std::sync::Arc;

/// Whether `id` can be a view's address: lowercase letters, digits and dashes, 2 to 40 of them,
/// not starting with a dash.
pub fn valid_id(id: &str) -> bool {
    (2..=40).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !id.starts_with('-')
}

/// Deletes the modules no view runs anymore.
pub fn keep_used(state: &AppState) {
    if let Ok(modules) = state.db.view_modules() {
        state.views.keep(modules.iter().map(String::as_str));
    }
}

/// `/v/<id>`, without a path under it.
pub async fn root(
    state: State<Arc<AppState>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    serve(state, id, String::new(), method, uri, headers, body).await
}

/// `/v/<id>/<path>`
pub async fn under(
    state: State<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    serve(state, id, path, method, uri, headers, body).await
}

async fn serve(
    State(state): State<Arc<AppState>>,
    id: String,
    path: String,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(view) = state.db.view(&id).ok().flatten().filter(|v| v.enabled) else {
        return (StatusCode::NOT_FOUND, "No such view").into_response();
    };
    let base = format!("/v/{}", view.id);
    let title = if view.title.is_empty() {
        view.id.clone()
    } else {
        view.title.clone()
    };
    match (view.access, &view.link) {
        (Access::Public, _) => {}
        (Access::Link, Some(link)) => {
            if let Err(page) = served::with_link(&view.id, &base, &title, link, 30, &headers) {
                return page;
            }
        }
        (Access::Link, None) | (Access::Private, _) => {
            if auth::signed_in_user(&state, &headers).is_none_or(|u| u.id != view.user) {
                return (
                    StatusCode::UNAUTHORIZED,
                    "Only its owner may see this view: sign in to the dashboard first",
                )
                    .into_response();
            }
        }
    }
    let Ok(Some(owner)) = state.db.user(view.user) else {
        return (StatusCode::NOT_FOUND, "No such view").into_response();
    };
    if auth::may_spend(&state, &owner).is_err() {
        return (
            StatusCode::PAYMENT_REQUIRED,
            "This view is paused: its owner reached their spending limit for the month",
        )
            .into_response();
    }
    match view.kind.clone() {
        ViewKind::Query => {
            let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
            match parts.as_slice() {
                ["api", ..] => {
                    let allowed = |ledger: &str| ledger == view.ledger;
                    served::query_api(
                        &state.peer.library,
                        allowed,
                        &title,
                        "query",
                        &parts,
                        uri.query(),
                    )
                    .await
                }
                _ => web::serve("query", &path, &base),
            }
        }
        ViewKind::Wasm(hash) => {
            let request = served::request(
                &method,
                &path,
                &uri,
                &headers,
                body,
                view.params.clone(),
                None,
                base,
            );
            wasm_view(state, view, Module::Here(hash), request).await
        }
        ViewKind::Ledger(name) => {
            let request = served::request(
                &method,
                &path,
                &uri,
                &headers,
                body,
                view.params.clone(),
                None,
                base,
            );
            wasm_view(state, view, Module::Ledgers(name), request).await
        }
    }
}

/// Where a view's module is.
enum Module {
    /// kept here, by its hash
    Here(String),
    /// named by its ledger's config, which this is the name of
    Ledgers(String),
}

async fn wasm_view(
    state: Arc<AppState>,
    view: View,
    module: Module,
    request: rigatonn_common::report::ReportRequest,
) -> Response {
    let run = tokio::task::spawn_blocking(move || {
        let Some(ledger) = ledger_of(&state.peer.library, &view.ledger) else {
            return Err("its ledger isn't here".to_string());
        };
        let (answer, burned) = match module {
            Module::Here(hash) => state.views.run(&hash, ledger, &request),
            Module::Ledgers(name) => state
                .views
                .run_ledger(ledger, &name, &request)
                .unwrap_or_else(|| (Err(format!("its ledger has no view called {name}")), 0)),
        };
        let _ = state
            .db
            .add_usage(view.user, &view.ledger, Metric::ViewFuel, burned as i64);
        answer
    })
    .await;
    served::response(run.unwrap_or_else(|err| Err(err.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_slugs() {
        assert!(valid_id("ana-sales"));
        assert!(!valid_id("a"));
        assert!(!valid_id("-a"));
        assert!(!valid_id("Ana"));
        assert!(!valid_id("a/b"));
    }
}
