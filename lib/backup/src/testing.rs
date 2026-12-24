//! For tests: a bucket in memory, which answers as S3 does what [`crate::Backups`] asks.

use crate::Config;
use axum::{
    body::Bytes,
    extract::{Query, State},
    http::{Method, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, Mutex},
};

pub type Objects = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

/// Serves an empty bucket for as long as the runtime runs: how to reach it, and what it has.
pub async fn bucket() -> (Config, Objects) {
    let objects = Objects::default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let config = Config {
        bucket: "b".into(),
        endpoint: format!("http://{}", listener.local_addr().unwrap()),
        key_id: "id".into(),
        secret: "secret".into(),
        ..Config::default()
    };
    let app = axum::Router::new()
        .fallback(answer)
        .with_state(objects.clone());
    tokio::spawn(async move { axum::serve(listener, app).await });
    (config, objects)
}

async fn answer(
    State(objects): State<Objects>,
    method: Method,
    uri: Uri,
    Query(query): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let mut objects = objects.lock().unwrap();
    let key = uri.path().trim_start_matches("/b").trim_start_matches('/');
    if query.contains_key("list-type") {
        // all in one page
        let listed: String = (objects.keys())
            .filter(|key| key.starts_with(&query["prefix"]))
            .map(|key| format!("<Contents><Key>{key}</Key></Contents>"))
            .collect();
        let xmlns = "http://s3.amazonaws.com/doc/2006-03-01/";
        return format!(
            "<ListBucketResult xmlns=\"{xmlns}\">{listed}<IsTruncated>false</IsTruncated>\
             </ListBucketResult>"
        )
        .into_response();
    }
    match method {
        Method::PUT => drop(objects.insert(key.to_string(), body.to_vec())),
        Method::DELETE => drop(objects.remove(key)),
        _ => {
            return match objects.get(key) {
                Some(object) => object.clone().into_response(),
                None => StatusCode::NOT_FOUND.into_response(),
            };
        }
    }
    StatusCode::OK.into_response()
}
