//! The project's file tree in the right panel (Code mode): folders open on
//! demand, files the model has read or changed in this chat are marked, and a
//! click on a file attaches it to the next message.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use egui::{Color32, RichText};
use ignore::WalkBuilder;

use crate::providers::{Message, Role};

/// Most entries listed per folder (the rest is counted, not drawn).
const MAX_PER_DIR: usize = 400;

/// What the model did with a file in this chat.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Touch {
    Read,
    /// Edited or written (an edit overrides a read).
    Changed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub name: String,
    pub path: PathBuf,
    pub is_dir: bool,
}

/// The entries of one folder: folders first, then files, each sorted by name
/// ignoring case. Honours `.gitignore`, skips `.git`. Returns the entries
/// (at most `MAX_PER_DIR`) and how many more there were.
pub fn read_dir_sorted(dir: &Path) -> (Vec<Node>, usize) {
    let walker = WalkBuilder::new(dir)
        .max_depth(Some(1))
        .hidden(false)
        .require_git(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    let mut nodes: Vec<Node> = walker
        .flatten()
        .filter(|e| e.depth() == 1)
        .map(|e| Node {
            name: e.file_name().to_string_lossy().into_owned(),
            is_dir: e.file_type().is_some_and(|t| t.is_dir()),
            path: e.into_path(),
        })
        .collect();
    nodes.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    let more = nodes.len().saturating_sub(MAX_PER_DIR);
    nodes.truncate(MAX_PER_DIR);
    (nodes, more)
}

/// The folder listings drawn so far (read once per folder until `clear`).
#[derive(Default)]
pub struct FileTree {
    root: Option<PathBuf>,
    listings: HashMap<PathBuf, (Vec<Node>, usize)>,
}

impl FileTree {
    /// A different project folder starts from scratch.
    pub fn set_root(&mut self, root: &Path) {
        if self.root.as_deref() != Some(root) {
            self.root = Some(root.to_path_buf());
            self.listings.clear();
        }
    }

    /// Forget the listings so folders are read again (files may have changed).
    pub fn clear(&mut self) {
        self.listings.clear();
    }

    fn listing(&mut self, dir: &Path) -> (Vec<Node>, usize) {
        self.listings
            .entry(dir.to_path_buf())
            .or_insert_with(|| read_dir_sorted(dir))
            .clone()
    }
}

/// Files the model read or changed, from the tool calls in the chat. Calls that
/// failed, were rejected or have no result yet do not count. Paths are made
/// absolute under `root`.
pub fn touched(messages: &[&Message], root: &Path) -> HashMap<PathBuf, Touch> {
    let mut out: HashMap<PathBuf, Touch> = HashMap::new();
    for (i, m) in messages.iter().enumerate() {
        if m.role != Role::Assistant {
            continue;
        }
        for call in &m.tool_calls {
            let kind = match call.name.as_str() {
                "read_file" => Touch::Read,
                "edit_file" | "write_file" => Touch::Changed,
                _ => continue,
            };
            let result = messages[i + 1..].iter().find_map(|t| {
                (t.role == Role::Tool && t.tool_call_id.as_deref() == Some(call.id.as_str()))
                    .then_some(t.content.as_str())
            });
            let Some(result) = result else { continue };
            if result.starts_with("Error") || result.starts_with("Rejected") {
                continue;
            }
            let Some(path) = serde_json::from_str::<serde_json::Value>(&call.arguments)
                .ok()
                .and_then(|v| v.get("path")?.as_str().map(str::to_string))
            else {
                continue;
            };
            let Some(full) = resolve(root, &path) else {
                continue;
            };
            let entry = out.entry(full).or_insert(kind);
            if kind == Touch::Changed {
                *entry = Touch::Changed;
            }
        }
    }
    out
}

/// `src/a.rs`, `./src/a.rs` or an absolute path inside the project -> absolute path.
fn resolve(root: &Path, raw: &str) -> Option<PathBuf> {
    let p = Path::new(raw.trim());
    let rel = if p.is_absolute() {
        p.strip_prefix(root).ok()?.to_path_buf()
    } else {
        p.components()
            .filter(|c| !matches!(c, std::path::Component::CurDir))
            .collect()
    };
    if rel
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(root.join(rel))
}

const EDITED: Color32 = super::theme::WARN;
const READ: Color32 = Color32::from_rgb(110, 170, 130);

/// Draws the tree below `root`. Returns the file that was clicked, if any.
pub fn show(
    ui: &mut egui::Ui,
    tree: &mut FileTree,
    root: &Path,
    marks: &HashMap<PathBuf, Touch>,
) -> Option<PathBuf> {
    tree.set_root(root);
    let mut clicked = None;
    dir_ui(ui, tree, root, marks, &mut clicked);
    clicked
}

fn dir_ui(
    ui: &mut egui::Ui,
    tree: &mut FileTree,
    dir: &Path,
    marks: &HashMap<PathBuf, Touch>,
    clicked: &mut Option<PathBuf>,
) {
    let (nodes, more) = tree.listing(dir);
    if nodes.is_empty() {
        ui.weak("(empty)");
    }
    for node in nodes {
        if node.is_dir {
            // A folder that holds something the model touched is coloured too.
            let inside = marks.iter().filter(|(p, _)| p.starts_with(&node.path));
            let changed = inside.clone().any(|(_, t)| *t == Touch::Changed);
            let any = inside.count() > 0;
            let mut title = RichText::new(&node.name);
            if changed {
                title = title.color(EDITED);
            } else if any {
                title = title.color(READ);
            }
            egui::CollapsingHeader::new(title)
                .id_salt(node.path.clone())
                .show(ui, |ui| dir_ui(ui, tree, &node.path, marks, clicked));
        } else {
            let (suffix, color) = match marks.get(&node.path) {
                Some(Touch::Changed) => (" (edited)", Some(EDITED)),
                Some(Touch::Read) => (" (read)", Some(READ)),
                None => ("", None),
            };
            let mut text = RichText::new(format!("{}{suffix}", node.name));
            if let Some(c) = color {
                text = text.color(c);
            }
            let response = ui
                .add(egui::Label::new(text).sense(egui::Sense::click()))
                .on_hover_text("Click to attach this file to your next message")
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if response.clicked() {
                *clicked = Some(node.path.clone());
            }
        }
    }
    if more > 0 {
        ui.weak(format!("... and {more} more"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::ToolCall;

    fn write(dir: &Path, rel: &str, text: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(path, text).expect("write");
    }

    #[test]
    fn folders_come_first_then_files_sorted_without_regard_to_case() {
        let dir = tempfile::tempdir().expect("dir");
        write(dir.path(), "zeta.txt", "z");
        write(dir.path(), "Alpha.txt", "a");
        write(dir.path(), "beta.txt", "b");
        write(dir.path(), "src/main.rs", "m");
        write(dir.path(), "Docs/readme.md", "r");
        let (nodes, more) = read_dir_sorted(dir.path());
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, ["Docs", "src", "Alpha.txt", "beta.txt", "zeta.txt"]);
        assert_eq!(more, 0);
        assert!(nodes[0].is_dir && !nodes[2].is_dir);
    }

    #[test]
    fn gitignored_files_and_the_git_folder_are_left_out() {
        let dir = tempfile::tempdir().expect("dir");
        write(dir.path(), ".gitignore", "target/\n*.log\n");
        write(dir.path(), "target/debug/x", "x");
        write(dir.path(), "run.log", "log");
        write(dir.path(), ".git/HEAD", "ref");
        write(dir.path(), "keep.rs", "k");
        let (nodes, _) = read_dir_sorted(dir.path());
        let names: Vec<&str> = nodes.iter().map(|n| n.name.as_str()).collect();
        assert_eq!(names, [".gitignore", "keep.rs"], "{names:?}");
    }

    #[test]
    fn a_huge_folder_is_capped_and_the_rest_counted() {
        let dir = tempfile::tempdir().expect("dir");
        for i in 0..(MAX_PER_DIR + 25) {
            write(dir.path(), &format!("f{i:04}.txt"), "x");
        }
        let (nodes, more) = read_dir_sorted(dir.path());
        assert_eq!((nodes.len(), more), (MAX_PER_DIR, 25));
        assert_eq!(read_dir_sorted(&dir.path().join("missing")).0.len(), 0);
    }

    fn call(id: &str, name: &str, args: &str) -> Message {
        let mut m = Message::assistant("");
        m.tool_calls.push(ToolCall {
            id: id.into(),
            name: name.into(),
            arguments: args.into(),
        });
        m
    }

    #[test]
    fn files_the_model_read_or_changed_are_marked_and_failures_are_not() {
        let root = Path::new("/p");
        let msgs = [
            call("1", "read_file", r#"{"path":"src/a.rs"}"#),
            Message::tool_result("1", "fn a() {}"),
            call("2", "read_file", r#"{"path":"./src/b.rs"}"#),
            Message::tool_result("2", "fn b() {}"),
            call(
                "3",
                "edit_file",
                r#"{"path":"src/b.rs","old":"x","new":"y"}"#,
            ),
            Message::tool_result("3", "Edited src/b.rs"),
            call("4", "write_file", r#"{"path":"/p/new.txt","content":"c"}"#),
            Message::tool_result("4", "Created new.txt"),
            call("5", "edit_file", r#"{"path":"rejected.rs"}"#),
            Message::tool_result("5", "Rejected by the user"),
            call("6", "read_file", r#"{"path":"missing.rs"}"#),
            Message::tool_result("6", "Error: no such file"),
            call("7", "read_file", r#"{"path":"running.rs"}"#), // no result yet
            call("8", "read_file", r#"{"path":"../outside"}"#),
            Message::tool_result("8", "ok"),
            call("9", "search", r#"{"pattern":"x"}"#),
            Message::tool_result("9", "hits"),
        ];
        let refs: Vec<&Message> = msgs.iter().collect();
        let marks = touched(&refs, root);
        assert_eq!(marks.get(Path::new("/p/src/a.rs")), Some(&Touch::Read));
        assert_eq!(
            marks.get(Path::new("/p/src/b.rs")),
            Some(&Touch::Changed),
            "an edit overrides an earlier read"
        );
        assert_eq!(marks.get(Path::new("/p/new.txt")), Some(&Touch::Changed));
        assert_eq!(marks.len(), 3, "{marks:?}");
    }

    #[test]
    fn listings_are_read_once_until_cleared_and_a_new_root_resets_them() {
        let dir = tempfile::tempdir().expect("dir");
        write(dir.path(), "a.txt", "a");
        let mut tree = FileTree::default();
        tree.set_root(dir.path());
        assert_eq!(tree.listing(dir.path()).0.len(), 1);
        write(dir.path(), "b.txt", "b");
        assert_eq!(tree.listing(dir.path()).0.len(), 1, "cached");
        tree.clear();
        assert_eq!(tree.listing(dir.path()).0.len(), 2, "read again");
        write(dir.path(), "c.txt", "c");
        tree.set_root(dir.path());
        assert_eq!(
            tree.listing(dir.path()).0.len(),
            2,
            "same root keeps the cache"
        );
        let other = tempfile::tempdir().expect("other");
        tree.set_root(other.path());
        tree.set_root(dir.path());
        assert_eq!(
            tree.listing(dir.path()).0.len(),
            3,
            "a changed root starts over"
        );
    }
}
