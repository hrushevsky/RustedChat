//! Turning a chat into a file: Markdown (to keep or paste elsewhere) or one
//! self-contained HTML page (to open in a browser or send to someone).
//!
//! Only what was said is exported: messages, attached file names and tool calls
//! with their results. Reasoning ("thinking") and error notices are left out.

use crate::attach;
use crate::providers::{Message, Role, ToolCall};

/// What an export needs to know about the chat.
#[derive(Debug, Clone, Copy)]
pub struct Header<'a> {
    pub title: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
}

/// The whole chat as Markdown.
pub fn to_markdown(header: Header, messages: &[Message]) -> String {
    let mut out = format!("# {}\n\n", one_line(header.title));
    if !header.model.is_empty() {
        out.push_str(&format!(
            "*{} / {}*\n\n",
            one_line(header.provider),
            one_line(header.model)
        ));
    }
    for (i, m) in messages.iter().enumerate() {
        match m.role {
            Role::User => {
                out.push_str("## You\n\n");
                let (files, rest) = attach::split(&m.content);
                for f in files {
                    out.push_str(&format!("*Attached: {} ({} lines)*\n\n", f.name, f.lines));
                }
                if !rest.trim().is_empty() {
                    out.push_str(rest.trim_end());
                    out.push_str("\n\n");
                }
            }
            Role::Assistant => {
                out.push_str("## Assistant\n\n");
                if !m.content.trim().is_empty() {
                    out.push_str(m.content.trim_end());
                    out.push_str("\n\n");
                }
                for call in &m.tool_calls {
                    out.push_str(&tool_call_markdown(call, result_of(messages, i, call)));
                }
            }
            // Results are written with their call; the system prompt is not part of the chat.
            Role::Tool | Role::System => {}
        }
    }
    out
}

/// The reply of one assistant message as plain Markdown (what "Copy" puts on the clipboard).
pub fn reply_text(message: &Message) -> String {
    message.content.trim().to_string()
}

fn result_of<'a>(messages: &'a [Message], after: usize, call: &ToolCall) -> Option<&'a str> {
    messages[after + 1..].iter().find_map(|m| {
        (m.role == Role::Tool && m.tool_call_id.as_deref() == Some(call.id.as_str()))
            .then_some(m.content.as_str())
    })
}

fn tool_call_markdown(call: &ToolCall, result: Option<&str>) -> String {
    let mut s = format!("**Tool call:** `{}`\n\n", call.name.replace('`', "'"));
    s.push_str(&fenced("json", &pretty(&call.arguments)));
    if let Some(r) = result {
        s.push_str("**Result:**\n\n");
        s.push_str(&fenced("text", r));
    }
    s
}

/// A fenced code block whose fence is longer than any run of backticks inside.
fn fenced(lang: &str, body: &str) -> String {
    let longest = body
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or(0)
        .max(2);
    let fence = "`".repeat(longest + 1);
    format!(
        "{fence}{lang}\n{}\n{fence}\n\n",
        body.trim_end_matches('\n')
    )
}

fn pretty(arguments: &str) -> String {
    serde_json::from_str::<serde_json::Value>(arguments)
        .and_then(|v| serde_json::to_string_pretty(&v))
        .unwrap_or_else(|_| arguments.to_string())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The whole chat as one HTML page with its own style (light and dark).
pub fn to_html(header: Header, messages: &[Message]) -> String {
    let mut body = String::new();
    for (i, m) in messages.iter().enumerate() {
        match m.role {
            Role::User => {
                let (files, rest) = attach::split(&m.content);
                body.push_str("<section class=\"msg user\"><h2>You</h2>\n");
                for f in files {
                    body.push_str(&format!(
                        "<p class=\"file\">Attached: {} ({} lines)</p>\n",
                        escape(&f.name),
                        f.lines
                    ));
                }
                if !rest.trim().is_empty() {
                    body.push_str(&markdown_html(rest.trim_end()));
                }
                body.push_str("</section>\n");
            }
            Role::Assistant => {
                body.push_str("<section class=\"msg assistant\"><h2>Assistant</h2>\n");
                if !m.content.trim().is_empty() {
                    body.push_str(&markdown_html(m.content.trim_end()));
                }
                for call in &m.tool_calls {
                    body.push_str(&tool_call_html(call, result_of(messages, i, call)));
                }
                body.push_str("</section>\n");
            }
            Role::Tool | Role::System => {}
        }
    }
    let meta = if header.model.is_empty() {
        String::new()
    } else {
        format!(
            "<p class=\"meta\">{} / {}</p>\n",
            escape(&one_line(header.provider)),
            escape(&one_line(header.model))
        )
    };
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{title}</title>\n<style>\n{STYLE}</style>\n</head>\n<body>\n<main>\n\
         <h1>{title}</h1>\n{meta}{body}</main>\n</body>\n</html>\n",
        title = escape(&one_line(header.title)),
    )
}

fn tool_call_html(call: &ToolCall, result: Option<&str>) -> String {
    let mut s = format!(
        "<details class=\"tool\"><summary>Tool call: <code>{}</code></summary>\n\
         <pre>{}</pre>\n",
        escape(&call.name),
        escape(&pretty(&call.arguments))
    );
    if let Some(r) = result {
        s.push_str(&format!("<p>Result:</p>\n<pre>{}</pre>\n", escape(r)));
    }
    s.push_str("</details>\n");
    s
}

/// Markdown to HTML. Raw HTML inside the text is escaped, not passed through,
/// so a model reply (or a pasted page) cannot put a script into the export.
fn markdown_html(md: &str) -> String {
    use pulldown_cmark::{Event, Options, Parser, html};
    let parser =
        Parser::new_ext(md, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH).map(|event| {
            match event {
                Event::Html(h) | Event::InlineHtml(h) => Event::Text(h),
                other => other,
            }
        });
    let mut out = String::new();
    html::push_html(&mut out, parser);
    out
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A file name for an export: the title without characters that file systems dislike.
pub fn file_stem(title: &str) -> String {
    let cleaned: String = title
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '-' | '_' | ' ' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim().trim_matches('.').trim();
    let short: String = cleaned.chars().take(60).collect();
    if short.is_empty() {
        "chat".into()
    } else {
        short
    }
}

const STYLE: &str = "\
:root { color-scheme: light dark; --bg:#ffffff; --fg:#1d1f24; --card:#f3f4f7; --user:#e3ecfb; --line:#d5d8df; --muted:#6a6f7a; }
@media (prefers-color-scheme: dark) { :root { --bg:#16181d; --fg:#e4e6eb; --card:#1f2229; --user:#1d2b46; --line:#2e323b; --muted:#9097a3; } }
body { margin:0; background:var(--bg); color:var(--fg); font:16px/1.55 system-ui, sans-serif; }
main { max-width:52rem; margin:0 auto; padding:1.5rem 1rem 4rem; }
h1 { font-size:1.5rem; margin:0 0 .25rem; }
.meta { color:var(--muted); margin:0 0 1.5rem; font-size:.9rem; }
.msg { border:1px solid var(--line); background:var(--card); border-radius:10px; padding:.25rem 1rem .5rem; margin:1rem 0; }
.msg.user { background:var(--user); }
.msg h2 { font-size:.85rem; text-transform:uppercase; letter-spacing:.05em; color:var(--muted); margin:.6rem 0 .3rem; }
pre { overflow:auto; background:var(--bg); border:1px solid var(--line); border-radius:8px; padding:.7rem; font-size:.88rem; }
code { font-family:ui-monospace, monospace; }
table { border-collapse:collapse; } td, th { border:1px solid var(--line); padding:.3rem .6rem; }
details.tool { border-top:1px dashed var(--line); margin-top:.6rem; padding-top:.4rem; }
.file { color:var(--muted); font-size:.9rem; }
";

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> Header<'static> {
        Header {
            title: "Where to fish",
            provider: "ollama",
            model: "qwen3-coder:30b",
        }
    }

    fn chat() -> Vec<Message> {
        let mut reply = Message::assistant("Try the **lake**:\n\n```rust\nfn main() {}\n```");
        reply.tool_calls.push(ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"a.txt"}"#.into(),
        });
        vec![
            Message::user("where to fish?"),
            reply,
            Message::tool_result("c1", "file contents"),
        ]
    }

    #[test]
    fn markdown_has_the_title_roles_code_and_tool_results() {
        let md = to_markdown(header(), &chat());
        assert!(md.starts_with("# Where to fish\n"), "{md}");
        assert!(md.contains("*ollama / qwen3-coder:30b*"));
        assert!(md.contains("## You\n\nwhere to fish?"));
        assert!(md.contains("## Assistant\n\nTry the **lake**"));
        assert!(md.contains("```rust\nfn main() {}\n```"));
        assert!(md.contains("**Tool call:** `read_file`"));
        assert!(
            md.contains("\"path\": \"a.txt\""),
            "arguments are pretty-printed"
        );
        assert!(md.contains("**Result:**"));
        assert!(md.contains("file contents"));
    }

    #[test]
    fn a_tool_result_inside_backticks_cannot_break_out_of_its_fence() {
        let mut msgs = chat();
        msgs[2] = Message::tool_result("c1", "before\n```\nescaped?\n```\nafter");
        let md = to_markdown(header(), &msgs);
        assert!(
            md.contains("````text\nbefore\n```\nescaped?\n```\nafter\n````"),
            "{md}"
        );
    }

    #[test]
    fn attached_files_are_named_and_not_dumped() {
        let (composed, _) = attach::compose(
            &[attach::Attachment {
                name: "notes.txt".into(),
                text: "secret line\nsecond".into(),
            }],
            100_000,
            "look",
        );
        let md = to_markdown(header(), &[Message::user(composed)]);
        assert!(md.contains("*Attached: notes.txt (2 lines)*"), "{md}");
        assert!(
            !md.contains("secret line"),
            "the file body is not exported: {md}"
        );
        assert!(md.contains("look"));
    }

    #[test]
    fn html_is_a_complete_page_and_never_runs_scripts() {
        let mut msgs = chat();
        msgs[0] = Message::user("hi <script>alert(1)</script> & <b>bold</b>");
        msgs[1].content = "reply <img src=x onerror=alert(2)> and `<code>`".into();
        let html = to_html(
            Header {
                title: "<b>x</b>",
                ..header()
            },
            &msgs,
        );
        assert!(html.starts_with("<!doctype html>"));
        assert!(
            html.contains("<title>&lt;b&gt;x&lt;/b&gt;</title>"),
            "title is escaped"
        );
        assert!(!html.contains("<script>"), "no script tag survives: {html}");
        assert!(!html.contains("<img"), "raw html is shown as text: {html}");
        assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
        assert!(html.contains("<strong>lake</strong>") || html.contains("reply"));
        assert!(html.contains("<details class=\"tool\">"));
        assert!(html.contains("file contents"));
    }

    #[test]
    fn markdown_in_html_becomes_markup() {
        let html = to_html(header(), &chat());
        assert!(html.contains("<strong>lake</strong>"), "{html}");
        assert!(
            html.contains("<pre><code class=\"language-rust\">"),
            "{html}"
        );
    }

    #[test]
    fn the_copied_reply_is_the_message_text_only() {
        let mut m = Message::assistant("  the answer\n\n");
        m.tool_calls.push(ToolCall {
            id: "x".into(),
            name: "t".into(),
            arguments: "{}".into(),
        });
        assert_eq!(reply_text(&m), "the answer");
    }

    #[test]
    fn file_names_are_safe_and_never_empty() {
        assert_eq!(file_stem("Where to fish?"), "Where to fish_");
        assert_eq!(file_stem("a/b\\c:d"), "a_b_c_d");
        assert_eq!(file_stem("  ... "), "chat");
        assert_eq!(file_stem(""), "chat");
        assert_eq!(file_stem("щука в озері"), "щука в озері");
        assert!(file_stem(&"x".repeat(200)).chars().count() <= 60);
    }
}
