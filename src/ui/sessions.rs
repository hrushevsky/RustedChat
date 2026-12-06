//! Saved chats: opening, storing, renaming, pinning, tagging and deleting.

use super::*;

impl ChatApp {
    pub(super) fn refresh_sessions(&mut self) {
        let Some(store) = &self.store else { return };
        match store.list_sessions() {
            Ok(list) => {
                self.sessions = list;
                self.search.invalidate();
            }
            Err(e) => self.store_error = Some(e.to_string()),
        }
    }

    /// The folder stored with a chat; empty for a plain conversation.
    pub(super) fn session_project(&self) -> String {
        if self.use_project {
            // Never empty: an empty folder marks a plain Chat conversation.
            let dir = self.project_dir.trim();
            if dir.is_empty() {
                "(no folder)".to_string()
            } else {
                dir.to_string()
            }
        } else {
            String::new()
        }
    }

    pub(super) fn new_chat(&mut self) {
        self.stop();
        self.cancel_edit();
        self.turn = None; // late events of the old turn are ignored by id
        self.streaming = None;
        self.thinking = None;
        self.entries.clear();
        self.plan_ready = false;
        self.executing_plan = false;
        self.current_session = None;
        self.reset_summary();
        self.last_usage = None;
        self.calibration = None;
        self.undo_notes.clear();
        self.jump = None;
        self.focus_input = true;
        // A model chosen while the old chat was running (e.g. a fresh download).
        if let Some(wanted) = self.pending_select.clone()
            && self
                .slots
                .get(self.selected_provider)
                .is_some_and(|s| s.models.iter().any(|m| m.id == wanted))
        {
            self.use_model(wanted);
            self.pending_select = None;
        }
    }

    /// Saves a message to the open chat. The chat is created on the first user
    /// message (`title_source` is the text its title comes from).
    pub(super) fn persist_message(&mut self, message: &Message, title_source: Option<&str>) {
        let Some(store) = &self.store else { return };
        let (provider, model) = self
            .current_model()
            .map(|(slot, m)| (slot.config.name.clone(), m.id.clone()))
            .unwrap_or_default();
        let id = match (self.current_session, title_source) {
            (Some(id), _) => {
                let _ = store.update_meta(id, &self.session_project(), &provider, &model);
                id
            }
            (None, Some(source)) => {
                let title = storage::title_from(source, 48);
                match store.create_session(&title, &self.session_project(), &provider, &model) {
                    Ok(id) => {
                        self.current_session = Some(id);
                        id
                    }
                    Err(e) => {
                        self.store_error = Some(e.to_string());
                        return;
                    }
                }
            }
            (None, None) => return,
        };
        if let Err(e) = store.append_message(id, message) {
            self.store_error = Some(e.to_string());
        }
    }

    /// Undoes [`persist_message`](Self::persist_message) for the newest message;
    /// a chat left empty by that is removed.
    pub(super) fn forget_last_persisted_message(&mut self) {
        let (Some(store), Some(id)) = (&self.store, self.current_session) else {
            return;
        };
        let _ = store.pop_last_message(id);
        if self.entries.iter().all(|e| e.message().is_none()) {
            let _ = store.delete_session(id);
            self.current_session = None;
        }
        self.refresh_sessions();
    }

    pub(super) fn open_session(&mut self, id: i64) {
        if self.turn.is_some() {
            return;
        }
        self.cancel_edit();
        let Some(store) = &self.store else { return };
        let messages = match store.load_messages(id) {
            Ok(m) => m,
            Err(e) => {
                self.entries
                    .push(Entry::Error(format!("Cannot open this chat: {e}")));
                return;
            }
        };
        let info = self.sessions.iter().find(|s| s.id == id).cloned();
        let (summary, covered) = store.load_summary(id).unwrap_or((None, 0));
        self.entries = messages.into_iter().map(Entry::Message).collect();
        self.summary = summary;
        self.summarized_count = covered;
        self.compact_offer = false;
        self.current_session = Some(id);
        self.plan_ready = false;
        self.executing_plan = false;
        self.streaming = None;
        self.thinking = None;
        self.pending_approval = None;
        self.last_usage = None;
        self.calibration = None;
        self.undo_notes.clear();
        self.input.clear();
        if let Some(info) = info {
            // The chat's kind decides the mode; the folder is restored if it still exists.
            self.set_use_project(!info.project_dir.is_empty());
            if !info.project_dir.is_empty() && Path::new(&info.project_dir).is_dir() {
                self.project_dir = info.project_dir.clone();
            }
            if let Some(pi) = self
                .slots
                .iter()
                .position(|s| s.config.name == info.provider)
            {
                self.selected_provider = pi;
                let slot = &mut self.slots[pi];
                if slot.models.iter().any(|m| m.id == info.model) {
                    slot.selected_model = Some(info.model.clone());
                }
            }
        }
        self.focus_input = true;
    }

    /// Saves a new title for a chat. Blank titles are ignored; line breaks
    /// become spaces and the length is capped.
    pub(super) fn rename_session(&mut self, id: i64, title: &str) {
        let title: String = title
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .chars()
            .take(MAX_TITLE_CHARS)
            .collect();
        if title.is_empty() {
            return;
        }
        if let Some(store) = &self.store
            && let Err(e) = store.rename_session(id, &title)
        {
            self.entries
                .push(Entry::Error(format!("Cannot rename the chat: {e}")));
            return;
        }
        self.refresh_sessions();
    }

    pub(super) fn set_session_pinned(&mut self, id: i64, pinned: bool) {
        if let Some(store) = &self.store
            && let Err(e) = store.set_pinned(id, pinned)
        {
            self.entries
                .push(Entry::Error(format!("Cannot pin the chat: {e}")));
            return;
        }
        self.refresh_sessions();
    }

    /// Saves the tags typed for a chat (cleaned up; an empty text removes them).
    pub(super) fn set_session_tags(&mut self, id: i64, text: &str) {
        let tags = storage::parse_tags(text);
        if let Some(store) = &self.store
            && let Err(e) = store.set_tags(id, &tags)
        {
            self.entries
                .push(Entry::Error(format!("Cannot save the tags: {e}")));
            return;
        }
        self.refresh_sessions();
    }

    pub(super) fn delete_session(&mut self, id: i64) {
        if let Some(store) = &self.store
            && let Err(e) = store.delete_session(id)
        {
            self.entries
                .push(Entry::Error(format!("Cannot delete the chat: {e}")));
            return;
        }
        if self.current_session == Some(id) {
            self.new_chat();
        }
        self.refresh_sessions();
    }
}
