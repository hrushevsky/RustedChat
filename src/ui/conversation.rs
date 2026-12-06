//! The conversation itself: messages, tool calls, approvals, the empty-chat welcome.

use super::*;
use edit::{RowActions, RowClick, split_undo_notes};

impl ChatApp {
    pub(super) fn chat_view(&mut self, ui: &mut egui::Ui) {
        let mut clicks = ChatClicks::default();
        if self.turn.is_some() && self.pending_approval.is_none() {
            // Keeps the waiting timer and the live speed moving.
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(250));
        }
        // Text is laid out to the width of the panel (so it wraps), but never
        // narrower than MIN_CHAT_WIDTH; what still does not fit (a long URL, say)
        // is reached with the horizontal scroll bar.
        let panel_width = ui.available_width();
        let limit = self.chat_width;
        let scroll = egui::ScrollArea::both()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .show(ui, |ui| {
                let scroll_bar = ui.spacing().scroll.allocated_width();
                let full = (panel_width - scroll_bar).max(MIN_CHAT_WIDTH);
                ui.set_width(full);
                // With a width limit the column is centred in the free room.
                let column = if limit == 0 {
                    full
                } else {
                    (limit as f32).min(full)
                };
                let indent = ((full - column) / 2.0).max(0.0);
                if indent < 1.0 {
                    self.conversation(ui, &mut clicks);
                } else {
                    ui.horizontal_top(|ui| {
                        ui.add_space(indent);
                        ui.vertical(|ui| {
                            ui.set_width(column - ui.spacing().item_spacing.x);
                            self.conversation(ui, &mut clicks);
                        });
                    });
                }
                if std::mem::take(&mut self.scroll_to_latest) {
                    ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                }
            });
        self.latest_button(ui, &scroll);
        if let Some(decision) = clicks.approval {
            self.resolve_approval(decision);
        }
        match clicks.plan {
            Some(PlanChoice::Execute) => self.execute_plan(&ui.ctx().clone()),
            Some(PlanChoice::Revise) => {
                self.plan_ready = false;
                self.focus_input = true;
            }
            Some(PlanChoice::Dismiss) => self.plan_ready = false,
            None => {}
        }
        if clicks.compact {
            self.start_compaction(&ui.ctx().clone());
        }
        if let Some(click) = clicks.row {
            self.on_row_click(click, &ui.ctx().clone());
        }
    }

    /// Everything in the scrolling column: the welcome, the messages, the live
    /// reply, and the cards that wait for an answer.
    fn conversation(&mut self, ui: &mut egui::Ui, clicks: &mut ChatClicks) {
        if self.entries.is_empty()
            && self.streaming.is_none()
            && self.turn.is_none()
            && let Some(prompt) = welcome(ui, self.mode())
        {
            self.input = prompt.to_string();
            self.focus_input = true;
        }
        // Which rows get an Edit or a Regenerate button.
        let idle = self.chat_idle();
        let regenerate = self.regenerable().is_some();
        let last_message = self.entries.iter().rposition(|e| e.message().is_some());
        let editing = self.editing.as_ref().map(|e| e.index);
        let mut ordinal = 0;
        for i in 0..self.entries.len() {
            let message = self.entries[i].message();
            let actions = RowActions {
                edit: idle
                    && message.is_some_and(|m| m.role == Role::User)
                    && ordinal >= self.summarized_count,
                editing: editing == Some(i),
                regenerate: regenerate && last_message == Some(i),
                code: self.use_project,
            };
            let row = ui.push_id(i, |ui| {
                render_entry(ui, &mut self.markdown, &self.entries, i, actions)
            });
            if message.is_some() {
                self.show_jump(ui, ordinal, row.response.rect);
                ordinal += 1;
            }
            clicks.row = clicks.row.or(row.inner);
            ui.add_space(6.0);
        }
        if self.link_fetch.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.weak("Reading the links in your message...");
            });
        }
        if self.turn.is_some() {
            ui.push_id("streaming", |ui| self.live_reply(ui));
        }
        if self.compact_offer && self.turn.is_none() {
            ui.horizontal(|ui| {
                ui.label("The conversation does not fit the context window.");
                if ui
                    .add_enabled(!self.compacting, egui::Button::new("Compact now"))
                    .clicked()
                {
                    clicks.compact = true;
                }
                ui.weak("or start a new chat");
            });
        }
        if let Some(pending) = &self.pending_approval {
            ui.add_space(4.0);
            clicks.approval = render_approval(ui, &pending.request);
        }
        if self.plan_ready && self.turn.is_none() {
            ui.add_space(4.0);
            clicks.plan = render_plan_card(ui);
        }
    }

    /// The reply that is being written, or the sign that the model is still busy.
    fn live_reply(&mut self, ui: &mut egui::Ui) {
        match (&self.streaming, &self.pending_approval) {
            (Some(text), _) => {
                let who = match self.live_speed() {
                    Some(speed) => format!("Assistant   {speed}"),
                    None => "Assistant".to_string(),
                };
                render_bubble(ui, &who, Color32::from_gray(128), None, |ui| {
                    markdown::show(ui, &mut self.markdown, text, "streaming_md");
                });
            }
            (None, Some(_)) => {}
            (None, None) => {
                ui.horizontal(|ui| {
                    let dots = if self.thinking.is_some() {
                        theme::BUSY
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    icons::thinking_dots(ui, dots);
                    let waited = self
                        .turn
                        .as_ref()
                        .map(|t| stats::format_secs(t.waiting_since.elapsed()))
                        .unwrap_or_default();
                    let what = if self.thinking.is_some() {
                        "Thinking"
                    } else {
                        "Waiting for the model"
                    };
                    ui.weak(format!("{what}... {waited}"));
                });
                if let Some(thought) = &self.thinking {
                    // Only the latest part: it grows while the model thinks.
                    let skip = thought.chars().count().saturating_sub(400);
                    let tail: String = thought.chars().skip(skip).collect();
                    ui.add(egui::Label::new(RichText::new(tail).small().weak()).wrap());
                }
            }
        }
    }

    /// Scrolled up while there is more below: a round button to jump back down.
    fn latest_button(
        &mut self,
        ui: &mut egui::Ui,
        scroll: &egui::scroll_area::ScrollAreaOutput<()>,
    ) {
        let hidden_below =
            scroll.content_size.y - (scroll.state.clamped_offset().y + scroll.inner_rect.height());
        if hidden_below <= 8.0 {
            return;
        }
        let busy = self.turn.is_some();
        let size = egui::vec2(34.0, 30.0);
        let pos = scroll.inner_rect.right_bottom() - egui::vec2(size.x + 24.0, size.y + 12.0);
        let jump = egui::Area::new(egui::Id::unique("latest_button"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos)
            .show(ui.ctx(), |ui| {
                let fill = ui.visuals().window_fill();
                icons::icon_button(
                    ui,
                    egui::Id::unique("latest_button_widget"),
                    size,
                    icons::Icon::ArrowDown,
                    "Scroll to the latest message",
                    busy.then_some(theme::BUSY),
                    Some(fill),
                )
                .on_hover_text("Jump to the latest message")
                .clicked()
            })
            .inner;
        if jump {
            self.scroll_to_latest = true;
            ui.ctx().request_repaint();
        }
    }
}

/// What was clicked in the conversation this frame; handled after it is drawn.
#[derive(Default)]
struct ChatClicks {
    approval: Option<Decision>,
    plan: Option<PlanChoice>,
    compact: bool,
    row: Option<RowClick>,
}

/// What the empty chat shows: a short welcome and a few ready-made first messages.
/// Returns the text of the one that was clicked.
fn welcome(ui: &mut egui::Ui, mode: Mode) -> Option<&'static str> {
    let ideas: [(&str, &str); 3] = match mode {
        Mode::Chat => [
            (
                "Explain something simply",
                "Explain how a hash map works, in simple words.",
            ),
            (
                "Draft a message",
                "Help me write a polite email that asks for a deadline extension.",
            ),
            (
                "Brainstorm ideas",
                "Give me 10 name ideas for a small side project.",
            ),
        ],
        Mode::Code => [
            (
                "Explain this project",
                "Look at the project and explain how it is structured.",
            ),
            (
                "Find likely bugs",
                "Review the code in this project and list the most likely bugs.",
            ),
            (
                "Suggest missing tests",
                "Suggest which tests are missing and write the most valuable one.",
            ),
        ],
    };
    let mut chosen = None;
    ui.add_space(36.0);
    ui.vertical_centered(|ui| {
        ui.label(RichText::new("What shall we work on?").size(22.0).strong());
        ui.add_space(2.0);
        ui.weak("Pick a provider and model below the message box, then say something.");
        ui.weak(match mode {
            Mode::Chat => "Chat: ask anything. No files, no commands.",
            Mode::Code => "Code: the model works on the project folder (right panel).",
        });
        ui.add_space(14.0);
        for (title, prompt) in ideas {
            if ui
                .add(egui::Button::new(title).min_size(egui::vec2(240.0, 32.0)))
                .on_hover_text(prompt)
                .clicked()
            {
                chosen = Some(prompt);
            }
        }
    });
    chosen
}

/// One row of the chat. Returns the Edit or Regenerate button pressed on it.
fn render_entry(
    ui: &mut egui::Ui,
    markdown: &mut CommonMarkCache,
    entries: &[Entry],
    index: usize,
    actions: RowActions,
) -> Option<RowClick> {
    let mut click = None;
    match &entries[index] {
        Entry::Message(m) => match m.role {
            Role::User => {
                let dark = ui.visuals().dark_mode;
                let fill = theme::accent_soft(dark);
                let accent = theme::accent(dark);
                let (notes, body) = split_undo_notes(&m.content);
                let (files, rest) = attach::split(body);
                let who = if actions.editing {
                    "You (editing below)"
                } else {
                    "You"
                };
                let mut edit_button = |ui: &mut egui::Ui| {
                    if actions.edit && !actions.editing && edit_button(ui).clicked() {
                        click = Some(RowClick::Edit(index));
                    }
                };
                render_bubble_with(ui, who, accent, Some(fill), Some(&mut edit_button), |ui| {
                    for note in &notes {
                        ui.label(RichText::new(note).small().weak());
                    }
                    for (n, file) in files.iter().enumerate() {
                        render_attached_file(ui, n, file);
                    }
                    if !rest.is_empty() {
                        ui.add(egui::Label::new(rest).selectable(true));
                    }
                })
            }
            Role::Assistant => {
                render_bubble(ui, "Assistant", Color32::from_gray(128), None, |ui| {
                    if !m.content.is_empty() {
                        markdown::show(ui, markdown, &m.content, ("md", index));
                    }
                    let reply = export::reply_text(m);
                    if !reply.is_empty() || actions.regenerate {
                        ui.horizontal(|ui| {
                            if !reply.is_empty() {
                                markdown::copy_button(
                                    ui,
                                    ui.scope_id().with("copy_reply"),
                                    "Copy reply",
                                    "Copy this reply (Markdown) to the clipboard",
                                    &reply,
                                );
                            }
                            if actions.regenerate && regenerate_button(ui, actions.code).clicked() {
                                click = Some(RowClick::Regenerate);
                            }
                        });
                    }
                    for call in &m.tool_calls {
                        // The result arrives as a later `tool` message.
                        let result = entries[index + 1..].iter().find_map(|e| match e {
                            Entry::Message(t)
                                if t.role == Role::Tool
                                    && t.tool_call_id.as_deref() == Some(call.id.as_str()) =>
                            {
                                Some(t.content.as_str())
                            }
                            _ => None,
                        });
                        render_tool_call(ui, call, result);
                    }
                })
            }
            // Tool results are shown inside the call block above.
            Role::System | Role::Tool => {}
        },
        Entry::Notice(text) => {
            ui.weak(text);
        }
        Entry::Thinking(text) => render_thinking(ui, index, text),
        Entry::Stats(stats) => {
            ui.horizontal(|ui| {
                ui.add_space(8.0);
                ui.label(RichText::new(stats.summary()).small().weak());
            });
        }
        Entry::Error(text) => {
            egui::Frame::group(ui.style())
                .fill(Color32::from_rgba_unmultiplied(200, 60, 60, 40))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("Error: {text}")).color(theme::ERROR),
                        )
                        .selectable(true),
                    );
                });
        }
    }
    click
}

/// The small pencil in the corner of your message.
fn edit_button(ui: &mut egui::Ui) -> egui::Response {
    let tint = theme::muted(ui.visuals().dark_mode);
    icons::icon_button(
        ui,
        ui.scope_id().with("edit_message"),
        egui::vec2(24.0, 18.0),
        icons::Icon::Pencil,
        "Edit message",
        Some(tint),
        None,
    )
    .on_hover_text("Edit this message and send it again. The replies after it are replaced.")
}

/// The circular arrow under the last reply: ask for a new answer.
fn regenerate_button(ui: &mut egui::Ui, code: bool) -> egui::Response {
    let tint = theme::muted(ui.visuals().dark_mode);
    let hint = if code {
        "Ask for a new answer to your last message. This reply goes; files it \
         already changed stay as they are."
    } else {
        "Ask for a new answer to your last message. This reply goes."
    };
    icons::icon_button(
        ui,
        ui.scope_id().with("regenerate_reply"),
        egui::vec2(26.0, 20.0),
        icons::Icon::Refresh,
        "Regenerate reply",
        Some(tint),
        None,
    )
    .on_hover_text(hint)
}

/// A collapsible block for one tool call: arguments and (when finished) result.
fn render_tool_call(ui: &mut egui::Ui, call: &ToolCall, result: Option<&str>) {
    let failed = result.is_some_and(|r| r.starts_with("Error:"));
    let rejected = result.is_some_and(|r| r.starts_with("Rejected"));
    let (status, color) = match result {
        None => ("running…", Color32::from_gray(150)),
        Some(_) if rejected => ("rejected", Color32::from_rgb(220, 160, 40)),
        Some(_) if failed => ("failed", theme::ERROR),
        Some(_) => ("done", ui.visuals().text_color()),
    };
    let title = format!(
        "{}({})  [{status}]",
        call.name,
        summarize_args(&call.arguments)
    );
    // The title is one line, and a header cannot wrap: cut it with "…" to the
    // room there is (the full text is in the hover tip), so a long call never
    // makes the whole chat column wider than its panel.
    let shown = fit_to_width(
        ui,
        &title,
        &egui::TextStyle::Monospace.resolve(ui.style()),
        ui.available_width() - 2.0 * ui.spacing().icon_width - ui.spacing().item_spacing.x,
    );
    let header = egui::CollapsingHeader::new(RichText::new(shown).monospace().color(color))
        .id_salt(call.id.clone())
        .show(ui, |ui| {
            // Long arguments wrap inside the block (even without spaces).
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.weak("Arguments");
            ui.add(
                egui::Label::new(RichText::new(pretty_json(&call.arguments)).monospace())
                    .selectable(true),
            );
            match result {
                None => {
                    ui.weak("Running…");
                }
                Some(text) => {
                    ui.weak("Result");
                    egui::ScrollArea::vertical()
                        .id_salt("tool_result")
                        .max_height(260.0)
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(RichText::new(text).monospace()).selectable(true),
                            );
                        });
                }
            }
        });
    header.header_response.on_hover_text(title);
}

/// `text` cut with "…" so that it is at most `max_width` wide in `font`.
pub(super) fn fit_to_width(
    ui: &egui::Ui,
    text: &str,
    font: &egui::FontId,
    max_width: f32,
) -> String {
    let width_of = |t: &str| {
        ui.painter()
            .layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE)
            .size()
            .x
    };
    if width_of(text) <= max_width {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    // The longest prefix that still fits together with the "…".
    let (mut lo, mut hi) = (0, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        let candidate = chars[..mid].iter().collect::<String>() + "…";
        if width_of(&candidate) <= max_width {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    chars[..lo].iter().collect::<String>() + "…"
}

/// `path=src/main.rs, start_line=10` — a one-line preview of the arguments.
pub(super) fn summarize_args(arguments: &str) -> String {
    let short = |s: &str| {
        if s.chars().count() > 40 {
            s.chars().take(40).collect::<String>() + "…"
        } else {
            s.to_string()
        }
    };
    match serde_json::from_str::<serde_json::Value>(arguments) {
        Ok(serde_json::Value::Object(map)) => map
            .iter()
            .map(|(k, v)| match v {
                serde_json::Value::String(s) => format!("{k}={}", short(s)),
                other => format!("{k}={}", short(&other.to_string())),
            })
            .collect::<Vec<_>>()
            .join(", "),
        _ => short(arguments),
    }
}

fn pretty_json(text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(text)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_else(|_| text.to_string())
}

/// The model's reasoning: one folded line, the text on demand.
fn render_thinking(ui: &mut egui::Ui, n: usize, text: &str) {
    let words = text.split_whitespace().count();
    egui::CollapsingHeader::new(RichText::new(format!("Thinking ({words} words)")).weak())
        .id_salt(("thinking", n))
        .default_open(false)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("thinking_body", n))
                .max_height(260.0)
                .show(ui, |ui| {
                    ui.add(egui::Label::new(RichText::new(text).small().weak()).selectable(true));
                });
        });
}

/// An attached file inside a message: one folded line, the text on demand.
fn render_attached_file(ui: &mut egui::Ui, n: usize, file: &attach::Shown) {
    let cut = if file.cut { ", cut to fit" } else { "" };
    let title = format!("Attached: {} ({} lines{cut})", file.name, file.lines);
    egui::CollapsingHeader::new(title)
        .id_salt(("attached", n))
        .default_open(false)
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .id_salt(("attached_body", n))
                .max_height(220.0)
                .show(ui, |ui| {
                    ui.add(
                        egui::Label::new(RichText::new(&file.text).monospace().small())
                            .selectable(true),
                    );
                });
        });
}

/// One message. Yours sits on a soft accent plate; the assistant's has no plate,
/// only a thin line on its left edge, so long answers read as plain text.
fn render_bubble(
    ui: &mut egui::Ui,
    who: &str,
    accent: Color32,
    fill: Option<Color32>,
    body: impl FnOnce(&mut egui::Ui),
) {
    render_bubble_with(ui, who, accent, fill, None, body);
}

/// [`render_bubble`] with buttons at the right end of the name line.
fn render_bubble_with(
    ui: &mut egui::Ui,
    who: &str,
    accent: Color32,
    fill: Option<Color32>,
    header: Option<&mut dyn FnMut(&mut egui::Ui)>,
    body: impl FnOnce(&mut egui::Ui),
) {
    let dark = ui.visuals().dark_mode;
    let mut frame = egui::Frame::new()
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
        .inner_margin(egui::Margin::symmetric(12, 8));
    if let Some(fill) = fill {
        frame = frame
            .fill(fill)
            .stroke(egui::Stroke::new(1.0, accent.gamma_multiply(0.35)));
    }
    let shown = frame.show(ui, |ui| {
        ui.set_width(ui.available_width());
        let name = RichText::new(who)
            .small()
            .strong()
            .extra_letter_spacing(0.4)
            .color(accent);
        match header {
            None => {
                ui.label(name);
            }
            Some(header) => {
                ui.horizontal(|ui| {
                    ui.label(name);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), header);
                });
            }
        }
        body(ui);
    });
    if fill.is_none() {
        let rect = shown.response.rect;
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top() + egui::vec2(0.0, 6.0),
                egui::pos2(rect.left() + 2.0, rect.bottom() - 6.0),
            ),
            egui::CornerRadius::same(1),
            theme::hairline(dark),
        );
    }
}

/// Reads the approval shortcuts from this frame's input: plain `1` approves,
/// plain `2` rejects. The key (and its text event) is consumed so it cannot
/// end up in a text field. Keys with Ctrl/Alt/Cmd are left alone.
pub(super) fn approval_key(ctx: &egui::Context) -> Option<Decision> {
    ctx.input_mut(|i| {
        // `consume_key` tolerates extra Shift/Alt; the shortcut must not.
        if i.modifiers.any() {
            return None;
        }
        let decision = if i.consume_key(Modifiers::NONE, Key::Num1) {
            Decision::Approve
        } else if i.consume_key(Modifiers::NONE, Key::Num2) {
            Decision::Reject
        } else {
            return None;
        };
        i.events
            .retain(|e| !matches!(e, egui::Event::Text(t) if t == "1" || t == "2"));
        Some(decision)
    })
}

/// The card under a finished plan: nothing has been changed yet.
fn render_plan_card(ui: &mut egui::Ui) -> Option<PlanChoice> {
    let mut choice = None;
    let blue = theme::accent(ui.visuals().dark_mode);
    egui::Frame::group(ui.style())
        .stroke(egui::Stroke::new(1.5, blue))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new("Plan ready").strong().color(blue));
            ui.weak("Nothing has been changed yet. Execute it, or tell the model what to adjust.");
            ui.horizontal_wrapped(|ui| {
                if ui.button(RichText::new("Execute plan").strong()).clicked() {
                    choice = Some(PlanChoice::Execute);
                }
                if ui
                    .button("Revise")
                    .on_hover_text("Type your changes to the plan in the message box")
                    .clicked()
                {
                    choice = Some(PlanChoice::Revise);
                }
                if ui.button("Dismiss").clicked() {
                    choice = Some(PlanChoice::Dismiss);
                }
            });
        });
    choice
}

/// The card that asks the user to approve a change or a command.
fn render_approval(ui: &mut egui::Ui, request: &ApprovalRequest) -> Option<Decision> {
    let mut decision = None;
    let dark = ui.visuals().dark_mode;
    let amber = Color32::from_rgb(220, 160, 40);
    let fill = if dark {
        Color32::from_rgba_unmultiplied(200, 150, 40, 28)
    } else {
        Color32::from_rgba_unmultiplied(230, 170, 50, 50)
    };
    egui::Frame::group(ui.style())
        .fill(fill)
        .stroke(egui::Stroke::new(1.5, amber))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new(format!("Approval needed: {}", request.title()))
                    .strong()
                    .color(amber),
            );
            let approve_label = match request {
                ApprovalRequest::Change {
                    added,
                    removed,
                    diff,
                    ..
                } => {
                    ui.weak(format!("+{added} -{removed} lines"));
                    egui::ScrollArea::vertical()
                        .id_salt("approval_diff")
                        .max_height(380.0)
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(diff_job(ui, diff)).selectable(true));
                        });
                    "Approve"
                }
                ApprovalRequest::Web { what, target } => {
                    ui.colored_label(
                        theme::WARN,
                        format!("{what}. This text is sent over the internet to a server you do not control."),
                    );
                    egui::Frame::new()
                        .fill(ui.visuals().extreme_bg_color)
                        .inner_margin(6.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(RichText::new(target).monospace())
                                    .selectable(true),
                            );
                        });
                    "Allow"
                }
                ApprovalRequest::Command {
                    command,
                    cwd,
                    confinement,
                } => {
                    ui.weak(format!("Runs in {cwd}."));
                    let colour = if confinement.is_safe() {
                        theme::OK
                    } else {
                        theme::WARN
                    };
                    ui.colored_label(colour, confinement.describe());
                    egui::Frame::new()
                        .fill(ui.visuals().extreme_bg_color)
                        .inner_margin(6.0)
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.add(
                                egui::Label::new(RichText::new(command).monospace())
                                    .selectable(true),
                            );
                        });
                    "Run command"
                }
            };
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let approve =
                    egui::Button::new(RichText::new(format!("{approve_label}   [1]")).strong())
                        .fill(Color32::from_rgb(40, 120, 70));
                if ui.add(approve).clicked() {
                    decision = Some(Decision::Approve);
                }
                if ui.button("Reject   [2]").clicked() {
                    decision = Some(Decision::Reject);
                }
                ui.weak("or press 1 / 2 (when the message box is empty)");
            });
        });
    decision
}

/// Colors a unified diff: additions green, removals red, hunk headers blue.
pub(super) fn diff_job(ui: &egui::Ui, diff: &str) -> egui::text::LayoutJob {
    let (green, red, blue) = theme::diff_colours(ui.visuals().dark_mode);
    let plain = ui.visuals().text_color();
    let mut job = egui::text::LayoutJob::default();
    for line in diff.lines() {
        let (color, background) = if line.starts_with("+++") || line.starts_with("---") {
            (plain.gamma_multiply(0.7), Color32::TRANSPARENT)
        } else if line.starts_with('+') {
            (green, green.gamma_multiply(0.12))
        } else if line.starts_with('-') {
            (red, red.gamma_multiply(0.12))
        } else if line.starts_with("@@") {
            (blue, Color32::TRANSPARENT)
        } else {
            (plain, Color32::TRANSPARENT)
        };
        job.append(
            &format!("{line}\n"),
            0.0,
            egui::text::TextFormat {
                font_id: egui::FontId::monospace(13.0),
                color,
                background,
                ..Default::default()
            },
        );
    }
    job
}
