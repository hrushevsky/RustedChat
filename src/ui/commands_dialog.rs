//! The window for editing the slash commands (names and prompts).

use egui::RichText;

use crate::commands::{self, SlashCommand};

/// What the user asked for; handled by the caller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    None,
    Save,
    Cancel,
}

pub struct CommandsDialog {
    pub list: Vec<SlashCommand>,
}

impl CommandsDialog {
    pub fn new(current: &[SlashCommand]) -> Self {
        Self {
            list: current.to_vec(),
        }
    }

    pub fn show(&mut self, ctx: &egui::Context) -> Action {
        let mut action = Action::None;
        let mut open = true;
        egui::Window::new("Slash commands")
            .open(&mut open)
            .default_width(520.0)
            .default_height(480.0)
            .collapsible(false)
            .show(ctx, |ui| {
                ui.weak(
                    "Type /name and some text in the message box, then Enter. The prompt is \
                     sent with {args} replaced by that text (or the text added at the end if \
                     the prompt has no {args}). /help lists the commands.",
                );
                ui.add_space(6.0);
                let problems = commands::problems(&self.list);
                let mut remove = None;
                egui::ScrollArea::vertical()
                    .id_salt("commands_scroll")
                    .max_height(ui.available_height() - 70.0)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (i, c) in self.list.iter_mut().enumerate() {
                            ui.push_id(i, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label("/");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut c.name)
                                            .desired_width(160.0)
                                            .char_limit(commands::MAX_NAME_CHARS * 2),
                                    );
                                    if ui.button("Delete").clicked() {
                                        remove = Some(i);
                                    }
                                });
                                ui.add(
                                    egui::TextEdit::multiline(&mut c.prompt)
                                        .desired_rows(3)
                                        .desired_width(f32::INFINITY),
                                );
                                ui.add_space(6.0);
                            });
                        }
                    });
                if let Some(i) = remove {
                    self.list.remove(i);
                }
                for p in &problems {
                    ui.colored_label(super::theme::WARN, p);
                }
                ui.horizontal(|ui| {
                    if ui.button("Add command").clicked() {
                        self.list.push(SlashCommand {
                            name: String::new(),
                            prompt: "{args}".into(),
                        });
                    }
                    if ui
                        .button("Reset to defaults")
                        .on_hover_text("Replaces the list with the built-in commands")
                        .clicked()
                    {
                        self.list = commands::defaults();
                    }
                });
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            problems.is_empty(),
                            egui::Button::new(RichText::new("Save").strong()),
                        )
                        .clicked()
                    {
                        action = Action::Save;
                    }
                    if ui.button("Cancel").clicked() {
                        action = Action::Cancel;
                    }
                });
            });
        if !open {
            action = Action::Cancel;
        }
        action
    }
}
