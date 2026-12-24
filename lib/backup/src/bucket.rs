//! A bucket of an S3-compatible service.

use crate::Config;
use anyhow::{Context, bail, ensure};
use reqwest::{RequestBuilder, StatusCode};
use rusty_s3::{Credentials, S3Action, UrlStyle, actions::ListObjectsV2};
use std::time::Duration;

/// How long a request may take, and its signature is valid for.
const TIMEOUT: Duration = Duration::from_secs(30 * 60);
const TRIES: u32 = 4;

pub struct Bucket {
    http: reqwest::Client,
    bucket: rusty_s3::Bucket,
    credentials: Credentials,
}

impl Bucket {
    pub fn new(config: &Config) -> anyhow::Result<Bucket> {
        let endpoint = match config.endpoint.trim() {
            "" => format!("https://s3.{}.amazonaws.com", config.region),
            endpoint => endpoint.to_string(),
        };
        let url = endpoint.parse().with_context(|| endpoint.clone())?;
        let (name, region) = (config.bucket.clone(), config.region.clone());
        let bucket = rusty_s3::Bucket::new(url, UrlStyle::Path, name, region)
            .with_context(|| endpoint.clone())?;
        Ok(Bucket {
            http: almanac_llm::http_builder("almanac-backup")
                .connect_timeout(Duration::from_secs(20))
                .timeout(TIMEOUT)
                .build()?,
            bucket,
            credentials: Credentials::new(config.key_id.clone(), config.secret.clone()),
        })
    }

    pub async fn put(&self, key: &str, body: Vec<u8>) -> anyhow::Result<()> {
        let action = self.bucket.put_object(Some(&self.credentials), key);
        let request = || self.http.put(action.sign(TIMEOUT)).body(body.clone());
        send(request)
            .await
            .with_context(|| format!("putting {key}"))?;
        Ok(())
    }

    pub async fn get(&self, key: &str) -> anyhow::Result<Vec<u8>> {
        let action = self.bucket.get_object(Some(&self.credentials), key);
        let request = || self.http.get(action.sign(TIMEOUT));
        send(request)
            .await
            .with_context(|| format!("getting {key}"))
    }

    pub async fn delete(&self, key: &str) -> anyhow::Result<()> {
        let action = self.bucket.delete_object(Some(&self.credentials), key);
        let request = || self.http.delete(action.sign(TIMEOUT));
        send(request)
            .await
            .with_context(|| format!("deleting {key}"))?;
        Ok(())
    }

    /// The keys that start with `prefix`, in order.
    pub async fn list(&self, prefix: &str) -> anyhow::Result<Vec<String>> {
        let mut keys = Vec::new();
        let mut token: Option<String> = None;
        loop {
            let mut action = self.bucket.list_objects_v2(Some(&self.credentials));
            action.with_prefix(prefix);
            if let Some(token) = &token {
                action.with_continuation_token(token.clone());
            }
            let request = || self.http.get(action.sign(TIMEOUT));
            let listed = send(request)
                .await
                .with_context(|| format!("listing {prefix}"))?;
            let listed = ListObjectsV2::parse_response(std::str::from_utf8(&listed)?)?;
            keys.extend(listed.contents.into_iter().map(|object| object.key));
            let next = listed.next_continuation_token;
            ensure!(
                next.is_none() || next != token,
                "listing {prefix} doesn't end"
            );
            token = next;
            if token.is_none() {
                keys.sort();
                return Ok(keys);
            }
        }
    }
}

/// Sends a request, a few times if the service is busy or can't be reached.
async fn send(request: impl Fn() -> RequestBuilder) -> anyhow::Result<Vec<u8>> {
    let mut tries = 0;
    loop {
        // without its address, which is signed
        let failed = match answer(request()).await.map_err(|e| e.without_url()) {
            Ok((status, body)) if status.is_success() => return Ok(body),
            Ok((status, body)) => {
                let why = message(&body);
                let busy = status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS;
                ensure!(busy, "{status}: {why}");
                format!("{status}: {why}")
            }
            Err(err) => format!("{:#}", anyhow::Error::from(err)),
        };
        tries += 1;
        if tries == TRIES {
            bail!("{failed}");
        }
        tokio::time::sleep(Duration::from_secs(1 << tries)).await;
    }
}

/// What an answer says went wrong, without the rest, which may have what was signed.
fn message(body: &[u8]) -> String {
    let body = String::from_utf8_lossy(body);
    (body.split_once("<Message>"))
        .and_then(|(_, rest)| Some(rest.split_once("</Message>")?.0.to_string()))
        .unwrap_or_else(|| body.chars().take(200).collect())
}

async fn answer(request: RequestBuilder) -> reqwest::Result<(StatusCode, Vec<u8>)> {
    let response = request.send().await?;
    Ok((response.status(), response.bytes().await?.to_vec()))
}
