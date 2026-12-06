//! The agent loop: send messages and tool schemas, run the tools the model
//! asks for, feed the results back, repeat until the model answers without
//! tool calls (or the iteration cap is hit).

pub mod compact;
mod prompt;
pub mod stats;
mod stream;
pub mod textcall;
pub mod think;
mod tool_run;

pub use prompt::{
    DEFAULT_SYSTEM_PROMPT, PLAIN_SYSTEM_PROMPT, PLAN_PROMPT, PromptSetup, prompt_setup,
};
use stream::{StreamOutput, refuses_tools, request_tokens, stream_once};
use tool_run::{REJECTED, run_tool};

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;

use compact::{compact, prune_tool_results};
use futures::StreamExt;
pub use stats::GenStats;
use tokio_util::sync::CancellationToken;

use crate::config::ModelInfo;
use crate::context::{
    HeuristicEstimator, MESSAGE_OVERHEAD, TokenEstimator, message_tokens, tools_tokens,
};
use crate::project::Instructions;
use crate::providers::{
    ChatRequest, Message, Provider, ProviderError, StreamEvent, ToolCall, Usage,
};
use crate::tools::{ApprovalRequest, Step, ToolContext, ToolOutput};

/// How a turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnOutcome {
    Completed,
    Cancelled,
    /// The model kept calling tools; the loop stopped after this many round-trips.
    IterationLimit(u32),
    Failed(ProviderError),
}

/// Everything the UI needs to follow a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    /// A fragment of the assistant message being streamed.
    Delta(String),
    /// A fragment of the model's reasoning while it streams (display only).
    Thinking(String),
    /// The complete reasoning of the reply that follows, sent once just before
    /// its message. It is shown, never added to the history.
    Reasoning(String),
    Usage(Usage),
    /// A finished message that must be appended to the conversation history:
    /// assistant messages (possibly with tool calls) and tool results.
    /// On cancellation or error this carries the partial text received so far.
    Message(Message),
    /// Older messages were replaced by a summary to free context.
    Compacted {
        summary: String,
        /// How many messages from the start of the turn's history are now covered.
        covered: usize,
        before_tokens: usize,
        after_tokens: usize,
    },
    /// Something the user should know (compaction failed, outputs dropped, ...).
    Notice(String),
    /// The server refused the `tools` field for this model (its id), so the
    /// turn continued with tools described in the prompt instead. The caller
    /// should remember this for the model.
    NativeToolsUnsupported(String),
    /// How fast the reply that was just emitted was generated.
    Stats(GenStats),
    /// Always the last event of a turn.
    Done(TurnOutcome),
}

/// The user's answer to an approval request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Approve,
    Reject,
}

/// Asks the user whether a change or command may go ahead.
#[async_trait]
pub trait Approver: Send + Sync {
    async fn approve(&self, request: &ApprovalRequest) -> Decision;
}

pub struct TurnParams {
    pub provider: Arc<dyn Provider>,
    pub model: ModelInfo,
    pub system_prompt: String,
    /// Conversation so far, including the new user message, without the system prompt.
    pub history: Vec<Message>,
    /// Sandboxed tools; `None` means plain chat.
    pub tools: Option<Arc<ToolContext>>,
    /// Cap on model round-trips per user message.
    pub max_iterations: u32,
    /// Asked before any file is changed or command is run.
    pub approver: Arc<dyn Approver>,
    /// Summary of the part of the chat that is no longer in `history`.
    pub summary: Option<String>,
    /// Compact the history when it passes this share of the context window
    /// (`None` = never; a full window then fails with an error).
    pub auto_compact: Option<f32>,
    /// The project's `AGENTS.md`, added to the system prompt.
    pub instructions: Option<Instructions>,
}

/// Runs one user turn, reporting progress through `emit`.
pub async fn run_turn(params: TurnParams, cancel: CancellationToken, emit: impl Fn(AgentEvent)) {
    let outcome = run_loop(params, &cancel, &emit).await;
    emit(AgentEvent::Done(outcome));
}

async fn run_loop(
    params: TurnParams,
    cancel: &CancellationToken,
    emit: &impl Fn(AgentEvent),
) -> TurnOutcome {
    let TurnParams {
        provider,
        mut model,
        system_prompt,
        mut history,
        tools,
        max_iterations,
        approver,
        mut summary,
        auto_compact,
        instructions,
    } = params;

    let est = HeuristicEstimator;
    let tool_names: Vec<String> =
        prompt_setup(&system_prompt, tools.as_deref(), &model, None, None)
            .specs
            .iter()
            .map(|s| s.name.clone())
            .collect();
    // Server-reported size of the last request: (history length then, tokens).
    let mut known: Option<(usize, usize)> = None;
    let mut next_call_id = 0usize;

    let mut remaining = max_iterations.max(1);
    let mut downgraded = false;
    // How often each exact call has failed in this turn.
    let mut failures: HashMap<(String, String), usize> = HashMap::new();
    while remaining > 0 {
        remaining -= 1;
        let mut setup = prompt_setup(
            &system_prompt,
            tools.as_deref(),
            &model,
            summary.as_deref(),
            instructions.as_ref(),
        );

        if let Some(threshold) = auto_compact {
            let limit = model.context_tokens.max(1) as f32;
            if request_tokens(&est, &setup, &history, known) as f32 >= threshold * limit {
                match compact(
                    &*provider,
                    &model,
                    summary.as_deref(),
                    &history,
                    &est,
                    setup.tokens(&est),
                    cancel,
                )
                .await
                {
                    Ok(Some(outcome)) => {
                        history.drain(..outcome.covered);
                        summary = Some(outcome.summary.clone());
                        known = None;
                        emit(AgentEvent::Compacted {
                            summary: outcome.summary,
                            covered: outcome.covered,
                            before_tokens: outcome.before_tokens,
                            after_tokens: outcome.after_tokens,
                        });
                        setup = prompt_setup(
                            &system_prompt,
                            tools.as_deref(),
                            &model,
                            summary.as_deref(),
                            instructions.as_ref(),
                        );
                    }
                    Ok(None) => {}
                    Err(ProviderError::Cancelled) => return TurnOutcome::Cancelled,
                    Err(e) => emit(AgentEvent::Notice(format!(
                        "Could not summarize the conversation to free context: {e}"
                    ))),
                }
                // Still too full (for example one long turn of big tool outputs):
                // leave old tool outputs out of this request.
                if request_tokens(&est, &setup, &history, known) as f32 >= threshold * limit
                    && prune_tool_results(&mut history, 2) > 0
                {
                    known = None;
                    emit(AgentEvent::Notice(
                        "Old tool outputs were left out of the model's context to make room."
                            .into(),
                    ));
                }
            }
        }

        let mut messages = Vec::with_capacity(history.len() + 1);
        messages.push(Message::system(setup.system.clone()));
        if setup.mode.is_some_and(|m| m.text_only) {
            messages.extend(textcall::flatten_for_text_mode(&history));
        } else {
            messages.extend(history.iter().cloned());
        }
        let request = ChatRequest {
            model: model.id.clone(),
            messages,
            tools: if setup.sends_tools_field() {
                setup.specs.clone()
            } else {
                Vec::new()
            },
        };

        let mut out = StreamOutput::default();
        if let Err(outcome) = stream_once(&*provider, request, cancel, emit, &mut out).await {
            // Some models (gemma3, ...) are refused the `tools` field outright.
            // Describe the tools in the prompt instead and repeat the request.
            if !downgraded
                && out.text.is_empty()
                && setup.sends_tools_field()
                && let TurnOutcome::Failed(e) = &outcome
                && refuses_tools(e)
            {
                downgraded = true;
                model.supports_native_tools = false;
                model.text_tool_calls = true;
                remaining += 1; // the refused request does not count
                emit(AgentEvent::NativeToolsUnsupported(model.id.clone()));
                emit(AgentEvent::Notice(format!(
                    "{} does not support tool calls natively; tools are now described in the \
                     prompt instead (text mode). This works less reliably than a model with \
                     native tool support.",
                    model.id
                )));
                continue;
            }
            if !out.text.is_empty() {
                emit_message(emit, Message::assistant(out.text));
            }
            return outcome;
        }
        let StreamOutput {
            mut text,
            thinking,
            mut calls,
            usage,
            timing,
        } = out;
        if !thinking.trim().is_empty() {
            emit(AgentEvent::Reasoning(thinking.trim().to_string()));
        }

        // Counted before any clean-up, while the text is as the model wrote it.
        let estimated_tokens = est.count(&text);
        if calls.is_empty() && setup.mode.is_some_and(|m| m.parse_text) {
            let (parsed, rest) =
                textcall::extract_tool_calls(&text, &tool_names, &mut next_call_id);
            if !parsed.is_empty() {
                calls = parsed;
                text = rest;
            }
        }
        // Qwen3-Coder's own XML call format, when the server did not turn it into a call.
        if calls.is_empty() && setup.mode.is_some() {
            let (parsed, rest) =
                textcall::extract_xml_calls(&text, &setup.specs, &mut next_call_id);
            if !parsed.is_empty() {
                calls = parsed;
                text = rest;
            }
        }
        if calls.is_empty() {
            text = textcall::strip_dangling_markers(&text);
        }
        if text.is_empty() && calls.is_empty() {
            return TurnOutcome::Completed;
        }

        let mut assistant = Message::assistant(text);
        assistant.tool_calls = calls.clone();
        emit_message_and_keep(emit, &mut history, assistant);
        if let Some((first_token, generation)) = timing
            && let Some(stats) = GenStats::new(
                first_token,
                generation,
                usage.map(|u| u.completion_tokens),
                estimated_tokens,
            )
        {
            emit(AgentEvent::Stats(stats));
        }
        if let Some(u) = usage.filter(|u| u.prompt_tokens > 0) {
            known = Some((
                history.len(),
                (u.prompt_tokens + u.completion_tokens) as usize,
            ));
        }
        if calls.is_empty() {
            return TurnOutcome::Completed;
        }

        // Tool calls are always answered, even if cancel arrives meanwhile, so
        // the history never holds a call without its result.
        for call in &calls {
            let mut output = run_tool(tools.as_ref(), &*approver, call, cancel).await;
            if output.is_error && output.content != REJECTED {
                let n = failures
                    .entry((call.name.clone(), call.arguments.clone()))
                    .or_insert(0);
                *n += 1;
                if *n >= 2 {
                    // Weak models repeat the same broken call and apologise in a loop.
                    output.content.push_str(
                        "\nThis exact call has already failed. Do not repeat it: change the \
                         arguments as described above, use another tool, or answer the user \
                         with what you know.",
                    );
                }
            }
            emit_message_and_keep(
                emit,
                &mut history,
                Message::tool_result(call.id.clone(), output.content),
            );
        }
        if cancel.is_cancelled() {
            return TurnOutcome::Cancelled;
        }
    }
    TurnOutcome::IterationLimit(max_iterations.max(1))
}

fn emit_message(emit: &impl Fn(AgentEvent), message: Message) {
    emit(AgentEvent::Message(message));
}

fn emit_message_and_keep(emit: &impl Fn(AgentEvent), history: &mut Vec<Message>, message: Message) {
    emit(AgentEvent::Message(message.clone()));
    history.push(message);
}

#[cfg(test)]
mod tests;
