//! The Changes window: every file the model changed in this session, what it
//! did to it (a diff from the original to the model's last version), and a way
//! to put the file back.

use super::*;
use conversation::diff_job;
use tools::journal::FileChange;

/// One changed file as the window shows it.
struct FileView {
    abs: PathBuf,
    /// Relative to the project folder when it is inside it.
    name: String,
    diff: String,
    added: usize,
    removed: usize,
    created: bool,
    labels: Vec<String>,
    changed_since: bool,
}

/// The open Changes window. Its list is rebuilt whenever the journal changes.
pub(super) struct ChangesView {
    revision: Option<usize>,
    files: Vec<FileView>,
    /// "Revert all" was pressed once and waits for the confirmation.
    confirm_all: bool,
    /// Why the last revert did not go through.
    error: Option<String>,
}

enum ChangesAction {
    Revert(PathBuf),
    RevertAll,
    Close,
}

impl ChatApp {
    pub(super) fn open_changes(&mut self) {
        self.changes = Some(ChangesView {
            revision: None,
            files: Vec::new(),
            confirm_all: false,
            error: None,
        });
    }

    pub(super) fn handle_changes(&mut self, ctx: &egui::Context) {
        let revision = self.journal.revision();
        let root = PathBuf::from(self.project_dir.trim());
        let Some(view) = &mut self.changes else {
            return;
        };
        if view.revision != Some(revision) {
            view.files = self
                .journal
                .files()
                .into_iter()
                .map(|f| file_view(f, &root))
                .collect();
            view.revision = Some(revision);
            view.confirm_all = false;
        }
        let busy = self.turn.is_some();
        match view.show(ctx, busy) {
            None => {}
            Some(ChangesAction::Close) => self.changes = None,
            Some(ChangesAction::Revert(abs)) => self.revert_files(&[abs]),
            Some(ChangesAction::RevertAll) => {
                let all: Vec<PathBuf> = view.files.iter().map(|f| f.abs.clone()).collect();
                self.revert_files(&all);
            }
        }
    }

    /// Puts the files back as they were before the model changed them, tells
    /// the chat and (with the next message) the model.
    pub(super) fn revert_files(&mut self, files: &[PathBuf]) {
        if self.turn.is_some() {
            return;
        }
        let root = PathBuf::from(self.project_dir.trim());
        let mut errors = Vec::new();
        for abs in files {
            let name = display_name(abs, &root);
            match self.journal.revert_file(abs) {
                Ok(n) => {
                    let what = if n == 1 { "change" } else { "changes" };
                    self.entries
                        .push(Entry::Notice(format!("Reverted {name} ({n} {what}).")));
                    self.undo_notes.push(format!(
                        "{}all your changes to {name}; it is back as it was before you changed it.)",
                        edit::UNDO_NOTE_START
                    ));
                }
                Err(e) => errors.push(format!("Cannot revert: {e}")),
            }
        }
        for e in &errors {
            self.entries.push(Entry::Error(e.clone()));
        }
        if let Some(view) = &mut self.changes {
            view.error = (!errors.is_empty()).then(|| errors.join("\n"));
        }
        self.file_tree.clear();
    }
}

impl ChangesView {
    fn show(&mut self, ctx: &egui::Context, busy: bool) -> Option<ChangesAction> {
        let mut action = None;
        let mut open = true;
        egui::Window::new("Changes")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([760.0, 560.0])
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ctx.content_rect().center())
            .show(ctx, |ui| {
                if self.files.is_empty() {
                    ui.weak("The model has not changed any files since the app started.");
                    return;
                }
                ui.weak(
                    "Files the model changed since the app started. Revert puts a file back \
                     as it was before the model's first change to it. Changes made by \
                     commands (run_command) are not tracked here.",
                );
                if let Some(error) = &self.error {
                    ui.colored_label(theme::ERROR, error);
                }
                if busy {
                    ui.colored_label(theme::WARN, "Reverting is off while the model works.");
                }
                ui.add_space(4.0);
                self.summary_row(ui, busy, &mut action);
                ui.add_space(4.0);
                ui.separator();
                let open_diffs = self.files.len() <= 3;
                egui::ScrollArea::vertical()
                    .id_salt("changes_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        for (i, file) in self.files.iter().enumerate() {
                            ui.push_id(i, |ui| {
                                if file_card(ui, file, busy, open_diffs) {
                                    action = Some(ChangesAction::Revert(file.abs.clone()));
                                }
                            });
                            ui.add_space(6.0);
                        }
                    });
            });
        if !open {
            action = Some(ChangesAction::Close);
        }
        action
    }

    /// The totals and Revert all (which asks once more before it acts).
    fn summary_row(&mut self, ui: &mut egui::Ui, busy: bool, action: &mut Option<ChangesAction>) {
        let added: usize = self.files.iter().map(|f| f.added).sum();
        let removed: usize = self.files.iter().map(|f| f.removed).sum();
        let count = self.files.len();
        let files = if count == 1 { "file" } else { "files" };
        let revertable = self.files.iter().filter(|f| !f.changed_since).count();
        let (green, red, _) = theme::diff_colours(ui.visuals().dark_mode);
        ui.horizontal(|ui| {
            ui.label(RichText::new(format!("{count} {files}")).strong());
            ui.label(RichText::new(format!("+{added}")).color(green));
            ui.label(RichText::new(format!("-{removed}")).color(red));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if self.confirm_all {
                    if ui.button("No").clicked() {
                        self.confirm_all = false;
                    }
                    if ui
                        .add(
                            egui::Button::new(
                                RichText::new("Yes, revert").strong().color(Color32::WHITE),
                            )
                            .fill(theme::DANGER),
                        )
                        .clicked()
                    {
                        self.confirm_all = false;
                        *action = Some(ChangesAction::RevertAll);
                    }
                    let word = if revertable == 1 { "file" } else { "files" };
                    ui.label(format!("Revert {revertable} {word}?"));
                } else if ui
                    .add_enabled(!busy && revertable > 0, egui::Button::new("Revert all"))
                    .on_hover_text("Put every file listed here back as it was")
                    .clicked()
                {
                    self.confirm_all = true;
                }
            });
        });
    }
}

/// One file: name, counts, what the model did, the diff and Revert. Returns
/// whether Revert was pressed.
fn file_card(ui: &mut egui::Ui, file: &FileView, busy: bool, open_diff: bool) -> bool {
    let dark = ui.visuals().dark_mode;
    let mut revert = false;
    egui::Frame::new()
        .fill(theme::raised(dark))
        .corner_radius(egui::CornerRadius::same(theme::RADIUS_CARD))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(RichText::new(&file.name).monospace().strong());
                if file.created {
                    theme::chip(ui, "new file", Some(theme::diff_colours(dark).0));
                }
                let (green, red, _) = theme::diff_colours(dark);
                ui.label(RichText::new(format!("+{}", file.added)).color(green));
                ui.label(RichText::new(format!("-{}", file.removed)).color(red));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let hint = if file.created {
                        "Delete this file again (the model created it)"
                    } else {
                        "Put this file back as it was before the model changed it"
                    };
                    revert = ui
                        .add_enabled(!busy && !file.changed_since, egui::Button::new("Revert"))
                        .on_hover_text(hint)
                        .clicked();
                });
            });
            if file.changed_since {
                ui.colored_label(
                    theme::WARN,
                    "Edited outside since the model's last change: Revert is off so those \
                     edits are kept.",
                );
            }
            for label in &file.labels {
                ui.label(RichText::new(label).small().weak());
            }
            egui::CollapsingHeader::new(RichText::new("Diff").small())
                .id_salt("diff")
                .default_open(open_diff)
                .show(ui, |ui| {
                    egui::ScrollArea::both()
                        .id_salt("diff_body")
                        .max_height(320.0)
                        .show(ui, |ui| {
                            ui.add(egui::Label::new(diff_job(ui, &file.diff)).extend());
                        });
                });
        });
    revert
}

fn file_view(change: FileChange, root: &Path) -> FileView {
    let name = display_name(&change.abs, root);
    let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).ok();
    let original = change.original.as_deref().map(text);
    let latest = text(&change.latest);
    let (diff, added, removed) = match (original, latest) {
        (Some(None), _) | (_, None) => ("(binary file: no diff shown)".to_string(), 0, 0),
        (Some(Some(old)), Some(new)) => tools::write::unified_diff(&name, Some(&old), &new),
        (None, Some(new)) => tools::write::unified_diff(&name, None, &new),
    };
    FileView {
        abs: change.abs,
        name,
        diff,
        added,
        removed,
        created: change.original.is_none(),
        labels: change.labels,
        changed_since: change.changed_since,
    }
}

/// The path relative to the project folder when it is inside it.
fn display_name(abs: &Path, root: &Path) -> String {
    abs.strip_prefix(root)
        .ok()
        .filter(|rel| !rel.as_os_str().is_empty() && !root.as_os_str().is_empty())
        .unwrap_or(abs)
        .display()
        .to_string()
}

/// For screenshots of this window (`RUSTEDCHAT_OPEN=changes`, see `shot.rs`):
/// a folder in the temp directory with a few changes recorded as the model's.
pub(super) fn demo_changes(app: &mut ChatApp) {
    let root = std::env::temp_dir().join("rustedchat-changes-demo");
    let _ = std::fs::remove_dir_all(&root);
    if std::fs::create_dir_all(root.join("src")).is_err() {
        return;
    }
    let main_before =
        "fn main() {\n    let name = \"world\";\n    println!(\"Hello, {name}!\");\n}\n";
    let main_after = "fn main() {\n    let name = std::env::args().nth(1).unwrap_or(\"world\".into());\n    println!(\"{}\", greet(&name));\n}\n\nfn greet(name: &str) -> String {\n    format!(\"Hello, {name}!\")\n}\n";
    let test = "#[test]\nfn greets_by_name() {\n    assert_eq!(crate::greet(\"Ann\"), \"Hello, Ann!\");\n}\n";
    let readme_before = "# demo\n";
    let readme_after = "# demo\n\nRun `demo NAME` to be greeted by name.\n";
    let steps = [
        (
            "edit_file src/main.rs",
            "src/main.rs",
            Some(main_before),
            main_after,
        ),
        ("write_file src/tests.rs", "src/tests.rs", None, test),
        (
            "edit_file README.md",
            "README.md",
            Some(readme_before),
            readme_after,
        ),
    ];
    for (label, rel, before, after) in steps {
        let path = root.join(rel);
        if let Some(before) = before {
            let _ = std::fs::write(&path, before);
        }
        let _ = tools::journal::write_atomic(&path, after.as_bytes());
        app.journal.record(
            label.into(),
            &path,
            before.map(|b| b.as_bytes().to_vec()),
            after.as_bytes().to_vec(),
        );
    }
    app.project_dir = root.display().to_string();
    app.open_changes();
}
