//! The public side: views, at `/v/<id>`, which the admins choose and set up in the dashboard.
//! Some are built in (they can be turned off, not deleted); the others are wasm modules that
//! answer HTTP requests from what a ledger holds (see `rigatonn::ViewHost`).
//!
//! A view is open to anyone, to anyone with its link (`/v/<id>#<token>`), or to some users
//! only: they sign in with HTTP's basic authentication, and get a cookie that keeps them signed
//! in for as many days as the view says.

use crate::{
    api::AppState,
    assets,
    settings::{self, View, ViewKind},
};
use axum::{
    body::Bytes,
    extract::{Path, State as AxumState},
    http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use rigatonn_common::view::ViewRequest;
pub use rigatonn_serve::views::ledger_of;
use rigatonn_serve::views::{self as served, basic_auth, cookie_user, sign_cookie};
use std::sync::Arc;

pub use rigatonn_serve::views::{MAX_BODY, entries};

const COOKIE: &str = "rigatonn_session";

/// `/v/<id>`, without a path under it.
pub(crate) async fn root(
    state: AxumState<Arc<AppState>>,
    Path(id): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    serve(state, id, String::new(), method, uri, headers, body).await
}

/// `/v/<id>/<path>`
pub(crate) async fn under(
    state: AxumState<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    serve(state, id, path, method, uri, headers, body).await
}

async fn serve(
    AxumState(state): AxumState<Arc<AppState>>,
    id: String,
    path: String,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let Some(view) = state
        .settings
        .read()
        .views
        .iter()
        .find(|v| v.id == id && v.enabled)
        .cloned()
    else {
        return (StatusCode::NOT_FOUND, "No such view").into_response();
    };
    let (user, cookie) = match signed_in(&state, &view, &headers) {
        Ok(signed) => signed,
        Err(response) => return response,
    };
    let base = format!("/v/{}", view.id);
    let mut response = match view.kind.clone() {
        ViewKind::Builtin(builtin) => match builtin.as_str() {
            "query" | "ask" => {
                let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
                match parts.as_slice() {
                    ["api", "ask", rest @ ..] if builtin == "ask" => {
                        crate::ask::serve(&state, &view, &user, rest, &method, &body).await
                    }
                    _ => query_view(&state, &view, &base, &path, uri.query()).await,
                }
            }
            _ => (StatusCode::NOT_FOUND, "No such view").into_response(),
        },
        ViewKind::Wasm(hash) => {
            let request = served::request(
                &method,
                &path,
                &uri,
                &headers,
                body,
                view.params.clone(),
                user.clone(),
                base.clone(),
            );
            wasm_view(state.clone(), view, Module::Here(hash), request).await
        }
        ViewKind::Ledger(name) => {
            let request = served::request(
                &method,
                &path,
                &uri,
                &headers,
                body,
                view.params.clone(),
                user.clone(),
                base.clone(),
            );
            wasm_view(state.clone(), view, Module::Ledgers(name), request).await
        }
    };
    if let Some(cookie) = cookie
        && let Ok(value) = HeaderValue::from_str(&cookie)
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// Who's asking, for views only some users may open, and the cookie to keep them signed in
/// when they just did. A response asking them to sign in otherwise.
fn signed_in(
    state: &AppState,
    view: &View,
    headers: &HeaderMap,
) -> Result<(Option<String>, Option<String>), Response> {
    if let Some(link) = &view.link {
        let base = format!("/v/{}", view.id);
        return served::with_link(
            &view.id,
            &base,
            view.title(),
            link,
            view.session_days,
            headers,
        )
        .map(|()| (None, None));
    }
    let Some(allowed) = &view.users else {
        return Ok((None, None));
    };
    let secret = state.settings.read().secret.clone();
    // a cookie of a user who may still open the view
    if let Some(user) = cookie_user(headers, COOKIE, &secret)
        && allowed.contains(&user)
        && state.settings.read().users.iter().any(|u| u.name == user)
    {
        return Ok((Some(user), None));
    }
    if let Some((name, password)) = basic_auth(headers) {
        let hash = state
            .settings
            .read()
            .users
            .iter()
            .find(|u| u.name == name)
            .map(|u| u.password.clone());
        if allowed.contains(&name)
            && hash.is_some_and(|hash| settings::verify_password(&hash, &password))
        {
            let days = view.session_days.max(1);
            let until = rigatonn::now_secs() + u64::from(days) * 86_400;
            let cookie = format!(
                "{COOKIE}={}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax",
                sign_cookie(&name, until, &secret),
                u64::from(days) * 86_400
            );
            return Ok((Some(name), Some(cookie)));
        }
    }
    let realm = view.title().replace('"', "");
    Err((
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            format!("Basic realm=\"{realm}\", charset=\"UTF-8\""),
        )],
        "Sign in to see this view",
    )
        .into_response())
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
    request: ViewRequest,
) -> Response {
    let run = tokio::task::spawn_blocking(move || {
        let ledger = match &view.ledger {
            Some(id) => ledger_of(&state.peer.library, id).ok_or("its ledger isn't here")?,
            None => return Err("it isn't set up with a ledger".to_string()),
        };
        match module {
            Module::Here(hash) => state.views.run(&hash, ledger, &request).0,
            Module::Ledgers(name) => match state.views.run_ledger(ledger, &name, &request) {
                Some((response, _)) => response,
                None => Err(format!("its ledger has no view called {name} anymore")),
            },
        }
    })
    .await;
    served::response(run.unwrap_or_else(|err| Err(err.to_string())))
}

// The built-in query view: a page (a leptos app, built into `web/query`) and the JSON it reads

async fn query_view(
    state: &Arc<AppState>,
    view: &View,
    base: &str,
    path: &str,
    query: Option<&str>,
) -> Response {
    let allowed = |id: &str| view.ledger.as_deref().is_none_or(|l| l == id);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        ["api", ..] => {
            let kind = view.builtin().unwrap_or("query");
            served::query_api(
                &state.peer.library,
                allowed,
                view.title(),
                kind,
                &parts,
                query,
            )
            .await
        }
        _ => assets::serve("query", path, base),
    }
}

/// Deletes the modules no view runs anymore.
pub fn keep_used(state: &AppState) {
    let views = state.settings.get().views;
    state.views.keep(views.iter().filter_map(|v| match &v.kind {
        ViewKind::Wasm(hash) => Some(hash.as_str()),
        ViewKind::Builtin(_) | ViewKind::Ledger(_) => None,
    }));
}
