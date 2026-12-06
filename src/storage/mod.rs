//! Persistent chat sessions in SQLite.
//!
//! SQLite rather than one JSON file per chat: a message is appended in a single
//! small transaction while a turn streams (no rewriting of the whole chat),
//! the session list is one indexed query, and a crash cannot leave a
//! half-written file behind.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, params};
use thiserror::Error;

use crate::providers::{Message, Role, ToolCall};

mod search;
pub use search::{MIN_TERM_CHARS, MessageHit, Snippet, contains_all, search_terms};

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("cannot create {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("stored data is damaged: {0}")]
    Corrupt(String),
    #[error("the database lock was poisoned")]
    Poisoned,
}

/// One row of the session list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: i64,
    pub title: String,
    pub project_dir: String,
    pub provider: String,
    pub model: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Kept at the top of the list.
    pub pinned: bool,
    /// Labels for finding the chat again (see `parse_tags`).
    pub tags: Vec<String>,
}

pub struct Store {
    conn: Mutex<Connection>,
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sessions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    title       TEXT NOT NULL,
    project_dir TEXT NOT NULL,
    provider    TEXT NOT NULL,
    model       TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS messages (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id   INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    seq          INTEGER NOT NULL,
    role         TEXT NOT NULL,
    content      TEXT NOT NULL,
    tool_calls   TEXT,
    tool_call_id TEXT,
    UNIQUE(session_id, seq)
);
CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at DESC);
";

pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

impl Store {
    /// `<data dir>/rustedchat/sessions.db`
    pub fn default_path() -> Option<PathBuf> {
        Some(crate::paths::data_dir().join("sessions.db"))
    }

    pub fn open_default() -> Result<Self, StoreError> {
        let path = Self::default_path().ok_or_else(|| {
            StoreError::Corrupt("cannot determine the platform data directory".into())
        })?;
        Self::open(&path)
    }

    pub fn open(path: &Path) -> Result<Self, StoreError> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| StoreError::Io {
                path: dir.to_path_buf(),
                source,
            })?;
        }
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self, StoreError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, StoreError> {
        conn.pragma_update(None, "foreign_keys", true)?;
        // WAL keeps the file consistent after a crash and avoids blocking readers.
        let _ = conn.pragma_update(None, "journal_mode", "WAL");
        conn.execute_batch(SCHEMA)?;
        migrate(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>, StoreError> {
        self.conn.lock().map_err(|_| StoreError::Poisoned)
    }

    pub fn create_session(
        &self,
        title: &str,
        project_dir: &str,
        provider: &str,
        model: &str,
    ) -> Result<i64, StoreError> {
        let conn = self.lock()?;
        let t = now();
        conn.execute(
            "INSERT INTO sessions (title, project_dir, provider, model, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
            params![title, project_dir, provider, model, t],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Pinned chats first, then the newest activity.
    pub fn list_sessions(&self) -> Result<Vec<SessionInfo>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, title, project_dir, provider, model, created_at, updated_at, pinned, tags
             FROM sessions ORDER BY pinned DESC, updated_at DESC, id DESC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(SessionInfo {
                id: r.get(0)?,
                title: r.get(1)?,
                project_dir: r.get(2)?,
                provider: r.get(3)?,
                model: r.get(4)?,
                created_at: r.get(5)?,
                updated_at: r.get(6)?,
                pinned: r.get::<_, i64>(7)? != 0,
                tags: parse_tags(&r.get::<_, String>(8)?),
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    }

    pub fn set_pinned(&self, id: i64, pinned: bool) -> Result<(), StoreError> {
        self.lock()?.execute(
            "UPDATE sessions SET pinned = ?2 WHERE id = ?1",
            params![id, pinned as i64],
        )?;
        Ok(())
    }

    /// Replaces the tags of a chat (cleaned up by `parse_tags`).
    pub fn set_tags(&self, id: i64, tags: &[String]) -> Result<(), StoreError> {
        self.lock()?.execute(
            "UPDATE sessions SET tags = ?2 WHERE id = ?1",
            params![id, tags.join(",")],
        )?;
        Ok(())
    }

    pub fn rename_session(&self, id: i64, title: &str) -> Result<(), StoreError> {
        self.lock()?.execute(
            "UPDATE sessions SET title = ?2 WHERE id = ?1",
            params![id, title],
        )?;
        Ok(())
    }

    pub fn update_meta(
        &self,
        id: i64,
        project_dir: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), StoreError> {
        self.lock()?.execute(
            "UPDATE sessions SET project_dir = ?2, provider = ?3, model = ?4 WHERE id = ?1",
            params![id, project_dir, provider, model],
        )?;
        Ok(())
    }

    /// Saves the summary that replaces the first `covered` messages of the chat.
    pub fn set_summary(&self, id: i64, summary: &str, covered: usize) -> Result<(), StoreError> {
        self.lock()?.execute(
            "UPDATE sessions SET summary = ?2, summarized_count = ?3 WHERE id = ?1",
            params![id, summary, covered as i64],
        )?;
        Ok(())
    }

    /// The chat's summary and how many leading messages it covers.
    pub fn load_summary(&self, id: i64) -> Result<(Option<String>, usize), StoreError> {
        let conn = self.lock()?;
        let row = conn.query_row(
            "SELECT summary, summarized_count FROM sessions WHERE id = ?1",
            params![id],
            |r| Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?)),
        );
        match row {
            Ok((summary, count)) => Ok((summary, count.max(0) as usize)),
            Err(rusqlite::Error::QueryReturnedNoRows) => Ok((None, 0)),
            Err(e) => Err(e.into()),
        }
    }

    pub fn delete_session(&self, id: i64) -> Result<(), StoreError> {
        self.lock()?
            .execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Appends a message to the end of the session and bumps its activity time.
    pub fn append_message(&self, session_id: i64, message: &Message) -> Result<(), StoreError> {
        let mut conn = self.lock()?;
        let tx = conn.transaction()?;
        let seq: i64 = tx.query_row(
            "SELECT COALESCE(MAX(seq), -1) + 1 FROM messages WHERE session_id = ?1",
            params![session_id],
            |r| r.get(0),
        )?;
        let calls = if message.tool_calls.is_empty() {
            None
        } else {
            Some(
                serde_json::to_string(&message.tool_calls)
                    .map_err(|e| StoreError::Corrupt(e.to_string()))?,
            )
        };
        tx.execute(
            "INSERT INTO messages (session_id, seq, role, content, tool_calls, tool_call_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                session_id,
                seq,
                role_name(message.role),
                message.content,
                calls,
                message.tool_call_id
            ],
        )?;
        tx.execute(
            "UPDATE sessions SET updated_at = ?2 WHERE id = ?1",
            params![session_id, now()],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Removes the newest message (used when an unanswered prompt goes back to the input box).
    pub fn pop_last_message(&self, session_id: i64) -> Result<(), StoreError> {
        self.lock()?.execute(
            "DELETE FROM messages WHERE session_id = ?1
             AND seq = (SELECT MAX(seq) FROM messages WHERE session_id = ?1)",
            params![session_id],
        )?;
        Ok(())
    }

    /// Keeps only the first `keep` messages of the session (a message was edited
    /// or a reply is asked for again: what came after it goes).
    pub fn truncate_messages(&self, session_id: i64, keep: usize) -> Result<(), StoreError> {
        self.lock()?.execute(
            "DELETE FROM messages WHERE session_id = ?1 AND seq >= COALESCE(
                 (SELECT seq FROM messages WHERE session_id = ?1
                  ORDER BY seq LIMIT 1 OFFSET ?2),
                 (SELECT MAX(seq) + 1 FROM messages WHERE session_id = ?1))",
            params![session_id, keep as i64],
        )?;
        Ok(())
    }

    pub fn load_messages(&self, session_id: i64) -> Result<Vec<Message>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT role, content, tool_calls, tool_call_id FROM messages
             WHERE session_id = ?1 ORDER BY seq",
        )?;
        let rows = stmt.query_map(params![session_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        let mut messages = Vec::new();
        for row in rows {
            let (role, content, calls, call_id) = row?;
            let role = parse_role(&role)
                .ok_or_else(|| StoreError::Corrupt(format!("unknown role '{role}'")))?;
            let tool_calls: Vec<ToolCall> = match calls {
                Some(json) => serde_json::from_str(&json)
                    .map_err(|e| StoreError::Corrupt(format!("tool calls: {e}")))?,
                None => Vec::new(),
            };
            messages.push(Message {
                role,
                content,
                tool_calls,
                tool_call_id: call_id,
            });
        }
        Ok(messages)
    }

    pub fn session(&self, id: i64) -> Result<Option<SessionInfo>, StoreError> {
        Ok(self.list_sessions()?.into_iter().find(|s| s.id == id))
    }

    #[cfg(test)]
    fn message_count(&self, session_id: i64) -> i64 {
        self.lock()
            .and_then(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM messages WHERE session_id = ?1",
                    params![session_id],
                    |r| r.get(0),
                )
                .map_err(StoreError::from)
            })
            .unwrap_or(-1)
    }
}

/// Adds columns introduced after the first release to existing databases.
fn migrate(conn: &Connection) -> Result<(), StoreError> {
    let has_column = |name: &str| -> Result<bool, rusqlite::Error> {
        let mut stmt = conn.prepare("PRAGMA table_info(sessions)")?;
        let names = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for n in names {
            if n? == name {
                return Ok(true);
            }
        }
        Ok(false)
    };
    if !has_column("summary")? {
        conn.execute("ALTER TABLE sessions ADD COLUMN summary TEXT", [])?;
    }
    if !has_column("pinned")? {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN pinned INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    if !has_column("tags")? {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN tags TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    if !has_column("summarized_count")? {
        conn.execute(
            "ALTER TABLE sessions ADD COLUMN summarized_count INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    search::migrate(conn)?;
    Ok(())
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::System => "system",
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::Tool => "tool",
    }
}

fn parse_role(name: &str) -> Option<Role> {
    Some(match name {
        "system" => Role::System,
        "user" => Role::User,
        "assistant" => Role::Assistant,
        "tool" => Role::Tool,
        _ => return None,
    })
}

/// Most tags a chat may carry, and the longest one (characters).
pub const MAX_TAGS: usize = 6;
pub const MAX_TAG_CHARS: usize = 24;

/// Turns what the user typed ("Work, #ideas , work") into clean tags: split on
/// commas, spaces inside a tag become dashes, a leading `#` is dropped, case
/// is ignored, duplicates and empty ones disappear, and the count and length
/// are capped. Tags never contain commas, so they can be stored joined by commas.
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for raw in text.split([',', ';', '\n']) {
        let tag: String = raw
            .trim()
            .trim_start_matches('#')
            .split_whitespace()
            .collect::<Vec<_>>()
            .join("-")
            .to_lowercase()
            .chars()
            .take(MAX_TAG_CHARS)
            .collect();
        if !tag.is_empty() && !tags.contains(&tag) {
            tags.push(tag);
        }
        if tags.len() == MAX_TAGS {
            break;
        }
    }
    tags
}

/// A short chat title from the first message: first non-empty line, trimmed
/// to `max_chars` characters.
pub fn title_from(text: &str, max_chars: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("New chat");
    if line.chars().count() <= max_chars {
        return line.to_string();
    }
    let cut: String = line.chars().take(max_chars).collect();
    format!("{}…", cut.trim_end())
}

/// "just now", "5 min ago", "3 h ago", "2 d ago" or a date-like day count.
pub fn ago(now: i64, then: i64) -> String {
    let secs = (now - then).max(0);
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{} min ago", secs / 60),
        3600..=86_399 => format!("{} h ago", secs / 3600),
        86_400..=2_591_999 => format!("{} d ago", secs / 86_400),
        _ => format!("{} mo ago", secs / 2_592_000),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        Store::in_memory().expect("in-memory store")
    }

    #[test]
    fn messages_round_trip_including_tool_calls() {
        let store = store();
        let id = store
            .create_session("t", "/p", "ollama", "m")
            .expect("create");

        let mut assistant = Message::assistant("");
        assistant.tool_calls = vec![ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"привіт.txt"}"#.into(),
        }];
        let sent = vec![
            Message::user("Привіт, світе"),
            assistant,
            Message::tool_result("c1", "1\tрядок"),
            Message::assistant("Готово"),
        ];
        for m in &sent {
            store.append_message(id, m).expect("append");
        }
        assert_eq!(store.load_messages(id).expect("load"), sent);
    }

    #[test]
    fn sessions_are_listed_newest_activity_first() {
        let store = store();
        let a = store.create_session("first", "/p", "o", "m").expect("a");
        let b = store.create_session("second", "/p", "o", "m").expect("b");
        // Make `a` the most recently active one.
        store
            .lock()
            .expect("lock")
            .execute(
                "UPDATE sessions SET updated_at = updated_at - 100 WHERE id = ?1",
                params![b],
            )
            .expect("age b");
        store
            .append_message(a, &Message::user("hi"))
            .expect("append");
        let ids: Vec<i64> = store
            .list_sessions()
            .expect("list")
            .iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(ids, [a, b]);
    }

    #[test]
    fn deleting_a_session_removes_its_messages() {
        let store = store();
        let id = store.create_session("t", "/p", "o", "m").expect("create");
        store
            .append_message(id, &Message::user("x"))
            .expect("append");
        let other = store.create_session("keep", "/p", "o", "m").expect("other");
        store
            .append_message(other, &Message::user("y"))
            .expect("append");

        store.delete_session(id).expect("delete");
        assert_eq!(store.message_count(id), 0);
        assert_eq!(store.message_count(other), 1);
        assert_eq!(store.list_sessions().expect("list").len(), 1);
    }

    #[test]
    fn last_message_can_be_popped_and_metadata_updated() {
        let store = store();
        let id = store.create_session("t", "/old", "o", "m").expect("create");
        store
            .append_message(id, &Message::user("one"))
            .expect("append");
        store
            .append_message(id, &Message::user("two"))
            .expect("append");
        store.pop_last_message(id).expect("pop");
        assert_eq!(
            store.load_messages(id).expect("load"),
            vec![Message::user("one")]
        );
        // Sequence numbers continue without a clash after a pop.
        store
            .append_message(id, &Message::user("three"))
            .expect("append");
        assert_eq!(store.load_messages(id).expect("load").len(), 2);

        store
            .update_meta(id, "/new", "ollama", "qwen")
            .expect("meta");
        let info = store.session(id).expect("get").expect("exists");
        assert_eq!(
            (
                info.project_dir.as_str(),
                info.provider.as_str(),
                info.model.as_str()
            ),
            ("/new", "ollama", "qwen")
        );
        assert_eq!(info.title, "t");
    }

    #[test]
    fn a_chat_can_be_cut_back_to_its_first_messages() {
        let store = store();
        let id = store.create_session("t", "", "o", "m").expect("create");
        let other = store.create_session("u", "", "o", "m").expect("create");
        for text in ["a", "b", "c", "d"] {
            store
                .append_message(id, &Message::user(text))
                .expect("append");
        }
        store
            .append_message(other, &Message::user("x"))
            .expect("append");
        // A gap in the sequence numbers (left by a pop) does not matter.
        store.pop_last_message(id).expect("pop");
        store
            .append_message(id, &Message::user("d2"))
            .expect("append");

        store.truncate_messages(id, 5).expect("more than there are");
        assert_eq!(store.load_messages(id).expect("load").len(), 4);
        store.truncate_messages(id, 2).expect("truncate");
        assert_eq!(
            store.load_messages(id).expect("load"),
            vec![Message::user("a"), Message::user("b")]
        );
        store
            .append_message(id, &Message::user("e"))
            .expect("append");
        assert_eq!(store.load_messages(id).expect("load").len(), 3);
        store.truncate_messages(id, 0).expect("all");
        assert!(store.load_messages(id).expect("load").is_empty());
        assert_eq!(
            store.load_messages(other).expect("load"),
            vec![Message::user("x")],
            "other chats are left alone"
        );
    }

    #[test]
    fn data_survives_reopening_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("sessions.db");
        let id = {
            let store = Store::open(&path).expect("open");
            let id = store
                .create_session("kept", "/p", "o", "m")
                .expect("create");
            store
                .append_message(id, &Message::user("remember me"))
                .expect("append");
            id
        };
        let store = Store::open(&path).expect("reopen");
        assert_eq!(store.list_sessions().expect("list")[0].title, "kept");
        assert_eq!(
            store.load_messages(id).expect("load")[0].content,
            "remember me"
        );
    }

    #[test]
    fn titles_are_short_single_lines() {
        assert_eq!(title_from("  hello world \nsecond line", 40), "hello world");
        assert_eq!(title_from("\n\n", 40), "New chat");
        assert_eq!(
            title_from(&"я".repeat(100), 10),
            format!("{}…", "я".repeat(10))
        );
    }

    #[test]
    fn relative_times_read_naturally() {
        assert_eq!(ago(1000, 1000), "just now");
        assert_eq!(ago(1000, 1000 - 125), "2 min ago");
        assert_eq!(ago(100_000, 100_000 - 7300), "2 h ago");
        assert_eq!(ago(1_000_000, 1_000_000 - 3 * 86_400), "3 d ago");
        assert_eq!(ago(10, 20), "just now", "clock skew never goes negative");
    }

    #[test]
    fn summaries_are_saved_per_session() {
        let store = store();
        let a = store.create_session("a", "/p", "o", "m").expect("a");
        let b = store.create_session("b", "/p", "o", "m").expect("b");
        assert_eq!(store.load_summary(a).expect("load"), (None, 0));
        store
            .set_summary(a, "The user fixes a bug in main.rs.", 6)
            .expect("set");
        assert_eq!(
            store.load_summary(a).expect("load"),
            (Some("The user fixes a bug in main.rs.".to_string()), 6)
        );
        assert_eq!(store.load_summary(b).expect("load"), (None, 0));
        assert_eq!(store.load_summary(999).expect("load"), (None, 0));
    }

    #[test]
    fn an_old_database_without_summary_columns_is_upgraded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("old.db");
        {
            // The schema as shipped before summaries existed.
            let conn = Connection::open(&path).expect("open");
            conn.execute_batch(
                "CREATE TABLE sessions (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL,
                    project_dir TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL,
                    created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
                 INSERT INTO sessions (title, project_dir, provider, model, created_at, updated_at)
                    VALUES ('old chat', '/p', 'o', 'm', 1, 1);",
            )
            .expect("old schema");
        }
        let store = Store::open(&path).expect("upgrade");
        assert_eq!(store.list_sessions().expect("list")[0].title, "old chat");
        assert_eq!(store.load_summary(1).expect("load"), (None, 0));
        store.set_summary(1, "s", 2).expect("set");
        assert_eq!(
            store.load_summary(1).expect("load"),
            (Some("s".to_string()), 2)
        );
        // Opening twice must not try to add the columns again.
        drop(store);
        Store::open(&path).expect("reopen");
    }

    #[test]
    fn a_chat_can_be_renamed_without_touching_its_content() {
        let store = store();
        let id = store
            .create_session("ping", "/p", "o", "m")
            .expect("create");
        store
            .append_message(id, &Message::user("hello"))
            .expect("append");
        let before = store.session(id).expect("get").expect("exists");
        store
            .rename_session(id, "Migrate the config to TOML")
            .expect("rename");
        let after = store.session(id).expect("get").expect("exists");
        assert_eq!(after.title, "Migrate the config to TOML");
        assert_eq!(
            (after.project_dir, after.model, after.created_at),
            (before.project_dir, before.model, before.created_at)
        );
        assert_eq!(store.load_messages(id).expect("load").len(), 1);
        // Renaming an unknown chat is harmless.
        store.rename_session(999, "x").expect("no-op");
    }

    #[test]
    fn pinned_chats_stay_on_top_whatever_their_age() {
        let store = store();
        let old = store.create_session("old", "", "o", "m").expect("create");
        std::thread::sleep(std::time::Duration::from_millis(5));
        let newer = store.create_session("newer", "", "o", "m").expect("create");
        assert!(
            store
                .list_sessions()
                .expect("list")
                .iter()
                .all(|s| !s.pinned)
        );
        store.set_pinned(old, true).expect("pin");
        let list = store.list_sessions().expect("list");
        assert_eq!(list.iter().map(|s| s.id).collect::<Vec<_>>(), [old, newer]);
        assert!(list[0].pinned && !list[1].pinned);
        store.set_pinned(old, false).expect("unpin");
        assert!(
            store
                .list_sessions()
                .expect("list")
                .iter()
                .all(|s| !s.pinned)
        );
        // Pinning an unknown chat is harmless.
        store.set_pinned(999, true).expect("no-op");
    }

    #[test]
    fn tags_are_stored_and_come_back_clean() {
        let store = store();
        let id = store.create_session("t", "", "o", "m").expect("create");
        assert!(
            store
                .session(id)
                .expect("get")
                .expect("some")
                .tags
                .is_empty()
        );
        store
            .set_tags(id, &parse_tags("Work, #Big Idea , work,,"))
            .expect("tags");
        assert_eq!(
            store.session(id).expect("get").expect("some").tags,
            ["work", "big-idea"]
        );
        store.set_tags(id, &[]).expect("clear");
        assert!(
            store
                .session(id)
                .expect("get")
                .expect("some")
                .tags
                .is_empty()
        );
    }

    #[test]
    fn typed_tags_are_cleaned_and_capped() {
        assert_eq!(parse_tags(""), Vec::<String>::new());
        assert_eq!(parse_tags(" , ,; "), Vec::<String>::new());
        assert_eq!(parse_tags("#a, A , b c"), ["a", "b-c"]);
        assert_eq!(parse_tags("щука, Озеро"), ["щука", "озеро"]);
        let many = (0..20)
            .map(|i| format!("t{i}"))
            .collect::<Vec<_>>()
            .join(",");
        assert_eq!(parse_tags(&many).len(), MAX_TAGS);
        let long = parse_tags(&"x".repeat(100));
        assert_eq!(long[0].chars().count(), MAX_TAG_CHARS);
    }

    #[test]
    fn an_old_database_without_pin_and_tag_columns_is_upgraded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("old.db");
        {
            let conn = Connection::open(&path).expect("open");
            conn.execute_batch(
                "CREATE TABLE sessions (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL,
                    project_dir TEXT NOT NULL, provider TEXT NOT NULL, model TEXT NOT NULL,
                    created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, summary TEXT,
                    summarized_count INTEGER NOT NULL DEFAULT 0);
                 INSERT INTO sessions (title, project_dir, provider, model, created_at, updated_at)
                    VALUES ('kept', '/p', 'o', 'm', 1, 1);",
            )
            .expect("schema before pins and tags");
        }
        let store = Store::open(&path).expect("upgrade");
        let s = &store.list_sessions().expect("list")[0];
        assert_eq!(s.title, "kept");
        assert!(!s.pinned && s.tags.is_empty());
        store.set_pinned(1, true).expect("pin");
        drop(store);
        let store = Store::open(&path).expect("reopen");
        assert!(store.list_sessions().expect("list")[0].pinned);
    }

    /// Opens a copy of a real database (path in RUSTEDCHAT_DB_COPY) and checks that it upgrades.
    #[test]
    #[ignore = "needs RUSTEDCHAT_DB_COPY=<copy of sessions.db>"]
    fn a_copy_of_the_real_database_upgrades_and_keeps_every_chat() {
        let path = std::env::var("RUSTEDCHAT_DB_COPY").expect("path of a copy");
        let store = Store::open(Path::new(&path)).expect("opens and upgrades");
        let list = store.list_sessions().expect("list");
        println!("{} chats", list.len());
        for s in &list {
            let n = store.load_messages(s.id).expect("messages").len();
            println!(
                "  #{} {:?} pinned={} tags={:?} messages={n}",
                s.id, s.title, s.pinned, s.tags
            );
        }
        assert!(!list.is_empty());
        store.set_pinned(list[0].id, true).expect("pin works");
        store
            .set_tags(list[0].id, &parse_tags("test"))
            .expect("tags work");
        assert!(store.list_sessions().expect("list")[0].pinned);
    }
}
