//! The public side: reports, at `/v/<id>`, which the admins choose and set up in the dashboard.
//! Some are built in (they can be turned off, not deleted); the others are wasm modules that make
//! a file from what a ledger holds, given parameters from the query string (see
//! `rigatonn_serve::reports`): `/v/<id>?month=2026-12`.
//!
//! A report is open to anyone, to anyone with its link (`/v/<id>#<token>`), or to some users
//! only: they sign in with HTTP's basic authentication, and get a cookie that keeps them signed
//! in for as many days as the report says.

use crate::{
    api::AppState,
    assets,
    settings::{self, Report, ReportKind},
};
use axum::{
    extract::{Path, State as AxumState},
    http::{HeaderMap, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
pub use rigatonn_serve::reports::ledger_of;
use rigatonn_serve::reports::{self as served, Module, basic_auth, cookie_user, sign_cookie};
use std::sync::Arc;

const COOKIE: &str = "rigatonn_session";

/// `/v/<id>`, without a path under it.
pub(crate) async fn root(
    state: AxumState<Arc<AppState>>,
    Path(id): Path<String>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    serve(state, id, String::new(), uri, headers).await
}

/// `/v/<id>/<path>`
pub(crate) async fn under(
    state: AxumState<Arc<AppState>>,
    Path((id, path)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    serve(state, id, path, uri, headers).await
}

async fn serve(
    AxumState(state): AxumState<Arc<AppState>>,
    id: String,
    path: String,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(report) = state
        .settings
        .read()
        .reports
        .iter()
        .find(|v| v.id == id && v.enabled)
        .cloned()
    else {
        return (StatusCode::NOT_FOUND, "No such report").into_response();
    };
    let (_user, cookie) = match signed_in(&state, &report, &headers) {
        Ok(signed) => signed,
        Err(response) => return response,
    };
    let base = format!("/v/{}", report.id);
    let mut response = match report.kind.clone() {
        ReportKind::Builtin(builtin) => match builtin.as_str() {
            "query" => query_report(&state, &report, &base, &path, uri.query()).await,
            _ => (StatusCode::NOT_FOUND, "No such report").into_response(),
        },
        // a report makes one file: there's nothing under its address
        ReportKind::Wasm(_) | ReportKind::Ledger(_) if !path.is_empty() => {
            (StatusCode::NOT_FOUND, "Not found").into_response()
        }
        ReportKind::Wasm(hash) => wasm_report(state.clone(), report, Module::Here(hash), uri).await,
        ReportKind::Ledger(name) => {
            wasm_report(state.clone(), report, Module::Ledgers(name), uri).await
        }
    };
    if let Some(cookie) = cookie
        && let Ok(value) = HeaderValue::from_str(&cookie)
    {
        response.headers_mut().append(header::SET_COOKIE, value);
    }
    response
}

/// Who's asking, for reports only some users may open, and the cookie to keep them signed in
/// when they just did. A response asking them to sign in otherwise.
fn signed_in(
    state: &AppState,
    report: &Report,
    headers: &HeaderMap,
) -> Result<(Option<String>, Option<String>), Response> {
    if let Some(link) = &report.link {
        let base = format!("/v/{}", report.id);
        return served::with_link(
            &report.id,
            &base,
            report.title(),
            link,
            report.session_days,
            headers,
        )
        .map(|()| (None, None));
    }
    let Some(allowed) = &report.users else {
        return Ok((None, None));
    };
    let secret = state.settings.read().secret.clone();
    // a cookie of a user who may still open the report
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
            let days = report.session_days.max(1);
            let until = rigatonn::now_secs() + u64::from(days) * 86_400;
            let cookie = format!(
                "{COOKIE}={}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax",
                sign_cookie(&name, until, &secret),
                u64::from(days) * 86_400
            );
            return Ok((Some(name), Some(cookie)));
        }
    }
    let realm = report.title().replace('"', "");
    Err((
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            format!("Basic realm=\"{realm}\", charset=\"UTF-8\""),
        )],
        "Sign in to see this report",
    )
        .into_response())
}

async fn wasm_report(state: Arc<AppState>, report: Report, module: Module, uri: Uri) -> Response {
    let served = tokio::task::spawn_blocking(move || {
        let ledger = match &report.ledger {
            Some(id) => ledger_of(&state.peer.library, id).ok_or("its ledger isn't here")?,
            None => return Err("it isn't set up with a ledger".to_string()),
        };
        let (response, _) =
            state
                .reports
                .serve(&module, ledger, report.title(), uri.query(), &report.params);
        Ok(response)
    })
    .await;
    match served {
        Ok(Ok(response)) => response,
        Ok(Err(err)) => served::failed(&err),
        Err(err) => served::failed(&err.to_string()),
    }
}

// The built-in query report: a page (a leptos app, built into `web/query`) and the JSON it reads

async fn query_report(
    state: &Arc<AppState>,
    report: &Report,
    base: &str,
    path: &str,
    query: Option<&str>,
) -> Response {
    let allowed = |id: &str| report.ledger.as_deref().is_none_or(|l| l == id);
    let parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    match parts.as_slice() {
        ["api", ..] => {
            let kind = report.builtin().unwrap_or("query");
            served::query_api(
                &state.peer.library,
                allowed,
                report.title(),
                kind,
                &parts,
                query,
            )
            .await
        }
        _ => assets::serve("query", path, base),
    }
}

/// Deletes the modules no report runs anymore.
pub fn keep_used(state: &AppState) {
    let reports = state.settings.get().reports;
    state
        .reports
        .keep(reports.iter().filter_map(|v| match &v.kind {
            ReportKind::Wasm(hash) => Some(hash.as_str()),
            ReportKind::Builtin(_) | ReportKind::Ledger(_) => None,
        }));
}
