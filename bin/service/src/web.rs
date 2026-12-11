//! The pages, from what `just service-web` built into `site/`, embedded in the binary: the landing
//! page and the dashboard (`site/app`, one app, which routes by path), and the query view's
//! app (`site/query`, served under each query view).

use axum::{extract::Path, response::Response};

include!(concat!(env!("OUT_DIR"), "/site.rs"));

/// Serves `path` of the app built into `site/<app>`, served at `base`.
pub fn serve(app: &str, path: &str, base: &str) -> Response {
    rigatonn_serve::assets::serve(FILES, app, path, base)
}

/// The landing page and the dashboard's pages, which the app tells apart.
pub async fn page() -> Response {
    serve("app", "", "/app")
}

/// The app's files, and its pages under `/app`.
pub async fn app(Path(path): Path<String>) -> Response {
    serve("app", &path, "/app")
}
