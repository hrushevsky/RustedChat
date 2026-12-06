//! The General tab: system prompt, agent limits, voice and web options.

use super::*;

impl SettingsDialog {
    pub(super) fn general_tab(&mut self, ui: &mut egui::Ui) {
        let s = &mut self.draft.settings;
        ui.label(RichText::new("Agent").strong());
        egui::Grid::new("general_agent")
            .num_columns(2)
            .spacing([12.0, 6.0])
            .show(ui, |ui| {
                ui.label("Tool rounds per message");
                ui.add(egui::DragValue::new(&mut s.max_iterations).range(1..=200));
                ui.end_row();
                ui.label("Tool result size limit");
                ui.add(
                    egui::DragValue::new(&mut s.tool_result_budget_tokens)
                        .range(256..=64_000)
                        .speed(50.0)
                        .suffix(" tokens"),
                );
                ui.end_row();
            });
        ui.weak("Every tool result is cut to this size so a small context window is not flooded.");

        ui.add_space(10.0);
        ui.label(RichText::new("Context").strong());
        ui.checkbox(
            &mut s.auto_compact,
            "Summarize older messages automatically when the context fills up",
        );
        let mut percent = s.compact_threshold * 100.0;
        ui.horizontal(|ui| {
            ui.label("Threshold");
            ui.add(
                egui::Slider::new(&mut percent, 40.0..=95.0)
                    .suffix("%")
                    .integer(),
            );
        });
        s.compact_threshold = percent / 100.0;
        ui.weak("The context meter turns amber at this level and red at 90%.");

        ui.add_space(10.0);
        ui.label(RichText::new("Shell commands").strong());
        ui.checkbox(
            &mut s.allow_run_command,
            "Allow the model to run shell commands (each one still asks)",
        );
        ui.checkbox(
            &mut s.chat_web_tools,
            "Chat: web on from the start (each request still asks)",
        );
        ui.checkbox(
            &mut s.allow_web_tools,
            "Code: allow the model to read web pages and search the web (each request still asks)",
        );
        ui.checkbox(
            &mut s.read_links,
            "Read links I type in a message (only where the web is on)",
        );
        ui.horizontal(|ui| {
            ui.label("Search address:");
            ui.add(
                egui::TextEdit::singleline(&mut s.web_search_url)
                    .desired_width(f32::INFINITY)
                    .hint_text("https://html.duckduckgo.com/html/?q={query}"),
            );
        });
        ui.weak("The search address must contain {query}. Local and private addresses are always refused.");
        ui.horizontal(|ui| {
            ui.label("Sandbox (bubblewrap):");
            egui::ComboBox::from_id_salt("command_sandbox")
                .selected_text(s.command_sandbox.label())
                .show_ui(ui, |ui| {
                    use crate::tools::jail::SandboxMode;
                    for mode in [SandboxMode::Auto, SandboxMode::Required, SandboxMode::Off] {
                        ui.selectable_value(&mut s.command_sandbox, mode, mode.label());
                    }
                });
        });
        ui.weak(
            "auto: confine commands when bubblewrap is installed; required: refuse without it; \
             off: never. Confined commands get no environment variables and only see the project.",
        );
        ui.checkbox(
            &mut s.command_network,
            "Let sandboxed commands use the network",
        );
        ui.horizontal(|ui| {
            ui.label("Kill a command after");
            ui.add(
                egui::DragValue::new(&mut s.command_timeout_secs)
                    .range(1..=3600)
                    .suffix(" s"),
            );
        });

        ui.add_space(10.0);
        ui.label(RichText::new("Voice input (Mic button)").strong());
        ui.weak(
            "Recording uses pw-record or arecord. Speech-to-text is done by a command you \
             have installed, or by a transcription server. A command wins when both are set.",
        );
        ui.horizontal(|ui| {
            ui.label("Command:");
            ui.add(
                egui::TextEdit::singleline(&mut s.voice_command)
                    .desired_width(f32::INFINITY)
                    .hint_text("whisper-cli -m ~/models/ggml-small.bin -l auto -nt -f {file}"),
            );
        });
        ui.horizontal(|ui| {
            ui.label("or server:");
            ui.add(
                egui::TextEdit::singleline(&mut s.voice_url)
                    .desired_width(f32::INFINITY)
                    .hint_text("http://127.0.0.1:8080/v1"),
            );
        });
        ui.horizontal(|ui| {
            ui.label("Model:");
            ui.add(egui::TextEdit::singleline(&mut s.voice_model).desired_width(110.0));
            ui.label("Language:");
            ui.add(
                egui::TextEdit::singleline(&mut s.voice_language)
                    .desired_width(50.0)
                    .hint_text("auto"),
            );
            ui.label("Key variable:");
            ui.add(
                egui::TextEdit::singleline(&mut s.voice_api_key_env)
                    .desired_width(130.0)
                    .hint_text("none"),
            );
        });
        ui.weak("{file} in the command is the recording. The key variable is a NAME, never the key itself.");

        ui.add_space(10.0);
        ui.label(RichText::new("System prompt").strong());
        ui.add(
            egui::TextEdit::multiline(&mut self.system_prompt)
                .desired_rows(5)
                .desired_width(f32::INFINITY)
                .hint_text("Leave empty to use the built-in prompt"),
        );
    }
}
