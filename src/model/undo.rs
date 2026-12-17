use crate::model::location::WidePath;
use std::collections::VecDeque;

/// Maximum number of reversible file operations retained in memory.
/// Intentionally bounded and never persisted to `settings.json`.
pub const MAX_UNDO_OPS: usize = 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UndoOp {
    Rename {
        dir: WidePath,
        old_name: String,
        new_name: String,
    },
    BatchRename {
        dir: WidePath,
        /// `(old_name, new_name)` pairs in forward application order.
        items: Vec<(String, String)>,
    },
    Move {
        /// `(from, to)` pairs in forward application order.
        items: Vec<(WidePath, WidePath)>,
    },
    NewFolder {
        path: WidePath,
    },
    NewFile {
        path: WidePath,
    },
    Recycle {
        original_paths: Vec<WidePath>,
        recycle_paths: Vec<WidePath>,
    },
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
            UndoOp::Move { items } => {
                if items.len() == 1 {
                    let name = leaf_name(&items[0].0);
                    format!("Move '{name}'")
                } else {
                    format!("Move {} items", items.len())
                }
            }
            UndoOp::NewFolder { path } => {
                format!("New folder '{}'", leaf_name(path))
            }
            UndoOp::NewFile { path } => {
                format!("New file '{}'", leaf_name(path))
            }
            UndoOp::Recycle { original_paths, .. } => {
                if original_paths.len() == 1 {
                    format!("Delete '{}'", leaf_name(&original_paths[0]))
                } else {
                    format!("Delete {} items", original_paths.len())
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

    #[allow(dead_code)]
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
    }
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
        };
        let op2 = UndoOp::NewFile {
            path: wp(r"C:\Work\Notes.txt"),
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
            }
            .label(),
            "Multi-rename 2 items"
        );
        assert_eq!(
            UndoOp::Move {
                items: vec![(wp(r"C:\A\pic.png"), wp(r"C:\B\pic.png"))],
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
            }
            .label(),
            "Move 2 items"
        );
        assert_eq!(
            UndoOp::Recycle {
                original_paths: vec![wp(r"C:\A\old.log")],
                recycle_paths: Vec::new(),
            }
            .label(),
            "Delete 'old.log'"
        );
        assert_eq!(
            UndoOp::Recycle {
                original_paths: vec![wp(r"C:\A\1.log"), wp(r"C:\A\2.log"), wp(r"C:\A\3.log")],
                recycle_paths: Vec::new(),
            }
            .label(),
            "Delete 3 items"
        );
    }
}
