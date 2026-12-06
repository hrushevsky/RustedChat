//! Starts local LLM servers (Ollama, llama-server, ...) on demand and stops the
//! ones this app started when it exits.
//!
//! A server that already answers at the provider's `base_url` is never touched.

use std::collections::BTreeMap;
use std::fs::File;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::process::{Child, Command};

use crate::config::{AutostartConfig, ProviderConfig};
use crate::providers::http::build_client;
use crate::providers::openai::endpoint;

/// Progress of making a provider's server available.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendStatus {
    /// Already running (or just started) and answering requests.
    Ready,
    /// We are launching it and waiting for it to answer.
    Starting,
    Failed(String),
}

struct Managed {
    provider: String,
    child: Child,
}

/// Owns the child processes it started; they are terminated on drop.
#[derive(Default)]
pub struct Launcher {
    children: Mutex<Vec<Managed>>,
}

impl Launcher {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes sure the provider's server answers, launching it if `autostart`
    /// is configured. `report` is called with every status change.
    /// Returns the final status. Providers without `autostart` are `Ready` by
    /// definition: whether they answer is the job of model discovery.
    pub async fn ensure_running(
        &self,
        config: &ProviderConfig,
        report: impl Fn(BackendStatus),
    ) -> BackendStatus {
        let Some(auto) = &config.autostart else {
            return BackendStatus::Ready;
        };
        if is_up(&config.base_url).await {
            report(BackendStatus::Ready);
            return BackendStatus::Ready;
        }
        report(BackendStatus::Starting);
        let status = match self.launch(config, auto).await {
            Ok(()) => BackendStatus::Ready,
            Err(e) => BackendStatus::Failed(e),
        };
        report(status.clone());
        status
    }

    async fn launch(&self, config: &ProviderConfig, auto: &AutostartConfig) -> Result<(), String> {
        let log_path = log_path(&config.name);
        let log = open_log(&log_path)?;
        let log_err = log
            .try_clone()
            .map_err(|e| format!("cannot open log: {e}"))?;

        let mut cmd = Command::new(&auto.command);
        cmd.args(&auto.args)
            .envs(effective_env(config, auto))
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0); // keep a terminal Ctrl-C away from the backend
        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "cannot start '{}': {e}. Is it installed and on PATH?",
                auto.command
            )
        })?;
        tracing::info!(provider = %config.name, command = %auto.command, "backend launched");

        let deadline = Instant::now() + Duration::from_secs(auto.ready_timeout_secs.max(1));
        loop {
            if is_up(&config.base_url).await {
                self.children
                    .lock()
                    .map_err(|_| "launcher lock poisoned")?
                    .push(Managed {
                        provider: config.name.clone(),
                        child,
                    });
                return Ok(());
            }
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "'{}' exited right away ({status}).\n{}",
                    auto.command,
                    log_hint(&log_path)
                ));
            }
            if Instant::now() >= deadline {
                terminate(&mut child);
                return Err(format!(
                    "'{}' did not answer within {} s.\n{}",
                    auto.command,
                    auto.ready_timeout_secs,
                    log_hint(&log_path)
                ));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    /// Names of the providers whose servers this launcher started.
    pub fn started(&self) -> Vec<String> {
        self.children
            .lock()
            .map(|c| c.iter().map(|m| m.provider.clone()).collect())
            .unwrap_or_default()
    }
}

impl Drop for Launcher {
    fn drop(&mut self) {
        let Ok(children) = self.children.get_mut() else {
            return;
        };
        for managed in children.iter_mut() {
            terminate(&mut managed.child);
        }
    }
}

/// True when anything answers HTTP at the server (any status counts: a 401
/// still means the server is up).
pub async fn is_up(base_url: &str) -> bool {
    let Ok(client) = build_client(2) else {
        return false;
    };
    client
        .get(endpoint(base_url, "/models"))
        .timeout(Duration::from_secs(2))
        .send()
        .await
        .is_ok()
}

/// Environment for the child. For Ollama the host and context length are
/// derived from the provider config unless set explicitly, so the server the
/// app starts matches what the config promises.
pub fn effective_env(config: &ProviderConfig, auto: &AutostartConfig) -> BTreeMap<String, String> {
    let mut env = auto.env.clone();
    let program = std::path::Path::new(&auto.command)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    if program == "ollama" {
        if let Some(authority) = authority(&config.base_url) {
            env.entry("OLLAMA_HOST".into()).or_insert(authority);
        }
        env.entry("OLLAMA_CONTEXT_LENGTH".into())
            .or_insert_with(|| config.default_context_tokens.to_string());
    }
    env
}

/// `host:port` part of an http(s) URL.
fn authority(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let host = rest.split('/').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

fn log_path(provider: &str) -> PathBuf {
    let dir = crate::paths::data_dir().join("logs");
    let safe: String = provider
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    dir.join(format!("{safe}.log"))
}

fn open_log(path: &PathBuf) -> Result<File, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    File::create(path).map_err(|e| format!("cannot create {}: {e}", path.display()))
}

fn log_hint(path: &PathBuf) -> String {
    let tail = std::fs::read_to_string(path)
        .map(|t| {
            let lines: Vec<&str> = t.lines().rev().take(8).collect();
            lines.into_iter().rev().collect::<Vec<_>>().join("\n")
        })
        .unwrap_or_default();
    format!("Log: {}\n{tail}", path.display())
}

/// Asks the child to stop (SIGTERM so Ollama can shut down its runners),
/// then force-kills it if it lingers.
fn terminate(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id() {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .status();
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if matches!(child.try_wait(), Ok(Some(_))) {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.start_kill();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn provider(extra: &str) -> ProviderConfig {
        Config::parse(&format!(
            "[[providers]]\nname = \"p\"\nkind = \"openai\"\nbase_url = \"http://192.0.2.10:11434/v1\"\n\
             discover_models = true\ndefault_context_tokens = 8192\n{extra}"
        ))
        .expect("valid")
        .providers
        .remove(0)
    }

    #[test]
    fn ollama_env_is_derived_from_the_config() {
        let cfg = provider(
            "[providers.autostart]\ncommand = \"/usr/local/bin/ollama\"\nargs = [\"serve\"]\n",
        );
        let env = effective_env(&cfg, cfg.autostart.as_ref().expect("autostart"));
        assert_eq!(env["OLLAMA_HOST"], "192.0.2.10:11434");
        assert_eq!(env["OLLAMA_CONTEXT_LENGTH"], "8192");
    }

    #[test]
    fn explicit_env_wins_and_other_commands_are_untouched() {
        let cfg = provider(
            "[providers.autostart]\ncommand = \"ollama\"\n[providers.autostart.env]\nOLLAMA_CONTEXT_LENGTH = \"32768\"\n",
        );
        let env = effective_env(&cfg, cfg.autostart.as_ref().expect("autostart"));
        assert_eq!(env["OLLAMA_CONTEXT_LENGTH"], "32768");

        let cfg = provider("[providers.autostart]\ncommand = \"llama-server\"\n");
        assert!(effective_env(&cfg, cfg.autostart.as_ref().expect("autostart")).is_empty());
    }

    #[test]
    fn extracts_host_and_port() {
        assert_eq!(
            authority("http://127.0.0.1:8080").as_deref(),
            Some("127.0.0.1:8080")
        );
        assert_eq!(authority("http://h:1/v1").as_deref(), Some("h:1"));
        assert_eq!(authority("nonsense"), None);
    }

    #[tokio::test]
    async fn launches_a_server_waits_for_it_and_stops_it_on_drop() {
        // Pick a free port, then let a tiny python HTTP server claim it.
        let port = {
            let l = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            l.local_addr().expect("addr").port()
        };
        let cfg = provider(&format!(
            "[providers.autostart]\ncommand = \"python3\"\nargs = [\"-m\", \"http.server\", \"{port}\", \"--bind\", \"127.0.0.1\"]\nready_timeout_secs = 20\n"
        ));
        let cfg = ProviderConfig {
            base_url: format!("http://127.0.0.1:{port}"),
            name: format!("test-launch-{port}"),
            ..cfg
        };
        assert!(!is_up(&cfg.base_url).await);

        let launcher = Launcher::new();
        let statuses = Mutex::new(Vec::new());
        launcher
            .ensure_running(&cfg, |s| statuses.lock().expect("lock").push(s))
            .await;
        assert_eq!(
            *statuses.lock().expect("lock"),
            vec![BackendStatus::Starting, BackendStatus::Ready]
        );
        assert_eq!(launcher.started(), vec![cfg.name.clone()]);
        assert!(is_up(&cfg.base_url).await);

        // Already running: no second launch.
        let again = Mutex::new(Vec::new());
        launcher
            .ensure_running(&cfg, |s| again.lock().expect("lock").push(s))
            .await;
        assert_eq!(*again.lock().expect("lock"), vec![BackendStatus::Ready]);
        assert_eq!(launcher.started().len(), 1);

        drop(launcher);
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !is_up(&cfg.base_url).await,
            "server must be stopped on drop"
        );
    }

    #[tokio::test]
    async fn reports_a_missing_executable() {
        // A port nobody listens on, so the launch path is really taken. The
        // socket keeps it (without listening) so no parallel test can take it.
        let held = tokio::net::TcpSocket::new_v4().expect("socket");
        held.bind(([127, 0, 0, 1], 0).into()).expect("bind");
        let port = held.local_addr().expect("addr").port();
        let cfg = ProviderConfig {
            base_url: format!("http://127.0.0.1:{port}"),
            ..provider("[providers.autostart]\ncommand = \"definitely-not-installed-xyz\"\n")
        };
        let launcher = Launcher::new();
        let statuses = Mutex::new(Vec::new());
        launcher
            .ensure_running(&cfg, |s| statuses.lock().expect("lock").push(s))
            .await;
        let statuses = statuses.into_inner().expect("lock");
        assert_eq!(statuses[0], BackendStatus::Starting);
        match &statuses[1] {
            BackendStatus::Failed(msg) => assert!(msg.contains("cannot start"), "{msg}"),
            other => panic!("unexpected: {other:?}"),
        }
    }
}
