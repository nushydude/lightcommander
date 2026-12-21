use crate::model::location::WidePath;
use crate::shell::file_ops::{
    FileIdentity, FileStamp, UndoRefusal, capture_file_identity, capture_file_stamp,
    check_created_file_unchanged, check_recycle_safety,
};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;

/// Maximum number of reversible file operations retained in memory.
/// Intentionally bounded and never persisted to `settings.json`.
pub const MAX_UNDO_OPS: usize = 20;

/// Maximum file payload retained in memory for replaying small created files (such as `.lnk` shortcuts).
pub const MAX_UNDO_FILE_CONTENT_BYTES: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoOp {
    Rename {
        dir: WidePath,
        old_name: String,
        new_name: String,
        identity: Option<FileIdentity>,
    },
    BatchRename {
        dir: WidePath,
        /// `(old_name, new_name)` pairs in forward application order.
        items: Vec<(String, String)>,
        /// Captured `FileIdentity` for each entry in `items`.
        identities: Vec<Option<FileIdentity>>,
    },
    Move {
        /// `(from, to)` pairs in forward application order.
        items: Vec<(WidePath, WidePath)>,
        /// Captured `FileIdentity` for each moved entry in `items`.
        identities: Vec<Option<FileIdentity>>,
    },
    NewFolder {
        path: WidePath,
        identity: Option<FileIdentity>,
    },
    NewFile {
        path: WidePath,
        /// State right after creation. Undo refuses once the file no longer matches it.
        stamp: Option<FileStamp>,
        /// Exact bytes to restore on Redo (e.g. `.lnk` shortcut payload).
        contents: Option<Vec<u8>>,
    },
    Recycle {
        /// Exact `(original_path, recycle_path)` pairs that completed.
        pairs: Vec<(WidePath, WidePath)>,
    },
}

/// Deferred history transition for a queued `ops_sta` Undo or Redo operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PendingUndoTransition {
    /// Queued Undo: push to redo on success, restore to undo on failure/cancel.
    Undo(UndoOp),
    /// Queued Redo: push to undo (keeping remaining redo) on success, restore to redo on failure/cancel.
    Redo(UndoOp),
}

impl UndoOp {
    /// Human-readable short description used in menus and status notices.
    pub fn label(&self) -> String {
        match self {
            UndoOp::Rename {
                old_name, new_name, ..
            } => format!("Rename '{old_name}' to '{new_name}'"),
            UndoOp::BatchRename { items, .. } => {
                if items.len() == 1 {
                    let (old_name, new_name) = &items[0];
                    format!("Rename '{old_name}' to '{new_name}'")
                } else {
                    format!("Multi-rename {} items", items.len())
                }
            }
            UndoOp::Move { items, .. } => {
                if items.len() == 1 {
                    let name = leaf_name(&items[0].0);
                    format!("Move '{name}'")
                } else {
                    format!("Move {} items", items.len())
                }
            }
            UndoOp::NewFolder { path, .. } => {
                format!("New folder '{}'", leaf_name(path))
            }
            UndoOp::NewFile { path, .. } => {
                format!("New file '{}'", leaf_name(path))
            }
            UndoOp::Recycle { pairs } => {
                if pairs.len() == 1 {
                    format!("Delete '{}'", leaf_name(&pairs[0].0))
                } else {
                    format!("Delete {} items", pairs.len())
                }
            }
        }
    }
}

fn leaf_name(path: &WidePath) -> String {
    let s = path.to_string_lossy();
    let trimmed = s.trim_end_matches('\\');
    match trimmed.rsplit_once('\\') {
        Some((_, tail)) if !tail.is_empty() => tail.to_string(),
        _ => s,
    }
}

/// Bounded, session-only in-memory Undo/Redo stack.
#[derive(Clone, Debug, Default)]
pub struct UndoStack {
    undo: VecDeque<UndoOp>,
    redo: VecDeque<UndoOp>,
}

impl UndoStack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a newly completed forward operation.
    /// Clears any pending redo history and drops the oldest undo entry past `MAX_UNDO_OPS`.
    pub fn push(&mut self, op: UndoOp) {
        self.redo.clear();
        self.push_undo_internal(op);
    }

    /// Push an operation back onto the undo stack after a Redo succeeds (preserving remaining redo items).
    pub fn push_undo_keep_redo(&mut self, op: UndoOp) {
        self.push_undo_internal(op);
    }

    /// Push an operation onto the redo stack after an Undo succeeds.
    pub fn push_redo(&mut self, op: UndoOp) {
        if self.redo.len() >= MAX_UNDO_OPS {
            self.redo.pop_front();
        }
        self.redo.push_back(op);
    }

    fn push_undo_internal(&mut self, op: UndoOp) {
        if self.undo.len() >= MAX_UNDO_OPS {
            self.undo.pop_front();
        }
        self.undo.push_back(op);
    }

    pub fn pop_undo(&mut self) -> Option<UndoOp> {
        self.undo.pop_back()
    }

    pub fn pop_redo(&mut self) -> Option<UndoOp> {
        self.redo.pop_back()
    }

    pub fn peek_undo_label(&self) -> Option<String> {
        self.undo.back().map(UndoOp::label)
    }

    pub fn peek_redo_label(&self) -> Option<String> {
        self.redo.back().map(UndoOp::label)
    }

    #[allow(dead_code)]
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    #[allow(dead_code)]
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    #[allow(dead_code)]
    pub fn undo_len(&self) -> usize {
        self.undo.len()
    }

    #[allow(dead_code)]
    pub fn redo_len(&self) -> usize {
        self.redo.len()
    }

    /// Commit or roll back a deferred Undo/Redo history transition after a queued `ops_sta` job finishes.
    pub fn apply_queued_outcome(
        &mut self,
        transition: PendingUndoTransition,
        succeeded: bool,
        completed_pairs: &[(WidePath, WidePath)],
    ) {
        match (transition, succeeded) {
            (PendingUndoTransition::Undo(op), true) => {
                self.push_redo(op);
            }
            (PendingUndoTransition::Undo(op), false) => {
                self.push_undo_keep_redo(op);
            }
            (PendingUndoTransition::Redo(mut op), true) => {
                if let UndoOp::Recycle { ref mut pairs } = op
                    && !completed_pairs.is_empty()
                {
                    *pairs = completed_pairs.to_vec();
                }
                self.push_undo_keep_redo(op);
            }
            (PendingUndoTransition::Redo(op), false) => {
                self.push_redo(op);
            }
        }
    }

    /// Forget all history when an operation `merged` into an existing folder, and return what to
    /// tell the user. The folder keeps its file ID, so the identity check would let an older step
    /// on it, or on a parent since renamed, move or recycle the merged files.
    pub fn clear_after_merge(&mut self, merged: bool) -> Option<&'static str> {
        if !merged {
            return None;
        }
        let had_history = self.can_undo() || self.can_redo();
        self.clear();
        Some(if had_history {
            "The folder merge cannot be undone. Earlier undo steps were cleared."
        } else {
            "The folder merge cannot be undone."
        })
    }

    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
}

/// Verify that `path` still refers to the same filesystem object as `expected`.
pub fn verify_undo_identity(path: &WidePath, expected: Option<FileIdentity>) -> Result<(), String> {
    let Some(expected_id) = expected else {
        return Ok(());
    };
    let current = capture_file_identity(path);
    if current != Some(expected_id) {
        return Err(format!(
            "'{}' changed or was replaced since the original operation.",
            path.display_name()
        ));
    }
    Ok(())
}

/// Check that undoing the creation of `path` may recycle it: it must be the same file, unedited, on
/// a drive where recycling cannot turn into permanent deletion.
pub fn check_undo_new_file(path: &WidePath, stamp: Option<FileStamp>) -> Result<(), UndoRefusal> {
    check_created_file_unchanged(path, stamp)?;
    check_recycle_safety(std::slice::from_ref(path)).map_err(|reason| {
        UndoRefusal::permanent(format!(
            "'{}' was not removed because it cannot be moved to the Recycle Bin. {reason}",
            path.display_name()
        ))
    })
}

/// Original paths to delete again when redoing a Recycle Bin delete, or why that is not safe.
pub fn redo_recycle_sources(pairs: &[(WidePath, WidePath)]) -> Result<Vec<WidePath>, UndoRefusal> {
    let originals: Vec<WidePath> = pairs.iter().map(|(orig, _)| orig.clone()).collect();
    check_recycle_safety(&originals).map_err(|reason| {
        UndoRefusal::permanent(format!("The delete was not repeated. {reason}"))
    })?;
    Ok(originals)
}

fn wide_to_extended_pathbuf(path: &WidePath) -> PathBuf {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    let mut ext = path.to_extended_wide_z();
    if ext.last() == Some(&0) {
        ext.pop();
    }
    PathBuf::from(OsString::from_wide(&ext))
}

/// Read up to `max_bytes` from `path`, returning `None` if unreadable or larger than `max_bytes`.
pub fn read_bounded_file_bytes(path: &WidePath, max_bytes: usize) -> Option<Vec<u8>> {
    let pb = wide_to_extended_pathbuf(path);
    let f = File::open(&pb).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > max_bytes as u64 {
        return None;
    }
    let mut buf = Vec::with_capacity((meta.len() as usize).min(max_bytes));
    f.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() > max_bytes {
        return None;
    }
    Some(buf)
}

/// Create `path` exclusively (`CREATE_NEW`), optionally writing `contents` (e.g. `.lnk` shortcut bytes),
/// and return the newly created file's `FileStamp`.
pub fn write_new_file_exclusive(
    path: &WidePath,
    contents: Option<&[u8]>,
) -> Result<Option<FileStamp>, String> {
    let pb = wide_to_extended_pathbuf(path);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&pb)
        .map_err(|e| format!("Could not recreate file '{}': {e}", path.display_name()))?;
    if let Some(bytes) = contents
        && !bytes.is_empty()
        && let Err(e) = f.write_all(bytes).and_then(|_| f.flush())
    {
        drop(f);
        let _ = std::fs::remove_file(&pb);
        return Err(format!(
            "Could not restore contents of '{}': {e}",
            path.display_name()
        ));
    }
    drop(f);
    Ok(capture_file_stamp(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wp(s: &str) -> WidePath {
        WidePath::from_str_lossless(s)
    }

    #[test]
    fn push_pop_lifo_and_clear_redo() {
        let mut stack = UndoStack::new();
        assert!(!stack.can_undo());
        assert!(!stack.can_redo());
        assert!(stack.peek_undo_label().is_none());
        assert!(stack.peek_redo_label().is_none());

        let op1 = UndoOp::NewFolder {
            path: wp(r"C:\Work\Alpha"),
            identity: None,
        };
        let op2 = UndoOp::NewFile {
            path: wp(r"C:\Work\Notes.txt"),
            stamp: None,
            contents: None,
        };
        stack.push(op1.clone());
        stack.push(op2.clone());

        assert_eq!(stack.undo_len(), 2);
        assert_eq!(
            stack.peek_undo_label().as_deref(),
            Some("New file 'Notes.txt'")
        );

        let popped = stack.pop_undo().expect("undo op2");
        assert_eq!(popped, op2);
        stack.push_redo(popped);
        assert!(stack.can_redo());
        assert_eq!(
            stack.peek_redo_label().as_deref(),
            Some("New file 'Notes.txt'")
        );

        // New forward op clears redo history.
        let op3 = UndoOp::Rename {
            dir: wp(r"C:\Work"),
            old_name: "Alpha".into(),
            new_name: "Beta".into(),
            identity: None,
        };
        stack.push(op3.clone());
        assert!(!stack.can_redo());
        assert_eq!(stack.undo_len(), 2);
        assert_eq!(stack.pop_undo(), Some(op3));
        assert_eq!(stack.pop_undo(), Some(op1));
        assert_eq!(stack.pop_undo(), None);
    }

    #[test]
    fn bounded_to_max_undo_ops() {
        let mut stack = UndoStack::new();
        for i in 0..(MAX_UNDO_OPS + 5) {
            stack.push(UndoOp::NewFolder {
                path: wp(&format!(r"C:\Work\Dir{i}")),
                identity: None,
            });
        }
        assert_eq!(stack.undo_len(), MAX_UNDO_OPS);
        assert_eq!(
            stack.peek_undo_label().as_deref(),
            Some("New folder 'Dir24'")
        );
        // Drain all entries and verify oldest 5 (Dir0..Dir4) were evicted.
        let mut drained = Vec::new();
        while let Some(op) = stack.pop_undo() {
            drained.push(op.label());
        }
        assert_eq!(drained.len(), MAX_UNDO_OPS);
        assert_eq!(
            drained.first().map(String::as_str),
            Some("New folder 'Dir24'")
        );
        assert_eq!(
            drained.last().map(String::as_str),
            Some("New folder 'Dir5'")
        );
    }

    #[test]
    fn redo_round_trip_and_bound() {
        let mut stack = UndoStack::new();
        for i in 0..(MAX_UNDO_OPS + 3) {
            stack.push_redo(UndoOp::NewFile {
                path: wp(&format!(r"C:\Work\f{i}.txt")),
                stamp: None,
                contents: None,
            });
        }
        assert_eq!(stack.redo_len(), MAX_UNDO_OPS);
        let top = stack.pop_redo().unwrap();
        stack.push_undo_keep_redo(top);
        assert_eq!(stack.undo_len(), 1);
        assert_eq!(stack.redo_len(), MAX_UNDO_OPS - 1);
        stack.clear();
        assert!(!stack.can_undo());
        assert!(!stack.can_redo());
    }

    #[test]
    fn labels_cover_all_variants() {
        assert_eq!(
            UndoOp::Rename {
                dir: wp(r"C:\D"),
                old_name: "a.txt".into(),
                new_name: "b.txt".into(),
                identity: None,
            }
            .label(),
            "Rename 'a.txt' to 'b.txt'"
        );
        assert_eq!(
            UndoOp::BatchRename {
                dir: wp(r"C:\D"),
                items: vec![
                    ("1.txt".into(), "a_1.txt".into()),
                    ("2.txt".into(), "a_2.txt".into()),
                ],
                identities: vec![None, None],
            }
            .label(),
            "Multi-rename 2 items"
        );
        assert_eq!(
            UndoOp::Move {
                items: vec![(wp(r"C:\A\pic.png"), wp(r"C:\B\pic.png"))],
                identities: vec![None],
            }
            .label(),
            "Move 'pic.png'"
        );
        assert_eq!(
            UndoOp::Move {
                items: vec![
                    (wp(r"C:\A\1.png"), wp(r"C:\B\1.png")),
                    (wp(r"C:\A\2.png"), wp(r"C:\B\2.png")),
                ],
                identities: vec![None, None],
            }
            .label(),
            "Move 2 items"
        );
        assert_eq!(
            UndoOp::Recycle {
                pairs: vec![(wp(r"C:\A\old.log"), wp(r"C:\$Recycle.Bin\R1.log"))],
            }
            .label(),
            "Delete 'old.log'"
        );
        assert_eq!(
            UndoOp::Recycle {
                pairs: vec![
                    (wp(r"C:\A\1.log"), wp(r"C:\$Recycle.Bin\R1.log")),
                    (wp(r"C:\A\2.log"), wp(r"C:\$Recycle.Bin\R2.log")),
                    (wp(r"C:\A\3.log"), wp(r"C:\$Recycle.Bin\R3.log")),
                ],
            }
            .label(),
            "Delete 3 items"
        );
    }

    #[test]
    fn queued_outcome_restores_stack_on_failure_and_updates_recycle_pairs_on_success() {
        let mut stack = UndoStack::new();
        let recycle_op = UndoOp::Recycle {
            pairs: vec![(wp(r"C:\Work\a.txt"), wp(r"C:\$Recycle.Bin\R1.txt"))],
        };
        stack.push(recycle_op.clone());

        // Failed queued Undo restores op to undo stack instead of pushing to redo.
        let popped = stack.pop_undo().unwrap();
        stack.apply_queued_outcome(PendingUndoTransition::Undo(popped), false, &[]);
        assert_eq!(stack.undo_len(), 1);
        assert_eq!(stack.redo_len(), 0);

        // Successful queued Undo moves op to redo stack.
        let popped = stack.pop_undo().unwrap();
        stack.apply_queued_outcome(PendingUndoTransition::Undo(popped), true, &[]);
        assert_eq!(stack.undo_len(), 0);
        assert_eq!(stack.redo_len(), 1);

        // Failed queued Redo restores op to redo stack.
        let popped_redo = stack.pop_redo().unwrap();
        stack.apply_queued_outcome(PendingUndoTransition::Redo(popped_redo), false, &[]);
        assert_eq!(stack.undo_len(), 0);
        assert_eq!(stack.redo_len(), 1);

        // Successful queued Redo of Recycle updates exact recycle pairs from completed_pairs.
        let popped_redo = stack.pop_redo().unwrap();
        let new_pairs = vec![(wp(r"C:\Work\a.txt"), wp(r"C:\$Recycle.Bin\R2.txt"))];
        stack.apply_queued_outcome(PendingUndoTransition::Redo(popped_redo), true, &new_pairs);
        assert_eq!(stack.undo_len(), 1);
        assert_eq!(stack.redo_len(), 0);
        assert_eq!(stack.pop_undo(), Some(UndoOp::Recycle { pairs: new_pairs }));
    }

    #[test]
    fn merge_clears_all_history_and_says_so_only_if_there_was_any() {
        let step = |p: &str| UndoOp::NewFolder {
            path: wp(p),
            identity: None,
        };
        let mut stack = UndoStack::new();
        stack.push(step(r"D:\A"));
        stack.push_redo(step(r"D:\B"));
        assert_eq!(stack.clear_after_merge(false), None);
        assert!(stack.can_undo() && stack.can_redo());

        let note = stack.clear_after_merge(true).unwrap();
        assert!(note.contains("cannot be undone") && note.contains("were cleared"));
        assert!(!stack.can_undo() && !stack.can_redo());

        let note = stack.clear_after_merge(true).unwrap();
        assert!(note.contains("cannot be undone") && !note.contains("cleared"));

        // Redo alone is history too.
        stack.push_redo(step(r"D:\B"));
        assert!(stack.clear_after_merge(true).unwrap().contains("cleared"));
        assert!(!stack.can_redo());
    }

    #[test]
    fn undo_new_file_refuses_edited_replaced_or_unknown_files() {
        let root = std::env::temp_dir().join(format!(
            "lc-undo-file-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("New Text Document.txt");
        let path = WidePath::from_os_str(file.as_os_str());
        let stamp = write_new_file_exclusive(&path, Some(b"abc")).unwrap();
        assert!(stamp.is_some());
        let refused = |stamp| {
            check_undo_new_file(&path, stamp)
                .is_err_and(|e| e.permanent && e.message.contains("was changed since"))
        };
        assert!(!refused(stamp), "an untouched file may be undone");
        assert!(refused(None), "an unknown original state is refused");

        // Same size, newer write time.
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        let f = OpenOptions::new().write(true).open(&file).unwrap();
        (&f).write_all(b"xyz").unwrap();
        f.set_modified(later).unwrap();
        drop(f);
        assert!(refused(stamp));

        // Same write time, different size.
        let stamp = capture_file_stamp(&path);
        let f = OpenOptions::new().append(true).open(&file).unwrap();
        (&f).write_all(b"more").unwrap();
        f.set_modified(later).unwrap();
        drop(f);
        assert!(refused(stamp));

        // Same size and write time, different file.
        let stamp = capture_file_stamp(&path);
        std::fs::rename(&file, root.join("moved.txt")).unwrap();
        std::fs::write(&file, b"xyzmore").unwrap();
        let f = OpenOptions::new().write(true).open(&file).unwrap();
        f.set_modified(later).unwrap();
        drop(f);
        assert!(refused(stamp));
        assert_eq!(std::fs::read(&file).unwrap(), b"xyzmore");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn redo_delete_refuses_drives_without_a_recycle_bin() {
        let pairs = vec![(wp(r"\\server\share\a.txt"), wp(r"C:\$Recycle.Bin\R1.txt"))];
        let err = redo_recycle_sources(&pairs).unwrap_err();
        assert!(
            err.permanent && err.message.contains("not repeated"),
            "{err:?}"
        );
    }

    #[test]
    fn identity_check_rejects_replaced_path_and_shortcut_replay_preserves_bytes() {
        let root = std::env::temp_dir().join(format!(
            "lc-undo-id-lnk-{}-{}",
            std::process::id(),
            crate::metrics::qpc_now()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 1. Replaced path detection.
        let fpath = root.join("item.txt");
        std::fs::write(&fpath, b"original").unwrap();
        let fwp = WidePath::from_os_str(fpath.as_os_str());
        let orig_id = capture_file_identity(&fwp).expect("id");
        assert!(verify_undo_identity(&fwp, Some(orig_id)).is_ok());

        let replacement = root.join("replacement.txt");
        std::fs::write(&replacement, b"replaced").unwrap();
        std::fs::remove_file(&fpath).unwrap();
        std::fs::rename(&replacement, &fpath).unwrap();
        assert!(
            verify_undo_identity(&fwp, Some(orig_id)).is_err(),
            "replaced file must fail FileIdentity verification"
        );

        // 2. Shortcut (.lnk) content replay via write_new_file_exclusive.
        let lnk_path = root.join("App.lnk");
        let lnk_wp = WidePath::from_os_str(lnk_path.as_os_str());
        let lnk_bytes = b"L\x00\x00\x00shortcut-binary-payload-v1";
        std::fs::write(&lnk_path, lnk_bytes).unwrap();
        let saved = read_bounded_file_bytes(&lnk_wp, MAX_UNDO_FILE_CONTENT_BYTES).expect("read");
        assert_eq!(saved.as_slice(), lnk_bytes);

        std::fs::remove_file(&lnk_path).unwrap();
        let new_id = write_new_file_exclusive(&lnk_wp, Some(&saved)).expect("replay lnk");
        assert!(new_id.is_some());
        assert_eq!(std::fs::read(&lnk_path).unwrap(), lnk_bytes);

        let _ = std::fs::remove_dir_all(&root);
    }
}
