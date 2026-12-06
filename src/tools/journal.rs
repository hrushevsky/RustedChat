//! Journal of file changes made by the agent, with backups and "undo last change".
//!
//! Every approved change is recorded with the previous content (kept in memory
//! and also written to a backup directory, so it survives a crash). Undo
//! restores the previous content, but refuses when the file was modified after
//! the agent's change so that newer edits are never lost.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Keeps memory bounded: the oldest records are dropped beyond this many.
const MAX_RECORDS: usize = 100;

#[derive(Debug, Clone)]
struct ChangeRecord {
    label: String,
    abs: PathBuf,
    /// `None` = the file did not exist before the change.
    before: Option<Vec<u8>>,
    after: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct ChangeJournal {
    records: Mutex<Vec<ChangeRecord>>,
    counter: AtomicUsize,
    /// Goes up with every record, undo and revert (lets views know when to rebuild).
    revision: AtomicUsize,
    backup_dir: Option<PathBuf>,
}

/// Everything the agent did to one file, folded together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileChange {
    pub abs: PathBuf,
    /// The content before the agent's first change (`None` = it created the file).
    pub original: Option<Vec<u8>>,
    /// The content after the agent's last change.
    pub latest: Vec<u8>,
    /// What each change was, oldest first.
    pub labels: Vec<String>,
    /// The file on disk is no longer what the agent left (someone edited it since).
    pub changed_since: bool,
}

impl ChangeJournal {
    /// `backup_dir`: where previous file versions are also written (optional).
    pub fn new(backup_dir: Option<PathBuf>) -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            counter: AtomicUsize::new(0),
            revision: AtomicUsize::new(0),
            backup_dir,
        }
    }

    pub fn record(&self, label: String, abs: &Path, before: Option<Vec<u8>>, after: Vec<u8>) {
        if let (Some(dir), Some(bytes)) = (&self.backup_dir, &before) {
            let n = self.counter.fetch_add(1, Ordering::SeqCst) + 1;
            let name = abs
                .file_name()
                .map(|n| n.to_string_lossy())
                .unwrap_or_default();
            let target = dir.join(format!("{n:04}-{name}.bak"));
            if std::fs::create_dir_all(dir).is_ok() {
                let _ = std::fs::write(target, bytes);
            }
        }
        if let Ok(mut records) = self.records.lock() {
            records.push(ChangeRecord {
                label,
                abs: abs.to_path_buf(),
                before,
                after,
            });
            if records.len() > MAX_RECORDS {
                records.remove(0);
            }
        }
        self.revision.fetch_add(1, Ordering::SeqCst);
    }

    /// How many different files the recorded changes touch (no disk access).
    pub fn file_count(&self) -> usize {
        let Ok(records) = self.records.lock() else {
            return 0;
        };
        let mut seen: Vec<&Path> = Vec::new();
        for r in records.iter() {
            if !seen.contains(&r.abs.as_path()) {
                seen.push(&r.abs);
            }
        }
        seen.len()
    }

    /// A number that changes whenever the journal does.
    pub fn revision(&self) -> usize {
        self.revision.load(Ordering::SeqCst)
    }

    /// The changed files, in the order the agent first touched them.
    pub fn files(&self) -> Vec<FileChange> {
        let Ok(records) = self.records.lock() else {
            return Vec::new();
        };
        let mut files: Vec<FileChange> = Vec::new();
        for r in records.iter() {
            match files.iter_mut().find(|f| f.abs == r.abs) {
                Some(f) => {
                    f.latest = r.after.clone();
                    f.labels.push(r.label.clone());
                }
                None => files.push(FileChange {
                    abs: r.abs.clone(),
                    original: r.before.clone(),
                    latest: r.after.clone(),
                    labels: vec![r.label.clone()],
                    changed_since: false,
                }),
            }
        }
        for f in &mut files {
            f.changed_since = std::fs::read(&f.abs)
                .ok()
                .is_some_and(|now| now != f.latest);
        }
        files
    }

    /// Puts one file back as it was before the agent's first change to it and
    /// forgets its changes. Returns how many changes were reverted. Refuses,
    /// like undo, when the file was modified after the agent's last change.
    pub fn revert_file(&self, abs: &Path) -> Result<usize, String> {
        let mut records = self
            .records
            .lock()
            .map_err(|_| "change journal is unavailable".to_string())?;
        let mine: Vec<&ChangeRecord> = records.iter().filter(|r| r.abs == abs).collect();
        let (Some(first), Some(last)) = (mine.first(), mine.last()) else {
            return Err(format!("no changes to {} are recorded", abs.display()));
        };
        let current = std::fs::read(abs).ok();
        if current
            .as_deref()
            .is_some_and(|c| c != last.after.as_slice())
        {
            return Err(format!(
                "{} was modified after the model's last change, so it was not reverted \
                 (your newer edits are kept)",
                abs.display()
            ));
        }
        match &first.before {
            Some(before) => write_atomic(abs, before)
                .map_err(|e| format!("cannot restore {}: {e}", abs.display()))?,
            None => {
                if current.is_some() {
                    std::fs::remove_file(abs)
                        .map_err(|e| format!("cannot remove {}: {e}", abs.display()))?;
                }
            }
        }
        let count = mine.len();
        records.retain(|r| r.abs != abs);
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(count)
    }

    pub fn len(&self) -> usize {
        self.records.lock().map(|r| r.len()).unwrap_or(0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Description of the change that [`undo_last`](Self::undo_last) would revert.
    pub fn last_label(&self) -> Option<String> {
        self.records.lock().ok()?.last().map(|r| r.label.clone())
    }

    /// Reverts the most recent change and returns its description.
    pub fn undo_last(&self) -> Result<String, String> {
        let mut records = self
            .records
            .lock()
            .map_err(|_| "change journal is unavailable".to_string())?;
        let Some(record) = records.last().cloned() else {
            return Err("there is nothing to undo".into());
        };

        let current = std::fs::read(&record.abs).ok();
        if current
            .as_deref()
            .is_some_and(|c| c != record.after.as_slice())
        {
            return Err(format!(
                "{} was modified after that change, so it was not reverted (your newer edits are kept)",
                record.abs.display()
            ));
        }
        match &record.before {
            Some(before) => write_atomic(&record.abs, before)
                .map_err(|e| format!("cannot restore {}: {e}", record.abs.display()))?,
            None => {
                if current.is_some() {
                    std::fs::remove_file(&record.abs)
                        .map_err(|e| format!("cannot remove {}: {e}", record.abs.display()))?;
                }
            }
        }
        records.pop();
        self.revision.fetch_add(1, Ordering::SeqCst);
        Ok(record.label)
    }
}

/// Writes through a temporary file in the same directory and renames it into
/// place, so readers never see a half-written file. Keeps the permissions of
/// an existing file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "path has no parent directory",
        )
    })?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy())
        .unwrap_or_default();
    let tmp = dir.join(format!(".{name}.rustedchat-tmp-{}", std::process::id()));
    std::fs::write(&tmp, bytes)?;
    if let Ok(meta) = std::fs::metadata(path) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_restores_the_previous_content_in_lifo_order() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.txt");
        let journal = ChangeJournal::new(None);

        std::fs::write(&file, "v1").expect("write");
        write_atomic(&file, b"v2").expect("write");
        journal.record(
            "edit a.txt (1)".into(),
            &file,
            Some(b"v1".to_vec()),
            b"v2".to_vec(),
        );
        write_atomic(&file, b"v3").expect("write");
        journal.record(
            "edit a.txt (2)".into(),
            &file,
            Some(b"v2".to_vec()),
            b"v3".to_vec(),
        );

        assert_eq!(journal.len(), 2);
        assert_eq!(journal.last_label().as_deref(), Some("edit a.txt (2)"));
        assert_eq!(journal.undo_last().as_deref(), Ok("edit a.txt (2)"));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "v2");
        assert_eq!(journal.undo_last().as_deref(), Ok("edit a.txt (1)"));
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "v1");
        assert!(journal.is_empty());
        assert!(journal.undo_last().is_err());
    }

    #[test]
    fn undoing_a_created_file_deletes_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("new.txt");
        write_atomic(&file, b"hello").expect("write");
        let journal = ChangeJournal::new(None);
        journal.record("create new.txt".into(), &file, None, b"hello".to_vec());
        journal.undo_last().expect("undo");
        assert!(!file.exists());
    }

    #[test]
    fn newer_manual_edits_are_never_overwritten() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.txt");
        let journal = ChangeJournal::new(None);
        write_atomic(&file, b"agent version").expect("write");
        journal.record(
            "edit".into(),
            &file,
            Some(b"original".to_vec()),
            b"agent version".to_vec(),
        );
        std::fs::write(&file, "my own newer edit").expect("write");

        let err = journal.undo_last().expect_err("must refuse");
        assert!(err.contains("modified after"), "{err}");
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "my own newer edit"
        );
        assert_eq!(journal.len(), 1, "the record stays available");
    }

    #[test]
    fn undo_restores_a_file_deleted_in_the_meantime() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("a.txt");
        let journal = ChangeJournal::new(None);
        journal.record(
            "edit".into(),
            &file,
            Some(b"original".to_vec()),
            b"x".to_vec(),
        );
        journal.undo_last().expect("undo");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "original");
    }

    #[test]
    fn backups_are_written_to_disk_and_the_journal_is_bounded() {
        let dir = tempfile::tempdir().expect("tempdir");
        let backups = dir.path().join("backups");
        let file = dir.path().join("a.txt");
        let journal = ChangeJournal::new(Some(backups.clone()));
        journal.record(
            "edit".into(),
            &file,
            Some(b"old content".to_vec()),
            b"new".to_vec(),
        );
        let saved: Vec<_> = std::fs::read_dir(&backups)
            .expect("dir")
            .flatten()
            .collect();
        assert_eq!(saved.len(), 1);
        assert_eq!(
            std::fs::read(saved[0].path()).expect("read"),
            b"old content"
        );

        for i in 0..(MAX_RECORDS + 10) {
            journal.record(format!("c{i}"), &file, None, vec![]);
        }
        assert_eq!(journal.len(), MAX_RECORDS);
    }

    #[test]
    fn changes_are_folded_per_file_and_one_file_can_be_reverted_alone() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.txt");
        let b = dir.path().join("b.txt");
        let journal = ChangeJournal::new(None);
        std::fs::write(&a, "a1").expect("write");
        let start = journal.revision();

        write_atomic(&a, b"a2").expect("write");
        journal.record(
            "edit a (1)".into(),
            &a,
            Some(b"a1".to_vec()),
            b"a2".to_vec(),
        );
        write_atomic(&b, b"b1").expect("write");
        journal.record("create b".into(), &b, None, b"b1".to_vec());
        write_atomic(&a, b"a3").expect("write");
        journal.record(
            "edit a (2)".into(),
            &a,
            Some(b"a2".to_vec()),
            b"a3".to_vec(),
        );
        assert!(journal.revision() > start);

        let files = journal.files();
        assert_eq!(files.len(), 2);
        assert_eq!(journal.file_count(), 2);
        assert_eq!(files[0].abs, a);
        assert_eq!(files[0].original.as_deref(), Some(&b"a1"[..]));
        assert_eq!(files[0].latest, b"a3");
        assert_eq!(files[0].labels, ["edit a (1)", "edit a (2)"]);
        assert!(!files[0].changed_since);
        assert_eq!(files[1].original, None, "b was created");

        // All of a's changes go at once; b is left alone.
        assert_eq!(journal.revert_file(&a), Ok(2));
        assert_eq!(std::fs::read_to_string(&a).expect("read"), "a1");
        assert_eq!(std::fs::read_to_string(&b).expect("read"), "b1");
        assert_eq!(journal.len(), 1);
        assert_eq!(journal.last_label().as_deref(), Some("create b"));
        assert!(journal.revert_file(&a).is_err(), "nothing left for a");

        // A created file is removed again.
        assert_eq!(journal.revert_file(&b), Ok(1));
        assert!(!b.exists());
        assert!(journal.is_empty());
    }

    #[test]
    fn a_file_edited_since_is_not_reverted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = dir.path().join("a.txt");
        let journal = ChangeJournal::new(None);
        write_atomic(&a, b"agent").expect("write");
        journal.record(
            "edit".into(),
            &a,
            Some(b"original".to_vec()),
            b"agent".to_vec(),
        );
        std::fs::write(&a, "mine").expect("write");

        assert!(journal.files()[0].changed_since);
        let err = journal.revert_file(&a).expect_err("must refuse");
        assert!(err.contains("modified after"), "{err}");
        assert_eq!(std::fs::read_to_string(&a).expect("read"), "mine");
        assert_eq!(journal.len(), 1, "the record stays");
    }

    #[test]
    fn atomic_write_keeps_permissions_and_leaves_no_temp_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let file = dir.path().join("script.sh");
        std::fs::write(&file, "old").expect("write");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        }
        write_atomic(&file, b"new").expect("write");
        assert_eq!(std::fs::read_to_string(&file).expect("read"), "new");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
        let leftovers = std::fs::read_dir(dir.path()).expect("dir").count();
        assert_eq!(leftovers, 1);
    }
}
