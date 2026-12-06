//! The Models window: what is installed and downloading new models (Ollama).

mod memory;
mod pull;
#[cfg(test)]
mod tests;

use std::time::{Duration, Instant};

use egui::RichText;
use tokio_util::sync::CancellationToken;

use crate::providers::ollama::{OllamaInfo, normalize_model_name};

pub use memory::placement;
pub use pull::{PullState, format_bytes};

/// Popular choices for coding on a local GPU; the library has many more.
pub const SUGGESTIONS: [&str; 5] = [
    "qwen2.5-coder:7b",
    "qwen2.5-coder:14b",
    "qwen3-coder:30b",
    "llama3.1:8b",
    "gemma3:12b",
];

pub enum InfoState {
    Loading,
    Ready(OllamaInfo),
    /// The server answers but is not Ollama.
    NotOllama,
    Failed(String),
}

/// What the user asked for; handled by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelsAction {
    None,
    Close,
    Refresh,
    Pull(String),
    CancelPull,
    /// Switch the chat to this (freshly downloaded) model.
    Use(String),
    /// Delete this installed model from the server's disk (already confirmed).
    Delete(String),
    /// Free the memory of this loaded model (it stays installed).
    Unload(String),
}

pub struct ModelsDialog {
    pub provider: usize,
    pub provider_name: String,
    pub info: InfoState,
    name: String,
    /// The model that finished downloading, offered for use.
    pub finished: Option<String>,
    pub error: Option<String>,
    /// The model whose "really delete?" question is showing.
    confirm_delete: Option<String>,
    /// The model being deleted right now (the request is in flight).
    pub deleting: Option<String>,
    /// The model that was just deleted.
    pub deleted: Option<String>,
    pub delete_error: Option<String>,
    /// The model being unloaded right now.
    pub unloading: Option<String>,
    pub unload_error: Option<String>,
}

impl ModelsDialog {
    pub fn new(provider: usize, provider_name: String) -> Self {
        Self {
            provider,
            provider_name,
            info: InfoState::Loading,
            name: String::new(),
            finished: None,
            error: None,
            confirm_delete: None,
            deleting: None,
            deleted: None,
            delete_error: None,
            unloading: None,
            unload_error: None,
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, pull: Option<&PullState>) -> ModelsAction {
        let mut action = ModelsAction::None;
        let mut open = true;
        egui::Window::new(format!("Models - {}", self.provider_name))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([640.0, 560.0])
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("models_body")
                    .auto_shrink([false, true])
                    .max_height(ui.available_height().max(200.0))
                    .show(ui, |ui| self.body(ui, pull, &mut action));
            });
        if !open {
            action = ModelsAction::Close;
        }
        action
    }

    fn body(&mut self, ui: &mut egui::Ui, pull: Option<&PullState>, action: &mut ModelsAction) {
        match &self.info {
            InfoState::Loading => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Asking the server...");
                });
                return;
            }
            InfoState::NotOllama => {
                ui.label(
                    "This provider is not Ollama, so models cannot be downloaded from here. \
                     Pick an Ollama provider in the top bar and open this window again.",
                );
                return;
            }
            InfoState::Failed(message) => {
                ui.colored_label(super::theme::ERROR, message);
                if ui.button("Try again").clicked() {
                    *action = ModelsAction::Refresh;
                }
                return;
            }
            InfoState::Ready(_) => {}
        }

        // ---- download ----
        ui.label(RichText::new("Download a model").strong());
        let busy = pull.is_some();
        ui.horizontal(|ui| {
            let edit = ui.add_enabled(
                !busy,
                egui::TextEdit::singleline(&mut self.name)
                    .desired_width(300.0)
                    .hint_text("e.g. qwen2.5-coder:14b"),
            );
            let wanted = normalize_model_name(&self.name);
            let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            let clicked = ui
                .add_enabled(!busy && wanted.is_some(), egui::Button::new("Download"))
                .clicked();
            if (clicked || enter)
                && !busy
                && let Some(name) = wanted
            {
                self.error = None;
                self.finished = None;
                *action = ModelsAction::Pull(name);
            }
        });
        if !self.name.trim().is_empty() && normalize_model_name(&self.name).is_none() {
            ui.colored_label(
                super::theme::WARN,
                "A model name has no spaces, e.g. llama3.1:8b",
            );
        }
        ui.horizontal_wrapped(|ui| {
            ui.weak("Examples:");
            for suggestion in SUGGESTIONS {
                if ui
                    .add_enabled(!busy, egui::Button::new(suggestion).small())
                    .clicked()
                {
                    self.name = suggestion.to_string();
                }
            }
        });
        ui.weak("Browse names at ollama.com/library. The size is shown while downloading; the download can be cancelled and resumed.");

        if let Some(p) = pull {
            ui.add_space(6.0);
            self.progress(ui, p, action);
        }
        if let Some(model) = self.finished.clone() {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.colored_label(super::theme::OK, format!("{model} is ready."));
                if ui.button("Use it now").clicked() {
                    *action = ModelsAction::Use(model);
                }
            });
        }
        if let Some(error) = &self.error {
            ui.add_space(6.0);
            ui.colored_label(super::theme::ERROR, format!("Download failed: {error}"));
            if error.contains("file does not exist") {
                ui.weak("That name is not in the Ollama library. Check the spelling and the tag after the colon.");
            } else if error.contains("no space left") {
                ui.weak("The disk is full. Free some space and download again; it resumes where it stopped.");
            }
        }

        // ---- in memory ----
        ui.add_space(10.0);
        ui.separator();
        self.memory_section(ui, action);

        // ---- installed ----
        ui.add_space(10.0);
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("Installed").strong());
            if ui.small_button("Refresh").clicked() {
                *action = ModelsAction::Refresh;
            }
        });
        let InfoState::Ready(info) = &self.info else {
            return;
        };
        if info.installed.is_empty() {
            ui.weak("Nothing is installed yet.");
        } else {
            egui::Grid::new("installed_models")
                .num_columns(6)
                .spacing([16.0, 4.0])
                .striped(true)
                .show(ui, |ui| {
                    for h in ["Model", "Parameters", "Quantization", "Size", "", ""] {
                        ui.label(RichText::new(h).weak());
                    }
                    ui.end_row();
                    for m in &info.installed {
                        ui.label(&m.name);
                        ui.label(&m.parameter_size);
                        ui.label(&m.quantization);
                        ui.label(format_bytes(m.size_bytes));
                        if info.loaded.iter().any(|l| l.name == m.name) {
                            ui.colored_label(super::theme::OK, "in memory");
                        } else {
                            ui.label("");
                        }
                        let busy_deleting = self.deleting.is_some();
                        if self.deleting.as_deref() == Some(m.name.as_str()) {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Deleting...");
                            });
                        } else if self.confirm_delete.as_deref() == Some(m.name.as_str()) {
                            ui.horizontal(|ui| {
                                ui.colored_label(super::theme::ERROR, "Delete from disk?");
                                if ui
                                    .add_enabled(!busy_deleting, egui::Button::new("Yes, delete"))
                                    .clicked()
                                {
                                    self.confirm_delete = None;
                                    self.deleted = None;
                                    self.delete_error = None;
                                    *action = ModelsAction::Delete(m.name.clone());
                                }
                                if ui.button("Keep").clicked() {
                                    self.confirm_delete = None;
                                }
                            });
                        } else if ui
                            .add_enabled(!busy_deleting, egui::Button::new("Delete").small())
                            .clicked()
                        {
                            self.confirm_delete = Some(m.name.clone());
                        }
                        ui.end_row();
                    }
                });
        }
        if let Some(name) = &self.deleted {
            ui.add_space(4.0);
            ui.colored_label(
                super::theme::OK,
                format!("{name} was deleted. Its disk space is free again."),
            );
        }
        if let Some(error) = &self.delete_error {
            ui.add_space(4.0);
            ui.colored_label(super::theme::ERROR, format!("Delete failed: {error}"));
        }
        ui.add_space(4.0);
        ui.weak(format!("Ollama {}", info.version));
    }
}
