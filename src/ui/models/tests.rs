//! Tests of the Models window.

use super::pull::format_duration;
use super::*;
use crate::providers::ollama::{InstalledModel, LoadedModel};

fn state() -> PullState {
    PullState::new(1, 0, "m:1b".into(), CancellationToken::new())
}

#[test]
fn sizes_and_durations_read_naturally() {
    assert_eq!(format_bytes(0), "0 B");
    assert_eq!(format_bytes(1023), "1023 B");
    assert_eq!(format_bytes(1024), "1.0 KB");
    assert_eq!(format_bytes(18_556_700_761), "17.3 GB");
    assert_eq!(format_duration(Duration::from_secs(9)), "9 s");
    assert_eq!(format_duration(Duration::from_secs(75)), "1 min 15 s");
    assert_eq!(format_duration(Duration::from_secs(3725)), "1 h 2 min");
}

#[test]
fn speed_and_eta_follow_the_download() {
    let mut p = state();
    let t0 = Instant::now();
    p.update_at(
        t0,
        "pulling aa".into(),
        Some("aa".into()),
        0,
        10_000_000_000,
    );
    assert_eq!(p.fraction(), Some(0.0));
    assert!(p.eta().is_none(), "no speed measured yet");

    // Within a second the speed is not recomputed (no jitter).
    p.update_at(
        t0 + Duration::from_millis(300),
        "pulling aa".into(),
        Some("aa".into()),
        50_000_000,
        10_000_000_000,
    );
    assert_eq!(p.speed, 0.0);

    // After two seconds: 200 MB in 2 s = 100 MB/s; 9.8 GB left -> ~98 s.
    p.update_at(
        t0 + Duration::from_secs(2),
        "pulling aa".into(),
        Some("aa".into()),
        200_000_000,
        10_000_000_000,
    );
    assert!((p.speed - 100_000_000.0).abs() < 1.0, "{}", p.speed);
    let eta = p.eta().expect("eta").as_secs();
    assert!((97..=99).contains(&eta), "{eta}");
    assert!((p.fraction().expect("fraction") - 0.02).abs() < 1e-6);
}

#[test]
fn a_new_layer_restarts_the_measurement() {
    let mut p = state();
    let t0 = Instant::now();
    p.update_at(t0, "pulling aa".into(), Some("aa".into()), 0, 100);
    p.update_at(
        t0 + Duration::from_secs(2),
        "pulling aa".into(),
        Some("aa".into()),
        100,
        100,
    );
    assert!(p.speed > 0.0);
    p.update_at(
        t0 + Duration::from_secs(3),
        "pulling bb".into(),
        Some("bb".into()),
        0,
        5_000_000_000,
    );
    assert_eq!(
        p.speed, 0.0,
        "the speed of the previous layer is not reused"
    );
    assert!(p.eta().is_none());
    // Status-only lines (no sizes) have no fraction.
    p.update_at(
        t0 + Duration::from_secs(4),
        "verifying sha256 digest".into(),
        None,
        0,
        0,
    );
    assert_eq!(p.fraction(), None);
    assert_eq!(p.status, "verifying sha256 digest");
}

/// One headless frame of the dialog.
fn frame(dialog: &mut ModelsDialog, pull: Option<&PullState>) -> (ModelsAction, Vec<String>) {
    fn texts(shape: &egui::epaint::Shape, out: &mut Vec<String>) {
        match shape {
            egui::epaint::Shape::Text(t) => out.push(t.galley.text().to_string()),
            egui::epaint::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
            _ => {}
        }
    }
    let ctx = egui::Context::default();
    let mut action = ModelsAction::None;
    let mut painted = Vec::new();
    // A new egui window paints nothing in its first (measuring) frame.
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 900.0),
            )),
            ..Default::default()
        };
        action = ModelsAction::None;
        let mut output = ctx.run_ui(input, |ui| action = dialog.show(&ui.ctx().clone(), pull));
        output.textures_delta.clear();
        painted.clear();
        for clipped in &output.shapes {
            texts(&clipped.shape, &mut painted);
        }
    }
    (action, painted)
}

fn ready_dialog() -> ModelsDialog {
    let mut d = ModelsDialog::new(0, "ollama".into());
    d.info = InfoState::Ready(OllamaInfo {
        version: "0.40.15".into(),
        installed: vec![InstalledModel {
            name: "qwen3-coder:30b".into(),
            size_bytes: 18_556_700_761,
            parameter_size: "30.5B".into(),
            quantization: "Q4_K_M".into(),
        }],
        loaded: vec![LoadedModel {
            name: "qwen3-coder:30b".into(),
            size_bytes: 19_000_417_320,
            vram_bytes: 19_000_417_320,
            context_tokens: Some(8192),
        }],
    });
    d
}

#[test]
fn every_state_of_the_window_renders() {
    let mut d = ModelsDialog::new(0, "ollama".into());
    let (_, painted) = frame(&mut d, None);
    assert!(
        painted.iter().any(|t| t.contains("Asking the server")),
        "{painted:?}"
    );

    d.info = InfoState::NotOllama;
    let (_, painted) = frame(&mut d, None);
    assert!(
        painted.iter().any(|t| t.contains("is not Ollama")),
        "{painted:?}"
    );

    d.info = InfoState::Failed("cannot connect".into());
    let (_, painted) = frame(&mut d, None);
    assert!(painted.iter().any(|t| t == "cannot connect"));
    assert!(painted.iter().any(|t| t == "Try again"));

    let mut d = ready_dialog();
    let (action, painted) = frame(&mut d, None);
    assert_eq!(action, ModelsAction::None);
    for wanted in [
        "Download a model",
        "qwen3-coder:30b",
        "30.5B",
        "Q4_K_M",
        "17.3 GB",
        "in memory",
        "Ollama 0.40.15",
    ] {
        assert!(
            painted.iter().any(|t| t == wanted),
            "missing {wanted:?} in {painted:?}"
        );
    }
    for example in SUGGESTIONS {
        assert!(
            painted.iter().any(|t| t == example),
            "missing example {example}"
        );
    }
}

#[test]
fn progress_error_and_finished_banners_are_shown() {
    let mut d = ready_dialog();
    let mut p = state();
    let t0 = Instant::now();
    p.update_at(t0, "pulling aa".into(), Some("aa".into()), 0, 4_000_000_000);
    p.update_at(
        t0 + Duration::from_secs(2),
        "pulling aa".into(),
        Some("aa".into()),
        400_000_000,
        4_000_000_000,
    );
    let (_, painted) = frame(&mut d, Some(&p));
    assert!(
        painted.iter().any(|t| t == "Downloading m:1b"),
        "{painted:?}"
    );
    assert!(
        painted
            .iter()
            .any(|t| t.contains("381.5 MB / 3.7 GB") && t.contains("/s") && t.contains("left")),
        "{painted:?}"
    );
    assert!(painted.iter().any(|t| t == "Cancel"));

    d.error = Some("pull model manifest: file does not exist".into());
    let (_, painted) = frame(&mut d, None);
    assert!(painted.iter().any(|t| t.contains("Download failed")));
    assert!(
        painted
            .iter()
            .any(|t| t.contains("not in the Ollama library"))
    );

    d.error = None;
    d.finished = Some("llama3.1:8b".into());
    let (_, painted) = frame(&mut d, None);
    assert!(painted.iter().any(|t| t == "llama3.1:8b is ready."));
    assert!(painted.iter().any(|t| t == "Use it now"));
}

/// A dialog on a persistent egui context, for tests that click.
struct Session {
    ctx: egui::Context,
}

impl Session {
    fn new() -> Self {
        Self {
            ctx: egui::Context::default(),
        }
    }

    /// Runs one frame; returns the action and every painted text with its
    /// centre point.
    fn run(
        &self,
        dialog: &mut ModelsDialog,
        events: Vec<egui::Event>,
    ) -> (ModelsAction, Vec<(String, egui::Pos2)>) {
        fn texts(shape: &egui::epaint::Shape, out: &mut Vec<(String, egui::Pos2)>) {
            match shape {
                egui::epaint::Shape::Text(t) => {
                    let centre = t.pos + t.galley.size() / 2.0;
                    out.push((t.galley.text().to_string(), centre));
                }
                egui::epaint::Shape::Vec(v) => v.iter().for_each(|s| texts(s, out)),
                _ => {}
            }
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 900.0),
            )),
            events,
            ..Default::default()
        };
        let mut action = ModelsAction::None;
        let mut output = self
            .ctx
            .run_ui(input, |ui| action = dialog.show(&ui.ctx().clone(), None));
        output.textures_delta.clear();
        let mut painted = Vec::new();
        for clipped in &output.shapes {
            texts(&clipped.shape, &mut painted);
        }
        (action, painted)
    }

    fn settle(&self, dialog: &mut ModelsDialog) -> Vec<(String, egui::Pos2)> {
        self.run(dialog, vec![]);
        self.run(dialog, vec![]).1
    }

    /// Clicks the centre of the painted text `label`; returns the action.
    fn click(&self, dialog: &mut ModelsDialog, label: &str) -> ModelsAction {
        let painted = self.settle(dialog);
        let (_, pos) = painted
            .iter()
            .find(|(t, _)| t == label)
            .unwrap_or_else(|| panic!("no {label:?} in {painted:?}"))
            .clone();
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.run(dialog, vec![egui::Event::PointerMoved(pos)]);
        self.run(dialog, vec![button(true)]);
        self.run(dialog, vec![button(false)]).0
    }
}

#[test]
fn deleting_asks_first_and_only_the_confirmation_deletes() {
    let session = Session::new();
    let mut d = ready_dialog();
    let names = |painted: &[(String, egui::Pos2)]| {
        painted.iter().map(|(t, _)| t.clone()).collect::<Vec<_>>()
    };

    // Nothing is asked until the button is pressed.
    let shown = names(&session.settle(&mut d));
    assert!(shown.contains(&"Delete".to_string()), "{shown:?}");
    assert!(!shown.iter().any(|t| t.contains("Delete from disk")));

    // The first click only asks.
    assert_eq!(session.click(&mut d, "Delete"), ModelsAction::None);
    let shown = names(&session.settle(&mut d));
    assert!(
        shown.contains(&"Delete from disk?".to_string()),
        "{shown:?}"
    );

    // "Keep" withdraws the question without deleting.
    assert_eq!(session.click(&mut d, "Keep"), ModelsAction::None);
    let shown = names(&session.settle(&mut d));
    assert!(!shown.iter().any(|t| t.contains("Delete from disk")));

    // Ask again and confirm: now the action is emitted, once.
    session.click(&mut d, "Delete");
    assert_eq!(
        session.click(&mut d, "Yes, delete"),
        ModelsAction::Delete("qwen3-coder:30b".into())
    );
    let shown = names(&session.settle(&mut d));
    assert!(!shown.iter().any(|t| t.contains("Delete from disk")));
}

#[test]
fn a_running_deletion_and_its_outcome_are_shown() {
    let session = Session::new();
    let mut d = ready_dialog();
    d.deleting = Some("qwen3-coder:30b".into());
    let shown: Vec<String> = session.settle(&mut d).into_iter().map(|(t, _)| t).collect();
    assert!(shown.contains(&"Deleting...".to_string()), "{shown:?}");
    assert!(
        !shown.contains(&"Delete".to_string()),
        "no second delete while one runs"
    );

    d.deleting = None;
    d.deleted = Some("old:1b".into());
    d.delete_error = Some("disk is read-only".into());
    let shown: Vec<String> = session.settle(&mut d).into_iter().map(|(t, _)| t).collect();
    assert!(
        shown.iter().any(|t| t.contains("old:1b was deleted")),
        "{shown:?}"
    );
    assert!(
        shown
            .iter()
            .any(|t| t.contains("Delete failed: disk is read-only"))
    );
}

fn two_loaded_dialog() -> ModelsDialog {
    let mut d = ready_dialog();
    if let InfoState::Ready(info) = &mut d.info {
        info.loaded = vec![
            LoadedModel {
                name: "qwen3-coder:30b".into(),
                size_bytes: 19_000_417_320,
                vram_bytes: 19_000_417_320,
                context_tokens: Some(8192),
            },
            LoadedModel {
                name: "gemma3:12b".into(),
                size_bytes: 10_000_000_000,
                vram_bytes: 6_000_000_000,
                context_tokens: None,
            },
        ];
    }
    d
}

#[test]
fn placement_says_where_a_model_sits_and_flags_the_slow_cases() {
    let model = |size, vram| LoadedModel {
        name: "m".into(),
        size_bytes: size,
        vram_bytes: vram,
        context_tokens: None,
    };
    assert_eq!(
        placement(&model(8_000_000_000, 8_000_000_000)),
        ("video memory (GPU)".into(), false)
    );
    let (text, slow) = placement(&model(8_000_000_000, 0));
    assert!(slow && text.contains("CPU"), "{text}");
    let (text, slow) = placement(&model(10_000_000_000, 6_000_000_000));
    assert!(
        slow && text.contains("5.6 GB GPU") && text.contains("3.7 GB RAM"),
        "{text}"
    );
    assert_eq!(placement(&model(0, 0)), (String::new(), false));
}

#[test]
fn the_memory_section_lists_loaded_models_with_sizes_and_unload_buttons() {
    let session = Session::new();
    let mut d = two_loaded_dialog();
    let shown: Vec<String> = session.settle(&mut d).into_iter().map(|(t, _)| t).collect();
    assert!(shown.contains(&"In memory".to_string()), "{shown:?}");
    assert!(shown.iter().any(|t| t.contains("in total")), "{shown:?}");
    assert!(shown.contains(&"17.7 GB".to_string()), "{shown:?}");
    assert!(shown.contains(&"8192 tokens".to_string()), "{shown:?}");
    assert!(shown.iter().any(|t| t.contains("partly CPU")), "{shown:?}");
    assert_eq!(shown.iter().filter(|t| *t == "Unload").count(), 2);

    // Nothing loaded: a hint instead of an empty table.
    let mut empty = ready_dialog();
    if let InfoState::Ready(info) = &mut empty.info {
        info.loaded.clear();
    }
    let shown: Vec<String> = session
        .settle(&mut empty)
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert!(
        shown.iter().any(|t| t.starts_with("No model is loaded")),
        "{shown:?}"
    );
    assert!(!shown.contains(&"Unload".to_string()));
}

#[test]
fn unload_emits_the_models_name_once_and_shows_progress_and_errors() {
    let session = Session::new();
    let mut d = two_loaded_dialog();
    // The first Unload button belongs to the first loaded model.
    assert_eq!(
        session.click(&mut d, "Unload"),
        ModelsAction::Unload("qwen3-coder:30b".into())
    );

    d.unloading = Some("qwen3-coder:30b".into());
    let shown: Vec<String> = session.settle(&mut d).into_iter().map(|(t, _)| t).collect();
    assert!(shown.contains(&"Unloading...".to_string()), "{shown:?}");
    assert_eq!(
        shown.iter().filter(|t| *t == "Unload").count(),
        1,
        "the other row stays clickable only after this one is done: {shown:?}"
    );

    d.unloading = None;
    d.unload_error = Some("server busy".into());
    let shown: Vec<String> = session.settle(&mut d).into_iter().map(|(t, _)| t).collect();
    assert!(
        shown.iter().any(|t| t == "Unload failed: server busy"),
        "{shown:?}"
    );
}
