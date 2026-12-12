//! A peer's accounts with providers, those the leaders of its ledgers share with it, and the model
//! it uses for each thing models do for it.

use crate::{Account, Provider, provider_name};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The most models remembered as last used with an account.
const RECENT: usize = 6;

/// What models do for a peer, each with a model of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Use {
    /// put what's said into a ledger's UI, or into its forms
    Dictation,
    /// turn what's said into text, for dictation
    Speech,
    /// write state modules, for new ledgers or changes to one
    States,
    /// write UIs and forms
    Uis,
    /// write views: reports, pages and files a ledger's state is served as
    Views,
}

impl Use {
    pub const ALL: [Use; 5] = [
        Use::Dictation,
        Use::Speech,
        Use::States,
        Use::Uis,
        Use::Views,
    ];
    /// the uses that take a model that chats, which a new account's first model is fit for
    pub const CHAT: [Use; 4] = [Use::Dictation, Use::States, Use::Uis, Use::Views];

    pub fn as_str(&self) -> &'static str {
        match self {
            Use::Dictation => "dictation",
            Use::Speech => "speech",
            Use::States => "states",
            Use::Uis => "uis",
            Use::Views => "views",
        }
    }

    pub fn parse(s: &str) -> Option<Use> {
        Use::ALL.into_iter().find(|u| u.as_str() == s)
    }

    pub fn label(&self) -> &'static str {
        match self {
            Use::Dictation => "Dictation and forms",
            Use::Speech => "Speech to text",
            Use::States => "Writing state modules",
            Use::Uis => "Writing UIs and forms",
            Use::Views => "Writing views and reports",
        }
    }

    pub fn about(&self) -> &'static str {
        match self {
            Use::Dictation => "Puts what you say into a ledger's UI, or fills in its forms.",
            Use::Speech => "Turns what you say into text, for dictation.",
            Use::States => {
                "Writes the module that builds a ledger's state, for a new ledger or a change to one."
            }
            Use::Uis => {
                "Writes the UIs that show the state and ask for entries, and the forms that describe them."
            }
            Use::Views => {
                "Writes views: the reports, pages and files a ledger's state is served as."
            }
        }
    }
}

/// The model a use takes, and of which account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    /// its id
    pub account: String,
    pub model: String,
}

/// An account a ledger's leader shares, and the ledger's name.
#[derive(Debug, Clone, PartialEq)]
pub struct Shared {
    pub account: Account,
    pub ledger: String,
}

/// An account as the settings show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub account: Account,
    /// the ledgers that share it, none if it's the peer's own
    pub shared_by: Vec<String>,
    /// the models to suggest: those last used, the one its owner suggests, then those it listed
    pub suggestions: Vec<String>,
    /// whether it listed its models when asked; otherwise they're typed
    pub listed: bool,
}

impl Listed {
    /// What it's called: its name, or its provider's.
    pub fn label(&self) -> String {
        label(&self.account)
    }
}

/// What an account is called: its name, or its provider's.
pub fn label(account: &Account) -> String {
    match account.name.trim() {
        "" => provider_name(&account.preset, &account.base_url),
        name => name.to_string(),
    }
}

/// A peer's own accounts, and the model it uses for each thing, of these or of those shared with
/// it. Shared ones aren't kept here, as the ledgers' configs have them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ai {
    #[serde(default)]
    pub accounts: Vec<Account>,
    /// what each account (of its own, or shared with it) listed the last time it was asked
    #[serde(default)]
    pub models: BTreeMap<String, Vec<String>>,
    /// the models last used with each account, the last first
    #[serde(default)]
    pub recent: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub picks: BTreeMap<Use, Pick>,
}

impl Ai {
    /// Every account it may use: its own, then those `shared` with it that aren't the same as one
    /// of its own (the same id, or the same key to the same API), each once with the ledgers that
    /// share it.
    pub fn pool(&self, shared: &[Shared]) -> Vec<Listed> {
        let mut pool: Vec<Listed> = self
            .accounts
            .iter()
            .map(|a| self.listed(a.clone(), Vec::new()))
            .collect();
        for shared in shared {
            let a = &shared.account;
            let same = |l: &&mut Listed| {
                l.account.id == a.id
                    || (l.account.base_url == a.base_url && l.account.api_key == a.api_key)
            };
            match pool.iter_mut().find(same) {
                Some(l) if !l.shared_by.is_empty() => {
                    if !l.shared_by.contains(&shared.ledger) {
                        l.shared_by.push(shared.ledger.clone());
                    }
                }
                Some(_) => {}
                None => pool.push(self.listed(a.clone(), vec![shared.ledger.clone()])),
            }
        }
        pool
    }

    fn listed(&self, account: Account, shared_by: Vec<String>) -> Listed {
        let listed = self.models.get(&account.id);
        let mut suggestions: Vec<String> = Vec::new();
        let recent = self.recent.get(&account.id).into_iter().flatten();
        for model in recent
            .chain(Some(&account.model))
            .chain(listed.into_iter().flatten())
        {
            if !model.is_empty() && !suggestions.contains(model) {
                suggestions.push(model.clone());
            }
        }
        Listed {
            listed: listed.is_some_and(|m| !m.is_empty()),
            account,
            shared_by,
            suggestions,
        }
    }

    /// The account `id`, of its own or shared with it.
    pub fn account(&self, shared: &[Shared], id: &str) -> Option<Account> {
        self.accounts
            .iter()
            .chain(shared.iter().map(|s| &s.account))
            .find(|a| a.id == id)
            .cloned()
    }

    /// What `what` uses, if it has a model of an account it still has.
    pub fn provider(&self, shared: &[Shared], what: Use) -> Option<Provider> {
        let pick = self.picks.get(&what)?;
        Some(provider(&self.account(shared, &pick.account)?, &pick.model))
    }

    /// Has `what` use `model` of the account `id`.
    pub fn pick(
        &mut self,
        shared: &[Shared],
        what: Use,
        id: &str,
        model: &str,
    ) -> Result<(), String> {
        let model = model.trim();
        if model.is_empty() {
            return Err("Which model?".into());
        }
        if self.account(shared, id).is_none() {
            return Err("That account is gone.".into());
        }
        self.picks.insert(
            what,
            Pick {
                account: id.to_string(),
                model: model.to_string(),
            },
        );
        self.used(id, model);
        Ok(())
    }

    /// Has `what` use no model.
    pub fn unpick(&mut self, what: Use) {
        self.picks.remove(&what);
    }

    /// Remembers `model` as the last used with the account `id`.
    pub fn used(&mut self, id: &str, model: &str) {
        let recent = self.recent.entry(id.to_string()).or_default();
        recent.retain(|m| m != model);
        recent.insert(0, model.to_string());
        recent.truncate(RECENT);
    }

    /// Adds `account` as one of its own, or changes the one with its id (an empty key keeping the
    /// one it had), with the models it listed if it did. Those of `uses` that take no model yet
    /// take `model` of it. Returns its id.
    pub fn save(
        &mut self,
        mut account: Account,
        models: Option<Vec<String>>,
        model: &str,
        uses: &[Use],
    ) -> String {
        if account.id.is_empty() {
            account.id = new_id();
        }
        let id = account.id.clone();
        match self.accounts.iter_mut().find(|a| a.id == id) {
            Some(had) => {
                if account.api_key.is_empty() {
                    account.api_key = std::mem::take(&mut had.api_key);
                }
                *had = account;
            }
            None => self.accounts.push(account),
        }
        if let Some(models) = models {
            self.models.insert(id.clone(), models);
        }
        let model = model.trim();
        if !model.is_empty() {
            for &what in uses {
                self.picks.entry(what).or_insert_with(|| Pick {
                    account: id.clone(),
                    model: model.to_string(),
                });
            }
            self.used(&id, model);
        }
        id
    }

    /// Forgets its account `id`, and what uses picked of it.
    pub fn remove(&mut self, id: &str) {
        self.accounts.retain(|a| a.id != id);
        self.models.remove(id);
        self.recent.remove(id);
        self.picks.retain(|_, pick| pick.account != id);
    }
}

/// What to ask `model` of `account` with.
pub fn provider(account: &Account, model: &str) -> Provider {
    Provider {
        provider: account.preset.clone(),
        base_url: account.base_url.clone(),
        wire: account.wire,
        api_key: account.api_key.clone(),
        model: model.to_string(),
        models: Vec::new(),
    }
}

/// An id for a new account.
pub fn new_id() -> String {
    let mut bytes = [0u8; 8];
    getrandom::fill(&mut bytes).expect("no randomness available");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Wire;

    fn account(id: &str, url: &str, key: &str) -> Account {
        Account {
            id: id.into(),
            name: String::new(),
            preset: "custom".into(),
            base_url: url.into(),
            wire: Wire::OpenAi,
            api_key: key.into(),
            model: String::new(),
        }
    }

    #[test]
    fn two_accounts_of_one_provider() {
        let mut ai = Ai::default();
        let a = ai.save(
            account("", "https://api.ppq.ai/v1", "k1"),
            Some(vec!["m1".into()]),
            "m1",
            &Use::CHAT,
        );
        let b = ai.save(
            account("", "https://api.ppq.ai/v1", "k2"),
            None,
            "m2",
            &Use::CHAT,
        );
        assert_ne!(a, b);
        assert_eq!(ai.accounts.len(), 2);
        // the first one added took every use
        assert_eq!(ai.provider(&[], Use::Views).unwrap().api_key, "k1");
        ai.pick(&[], Use::Views, &b, "typed-model").unwrap();
        let views = ai.provider(&[], Use::Views).unwrap();
        assert_eq!(
            (views.api_key.as_str(), views.model.as_str()),
            ("k2", "typed-model")
        );
        let pool = ai.pool(&[]);
        assert!(pool[0].listed && !pool[1].listed);
        assert_eq!(pool[1].suggestions, vec!["typed-model", "m2"]);

        // an empty key keeps the one it had
        let mut renamed = ai.accounts[0].clone();
        renamed.name = "work".into();
        renamed.api_key.clear();
        ai.save(renamed, None, "", &Use::CHAT);
        assert_eq!(ai.accounts[0].api_key, "k1");
        assert_eq!(ai.pool(&[])[0].label(), "work");

        ai.remove(&a);
        assert!(ai.provider(&[], Use::Dictation).is_none());
        assert!(ai.provider(&[], Use::Views).is_some());
    }

    #[test]
    fn shared_accounts_join_the_pool() {
        let mut ai = Ai::default();
        ai.save(
            account("mine", "https://openrouter.ai/api/v1", "k"),
            None,
            "",
            &Use::CHAT,
        );
        let mut lent = account("lent", "https://api.anthropic.com/v1", "s");
        lent.model = "claude".into();
        let shared = vec![
            // the same key as one of its own: not listed twice
            Shared {
                account: account("other", "https://openrouter.ai/api/v1", "k"),
                ledger: "shop".into(),
            },
            Shared {
                account: lent.clone(),
                ledger: "shop".into(),
            },
            Shared {
                account: lent,
                ledger: "expenses".into(),
            },
        ];
        let pool = ai.pool(&shared);
        assert_eq!(pool.len(), 2);
        assert!(pool[0].shared_by.is_empty());
        assert_eq!(pool[1].shared_by, vec!["shop", "expenses"]);
        assert_eq!(pool[1].suggestions, vec!["claude"]);

        ai.pick(&shared, Use::Dictation, "lent", "claude").unwrap();
        assert_eq!(ai.provider(&shared, Use::Dictation).unwrap().api_key, "s");
        // once no ledger shares it, the use has no model
        assert!(ai.provider(&[], Use::Dictation).is_none());
        assert!(ai.pick(&[], Use::States, "lent", "claude").is_err());
    }

    #[test]
    fn recent_models_first() {
        let mut ai = Ai::default();
        for model in ["a", "b", "a", "c", "d", "e", "f", "g"] {
            ai.used("x", model);
        }
        assert_eq!(ai.recent["x"], vec!["g", "f", "e", "d", "c", "a"]);
    }
}
