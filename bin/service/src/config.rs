//! What the service is started with: environment variables prefixed with `ALMANAC_SERVICE_`
//! (`ALMANAC_SERVICE_PORT=8080`), and its prices with `ALMANAC_SERVICE_PRICE_`, each with a
//! default.

use crate::billing::Prices;
use almanac_serve::{
    llm::{Provider, Wire, preset, reqwest::Url},
    write::{fetch::Reach, programs},
};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Deserialize, Clone, Debug)]
pub struct Config {
    #[serde(default = "default_data_dir")]
    pub data_dir: PathBuf,
    #[serde(default = "default_host")]
    pub host: String,
    #[serde(default = "default_port")]
    pub port: u16,
    /// where it's reached from outside, for the links it shows
    #[serde(default)]
    pub public_url: Option<String>,
    /// what it goes by among peers; the host's name if it's not given
    #[serde(default = "default_name")]
    pub name: String,
    /// find peers on the local network, as the apps do
    #[serde(default)]
    pub mdns: bool,
    /// what state modules and views are compiled with: what `just wasm-sdk` builds
    #[serde(default = "default_sdk")]
    pub sdk: PathBuf,
    /// let anyone sign up, or only those it's given codes to (`invites`, comma-separated)
    #[serde(default = "default_true")]
    pub open_signup: bool,
    #[serde(default)]
    pub invites: String,
    /// let people sign in with Google too: an OAuth client of a Google Cloud project, whose
    /// redirect URI is `<public url>/app/auth/google/callback`
    #[serde(default)]
    pub google_client_id: Option<String>,
    #[serde(default)]
    pub google_client_secret: String,
    /// where Google is asked, which only tests change
    #[serde(default = "default_google_auth_url")]
    pub google_auth_url: String,
    #[serde(default = "default_google_token_url")]
    pub google_token_url: String,
    /// how often the fuel burned is counted, and the bytes kept measured, in seconds
    #[serde(default = "default_fuel_every")]
    pub meter_fuel_every: u64,
    #[serde(default = "default_storage_every")]
    pub meter_storage_every: u64,

    /// the model that writes state modules and views: a preset of `almanac_llm` (`anthropic`,
    /// `openai`…), or `custom` with a base URL and a wire (`openai` or `anthropic`)
    #[serde(default)]
    pub llm_provider: Option<String>,
    #[serde(default)]
    pub llm_base_url: Option<String>,
    #[serde(default)]
    pub llm_wire: Option<String>,
    #[serde(default)]
    pub llm_api_key: String,
    #[serde(default)]
    pub llm_model: String,
    /// the addresses the model may read on the web with GET besides the skill it writes with,
    /// comma-separated, each with what's under it (`https://docs.example.com/api/`)
    #[serde(default)]
    pub fetch_allow: String,

    /// let users' buckets be at any address, http ones and this machine's network too (a MinIO)
    #[serde(default)]
    pub buckets_anywhere: bool,
    /// the Android app, to be downloaded from its pages
    #[serde(default)]
    pub apk: Option<PathBuf>,

    /// what it charges: `ALMANAC_SERVICE_PRICE_<name>` (see [`Prices`])
    #[serde(skip, default)]
    pub prices: Prices,

    /// where it's backed up: `ALMANAC_SERVICE_BACKUP_<name>` (see [`almanac_backup::Config`])
    #[serde(skip, default)]
    pub backup: Option<almanac_backup::Config>,
}

fn default_data_dir() -> PathBuf {
    PathBuf::from("./data")
}

fn default_host() -> String {
    "127.0.0.1".into()
}

fn default_port() -> u16 {
    7400
}

fn default_name() -> String {
    almanac_common::default_name(&gethostname::gethostname().to_string_lossy(), "service")
}

fn default_sdk() -> PathBuf {
    PathBuf::from("target/wasm-sdk")
}

fn default_google_auth_url() -> String {
    "https://accounts.google.com/o/oauth2/v2/auth".into()
}

fn default_google_token_url() -> String {
    "https://oauth2.googleapis.com/token".into()
}

fn default_true() -> bool {
    true
}

fn default_fuel_every() -> u64 {
    15
}

fn default_storage_every() -> u64 {
    3600
}

impl Config {
    pub fn from_env() -> anyhow::Result<Config> {
        let mut config: Config = envy::prefixed("ALMANAC_SERVICE_").from_env()?;
        config.prices = envy::prefixed("ALMANAC_SERVICE_PRICE_").from_env()?;
        config.backup = almanac_backup::Config::from_env("ALMANAC_SERVICE_BACKUP_")?;
        Ok(config)
    }

    /// The provider models are asked from, if one is set up.
    pub fn provider(&self) -> Option<Provider> {
        let id = self.llm_provider.as_deref()?;
        let found = preset(id);
        let base_url = self
            .llm_base_url
            .clone()
            .or_else(|| found.map(|p| p.base_url.to_string()))?;
        let wire = self
            .llm_wire
            .as_deref()
            .and_then(Wire::parse)
            .or_else(|| found.map(|p| p.wire))?;
        Some(Provider {
            provider: id.to_string(),
            base_url,
            wire,
            api_key: self.llm_api_key.clone(),
            model: self.llm_model.clone(),
        })
    }

    pub fn public_url(&self) -> String {
        self.public_url
            .clone()
            .map(|u| u.trim_end_matches('/').to_string())
            .unwrap_or_else(|| format!("http://{}:{}", self.host, self.port))
    }

    /// Where the model may reach on the web: the skill it writes with, and [`Config::fetch_allow`].
    pub fn reach(&self) -> anyhow::Result<Reach> {
        let mut bases = vec![Url::parse(programs::SKILL)?];
        for given in self.fetch_allow.split(',').map(str::trim) {
            if !given.is_empty() {
                let url = Url::parse(given)
                    .map_err(|e| anyhow::anyhow!("ALMANAC_SERVICE_FETCH_ALLOW: {given}: {e}"))?;
                bases.push(url);
            }
        }
        Ok(Reach::Under(bases))
    }

    pub fn invites(&self) -> Vec<String> {
        self.invites
            .split(',')
            .map(str::trim)
            .filter(|i| !i.is_empty())
            .map(String::from)
            .collect()
    }
}
