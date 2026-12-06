//! Slash commands: short names for prompts you write again and again.
//!
//! Typing `/review src/main.rs` and pressing Enter sends the `review` template
//! with `{args}` replaced by what follows the name. The list lives in
//! `commands.toml` next to `config.toml` and can be edited in the app or by hand.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Names that do nothing but are taken by the app itself.
const RESERVED: [&str; 1] = ["help"];
pub const MAX_NAME_CHARS: usize = 24;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlashCommand {
    /// Without the slash: `review`.
    pub name: String,
    /// The text that is sent. `{args}` stands for what was typed after the name.
    pub prompt: String,
}

impl SlashCommand {
    fn new(name: &str, prompt: &str) -> Self {
        Self {
            name: name.into(),
            prompt: prompt.into(),
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    #[serde(default, rename = "command")]
    commands: Vec<SlashCommand>,
}

/// What a typed message turns into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Expansion {
    /// Not a command: send the text as it is.
    NotACommand,
    /// A command: send this text instead.
    Prompt(String),
    /// `/help`: show the list, send nothing.
    Help,
}

pub fn defaults() -> Vec<SlashCommand> {
    vec![
        SlashCommand::new(
            "explain",
            "Explain this in simple terms, step by step. If it is a path to a file, read the \
             file first:\n\n{args}",
        ),
        SlashCommand::new(
            "review",
            "Review this for bugs, unclear code and missing edge cases. Be specific and short. \
             If it is a path to a file, read the file first:\n\n{args}",
        ),
        SlashCommand::new(
            "test",
            "Write tests for this. Cover normal cases, edge cases and errors. If it is a path \
             to a file, read the file first:\n\n{args}",
        ),
        SlashCommand::new(
            "fix",
            "Find and fix the problem described here. Explain the cause in a sentence or two:\n\n{args}",
        ),
        SlashCommand::new(
            "summarize",
            "Summarize the following in a few short bullet points:\n\n{args}",
        ),
        SlashCommand::new(
            "translate",
            "Translate the following into English, or into Ukrainian if it is already English. \
             Reply with the translation only:\n\n{args}",
        ),
        SlashCommand::new(
            "shorter",
            "Make this shorter and clearer without losing the meaning:\n\n{args}",
        ),
    ]
}

/// `<folder of config.toml>/commands.toml`
pub fn path_beside(config_path: &Path) -> PathBuf {
    config_path
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("commands.toml")
}

/// Reads the list. A missing file gives the defaults (and is written, so there is
/// something to edit); a broken one gives the defaults too, without touching it.
pub fn load(path: &Path) -> Vec<SlashCommand> {
    match std::fs::read_to_string(path) {
        Ok(text) => match toml::from_str::<File>(&text) {
            Ok(file) => clean(file.commands),
            Err(e) => {
                tracing::warn!(file = %path.display(), "commands.toml is broken, using defaults: {e}");
                defaults()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let list = defaults();
            let _ = save(path, &list);
            list
        }
        Err(_) => defaults(),
    }
}

pub fn save(path: &Path, commands: &[SlashCommand]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = File {
        commands: commands.to_vec(),
    };
    let text = toml::to_string_pretty(&file)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    std::fs::write(
        path,
        format!(
            "# Slash commands: type /name and some text, Enter sends the prompt with {{args}}\n\
             # replaced by that text. Edit here or in the app (Settings panel).\n\n{text}"
        ),
    )
}

/// Drops entries that cannot be used: bad or repeated names, empty prompts.
fn clean(list: Vec<SlashCommand>) -> Vec<SlashCommand> {
    let mut out: Vec<SlashCommand> = Vec::new();
    for mut c in list {
        c.name = c.name.trim().trim_start_matches('/').to_lowercase();
        if check_name(&c.name).is_ok()
            && !c.prompt.trim().is_empty()
            && !out.iter().any(|o| o.name == c.name)
        {
            out.push(c);
        }
    }
    out
}

/// Why a name cannot be used, or `Ok`.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() {
        return Err("a name is needed".into());
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(format!("at most {MAX_NAME_CHARS} characters"));
    }
    if !name
        .chars()
        .all(|c| c.is_alphanumeric() || c == '-' || c == '_')
        || name.chars().any(char::is_uppercase)
    {
        return Err("lowercase letters, digits, - and _ only".into());
    }
    if RESERVED.contains(&name) {
        return Err(format!("/{name} is used by the app"));
    }
    Ok(())
}

/// Problems with a whole list as edited in the dialog: one message per problem.
pub fn problems(list: &[SlashCommand]) -> Vec<String> {
    let mut out = Vec::new();
    for (i, c) in list.iter().enumerate() {
        if let Err(e) = check_name(&c.name) {
            out.push(format!("Command {}: {e}", i + 1));
        } else if list[..i].iter().any(|o| o.name == c.name) {
            out.push(format!("/{} appears twice", c.name));
        }
        if c.prompt.trim().is_empty() {
            out.push(format!("/{} has an empty prompt", c.name));
        }
    }
    out
}

/// Splits `/name rest` into the name and the rest.
fn split(input: &str) -> Option<(&str, &str)> {
    let body = input.trim_start().strip_prefix('/')?;
    let end = body.find(char::is_whitespace).unwrap_or(body.len());
    Some((&body[..end], body[end..].trim()))
}

pub fn expand(commands: &[SlashCommand], input: &str) -> Expansion {
    let Some((name, args)) = split(input) else {
        return Expansion::NotACommand;
    };
    let name = name.to_lowercase();
    if name == "help" {
        return Expansion::Help;
    }
    match commands.iter().find(|c| c.name == name) {
        Some(c) => Expansion::Prompt(fill(&c.prompt, args)),
        // `/usr/bin is odd` or a typo: it is an ordinary message.
        None => Expansion::NotACommand,
    }
}

fn fill(template: &str, args: &str) -> String {
    let text = if template.contains("{args}") {
        template.replace("{args}", args)
    } else if args.is_empty() {
        template.to_string()
    } else {
        format!("{}\n\n{args}", template.trim_end())
    };
    text.trim().to_string()
}

/// Commands to offer while the name is still being typed (`/re` -> review).
/// Empty once a space follows the name: from there on it is the arguments.
pub fn suggestions<'a>(commands: &'a [SlashCommand], input: &str) -> Vec<&'a SlashCommand> {
    let Some(body) = input.trim_start().strip_prefix('/') else {
        return Vec::new();
    };
    if body.contains(char::is_whitespace) {
        return Vec::new();
    }
    let typed = body.to_lowercase();
    let mut starts: Vec<&SlashCommand> = commands
        .iter()
        .filter(|c| c.name.starts_with(&typed))
        .collect();
    if starts.is_empty() && !typed.is_empty() {
        starts = commands
            .iter()
            .filter(|c| c.name.contains(&typed))
            .collect();
    }
    starts
}

/// The help text for `/help`.
pub fn help_text(commands: &[SlashCommand]) -> String {
    let mut s = String::from("Slash commands (type / to pick one):\n");
    for c in commands {
        let first: String = c
            .prompt
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(70)
            .collect();
        s.push_str(&format!("  /{}  -  {first}\n", c.name));
    }
    s.push_str("  /help  -  this list\nEdit the list in the Settings panel.");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<SlashCommand> {
        vec![
            SlashCommand::new("review", "Review this:\n\n{args}"),
            SlashCommand::new("hello", "Say hello."),
            SlashCommand::new("refactor", "Refactor: {args} (keep the API)"),
        ]
    }

    #[test]
    fn a_command_fills_its_template_with_what_follows() {
        assert_eq!(
            expand(&list(), "/review src/main.rs"),
            Expansion::Prompt("Review this:\n\nsrc/main.rs".into())
        );
        assert_eq!(
            expand(&list(), "  /Review   fn main() {}  \n"),
            Expansion::Prompt("Review this:\n\nfn main() {}".into()),
            "case, spaces and a leading blank do not matter"
        );
        assert_eq!(
            expand(&list(), "/refactor the parser"),
            Expansion::Prompt("Refactor: the parser (keep the API)".into()),
            "the placeholder can be in the middle"
        );
    }

    #[test]
    fn text_after_a_template_without_a_placeholder_is_appended() {
        assert_eq!(
            expand(&list(), "/hello"),
            Expansion::Prompt("Say hello.".into())
        );
        assert_eq!(
            expand(&list(), "/hello to Ann"),
            Expansion::Prompt("Say hello.\n\nto Ann".into())
        );
        // No arguments with a placeholder: it just disappears.
        assert_eq!(
            expand(&list(), "/review"),
            Expansion::Prompt("Review this:".into())
        );
    }

    #[test]
    fn everything_else_is_an_ordinary_message() {
        assert_eq!(expand(&list(), "hello"), Expansion::NotACommand);
        assert_eq!(expand(&list(), "/unknown thing"), Expansion::NotACommand);
        assert_eq!(
            expand(&list(), "/usr/bin/env is where?"),
            Expansion::NotACommand
        );
        assert_eq!(expand(&list(), "what is /review?"), Expansion::NotACommand);
        assert_eq!(expand(&list(), ""), Expansion::NotACommand);
        assert_eq!(expand(&list(), "/help"), Expansion::Help);
        assert_eq!(expand(&list(), "/HELP me"), Expansion::Help);
    }

    #[test]
    fn suggestions_follow_the_name_being_typed() {
        let names = |input: &str| -> Vec<String> {
            let l = list();
            suggestions(&l, input)
                .iter()
                .map(|c| c.name.clone())
                .collect()
        };
        assert_eq!(names("/"), ["review", "hello", "refactor"]);
        assert_eq!(names("/re"), ["review", "refactor"]);
        assert_eq!(names("/rev"), ["review"]);
        assert_eq!(
            names("/ello"),
            ["hello"],
            "falls back to a match inside the name"
        );
        assert!(names("/zzz").is_empty());
        assert!(
            names("/review ").is_empty(),
            "arguments are being typed now"
        );
        assert!(names("review").is_empty(), "no slash, no popup");
        assert!(names("text /re").is_empty());
    }

    #[test]
    fn names_are_checked() {
        assert!(check_name("review").is_ok());
        assert!(check_name("my-cmd_2").is_ok());
        assert!(check_name("щука").is_ok());
        assert!(check_name("").is_err());
        assert!(check_name("two words").is_err());
        assert!(check_name("Big").is_err());
        assert!(check_name("a/b").is_err());
        assert!(check_name("help").is_err(), "reserved");
        assert!(check_name(&"x".repeat(25)).is_err());
        let bad = vec![
            SlashCommand::new("a", "x"),
            SlashCommand::new("a", "y"),
            SlashCommand::new("b", "  "),
            SlashCommand::new("c d", "z"),
        ];
        let p = problems(&bad);
        assert_eq!(p.len(), 3, "{p:?}");
        assert!(problems(&list()).is_empty());
    }

    #[test]
    fn the_file_round_trips_and_a_missing_one_is_created_with_the_defaults() {
        let dir = tempfile::tempdir().expect("dir");
        let path = path_beside(&dir.path().join("config.toml"));
        assert_eq!(
            path.file_name().and_then(|n| n.to_str()),
            Some("commands.toml")
        );
        // First start: defaults, written for the user to edit.
        let first = load(&path);
        assert_eq!(first, defaults());
        assert!(path.is_file());
        // Edited: what is saved is what comes back, with a prompt that has quotes and newlines.
        let mine = vec![SlashCommand::new("quote", "Say \"hi\"\nthen {args}")];
        save(&path, &mine).expect("save");
        assert_eq!(load(&path), mine);
        assert!(
            std::fs::read_to_string(&path)
                .expect("read")
                .starts_with("# Slash commands")
        );
    }

    #[test]
    fn a_hand_edited_file_is_cleaned_and_a_broken_one_is_left_alone() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("commands.toml");
        std::fs::write(
            &path,
            "[[command]]\nname = \"/Fine\"\nprompt = \"ok\"\n\
             [[command]]\nname = \"fine\"\nprompt = \"duplicate\"\n\
             [[command]]\nname = \"bad name\"\nprompt = \"x\"\n\
             [[command]]\nname = \"empty\"\nprompt = \"\"\n",
        )
        .expect("write");
        let loaded = load(&path);
        assert_eq!(loaded, vec![SlashCommand::new("fine", "ok")]);

        let broken = "this is [not toml";
        std::fs::write(&path, broken).expect("write");
        assert_eq!(load(&path), defaults());
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            broken,
            "a broken file is not overwritten"
        );
    }

    #[test]
    fn the_defaults_are_valid_and_help_lists_them() {
        assert!(problems(&defaults()).is_empty());
        let help = help_text(&defaults());
        for c in defaults() {
            assert!(help.contains(&format!("/{}", c.name)), "{help}");
        }
        assert!(help.contains("/help"));
    }
}
