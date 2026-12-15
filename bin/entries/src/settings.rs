//! What the user chose in the settings, kept in the data dir as `settings.json`.

use std::path::{Path, PathBuf};

use eframe::egui;
use serde_json::{Value, json};

/// Whether the app is light or dark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Appearance {
    /// whichever the desktop is
    #[default]
    System,
    Light,
    Dark,
}

impl Appearance {
    pub const ALL: [Appearance; 3] = [Appearance::System, Appearance::Light, Appearance::Dark];

    pub fn name(self) -> &'static str {
        match self {
            Appearance::System => "System",
            Appearance::Light => "Light",
            Appearance::Dark => "Dark",
        }
    }

    fn named(name: &str) -> Option<Appearance> {
        Appearance::ALL.into_iter().find(|a| a.name() == name)
    }
}

/// The looks there are to pick from, by name: how the app's controls are shaped.
pub const LOOKS: [&str; 4] = ["fastframe", "Signal", "shadcn", "Studio"];

pub fn look(name: &str) -> fastframe_ui::Look {
    match name {
        "Signal" => fastframe_ui::Look::signal(),
        "shadcn" => fastframe_ui::Look::shadcn(),
        "Studio" => fastframe_ui::Look::studio(),
        _ => fastframe_ui::Look::fastframe(),
    }
}

/// The themes there are to pick from: their colours, the built-in ones then the bundled ones.
pub fn themes() -> impl Iterator<Item = fastframe_ui::Theme> {
    fastframe_ui::Theme::built_in()
        .into_iter()
        .chain(fastframe_ui::presets::themes().iter().cloned())
}

pub struct Settings {
    /// whether entries happen at a time of day, which the gutter shows: without it they only
    /// have a day, and happen at its start in the order they're added
    pub show_time: bool,
    pub appearance: Appearance,
    /// one of [`LOOKS`]
    pub look: String,
    /// the name of one of [`themes`], or none for the look's own
    pub theme: Option<String>,
    /// where they're kept, which tests go without
    path: Option<PathBuf>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            show_time: false,
            appearance: Appearance::System,
            look: LOOKS[0].to_owned(),
            theme: None,
            path: None,
        }
    }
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
        let defaults = Settings::default();
        Settings {
            show_time: saved["show_time"].as_bool().unwrap_or(defaults.show_time),
            appearance: saved["appearance"]
                .as_str()
                .and_then(Appearance::named)
                .unwrap_or(defaults.appearance),
            look: saved["look"]
                .as_str()
                .filter(|name| LOOKS.contains(name))
                .map_or(defaults.look, str::to_owned),
            theme: saved["theme"].as_str().map(str::to_owned),
            path: Some(path),
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let saved = json!({
            "show_time": self.show_time,
            "appearance": self.appearance.name(),
            "look": self.look,
            "theme": self.theme,
        });
        std::fs::write(path, serde_json::to_vec_pretty(&saved)?)?;
        Ok(())
    }

    /// Gives `ctx` the look, theme and appearance chosen, for fastframe's controls and egui's
    /// own alike.
    pub fn apply(&self, ctx: &egui::Context) {
        let mut look = look(&self.look).egui_visuals(true);
        if let Some(theme) = self.theme.as_deref().and_then(fastframe_ui::Theme::named) {
            look = look.with_theme(theme);
        }
        fastframe_ui::set_look(ctx, look);
        ctx.set_theme(match self.appearance {
            Appearance::System => egui::ThemePreference::System,
            Appearance::Light => egui::ThemePreference::Light,
            Appearance::Dark => egui::ThemePreference::Dark,
        });
    }
}
