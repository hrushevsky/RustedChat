//! The Providers tab: the list of servers and the form for one of them.

use std::collections::BTreeMap;

use crate::config::{ModelConfig, ProviderConfig, ProviderKind, is_env_var_name};

use super::*;

/// Text buffers for the fields that are not plain values in the config.
#[derive(Debug, Clone, Default)]
pub(super) struct ProviderEdit {
    pub(super) api_key_env: String,
    pub(super) autostart_on: bool,
    pub(super) command: String,
    /// One argument per line.
    pub(super) args: String,
    /// One `NAME=value` per line.
    pub(super) env: String,
    pub(super) ready_timeout_secs: u64,
}

impl ProviderEdit {
    pub(super) fn from(p: &ProviderConfig) -> Self {
        let auto = p.autostart.clone();
        Self {
            api_key_env: p.api_key_env.clone().unwrap_or_default(),
            autostart_on: auto.is_some(),
            command: auto.as_ref().map(|a| a.command.clone()).unwrap_or_default(),
            args: auto.as_ref().map(|a| a.args.join("\n")).unwrap_or_default(),
            env: auto
                .as_ref()
                .map(|a| {
                    a.env
                        .iter()
                        .map(|(k, v)| format!("{k}={v}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_default(),
            ready_timeout_secs: auto.map(|a| a.ready_timeout_secs).unwrap_or(120),
        }
    }
}

/// `NAME=value` lines; blank lines are skipped.
pub(super) fn parse_env(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut env = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|l| !l.is_empty()) {
        let Some((key, value)) = line.split_once('=') else {
            return Err(format!(
                "environment line '{line}' must look like NAME=value"
            ));
        };
        let key = key.trim();
        if !is_env_var_name(key) {
            return Err(format!("'{key}' is not a valid environment variable name"));
        }
        env.insert(key.to_string(), value.trim().to_string());
    }
    Ok(env)
}

/// `base`, `base-2`, `base-3`, ... whichever is not taken.
pub(super) fn unique_name(base: &str, existing: &[ProviderConfig]) -> String {
    let base = if base.is_empty() { "server" } else { base };
    let taken = |n: &str| existing.iter().any(|p| p.name == n);
    if !taken(base) {
        return base.to_string();
    }
    (2..)
        .map(|i| format!("{base}-{i}"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| base.to_string())
}

pub(super) fn new_provider(existing: &[ProviderConfig]) -> ProviderConfig {
    ProviderConfig {
        name: unique_name("server", existing),
        kind: ProviderKind::OpenAi,
        base_url: "http://127.0.0.1:8080".into(),
        api_key_env: None,
        discover_models: true,
        default_context_tokens: 8192,
        request_timeout_secs: 300,
        autostart: None,
        models: Vec::new(),
    }
}

/// Well-known local server addresses to probe, including `OLLAMA_HOST`.
pub fn candidate_servers() -> Vec<Found> {
    let found = |label: &str, base_url: &str| Found {
        label: label.to_string(),
        base_url: base_url.to_string(),
    };
    let mut list = Vec::new();
    if let Some(host) = std::env::var("OLLAMA_HOST")
        .ok()
        .filter(|h| !h.trim().is_empty())
    {
        let host = host
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        let host = host.trim_end_matches('/');
        let host = if host.contains(':') {
            host.to_string()
        } else {
            format!("{host}:11434")
        };
        list.push(found("Ollama", &format!("http://{host}/v1")));
    }
    list.push(found("Ollama", "http://127.0.0.1:11434/v1"));
    // Docker's default bridge gateway: Ollama on the host, seen from a container.
    list.push(found("Ollama", "http://172.17.0.1:11434/v1"));
    list.push(found("llama.cpp", "http://127.0.0.1:8080"));
    list.push(found("LM Studio", "http://127.0.0.1:1234/v1"));
    // Keep the first entry per address.
    let mut seen = std::collections::HashSet::new();
    list.retain(|f| seen.insert(f.base_url.clone()));
    list
}

impl SettingsDialog {
    /// Returns true when "Detect servers" was pressed.
    pub(super) fn providers_tab(&mut self, ui: &mut egui::Ui) -> bool {
        let mut detect_clicked = false;
        let mut to_add: Option<ProviderConfig> = None;
        ui.horizontal_top(|ui| {
            // ---- list ----
            ui.vertical(|ui| {
                ui.set_width(210.0);
                for (i, p) in self.draft.providers.iter().enumerate() {
                    let label = if p.name.trim().is_empty() {
                        "(unnamed)"
                    } else {
                        p.name.as_str()
                    };
                    ui.selectable_value(&mut self.selected, i, label);
                }
                ui.add_space(6.0);
                if ui.button("+ Add provider").clicked() {
                    to_add = Some(new_provider(&self.draft.providers));
                }
                ui.add_space(8.0);
                ui.separator();
                ui.label(RichText::new("Local servers").strong());
                match &self.detect {
                    Detect::Idle => {
                        if ui.button("Detect running servers").clicked() {
                            detect_clicked = true;
                        }
                    }
                    Detect::Running => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.weak("Looking...");
                        });
                    }
                    Detect::Found(found) => {
                        let known: Vec<&str> = self
                            .draft
                            .providers
                            .iter()
                            .map(|p| p.base_url.as_str())
                            .collect();
                        let fresh: Vec<&Found> = found
                            .iter()
                            .filter(|f| !known.contains(&f.base_url.as_str()))
                            .collect();
                        if found.is_empty() {
                            ui.weak("No server answered on the usual addresses.");
                        } else if fresh.is_empty() {
                            ui.weak("All running servers are already configured.");
                        }
                        for f in fresh {
                            ui.label(format!("{} is running at {}", f.label, f.base_url));
                            if ui.button(format!("Add {}", f.label)).clicked() {
                                let mut p = new_provider(&self.draft.providers);
                                p.name = unique_name(
                                    &f.label.to_lowercase().replace(' ', "-"),
                                    &self.draft.providers,
                                );
                                p.base_url = f.base_url.clone();
                                to_add = Some(p);
                            }
                        }
                        if ui.small_button("Look again").clicked() {
                            detect_clicked = true;
                        }
                    }
                }
            });
            ui.separator();
            // ---- form ----
            ui.vertical(|ui| {
                if self.selected >= self.draft.providers.len() {
                    self.selected = self.draft.providers.len().saturating_sub(1);
                }
                if self.draft.providers.is_empty() {
                    ui.weak("No providers. Add one on the left.");
                    return;
                }
                self.provider_form(ui);
            });
        });
        if detect_clicked {
            self.detect = Detect::Running;
        }
        if let Some(p) = to_add {
            self.edits.push(ProviderEdit::from(&p));
            self.draft.providers.push(p);
            self.selected = self.draft.providers.len() - 1;
            self.error = None;
        }
        detect_clicked
    }

    fn provider_form(&mut self, ui: &mut egui::Ui) {
        let i = self.selected;
        let discovered: Vec<String> = self
            .discovered
            .get(&self.draft.providers[i].name)
            .cloned()
            .unwrap_or_default();
        let remove;
        {
            let p = &mut self.draft.providers[i];
            let edit = &mut self.edits[i];

            egui::Grid::new(("provider_grid", i)).num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label("Name");
                ui.add(egui::TextEdit::singleline(&mut p.name).desired_width(280.0));
                ui.end_row();

                ui.label("Address");
                ui.add(
                    egui::TextEdit::singleline(&mut p.base_url)
                        .desired_width(280.0)
                        .hint_text("http://127.0.0.1:11434/v1"),
                );
                ui.end_row();

                ui.label("Type");
                ui.weak(match p.kind {
                    ProviderKind::OpenAi => "OpenAI-compatible (Ollama, llama.cpp, LM Studio, OpenRouter, ...)",
                    ProviderKind::Anthropic => "Anthropic (not supported yet)",
                });
                ui.end_row();

                ui.label("Default context");
                ui.horizontal(|ui| {
                    ui.add(
                        egui::DragValue::new(&mut p.default_context_tokens)
                            .range(512..=4_000_000)
                            .speed(256.0)
                            .suffix(" tokens"),
                    );
                    ui.weak("used when the server cannot report its window");
                });
                ui.end_row();

                ui.label("Models");
                ui.checkbox(&mut p.discover_models, "Ask the server which models it has");
                ui.end_row();

                ui.label("API key variable");
                ui.vertical(|ui| {
                    ui.add(
                        egui::TextEdit::singleline(&mut edit.api_key_env)
                            .desired_width(280.0)
                            .hint_text("empty for local servers"),
                    );
                    let name = edit.api_key_env.trim();
                    if !name.is_empty() && !is_env_var_name(name) {
                        ui.colored_label(
                            crate::ui::theme::ERROR,
                            "Enter the NAME of an environment variable, never the key itself.",
                        );
                    } else {
                        ui.weak("Name of an environment variable that holds the key, e.g. OPENROUTER_API_KEY.");
                    }
                });
                ui.end_row();

                ui.label("Request timeout");
                ui.add(egui::DragValue::new(&mut p.request_timeout_secs).range(5..=3600).suffix(" s"));
                ui.end_row();
            });

            ui.add_space(8.0);
            ui.separator();
            ui.checkbox(
                &mut edit.autostart_on,
                "Start this server automatically when it is not running",
            );
            if edit.autostart_on {
                egui::Grid::new(("autostart_grid", i))
                    .num_columns(2)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("Command");
                        ui.add(
                            egui::TextEdit::singleline(&mut edit.command)
                                .desired_width(280.0)
                                .hint_text("ollama  or  llama-server"),
                        );
                        ui.end_row();
                        ui.label("Arguments");
                        ui.add(
                            egui::TextEdit::multiline(&mut edit.args)
                                .desired_rows(3)
                                .desired_width(280.0)
                                .hint_text("one per line, e.g.\nserve"),
                        );
                        ui.end_row();
                        ui.label("Environment");
                        ui.add(
                            egui::TextEdit::multiline(&mut edit.env)
                                .desired_rows(2)
                                .desired_width(280.0)
                                .hint_text("NAME=value, one per line"),
                        );
                        ui.end_row();
                        ui.label("Wait up to");
                        ui.add(
                            egui::DragValue::new(&mut edit.ready_timeout_secs)
                                .range(1..=3600)
                                .suffix(" s"),
                        );
                        ui.end_row();
                    });
                if edit.command.trim() == "ollama" {
                    ui.weak("For Ollama the address and the context size above are passed to the server automatically.");
                }
            }

            ui.add_space(8.0);
            ui.separator();
            ui.label(RichText::new("Per-model settings").strong());
            ui.weak("Only needed to override something. Context 0 = use the server's real window or the default above.");
            let mut remove_model = None;
            for (mi, m) in p.models.iter_mut().enumerate() {
                ui.horizontal_wrapped(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut m.id).desired_width(200.0).hint_text("model name"));
                    let mut ctx_tokens = m.context_tokens.unwrap_or(0);
                    ui.add(
                        egui::DragValue::new(&mut ctx_tokens)
                            .range(0..=4_000_000)
                            .speed(256.0)
                            .suffix(" ctx"),
                    );
                    m.context_tokens = (ctx_tokens > 0).then_some(ctx_tokens);
                    ui.checkbox(&mut m.supports_native_tools, "native tools")
                        .on_hover_text("Send the `tools` field. Turn off for models whose template has no tool support.");
                    ui.checkbox(&mut m.text_tool_calls, "text tool calls")
                        .on_hover_text("Also detect tool calls the model prints as JSON text (e.g. Qwen2.5-Coder).");
                    if ui.small_button("Remove").clicked() {
                        remove_model = Some(mi);
                    }
                });
            }
            if let Some(mi) = remove_model {
                p.models.remove(mi);
            }
            ui.horizontal(|ui| {
                let addable: Vec<&String> = discovered
                    .iter()
                    .filter(|d| !p.models.iter().any(|m| &m.id == *d))
                    .collect();
                if !addable.is_empty() {
                    egui::ComboBox::from_id_salt(("add_model", i))
                        .selected_text("Add settings for a model...")
                        .show_ui(ui, |ui| {
                            for d in addable {
                                if ui.selectable_label(false, d).clicked() {
                                    p.models.push(ModelConfig {
                                        id: d.clone(),
                                        context_tokens: None,
                                        supports_native_tools: true,
                                        text_tool_calls: false,
                                    });
                                }
                            }
                        });
                }
                if ui.button("+ Other model").clicked() {
                    p.models.push(ModelConfig {
                        id: String::new(),
                        context_tokens: None,
                        supports_native_tools: true,
                        text_tool_calls: false,
                    });
                }
            });

            ui.add_space(10.0);
            ui.separator();
            remove = ui
                .add_enabled(
                    self.draft.providers.len() > 1,
                    egui::Button::new("Remove this provider"),
                )
                .on_disabled_hover_text("At least one provider is needed")
                .clicked();
        }
        if remove {
            self.draft.providers.remove(i);
            self.edits.remove(i);
            self.selected = self.selected.saturating_sub(1);
        }
    }
}
