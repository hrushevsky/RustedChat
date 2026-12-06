//! The message box: text field, Send, Attach, microphone, pickers, token note.

use super::*;

/// How many lines the message box shows before it starts to scroll.
const MAX_INPUT_ROWS: f32 = 8.0;
/// Vertical inner margin of the message box.
const INPUT_MARGIN: f32 = 2.0;

impl ChatApp {
    /// The quiet note by the message box: how many tokens what you typed costs.
    /// Amber and red when the context would get nearly full; text, colour, hover.
    fn draft_counter(&mut self) -> Option<(String, Color32, String)> {
        let tokens = match self.input.trim() {
            "" => return None,
            text => HeuristicEstimator.count(text),
        };
        let text = format!(
            "~{} token{}",
            group_digits(tokens),
            if tokens == 1 { "" } else { "s" }
        );
        let threshold = self.settings.compact_threshold;
        let quiet = theme::muted(self.egui_ctx.global_style().visuals.dark_mode);
        let (colour, hover) = match self.context_usage() {
            Some((usage, _)) => {
                let colour = match usage.level(threshold) {
                    Level::Normal => quiet,
                    Level::High => theme::WARN,
                    Level::Critical => theme::DANGER,
                };
                (
                    colour,
                    format!(
                        "Estimate for what you typed. With it the context is {:.0}% full.",
                        usage.fraction() * 100.0
                    ),
                )
            }
            None => (quiet, "Estimate for what you typed.".into()),
        };
        Some((text, colour, hover))
    }

    /// Provider and model pickers (locked once the chat has begun) and Refresh,
    /// in a row of their own under the message box, with the token note at the
    /// right edge when there is room.
    pub(super) fn pickers_row(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let mut refresh = false;
        let mut model_changed = false;
        let picking_allowed = !self.chat_started() && !self.compacting;
        let counter = self.draft_counter();
        let wide = ui.available_width() >= 560.0;
        // Room left for the model list after the other widgets of the row.
        let model_width =
            (ui.available_width() - 290.0 - if wide { 120.0 } else { 0.0 }).clamp(80.0, 300.0);
        let note = |ui: &mut egui::Ui, counter: &Option<(String, Color32, String)>| {
            if let Some((text, colour, hover)) = counter {
                ui.label(RichText::new(text).small().color(*colour))
                    .on_hover_text(hover);
            }
        };
        // The same line, invisible: keeps the height steady while nothing is typed.
        let blank = |ui: &mut egui::Ui| {
            ui.label(
                RichText::new("~0 tokens")
                    .small()
                    .color(Color32::TRANSPARENT),
            );
        };
        if wide {
            ui.horizontal(|ui| {
                self.pickers(
                    ui,
                    picking_allowed,
                    model_width,
                    &mut refresh,
                    &mut model_changed,
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    note(ui, &counter)
                });
            });
        } else {
            ui.horizontal(|ui| {
                self.pickers(
                    ui,
                    picking_allowed,
                    model_width,
                    &mut refresh,
                    &mut model_changed,
                );
            });
            // No room beside the pickers: the note gets a line of its own. The line is
            // there even while nothing is typed, so the box does not grow (and the chat
            // does not jump up) when you start typing.
            let height = ui
                .painter()
                .layout_no_wrap(
                    "~0 tokens".into(),
                    egui::TextStyle::Small.resolve(ui.style()),
                    Color32::WHITE,
                )
                .size()
                .y;
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), height),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if counter.is_some() {
                        note(ui, &counter);
                    } else {
                        blank(ui);
                    }
                },
            );
        }
        if refresh {
            self.start_provider(self.selected_provider, &ctx);
        }
        if model_changed {
            self.detect_context(self.selected_provider);
        }
    }

    pub(super) fn pickers(
        &mut self,
        ui: &mut egui::Ui,
        picking_allowed: bool,
        model_width: f32,
        refresh: &mut bool,
        model_changed: &mut bool,
    ) {
        ui.add_enabled_ui(picking_allowed, |ui| {
            ui.label("Provider:");
            let current = self
                .slots
                .get(self.selected_provider)
                .map(|s| s.config.name.clone())
                .unwrap_or_default();
            // Switching is free: the history does not depend on the provider.
            egui::ComboBox::from_id_salt("provider_combo")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    for (i, slot) in self.slots.iter().enumerate() {
                        ui.selectable_value(&mut self.selected_provider, i, &slot.config.name);
                    }
                });

            ui.label("Model:");
            if let Some(slot) = self.slots.get_mut(self.selected_provider) {
                let shown = slot.selected_model.clone().unwrap_or_else(|| "—".into());
                let model_before = slot.selected_model.clone();
                egui::ComboBox::from_id_salt("model_combo")
                    .selected_text(shown)
                    .width(model_width)
                    .show_ui(ui, |ui| {
                        for m in &slot.models {
                            ui.selectable_value(
                                &mut slot.selected_model,
                                Some(m.id.clone()),
                                &m.id,
                            );
                        }
                    });
                *model_changed = slot.selected_model != model_before;
            }
        })
        .response
        .on_disabled_hover_text(if self.compacting {
            "Wait for the compaction to finish"
        } else {
            "A chat keeps its model. Start a new chat (+ New chat) to use another one."
        });
        // Refresh stays available: a server may need to be started in any chat.
        if let Some(slot) = self.slots.get(self.selected_provider) {
            let managed = slot.config.autostart.is_some();
            if (slot.config.discover_models || managed)
                && slot.provider.is_ok()
                && !matches!(slot.backend, Some(BackendStatus::Starting))
            {
                let failed = matches!(slot.backend, Some(BackendStatus::Failed(_)));
                let label = if failed { "Retry start" } else { "Refresh" };
                let tint = failed.then_some(Color32::from_rgb(230, 130, 90));
                let hint = if managed {
                    "Start the server if it is down, then reload the model list"
                } else {
                    "Reload the model list"
                };
                if icons::icon_button(
                    ui,
                    egui::Id::unique("refresh_button"),
                    egui::vec2(30.0, ui.spacing().interact_size.y),
                    icons::Icon::Refresh,
                    label,
                    tint,
                    None,
                )
                .on_hover_text(format!("{label}: {}", hint.to_lowercase()))
                .clicked()
                {
                    *refresh = true;
                }
            }
        }
    }

    /// The files waiting to be sent, each with a way to take it back.
    /// While one of your messages is being edited: what Send will do, and Cancel.
    fn editing_banner(&mut self, ui: &mut egui::Ui) {
        if self.editing.is_none() {
            return;
        }
        let mut cancel = false;
        ui.horizontal(|ui| {
            let accent = theme::accent(ui.visuals().dark_mode);
            ui.label(
                RichText::new("Editing your message.")
                    .strong()
                    .color(accent),
            );
            ui.weak("Send replaces it and the replies after it.");
            cancel = ui
                .small_button("Cancel")
                .on_hover_text("Stop editing; the message box gets back what it held")
                .clicked();
        });
        if cancel {
            self.cancel_edit();
            self.focus_input = true;
        }
    }

    fn attachment_chips(&mut self, ui: &mut egui::Ui) {
        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        if hovering {
            ui.colored_label(
                theme::accent(ui.visuals().dark_mode),
                "Drop the files here to attach them to your message",
            );
        }
        if let Some(error) = &self.attach_error {
            ui.colored_label(theme::WARN, error);
        }
        if self.attachments.is_empty() {
            return;
        }
        let mut remove = None;
        ui.horizontal_wrapped(|ui| {
            ui.weak("Attached:");
            for (i, file) in self.attachments.iter().enumerate() {
                ui.label(format!("{} ({} lines)", file.name, file.lines()));
                if ui
                    .small_button("x")
                    .on_hover_text("Remove this file")
                    .clicked()
                {
                    remove = Some(i);
                }
                ui.add_space(6.0);
            }
        });
        if let Some(i) = remove {
            self.attachments.remove(i);
            self.attach_error = None;
        }
        let (tokens, cut) = self.attachment_cost();
        let note = if cut {
            format!("about {tokens} tokens; the files are cut to fit this model's window")
        } else {
            format!("about {tokens} tokens of context")
        };
        let color = if cut {
            theme::WARN
        } else {
            theme::muted(ui.visuals().dark_mode)
        };
        ui.label(RichText::new(note).small().color(color));
    }

    /// Slash commands for this frame: the commands that match what is typed (only
    /// while the box has focus) and the name just completed with Tab or Enter.
    /// Arrows pick, Tab or Enter completes, Esc hides the list.
    fn slash_state(
        &mut self,
        ctx: &egui::Context,
        id: egui::Id,
        focused: bool,
    ) -> (Vec<(String, String)>, Option<String>) {
        let hints: Vec<(String, String)> =
            if focused && self.slash_dismissed.as_deref() != Some(self.input.as_str()) {
                commands::suggestions(&self.commands, &self.input)
                    .into_iter()
                    .take(8)
                    .map(|c| {
                        let first: String = c
                            .prompt
                            .lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(60)
                            .collect();
                        (c.name.clone(), first)
                    })
                    .collect()
            } else {
                Vec::new()
            };
        let mut complete: Option<String> = None;
        if hints.is_empty() {
            self.slash_sel = 0;
            return (hints, complete);
        }
        self.slash_sel = self.slash_sel.min(hints.len() - 1);
        let typed = self.input.trim().to_lowercase();
        let (down, up, tab, esc, enter) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::ArrowDown),
                i.consume_key(Modifiers::NONE, Key::ArrowUp),
                i.consume_key(Modifiers::NONE, Key::Tab),
                i.consume_key(Modifiers::NONE, Key::Escape),
                // Enter completes a name that is still partial; a finished one is sent.
                hints.iter().all(|(n, _)| format!("/{n}") != typed)
                    && i.consume_key(Modifiers::NONE, Key::Enter),
            )
        });
        if down {
            self.slash_sel = (self.slash_sel + 1) % hints.len();
        }
        if up {
            self.slash_sel = (self.slash_sel + hints.len() - 1) % hints.len();
        }
        if esc {
            self.slash_dismissed = Some(self.input.clone());
        }
        if tab || enter {
            complete = Some(hints[self.slash_sel].0.clone());
        }
        if let Some(name) = &complete {
            self.input = format!("/{name} ");
            // The cursor goes to the end, ready for the arguments.
            let mut state = egui::TextEdit::load_state(ctx, id).unwrap_or_default();
            let end = egui::text::CCursor::new(self.input.chars().count());
            state
                .cursor
                .set_char_range(Some(egui::text::CCursorRange::one(end)));
            state.store(ctx, id);
        }
        (hints, complete)
    }

    /// The whole bottom panel: the message box with its buttons, then the pickers.
    pub(super) fn input_panel(&mut self, ui: &mut egui::Ui) {
        let id = egui::Id::unique(INPUT_ID);
        let busy = self.turn.is_some() || self.link_fetch.is_some();
        let ctx = ui.ctx().clone();
        let focused = ctx.memory(|m| m.has_focus(id));
        let (hints, complete) = self.slash_state(&ctx, id, focused);
        // Enter sends, Shift+Enter inserts a newline. The key is consumed before the
        // TextEdit sees it so no stray newline is inserted.
        let enter_to_send = focused
            && complete.is_none()
            && ctx.input_mut(|i| !i.modifiers.shift && i.consume_key(Modifiers::NONE, Key::Enter));

        ui.add_space(4.0);
        if self.planning() {
            ui.weak("Plan first: the model will only look at the project and propose a plan.");
        }
        self.editing_banner(ui);
        self.attachment_chips(ui);
        ui.horizontal(|ui| {
            let button_w = 70.0;
            let width = ui.available_width() - button_w - 12.0;
            // The box grows with the text up to MAX_INPUT_ROWS lines; after that it
            // scrolls inside, so a long message does not push the chat away.
            let row = ui.text_style_height(&egui::TextStyle::Body);
            let max_height = row * MAX_INPUT_ROWS + 2.0 * INPUT_MARGIN + 2.0;
            let scroll = egui::ScrollArea::vertical()
                .id_salt("message_box")
                .max_height(max_height)
                // In a row the area would only get the row's height; this lets it grow
                // to the cap (it still shrinks to fit a short text).
                .min_scrolled_height(max_height)
                .show(ui, |ui| {
                    let scroll_bar = ui.spacing().scroll.allocated_width();
                    // Top-down: the row's centred layout would stretch the content
                    // to the full height and stop the area from shrinking.
                    ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                        ui.add(
                            egui::TextEdit::multiline(&mut self.input)
                                .id(id)
                                .desired_rows(3)
                                .margin(egui::vec2(4.0, INPUT_MARGIN))
                                .desired_width(width - scroll_bar)
                                .hint_text("Message — Enter to send, Shift+Enter for a new line"),
                        )
                    })
                    .inner
                });
            let response = scroll.inner;
            if self.focus_input && self.pending_approval.is_none() {
                response.request_focus();
                self.focus_input = false;
            }
            if !hints.is_empty() && complete.is_none() {
                let picked = slash_popup(ui.ctx(), scroll.inner_rect, &hints, self.slash_sel);
                if let Some(name) = picked {
                    self.input = format!("/{name} ");
                    self.focus_input = true;
                }
            }
            ui.vertical(|ui| self.send_column(ui, &ctx, busy, button_w));
        });
        if enter_to_send && !busy {
            self.send(&ctx);
            self.focus_input = true;
        }
        ui.add_space(2.0);
        self.pickers_row(ui);
        ui.add_space(4.0);
    }

    /// Send (or Stop) with the Attach and microphone icons in a row under it.
    fn send_column(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, busy: bool, width: f32) {
        if busy {
            if ui
                .add_sized([width, 28.0], egui::Button::new("Stop"))
                .clicked()
            {
                self.stop();
            }
        } else if ui
            .add_sized(
                [width, 28.0],
                egui::Button::new(RichText::new("Send").strong().color(Color32::WHITE))
                    .fill(theme::accent(ui.visuals().dark_mode)),
            )
            .clicked()
        {
            self.send(ctx);
            self.focus_input = true;
        }
        let (attach_clicked, mic_clicked) = self.attach_and_mic(ui, width);
        if attach_clicked {
            self.pick_files(ctx);
        }
        if mic_clicked {
            self.toggle_voice(ctx);
        }
        if let VoiceState::Recording(rec) = &self.voice {
            if rec.elapsed() >= voice::MAX_RECORDING {
                self.toggle_voice(ctx);
            } else {
                // Keeps the timer on the button moving.
                ctx.request_repaint_after(std::time::Duration::from_millis(500));
            }
        }
    }

    /// The two small icon buttons sharing one row of `width`; returns which was clicked.
    fn attach_and_mic(&self, ui: &mut egui::Ui, width: f32) -> (bool, bool) {
        let gap = ui.spacing().item_spacing.x;
        let size = egui::vec2((width - gap) / 2.0, 24.0);
        let (mut attach, mut mic) = (false, false);
        ui.horizontal(|ui| {
            attach = icons::icon_button(
                ui,
                egui::Id::unique(ATTACH_BUTTON),
                size,
                icons::Icon::Paperclip,
                "Attach files",
                None,
                None,
            )
            .on_hover_text("Attach text files (or drop them on the window)")
            .clicked();
            let recording = self.recording_time();
            let (icon, name, tint, fill) = if recording.is_some() {
                (
                    icons::Icon::Stop,
                    "Stop recording",
                    Some(Color32::WHITE),
                    Some(icons::RECORDING_FILL),
                )
            } else {
                (
                    icons::Icon::Microphone,
                    "Dictate",
                    Some(icons::MIC_TINT),
                    None,
                )
            };
            let busy_transcribing = matches!(self.voice, VoiceState::Transcribing);
            ui.add_enabled_ui(!busy_transcribing, |ui| {
                mic = icons::icon_button(
                    ui,
                    egui::Id::unique(MIC_BUTTON),
                    size,
                    icon,
                    name,
                    tint,
                    fill,
                )
                .on_hover_text(self.mic_hint(recording.as_deref()))
                .clicked();
            });
        });
        (attach, mic)
    }

    /// The tooltip of the microphone button for the current voice state.
    fn mic_hint(&self, recording: Option<&str>) -> String {
        match &self.voice {
            VoiceState::Idle => match Backend::from_config(&self.voice_config()) {
                Ok(b) => format!(
                    "Dictate: click, speak, click again (speech-to-text: {})",
                    b.describe()
                ),
                Err(_) => {
                    "Dictate by voice (needs a speech-to-text setup: click for details)".into()
                }
            },
            VoiceState::Recording(_) => format!(
                "Recording {} (it takes a moment to start). Click to stop and write it down.",
                recording.unwrap_or("0:00")
            ),
            VoiceState::Transcribing => "Turning the recording into text...".into(),
        }
    }
}

/// The list of matching slash commands, floating just above the message box.
/// Returns the name of the command that was clicked.
fn slash_popup(
    ctx: &egui::Context,
    edit_rect: egui::Rect,
    hints: &[(String, String)],
    selected: usize,
) -> Option<String> {
    let mut clicked = None;
    egui::Area::new(egui::Id::unique("slash_popup"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::LEFT_BOTTOM)
        .fixed_pos(edit_rect.left_top() - egui::vec2(0.0, 4.0))
        .show(ctx, |ui| {
            egui::Frame::popup(ui.style()).show(ui, |ui| {
                ui.set_min_width(edit_rect.width().min(480.0));
                for (i, (name, first)) in hints.iter().enumerate() {
                    let label = format!("/{name}   {first}");
                    if ui
                        .add(egui::Button::selectable(i == selected, label).truncate())
                        .clicked()
                    {
                        clicked = Some(name.clone());
                    }
                }
                ui.weak("Up/Down to choose, Tab or Enter to complete, Esc to close");
            });
        });
    clicked
}
