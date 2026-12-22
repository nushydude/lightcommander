use crate::fs::recycle_bin::ITEM_NOT_IN_BIN;
use crate::model::location::WidePath;
use crate::shell::file_ops::{
    FileIdentity, FileStamp, UndoRefusal, capture_file_stamp, check_created_file_unchanged,
    check_recycle_safety, format_win32_error,
};
use crate::shell::ops_sta::{ItemStatus, WriteResult, normalize_conflict_path};
use crate::shell::transfer::{
    ITEM_IN_BOTH_PLACES, ITEM_MISSING, ITEM_REPLACED, check_item_identity,
};
use std::collections::{HashMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::PathBuf;
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_PATH_NOT_FOUND};
use windows::Win32::UI::Shell::{
    COPYENGINE_E_RECYCLE_FORCE_NUKE, COPYENGINE_E_RECYCLE_SIZE_TOO_BIG,
};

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
        /// Set by Undo: what each restored item is, so that Redo deletes nothing else.
        identities: Vec<Option<FileIdentity>>,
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
            UndoOp::Recycle { pairs, .. } => {
                if pairs.len() == 1 {
                    format!("Delete '{}'", leaf_name(&pairs[0].0))
                } else {
                    format!("Delete {} items", pairs.len())
                }
            }
        }
    }

    /// The old and the new path of a single rename.
    pub fn renamed_paths(&self) -> Option<(WidePath, WidePath)> {
        let UndoOp::Rename {
            dir,
            old_name,
            new_name,
            ..
        } = self
        else {
            return None;
        };
        let child = |name: &str| dir.join_child(&name.encode_utf16().collect::<Vec<u16>>());
        Some((child(old_name), child(new_name)))
    }

    /// Every path that Undo or Redo of this step takes an item from or puts one at, except in the
    /// Recycle Bin.
    pub fn paths(&self) -> Vec<WidePath> {
        let child =
            |dir: &WidePath, name: &str| dir.join_child(&name.encode_utf16().collect::<Vec<u16>>());
        match self {
            UndoOp::Rename {
                dir,
                old_name,
                new_name,
                ..
            } => vec![child(dir, old_name), child(dir, new_name)],
            UndoOp::BatchRename { dir, items, .. } => items
                .iter()
                .flat_map(|(old_name, new_name)| [child(dir, old_name), child(dir, new_name)])
                .collect(),
            UndoOp::Move { items, .. } => items
                .iter()
                .flat_map(|(from, to)| [from.clone(), to.clone()])
                .collect(),
            UndoOp::NewFolder { path, .. } | UndoOp::NewFile { path, .. } => vec![path.clone()],
            UndoOp::Recycle { pairs, .. } => pairs.iter().map(|(from, _)| from.clone()).collect(),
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
    /// The step that was refused last although it may work later. See `refuse`.
    refused: Option<UndoOp>,
}

/// What a queued Undo or Redo step did, for the user.
#[derive(Debug, PartialEq, Eq)]
pub struct StepReport {
    pub is_undo: bool,
    pub done: usize,
    /// Set when something was not done, unless the user cancelled.
    pub problem: Option<String>,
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

    pub fn peek_undo(&self) -> Option<&UndoOp> {
        self.undo.back()
    }

    pub fn peek_redo(&self) -> Option<&UndoOp> {
        self.redo.back()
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
        if succeeded {
            self.refused = None;
        }
        match (transition, succeeded) {
            (PendingUndoTransition::Undo(op), true) => {
                self.push_redo(op);
            }
            (PendingUndoTransition::Undo(op), false) => {
                self.push_undo_keep_redo(op);
            }
            (PendingUndoTransition::Redo(mut op), true) => {
                if let UndoOp::Recycle { ref mut pairs, .. } = op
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

    /// Deal with a step that was refused, and return the message for the user. If trying again may
    /// help, the step stays in the history, but only once: a step that fails twice in a row is
    /// dropped, so that it cannot block the older ones for good.
    pub fn refuse(&mut self, transition: PendingUndoTransition, refusal: UndoRefusal) -> String {
        let UndoRefusal { message, permanent } = refusal;
        if permanent {
            return message;
        }
        let (PendingUndoTransition::Undo(op) | PendingUndoTransition::Redo(op)) = &transition;
        if self.refused.take().as_ref() == Some(op) {
            return format!(
                "{message}\n\nThis step failed twice and was removed from the history, so that \
                 other steps can be used again."
            );
        }
        self.refused = Some(op.clone());
        self.apply_queued_outcome(transition, false, &[]);
        format!("{message}\n\nYou can try again. If this step fails once more, it is removed.")
    }

    /// Update the history after a queued Undo or Redo step. Items that were done go to the other
    /// side, items that may work later stay, and items that never will are dropped.
    pub fn settle(&mut self, transition: PendingUndoTransition, res: &WriteResult) -> StepReport {
        let is_undo = matches!(transition, PendingUndoTransition::Undo(_));
        if let Some(refusal) = &res.refusal {
            return StepReport {
                is_undo,
                done: 0,
                problem: Some(self.refuse(transition, refusal.clone())),
            };
        }
        let wrap = |op| match is_undo {
            true => PendingUndoTransition::Undo(op),
            false => PendingUndoTransition::Redo(op),
        };
        let (PendingUndoTransition::Undo(op) | PendingUndoTransition::Redo(op)) = transition;
        let status_of: HashMap<String, ItemStatus> = res
            .outcomes
            .iter()
            .map(|o| {
                let source = WidePath::from_str_lossless(&o.source);
                (normalize_conflict_path(&source), o.status)
            })
            .collect();
        // Where each completed item went, and what it is there.
        let went: HashMap<String, (&WidePath, Option<FileIdentity>)> = res
            .completed_pairs
            .iter()
            .enumerate()
            .map(|(i, (from, to))| {
                let id = res.identities.get(i).copied().flatten();
                (normalize_conflict_path(from), (to, id))
            })
            .collect();
        let mut done = 0;
        let mut problems: Vec<(WidePath, ItemStatus)> = Vec::new();
        // `shown` is the path that the user knows the item by.
        let mut take = |from: &WidePath, shown: &WidePath| {
            let key = normalize_conflict_path(from);
            let status = status_of.get(&key).copied().unwrap_or(ItemStatus::Unknown);
            match status {
                ItemStatus::Completed => done += 1,
                ItemStatus::Cancelled => {}
                _ => problems.push((shown.clone(), status)),
            }
            (status, went.get(&key).copied())
        };
        let (finished, retry) = match op {
            UndoOp::Move { items, identities } => {
                let (mut finished, mut finished_ids) = (Vec::new(), Vec::new());
                let (mut retry, mut retry_ids) = (Vec::new(), Vec::new());
                for (i, item) in items.into_iter().enumerate() {
                    let from = if is_undo { &item.1 } else { &item.0 };
                    let (status, now) = take(from, from);
                    if status == ItemStatus::Completed {
                        finished.push(item);
                        finished_ids.push(now.and_then(|(_, id)| id));
                    } else if !is_hopeless(status) {
                        retry.push(item);
                        retry_ids.push(identities.get(i).copied().flatten());
                    }
                }
                let step = |items: Vec<_>, identities| {
                    (!items.is_empty()).then_some(UndoOp::Move { items, identities })
                };
                (step(finished, finished_ids), step(retry, retry_ids))
            }
            UndoOp::Recycle { pairs, identities } => {
                let (mut finished, mut finished_ids) = (Vec::new(), Vec::new());
                let (mut retry, mut retry_ids) = (Vec::new(), Vec::new());
                for (i, (original, in_bin)) in pairs.into_iter().enumerate() {
                    let (status, now) = take(if is_undo { &in_bin } else { &original }, &original);
                    match (status, now) {
                        (ItemStatus::Completed, Some((_, id))) if is_undo => {
                            finished.push((original, in_bin));
                            finished_ids.push(id);
                        }
                        (ItemStatus::Completed, Some((new_in_bin, _))) => {
                            finished.push((original, new_in_bin.clone()));
                        }
                        // Done, but it is not known where the item is now.
                        (ItemStatus::Completed, None) => {}
                        _ if is_hopeless(status) => {}
                        _ => {
                            retry.push((original, in_bin));
                            retry_ids.extend(identities.get(i));
                        }
                    }
                }
                let step = |pairs: Vec<_>, identities| {
                    (!pairs.is_empty()).then_some(UndoOp::Recycle { pairs, identities })
                };
                (step(finished, finished_ids), step(retry, retry_ids))
            }
            UndoOp::BatchRename {
                dir,
                items,
                identities,
            } => {
                let (mut finished, mut finished_ids) = (Vec::new(), Vec::new());
                let (mut retry, mut retry_ids) = (Vec::new(), Vec::new());
                for (i, item) in items.into_iter().enumerate() {
                    let name = if is_undo { &item.1 } else { &item.0 };
                    let path = dir.join_child(&name.encode_utf16().collect::<Vec<u16>>());
                    let (status, now) = take(&path, &path);
                    if status == ItemStatus::Completed {
                        finished.push(item);
                        finished_ids.push(now.and_then(|(_, id)| id));
                    } else if !is_hopeless(status) {
                        retry.push(item);
                        retry_ids.push(identities.get(i).copied().flatten());
                    }
                }
                let step = |items: Vec<_>, identities| {
                    (!items.is_empty()).then(|| UndoOp::BatchRename {
                        dir: dir.clone(),
                        items,
                        identities,
                    })
                };
                (step(finished, finished_ids), step(retry, retry_ids))
            }
            // Undo of something that was created. A single rename is not queued.
            op => {
                let item = match &op {
                    UndoOp::NewFile { path, .. } | UndoOp::NewFolder { path, .. } => {
                        take(path, path).0
                    }
                    _ => ItemStatus::Unknown,
                };
                match item {
                    ItemStatus::Completed => (Some(op), None),
                    status if is_hopeless(status) => (None, None),
                    _ => (None, Some(op)),
                }
            }
        };
        if let Some(op) = finished {
            self.apply_queued_outcome(wrap(op), true, &[]);
        }
        let in_both_places = problems.iter().any(|(_, s)| *s == ITEM_IN_BOTH_PLACES);
        let may_work_later = problems.iter().any(|(_, s)| !is_hopeless(*s));
        let mut problem = (!problems.is_empty()).then(|| {
            let mut lines = Vec::new();
            if done > 0 {
                lines.push(format!(
                    "{done} item(s) were done, {} were not.",
                    problems.len()
                ));
            } else if !in_both_places {
                lines.push("Nothing was changed.".to_string());
            }
            lines.extend(problem_lines(&problems));
            if let Some(children) = res.child_problems.describe() {
                const MAX_LINES: usize = 10;
                let total = children.lines().count();
                lines.extend(children.lines().take(MAX_LINES).map(str::to_string));
                if total > MAX_LINES {
                    lines.push("...".to_string());
                }
            }
            lines.extend(
                res.error_message
                    .clone()
                    .filter(|_| done == 0 && problems.len() == 1),
            );
            lines.join("\n")
        });
        if let Some(op) = retry {
            match problem.take_if(|_| may_work_later) {
                Some(message) => {
                    problem = Some(self.refuse(wrap(op), UndoRefusal::temporary(message)));
                }
                // The user cancelled the rest, which says nothing about it.
                None => self.apply_queued_outcome(wrap(op), false, &[]),
            }
        }
        StepReport {
            is_undo,
            done,
            problem,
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
        self.refused = None;
    }
}

/// Whether an item that ended like this can never be undone or redone.
pub fn is_hopeless(status: ItemStatus) -> bool {
    [
        ITEM_MISSING,
        ITEM_REPLACED,
        ITEM_IN_BOTH_PLACES,
        ITEM_NOT_IN_BIN,
        ItemStatus::Failed(COPYENGINE_E_RECYCLE_SIZE_TOO_BIG.0),
        ItemStatus::Failed(COPYENGINE_E_RECYCLE_FORCE_NUKE.0),
    ]
    .contains(&status)
}

/// One line for each of the first items that a step left alone.
pub fn problem_lines(problems: &[(WidePath, ItemStatus)]) -> Vec<String> {
    const MAX_LINES: usize = 8;
    let mut lines: Vec<String> = problems
        .iter()
        .take(MAX_LINES)
        .map(|(path, status)| {
            let why = match *status {
                ITEM_MISSING => "it no longer exists.".to_string(),
                ITEM_IN_BOTH_PLACES => {
                    "it was not moved completely and is now in both places. Compare them before \
                     you delete one."
                        .to_string()
                }
                ITEM_NOT_IN_BIN => "it is no longer in the Recycle Bin.".to_string(),
                // The Recycle Bin code has no error number here.
                ItemStatus::Failed(-1) => "it could not be restored.".to_string(),
                ITEM_REPLACED => "it was changed or replaced, or cannot be identified.".to_string(),
                ItemStatus::Failed(c) if c == ERROR_PATH_NOT_FOUND.0 as i32 => {
                    "the folder it belongs in no longer exists.".to_string()
                }
                ItemStatus::Failed(c)
                    if [ERROR_ALREADY_EXISTS.0 as i32, ERROR_FILE_EXISTS.0 as i32].contains(&c) =>
                {
                    "an item with that name already exists there.".to_string()
                }
                ItemStatus::Failed(c) => format_win32_error(c as u32),
                ItemStatus::Skipped => "it was skipped.".to_string(),
                _ => "it is not known whether this worked.".to_string(),
            };
            format!("'{}': {why}", path.display_name())
        })
        .collect();
    if problems.len() > MAX_LINES {
        lines.push(format!("and {} more", problems.len() - MAX_LINES));
    }
    lines
}

/// Verify that `path` still refers to the same filesystem object as `expected`.
pub fn verify_undo_identity(
    path: &WidePath,
    expected: Option<FileIdentity>,
) -> Result<(), UndoRefusal> {
    check_item_identity(path, expected).map_err(|status| UndoRefusal {
        message: problem_lines(&[(path.clone(), status)]).join("\n"),
        permanent: is_hopeless(status),
    })
}

/// Check that undoing the creation of `path` may recycle it: it must be on a drive where recycling
/// cannot turn into permanent deletion, and still the same file, unedited.
pub fn check_undo_new_file(path: &WidePath, stamp: Option<FileStamp>) -> Result<(), UndoRefusal> {
    check_recycle_safety(std::slice::from_ref(path)).map_err(|reason| {
        UndoRefusal::permanent(format!(
            "'{}' was not removed because it cannot be moved to the Recycle Bin. {reason}",
            path.display_name()
        ))
    })?;
    check_created_file_unchanged(path, stamp)
}

/// Check that `originals`, which were restored from the Recycle Bin, may be deleted again.
pub fn check_redo_recycle(originals: &[WidePath]) -> Result<(), UndoRefusal> {
    check_recycle_safety(originals)
        .map_err(|reason| UndoRefusal::permanent(format!("The delete was not repeated. {reason}")))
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
    use crate::shell::file_ops::capture_file_identity;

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
                identities: Vec::new(),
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
                identities: Vec::new(),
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
            identities: Vec::new(),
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
        assert_eq!(
            stack.pop_undo(),
            Some(UndoOp::Recycle {
                pairs: new_pairs,
                identities: Vec::new()
            })
        );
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
        let err = check_redo_recycle(&[wp(r"\\server\share\a.txt")]).unwrap_err();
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

    #[test]
    fn bl067_a_partly_repeated_delete_can_be_undone_for_what_was_deleted() {
        use crate::shell::ops_sta::{ItemOutcome, WriteVerb};
        let names = ["a", "b", "c", "d"];
        let original = |n: &str| wp(&format!(r"C:\Work\{n}.txt"));
        let bin = |n: &str, i: u32| wp(&format!(r"C:\$Recycle.Bin\S-1\$R{i}{n}.txt"));
        let id = |n: u32| {
            Some(FileIdentity {
                volume_serial: 1,
                index_high: 1,
                index_low: n,
            })
        };
        let result = |outcomes: Vec<(WidePath, ItemStatus)>, pairs, identities| WriteResult {
            operation_id: 1,
            verb: WriteVerb::Recycle,
            outcomes: outcomes
                .into_iter()
                .map(|(path, status)| ItemOutcome {
                    source: path.to_string_lossy(),
                    destination: None,
                    status,
                })
                .collect(),
            aborted: false,
            affected_locations: Vec::new(),
            error_message: None,
            completed_pairs: pairs,
            identities,
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: Default::default(),
            refusal: None,
        };
        let mut stack = UndoStack::new();
        let step = UndoOp::Recycle {
            pairs: names.iter().map(|n| (original(n), bin(n, 1))).collect(),
            identities: Vec::new(),
        };
        // Undo restores "a" to "c". "d" is not found this time.
        let restored = names[..3]
            .iter()
            .map(|n| (bin(n, 1), original(n)))
            .collect();
        let mut outcomes: Vec<_> = names
            .iter()
            .map(|n| (bin(n, 1), ItemStatus::Completed))
            .collect();
        outcomes[3].1 = ItemStatus::Failed(-1);
        let report = stack.settle(
            PendingUndoTransition::Undo(step),
            &result(outcomes, restored, vec![id(1), id(2), id(3)]),
        );
        assert_eq!(report.done, 3);
        assert!(report.problem.unwrap().contains("try again"));
        assert_eq!(stack.undo_len(), 1);
        let redo = stack.pop_redo().unwrap();
        let UndoOp::Recycle { pairs, identities } = &redo else {
            panic!("not a delete");
        };
        assert_eq!(pairs.len(), 3);
        assert_eq!(*identities, [id(1), id(2), id(3)]);

        // Redo deletes "a", refuses the replaced "b", and "c" is in use.
        let outcomes = vec![
            (original("a"), ItemStatus::Completed),
            (original("b"), ITEM_REPLACED),
            (original("c"), ItemStatus::Failed(32)),
        ];
        let report = stack.settle(
            PendingUndoTransition::Redo(redo),
            &result(outcomes, vec![(original("a"), bin("a", 2))], Vec::new()),
        );
        assert_eq!(report.done, 1);
        assert_eq!(
            stack.pop_undo(),
            Some(UndoOp::Recycle {
                pairs: vec![(original("a"), bin("a", 2))],
                identities: Vec::new(),
            })
        );
        assert_eq!(
            stack.pop_redo(),
            Some(UndoOp::Recycle {
                pairs: vec![(original("c"), bin("c", 1))],
                identities: vec![id(3)],
            })
        );
    }

    #[test]
    fn bl067_an_item_that_left_the_recycle_bin_is_named_and_given_up() {
        use crate::shell::ops_sta::{ItemOutcome, WriteVerb};
        let in_bin = wp(r"C:\$Recycle.Bin\S-1\$R8F2KQ1.txt");
        let res = WriteResult {
            operation_id: 1,
            verb: WriteVerb::RestoreRecycle,
            outcomes: vec![ItemOutcome {
                source: in_bin.to_string_lossy(),
                destination: None,
                status: ITEM_NOT_IN_BIN,
            }],
            aborted: false,
            affected_locations: Vec::new(),
            error_message: None,
            completed_pairs: Vec::new(),
            identities: Vec::new(),
            archive_password_needed: None,
            recycle_vetoed: Vec::new(),
            merged_into_existing: false,
            child_problems: Default::default(),
            refusal: None,
        };
        let mut stack = UndoStack::new();
        let step = UndoOp::Recycle {
            pairs: vec![(wp(r"C:\Work\report.txt"), in_bin)],
            identities: Vec::new(),
        };
        let report = stack.settle(PendingUndoTransition::Undo(step), &res);
        let msg = report.problem.unwrap();
        assert!(
            msg.contains("'report.txt': it is no longer in the Recycle Bin."),
            "{msg}"
        );
        assert!(!msg.contains("try again") && !stack.can_undo(), "{msg}");
    }

    #[test]
    fn bl067_only_two_failures_in_a_row_remove_a_step() {
        let step = || UndoOp::NewFolder {
            path: wp(r"C:\Work\A"),
            identity: None,
        };
        let refuse = |stack: &mut UndoStack| {
            let op = stack.pop_undo().unwrap();
            stack.refuse(
                PendingUndoTransition::Undo(op),
                UndoRefusal::temporary("in use".to_string()),
            )
        };
        let mut stack = UndoStack::new();
        stack.push(step());
        assert!(refuse(&mut stack).contains("try again"));
        assert_eq!(stack.undo_len(), 1);
        // Undone and redone in between: the next failure is a first one again.
        let op = stack.pop_undo().unwrap();
        stack.apply_queued_outcome(PendingUndoTransition::Undo(op), true, &[]);
        let op = stack.pop_redo().unwrap();
        stack.apply_queued_outcome(PendingUndoTransition::Redo(op), true, &[]);
        assert!(refuse(&mut stack).contains("try again"));
        assert!(refuse(&mut stack).contains("removed"));
        assert_eq!(stack.undo_len(), 0);
    }
}
