//! `read_file`: a text file (or a line range of it) with line numbers.

use serde::Deserialize;
use serde_json::json;

use super::{ToolContext, ToolError, lenient_usize};
use crate::providers::ToolSpec;

/// Files above this size are refused (read a range of a smaller file instead).
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 2000;
/// Characters kept free for the header line and the truncation hint.
const RESERVED_CHARS: usize = 200;

#[derive(Debug, Deserialize)]
pub struct Args {
    path: String,
    #[serde(default, deserialize_with = "lenient_usize")]
    start_line: Option<usize>,
    #[serde(default, deserialize_with = "lenient_usize")]
    end_line: Option<usize>,
}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "read_file".into(),
        description: "Read a text file from the project. Output has line numbers. \
            Large files are cut off: pass start_line/end_line (1-based, inclusive) to read a range."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "File path relative to the project root." },
                "start_line": { "type": "integer", "description": "First line to read (1-based)." },
                "end_line": { "type": "integer", "description": "Last line to read (inclusive)." }
            },
            "required": ["path"]
        }),
    }
}

pub fn run(ctx: &ToolContext, args: Args) -> Result<String, ToolError> {
    let path = ctx.sandbox().resolve(&args.path)?;
    let rel = ctx.sandbox().relative(&path);
    if path.is_dir() {
        return Err(ToolError::Failed(format!(
            "'{rel}' is a directory; use list_dir"
        )));
    }
    let size = std::fs::metadata(&path)
        .map_err(|e| ToolError::Failed(format!("cannot read '{rel}': {e}")))?
        .len();
    if size > MAX_FILE_BYTES {
        return Err(ToolError::Failed(format!(
            "'{rel}' is {:.1} MB, over the {} MB limit; use search to find the relevant part",
            size as f64 / 1_048_576.0,
            MAX_FILE_BYTES / 1_048_576
        )));
    }
    let bytes =
        std::fs::read(&path).map_err(|e| ToolError::Failed(format!("cannot read '{rel}': {e}")))?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Err(ToolError::Failed(format!(
            "'{rel}' looks like a binary file"
        )));
    }
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    let total = lines.len();
    if total == 0 {
        return Ok(format!("[{rel}: empty file]"));
    }

    let start = args.start_line.unwrap_or(1);
    let end = args.end_line.unwrap_or(total).min(total);
    if start == 0 {
        return Err(ToolError::InvalidArgs("start_line is 1-based".into()));
    }
    if start > total {
        return Err(ToolError::Failed(format!(
            "'{rel}' has only {total} lines (start_line = {start})"
        )));
    }
    if end < start {
        return Err(ToolError::InvalidArgs(format!(
            "end_line ({end}) is before start_line ({start})"
        )));
    }

    // Keep room for the header and the "continue with" hint so the global
    // safety-net truncation never cuts the hint off.
    let budget = ctx.budget_chars().saturating_sub(RESERVED_CHARS).max(80);
    let width = total.to_string().len();
    let mut body = String::new();
    let mut shown_to = start - 1;
    let mut used = 0usize;
    for (offset, line) in lines[start - 1..end].iter().enumerate() {
        let number = start + offset;
        let mut line = (*line).to_string();
        if line.chars().count() > MAX_LINE_CHARS {
            line = line.chars().take(MAX_LINE_CHARS).collect::<String>() + " …[line cut]";
        }
        let row = format!("{number:>width$}\t{line}\n");
        // Always show at least one line, otherwise a huge line would hide the file.
        if used + row.len() > budget && shown_to >= start {
            break;
        }
        used += row.len();
        body.push_str(&row);
        shown_to = number;
    }

    let mut out = format!("[{rel} | lines {start}-{shown_to} of {total}]\n{body}");
    if shown_to < end {
        out.push_str(&format!(
            "[truncated at line {shown_to} to save context. Continue with start_line={}, or narrow the range.]\n",
            shown_to + 1
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(files: &[(&str, &[u8])]) -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, content) in files {
            std::fs::write(dir.path().join(name), content).expect("write");
        }
        let ctx = ToolContext::new(dir.path(), 4000).expect("ctx");
        (dir, ctx)
    }

    #[test]
    fn reads_whole_file_with_line_numbers() {
        let (_d, ctx) = project(&[("a.txt", b"one\ntwo\nthree\n")]);
        let out = ctx.execute("read_file", r#"{"path":"a.txt"}"#);
        assert!(!out.is_error, "{}", out.content);
        assert_eq!(
            out.content,
            "[a.txt | lines 1-3 of 3]\n1\tone\n2\ttwo\n3\tthree\n"
        );
    }

    #[test]
    fn reads_a_range_including_string_numbers() {
        let (_d, ctx) = project(&[("a.txt", b"one\ntwo\nthree\nfour\n")]);
        let out = ctx.execute(
            "read_file",
            r#"{"path":"a.txt","start_line":2,"end_line":"3"}"#,
        );
        assert_eq!(out.content, "[a.txt | lines 2-3 of 4]\n2\ttwo\n3\tthree\n");
        let out = ctx.execute(
            "read_file",
            r#"{"path":"a.txt","start_line":3,"end_line":99}"#,
        );
        assert!(out.content.starts_with("[a.txt | lines 3-4 of 4]"));
    }

    #[test]
    fn rejects_bad_ranges_binary_and_directories() {
        let (d, ctx) = project(&[("a.txt", b"one\n"), ("bin.dat", b"ab\0cd")]);
        std::fs::create_dir(d.path().join("sub")).expect("mkdir");
        let err = |args: &str| ctx.execute("read_file", args);
        assert!(
            err(r#"{"path":"a.txt","start_line":5}"#)
                .content
                .contains("only 1 lines")
        );
        assert!(
            err(r#"{"path":"a.txt","start_line":0}"#)
                .content
                .contains("1-based")
        );
        assert!(err(r#"{"path":"a.txt","start_line":2,"end_line":1}"#).is_error);
        assert!(err(r#"{"path":"bin.dat"}"#).content.contains("binary"));
        assert!(err(r#"{"path":"sub"}"#).content.contains("directory"));
        assert!(
            err(r#"{"path":"missing.txt"}"#)
                .content
                .contains("does not exist")
        );
    }

    #[test]
    fn truncation_tells_the_model_where_to_continue() {
        let dir = tempfile::tempdir().expect("tempdir");
        let big: String = (1..=500).map(|i| format!("line {i}\n")).collect();
        std::fs::write(dir.path().join("big.txt"), big).expect("write");
        let ctx = ToolContext::new(dir.path(), 100).expect("ctx"); // ~350 chars
        let out = ctx.execute("read_file", r#"{"path":"big.txt"}"#);
        assert!(!out.is_error);
        assert!(out.content.contains("of 500]"), "{}", out.content);
        let hint = out.content.lines().last().expect("hint");
        assert!(hint.contains("Continue with start_line="), "{hint}");
        // The hinted continuation point really is the next unread line.
        let shown_to: usize = out
            .content
            .lines()
            .rev()
            .nth(1)
            .and_then(|l| l.split_whitespace().next())
            .and_then(|n| n.parse().ok())
            .expect("last shown line number");
        assert!(hint.contains(&format!("start_line={}", shown_to + 1)));
    }

    #[test]
    fn empty_file_and_overlong_lines() {
        let long = "x".repeat(5000);
        let (_d, ctx) = project(&[("empty.txt", b""), ("long.txt", long.as_bytes())]);
        assert!(
            ctx.execute("read_file", r#"{"path":"empty.txt"}"#)
                .content
                .contains("empty file")
        );
        let out = ctx.execute("read_file", r#"{"path":"long.txt"}"#);
        assert!(out.content.contains("[line cut]"));
        assert!(out.content.len() < 2300);
    }
}
