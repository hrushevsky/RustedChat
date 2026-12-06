//! Application configuration (TOML, stored in the platform config directory).
//!
//! API keys are never stored in the config file: a provider only names the
//! environment variable that holds its key (`api_key_env`).

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Environment variable that overrides the config file location.
pub const CONFIG_ENV: &str = "RUSTEDCHAT_CONFIG";

const DEFAULT_CONTEXT_TOKENS: usize = 8192;

/// Example config written on first start.
pub const DEFAULT_CONFIG_TOML: &str = r#"# RustedChat configuration.
# API keys are NEVER stored here: use `api_key_env` to name an environment
# variable that holds the key.

[settings]
# Maximum number of model round-trips per user message (agent loop cap).
max_iterations = 20
# Every tool result is truncated to roughly this many tokens.
tool_result_budget_tokens = 4000
# `run_command` is disabled unless you turn it on (it always asks for approval).
allow_run_command = false
command_timeout_secs = 60
# Web tools (fetch_url, web_search) are off by default; every call asks for approval
# and shows the exact address or query. Private/local addresses are always refused.
allow_web_tools = false
# In a plain Chat (no project) the web tools are on by default, since the web is
# all the model can reach there; each request still asks. Set false to turn them off.
chat_web_tools = true
# Links in your own message are read by the app and given to the model with the
# question (only when the web is on for the current mode; same safeguards as the web tools).
read_links = true
# web_search_url = "https://html.duckduckgo.com/html/?q={query}"
# Commands run inside a bubblewrap sandbox when it is installed: no network, only
# the project folder writable, the rest of your home hidden, no environment
# variables (so no API keys). "auto" = use it when available, "required" = refuse
# to run commands without it, "off" = never.
# command_sandbox = "auto"
# command_network = false
# More folders the sandboxed command may read (never write):
# command_read_paths = ["~/.nvm"]
# Voice input (the Mic button): the app records with pw-record/arecord and hands the
# recording to ONE of these, which stay on your machine unless you point them elsewhere:
#  - a speech-to-text command; {file} is the recording, the text it prints is used:
# voice_command = "whisper-cli -m ~/models/ggml-small.bin -l auto -nt -f {file}"
#  - or a server with the OpenAI transcription API (whisper.cpp server, faster-whisper-server):
# voice_url = "http://127.0.0.1:8080/v1"
# voice_model = "whisper-1"
# voice_language = "uk"
# voice_api_key_env = "OPENAI_API_KEY"   # only if the server needs a key (name, never the key)
# Auto-compact the conversation when usage passes this fraction of the context.
compact_threshold = 0.75
auto_compact = true
# system_prompt = "You are a careful coding assistant."

# Ollama through its OpenAI-compatible endpoint. With `autostart` the app
# launches `ollama serve` itself when nothing answers at `base_url`, passes
# OLLAMA_HOST and OLLAMA_CONTEXT_LENGTH (= default_context_tokens) to it, and
# stops it again on exit (a server that was already running is left alone).
[[providers]]
name = "ollama"
kind = "openai"
base_url = "http://127.0.0.1:11434/v1"
discover_models = true
default_context_tokens = 8192

[providers.autostart]
command = "ollama"
args = ["serve"]

# llama.cpp `llama-server` (needs --jinja for native tool calls). Fill in your
# model path and uncomment `autostart` to let the app start it for you.
# `base_url` may be given with or without the trailing `/v1`.
[[providers]]
name = "llama-server"
kind = "openai"
base_url = "http://127.0.0.1:8080"
discover_models = true          # list models via GET /v1/models
default_context_tokens = 16384  # must match the `-c` value below

# [providers.autostart]
# command = "llama-server"
# args = ["-m", "/path/to/model.gguf", "-c", "16384", "--jinja", "--port", "8080", "-ngl", "99"]

# Explicit per-model settings (take precedence over discovered models).
# [[providers.models]]
# id = "qwen2.5-coder:14b"
# context_tokens = 16384
# supports_native_tools = false  # do not send the `tools` field
# text_tool_calls = true         # parse {"name":..,"arguments":..} from plain text

# [[providers]]
# name = "openrouter"
# kind = "openai"
# base_url = "https://openrouter.ai/api/v1"
# api_key_env = "OPENROUTER_API_KEY"
# [[providers.models]]
# id = "qwen/qwen3-coder"
# context_tokens = 128000

# [[providers]]
# name = "anthropic"
# kind = "anthropic"
# base_url = "https://api.anthropic.com"
# api_key_env = "ANTHROPIC_API_KEY"
# [[providers.models]]
# id = "claude-sonnet-4-5"
# context_tokens = 200000
"#;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("cannot determine the platform config directory (set {CONFIG_ENV} to a file path)")]
    NoConfigDir,
    #[error("cannot read or write config file {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("invalid config file {path}: {message}")]
    Invalid { path: PathBuf, message: String },
}

/// A string that must never be printed (API keys).
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The raw value. Only use it to build request headers.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProviderKind {
    /// OpenAI Chat Completions (llama-server, Ollama /v1, LM Studio, OpenRouter, OpenAI).
    #[serde(rename = "openai")]
    OpenAi,
    /// Anthropic Messages API.
    #[serde(rename = "anthropic")]
    Anthropic,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub max_iterations: u32,
    pub tool_result_budget_tokens: usize,
    pub allow_run_command: bool,
    /// A `run_command` call is killed after this many seconds.
    pub command_timeout_secs: u64,
    /// Let the model fetch web pages and search the web (every call asks first).
    pub allow_web_tools: bool,
    /// The same for a plain Chat (no project): on by default.
    pub chat_web_tools: bool,
    /// Read the links the user types in a message and hand the pages to the model.
    pub read_links: bool,
    /// Address template for `web_search`; `{query}` is replaced by the query.
    pub web_search_url: String,
    /// Confine `run_command` with bubblewrap: auto (when available), required, off.
    pub command_sandbox: crate::tools::jail::SandboxMode,
    /// Let sandboxed commands use the network (off by default).
    pub command_network: bool,
    /// More folders sandboxed commands may read (never write), e.g. a toolchain.
    pub command_read_paths: Vec<String>,
    /// Voice input: a speech-to-text command with `{file}` (empty = not used).
    pub voice_command: String,
    /// Voice input: base address of an OpenAI-style transcription server.
    pub voice_url: String,
    pub voice_model: String,
    /// `uk`, `en`, ...; empty = automatic.
    pub voice_language: String,
    /// Name of the environment variable with the transcription server's key.
    pub voice_api_key_env: String,
    pub compact_threshold: f32,
    /// Summarize older turns automatically when the context passes the threshold.
    pub auto_compact: bool,
    pub system_prompt: Option<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_iterations: 20,
            tool_result_budget_tokens: 4000,
            allow_run_command: false,
            command_timeout_secs: 60,
            allow_web_tools: false,
            chat_web_tools: true,
            read_links: true,
            web_search_url: crate::tools::web::DEFAULT_SEARCH_URL.to_string(),
            command_sandbox: crate::tools::jail::SandboxMode::Auto,
            command_network: false,
            command_read_paths: Vec::new(),
            voice_command: String::new(),
            voice_url: String::new(),
            voice_model: "whisper-1".to_string(),
            voice_language: String::new(),
            voice_api_key_env: String::new(),
            compact_threshold: 0.75,
            auto_compact: true,
            system_prompt: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelConfig {
    pub id: String,
    /// Context window in tokens; falls back to the provider's `default_context_tokens`.
    pub context_tokens: Option<usize>,
    /// When false, the `tools` field is not sent to the model.
    #[serde(default = "default_true")]
    pub supports_native_tools: bool,
    /// Parse tool calls printed as JSON text in the message content.
    #[serde(default)]
    pub text_tool_calls: bool,
}

fn default_true() -> bool {
    true
}

/// How to launch a local backend when its server is not reachable at start-up.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutostartConfig {
    /// Executable, e.g. `ollama` or `llama-server`.
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    /// Extra environment variables for the child process.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// How long to wait for the server to answer after launching it.
    #[serde(default = "default_ready_timeout")]
    pub ready_timeout_secs: u64,
}

fn default_ready_timeout() -> u64 {
    120
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    pub kind: ProviderKind,
    pub base_url: String,
    /// Name of the environment variable holding the API key (optional for local servers).
    #[serde(default)]
    pub api_key_env: Option<String>,
    /// Ask the server for its model list (`GET /models`).
    #[serde(default)]
    pub discover_models: bool,
    #[serde(default = "default_context")]
    pub default_context_tokens: usize,
    #[serde(default = "default_timeout")]
    pub request_timeout_secs: u64,
    /// Launch the server automatically when it is not running.
    #[serde(default)]
    pub autostart: Option<AutostartConfig>,
    #[serde(default)]
    pub models: Vec<ModelConfig>,
}

fn default_context() -> usize {
    DEFAULT_CONTEXT_TOKENS
}

fn default_timeout() -> u64 {
    300
}

/// A model as seen at runtime: explicit config merged with discovery results.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub context_tokens: usize,
    pub supports_native_tools: bool,
    pub text_tool_calls: bool,
}

impl ProviderConfig {
    /// Reads the API key from the configured environment variable.
    /// Returns `Ok(None)` when no variable is configured.
    pub fn api_key(&self) -> Result<Option<Secret>, String> {
        let Some(var) = self.api_key_env.as_deref().filter(|v| !v.trim().is_empty()) else {
            return Ok(None);
        };
        match std::env::var(var) {
            Ok(value) if !value.trim().is_empty() => Ok(Some(Secret::new(value.trim()))),
            _ => Err(format!(
                "environment variable {var} (api_key_env of provider '{}') is not set",
                self.name
            )),
        }
    }

    /// Explicit models first, then discovered ones that are not configured explicitly.
    pub fn resolve_models(&self, discovered: &[String]) -> Vec<ModelInfo> {
        let mut out: Vec<ModelInfo> = self
            .models
            .iter()
            .map(|m| ModelInfo {
                id: m.id.clone(),
                context_tokens: m.context_tokens.unwrap_or(self.default_context_tokens),
                supports_native_tools: m.supports_native_tools,
                text_tool_calls: m.text_tool_calls,
            })
            .collect();
        for id in discovered {
            if !out.iter().any(|m| &m.id == id) {
                out.push(ModelInfo {
                    id: id.clone(),
                    context_tokens: self.default_context_tokens,
                    supports_native_tools: true,
                    text_tool_calls: false,
                });
            }
        }
        out
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub providers: Vec<ProviderConfig>,
}

impl Config {
    /// Parses and validates a config document.
    pub fn parse(text: &str) -> Result<Self, String> {
        let config: Config = toml::from_str(text).map_err(|e| e.to_string())?;
        config.validate()?;
        Ok(config)
    }

    /// Checks the whole config; the message names the offending provider.
    pub fn validate(&self) -> Result<(), String> {
        let var = self.settings.voice_api_key_env.trim();
        if !var.is_empty() && !is_env_var_name(var) {
            return Err(
                "voice_api_key_env must be the NAME of an environment variable \
                        (letters, digits and _), not the key itself"
                    .into(),
            );
        }
        if self.providers.is_empty() {
            return Err("no [[providers]] defined".into());
        }
        let mut seen = std::collections::HashSet::new();
        for p in &self.providers {
            if p.name.trim().is_empty() {
                return Err("a provider has an empty name".into());
            }
            if !seen.insert(p.name.as_str()) {
                return Err(format!("duplicate provider name '{}'", p.name));
            }
            if !(p.base_url.starts_with("http://") || p.base_url.starts_with("https://")) {
                return Err(format!(
                    "provider '{}': base_url must start with http:// or https://",
                    p.name
                ));
            }
            if let Some(var) = p
                .api_key_env
                .as_deref()
                .map(str::trim)
                .filter(|v| !v.is_empty())
                && !is_env_var_name(var)
            {
                return Err(format!(
                    "provider '{}': api_key_env must be the NAME of an environment variable \
                     (letters, digits and _), not the key itself",
                    p.name
                ));
            }
            if p.autostart
                .as_ref()
                .is_some_and(|a| a.command.trim().is_empty())
            {
                return Err(format!("provider '{}': autostart.command is empty", p.name));
            }
            if p.models.is_empty() && !p.discover_models {
                return Err(format!(
                    "provider '{}': define [[providers.models]] or set discover_models = true",
                    p.name
                ));
            }
        }
        Ok(())
    }

    /// Writes the config to `path` as TOML. An existing file is first copied to
    /// `<path>.bak`, so the previous (possibly hand-commented) version is never lost.
    /// Validates first and refuses to write an invalid config.
    pub fn save(&self, path: &Path) -> Result<(), ConfigError> {
        self.validate().map_err(|message| ConfigError::Invalid {
            path: path.to_path_buf(),
            message,
        })?;
        let io = |source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io)?;
        }
        if path.exists() {
            let mut backup = path.as_os_str().to_owned();
            backup.push(".bak");
            std::fs::copy(path, PathBuf::from(backup)).map_err(io)?;
        }
        let body = toml::to_string_pretty(self).map_err(|e| ConfigError::Invalid {
            path: path.to_path_buf(),
            message: e.to_string(),
        })?;
        let text = format!(
            "# RustedChat configuration, written by the Settings window.\n\
             # API keys are NEVER stored here: use `api_key_env` to name an environment variable.\n\n{body}"
        );
        // Write next to the target and rename, so a crash cannot leave half a file.
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        std::fs::write(&tmp, text).map_err(io)?;
        std::fs::rename(&tmp, path).map_err(io)
    }

    /// Loads the config from `path`, creating the default one if it does not exist.
    pub fn load_or_create(path: &Path) -> Result<Self, ConfigError> {
        if !path.exists() {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|source| ConfigError::Io {
                    path: path.to_path_buf(),
                    source,
                })?;
            }
            std::fs::write(path, DEFAULT_CONFIG_TOML).map_err(|source| ConfigError::Io {
                path: path.to_path_buf(),
                source,
            })?;
        }
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        Self::parse(&text).map_err(|message| ConfigError::Invalid {
            path: path.to_path_buf(),
            message,
        })
    }
}

/// `[A-Za-z_][A-Za-z0-9_]*`
pub fn is_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Location of the config file: `$RUSTEDCHAT_CONFIG` or `<config dir>/rustedchat/config.toml`.
pub fn config_path() -> Result<PathBuf, ConfigError> {
    if let Some(custom) = std::env::var_os(CONFIG_ENV).filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(custom));
    }
    ProjectDirs::from("", "", crate::paths::APP_DIR)
        .map(|d| d.config_dir().join("config.toml"))
        .ok_or(ConfigError::NoConfigDir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_is_valid() {
        let config = Config::parse(DEFAULT_CONFIG_TOML).expect("default config must parse");
        assert_eq!(config.providers.len(), 2);
        assert_eq!(config.providers[0].name, "ollama");
        assert_eq!(config.providers[0].kind, ProviderKind::OpenAi);
        let auto = config.providers[0]
            .autostart
            .as_ref()
            .expect("ollama autostart");
        assert_eq!(auto.command, "ollama");
        assert!(config.providers[1].autostart.is_none());
        assert!(!config.settings.allow_run_command);
    }

    #[test]
    fn rejects_bad_configs() {
        assert!(Config::parse("").is_err());
        let dup = r#"
[[providers]]
name = "a"
kind = "openai"
base_url = "http://x"
discover_models = true
[[providers]]
name = "a"
kind = "openai"
base_url = "http://y"
discover_models = true
"#;
        assert!(Config::parse(dup).unwrap_err().contains("duplicate"));
        let bad_url = "[[providers]]\nname=\"a\"\nkind=\"openai\"\nbase_url=\"ftp://x\"\ndiscover_models=true\n";
        assert!(Config::parse(bad_url).unwrap_err().contains("base_url"));
        let no_models = "[[providers]]\nname=\"a\"\nkind=\"openai\"\nbase_url=\"http://x\"\n";
        assert!(Config::parse(no_models).unwrap_err().contains("models"));
    }

    #[test]
    fn explicit_models_take_precedence_over_discovered() {
        let config = Config::parse(
            r#"
[[providers]]
name = "p"
kind = "openai"
base_url = "http://x"
discover_models = true
default_context_tokens = 4096
[[providers.models]]
id = "m1"
context_tokens = 32768
supports_native_tools = false
text_tool_calls = true
"#,
        )
        .expect("valid");
        let models = config.providers[0].resolve_models(&["m1".into(), "m2".into()]);
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].context_tokens, 32768);
        assert!(!models[0].supports_native_tools);
        assert!(models[0].text_tool_calls);
        assert_eq!(models[1].id, "m2");
        assert_eq!(models[1].context_tokens, 4096);
        assert!(models[1].supports_native_tools);
    }

    #[test]
    fn api_key_comes_from_environment_only() {
        let mut p = Config::parse(DEFAULT_CONFIG_TOML)
            .expect("valid")
            .providers
            .remove(0);
        assert!(matches!(p.api_key(), Ok(None)));
        p.api_key_env = Some("RUSTEDCHAT_TEST_KEY_THAT_IS_NOT_SET".into());
        assert!(p.api_key().is_err());
    }

    #[test]
    fn secret_is_redacted_in_debug_output() {
        let secret = Secret::new("sk-very-secret");
        assert!(!format!("{secret:?}").contains("sk-very-secret"));
    }

    #[test]
    fn load_or_create_writes_default_file() {
        let dir = std::env::temp_dir().join(format!("rustedchat-test-{}", std::process::id()));
        let path = dir.join("nested").join("config.toml");
        let config = Config::load_or_create(&path).expect("create default");
        assert_eq!(config.providers.len(), 2);
        assert!(path.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn api_key_env_must_be_a_variable_name_not_a_key() {
        assert!(is_env_var_name("OPENROUTER_API_KEY"));
        assert!(is_env_var_name("_x1"));
        assert!(!is_env_var_name("sk-or-v1-abcdef"));
        assert!(!is_env_var_name("1ABC"));
        assert!(!is_env_var_name("has space"));
        let mut config = Config::parse(DEFAULT_CONFIG_TOML).expect("valid");
        config.providers[0].api_key_env = Some("sk-proj-0123456789abcdef".into());
        let err = config.validate().expect_err("a key must be rejected");
        assert!(err.contains("NAME of an environment variable"), "{err}");
        assert!(
            !err.contains("sk-proj"),
            "the rejected value is not echoed: {err}"
        );
        config.providers[0].api_key_env = Some("MY_KEY".into());
        assert!(config.validate().is_ok());
    }

    #[test]
    fn saved_config_loads_back_identically() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        let mut config = Config::parse(DEFAULT_CONFIG_TOML).expect("valid");
        config.settings.max_iterations = 7;
        config.settings.system_prompt = Some("Be brief.\nUse Ukrainian.".into());
        config.providers[0].models.push(ModelConfig {
            id: "qwen2.5-coder:14b".into(),
            context_tokens: Some(16384),
            supports_native_tools: false,
            text_tool_calls: true,
        });
        config.providers[0].autostart = Some(AutostartConfig {
            command: "ollama".into(),
            args: vec!["serve".into(), "--flag with space".into()],
            env: [("OLLAMA_FLASH_ATTENTION".to_string(), "1".to_string())].into(),
            ready_timeout_secs: 30,
        });
        config.save(&path).expect("save");

        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.starts_with("# RustedChat configuration"));
        let loaded = Config::load_or_create(&path).expect("load");
        assert_eq!(
            toml::to_string(&loaded).expect("ser"),
            toml::to_string(&config).expect("ser")
        );
        assert_eq!(loaded.providers[0].models[0].context_tokens, Some(16384));
        assert_eq!(
            loaded.providers[0]
                .autostart
                .as_ref()
                .expect("autostart")
                .args[1],
            "--flag with space"
        );
        assert_eq!(
            loaded.settings.system_prompt.as_deref(),
            Some("Be brief.\nUse Ukrainian.")
        );
        assert!(loaded.providers[1].autostart.is_none());
    }

    #[test]
    fn saving_keeps_a_backup_and_refuses_invalid_configs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "# my hand-written config\n").expect("write");
        let config = Config::parse(DEFAULT_CONFIG_TOML).expect("valid");
        config.save(&path).expect("save");
        let backup = std::fs::read_to_string(dir.path().join("config.toml.bak")).expect("backup");
        assert_eq!(backup, "# my hand-written config\n");
        assert!(
            !dir.path().join("config.toml.tmp").exists(),
            "no temp file is left behind"
        );

        let mut bad = config.clone();
        bad.providers[0].base_url = "not a url".into();
        let before = std::fs::read_to_string(&path).expect("read");
        assert!(bad.save(&path).is_err());
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            before,
            "the file is untouched"
        );
    }

    #[test]
    fn voice_settings_default_to_off_and_the_key_must_be_a_variable_name() {
        let cfg = Config::parse(DEFAULT_CONFIG_TOML).expect("valid");
        let s = &cfg.settings;
        assert!(s.voice_command.is_empty() && s.voice_url.is_empty());
        assert_eq!(s.voice_model, "whisper-1");
        let with = |extra: &str| {
            Config::parse(&DEFAULT_CONFIG_TOML.replacen(
                "[settings]\n",
                &format!("[settings]\n{extra}\n"),
                1,
            ))
        };
        let ok =
            with("voice_api_key_env = \"WHISPER_KEY\"\nvoice_url = \"http://127.0.0.1:8080/v1\"")
                .expect("valid");
        assert_eq!(ok.settings.voice_url, "http://127.0.0.1:8080/v1");
        let err = with("voice_api_key_env = \"sk-real-key-123\"").expect_err("a key, not a name");
        assert!(err.to_string().contains("voice_api_key_env"), "{err}");
    }

    #[test]
    fn chat_gets_the_web_by_default_and_code_does_not() {
        let cfg = Config::parse(DEFAULT_CONFIG_TOML).expect("valid");
        assert!(cfg.settings.chat_web_tools);
        assert!(!cfg.settings.allow_web_tools);
        // A config written before the setting existed gets the same defaults.
        let old = DEFAULT_CONFIG_TOML
            .lines()
            .filter(|l| !l.starts_with("chat_web_tools"))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(Config::parse(&old).expect("valid").settings.chat_web_tools);
    }
}
