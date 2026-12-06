//! Separates a model's "thinking" from its answer.
//!
//! Reasoning models (Qwen3, DeepSeek-R1, ...) think out loud before they answer.
//! Servers deliver that in one of two ways: a separate field (handled by the
//! provider) or inline between `<think>` and `</think>` in the text, which is
//! what this splitter takes apart while the text streams in. The thinking is
//! shown to the user but is never sent back to the model as history.

const OPEN: &str = "<think>";
const CLOSE: &str = "</think>";

/// A piece of a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Thinking(String),
    Text(String),
}

/// Streaming splitter: feed it text deltas, get pieces back. Tags may be cut
/// anywhere between two deltas, so a possible partial tag is held back until
/// the next delta settles it.
#[derive(Debug, Default)]
pub struct ThinkSplitter {
    in_think: bool,
    pending: String,
}

impl ThinkSplitter {
    pub fn push(&mut self, delta: &str) -> Vec<Piece> {
        self.pending.push_str(delta);
        let mut out = Vec::new();
        loop {
            let tag = if self.in_think { CLOSE } else { OPEN };
            if let Some(at) = self.pending.find(tag) {
                let before: String = self.pending.drain(..at).collect();
                self.pending.drain(..tag.len());
                self.emit(&mut out, before);
                self.in_think = !self.in_think;
                continue;
            }
            // Keep back a tail that could still grow into the tag.
            let keep = partial_tag_len(&self.pending, tag);
            let ready: String = self.pending.drain(..self.pending.len() - keep).collect();
            self.emit(&mut out, ready);
            return out;
        }
    }

    /// The stream ended: whatever was held back is plain content now.
    pub fn finish(&mut self) -> Vec<Piece> {
        let rest = std::mem::take(&mut self.pending);
        let mut out = Vec::new();
        self.emit(&mut out, rest);
        out
    }

    fn emit(&self, out: &mut Vec<Piece>, text: String) {
        if text.is_empty() {
            return;
        }
        let piece = if self.in_think {
            Piece::Thinking(text)
        } else {
            Piece::Text(text)
        };
        // Neighbouring pieces of one kind are one piece.
        match (out.last_mut(), &piece) {
            (Some(Piece::Thinking(a)), Piece::Thinking(b))
            | (Some(Piece::Text(a)), Piece::Text(b)) => a.push_str(b),
            _ => out.push(piece),
        }
    }
}

/// Length of the longest tail of `text` that is a proper prefix of `tag`.
fn partial_tag_len(text: &str, tag: &str) -> usize {
    (1..tag.len())
        .rev()
        .find(|&n| text.is_char_boundary(text.len().saturating_sub(n)) && text.ends_with(&tag[..n]))
        .unwrap_or(0)
}

/// For a finished reply: some templates put `<think>` into the prompt, so the
/// reply holds only `...thoughts...</think>answer`. Everything before the stray
/// closing tag is thinking. Returns `(thinking, answer)` when that is the case.
pub fn split_stray_close(text: &str) -> Option<(String, String)> {
    if text.contains(OPEN) {
        return None;
    }
    let at = text.find(CLOSE)?;
    Some((
        text[..at].trim().to_string(),
        text[at + CLOSE.len()..].trim_start().to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(deltas: &[&str]) -> (String, String) {
        let mut s = ThinkSplitter::default();
        let (mut thinking, mut text) = (String::new(), String::new());
        let mut all = Vec::new();
        for d in deltas {
            all.extend(s.push(d));
        }
        all.extend(s.finish());
        for p in all {
            match p {
                Piece::Thinking(t) => thinking.push_str(&t),
                Piece::Text(t) => text.push_str(&t),
            }
        }
        (thinking, text)
    }

    #[test]
    fn plain_text_passes_through() {
        assert_eq!(
            run(&["Hello ", "world"]),
            (String::new(), "Hello world".into())
        );
    }

    #[test]
    fn a_think_block_is_separated_from_the_answer() {
        let (t, a) = run(&["<think>hmm, let me see</think>The answer is 4."]);
        assert_eq!(t, "hmm, let me see");
        assert_eq!(a, "The answer is 4.");
    }

    #[test]
    fn tags_cut_at_any_point_between_deltas_still_work() {
        let full = "<think>step one. step two.</think>\n\nFinal answer.";
        // Every possible two-way split, and a one-character-at-a-time stream.
        for cut in 0..=full.len() {
            if !full.is_char_boundary(cut) {
                continue;
            }
            let (a, b) = full.split_at(cut);
            let (t, text) = run(&[a, b]);
            assert_eq!(t, "step one. step two.", "cut at {cut}");
            assert_eq!(text, "\n\nFinal answer.", "cut at {cut}");
        }
        let chars: Vec<String> = full.chars().map(|c| c.to_string()).collect();
        let refs: Vec<&str> = chars.iter().map(String::as_str).collect();
        let (t, text) = run(&refs);
        assert_eq!(
            (t.as_str(), text.as_str()),
            ("step one. step two.", "\n\nFinal answer.")
        );
    }

    #[test]
    fn a_lone_angle_bracket_is_not_swallowed() {
        let (t, a) = run(&["if a < b ", "and x <", " y then <b>bold</b>"]);
        assert_eq!(t, "");
        assert_eq!(a, "if a < b and x < y then <b>bold</b>");
        // A truncated tag at the very end comes out as text.
        assert_eq!(
            run(&["ends with <thi"]),
            (String::new(), "ends with <thi".into())
        );
    }

    #[test]
    fn several_blocks_and_unclosed_thinking_are_handled() {
        let (t, a) = run(&["<think>a</think>one<think>b</think>two"]);
        assert_eq!((t.as_str(), a.as_str()), ("ab", "onetwo"));
        // The model stopped while still thinking: it is all thinking.
        let (t, a) = run(&["<think>never finished"]);
        assert_eq!((t.as_str(), a.as_str()), ("never finished", ""));
    }

    #[test]
    fn non_ascii_text_is_kept_intact() {
        let (t, a) = run(&["<think>щука", " в озері</think>Відповідь: ", "так"]);
        assert_eq!((t.as_str(), a.as_str()), ("щука в озері", "Відповідь: так"));
    }

    #[test]
    fn a_reply_with_only_a_closing_tag_is_split_afterwards() {
        assert_eq!(
            split_stray_close("I should add them.</think>\n4"),
            Some(("I should add them.".into(), "4".into()))
        );
        assert_eq!(split_stray_close("plain answer"), None);
        // With a proper opening tag the streaming splitter has handled it already.
        assert_eq!(split_stray_close("<think>x</think>y"), None);
    }
}
