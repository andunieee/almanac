//! Accounts with providers of models, as a peer keeps them or a ledger's leader lends them to its
//! members, for inference and speech (see `almanac_llm` for using them).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Wire {
    /// `POST <base>/chat/completions`, `GET <base>/models`, a bearer key
    OpenAi,
    /// `POST <base>/messages`, `GET <base>/models`, an `x-api-key`
    Anthropic,
}

impl Wire {
    pub fn parse(s: &str) -> Option<Wire> {
        match s {
            "openai" => Some(Wire::OpenAi),
            "anthropic" => Some(Wire::Anthropic),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Wire::OpenAi => "openai",
            Wire::Anthropic => "anthropic",
        }
    }
}

/// A key to a provider of models. There may be many of one provider (two accounts with one, say),
/// told apart by their keys (see [`Account::id`]).
///
/// A ledger's config signs these as they are encoded, so a field added here changes what every
/// config lending one signs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// the preset it was made from
    pub preset: String,
    pub base_url: String,
    pub wire: Wire,
    pub api_key: String,
    /// a model to use with it, if its owner suggests one
    pub model: String,
}

impl Account {
    /// What it's known by: its API's host, and the start of its key's hash, if it has a key.
    pub fn id(&self) -> String {
        let url = self.base_url.trim();
        let host = url.split_once("://").map_or(url, |(_, rest)| rest);
        let host = host.split('/').next().unwrap_or_default();
        match self.api_key.as_str() {
            "" => host.to_string(),
            key => format!("{host}#{}", &blake3::hash(key.as_bytes()).to_hex()[..6]),
        }
    }
}
