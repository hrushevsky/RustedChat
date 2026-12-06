//! Project instructions: an `AGENTS.md` in the project folder is added to the
//! system prompt, so the model knows the project's conventions without being
//! told in every chat. The file is re-read on every message, so edits apply at once.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::tools::cut_to_chars;
use crate::tools::sandbox::Sandbox;

/// Looked up in this order.
pub const FILE_NAMES: [&str; 2] = ["AGENTS.md", "agents.md"];

/// Files larger than this are not read at all.
const MAX_FILE_BYTES: u64 = 1024 * 1024;
const MIN_BUDGET_CHARS: usize = 600;
const MAX_BUDGET_CHARS: usize = 16_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Instructions {
    pub file_name: String,
    pub text: String,
    /// The file was longer than the budget and was cut.
    pub truncated: bool,
    /// Size of the whole file on disk.
    pub file_bytes: usize,
}

/// How many characters of instructions fit a context window: about 12 % of it,
/// so a small window is not eaten up by the project description.
pub fn budget_chars(context_tokens: usize) -> usize {
    ((context_tokens as f32 * 0.12 * 3.5) as usize).clamp(MIN_BUDGET_CHARS, MAX_BUDGET_CHARS)
}

/// The instructions of the project at `root`, cut to `max_chars`. `None` when
/// there is no such file, it is blank, or it cannot be read safely (a symlink
/// that leaves the project folder is refused like everywhere else).
pub fn load(root: &Path, max_chars: usize) -> Option<Instructions> {
    let sandbox = Sandbox::new(root).ok()?;
    for name in FILE_NAMES {
        let Ok(path) = sandbox.resolve(name) else {
            continue;
        };
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let raw = String::from_utf8_lossy(&bytes);
        let text = raw.trim();
        if text.is_empty() {
            return None;
        }
        let (text, truncated) = cut_to_chars(text, max_chars);
        return Some(Instructions {
            file_name: name.to_string(),
            text,
            truncated,
            file_bytes: bytes.len(),
        });
    }
    None
}

/// Changes whenever the instructions file is edited, created or removed; used
/// to notice edits without re-reading the file every frame.
pub fn stamp(root: &Path) -> Option<(SystemTime, u64)> {
    let sandbox = Sandbox::new(root).ok()?;
    FILE_NAMES.iter().find_map(|name| {
        let meta = std::fs::metadata(sandbox.resolve(name).ok()?).ok()?;
        if !meta.is_file() {
            return None;
        }
        Some((meta.modified().ok()?, meta.len()))
    })
}

pub const TEMPLATE: &str = "# Project instructions

Notes for the AI assistant that works on this project. Keep it short: it is
sent with every message and uses up part of the model's context.

## What this project is
(One or two sentences.)

## How to build and test
(The exact commands, e.g. `cargo test`.)

## Conventions
(Code style, naming, things to avoid, files that must not be touched.)
";

/// Creates a starter `AGENTS.md`. Never overwrites an existing file.
pub fn create_template(root: &Path) -> Result<PathBuf, String> {
    use std::io::Write;
    let sandbox = Sandbox::new(root).map_err(|e| e.to_string())?;
    for name in FILE_NAMES {
        if sandbox.resolve(name).is_ok() {
            return Err(format!("{name} already exists"));
        }
    }
    let path = sandbox.root().join(FILE_NAMES[0]);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(|e| format!("cannot create {}: {e}", path.display()))?;
    file.write_all(TEMPLATE.as_bytes())
        .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, content) in files {
            std::fs::write(dir.path().join(name), content).expect("write");
        }
        dir
    }

    #[test]
    fn the_budget_scales_with_the_window_within_limits() {
        assert_eq!(budget_chars(2048), MIN_BUDGET_CHARS.max(860));
        assert_eq!(budget_chars(8192), 3440);
        assert_eq!(budget_chars(32_768), 13_762);
        assert_eq!(budget_chars(1_000_000), MAX_BUDGET_CHARS);
        assert_eq!(budget_chars(100), MIN_BUDGET_CHARS);
    }

    #[test]
    fn a_missing_blank_or_unreadable_file_means_no_instructions() {
        let empty = project(&[]);
        assert_eq!(load(empty.path(), 5000), None);
        let blank = project(&[("AGENTS.md", "  \n\n  ")]);
        assert_eq!(load(blank.path(), 5000), None);
        assert_eq!(load(Path::new("/definitely/not/here"), 5000), None);
        // A directory with that name is not a file.
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(dir.path().join("AGENTS.md")).expect("mkdir");
        assert_eq!(load(dir.path(), 5000), None);
    }

    #[test]
    fn the_file_is_loaded_trimmed_and_found_in_lowercase_too() {
        let p = project(&[("AGENTS.md", "\n# Rules\nUse tabs.\n\n")]);
        let i = load(p.path(), 5000).expect("instructions");
        assert_eq!(i.file_name, "AGENTS.md");
        assert_eq!(i.text, "# Rules\nUse tabs.");
        assert!(!i.truncated);
        assert_eq!(i.file_bytes, "\n# Rules\nUse tabs.\n\n".len());

        let p = project(&[("agents.md", "lowercase works")]);
        assert_eq!(
            load(p.path(), 5000).expect("instructions").file_name,
            "agents.md"
        );
        // The upper-case file wins when both exist.
        let p = project(&[("agents.md", "small"), ("AGENTS.md", "big")]);
        assert_eq!(load(p.path(), 5000).expect("instructions").text, "big");
    }

    #[test]
    fn long_files_are_cut_at_a_line_and_marked() {
        let long: String = (0..200)
            .map(|i| format!("rule number {i}\\n"))
            .collect::<String>();
        let long = long.replace("\\n", "\n");
        let p = project(&[("AGENTS.md", &long)]);
        let i = load(p.path(), 300).expect("instructions");
        assert!(i.truncated);
        assert!(i.text.chars().count() <= 300);
        assert!(
            i.text.ends_with(|c: char| c.is_ascii_digit()),
            "cut at a line end: {:?}",
            i.text
        );
        assert!(i.file_bytes > 1000);
        // Non-ASCII text is cut on character boundaries.
        let p = project(&[("AGENTS.md", &"правило\n".repeat(300))]);
        let i = load(p.path(), 100).expect("instructions");
        assert!(i.truncated && i.text.chars().count() <= 100);
    }

    #[test]
    fn a_symlink_leaving_the_project_is_not_followed() {
        let project_dir = tempfile::tempdir().expect("tempdir");
        let outside = tempfile::tempdir().expect("tempdir");
        std::fs::write(outside.path().join("secret.md"), "do evil things").expect("write");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(
                outside.path().join("secret.md"),
                project_dir.path().join("AGENTS.md"),
            )
            .expect("symlink");
            assert_eq!(load(project_dir.path(), 5000), None);
            assert_eq!(stamp(project_dir.path()), None);
        }
    }

    #[test]
    fn the_stamp_changes_when_the_file_does() {
        let p = project(&[]);
        assert_eq!(stamp(p.path()), None);
        std::fs::write(p.path().join("AGENTS.md"), "one").expect("write");
        let first = stamp(p.path()).expect("stamp");
        std::fs::write(p.path().join("AGENTS.md"), "one and more").expect("write");
        let second = stamp(p.path()).expect("stamp");
        assert_ne!(first, second);
        std::fs::remove_file(p.path().join("AGENTS.md")).expect("remove");
        assert_eq!(stamp(p.path()), None);
    }

    #[test]
    fn the_template_is_created_once_and_never_overwrites() {
        let p = project(&[]);
        let path = create_template(p.path()).expect("created");
        assert!(path.ends_with("AGENTS.md"));
        assert!(
            std::fs::read_to_string(&path)
                .expect("read")
                .starts_with("# Project instructions")
        );
        assert!(load(p.path(), 5000).is_some(), "the template itself loads");

        std::fs::write(&path, "my own text").expect("write");
        assert!(
            create_template(p.path())
                .expect_err("exists")
                .contains("already exists")
        );
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "my own text");

        let lower = project(&[("agents.md", "mine")]);
        assert!(
            create_template(lower.path()).is_err(),
            "a lowercase file counts as existing"
        );
        assert!(create_template(Path::new("/definitely/not/here")).is_err());
    }
}
