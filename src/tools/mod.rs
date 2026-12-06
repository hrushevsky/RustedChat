//! Tools the model can call. All of them are sandboxed to the project root and
//! every result is truncated to a token budget to protect small contexts.
//!
//! Read-only tools run immediately. Tools that change things (`edit_file`,
//! `write_file`, `run_command`) are two-phase: [`ToolContext::begin`] validates
//! the call and returns what the user must approve; only [`ToolContext::apply`]
//! performs it.

pub mod command;
pub mod jail;
pub mod journal;
pub mod list_dir;
pub mod read_file;
pub mod sandbox;
pub mod search;
pub mod web;
pub mod write;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use serde_json::Value;
use thiserror::Error;

use crate::providers::ToolSpec;
use journal::ChangeJournal;
use sandbox::{Sandbox, SandboxError};

/// Rough characters-per-token ratio used to turn the token budget into a size.
pub const CHARS_PER_TOKEN: f32 = 3.5;

#[derive(Debug, Error)]
pub enum ToolError {
    #[error("unknown tool '{0}'")]
    Unknown(String),
    #[error("invalid arguments: {0}")]
    InvalidArgs(String),
    #[error(transparent)]
    Sandbox(#[from] SandboxError),
    #[error("{0}")]
    Failed(String),
}

/// What the model gets back for a call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    pub content: String,
    pub is_error: bool,
}

/// What the user is asked to approve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalRequest {
    /// A file will be created, edited or overwritten.
    Change {
        path: String,
        is_new: bool,
        /// Unified diff for display.
        diff: String,
        added: usize,
        removed: usize,
    },
    /// The internet will be used: `what` says how, `target` is the exact
    /// address or search query that leaves the machine.
    Web { what: String, target: String },
    /// A shell command will run in `cwd`, confined as `confinement` says.
    Command {
        command: String,
        cwd: String,
        confinement: jail::Confinement,
    },
}

impl ApprovalRequest {
    pub fn title(&self) -> String {
        match self {
            Self::Change {
                path, is_new: true, ..
            } => format!("Create {path}"),
            Self::Change { path, .. } => format!("Change {path}"),
            Self::Command { .. } => "Run a shell command".to_string(),
            Self::Web { .. } => "Use the internet".to_string(),
        }
    }
}

enum Action {
    Write(write::WriteAction),
    Command(command::CommandAction),
    Web(web::WebAction),
}

/// A validated call that waits for the user's decision.
pub struct PendingAction {
    pub request: ApprovalRequest,
    action: Action,
}

/// Result of [`ToolContext::begin`].
pub enum Step {
    /// Finished (or failed) without needing approval.
    Done(ToolOutput),
    /// Needs the user's approval; pass the action to [`ToolContext::apply`] if granted.
    Approval(PendingAction),
}

pub struct ToolContext {
    sandbox: Sandbox,
    budget_tokens: usize,
    journal: Arc<ChangeJournal>,
    allow_commands: bool,
    command_timeout: Duration,
    jail: jail::JailConfig,
    allow_web: bool,
    web: web::WebConfig,
    /// No project: only the web tools exist (see [`ToolContext::web_only`]).
    web_only: bool,
    /// Plan mode: the project can be looked at but not changed, and no commands run.
    read_only: bool,
}

impl ToolContext {
    pub fn new(root: &Path, budget_tokens: usize) -> Result<Self, SandboxError> {
        Ok(Self {
            sandbox: Sandbox::new(root)?,
            budget_tokens: budget_tokens.max(64),
            journal: Arc::new(ChangeJournal::new(None)),
            allow_commands: false,
            command_timeout: Duration::from_secs(60),
            jail: jail::JailConfig::default(),
            allow_web: false,
            web: web::WebConfig::default(),
            web_only: false,
            read_only: false,
        })
    }

    /// Plan mode: only the tools that look (list_dir, read_file, search, and the
    /// web ones if allowed). Changing files and running commands are neither
    /// offered to the model nor carried out if it asks anyway.
    pub fn with_read_only(mut self, on: bool) -> Self {
        self.read_only = on;
        self
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// Shares a change journal (so undo works across turns).
    pub fn with_journal(mut self, journal: Arc<ChangeJournal>) -> Self {
        self.journal = journal;
        self
    }

    /// Enables `run_command` (every run still needs approval).
    pub fn with_commands(mut self, allow: bool, timeout_secs: u64) -> Self {
        self.allow_commands = allow;
        self.command_timeout = Duration::from_secs(timeout_secs.max(1));
        self
    }

    /// Turns on `fetch_url` and `web_search` (every call still asks).
    pub fn with_web(mut self, allow: bool, config: web::WebConfig) -> Self {
        self.allow_web = allow;
        self.web = config;
        self
    }

    /// Tools for a chat without a project: no file tools and no commands, just
    /// the web ones. `scratch` is an empty folder that exists only to anchor
    /// the sandbox; nothing is ever read from or written to it.
    pub fn web_only(
        scratch: &Path,
        budget_tokens: usize,
        config: web::WebConfig,
    ) -> Result<Self, SandboxError> {
        let mut ctx = Self::new(scratch, budget_tokens)?.with_web(true, config);
        ctx.web_only = true;
        Ok(ctx)
    }

    pub fn is_web_only(&self) -> bool {
        self.web_only
    }

    pub fn web_allowed(&self) -> bool {
        self.allow_web
    }

    pub fn web_config(&self) -> &web::WebConfig {
        &self.web
    }

    /// How `run_command` is confined (see [`jail`]).
    pub fn with_jail(mut self, jail: jail::JailConfig) -> Self {
        self.jail = jail;
        self
    }

    pub fn jail(&self) -> &jail::JailConfig {
        &self.jail
    }

    pub fn root(&self) -> &Path {
        self.sandbox.root()
    }

    pub fn sandbox(&self) -> &Sandbox {
        &self.sandbox
    }

    pub fn journal(&self) -> &Arc<ChangeJournal> {
        &self.journal
    }

    pub fn commands_allowed(&self) -> bool {
        self.allow_commands
    }

    pub fn command_timeout(&self) -> Duration {
        self.command_timeout
    }

    /// Maximum size of one tool result, in characters.
    pub fn budget_chars(&self) -> usize {
        (self.budget_tokens as f32 * CHARS_PER_TOKEN) as usize
    }

    /// Schemas of the tools that are available.
    pub fn specs(&self) -> Vec<ToolSpec> {
        let mut specs = if self.web_only {
            Vec::new()
        } else {
            let mut v = vec![list_dir::spec(), read_file::spec(), search::spec()];
            if !self.read_only {
                v.push(write::edit_spec());
                v.push(write::write_spec());
            }
            v
        };
        if self.allow_commands && !self.web_only && !self.read_only {
            specs.push(command::spec());
        }
        if self.allow_web {
            specs.push(web::fetch_spec());
            specs.push(web::search_spec());
        }
        specs
    }

    /// Runs a call that needs no approval. Tools that change things return an
    /// error here; use [`begin`](Self::begin) for them.
    pub fn execute(&self, name: &str, arguments: &str) -> ToolOutput {
        match self.begin(name, arguments) {
            Step::Done(output) => output,
            Step::Approval(_) => error_output("this tool needs the user's approval"),
        }
    }

    /// First phase of a call: runs read-only tools, and validates changing
    /// tools without touching anything. `arguments` is the raw JSON text from
    /// the model. Failures are returned as output so the model can correct itself.
    pub fn begin(&self, name: &str, arguments: &str) -> Step {
        match self.begin_inner(name, arguments) {
            Ok(step) => step,
            Err(e) => {
                let mut message = e.to_string();
                // Show the model how the tool is called, so it can correct itself.
                if matches!(e, ToolError::InvalidArgs(_))
                    && let Some(spec) = self.specs().into_iter().find(|s| s.name == name)
                {
                    message.push_str(&format!("\nCorrect usage: {}", usage_line(&spec)));
                }
                Step::Done(error_output(&message))
            }
        }
    }

    fn begin_inner(&self, name: &str, arguments: &str) -> Result<Step, ToolError> {
        let args: Value = if arguments.trim().is_empty() {
            Value::Object(Default::default())
        } else {
            serde_json::from_str(arguments)
                .map_err(|e| ToolError::InvalidArgs(format!("not valid JSON ({e})")))?
        };
        let text = |t: String| Ok(Step::Done(self.ok_output(t)));
        // A project-less chat has the web tools and nothing else.
        if self.web_only && !matches!(name, "fetch_url" | "web_search") {
            return Err(ToolError::Failed(format!(
                "'{name}' is not available: this chat has no project folder, only web tools"
            )));
        }
        // Plan mode never changes anything, whatever the model asks for.
        if self.read_only && matches!(name, "edit_file" | "write_file" | "run_command") {
            return Err(ToolError::Failed(format!(
                "'{name}' is not available in plan mode: only look at the project (list_dir, \
                 read_file, search) and describe the plan; the user will approve it first"
            )));
        }
        match name {
            "list_dir" => text(list_dir::run(self, parse_args(args)?)?),
            "read_file" => text(read_file::run(self, parse_args(args)?)?),
            "search" => text(search::run(self, parse_args(args)?)?),
            "edit_file" => self.change(write::prepare_edit(self, parse_args(args)?)?),
            "write_file" => self.change(write::prepare_write(self, parse_args(args)?)?),
            "fetch_url" => {
                let (action, request) = web::prepare_fetch(self, parse_args(args)?)?;
                Ok(Step::Approval(PendingAction {
                    request,
                    action: Action::Web(action),
                }))
            }
            "web_search" => {
                let (action, request) = web::prepare_search(self, parse_args(args)?)?;
                Ok(Step::Approval(PendingAction {
                    request,
                    action: Action::Web(action),
                }))
            }
            "run_command" => {
                let (action, request) = command::prepare(self, parse_args(args)?)?;
                Ok(Step::Approval(PendingAction {
                    request,
                    action: Action::Command(action),
                }))
            }
            other => Err(ToolError::Unknown(other.to_string())),
        }
    }

    fn change(&self, prepared: write::Prepared) -> Result<Step, ToolError> {
        Ok(match prepared {
            write::Prepared::Nothing(text) => Step::Done(self.ok_output(text)),
            write::Prepared::Change(action, request) => Step::Approval(PendingAction {
                request,
                action: Action::Write(action),
            }),
        })
    }

    /// Second phase: performs an action the user approved.
    pub fn apply(&self, pending: PendingAction) -> ToolOutput {
        let result = match pending.action {
            Action::Write(action) => write::apply(self, action),
            Action::Command(action) => command::apply(self, action),
            Action::Web(action) => web::apply(self, action),
        };
        match result {
            Ok(text) => self.ok_output(text),
            Err(e) => error_output(&e.to_string()),
        }
    }

    fn ok_output(&self, text: String) -> ToolOutput {
        ToolOutput {
            content: self.enforce_budget(text),
            is_error: false,
        }
    }

    /// Safety net: individual tools limit themselves, this guarantees the cap.
    fn enforce_budget(&self, text: String) -> String {
        let max = self.budget_chars();
        if text.chars().count() <= max {
            return text;
        }
        let (mut cut, _) = cut_to_chars(&text, max);
        cut.push_str("\n[truncated: output exceeded the budget. Narrow your request.]");
        cut
    }
}

/// `search(pattern?: string, path?: string, glob?: string)` - the arguments of
/// a tool, optional ones marked with `?`, taken from its JSON schema.
fn usage_line(spec: &ToolSpec) -> String {
    let required: Vec<&str> = spec.parameters["required"]
        .as_array()
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    // Required arguments first, then the optional ones.
    let mut params: Vec<(bool, String)> = spec.parameters["properties"]
        .as_object()
        .map(|props| {
            props
                .iter()
                .map(|(name, p)| {
                    let kind = p["type"].as_str().unwrap_or("value");
                    let is_required = required.contains(&name.as_str());
                    let opt = if is_required { "" } else { "?" };
                    (!is_required, format!("{name}{opt}: {kind}"))
                })
                .collect()
        })
        .unwrap_or_default();
    params.sort_by_key(|(optional, _)| *optional);
    let params: Vec<String> = params.into_iter().map(|(_, p)| p).collect();
    format!("{}({})", spec.name, params.join(", "))
}

fn error_output(message: &str) -> ToolOutput {
    ToolOutput {
        content: format!("Error: {message}"),
        is_error: true,
    }
}

fn parse_args<T: DeserializeOwned>(args: Value) -> Result<T, ToolError> {
    serde_json::from_value(args).map_err(|e| ToolError::InvalidArgs(e.to_string()))
}

/// Cuts `text` to at most `max_chars`, preferring a line boundary.
/// Returns the kept text and whether anything was cut.
pub fn cut_to_chars(text: &str, max_chars: usize) -> (String, bool) {
    let Some((byte_end, _)) = text.char_indices().nth(max_chars) else {
        return (text.to_string(), false);
    };
    let head = &text[..byte_end];
    let head = match head.rfind('\n') {
        Some(nl) if nl > 0 => &head[..nl],
        _ => head,
    };
    (head.to_string(), true)
}

/// Models sometimes send numbers as strings ("10") or empty strings for
/// optional fields; accept both.
pub fn lenient_usize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    use serde::de::Error;
    match Option::<Value>::deserialize(d)? {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_u64()
            .map(|v| Some(v as usize))
            .ok_or_else(|| D::Error::custom("expected a non-negative integer")),
        Some(Value::String(s)) if s.trim().is_empty() => Ok(None),
        Some(Value::String(s)) => s
            .trim()
            .parse::<usize>()
            .map(Some)
            .map_err(|_| D::Error::custom(format!("'{s}' is not a non-negative integer"))),
        Some(_) => Err(D::Error::custom("expected a non-negative integer")),
    }
}

/// An optional string where `null` and `""` both mean "not given".
pub fn lenient_string<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(d)?.filter(|s| !s.trim().is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path(), 4000).expect("ctx");
        (dir, ctx)
    }

    #[test]
    fn cut_to_chars_prefers_line_boundaries_and_handles_utf8() {
        assert_eq!(cut_to_chars("short", 100), ("short".to_string(), false));
        let (cut, truncated) = cut_to_chars("aaa\nbbb\nccc", 9);
        assert!(truncated);
        assert_eq!(cut, "aaa\nbbb");
        let (cut, truncated) = cut_to_chars("привіт світ", 4);
        assert!(truncated);
        assert_eq!(cut, "прив");
    }

    #[test]
    fn errors_are_returned_as_output_for_the_model() {
        let (_d, ctx) = ctx();
        let out = ctx.execute("nope", "{}");
        assert!(out.is_error);
        assert!(out.content.contains("unknown tool 'nope'"));
        let out = ctx.execute("read_file", "{not json");
        assert!(out.is_error && out.content.contains("not valid JSON"));
        let out = ctx.execute("read_file", "{}");
        assert!(out.is_error && out.content.contains("path"));
        let out = ctx.execute("read_file", r#"{"path":"../../etc/passwd"}"#);
        assert!(out.is_error && out.content.contains("'..'"));
    }

    #[test]
    fn every_result_is_capped_by_the_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path(), 100).expect("ctx"); // ~350 chars
        let big: String = (0..2000).map(|i| format!("line number {i}\n")).collect();
        std::fs::write(dir.path().join("big.txt"), big).expect("write");
        let out = ctx.execute("read_file", r#"{"path":"big.txt"}"#);
        assert!(!out.is_error);
        assert!(out.content.chars().count() < 600, "{}", out.content.len());
        assert!(out.content.contains("truncated"));
    }

    #[test]
    fn specs_list_the_tools_and_hide_run_command_by_default() {
        let (_d, ctx) = ctx();
        let names: Vec<String> = ctx.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            ["list_dir", "read_file", "search", "edit_file", "write_file"]
        );
        let ctx = ctx.with_commands(true, 5);
        assert_eq!(
            ctx.specs().last().map(|s| s.name.as_str()),
            Some("run_command")
        );
    }

    #[test]
    fn lenient_numbers_accept_strings() {
        #[derive(Deserialize)]
        struct A {
            #[serde(default, deserialize_with = "lenient_usize")]
            n: Option<usize>,
        }
        let a: A = serde_json::from_str(r#"{"n":"12"}"#).expect("string");
        assert_eq!(a.n, Some(12));
        let a: A = serde_json::from_str(r#"{"n":null}"#).expect("null");
        assert_eq!(a.n, None);
        assert!(serde_json::from_str::<A>(r#"{"n":-1}"#).is_err());
        assert!(serde_json::from_str::<A>(r#"{"n":"x"}"#).is_err());
    }

    #[test]
    fn plan_mode_offers_only_the_tools_that_look_and_refuses_the_rest() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("a.txt"), "hello").expect("write");
        let ctx = ToolContext::new(dir.path(), 4000)
            .expect("ctx")
            .with_commands(true, 5)
            .with_read_only(true);
        assert!(ctx.is_read_only());
        let names: Vec<String> = ctx.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["list_dir", "read_file", "search"]);
        // Looking works.
        assert!(
            ctx.execute("read_file", r#"{"path":"a.txt"}"#)
                .content
                .contains("hello")
        );
        // Everything that changes something is refused, with an explanation for the model.
        for (name, args) in [
            ("write_file", r#"{"path":"b.txt","content":"x"}"#),
            ("edit_file", r#"{"path":"a.txt","old":"hello","new":"bye"}"#),
            ("run_command", r#"{"command":"touch c.txt"}"#),
        ] {
            let out = ctx.execute(name, args);
            assert!(
                out.is_error && out.content.contains("plan mode"),
                "{name}: {}",
                out.content
            );
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
            "hello"
        );
        assert!(!dir.path().join("b.txt").exists() && !dir.path().join("c.txt").exists());

        // The same context without plan mode offers everything again.
        let full = ToolContext::new(dir.path(), 4000)
            .expect("ctx")
            .with_commands(true, 5)
            .with_read_only(false);
        let names: Vec<String> = full.specs().into_iter().map(|s| s.name).collect();
        assert!(names.contains(&"edit_file".into()) && names.contains(&"run_command".into()));
    }
}
