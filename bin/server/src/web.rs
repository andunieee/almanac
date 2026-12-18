//! The server's page: a few lines of text saying what it is and where to go from here.

use crate::{api::AppState, assets};
use axum::{
    extract::{Path, RawQuery, State as AxumState},
    http::{HeaderMap, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use maud::{DOCTYPE, html};
use almanac_common::entry::to_hex;
use almanac_serve::ApiError;
use std::sync::Arc;

pub(crate) async fn index(
    AxumState(state): AxumState<Arc<AppState>>,
) -> Result<Html<String>, ApiError> {
    let ledgers = state.peer.library.list();
    let data_dir = state.data_dir.display();
    let markup = html! {
        (DOCTYPE)
        html {
            head {
                meta charset="utf-8";
                meta name="viewport" content="width=device-width, initial-scale=1";
                title { "almanac" }
                style { "body { font-family: monospace; max-width: 72ch; margin: 2em auto; padding: 0 1em; overflow-wrap: anywhere; }" }
            }
            body {
                h1 { "almanac server" }
                p { "node id" br; (state.peer.node.node_id) }
                p { "ticket" br; (state.peer.node.ticket()) }
                p { "ledgers" }
                ul {
                    @for ledger in &ledgers {
                        @let config = ledger.config();
                        li {
                            (ledger.name()) " · " (ledger.id) br;
                            @if config.leads(state.peer.node.node_id.as_bytes()) {
                                "led by this server, among others"
                            } @else {
                                "led by " (config.leaders().map(|m| to_hex(&m.key)).collect::<Vec<_>>().join(", "))
                            }
                            " · " (config.members.len()) " members · rule " code { (config.rule) }
                        }
                    }
                    @if ledgers.is_empty() {
                        li { "none" }
                    }
                }
                p { "This server is a peer like the Almanac apps: add it in the app by its ticket, and a ledger's leader makes it a member to have it sync the ledger." }
                p { "Its admins set it up in its dashboard: at " a href="/admin" { "/admin" } " in a web browser, or in any hyperb renderer at " code { "hyperb://<this host>:" (state.admin_port) } ". The reports they publish are at " code { "/r/<report>" } "." }
                p { "HTTP API, with the header " code { "Authorization: Bearer <an API key>" } " (the dashboard makes them, and " (data_dir) "/server.json keeps them):" }
                ul {
                    li { code { "GET /api/node" } ": its id and ticket" }
                    li { code { "GET /api/ledgers" } }
                    li { code { "POST /api/ledgers?name=<name>" } ", with a state module's WASM: founds a ledger this server leads, running it" }
                    li { code { "POST /api/join" } ", with " code { "{\"invite\": <an invite its leader made>}" } }
                    li { code { "POST /api/<ledger>/invite" } ", as one of its leaders or admins: " code { "{\"invite\": …}" } ", used once" }
                    li { code { "PUT /api/<ledger>/config" } ", with any of " code { "name" } ", " code { "rule" } ", " code { "members" } " (each with its " code { "role" } ": leader, admin or member)" }
                    li { code { "PUT /api/<ledger>/modules/state" } ", with another build of its state module, which rebuilds its state" }
                    li { code { "GET /api/<ledger>/state?path=<path>" } }
                    li { code { "GET /api/<ledger>/entries" } }
                    li { code { "POST /api/<ledger>/entry" } ": added if its state module accepts it" }
                }
            }
        }
    };
    Ok(Html(markup.into_string()))
}

/// `/admin`: the dashboard, in a hyperb web renderer for browsers. It opens the dashboard on the
/// host the page came from, unless it's asked for another address.
pub(crate) async fn admin(
    AxumState(state): AxumState<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Response {
    if query
        .as_deref()
        .is_some_and(|q| q.contains("url=") || q.contains("link="))
    {
        return assets::serve("admin", "", "/admin");
    }
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("127.0.0.1");
    // the host without its port; an IPv6 one keeps its brackets
    let host = match host.rsplit_once(':') {
        Some((name, port)) if !name.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    Redirect::to(&format!("/admin/?url=hyperb://{host}:{}", state.admin_port)).into_response()
}

pub(crate) async fn admin_asset(Path(path): Path<String>) -> Response {
    assets::serve("admin", &path, "/admin")
}
