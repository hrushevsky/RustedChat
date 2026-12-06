//! Small per-user UI preferences (not part of the user-edited config file):
//! interface zoom and the last project folder. Stored as TOML in the platform
//! data directory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const MIN_ZOOM: f32 = 0.7;
pub const MAX_ZOOM: f32 = 2.0;
pub const ZOOM_STEP: f32 = 0.1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Interface scale; 1.0 = 100 %.
    pub zoom: f32,
    pub last_project: Option<String>,
    /// Whether chats work on a project folder (tools) or are plain conversations.
    pub use_project: bool,
    /// Whether the chat list panel on the left is shown.
    pub show_chats: bool,
    /// Light, dark or whatever the system uses.
    pub theme: Theme,
    /// Font file for the text (`None` = the built-in font).
    pub font: Option<String>,
    /// Font file for code and other monospace text (`None` = the built-in one).
    pub code_font: Option<String>,
    /// Widest the chat column may get, in points; `0` = as wide as the window.
    pub chat_width: u32,
    /// Code mode: the model first proposes a plan and changes nothing until approved.
    pub plan_first: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Dark,
    Light,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Dark, Theme::Light];

    pub fn label(self) -> &'static str {
        match self {
            Theme::System => "System",
            Theme::Dark => "Dark",
            Theme::Light => "Light",
        }
    }

    pub fn preference(self) -> egui::ThemePreference {
        match self {
            Theme::System => egui::ThemePreference::System,
            Theme::Dark => egui::ThemePreference::Dark,
            Theme::Light => egui::ThemePreference::Light,
        }
    }
}

pub const MIN_CHAT_WIDTH_SETTING: u32 = 480;
pub const MAX_CHAT_WIDTH_SETTING: u32 = 1800;

impl Default for Prefs {
    fn default() -> Self {
        Self {
            zoom: 1.0,
            last_project: None,
            use_project: true,
            show_chats: true,
            theme: Theme::System,
            font: None,
            code_font: None,
            chat_width: 0,
            plan_first: false,
        }
    }
}

/// Clamps a zoom factor to the supported range (NaN becomes 1.0).
pub fn clamp_zoom(zoom: f32) -> f32 {
    if zoom.is_finite() {
        zoom.clamp(MIN_ZOOM, MAX_ZOOM)
    } else {
        1.0
    }
}

impl Prefs {
    pub fn path() -> Option<PathBuf> {
        // Unit tests must never touch the user's real preferences.
        if cfg!(test) {
            return None;
        }
        Some(crate::paths::data_dir().join("prefs.toml"))
    }

    /// Loads the preferences; a missing or broken file gives the defaults.
    pub fn load() -> Self {
        Self::path()
            .map(|p| Self::load_from(&p))
            .unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Self {
        let mut prefs: Prefs = std::fs::read_to_string(path)
            .ok()
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();
        prefs.zoom = clamp_zoom(prefs.zoom);
        if prefs.chat_width != 0 {
            prefs.chat_width = prefs
                .chat_width
                .clamp(MIN_CHAT_WIDTH_SETTING, MAX_CHAT_WIDTH_SETTING);
        }
        prefs
    }

    pub fn save(&self) {
        if let Some(path) = Self::path() {
            let _ = self.save_to(&path);
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        std::fs::write(path, text)
    }

    /// Loads, modifies and saves in one step.
    pub fn update(change: impl FnOnce(&mut Prefs)) {
        let mut prefs = Self::load();
        change(&mut prefs);
        prefs.save();
    }

    /// The remembered project folder, if it still exists.
    pub fn project_dir(&self) -> Option<PathBuf> {
        let path = PathBuf::from(self.last_project.as_deref()?);
        path.is_dir().then_some(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_through_a_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("sub").join("prefs.toml");
        let prefs = Prefs {
            zoom: 1.4,
            last_project: Some("/tmp/x".into()),
            use_project: false,
            show_chats: false,
            theme: Theme::Light,
            font: Some("/usr/share/fonts/x.ttf".into()),
            code_font: Some("/usr/share/fonts/m.ttf".into()),
            chat_width: 900,
            plan_first: true,
        };
        prefs.save_to(&path).expect("save");
        assert_eq!(Prefs::load_from(&path), prefs);
    }

    #[test]
    fn an_old_file_gets_the_default_look_and_a_silly_width_is_clamped() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("prefs.toml");
        std::fs::write(&path, "zoom = 1.2\n").expect("write");
        let p = Prefs::load_from(&path);
        assert_eq!(
            (p.theme, p.font.clone(), p.chat_width),
            (Theme::System, None, 0)
        );
        std::fs::write(&path, "chat_width = 50\n").expect("write");
        assert_eq!(Prefs::load_from(&path).chat_width, MIN_CHAT_WIDTH_SETTING);
        std::fs::write(&path, "chat_width = 99999\ntheme = \"dark\"\n").expect("write");
        let p = Prefs::load_from(&path);
        assert_eq!(
            (p.chat_width, p.theme),
            (MAX_CHAT_WIDTH_SETTING, Theme::Dark)
        );
    }

    #[test]
    fn an_old_preferences_file_without_the_switch_keeps_project_chats_on() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("prefs.toml");
        std::fs::write(&path, "zoom = 1.2\nlast_project = \"/tmp/x\"\n").expect("write");
        assert!(Prefs::load_from(&path).use_project);
    }

    #[test]
    fn missing_or_broken_files_give_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            Prefs::load_from(&dir.path().join("none.toml")),
            Prefs::default()
        );
        let broken = dir.path().join("broken.toml");
        std::fs::write(&broken, "zoom = [not toml").expect("write");
        assert_eq!(Prefs::load_from(&broken), Prefs::default());
    }

    #[test]
    fn zoom_is_clamped_to_the_supported_range() {
        assert_eq!(clamp_zoom(0.1), MIN_ZOOM);
        assert_eq!(clamp_zoom(9.0), MAX_ZOOM);
        assert_eq!(clamp_zoom(f32::NAN), 1.0);
        assert_eq!(clamp_zoom(1.25), 1.25);
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("p.toml");
        std::fs::write(&path, "zoom = 50.0").expect("write");
        assert_eq!(Prefs::load_from(&path).zoom, MAX_ZOOM);
    }

    #[test]
    fn project_dir_requires_an_existing_directory() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ok = Prefs {
            last_project: Some(dir.path().display().to_string()),
            ..Prefs::default()
        };
        assert_eq!(ok.project_dir().as_deref(), Some(dir.path()));
        let gone = Prefs {
            last_project: Some("/definitely/not/here".into()),
            ..Prefs::default()
        };
        assert_eq!(gone.project_dir(), None);
    }
}
