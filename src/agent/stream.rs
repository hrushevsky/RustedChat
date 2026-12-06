//! One streamed model request, and how its failures are read.

use super::*;

/// What one streaming request produced.
#[derive(Default)]
pub(super) struct StreamOutput {
    pub(super) text: String,
    /// The model's reasoning (separate from `text`, never sent back).
    pub(super) thinking: String,
    pub(super) calls: Vec<ToolCall>,
    pub(super) usage: Option<Usage>,
    /// (request start -> first token, first token -> end); `None` if nothing came.
    pub(super) timing: Option<(Duration, Duration)>,
}

/// One streaming request. Fills `out`; `Err` carries how the turn ended.
pub(super) async fn stream_once(
    provider: &dyn Provider,
    request: ChatRequest,
    cancel: &CancellationToken,
    emit: &impl Fn(AgentEvent),
    out: &mut StreamOutput,
) -> Result<(), TurnOutcome> {
    let started = Instant::now();
    let mut first: Option<Instant> = None;
    let mut stream = match provider.chat_stream(request, cancel.clone()).await {
        Ok(s) => s,
        Err(ProviderError::Cancelled) => return Err(TurnOutcome::Cancelled),
        Err(e) => return Err(TurnOutcome::Failed(e)),
    };
    let mut splitter = think::ThinkSplitter::default();
    let route = |pieces: Vec<think::Piece>, out: &mut StreamOutput| {
        for piece in pieces {
            match piece {
                think::Piece::Text(t) => {
                    out.text.push_str(&t);
                    emit(AgentEvent::Delta(t));
                }
                think::Piece::Thinking(t) => {
                    out.thinking.push_str(&t);
                    emit(AgentEvent::Thinking(t));
                }
            }
        }
    };
    loop {
        let item = tokio::select! {
            _ = cancel.cancelled() => return Err(TurnOutcome::Cancelled),
            item = stream.next() => item,
        };
        match item {
            None => {
                route(splitter.finish(), out);
                // Some templates open the thinking in the prompt, so the reply
                // has a closing tag only: what comes before it is thinking.
                if out.thinking.is_empty()
                    && let Some((thinking, answer)) = think::split_stray_close(&out.text)
                {
                    out.thinking = thinking;
                    out.text = answer;
                }
                if let Some(first) = first {
                    out.timing = Some((first.duration_since(started), first.elapsed()));
                }
                return Ok(());
            }
            Some(Err(ProviderError::Cancelled)) => return Err(TurnOutcome::Cancelled),
            Some(Err(e)) => return Err(TurnOutcome::Failed(e)),
            Some(Ok(StreamEvent::Text(delta))) => {
                first.get_or_insert_with(Instant::now);
                route(splitter.push(&delta), out);
            }
            Some(Ok(StreamEvent::Thinking(delta))) => {
                first.get_or_insert_with(Instant::now);
                route(vec![think::Piece::Thinking(delta)], out);
            }
            Some(Ok(StreamEvent::Usage(u))) => {
                out.usage = Some(u);
                emit(AgentEvent::Usage(u));
            }
            Some(Ok(StreamEvent::ToolCalls(c))) => {
                first.get_or_insert_with(Instant::now);
                out.calls.extend(c);
            }
        }
    }
}

/// The server rejected the request because the model cannot take tools
/// (Ollama: `registry.ollama.ai/library/gemma3:12b does not support tools`).
pub(super) fn refuses_tools(error: &ProviderError) -> bool {
    match error {
        ProviderError::Http {
            status: 400 | 422,
            message,
        } => {
            let m = message.to_lowercase();
            m.contains("does not support tools") || m.contains("tools are not supported")
        }
        _ => false,
    }
}

/// Size of the next request: the server's last count plus what was added since,
/// or a full estimate when no count is known.
pub(super) fn request_tokens(
    est: &dyn TokenEstimator,
    setup: &PromptSetup,
    history: &[Message],
    known: Option<(usize, usize)>,
) -> usize {
    let sum = |ms: &[Message]| -> usize { ms.iter().map(|m| message_tokens(est, m)).sum() };
    match known {
        Some((len, tokens)) if len <= history.len() => tokens + sum(&history[len..]),
        _ => setup.tokens(est) + sum(history),
    }
}
