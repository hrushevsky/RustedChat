//! `list_dir`: the entries of one directory (respects `.gitignore`).

use ignore::WalkBuilder;
use serde::Deserialize;
use serde_json::json;

use super::{ToolContext, ToolError, lenient_string};
use crate::providers::ToolSpec;

const MAX_ENTRIES: usize = 300;

#[derive(Debug, Deserialize)]
pub struct Args {
    #[serde(default, deserialize_with = "lenient_string")]
    path: Option<String>,
}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "list_dir".into(),
        description: "List the entries of a directory in the project (non-recursive). \
            Directories end with '/'. Files matched by .gitignore are hidden."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": {
                    "type": "string",
                    "description": "Directory relative to the project root. Default: the root."
                }
            }
        }),
    }
}

pub fn run(ctx: &ToolContext, args: Args) -> Result<String, ToolError> {
    let dir = ctx.sandbox().resolve(args.path.as_deref().unwrap_or("."))?;
    if !dir.is_dir() {
        return Err(ToolError::Failed(format!(
            "'{}' is a file, not a directory; use read_file",
            ctx.sandbox().relative(&dir)
        )));
    }

    let walker = WalkBuilder::new(&dir)
        .max_depth(Some(1))
        .hidden(false)
        .require_git(false)
        .filter_entry(|e| e.file_name() != ".git")
        .sort_by_file_path(|a, b| a.cmp(b))
        .build();

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in walker.flatten() {
        if entry.depth() == 0 {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            dirs.push(format!("{name}/"));
        } else if file_type.is_symlink() {
            dirs.push(format!("{name}@ (symlink)"));
        } else {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            files.push(format!("{name} ({})", human_size(size)));
        }
    }

    let total = dirs.len() + files.len();
    let rel = ctx.sandbox().relative(&dir);
    let mut out = format!("{rel}/ — {total} entries\n");
    for line in dirs.iter().chain(files.iter()).take(MAX_ENTRIES) {
        out.push_str(line);
        out.push('\n');
    }
    if total > MAX_ENTRIES {
        out.push_str(&format!(
            "[{} more entries not shown. List a subdirectory instead.]\n",
            total - MAX_ENTRIES
        ));
    }
    Ok(out)
}

fn human_size(bytes: u64) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.1} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path();
        std::fs::create_dir_all(p.join("src")).expect("mkdir");
        std::fs::create_dir_all(p.join("target/debug")).expect("mkdir");
        std::fs::create_dir_all(p.join(".git")).expect("mkdir");
        std::fs::write(p.join("src/main.rs"), "fn main() {}").expect("write");
        std::fs::write(p.join("Cargo.toml"), "[package]").expect("write");
        std::fs::write(p.join(".gitignore"), "target/\n*.log\n").expect("write");
        std::fs::write(p.join("debug.log"), "x").expect("write");
        let ctx = ToolContext::new(p, 4000).expect("ctx");
        (dir, ctx)
    }

    #[test]
    fn lists_dirs_first_and_hides_ignored_and_git() {
        let (_d, ctx) = project();
        let out = ctx.execute("list_dir", "{}");
        assert!(!out.is_error, "{}", out.content);
        let text = out.content;
        assert!(text.contains("src/"));
        assert!(text.contains("Cargo.toml"));
        assert!(text.contains(".gitignore"), "dotfiles are shown");
        assert!(!text.contains("target"), "gitignored dir hidden:\n{text}");
        assert!(
            !text.contains("debug.log"),
            "gitignored file hidden:\n{text}"
        );
        assert!(!text.contains(".git/"), ".git hidden:\n{text}");
        assert!(text.find("src/").expect("src") < text.find("Cargo.toml").expect("toml"));
    }

    #[test]
    fn lists_a_subdirectory_and_rejects_files_and_escapes() {
        let (_d, ctx) = project();
        let out = ctx.execute("list_dir", r#"{"path":"src"}"#);
        assert!(
            out.content.starts_with("src/ — 1 entries"),
            "{}",
            out.content
        );
        assert!(out.content.contains("main.rs (12 B)"));
        let out = ctx.execute("list_dir", r#"{"path":"src/main.rs"}"#);
        assert!(out.is_error && out.content.contains("not a directory"));
        let out = ctx.execute("list_dir", r#"{"path":"/etc"}"#);
        assert!(out.is_error && out.content.contains("outside"));
    }

    #[test]
    fn caps_very_large_directories() {
        let dir = tempfile::tempdir().expect("tempdir");
        for i in 0..(MAX_ENTRIES + 25) {
            std::fs::write(dir.path().join(format!("f{i:04}.txt")), "").expect("write");
        }
        let ctx = ToolContext::new(dir.path(), 20_000).expect("ctx");
        let out = ctx.execute("list_dir", "{}");
        assert!(
            out.content.contains("25 more entries not shown"),
            "{}",
            out.content
        );
    }
}
