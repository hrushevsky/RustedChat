//! The two side panels: modes and chats on the left, settings on the right.

use super::*;

impl ChatApp {
    pub(super) fn side_panel(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        let ctx = ui.ctx().clone();
        // Chat | Code: two kinds of work, each with its own list of chats.
        let busy = self.turn.is_some() || self.compacting;
        let mut chosen = None;
        ui.horizontal(|ui| {
            let width = (ui.available_width() - ui.spacing().item_spacing.x) / 2.0;
            for mode in Mode::ALL {
                let on = self.mode() == mode;
                let mut button = egui::Button::selectable(on, RichText::new(mode.label()).strong())
                    .min_size(egui::vec2(width, 28.0));
                if !on {
                    // The mode you are not in still looks like a button.
                    button = button.frame_when_inactive(true).stroke(egui::Stroke::new(
                        1.0,
                        ui.visuals().text_color().gamma_multiply(0.35),
                    ));
                }
                if ui
                    .add_enabled(!busy || on, button)
                    .on_hover_text(mode.hint())
                    .clicked()
                {
                    chosen = Some(mode);
                }
            }
        });
        if let Some(mode) = chosen {
            self.switch_mode(mode);
        }
        ui.add_space(4.0);
        let mut export = None;
        ui.horizontal(|ui| {
            let size = egui::vec2(34.0, 24.0);
            let can_start = !self.entries.is_empty() || self.turn.is_some();
            if ui
                .add_enabled_ui(can_start, |ui| {
                    icons::icon_button(
                        ui,
                        egui::Id::unique("new_chat_button"),
                        size,
                        icons::Icon::Plus,
                        "New chat",
                        None,
                        None,
                    )
                    .on_hover_text("New chat")
                })
                .inner
                .clicked()
            {
                self.new_chat();
            }
            let can_export = self.current_session.is_some() && self.turn.is_none();
            ui.add_enabled_ui(can_export, |ui| {
                let button = icons::icon_button(
                    ui,
                    egui::Id::unique("export_button"),
                    size,
                    icons::Icon::Export,
                    "Export",
                    None,
                    None,
                )
                .on_hover_text("Export: save this chat as Markdown or HTML, or copy it");
                egui::Popup::menu(&button).show(|ui| {
                    export = export_menu(ui);
                });
            });
        });
        if let (Some(format), Some(id)) = (export, self.current_session) {
            self.export_chat(&ctx, id, format);
        }
        ui.add_space(6.0);
        self.chat_list(ui);
    }

    /// The right-hand panel: project folder, tools and interface options.
    pub(super) fn settings_panel(&mut self, ui: &mut egui::Ui) {
        egui::ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| self.settings_body(ui));
    }

    /// Theme, fonts and the width of the chat column.
    fn appearance_ui(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        theme::section_title(ui, "Appearance");
        ui.horizontal(|ui| {
            for theme in Theme::ALL {
                if ui
                    .selectable_label(self.theme == theme, theme.label())
                    .clicked()
                    && self.theme != theme
                {
                    self.set_theme(&ctx, theme);
                }
            }
        });

        self.request_fonts(&ctx);
        let (mut text, mut code) = (self.font.clone(), self.code_font.clone());
        match &self.font_list {
            FontList::Ready(list) => {
                font_picker(ui, "Text font", "font_text", list, &mut text, false);
                font_picker(ui, "Code font", "font_code", list, &mut code, true);
            }
            _ => {
                ui.weak("Looking for fonts...");
            }
        }
        if text != self.font || code != self.code_font {
            self.set_fonts(&ctx, text, code);
        }

        let mut limited = self.chat_width != 0;
        let mut width = if limited { self.chat_width } else { 900 };
        let before = (limited, width);
        ui.checkbox(&mut limited, "Limit the chat width")
            .on_hover_text("A narrower column is easier to read on a wide window");
        if limited {
            ui.add(
                egui::Slider::new(
                    &mut width,
                    prefs::MIN_CHAT_WIDTH_SETTING..=prefs::MAX_CHAT_WIDTH_SETTING,
                )
                .suffix(" pt"),
            );
        }
        if (limited, width) != before {
            // Follow the slider on screen at once ...
            self.chat_width = if limited { width } else { 0 };
        }
        // ... and save once the mouse is released.
        if self.chat_width != self.saved_chat_width && !ui.input(|i| i.pointer.any_down()) {
            self.set_chat_width(self.chat_width);
        }
    }

    pub(super) fn settings_body(&mut self, ui: &mut egui::Ui) {
        ui.add_space(4.0);
        if self.use_project {
            theme::section_title(ui, "Project folder");
            ui.add(egui::TextEdit::singleline(&mut self.project_dir).desired_width(f32::INFINITY));
            if ui.button("Browse…").clicked() {
                self.browse_folder(&ui.ctx().clone());
            }
            if Path::new(self.project_dir.trim()).is_dir() {
                ui.weak("Tools on: read, search, edit, write");
                self.instructions_ui(ui);
                ui.add_space(4.0);
                self.files_ui(ui);
            } else {
                ui.colored_label(theme::WARN, "Not a directory: tools are off");
            }
            ui.add_space(8.0);
            ui.separator();
            theme::section_title(ui, "Changes");
            let files = self.journal.file_count();
            let label = match files {
                0 => "Review changes".to_string(),
                1 => "Review changes (1 file)".to_string(),
                n => format!("Review changes ({n} files)"),
            };
            if ui
                .add_enabled(files > 0, egui::Button::new(label))
                .on_hover_text("See every file the model changed, with its diff, and revert files")
                .clicked()
            {
                self.open_changes();
            }
            let changes = self.journal.len();
            let undo_hint = self
                .journal
                .last_label()
                .map(|l| format!("Revert: {l}"))
                .unwrap_or_else(|| "Nothing to undo yet".to_string());
            if ui
                .add_enabled(
                    changes > 0 && self.turn.is_none(),
                    egui::Button::new(format!("Undo last change ({changes})")),
                )
                .on_hover_text(undo_hint)
                .clicked()
            {
                self.undo_last_change();
            }
            let mut plan_first = self.plan_first;
            ui.checkbox(&mut plan_first, "Plan first").on_hover_text(
                "The model only looks at the project and proposes a plan; nothing is changed or \
                 run until you press Execute plan.",
            );
            self.set_plan_first(plan_first);
        } else {
            theme::section_title(ui, "Chat");
            ui.weak("A plain conversation: the model cannot see your files or run commands.");
            ui.add_space(8.0);
            ui.separator();
            theme::section_title(ui, "Conversation");
        }
        ui.checkbox(&mut self.auto_compact, "Auto-compact context")
            .on_hover_text(
                "When the context passes the threshold, older messages are summarized \
                 automatically so the conversation can go on.",
            );
        if self.use_project {
            ui.checkbox(&mut self.allow_commands, "Allow run_command")
                .on_hover_text(
                    "Let the model run shell commands in the project folder. Every command still asks for approval. \
                     Set allow_run_command = true in the config to make this the default.",
                );
        }
        let web_flag = if self.use_project {
            &mut self.allow_web
        } else {
            &mut self.allow_web_chat
        };
        ui.checkbox(web_flag, "Allow web (fetch, search)")
            .on_hover_text(
                "Let the model read web pages and search the web. Every request asks for approval \
             and shows the exact address or query; local and private addresses are refused. \
             Config: chat_web_tools (Chat, on by default) and allow_web_tools (Code).",
            );
        if !self.use_project {
            ui.weak(if self.allow_web_chat {
                "The web is the only thing the model can reach."
            } else {
                "No tools at all. Turn the web on to let the model search and read pages."
            });
        }
        ui.add_space(8.0);
        ui.separator();
        theme::section_title(ui, "Slash commands");
        ui.weak("Type / in the message box for shortcuts like /review or /explain.");
        if ui.button("Edit commands...").clicked() {
            self.commands_dialog = Some(CommandsDialog::new(&self.commands));
        }
        ui.add_space(8.0);
        ui.separator();
        self.appearance_ui(ui);
        ui.add_space(8.0);
        ui.separator();
        ui.weak(format!("Config: {}", home_relative(&self.config_path)));
    }

    /// The AGENTS.md line of the sidebar: what is loaded, or how to create it.
    fn instructions_ui(&mut self, ui: &mut egui::Ui) {
        match &self.instructions {
            Some(i) => {
                let size = format!("{:.1} KB", i.file_bytes as f64 / 1024.0);
                let preview: String = i.text.chars().take(400).collect();
                ui.weak(format!("{} loaded ({size})", i.file_name))
                    .on_hover_text(format!(
                        "Added to the system prompt of every message:\n\n{preview}"
                    ));
                if i.truncated {
                    ui.colored_label(
                        theme::WARN,
                        "Too long for this model's window: only the start is used",
                    );
                }
            }
            None => {
                ui.weak("No AGENTS.md in this folder");
                if ui
                    .small_button("Create AGENTS.md")
                    .on_hover_text("A starter file with project instructions for the model")
                    .clicked()
                {
                    self.create_instructions_file();
                }
            }
        }
    }

    /// The "Files" section of the Code panel.
    fn files_ui(&mut self, ui: &mut egui::Ui) {
        let root = PathBuf::from(self.project_dir.trim());
        let marks = self.touch_marks(&root);
        let mut clicked = None;
        egui::CollapsingHeader::new("Files")
            .default_open(true)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if ui.small_button("Refresh").clicked() {
                        self.file_tree.clear();
                    }
                    ui.weak("click a file to attach it");
                });
                egui::ScrollArea::vertical()
                    .id_salt("file_tree")
                    .max_height(280.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        clicked = files::show(ui, &mut self.file_tree, &root, &marks);
                    });
                if !marks.is_empty() {
                    ui.weak("(edited) / (read): what the model did in this chat");
                }
            });
        if let Some(path) = clicked {
            self.add_attachments(&[path]);
        }
    }
}

/// A combo box with the installed fonts. `chosen` holds the file path, `None` = built-in.
fn font_picker(
    ui: &mut egui::Ui,
    label: &str,
    id: &str,
    list: &[FontEntry],
    chosen: &mut Option<String>,
    code: bool,
) {
    let current = chosen
        .as_deref()
        .and_then(|c| list.iter().find(|f| f.path.to_string_lossy() == c))
        .map(|f| f.family.clone())
        .or_else(|| chosen.as_ref().map(|c| format!("(missing) {c}")))
        .unwrap_or_else(|| "Built-in".to_string());
    ui.horizontal(|ui| {
        ui.label(label);
        egui::ComboBox::from_id_salt(id)
            .selected_text(current)
            .width(150.0)
            .show_ui(ui, |ui| {
                ui.selectable_value(chosen, None, "Built-in");
                for f in list.iter().filter(|f| f.monospace || !code) {
                    ui.selectable_value(
                        chosen,
                        Some(f.path.to_string_lossy().into_owned()),
                        &f.family,
                    );
                }
            });
    });
}

/// `~/...` for a path inside the home folder (shorter to read), else the path.
fn home_relative(path: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if !rest.as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}
