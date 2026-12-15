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
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use rigatonn_serve::reports::{self as served, Module, ledger_of};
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
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    serve(state, id, String::new(), uri, headers).await
}

/// `/v/<id>/<path>`
pub async fn under(
    state: State<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    serve(state, id, path, uri, headers).await
}

async fn serve(
    State(state): State<Arc<AppState>>,
    id: String,
    path: String,
    uri: Uri,
    headers: HeaderMap,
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
        // a report makes one file: there's nothing under its address
        ViewKind::Wasm(_) | ViewKind::Ledger(_) if !path.is_empty() => {
            (StatusCode::NOT_FOUND, "Not found").into_response()
        }
        ViewKind::Wasm(hash) => wasm_view(state, view, title, Module::Here(hash), uri).await,
        ViewKind::Ledger(name) => wasm_view(state, view, title, Module::Ledgers(name), uri).await,
    }
}

async fn wasm_view(
    state: Arc<AppState>,
    view: View,
    title: String,
    module: Module,
    uri: Uri,
) -> Response {
    let served = tokio::task::spawn_blocking(move || {
        let Some(ledger) = ledger_of(&state.peer.library, &view.ledger) else {
            return Err("its ledger isn't here".to_string());
        };
        let (response, burned) =
            state
                .views
                .serve(&module, ledger, &title, uri.query(), &view.params);
        let _ = state
            .db
            .add_usage(view.user, &view.ledger, Metric::ViewFuel, burned as i64);
        Ok(response)
    })
    .await;
    match served {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => served::failed(&err),
        Err(err) => served::failed(&err.to_string()),
    }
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
