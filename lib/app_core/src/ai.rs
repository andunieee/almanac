//! The device's accounts with providers of models, those the leaders of its ledgers share with
//! it, and the model each use takes (see [`llm::Ai`]), kept in `ai.json` in its data. The ledgers
//! it leads may share its accounts with their members.

use crate::{AppError, RigatonnApp, Shared, failed, in_background, parse_ledger};
use rigatonn::Modules;
use rigatonn_common::ai::{Account, Wire};
use rigatonn_llm::{self as llm, Ai, Use};
use rigatonn_node::library::lock;
use std::{future::Future, path::Path};

pub(crate) const FILE: &str = "ai.json";
/// where the one provider dictation used was kept before
const OLD_FILE: &str = "assistant.json";

/// The device's accounts, those shared with it, and the model each use takes.
#[derive(Clone, Debug, PartialEq)]
pub struct AiView {
    /// its own first
    pub accounts: Vec<AccountView>,
    pub uses: Vec<UseView>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AccountView {
    pub id: String,
    /// what it's called: its name, or its provider's
    pub label: String,
    pub name: String,
    /// the preset it was made from (see [`llm::PRESETS`])
    pub preset: String,
    /// the preset's name, or the API's host
    pub provider: String,
    pub base_url: String,
    /// `openai` or `anthropic`
    pub wire: String,
    pub has_key: bool,
    /// the names of the ledgers that share it; none if it's this device's own
    pub shared_by: Vec<String>,
    /// the models to suggest, the last used first
    pub suggestions: Vec<String>,
    /// it listed its models when asked; otherwise they're typed
    pub listed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UseView {
    /// `dictation`, `states`, `uis` or `views`
    pub id: String,
    pub label: String,
    /// the account its model is of, if it has one
    pub account: Option<String>,
    pub model: String,
    /// this device does it: Android can't compile modules
    pub here: bool,
}

/// Whether this device does `what`: modules are compiled with a Rust toolchain, which only
/// desktops have.
pub fn does(what: Use) -> bool {
    matches!(what, Use::Dictation | Use::Speech) || !cfg!(target_os = "android")
}

/// Reads the device's [`Ai`], or what it had before there were many accounts: the one provider
/// dictation used, which becomes an account every use takes.
pub(crate) fn load(data_dir: &Path) -> Ai {
    if let Ok(json) = std::fs::read(data_dir.join(FILE)) {
        return serde_json::from_slice(&json).unwrap_or_else(|err| {
            // kept aside, for its keys not to be written over
            eprintln!("ai: {FILE} can't be read, so it's moved to {FILE}.bad: {err}");
            std::fs::rename(data_dir.join(FILE), data_dir.join(format!("{FILE}.bad"))).ok();
            Ai::default()
        });
    }
    let mut ai = Ai::default();
    if let Some(old) = std::fs::read(data_dir.join(OLD_FILE))
        .ok()
        .and_then(|json| serde_json::from_slice::<llm::Provider>(&json).ok())
    {
        let account = Account {
            id: String::new(),
            name: String::new(),
            preset: old.provider,
            base_url: old.base_url,
            wire: old.wire,
            api_key: old.api_key,
            model: String::new(),
        };
        let models = (!old.models.is_empty()).then_some(old.models);
        ai.save(account, models, &old.model, &Use::CHAT);
        if save(data_dir, &ai).is_ok() {
            std::fs::remove_file(data_dir.join(OLD_FILE)).ok();
        }
    }
    ai
}

/// Written aside and renamed, readable only by its owner, as it has the keys.
fn save(data_dir: &Path, ai: &Ai) -> anyhow::Result<()> {
    let path = data_dir.join(FILE);
    let partial = path.with_extension("json.partial");
    std::fs::write(&partial, serde_json::to_vec_pretty(ai)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&partial, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&partial, &path)?;
    Ok(())
}

impl Shared {
    /// The accounts the leaders of the ledgers it holds share with it.
    pub(crate) fn shared_accounts(&self) -> Vec<llm::Shared> {
        self.library
            .list()
            .iter()
            .flat_map(|ledger| {
                let name = ledger.name();
                ledger
                    .config()
                    .ai
                    .into_iter()
                    .map(move |account| llm::Shared {
                        account,
                        ledger: name.clone(),
                    })
            })
            .collect()
    }

    /// Changes the device's [`Ai`] and saves it, unless `change` fails: then nothing changes.
    pub(crate) fn change_ai<T>(
        &self,
        change: impl FnOnce(&mut Ai, &[llm::Shared]) -> Result<T, String>,
    ) -> Result<T, AppError> {
        let shared = self.shared_accounts();
        let mut ai = lock(&self.ai);
        let mut changed = ai.clone();
        let result = change(&mut changed, &shared).map_err(failed)?;
        save(&self.data_dir, &changed)
            .map_err(|e| failed(format!("Couldn't save the accounts: {e:#}")))?;
        *ai = changed;
        drop(ai);
        self.listener.changed();
        Ok(result)
    }

    /// The model `what` uses, if it has one.
    pub(crate) fn provider_for(&self, what: Use) -> Option<llm::Provider> {
        lock(&self.ai).provider(&self.shared_accounts(), what)
    }
}

impl RigatonnApp {
    /// The device's accounts, those shared with it, and the model each use takes.
    pub fn ai(&self) -> AiView {
        let shared = self.shared.shared_accounts();
        let ai = lock(&self.shared.ai);
        let accounts = ai
            .pool(&shared)
            .into_iter()
            .map(|listed| AccountView {
                id: listed.account.id.clone(),
                label: listed.label(),
                name: listed.account.name.clone(),
                provider: llm::provider_name(&listed.account.preset, &listed.account.base_url),
                preset: listed.account.preset.clone(),
                base_url: listed.account.base_url.clone(),
                wire: listed.account.wire.as_str().into(),
                has_key: !listed.account.api_key.is_empty(),
                shared_by: listed.shared_by,
                suggestions: listed.suggestions,
                listed: listed.listed,
            })
            .collect();
        let uses = Use::ALL
            .into_iter()
            .map(|what| {
                let pick = ai.picks.get(&what);
                UseView {
                    id: what.as_str().into(),
                    label: what.label().into(),
                    account: pick.map(|p| p.account.clone()),
                    model: pick.map(|p| p.model.clone()).unwrap_or_default(),
                    here: does(what),
                }
            })
            .collect();
        AiView { accounts, uses }
    }

    /// Adds an account (`id` empty) or changes one of the device's own: one of [`llm::PRESETS`] by
    /// its id, at its URL (or at `base_url`, speaking `wire`, for `custom`), with `api_key` (or the
    /// one it has, if it's empty). It's asked for its models; if it doesn't list them it's saved
    /// all the same, for its models to be typed. Returns what came of asking.
    pub fn save_account(
        &self,
        id: String,
        name: String,
        preset: String,
        base_url: String,
        wire: String,
        api_key: String,
    ) -> impl Future<Output = Result<String, AppError>> + use<> {
        let shared = self.shared.clone();
        let account = (|| {
            let preset = llm::preset(&preset).ok_or_else(|| failed("Pick a provider."))?;
            let (base_url, wire) = if preset.id == "custom" {
                (base_url, Wire::parse(&wire).unwrap_or(Wire::OpenAi))
            } else {
                (preset.base_url.to_string(), preset.wire)
            };
            let base_url = llm::normalized(&base_url);
            if base_url.is_empty() {
                return Err(failed("Its address, please."));
            }
            let had = lock(&shared.ai)
                .accounts
                .iter()
                .find(|a| a.id == id)
                .cloned();
            if !id.is_empty() && had.is_none() {
                return Err(failed("That account is gone."));
            }
            let api_key = match api_key.trim() {
                "" => had.map(|h| h.api_key).unwrap_or_default(),
                key => key.to_string(),
            };
            Ok(Account {
                id,
                name: name.trim().to_string(),
                preset: preset.id.to_string(),
                base_url,
                wire,
                api_key,
                model: String::new(),
            })
        })();
        async move {
            let account = account?;
            let listed = list(&shared, &account).await?;
            let (models, note) = match listed {
                Ok(models) if !models.is_empty() => {
                    let note = format!("It has {} models.", models.len());
                    (Some(models), note)
                }
                Ok(_) => (None, "It listed no models: type the one to use.".into()),
                Err(err) => (
                    None,
                    format!("It didn't list its models ({err}): type the one to use."),
                ),
            };
            let first = models
                .as_ref()
                .and_then(|m| m.first().cloned())
                .unwrap_or_default();
            shared.change_ai(|ai, _| Ok(ai.save(account, models, &first, &Use::CHAT)))?;
            Ok(note)
        }
    }

    /// Asks an account (its own or one shared with it) for its models again.
    pub fn list_models(
        &self,
        id: String,
    ) -> impl Future<Output = Result<String, AppError>> + use<> {
        let shared = self.shared.clone();
        let account = lock(&shared.ai).account(&shared.shared_accounts(), &id);
        async move {
            let account = account.ok_or_else(|| failed("That account is gone."))?;
            let models = list(&shared, &account)
                .await?
                .map_err(|e| failed(format!("Couldn't get its models: {e}")))?;
            let note = format!("It has {} models.", models.len());
            shared.change_ai(|ai, _| {
                ai.models.insert(id, models);
                Ok(())
            })?;
            Ok(note)
        }
    }

    /// Forgets one of the device's own accounts, with its key; the ledgers it leads stop
    /// sharing it.
    pub fn remove_account(&self, id: String) -> Result<(), AppError> {
        for ledger in self.shared.library.list() {
            if ledger.env().leads() && ledger.config().ai.iter().any(|a| a.id == id) {
                self.shared.reconfigure(
                    &ledger.id,
                    |c| c.ai.retain(|a| a.id != id),
                    Modules::new(),
                )?;
            }
        }
        self.shared.change_ai(|ai, _| {
            ai.remove(&id);
            Ok(())
        })
    }

    /// Has `what` (a [`Use`] by its id) use `model` of the account `account`, or no model if
    /// `account` is empty.
    pub fn pick_model(&self, what: String, account: String, model: String) -> Result<(), AppError> {
        let what = Use::parse(&what).ok_or_else(|| failed("There's no such use."))?;
        self.shared.change_ai(|ai, shared| {
            if account.is_empty() {
                ai.unpick(what);
                return Ok(());
            }
            ai.pick(shared, what, &account, &model)
        })
    }

    /// Shares one of the device's own accounts with the members of a ledger it leads, or stops
    /// sharing it. Members keep the keys of accounts once shared: revoke one with its provider
    /// for them not to have it.
    pub fn share_account(
        &self,
        ledger: String,
        account: String,
        share: bool,
    ) -> Result<(), AppError> {
        let id = parse_ledger(&ledger)?;
        let account = match lock(&self.shared.ai)
            .accounts
            .iter()
            .find(|a| a.id == account)
        {
            Some(found) => found.clone(),
            None => return Err(failed("Only this device's own accounts can be shared.")),
        };
        let model = lock(&self.shared.ai)
            .recent
            .get(&account.id)
            .and_then(|r| r.first().cloned())
            .unwrap_or_default();
        self.shared.reconfigure(
            &id,
            |c| {
                c.ai.retain(|a| a.id != account.id);
                if share {
                    c.ai.push(Account { model, ..account });
                }
            },
            Modules::new(),
        )?;
        Ok(())
    }
}

/// What `account` lists as its models, asked away from the UI's thread.
async fn list(
    shared: &std::sync::Arc<Shared>,
    account: &Account,
) -> Result<Result<Vec<String>, String>, AppError> {
    let (llm, account) = (shared.llm.clone(), account.clone());
    in_background(move || async move {
        llm.models(&account.base_url, account.wire, &account.api_key)
            .await
    })
    .await
}
