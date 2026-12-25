//! The users' own buckets: once one says where theirs is, with a key to it, their ledgers are
//! backed up there (see `almanac_backup`), every so often if they changed, and when they ask.

use crate::{
    api::dashboard,
    db::{User, UserId},
    state::AppState,
};
use almanac::LedgerId;
use almanac_backup::{Backups, Config, Kept};
use almanac_serve::ApiError;
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, Method},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::Semaphore;

const EVERY: Duration = Duration::from_secs(3600);
/// How long backing up a user's ledgers may take: what's left goes the next time.
const MOST: Duration = Duration::from_secs(30 * 60);
/// How many users' are backed up at once.
const AT_ONCE: usize = 4;

pub struct Buckets {
    users: Mutex<HashMap<UserId, Arc<Going>>>,
    turns: Semaphore,
}

impl Default for Buckets {
    fn default() -> Buckets {
        Buckets {
            users: Mutex::default(),
            turns: Semaphore::new(AT_ONCE),
        }
    }
}

/// How a user's backups are going.
#[derive(Default)]
struct Going {
    /// what's in the bucket already, held while it's being backed up to
    kept: tokio::sync::Mutex<(Option<Config>, Kept)>,
    status: Mutex<Status>,
}

#[derive(Clone, Default, Serialize)]
struct Status {
    busy: bool,
    /// when it last went well
    last: Option<u64>,
    /// why it didn't, the last time
    error: Option<String>,
}

/// A user's bucket, but for its key's secret.
#[derive(Serialize)]
pub struct BucketView {
    on: bool,
    bucket: String,
    url: String,
    region: String,
    key_id: String,
    /// this service's key, which its backups are under
    node: String,
    #[serde(flatten)]
    status: Status,
}

#[derive(Deserialize)]
pub struct BucketRequest {
    bucket: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    region: String,
    key_id: String,
    /// empty to keep the one there was
    #[serde(default)]
    secret: String,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Buckets {
    fn of(&self, user: UserId) -> Arc<Going> {
        lock(&self.users).entry(user).or_default().clone()
    }
}

pub fn spawn(state: Arc<AppState>) {
    tokio::spawn(async move {
        loop {
            match state.db.with_buckets() {
                Ok(users) => users.into_iter().for_each(|user| start(&state, user)),
                Err(err) => eprintln!("users' buckets: {err:#}"),
            }
            tokio::time::sleep(EVERY).await;
        }
    });
}

/// Backs up the user's ledgers, once what's going now is done.
fn start(state: &Arc<AppState>, user: UserId) {
    let state = state.clone();
    tokio::spawn(async move {
        let going = state.buckets.of(user);
        let mut kept = going.kept.lock().await;
        let Ok(_turn) = state.buckets.turns.acquire().await else {
            return;
        };
        let Ok(Some(bucket)) = state.db.bucket(user) else {
            *lock(&going.status) = Status::default();
            return;
        };
        lock(&going.status).busy = true;
        if kept.0.as_ref() != Some(&bucket) {
            *kept = (Some(bucket.clone()), Kept::new());
        }
        let done = back_up(&state, user, bucket.clone(), &mut kept.1);
        let done = tokio::time::timeout(MOST, done).await;
        let done = done.unwrap_or_else(|_| Err("it's taking long: it goes on in an hour".into()));
        let same = matches!(state.db.bucket(user), Ok(now) if now.as_ref() == Some(&bucket));
        let mut status = lock(&going.status);
        status.busy = false;
        if !same {
            return;
        }
        if done.is_ok() {
            status.last = Some(almanac::now_secs());
        }
        status.error = done.err();
    });
}

async fn back_up(
    state: &AppState,
    user: UserId,
    bucket: Config,
    kept: &mut Kept,
) -> Result<(), String> {
    let library = &state.peer.library;
    let said = |err: anyhow::Error| format!("{err:#}");
    let backups = backups(state, bucket).map_err(said)?;
    let mut failed = Vec::new();
    for id in state.db.ledgers_of(user).map_err(said)? {
        let Some(ledger) = (id.parse::<LedgerId>().ok()).and_then(|id| library.get(&id)) else {
            continue;
        };
        let name = ledger.name();
        if let Err(err) = backups.back_up(ledger, kept).await {
            failed.push(format!("{name}: {err:#}"));
        }
    }
    match failed.is_empty() {
        true => Ok(()),
        false => Err(failed.join("\n")),
    }
}

fn backups(state: &AppState, bucket: Config) -> anyhow::Result<Backups> {
    let bucket = Config {
        strangers: !state.config.buckets_anywhere,
        ..bucket
    };
    Backups::new(&bucket, &state.peer.library.author().public())
}

fn view(state: &AppState, user: &User) -> Result<Json<BucketView>, ApiError> {
    let bucket = state
        .db
        .bucket(user.id)
        .map_err(ApiError::internal_anyhow)?;
    let on = bucket.is_some();
    let bucket = bucket.unwrap_or_default();
    Ok(Json(BucketView {
        on,
        bucket: bucket.bucket,
        url: bucket.endpoint,
        region: bucket.region,
        key_id: bucket.key_id,
        node: state.peer.node.node_id.to_string(),
        status: lock(&state.buckets.of(user.id).status).clone(),
    }))
}

type S = State<Arc<AppState>>;

pub async fn show(
    State(state): S,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<BucketView>, ApiError> {
    view(&state, &dashboard(&state, &method, &headers)?.user)
}

/// Backs up in the bucket it's told of, from now on.
pub async fn set(
    State(state): S,
    method: Method,
    headers: HeaderMap,
    Json(request): Json<BucketRequest>,
) -> Result<Json<BucketView>, ApiError> {
    let user = dashboard(&state, &method, &headers)?.user;
    let old = state
        .db
        .bucket(user.id)
        .map_err(ApiError::internal_anyhow)?
        .unwrap_or_default();
    let given = |text: String, or: String| match text.trim() {
        "" => or,
        text => text.to_string(),
    };
    let bucket = Config {
        bucket: given(request.bucket, String::new()),
        endpoint: given(request.url, String::new()),
        region: given(request.region, Config::default().region),
        key_id: given(request.key_id, String::new()),
        secret: given(request.secret, old.secret),
        ..Config::default()
    };
    if [&bucket.bucket, &bucket.key_id, &bucket.secret].contains(&&String::new()) {
        return Err(ApiError::bad_request(
            "it takes a bucket, and an API key's id and secret",
        ));
    }
    backups(&state, bucket.clone()).map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    state
        .db
        .set_bucket(user.id, Some(&bucket))
        .map_err(ApiError::internal_anyhow)?;
    begin(&state, &user)
}

/// Stops backing up, and forgets the bucket, which keeps what it has.
pub async fn forget(
    State(state): S,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<BucketView>, ApiError> {
    let user = dashboard(&state, &method, &headers)?.user;
    state
        .db
        .set_bucket(user.id, None)
        .map_err(ApiError::internal_anyhow)?;
    *lock(&state.buckets.of(user.id).status) = Status::default();
    view(&state, &user)
}

pub async fn now(
    State(state): S,
    method: Method,
    headers: HeaderMap,
) -> Result<Json<BucketView>, ApiError> {
    let user = dashboard(&state, &method, &headers)?.user;
    let status = lock(&state.buckets.of(user.id).status).clone();
    if status.busy {
        return Err(ApiError::bad_request("it's backing up already"));
    }
    begin(&state, &user)
}

fn begin(state: &Arc<AppState>, user: &User) -> Result<Json<BucketView>, ApiError> {
    lock(&state.buckets.of(user.id).status).busy = true;
    start(state, user.id);
    view(state, user)
}
