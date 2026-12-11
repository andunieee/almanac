//! What the HTTP API does with the ledgers a peer holds, apart from who may ask for it: servers
//! check that first, each its own way, then call a [`Peer`]. It acts as the peer does: entries
//! made through it are the peer's, signed with its key, and only the ledgers it leads can have
//! their configs changed.

use crate::ApiError;
use rigatonn::{
    ApplyReport, Config, LedgerId, MdbxStore, Member, Modules, ProgramId, Query as EntriesQuery,
    Rule, RunEnvironment, RunError,
};
use rigatonn_common::{
    entry::{EntryId, EntryOutput, entry_to_json, from_hex, to_hex},
    rmp_json,
};
use rigatonn_node::{Ledger, Library, net};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

pub type Env = RunEnvironment<MdbxStore>;

/// A peer: the ledgers it holds, and its node, which syncs them.
#[derive(Clone)]
pub struct Peer {
    pub library: Arc<Library<MdbxStore>>,
    pub node: net::Handle,
    /// what it goes by among peers
    pub name: String,
}

/// Failures caused by the program, the rule or the request are the client's problem, not the
/// server's.
pub fn run_error(err: RunError) -> ApiError {
    match err {
        RunError::Rejected(_)
        | RunError::Wasm(_)
        | RunError::BadWasm(_)
        | RunError::EndsBeforeItStarts { .. }
        | RunError::Halted { .. } => ApiError::bad_request(err.to_string()),
        RunError::NotFound(_) => ApiError::not_found(err.to_string()),
        _ => ApiError::internal(err.to_string()),
    }
}

pub fn library_error(err: anyhow::Error) -> ApiError {
    match err.downcast::<RunError>() {
        Ok(err) => run_error(err),
        Err(err) => ApiError::bad_request(format!("{err:#}")),
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct LedgerOutput {
    pub id: String,
    pub name: String,
    pub version: u64,
    /// what it runs over its entries, each building its own state
    pub programs: Vec<ProgramOutput>,
    /// the leader's key
    pub leader: String,
    /// whether the server leads it
    pub leads: bool,
    /// the member the leader offers to lead, if it offers it to one
    pub offered_to: Option<String>,
    pub members: Vec<MemberOutput>,
    pub rule: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct ProgramOutput {
    pub id: String,
    pub name: String,
    /// the hash of the module it runs
    pub module: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct MemberOutput {
    pub key: String,
    pub name: String,
}

pub fn ledger_output(ledger: &Ledger<MdbxStore>) -> LedgerOutput {
    let name = ledger.name();
    let env = ledger.env();
    let config = env.config();
    LedgerOutput {
        id: ledger.id.to_hex(),
        name,
        version: config.version,
        programs: config
            .programs
            .iter()
            .map(|p| ProgramOutput {
                id: p.id.to_hex(),
                name: p.name.clone(),
                module: p.module.to_hex(),
            })
            .collect(),
        leader: to_hex(&config.leader),
        leads: env.leads(),
        offered_to: config.offered_to.map(|k| to_hex(&k)),
        members: config
            .members
            .iter()
            .map(|m| MemberOutput {
                key: to_hex(&m.key),
                name: m.name.clone(),
            })
            .collect(),
        rule: config.rule.clone(),
    }
}

/// One of a ledger's programs, by its id or its name; its first one if none is given.
pub fn program_of(config: &Config, program: Option<&str>) -> Result<ProgramId, ApiError> {
    let found = match program {
        None => config.programs.first(),
        Some(program) => config
            .programs
            .iter()
            .find(|p| p.id.to_hex() == program || p.name == program),
    };
    found
        .map(|p| p.id)
        .ok_or_else(|| ApiError::not_found("the ledger has no such program"))
}

/// Changes to a ledger's config; what's left out stays as it is.
#[derive(Deserialize, Default)]
pub struct ConfigRequest {
    pub name: Option<String>,
    pub rule: Option<String>,
    pub members: Option<Vec<MemberOutput>>,
    /// a member's key, offered to lead it: it leads once it takes over; empty takes the offer
    /// back
    pub leader: Option<String>,
    /// take over the ledger, which its leader offers this server to lead, before the rest
    #[serde(default)]
    pub take_over: bool,
}

#[derive(Serialize)]
pub struct ConfigResponse {
    pub version: u64,
    /// entries that aren't in effect under the new config
    pub rejected: Vec<RejectedEntry>,
}

#[derive(Serialize)]
pub struct ProgramResponse {
    /// the program's id
    pub id: String,
    /// the version of the config that runs it
    pub version: u64,
    /// entries it rejects
    pub rejected: Vec<RejectedEntry>,
}

#[derive(Deserialize)]
pub struct EntryRequest {
    /// when the event happened, in seconds since the unix epoch; defaults to now
    pub when: Option<u64>,
    /// when it happened by, if it isn't known to the second: sometime from `when` until this
    pub until: Option<u64>,
    pub kind: String,
    #[serde(default)]
    pub data: BTreeMap<String, serde_json::Value>,
}

#[derive(Serialize)]
pub struct EntryResponse {
    pub id: String,
    /// existing entries the program rejects after this one was inserted before them
    pub rejected: Vec<RejectedEntry>,
}

#[derive(Serialize)]
pub struct RejectedEntry {
    pub id: String,
    pub error: String,
}

#[derive(Deserialize, Default)]
pub struct EntriesParams {
    /// comma-separated entry ids
    pub id: Option<String>,
    /// seconds since the unix epoch
    pub since: Option<u64>,
    pub last: Option<usize>,
}

/// The entries `program` rejects, of those in `report`.
fn rejected_by(report: ApplyReport, program: &ProgramId) -> Vec<RejectedEntry> {
    let mut rejected = Vec::new();
    for (by, id) in &report.rejected {
        if by == program
            && let Some((_, error)) = report.failed.iter().find(|(failed, _)| failed == id)
        {
            rejected.push(RejectedEntry {
                id: id.to_string(),
                error: error.clone(),
            });
        }
    }
    rejected
}

fn rejected(report: ApplyReport) -> Vec<RejectedEntry> {
    report
        .failed
        .into_iter()
        .map(|(id, error)| RejectedEntry {
            id: id.to_string(),
            error,
        })
        .collect()
}

fn key(hex: &str) -> Result<[u8; 32], ApiError> {
    from_hex(hex.trim())
        .and_then(|k| k.try_into().ok())
        .ok_or_else(|| ApiError::bad_request(format!("not a key: {hex}")))
}

/// Runs blocking work (wasm, database access) off the async runtime.
async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(ApiError::internal_anyhow)?
}

impl Peer {
    pub fn ledger(&self, id: &str) -> Result<Arc<Ledger<MdbxStore>>, ApiError> {
        let id: LedgerId = id
            .parse()
            .map_err(|_| ApiError::not_found("ledger not found"))?;
        self.library
            .get(&id)
            .ok_or_else(|| ApiError::not_found("ledger not found"))
    }

    /// Pushes a ledger's changes to its members.
    pub fn sync(&self, ledger: LedgerId) {
        let ledger = Some(ledger);
        self.node.cmd_tx.send(net::Cmd::Sync { ledger }).ok();
    }

    /// Tells the node the ledgers or their configs changed, for it to tell its peers.
    pub fn changed(&self) {
        self.node.cmd_tx.send(net::Cmd::LedgersChanged).ok();
    }

    /// Runs blocking work on a ledger's environment off the async runtime.
    pub async fn with_env<T: Send + 'static>(
        &self,
        ledger: &str,
        f: impl FnOnce(&mut Env) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        let ledger = self.ledger(ledger)?;
        blocking(move || f(&mut ledger.env())).await
    }

    /// The server's node id, and a ticket peers can dial it with.
    pub fn node_info(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.node.node_id.to_string(),
            "name": self.name,
            "ticket": self.node.ticket(),
        })
    }

    /// Founds a ledger the server leads, called `name`, running `wasm` as `program` (named
    /// after the ledger if it's not given).
    pub async fn found(
        &self,
        name: String,
        program: Option<String>,
        wasm: Vec<u8>,
    ) -> Result<LedgerOutput, ApiError> {
        let program =
            program
                .filter(|p| !p.trim().is_empty())
                .unwrap_or_else(|| match name.trim() {
                    "" => "Program".into(),
                    name => name.into(),
                });
        let (library, me) = (self.library.clone(), self.name.clone());
        let ledger = blocking(move || {
            library
                .found(&name, &me, vec![(program, wasm)])
                .map_err(library_error)
        })
        .await?;
        self.changed();
        Ok(ledger_output(&ledger))
    }

    /// Connects to a peer (a ticket or a node id).
    pub fn connect(&self, peer: &str) -> Result<(), ApiError> {
        let peer = peer.trim().to_string();
        net::parse_addr(&peer).map_err(|e| ApiError::bad_request(e.to_string()))?;
        self.node.cmd_tx.send(net::Cmd::Connect { peer }).ok();
        Ok(())
    }

    /// Joins a ledger a connected member (its node id) shares with the server. It's here once
    /// the node says so.
    pub fn join(&self, ledger: &str, peer: &str) -> Result<LedgerId, ApiError> {
        let ledger: LedgerId = ledger
            .parse()
            .map_err(|_| ApiError::bad_request("not a ledger id"))?;
        let peer = peer
            .trim()
            .parse()
            .map_err(|_| ApiError::bad_request("not a node id"))?;
        self.node.cmd_tx.send(net::Cmd::Fetch { peer, ledger }).ok();
        Ok(ledger)
    }

    /// Changes a ledger's config, which only works if the server leads it, or takes it over.
    pub async fn configure(
        &self,
        ledger: &str,
        request: ConfigRequest,
    ) -> Result<ConfigResponse, ApiError> {
        if let Some(rule) = &request.rule {
            Rule::check(rule).map_err(|e| ApiError::bad_request(format!("the rule: {e}")))?;
        }
        let members = request
            .members
            .map(|members| {
                members
                    .into_iter()
                    .map(|m| {
                        Ok(Member {
                            key: key(&m.key)?,
                            name: m.name,
                        })
                    })
                    .collect::<Result<Vec<_>, ApiError>>()
            })
            .transpose()?;
        let offer = match request.leader.as_deref().map(str::trim) {
            None => None,
            Some("") => Some(None),
            Some(hex) => Some(Some(key(hex)?)),
        };
        let found = self.ledger(ledger)?;
        let (id, library) = (found.id, self.library.clone());
        let (name, rule, take_over) = (request.name, request.rule, request.take_over);
        let report = blocking(move || {
            if take_over {
                library.take_over(&id).map_err(library_error)?;
            }
            let changes = name.is_some() || rule.is_some() || members.is_some() || offer.is_some();
            if !changes {
                return Ok(ApplyReport::default());
            }
            library
                .reconfigure(
                    &id,
                    |c| {
                        if let Some(name) = name {
                            c.name = name;
                        }
                        if let Some(rule) = rule {
                            c.rule = rule;
                        }
                        if let Some(members) = members {
                            c.members = members;
                        }
                        if let Some(offer) = offer {
                            c.offered_to = offer;
                        }
                        // whoever it's offered to is a member, as the leader always is
                        for key in [Some(c.leader), c.offered_to].into_iter().flatten() {
                            if !c.members.iter().any(|m| m.key == key) {
                                c.members.push(Member {
                                    key,
                                    name: String::new(),
                                });
                            }
                        }
                    },
                    Modules::new(),
                )
                .map_err(library_error)
        })
        .await?;
        self.changed();
        Ok(ConfigResponse {
            version: found.env().config().version,
            rejected: rejected(report),
        })
    }

    /// Adds `wasm`, a program called `name`, to a ledger the server leads: every member runs
    /// it from then on, and it builds its own state from the entries.
    pub async fn add_program(
        &self,
        ledger: &str,
        name: String,
        wasm: Vec<u8>,
    ) -> Result<ProgramResponse, ApiError> {
        let found = self.ledger(ledger)?;
        let (id, library) = (found.id, self.library.clone());
        let (program, report) =
            blocking(move || library.add_program(&id, &name, wasm).map_err(library_error)).await?;
        self.changed();
        Ok(ProgramResponse {
            id: program.to_hex(),
            version: found.env().config().version,
            rejected: rejected_by(report, &program),
        })
    }

    /// Runs `wasm`, another build of one of the ledger's programs, which only works if the
    /// server leads it: every member runs it from then on.
    pub async fn update_program(
        &self,
        ledger: &str,
        program: &str,
        wasm: Vec<u8>,
    ) -> Result<ProgramResponse, ApiError> {
        let found = self.ledger(ledger)?;
        let (id, program) = (found.id, program_of(&found.config(), Some(program))?);
        let library = self.library.clone();
        let report = blocking(move || {
            library
                .update_program(&id, &program, wasm)
                .map_err(library_error)
        })
        .await?;
        self.changed();
        Ok(ProgramResponse {
            id: program.to_hex(),
            version: found.env().config().version,
            rejected: rejected_by(report, &program),
        })
    }

    /// Takes one of the ledger's programs out, with its state, which only works if the server
    /// leads it. Returns the version of the config without it.
    pub async fn remove_program(&self, ledger: &str, program: &str) -> Result<u64, ApiError> {
        let found = self.ledger(ledger)?;
        let (id, program) = (found.id, program_of(&found.config(), Some(program))?);
        let library = self.library.clone();
        blocking(move || library.remove_program(&id, &program).map_err(library_error)).await?;
        self.changed();
        let version = found.env().config().version;
        Ok(version)
    }

    /// Adds an entry through one of the ledger's programs, which must accept it.
    pub async fn add_entry(
        &self,
        ledger: &str,
        program: Option<&str>,
        request: EntryRequest,
    ) -> Result<EntryResponse, ApiError> {
        let found = self.ledger(ledger)?;
        let (id, program) = (found.id, program_of(&found.config(), program)?);
        let values = request
            .data
            .into_iter()
            .map(|(k, v)| (k, rmp_json::json_value_to_rmp_value(&v)))
            .collect();
        let (entry, report) = self
            .with_env(ledger, move |env| {
                env.add_with_report(&program, request.kind, values, request.when, request.until)
                    .map_err(run_error)
            })
            .await?;
        self.sync(id);
        Ok(EntryResponse {
            id: entry.id.to_string(),
            rejected: rejected(report),
        })
    }

    /// A program's state (the ledger's first one's if it's not given) at a dotted path.
    pub async fn state(
        &self,
        ledger: &str,
        program: Option<&str>,
        path: String,
    ) -> Result<serde_json::Value, ApiError> {
        let program = program_of(&self.ledger(ledger)?.config(), program)?;
        self.with_env(ledger, move |env| {
            env.state_json(&program, &path)
                .map_err(ApiError::internal_anyhow)
        })
        .await
    }

    pub async fn entries(
        &self,
        ledger: &str,
        params: EntriesParams,
    ) -> Result<Vec<EntryOutput>, ApiError> {
        let query = if let Some(ids) = params.id {
            let ids = ids
                .split(',')
                .map(|id| id.trim().parse::<EntryId>())
                .collect::<Result<_, _>>()
                .map_err(|e| ApiError::bad_request(e.to_string()))?;
            EntriesQuery::ByIds(ids)
        } else {
            EntriesQuery::ByTime {
                since: params.since,
                until: None,
                limit: params.last,
            }
        };
        let entries = self
            .with_env(ledger, move |env| env.entries(query).map_err(run_error))
            .await?;
        Ok(entries.into_iter().map(entry_to_json).collect())
    }
}
