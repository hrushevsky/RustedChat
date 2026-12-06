//! The command palette (Ctrl+K): one box to type in, and everything the app can
//! do right now in a list under it: commands, saved chats, models and slash
//! commands. Arrows pick, Enter runs, Esc closes.

use super::*;

/// What a row of the palette does.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Command {
    NewChat,
    Mode(Mode),
    ShowChats(bool),
    SearchChats,
    Settings,
    Models,
    EditCommands,
    ReviewChanges,
    UndoChange,
    Regenerate,
    Stop,
    Compact,
    Export(ExportFormat),
    Attach,
    BrowseFolder,
    Theme(Theme),
    ZoomIn,
    ZoomOut,
    ZoomReset,
    PlanFirst(bool),
    AllowCommands(bool),
    AllowWeb(bool),
    AutoCompact(bool),
    OpenChat(i64),
    UseModel(String),
    Slash(String),
}

/// One row: its words, a quiet note on the right (a shortcut or a detail) and
/// the kind of thing it is.
#[derive(Clone, Debug)]
pub(super) struct Item {
    pub(super) label: String,
    note: String,
    kind: Kind,
    pub(super) command: Command,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Command,
    Chat,
    Model,
    Slash,
}

impl Kind {
    fn tag(self) -> &'static str {
        match self {
            Kind::Command => "",
            Kind::Chat => "Open",
            Kind::Model => "Model",
            Kind::Slash => "Slash",
        }
    }
}

/// The open palette.
#[derive(Default)]
pub(super) struct Palette {
    pub(super) query: String,
    /// Row under the arrow keys, in the filtered list.
    pub(super) selected: usize,
    /// The query `selected` was set for: typing starts again at the top.
    selected_for: String,
}

/// Saved chats listed while nothing is typed.
const RECENT_CHATS: usize = 6;
/// Most rows shown at once.
const MAX_ROWS: usize = 60;

impl ChatApp {
    /// Ctrl+K opens the palette, or closes it. Runs before anything else of the
    /// frame, so a text box does not take the key (it deletes to the line end).
    pub(super) fn handle_palette_shortcut(&mut self, ctx: &egui::Context) {
        if ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::K)) {
            self.palette = match self.palette {
                Some(_) => None,
                None => Some(Palette::default()),
            };
        }
    }

    /// Everything the palette offers right now, in its resting order.
    pub(super) fn palette_items(&self) -> Vec<Item> {
        let busy = self.turn.is_some() || self.compacting;
        let code = self.use_project;
        let mut items = Vec::new();
        let mut add = |label: &str, note: &str, command: Command| {
            items.push(Item {
                label: label.to_string(),
                note: note.to_string(),
                kind: Kind::Command,
                command,
            });
        };
        if self.turn.is_some() || self.link_fetch.is_some() {
            add("Stop the model", "", Command::Stop);
        }
        if !self.entries.is_empty() || self.turn.is_some() {
            add("New chat", "", Command::NewChat);
        }
        if !busy {
            let other = if code { Mode::Chat } else { Mode::Code };
            add(
                &format!("Switch to {} mode", other.label()),
                other.hint(),
                Command::Mode(other),
            );
        }
        add("Search all chats", "Ctrl+F", Command::SearchChats);
        if self.show_chats {
            add("Hide the chat list", "Ctrl+B", Command::ShowChats(false));
        } else {
            add("Show the chat list", "Ctrl+B", Command::ShowChats(true));
        }
        if self.regenerable().is_some() {
            add("Regenerate the last reply", "", Command::Regenerate);
        }
        if self.chat_started() && !busy {
            add(
                "Compact the conversation",
                "summarize older messages",
                Command::Compact,
            );
        }
        if self.current_session.is_some() && !busy {
            add(
                "Export chat as Markdown...",
                "",
                Command::Export(ExportFormat::Markdown),
            );
            add(
                "Export chat as HTML page...",
                "",
                Command::Export(ExportFormat::Html),
            );
            add(
                "Copy chat as Markdown",
                "",
                Command::Export(ExportFormat::Clipboard),
            );
        }
        add("Attach files...", "", Command::Attach);
        if code {
            add("Choose the project folder...", "", Command::BrowseFolder);
            let files = self.journal.file_count();
            if files > 0 {
                let note = if files == 1 {
                    "1 file".to_string()
                } else {
                    format!("{files} files")
                };
                add("Review changes", &note, Command::ReviewChanges);
            }
            if !self.journal.is_empty() && self.turn.is_none() {
                let note = self.journal.last_label().unwrap_or_default();
                add("Undo the last change", &note, Command::UndoChange);
            }
            let (label, on) = if self.plan_first {
                ("Turn Plan first off", false)
            } else {
                ("Turn Plan first on", true)
            };
            add(label, "", Command::PlanFirst(on));
            let (label, on) = if self.allow_commands {
                ("Turn run_command off", false)
            } else {
                ("Turn run_command on", true)
            };
            add(label, "", Command::AllowCommands(on));
        }
        let web = if code {
            self.allow_web
        } else {
            self.allow_web_chat
        };
        let (label, on) = if web {
            ("Turn the web off", false)
        } else {
            ("Turn the web on", true)
        };
        add(label, "fetch, search", Command::AllowWeb(on));
        let (label, on) = if self.auto_compact {
            ("Turn auto-compact off", false)
        } else {
            ("Turn auto-compact on", true)
        };
        add(label, "", Command::AutoCompact(on));
        add("Settings", "", Command::Settings);
        add("Models", "installed, download", Command::Models);
        add("Edit slash commands...", "", Command::EditCommands);
        for theme in Theme::ALL {
            if theme != self.theme {
                add(
                    &format!("Theme: {}", theme.label()),
                    "",
                    Command::Theme(theme),
                );
            }
        }
        add("Larger interface", "Ctrl++", Command::ZoomIn);
        add("Smaller interface", "Ctrl+-", Command::ZoomOut);
        add("Normal interface size", "Ctrl+0", Command::ZoomReset);

        for s in &self.sessions {
            if self.current_session == Some(s.id) {
                continue;
            }
            let mode = if s.project_dir.is_empty() {
                Mode::Chat
            } else {
                Mode::Code
            };
            items.push(Item {
                label: s.title.clone(),
                note: format!(
                    "{} - {}",
                    mode.label(),
                    storage::ago(storage::now(), s.updated_at)
                ),
                kind: Kind::Chat,
                command: Command::OpenChat(s.id),
            });
        }
        if let Some(slot) = self.slots.get(self.selected_provider) {
            for m in &slot.models {
                if slot.selected_model.as_ref() == Some(&m.id) {
                    continue;
                }
                items.push(Item {
                    label: format!("Use {}", m.id),
                    note: slot.config.name.clone(),
                    kind: Kind::Model,
                    command: Command::UseModel(m.id.clone()),
                });
            }
        }
        for c in &self.commands {
            items.push(Item {
                label: format!("/{}", c.name),
                note: storage::title_from(&c.prompt, 40),
                kind: Kind::Slash,
                command: Command::Slash(c.name.clone()),
            });
        }
        items
    }

    /// The rows for the query: with nothing typed, the commands and a few recent
    /// chats; otherwise everything that matches, best first.
    pub(super) fn palette_rows(&self, query: &str) -> Vec<Item> {
        let items = self.palette_items();
        let query = query.trim();
        if query.is_empty() {
            let mut chats = 0;
            return items
                .into_iter()
                .filter(|i| match i.kind {
                    Kind::Command => true,
                    Kind::Chat => {
                        chats += 1;
                        chats <= RECENT_CHATS
                    }
                    _ => false,
                })
                .take(MAX_ROWS)
                .collect();
        }
        let mut scored: Vec<(i32, usize, Item)> = items
            .into_iter()
            .enumerate()
            .filter_map(|(n, item)| {
                let text = format!("{} {}", item.label, item.kind.tag());
                score(&text, query).map(|s| (s, n, item))
            })
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored
            .into_iter()
            .take(MAX_ROWS)
            .map(|(_, _, i)| i)
            .collect()
    }

    /// Draws the open palette and runs what was chosen.
    pub(super) fn handle_palette(&mut self, ctx: &egui::Context) {
        let Some(palette) = &self.palette else {
            return;
        };
        let rows = self.palette_rows(&palette.query);
        let Some(palette) = &mut self.palette else {
            return;
        };
        if palette.selected_for != palette.query {
            palette.selected = 0;
            palette.selected_for = palette.query.clone();
        }
        let (choice, close) = show_palette(ctx, palette, &rows);
        if close {
            // The message box gets the cursor back.
            self.palette = None;
            self.focus_input = true;
        }
        if let Some(command) = choice {
            self.palette = None;
            self.run_command(ctx, command);
        }
    }

    pub(super) fn run_command(&mut self, ctx: &egui::Context, command: Command) {
        match command {
            Command::NewChat => self.new_chat(),
            Command::Mode(mode) => self.switch_mode(mode),
            Command::ShowChats(on) => self.set_show_chats(on),
            Command::SearchChats => {
                self.set_show_chats(true);
                self.search.focus = true;
            }
            Command::Settings => self.open_settings(),
            Command::Models => self.open_models(),
            Command::EditCommands => {
                self.commands_dialog = Some(CommandsDialog::new(&self.commands));
            }
            Command::ReviewChanges => self.open_changes(),
            Command::UndoChange => {
                if self.turn.is_none() {
                    self.undo_last_change();
                }
            }
            Command::Regenerate => self.regenerate(ctx),
            Command::Stop => self.stop(),
            Command::Compact => self.start_compaction(ctx),
            Command::Export(format) => {
                if let Some(id) = self.current_session {
                    self.export_chat(ctx, id, format);
                }
            }
            Command::Attach => self.pick_files(ctx),
            Command::BrowseFolder => self.browse_folder(ctx),
            Command::Theme(theme) => self.set_theme(ctx, theme),
            Command::ZoomIn => self.set_zoom(ctx, ctx.zoom_factor() + prefs::ZOOM_STEP),
            Command::ZoomOut => self.set_zoom(ctx, ctx.zoom_factor() - prefs::ZOOM_STEP),
            Command::ZoomReset => self.set_zoom(ctx, 1.0),
            Command::PlanFirst(on) => self.set_plan_first(on),
            Command::AllowCommands(on) => self.allow_commands = on,
            Command::AllowWeb(on) => {
                if self.use_project {
                    self.allow_web = on;
                } else {
                    self.allow_web_chat = on;
                }
            }
            Command::AutoCompact(on) => self.auto_compact = on,
            Command::OpenChat(id) => self.open_session(id),
            Command::UseModel(name) => self.use_model(name),
            Command::Slash(name) => {
                self.input = format!("/{name} ");
                self.focus_input = true;
            }
        }
    }
}

/// The window: the box, then the rows. Returns the chosen command and whether
/// the palette should close without one.
fn show_palette(
    ctx: &egui::Context,
    palette: &mut Palette,
    rows: &[Item],
) -> (Option<Command>, bool) {
    let mut choice = None;
    let mut close = false;
    // The keys are taken before the text box sees them.
    let (down, up, enter, escape) = ctx.input_mut(|i| {
        (
            i.consume_key(Modifiers::NONE, Key::ArrowDown),
            i.consume_key(Modifiers::NONE, Key::ArrowUp),
            i.consume_key(Modifiers::NONE, Key::Enter),
            i.consume_key(Modifiers::NONE, Key::Escape),
        )
    });
    if !rows.is_empty() {
        let n = rows.len();
        if down {
            palette.selected = (palette.selected + 1) % n;
        }
        if up {
            palette.selected = (palette.selected + n - 1) % n;
        }
        palette.selected = palette.selected.min(n - 1);
        if enter {
            choice = Some(rows[palette.selected].command.clone());
        }
    }
    if escape {
        close = true;
    }
    let screen = ctx.content_rect();
    let width = (screen.width() - 40.0).clamp(320.0, 620.0);
    let area = egui::Area::new(egui::Id::unique("command_palette"))
        .order(egui::Order::Foreground)
        .pivot(egui::Align2::CENTER_TOP)
        .fixed_pos(egui::pos2(
            screen.center().x,
            screen.top() + screen.height() * 0.12,
        ))
        .show(ctx, |ui| {
            let dark = ui.visuals().dark_mode;
            egui::Frame::popup(ui.style())
                .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    ui.set_width(width);
                    let edit = ui.add(
                        egui::TextEdit::singleline(&mut palette.query)
                            .hint_text("Type a command, a chat or a model")
                            .desired_width(f32::INFINITY)
                            .char_limit(200),
                    );
                    edit.request_focus();
                    ui.add_space(6.0);
                    if rows.is_empty() {
                        ui.weak("Nothing matches.");
                        return;
                    }
                    let row_height = ui.spacing().interact_size.y + 6.0;
                    let max_height = (screen.height() * 0.6).max(row_height * 4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("palette_rows")
                        .max_height(max_height)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            for (n, item) in rows.iter().enumerate() {
                                let on = n == palette.selected;
                                let response = palette_row(ui, item, on, row_height, dark);
                                if on && (up || down) {
                                    response.scroll_to_me(None);
                                }
                                if response.hovered()
                                    && ui.input(|i| i.pointer.delta() != egui::Vec2::ZERO)
                                {
                                    palette.selected = n;
                                }
                                if response.clicked() {
                                    choice = Some(item.command.clone());
                                }
                            }
                        });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new("Up/Down to pick, Enter to run, Esc to close")
                            .small()
                            .color(theme::muted(dark)),
                    );
                });
        });
    // A click outside closes it.
    if area.response.clicked_elsewhere() && choice.is_none() {
        close = true;
    }
    (choice, close)
}

/// One row: the kind on the left (for chats, models and slash commands), the
/// label, and the note on the right.
fn palette_row(
    ui: &mut egui::Ui,
    item: &Item,
    on: bool,
    height: f32,
    dark: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(ui.available_width(), height),
        egui::Sense::click(),
    );
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, on, &item.label));
    if !ui.is_rect_visible(rect) {
        return response;
    }
    if on {
        ui.painter()
            .rect_filled(rect, egui::CornerRadius::same(6), theme::accent_soft(dark));
    }
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let body = egui::TextStyle::Body.resolve(ui.style());
    let small = egui::TextStyle::Small.resolve(ui.style());
    let mut x = rect.left() + 10.0;
    let tag = item.kind.tag();
    if !tag.is_empty() {
        let galley =
            ui.painter()
                .layout_no_wrap(tag.to_string(), small.clone(), theme::accent(dark));
        let w = galley.size().x;
        ui.painter().galley(
            egui::pos2(x, rect.center().y - galley.size().y / 2.0),
            galley,
            theme::accent(dark),
        );
        x += w.max(36.0) + 10.0;
    }
    let note_width = if item.note.is_empty() {
        0.0
    } else {
        (rect.width() * 0.4).min(220.0)
    };
    let label_width = rect.right() - 10.0 - note_width - 12.0 - x;
    let colour = if on {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().text_color()
    };
    ui.painter().text(
        egui::pos2(x, rect.center().y),
        egui::Align2::LEFT_CENTER,
        fit_to_width(ui, &item.label, &body, label_width.max(40.0)),
        body,
        colour,
    );
    if !item.note.is_empty() {
        ui.painter().text(
            egui::pos2(rect.right() - 10.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            fit_to_width(ui, &item.note, &small, note_width),
            small,
            theme::muted(dark),
        );
    }
    response
}

/// How well `text` matches the query, or `None`. Every word of the query must
/// be found: as a piece of the text (better at the start of a word, best at the
/// start of the text), or failing that as the first letters of words in order
/// ("nc" for "New chat"), which counts less. Case is ignored.
pub(super) fn score(text: &str, query: &str) -> Option<i32> {
    let text = text.to_lowercase();
    let initials: String = text
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|w| w.chars().next())
        .collect();
    let mut total = 0;
    for word in query.split_whitespace() {
        let word = word.to_lowercase();
        total += match text.find(&word) {
            Some(0) => 100,
            Some(at) if !text[..at].ends_with(char::is_alphanumeric) => 70,
            Some(_) => 40,
            None => {
                let mut letters = word.chars().peekable();
                for c in initials.chars() {
                    if letters.peek() == Some(&c) {
                        letters.next();
                    }
                }
                if letters.peek().is_some() {
                    return None;
                }
                10
            }
        };
    }
    Some(total)
}

#[cfg(test)]
mod tests {
    use super::score;

    #[test]
    fn whole_words_beat_pieces_and_pieces_beat_scattered_letters() {
        let start = score("New chat", "new").expect("start");
        let word = score("Open new chat", "new").expect("word");
        let inside = score("Renew chat", "new").expect("inside");
        let scattered = score("New chat", "nc").expect("letters");
        assert!(start > word && word > inside && inside > scattered);
        assert_eq!(score("New chat", "xyz"), None);
        assert_eq!(score("New chat", "new xyz"), None, "every word must match");
        assert_eq!(
            score("Switch to Code mode", "theme"),
            None,
            "letters scattered inside words do not count"
        );
        assert!(score("Switch to Code mode", "stcm").is_some());
        assert!(score("Theme: Dark", "DARK th").is_some());
        assert!(score("Тема: темна", "ТЕМ").is_some());
    }
}
