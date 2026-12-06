//! Minimal incremental Server-Sent Events decoder.

/// One dispatched SSE event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Feed raw bytes with [`SseDecoder::push`]; complete events come back.
/// Chunk boundaries may fall anywhere, including inside a UTF-8 sequence.
#[derive(Debug, Default)]
pub struct SseDecoder {
    buf: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
            let mut line: Vec<u8> = self.buf.drain(..=pos).collect();
            line.pop(); // '\n'
            if line.last() == Some(&b'\r') {
                line.pop();
            }
            self.handle_line(&String::from_utf8_lossy(&line), &mut out);
        }
        out
    }

    /// Flushes an event that was not terminated by a blank line.
    pub fn finish(&mut self) -> Vec<SseEvent> {
        let mut out = Vec::new();
        if !self.buf.is_empty() {
            let line = std::mem::take(&mut self.buf);
            let line = String::from_utf8_lossy(&line)
                .trim_end_matches('\r')
                .to_string();
            self.handle_line(&line, &mut out);
        }
        self.dispatch(&mut out);
        out
    }

    fn handle_line(&mut self, line: &str, out: &mut Vec<SseEvent>) {
        if line.is_empty() {
            self.dispatch(out);
            return;
        }
        if line.starts_with(':') {
            return; // comment / keep-alive
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "data" => self.data.push(value.to_string()),
            "event" => self.event = Some(value.to_string()),
            _ => {} // id / retry are irrelevant here
        }
    }

    fn dispatch(&mut self, out: &mut Vec<SseEvent>) {
        if self.data.is_empty() {
            self.event = None;
            return;
        }
        out.push(SseEvent {
            event: self.event.take(),
            data: self.data.join("\n"),
        });
        self.data.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(events: &[SseEvent]) -> Vec<&str> {
        events.iter().map(|e| e.data.as_str()).collect()
    }

    #[test]
    fn decodes_basic_events() {
        let mut d = SseDecoder::new();
        let ev = d.push(b"data: one\n\ndata: two\n\n");
        assert_eq!(data(&ev), ["one", "two"]);
    }

    #[test]
    fn handles_crlf_comments_and_named_events() {
        let mut d = SseDecoder::new();
        let ev = d.push(b": keep-alive\r\nevent: ping\r\ndata: {\"a\":1}\r\n\r\n");
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].event.as_deref(), Some("ping"));
        assert_eq!(ev[0].data, "{\"a\":1}");
    }

    #[test]
    fn joins_multiline_data() {
        let mut d = SseDecoder::new();
        let ev = d.push(b"data: a\ndata: b\n\n");
        assert_eq!(data(&ev), ["a\nb"]);
    }

    #[test]
    fn survives_arbitrary_chunk_boundaries_and_utf8_splits() {
        let input = "data: привіт, світе\n\ndata: [DONE]\n\n".as_bytes();
        for split in 1..input.len() {
            let mut d = SseDecoder::new();
            let mut ev = d.push(&input[..split]);
            ev.extend(d.push(&input[split..]));
            assert_eq!(data(&ev), ["привіт, світе", "[DONE]"], "split at {split}");
        }
    }

    #[test]
    fn finish_flushes_unterminated_event() {
        let mut d = SseDecoder::new();
        assert!(d.push(b"data: tail").is_empty());
        assert_eq!(data(&d.finish()), ["tail"]);
    }
}
