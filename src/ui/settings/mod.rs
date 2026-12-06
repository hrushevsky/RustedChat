//! The Settings window: edits the whole config (general options, providers,
//! autostart commands, per-model overrides) without touching the TOML file.

mod general;
mod providers;
#[cfg(test)]
mod tests;

use std::collections::HashMap;

use egui::{Color32, RichText};

use crate::config::{AutostartConfig, Config};

pub use providers::candidate_servers;
use providers::{ProviderEdit, parse_env};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    General,
    Providers,
}

/// What the user asked for; handled by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Save,
    Cancel,
    /// Look for running local servers.
    DetectServers,
}

/// A running local server found by the probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub label: String,
    pub base_url: String,
}

enum Detect {
    Idle,
    Running,
    Found(Vec<Found>),
}

pub struct SettingsDialog {
    draft: Config,
    edits: Vec<ProviderEdit>,
    system_prompt: String,
    tab: Tab,
    selected: usize,
    pub error: Option<String>,
    detect: Detect,
    /// Models each provider reported, offered when adding an override.
    discovered: HashMap<String, Vec<String>>,
    open: bool,
}

impl SettingsDialog {
    pub fn new(config: &Config, discovered: HashMap<String, Vec<String>>) -> Self {
        Self {
            draft: config.clone(),
            edits: config.providers.iter().map(ProviderEdit::from).collect(),
            system_prompt: config.settings.system_prompt.clone().unwrap_or_default(),
            tab: Tab::General,
            selected: 0,
            error: None,
            detect: Detect::Idle,
            discovered,
            open: true,
        }
    }

    pub fn set_found(&mut self, found: Vec<Found>) {
        self.detect = Detect::Found(found);
    }

    /// Applies the text buffers to the draft and validates the result.
    pub fn build_config(&self) -> Result<Config, String> {
        let mut config = self.draft.clone();
        config.settings.system_prompt =
            Some(self.system_prompt.clone()).filter(|s| !s.trim().is_empty());
        for (provider, edit) in config.providers.iter_mut().zip(&self.edits) {
            provider.name = provider.name.trim().to_string();
            provider.base_url = provider.base_url.trim().to_string();
            provider.api_key_env =
                Some(edit.api_key_env.trim().to_string()).filter(|s| !s.is_empty());
            provider.models.retain(|m| !m.id.trim().is_empty());
            provider.autostart = if edit.autostart_on {
                Some(AutostartConfig {
                    command: edit.command.trim().to_string(),
                    args: edit
                        .args
                        .lines()
                        .map(|l| l.trim_end_matches('\r').to_string())
                        .filter(|l| !l.trim().is_empty())
                        .collect(),
                    env: parse_env(&edit.env)
                        .map_err(|e| format!("provider '{}': {e}", provider.name))?,
                    ready_timeout_secs: edit.ready_timeout_secs.max(1),
                })
            } else {
                None
            };
        }
        config.validate()?;
        Ok(config)
    }

    /// Draws the window. Returns what the user asked for this frame.
    pub fn show(&mut self, ctx: &egui::Context) -> Action {
        let mut action = Action::None;
        let mut open = self.open;
        egui::Window::new("Settings")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([820.0, 600.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.tab, Tab::General, "General");
                    ui.selectable_value(&mut self.tab, Tab::Providers, "Providers and models");
                });
                ui.separator();
                let footer = 46.0;
                egui::ScrollArea::vertical()
                    .id_salt("settings_body")
                    .max_height((ui.available_height() - footer).max(160.0))
                    .auto_shrink([false, false])
                    .show(ui, |ui| match self.tab {
                        Tab::General => self.general_tab(ui),
                        Tab::Providers => {
                            if self.providers_tab(ui) {
                                action = Action::DetectServers;
                            }
                        }
                    });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add(
                            egui::Button::new(RichText::new("Save").strong())
                                .fill(Color32::from_rgb(40, 120, 70)),
                        )
                        .on_hover_text("Write the config file and apply the changes now")
                        .clicked()
                    {
                        action = Action::Save;
                    }
                    if ui.button("Cancel").clicked() {
                        action = Action::Cancel;
                    }
                    if let Some(err) = &self.error {
                        ui.colored_label(super::theme::ERROR, err);
                    }
                });
            });
        if !open {
            action = Action::Cancel;
        }
        action
    }
}
