//! Markdown for model replies, with code blocks drawn by us: syntax colours and
//! a "Copy" icon button (painted, not a font glyph). Everything else (headings, lists, emphasis,
//! inline code, tables) is left to `egui_commonmark`.

use super::icons;
use egui::RichText;
use egui::text::LayoutJob;
use egui_commonmark::{CommonMarkCache, CommonMarkViewer};
use egui_extras::syntax_highlighting::{self, CodeTheme};

/// A piece of a reply: prose, or a fenced code block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Block {
    Text(String),
    Code {
        /// What follows the opening fence, e.g. `rust`; may be empty.
        lang: String,
        code: String,
        /// The closing fence has arrived (false while the reply still streams).
        closed: bool,
    },
}

/// A fence line: up to three spaces, then three or more backticks or tildes.
/// Returns the fence character, its length and the rest of the line.
fn fence(line: &str) -> Option<(char, usize, &str)> {
    let trimmed = line.trim_start_matches(' ');
    if line.len() - trimmed.len() > 3 {
        return None;
    }
    let c = trimmed.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let n = trimmed.chars().take_while(|&x| x == c).count();
    (n >= 3).then(|| (c, n, &trimmed[n..]))
}

/// Splits a reply into prose and fenced code blocks. An unclosed fence (the
/// reply is still arriving) is a code block that is not `closed` yet.
pub fn split_blocks(md: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut text = String::new();
    let mut open: Option<(char, usize, String, String)> = None; // fence char, length, lang, code

    for line in md.split_inclusive('\n') {
        let bare = line.trim_end_matches(['\n', '\r']);
        match &mut open {
            None => match fence(bare) {
                // A backtick fence may not have backticks in its info string
                // (that would be inline code such as ```x``` on one line).
                Some((c, n, info)) if !(c == '`' && info.contains('`')) => {
                    if !text.is_empty() {
                        blocks.push(Block::Text(std::mem::take(&mut text)));
                    }
                    let lang = info.split_whitespace().next().unwrap_or("").to_string();
                    open = Some((c, n, lang, String::new()));
                }
                _ => text.push_str(line),
            },
            Some((c, n, lang, code)) => {
                let closes = fence(bare).is_some_and(|(fc, fnum, rest)| {
                    fc == *c && fnum >= *n && rest.trim().is_empty()
                });
                if closes {
                    blocks.push(Block::Code {
                        lang: std::mem::take(lang),
                        code: std::mem::take(code),
                        closed: true,
                    });
                    open = None;
                } else {
                    code.push_str(line);
                }
            }
        }
    }
    if let Some((_, _, lang, code)) = open {
        blocks.push(Block::Code {
            lang,
            code,
            closed: false,
        });
    }
    if !text.is_empty() {
        blocks.push(Block::Text(text));
    }
    blocks
}

/// The name the highlighter knows a language by.
fn syntax_name(lang: &str) -> String {
    match lang.to_lowercase().as_str() {
        "rust" => "rs",
        "python" | "python3" => "py",
        "javascript" | "node" => "js",
        "typescript" => "ts",
        "bash" | "shell" | "zsh" | "console" => "sh",
        "c++" | "cplusplus" => "cpp",
        "c#" | "csharp" => "cs",
        "golang" => "go",
        "yml" => "yaml",
        "markdown" => "md",
        "" => "txt",
        other => return other.to_string(),
    }
    .to_string()
}

/// The coloured text of a code block (memoised by egui between frames).
pub fn highlighted(ui: &egui::Ui, code: &str, lang: &str) -> LayoutJob {
    let theme = CodeTheme::from_style(ui.style());
    let mut job = syntax_highlighting::highlight(
        ui.ctx(),
        ui.style(),
        &theme,
        code.strip_suffix('\n').unwrap_or(code),
        &syntax_name(lang),
    );
    job.wrap.max_width = f32::INFINITY; // long lines scroll sideways instead of wrapping
    job
}

/// How long the tick stays on the copy button.
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

/// A small icon button that puts `text` on the clipboard and shows a tick for a
/// moment. `label` is its accessible name, `hint` the tooltip.
pub fn copy_button(ui: &mut egui::Ui, id: egui::Id, label: &str, hint: &str, text: &str) {
    let copied_at: Option<std::time::Instant> = ui.data(|d| d.get_temp(id));
    let recently = copied_at.is_some_and(|t| t.elapsed() < COPIED_FOR);
    let (icon, tint) = if recently {
        (icons::Icon::Check, Some(super::theme::OK))
    } else {
        (
            icons::Icon::Copy,
            Some(super::theme::muted(ui.visuals().dark_mode)),
        )
    };
    let size = egui::vec2(26.0, 20.0);
    let clicked = ui
        .add_enabled_ui(!text.is_empty(), |ui| {
            icons::icon_button(ui, id, size, icon, label, tint, None).on_hover_text(hint)
        })
        .inner
        .clicked();
    if clicked {
        ui.ctx().copy_text(text.to_string());
        ui.data_mut(|d| d.insert_temp(id, std::time::Instant::now()));
        ui.ctx().request_repaint_after(COPIED_FOR);
    }
}

fn code_block(ui: &mut egui::Ui, id: egui::Id, lang: &str, code: &str, closed: bool) {
    egui::Frame::new()
        .fill(ui.visuals().extreme_bg_color)
        .stroke(ui.visuals().widgets.noninteractive.bg_stroke)
        .corner_radius(ui.visuals().widgets.noninteractive.corner_radius)
        .inner_margin(6.0)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let name = if lang.is_empty() { "code" } else { lang };
                ui.label(RichText::new(name).small().weak());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    copy_button(
                        ui,
                        id.with("copy"),
                        "Copy code",
                        "Copy this code to the clipboard",
                        code.strip_suffix('\n').unwrap_or(code),
                    );
                    if !closed {
                        ui.weak("writing...");
                    }
                });
            });
            let job = highlighted(ui, code, lang);
            egui::ScrollArea::horizontal()
                .id_salt(id.with("scroll"))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.add(egui::Label::new(job).selectable(true).extend());
                });
        });
}

/// Draws a reply: prose through the Markdown renderer, code blocks as above.
pub fn show(
    ui: &mut egui::Ui,
    cache: &mut CommonMarkCache,
    md: &str,
    salt: impl std::hash::Hash + std::fmt::Debug,
) {
    let salt = ui.scope_id().with(salt);
    for (i, block) in split_blocks(md).iter().enumerate() {
        let id = salt.with(i);
        match block {
            Block::Text(text) => {
                ui.push_id(id, |ui| {
                    CommonMarkViewer::new().show(ui, cache, text);
                });
            }
            Block::Code { lang, code, closed } => {
                ui.add_space(2.0);
                code_block(ui, id, lang, code, *closed);
                ui.add_space(2.0);
            }
        }
    }
}

/// Used by tests: whether a layout job uses more than one text colour.
#[cfg(test)]
fn colour_count(job: &LayoutJob) -> usize {
    let mut colours: Vec<egui::Color32> = job.sections.iter().map(|s| s.format.color).collect();
    colours.sort_by_key(|c| c.to_array());
    colours.dedup();
    colours.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn code(lang: &str, code: &str, closed: bool) -> Block {
        Block::Code {
            lang: lang.into(),
            code: code.into(),
            closed,
        }
    }

    #[test]
    fn prose_without_fences_is_one_block() {
        assert_eq!(
            split_blocks("just text\nmore"),
            vec![Block::Text("just text\nmore".into())]
        );
        assert!(split_blocks("").is_empty());
    }

    #[test]
    fn fenced_code_is_split_out_with_its_language() {
        let md = "Here:\n\n```rust\nfn main() {}\n```\n\nDone.\n";
        assert_eq!(
            split_blocks(md),
            vec![
                Block::Text("Here:\n\n".into()),
                code("rust", "fn main() {}\n", true),
                Block::Text("\nDone.\n".into()),
            ]
        );
    }

    #[test]
    fn several_blocks_and_missing_languages() {
        let md = "```\nplain\n```\ntext\n~~~py\nprint(1)\n~~~\n";
        assert_eq!(
            split_blocks(md),
            vec![
                code("", "plain\n", true),
                Block::Text("text\n".into()),
                code("py", "print(1)\n", true),
            ]
        );
    }

    #[test]
    fn an_unclosed_fence_is_a_block_still_being_written() {
        assert_eq!(
            split_blocks("Look:\n```js\nlet a = 1;\nlet b"),
            vec![
                Block::Text("Look:\n".into()),
                code("js", "let a = 1;\nlet b", false)
            ]
        );
        assert_eq!(split_blocks("```py\n"), vec![code("py", "", false)]);
    }

    #[test]
    fn a_longer_fence_can_contain_shorter_ones_and_other_kinds() {
        let md = "````md\n```rust\nlet x;\n```\n````\n";
        assert_eq!(
            split_blocks(md),
            vec![code("md", "```rust\nlet x;\n```\n", true)]
        );
        // A tilde fence is not closed by backticks.
        let md = "~~~\n```\nstill code\n~~~\n";
        assert_eq!(split_blocks(md), vec![code("", "```\nstill code\n", true)]);
    }

    #[test]
    fn inline_triple_backticks_and_deep_indentation_are_not_fences() {
        assert_eq!(
            split_blocks("use ```x``` inline\n"),
            vec![Block::Text("use ```x``` inline\n".into())]
        );
        let indented = "    ```\n    not a fence\n";
        assert_eq!(split_blocks(indented), vec![Block::Text(indented.into())]);
        // Up to three spaces are still a fence.
        assert_eq!(
            split_blocks("  ```sh\n  ls\n  ```\n"),
            vec![code("sh", "  ls\n", true)]
        );
    }

    #[test]
    fn windows_line_endings_and_non_ascii_code_survive() {
        let md = "```py\r\nprint('щука')\r\n```\r\n";
        let blocks = split_blocks(md);
        assert_eq!(blocks.len(), 1);
        assert!(matches!(&blocks[0], Block::Code { lang, closed: true, .. } if lang == "py"));
        if let Block::Code { code, .. } = &blocks[0] {
            assert!(code.contains("щука"));
        }
    }

    #[test]
    fn language_names_map_to_what_the_highlighter_knows() {
        assert_eq!(syntax_name("Rust"), "rs");
        assert_eq!(syntax_name("python"), "py");
        assert_eq!(syntax_name("bash"), "sh");
        assert_eq!(syntax_name(""), "txt");
        assert_eq!(syntax_name("toml"), "toml");
    }

    #[test]
    fn code_is_coloured_by_language_and_unknown_languages_still_render() {
        let ctx = egui::Context::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rust = highlighted(ui, "fn main() {\n    let x = 5; // five\n}\n", "rust");
            assert!(
                colour_count(&rust) > 2,
                "rust is coloured: {}",
                colour_count(&rust)
            );
            let py = highlighted(ui, "def f(x):\n    return x + 1\n", "python");
            assert!(colour_count(&py) > 2, "python is coloured");
            // Not a language the highlighter knows: plain text, nothing lost.
            let odd = highlighted(ui, "some text here", "no-such-language");
            assert_eq!(odd.text, "some text here");
            // The text of the job is the code, without the trailing newline.
            assert_eq!(rust.text, "fn main() {\n    let x = 5; // five\n}");
        });
        output.textures_delta.clear();
    }
}
