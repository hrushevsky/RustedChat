//! Changing the conversation after the fact: edit one of your messages and send
//! it again, or ask for a new answer to your last message. Both drop what came
//! after that point, on screen and in the saved chat.

use super::*;

/// How an undo or a revert is told to the model, at the start of the next message.
pub(super) const UNDO_NOTE_START: &str = "(Note: the user undid ";

/// A message of yours being edited in the message box.
pub(super) struct Editing {
    /// Index in `entries` of the message being replaced.
    pub(super) index: usize,
    /// How many entries there were when the edit began: rows added since (a
    /// link that was read, say) belong to the new message and are kept.
    seen: usize,
    /// What the message box held before, put back on Cancel.
    draft: String,
    draft_attachments: Vec<Attachment>,
    draft_notes: Vec<String>,
}

/// What can be done to a row of the chat right now.
#[derive(Clone, Copy, Default)]
pub(super) struct RowActions {
    /// Show the Edit button (a message of yours).
    pub(super) edit: bool,
    /// This message is the one being edited.
    pub(super) editing: bool,
    /// Show the Regenerate button (the last reply).
    pub(super) regenerate: bool,
    /// Code mode: a new answer does not undo the files the old one changed.
    pub(super) code: bool,
}

/// A button pressed on a row of the chat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RowClick {
    Edit(usize),
    Regenerate,
}

impl ChatApp {
    /// Nothing is running or waiting, so the chat may be changed.
    pub(super) fn chat_idle(&self) -> bool {
        self.turn.is_none()
            && self.link_fetch.is_none()
            && !self.compacting
            && self.pending_approval.is_none()
    }

    /// Whether the row at `index` is a message of yours that may be edited: not
    /// inside the part of the chat that was summarized away.
    pub(super) fn editable(&self, index: usize) -> bool {
        let is_user = matches!(
            self.entries.get(index),
            Some(Entry::Message(m)) if m.role == Role::User
        );
        is_user && self.chat_idle() && self.message_ordinal(index) >= self.summarized_count
    }

    /// How many messages come before the row at `index`.
    fn message_ordinal(&self, index: usize) -> usize {
        self.entries[..index.min(self.entries.len())]
            .iter()
            .filter_map(Entry::message)
            .count()
    }

    /// The row of your message whose answer can be asked for again: the last
    /// message of the chat must be the model's reply to it.
    pub(super) fn regenerable(&self) -> Option<usize> {
        if !self.chat_idle() {
            return None;
        }
        let last = self.entries.iter().rposition(|e| e.message().is_some())?;
        if self.entries[last].message()?.role != Role::Assistant {
            return None;
        }
        let user = self.entries[..last]
            .iter()
            .rposition(|e| matches!(e, Entry::Message(m) if m.role == Role::User))?;
        (self.message_ordinal(user) >= self.summarized_count).then_some(user)
    }

    pub(super) fn on_row_click(&mut self, click: RowClick, ctx: &egui::Context) {
        match click {
            RowClick::Edit(index) => self.start_edit(index),
            RowClick::Regenerate => self.regenerate(ctx),
        }
    }

    /// Puts one of your messages back into the message box (its attached files
    /// back as attachments). Sending it then replaces the message and what follows.
    pub(super) fn start_edit(&mut self, index: usize) {
        if !self.editable(index) {
            return;
        }
        let Some(Entry::Message(message)) = self.entries.get(index) else {
            return;
        };
        let (notes, body) = split_undo_notes(&message.content);
        let (files, typed) = attach::split(body);
        let typed = typed.to_string();
        let files: Vec<Attachment> = files
            .into_iter()
            .map(|f| Attachment {
                name: f.name,
                text: f.text,
            })
            .collect();
        // Switching to another message keeps the draft from before the first edit.
        let (draft, draft_attachments, draft_notes, seen) = match self.editing.take() {
            Some(old) => (old.draft, old.draft_attachments, old.draft_notes, old.seen),
            None => (
                std::mem::take(&mut self.input),
                std::mem::take(&mut self.attachments),
                std::mem::take(&mut self.undo_notes),
                self.entries.len(),
            ),
        };
        self.input = typed;
        self.attachments = files;
        // Undos told with the old message, then any still waiting to be told.
        self.undo_notes = notes;
        self.undo_notes.extend(draft_notes.iter().cloned());
        self.attach_error = None;
        self.editing = Some(Editing {
            index,
            seen,
            draft,
            draft_attachments,
            draft_notes,
        });
        self.focus_input = true;
    }

    /// Leaves the edit: the message box gets back what it held before.
    pub(super) fn cancel_edit(&mut self) {
        if let Some(editing) = self.editing.take() {
            self.input = editing.draft;
            self.attachments = editing.draft_attachments;
            self.undo_notes = editing.draft_notes;
            self.attach_error = None;
        }
    }

    /// Called by `send` just before the new message is added: when a message is
    /// being edited, it and everything after it go (rows added since the edit
    /// began, such as "Read the link ...", stay).
    pub(super) fn apply_edit(&mut self) {
        let Some(editing) = self.editing.take() else {
            return;
        };
        if !self.editable(editing.index) {
            return;
        }
        let from = editing.seen.clamp(editing.index, self.entries.len());
        let newer: Vec<Entry> = self
            .entries
            .drain(from..)
            .filter(|e| e.message().is_none())
            .collect();
        self.cut_chat(editing.index);
        self.entries.extend(newer);
    }

    /// Asks the model again for an answer to your last message; the old answer
    /// (with its tool calls) goes.
    pub(super) fn regenerate(&mut self, ctx: &egui::Context) {
        let Some(user) = self.regenerable() else {
            return;
        };
        let (provider, model) = match self.turn_target() {
            Ok(target) => target,
            Err(msg) => {
                self.entries.push(Entry::Error(msg));
                return;
            }
        };
        self.cancel_edit();
        self.cut_chat(user + 1);
        self.refresh_sessions();
        self.launch_turn(ctx, provider, model);
    }

    /// Keeps the rows before `index` and drops the rest, also from the saved chat.
    fn cut_chat(&mut self, index: usize) {
        let index = index.min(self.entries.len());
        let keep = self.message_ordinal(index);
        self.entries.truncate(index);
        if let (Some(store), Some(id)) = (&self.store, self.current_session)
            && let Err(e) = store.truncate_messages(id, keep)
        {
            self.store_error = Some(e.to_string());
        }
        self.plan_ready = false;
        self.compact_offer = false;
        self.last_usage = None;
        self.calibration = None;
    }
}

/// Splits the undo notes off the start of a message you sent: (the notes, the rest).
pub(super) fn split_undo_notes(content: &str) -> (Vec<String>, &str) {
    if !content.starts_with(UNDO_NOTE_START) {
        return (Vec::new(), content);
    }
    let Some((head, rest)) = content.split_once("\n\n") else {
        return (Vec::new(), content);
    };
    if !head.lines().all(|l| l.starts_with(UNDO_NOTE_START)) {
        return (Vec::new(), content);
    }
    (head.lines().map(str::to_string).collect(), rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_notes_are_found_only_at_the_start() {
        let note = format!("{UNDO_NOTE_START}edit a.rs.)");
        let two = format!("{note}\n{note}\n\nfix it");
        assert_eq!(
            split_undo_notes(&two),
            (vec![note.clone(), note.clone()], "fix it")
        );
        assert_eq!(
            split_undo_notes("hello\n\nthere"),
            (vec![], "hello\n\nthere")
        );
        let mixed = format!("{note}\nnot a note\n\ntext");
        assert_eq!(split_undo_notes(&mixed), (vec![], mixed.as_str()));
    }
}
