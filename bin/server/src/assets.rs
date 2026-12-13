//! The pages the server serves from what `just server-web` built into `web/`, embedded in its
//! binary: the dashboard's web renderer (`web/admin`), and the query report's app (`web/query`).

use axum::response::Response;

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

/// Serves `path` of the app built into `web/<app>`, which is served at `base`.
pub fn serve(app: &str, path: &str, base: &str) -> Response {
    rigatonn_serve::assets::serve(FILES, app, path, base)
}
