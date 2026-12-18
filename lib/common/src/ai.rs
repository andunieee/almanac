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
/// told apart by their ids.
///
/// A ledger's config signs these as they are encoded, so a field added here changes what every
/// config lending one signs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    /// made up when it's added, and kept: what picks of it name
    pub id: String,
    /// what its owner calls it, if anything
    pub name: String,
    /// the preset it was made from
    pub preset: String,
    pub base_url: String,
    pub wire: Wire,
    pub api_key: String,
    /// a model to use with it, if its owner suggests one
    pub model: String,
}
