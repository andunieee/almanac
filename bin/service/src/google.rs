//! Signing in with Google, OpenID Connect's code flow: `/app/auth/google` sends the browser to
//! Google, which sends it back to `/app/auth/google/callback` with a code, which the service
//! trades for who the person is. A Google account only names an account here, whose secret
//! signs in to it just the same: whoever signs in with one Google has no account yet gets a new
//! one, and whoever is signed in may link one to theirs.
//!
//! What it was asked for is kept in a cookie until the browser comes back: a random `state`,
//! which Google repeats (so no other site can make one sign in to an account of theirs), and
//! whether it links or signs in.

use crate::{
    auth::{may_sign_up, new_secret, redirect_signed_in, secure, signed_in_user},
    state::AppState,
};
use axum::{
    extract::{Query, State},
    http::{HeaderMap, HeaderValue, header},
    response::{IntoResponse, Redirect, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rigatonn_common::entry::{from_hex, to_hex};
use rigatonn_serve::{ApiError, random_hex, reports::cookie, same};
use serde::Deserialize;
use std::{sync::Arc, time::Duration};

const COOKIE: &str = "rigatonn_service_google";
const COOKIE_PATH: &str = "/app/auth/google";
/// how long one has to choose an account at Google, in seconds
const COOKIE_SECS: u64 = 600;

/// What a sign-in with Google is for.
#[derive(Debug, PartialEq)]
struct Asked {
    state: String,
    /// link the account to the one signed in, rather than sign in with it
    link: bool,
    /// the invitation code to sign up with, if it makes a new account
    invite: String,
}

impl Asked {
    fn to_cookie(&self) -> String {
        let mode = if self.link { "link" } else { "in" };
        format!("{}.{mode}.{}", self.state, to_hex(self.invite.as_bytes()))
    }

    fn from_cookie(value: &str) -> Option<Asked> {
        let mut parts = value.splitn(3, '.');
        let state = parts.next()?.to_string();
        let link = match parts.next()? {
            "link" => true,
            "in" => false,
            _ => return None,
        };
        let invite = String::from_utf8(from_hex(parts.next()?)?).ok()?;
        Some(Asked {
            state,
            link,
            invite,
        })
    }
}

#[derive(Deserialize)]
pub struct Start {
    #[serde(default)]
    invite: String,
    #[serde(default)]
    link: bool,
}

/// Sends the browser to Google to choose an account.
pub async fn start(
    State(state): State<Arc<AppState>>,
    Query(start): Query<Start>,
) -> Result<Response, ApiError> {
    let client_id = client_id(&state)?;
    let asked = Asked {
        state: random_hex(16),
        link: start.link,
        invite: start.invite,
    };
    let url = reqwest::Url::parse_with_params(
        &state.config.google_auth_url,
        [
            ("client_id", client_id),
            ("redirect_uri", &redirect_uri(&state)),
            ("response_type", "code"),
            ("scope", "openid email"),
            ("state", &asked.state),
            ("prompt", "select_account"),
        ],
    )
    .map_err(ApiError::internal_anyhow)?;
    let cookie = format!(
        "{COOKIE}={}; Path={COOKIE_PATH}; Max-Age={COOKIE_SECS}; HttpOnly; SameSite=Lax{}",
        asked.to_cookie(),
        secure(&state)
    );
    let mut response = Redirect::to(url.as_str()).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_str(&cookie).map_err(ApiError::internal_anyhow)?,
    );
    Ok(response)
}

#[derive(Deserialize)]
pub struct Back {
    code: Option<String>,
    state: Option<String>,
    /// what Google says went wrong, as when one doesn't choose an account
    error: Option<String>,
}

/// Where Google sends the browser back: signs in, or links the account, and goes on to the
/// dashboard; or goes back to where it started, saying what went wrong.
pub async fn callback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(back): Query<Back>,
) -> Response {
    let asked = cookie(&headers, COOKIE).and_then(Asked::from_cookie);
    let from = match &asked {
        Some(asked) if asked.link => "/app/account",
        _ => "/login",
    };
    let mut response = match signed_in(&state, &headers, asked, back).await {
        Ok(response) => response,
        Err(err) => Redirect::to(&with_error(from, err.message())).into_response(),
    };
    if let Ok(clear) = HeaderValue::from_str(&format!(
        "{COOKIE}=; Path={COOKIE_PATH}; Max-Age=0; HttpOnly"
    )) {
        response.headers_mut().append(header::SET_COOKIE, clear);
    }
    response
}

async fn signed_in(
    state: &AppState,
    headers: &HeaderMap,
    asked: Option<Asked>,
    back: Back,
) -> Result<Response, ApiError> {
    if let Some(error) = back.error {
        return Err(ApiError::unauthorized(format!("Google said {error}")));
    }
    let asked = asked.ok_or_else(|| {
        ApiError::bad_request("that took too long, or it didn't start here: try again")
    })?;
    let came = back.state.unwrap_or_default();
    if !same(came.as_bytes(), asked.state.as_bytes()) {
        return Err(ApiError::bad_request("that didn't start here: try again"));
    }
    let code = back
        .code
        .ok_or_else(|| ApiError::bad_request("Google gave no code"))?;
    let account = account(state, &code).await?;
    let found = state
        .db
        .user_by_google(&account.sub)
        .map_err(ApiError::internal_anyhow)?;

    if asked.link {
        let user = signed_in_user(state, headers)
            .ok_or_else(|| ApiError::unauthorized("sign in first, to link a Google account"))?;
        if found.is_some_and(|other| other.id != user.id) {
            return Err(ApiError::bad_request(
                "that Google account signs in to another account",
            ));
        }
        state
            .db
            .set_google(user.id, &account.sub, &account.email)
            .map_err(ApiError::internal_anyhow)?;
        return Ok(Redirect::to("/app/account").into_response());
    }

    match found {
        Some(user) => redirect_signed_in(state, &user, "/app"),
        None => {
            may_sign_up(state, &asked.invite)?;
            let user = state
                .db
                .add_user(
                    &new_secret(),
                    Some((&account.sub, &account.email)),
                    state.config.prices.default_limit,
                )
                .map_err(ApiError::internal_anyhow)?;
            redirect_signed_in(state, &user, "/app/new")
        }
    }
}

/// `path`, with `error` in its query, for the page to say.
fn with_error(path: &str, error: &str) -> String {
    let mut url = reqwest::Url::parse("http://service").expect("a URL");
    url.set_path(path);
    url.query_pairs_mut().append_pair("error", error);
    format!("{}?{}", url.path(), url.query().unwrap_or_default())
}

/// An HTTP client to ask Google with.
pub fn http_client() -> reqwest::Client {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    // ring has no post-quantum key exchange, which rustls warns about, but it's what iroh
    // builds already; aws-lc-rs wants a C toolchain
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .expect("ring has the default protocol versions")
        .with_root_certificates(roots)
        .with_no_client_auth();
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(concat!("rigatonn-service/", env!("CARGO_PKG_VERSION")))
        .tls_backend_preconfigured(tls)
        .build()
        .expect("the http client builds")
}

fn client_id(state: &AppState) -> Result<&str, ApiError> {
    state
        .config
        .google_client_id
        .as_deref()
        .ok_or_else(|| ApiError::not_found("signing in with Google isn't set up here"))
}

fn redirect_uri(state: &AppState) -> String {
    format!("{}{COOKIE_PATH}/callback", state.config.public_url())
}

/// A Google account: what names it for good, and its email.
#[derive(Debug, PartialEq)]
struct Account {
    sub: String,
    email: String,
}

/// The account the person chose, from the code Google gave for it.
async fn account(state: &AppState, code: &str) -> Result<Account, ApiError> {
    let client_id = client_id(state)?;
    let redirect_uri = redirect_uri(state);
    let response = state
        .http
        .post(&state.config.google_token_url)
        .form(&[
            ("code", code),
            ("client_id", client_id),
            ("client_secret", &state.config.google_client_secret),
            ("redirect_uri", &redirect_uri),
            ("grant_type", "authorization_code"),
        ])
        .send()
        .await
        .map_err(|e| ApiError::internal(format!("Google can't be reached: {e}")))?;
    if !response.status().is_success() {
        let said = response.text().await.unwrap_or_default();
        return Err(ApiError::internal(format!(
            "Google didn't take the code: {said}"
        )));
    }
    #[derive(Deserialize)]
    struct Tokens {
        id_token: String,
    }
    let tokens: Tokens = response
        .json()
        .await
        .map_err(|e| ApiError::internal(format!("Google answered oddly: {e}")))?;
    claims(&tokens.id_token, client_id, rigatonn::now_secs())
}

/// The account an ID token names, if it's for this service, current, and its email checked.
/// Its signature isn't checked: it came from Google itself, over TLS, for the client's secret,
/// which is as good.
fn claims(id_token: &str, client_id: &str, now: u64) -> Result<Account, ApiError> {
    #[derive(Deserialize)]
    struct Claims {
        iss: String,
        aud: String,
        sub: String,
        exp: u64,
        #[serde(default)]
        email: String,
        #[serde(default)]
        email_verified: bool,
    }
    let odd = || ApiError::internal("Google gave an odd ID token");
    let payload = id_token.split('.').nth(1).ok_or_else(odd)?;
    let bytes = URL_SAFE_NO_PAD.decode(payload).map_err(|_| odd())?;
    let claims: Claims = serde_json::from_slice(&bytes).map_err(|_| odd())?;
    if !matches!(
        claims.iss.as_str(),
        "https://accounts.google.com" | "accounts.google.com"
    ) || claims.aud != client_id
        || claims.exp <= now
    {
        return Err(ApiError::unauthorized(
            "that ID token isn't for this service",
        ));
    }
    if claims.email.is_empty() || !claims.email_verified {
        return Err(ApiError::unauthorized(
            "that Google account has no checked email",
        ));
    }
    Ok(Account {
        sub: claims.sub,
        email: claims.email.to_lowercase(),
    })
}

/// An ID token as Google signs one, but unsigned, for tests.
#[cfg(test)]
pub fn test_token(client_id: &str, sub: &str, email: &str, exp: u64) -> String {
    let claims = serde_json::json!({
        "iss": "https://accounts.google.com", "aud": client_id, "sub": sub, "exp": exp,
        "email": email, "email_verified": true,
    });
    format!(
        "e30.{}.sig",
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap())
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_asked_comes_back_from_the_cookie() {
        let asked = Asked {
            state: "abc".into(),
            link: true,
            invite: "a.b;c".into(),
        };
        assert_eq!(Asked::from_cookie(&asked.to_cookie()), Some(asked));
        assert_eq!(Asked::from_cookie("abc.out."), None);
        assert_eq!(Asked::from_cookie("abc"), None);
    }

    #[test]
    fn id_tokens_name_accounts_for_this_service_only() {
        let token = test_token("me", "123", "Ana@Example.com", 100);
        assert_eq!(
            claims(&token, "me", 50).unwrap(),
            Account {
                sub: "123".into(),
                email: "ana@example.com".into()
            }
        );
        assert!(claims(&token, "someone else", 50).is_err());
        assert!(claims(&token, "me", 100).is_err());
        assert!(claims("nonsense", "me", 50).is_err());
    }
}
