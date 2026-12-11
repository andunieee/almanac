//! Pages built into a server's binary: single-page apps, each under a directory of `files`
//! (their paths, and their bytes), which servers embed with a build script.

use axum::{
    http::{StatusCode, header},
    response::{Html, IntoResponse, Response},
};

/// Serves `path` of the app built into `<app>/` of `files`, which is served at `base`: its
/// `index.html` for any path that isn't a file of it, so the app can route by path itself.
pub fn serve(files: &'static [(&str, &[u8])], app: &str, path: &str, base: &str) -> Response {
    let path = path.trim_start_matches('/');
    let find = |path: &str| {
        files
            .iter()
            .find(|(name, _)| *name == format!("{app}/{path}"))
            .map(|(_, bytes)| *bytes)
    };
    if !path.is_empty()
        && let Some(bytes) = find(path)
    {
        return (
            [
                (header::CONTENT_TYPE, content_type(path)),
                (header::CACHE_CONTROL, "public, max-age=3600"),
            ],
            bytes,
        )
            .into_response();
    }
    match find("index.html") {
        // its assets are linked from the root it was built for, `/<app>/`
        Some(index) => Html(
            String::from_utf8_lossy(index)
                .replace(&format!("\"/{app}/"), &format!("\"{base}/"))
                .replace(&format!("'/{app}/"), &format!("'{base}/")),
        )
        .into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Html(format!(
                "<!doctype html><meta charset=utf-8><title>Not built</title>\
                 <p>This server was built without its <code>{app}</code> page: build it, then \
                 build the server again.</p>"
            )),
        )
            .into_response(),
    }
}

pub fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or_default() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "wasm" => "application/wasm",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "json" => "application/json",
        "ico" => "image/x-icon",
        _ => "application/octet-stream",
    }
}
