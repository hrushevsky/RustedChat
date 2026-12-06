//! The list of saved chats in the left panel.

use super::*;

/// What the user did in the list this frame; it is applied after the list is drawn.
enum ListAction {
    Open(i64),
    Delete(i64),
    Pin(i64, bool),
    Export(i64, ExportFormat),
    StartRename(i64, String),
    CommitRename(i64, String),
    CancelRename,
    StartTags(i64, String),
    CommitTags(i64, String),
    CancelTags,
}

impl ChatApp {
    /// Saved chats of the current mode: click to open, double-click to rename,
    /// right-click for more. An empty project folder means Chat mode.
    pub(super) fn chat_list(&mut self, ui: &mut egui::Ui) {
        self.search_box(ui);
        if self.search.active() {
            self.search_list(ui);
            return;
        }
        let code = self.use_project;
        let count = self.sessions_in(code).count();
        let heading = if count == 0 {
            "Chats".to_string()
        } else {
            format!("Chats ({count})")
        };
        theme::section_title(ui, &heading);
        if let Some(err) = &self.store_error {
            ui.colored_label(theme::WARN, "History problem (hover)")
                .on_hover_text(err);
        }
        if self.store.is_some() && count == 0 {
            ui.weak("Saved chats appear here after your first message.");
        }
        self.tag_chips(ui, code);
        let ctx = ui.ctx().clone();
        for action in self.chat_rows(ui, code) {
            self.apply(&ctx, action);
        }
    }

    fn sessions_in(&self, code: bool) -> impl Iterator<Item = &SessionInfo> {
        self.sessions
            .iter()
            .filter(move |s| s.project_dir.is_empty() != code)
    }

    /// Tag chips: click one to list only the chats that carry it.
    fn tag_chips(&mut self, ui: &mut egui::Ui, code: bool) {
        let mut all_tags: Vec<String> = self
            .sessions_in(code)
            .flat_map(|s| s.tags.iter().cloned())
            .collect();
        all_tags.sort();
        all_tags.dedup();
        if self
            .tag_filter
            .as_ref()
            .is_some_and(|t| !all_tags.contains(t))
        {
            self.tag_filter = None; // the last chat with this tag lost it
        }
        if all_tags.is_empty() {
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for tag in &all_tags {
                let on = self.tag_filter.as_ref() == Some(tag);
                let hint = if on {
                    "Show all chats"
                } else {
                    "Show only chats with this tag"
                };
                if ui
                    .selectable_label(on, RichText::new(format!("#{tag}")).small())
                    .on_hover_text(hint)
                    .clicked()
                {
                    self.tag_filter = if on { None } else { Some(tag.clone()) };
                }
            }
        });
    }

    /// Draws the rows (pinned first, then the rest) and reports what was done.
    fn chat_rows(&mut self, ui: &mut egui::Ui, code: bool) -> Vec<ListAction> {
        let now = storage::now();
        let busy = self.turn.is_some();
        let filter = self.tag_filter.clone();
        let any_pinned = self.sessions_in(code).any(|s| s.pinned);
        let (mut shown_pinned_label, mut shown_rest_label) = (false, false);
        let mut actions = Vec::new();
        egui::ScrollArea::vertical()
            .id_salt("chat_list")
            .max_height(300.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for s in self
                    .sessions
                    .iter()
                    .filter(|s| s.project_dir.is_empty() != code)
                    .filter(|s| filter.as_ref().is_none_or(|t| s.tags.contains(t)))
                {
                    if s.pinned && !shown_pinned_label {
                        ui.label(RichText::new("Pinned").small().weak());
                        shown_pinned_label = true;
                    }
                    if !s.pinned && any_pinned && !shown_rest_label {
                        ui.label(RichText::new("Recent").small().weak());
                        shown_rest_label = true;
                    }
                    // The chat being renamed (or tagged) shows an edit box instead of its card.
                    if let Some(r) = self.renaming.as_mut().filter(|r| r.id == s.id) {
                        actions.extend(rename_row(ui, r));
                        continue;
                    }
                    if let Some(t) = self.tag_edit.as_mut().filter(|t| t.id == s.id) {
                        actions.extend(tags_row(ui, &s.title, t));
                        continue;
                    }
                    let selected = self.current_session == Some(s.id);
                    let row = chat_row(ui, s, selected, !busy || selected, now, false)
                        .on_hover_text(format!("{}\n{}", s.title, s.project_dir));
                    row.context_menu(|ui| actions.extend(row_menu(ui, s)));
                    if row.double_clicked() {
                        actions.push(ListAction::StartRename(s.id, s.title.clone()));
                    } else if row.clicked() && !selected {
                        actions.push(ListAction::Open(s.id));
                    }
                }
            });
        actions
    }

    fn apply(&mut self, ctx: &egui::Context, action: ListAction) {
        let editor = |id, text| {
            Some(Renaming {
                id,
                text,
                needs_focus: true,
            })
        };
        match action {
            ListAction::Pin(id, pinned) => self.set_session_pinned(id, pinned),
            ListAction::StartTags(id, text) => {
                self.renaming = None;
                self.tag_edit = editor(id, text);
            }
            ListAction::CancelTags => self.tag_edit = None,
            ListAction::CommitTags(id, text) => {
                self.tag_edit = None;
                self.set_session_tags(id, &text);
            }
            ListAction::StartRename(id, title) => {
                self.tag_edit = None;
                self.renaming = editor(id, title);
            }
            ListAction::CancelRename => self.renaming = None,
            ListAction::CommitRename(id, title) => {
                self.renaming = None;
                self.rename_session(id, &title);
            }
            ListAction::Export(id, format) => self.export_chat(ctx, id, format),
            ListAction::Open(id) => self.open_session(id),
            ListAction::Delete(id) => {
                if self.renaming.as_ref().is_some_and(|r| r.id == id) {
                    self.renaming = None;
                }
                if self.tag_edit.as_ref().is_some_and(|t| t.id == id) {
                    self.tag_edit = None;
                }
                self.delete_session(id);
            }
        }
    }
}

/// The edit box that replaces a chat's card while it is renamed.
fn rename_row(ui: &mut egui::Ui, r: &mut Renaming) -> Option<ListAction> {
    let edit = ui.add(
        egui::TextEdit::singleline(&mut r.text)
            .desired_width(f32::INFINITY)
            .char_limit(MAX_TITLE_CHARS),
    );
    if r.needs_focus {
        edit.request_focus();
        r.needs_focus = false;
    }
    let done = edit.lost_focus().then(|| {
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            ListAction::CancelRename
        } else {
            ListAction::CommitRename(r.id, r.text.clone())
        }
    });
    ui.weak("Enter to save, Esc to cancel");
    done
}

/// The edit box for a chat's tags.
fn tags_row(ui: &mut egui::Ui, title: &str, t: &mut Renaming) -> Option<ListAction> {
    ui.label(RichText::new(title).small().weak());
    let edit = ui.add(
        egui::TextEdit::singleline(&mut t.text)
            .hint_text("tags, separated by commas")
            .desired_width(f32::INFINITY)
            .char_limit(120),
    );
    if t.needs_focus {
        edit.request_focus();
        t.needs_focus = false;
    }
    let done = edit.lost_focus().then(|| {
        if ui.input(|i| i.key_pressed(Key::Escape)) {
            ListAction::CancelTags
        } else {
            ListAction::CommitTags(t.id, t.text.clone())
        }
    });
    ui.weak("Enter to save, Esc to cancel (empty removes the tags)");
    done
}

/// The right-click menu of a chat.
fn row_menu(ui: &mut egui::Ui, s: &SessionInfo) -> Option<ListAction> {
    let mut action = None;
    if ui.button("Rename chat").clicked() {
        action = Some(ListAction::StartRename(s.id, s.title.clone()));
        ui.close();
    }
    let pin_label = if s.pinned { "Unpin" } else { "Pin to top" };
    if ui.button(pin_label).clicked() {
        action = Some(ListAction::Pin(s.id, !s.pinned));
        ui.close();
    }
    if ui.button("Edit tags...").clicked() {
        action = Some(ListAction::StartTags(s.id, s.tags.join(", ")));
        ui.close();
    }
    if let Some(format) = export_menu(ui) {
        action = Some(ListAction::Export(s.id, format));
    }
    ui.separator();
    if ui.button("Delete chat").clicked() {
        action = Some(ListAction::Delete(s.id));
        ui.close();
    }
    action
}

/// One chat in the list: a card with the title, then the model and age (after
/// the chat's mode when `with_mode`), then the tags. The open chat gets the soft
/// accent plate and a bar on its left edge.
pub(super) fn chat_row(
    ui: &mut egui::Ui,
    s: &SessionInfo,
    selected: bool,
    enabled: bool,
    now: i64,
    with_mode: bool,
) -> egui::Response {
    let dark = ui.visuals().dark_mode;
    let title_font = egui::TextStyle::Body.resolve(ui.style());
    let small_font = egui::TextStyle::Small.resolve(ui.style());
    let pad = 12.0;
    let mut height = 10.0 + title_font.size * 1.3 + small_font.size * 1.3;
    if !s.tags.is_empty() {
        height += small_font.size * 1.3;
    }
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(egui::vec2(ui.available_width(), height), sense);
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::Role::Button, enabled, selected, s.title.clone())
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let hovered = enabled && response.hovered();
    if hovered {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let radius = egui::CornerRadius::same(8);
    if selected {
        ui.painter()
            .rect_filled(rect, radius, theme::accent_soft(dark));
        ui.painter().rect_filled(
            egui::Rect::from_min_max(
                rect.left_top() + egui::vec2(0.0, 8.0),
                egui::pos2(rect.left() + 3.0, rect.bottom() - 8.0),
            ),
            egui::CornerRadius::same(2),
            theme::accent(dark),
        );
    } else if hovered {
        ui.painter().rect_filled(rect, radius, theme::raised(dark));
    }
    let width = rect.width() - pad - 8.0;
    let title_colour = if !enabled {
        ui.visuals().weak_text_color()
    } else if selected {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().text_color()
    };
    let mut y = rect.top() + 6.0;
    let painter = ui.painter();
    painter.text(
        egui::pos2(rect.left() + pad, y),
        egui::Align2::LEFT_TOP,
        fit_to_width(ui, &s.title, &title_font, width),
        title_font.clone(),
        title_colour,
    );
    y += title_font.size * 1.3;
    let mut meta = format!("{} - {}", s.model, storage::ago(now, s.updated_at));
    if with_mode {
        let mode = if s.project_dir.is_empty() {
            Mode::Chat
        } else {
            Mode::Code
        };
        meta = format!("{} - {meta}", mode.label());
    }
    ui.painter().text(
        egui::pos2(rect.left() + pad, y),
        egui::Align2::LEFT_TOP,
        fit_to_width(ui, &meta, &small_font, width),
        small_font.clone(),
        theme::muted(dark),
    );
    if !s.tags.is_empty() {
        y += small_font.size * 1.3;
        let line = s
            .tags
            .iter()
            .map(|t| format!("#{t}"))
            .collect::<Vec<_>>()
            .join(" ");
        ui.painter().text(
            egui::pos2(rect.left() + pad, y),
            egui::Align2::LEFT_TOP,
            fit_to_width(ui, &line, &small_font, width),
            small_font,
            theme::accent(dark).gamma_multiply(0.85),
        );
    }
    response
}

/// The menu items shared by the Export button and the chat context menu.
pub(super) fn export_menu(ui: &mut egui::Ui) -> Option<ExportFormat> {
    let mut chosen = None;
    for (label, format) in [
        ("Save as Markdown...", ExportFormat::Markdown),
        ("Save as HTML page...", ExportFormat::Html),
        ("Copy as Markdown", ExportFormat::Clipboard),
    ] {
        if ui.button(label).clicked() {
            chosen = Some(format);
            ui.close();
        }
    }
    chosen
}
