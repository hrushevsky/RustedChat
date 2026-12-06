//! Top of the window: the bar with its buttons, the info chips and the context bar.

use super::*;

impl ChatApp {
    pub(super) fn context_bar(&mut self, ui: &mut egui::Ui) {
        let Some((usage, exact)) = self.context_usage() else {
            // Without a model the row stays empty but keeps its height.
            ui.horizontal(|ui| {
                ui.set_invisible();
                ui.add(egui::Button::new("Compact"));
            });
            return;
        };
        let color = theme::level_colour(usage.level(self.settings.compact_threshold));
        let approx = if exact { "" } else { "~" };
        let text = format!(
            "Context {approx}{} / {} tokens ({:.0}%), {approx}{} left",
            group_digits(usage.used),
            group_digits(usage.limit),
            usage.fraction() * 100.0,
            group_digits(usage.remaining()),
        );
        let hover = format!(
            "{}\nThe window size comes from the model settings (context_tokens in the config).\n\
             Turns amber at {:.0}% and red at 90%. When it is nearly full, start a new chat.",
            if exact {
                "Exact: token count reported by the server."
            } else {
                "Estimate from the text (the server's count is used once a reply finishes)."
            },
            self.settings.compact_threshold * 100.0
        );
        let ctx = ui.ctx().clone();
        let dark = ui.visuals().dark_mode;
        let level = usage.level(self.settings.compact_threshold);
        let text_colour = if level == Level::Normal {
            theme::muted(dark)
        } else {
            color
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new(text).small().color(text_colour))
                .on_hover_text(&hover);
            // A thin rounded track; the fill is the share of the window in use.
            let width = (ui.available_width() - 90.0).clamp(60.0, 620.0);
            let (rect, response) =
                ui.allocate_exact_size(egui::vec2(width, 6.0), egui::Sense::hover());
            let radius = egui::CornerRadius::same(3);
            ui.painter().rect_filled(rect, radius, theme::raised(dark));
            let mut fill = rect;
            fill.set_width((rect.width() * usage.fraction().min(1.0)).max(6.0));
            ui.painter().rect_filled(fill, radius, color);
            response.on_hover_text(hover);
            let can_compact = self.turn.is_none() && !self.compacting;
            if ui
                .add_enabled(can_compact, egui::Button::new("Compact"))
                .on_hover_text(
                    "Summarize the older messages so the model has room again. \
                     The chat on screen stays complete.",
                )
                .clicked()
            {
                self.start_compaction(&ctx);
            }
            if self.compacting {
                ui.spinner();
                ui.weak("Summarizing...");
            }
        });
    }

    /// Two rows with fixed roles, so buttons never move when the notes change:
    /// 1. what you click (chat list, Settings, Models, A-, A+);
    /// 2. what is only information (window size, server state, download progress).
    ///
    /// The provider and model pickers live under the message box.
    pub(super) fn top_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            self.chats_button(ui);
            // The right-hand group is laid out from the right edge, so it stays put.
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                self.action_buttons(ui, &ctx);
            });
        });

        // ---- information row ----
        // It keeps the height of a chip even when it holds nothing, so the panels
        // below do not jump when the first note appears.
        ui.horizontal_wrapped(|ui| {
            ui.allocate_exact_size(
                egui::vec2(0.0, theme::chip_height(ui)),
                egui::Sense::hover(),
            );
            // The spacer must not push the first chip to the right.
            ui.add_space(-ui.spacing().item_spacing.x);
            if let Some(slot) = self.slots.get(self.selected_provider) {
                if let Some(m) = slot.model() {
                    theme::chip(
                        ui,
                        format!(
                            "Window: {} tokens{}",
                            m.context_tokens,
                            if m.supports_native_tools {
                                ""
                            } else {
                                " - no native tools (text mode)"
                            }
                        ),
                        None,
                    );
                    if let Some(loaded) = &slot.memory {
                        let (text, warn) = memory_note(loaded);
                        let color = warn.then_some(theme::WARN);
                        theme::chip(ui, text, color)
                            .on_hover_text("Open Models to see details or unload a model");
                    }
                    if let Some((note, warn)) = slot.context_note(&m.id) {
                        let color = warn.then_some(theme::WARN);
                        theme::chip(ui, note, color);
                    }
                }
                match (&slot.provider, &slot.backend, &slot.discovery) {
                    (Err(e), _, _) => {
                        ui.colored_label(theme::ERROR, e);
                    }
                    (_, Some(BackendStatus::Starting), _) => {
                        ui.spinner();
                        ui.label(format!("Starting {}…", slot.config.name));
                    }
                    (_, Some(BackendStatus::Failed(e)), _) => {
                        ui.colored_label(theme::ERROR, "Server failed to start (hover)")
                            .on_hover_text(e);
                    }
                    (_, _, Discovery::Loading) => {
                        ui.spinner();
                    }
                    (_, _, Discovery::Failed(e)) => {
                        ui.colored_label(theme::WARN, "Model discovery failed (hover)")
                            .on_hover_text(e);
                    }
                    _ => {}
                }
            }
            if let Some(p) = &self.pull {
                let text = match p.fraction() {
                    Some(f) => format!("Downloading {} {:.0}%", p.name, f * 100.0),
                    None => format!("Downloading {}...", p.name),
                };
                if ui
                    .add(
                        egui::ProgressBar::new(p.fraction().unwrap_or(0.0))
                            .text(text)
                            .desired_width(200.0)
                            .animate(p.fraction().is_none()),
                    )
                    .on_hover_text("Click to open the Models window")
                    .clicked()
                {
                    self.open_models();
                }
            }
        });
    }

    fn chats_button(&mut self, ui: &mut egui::Ui) {
        let label = if self.show_chats {
            "Hide chats"
        } else {
            "Show chats"
        };
        if ui
            .button(label)
            .on_hover_text("Show or hide the chat list (Ctrl+B)")
            .clicked()
        {
            self.set_show_chats(!self.show_chats);
        }
    }

    /// Settings, Models and the interface size; meant for a right-to-left layout.
    fn action_buttons(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let zoom = ctx.zoom_factor();
        if ui
            .add_enabled(zoom < prefs::MAX_ZOOM - 0.01, egui::Button::new("A+"))
            .on_hover_text("Larger interface (Ctrl++)")
            .clicked()
        {
            self.set_zoom(ctx, zoom + prefs::ZOOM_STEP);
        }
        if ui
            .add_enabled(zoom > prefs::MIN_ZOOM + 0.01, egui::Button::new("A-"))
            .on_hover_text("Smaller interface (Ctrl+-)")
            .clicked()
        {
            self.set_zoom(ctx, zoom - prefs::ZOOM_STEP);
        }
        ui.separator();
        let size = egui::vec2(30.0, ui.spacing().interact_size.y);
        if icons::icon_button(
            ui,
            egui::Id::unique("models_button"),
            size,
            icons::Icon::Layers,
            "Models",
            None,
            None,
        )
        .on_hover_text("Models: installed ones and downloading new ones")
        .clicked()
        {
            self.open_models();
        }
        if icons::icon_button(
            ui,
            egui::Id::unique("settings_button"),
            size,
            icons::Icon::Gear,
            "Settings",
            None,
            None,
        )
        .on_hover_text("Settings: providers, models, context and agent options")
        .clicked()
        {
            self.open_settings();
        }
    }
}

/// A framed message. `fill` tints the background (used for the user's own
/// messages so they stand apart from the assistant's).
/// The memory line of the top bar and whether it should be highlighted
/// (a model that partly or fully runs on the CPU is slow).
pub(super) fn memory_note(loaded: &[LoadedModel]) -> (String, bool) {
    if loaded.is_empty() {
        return ("Memory: no model loaded".into(), false);
    }
    let mut parts = Vec::new();
    let mut slow = false;
    for l in loaded {
        slow |= models::placement(l).1;
        let short = if l.ram_bytes() == 0 {
            "video memory".to_string()
        } else if l.vram_bytes == 0 {
            "system RAM only, slow".to_string()
        } else {
            format!(
                "{} video + {} RAM, slower",
                models::format_bytes(l.vram_bytes),
                models::format_bytes(l.ram_bytes())
            )
        };
        parts.push(format!(
            "{} {} in {short}",
            l.name,
            models::format_bytes(l.size_bytes)
        ));
    }
    (format!("Memory: {}", parts.join("; ")), slow)
}
