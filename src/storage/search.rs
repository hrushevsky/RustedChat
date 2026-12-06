//! Finding text in saved chats.
//!
//! Your messages and the model's replies are indexed with SQLite FTS5 and its
//! trigram tokenizer: any piece of at least three characters is found, inside
//! words too, and case is ignored (for Cyrillic as well as Latin letters).
//! Tool results are not indexed: they are mostly file contents and command
//! output, which would bury the conversation.

use std::ops::Range;

use rusqlite::{Connection, params};

use super::{Store, StoreError, parse_role};
use crate::providers::Role;

/// Shortest search term looked for inside messages (the trigram index cannot
/// find less). Shorter queries only match chat titles and tags.
pub const MIN_TERM_CHARS: usize = 3;

/// One message that contains every term of a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageHit {
    pub session_id: i64,
    /// Position among the chat's messages (0 = the first one).
    pub index: usize,
    pub role: Role,
    pub snippet: Snippet,
}

/// A short piece of a message around a match, on one line.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snippet {
    pub text: String,
    /// Byte ranges of `text` that match a search term.
    pub marks: Vec<Range<usize>>,
}

/// Creates the index on a database that has none, fills it with the messages
/// already saved, and adds the triggers that keep it up to date.
pub(super) fn migrate(conn: &Connection) -> Result<(), StoreError> {
    let exists: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE name = 'messages_fts'",
        [],
        |r| r.get(0),
    )?;
    if exists == 0 {
        conn.execute_batch(
            "CREATE VIRTUAL TABLE messages_fts USING fts5(
                 content, content = 'messages', content_rowid = 'id', tokenize = 'trigram');
             INSERT INTO messages_fts (rowid, content)
                 SELECT id, content FROM messages WHERE role IN ('user', 'assistant');",
        )?;
    }
    // Only the rows that were indexed may be deleted from the index, hence the
    // same WHEN on every trigger.
    conn.execute_batch(
        "CREATE TRIGGER IF NOT EXISTS messages_fts_insert AFTER INSERT ON messages
             WHEN new.role IN ('user', 'assistant') BEGIN
             INSERT INTO messages_fts (rowid, content) VALUES (new.id, new.content);
         END;
         CREATE TRIGGER IF NOT EXISTS messages_fts_delete AFTER DELETE ON messages
             WHEN old.role IN ('user', 'assistant') BEGIN
             INSERT INTO messages_fts (messages_fts, rowid, content)
                 VALUES ('delete', old.id, old.content);
         END;
         CREATE TRIGGER IF NOT EXISTS messages_fts_update_old AFTER UPDATE ON messages
             WHEN old.role IN ('user', 'assistant') BEGIN
             INSERT INTO messages_fts (messages_fts, rowid, content)
                 VALUES ('delete', old.id, old.content);
         END;
         CREATE TRIGGER IF NOT EXISTS messages_fts_update_new AFTER UPDATE ON messages
             WHEN new.role IN ('user', 'assistant') BEGIN
             INSERT INTO messages_fts (rowid, content) VALUES (new.id, new.content);
         END;",
    )?;
    Ok(())
}

/// The words of a query, without empty ones and repeats (case ignored).
pub fn search_terms(query: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for word in query.split_whitespace() {
        if !terms
            .iter()
            .any(|t| t.to_lowercase() == word.to_lowercase())
        {
            terms.push(word.to_string());
        }
    }
    terms
}

impl Store {
    /// Messages (yours and the model's) that contain every term of the query
    /// that is long enough to look for; newest chats first, then in chat order.
    /// Returns nothing when no term is long enough.
    pub fn search_messages(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MessageHit>, StoreError> {
        let terms: Vec<String> = search_terms(query)
            .into_iter()
            .filter(|t| t.chars().count() >= MIN_TERM_CHARS)
            .collect();
        if terms.is_empty() {
            return Ok(Vec::new());
        }
        // Each term is a quoted phrase, so nothing in it is FTS5 syntax.
        let expr = terms
            .iter()
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ");
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT m.session_id, m.role, m.content,
                    (SELECT COUNT(*) FROM messages p
                     WHERE p.session_id = m.session_id AND p.seq < m.seq)
             FROM messages_fts f
             JOIN messages m ON m.id = f.rowid
             JOIN sessions s ON s.id = m.session_id
             WHERE messages_fts MATCH ?1
             ORDER BY s.pinned DESC, s.updated_at DESC, s.id DESC, m.seq
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![expr, limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let (session_id, role, content, index) = row?;
            let role = parse_role(&role)
                .ok_or_else(|| StoreError::Corrupt(format!("unknown role '{role}'")))?;
            hits.push(MessageHit {
                session_id,
                index: index.max(0) as usize,
                role,
                snippet: snippet(&content, &terms, SNIPPET_BEFORE, SNIPPET_AFTER),
            });
        }
        Ok(hits)
    }
}

/// Characters kept before and after the first match in a snippet.
const SNIPPET_BEFORE: usize = 40;
const SNIPPET_AFTER: usize = 110;

/// A piece of `text` around the first term found in it: line breaks and runs
/// of spaces become one space, Markdown marks and emoji (which the interface
/// fonts do not have) are left out, a cut is shown with "...", and every term
/// found in the piece is marked. Case is ignored.
pub fn snippet(text: &str, terms: &[String], before: usize, after: usize) -> Snippet {
    let flat = plain(text);
    let first = terms
        .iter()
        .filter_map(|t| find_folded(&flat, t, 0).map(|r| r.start))
        .min()
        .unwrap_or(0);
    let starts: Vec<usize> = flat.char_indices().map(|(i, _)| i).collect();
    let at = starts.partition_point(|&i| i < first);
    let from_char = at.saturating_sub(before);
    let to_char = (at + after).min(starts.len());
    let from = starts.get(from_char).copied().unwrap_or(flat.len());
    let to = starts.get(to_char).copied().unwrap_or(flat.len());
    let mut out = String::new();
    if from > 0 {
        out.push_str("...");
    }
    let offset = out.len();
    out.push_str(&flat[from..to]);
    if to < flat.len() {
        out.push_str("...");
    }
    let piece = &flat[from..to];
    let mut marks: Vec<Range<usize>> = Vec::new();
    for term in terms {
        let mut pos = 0;
        while let Some(r) = find_folded(piece, term, pos) {
            pos = r.end.max(r.start + 1);
            marks.push(r.start + offset..r.end + offset);
        }
    }
    marks.sort_by_key(|r| r.start);
    // Overlapping marks (one term inside another) are merged.
    let mut merged: Vec<Range<usize>> = Vec::new();
    for r in marks {
        match merged.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => merged.push(r),
        }
    }
    Snippet {
        text: out,
        marks: merged,
    }
}

/// `text` on one line, as a preview shows it: no emoji, no `**`, backticks or
/// table bars, single spaces.
fn plain(text: &str) -> String {
    let emoji = |c: char| matches!(c as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0xFE00..=0xFE0F | 0x200D);
    let cleaned: String = text
        .replace("**", "")
        .chars()
        .filter(|&c| c != '`' && !emoji(c))
        .map(|c| if c == '|' { ' ' } else { c })
        .collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Byte range of the first place at or after byte `from` where `needle`
/// occurs in `hay`, case ignored (one lower-case character per character).
pub fn find_folded(hay: &str, needle: &str, from: usize) -> Option<Range<usize>> {
    let fold = |c: char| c.to_lowercase().next().unwrap_or(c);
    let needle: Vec<char> = needle.chars().map(fold).collect();
    if needle.is_empty() {
        return None;
    }
    let chars: Vec<(usize, char)> = hay
        .char_indices()
        .filter(|(i, _)| *i >= from)
        .map(|(i, c)| (i, fold(c)))
        .collect();
    if chars.len() < needle.len() {
        return None;
    }
    (0..=chars.len() - needle.len())
        .find(|&s| (0..needle.len()).all(|k| chars[s + k].1 == needle[k]))
        .map(|s| {
            let (last_at, _) = chars[s + needle.len() - 1];
            let last_len = hay[last_at..].chars().next().map_or(0, char::len_utf8);
            chars[s].0..last_at + last_len
        })
}

/// Whether `text` contains every term, case ignored.
pub fn contains_all(text: &str, terms: &[String]) -> bool {
    terms.iter().all(|t| find_folded(text, t, 0).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::Message;

    fn terms(q: &str) -> Vec<String> {
        search_terms(q)
    }

    #[test]
    fn matches_ignore_case_in_any_alphabet() {
        assert_eq!(find_folded("Привіт, Світ", "світ", 0), Some(14..22));
        assert_eq!(find_folded("Hello WORLD", "world", 0), Some(6..11));
        assert_eq!(find_folded("abc", "abcd", 0), None);
        assert_eq!(find_folded("aXa xa", "xa", 2), Some(4..6));
        assert!(contains_all("Rust and SQLite", &terms("sqlite RUST")));
        assert!(!contains_all("Rust and SQLite", &terms("sqlite python")));
    }

    #[test]
    fn a_snippet_is_cut_around_the_first_match_and_marks_every_term() {
        let text = format!(
            "{}\n\nthe needle is here, and Needle again {}",
            "a ".repeat(60),
            "b ".repeat(80)
        );
        let s = snippet(&text, &terms("needle"), 10, 40);
        assert!(s.text.starts_with("..."), "{}", s.text);
        assert!(s.text.ends_with("..."), "{}", s.text);
        assert!(!s.text.contains('\n'));
        let marked: Vec<&str> = s.marks.iter().map(|r| &s.text[r.clone()]).collect();
        assert_eq!(marked, ["needle", "Needle"]);

        let short = snippet("Short note", &terms("note"), 10, 40);
        assert_eq!(short.text, "Short note");
        assert_eq!(short.marks, vec![6..10]);
    }

    #[test]
    fn a_snippet_leaves_out_markdown_marks_and_emoji() {
        let s = snippet(
            "| **The Book** | `cargo` \u{1F4D6}\u{FE0F} read it |",
            &terms("book"),
            40,
            40,
        );
        assert_eq!(s.text, "The Book cargo read it");
        assert_eq!(s.marks, vec![4..8]);
    }

    #[test]
    fn overlapping_terms_are_marked_once() {
        let s = snippet("searching", &terms("search arch"), 10, 40);
        assert_eq!(s.marks, vec![0..6]);
    }

    #[test]
    fn messages_are_found_by_pieces_of_words_and_tool_results_are_not() {
        let store = Store::in_memory().expect("store");
        let a = store.create_session("first", "", "p", "m").expect("a");
        let b = store.create_session("second", "/p", "p", "m").expect("b");
        store
            .append_message(a, &Message::user("Як налаштувати Ollama на сервері?"))
            .expect("1");
        store
            .append_message(a, &Message::assistant("Відкрийте порт 11434 на сервері."))
            .expect("2");
        let mut tool = Message::user("сервері in a tool result");
        tool.role = Role::Tool;
        store.append_message(b, &tool).expect("3");
        store
            .append_message(b, &Message::user("the SERVER crashed"))
            .expect("4");

        let hits = store.search_messages("СЕРВЕР", 50).expect("search");
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert!(hits.iter().all(|h| h.session_id == a));
        assert_eq!(hits[0].index, 0);
        assert_eq!(hits[1].index, 1);
        assert_eq!(hits[1].role, Role::Assistant);

        // Every term must be in the message; short terms are not looked for.
        let both = store.search_messages("порт сервер", 50).expect("both");
        assert_eq!(both.len(), 1);
        assert_eq!(store.search_messages("ол", 50).expect("short"), vec![]);
        assert_eq!(
            store.search_messages("ol llama", 50).expect("mixed").len(),
            1
        );

        let server = store.search_messages("server", 50).expect("latin");
        assert_eq!(server.len(), 1);
        assert_eq!(server[0].session_id, b);
        assert_eq!(server[0].index, 1, "the tool result counts as a message");

        // Quotes and FTS5 operators are plain text.
        assert_eq!(
            store.search_messages("\"OR* NEAR(", 50).expect("odd"),
            vec![]
        );
    }

    #[test]
    fn deleted_and_cut_messages_leave_the_index() {
        let store = Store::in_memory().expect("store");
        let a = store.create_session("a", "", "p", "m").expect("a");
        store
            .append_message(a, &Message::user("keep this one"))
            .expect("1");
        store
            .append_message(a, &Message::assistant("drop this one"))
            .expect("2");
        store.truncate_messages(a, 1).expect("cut");
        assert!(store.search_messages("drop", 10).expect("s").is_empty());
        assert_eq!(store.search_messages("keep", 10).expect("s").len(), 1);
        store.delete_session(a).expect("delete");
        let indexed: i64 = store
            .lock()
            .expect("lock")
            .query_row(
                "SELECT COUNT(*) FROM messages_fts WHERE messages_fts MATCH '\"this\"'",
                [],
                |r| r.get(0),
            )
            .expect("count");
        assert_eq!(indexed, 0, "a deleted chat is gone from the index too");
    }

    #[test]
    fn an_old_database_gets_its_messages_indexed() {
        let dir = tempfile::tempdir().expect("dir");
        let path = dir.path().join("old.db");
        {
            let conn = Connection::open(&path).expect("open");
            conn.execute_batch(super::super::SCHEMA).expect("schema");
            conn.execute_batch(
                "INSERT INTO sessions (title, project_dir, provider, model, created_at, updated_at)
                     VALUES ('old', '', 'p', 'm', 1, 1);
                 INSERT INTO messages (session_id, seq, role, content)
                     VALUES (1, 0, 'user', 'an old question about borrowing');",
            )
            .expect("rows");
        }
        let store = Store::open(&path).expect("reopen");
        let hits = store.search_messages("borrow", 10).expect("search");
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].snippet.text, "an old question about borrowing");
        drop(store);
        // Opening again does not index the messages twice.
        let store = Store::open(&path).expect("again");
        assert_eq!(store.search_messages("borrow", 10).expect("s").len(), 1);
    }
}
