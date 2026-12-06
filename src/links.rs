//! Links in the user's own message: the app reads them and hands the text to
//! the model along with the question, so "what does https://... say about X?"
//! just works. Only addresses the user typed are read, never ones from a page
//! or from the model, and the same safeguards as the `fetch_url` tool apply
//! (no local or private addresses, size and time limits, the text is marked as
//! untrusted).

/// Most links read for one message.
pub const MAX_LINKS: usize = 3;

/// The web addresses in `text`, in order, without repeats (at most `MAX_LINKS`).
/// Punctuation that belongs to the sentence, not the address, is cut off:
/// `see https://a.com/x.` and `(https://a.com/x)` both give `https://a.com/x`.
pub fn extract_urls(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for token in text.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '`')) {
        let Some(start) = token.find("http://").or_else(|| token.find("https://")) else {
            continue;
        };
        let mut url = &token[start..];
        // Trailing punctuation goes; a closing bracket goes only when it has no
        // opening partner inside the address (`Rust_(language)` keeps its own).
        loop {
            let trimmed = url.trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', ']', '}']);
            let trimmed = match trimmed.strip_suffix(')') {
                Some(rest) if trimmed.matches(')').count() > trimmed.matches('(').count() => rest,
                _ => trimmed,
            };
            if trimmed.len() == url.len() {
                break;
            }
            url = trimmed;
        }
        let long_enough = url
            .trim_start_matches("https://")
            .trim_start_matches("http://");
        if long_enough.is_empty() || !long_enough.contains(|c: char| c.is_alphanumeric()) {
            continue;
        }
        if !out.iter().any(|u| u == url) {
            out.push(url.to_string());
        }
        if out.len() == MAX_LINKS {
            break;
        }
    }
    out
}

/// A short name for the attachment line: `example.com/some/page`.
pub fn short_name(url: &str) -> String {
    let bare = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_end_matches('/');
    let name: String = bare.chars().take(60).collect();
    if bare.chars().count() > 60 {
        format!("link {name}...")
    } else {
        format!("link {name}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_links_are_found_in_order_without_repeats() {
        assert_eq!(
            extract_urls(
                "read https://a.com/x and http://b.org/y?q=1&z=2#top then https://a.com/x again"
            ),
            ["https://a.com/x", "http://b.org/y?q=1&z=2#top"]
        );
        assert!(extract_urls("no links here, just www.example.com and ftp://x").is_empty());
        assert!(extract_urls("").is_empty());
    }

    #[test]
    fn sentence_punctuation_and_brackets_are_not_part_of_the_address() {
        for (text, url) in [
            ("see https://a.com/x.", "https://a.com/x"),
            ("(https://a.com/x)", "https://a.com/x"),
            ("[docs](https://a.com/x)", "https://a.com/x"),
            ("is it https://a.com/x?", "https://a.com/x"),
            ("https://a.com/x, and more", "https://a.com/x"),
            ("\"https://a.com/x\"", "https://a.com/x"),
            ("<https://a.com/x>", "https://a.com/x"),
            ("look: https://a.com/x!!", "https://a.com/x"),
            // A bracket that belongs to the address stays.
            (
                "https://en.wikipedia.org/wiki/Rust_(language)",
                "https://en.wikipedia.org/wiki/Rust_(language)",
            ),
            (
                "(see https://en.wikipedia.org/wiki/Rust_(language))",
                "https://en.wikipedia.org/wiki/Rust_(language)",
            ),
        ] {
            assert_eq!(extract_urls(text), [url], "{text:?}");
        }
        // Two links in a row, separated by a comma, are both found without the comma.
        assert_eq!(
            extract_urls("https://a.com/x, https://b.com"),
            ["https://a.com/x", "https://b.com"]
        );
        // Text glued to the front is skipped, the address is still found.
        assert_eq!(extract_urls("url=https://a.com/x"), ["https://a.com/x"]);
    }

    #[test]
    fn only_a_few_links_are_read_and_empty_ones_are_ignored() {
        let text = "https://a.com https://b.com https://c.com https://d.com https://e.com";
        assert_eq!(extract_urls(text).len(), MAX_LINKS);
        assert!(extract_urls("https:// and http://. and https://,").is_empty());
    }

    #[test]
    fn the_attachment_name_is_short_and_readable() {
        assert_eq!(
            short_name("https://example.com/a/b/"),
            "link example.com/a/b"
        );
        assert_eq!(short_name("http://x.org"), "link x.org");
        let long = format!("https://example.com/{}", "p".repeat(100));
        let name = short_name(&long);
        assert!(name.ends_with("...") && name.chars().count() < 75, "{name}");
    }
}
