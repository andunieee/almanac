//! What the user chose in the settings, kept in the data dir as `settings.json`.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

#[derive(Default)]
pub struct Settings {
    /// whether the gutter shows the time entries happened, or just the day
    pub show_time: bool,
    /// where they're kept, which tests go without
    path: Option<PathBuf>,
}

impl Settings {
    /// The settings kept under `dir`, or the defaults if there are none yet, or they can't be
    /// read.
    pub fn load(dir: &Path) -> Settings {
        let path = dir.join("settings.json");
        let saved: Value = std::fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Settings {
            show_time: saved["show_time"].as_bool().unwrap_or(false),
            path: Some(path),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let saved = json!({ "show_time": self.show_time });
        std::fs::write(path, serde_json::to_vec_pretty(&saved)?)?;
        Ok(())
    }
}
