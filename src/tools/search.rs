//! `search`: regex search over file contents (respects `.gitignore`).

use ignore::WalkBuilder;
use ignore::overrides::OverrideBuilder;
use regex::RegexBuilder;
use serde::Deserialize;
use serde_json::json;

use super::{ToolContext, ToolError, lenient_string};
use crate::providers::ToolSpec;

const MAX_MATCHES: usize = 200;
const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 200;

#[derive(Debug, Deserialize)]
pub struct Args {
    #[serde(default, deserialize_with = "lenient_string")]
    pattern: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    path: Option<String>,
    #[serde(default, deserialize_with = "lenient_string")]
    glob: Option<String>,
}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "search".into(),
        description: "Search file contents with a regular expression (Rust regex syntax). \
            Returns 'path:line: text' matches. Respects .gitignore and skips binary files. \
            To find files by NAME instead, give only `glob` (for example '*.md') and no pattern: \
            the matching file paths are listed."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "pattern": { "type": "string", "description": "Regular expression to look for inside files, e.g. 'fn \\w+_test'. Escape special characters. Leave out to list files by `glob`." },
                "path": { "type": "string", "description": "Directory or file to search, relative to the project root. Default: the root." },
                "glob": { "type": "string", "description": "Only search files matching this glob, e.g. '*.rs' or 'src/**/*.ts'." }
            },
            "required": []
        }),
    }
}

pub fn run(ctx: &ToolContext, args: Args) -> Result<String, ToolError> {
    let pattern = args.pattern.as_deref().filter(|p| !p.is_empty());
    if pattern.is_none() && args.glob.is_none() {
        return Err(ToolError::InvalidArgs(
            "give `pattern` (text to look for inside files) and/or `glob` (file names, e.g. '*.md'). \
             With only `glob`, the matching files are listed."
                .into(),
        ));
    }
    let regex = pattern
        .map(|p| {
            RegexBuilder::new(p)
                .size_limit(10 * 1024 * 1024)
                .build()
                .map_err(|e| {
                    ToolError::InvalidArgs(format!(
                        "invalid regex ({e}). Escape special characters such as ( ) [ ] {{ }} . * + ? with a backslash."
                    ))
                })
        })
        .transpose()?;

    let base = ctx.sandbox().resolve(args.path.as_deref().unwrap_or("."))?;
    let mut walker = WalkBuilder::new(&base);
    walker.require_git(false).sort_by_file_path(|a, b| a.cmp(b));
    if let Some(glob) = &args.glob {
        let root = if base.is_dir() {
            base.clone()
        } else {
            base.parent().unwrap_or(ctx.root()).to_path_buf()
        };
        let mut overrides = OverrideBuilder::new(root);
        overrides
            .add(glob)
            .map_err(|e| ToolError::InvalidArgs(format!("invalid glob '{glob}': {e}")))?;
        walker.overrides(
            overrides
                .build()
                .map_err(|e| ToolError::InvalidArgs(format!("invalid glob '{glob}': {e}")))?,
        );
    }

    let mut matches: Vec<String> = Vec::new();
    let mut files_with_matches = 0usize;
    let mut files_scanned = 0usize;
    let mut capped = false;

    'files: for entry in walker.build().flatten() {
        // Symlinks are not followed, so only real files are read.
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        let Some(regex) = &regex else {
            // Only a glob: list the file names.
            if matches.len() >= MAX_MATCHES {
                capped = true;
                break 'files;
            }
            matches.push(ctx.sandbox().relative(entry.path()));
            continue;
        };
        if entry
            .metadata()
            .map(|m| m.len() > MAX_FILE_BYTES)
            .unwrap_or(true)
        {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        if bytes.iter().take(8192).any(|&b| b == 0) {
            continue; // binary
        }
        files_scanned += 1;
        let text = String::from_utf8_lossy(&bytes);
        let rel = ctx.sandbox().relative(entry.path());
        let mut hit = false;
        for (idx, line) in text.lines().enumerate() {
            if !regex.is_match(line) {
                continue;
            }
            if matches.len() >= MAX_MATCHES {
                capped = true;
                break 'files;
            }
            hit = true;
            matches.push(format!("{rel}:{}: {}", idx + 1, shorten(line.trim())));
        }
        if hit {
            files_with_matches += 1;
        }
    }

    let glob = args.glob.as_deref().unwrap_or("");
    if regex.is_none() {
        if matches.is_empty() {
            return Ok(format!("No files match '{glob}'."));
        }
        let mut out = format!("{} files match '{glob}'\n", matches.len());
        for m in &matches {
            out.push_str(m);
            out.push('\n');
        }
        if capped {
            out.push_str(&format!(
                "[stopped after {MAX_MATCHES} files. Narrow the path or glob.]\n"
            ));
        }
        return Ok(out);
    }
    let pattern = pattern.unwrap_or_default();
    if matches.is_empty() {
        return Ok(format!(
            "No matches for /{pattern}/ in {files_scanned} files."
        ));
    }
    let mut out = format!(
        "{} matches in {files_with_matches} files for /{pattern}/\n",
        matches.len()
    );
    for m in &matches {
        out.push_str(m);
        out.push('\n');
    }
    if capped {
        out.push_str(&format!(
            "[stopped after {MAX_MATCHES} matches. Narrow the pattern, path or glob.]\n"
        ));
    }
    Ok(out)
}

fn shorten(line: &str) -> String {
    if line.chars().count() <= MAX_LINE_CHARS {
        return line.to_string();
    }
    line.chars().take(MAX_LINE_CHARS).collect::<String>() + " …"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let p = dir.path();
        std::fs::create_dir_all(p.join("src/inner")).expect("mkdir");
        std::fs::create_dir_all(p.join("target")).expect("mkdir");
        std::fs::write(p.join("src/main.rs"), "fn main() {\n    run_app();\n}\n").expect("write");
        std::fs::write(
            p.join("src/inner/lib.rs"),
            "pub fn run_app() {}\n// run_app docs\n",
        )
        .expect("write");
        std::fs::write(p.join("src/notes.md"), "call run_app here\n").expect("write");
        std::fs::write(p.join("target/gen.rs"), "fn run_app() {}\n").expect("write");
        std::fs::write(p.join("blob.bin"), b"run_app\0binary").expect("write");
        std::fs::write(p.join(".gitignore"), "target/\n").expect("write");
        let ctx = ToolContext::new(p, 4000).expect("ctx");
        (dir, ctx)
    }

    #[test]
    fn finds_matches_with_paths_and_line_numbers() {
        let (_d, ctx) = project();
        let out = ctx.execute("search", r#"{"pattern":"run_app"}"#);
        assert!(!out.is_error, "{}", out.content);
        let t = &out.content;
        assert!(t.contains("src/main.rs:2: run_app();"), "{t}");
        assert!(t.contains("src/inner/lib.rs:1: pub fn run_app() {}"), "{t}");
        assert!(t.contains("src/notes.md:1:"), "{t}");
        assert!(!t.contains("target/"), "gitignored files skipped: {t}");
        assert!(!t.contains("blob.bin"), "binary files skipped: {t}");
        assert!(t.starts_with("4 matches in 3 files"), "{t}");
    }

    #[test]
    fn glob_and_path_narrow_the_search() {
        let (_d, ctx) = project();
        let out = ctx.execute("search", r#"{"pattern":"run_app","glob":"*.rs"}"#);
        assert!(
            out.content.contains("src/main.rs") && !out.content.contains("notes.md"),
            "{}",
            out.content
        );
        let out = ctx.execute("search", r#"{"pattern":"run_app","path":"src/inner"}"#);
        assert!(
            out.content.contains("lib.rs") && !out.content.contains("main.rs"),
            "{}",
            out.content
        );
        let out = ctx.execute("search", r#"{"pattern":"run_app","path":"src/main.rs"}"#);
        assert!(
            out.content.starts_with("1 matches in 1 files"),
            "{}",
            out.content
        );
    }

    #[test]
    fn reports_no_matches_and_bad_input() {
        let (_d, ctx) = project();
        assert!(
            ctx.execute("search", r#"{"pattern":"zzz_not_there"}"#)
                .content
                .starts_with("No matches")
        );
        let bad = ctx.execute("search", r#"{"pattern":"fn ("}"#);
        assert!(
            bad.is_error && bad.content.contains("Escape special characters"),
            "{}",
            bad.content
        );
        assert!(ctx.execute("search", r#"{"pattern":""}"#).is_error);
        assert!(
            ctx.execute("search", r#"{"pattern":"x","path":"../.."}"#)
                .is_error
        );
        assert!(
            ctx.execute("search", r#"{"pattern":"x","glob":"[bad"}"#)
                .is_error
        );
    }

    #[test]
    fn caps_the_number_of_matches() {
        let dir = tempfile::tempdir().expect("tempdir");
        let many: String = (0..500).map(|i| format!("hit {i}\n")).collect();
        std::fs::write(dir.path().join("many.txt"), many).expect("write");
        let ctx = ToolContext::new(dir.path(), 50_000).expect("ctx");
        let out = ctx.execute("search", r#"{"pattern":"hit"}"#);
        assert!(
            out.content.starts_with("200 matches"),
            "{}",
            &out.content[..60]
        );
        assert!(out.content.contains("stopped after 200 matches"));
    }

    #[cfg(unix)]
    #[test]
    fn never_follows_symlinks_out_of_the_project() {
        let (project, _o, _) = {
            let (d, ctx) = project();
            (d, ctx, ())
        };
        let outside = tempfile::tempdir().expect("tempdir");
        std::fs::write(outside.path().join("secret.txt"), "run_app secret").expect("write");
        std::os::unix::fs::symlink(outside.path(), project.path().join("escape")).expect("symlink");
        std::os::unix::fs::symlink(
            outside.path().join("secret.txt"),
            project.path().join("escape_file"),
        )
        .expect("symlink");
        let ctx = ToolContext::new(project.path(), 4000).expect("ctx");
        let out = ctx.execute("search", r#"{"pattern":"run_app"}"#);
        assert!(!out.content.contains("secret"), "{}", out.content);
        assert!(!out.content.contains("escape"), "{}", out.content);
    }

    #[test]
    fn a_glob_alone_lists_files_by_name() {
        let (_d, ctx) = project();
        let out = ctx.execute("search", r#"{"glob":"*.md","path":"."}"#);
        assert!(!out.is_error, "{}", out.content);
        assert!(
            out.content.contains("1 files match '*.md'"),
            "{}",
            out.content
        );
        assert!(out.content.contains("src/notes.md"), "{}", out.content);
        assert!(!out.content.contains("main.rs"), "{}", out.content);

        // Ignored folders stay out, like for content searches.
        let out = ctx.execute("search", r#"{"glob":"*.rs"}"#);
        assert!(out.content.contains("src/main.rs"), "{}", out.content);
        assert!(!out.content.contains("target/gen.rs"), "{}", out.content);

        let out = ctx.execute("search", r#"{"glob":"*.nothing"}"#);
        assert!(!out.is_error);
        assert!(out.content.contains("No files match"), "{}", out.content);
        // An empty pattern counts as no pattern.
        let out = ctx.execute("search", r#"{"pattern":"","glob":"*.md"}"#);
        assert!(out.content.contains("src/notes.md"), "{}", out.content);
    }

    #[test]
    fn a_call_with_neither_pattern_nor_glob_is_explained_with_the_usage() {
        let (_d, ctx) = project();
        let out = ctx.execute("search", r#"{"path":"."}"#);
        assert!(out.is_error);
        assert!(out.content.contains("`pattern`"), "{}", out.content);
        assert!(
            out.content
                .contains("Correct usage: search(glob?: string, path?: string, pattern?: string)"),
            "{}",
            out.content
        );
        // Other tools get their usage too when an argument is missing.
        let out = ctx.execute("read_file", "{}");
        assert!(out.is_error);
        assert!(
            out.content
                .contains("Correct usage: read_file(path: string"),
            "{}",
            out.content
        );
    }
}
