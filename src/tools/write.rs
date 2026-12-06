//! `edit_file` and `write_file`: changes are validated and turned into a diff
//! first; nothing is written until the user approves it.

use std::path::PathBuf;

use serde::Deserialize;
use serde_json::json;
use similar::{ChangeTag, TextDiff};

use super::journal::write_atomic;
use super::{ApprovalRequest, ToolContext, ToolError};
use crate::providers::ToolSpec;

/// Largest file the write tools will read or produce.
pub const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_DIFF_LINES: usize = 1500;

#[derive(Debug, Deserialize)]
pub struct EditArgs {
    path: String,
    old_string: String,
    new_string: String,
}

#[derive(Debug, Deserialize)]
pub struct WriteArgs {
    path: String,
    content: String,
}

/// A validated change waiting for approval.
#[derive(Debug)]
pub struct WriteAction {
    abs: PathBuf,
    before: Option<Vec<u8>>,
    after: Vec<u8>,
    /// Journal label, e.g. `edit src/main.rs`.
    label: String,
    /// Result text for the model.
    summary: String,
}

pub enum Prepared {
    /// Nothing to do; the text goes back to the model.
    Nothing(String),
    Change(WriteAction, ApprovalRequest),
}

pub fn edit_spec() -> ToolSpec {
    ToolSpec {
        name: "edit_file".into(),
        description: "Replace exactly one occurrence of old_string with new_string in an existing file. \
            old_string must match the file text exactly (whitespace and indentation included) and be unique: \
            include enough surrounding lines. Read the file first. The user approves every change."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path relative to the project root." },
                "old_string": { "type": "string", "description": "Exact text to replace; must occur exactly once." },
                "new_string": { "type": "string", "description": "Replacement text." }
            },
            "required": ["path", "old_string", "new_string"]
        }),
    }
}

pub fn write_spec() -> ToolSpec {
    ToolSpec {
        name: "write_file".into(),
        description: "Create a file or completely overwrite an existing one with the given content. \
            Missing directories are created. Prefer edit_file for small changes. The user approves every change."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path relative to the project root." },
                "content": { "type": "string", "description": "Full new content of the file." }
            },
            "required": ["path", "content"]
        }),
    }
}

pub fn prepare_edit(ctx: &ToolContext, args: EditArgs) -> Result<Prepared, ToolError> {
    let abs = ctx.sandbox().resolve_for_edit(&args.path)?;
    let rel = ctx.sandbox().relative(&abs);
    if abs.is_dir() {
        return Err(ToolError::Failed(format!(
            "'{rel}' is a directory, not a file"
        )));
    }
    let bytes = read_text_bytes(&abs, &rel)?;
    let text = String::from_utf8(bytes.clone())
        .map_err(|_| ToolError::Failed(format!("'{rel}' is not valid UTF-8 text")))?;

    if args.old_string.is_empty() {
        return Err(ToolError::InvalidArgs(
            "old_string must not be empty; use write_file to create or replace a whole file".into(),
        ));
    }
    if args.old_string == args.new_string {
        return Err(ToolError::InvalidArgs(
            "old_string and new_string are identical, so nothing would change".into(),
        ));
    }

    // Files with CRLF line endings: models usually send LF.
    let crlf = text.contains("\r\n") && !text.contains("\r\n").then_some(()).is_none();
    let (old, new) = if !text.contains(&args.old_string) && crlf && !args.old_string.contains('\r')
    {
        (
            args.old_string.replace('\n', "\r\n"),
            args.new_string.replace('\n', "\r\n"),
        )
    } else {
        (args.old_string.clone(), args.new_string.clone())
    };

    let positions: Vec<usize> = text.match_indices(&old).map(|(i, _)| i).collect();
    match positions.len() {
        0 => {
            return Err(ToolError::Failed(not_found_message(
                &rel,
                &text,
                &args.old_string,
            )));
        }
        1 => {}
        n => {
            let lines: Vec<String> = positions
                .iter()
                .take(5)
                .map(|&i| (text[..i].matches('\n').count() + 1).to_string())
                .collect();
            return Err(ToolError::Failed(format!(
                "old_string occurs {n} times in '{rel}' (at lines {}{}). \
                 Add more surrounding lines to old_string so that it matches exactly once.",
                lines.join(", "),
                if n > 5 { ", …" } else { "" }
            )));
        }
    }

    let new_text = text.replacen(&old, &new, 1);
    if new_text.len() > MAX_FILE_BYTES {
        return Err(ToolError::Failed(format!(
            "the result would be larger than {} KB",
            MAX_FILE_BYTES / 1024
        )));
    }
    let (diff, added, removed) = unified_diff(&rel, Some(&text), &new_text);
    Ok(Prepared::Change(
        WriteAction {
            abs,
            before: Some(bytes),
            after: new_text.into_bytes(),
            label: format!("edit {rel}"),
            summary: format!("Edited {rel} (+{added} -{removed} lines)"),
        },
        ApprovalRequest::Change {
            path: rel,
            is_new: false,
            diff,
            added,
            removed,
        },
    ))
}

pub fn prepare_write(ctx: &ToolContext, args: WriteArgs) -> Result<Prepared, ToolError> {
    let abs = ctx.sandbox().resolve_for_write(&args.path)?;
    let rel = ctx.sandbox().relative(&abs);
    if abs.is_dir() {
        return Err(ToolError::Failed(format!(
            "'{rel}' is a directory, not a file"
        )));
    }
    if args.content.len() > MAX_FILE_BYTES {
        return Err(ToolError::Failed(format!(
            "content is larger than {} KB; split it into several files",
            MAX_FILE_BYTES / 1024
        )));
    }

    let before = if abs.exists() {
        let bytes = read_text_bytes(&abs, &rel)?;
        if std::str::from_utf8(&bytes).is_err() {
            return Err(ToolError::Failed(format!(
                "'{rel}' exists and is not UTF-8 text; refusing to overwrite it"
            )));
        }
        Some(bytes)
    } else {
        None
    };
    if before.as_deref() == Some(args.content.as_bytes()) {
        return Ok(Prepared::Nothing(format!(
            "No changes: '{rel}' already has exactly this content."
        )));
    }

    let old_text = before
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned());
    let (diff, added, removed) = unified_diff(&rel, old_text.as_deref(), &args.content);
    let is_new = before.is_none();
    let (label, summary) = if is_new {
        (
            format!("create {rel}"),
            format!("Created {rel} ({} lines)", args.content.lines().count()),
        )
    } else {
        (
            format!("overwrite {rel}"),
            format!("Overwrote {rel} (+{added} -{removed} lines)"),
        )
    };
    Ok(Prepared::Change(
        WriteAction {
            abs,
            before,
            after: args.content.into_bytes(),
            label,
            summary,
        },
        ApprovalRequest::Change {
            path: rel,
            is_new,
            diff,
            added,
            removed,
        },
    ))
}

/// Performs an approved change and records it for undo.
pub fn apply(ctx: &ToolContext, action: WriteAction) -> Result<String, ToolError> {
    // The file may have changed while the user was deciding.
    let current = std::fs::read(&action.abs).ok();
    if current != action.before {
        return Err(ToolError::Failed(
            "the file changed while waiting for approval; read it again and redo the change".into(),
        ));
    }
    if action.before.is_none()
        && let Some(parent) = action.abs.parent()
    {
        std::fs::create_dir_all(parent)
            .map_err(|e| ToolError::Failed(format!("cannot create directory: {e}")))?;
    }
    write_atomic(&action.abs, &action.after)
        .map_err(|e| ToolError::Failed(format!("cannot write the file: {e}")))?;
    ctx.journal()
        .record(action.label, &action.abs, action.before, action.after);
    Ok(action.summary)
}

fn read_text_bytes(abs: &std::path::Path, rel: &str) -> Result<Vec<u8>, ToolError> {
    let size = std::fs::metadata(abs)
        .map_err(|e| ToolError::Failed(format!("cannot read '{rel}': {e}")))?
        .len() as usize;
    if size > MAX_FILE_BYTES {
        return Err(ToolError::Failed(format!(
            "'{rel}' is larger than {} KB; the write tools only handle smaller files",
            MAX_FILE_BYTES / 1024
        )));
    }
    let bytes =
        std::fs::read(abs).map_err(|e| ToolError::Failed(format!("cannot read '{rel}': {e}")))?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Err(ToolError::Failed(format!(
            "'{rel}' looks like a binary file"
        )));
    }
    Ok(bytes)
}

fn not_found_message(rel: &str, text: &str, old_string: &str) -> String {
    let first = old_string
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let hint = text
        .lines()
        .position(|l| !first.is_empty() && l.trim() == first)
        .map(|i| {
            format!(
                " The first line of old_string does appear at line {}: read that region and copy the text exactly.",
                i + 1
            )
        })
        .unwrap_or_else(|| " Read the file again; the text may have changed.".to_string());
    format!(
        "old_string was not found in '{rel}'. It must match exactly, including whitespace and indentation.{hint}"
    )
}

/// Unified diff between `old` (None = new file) and `new`, plus the number of
/// added and removed lines. Very long diffs are cut for display.
pub fn unified_diff(path: &str, old: Option<&str>, new: &str) -> (String, usize, usize) {
    let diff = TextDiff::from_lines(old.unwrap_or(""), new);
    let (mut added, mut removed) = (0, 0);
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => added += 1,
            ChangeTag::Delete => removed += 1,
            ChangeTag::Equal => {}
        }
    }
    let from = if old.is_some() {
        format!("a/{path}")
    } else {
        "/dev/null".to_string()
    };
    let text = diff
        .unified_diff()
        .context_radius(3)
        .header(&from, &format!("b/{path}"))
        .to_string();
    let total = text.lines().count();
    if total <= MAX_DIFF_LINES {
        return (text, added, removed);
    }
    let mut cut: String = text
        .lines()
        .take(MAX_DIFF_LINES)
        .collect::<Vec<_>>()
        .join("\n");
    cut.push_str(&format!(
        "\n… {} more diff lines not shown",
        total - MAX_DIFF_LINES
    ));
    (cut, added, removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::Step;

    fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, content) in files {
            let path = dir.path().join(name);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(path, content).expect("write");
        }
        let ctx = ToolContext::new(dir.path(), 4000).expect("ctx");
        (dir, ctx)
    }

    fn approve(ctx: &ToolContext, tool: &str, args: &str) -> crate::tools::ToolOutput {
        match ctx.begin(tool, args) {
            Step::Approval(p) => ctx.apply(p),
            Step::Done(out) => out,
        }
    }

    fn error_of(ctx: &ToolContext, tool: &str, args: &str) -> String {
        match ctx.begin(tool, args) {
            Step::Done(out) => {
                assert!(out.is_error, "expected an error, got: {}", out.content);
                out.content
            }
            Step::Approval(_) => panic!("expected an error, but approval was requested"),
        }
    }

    #[test]
    fn edit_shows_a_diff_and_changes_nothing_until_applied() {
        let (dir, ctx) = project(&[("a.rs", "fn main() {\n    old();\n}\n")]);
        let args =
            r#"{"path":"a.rs","old_string":"    old();","new_string":"    new();\n    extra();"}"#;
        let Step::Approval(pending) = ctx.begin("edit_file", args) else {
            panic!("an edit must ask for approval");
        };
        let ApprovalRequest::Change {
            path,
            is_new,
            diff,
            added,
            removed,
        } = &pending.request
        else {
            panic!("expected a change request");
        };
        assert_eq!(path, "a.rs");
        assert!(!is_new);
        assert_eq!((*added, *removed), (2, 1));
        assert!(
            diff.contains("--- a/a.rs") && diff.contains("+++ b/a.rs"),
            "{diff}"
        );
        assert!(
            diff.contains("-    old();") && diff.contains("+    new();"),
            "{diff}"
        );
        // Not applied yet.
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).expect("read"),
            "fn main() {\n    old();\n}\n"
        );
        let out = ctx.apply(pending);
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(out.content, "Edited a.rs (+2 -1 lines)");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.rs")).expect("read"),
            "fn main() {\n    new();\n    extra();\n}\n"
        );
        assert_eq!(ctx.journal().len(), 1);
    }

    #[test]
    fn edit_requires_an_exact_unique_match() {
        let (_d, ctx) = project(&[("a.txt", "x = 1\ny = 2\nx = 1\n    indented\n")]);
        let msg = error_of(
            &ctx,
            "edit_file",
            r#"{"path":"a.txt","old_string":"x = 1","new_string":"x = 9"}"#,
        );
        assert!(
            msg.contains("occurs 2 times") && msg.contains("lines 1, 3"),
            "{msg}"
        );

        let msg = error_of(
            &ctx,
            "edit_file",
            r#"{"path":"a.txt","old_string":"z = 5","new_string":"z"}"#,
        );
        assert!(msg.contains("was not found"), "{msg}");

        // Wrong whitespace (a tab instead of spaces): the hint points at the real line.
        let msg = error_of(
            &ctx,
            "edit_file",
            r#"{"path":"a.txt","old_string":"\tindented\n","new_string":"x"}"#,
        );
        assert!(msg.contains("appear at line 4"), "{msg}");

        assert!(
            error_of(
                &ctx,
                "edit_file",
                r#"{"path":"a.txt","old_string":"","new_string":"x"}"#
            )
            .contains("must not be empty")
        );
        assert!(
            error_of(
                &ctx,
                "edit_file",
                r#"{"path":"a.txt","old_string":"y","new_string":"y"}"#
            )
            .contains("identical")
        );
        assert!(
            error_of(
                &ctx,
                "edit_file",
                r#"{"path":"missing.txt","old_string":"a","new_string":"b"}"#
            )
            .contains("does not exist")
        );
    }

    #[test]
    fn edit_handles_crlf_files() {
        let (dir, ctx) = project(&[("win.txt", "one\r\ntwo\r\nthree\r\n")]);
        let out = approve(
            &ctx,
            "edit_file",
            r#"{"path":"win.txt","old_string":"one\ntwo","new_string":"1\n2"}"#,
        );
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            std::fs::read(dir.path().join("win.txt")).expect("read"),
            b"1\r\n2\r\nthree\r\n"
        );
    }

    #[test]
    fn write_creates_files_and_directories() {
        let (dir, ctx) = project(&[]);
        let Step::Approval(pending) = ctx.begin(
            "write_file",
            r##"{"path":"docs/new/readme.md","content":"# Hi\nline\n"}"##,
        ) else {
            panic!("a write must ask for approval");
        };
        let ApprovalRequest::Change {
            is_new,
            diff,
            added,
            removed,
            ..
        } = &pending.request
        else {
            panic!("expected a change request");
        };
        assert!(*is_new);
        assert_eq!((*added, *removed), (2, 0));
        assert!(diff.contains("--- /dev/null"), "{diff}");
        assert!(
            !dir.path().join("docs").exists(),
            "nothing written before approval"
        );
        let out = ctx.apply(pending);
        assert_eq!(out.content, "Created docs/new/readme.md (2 lines)");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("docs/new/readme.md")).expect("read"),
            "# Hi\nline\n"
        );
    }

    #[test]
    fn write_overwrites_and_detects_noops() {
        let (dir, ctx) = project(&[("a.txt", "old\n")]);
        let out = approve(&ctx, "write_file", r#"{"path":"a.txt","content":"new\n"}"#);
        assert_eq!(out.content, "Overwrote a.txt (+1 -1 lines)");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "new\n"
        );
        let out = ctx.begin("write_file", r#"{"path":"a.txt","content":"new\n"}"#);
        let Step::Done(out) = out else {
            panic!("a no-op must not ask")
        };
        assert!(
            !out.is_error && out.content.starts_with("No changes"),
            "{}",
            out.content
        );
    }

    #[test]
    fn writes_stay_inside_the_project_and_out_of_git() {
        let (dir, ctx) = project(&[("a.txt", "x")]);
        std::fs::create_dir(dir.path().join(".git")).expect("mkdir");
        assert!(
            error_of(
                &ctx,
                "write_file",
                r#"{"path":"../evil.txt","content":"x"}"#
            )
            .contains("'..'")
        );
        assert!(
            error_of(
                &ctx,
                "write_file",
                r#"{"path":"/tmp/rustedchat-evil.txt","content":"x"}"#
            )
            .contains("outside")
        );
        assert!(
            error_of(
                &ctx,
                "write_file",
                r#"{"path":".git/config","content":"x"}"#
            )
            .contains(".git")
        );
        assert!(
            error_of(
                &ctx,
                "edit_file",
                r#"{"path":".git/HEAD","old_string":"a","new_string":"b"}"#
            )
            .contains(".git")
        );
        assert!(
            error_of(
                &ctx,
                "write_file",
                r#"{"path":"a.txt/sub.txt","content":"x"}"#
            )
            .starts_with("Error:")
        );
        assert!(!std::path::Path::new("/tmp/rustedchat-evil.txt").exists());
    }

    #[test]
    fn binary_and_oversized_files_are_refused() {
        let (dir, ctx) = project(&[]);
        std::fs::write(dir.path().join("bin.dat"), b"ab\0cd").expect("write");
        assert!(
            error_of(
                &ctx,
                "edit_file",
                r#"{"path":"bin.dat","old_string":"a","new_string":"b"}"#
            )
            .contains("binary")
        );
        assert!(
            error_of(&ctx, "write_file", r#"{"path":"bin.dat","content":"x"}"#).contains("binary")
        );
        let big = "x".repeat(MAX_FILE_BYTES + 1);
        let args = serde_json::json!({"path": "big.txt", "content": big}).to_string();
        assert!(error_of(&ctx, "write_file", &args).contains("larger than"));
    }

    #[test]
    fn a_file_changed_during_approval_is_not_overwritten() {
        let (dir, ctx) = project(&[("a.txt", "one\n")]);
        let Step::Approval(pending) = ctx.begin(
            "edit_file",
            r#"{"path":"a.txt","old_string":"one","new_string":"two"}"#,
        ) else {
            panic!("expected approval");
        };
        std::fs::write(dir.path().join("a.txt"), "changed by someone else\n").expect("write");
        let out = ctx.apply(pending);
        assert!(
            out.is_error && out.content.contains("changed while waiting"),
            "{}",
            out.content
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "changed by someone else\n"
        );
        assert_eq!(ctx.journal().len(), 0);
    }

    #[test]
    fn applied_changes_can_be_undone() {
        let (dir, ctx) = project(&[("a.txt", "original\n")]);
        approve(
            &ctx,
            "edit_file",
            r#"{"path":"a.txt","old_string":"original","new_string":"edited"}"#,
        );
        approve(
            &ctx,
            "write_file",
            r#"{"path":"b.txt","content":"fresh\n"}"#,
        );
        assert_eq!(ctx.journal().last_label().as_deref(), Some("create b.txt"));
        ctx.journal().undo_last().expect("undo create");
        assert!(!dir.path().join("b.txt").exists());
        ctx.journal().undo_last().expect("undo edit");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "original\n"
        );
    }

    #[test]
    fn long_diffs_are_cut_for_display() {
        let big: String = (0..3000).map(|i| format!("line {i}\n")).collect();
        let (diff, added, _) = unified_diff("big.txt", None, &big);
        assert_eq!(added, 3000);
        assert!(diff.contains("more diff lines not shown"));
        assert!(diff.lines().count() <= MAX_DIFF_LINES + 1);
    }
}
