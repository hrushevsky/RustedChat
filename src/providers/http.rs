//! HTTP plumbing shared by all providers: client construction, retries with
//! exponential backoff and mapping of failures to [`ProviderError`].

use std::error::Error as _;
use std::time::Duration;

use reqwest::{Client, RequestBuilder, Response};
use tokio_util::sync::CancellationToken;

use super::ProviderError;

#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    pub max_retries: u32,
    pub base_delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_retries: 3,
            base_delay: Duration::from_millis(500),
        }
    }
}

impl RetryPolicy {
    /// Delay before retry number `attempt` (0-based): base * 2^attempt, capped at 8 s.
    pub fn delay(&self, attempt: u32) -> Duration {
        let factor = 1u32 << attempt.min(8);
        (self.base_delay * factor).min(Duration::from_secs(8))
    }
}

/// Builds a client. There is deliberately no total timeout (responses stream
/// for a long time); `read_timeout` bounds the silence between two chunks,
/// which also covers slow prompt processing on local models.
pub fn build_client(read_timeout_secs: u64) -> Result<Client, ProviderError> {
    Client::builder()
        .user_agent(concat!("RustedChat/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(Duration::from_secs(read_timeout_secs.max(1)))
        .build()
        .map_err(|e| ProviderError::Config(format!("cannot create HTTP client: {e}")))
}

/// Sends the request built by `make`, retrying transient failures (timeouts,
/// 429/5xx) with exponential backoff. Honors `Retry-After` and `cancel`.
pub async fn send_with_retry(
    make: impl Fn() -> RequestBuilder,
    policy: RetryPolicy,
    cancel: &CancellationToken,
) -> Result<Response, ProviderError> {
    let mut attempt = 0u32;
    loop {
        let sent = tokio::select! {
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            r = make().send() => r,
        };
        let (err, retry_after) = match sent {
            Ok(resp) if resp.status().is_success() => return Ok(resp),
            Ok(resp) => error_from_response(resp).await,
            Err(e) => (classify_reqwest_error(e), None),
        };
        if !err.is_retryable() || attempt >= policy.max_retries {
            return Err(err);
        }
        let delay = retry_after
            .unwrap_or_else(|| policy.delay(attempt))
            .min(Duration::from_secs(30));
        tracing::warn!(attempt = attempt + 1, ?delay, error = %err, "transient error, retrying");
        tokio::select! {
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            _ = tokio::time::sleep(delay) => {}
        }
        attempt += 1;
    }
}

async fn error_from_response(resp: Response) -> (ProviderError, Option<Duration>) {
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let body = resp.text().await.unwrap_or_default();
    let message = extract_error_message(&body);
    (classify_status(status, message, &body), retry_after)
}

pub fn classify_status(status: u16, message: String, body: &str) -> ProviderError {
    if matches!(status, 400 | 413 | 422) && is_context_exceeded(body) {
        return ProviderError::ContextExceeded(message);
    }
    match status {
        401 | 403 => ProviderError::Auth { status, message },
        408 | 429 | 529 => ProviderError::Overloaded { status, message },
        _ => ProviderError::Http { status, message },
    }
}

/// Recognizes "prompt does not fit" errors from llama.cpp, Ollama, OpenAI,
/// Anthropic and OpenRouter.
pub fn is_context_exceeded(text: &str) -> bool {
    let t = text.to_lowercase();
    [
        "context_length_exceeded",
        "exceed_context_size",
        "exceeds the available context size",
        "maximum context length",
        "context length",
        "context window",
        "prompt is too long",
        "prompt too long",
        "input is too long",
        "too many tokens",
    ]
    .iter()
    .any(|needle| t.contains(needle))
}

/// Pulls a human-readable message out of the usual JSON error shapes.
pub fn extract_error_message(body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        let found = v
            .pointer("/error/message")
            .or_else(|| v.get("error"))
            .or_else(|| v.get("message"))
            .and_then(|m| m.as_str());
        if let Some(m) = found {
            return m.to_string();
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return "(empty response body)".into();
    }
    let mut short: String = trimmed.chars().take(500).collect();
    if trimmed.chars().count() > 500 {
        short.push('…');
    }
    short
}

pub fn classify_reqwest_error(e: reqwest::Error) -> ProviderError {
    let is_timeout = e.is_timeout();
    let is_connect = e.is_connect();
    let e = e.without_url();
    let mut detail = e.to_string();
    let mut source = e.source();
    while let Some(s) = source {
        detail.push_str(": ");
        detail.push_str(&s.to_string());
        source = s.source();
    }
    if is_timeout {
        ProviderError::Timeout(detail)
    } else if is_connect {
        ProviderError::Network(format!("cannot connect ({detail}). Is the server running?"))
    } else {
        ProviderError::Network(detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_is_capped() {
        let p = RetryPolicy::default();
        assert_eq!(p.delay(0), Duration::from_millis(500));
        assert_eq!(p.delay(1), Duration::from_millis(1000));
        assert_eq!(p.delay(2), Duration::from_millis(2000));
        assert_eq!(p.delay(20), Duration::from_secs(8));
    }

    #[test]
    fn detects_context_errors_from_common_servers() {
        // llama.cpp
        assert!(is_context_exceeded(
            r#"{"error":{"code":400,"message":"the request exceeds the available context size, try increasing it","type":"exceed_context_size_error"}}"#
        ));
        // OpenAI
        assert!(is_context_exceeded(
            "This model's maximum context length is 8192 tokens. However, you requested 9000"
        ));
        // Anthropic
        assert!(is_context_exceeded(
            "prompt is too long: 210000 tokens > 200000 maximum"
        ));
        assert!(!is_context_exceeded("invalid api key"));
    }

    #[test]
    fn classifies_status_codes() {
        let ctx = r#"{"error":{"message":"maximum context length is 10"}}"#;
        assert!(matches!(
            classify_status(400, extract_error_message(ctx), ctx),
            ProviderError::ContextExceeded(_)
        ));
        assert!(matches!(
            classify_status(401, "bad key".into(), ""),
            ProviderError::Auth { .. }
        ));
        assert!(classify_status(429, "slow down".into(), "").is_retryable());
        assert!(classify_status(503, "loading".into(), "").is_retryable());
        assert!(!classify_status(404, "nope".into(), "").is_retryable());
    }

    #[test]
    fn extracts_error_messages() {
        assert_eq!(
            extract_error_message(r#"{"error":{"message":"boom"}}"#),
            "boom"
        );
        assert_eq!(extract_error_message(r#"{"error":"plain"}"#), "plain");
        assert_eq!(extract_error_message("  not json  "), "not json");
        assert_eq!(extract_error_message(""), "(empty response body)");
        let long = "я".repeat(600);
        assert_eq!(extract_error_message(&long).chars().count(), 501);
    }
}
