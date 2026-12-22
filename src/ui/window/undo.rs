//! Undo and redo, and the history of recent operations.

use super::*;

pub(super) const MAX_RECENT_OP_HISTORY: usize = 20;
pub(super) const MAX_RECENT_OP_REVEAL_KEYS: usize = 64;
pub(super) const MAX_RECENT_OP_DETAIL_CHARS: usize = 2048;

#[derive(Clone, Debug)]
pub(super) struct RecentOpRecord {
    pub(super) summary: String,
    pub(super) detail: String,
    pub(super) reveal_target: Option<(WidePath, Vec<EntryKey>)>,
    pub(super) has_issues: bool,
}

#[derive(Default, Debug)]
pub(super) struct RecentOpHistory {
    entries: VecDeque<RecentOpRecord>,
}

impl RecentOpHistory {
    pub(super) fn push(
        &mut self,
        summary: String,
        detail: String,
        reveal_target: Option<(WidePath, Vec<EntryKey>)>,
        has_issues: bool,
    ) {
        let bounded_detail = if detail.chars().count() > MAX_RECENT_OP_DETAIL_CHARS {
            let mut s: String = detail.chars().take(MAX_RECENT_OP_DETAIL_CHARS).collect();
            s.push('…');
            s
        } else {
            detail
        };
        let bounded_reveal = reveal_target.map(|(dir, mut keys)| {
            if keys.len() > MAX_RECENT_OP_REVEAL_KEYS {
                keys.truncate(MAX_RECENT_OP_REVEAL_KEYS);
            }
            (dir, keys)
        });
        self.entries.push_front(RecentOpRecord {
            summary,
            detail: bounded_detail,
            reveal_target: bounded_reveal,
            has_issues,
        });
        while self.entries.len() > MAX_RECENT_OP_HISTORY {
            self.entries.pop_back();
        }
    }

    pub(super) fn entries(&self) -> &VecDeque<RecentOpRecord> {
        &self.entries
    }

    pub(super) fn get(&self, idx: usize) -> Option<&RecentOpRecord> {
        self.entries.get(idx)
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }
}

/// What was selected in the active tab when an operation started. A refresh that shows the changes
/// before the operation reports back drops the old names from the selection.
#[derive(Clone)]
pub(super) struct KeptSelection {
    tab_id: u64,
    location: Location,
    selected: HashSet<EntryKey>,
    focused: Option<EntryKey>,
}

impl WindowInner {
    /// Whether a queued Undo or Redo is not finished. The next step waits for it, because the
    /// history is only up to date after that.
    pub(super) fn is_history_step_pending(&self) -> bool {
        self.pending_op_meta
            .values()
            .any(|m| m.undo_transition.is_some())
    }

    /// Hand an Undo or Redo step to the file worker. `handle_ops_done` updates the history.
    fn queue_history_step(
        &mut self,
        transition: PendingUndoTransition,
        sources: Vec<WidePath>,
        submit: impl FnOnce(&OpsStaHost, Vec<WidePath>, HWND) -> windows::core::Result<u64>,
    ) -> Result<(), UndoRefusal> {
        let ops = self.ensure_ops_sta();
        let kept_selection = self.keep_selection();
        let op_id = submit(&ops, sources.clone(), self.hwnd)
            .map_err(|e| UndoRefusal::temporary(e.message()))?;
        self.pending_op_meta.insert(
            op_id,
            PendingOpMeta {
                sources,
                dest: None,
                suppress_undo: true,
                undo_transition: Some(transition),
                kept_selection: Some(kept_selection),
            },
        );
        if let Some(ref tw) = self.transfer_win {
            tw.set_queued_count(ops.queued_count());
        }
        unsafe {
            SetTimer(Some(self.hwnd), IDT_TRANSFER_SHOW, 180, None);
        }
        Ok(())
    }

    pub(super) fn keep_selection(&mut self) -> KeptSelection {
        self.read_active_list_state();
        let tab = self.active_tab();
        let view = tab.committed.as_ref();
        KeptSelection {
            tab_id: tab.tab_id,
            location: tab.visible_location().clone(),
            selected: view.map(|v| v.selected_keys.clone()).unwrap_or_default(),
            focused: view.and_then(|v| v.focused_key.clone()),
        }
    }

    /// Keep items selected that got other names in the folder shown. If nothing was selected,
    /// select those that came back to it. `moved` has the old and the new path of each item.
    pub(super) fn reselect_moved(&mut self, kept: KeptSelection, moved: &[(WidePath, WidePath)]) {
        self.read_active_list_state();
        let tab = self.active_tab();
        if tab.tab_id != kept.tab_id
            || *tab.visible_location() != kept.location
            || tab.pending.is_some()
            || tab.is_showing_search_results()
            || tab.search_in_progress
        {
            return;
        }
        let Some(view) = tab.committed.as_ref() else {
            return;
        };
        let Location::FsPath(ref dir) = view.location else {
            return;
        };
        let is_here = |path: &WidePath| {
            path.parent()
                .is_some_and(|p| eq_ignore_ascii_case_u16(p.as_slice(), dir.as_slice()))
        };
        let key = |path: &WidePath| EntryKey::from_slice(path.file_name_u16());
        let mut renamed = HashMap::new();
        let mut came_back = HashSet::new();
        // The items are moved back in reverse order.
        let mut first_back = None;
        for (from, to) in moved.iter().filter(|(_, to)| is_here(to)) {
            if is_here(from) {
                renamed.insert(key(from), key(to));
            } else {
                came_back.insert(key(to));
                first_back = Some(key(to));
            }
        }
        if renamed.is_empty() && !kept.selected.is_empty() {
            return;
        }
        let now = |k: &EntryKey| renamed.get(k).unwrap_or(k).clone();
        // A refresh drops the old names from the selection. With any other difference the user has
        // changed it in the meantime, and then nothing is selected that is not selected now.
        let current = &view.selected_keys;
        let mut without_renamed = kept.selected.clone();
        without_renamed.retain(|k| !renamed.contains_key(k));
        let is_unchanged = *current == kept.selected || *current == without_renamed;
        let (selected, focused): (HashSet<EntryKey>, _) = if !is_unchanged {
            let focused = view.focused_key.as_ref().or(current.iter().next());
            (current.iter().map(now).collect(), focused.map(now))
        } else if kept.selected.is_empty() {
            (came_back, first_back)
        } else {
            let focused = kept.focused.as_ref().map_or(first_back, |k| Some(now(k)));
            (kept.selected.iter().map(now).collect(), focused)
        };
        let Some(focused) = focused.filter(|_| selected != view.selected_keys) else {
            return;
        };
        let mut refresh = reveal_refresh_state(tab, focused);
        refresh.selected_keys = selected;
        self.start_reveal_refresh(refresh, false);
    }

    /// Show what an Undo or Redo step did and update the history, unless it was queued.
    fn finish_history_step(
        &mut self,
        transition: PendingUndoTransition,
        result: Result<String, UndoRefusal>,
        queued: bool,
    ) {
        let title = match transition {
            PendingUndoTransition::Undo(_) => "Undo",
            PendingUndoTransition::Redo(_) => "Redo",
        };
        let msg = match result {
            Ok(notice) => {
                self.status_banner_notice = Some(notice);
                self.pending_sync.repaint_main = true;
                if !queued {
                    let renamed = match &transition {
                        PendingUndoTransition::Undo(op) => op.renamed_paths().map(|(a, b)| (b, a)),
                        PendingUndoTransition::Redo(op) => op.renamed_paths(),
                    };
                    self.undo_stack.apply_queued_outcome(transition, true, &[]);
                    let kept = self.keep_selection();
                    let active = self.active_tab;
                    self.start_in_place_refresh(active, true);
                    if let Some(renamed) = renamed {
                        self.reselect_moved(kept, &[renamed]);
                    }
                }
                None
            }
            Err(refusal) => Some(self.undo_stack.refuse(transition, refusal)),
        };
        if let Some(msg) = msg {
            self.deferred_ui = Some(DeferredUiAction::MessageError {
                title: title.to_string(),
                msg,
            });
        }
    }

    /// Keep an Undo or Redo step in the history, with a notice, while another operation could get
    /// in its way: one that has not reported back, or one that runs or waits for the same files.
    fn must_history_step_wait(&mut self, step: Option<&UndoOp>) -> bool {
        let Some(step) = step else {
            return true;
        };
        let in_flight = self.in_flight_ops();
        let bin_items: Vec<WidePath> = match step {
            UndoOp::Recycle { pairs, .. } => pairs.iter().map(|(_, bin)| bin.clone()).collect(),
            _ => Vec::new(),
        };
        let notice = if self.is_history_step_pending() {
            "Wait for the current undo or redo to finish."
        } else if in_flight.blocks_selection(&step.paths(), true)
            || in_flight.blocks_recycle_items(&bin_items)
        {
            "Cannot undo or redo while a file operation uses the same files. Try again when it is \
             finished."
        } else if self.ops_sta.as_ref().is_some_and(|o| o.has_results()) {
            // It may have been a merge, after which older steps are not safe.
            "Wait for the current file operation to finish."
        } else {
            return false;
        };
        self.status_banner_notice = Some(notice.to_string());
        self.pending_sync.repaint_main = true;
        true
    }

    pub(super) fn perform_undo(&mut self) {
        let step = self.undo_stack.peek_undo().cloned();
        if self.must_history_step_wait(step.as_ref()) {
            return;
        }
        let Some(mut op) = self.undo_stack.pop_undo() else {
            return;
        };
        let mut queued = false;
        let result: Result<String, UndoRefusal> = match &mut op {
            UndoOp::Rename {
                dir,
                old_name,
                new_name,
                identity,
            } => {
                let cur_u16: Vec<u16> = new_name.encode_utf16().collect();
                verify_undo_identity(&dir.join_child(&cur_u16), *identity)
                    .and_then(|()| {
                        rename_item_safe(dir, &cur_u16, old_name, *identity)
                            .map_err(UndoRefusal::temporary)
                    })
                    .map(|_| format!("Undid rename: '{old_name}'"))
            }
            UndoOp::BatchRename {
                dir,
                items,
                identities,
            } => {
                queued = true;
                let path = |name: &str| dir.join_child(&name.encode_utf16().collect::<Vec<u16>>());
                let (targets, sources) = items
                    .iter()
                    .rev()
                    .map(|(old_name, new_name)| (path(old_name), path(new_name)))
                    .unzip();
                let mut ids = identities.clone();
                ids.resize(items.len(), None);
                ids.reverse();
                let count = items.len();
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    sources,
                    |ops, sources, hwnd| {
                        ops.submit_rename(sources, targets, Some(ids), StepCheck::History, hwnd)
                    },
                )
                .map(|()| format!("Renaming {count} item(s) back…"))
            }
            UndoOp::Move { items, identities } => {
                queued = true;
                // Last moved, first back: an item may have been moved out of a folder that was
                // moved after it.
                let (targets, sources) = items.iter().rev().cloned().unzip();
                let mut ids = identities.clone();
                ids.resize(items.len(), None);
                ids.reverse();
                let count = items.len();
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    sources,
                    |ops, sources, hwnd| ops.submit_exact_moves(sources, targets, ids, hwnd),
                )
                .map(|()| format!("Moving {count} item(s) back…"))
            }
            UndoOp::NewFolder { path, identity } => {
                queued = true;
                let (path, identity) = (path.clone(), *identity);
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    vec![path.clone()],
                    |ops, sources, hwnd| {
                        let verb = WriteVerb::RemoveFolder;
                        ops.submit_undo_creation(verb, sources, identity, StepCheck::None, hwnd)
                    },
                )
                .map(|()| format!("Removing '{}'…", path.display_name()))
            }
            UndoOp::NewFile {
                path,
                stamp,
                contents,
            } => {
                // If the file is edited before the worker checks it, the step is refused, and these
                // contents are not used.
                if contents.is_none() && stamp.is_some_and(|s| s.size > 0) {
                    *contents = read_bounded_file_bytes(path, MAX_UNDO_FILE_CONTENT_BYTES);
                }
                queued = true;
                let path = path.clone();
                let check = StepCheck::NewFile(*stamp);
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    vec![path.clone()],
                    |ops, sources, hwnd| {
                        ops.submit_undo_creation(WriteVerb::Recycle, sources, None, check, hwnd)
                    },
                )
                .map(|()| format!("Removing '{}'…", path.display_name()))
            }
            UndoOp::Recycle { pairs, .. } => {
                queued = true;
                let targets: Vec<WidePath> = pairs
                    .iter()
                    .map(|(orig, rec)| if rec.as_slice().is_empty() { orig } else { rec })
                    .cloned()
                    .collect();
                let count = pairs.len();
                self.queue_history_step(
                    PendingUndoTransition::Undo(op.clone()),
                    targets,
                    |ops, sources, hwnd| {
                        ops.submit(WriteVerb::RestoreRecycle, sources, None, false, hwnd)
                    },
                )
                .map(|()| format!("Restoring {count} item(s) from Recycle Bin…"))
            }
        };
        self.finish_history_step(PendingUndoTransition::Undo(op), result, queued);
    }

    pub(super) fn perform_redo(&mut self) {
        let step = self.undo_stack.peek_redo().cloned();
        if self.must_history_step_wait(step.as_ref()) {
            return;
        }
        let Some(mut op) = self.undo_stack.pop_redo() else {
            return;
        };
        let mut queued = false;
        let result: Result<String, UndoRefusal> = match &mut op {
            UndoOp::Rename {
                dir,
                old_name,
                new_name,
                identity,
            } => {
                let old_u16: Vec<u16> = old_name.encode_utf16().collect();
                verify_undo_identity(&dir.join_child(&old_u16), *identity)
                    .and_then(|()| {
                        rename_item_safe(dir, &old_u16, new_name, *identity)
                            .map_err(UndoRefusal::temporary)
                    })
                    .map(|_| format!("Redid rename: '{new_name}'"))
            }
            UndoOp::BatchRename {
                dir,
                items,
                identities,
            } => {
                queued = true;
                let path = |name: &str| dir.join_child(&name.encode_utf16().collect::<Vec<u16>>());
                let (sources, targets) = items
                    .iter()
                    .map(|(old_name, new_name)| (path(old_name), path(new_name)))
                    .unzip();
                let mut ids = identities.clone();
                ids.resize(items.len(), None);
                let count = items.len();
                self.queue_history_step(
                    PendingUndoTransition::Redo(op.clone()),
                    sources,
                    |ops, sources, hwnd| {
                        ops.submit_rename(sources, targets, Some(ids), StepCheck::History, hwnd)
                    },
                )
                .map(|()| format!("Renaming {count} item(s) again…"))
            }
            UndoOp::Move { items, identities } => {
                queued = true;
                let (sources, targets) = items.iter().cloned().unzip();
                let mut ids = identities.clone();
                ids.resize(items.len(), None);
                let count = items.len();
                self.queue_history_step(
                    PendingUndoTransition::Redo(op.clone()),
                    sources,
                    |ops, sources, hwnd| ops.submit_exact_moves(sources, targets, ids, hwnd),
                )
                .map(|()| format!("Moving {count} item(s) again…"))
            }
            UndoOp::NewFolder { path, identity } => {
                if let Some(parent) = path.parent() {
                    let name = String::from_utf16_lossy(path.file_name_u16());
                    create_new_folder(&parent, &name)
                        .map(|created| {
                            *identity = capture_file_identity(&created);
                            format!("Recreated folder '{name}'")
                        })
                        .map_err(UndoRefusal::temporary)
                } else {
                    Err(UndoRefusal::permanent(
                        "Cannot recreate folder without parent.".to_string(),
                    ))
                }
            }
            UndoOp::NewFile {
                path,
                stamp,
                contents,
            } => write_new_file_exclusive(path, contents.as_deref())
                .map(|new_stamp| {
                    *stamp = new_stamp;
                    format!("Recreated file '{}'", path.display_name())
                })
                .map_err(UndoRefusal::temporary),
            UndoOp::Recycle { pairs, identities } => {
                queued = true;
                let originals: Vec<WidePath> = pairs.iter().map(|(orig, _)| orig.clone()).collect();
                let count = originals.len();
                let mut ids = identities.clone();
                ids.resize(count, None);
                self.queue_history_step(
                    PendingUndoTransition::Redo(op.clone()),
                    originals,
                    |ops, sources, hwnd| ops.submit_redo_recycle(sources, ids, hwnd),
                )
                .map(|()| format!("Deleting {count} item(s) again…"))
            }
        };
        self.finish_history_step(PendingUndoTransition::Redo(op), result, queued);
    }
}
