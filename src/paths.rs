//! Where the app keeps its own files (chats, settings, logs, backups), and the
//! one-time move of those files from the app's old name.

use std::path::{Path, PathBuf};

use directories::ProjectDirs;

/// The folder name under the platform's config and data folders.
pub const APP_DIR: &str = "rustedchat";
/// What the app was called before it became RustedChat.
const OLD_APP_DIR: &str = "llm-gui-rs";

/// `~/.local/share/rustedchat` (or the platform's equivalent). Unit tests get a
/// folder in the temporary directory instead, so running them never leaves
/// logs or backups among the user's real data.
pub fn data_dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join("rustedchat-tests");
    }
    ProjectDirs::from("", "", APP_DIR)
        .map(|d| d.data_local_dir().to_path_buf())
        .unwrap_or_else(|| std::env::temp_dir().join(APP_DIR))
}

/// Moves the chats, settings and config of the app's old name (llm-gui-rs) to
/// the new folders, once: only when an old folder exists and the new one does
/// not. Returns what was moved, for the log.
pub fn move_old_folders() -> Vec<String> {
    if cfg!(test) {
        return Vec::new();
    }
    let (Some(old), Some(new)) = (
        ProjectDirs::from("", "", OLD_APP_DIR),
        ProjectDirs::from("", "", APP_DIR),
    ) else {
        return Vec::new();
    };
    let mut moved = Vec::new();
    for (from, to) in [
        (old.data_local_dir(), new.data_local_dir()),
        (old.config_dir(), new.config_dir()),
    ] {
        match move_folder(from, to) {
            Ok(true) => moved.push(format!("{} -> {}", from.display(), to.display())),
            Ok(false) => {}
            Err(e) => tracing::warn!("could not move {} to {}: {e}", from.display(), to.display()),
        }
    }
    moved
}

/// Moves `from` to `to` if `from` is a folder and `to` does not exist yet.
/// Renames when it can; across file systems it copies and leaves the old
/// folder in place. Returns whether anything was moved.
fn move_folder(from: &Path, to: &Path) -> std::io::Result<bool> {
    if !from.is_dir() || to.exists() {
        return Ok(false);
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(true);
    }
    copy_dir(from, to)?;
    Ok(true)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tests_never_use_the_real_data_folder() {
        let dir = data_dir();
        assert!(dir.starts_with(std::env::temp_dir()), "{}", dir.display());
        assert!(
            move_old_folders().is_empty(),
            "tests never move real folders"
        );
    }

    #[test]
    fn an_old_folder_moves_once_and_never_over_a_new_one() {
        let root = tempfile::tempdir().expect("dir");
        let old = root.path().join("share/llm-gui-rs");
        let new = root.path().join("share/rustedchat");
        std::fs::create_dir_all(old.join("backups/1")).expect("mkdir");
        std::fs::write(old.join("sessions.db"), b"chats").expect("db");
        std::fs::write(old.join("backups/1/a.bak"), b"x").expect("bak");

        assert!(move_folder(&old, &new).expect("move"));
        assert!(!old.exists(), "renamed, not copied");
        assert_eq!(
            std::fs::read(new.join("sessions.db")).expect("db"),
            b"chats"
        );
        assert!(new.join("backups/1/a.bak").exists());

        // Nothing left to move, and a folder that came back is not moved over
        // the new one.
        assert!(!move_folder(&old, &new).expect("again"));
        std::fs::create_dir_all(&old).expect("mkdir");
        std::fs::write(old.join("sessions.db"), b"stale").expect("stale");
        assert!(!move_folder(&old, &new).expect("kept"));
        assert_eq!(
            std::fs::read(new.join("sessions.db")).expect("db"),
            b"chats"
        );
    }

    #[test]
    fn copying_keeps_every_file_and_folder() {
        let root = tempfile::tempdir().expect("dir");
        let from = root.path().join("a");
        std::fs::create_dir_all(from.join("x/y")).expect("mkdir");
        std::fs::write(from.join("x/y/z.txt"), b"deep").expect("file");
        std::fs::write(from.join("top.toml"), b"top").expect("file");
        copy_dir(&from, &root.path().join("b")).expect("copy");
        assert_eq!(
            std::fs::read(root.path().join("b/x/y/z.txt")).expect("z"),
            b"deep"
        );
        assert_eq!(
            std::fs::read(root.path().join("b/top.toml")).expect("t"),
            b"top"
        );
    }
}
