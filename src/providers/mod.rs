//! LLM backends behind a single async, streaming [`Provider`] trait.
//!
//! Adding a backend means adding one file in this directory that implements
//! [`Provider`] and one arm in [`build`].

pub mod http;
pub mod ollama;
pub mod openai;
pub mod sse;

use std::sync::Arc;

use async_trait::async_trait;
use futures::stream::BoxStream;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio_util::sync::CancellationToken;

use crate::config::{ProviderConfig, ProviderKind};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// A tool invocation requested by the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Raw JSON text of the arguments, exactly as streamed by the model.
    pub arguments: String,
}

/// A provider-independent chat message. The same history can be replayed
/// against any backend, which is what makes mid-conversation switching work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Set on `Role::Tool` messages: the id of the call this result answers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
}

impl Message {
    fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }

    pub fn system(content: impl Into<String>) -> Self {
        Self::new(Role::System, content)
    }

    pub fn user(content: impl Into<String>) -> Self {
        Self::new(Role::User, content)
    }

    pub fn assistant(content: impl Into<String>) -> Self {
        Self::new(Role::Assistant, content)
    }

    pub fn tool_result(call_id: impl Into<String>, content: impl Into<String>) -> Self {
        let mut m = Self::new(Role::Tool, content);
        m.tool_call_id = Some(call_id.into());
        m
    }
}

/// JSON-schema description of a tool offered to the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub parameters: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    /// Empty = do not send a `tools` field.
    pub tools: Vec<ToolSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub prompt_tokens: u32,
    pub completion_tokens: u32,
}

/// Incremental output of a streaming completion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    /// A fragment of assistant text.
    Text(String),
    /// A fragment of the model's reasoning, when the server delivers it apart
    /// from the answer (`reasoning_content` / `reasoning`).
    Thinking(String),
    /// Complete tool calls, emitted once when the stream ends.
    ToolCalls(Vec<ToolCall>),
    /// Token accounting reported by the server (if it reports any).
    Usage(Usage),
}

#[derive(Debug, Clone, Error, PartialEq, Eq)]
pub enum ProviderError {
    #[error("network error: {0}")]
    Network(String),
    #[error("request timed out: {0}")]
    Timeout(String),
    #[error("authentication failed (HTTP {status}): {message}")]
    Auth { status: u16, message: String },
    #[error("rate limited or overloaded (HTTP {status}): {message}")]
    Overloaded { status: u16, message: String },
    #[error("context window exceeded: {0}")]
    ContextExceeded(String),
    #[error("server error (HTTP {status}): {message}")]
    Http { status: u16, message: String },
    #[error("unexpected response from server: {0}")]
    Protocol(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("cancelled")]
    Cancelled,
}

impl ProviderError {
    /// Transient failures worth retrying with backoff.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Timeout(_) | Self::Overloaded { .. } => true,
            Self::Http { status, .. } => matches!(status, 500 | 502 | 503 | 504),
            _ => false,
        }
    }
}

/// A chat backend.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Models the server reports (`GET /models`).
    async fn list_models(&self) -> Result<Vec<String>, ProviderError>;

    /// The context window the server really uses for `model`, if it can tell
    /// (llama.cpp reports `n_ctx`, Ollama reports it for loaded models).
    /// Never an error: unknown simply means `None`.
    async fn detect_context(&self, _model: &str) -> Option<usize> {
        None
    }

    /// Starts a streaming completion. Retries of transient failures happen
    /// before the stream is returned; `cancel` aborts the retry waits.
    async fn chat_stream(
        &self,
        request: ChatRequest,
        cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError>;
}

/// Creates the provider described by `config`.
pub fn build(config: &ProviderConfig) -> Result<Arc<dyn Provider>, ProviderError> {
    let key = config.api_key().map_err(ProviderError::Config)?;
    match config.kind {
        ProviderKind::OpenAi => Ok(Arc::new(openai::OpenAiProvider::new(config, key)?)),
        ProviderKind::Anthropic => Err(ProviderError::Config(
            "the Anthropic provider is not implemented yet (planned for milestone M4)".into(),
        )),
    }
}
