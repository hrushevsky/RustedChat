//! `run_command`: runs a shell command in the project folder. Disabled unless
//! the user enables it, and every single run needs approval.
//!
//! Commands run inside a bubblewrap sandbox when one is available (see
//! [`super::jail`]): no network, only the project folder writable, the rest of
//! the home directory hidden. Without it a shell command can do whatever the
//! user can, which is why approval always shows the exact command and, in that
//! case, a warning.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::json;

use super::{ApprovalRequest, ToolContext, ToolError, cut_to_chars};
use crate::providers::ToolSpec;

/// Per-stream capture limit; a noisy command is cut off after this much.
const MAX_CAPTURE_BYTES: usize = 256 * 1024;

#[derive(Debug, Deserialize)]
pub struct Args {
    command: String,
}

#[derive(Debug)]
pub struct CommandAction {
    command: String,
    jailed: bool,
}

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "run_command".into(),
        description: "Run a shell command in the project folder and return its exit code, stdout and stderr. \
            Use it for builds, tests and similar. The user approves every command. \
            Long output is shortened; commands that run too long are killed."
            .into(),
        parameters: json!({
            "type": "object",
            "properties": {
                "command": { "type": "string", "description": "Shell command line, e.g. 'cargo test'." }
            },
            "required": ["command"]
        }),
    }
}

pub fn prepare(
    ctx: &ToolContext,
    args: Args,
) -> Result<(CommandAction, ApprovalRequest), ToolError> {
    if !ctx.commands_allowed() {
        return Err(ToolError::Failed(
            "run_command is disabled. The user can enable it in the sidebar or with allow_run_command in the config".into(),
        ));
    }
    let command = args.command.trim().to_string();
    if command.is_empty() {
        return Err(ToolError::InvalidArgs("command must not be empty".into()));
    }
    let confinement = super::jail::plan(ctx.jail());
    if let super::jail::Confinement::Refused { why } = &confinement {
        return Err(ToolError::Failed(why.clone()));
    }
    let jailed = confinement.is_safe();
    let request = ApprovalRequest::Command {
        command: command.clone(),
        cwd: ctx.root().display().to_string(),
        confinement,
    };
    Ok((CommandAction { command, jailed }, request))
}

#[cfg(unix)]
pub fn apply(ctx: &ToolContext, action: CommandAction) -> Result<String, ToolError> {
    use std::os::unix::process::CommandExt;

    let mut cmd =
        super::jail::build_command(ctx.root(), &action.command, ctx.jail(), action.jailed);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // Own process group, so a timeout can kill the whole tree.
        .process_group(0);
    let mut child = cmd
        .spawn()
        .map_err(|e| ToolError::Failed(format!("cannot start the command: {e}")))?;

    let stdout = Capture::start(child.stdout.take());
    let stderr = Capture::start(child.stderr.take());

    let timeout = ctx.command_timeout();
    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() >= timeout => {
                timed_out = true;
                kill_group(child.id());
                let _ = child.kill();
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(30)),
            Err(e) => {
                return Err(ToolError::Failed(format!(
                    "waiting for the command failed: {e}"
                )));
            }
        }
    };

    let headline = match (&status, timed_out) {
        (_, true) => format!("timed out after {} s and was killed", timeout.as_secs()),
        (Some(s), _) => match s.code() {
            Some(code) => format!("exit code: {code}"),
            None => "terminated by a signal".to_string(),
        },
        (None, _) => "unknown exit status".to_string(),
    };
    let headline = if action.jailed {
        format!("{headline} (sandboxed)")
    } else {
        headline
    };

    // Share the budget between the streams; keep the tail of long output,
    // which is where build and test errors are.
    let budget = ctx.budget_chars().saturating_sub(headline.len() + 60);
    let out_text = stdout.finish();
    let err_text = stderr.finish();
    let (out_budget, err_budget) = match (out_text.is_empty(), err_text.is_empty()) {
        (false, false) => (budget / 2, budget / 2),
        _ => (budget, budget),
    };
    let mut result = headline;
    if !out_text.is_empty() {
        result.push_str("\n[stdout]\n");
        result.push_str(&keep_tail(&out_text, out_budget));
    }
    if !err_text.is_empty() {
        result.push_str("\n[stderr]\n");
        result.push_str(&keep_tail(&err_text, err_budget));
    }
    if out_text.is_empty() && err_text.is_empty() {
        result.push_str("\n(no output)");
    }
    Ok(result)
}

#[cfg(not(unix))]
pub fn apply(_ctx: &ToolContext, _action: CommandAction) -> Result<String, ToolError> {
    Err(ToolError::Failed(
        "run_command is only supported on Unix systems for now".into(),
    ))
}

/// Keeps the end of `text` within `max_chars`, noting what was dropped.
fn keep_tail(text: &str, max_chars: usize) -> String {
    let total = text.chars().count();
    if total <= max_chars {
        return text.to_string();
    }
    let reversed: String = text.chars().rev().collect();
    let (cut, _) = cut_to_chars(&reversed, max_chars);
    let tail: String = cut.chars().rev().collect();
    // Start at a line boundary.
    let tail = tail.split_once('\n').map(|(_, rest)| rest).unwrap_or(&tail);
    format!("[… earlier output cut, showing the last part]\n{tail}")
}

#[cfg(unix)]
fn kill_group(pid: u32) {
    let _ = Command::new("kill")
        .args(["-KILL", "--", &format!("-{pid}")])
        .stderr(Stdio::null())
        .status();
}

/// Collects a pipe in a background thread so a full pipe never blocks the
/// child. Grandchildren that keep the pipe open cannot hang us: `finish`
/// waits only briefly for the reader.
struct Capture {
    data: Arc<Mutex<Vec<u8>>>,
    done: Arc<AtomicBool>,
}

impl Capture {
    fn start<R: Read + Send + 'static>(pipe: Option<R>) -> Self {
        let data = Arc::new(Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let (d, f) = (Arc::clone(&data), Arc::clone(&done));
        std::thread::spawn(move || {
            if let Some(mut pipe) = pipe {
                let mut chunk = [0u8; 8192];
                loop {
                    match pipe.read(&mut chunk) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let Ok(mut buf) = d.lock() else { break };
                            if buf.len() >= MAX_CAPTURE_BYTES {
                                break; // closing the pipe stops a runaway writer
                            }
                            let room = MAX_CAPTURE_BYTES - buf.len();
                            buf.extend_from_slice(&chunk[..n.min(room)]);
                        }
                    }
                }
            }
            f.store(true, Ordering::SeqCst);
        });
        Self { data, done }
    }

    fn finish(self) -> String {
        let deadline = Instant::now() + Duration::from_millis(1500);
        while !self.done.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        let bytes = self.data.lock().map(|b| b.clone()).unwrap_or_default();
        String::from_utf8_lossy(&bytes).trim_end().to_string()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::tools::Step;

    fn ctx(allow: bool, timeout_secs: u64) -> (tempfile::TempDir, ToolContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path(), 4000)
            .expect("ctx")
            .with_commands(allow, timeout_secs);
        (dir, ctx)
    }

    fn run(ctx: &ToolContext, command: &str) -> crate::tools::ToolOutput {
        let args = serde_json::json!({ "command": command }).to_string();
        match ctx.begin("run_command", &args) {
            Step::Approval(p) => ctx.apply(p),
            Step::Done(out) => out,
        }
    }

    #[test]
    fn disabled_by_default() {
        let (_d, ctx) = ctx(false, 5);
        assert!(ctx.specs().iter().all(|s| s.name != "run_command"));
        let out = run(&ctx, "echo hi");
        assert!(
            out.is_error && out.content.contains("disabled"),
            "{}",
            out.content
        );
    }

    #[test]
    fn always_asks_and_shows_the_exact_command() {
        let (d, ctx) = ctx(true, 5);
        assert!(ctx.specs().iter().any(|s| s.name == "run_command"));
        let Step::Approval(p) = ctx.begin("run_command", r#"{"command":"  rm -rf build  "}"#)
        else {
            panic!("commands must ask for approval");
        };
        assert_eq!(
            p.request,
            ApprovalRequest::Command {
                command: "rm -rf build".into(),
                confinement: super::super::jail::plan(ctx.jail()),
                cwd: d
                    .path()
                    .canonicalize()
                    .expect("canon")
                    .display()
                    .to_string(),
            }
        );
        assert!(matches!(
            ctx.begin("run_command", r#"{"command":"  "}"#),
            Step::Done(o) if o.is_error
        ));
    }

    #[test]
    fn captures_output_exit_code_and_runs_in_the_project_folder() {
        let (d, ctx) = ctx(true, 5);
        let out = run(&ctx, "echo out; echo err >&2; pwd; exit 3");
        assert!(!out.is_error);
        let root = d.path().canonicalize().expect("canon");
        assert!(out.content.starts_with("exit code: 3"), "{}", out.content);
        assert!(out.content.contains("[stdout]\nout"), "{}", out.content);
        assert!(
            out.content.contains(&root.display().to_string()),
            "{}",
            out.content
        );
        assert!(out.content.contains("[stderr]\nerr"), "{}", out.content);
        let ok = run(&ctx, "true");
        assert!(ok.content.starts_with("exit code: 0"), "{}", ok.content);
        assert!(ok.content.ends_with("\n(no output)"), "{}", ok.content);
    }

    #[test]
    fn stdin_is_closed_so_interactive_commands_do_not_hang() {
        let (_d, ctx) = ctx(true, 5);
        let started = Instant::now();
        let out = run(&ctx, "cat");
        assert!(out.content.starts_with("exit code: 0"), "{}", out.content);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn slow_commands_are_killed_with_their_children() {
        let (_d, ctx) = ctx(true, 1);
        let started = Instant::now();
        let out = run(&ctx, "sleep 30 & sleep 30");
        assert!(
            out.content.starts_with("timed out after 1 s"),
            "{}",
            out.content
        );
        assert!(
            started.elapsed() < Duration::from_secs(6),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn long_output_keeps_the_tail_within_the_budget() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path(), 200)
            .expect("ctx")
            .with_commands(true, 10); // ~700 chars
        let out = run(&ctx, "seq 1 5000");
        assert!(out.content.chars().count() < 900, "{}", out.content.len());
        assert!(out.content.contains("earlier output cut"));
        assert!(out.content.contains("5000"), "the end must survive");
        assert!(!out.content.contains("\n2\n"), "the start is dropped");
    }

    #[test]
    fn background_children_holding_the_pipe_do_not_hang_the_call() {
        let (_d, ctx) = ctx(true, 5);
        let started = Instant::now();
        let out = run(&ctx, "(sleep 20 &) ; echo started");
        assert!(out.content.contains("started"), "{}", out.content);
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn the_approval_says_how_the_command_will_be_confined() {
        use super::super::jail::{Confinement, JailConfig, SandboxMode};
        let dir = tempfile::tempdir().expect("tempdir");
        let ctx = ToolContext::new(dir.path(), 4000)
            .expect("ctx")
            .with_commands(true, 5);

        // Sandbox off: the card must say the command is NOT sandboxed.
        let off = ctx.with_jail(JailConfig {
            mode: SandboxMode::Off,
            ..JailConfig::default()
        });
        let Step::Approval(p) = off.begin("run_command", r#"{"command":"echo hi"}"#) else {
            panic!("needs approval");
        };
        let ApprovalRequest::Command { confinement, .. } = &p.request else {
            panic!("a command request");
        };
        assert!(matches!(confinement, Confinement::Open { .. }));
        assert!(confinement.describe().starts_with("NOT sandboxed"));
        let out = off.apply(p);
        assert!(
            out.content.starts_with("exit code: 0\n"),
            "no (sandboxed) tag: {}",
            out.content
        );

        // Default (auto): confined whenever bubblewrap works here.
        let auto = ToolContext::new(dir.path(), 4000)
            .expect("ctx")
            .with_commands(true, 5);
        let Step::Approval(p) = auto.begin("run_command", r#"{"command":"echo hi"}"#) else {
            panic!("needs approval");
        };
        let ApprovalRequest::Command { confinement, .. } = &p.request else {
            panic!("a command request");
        };
        if super::super::jail::works() {
            assert_eq!(confinement, &Confinement::Jailed { network: false });
            let out = auto.apply(p);
            assert!(
                out.content.starts_with("exit code: 0 (sandboxed)"),
                "{}",
                out.content
            );
            assert!(out.content.contains("hi"));
        } else {
            assert!(matches!(confinement, Confinement::Open { .. }));
        }
    }

    #[test]
    fn a_sandboxed_command_cannot_reach_files_outside_the_project() {
        if !super::super::jail::works() {
            return;
        }
        let secret_dir = tempfile::tempdir().expect("secret dir");
        let secret = secret_dir.path().join("secret.txt");
        std::fs::write(&secret, "top secret").expect("write");
        let (_d, ctx) = ctx(true, 5);
        let out = run(&ctx, &format!("cat {}", secret.display()));
        assert!(!out.content.contains("top secret"), "{}", out.content);
        assert!(!out.content.starts_with("exit code: 0"), "{}", out.content);
    }
}
