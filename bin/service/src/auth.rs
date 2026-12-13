//! Who's asking: a user signed in to the dashboard (a session cookie), or a state module with one
//! of their API keys (`Authorization: Bearer <key>`). Either only reaches the user's own ledgers,
//! and a key maybe only some of them, and maybe only to read.
//!
//! The dashboard's requests that change things carry the header `x-rigatonn: 1` too, which pages of
//! other sites can't send without asking first: a cookie alone doesn't change anything.

use crate::{
    billing::month_of,
    db::{ApiKey, User},
    state::AppState,
};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, HeaderValue, Method, header},
    response::{IntoResponse, Redirect, Response},
};
use rigatonn_serve::{ApiError, random_hex, reports::cookie};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub const COOKIE: &str = "rigatonn_service_session";
/// what the dashboard's requests that change things carry
pub const CSRF_HEADER: &str = "x-rigatonn";
const SESSION_DAYS: u64 = 30;

/// Who's asking.
pub struct Caller {
    pub user: User,
    /// the key they asked with, if they didn't sign in
    pub key: Option<ApiKey>,
}

impl Caller {
    /// Checks the caller may reach `ledger` (and change it, if `write`): it's the user's, and
    /// their key reaches it.
    pub fn reaches(&self, state: &AppState, ledger: &str, write: bool) -> Result<(), ApiError> {
        let owner = state
            .db
            .ledger_owner(ledger)
            .map_err(ApiError::internal_anyhow)?;
        if owner != Some(self.user.id) {
            return Err(ApiError::not_found("ledger not found"));
        }
        if let Some(key) = &self.key {
            if write && !key.write {
                return Err(ApiError::forbidden("this API key can only read"));
            }
            if key
                .ledgers
                .as_ref()
                .is_some_and(|ls| !ls.iter().any(|l| l == ledger))
            {
                return Err(ApiError::forbidden(
                    "this API key doesn't reach that ledger",
                ));
            }
        }
        Ok(())
    }

    /// Checks the caller may do what reaches past one ledger: make ledgers, join them. Keys
    /// that reach only some ledgers, or only read, may not.
    pub fn may_add(&self) -> Result<(), ApiError> {
        match &self.key {
            Some(key) if !key.write || key.ledgers.is_some() => Err(ApiError::forbidden(
                "this API key can't make or join ledgers",
            )),
            _ => Ok(()),
        }
    }

    /// Checks the caller signed in: what manages the account isn't for API keys.
    pub fn signed_in(&self) -> Result<(), ApiError> {
        match self.key {
            Some(_) => Err(ApiError::forbidden("sign in to the dashboard for this")),
            None => Ok(()),
        }
    }

    /// Checks the user may still spend this month.
    pub fn may_spend(&self, state: &AppState) -> Result<(), ApiError> {
        may_spend(state, &self.user)
    }
}

/// Checks `user` may still spend this month: what they owe for it is under their limit.
pub fn may_spend(state: &AppState, user: &User) -> Result<(), ApiError> {
    let month = month_of(rigatonn::now_secs());
    let usage = state
        .db
        .usage(user.id, &month)
        .map_err(ApiError::internal_anyhow)?;
    let due = state.config.prices.invoice(&month, &usage).due;
    if due >= user.limit {
        return Err(ApiError::payment_required(format!(
            "this month's usage (${due:.2}) reached its limit (${:.2}): raise it in the \
             dashboard to go on",
            user.limit
        )));
    }
    Ok(())
}

/// Who's asking, from the request's headers.
pub fn caller(state: &AppState, method: &Method, headers: &HeaderMap) -> Result<Caller, ApiError> {
    if let Some(token) = bearer_token(headers) {
        let (user, key) = state
            .db
            .api_key(token)
            .map_err(ApiError::internal_anyhow)?
            .ok_or_else(|| ApiError::unauthorized("invalid api key"))?;
        return Ok(Caller {
            user: user_of(state, user)?,
            key: Some(key),
        });
    }
    let token = cookie(headers, COOKIE)
        .ok_or_else(|| ApiError::unauthorized("sign in, or use an API key"))?;
    let user = state
        .db
        .session(token)
        .map_err(ApiError::internal_anyhow)?
        .ok_or_else(|| ApiError::unauthorized("the session is over: sign in again"))?;
    let safe = matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe && headers.get(CSRF_HEADER).is_none_or(|v| v != "1") {
        return Err(ApiError::forbidden(format!(
            "requests with a session cookie that change things need the header {CSRF_HEADER}: 1"
        )));
    }
    Ok(Caller {
        user: user_of(state, user)?,
        key: None,
    })
}

/// The user signed in to the dashboard, if any (for pages, which don't need the header).
pub fn signed_in_user(state: &AppState, headers: &HeaderMap) -> Option<User> {
    let token = cookie(headers, COOKIE)?;
    let id = state.db.session(token).ok()??;
    state.db.user(id).ok()?
}

fn user_of(state: &AppState, id: i64) -> Result<User, ApiError> {
    state
        .db
        .user(id)
        .map_err(ApiError::internal_anyhow)?
        .ok_or_else(|| ApiError::unauthorized("no such user"))
}

fn bearer_token(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value.strip_prefix("Bearer ").filter(|v| !v.is_empty())
}

/// A new secret to sign in with: whoever knows it is the user, so it's as long as an API key.
pub fn new_secret() -> String {
    format!("ra_{}", random_hex(24))
}

/// Whether a new user may sign up: anyone may, or they have an invitation code.
pub fn may_sign_up(state: &AppState, invite: &str) -> Result<(), ApiError> {
    if state.config.open_signup || state.config.invites().iter().any(|i| i == invite.trim()) {
        Ok(())
    } else {
        Err(ApiError::forbidden("signing up takes an invitation code"))
    }
}

/// A new session for `user`, as the cookie that carries it.
pub fn session_cookie(state: &AppState, user: &User) -> Result<HeaderValue, ApiError> {
    let token = random_hex(32);
    let expires = rigatonn::now_secs() + SESSION_DAYS * 86_400;
    state
        .db
        .add_session(&token, user.id, expires)
        .map_err(ApiError::internal_anyhow)?;
    let cookie = format!(
        "{COOKIE}={token}; Path=/; Max-Age={}; HttpOnly; SameSite=Lax{}",
        SESSION_DAYS * 86_400,
        secure(state)
    );
    HeaderValue::from_str(&cookie).map_err(ApiError::internal_anyhow)
}

/// What cookies say when the service is reached over https: only send them over it.
pub fn secure(state: &AppState) -> &'static str {
    if state.config.public_url().starts_with("https://") {
        "; Secure"
    } else {
        ""
    }
}

/// `body`, signing `user` in.
fn with_session(
    state: &AppState,
    user: &User,
    body: impl IntoResponse,
) -> Result<Response, ApiError> {
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(header::SET_COOKIE, session_cookie(state, user)?);
    Ok(response)
}

/// A redirect to `to`, signing `user` in.
pub fn redirect_signed_in(state: &AppState, user: &User, to: &str) -> Result<Response, ApiError> {
    with_session(state, user, Redirect::to(to))
}

#[derive(Deserialize)]
pub struct SignUp {
    /// a code it was given, when sign-ups aren't open
    #[serde(default)]
    invite: String,
}

/// Makes an account, and the secret to sign in to it with, which is shown this once.
pub async fn sign_up(
    State(state): State<Arc<AppState>>,
    Json(request): Json<SignUp>,
) -> Result<Response, ApiError> {
    may_sign_up(&state, &request.invite)?;
    let secret = new_secret();
    let user = state
        .db
        .add_user(&secret, None, state.config.prices.default_limit)
        .map_err(ApiError::internal_anyhow)?;
    with_session(
        &state,
        &user,
        Json(json!({ "user": user, "secret": secret })),
    )
}

#[derive(Deserialize)]
pub struct SignIn {
    secret: String,
}

pub async fn sign_in(
    State(state): State<Arc<AppState>>,
    Json(request): Json<SignIn>,
) -> Result<Response, ApiError> {
    let user = state
        .db
        .user_by_secret(request.secret.trim())
        .map_err(ApiError::internal_anyhow)?
        .ok_or_else(|| ApiError::unauthorized("no account has that secret"))?;
    with_session(&state, &user, Json(&user))
}

/// Gives the signed-in user a new secret in place of theirs, and ends their other sessions:
/// whoever knew the old one is out.
pub async fn new_secret_for(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<serde_json::Value>, ApiError> {
    let caller = caller(&state, &method, &headers)?;
    caller.signed_in()?;
    let secret = new_secret();
    state
        .db
        .set_secret(caller.user.id, &secret)
        .map_err(ApiError::internal_anyhow)?;
    if let Some(token) = cookie(&headers, COOKIE) {
        state
            .db
            .remove_other_sessions(caller.user.id, token)
            .map_err(ApiError::internal_anyhow)?;
    }
    Ok(Json(json!({ "secret": secret })))
}

pub async fn sign_out(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if let Some(token) = cookie(&headers, COOKIE) {
        state
            .db
            .remove_session(token)
            .map_err(ApiError::internal_anyhow)?;
    }
    let mut response = Json(serde_json::json!({})).into_response();
    response.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("rigatonn_service_session=; Path=/; Max-Age=0; HttpOnly"),
    );
    Ok(response)
}

pub async fn me(
    State(state): State<Arc<AppState>>,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<User>, ApiError> {
    Ok(Json(caller(&state, &method, &headers)?.user))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_long_and_new() {
        let (a, b) = (new_secret(), new_secret());
        assert!(a.starts_with("ra_") && a.len() == 3 + 48);
        assert_ne!(a, b);
    }
}
