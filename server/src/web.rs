//! The server's page: a few lines of text saying what it is and where to go from here.

use crate::{api::AppState, assets};
use axum::{
    extract::{Path, RawQuery, State as AxumState},
    http::{HeaderMap, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use maud::{DOCTYPE, html};
use rigatonn_common::entry::to_hex;
use rigatonn_serve::ApiError;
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
                title { "rigatonn" }
                style { "body { font-family: monospace; max-width: 72ch; margin: 2em auto; padding: 0 1em; overflow-wrap: anywhere; }" }
            }
            body {
                h1 { "rigatonn server" }
                p { "node id" br; (state.peer.node.node_id) }
                p { "ticket" br; (state.peer.node.ticket()) }
                p { "ledgers" }
                ul {
                    @for ledger in &ledgers {
                        @let config = ledger.config();
                        li {
                            (ledger.name()) " · " (ledger.id) br;
                            @if config.leader == *state.peer.node.node_id.as_bytes() {
                                "led by this server"
                            } @else {
                                "led by " (to_hex(&config.leader))
                            }
                            " · " (config.members.len()) " members · rule " code { (config.rule) }
                        }
                    }
                    @if ledgers.is_empty() {
                        li { "none" }
                    }
                }
                p { "This server is a peer like the Rigatonn apps: add it in the app by its ticket, and a ledger's leader makes it a member to have it sync the ledger." }
                p { "Its admins set it up in its dashboard: at " a href="/admin" { "/admin" } " in a web browser, or in any hyperb renderer at " code { "hyperb://<this host>:" (state.admin_port) } ". The views they publish are at " code { "/v/<view>" } "." }
                p { "HTTP API, with the header " code { "Authorization: Bearer <an API key>" } " (the dashboard makes them, and " (data_dir) "/server.json keeps them):" }
                ul {
                    li { code { "GET /api/node" } ": its id and ticket" }
                    li { code { "GET /api/ledgers" } }
                    li { code { "POST /api/ledgers?name=<name>&program=<name>" } ", with a program's WASM: founds a ledger this server leads, running it" }
                    li { code { "POST /api/peers" } ", with " code { "{\"peer\": <ticket or node id>}" } }
                    li { code { "POST /api/<ledger>/join" } ", with " code { "{\"peer\": <node id of a member>}" } }
                    li { code { "PUT /api/<ledger>/config" } ", with any of " code { "name" } ", " code { "rule" } ", " code { "members" } ", " code { "leader" } " (offered to lead; it leads once it takes over), " code { "take_over" } }
                    li { code { "POST /api/<ledger>/programs?name=<name>" } ", with a program's WASM: adds it, building its own state from the entries" }
                    li { code { "PUT /api/<ledger>/programs/<program>" } ", with another build of it; " code { "DELETE" } " takes it out (by id or name)" }
                    li { code { "GET /api/<ledger>/state?program=<program>&path=<path>" } " (its first program by default)" }
                    li { code { "GET /api/<ledger>/entries" } }
                    li { code { "POST /api/<ledger>/entry?program=<program>" } ": added through it, which must accept it" }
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
