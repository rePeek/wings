//! Wings' own settings: what belongs to the window rather than to the agent.
//!
//! Goose keeps providers, models, credentials and session history. This file
//! holds appearance only, and lives in the platform's data directory so a
//! development build and an installed one can keep separate state.

use crate::general::theme;
use gpui_kit::component::ThemeMode;
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const FILE: &str = "config.json";

/// What the window itself remembers between runs.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
struct Settings {
    appearance: Appearance,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default)]
struct Appearance {
    /// `None` follows the system appearance.
    dark: Option<bool>,
    /// `None` keeps the starting typography.
    font_size: Option<f32>,
}

pub(crate) struct Config {
    path: PathBuf,
    settings: Settings,
}

impl Config {
    /// Reads the saved settings, or starts from the defaults when there are none.
    pub(crate) fn load() -> Self {
        Self::with_path(path())
    }

    pub(crate) fn with_path(path: PathBuf) -> Self {
        let settings = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        Self { path, settings }
    }

    /// Applies what was saved. Called once the window exists, because changing
    /// the appearance needs one.
    pub(crate) fn apply(&self, window: &mut Window, cx: &mut App) {
        if let Some(size) = self.settings.appearance.font_size {
            theme::set_font_size(px(size), cx);
        }
        if let Some(dark) = self.settings.appearance.dark {
            let mode = if dark {
                ThemeMode::Dark
            } else {
                ThemeMode::Light
            };
            theme::set_mode(mode, window, cx);
        }
    }

    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "only tests read the stored value back")
    )]
    pub(crate) fn dark(&self) -> Option<bool> {
        self.settings.appearance.dark
    }

    pub(crate) fn set_dark(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.appearance.dark = Some(dark);
        let mode = if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        };
        theme::set_mode(mode, window, cx);
        self.save(cx);
    }

    pub(crate) fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        self.settings.appearance.font_size = Some(size);
        theme::set_font_size(px(size), cx);
        self.save(cx);
    }

    fn save(&self, cx: &mut Context<Self>) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(text) = serde_json::to_string_pretty(&self.settings) {
            // A failed write must not stop the window from working.
            let _ = std::fs::write(&self.path, text);
        }
        cx.notify();
    }
}

fn path() -> PathBuf {
    data_dir().join(FILE)
}

/// `WINGS_DATA_DIR` wins, so a development build can run beside an installed one.
pub(crate) fn data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("WINGS_DATA_DIR") {
        return PathBuf::from(dir);
    }
    if cfg!(target_os = "macos") {
        home().join("Library/Application Support/wings")
    } else if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home().join("AppData/Roaming"))
            .join("wings")
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share"))
            })
            .unwrap_or_else(|| PathBuf::from("."))
            .join("wings")
    }
}

fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Where Goose keeps its state.
///
/// Wings used to write beside the project, which is convenient while developing
/// and wrong for an installed build. The new location is used unless the old one
/// already exists, so a configured checkout keeps working.
pub(crate) fn goose_root(legacy: Option<PathBuf>, data: PathBuf) -> PathBuf {
    match legacy {
        Some(legacy) if legacy.exists() => legacy,
        _ => data,
    }
}

#[cfg(test)]
mod tests {
    use super::{Appearance, Config, Settings, goose_root};
    use std::path::PathBuf;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("wings-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("config.json")
    }

    #[test]
    fn missing_and_unreadable_files_fall_back_to_defaults() {
        assert_eq!(Config::with_path(temp("missing")).dark(), None);

        let path = temp("broken");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "{ not json").unwrap();
        assert_eq!(Config::with_path(path).dark(), None);
    }

    #[test]
    fn saved_settings_come_back() {
        let path = temp("roundtrip");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let settings = Settings {
            appearance: Appearance {
                dark: Some(true),
                font_size: Some(18.0),
            },
        };
        std::fs::write(&path, serde_json::to_string(&settings).unwrap()).unwrap();

        let config = Config::with_path(path);
        assert_eq!(config.dark(), Some(true));
    }

    #[test]
    fn goose_keeps_an_existing_project_directory_but_moves_new_ones() {
        let data = PathBuf::from("/data/goose");
        assert_eq!(goose_root(None, data.clone()), data);
        assert_eq!(
            goose_root(Some(PathBuf::from("/nowhere/.wings/goose")), data.clone()),
            data
        );

        let existing = std::env::temp_dir().join(format!("wings-goose-{}", std::process::id()));
        std::fs::create_dir_all(&existing).unwrap();
        assert_eq!(goose_root(Some(existing.clone()), data), existing);
    }
}
