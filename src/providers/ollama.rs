//! Ollama's own HTTP API (outside the OpenAI-compatible surface): which models
//! are installed and downloading new ones with progress.
//!
//! The server does the downloading; this client only asks and streams its
//! progress. Dropping the stream cancels the download, and starting the same
//! download again resumes it.

use std::collections::VecDeque;

use bytes::Bytes;
use futures::stream::{BoxStream, StreamExt};
use reqwest::Client;
use reqwest::header::{AUTHORIZATION, HeaderValue};
use serde_json::{Value, json};

use super::ProviderError;
use super::http::{build_client, classify_reqwest_error, classify_status, extract_error_message};
use super::openai::server_root;
use crate::config::{ProviderConfig, Secret};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledModel {
    pub name: String,
    pub size_bytes: u64,
    /// e.g. `30.5B`
    pub parameter_size: String,
    /// e.g. `Q4_K_M`
    pub quantization: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OllamaInfo {
    pub version: String,
    pub installed: Vec<InstalledModel>,
    /// The models currently loaded into memory.
    pub loaded: Vec<LoadedModel>,
}

/// A model that is in memory right now (`/api/ps`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedModel {
    pub name: String,
    /// Total memory the model uses.
    pub size_bytes: u64,
    /// The part of it that sits in video memory; the rest is in system RAM.
    pub vram_bytes: u64,
    /// The context window it was loaded with, if reported.
    pub context_tokens: Option<usize>,
}

impl LoadedModel {
    /// Memory held in system RAM instead of video memory.
    pub fn ram_bytes(&self) -> u64 {
        self.size_bytes.saturating_sub(self.vram_bytes)
    }
}

/// One step of a download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PullEvent {
    Progress {
        /// e.g. `pulling manifest`, `pulling 3f1a…`, `verifying sha256 digest`
        status: String,
        /// The layer being downloaded, when the status is about one.
        digest: Option<String>,
        completed: u64,
        total: u64,
    },
    Success,
}

pub struct OllamaClient {
    client: Client,
    root: String,
    api_key: Option<Secret>,
}

impl std::fmt::Debug for OllamaClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OllamaClient")
            .field("root", &self.root)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .finish()
    }
}

impl OllamaClient {
    pub fn new(config: &ProviderConfig, api_key: Option<Secret>) -> Result<Self, ProviderError> {
        Ok(Self {
            // A download may pause for a while between two progress lines.
            client: build_client(180)?,
            root: server_root(&config.base_url),
            api_key,
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        let builder = self.client.request(method, format!("{}{path}", self.root));
        match &self.api_key {
            Some(key) => match HeaderValue::from_str(&format!("Bearer {}", key.expose())) {
                Ok(mut value) => {
                    value.set_sensitive(true);
                    builder.header(AUTHORIZATION, value)
                }
                Err(_) => builder,
            },
            None => builder,
        }
    }

    async fn get_json(&self, path: &str) -> Result<Value, ProviderError> {
        let resp = self
            .request(reqwest::Method::GET, path)
            .timeout(std::time::Duration::from_secs(8))
            .send()
            .await
            .map_err(classify_reqwest_error)?;
        let status = resp.status();
        let body = resp.text().await.unwrap_or_default();
        if !status.is_success() {
            return Err(classify_status(
                status.as_u16(),
                extract_error_message(&body),
                &body,
            ));
        }
        serde_json::from_str(&body)
            .map_err(|e| ProviderError::Protocol(format!("{path}: invalid JSON ({e})")))
    }

    /// Installed and loaded models. `Ok(None)` when the server is reachable but
    /// is not Ollama (for example llama.cpp or LM Studio).
    pub async fn info(&self) -> Result<Option<OllamaInfo>, ProviderError> {
        let version = match self.get_json("/api/version").await {
            Ok(v) => v,
            Err(ProviderError::Http { status: 404, .. } | ProviderError::Protocol(_)) => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let Some(version) = version.get("version").and_then(Value::as_str) else {
            return Ok(None);
        };
        let tags = self.get_json("/api/tags").await?;
        // Loaded models are a nice-to-have; ignore a failure here.
        let loaded = self
            .get_json("/api/ps")
            .await
            .map(|v| parse_loaded(&v))
            .unwrap_or_default();
        Ok(Some(OllamaInfo {
            version: version.to_string(),
            installed: parse_installed(&tags),
            loaded,
        }))
    }

    /// Starts downloading `name` (e.g. `qwen2.5-coder:14b`) and streams the progress.
    pub async fn pull(
        &self,
        name: &str,
    ) -> Result<BoxStream<'static, Result<PullEvent, ProviderError>>, ProviderError> {
        // `model` is the current field name, `name` the older one.
        let body = json!({ "model": name, "name": name, "stream": true });
        let resp = self
            .request(reqwest::Method::POST, "/api/pull")
            .json(&body)
            .send()
            .await
            .map_err(classify_reqwest_error)?;
        let status = resp.status();
        if !status.is_success() {
            let text = resp.text().await.unwrap_or_default();
            return Err(classify_status(
                status.as_u16(),
                extract_error_message(&text),
                &text,
            ));
        }
        let state = PullState {
            body: resp.bytes_stream().boxed(),
            lines: LineDecoder::default(),
            queue: VecDeque::new(),
            finished: false,
        };
        Ok(futures::stream::unfold(state, next_pull_event).boxed())
    }

    /// Frees the memory of a loaded model right away (instead of waiting for
    /// the server's idle timeout). The model stays installed and is loaded
    /// again by the next request that uses it.
    pub async fn unload(&self, name: &str) -> Result<(), ProviderError> {
        // A generate request without a prompt and with `keep_alive: 0` unloads.
        let body = json!({ "model": name, "keep_alive": 0 });
        let resp = self
            .request(reqwest::Method::POST, "/api/generate")
            .timeout(std::time::Duration::from_secs(30))
            .json(&body)
            .send()
            .await
            .map_err(classify_reqwest_error)?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(classify_status(
            status.as_u16(),
            extract_error_message(&text),
            &text,
        ))
    }

    /// Deletes an installed model from the server's disk. Irreversible: the
    /// model has to be downloaded again to come back.
    pub async fn delete(&self, name: &str) -> Result<(), ProviderError> {
        // `model` is the current field name, `name` the older one.
        let body = json!({ "model": name, "name": name });
        let resp = self
            .request(reqwest::Method::DELETE, "/api/delete")
            .timeout(std::time::Duration::from_secs(30))
            .json(&body)
            .send()
            .await
            .map_err(classify_reqwest_error)?;
        let status = resp.status();
        if status.is_success() {
            return Ok(());
        }
        let text = resp.text().await.unwrap_or_default();
        Err(classify_status(
            status.as_u16(),
            extract_error_message(&text),
            &text,
        ))
    }
}

struct PullState {
    body: BoxStream<'static, reqwest::Result<Bytes>>,
    lines: LineDecoder,
    queue: VecDeque<Result<PullEvent, ProviderError>>,
    finished: bool,
}

async fn next_pull_event(
    mut st: PullState,
) -> Option<(Result<PullEvent, ProviderError>, PullState)> {
    loop {
        if let Some(ev) = st.queue.pop_front() {
            if matches!(ev, Ok(PullEvent::Success) | Err(_)) {
                st.finished = true;
            }
            return Some((ev, st));
        }
        if st.finished {
            return None;
        }
        match st.body.next().await {
            Some(Ok(chunk)) => {
                for line in st.lines.push(&chunk) {
                    st.queue.push_back(parse_pull_line(&line));
                }
            }
            Some(Err(e)) => {
                st.finished = true;
                return Some((Err(classify_reqwest_error(e)), st));
            }
            None => {
                for line in st.lines.finish() {
                    st.queue.push_back(parse_pull_line(&line));
                }
                st.finished = true;
                if st.queue.is_empty() {
                    return Some((
                        Err(ProviderError::Protocol(
                            "the server closed the connection before the download finished; \
                             start it again to resume"
                                .into(),
                        )),
                        st,
                    ));
                }
            }
        }
    }
}

/// Splits a byte stream into non-empty lines (NDJSON).
#[derive(Debug, Default)]
pub struct LineDecoder {
    buf: Vec<u8>,
}

impl LineDecoder {
    pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line);
            let text = text.trim();
            if !text.is_empty() {
                out.push(text.to_string());
            }
        }
        out
    }

    /// A last line without a trailing newline.
    pub fn finish(&mut self) -> Vec<String> {
        let rest = std::mem::take(&mut self.buf);
        let text = String::from_utf8_lossy(&rest);
        let text = text.trim();
        if text.is_empty() {
            Vec::new()
        } else {
            vec![text.to_string()]
        }
    }
}

/// One line of the `/api/pull` stream.
pub fn parse_pull_line(line: &str) -> Result<PullEvent, ProviderError> {
    let value: Value = serde_json::from_str(line).map_err(|e| {
        ProviderError::Protocol(format!(
            "unexpected download progress line ({e}): {}",
            line.chars().take(120).collect::<String>()
        ))
    })?;
    if let Some(error) = value.get("error") {
        let message = error
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string());
        return Err(ProviderError::Http {
            status: 500,
            message,
        });
    }
    let status = value
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    if status == "success" {
        return Ok(PullEvent::Success);
    }
    Ok(PullEvent::Progress {
        status,
        digest: value
            .get("digest")
            .and_then(Value::as_str)
            .map(str::to_string),
        completed: value.get("completed").and_then(Value::as_u64).unwrap_or(0),
        total: value.get("total").and_then(Value::as_u64).unwrap_or(0),
    })
}

fn parse_installed(tags: &Value) -> Vec<InstalledModel> {
    let mut models: Vec<InstalledModel> = tags
        .get("models")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|m| {
                    let name = m
                        .get("name")
                        .or_else(|| m.get("model"))
                        .and_then(Value::as_str)?;
                    let detail = |key: &str| {
                        m.pointer(&format!("/details/{key}"))
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string()
                    };
                    Some(InstalledModel {
                        name: name.to_string(),
                        size_bytes: m.get("size").and_then(Value::as_u64).unwrap_or(0),
                        parameter_size: detail("parameter_size"),
                        quantization: detail("quantization_level"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    models.sort_by(|a, b| a.name.cmp(&b.name));
    models
}

fn parse_loaded(ps: &Value) -> Vec<LoadedModel> {
    ps.get("models")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|m| {
                    let name = m
                        .get("name")
                        .or_else(|| m.get("model"))
                        .and_then(Value::as_str)?
                        .to_string();
                    let size_bytes = m.get("size").and_then(Value::as_u64).unwrap_or(0);
                    Some(LoadedModel {
                        name,
                        size_bytes,
                        // Older servers do not say: assume it all sits in video memory.
                        vram_bytes: m
                            .get("size_vram")
                            .and_then(Value::as_u64)
                            .unwrap_or(size_bytes),
                        context_tokens: m
                            .get("context_length")
                            .and_then(Value::as_u64)
                            .map(|n| n as usize),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Accepts what people paste: surrounding spaces, or a whole `ollama pull X` /
/// `ollama run X` command. Returns `None` for something that cannot be a name.
pub fn normalize_model_name(input: &str) -> Option<String> {
    let mut text = input.trim();
    for prefix in ["ollama pull ", "ollama run "] {
        if let Some(rest) = text.strip_prefix(prefix) {
            text = rest.trim();
        }
    }
    let valid = !text.is_empty()
        && !text.contains(char::is_whitespace)
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/' | '@'));
    valid.then(|| text.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_lines_are_parsed() {
        assert_eq!(
            parse_pull_line(r#"{"status":"pulling manifest"}"#).expect("ok"),
            PullEvent::Progress {
                status: "pulling manifest".into(),
                digest: None,
                completed: 0,
                total: 0
            }
        );
        assert_eq!(
            parse_pull_line(
                r#"{"status":"pulling 3f1a0c","digest":"sha256:3f1a0c","total":18000000000,"completed":4500000000}"#
            )
            .expect("ok"),
            PullEvent::Progress {
                status: "pulling 3f1a0c".into(),
                digest: Some("sha256:3f1a0c".into()),
                completed: 4_500_000_000,
                total: 18_000_000_000
            }
        );
        assert_eq!(
            parse_pull_line(r#"{"status":"success"}"#).expect("ok"),
            PullEvent::Success
        );
    }

    #[test]
    fn errors_and_garbage_are_reported() {
        let err = parse_pull_line(r#"{"error":"pull model manifest: file does not exist"}"#)
            .expect_err("an error line");
        assert!(err.to_string().contains("file does not exist"), "{err}");
        assert!(matches!(
            parse_pull_line("<html>"),
            Err(ProviderError::Protocol(_))
        ));
    }

    #[test]
    fn lines_are_reassembled_across_chunks() {
        let mut d = LineDecoder::default();
        assert!(d.push(b"{\"status\":\"pul").is_empty());
        assert_eq!(
            d.push(b"ling\"}\r\n\n{\"status\":\"succ"),
            ["{\"status\":\"pulling\"}"]
        );
        assert_eq!(d.push(b"ess\"}"), Vec::<String>::new());
        assert_eq!(d.finish(), ["{\"status\":\"success\"}"]);
        // A multi-byte character split between chunks survives.
        let text = "{\"status\":\"завантаження\"}\n".as_bytes();
        let mut d = LineDecoder::default();
        let mut lines = d.push(&text[..20]);
        lines.extend(d.push(&text[20..]));
        assert_eq!(lines, ["{\"status\":\"завантаження\"}"]);
    }

    #[test]
    fn installed_models_are_read_and_sorted() {
        let tags = json!({"models":[
            {"name":"qwen3-coder:30b","size":18_000_000_000u64,
             "details":{"parameter_size":"30.5B","quantization_level":"Q4_K_M"}},
            {"name":"llama3.1:8b","size":4_900_000_000u64,"details":{}},
        ]});
        let models = parse_installed(&tags);
        assert_eq!(models[0].name, "llama3.1:8b");
        assert_eq!(models[0].parameter_size, "");
        assert_eq!(
            models[1],
            InstalledModel {
                name: "qwen3-coder:30b".into(),
                size_bytes: 18_000_000_000,
                parameter_size: "30.5B".into(),
                quantization: "Q4_K_M".into()
            }
        );
        assert!(parse_installed(&json!({})).is_empty());
        let loaded = parse_loaded(&json!({"models":[
            {"name":"a","size":10_000,"size_vram":6_000,"context_length":8192},
            {"name":"b"}]}));
        assert_eq!(loaded[0].name, "a");
        assert_eq!(
            (loaded[0].size_bytes, loaded[0].vram_bytes),
            (10_000, 6_000)
        );
        assert_eq!(loaded[0].ram_bytes(), 4_000, "the rest sits in system RAM");
        assert_eq!(loaded[0].context_tokens, Some(8192));
        assert_eq!(loaded[1].context_tokens, None);
        assert_eq!(loaded[1].ram_bytes(), 0);
    }

    #[test]
    fn pasted_commands_are_cleaned_and_bad_names_refused() {
        assert_eq!(
            normalize_model_name("  qwen2.5-coder:14b "),
            Some("qwen2.5-coder:14b".into())
        );
        assert_eq!(
            normalize_model_name("ollama pull llama3.1:8b"),
            Some("llama3.1:8b".into())
        );
        assert_eq!(
            normalize_model_name("ollama run  gemma3:12b"),
            Some("gemma3:12b".into())
        );
        assert_eq!(
            normalize_model_name("hf.co/user/repo:Q4_K_M"),
            Some("hf.co/user/repo:Q4_K_M".into())
        );
        assert_eq!(normalize_model_name(""), None);
        assert_eq!(normalize_model_name("two words"), None);
        assert_eq!(normalize_model_name("evil;rm -rf"), None);
        assert_eq!(normalize_model_name("a\nb"), None);
    }

    #[test]
    fn the_api_key_is_never_printed() {
        let cfg = crate::config::Config::parse(crate::config::DEFAULT_CONFIG_TOML)
            .expect("valid")
            .providers
            .remove(0);
        let client = OllamaClient::new(&cfg, Some(Secret::new("sk-secret"))).expect("client");
        assert!(!format!("{client:?}").contains("sk-secret"));
    }
}
