//! The pages, from what `just service-web` built into `site/`, embedded in the binary: the landing
//! page and the dashboard (`site/app`, one app, which routes by path), and the query view's
//! app (`site/query`, served under each query view).

use crate::state::AppState;
use axum::{
    extract::{Path, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::sync::Arc;
use tower_http::services::ServeFile;

include!(concat!(env!("OUT_DIR"), "/site.rs"));

/// Where the Android app is downloaded from.
pub const APK: &str = "/almanac.apk";

/// Serves `path` of the app built into `site/<app>`, served at `base`.
pub fn serve(app: &str, path: &str, base: &str) -> Response {
    almanac_serve::assets::serve(FILES, app, path, base)
}

/// The landing page and the dashboard's pages, which the app tells apart.
pub async fn page() -> Response {
    serve("app", "", "/app")
}

/// The app's files, and its pages under `/app`.
pub async fn app(Path(path): Path<String>) -> Response {
    serve("app", &path, "/app")
}

/// The Android app.
pub async fn apk(State(state): State<Arc<AppState>>, request: Request) -> Response {
    let Some(apk) = &state.config.apk else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let served = ServeFile::new(apk).try_call(request).await;
    let Ok(mut response) = served.map(IntoResponse::into_response) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let headers = response.headers_mut();
    for (name, value) in [
        (
            header::CONTENT_TYPE,
            "application/vnd.android.package-archive",
        ),
        (
            header::CONTENT_DISPOSITION,
            "attachment; filename=\"almanac.apk\"",
        ),
        (header::CACHE_CONTROL, "no-cache"),
    ] {
        headers.insert(name, HeaderValue::from_static(value));
    }
    response
}
