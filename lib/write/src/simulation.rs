//! A simulated ledger: a throwaway one, running programs that may not be published (or even
//! saved) anywhere, over a real ledger as it is or over entries made up. Nothing done to it
//! reaches any real ledger: a real one is read as it was when the simulation started, and what
//! the simulation writes stays in memory (see [`OverlayStore`]), its entries signed by an author
//! of its own for a ledger of its own. It's gone once dropped.
//!
//! Its views run as they do in the apps, against a headless renderer ([`ViewSim`]): elements are
//! resolved, handlers run, and the entries a view asks for are added to the simulation, as the
//! apps would add them to the ledger. What a person or a model can see of a view (its tree, its
//! signals) and what came of what they did (the entries added or skipped, what the view and the
//! renderer complained about) is all there to read, which makes it the place to try programs
//! out: a model checking a view it wrote, or someone trying one by hand.

use crate::LedgerStore;
use hypereffect::client::{Client, ResolvedTree};
use hypereffect::component::{AttrType, Component};
use hypereffect::{Map, RendererMessage, Value};
use almanac::{
    ApplyReport, Author, Config, LedgerId, Lineage, Member, MemberRole, ModuleHash, Modules,
    OverlayStore,
    Query, ReportSource, Row, RunEnvironment, ViewOutput, ViewSession,
};
use almanac_common::{
    entry::{Entry, EntryId, PeerPrefix},
    report::EntriesQuery,
    rmp_json,
    view::{EntryOutcome, EntryRequest, EntryResult},
};
use almanac_node::Ledger;
use serde::{Deserialize, Serialize};
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::atomic::Ordering;

/// The most entries made up a simulation starts with: the first ones, when there are more.
pub const MAX_SEEDED: usize = 1000;

/// An entry to put in a simulation.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TryEntry {
    pub kind: String,
    #[serde(default)]
    pub values: serde_json::Map<String, Value>,
    /// when it happened, unix seconds; a second after the one before if it's not given
    #[serde(default)]
    pub when: Option<u64>,
}

impl TryEntry {
    fn of(entry: &Entry) -> TryEntry {
        TryEntry {
            when: Some(entry.when()),
            values: entry
                .values
                .iter()
                .map(|(k, v)| (k.clone(), rmp_json::rmp_value_to_json_value(v)))
                .collect(),
            kind: entry.kind.clone(),
        }
    }
}

/// The programs a simulation runs, compiled: its state module, and its schema and views, if
/// it has them.
#[derive(Clone, Default)]
pub struct Programs {
    pub state: Vec<u8>,
    pub schema: Option<Vec<u8>>,
    /// by name
    pub views: Vec<(String, Vec<u8>)>,
}

/// What came of the entries a simulation started with.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Seeded {
    /// the entries the state module skipped (by their place in the list), and why
    pub skipped: Vec<(usize, String)>,
    /// the entry it halted at, and why: those after it weren't run
    pub halted: Option<(usize, String)>,
}

/// An author nobody else has, which signs what's made in a simulation.
fn throwaway_author() -> Author {
    let mut secret = [0u8; 32];
    rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut secret);
    Author::from_secret(secret)
}

/// A first config naming `programs`, and their WASM by hash.
fn configured(programs: &Programs) -> (Config, Modules) {
    let state = ModuleHash::of(&programs.state);
    let mut modules = Modules::from([(state, programs.state.clone())]);
    let mut config = Config::first(
        Member {
            key: [0; 32],
            name: String::new(),
            role: MemberRole::Leader,
        },
        "Simulation",
        state,
    );
    if let Some(schema) = &programs.schema {
        config.schema = Some(ModuleHash::of(schema));
        modules.insert(ModuleHash::of(schema), schema.clone());
    }
    for (name, wasm) in &programs.views {
        config.views.push(almanac::Module {
            name: name.clone(),
            module: ModuleHash::of(wasm),
        });
        modules.insert(ModuleHash::of(wasm), wasm.clone());
    }
    (config, modules)
}

pub struct Simulation {
    env: RunEnvironment<OverlayStore>,
    fuel: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl Simulation {
    /// A simulated ledger running `programs`, with `entries` (at most [`MAX_SEEDED`], the first
    /// ones) applied in order. Blocks while they run.
    pub fn new(programs: &Programs, entries: &[TryEntry]) -> Result<(Simulation, Seeded), String> {
        let author = throwaway_author();
        let (mut config, modules) = configured(programs);
        let first = Config::first(
            Member {
                key: author.public(),
                name: String::new(),
                role: MemberRole::Leader,
            },
            "Simulation",
            config.state,
        );
        (config.ledger, config.seed, config.signer, config.members) =
            (first.ledger, first.seed, first.signer, first.members);
        let ledger = config.ledger;
        let lineage = Lineage::founded(author.sign_config(config));
        let mut env = RunEnvironment::<OverlayStore>::join(
            std::path::Path::new(""),
            &modules,
            author.clone(),
            lineage,
        )
        .map_err(|e| e.to_string())?;
        let fuel = env.fuel_meter();

        // signed as if they came from a peer, and applied all at once: that reports both the
        // entries skipped and the one the state module halted at, which adding them one by one
        // doesn't tell apart. Those made up happened a while ago, so none is in the future.
        let entries = &entries[..entries.len().min(MAX_SEEDED)];
        let mut when = almanac::now_secs().saturating_sub(entries.len() as u64 + 1);
        let mut ids = Vec::new();
        let mut signed = Vec::new();
        for (at, entry) in entries.iter().enumerate() {
            when = entry.when.unwrap_or(when + 1);
            let id = EntryId::new(when, at as u16, rand::random());
            let mut made = Entry {
                id,
                version: id,
                author: PeerPrefix::default(),
                kind: entry.kind.clone(),
                values: entry
                    .values
                    .iter()
                    .map(|(k, v)| (k.clone(), rmp_json::json_value_to_rmp_value(v)))
                    .collect(),
                void: false,
                signature: None,
                until: None,
            };
            author.sign(&mut made, &ledger);
            ids.push(id);
            signed.push(made);
        }
        let mut seeded = Seeded::default();
        if !signed.is_empty() {
            let at = |id: &EntryId| ids.iter().position(|i| i == id).unwrap_or(usize::MAX);
            let peer = env.peer();
            env.store_log(signed, peer, false).map_err(|e| e.to_string())?;
            let report = env.catch_up().map_err(|e| e.to_string())?;
            seeded.skipped = report
                .failed
                .iter()
                .map(|(id, why)| (at(id), why.clone()))
                .collect();
            seeded.skipped.sort();
            seeded.halted = report.halted.map(|(id, why)| (at(&id), why));
        }
        Ok((Simulation { env, fuel }, seeded))
    }

    /// A simulation of `ledger` as it is now, running `programs` instead of what it publishes:
    /// its entries, config, members and rule, and its state if `programs` has the state module
    /// it runs. With another state module, that one is run over all of its entries, as
    /// publishing it would, which takes as long, and what came of them is returned. Blocks while
    /// it runs.
    ///
    /// Nothing is copied: the simulation reads the ledger's store as it was when it started, so
    /// it keeps a read transaction of it open while it lives (on the thread that made it).
    pub fn of_ledger<S: LedgerStore>(
        programs: &Programs,
        ledger: &Ledger<S>,
    ) -> Result<(Simulation, Option<ApplyReport>), String> {
        let author = throwaway_author();
        // the store as the config in effect built it
        let (db, mut config) = {
            let env = ledger.env();
            let db = OverlayStore::over(env.shared_db()).map_err(|e| e.to_string())?;
            (db, env.config().clone())
        };
        let state = ModuleHash::of(&programs.state);
        let replay = config.state != state;
        let mut seed = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::rngs::OsRng, &mut seed);
        config.ledger = LedgerId::founded(&author.public(), &seed);
        config.members.push(Member {
            key: author.public(),
            name: "simulation".into(),
            role: MemberRole::Member,
        });
        let (programs_config, modules) = configured(programs);
        config.state = state;
        config.schema = programs_config.schema;
        config.views = programs_config.views;
        let mut env =
            RunEnvironment::simulate(db, &modules, author, config).map_err(|e| e.to_string())?;
        let fuel = env.fuel_meter();
        let report = match replay {
            true => Some(env.replay().map_err(|e| e.to_string())?),
            false => None,
        };
        Ok((Simulation { env, fuel }, report))
    }

    /// The state under a dotted path (like `"items.3"`), as JSON; the whole state for `""`.
    pub fn state(&self, path: &str) -> Result<Value, String> {
        self.env.state_json(path).map_err(|e| format!("{e:#}"))
    }

    /// Its live entries, oldest first: the newest `limit` of them, if it's given.
    pub fn entries(&self, limit: Option<usize>) -> Result<Vec<TryEntry>, String> {
        let query = Query::ByTime {
            since: None,
            until: None,
            limit,
        };
        let entries = self.env.entries(query).map_err(|e| e.to_string())?;
        Ok(entries.iter().map(TryEntry::of).collect())
    }

    /// Adds an entry, as a view or an app would: what the state module made of it. Open views
    /// don't know yet: [`ViewSim::refresh`] tells one.
    pub fn add_entry(&mut self, entry: &TryEntry) -> Result<EntryOutcome, String> {
        let request = EntryRequest {
            kind: entry.kind.clone(),
            values: almanac_common::view::EntryValues(
                entry
                    .values
                    .iter()
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect(),
            ),
            when: entry.when,
            until: None,
        };
        self.env.add_requested(&request).map_err(|e| e.to_string())
    }

    /// The fuel its state module burned so far, over every entry it took.
    pub fn fuel(&self) -> u64 {
        self.fuel.load(Ordering::Relaxed)
    }

    /// The names of its views.
    pub fn views(&self) -> Vec<String> {
        self.env.views()
    }

    /// Opens a session with the view called `name`, as an app does, saying hello with
    /// `signals`.
    pub fn open_view(
        &mut self,
        name: &str,
        signals: &Map<String, Value>,
    ) -> Result<ViewSim, String> {
        let session = self
            .env
            .view_session(name)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("There's no view called {name}."))?;
        let mut view = ViewSim {
            session,
            client: Client::new(),
            notes: Vec::new(),
            crashed: false,
        };
        view.client.hello();
        let output = view.session.hello(signals);
        view.play(self, output)?;
        Ok(view)
    }
}

/// A simulation reports read, as it is: its state, and its entries. One simulation can be
/// read by several reports, one after the other.
#[derive(Clone)]
pub struct ReadBy(pub Rc<Simulation>);

impl ReportSource for ReadBy {
    fn state(&self, prefix: &[u8]) -> anyhow::Result<Vec<Row>> {
        self.0.env.state_rows(prefix)
    }

    fn entries(&self, query: &EntriesQuery) -> anyhow::Result<Vec<Entry>> {
        let mut entries: Vec<Entry> = self
            .0
            .env
            .entries(Query::ByTime {
                since: query.since,
                until: query.until,
                limit: None,
            })?
            .into_iter()
            .filter(|e| query.kinds.is_empty() || query.kinds.contains(&e.kind))
            .map(|mut e| {
                e.signature = None;
                e
            })
            .collect();
        if let Some(limit) = query.limit {
            if query.since.is_some() {
                entries.truncate(limit);
            } else {
                entries.drain(..entries.len().saturating_sub(limit));
            }
        }
        Ok(entries)
    }
}

/// A session with one of a simulation's views, drawn by a renderer that shows nothing: what it
/// would show is in [`ViewSim::client`], and what happened along the way in its notes.
pub struct ViewSim {
    session: ViewSession<OverlayStore>,
    pub client: Client,
    notes: Vec<String>,
    /// the view crashed: it can't be called anymore
    crashed: bool,
}

impl ViewSim {
    /// What happened since the last time: the entries the view asked for and what became of
    /// them, what the view reported, what the renderer couldn't make sense of (an expression
    /// that fails, an attribute of the wrong type), and links it asked to open.
    pub fn take_notes(&mut self) -> Vec<String> {
        self.collect();
        std::mem::take(&mut self.notes)
    }

    fn collect(&mut self) {
        for diagnostic in self.client.take_diagnostics() {
            self.notes.push(format!("the renderer: {diagnostic}"));
        }
        for url in self.client.take_opens() {
            self.notes.push(format!("it asks to open {url}"));
        }
    }

    /// Runs the handler in attribute `event` (like `onPress`) of element `id`, as a renderer
    /// does when the user does something, and plays out the action it sends, if any. Returns
    /// whether it sent one.
    pub fn trigger(&mut self, sim: &mut Simulation, id: &str, event: &str) -> Result<bool, String> {
        if !self.client.contains(id) {
            return Err(format!("There's no element {id}."));
        }
        let Some(line) = self.client.trigger(id, event) else {
            self.collect();
            return Ok(false);
        };
        match RendererMessage::parse(line.trim_end()) {
            Ok(RendererMessage::Action(action)) => {
                self.collect();
                self.notes
                    .push(format!("{id}.{event} sends the action {}", action.name));
                let output = self.call(|session| session.action(&action))?;
                self.play(sim, Ok(output))?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    /// Edits the control `id` as the user would: writes the signal it's bound to, and runs its
    /// `onChange`. Returns whether that sent an action.
    pub fn input(&mut self, sim: &mut Simulation, id: &str, value: Value) -> Result<bool, String> {
        let Some(Value::String(path)) = self.client.attr(id, "bind") else {
            return Err(format!("{id} isn't bound to a signal."));
        };
        self.client.write(&path, value);
        self.trigger(sim, id, "onChange")
    }

    /// Sends the action `name` with the signals the renderer has, `signals` merged into them,
    /// as a handler would.
    pub fn action(
        &mut self,
        sim: &mut Simulation,
        name: &str,
        payload: Option<Value>,
        signals: Option<&Value>,
    ) -> Result<(), String> {
        let mut merged = self.client.signals().clone();
        if let Some(signals) = signals {
            hypereffect::signals::merge_patch(&mut merged, signals);
        }
        let signals = match merged {
            Value::Object(signals) => hypereffect::signals::strip_local_map(&signals),
            _ => Map::new(),
        };
        let action = hypereffect::Action {
            name: name.to_string(),
            payload,
            signals,
        };
        let output = self.call(|session| session.action(&action))?;
        self.play(sim, Ok(output))
    }

    /// Tells the view the state may have changed, as the apps do after entries come in.
    pub fn refresh(&mut self, sim: &mut Simulation) -> Result<(), String> {
        let output = self.call(|session| session.state_changed())?;
        self.play(sim, Ok(output))
    }

    fn call(
        &mut self,
        f: impl FnOnce(&mut ViewSession<OverlayStore>) -> Result<ViewOutput, almanac::ViewError>,
    ) -> Result<ViewOutput, String> {
        if self.crashed {
            return Err("The view crashed before: open it again.".into());
        }
        f(&mut self.session).map_err(|e| self.crash(e))
    }

    fn crash(&mut self, err: almanac::ViewError) -> String {
        if matches!(err, almanac::ViewError::Crashed(_)) {
            self.crashed = true;
        }
        let said = format!("{err:#}");
        self.notes.push(said.clone());
        said
    }

    /// Plays out what a handler produced, as the apps do: messages go to the renderer, and the
    /// entries the view asked for are added to the simulation, after which the view is told what
    /// became of them, and that the state changed, until it has nothing more to say.
    fn play(
        &mut self,
        sim: &mut Simulation,
        output: Result<ViewOutput, almanac::ViewError>,
    ) -> Result<(), String> {
        let mut output = output.map_err(|e| self.crash(e))?;
        loop {
            let mut added = false;
            loop {
                for error in output.errors.drain(..) {
                    self.notes.push(format!("the view says: {error}"));
                }
                for message in output.messages.drain(..) {
                    self.client.apply(&message);
                }
                if output.entries.is_empty() {
                    break;
                }
                let mut next = ViewOutput::default();
                for request in std::mem::take(&mut output.entries) {
                    let outcome = sim.env.add_requested(&request).map_err(|e| e.to_string())?;
                    self.notes.push(match &outcome {
                        EntryOutcome::Id(_) => format!(
                            "added an entry {} {}",
                            request.kind,
                            compact(&serde_json::to_value(&request.values).unwrap_or_default())
                        ),
                        EntryOutcome::Error(why) => format!(
                            "the state module skipped an entry {} {}: {why}",
                            request.kind,
                            compact(&serde_json::to_value(&request.values).unwrap_or_default())
                        ),
                    });
                    added |= matches!(outcome, EntryOutcome::Id(_));
                    let result = EntryResult {
                        kind: request.kind,
                        outcome,
                    };
                    let answer = self.call(|session| session.entry(&result))?;
                    next.messages.extend(answer.messages);
                    next.entries.extend(answer.entries);
                    next.errors.extend(answer.errors);
                }
                output = next;
            }
            self.collect();
            if !added {
                return Ok(());
            }
            output = self.call(|session| session.state_changed())?;
        }
    }

    /// The element `id`, as scripts see it: its type, parent and children, its resolved
    /// attributes, the value of the signal it's bound to, and its handlers.
    pub fn element(&self, id: &str) -> Option<Value> {
        let r = self.client.get(id)?;
        let value = r
            .attrs
            .get("bind")
            .and_then(Value::as_str)
            .map(|path| self.client.value(path).cloned().unwrap_or(Value::Null));
        let handlers: Vec<Value> = handlers(r.component, &r.attrs)
            .map(|(event, handler)| {
                let mut handler = handler.clone();
                handler.insert("event".into(), event.into());
                Value::Object(handler)
            })
            .collect();
        Some(serde_json::json!({
            "id": r.id,
            "type": r.component.name(),
            "parent": r.parent,
            "children": r.children,
            "attrs": r.attrs,
            "value": value,
            "handlers": handlers,
        }))
    }

    /// Every element, as [`ViewSim::element`] gives it, depth first in the order they're shown.
    pub fn elements(&self) -> Vec<Value> {
        fn walk(view: &ViewSim, ids: &[String], out: &mut Vec<Value>) {
            for id in ids {
                if let Some(element) = view.element(id) {
                    out.push(element);
                }
                walk(view, view.client.children(Some(id)), out);
            }
        }
        let mut out = Vec::new();
        walk(self, self.client.children(None), &mut out);
        out
    }

    /// The signals, and what it shows: one line per element with its type, id and what it
    /// says, the signal it's bound to and its value, and what its handlers do.
    ///
    /// ```text
    /// {"form": {"amount": ""}}
    /// column main
    ///   text title "Expenses" h1
    ///   input amount "Amount" [form.amount = ""]  onSubmit → add
    ///   button add "Add" (disabled)  onPress → add {"from":"form"}
    /// ```
    pub fn depict(&self) -> String {
        let mut out = format!("{}\n", compact(self.client.signals()));
        let tree = self.client.tree();
        if tree.is_empty() {
            out.push_str("(nothing shown)\n");
        }
        for node in &tree {
            self.depict_node(&mut out, node, 0);
        }
        out
    }

    fn depict_node(&self, out: &mut String, node: &ResolvedTree, depth: usize) {
        let _ = write!(
            out,
            "{}{} {}",
            "  ".repeat(depth),
            node.component.name(),
            node.id
        );
        for part in self.describe(node) {
            let _ = write!(out, " {part}");
        }
        for (event, handler) in handlers(node.component, &node.attrs) {
            let _ = write!(out, "  {event} →{}", describe_handler(handler));
        }
        out.push('\n');
        for child in &node.children {
            self.depict_node(out, child, depth + 1);
        }
    }

    /// What an element shows, the signal it edits, and how it is (hidden, disabled, closed).
    fn describe(&self, node: &ResolvedTree) -> Vec<String> {
        let attrs = &node.attrs;
        let s = |k: &str| {
            attrs
                .get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let quoted = |t: &str| compact(&Value::String(clip(t, MAX_TEXT)));
        let mut parts: Vec<String> = Vec::new();
        match node.component {
            Component::Text => {
                parts.extend(s("text").map(quoted));
                parts.extend(s("variant").filter(|v| *v != "body").map(str::to_string));
            }
            Component::Notice => {
                parts.extend(s("title").map(quoted));
                parts.extend(s("text").map(quoted));
                parts.extend(s("variant").map(str::to_string));
            }
            Component::Badge => parts.extend(s("text").map(quoted)),
            Component::Image => parts.extend(s("alt").map(quoted)),
            Component::Card | Component::Dialog => parts.extend(s("title").map(quoted)),
            Component::Tab | Component::Button | Component::Checkbox => {
                parts.extend(s("label").map(quoted))
            }
            Component::Input => parts.extend(s("label").or(s("placeholder")).map(quoted)),
            Component::Select | Component::Slider | Component::Progress | Component::File => {
                parts.extend(s("label").map(quoted))
            }
            Component::List if node.children.is_empty() => {
                parts.extend(s("empty").map(|e| format!("empty: {}", quoted(e))))
            }
            _ => {}
        }
        match node.component {
            Component::Progress => parts.push(match attrs.get("value") {
                Some(v @ Value::Number(_)) => compact(v),
                _ => "indeterminate".into(),
            }),
            Component::Slider => {
                let get = |k| attrs.get(k).map_or("?".into(), compact);
                parts.push(format!("{}..{}", get("min"), get("max")));
            }
            Component::Select => {
                let options: Vec<&str> = attrs
                    .get("options")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|o| o.get("value")?.as_str())
                    .collect();
                parts.push(clip(&format!("<{}>", options.join("|")), 2 * MAX_TEXT));
            }
            _ => {}
        }
        if let Some(path) = s("bind") {
            let value = self.client.value(path).map_or("null".into(), compact);
            parts.push(format!("[{path} = {}]", clip(&value, 2 * MAX_TEXT)));
        }
        if let Some(error) = s("error") {
            parts.push(format!("error: {}", quoted(error)));
        }
        if attrs.get("visible") == Some(&Value::Bool(false)) {
            parts.push("(hidden)".into());
        }
        if attrs.get("disabled") == Some(&Value::Bool(true)) {
            parts.push("(disabled)".into());
        }
        if node.component == Component::Dialog && attrs.get("open") == Some(&Value::Bool(false)) {
            parts.push("(closed)".into());
        }
        parts
    }
}

/// The longest text [`ViewSim::depict`] shows of an attribute, in characters.
const MAX_TEXT: usize = 80;

/// The handlers an element has, as `(attribute, handler)`.
fn handlers<'a>(
    component: Component,
    attrs: &'a Map<String, Value>,
) -> impl Iterator<Item = (&'static str, &'a Map<String, Value>)> + 'a {
    component
        .attrs()
        .iter()
        .filter(|a| a.ty == AttrType::Handler)
        .filter_map(|a| Some((a.name, attrs.get(a.name)?.as_object()?)))
}

/// A handler as ` action payload`, ` patch{keys}` and ` open url`.
fn describe_handler(handler: &Map<String, Value>) -> String {
    let mut out = String::new();
    if let Some(action) = handler.get("action").and_then(Value::as_str) {
        let _ = write!(out, " {action}");
        if let Some(payload) = handler.get("payload") {
            let _ = write!(out, " {}", clip(&compact(payload), 2 * MAX_TEXT));
        }
    }
    if let Some(Value::Object(patch)) = handler.get("patch") {
        let keys: Vec<&str> = patch.keys().map(String::as_str).collect();
        let _ = write!(out, " patch{{{}}}", keys.join(","));
    }
    if let Some(open) = handler.get("open") {
        let open = open.as_str().map_or_else(|| compact(open), str::to_string);
        let _ = write!(out, " open {}", clip(&open, 2 * MAX_TEXT));
    }
    out
}

pub(crate) fn compact(v: &Value) -> String {
    serde_json::to_string(v).unwrap_or_default()
}

/// `s` cut to `max` characters, with an ellipsis if it was longer.
fn clip(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut cut: String = s.chars().take(max.saturating_sub(1)).collect();
    cut.push('…');
    cut
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compile::{self, Toolchain};
    use crate::script;

    /// What `just wasm-sdk` builds, if it was run.
    fn toolchain() -> Option<Toolchain> {
        let sdk = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/wasm-sdk");
        Toolchain::new(&sdk)
            .inspect_err(|err| eprintln!("skipped: {err}"))
            .ok()
    }

    fn example(toolchain: &Toolchain, path: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../wasm")
            .join(path);
        compile::module(&std::fs::read_to_string(path).unwrap(), toolchain).unwrap()
    }

    #[test]
    fn the_counter_view_counts_in_a_simulation() {
        let Some(toolchain) = toolchain() else {
            return;
        };
        let programs = Programs {
            state: example(&toolchain, "states/counter/src/lib.rs"),
            schema: None,
            views: vec![(
                "main".into(),
                example(&toolchain, "views/counter/src/lib.rs"),
            )],
        };
        let entries: Vec<TryEntry> = serde_json::from_value(serde_json::json!([
            {"kind": "increase", "values": {"amount": 3}},
            {"kind": "decrease", "values": {"amount": "x"}},
        ]))
        .unwrap();
        let (mut simulation, seeded) = Simulation::new(&programs, &entries).unwrap();
        assert_eq!(seeded.skipped.len(), 1);
        assert_eq!(seeded.skipped[0].0, 1);

        let view = simulation.open_view("main", &Map::new()).unwrap();
        assert!(view.depict().contains("text value \"Count: 3\" h2"));
        let ran = script::run(
            simulation,
            view,
            r#"
            input("amount", 5);
            press("increase");
            assert(signal("count") == 8, "the view shows the new count");
            press("reset");
            assert(signal("amount") == 1, "the renderer resets the amount by itself");
            print(addEntry("decrease", {amount: 2}).added);
            press("nope");
            "#,
        );
        assert!(
            ran.output
                .contains("added an entry increase {\"amount\":5}")
        );
        assert!(ran.output.contains("true\n"));
        assert!(ran.error.unwrap().contains("no element nope"));
        assert_eq!(
            ran.simulation.state("counter").unwrap(),
            serde_json::json!(6)
        );
    }
}
