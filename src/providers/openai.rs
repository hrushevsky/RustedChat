//! OpenAI-compatible Chat Completions provider.
//!
//! Covers llama.cpp `llama-server`, Ollama (`/v1`), LM Studio, OpenRouter and
//! OpenAI itself.

use std::collections::{BTreeMap, VecDeque};

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::{BoxStream, StreamExt};
use reqwest::header::{AUTHORIZATION, HeaderValue};
use reqwest::{Client, RequestBuilder};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::http::{
    RetryPolicy, build_client, classify_reqwest_error, classify_status, extract_error_message,
    is_context_exceeded, send_with_retry,
};
use super::sse::SseDecoder;
use super::{ChatRequest, Message, Provider, ProviderError, Role, StreamEvent, ToolCall, Usage};
use crate::config::{ProviderConfig, Secret};

pub struct OpenAiProvider {
    client: Client,
    base_url: String,
    api_key: Option<Secret>,
    retry: RetryPolicy,
}

impl std::fmt::Debug for OpenAiProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiProvider")
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "***"))
            .finish()
    }
}

impl OpenAiProvider {
    pub fn new(config: &ProviderConfig, api_key: Option<Secret>) -> Result<Self, ProviderError> {
        Ok(Self {
            client: build_client(config.request_timeout_secs)?,
            base_url: config.base_url.clone(),
            api_key,
            retry: RetryPolicy::default(),
        })
    }

    pub fn with_retry_policy(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }

    /// GET a JSON document with a short timeout; any failure is `None`.
    async fn probe_json(&self, url: &str) -> Option<Value> {
        let resp = self
            .authorize(self.client.get(url))
            .timeout(std::time::Duration::from_secs(3))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        resp.json().await.ok()
    }

    fn post(&self, url: &str, body: &Value) -> RequestBuilder {
        self.authorize(self.client.post(url)).json(body)
    }

    fn authorize(&self, builder: RequestBuilder) -> RequestBuilder {
        match &self.api_key {
            Some(key) => match HeaderValue::from_str(&format!("Bearer {}", key.expose())) {
                Ok(mut value) => {
                    value.set_sensitive(true);
                    builder.header(AUTHORIZATION, value)
                }
                Err(_) => builder, // invalid header characters: the server will answer 401
            },
            None => builder,
        }
    }
}

/// Joins a configured base URL with an API path. The base URL may be given
/// with or without the `/v1` suffix (`http://127.0.0.1:8080` and
/// `http://127.0.0.1:11434/v1` both work).
pub fn endpoint(base_url: &str, path: &str) -> String {
    let base = base_url.trim_end_matches('/');
    if base.ends_with("/v1") {
        format!("{base}{path}")
    } else {
        format!("{base}/v1{path}")
    }
}

/// The server's root URL: the base URL without a trailing `/v1`
/// (`http://host:11434/v1/` -> `http://host:11434`).
pub fn server_root(base_url: &str) -> String {
    let base = base_url.trim_end_matches('/');
    base.strip_suffix("/v1").unwrap_or(base).to_string()
}

/// Builds the JSON request body.
pub fn build_body(request: &ChatRequest) -> Value {
    let messages: Vec<Value> = request.messages.iter().map(wire_message).collect();
    let mut body = json!({
        "model": request.model,
        "messages": messages,
        "stream": true,
        "stream_options": { "include_usage": true },
    });
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.parameters,
                    }
                })
            })
            .collect();
    }
    body
}

fn wire_message(m: &Message) -> Value {
    match m.role {
        Role::System => json!({ "role": "system", "content": m.content }),
        Role::User => json!({ "role": "user", "content": m.content }),
        Role::Assistant => {
            let mut v = json!({ "role": "assistant", "content": m.content });
            if m.tool_calls.is_empty() {
                return v;
            }
            if m.content.is_empty() {
                v["content"] = Value::Null;
            }
            v["tool_calls"] = m
                .tool_calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": { "name": c.name, "arguments": c.arguments },
                    })
                })
                .collect();
            v
        }
        Role::Tool => json!({
            "role": "tool",
            "tool_call_id": m.tool_call_id.clone().unwrap_or_default(),
            "content": m.content,
        }),
    }
}

#[async_trait]
impl Provider for OpenAiProvider {
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        let url = endpoint(&self.base_url, "/models");
        let cancel = CancellationToken::new();
        let resp = send_with_retry(
            || self.authorize(self.client.get(&url)),
            self.retry,
            &cancel,
        )
        .await?;
        let value: Value = resp
            .json()
            .await
            .map_err(|e| ProviderError::Protocol(format!("invalid /models response: {e}")))?;
        let list = value.get("data").and_then(Value::as_array).ok_or_else(|| {
            ProviderError::Protocol("/models response has no 'data' array".into())
        })?;
        Ok(list
            .iter()
            .filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_owned))
            .collect())
    }

    async fn detect_context(&self, model: &str) -> Option<usize> {
        let root = server_root(&self.base_url);
        // llama.cpp: GET /props -> default_generation_settings.n_ctx
        if let Some(props) = self.probe_json(&format!("{root}/props")).await {
            let n = props
                .pointer("/default_generation_settings/n_ctx")
                .or_else(|| props.get("n_ctx"))
                .and_then(Value::as_u64);
            if let Some(n) = n.filter(|&n| n > 0) {
                return Some(n as usize);
            }
        }
        // Ollama: GET /api/ps lists loaded models with the window they run with.
        let ps = self.probe_json(&format!("{root}/api/ps")).await?;
        ps.get("models")?
            .as_array()?
            .iter()
            .find(|m| {
                [m.get("name"), m.get("model")]
                    .into_iter()
                    .flatten()
                    .any(|v| v.as_str() == Some(model))
            })?
            .get("context_length")?
            .as_u64()
            .filter(|&n| n > 0)
            .map(|n| n as usize)
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let url = endpoint(&self.base_url, "/chat/completions");
        let body = build_body(&request);
        tracing::debug!(%url, model = %request.model, messages = request.messages.len(), "chat request");
        let resp = send_with_retry(|| self.post(&url, &body), self.retry, &cancel).await?;
        let state = StreamState {
            body: resp.bytes_stream().boxed(),
            sse: SseDecoder::new(),
            queue: VecDeque::new(),
            tools: ToolCallAccumulator::default(),
            finished: false,
        };
        Ok(futures::stream::unfold(state, next_event).boxed())
    }
}

// ---------------------------------------------------------------------------
// Streaming
// ---------------------------------------------------------------------------

struct StreamState {
    body: BoxStream<'static, reqwest::Result<Bytes>>,
    sse: SseDecoder,
    queue: VecDeque<Result<StreamEvent, ProviderError>>,
    tools: ToolCallAccumulator,
    finished: bool,
}

async fn next_event(
    mut st: StreamState,
) -> Option<(Result<StreamEvent, ProviderError>, StreamState)> {
    loop {
        if let Some(ev) = st.queue.pop_front() {
            return Some((ev, st));
        }
        if st.finished {
            return None;
        }
        match st.body.next().await {
            Some(Ok(chunk)) => {
                for ev in st.sse.push(&chunk) {
                    st.handle_data(&ev.data);
                }
            }
            Some(Err(e)) => {
                st.finished = true;
                return Some((Err(classify_reqwest_error(e)), st));
            }
            None => {
                for ev in st.sse.finish() {
                    st.handle_data(&ev.data);
                }
                st.finish();
            }
        }
    }
}

impl StreamState {
    fn handle_data(&mut self, data: &str) {
        if self.finished {
            return;
        }
        let data = data.trim();
        if data == "[DONE]" {
            self.finish();
            return;
        }
        let chunk: ChatChunk = match serde_json::from_str(data) {
            Ok(c) => c,
            Err(e) => {
                self.queue.push_back(Err(ProviderError::Protocol(format!(
                    "cannot parse stream chunk ({e}): {}",
                    data.chars().take(200).collect::<String>()
                ))));
                self.finished = true;
                return;
            }
        };
        if let Some(err) = chunk.error {
            let raw = err.to_string();
            let message = extract_error_message(&json!({ "error": err }).to_string());
            let error = if is_context_exceeded(&raw) {
                ProviderError::ContextExceeded(message)
            } else {
                classify_status(500, message, &raw)
            };
            self.queue.push_back(Err(error));
            self.finished = true;
            return;
        }
        if let Some(usage) = chunk.usage {
            self.queue.push_back(Ok(StreamEvent::Usage(Usage {
                prompt_tokens: usage.prompt_tokens,
                completion_tokens: usage.completion_tokens,
            })));
        }
        for choice in chunk.choices {
            let Some(delta) = choice.delta else { continue };
            // llama.cpp and DeepSeek say `reasoning_content`, newer Ollama `reasoning`.
            if let Some(thought) = delta
                .reasoning_content
                .or(delta.reasoning)
                .filter(|t| !t.is_empty())
            {
                self.queue.push_back(Ok(StreamEvent::Thinking(thought)));
            }
            if let Some(text) = delta.content.filter(|t| !t.is_empty()) {
                self.queue.push_back(Ok(StreamEvent::Text(text)));
            }
            for (pos, call) in delta.tool_calls.unwrap_or_default().into_iter().enumerate() {
                self.tools.push(pos, call);
            }
        }
    }

    /// Emits accumulated tool calls and ends the stream.
    fn finish(&mut self) {
        if self.finished {
            return;
        }
        let calls = self.tools.take();
        if !calls.is_empty() {
            self.queue.push_back(Ok(StreamEvent::ToolCalls(calls)));
        }
        self.finished = true;
    }
}

#[derive(Debug, Default, Deserialize)]
struct ChatChunk {
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<WireUsage>,
    error: Option<Value>,
}

#[derive(Debug, Default, Deserialize)]
struct Choice {
    delta: Option<Delta>,
}

#[derive(Debug, Default, Deserialize)]
struct Delta {
    content: Option<String>,
    reasoning_content: Option<String>,
    reasoning: Option<String>,
    tool_calls: Option<Vec<WireToolCallDelta>>,
}

#[derive(Debug, Default, Deserialize)]
struct WireToolCallDelta {
    index: Option<usize>,
    id: Option<String>,
    function: Option<WireFunctionDelta>,
}

#[derive(Debug, Default, Deserialize)]
struct WireFunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u32,
    #[serde(default)]
    completion_tokens: u32,
}

#[derive(Debug, Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

/// Reassembles tool calls that are streamed in fragments, keyed by `index`.
#[derive(Debug, Default)]
struct ToolCallAccumulator {
    calls: BTreeMap<usize, PartialCall>,
}

impl ToolCallAccumulator {
    fn push(&mut self, position: usize, delta: WireToolCallDelta) {
        let entry = self
            .calls
            .entry(delta.index.unwrap_or(position))
            .or_default();
        if let Some(id) = delta.id.filter(|id| !id.is_empty()) {
            entry.id = id;
        }
        if let Some(f) = delta.function {
            if let Some(name) = f.name.filter(|n| !n.is_empty()) {
                entry.name = name;
            }
            if let Some(args) = f.arguments {
                entry.arguments.push_str(&args);
            }
        }
    }

    fn take(&mut self) -> Vec<ToolCall> {
        std::mem::take(&mut self.calls)
            .into_iter()
            .filter(|(_, c)| !c.name.is_empty())
            .map(|(index, c)| ToolCall {
                id: if c.id.is_empty() {
                    format!("call_{index}")
                } else {
                    c.id
                },
                name: c.name,
                arguments: if c.arguments.trim().is_empty() {
                    "{}".into()
                } else {
                    c.arguments
                },
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::ToolSpec;

    #[test]
    fn endpoint_accepts_base_urls_with_and_without_v1() {
        assert_eq!(
            endpoint("http://127.0.0.1:8080", "/chat/completions"),
            "http://127.0.0.1:8080/v1/chat/completions"
        );
        assert_eq!(
            endpoint("http://127.0.0.1:11434/v1/", "/models"),
            "http://127.0.0.1:11434/v1/models"
        );
        assert_eq!(
            endpoint("https://openrouter.ai/api/v1", "/models"),
            "https://openrouter.ai/api/v1/models"
        );
    }

    #[test]
    fn server_root_drops_the_v1_suffix() {
        assert_eq!(server_root("http://h:11434/v1"), "http://h:11434");
        assert_eq!(server_root("http://h:11434/v1/"), "http://h:11434");
        assert_eq!(server_root("http://h:8080"), "http://h:8080");
        assert_eq!(
            server_root("https://openrouter.ai/api/v1"),
            "https://openrouter.ai/api"
        );
    }

    #[test]
    fn body_contains_tools_only_when_given() {
        let mut req = ChatRequest {
            model: "m".into(),
            messages: vec![Message::system("s"), Message::user("hi")],
            tools: vec![],
        };
        let body = build_body(&req);
        assert_eq!(body["stream"], true);
        assert!(body.get("tools").is_none());
        assert_eq!(body["messages"][1]["role"], "user");

        req.tools.push(ToolSpec {
            name: "read_file".into(),
            description: "d".into(),
            parameters: json!({"type": "object"}),
        });
        let body = build_body(&req);
        assert_eq!(body["tools"][0]["type"], "function");
        assert_eq!(body["tools"][0]["function"]["name"], "read_file");
    }

    #[test]
    fn serializes_tool_round_trip_messages() {
        let mut assistant = Message::assistant("");
        assistant.tool_calls.push(ToolCall {
            id: "c1".into(),
            name: "list_dir".into(),
            arguments: "{\"path\":\".\"}".into(),
        });
        let v = wire_message(&assistant);
        assert!(v["content"].is_null());
        assert_eq!(v["tool_calls"][0]["function"]["name"], "list_dir");
        let t = wire_message(&Message::tool_result("c1", "ok"));
        assert_eq!(t["role"], "tool");
        assert_eq!(t["tool_call_id"], "c1");
    }

    fn state() -> StreamState {
        StreamState {
            body: futures::stream::empty().boxed(),
            sse: SseDecoder::new(),
            queue: VecDeque::new(),
            tools: ToolCallAccumulator::default(),
            finished: false,
        }
    }

    fn drain(st: &mut StreamState) -> Vec<Result<StreamEvent, ProviderError>> {
        st.queue.drain(..).collect()
    }

    #[test]
    fn parses_text_deltas_and_usage() {
        let mut st = state();
        st.handle_data(r#"{"choices":[{"delta":{"role":"assistant","content":""}}]}"#);
        st.handle_data(r#"{"choices":[{"delta":{"content":"Hel"}}]}"#);
        st.handle_data(r#"{"choices":[{"delta":{"content":"lo"},"finish_reason":"stop"}]}"#);
        st.handle_data(r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":3}}"#);
        st.handle_data("[DONE]");
        let events = drain(&mut st);
        assert_eq!(
            events,
            vec![
                Ok(StreamEvent::Text("Hel".into())),
                Ok(StreamEvent::Text("lo".into())),
                Ok(StreamEvent::Usage(Usage {
                    prompt_tokens: 12,
                    completion_tokens: 3
                })),
            ]
        );
        assert!(st.finished);
    }

    #[test]
    fn reasoning_fields_become_thinking_events_before_the_answer() {
        let mut st = state();
        st.handle_data(r#"{"choices":[{"delta":{"reasoning_content":"Let me think. "}}]}"#);
        st.handle_data(r#"{"choices":[{"delta":{"reasoning":"Two plus two."}}]}"#);
        st.handle_data(r#"{"choices":[{"delta":{"content":"4"},"finish_reason":"stop"}]}"#);
        let events = drain(&mut st);
        assert_eq!(
            events,
            vec![
                Ok(StreamEvent::Thinking("Let me think. ".into())),
                Ok(StreamEvent::Thinking("Two plus two.".into())),
                Ok(StreamEvent::Text("4".into())),
            ]
        );
    }

    #[test]
    fn reassembles_fragmented_tool_calls() {
        let mut st = state();
        st.handle_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"abc","function":{"name":"read_file","arguments":""}}]}}]}"#,
        );
        st.handle_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}"#,
        );
        st.handle_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.rs\"}"}}]}}]}"#,
        );
        st.handle_data(
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"name":"list_dir"}}]}}]}"#,
        );
        st.handle_data("[DONE]");
        let events = drain(&mut st);
        assert_eq!(
            events,
            vec![Ok(StreamEvent::ToolCalls(vec![
                ToolCall {
                    id: "abc".into(),
                    name: "read_file".into(),
                    arguments: "{\"path\":\"a.rs\"}".into()
                },
                ToolCall {
                    id: "call_1".into(), // generated: the server sent no id
                    name: "list_dir".into(),
                    arguments: "{}".into()
                },
            ]))]
        );
    }

    #[test]
    fn in_stream_errors_become_provider_errors() {
        let mut st = state();
        st.handle_data(r#"{"error":{"message":"the request exceeds the available context size"}}"#);
        let events = drain(&mut st);
        assert!(matches!(events[0], Err(ProviderError::ContextExceeded(_))));

        let mut st = state();
        st.handle_data("not json");
        assert!(matches!(drain(&mut st)[0], Err(ProviderError::Protocol(_))));
    }

    #[test]
    fn debug_output_never_contains_the_api_key() {
        let cfg = crate::config::Config::parse(crate::config::DEFAULT_CONFIG_TOML)
            .expect("valid")
            .providers
            .remove(0);
        let p = OpenAiProvider::new(&cfg, Some(Secret::new("sk-top-secret"))).expect("client");
        assert!(!format!("{p:?}").contains("sk-top-secret"));
    }
}
