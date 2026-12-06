//! Tests of the Settings window.

use super::providers::{new_provider, unique_name};
use super::*;
use crate::config::DEFAULT_CONFIG_TOML;
use crate::config::ModelConfig;

fn dialog() -> SettingsDialog {
    let config = Config::parse(DEFAULT_CONFIG_TOML).expect("default config");
    SettingsDialog::new(&config, HashMap::new())
}

#[test]
fn an_untouched_dialog_reproduces_the_config() {
    let config = Config::parse(DEFAULT_CONFIG_TOML).expect("default config");
    let built = dialog().build_config().expect("valid");
    assert_eq!(built, config);
}

#[test]
fn text_buffers_are_turned_into_autostart_settings() {
    let mut d = dialog();
    d.edits[1].autostart_on = true;
    d.edits[1].command = " llama-server ".into();
    d.edits[1].args = "-m\n/models/my model.gguf\n\n-c\n16384\n".into();
    d.edits[1].env = "HSA_OVERRIDE_GFX_VERSION=11.0.0\n".into();
    let built = d.build_config().expect("valid");
    let auto = built.providers[1].autostart.as_ref().expect("autostart");
    assert_eq!(auto.command, "llama-server");
    assert_eq!(auto.args, ["-m", "/models/my model.gguf", "-c", "16384"]);
    assert_eq!(auto.env["HSA_OVERRIDE_GFX_VERSION"], "11.0.0");

    d.edits[1].autostart_on = false;
    assert!(
        d.build_config().expect("valid").providers[1]
            .autostart
            .is_none()
    );
}

#[test]
fn bad_input_is_reported_instead_of_saved() {
    let mut d = dialog();
    d.edits[0].api_key_env = "sk-live-0123456789".into();
    assert!(
        d.build_config()
            .expect_err("a key is refused")
            .contains("NAME of an environment variable")
    );
    d.edits[0].api_key_env = "MY_KEY".into();
    assert!(d.build_config().is_ok());

    d.draft.providers[1].name = d.draft.providers[0].name.clone();
    assert!(
        d.build_config()
            .expect_err("duplicate")
            .contains("duplicate")
    );
    d.draft.providers[1].name = "llama".into();

    d.draft.providers[1].base_url = "localhost:8080".into();
    assert!(d.build_config().expect_err("url").contains("http"));
    d.draft.providers[1].base_url = "http://localhost:8080".into();

    d.edits[0].autostart_on = true;
    d.edits[0].command = "ollama".into();
    d.edits[0].env = "NOT A PAIR".into();
    assert!(d.build_config().expect_err("env").contains("NAME=value"));
    d.edits[0].env = "bad name=1".into();
    assert!(
        d.build_config()
            .expect_err("env")
            .contains("not a valid environment variable")
    );
}

#[test]
fn empty_model_overrides_and_prompt_are_dropped() {
    let mut d = dialog();
    d.draft.providers[0].models.push(ModelConfig {
        id: "  ".into(),
        context_tokens: None,
        supports_native_tools: true,
        text_tool_calls: false,
    });
    d.system_prompt = "   ".into();
    let built = d.build_config().expect("valid");
    assert!(built.providers[0].models.is_empty());
    assert_eq!(built.settings.system_prompt, None);
    d.system_prompt = "Answer briefly.".into();
    assert_eq!(
        d.build_config()
            .expect("valid")
            .settings
            .system_prompt
            .as_deref(),
        Some("Answer briefly.")
    );
}

#[test]
fn new_providers_get_unique_names() {
    let config = Config::parse(DEFAULT_CONFIG_TOML).expect("default config");
    assert_eq!(unique_name("ollama", &config.providers), "ollama-2");
    assert_eq!(unique_name("fresh", &config.providers), "fresh");
    assert_eq!(unique_name("", &config.providers), "server");
    let p = new_provider(&config.providers);
    assert_eq!(p.name, "server");
    assert!(p.discover_models);
    let mut all = config.providers.clone();
    all.push(p);
    assert_eq!(new_provider(&all).name, "server-2");
}

#[test]
fn candidate_servers_are_unique_and_cover_the_usual_suspects() {
    let list = candidate_servers();
    let urls: Vec<&str> = list.iter().map(|f| f.base_url.as_str()).collect();
    assert!(urls.contains(&"http://127.0.0.1:11434/v1"));
    assert!(urls.contains(&"http://127.0.0.1:8080"));
    let unique: std::collections::HashSet<_> = urls.iter().collect();
    assert_eq!(unique.len(), urls.len());
}

#[test]
fn env_lines_are_parsed_strictly() {
    let env = parse_env("A=1\n\n B = two words \n").expect("valid");
    assert_eq!(env["A"], "1");
    assert_eq!(env["B"], "two words");
    assert!(parse_env("no equals sign").is_err());
    assert!(parse_env("1X=1").is_err());
}

/// Runs one headless egui frame with the dialog open.
fn frame(ctx: &egui::Context, dialog: &mut SettingsDialog) -> Action {
    let mut action = Action::None;
    let input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(1300.0, 950.0),
        )),
        ..Default::default()
    };
    let mut output = ctx.run_ui(input, |ui| action = dialog.show(&ui.ctx().clone()));
    output.textures_delta.clear(); // nothing is painted in a test
    action
}

#[test]
fn every_tab_and_form_state_renders_without_panicking() {
    let ctx = egui::Context::default();
    let mut d = SettingsDialog::new(
        &Config::parse(DEFAULT_CONFIG_TOML).expect("default config"),
        HashMap::from([(
            "ollama".to_string(),
            vec!["qwen3-coder:30b".to_string(), "llama3:8b".to_string()],
        )]),
    );
    assert_eq!(frame(&ctx, &mut d), Action::None);

    d.tab = Tab::Providers;
    for selected in 0..2 {
        d.selected = selected;
        assert_eq!(frame(&ctx, &mut d), Action::None);
    }

    // Autostart section, model overrides, an invalid key name and an error message.
    d.selected = 0;
    d.edits[0].autostart_on = true;
    d.edits[0].command = "ollama".into();
    d.edits[0].api_key_env = "not a name".into();
    d.draft.providers[0].models.push(ModelConfig {
        id: "qwen3-coder:30b".into(),
        context_tokens: Some(8192),
        supports_native_tools: true,
        text_tool_calls: true,
    });
    d.error = Some("something is wrong".into());
    assert_eq!(frame(&ctx, &mut d), Action::None);

    // Detection states of the left column.
    d.detect = Detect::Running;
    assert_eq!(frame(&ctx, &mut d), Action::None);
    d.set_found(vec![Found {
        label: "Ollama".into(),
        base_url: "http://127.0.0.1:11434/v1".into(),
    }]);
    assert_eq!(frame(&ctx, &mut d), Action::None);
    d.set_found(vec![]);
    assert_eq!(frame(&ctx, &mut d), Action::None);

    // A selection that points past the end is repaired, an empty list does not panic.
    d.selected = 99;
    assert_eq!(frame(&ctx, &mut d), Action::None);
    assert_eq!(d.selected, 1);
    d.draft.providers.clear();
    d.edits.clear();
    assert_eq!(frame(&ctx, &mut d), Action::None);

    d.tab = Tab::General;
    assert_eq!(frame(&ctx, &mut d), Action::None);
}
