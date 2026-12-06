//! Context-window accounting: estimates how many tokens a conversation uses so
//! the UI can show how much room is left.
//!
//! The estimator is a trait so a real tokenizer can replace the heuristic.

use crate::providers::{Message, ToolSpec};

/// Counts tokens in text. Replace [`HeuristicEstimator`] with a real tokenizer
/// if exact numbers are needed.
pub trait TokenEstimator: Send + Sync {
    fn count(&self, text: &str) -> usize;
}

/// Character-based guess: about 3.5 ASCII characters per token, and roughly
/// 1.8 characters per token for non-ASCII text (Cyrillic and other scripts
/// tokenize much worse than English).
#[derive(Debug, Default, Clone, Copy)]
pub struct HeuristicEstimator;

impl TokenEstimator for HeuristicEstimator {
    fn count(&self, text: &str) -> usize {
        let (mut ascii, mut other) = (0usize, 0usize);
        for c in text.chars() {
            if c.is_ascii() {
                ascii += 1;
            } else {
                other += 1;
            }
        }
        (ascii as f32 / 3.5 + other as f32 / 1.8).ceil() as usize
    }
}

/// Tokens per message that chat templates add around the content.
pub const MESSAGE_OVERHEAD: usize = 4;

pub fn message_tokens(est: &dyn TokenEstimator, message: &Message) -> usize {
    let calls: usize = message
        .tool_calls
        .iter()
        .map(|c| est.count(&c.name) + est.count(&c.arguments) + 8)
        .sum();
    MESSAGE_OVERHEAD + est.count(&message.content) + calls
}

pub fn tools_tokens(est: &dyn TokenEstimator, specs: &[ToolSpec]) -> usize {
    specs
        .iter()
        .map(|s| est.count(&serde_json::to_string(s).unwrap_or_default()))
        .sum()
}

/// Estimated size of a whole request: system prompt, tool schemas, history.
pub fn conversation_tokens(
    est: &dyn TokenEstimator,
    system_prompt: &str,
    specs: &[ToolSpec],
    messages: &[Message],
) -> usize {
    MESSAGE_OVERHEAD
        + est.count(system_prompt)
        + tools_tokens(est, specs)
        + messages
            .iter()
            .map(|m| message_tokens(est, m))
            .sum::<usize>()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Normal,
    /// At or above the compaction threshold.
    High,
    /// Nearly out of room.
    Critical,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextUsage {
    pub used: usize,
    pub limit: usize,
}

impl ContextUsage {
    pub fn new(used: usize, limit: usize) -> Self {
        Self {
            used,
            limit: limit.max(1),
        }
    }

    /// Used share of the window; may exceed 1.0 when over the limit.
    pub fn fraction(&self) -> f32 {
        self.used as f32 / self.limit as f32
    }

    pub fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.used)
    }

    pub fn level(&self, threshold: f32) -> Level {
        let f = self.fraction();
        if f >= 0.9 {
            Level::Critical
        } else if f >= threshold {
            Level::High
        } else {
            Level::Normal
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::ToolCall;

    #[test]
    fn counts_english_and_cyrillic_differently() {
        let est = HeuristicEstimator;
        assert_eq!(est.count(""), 0);
        assert_eq!(est.count("abcdefg"), 2); // 7 / 3.5
        // The same number of characters costs about twice as much in Cyrillic.
        let latin = est.count(&"a".repeat(100));
        let cyrillic = est.count(&"я".repeat(100));
        assert!(cyrillic > latin * 15 / 10, "{latin} vs {cyrillic}");
    }

    #[test]
    fn messages_include_overhead_and_tool_calls() {
        let est = HeuristicEstimator;
        let plain = message_tokens(&est, &Message::assistant("hello world"));
        assert!(plain > est.count("hello world"));
        let mut with_call = Message::assistant("hello world");
        with_call.tool_calls.push(ToolCall {
            id: "1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"src/main.rs"}"#.into(),
        });
        assert!(message_tokens(&est, &with_call) > plain + 5);
    }

    #[test]
    fn conversation_adds_up_all_parts() {
        let est = HeuristicEstimator;
        let specs = vec![ToolSpec {
            name: "read_file".into(),
            description: "Read a file".into(),
            parameters: serde_json::json!({"type": "object"}),
        }];
        let messages = vec![Message::user("hi"), Message::assistant("hello")];
        let total = conversation_tokens(&est, "system prompt", &specs, &messages);
        let parts = est.count("system prompt")
            + tools_tokens(&est, &specs)
            + message_tokens(&est, &messages[0])
            + message_tokens(&est, &messages[1]);
        assert_eq!(total, parts + MESSAGE_OVERHEAD);
        assert!(tools_tokens(&est, &specs) > 0);
    }

    #[test]
    fn usage_levels_follow_the_threshold() {
        let usage = |used| ContextUsage::new(used, 1000);
        assert_eq!(usage(500).level(0.75), Level::Normal);
        assert_eq!(usage(750).level(0.75), Level::High);
        assert_eq!(usage(899).level(0.75), Level::High);
        assert_eq!(usage(900).level(0.75), Level::Critical);
        assert_eq!(usage(1500).level(0.75), Level::Critical);
        assert_eq!(usage(250).remaining(), 750);
        assert_eq!(usage(2000).remaining(), 0);
        assert!((usage(250).fraction() - 0.25).abs() < 1e-6);
        assert_eq!(ContextUsage::new(5, 0).limit, 1, "never divides by zero");
    }
}
