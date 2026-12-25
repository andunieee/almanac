//! The service end to end, through its router: two users, their ledgers, keys, views and
//! bills. Needs the SDK (`just wasm-sdk`) to compile templates; skipped without it.

use crate::{billing::Metric, config::Config, meter, router, start, state::AppState};
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::sync::Arc;
use tower::ServiceExt;

struct Service {
    _dir: tempfile::TempDir,
    state: Arc<AppState>,
    app: Router,
}

fn service() -> Option<Service> {
    service_with(json!({}))
}

/// The service, with `config` besides what it needs.
fn service_with(config: Value) -> Option<Service> {
    let sdk = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sdk");
    if !sdk.join("externs").exists() {
        eprintln!("skipped: no SDK in {}", sdk.display());
        return None;
    }
    let dir = tempfile::tempdir().unwrap();
    let mut all = json!({
        "data_dir": dir.path(),
        "name": "test",
        "sdk": sdk,
    });
    all.as_object_mut()
        .unwrap()
        .extend(config.as_object().unwrap().clone());
    let config: Config = serde_json::from_value(all).unwrap();
    let state = start(config).unwrap();
    let app = router(state.clone());
    Some(Service {
        _dir: dir,
        state,
        app,
    })
}

/// Who's asking: signed in (a session cookie), with a key, or no one.
#[derive(Clone)]
enum As {
    Nobody,
    Session(String),
    Key(String),
}

impl Service {
    async fn call(
        &self,
        who: &As,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(uri);
        match who {
            As::Nobody => {}
            As::Session(cookie) => {
                request = request
                    .header(header::COOKIE, cookie)
                    .header("x-almanac", "1")
            }
            As::Key(key) => {
                request = request.header(header::AUTHORIZATION, format!("Bearer {key}"))
            }
        }
        let body = match body {
            Some(json) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                Body::from(json.to_string())
            }
            None => Body::empty(),
        };
        let response = self
            .app
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 24)
            .await
            .unwrap();
        let json = serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into()));
        (status, json)
    }

    /// Makes an account: who's signed in to it, and its secret.
    async fn sign_up(&self) -> (As, String) {
        let request = Request::post("/app/api/signup")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = self.app.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let session = session_of(&response).unwrap();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let made: Value = serde_json::from_slice(&bytes).unwrap();
        (session, made["secret"].as_str().unwrap().to_string())
    }

    /// Asks a page, with cookies: its status, the cookies it sets, and where it sends to.
    async fn visit(&self, uri: &str, cookies: &[&str]) -> (StatusCode, Vec<String>, String) {
        let mut request = Request::get(uri);
        if !cookies.is_empty() {
            request = request.header(header::COOKIE, cookies.join("; "));
        }
        let response = self
            .app
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let set = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .map(|c| c.to_str().unwrap().split(';').next().unwrap().to_string())
            .collect();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|l| l.to_str().unwrap().to_string())
            .unwrap_or_default();
        (response.status(), set, location)
    }
}

/// The session a response starts, if it does.
fn session_of(response: &axum::response::Response) -> Option<As> {
    response
        .headers()
        .get_all(header::SET_COOKIE)
        .iter()
        .map(|c| c.to_str().unwrap().split(';').next().unwrap().to_string())
        .find(|c| c.starts_with(crate::auth::COOKIE))
        .map(As::Session)
}

#[tokio::test(flavor = "multi_thread")]
async fn users_make_ledgers_reach_them_and_pay_for_them() {
    let Some(service) = service() else {
        return;
    };
    let (ana, _) = service.sign_up().await;
    let (bo, _) = service.sign_up().await;

    // a ledger from a template
    let (status, ledger) = service
        .call(
            &ana,
            "POST",
            "/app/api/ledgers",
            Some(json!({"name": "Trip", "from": {"template": "expenses"}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ledger}");
    let id = ledger["id"].as_str().unwrap().to_string();
    assert_eq!(ledger["state"].as_str().map(str::len), Some(64));

    // entries, through the state module, which skips what's wrong
    let (status, _) = service
        .call(&ana, "POST", &format!("/api/{id}/entry"), Some(json!({"kind": "expense", "data": {"amount": 1000, "paid_by": "ana", "split": "ana,bo"}})))
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, why) = service
        .call(
            &ana,
            "POST",
            &format!("/api/{id}/entry"),
            Some(json!({"kind": "expense", "data": {"amount": -1, "paid_by": "ana"}})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");
    let (_, balances) = service
        .call(&ana, "GET", &format!("/api/{id}/state?path=balances"), None)
        .await;
    assert_eq!(balances, json!({"ana": 500, "bo": -500}));
    let (_, form) = service
        .call(&ana, "GET", &format!("/api/{id}/form"), None)
        .await;
    assert_eq!(form["kinds"][0]["name"], "expense");

    // the source is kept, and copying the state module makes another ledger running it
    let (status, programs) = service
        .call(
            &ana,
            "GET",
            &format!("/app/api/ledgers/{id}/programs"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let files = programs["files"].as_array().unwrap();
    let state = files.iter().find(|f| f["name"] == "state.rs").unwrap();
    assert!(state["text"].as_str().unwrap().contains("Shared expenses"));
    let (status, copy) = service
        .call(
            &ana,
            "POST",
            "/app/api/ledgers",
            Some(json!({"name": "Copy", "from": {"ledger": id}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{copy}");
    assert_eq!(copy["state"], ledger["state"]);

    // another user reaches none of it
    let (status, _) = service
        .call(&bo, "GET", &format!("/api/{id}/state"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, theirs) = service.call(&bo, "GET", "/api/ledgers", None).await;
    assert_eq!(theirs, json!([]));
    let (status, _) = service
        .call(
            &bo,
            "POST",
            "/app/api/ledgers",
            Some(json!({"name": "Mine", "from": {"ledger": id}})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // a cookie alone doesn't change anything
    let As::Session(cookie) = &ana else {
        unreachable!()
    };
    let request = Request::post(format!("/api/{id}/entry"))
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(json!({"kind": "expense"}).to_string()))
        .unwrap();
    assert_eq!(
        service.app.clone().oneshot(request).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );

    // a key that reaches one ledger, only to read
    let (_, made) = service
        .call(
            &ana,
            "POST",
            "/app/api/keys",
            Some(json!({"name": "ci", "ledgers": [id]})),
        )
        .await;
    let key = As::Key(made["key"].as_str().unwrap().to_string());
    let (status, _) = service
        .call(&key, "GET", &format!("/api/{id}/entries"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let copy_id = copy["id"].as_str().unwrap();
    let (status, _) = service
        .call(&key, "GET", &format!("/api/{copy_id}/state"), None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = service
        .call(
            &key,
            "POST",
            &format!("/api/{id}/entry"),
            Some(json!({"kind": "expense"})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = service.call(&key, "GET", "/app/api/keys", None).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // a query view, only its owner may see until it's public
    let (status, view) = service
        .call(
            &ana,
            "PUT",
            "/app/api/views",
            Some(json!({"id": "ana-trip", "ledger": id, "access": "private"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let (status, _) = service
        .call(&As::Nobody, "GET", "/v/ana-trip/api/ledgers", None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (_, catalog) = service
        .call(&ana, "GET", "/v/ana-trip/api/ledgers", None)
        .await;
    assert_eq!(catalog["ledgers"].as_array().unwrap().len(), 1);
    service
        .call(
            &ana,
            "PUT",
            "/app/api/views",
            Some(json!({"id": "ana-trip", "ledger": id, "access": "public"})),
        )
        .await;
    let (status, state) = service
        .call(
            &As::Nobody,
            "GET",
            &format!("/v/ana-trip/api/{id}/state?path=total"),
            None,
        )
        .await;
    assert_eq!((status, state), (StatusCode::OK, json!(1000)));
    let (status, _) = service
        .call(
            &As::Nobody,
            "GET",
            &format!("/v/ana-trip/api/{copy_id}/state"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = service
        .call(
            &bo,
            "PUT",
            "/app/api/views",
            Some(json!({"id": "ana-trip", "ledger": id, "access": "public"})),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // what it burned and keeps is counted, and billed
    let mut fuel = meter::FuelMeter::default();
    fuel.count(&service.state);
    meter::measure_storage(&service.state);
    let (_, me) = service.call(&ana, "GET", "/app/api/me", None).await;
    let ana_id = me["id"].as_i64().unwrap();
    let month = crate::billing::month_of(almanac::now_secs());
    let usage = service.state.db.usage(ana_id, &month).unwrap();
    let of = |metric| {
        usage
            .iter()
            .find(|(m, _)| *m == metric)
            .map_or(0, |(_, n)| *n)
    };
    assert!(of(Metric::Fuel) > 0, "{usage:?}");
    assert_eq!(
        of(Metric::Compiles),
        2,
        "a template is compiled once: its state module and its forms"
    );
    let (_, bill) = service.call(&ana, "GET", "/app/api/usage", None).await;
    assert!(bill["invoice"]["total"].as_f64().unwrap() > 0.0);
    assert!(bill["by_ledger"][&id]["total"].as_f64().unwrap() > 0.0);

    // past the limit, what costs is refused, and views pause
    service
        .call(&ana, "PUT", "/app/api/limit", Some(json!({"limit": 0.0})))
        .await;
    let (status, _) = service
        .call(
            &ana,
            "POST",
            &format!("/api/{id}/entry"),
            Some(json!({"kind": "expense", "data": {"amount": 1, "paid_by": "ana"}})),
        )
        .await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED);
    let (status, _) = service
        .call(&As::Nobody, "GET", "/v/ana-trip/api/ledgers", None)
        .await;
    assert_eq!(status, StatusCode::PAYMENT_REQUIRED);
    // reading what's there is free
    let (status, _) = service
        .call(&ana, "GET", &format!("/api/{id}/state"), None)
        .await;
    assert_eq!(status, StatusCode::OK);

    // taking a ledger out takes its views
    service
        .call(&ana, "PUT", "/app/api/limit", Some(json!({"limit": 10.0})))
        .await;
    let (status, _) = service
        .call(&ana, "DELETE", &format!("/api/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = service
        .call(&ana, "GET", &format!("/api/{id}/state"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, views) = service.call(&ana, "GET", "/app/api/views", None).await;
    assert_eq!(views, json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn users_sign_in_with_their_secret_or_google() {
    // Google's token endpoint, as far as the service can tell: a code names who chose it
    let google = axum::Router::new().route(
        "/token",
        axum::routing::post(
            |axum::Form(form): axum::Form<std::collections::HashMap<String, String>>| async move {
                assert_eq!(form["client_id"], "test-client");
                assert_eq!(form["client_secret"], "shh");
                let who = &form["code"];
                axum::Json(json!({
                    "id_token": crate::google::test_token(
                        "test-client",
                        &format!("g-{who}"),
                        &format!("{who}@example.com"),
                        almanac::now_secs() + 3600,
                    )
                }))
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, google).await });
    let Some(service) = service_with(json!({
        "google_client_id": "test-client",
        "google_client_secret": "shh",
        "google_token_url": format!("http://{addr}/token"),
    })) else {
        return;
    };

    // a secret signs in, and nothing else does
    let (bo, secret) = service.sign_up().await;
    let (_, me) = service.call(&bo, "GET", "/app/api/me", None).await;
    let bo_id = me["id"].clone();
    let (status, user) = service
        .call(
            &As::Nobody,
            "POST",
            "/app/api/login",
            Some(json!({"secret": secret})),
        )
        .await;
    assert_eq!((status, &user["id"]), (StatusCode::OK, &bo_id));
    let (status, _) = service
        .call(
            &As::Nobody,
            "POST",
            "/app/api/login",
            Some(json!({"secret": "ra_guess"})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // a new secret puts the old one, and the sessions it started elsewhere, out
    let elsewhere = {
        let request = Request::post("/app/api/login")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(json!({"secret": secret}).to_string()))
            .unwrap();
        session_of(&service.app.clone().oneshot(request).await.unwrap()).unwrap()
    };
    let (status, made) = service.call(&bo, "POST", "/app/api/secret", None).await;
    assert_eq!(status, StatusCode::OK);
    let new = made["secret"].as_str().unwrap();
    let (status, _) = service
        .call(
            &As::Nobody,
            "POST",
            "/app/api/login",
            Some(json!({"secret": secret})),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = service
        .call(
            &As::Nobody,
            "POST",
            "/app/api/login",
            Some(json!({"secret": new})),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = service.call(&elsewhere, "GET", "/app/api/me", None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = service.call(&bo, "GET", "/app/api/me", None).await;
    assert_eq!(status, StatusCode::OK);

    // to Google and back, as a browser goes: the first time makes an account
    let google_in = |link: bool, session: Option<As>| {
        let service = &service;
        async move {
            let mut cookies = vec![];
            if let Some(As::Session(cookie)) = &session {
                cookies.push(cookie.clone());
            }
            let start = if link {
                "/app/auth/google?link=true"
            } else {
                "/app/auth/google"
            };
            let (status, set, to) = service.visit(start, &[]).await;
            assert_eq!(status, StatusCode::SEE_OTHER);
            assert!(to.starts_with("https://accounts.google.com/"), "{to}");
            let to = reqwest::Url::parse(&to).unwrap();
            let state = to
                .query_pairs()
                .find(|(k, _)| k == "state")
                .unwrap()
                .1
                .to_string();
            cookies.push(set[0].clone());
            move |code: &'static str| {
                let cookies = cookies.clone();
                let state = state.clone();
                async move {
                    let cookies: Vec<&str> = cookies.iter().map(String::as_str).collect();
                    service
                        .visit(
                            &format!("/app/auth/google/callback?code={code}&state={state}"),
                            &cookies,
                        )
                        .await
                }
            }
        }
    };
    let (status, set, to) = google_in(false, None).await("ana").await;
    assert_eq!((status, to.as_str()), (StatusCode::SEE_OTHER, "/app/new"));
    let ana = As::Session(
        set.iter()
            .find(|c| c.starts_with(crate::auth::COOKIE))
            .unwrap()
            .clone(),
    );
    let (_, me) = service.call(&ana, "GET", "/app/api/me", None).await;
    assert_eq!(me["google"], "ana@example.com");
    let ana_id = me["id"].clone();
    // and then signs in to it
    let (_, set, to) = google_in(false, None).await("ana").await;
    assert_eq!(to, "/app");
    let again = As::Session(
        set.iter()
            .find(|c| c.starts_with(crate::auth::COOKIE))
            .unwrap()
            .clone(),
    );
    let (_, me) = service.call(&again, "GET", "/app/api/me", None).await;
    assert_eq!(me["id"], ana_id);

    // what didn't start here doesn't sign in
    let (_, set, _) = service.visit("/app/auth/google", &[]).await;
    let (status, set, to) = service
        .visit(
            "/app/auth/google/callback?code=ana&state=forged",
            &[&set[0]],
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert!(to.starts_with("/login?error="), "{to}");
    assert!(!set.iter().any(|c| c.starts_with(crate::auth::COOKIE)));

    // whoever's signed in links one, but not someone else's
    let (_, _, to) = google_in(true, Some(bo.clone())).await("bo").await;
    assert_eq!(to, "/app/account");
    let (_, me) = service.call(&bo, "GET", "/app/api/me", None).await;
    assert_eq!(me["google"], "bo@example.com");
    let (_, _, to) = google_in(true, Some(bo.clone())).await("ana").await;
    assert!(to.starts_with("/app/account?error="), "{to}");
    let (_, set, to) = google_in(false, None).await("bo").await;
    assert_eq!(to, "/app");
    let bo_again = As::Session(
        set.iter()
            .find(|c| c.starts_with(crate::auth::COOKIE))
            .unwrap()
            .clone(),
    );
    let (_, me) = service.call(&bo_again, "GET", "/app/api/me", None).await;
    assert_eq!(me["id"], bo_id);
}

#[tokio::test(flavor = "multi_thread")]
async fn users_back_up_in_their_own_buckets() {
    let (bucket, objects) = almanac_backup::testing::bucket().await;
    let form = json!({
        "bucket": bucket.bucket, "url": bucket.endpoint, "key_id": "id", "secret": "hush",
    });
    let Some(strict) = service() else {
        return;
    };
    let (ana, _) = strict.sign_up().await;
    let (status, why) = strict
        .call(&ana, "PUT", "/app/api/bucket", Some(form.clone()))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{why}");

    let service = service_with(json!({"buckets_anywhere": true})).unwrap();
    let (ana, _) = service.sign_up().await;
    let (bo, _) = service.sign_up().await;
    let mut ids = Vec::new();
    for who in [&ana, &bo] {
        let request = json!({"name": "Trip", "from": {"template": "counter"}});
        let (status, ledger) = service
            .call(who, "POST", "/app/api/ledgers", Some(request))
            .await;
        assert_eq!(status, StatusCode::OK, "{ledger}");
        ids.push(ledger["id"].as_str().unwrap().to_string());
    }
    let (status, set) = service
        .call(&ana, "PUT", "/app/api/bucket", Some(form))
        .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    let mut now = set;
    while now["busy"] == true {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        now = service.call(&ana, "GET", "/app/api/bucket", None).await.1;
    }
    assert_eq!(now["error"], Value::Null);
    assert!(now["last"].is_u64() && !now.to_string().contains("hush"));
    let has = |id: &str| objects.lock().unwrap().keys().any(|key| key.contains(id));
    assert!(has(&ids[0]) && !has(&ids[1]));

    let (_, theirs) = service.call(&bo, "GET", "/app/api/bucket", None).await;
    assert_eq!(
        (&theirs["on"], &theirs["key_id"]),
        (&json!(false), &json!(""))
    );
    let (_, gone) = service.call(&ana, "DELETE", "/app/api/bucket", None).await;
    assert_eq!(gone["on"], false);
}
