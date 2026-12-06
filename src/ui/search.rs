//! Search across all saved chats: the box above the chat list, the results in
//! its place, and the jump to the message that was clicked.

use std::time::{Duration, Instant};

use super::*;
use crate::storage::{MIN_TERM_CHARS, MessageHit, contains_all, search_terms};

/// Most messages asked from the database for one search.
const MAX_HITS: usize = 300;
/// Matches shown under each chat; the rest are counted.
const HITS_PER_CHAT: usize = 3;
/// How long the message jumped to stays outlined.
const JUMP_GLOW: Duration = Duration::from_millis(2500);

/// The search box and what it found.
#[derive(Default)]
pub(super) struct ChatSearch {
    pub(super) query: String,
    /// The query the results belong to; `None` runs the search again.
    ran: Option<String>,
    results: Vec<ChatResult>,
    /// Every term is too short to be looked for inside messages.
    titles_only: bool,
    /// The database gave as many matches as were asked for: there may be more.
    capped: bool,
    error: Option<String>,
    /// Put the cursor in the box on the next frame (Ctrl+F).
    pub(super) focus: bool,
}

/// One chat in the results.
struct ChatResult {
    session: SessionInfo,
    hits: Vec<MessageHit>,
    /// Matching messages not listed under it.
    more: usize,
}

/// The message the chat was opened at: scrolled into view and outlined for a moment.
pub(super) struct Jump {
    session: i64,
    /// Position among the chat's messages.
    pub(super) message: usize,
    since: Instant,
    /// Frames it has been scrolled to (a few, while the opened chat settles).
    pub(super) scrolled: u8,
}

enum SearchAction {
    Open(i64),
    Jump(i64, usize),
}

impl ChatSearch {
    pub(super) fn active(&self) -> bool {
        !self.query.trim().is_empty()
    }

    /// The saved chats changed: search again before the next draw.
    pub(super) fn invalidate(&mut self) {
        self.ran = None;
    }

    pub(super) fn clear(&mut self) {
        *self = ChatSearch::default();
    }

    #[cfg(test)]
    pub(super) fn result_titles(&self) -> Vec<(String, usize)> {
        self.results
            .iter()
            .map(|r| (r.session.title.clone(), r.hits.len() + r.more))
            .collect()
    }
}

impl ChatApp {
    /// Ctrl+F: show the chat list and put the cursor in the search box.
    pub(super) fn handle_search_shortcut(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::F)) {
            self.set_show_chats(true);
            self.search.focus = true;
        }
    }

    /// The box above the chat list. Esc empties it.
    pub(super) fn search_box(&mut self, ui: &mut egui::Ui) {
        let mut clear = false;
        ui.horizontal(|ui| {
            let button = 24.0;
            let room = if self.search.query.is_empty() {
                0.0
            } else {
                button + ui.spacing().item_spacing.x
            };
            let edit = ui.add(
                egui::TextEdit::singleline(&mut self.search.query)
                    .hint_text("Search all chats (Ctrl+F)")
                    .desired_width(ui.available_width() - room)
                    .char_limit(200),
            );
            if std::mem::take(&mut self.search.focus) {
                edit.request_focus();
            }
            if edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) {
                clear = true;
            }
            if !self.search.query.is_empty()
                && icons::icon_button(
                    ui,
                    egui::Id::unique("clear_search"),
                    egui::vec2(button, button),
                    icons::Icon::Close,
                    "Clear search",
                    None,
                    None,
                )
                .on_hover_text("Clear the search (Esc)")
                .clicked()
            {
                clear = true;
            }
        });
        if clear {
            self.search.clear();
        }
    }

    /// The results in place of the chat list (all modes, newest first).
    pub(super) fn search_list(&mut self, ui: &mut egui::Ui) {
        self.run_search();
        let found = self.search.results.len();
        let heading = match found {
            0 => "Search".to_string(),
            1 => "1 chat found".to_string(),
            n if self.search.capped => format!("{n}+ chats found"),
            n => format!("{n} chats found"),
        };
        theme::section_title(ui, &heading);
        if let Some(err) = &self.search.error {
            ui.colored_label(theme::WARN, format!("Search failed: {err}"));
        }
        if self.search.titles_only {
            ui.weak(format!(
                "Type at least {MIN_TERM_CHARS} letters to search inside messages."
            ));
        }
        if found == 0 && self.search.error.is_none() {
            ui.weak("No chat matches.");
        }
        let now = storage::now();
        let busy = self.turn.is_some();
        let current = self.current_session;
        let mut action = None;
        egui::ScrollArea::vertical()
            .id_salt("search_results")
            .max_height(420.0)
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for result in &self.search.results {
                    let s = &result.session;
                    let open = current == Some(s.id);
                    let enabled = !busy || open;
                    let row = chats::chat_row(ui, s, open, enabled, now, true)
                        .on_hover_text(format!("{}\n{}", s.title, s.project_dir));
                    if row.clicked() && !open {
                        action = Some(SearchAction::Open(s.id));
                    }
                    for hit in &result.hits {
                        if hit_row(ui, hit, enabled).clicked() {
                            action = Some(SearchAction::Jump(s.id, hit.index));
                        }
                    }
                    if result.more > 0 {
                        let what = if result.more == 1 { "match" } else { "matches" };
                        ui.horizontal(|ui| {
                            ui.add_space(16.0);
                            ui.label(
                                RichText::new(format!("{} more {what}", result.more))
                                    .small()
                                    .weak(),
                            );
                        });
                    }
                    ui.add_space(4.0);
                }
            });
        match action {
            None => {}
            Some(SearchAction::Open(id)) => self.open_session(id),
            Some(SearchAction::Jump(id, message)) => self.jump_to(id, message),
        }
    }

    /// Opens the chat (unless it is open) and shows the message.
    pub(super) fn jump_to(&mut self, session: i64, message: usize) {
        if self.current_session != Some(session) {
            self.open_session(session);
        }
        if self.current_session == Some(session) {
            self.jump = Some(Jump {
                session,
                message,
                since: Instant::now(),
                scrolled: 0,
            });
        }
    }

    /// Runs the search when the query or the saved chats changed.
    fn run_search(&mut self) {
        let query = self.search.query.trim().to_string();
        if self.search.ran.as_deref() == Some(query.as_str()) {
            return;
        }
        let terms = search_terms(&query);
        let search = &mut self.search;
        search.ran = Some(query.clone());
        search.results.clear();
        search.error = None;
        search.titles_only = terms.iter().all(|t| t.chars().count() < MIN_TERM_CHARS);
        let hits = match &self.store {
            Some(store) => store.search_messages(&query, MAX_HITS).unwrap_or_else(|e| {
                search.error = Some(e.to_string());
                Vec::new()
            }),
            None => Vec::new(),
        };
        search.capped = hits.len() >= MAX_HITS;
        let mut by_chat: HashMap<i64, Vec<MessageHit>> = HashMap::new();
        for hit in hits {
            by_chat.entry(hit.session_id).or_default().push(hit);
        }
        // In the order of the chat list: pinned, then the newest.
        for s in &self.sessions {
            let label = format!("{} {}", s.title, s.tags.join(" "));
            let mut hits = by_chat.remove(&s.id).unwrap_or_default();
            if hits.is_empty() && !contains_all(&label, &terms) {
                continue;
            }
            let more = hits.len().saturating_sub(HITS_PER_CHAT);
            hits.truncate(HITS_PER_CHAT);
            search.results.push(ChatResult {
                session: s.clone(),
                hits,
                more,
            });
        }
    }

    /// For the chat view: whether the message at `ordinal` is the one jumped to;
    /// if so it is scrolled into view (the first few frames) and outlined.
    pub(super) fn show_jump(&mut self, ui: &egui::Ui, ordinal: usize, rect: egui::Rect) {
        let Some(jump) = &mut self.jump else { return };
        if self.current_session != Some(jump.session) || jump.message != ordinal {
            return;
        }
        if jump.scrolled < 3 {
            ui.scroll_to_rect(rect, Some(egui::Align::Center));
            jump.scrolled += 1;
        }
        let age = jump.since.elapsed();
        if age >= JUMP_GLOW {
            self.jump = None;
            return;
        }
        let fade = 1.0 - age.as_secs_f32() / JUMP_GLOW.as_secs_f32();
        let colour = theme::accent(ui.visuals().dark_mode).gamma_multiply(fade);
        ui.painter().rect_stroke(
            rect.expand(3.0),
            egui::CornerRadius::same(theme::RADIUS_CARD),
            egui::Stroke::new(2.0, colour),
            egui::StrokeKind::Outside,
        );
        ui.ctx().request_repaint();
    }
}

/// One matching message under its chat: who wrote it and the text around the
/// match, the matched part marked.
fn hit_row(ui: &mut egui::Ui, hit: &MessageHit, enabled: bool) -> egui::Response {
    let dark = ui.visuals().dark_mode;
    let indent = 16.0;
    let pad = egui::vec2(6.0, 3.0);
    let font = egui::TextStyle::Small.resolve(ui.style());
    let text_colour = if enabled {
        ui.visuals().text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    let mut job = egui::text::LayoutJob::default();
    let who = if hit.role == Role::User {
        "You: "
    } else {
        "Model: "
    };
    job.append(
        who,
        0.0,
        egui::TextFormat::simple(font.clone(), theme::muted(dark)),
    );
    let (mark_fill, mark_text) = theme::find_mark(dark);
    let text = &hit.snippet.text;
    let mut at = 0;
    for mark in &hit.snippet.marks {
        if mark.start > at {
            job.append(
                &text[at..mark.start],
                0.0,
                egui::TextFormat::simple(font.clone(), text_colour),
            );
        }
        job.append(
            &text[mark.clone()],
            0.0,
            egui::TextFormat {
                font_id: font.clone(),
                color: mark_text,
                background: mark_fill,
                ..Default::default()
            },
        );
        at = mark.end;
    }
    if at < text.len() {
        job.append(
            &text[at..],
            0.0,
            egui::TextFormat::simple(font.clone(), text_colour),
        );
    }
    let width = ui.available_width() - indent - pad.x * 2.0;
    job.wrap.max_width = width.max(40.0);
    job.wrap.max_rows = 3;
    let galley = ui.painter().layout_job(job);
    let size = egui::vec2(ui.available_width(), galley.size().y + pad.y * 2.0);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, response) = ui.allocate_exact_size(size, sense);
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::Role::Button, enabled, format!("{who}{text}"))
    });
    if ui.is_rect_visible(rect) {
        let body = egui::Rect::from_min_max(rect.left_top() + egui::vec2(indent, 0.0), rect.max);
        if enabled && response.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            ui.painter()
                .rect_filled(body, egui::CornerRadius::same(6), theme::raised(dark));
        }
        // A thin line ties the matches to their chat.
        ui.painter().line_segment(
            [
                egui::pos2(rect.left() + indent - 5.0, rect.top() + 2.0),
                egui::pos2(rect.left() + indent - 5.0, rect.bottom() - 2.0),
            ],
            egui::Stroke::new(1.0, theme::hairline(dark)),
        );
        ui.painter()
            .galley(body.left_top() + pad, galley, text_colour);
    }
    response
}
