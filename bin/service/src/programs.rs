//! A ledger's programs, as in the admin app: the files of its state module, schema, views and
//! reports as they're being written (kept in `drafts/<ledger>/`), a conversation with a model
//! that edits them, and publishing them, which compiles what changed and names it in a new config,
//! with the sources. A ledger is one user's, so it has one of each. The tokens the model reads and
//! writes, what's compiled, and the fuel the simulations it tries views on burn, are that
//! user's.

use crate::{auth::Caller, billing::Metric, db::UserId, state::AppState};
use rigatonn_serve::{
    ApiError,
    ledgers::ledger_output,
    llm::{
        Turn,
        agent::{self, Event, Stop},
    },
    write::programs::{self, Bench, Files, Program},
};
use serde::Serialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

/// Replies the model may take to answer one message.
const MAX_TURNS: usize = 80;

pub struct Programs {
    /// where each ledger's files being written are kept, by the ledger's id
    dir: PathBuf,
    workspaces: Mutex<HashMap<String, Arc<Workspace>>>,
}

struct Workspace {
    files: Arc<Mutex<Files>>,
    chat: Mutex<Chat>,
    /// what came of publishing them last, unless it's going
    published: Mutex<Option<Result<String, String>>>,
    publishing: Mutex<bool>,
    /// about where the files came from, when there's something to know
    note: Option<String>,
}

#[derive(Default)]
struct Chat {
    lines: Vec<Line>,
    /// what the model was told and answered, for it to follow
    history: Vec<Turn>,
    /// told to the provider with every request of the conversation
    id: String,
    busy: bool,
    stop: Arc<Stop>,
}

#[derive(Clone, Serialize)]
pub struct Line {
    /// `user`, `model`, `step` (a tool it used) or `error`
    pub kind: &'static str,
    pub text: String,
}

/// A ledger's programs, for the dashboard.
#[derive(Serialize)]
pub struct ProgramsView {
    pub files: Vec<FileView>,
    pub chat: Vec<Line>,
    /// the model is answering
    pub busy: bool,
    pub publishing: bool,
    /// what came of publishing them last: `Ok` with what it did, or why it didn't
    pub published: Option<Result<String, String>>,
    /// whether the service leads the ledger, which publishing needs
    pub leads: bool,
    pub note: Option<String>,
}

#[derive(Serialize)]
pub struct FileView {
    pub name: String,
    pub text: String,
    /// it's as it was published; new and changed files aren't
    pub published: bool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Programs {
    pub fn new(dir: PathBuf) -> Programs {
        Programs {
            dir,
            workspaces: Mutex::default(),
        }
    }

    fn drafts(&self, ledger: &str) -> PathBuf {
        self.dir.join(ledger)
    }

    /// Forgets what was being written for a ledger that's gone.
    pub fn forget(&self, ledger: &str) {
        lock(&self.workspaces).remove(ledger);
        std::fs::remove_dir_all(self.drafts(ledger)).ok();
    }
}

/// The files of `ledger`'s programs as published, or else the sources the user's modules were
/// compiled from here, with a note when it's missing the state module's.
fn known(
    state: &AppState,
    user: UserId,
    ledger: &str,
) -> Result<(Files, Option<String>), ApiError> {
    let found = state.peer.ledger(ledger)?;
    let config = found.config();
    let published = programs::published(&config, &found.modules());
    if !published.is_empty() {
        return Ok((published, None));
    }
    let source = |hash: &rigatonn::ModuleHash| {
        state
            .db
            .source(user, &hash.to_hex())
            .map_err(ApiError::internal_anyhow)
    };
    let mut running = vec![(Program::State, config.state)];
    running.extend(config.schema.map(|hash| (Program::Schema, hash)));
    for view in &config.views {
        running.push((Program::View(view.name.clone()), view.module));
    }
    for report in &config.reports {
        running.push((Program::Report(report.name.clone()), report.module));
    }
    let mut files = Files::new();
    for (program, hash) in running {
        if let Some(text) = source(&hash)? {
            files.insert(program.file(), text);
        }
    }
    let mut note = None;
    if let std::collections::btree_map::Entry::Vacant(state) = files.entry(Program::State.file()) {
        state.insert(Program::State.template());
        note = Some(
            "The source of the state module this ledger runs isn't known here: state.rs is a \
             template, and publishing runs it in its place."
                .to_string(),
        );
    }
    Ok((files, note))
}

/// What the dashboard works on for `ledger`: what's kept of its files, or else what's known of
/// them.
fn workspace(state: &AppState, caller: &Caller, ledger: &str) -> Result<Arc<Workspace>, ApiError> {
    let programs = &state.programs;
    if let Some(work) = lock(&programs.workspaces).get(ledger) {
        return Ok(work.clone());
    }
    let kept = programs::drafts(&programs.drafts(ledger));
    let (files, note) = match kept.is_empty() {
        false => (kept, None),
        true => known(state, caller.user.id, ledger)?,
    };
    let work = Arc::new(Workspace {
        files: Arc::new(Mutex::new(files)),
        chat: Mutex::new(Chat {
            id: rigatonn_serve::random_hex(8),
            ..Chat::default()
        }),
        published: Mutex::default(),
        publishing: Mutex::default(),
        note,
    });
    Ok(lock(&programs.workspaces)
        .entry(ledger.to_string())
        .or_insert(work)
        .clone())
}

pub fn view(state: &AppState, caller: &Caller, ledger: &str) -> Result<ProgramsView, ApiError> {
    caller.reaches(state, ledger, false)?;
    let work = workspace(state, caller, ledger)?;
    let found = state.peer.ledger(ledger)?;
    let published = programs::published(&found.config(), &found.modules());
    let files = lock(&work.files).clone();
    let chat = lock(&work.chat);
    Ok(ProgramsView {
        files: programs::ordered(&files)
            .into_iter()
            .map(|name| FileView {
                published: published.get(&name) == files.get(&name),
                text: files[&name].clone(),
                name,
            })
            .collect(),
        chat: chat.lines.clone(),
        busy: chat.busy,
        publishing: *lock(&work.publishing),
        published: lock(&work.published).clone(),
        leads: ledger_output(&found).leads,
        note: work.note.clone(),
    })
}

/// Writes a file of the ledger's programs, as typed, or its program's template if `text` isn't
/// given and it's not there yet.
pub fn write(
    state: &AppState,
    caller: &Caller,
    ledger: &str,
    file: &str,
    text: Option<String>,
) -> Result<(), ApiError> {
    caller.reaches(state, ledger, true)?;
    let program = Program::of_file(file).map_err(ApiError::bad_request)?;
    let work = workspace(state, caller, ledger)?;
    let mut files = lock(&work.files);
    let text = match text {
        Some(text) => text,
        None if files.contains_key(file) => {
            return Err(ApiError::bad_request(format!("there's a {file} already")));
        }
        None => program.template(),
    };
    programs::write_draft(&state.programs.drafts(ledger), file, Some(&text))
        .map_err(ApiError::internal)?;
    files.insert(file.to_string(), text);
    Ok(())
}

/// Deletes a file of the ledger's programs: its program goes once they're published.
pub fn delete(state: &AppState, caller: &Caller, ledger: &str, file: &str) -> Result<(), ApiError> {
    caller.reaches(state, ledger, true)?;
    if Program::of_file(file).map_err(ApiError::bad_request)? == Program::State {
        return Err(ApiError::bad_request(
            "a ledger always has its state module",
        ));
    }
    let work = workspace(state, caller, ledger)?;
    programs::write_draft(&state.programs.drafts(ledger), file, None)
        .map_err(ApiError::internal)?;
    lock(&work.files).remove(file);
    Ok(())
}

/// Puts the files back as they're published (or known).
pub fn discard(state: &AppState, caller: &Caller, ledger: &str) -> Result<(), ApiError> {
    caller.reaches(state, ledger, true)?;
    let work = workspace(state, caller, ledger)?;
    let (files, _) = known(state, caller.user.id, ledger)?;
    std::fs::remove_dir_all(state.programs.drafts(ledger)).ok();
    *lock(&work.files) = files;
    Ok(())
}

/// Compiles what changed of the ledger's files, and has a new config name what they compiled to,
/// with their sources. Returns what came of it.
pub async fn publish(state: &AppState, caller: &Caller, ledger: &str) -> Result<String, ApiError> {
    caller.reaches(state, ledger, true)?;
    caller.may_spend(state)?;
    let work = workspace(state, caller, ledger)?;
    {
        let mut publishing = lock(&work.publishing);
        if *publishing {
            return Err(ApiError::bad_request("they're being published already"));
        }
        *publishing = true;
    }
    let published = publish_files(state, caller.user.id, ledger, &work).await;
    *lock(&work.publishing) = false;
    *lock(&work.published) = Some(published.clone());
    published.map_err(ApiError::bad_request)
}

async fn publish_files(
    state: &AppState,
    user: UserId,
    ledger: &str,
    work: &Workspace,
) -> Result<String, String> {
    let found = state
        .peer
        .ledger(ledger)
        .map_err(|_| "The ledger isn't here anymore.".to_string())?;
    if !ledger_output(&found).leads {
        return Err(
            "This service doesn't lead the ledger: its leader publishes its programs.".into(),
        );
    }
    let files = lock(&work.files).clone();
    let publication =
        programs::publish(&files, &found.config(), &found.modules(), &state.config.sdk).await;
    let Some(publication) = publication? else {
        return Ok("It's published as it is already.".into());
    };
    let compiled = publication.compiled;
    state
        .db
        .add_usage(user, "", Metric::Compiles, compiled as i64)
        .map_err(|e| e.to_string())?;
    // keeps the source of what each program runs, as the dashboard's compiles do
    for (file, text) in &files {
        if let Some(hash) = module_of(&publication.config, file) {
            state
                .db
                .save_source(user, &hash.to_hex(), text)
                .map_err(|e| e.to_string())?;
        }
    }
    let (id, library, next) = (found.id, state.peer.library.clone(), publication.config);
    let modules = publication.modules;
    let report =
        tokio::task::spawn_blocking(move || library.reconfigure(&id, move |c| *c = next, modules))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("{e:#}"))?;
    state.peer.changed();
    state.peer.sync(id);
    Ok(programs::published_note(compiled, report.rejected.len()))
}

/// The module `config` runs for the program `file`.
fn module_of(config: &rigatonn::Config, file: &str) -> Option<rigatonn::ModuleHash> {
    match Program::of_file(file).ok()? {
        Program::State => Some(config.state),
        Program::Schema => config.schema,
        Program::View(name) => config.view(&name).map(|m| m.module),
        Program::Report(name) => config.report(&name).map(|m| m.module),
    }
}

/// Has the model answer `said` about the ledger's programs, editing their files as it goes.
pub fn ask(
    state: &Arc<AppState>,
    caller: &Caller,
    ledger: &str,
    said: &str,
) -> Result<(), ApiError> {
    caller.reaches(state, ledger, true)?;
    caller.may_spend(state)?;
    let said = said.trim().to_string();
    if said.is_empty() {
        return Err(ApiError::bad_request("say what it's to do"));
    }
    let provider = state
        .config
        .provider()
        .ok_or_else(|| ApiError::bad_request("this service has no model set up to write with"))?;
    let found = state.peer.ledger(ledger)?;
    let work = workspace(state, caller, ledger)?;
    let (mut history, conversation, stop) = {
        let mut chat = lock(&work.chat);
        if chat.busy {
            return Err(ApiError::bad_request("it's still answering"));
        }
        chat.busy = true;
        chat.stop.reset();
        chat.lines.push(Line {
            kind: "user",
            text: said.clone(),
        });
        chat.history.push(Turn::User(said));
        (chat.history.clone(), chat.id.clone(), chat.stop.clone())
    };
    let system = programs::system(&found.name());
    let changed = {
        let (files, dir) = (work.files.clone(), state.programs.drafts(ledger));
        Arc::new(move |file: &str| {
            let text = lock(&files).get(file).cloned();
            if let Err(err) = programs::write_draft(&dir, file, text.as_deref()) {
                eprintln!("{err}");
            }
        })
    };
    let user = caller.user.id;
    // what it compiles, and the fuel the simulations it tries views on burn, are the user's
    let mut tools = Bench::new(
        work.files.clone(),
        Some(found),
        state.config.sdk.clone(),
        changed,
    )
    .counting_compiles({
        let state = state.clone();
        move || {
            let _ = state.db.add_usage(user, "", Metric::Compiles, 1);
        }
    })
    .counting_fuel({
        let (state, ledger) = (state.clone(), ledger.to_string());
        move |fuel| {
            let _ = state
                .db
                .add_usage(user, &ledger, Metric::TryFuel, fuel as i64);
        }
    })
    .fetching(state.fetch.clone());
    let (state, ledger) = (state.clone(), ledger.to_string());
    tokio::spawn(async move {
        let heard = |event: Event| {
            let line = match event {
                Event::Said(text) => Line {
                    kind: "agent",
                    text,
                },
                Event::Step(text) => Line { kind: "step", text },
                Event::Used(usage) => {
                    let db = &state.db;
                    let _ = db.add_usage(user, &ledger, Metric::LlmInput, usage.input as i64);
                    let _ = db.add_usage(user, &ledger, Metric::LlmOutput, usage.output as i64);
                    return;
                }
            };
            lock(&work.chat).lines.push(line);
        };
        let result = agent::converse(
            &state.llm,
            &provider,
            &conversation,
            &system,
            &mut history,
            &mut tools,
            MAX_TURNS,
            &heard,
            &stop,
        )
        .await;
        let mut chat = lock(&work.chat);
        chat.history = history;
        chat.busy = false;
        if let Err(err) = result {
            chat.lines.push(Line {
                kind: "error",
                text: err,
            });
        }
    });
    Ok(())
}

/// Stops the model answering about the ledger's programs, before it uses another tool.
pub fn stop_chat(state: &AppState, caller: &Caller, ledger: &str) -> Result<(), ApiError> {
    caller.reaches(state, ledger, true)?;
    lock(&workspace(state, caller, ledger)?.chat).stop.stop();
    Ok(())
}

/// Starts the conversation about the ledger's programs over.
pub fn forget_chat(state: &AppState, caller: &Caller, ledger: &str) -> Result<(), ApiError> {
    caller.reaches(state, ledger, true)?;
    let work = workspace(state, caller, ledger)?;
    let mut chat = lock(&work.chat);
    if chat.busy {
        return Err(ApiError::bad_request("it's still answering"));
    }
    *chat = Chat {
        id: rigatonn_serve::random_hex(8),
        ..Chat::default()
    };
    Ok(())
}
