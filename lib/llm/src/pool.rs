//! A peer's accounts with providers, the models it last used with each, and the model it works
//! with. The leader of a ledger may lend models of them to its members (see
//! `almanac::Config::inference`), which they ask through [`provider`].

use crate::{Account, Provider};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The most models remembered as last used with an account.
const RECENT: usize = 6;

/// A model, and the account it's of.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pick {
    /// its id
    pub account: String,
    pub model: String,
}

/// An account as the settings show it.
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub account: Account,
    /// the models to suggest: those last used, the one its owner suggests, then those it listed
    pub suggestions: Vec<String>,
    /// whether it listed its models when asked; otherwise they're typed
    pub listed: bool,
}

impl Listed {
    /// What it's called (see [`label`]).
    pub fn label(&self) -> String {
        label(&self.account)
    }
}

/// What an account is called: its id, its API's host and the start of its key's hash.
pub fn label(account: &Account) -> String {
    account.id()
}

/// A peer's accounts, and the model it works with.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ai {
    #[serde(default)]
    pub accounts: Vec<Account>,
    /// what each account listed the last time it was asked
    #[serde(default)]
    pub models: BTreeMap<String, Vec<String>>,
    /// the models last used with each account, the last first
    #[serde(default)]
    pub recent: BTreeMap<String, Vec<String>>,
    /// the model it works with, if it picked one
    #[serde(default)]
    pub pick: Option<Pick>,
}

impl Ai {
    /// Its accounts, as the settings show them.
    pub fn pool(&self) -> Vec<Listed> {
        self.accounts
            .iter()
            .map(|a| self.listed(a.clone()))
            .collect()
    }

    fn listed(&self, account: Account) -> Listed {
        let listed = self.models.get(&account.id());
        let mut suggestions: Vec<String> = Vec::new();
        let recent = self.recent.get(&account.id()).into_iter().flatten();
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
            suggestions,
        }
    }

    /// Its account `id`.
    pub fn account(&self, id: &str) -> Option<&Account> {
        self.accounts.iter().find(|a| a.id() == id)
    }

    /// The account `id` with `model` as its model, to lend it.
    pub fn lent(&self, id: &str, model: &str) -> Result<Account, String> {
        let model = model.trim();
        if model.is_empty() {
            return Err("Which model?".into());
        }
        let mut account = self.account(id).ok_or("That account is gone.")?.clone();
        account.model = model.to_string();
        Ok(account)
    }

    /// What it works with, if it picked a model of an account it still has.
    pub fn provider(&self) -> Option<Provider> {
        let pick = self.pick.as_ref()?;
        Some(provider(self.account(&pick.account)?, &pick.model))
    }

    /// Works with `model` of the account `id`.
    pub fn choose(&mut self, id: &str, model: &str) -> Result<(), String> {
        let model = model.trim();
        if model.is_empty() {
            return Err("Which model?".into());
        }
        if self.account(id).is_none() {
            return Err("That account is gone.".into());
        }
        self.pick = Some(Pick {
            account: id.to_string(),
            model: model.to_string(),
        });
        self.used(id, model);
        Ok(())
    }

    /// Remembers `model` as the last used with the account `id`.
    pub fn used(&mut self, id: &str, model: &str) {
        let recent = self.recent.entry(id.to_string()).or_default();
        recent.retain(|m| m != model);
        recent.insert(0, model.to_string());
        recent.truncate(RECENT);
    }

    /// Adds `account`, or changes the one that was `was` (an empty key keeping the one it had),
    /// with the models it listed if it did. What's kept of the account by its id follows it to
    /// its new one. It works with `model` of it if it has no model yet. Returns its id.
    pub fn save(
        &mut self,
        was: &str,
        mut account: Account,
        models: Option<Vec<String>>,
        model: &str,
    ) -> String {
        if account.api_key.is_empty()
            && let Some(had) = self.account(was)
        {
            account.api_key = had.api_key.clone();
        }
        let id = account.id();
        let at = (self.accounts.iter()).position(|a| a.id() == was || a.id() == id);
        self.accounts.retain(|a| a.id() != was && a.id() != id);
        self.accounts.insert(at.unwrap_or(self.accounts.len()), account);
        if !was.is_empty() && was != id {
            for kept in [&mut self.models, &mut self.recent] {
                if let Some(had) = kept.remove(was) {
                    kept.entry(id.clone()).or_insert(had);
                }
            }
            if let Some(pick) = self.pick.as_mut().filter(|p| p.account == was) {
                pick.account = id.clone();
            }
        }
        if let Some(models) = models {
            self.models.insert(id.clone(), models);
        }
        let model = model.trim();
        if !model.is_empty() {
            if self.provider().is_none() {
                self.pick = Some(Pick {
                    account: id.clone(),
                    model: model.to_string(),
                });
            }
            self.used(&id, model);
        }
        id
    }

    /// Forgets its account `id`, and the model of it it works with.
    pub fn remove(&mut self, id: &str) {
        self.accounts.retain(|a| a.id() != id);
        self.models.remove(id);
        self.recent.remove(id);
        if self.pick.as_ref().is_some_and(|p| p.account == id) {
            self.pick = None;
        }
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Wire;

    fn account(url: &str, key: &str) -> Account {
        Account {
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
            "",
            account("https://api.ppq.ai/v1", "k1"),
            Some(vec!["m1".into()]),
            "m1",
        );
        let b = ai.save("", account("https://api.ppq.ai/v1", "k2"), None, "m2");
        assert_ne!(a, b);
        assert!(a.starts_with("api.ppq.ai#"));
        assert_eq!(ai.accounts.len(), 2);
        // the first one added is what it works with
        assert_eq!(ai.provider().unwrap().api_key, "k1");
        ai.choose(&b, "typed-model").unwrap();
        let chosen = ai.provider().unwrap();
        assert_eq!(
            (chosen.api_key.as_str(), chosen.model.as_str()),
            ("k2", "typed-model")
        );
        let pool = ai.pool();
        assert!(pool[0].listed && !pool[1].listed);
        assert_eq!(pool[1].suggestions, vec!["typed-model", "m2"]);
        assert_eq!(ai.lent(&a, "m9").unwrap().model, "m9");

        // an empty key keeps the one it had
        let same = ai.save(&a, account("https://api.ppq.ai/v1", ""), None, "");
        assert_eq!((same.as_str(), ai.accounts[0].api_key.as_str()), (a.as_str(), "k1"));
        // another key is another id, which what was kept by the old one follows
        let a = ai.save(&a, account("https://api.ppq.ai/v1", "k3"), None, "");
        assert_eq!(ai.accounts.len(), 2);
        assert_eq!(ai.pool()[0].label(), a);
        assert!(ai.pool()[0].listed);

        ai.remove(&b);
        assert!(ai.provider().is_none());
        assert!(ai.lent(&b, "m").is_err());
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
