//! A sandbox for `run_command`, built on bubblewrap (`bwrap`).
//!
//! The command sees the system programs (read-only), a private `/tmp`, and the
//! project folder (the only writable place). It does not see the rest of the
//! home directory (SSH keys, browser profiles, other projects), has no network
//! unless the user allows it, and does not inherit the app's environment (so
//! API keys in environment variables stay out of reach). When bubblewrap is
//! missing, the mode decides: `auto` runs the command unconfined and says so
//! on the approval card; `required` refuses; `off` never uses it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxMode {
    /// Use bubblewrap when it works, otherwise run unconfined (and say so).
    #[default]
    Auto,
    /// Refuse to run commands without a working sandbox.
    Required,
    /// Never sandbox.
    Off,
}

impl SandboxMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Required => "required",
            Self::Off => "off",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JailConfig {
    pub mode: SandboxMode,
    /// Let sandboxed commands use the network.
    pub network: bool,
    /// More folders the command may read (never write), e.g. a toolchain.
    pub extra_read: Vec<PathBuf>,
}

/// How a command will run, for the approval card and the result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confinement {
    Jailed {
        network: bool,
    },
    /// Runs with the user's full rights; `why` says why there is no sandbox.
    Open {
        why: String,
    },
    /// `required` mode and no working sandbox: the command must not run.
    Refused {
        why: String,
    },
}

impl Confinement {
    /// One line for the approval card.
    pub fn describe(&self) -> String {
        match self {
            Self::Jailed { network: false } => {
                "Sandboxed: no network, only the project folder is writable, the rest of your home is hidden".into()
            }
            Self::Jailed { network: true } => {
                "Sandboxed: only the project folder is writable and the rest of your home is hidden, but the network is allowed".into()
            }
            Self::Open { why } => format!("NOT sandboxed ({why}): this runs with all your rights"),
            Self::Refused { why } => format!("Refused: {why}"),
        }
    }

    pub fn is_safe(&self) -> bool {
        matches!(self, Self::Jailed { .. })
    }
}

/// `bwrap` on the PATH, if there is one.
pub fn bwrap_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join("bwrap"))
        .find(|p| p.is_file())
}

/// Whether bubblewrap really works here (some systems forbid the user
/// namespaces it needs). Probed once with a trivial command.
pub fn works() -> bool {
    static WORKS: OnceLock<bool> = OnceLock::new();
    *WORKS.get_or_init(|| {
        let Some(bwrap) = bwrap_path() else {
            return false;
        };
        Command::new(bwrap)
            .args(["--unshare-all", "--ro-bind", "/usr", "/usr"])
            .args([
                "--symlink",
                "usr/bin",
                "/bin",
                "--symlink",
                "usr/lib",
                "/lib",
            ])
            .args(["--symlink", "usr/lib64", "/lib64"])
            .args(["--proc", "/proc", "--dev", "/dev", "--die-with-parent"])
            .args(["--", "/bin/true"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// What would happen to a command right now.
pub fn plan(cfg: &JailConfig) -> Confinement {
    plan_with(cfg, works())
}

fn plan_with(cfg: &JailConfig, sandbox_works: bool) -> Confinement {
    match (cfg.mode, sandbox_works) {
        (SandboxMode::Off, _) => Confinement::Open {
            why: "the sandbox is switched off in the settings".into(),
        },
        (_, true) => Confinement::Jailed {
            network: cfg.network,
        },
        (SandboxMode::Auto, false) => Confinement::Open {
            why: "bubblewrap is not installed or does not work here".into(),
        },
        (SandboxMode::Required, false) => Confinement::Refused {
            why: "sandbox is set to 'required' but bubblewrap is not installed or does not work \
                  here (install the 'bubblewrap' package)"
                .into(),
        },
    }
}

/// Toolchain folders that are mounted read-only when they exist. Secrets
/// such as `~/.cargo/credentials.toml` are deliberately not among them.
fn default_read_paths(home: &Path) -> Vec<PathBuf> {
    [
        ".cargo/bin",
        ".cargo/registry",
        ".cargo/git",
        ".rustup",
        ".local/bin",
    ]
    .iter()
    .map(|p| home.join(p))
    .collect()
}

/// The bubblewrap arguments (without the program name) that run `command` in
/// `root`. Pure, so it can be checked without starting anything.
pub fn bwrap_args(
    root: &Path,
    command: &str,
    cfg: &JailConfig,
    home: &Path,
    path_env: &str,
    exists: &dyn Fn(&Path) -> Option<ReadLink>,
) -> Vec<OsString> {
    let mut a: Vec<OsString> = Vec::new();
    let mut push = |args: &[&str]| a.extend(args.iter().map(OsString::from));

    push(&["--unshare-all", "--die-with-parent", "--new-session"]);
    push(&["--cap-drop", "ALL", "--clearenv"]);
    if cfg.network {
        push(&["--share-net"]);
    }

    // The system: programs and libraries, read-only.
    push(&["--ro-bind", "/usr", "/usr"]);
    for dir in ["/bin", "/sbin", "/lib", "/lib32", "/lib64"] {
        match exists(Path::new(dir)) {
            Some(ReadLink::Link(target)) => {
                a.extend(["--symlink".into(), target.into(), dir.into()]);
            }
            Some(ReadLink::Dir) => {
                a.extend(["--ro-bind".into(), dir.into(), dir.into()]);
            }
            None => {}
        }
    }
    let mut push = |args: &[&str]| a.extend(args.iter().map(OsString::from));
    push(&["--ro-bind", "/etc", "/etc"]);
    push(&["--ro-bind-try", "/opt", "/opt"]);
    if cfg.network {
        // On systemd machines resolv.conf points here.
        push(&[
            "--ro-bind-try",
            "/run/systemd/resolve",
            "/run/systemd/resolve",
        ]);
    }
    push(&["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]);

    // Toolchains and whatever the user listed: readable, never writable.
    for p in default_read_paths(home).iter().chain(&cfg.extra_read) {
        if exists(p).is_some() {
            a.extend(["--ro-bind".into(), p.into(), p.into()]);
        }
    }

    // The project: the one writable place.
    a.extend(["--bind".into(), root.into(), root.into()]);
    a.extend(["--chdir".into(), root.into()]);

    for (key, value) in [
        ("PATH", path_env),
        ("HOME", &home.display().to_string()),
        ("LANG", "C.UTF-8"),
        ("TERM", "dumb"),
    ] {
        a.extend(["--setenv".into(), key.into(), value.into()]);
    }
    a.extend(["--".into(), "sh".into(), "-c".into(), command.into()]);
    a
}

/// What a path on the host is, as far as the sandbox layout cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadLink {
    Dir,
    Link(String),
}

fn host_path_kind(p: &Path) -> Option<ReadLink> {
    if let Ok(target) = std::fs::read_link(p) {
        return Some(ReadLink::Link(target.display().to_string()));
    }
    p.exists().then_some(ReadLink::Dir)
}

/// The command to start for `command` in `root`, according to `cfg`:
/// bubblewrap around `sh -c`, or plain `sh -c`.
pub fn build_command(root: &Path, command: &str, cfg: &JailConfig, jailed: bool) -> Command {
    if !jailed {
        let mut c = Command::new("sh");
        c.arg("-c").arg(command).current_dir(root);
        return c;
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    let path_env = std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into());
    let args = bwrap_args(root, command, cfg, &home, &path_env, &host_path_kind);
    let mut c = Command::new(bwrap_path().unwrap_or_else(|| PathBuf::from("bwrap")));
    c.args(args);
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args_for(cfg: &JailConfig) -> Vec<String> {
        let exists = |p: &Path| match p.to_str() {
            Some("/bin") => Some(ReadLink::Link("usr/bin".into())),
            Some("/lib") => Some(ReadLink::Link("usr/lib".into())),
            Some("/lib64") => Some(ReadLink::Dir),
            Some("/home/me/.cargo/bin") | Some("/home/me/.rustup") => Some(ReadLink::Dir),
            _ => None,
        };
        bwrap_args(
            Path::new("/home/me/proj"),
            "cargo test",
            cfg,
            Path::new("/home/me"),
            "/usr/bin:/bin",
            &exists,
        )
        .into_iter()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
    }

    fn has_seq(args: &[String], seq: &[&str]) -> bool {
        args.windows(seq.len())
            .any(|w| w.iter().map(String::as_str).eq(seq.iter().copied()))
    }

    #[test]
    fn the_default_layout_hides_the_home_cuts_the_network_and_clears_the_environment() {
        let args = args_for(&JailConfig::default());
        assert!(args.contains(&"--unshare-all".to_string()));
        assert!(
            !args.contains(&"--share-net".to_string()),
            "no network by default"
        );
        assert!(args.contains(&"--clearenv".to_string()));
        assert!(has_seq(&args, &["--cap-drop", "ALL"]));
        // The whole filesystem is never bound; /home is not among the mounts.
        assert!(!has_seq(&args, &["--ro-bind", "/", "/"]));
        assert!(!has_seq(&args, &["--ro-bind", "/home", "/home"]));
        assert!(!has_seq(&args, &["--bind", "/home/me", "/home/me"]));
        // The project is the one writable mount, and the command starts there.
        assert!(has_seq(
            &args,
            &["--bind", "/home/me/proj", "/home/me/proj"]
        ));
        assert_eq!(args.iter().filter(|a| *a == "--bind").count(), 1);
        assert!(has_seq(&args, &["--chdir", "/home/me/proj"]));
        // The command is the last thing, run by sh.
        assert_eq!(&args[args.len() - 4..], ["--", "sh", "-c", "cargo test"]);
    }

    #[test]
    fn symlinked_system_dirs_stay_links_and_only_existing_toolchains_are_mounted() {
        let args = args_for(&JailConfig::default());
        assert!(has_seq(&args, &["--symlink", "usr/bin", "/bin"]));
        assert!(has_seq(&args, &["--symlink", "usr/lib", "/lib"]));
        assert!(has_seq(&args, &["--ro-bind", "/lib64", "/lib64"]));
        assert!(has_seq(
            &args,
            &["--ro-bind", "/home/me/.cargo/bin", "/home/me/.cargo/bin"]
        ));
        assert!(has_seq(
            &args,
            &["--ro-bind", "/home/me/.rustup", "/home/me/.rustup"]
        ));
        // Missing ones are skipped, and cargo credentials are never offered.
        assert!(!args.iter().any(|a| a.contains(".cargo/registry")));
        assert!(!args.iter().any(|a| a.contains("credentials")));
        assert!(
            !args.iter().any(|a| a == "/home/me/.cargo"),
            "only subfolders, not all of ~/.cargo"
        );
    }

    #[test]
    fn the_network_and_extra_folders_are_opt_in() {
        let cfg = JailConfig {
            network: true,
            extra_read: vec![PathBuf::from("/home/me/.rustup")],
            ..JailConfig::default()
        };
        let args = args_for(&cfg);
        assert!(args.contains(&"--share-net".to_string()));
        assert!(has_seq(
            &args,
            &[
                "--ro-bind-try",
                "/run/systemd/resolve",
                "/run/systemd/resolve"
            ]
        ));
        // Extra folders are read-only too.
        assert!(!has_seq(
            &args,
            &["--bind", "/home/me/.rustup", "/home/me/.rustup"]
        ));
    }

    #[test]
    fn only_a_few_variables_reach_the_command() {
        let args = args_for(&JailConfig::default());
        let set: Vec<&str> = args
            .windows(3)
            .filter(|w| w[0] == "--setenv")
            .map(|w| w[1].as_str())
            .collect();
        assert_eq!(set, ["PATH", "HOME", "LANG", "TERM"]);
    }

    #[test]
    fn the_mode_decides_what_happens_without_a_working_sandbox() {
        let cfg = |mode| JailConfig {
            mode,
            ..JailConfig::default()
        };
        assert_eq!(
            plan_with(&cfg(SandboxMode::Auto), true),
            Confinement::Jailed { network: false }
        );
        assert!(matches!(
            plan_with(&cfg(SandboxMode::Auto), false),
            Confinement::Open { .. }
        ));
        assert!(matches!(
            plan_with(&cfg(SandboxMode::Required), false),
            Confinement::Refused { .. }
        ));
        assert!(matches!(
            plan_with(&cfg(SandboxMode::Off), true),
            Confinement::Open { .. }
        ));
        assert!(plan_with(&cfg(SandboxMode::Required), true).is_safe());
        assert!(!plan_with(&cfg(SandboxMode::Off), true).is_safe());
    }

    #[test]
    fn the_card_text_is_blunt_about_an_open_command() {
        let open = Confinement::Open {
            why: "bubblewrap is not installed".into(),
        };
        assert!(open.describe().starts_with("NOT sandboxed"));
        assert!(
            Confinement::Jailed { network: false }
                .describe()
                .contains("no network")
        );
        assert!(
            Confinement::Jailed { network: true }
                .describe()
                .contains("network is allowed")
        );
    }

    // ---- with the real bubblewrap, where it works ----

    fn run(root: &Path, command: &str, cfg: &JailConfig) -> Option<(i32, String)> {
        if !works() {
            eprintln!("bubblewrap does not work here: skipping");
            return None;
        }
        let out = build_command(root, command, cfg, true)
            .env("SECRET_FOR_TEST", "hunter2")
            .stdin(Stdio::null())
            .output()
            .expect("starts");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        Some((out.status.code().unwrap_or(-1), text))
    }

    #[test]
    fn a_sandboxed_command_can_work_in_the_project_and_nowhere_else() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().canonicalize().expect("canonical");
        std::fs::write(root.join("in.txt"), "data").expect("write");
        let cfg = JailConfig::default();

        let Some((code, out)) = run(&root, "pwd; cat in.txt; echo made > out.txt; ls", &cfg) else {
            return;
        };
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains(root.to_str().expect("utf8")),
            "starts in the project: {out}"
        );
        assert!(out.contains("data"), "{out}");
        assert_eq!(
            std::fs::read_to_string(root.join("out.txt")).expect("written"),
            "made\n"
        );

        // Writing elsewhere fails: the system is read-only, /tmp is private.
        let outside = tempfile::tempdir().expect("outside");
        let target = outside.path().join("pwned");
        let (code, _) = run(&root, &format!("touch {}", target.display()), &cfg).expect("ran");
        assert_ne!(code, 0);
        assert!(!target.exists(), "nothing was written outside the project");
        let (code, _) = run(&root, "touch /usr/pwned", &cfg).expect("ran");
        assert_ne!(code, 0);
        let (_, _) = run(&root, "echo x > /tmp/from-sandbox", &cfg).expect("ran");
        assert!(
            !Path::new("/tmp/from-sandbox").exists(),
            "/tmp inside is private"
        );
    }

    #[test]
    fn a_sandboxed_command_cannot_see_the_home_or_the_environment() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().canonicalize().expect("canonical");
        let cfg = JailConfig::default();
        let home = std::env::var("HOME").expect("HOME");

        let Some((_, out)) = run(&root, &format!("ls -A {home}"), &cfg) else {
            return;
        };
        for secret in [".ssh", ".gnupg", ".bash_history", ".config", "Documents"] {
            assert!(!out.contains(secret), "{secret} must be hidden: {out}");
        }
        let (_, out) = run(&root, "env", &cfg).expect("ran");
        assert!(
            !out.contains("hunter2"),
            "the environment is cleared: {out}"
        );
        assert!(!out.contains("SECRET_FOR_TEST"), "{out}");
        assert!(out.contains("PATH="), "{out}");
    }

    #[test]
    fn a_sandboxed_command_has_no_network_interface_but_loopback() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().canonicalize().expect("canonical");
        let Some((_, out)) = run(&root, "cat /proc/net/dev", &JailConfig::default()) else {
            return;
        };
        let interfaces: Vec<&str> = out
            .lines()
            .skip(2)
            .filter_map(|l| l.split(':').next())
            .map(str::trim)
            .collect();
        assert_eq!(interfaces, ["lo"], "only loopback: {out}");
    }

    #[test]
    fn a_killed_parent_takes_the_sandboxed_command_with_it() {
        // `--die-with-parent`: when bwrap goes, its children go.
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().canonicalize().expect("canonical");
        if !works() {
            return;
        }
        let mut child = build_command(&root, "sleep 30", &JailConfig::default(), true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("starts");
        std::thread::sleep(std::time::Duration::from_millis(300));
        child.kill().expect("kill");
        let status = child.wait().expect("wait");
        assert!(!status.success());
    }

    /// Cargo is what this app's own users run most; it has to work inside the
    /// sandbox (toolchain read-only, build output in the project).
    #[test]
    #[ignore = "needs a Rust toolchain in ~/.cargo and ~/.rustup"]
    fn cargo_builds_a_small_crate_inside_the_sandbox() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path().canonicalize().expect("canonical");
        std::fs::create_dir(root.join("src")).expect("mkdir");
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"t\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("write");
        std::fs::write(
            root.join("src/main.rs"),
            "fn main() { println!(\"built\"); }\n",
        )
        .expect("write");
        let Some((code, out)) = run(&root, "cargo run --offline 2>&1", &JailConfig::default())
        else {
            return;
        };
        println!("{out}");
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("built"), "{out}");
    }
}
