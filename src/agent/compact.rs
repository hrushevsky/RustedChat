//! Context compaction: when the conversation nears the model's context
//! window, older turns are replaced by a summary written by the same model.
//!
//! The summary goes into the system prompt; the chat shown to the user is
//! never changed, only what is sent to the model. Cuts happen at user-message
//! boundaries so tool calls always stay together with their results.

use std::sync::LazyLock;

use futures::StreamExt;
use regex::Regex;
use tokio_util::sync::CancellationToken;

use crate::config::ModelInfo;
use crate::context::{TokenEstimator, message_tokens};
use crate::providers::{ChatRequest, Message, Provider, ProviderError, Role, StreamEvent};

/// Share of the context window the kept (recent) messages may use after compaction.
pub const KEEP_FRACTION: f32 = 0.35;
/// Summary length in words per token of context window (8k window -> ~330 words).
const SUMMARY_WORDS_PER_TOKEN: f32 = 0.04;
/// Longest tool result / message shown to the summarizer, in characters.
const MAX_TOOL_CHARS: usize = 700;
const MAX_TEXT_CHARS: usize = 3000;

static THINK_BLOCK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)<think>.*?</think>").expect("static regex"));

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompactionOutcome {
    pub summary: String,
    /// How many messages from the start of the given history are now covered by the summary.
    pub covered: usize,
    pub before_tokens: usize,
    pub after_tokens: usize,
}

/// Index of the first message to keep: the earliest user-message boundary whose
/// tail fits into `keep_tokens` (or the latest boundary, so the current turn is
/// always kept). `None` when there is nothing before the last turn to summarize.
pub fn choose_cut(
    history: &[Message],
    est: &dyn TokenEstimator,
    keep_tokens: usize,
) -> Option<usize> {
    let boundaries: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(i, m)| *i > 0 && m.role == Role::User)
        .map(|(i, _)| i)
        .collect();
    let mut suffix = vec![0usize; history.len() + 1];
    for i in (0..history.len()).rev() {
        suffix[i] = suffix[i + 1] + message_tokens(est, &history[i]);
    }
    boundaries
        .iter()
        .copied()
        .find(|&b| suffix[b] <= keep_tokens)
        .or(boundaries.last().copied())
}

/// Replaces the content of old tool results with a stub, keeping the last
/// `keep_last` ones. Returns how many were shortened. Used when a single turn
/// alone fills the window and there is no earlier turn to summarize.
pub fn prune_tool_results(history: &mut [Message], keep_last: usize) -> usize {
    let tool_positions: Vec<usize> = history
        .iter()
        .enumerate()
        .filter(|(_, m)| m.role == Role::Tool)
        .map(|(i, _)| i)
        .collect();
    let to_prune = tool_positions.len().saturating_sub(keep_last);
    let mut pruned = 0;
    for &i in tool_positions.iter().take(to_prune) {
        if history[i].content.len() > 200 {
            history[i].content = "[output omitted to save context]".into();
            pruned += 1;
        }
    }
    pruned
}

/// Summarizes the older part of `history` (everything before the cut chosen by
/// [`choose_cut`]). `overhead_tokens` is the size of the system prompt and tool
/// schemas, used for the before/after numbers. `None` = nothing to compact.
pub async fn compact(
    provider: &dyn Provider,
    model: &ModelInfo,
    previous_summary: Option<&str>,
    history: &[Message],
    est: &dyn TokenEstimator,
    overhead_tokens: usize,
    cancel: &CancellationToken,
) -> Result<Option<CompactionOutcome>, ProviderError> {
    let limit = model.context_tokens.max(256);
    let keep_tokens = (limit as f32 * KEEP_FRACTION) as usize;
    let Some(cut) = choose_cut(history, est, keep_tokens) else {
        return Ok(None);
    };

    let summary = summarize(
        provider,
        model,
        previous_summary,
        &history[..cut],
        est,
        cancel,
    )
    .await?;

    let messages_tokens =
        |ms: &[Message]| -> usize { ms.iter().map(|m| message_tokens(est, m)).sum() };
    let before_tokens =
        overhead_tokens + previous_summary.map_or(0, |s| est.count(s)) + messages_tokens(history);
    let after_tokens = overhead_tokens + est.count(&summary) + messages_tokens(&history[cut..]);
    Ok(Some(CompactionOutcome {
        summary,
        covered: cut,
        before_tokens,
        after_tokens,
    }))
}

/// Folds `messages` into the summary, one chunk at a time so that each request
/// fits into the model's own context window.
async fn summarize(
    provider: &dyn Provider,
    model: &ModelInfo,
    previous_summary: Option<&str>,
    messages: &[Message],
    est: &dyn TokenEstimator,
    cancel: &CancellationToken,
) -> Result<String, ProviderError> {
    let limit = model.context_tokens.max(256);
    let words = ((limit as f32 * SUMMARY_WORDS_PER_TOKEN) as usize).clamp(80, 600);
    let chunk_tokens = (limit / 3).max(300);

    let mut chunks: Vec<String> = Vec::new();
    let mut current = String::new();
    for message in messages {
        let line = render_message(message);
        if !current.is_empty() && est.count(&current) + est.count(&line) > chunk_tokens {
            chunks.push(std::mem::take(&mut current));
        }
        current.push_str(&line);
        current.push('\n');
    }
    if !current.is_empty() {
        chunks.push(current);
    }

    let mut summary = previous_summary.unwrap_or("").to_string();
    for chunk in chunks {
        let request = ChatRequest {
            model: model.id.clone(),
            messages: vec![
                Message::system(summarizer_prompt(words)),
                Message::user(format!(
                    "Previous summary (may be empty):\n{}\n\nNew part of the conversation to merge into the summary:\n{chunk}",
                    if summary.is_empty() {
                        "(none)"
                    } else {
                        &summary
                    }
                )),
            ],
            tools: Vec::new(),
        };
        let reply = collect_text(provider, request, cancel).await?;
        summary = clean_summary(&reply, limit)?;
    }
    if summary.is_empty() {
        return Err(ProviderError::Protocol(
            "there was nothing to summarize".into(),
        ));
    }
    Ok(summary)
}

fn summarizer_prompt(words: usize) -> String {
    format!(
        "You compress a conversation between a user and a coding assistant so that the assistant can \
         continue it later with very limited memory. Write a factual summary in the same language as the \
         conversation. Keep: the user's goals and requests, decisions made, files that were read, created \
         or changed (exact paths) and what changed, commands that were run and results that matter, errors, \
         open tasks and the exact next step, and any names, paths or values needed later. Drop greetings and \
         bulky file contents. Merge the previous summary with the new part into ONE summary of at most \
         {words} words. Output only the summary."
    )
}

/// One message as plain text for the summarizer, with long bodies shortened.
fn render_message(message: &Message) -> String {
    let shorten = |text: &str, max: usize| -> String {
        if text.chars().count() <= max {
            text.to_string()
        } else {
            let cut: String = text.chars().take(max).collect();
            format!("{cut} […]")
        }
    };
    match message.role {
        Role::User => format!("User: {}", shorten(&message.content, MAX_TEXT_CHARS)),
        Role::Assistant => {
            let mut out = String::new();
            if !message.content.is_empty() {
                out.push_str(&format!(
                    "Assistant: {}",
                    shorten(&message.content, MAX_TEXT_CHARS)
                ));
            }
            for call in &message.tool_calls {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&format!(
                    "Assistant used {}({})",
                    call.name,
                    shorten(&call.arguments, 300)
                ));
            }
            out
        }
        Role::Tool => format!("Tool result: {}", shorten(&message.content, MAX_TOOL_CHARS)),
        Role::System => String::new(),
    }
}

async fn collect_text(
    provider: &dyn Provider,
    request: ChatRequest,
    cancel: &CancellationToken,
) -> Result<String, ProviderError> {
    let mut stream = provider.chat_stream(request, cancel.clone()).await?;
    let mut text = String::new();
    loop {
        let item = tokio::select! {
            _ = cancel.cancelled() => return Err(ProviderError::Cancelled),
            item = stream.next() => item,
        };
        match item {
            None => return Ok(text),
            Some(Err(e)) => return Err(e),
            Some(Ok(StreamEvent::Text(t))) => text.push_str(&t),
            Some(Ok(_)) => {}
        }
    }
}

/// Removes reasoning blocks and caps the length at ~12 % of the window.
fn clean_summary(reply: &str, limit: usize) -> Result<String, ProviderError> {
    let text = THINK_BLOCK.replace_all(reply, "");
    let text = text.trim();
    if text.is_empty() {
        return Err(ProviderError::Protocol(
            "the model returned an empty summary".into(),
        ));
    }
    let max_chars = (limit as f32 * 0.12 * 3.0) as usize;
    if text.chars().count() <= max_chars {
        return Ok(text.to_string());
    }
    let cut: String = text.chars().take(max_chars).collect();
    Ok(format!("{} […]", cut.trim_end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::HeuristicEstimator;
    use crate::providers::ToolCall;

    fn turn(user: &str, answer: &str) -> Vec<Message> {
        vec![Message::user(user), Message::assistant(answer)]
    }

    fn history(turns: usize, size: usize) -> Vec<Message> {
        (0..turns)
            .flat_map(|i| turn(&format!("q{i} {}", "x".repeat(size)), &"a".repeat(size)))
            .collect()
    }

    #[test]
    fn cut_keeps_as_many_recent_turns_as_fit() {
        let est = HeuristicEstimator;
        let h = history(6, 350); // each message ~100+ tokens
        let per_turn: usize = h[..2].iter().map(|m| message_tokens(&est, m)).sum();
        // Room for exactly two turns -> cut before the 5th turn (index 8).
        assert_eq!(choose_cut(&h, &est, per_turn * 2 + 5), Some(8));
        // Room for one turn.
        assert_eq!(choose_cut(&h, &est, per_turn + 5), Some(10));
        // Everything fits: the earliest boundary (index 2) is still a valid cut.
        assert_eq!(choose_cut(&h, &est, 1_000_000), Some(2));
    }

    #[test]
    fn the_current_turn_is_always_kept() {
        let est = HeuristicEstimator;
        let h = history(4, 350);
        // Nothing fits the budget: keep only the last turn.
        assert_eq!(choose_cut(&h, &est, 1), Some(6));
    }

    #[test]
    fn a_single_turn_cannot_be_cut() {
        let est = HeuristicEstimator;
        assert_eq!(choose_cut(&[], &est, 100), None);
        assert_eq!(choose_cut(&turn("one", "two"), &est, 100), None);
        // Tool exchanges inside a turn are not cut points either.
        let mut h = vec![Message::user("go")];
        let mut call = Message::assistant("");
        call.tool_calls.push(ToolCall {
            id: "1".into(),
            name: "list_dir".into(),
            arguments: "{}".into(),
        });
        h.push(call);
        h.push(Message::tool_result("1", "x"));
        h.push(Message::assistant("done"));
        assert_eq!(choose_cut(&h, &est, 1), None);
    }

    #[test]
    fn cuts_never_split_tool_calls_from_their_results() {
        let est = HeuristicEstimator;
        let mut h = turn("first", "ok");
        h.push(Message::user("second"));
        let mut call = Message::assistant("");
        call.tool_calls.push(ToolCall {
            id: "1".into(),
            name: "read_file".into(),
            arguments: "{}".into(),
        });
        h.push(call);
        h.push(Message::tool_result("1", "y".repeat(500)));
        h.push(Message::assistant("answer"));
        let cut = choose_cut(&h, &est, 20).expect("cut");
        assert_eq!(h[cut].role, Role::User);
        assert_eq!(cut, 2);
    }

    #[test]
    fn old_tool_results_are_replaced_by_a_stub() {
        let big = "z".repeat(500);
        let mut h = vec![Message::user("go")];
        for i in 0..4 {
            h.push(Message::tool_result(format!("c{i}"), &big));
        }
        h.push(Message::tool_result("small", "ok"));
        assert_eq!(prune_tool_results(&mut h, 2), 3);
        assert_eq!(h[1].content, "[output omitted to save context]");
        assert_eq!(h[3].content, "[output omitted to save context]");
        assert_eq!(h[4].content, big, "the newest results survive");
        assert_eq!(h[5].content, "ok", "short results are left alone");
        assert_eq!(prune_tool_results(&mut h, 10), 0);
    }

    #[test]
    fn transcript_lines_are_shortened_and_tagged() {
        let long = "w".repeat(5000);
        assert!(render_message(&Message::user(&long)).chars().count() < MAX_TEXT_CHARS + 20);
        assert!(
            render_message(&Message::tool_result("1", &long))
                .chars()
                .count()
                < MAX_TOOL_CHARS + 30
        );
        let mut call = Message::assistant("Looking");
        call.tool_calls.push(ToolCall {
            id: "1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"a.rs"}"#.into(),
        });
        let text = render_message(&call);
        assert!(
            text.contains("Assistant: Looking") && text.contains("used read_file("),
            "{text}"
        );
    }

    #[test]
    fn summaries_are_cleaned_and_capped() {
        let cleaned = clean_summary("<think>hmm</think>\n  The user wants X.  ", 8192).expect("ok");
        assert_eq!(cleaned, "The user wants X.");
        assert!(clean_summary("<think>only thoughts</think>", 8192).is_err());
        let capped = clean_summary(&"w".repeat(50_000), 1000).expect("ok");
        assert!(capped.chars().count() < 400, "{}", capped.chars().count());
    }
}
