//! Models writing programs and views for users, in the background: the dashboard starts one,
//! then follows what it says and does until it's done. Each user has one going at most. The
//! tokens it spends and the fuel its tries burn are its user's.

use crate::{
    auth::Caller,
    billing::Metric,
    db::{Access, UserId, View, ViewKind},
    programs::{self, From},
    state::AppState,
};
use rigatonn_serve::{
    ApiError, agent::Event, ledgers::LedgerOutput, programs as written, views, writer,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

/// Jobs done this long ago are forgotten.
const KEEP_SECS: u64 = 24 * 3600;

#[derive(Default)]
pub struct Jobs {
    jobs: Mutex<HashMap<String, Arc<Mutex<Job>>>>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Job {
    pub id: String,
    #[serde(skip)]
    pub user: UserId,
    /// `program` or `view`
    pub kind: &'static str,
    pub ask: String,
    pub events: Vec<Step>,
    /// what it made (a ledger's id, a view's), once it's done
    pub done: Option<Outcome>,
    pub started: u64,
}

#[derive(Clone, Debug, Serialize)]
pub struct Step {
    /// what the model said, rather than a tool it used
    pub said: bool,
    pub text: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    Made(String),
    Failed(String),
}

/// What a program a model writes is for.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// a new ledger, called this
    NewLedger(String),
    /// another build of one of a ledger's programs
    Program { ledger: String, program: String },
    /// a new program of a ledger
    AddProgram(String),
}

impl Jobs {
    /// The job, if it's the user's.
    pub fn get(&self, user: UserId, id: &str) -> Option<Job> {
        let job = self.jobs.lock().unwrap().get(id).cloned()?;
        let job = job.lock().unwrap().clone();
        (job.user == user).then_some(job)
    }

    /// Starts a job for the user, unless one of theirs is going.
    fn start(
        &self,
        user: UserId,
        kind: &'static str,
        ask: &str,
    ) -> Result<Arc<Mutex<Job>>, ApiError> {
        let mut jobs = self.jobs.lock().unwrap();
        let now = rigatonn::now_secs();
        jobs.retain(|_, job| {
            let job = job.lock().unwrap();
            job.done.is_none() || job.started + KEEP_SECS > now
        });
        if jobs
            .values()
            .any(|job| matches!(&*job.lock().unwrap(), j if j.user == user && j.done.is_none()))
        {
            return Err(ApiError::bad_request(
                "a model is writing something for you already: wait for it to finish",
            ));
        }
        let job = Arc::new(Mutex::new(Job {
            id: rigatonn_serve::random_hex(8),
            user,
            kind,
            ask: ask.to_string(),
            events: Vec::new(),
            done: None,
            started: now,
        }));
        let id = job.lock().unwrap().id.clone();
        jobs.insert(id, job.clone());
        Ok(job)
    }
}

/// What a job's events do: they're kept for the dashboard, and the tokens charged.
fn follow(
    state: Arc<AppState>,
    job: Arc<Mutex<Job>>,
    ledger: String,
) -> impl Fn(Event) + Send + Sync {
    move |event| {
        let mut job = job.lock().unwrap();
        match event {
            Event::Said(text) => job.events.push(Step { said: true, text }),
            Event::Step(text) => job.events.push(Step { said: false, text }),
            Event::Used(usage) => {
                let _ = state
                    .db
                    .add_usage(job.user, &ledger, Metric::LlmInput, usage.input as i64);
                let _ =
                    state
                        .db
                        .add_usage(job.user, &ledger, Metric::LlmOutput, usage.output as i64);
            }
            Event::Done(Ok(made)) => job.done = Some(Outcome::Made(made)),
            Event::Done(Err(why)) => job.done = Some(Outcome::Failed(why)),
        }
    }
}

/// Runs `future` from the synchronous code of a tool, which runs on the runtime.
fn wait<T>(future: impl Future<Output = T>) -> T {
    tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(future))
}

fn provider(state: &AppState) -> Result<rigatonn_serve::llm::Provider, ApiError> {
    state
        .config
        .provider()
        .ok_or_else(|| ApiError::bad_request("this service has no model set up to write with"))
}

/// Has a model write a program for `target`, starting from `from` if it's given.
pub fn start_program(
    state: &Arc<AppState>,
    caller: &Caller,
    ask: String,
    from: Option<From>,
    target: Target,
) -> Result<String, ApiError> {
    caller.may_add()?;
    caller.may_spend(state)?;
    let provider = provider(state)?;
    let ledger = match &target {
        Target::NewLedger(_) => None,
        Target::Program { ledger, .. } | Target::AddProgram(ledger) => {
            caller.reaches(state, ledger, true)?;
            Some(state.peer.ledger(ledger)?)
        }
    };
    let revise = from
        .as_ref()
        .map(|from| programs::source_of(state, caller, from))
        .transpose()?;
    let job = state.jobs.start(caller.user.id, "program", &ask)?;
    let id = job.lock().unwrap().id.clone();
    let fuel = Arc::new(AtomicU64::new(0));
    let ledger_id = ledger.as_ref().map(|l| l.id.to_hex()).unwrap_or_default();
    let events = follow(state.clone(), job, ledger_id.clone());
    let save = {
        let (state, user) = (state.clone(), caller.user.clone());
        move |saved: written::Saved| -> Result<String, String> {
            let caller = Caller {
                user: user.clone(),
                key: None,
            };
            wait(save_program(&state, &caller, saved, target.clone())).map_err(|e| e.to_string())
        }
    };
    let task = written::Job {
        ask,
        revise,
        ledger,
        fuel: fuel.clone(),
    };
    let (state, user, sdk) = (state.clone(), caller.user.id, state.config.sdk.clone());
    tokio::spawn(async move {
        written::run(task, provider, state.llm.clone(), sdk, save, events).await;
        let burned = fuel.load(Ordering::Relaxed) as i64;
        let _ = state
            .db
            .add_usage(user, &ledger_id, Metric::TryFuel, burned);
    });
    Ok(id)
}

/// Does what a program the model saved is for. Returns the ledger it's in.
async fn save_program(
    state: &AppState,
    caller: &Caller,
    saved: written::Saved,
    target: Target,
) -> Result<String, ApiError> {
    programs::keep_source(state, caller, &saved.wasm, &saved.source)?;
    // it was compiled by the model's tool, which counts as one
    state
        .db
        .add_usage(caller.user.id, "", Metric::Compiles, 1)
        .map_err(ApiError::internal_anyhow)?;
    match target {
        Target::NewLedger(name) => {
            let ledger = found(state, caller, name, Some(saved.name), saved.wasm).await?;
            Ok(ledger.id)
        }
        Target::Program { ledger, program } => {
            state
                .peer
                .update_program(&ledger, &program, saved.wasm)
                .await?;
            Ok(ledger)
        }
        Target::AddProgram(ledger) => {
            state
                .peer
                .add_program(&ledger, saved.name, saved.wasm)
                .await?;
            Ok(ledger)
        }
    }
}

/// Founds a ledger for the user, running `wasm`.
pub async fn found(
    state: &AppState,
    caller: &Caller,
    name: String,
    program: Option<String>,
    wasm: Vec<u8>,
) -> Result<LedgerOutput, ApiError> {
    caller.may_add()?;
    caller.may_spend(state)?;
    let ledger = state.peer.found(name, program, wasm).await?;
    claim(state, caller.user.id, &ledger.id)?;
    Ok(ledger)
}

/// Makes `ledger` the user's.
pub fn claim(state: &AppState, user: UserId, ledger: &str) -> Result<(), ApiError> {
    if !state
        .db
        .claim_ledger(user, ledger)
        .map_err(ApiError::internal_anyhow)?
    {
        return Err(ApiError::forbidden("that ledger is someone else's"));
    }
    Ok(())
}

/// Has a model write a view of one of the user's ledgers, at `/v/<id>`: a new one, or a
/// change to it, if it's theirs.
pub fn start_view(
    state: &Arc<AppState>,
    caller: &Caller,
    ask: String,
    ledger: String,
    program: Option<String>,
    id: String,
) -> Result<String, ApiError> {
    caller.signed_in()?;
    caller.reaches(state, &ledger, false)?;
    caller.may_spend(state)?;
    let provider = provider(state)?;
    let existing = state.db.view(&id).map_err(ApiError::internal_anyhow)?;
    let revise = match &existing {
        Some(view) if view.user != caller.user.id => {
            return Err(ApiError::bad_request(format!(
                "there's a view at /v/{id} already"
            )));
        }
        Some(View {
            kind: ViewKind::Wasm(hash),
            ..
        }) => state.views.source(hash).map(|source| (id.clone(), source)),
        _ => None,
    };
    if existing.is_none() && !crate::views::valid_id(&id) {
        return Err(ApiError::bad_request(
            "a view's address is 2 to 40 lowercase letters, digits and dashes",
        ));
    }
    let found = state.peer.ledger(&ledger)?;
    let program_id = views::program_of(&found, program.as_deref());
    let job = state.jobs.start(caller.user.id, "view", &ask)?;
    let job_id = job.lock().unwrap().id.clone();
    let events = follow(state.clone(), job, ledger.clone());
    let save = {
        let (state, user) = (state.clone(), caller.user.id);
        move |saved: writer::Saved| -> Result<(), String> {
            save_view(&state, user, saved).map_err(|e| e.to_string())
        }
    };
    let task = writer::Job {
        ask,
        ledger: found,
        program: program_id,
        revise,
        id,
    };
    let (state, sdk) = (state.clone(), state.config.sdk.clone());
    let views = state.views.clone();
    let user = caller.user.id;
    tokio::spawn(async move {
        writer::run(task, provider, state.llm.clone(), views, sdk, save, events).await;
        let _ = state.db.add_usage(user, "", Metric::Compiles, 1);
    });
    Ok(job_id)
}

/// Keeps a view the model wrote: a new module for the user's view at its address, or a new
/// view there, only they may open until they say otherwise.
fn save_view(state: &AppState, user: UserId, saved: writer::Saved) -> anyhow::Result<()> {
    let view = match state.db.view(&saved.id)? {
        Some(mut view) if view.user == user => {
            view.kind = ViewKind::Wasm(saved.hash);
            if !saved.title.is_empty() {
                view.title = saved.title;
            }
            for (name, value) in saved.params {
                view.params.entry(name).or_insert(value);
            }
            view
        }
        Some(_) => anyhow::bail!("there's a view at /v/{} already", saved.id),
        None => View {
            id: saved.id,
            user,
            ledger: saved.ledger,
            program: saved.program,
            kind: ViewKind::Wasm(saved.hash),
            title: saved.title,
            params: saved.params.into_iter().collect::<BTreeMap<_, _>>(),
            access: Access::Private,
            link: None,
            enabled: true,
            created: rigatonn::now_secs(),
        },
    };
    state.db.put_view(&view)?;
    crate::views::keep_used(state);
    Ok(())
}
