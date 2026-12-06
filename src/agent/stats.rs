//! How fast a reply was generated.

use std::time::Duration;

/// Speed of one model reply, measured from the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GenStats {
    pub completion_tokens: usize,
    /// The token count is an estimate (the server did not report one).
    pub estimated: bool,
    /// From sending the request until the first token arrived (prompt
    /// processing, model loading and network included).
    pub first_token: Duration,
    /// From the first token to the end of the reply.
    pub generation: Duration,
}

impl GenStats {
    /// `None` when nothing was generated. The server's token count is used
    /// when it reported one, otherwise `estimated_tokens`.
    pub fn new(
        first_token: Duration,
        generation: Duration,
        reported_tokens: Option<u32>,
        estimated_tokens: usize,
    ) -> Option<Self> {
        let (completion_tokens, estimated) = match reported_tokens.filter(|&n| n > 0) {
            Some(n) => (n as usize, false),
            None => (estimated_tokens, true),
        };
        (completion_tokens > 0).then_some(Self {
            completion_tokens,
            estimated,
            first_token,
            generation,
        })
    }

    /// Tokens per second after the first token. `None` for replies too short
    /// or too fast to measure meaningfully.
    pub fn tokens_per_second(&self) -> Option<f64> {
        let secs = self.generation.as_secs_f64();
        (secs >= 0.25 && self.completion_tokens >= 8).then(|| self.completion_tokens as f64 / secs)
    }

    /// `38.2 tok/s | 412 tokens | first token 0.8 s` (a `~` marks estimates).
    pub fn summary(&self) -> String {
        let approx = if self.estimated { "~" } else { "" };
        let mut parts = Vec::new();
        if let Some(speed) = self.tokens_per_second() {
            parts.push(format!("{approx}{speed:.1} tok/s"));
        }
        parts.push(format!("{approx}{} tokens", self.completion_tokens));
        parts.push(format!("first token {}", format_secs(self.first_token)));
        parts.join(" | ")
    }
}

/// `0.8 s`, `12 s`, `1 min 5 s`
pub fn format_secs(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 10.0 {
        format!("{secs:.1} s")
    } else if secs < 60.0 {
        format!("{secs:.0} s")
    } else {
        format!("{} min {} s", d.as_secs() / 60, d.as_secs() % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn speed_comes_from_the_servers_token_count_when_available() {
        let s = GenStats::new(ms(800), ms(10_000), Some(412), 999).expect("stats");
        assert_eq!((s.completion_tokens, s.estimated), (412, false));
        assert!((s.tokens_per_second().expect("speed") - 41.2).abs() < 1e-9);
        assert_eq!(s.summary(), "41.2 tok/s | 412 tokens | first token 0.8 s");
    }

    #[test]
    fn an_estimate_is_marked_with_a_tilde() {
        let s = GenStats::new(ms(1500), ms(2000), None, 100).expect("stats");
        assert!(s.estimated);
        assert_eq!(s.summary(), "~50.0 tok/s | ~100 tokens | first token 1.5 s");
        // A reported count of zero is treated as "not reported".
        assert!(
            GenStats::new(ms(1), ms(1), Some(0), 50)
                .expect("stats")
                .estimated
        );
    }

    #[test]
    fn nothing_generated_means_no_stats_and_tiny_replies_have_no_speed() {
        assert_eq!(GenStats::new(ms(100), ms(0), None, 0), None);
        let short = GenStats::new(ms(100), ms(40), Some(5), 0).expect("stats");
        assert_eq!(short.tokens_per_second(), None, "too short to measure");
        assert_eq!(short.summary(), "5 tokens | first token 0.1 s");
        let instant = GenStats::new(ms(100), ms(100), Some(500), 0).expect("stats");
        assert_eq!(
            instant.tokens_per_second(),
            None,
            "generation time too small to trust"
        );
    }

    #[test]
    fn durations_read_naturally() {
        assert_eq!(format_secs(ms(800)), "0.8 s");
        assert_eq!(format_secs(ms(12_400)), "12 s");
        assert_eq!(format_secs(Duration::from_secs(65)), "1 min 5 s");
    }
}
