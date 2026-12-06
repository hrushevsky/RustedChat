//! What the server holds in memory, and where each model sits (GPU or RAM).

use super::*;

/// Where a loaded model sits, and whether that is the slow case (partly or
/// fully on the CPU).
pub fn placement(l: &crate::providers::ollama::LoadedModel) -> (String, bool) {
    if l.size_bytes == 0 {
        return (String::new(), false);
    }
    if l.ram_bytes() == 0 {
        ("video memory (GPU)".into(), false)
    } else if l.vram_bytes == 0 {
        ("system RAM only (CPU, slow)".into(), true)
    } else {
        (
            format!(
                "{} GPU + {} RAM (partly CPU, slower)",
                format_bytes(l.vram_bytes),
                format_bytes(l.ram_bytes())
            ),
            true,
        )
    }
}

impl ModelsDialog {
    /// Models loaded into memory, what they cost and a way to free it.
    pub(super) fn memory_section(&mut self, ui: &mut egui::Ui, action: &mut ModelsAction) {
        let InfoState::Ready(info) = &self.info else {
            return;
        };
        let total: u64 = info.loaded.iter().map(|l| l.size_bytes).sum();
        ui.horizontal(|ui| {
            ui.label(RichText::new("In memory").strong());
            if !info.loaded.is_empty() {
                ui.weak(format!("{} in total", format_bytes(total)));
            }
        });
        if info.loaded.is_empty() {
            ui.weak("No model is loaded. One is loaded by the first message you send to it.");
        } else {
            egui::Grid::new("loaded_models")
                .num_columns(5)
                .spacing([16.0, 4.0])
                .striped(true)
                .show(ui, |ui| {
                    for h in ["Model", "Memory", "Where", "Context", ""] {
                        ui.label(RichText::new(h).weak());
                    }
                    ui.end_row();
                    for l in &info.loaded {
                        ui.label(&l.name);
                        ui.label(format_bytes(l.size_bytes));
                        let (place, slow) = placement(l);
                        if slow {
                            ui.colored_label(crate::ui::theme::WARN, place);
                        } else {
                            ui.label(place);
                        }
                        ui.label(
                            l.context_tokens
                                .map(|c| format!("{c} tokens"))
                                .unwrap_or_default(),
                        );
                        if self.unloading.as_deref() == Some(l.name.as_str()) {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label("Unloading...");
                            });
                        } else if ui
                            .add_enabled(
                                self.unloading.is_none(),
                                egui::Button::new("Unload").small(),
                            )
                            .on_hover_text(
                                "Free this model's memory now. It stays installed and is \
                                 loaded again (a few seconds) by the next message that uses it.",
                            )
                            .clicked()
                        {
                            self.unload_error = None;
                            *action = ModelsAction::Unload(l.name.clone());
                        }
                        ui.end_row();
                    }
                });
        }
        if let Some(error) = &self.unload_error {
            ui.colored_label(crate::ui::theme::ERROR, format!("Unload failed: {error}"));
        }
    }
}
