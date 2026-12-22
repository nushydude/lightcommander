//! Editing a name in the list: rename, new folder or text file, drive label, and click to rename.

use super::*;

const EM_SETMARGINS_MSG: u32 = 0x00D3;

const EC_LEFTMARGIN: usize = 0x0001;
const EC_RIGHTMARGIN: usize = 0x0002;

#[derive(Clone)]
pub(super) enum InlineEditMode {
    NewFolder {
        dir: WidePath,
    },
    RenameVolume {
        root: WidePath,
    },
    Rename {
        dir: WidePath,
        old_name_u16: Vec<u16>,
        is_dir: bool,
        expected_id: Option<FileIdentity>,
        ordered_keys: Vec<EntryKey>,
        current_pos: usize,
        sel_cycle: u8,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct PendingClickRename {
    pub(super) row: usize,
    pub(super) key: EntryKey,
    pub(super) down_pt: POINT,
    pub(super) armed: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn evaluate_click_rename_arm(
    down_item: Option<(usize, EntryKey, bool)>,
    selected_count: usize,
    sole_selected_matches: bool,
    can_rename: bool,
    is_fs_path: bool,
    focus_in_list: bool,
    inline_active: bool,
    in_modal: bool,
    modifiers_down: bool,
) -> Option<(usize, EntryKey)> {
    if inline_active || in_modal || !focus_in_list || modifiers_down || !can_rename || !is_fs_path {
        return None;
    }
    if selected_count != 1 || !sole_selected_matches {
        return None;
    }
    let (row, key, is_on_label) = down_item?;
    if !is_on_label {
        return None;
    }
    Some((row, key))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn should_arm_click_rename_on_nm_click(
    pending: &PendingClickRename,
    click_item: i32,
    click_pt: POINT,
    drag_cx: i32,
    drag_cy: i32,
    focus_in_list: bool,
    selected_count: usize,
    sole_selected_matches: bool,
) -> bool {
    !pending.armed
        && click_item >= 0
        && click_item as usize == pending.row
        && (click_pt.x - pending.down_pt.x).abs() <= drag_cx.max(4)
        && (click_pt.y - pending.down_pt.y).abs() <= drag_cy.max(4)
        && focus_in_list
        && selected_count == 1
        && sole_selected_matches
}

impl AppWindow {
    pub(super) fn cycle_inline_rename_selection(&self) {
        let mut inner = self.state.borrow_mut();
        let edit_hwnd = inner.edit_inline;
        let current_text = get_window_text_string(edit_hwnd);
        let Some(InlineEditMode::Rename {
            is_dir,
            ref mut sel_cycle,
            ..
        }) = inner.inline_mode
        else {
            return;
        };
        let full_len = current_text.encode_utf16().count();
        let (stem_start, stem_end) = rename_stem_selection(&current_text, is_dir);
        let has_ext = !is_dir && stem_end < full_len;
        *sel_cycle = (*sel_cycle + 1) % if has_ext { 3 } else { 2 };
        let (start, end) = match *sel_cycle {
            0 => (stem_start, stem_end),
            1 => (0, full_len),
            _ => ((stem_end + 1).min(full_len), full_len),
        };
        unsafe {
            let _ = SendMessageW(
                edit_hwnd,
                EM_SETSEL_MSG,
                Some(WPARAM(start)),
                Some(LPARAM(end as isize)),
            );
        }
    }

    pub(super) fn commit_inline_edit(&self) {
        self.state.borrow_mut().commit_inline_edit_inner();
        flush_win_sync(&self.state);
        drain_deferred_ui(&self.state);
        flush_win_sync(&self.state);
    }

    pub(super) fn commit_inline_rename_and_advance(&self, forward: bool) {
        self.state
            .borrow_mut()
            .commit_inline_rename_and_advance_inner(forward);
        flush_win_sync(&self.state);
        drain_deferred_ui(&self.state);
        flush_win_sync(&self.state);
    }

    pub(super) fn cancel_inline_edit(&self) {
        {
            let mut inner = self.state.borrow_mut();
            inner.inline_mode = None;
            inner.pending_sync.inline_hide = true;
            inner.pending_sync.focus_target = Some(inner.active_list_hwnd());
            let idx = inner.active_tab;
            if inner.tabs[idx].needs_reconcile {
                inner.tabs[idx].needs_reconcile = false;
                inner.start_in_place_refresh(idx, true);
            }
        }
        flush_win_sync(&self.state);
    }
}

impl WindowInner {
    pub(super) fn begin_inline_new_text_file(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_new_folder {
            return;
        }
        let Some(dir) = self
            .active_tab()
            .committed
            .as_ref()
            .and_then(|c| c.location.as_fs_path())
            .cloned()
        else {
            return;
        };
        let in_flight = self.in_flight_ops();
        if in_flight.blocks_new_item_in_dir(&dir) {
            return;
        }
        match create_new_text_file(&dir) {
            Ok(created) => {
                let stamp = capture_file_stamp(&created);
                self.undo_stack.push(UndoOp::NewFile {
                    path: created.clone(),
                    stamp,
                    contents: None,
                });
                let child_u16 = created.file_name_u16().to_vec();
                self.reveal_created_or_renamed(&dir, &child_u16, "Created text file");
                let name = String::from_utf16_lossy(&child_u16);
                let (sel_start, sel_end) = rename_stem_selection(&name, false);
                let expected_id = capture_file_identity(&created);
                let edit_w = (self.list_rect.right - self.list_rect.left - self.dpi.scale(48))
                    .clamp(self.dpi.scale(140), self.dpi.scale(320));
                let text_h = measure_font_height(self.edit_inline, self.theme.font_body)
                    .max(self.dpi.scale(14));
                let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
                let edit_h = text_h + 2 * border_y + 2;
                let edit_x = self.list_rect.left + self.dpi.scale(28);
                let edit_y = self.list_rect.top + self.dpi.scale(28);
                self.inline_mode = Some(InlineEditMode::Rename {
                    dir,
                    old_name_u16: child_u16,
                    is_dir: false,
                    expected_id,
                    ordered_keys: Vec::new(),
                    current_pos: 0,
                    sel_cycle: 0,
                });
                self.pending_sync.inline_show = Some((
                    RECT {
                        left: edit_x,
                        top: edit_y,
                        right: edit_x + edit_w,
                        bottom: edit_y + edit_h,
                    },
                    name,
                    sel_start,
                    sel_end,
                ));
            }
            Err(msg) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "New text file".to_string(),
                    msg,
                });
            }
        }
    }

    pub(super) fn begin_inline_rename_volume(&mut self) {
        let Some((_, drive_root)) = self.focused_row_target() else {
            return;
        };
        let cur_label = self
            .drives
            .iter()
            .find(|d| same_drive_letter(&drive_root, &d.root))
            .map(|d| d.volume_name.clone())
            .unwrap_or_default();
        let sel_end = cur_label.encode_utf16().count();
        self.inline_mode = Some(InlineEditMode::RenameVolume { root: drive_root });
        let edit_w = self.dpi.scale(240);
        let text_h =
            measure_font_height(self.edit_inline, self.theme.font_body).max(self.dpi.scale(14));
        let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
        let edit_h = text_h + 2 * border_y + 2;
        let edit_x = self.list_rect.left + self.dpi.scale(28);
        let edit_y = self.list_rect.top + self.dpi.scale(28);
        self.pending_sync.inline_show = Some((
            RECT {
                left: edit_x,
                top: edit_y,
                right: edit_x + edit_w,
                bottom: edit_y + edit_h,
            },
            cur_label,
            0,
            sel_end,
        ));
    }

    pub(super) fn cancel_pending_click_rename(&mut self) {
        if self.pending_click_rename.take().is_some() {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_CLICK_RENAME);
            }
        }
    }

    pub(super) fn begin_inline_new_folder(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_new_folder {
            return;
        }
        let Some(dir) = self
            .active_tab()
            .committed
            .as_ref()
            .and_then(|c| c.location.as_fs_path())
            .cloned()
        else {
            return;
        };
        let suggested = suggest_unique_folder_name(&dir);
        let sel_end = suggested.encode_utf16().count();
        self.inline_mode = Some(InlineEditMode::NewFolder { dir });
        let edit_w = (self.list_rect.right - self.list_rect.left - self.dpi.scale(48))
            .clamp(self.dpi.scale(140), self.dpi.scale(320));
        let text_h =
            measure_font_height(self.edit_inline, self.theme.font_body).max(self.dpi.scale(14));
        let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
        let edit_h = text_h + 2 * border_y + 2;
        let edit_x = self.list_rect.left + self.dpi.scale(28);
        let edit_y = self.list_rect.top + self.dpi.scale(28);
        self.pending_sync.inline_show = Some((
            RECT {
                left: edit_x,
                top: edit_y,
                right: edit_x + edit_w,
                bottom: edit_y + edit_h,
            },
            suggested,
            0,
            sel_end,
        ));
    }

    pub(super) fn begin_inline_rename(&mut self) {
        let elig = self.active_eligibility(has_clipboard_files());
        if !elig.can_rename {
            return;
        }
        let row_idx = {
            let Some(view) = self.active_tab().committed.as_ref() else {
                return;
            };
            if !matches!(view.location, Location::FsPath(_)) || view.ordered_indices.is_empty() {
                return;
            }
            let row = if let Some(r) = self.listview.focused_row() {
                r
            } else if let Some(r) = view.selected_row_indices().first().copied() {
                r
            } else {
                return;
            };
            if row >= view.ordered_indices.len() {
                return;
            }
            row
        };
        // Avoid allocating an O(N) Vec<EntryKey> on single-item F2; Tab-advance resolves rows
        // directly from `view.ordered_indices` in O(1).
        self.begin_inline_rename_row(row_idx, Vec::new(), row_idx);
    }

    fn begin_inline_rename_row(
        &mut self,
        row_idx: usize,
        ordered_keys: Vec<EntryKey>,
        current_pos: usize,
    ) {
        let (dir, old_name_u16, is_dir) = {
            let Some(view) = self.active_tab().committed.as_ref() else {
                return;
            };
            if !matches!(view.location, Location::FsPath(_)) {
                return;
            }
            let Some(ei) = view.entry_index_at_row(row_idx) else {
                return;
            };
            (
                view.snapshot.entry_parent_dir(ei),
                view.snapshot.name_slice(ei).to_vec(),
                view.snapshot.entries[ei].is_dir(),
            )
        };

        let old_path = dir.join_child(&old_name_u16);
        if self.in_flight_ops().blocks_rename(&old_path, None) {
            self.status_banner_notice = Some(
                "Cannot rename while this item or folder is in use by a transfer.".to_string(),
            );
            self.pending_sync.repaint_main = true;
            return;
        }
        let expected_id = capture_file_identity(&old_path);
        let old_str = String::from_utf16_lossy(&old_name_u16);
        let (sel_start, sel_end) = rename_stem_selection(&old_str, is_dir);

        unsafe {
            let _ = SendMessageW(
                self.listview.hwnd,
                LVM_ENSUREVISIBLE,
                Some(WPARAM(row_idx)),
                Some(LPARAM(0)),
            );
        }

        // Compute cell rect via LVM_GETSUBITEMRECT in Details mode, or LVIR_LABEL item rect otherwise.
        let (got_rect, cell_rc, header_h) = if self.settings.view_mode == FolderViewMode::Detailed {
            let mut rc = RECT {
                top: 0,
                left: LVIR_LABEL as i32,
                ..Default::default()
            };
            let ok = unsafe {
                SendMessageW(
                    self.listview.hwnd,
                    LVM_GETSUBITEMRECT,
                    Some(WPARAM(row_idx)),
                    Some(LPARAM(&mut rc as *mut _ as isize)),
                )
                .0 != 0
            };
            let hdr_raw = unsafe { SendMessageW(self.listview.hwnd, LVM_GETHEADER, None, None).0 };
            let hdr_h = if hdr_raw != 0 {
                let mut hdr_rc = RECT::default();
                if unsafe { GetWindowRect(HWND(hdr_raw as *mut _), &mut hdr_rc) }.is_ok() {
                    (hdr_rc.bottom - hdr_rc.top).max(0)
                } else {
                    0
                }
            } else {
                0
            };
            (ok, rc, hdr_h)
        } else if let Some(rc) = self.listview.label_rect(row_idx) {
            (true, rc, 0)
        } else {
            (false, RECT::default(), 0)
        };
        let text_h =
            measure_font_height(self.edit_inline, self.theme.font_body).max(self.dpi.scale(14));
        let border_y = unsafe { GetSystemMetrics(SM_CYBORDER) }.max(1);
        let edit_rect = if got_rect {
            compute_inline_rename_rect(
                self.list_rect,
                cell_rc,
                text_h,
                border_y,
                header_h,
                self.settings.view_mode,
                &self.dpi,
            )
        } else {
            let edit_h = text_h + 2 * border_y + 2;
            let ex = self.list_rect.left + self.dpi.scale(28);
            let ey = self.list_rect.top + self.dpi.scale(28);
            RECT {
                left: ex,
                top: ey,
                right: ex + self.dpi.scale(240),
                bottom: ey + edit_h,
            }
        };

        self.inline_mode = Some(InlineEditMode::Rename {
            dir,
            old_name_u16,
            is_dir,
            expected_id,
            ordered_keys,
            current_pos,
            sel_cycle: 0,
        });
        self.pending_sync.inline_show = Some((edit_rect, old_str, sel_start, sel_end));
    }

    /// Commit a name being edited before something else takes over the list or the focus, as the
    /// editor does when it loses the focus. Returns `false` if the name cannot be used or needs an
    /// answer first: the editor then stays open and the caller must not go on.
    pub(super) fn finish_inline_edit(&mut self) -> bool {
        if self.inline_mode.is_some() {
            self.commit_inline_edit_inner();
        }
        self.inline_mode.is_none()
    }

    pub(super) fn commit_inline_edit_inner(&mut self) {
        let Some(mode) = self.inline_mode.clone() else {
            return;
        };
        let new_name = get_window_text_string(self.edit_inline);
        let trimmed = new_name.trim_matches(['\r', '\n']);

        match mode {
            InlineEditMode::NewFolder { dir } => {
                let proposed_u16: Vec<u16> = trimmed.encode_utf16().collect();
                let proposed = dir.join_child(&proposed_u16);
                let in_flight = self.in_flight_ops();
                if in_flight.blocks_new_item_in_dir(&dir)
                    || in_flight.conflicts_with_proposed_child(&proposed)
                {
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "New folder".to_string(),
                        msg: format!(
                            "Cannot create '{trimmed}' because that path conflicts with an active transfer."
                        ),
                    });
                    return;
                }
                match create_new_folder(&dir, trimmed) {
                    Ok(created) => {
                        self.inline_mode = None;
                        self.pending_sync.inline_hide = true;
                        self.undo_stack.push(UndoOp::NewFolder {
                            path: created.clone(),
                            identity: capture_file_identity(&created),
                        });
                        self.reveal_created_or_renamed(
                            &dir,
                            created.file_name_u16(),
                            "Created folder",
                        );
                    }
                    Err(msg) => {
                        self.deferred_ui = Some(DeferredUiAction::MessageError {
                            title: "New folder".to_string(),
                            msg,
                        });
                    }
                }
            }
            InlineEditMode::RenameVolume { root } => match set_drive_volume_label(&root, trimmed) {
                Ok(()) => {
                    self.inline_mode = None;
                    self.pending_sync.inline_hide = true;
                    self.pending_sync.focus_target = Some(self.active_list_hwnd());
                    self.status_banner_notice = Some("Updated volume label.".to_string());
                    self.maybe_refresh_drives(true);
                    self.pending_sync.repaint_main = true;
                }
                Err(msg) => {
                    self.inline_mode = None;
                    self.pending_sync.inline_hide = true;
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Rename drive".to_string(),
                        msg,
                    });
                }
            },
            InlineEditMode::Rename {
                dir,
                old_name_u16,
                is_dir,
                expected_id,
                ..
            } => {
                if let Err(err) = validate_entry_name(trimmed) {
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Rename".to_string(),
                        msg: err.to_string(),
                    });
                    return;
                }
                let old_str = String::from_utf16_lossy(&old_name_u16);
                if old_str == trimmed {
                    self.inline_mode = None;
                    self.pending_sync.inline_hide = true;
                    self.pending_sync.focus_target = Some(self.listview.hwnd);
                    let idx = self.active_tab;
                    if self.tabs[idx].needs_reconcile {
                        self.tabs[idx].needs_reconcile = false;
                        self.start_in_place_refresh(idx, true);
                    }
                    return;
                }
                if extension_changed(&old_str, trimmed, is_dir) {
                    self.deferred_ui = Some(DeferredUiAction::ConfirmExtRename {
                        dir,
                        old_name_u16,
                        new_name: trimmed.to_string(),
                        expected_id,
                    });
                    return;
                }
                self.finish_rename(&dir, &old_name_u16, trimmed, expected_id);
            }
        }
    }

    pub(super) fn commit_inline_rename_and_advance_inner(&mut self, forward: bool) {
        let Some(mode) = self.inline_mode.clone() else {
            return;
        };
        let InlineEditMode::Rename {
            dir,
            old_name_u16,
            is_dir,
            expected_id,
            mut ordered_keys,
            current_pos,
            ..
        } = mode
        else {
            self.commit_inline_edit_inner();
            return;
        };
        let new_name = get_window_text_string(self.edit_inline);
        let trimmed = new_name.trim_matches(['\r', '\n']);
        if let Err(err) = validate_entry_name(trimmed) {
            self.deferred_ui = Some(DeferredUiAction::MessageError {
                title: "Rename".to_string(),
                msg: err.to_string(),
            });
            return;
        }
        let old_str = String::from_utf16_lossy(&old_name_u16);
        let renamed_child_u16 = if old_str == trimmed {
            None
        } else if extension_changed(&old_str, trimmed, is_dir) {
            self.deferred_ui = Some(DeferredUiAction::ConfirmExtRename {
                dir,
                old_name_u16,
                new_name: trimmed.to_string(),
                expected_id,
            });
            return;
        } else {
            let old_path = dir.join_child(&old_name_u16);
            let new_u16: Vec<u16> = trimmed.encode_utf16().collect();
            let new_path = dir.join_child(&new_u16);
            if self
                .in_flight_ops()
                .blocks_rename(&old_path, Some(&new_path))
            {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Rename".to_string(),
                    msg: "Cannot rename because the source or target conflicts with an active transfer."
                        .to_string(),
                });
                return;
            }
            match rename_item_safe(&dir, &old_name_u16, trimmed, expected_id) {
                Ok(renamed) => {
                    let new_u16 = renamed.file_name_u16().to_vec();
                    if new_u16 != old_name_u16 {
                        self.undo_stack.push(UndoOp::Rename {
                            dir: dir.clone(),
                            old_name: old_str,
                            new_name: String::from_utf16_lossy(&new_u16),
                            identity: capture_file_identity(&renamed),
                        });
                    }
                    if current_pos < ordered_keys.len() {
                        let old_key = ordered_keys[current_pos].as_slice();
                        let slash = b'\\' as u16;
                        ordered_keys[current_pos] =
                            if let Some(pos) = old_key.iter().rposition(|&c| c == slash) {
                                let mut full_key = Vec::with_capacity(pos + 1 + new_u16.len());
                                full_key.extend_from_slice(&old_key[..=pos]);
                                full_key.extend_from_slice(&new_u16);
                                EntryKey(full_key.into_boxed_slice())
                            } else {
                                EntryKey::from_slice(&new_u16)
                            };
                    }
                    self.tabs[self.active_tab].needs_reconcile = true;
                    Some(new_u16)
                }
                Err(msg) => {
                    self.deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Rename".to_string(),
                        msg,
                    });
                    return;
                }
            }
        };

        if ordered_keys.len() <= 1 {
            self.inline_mode = None;
            self.pending_sync.inline_hide = true;
            if let Some(child_u16) = renamed_child_u16 {
                self.reveal_created_or_renamed(&dir, &child_u16, "Renamed item");
            } else {
                self.pending_sync.focus_target = Some(self.listview.hwnd);
                let idx = self.active_tab;
                if self.tabs[idx].needs_reconcile {
                    self.tabs[idx].needs_reconcile = false;
                    self.start_in_place_refresh(idx, true);
                }
            }
            return;
        }

        let (next_pos, target_row) = if ordered_keys.is_empty() {
            let total = self
                .active_tab()
                .committed
                .as_ref()
                .map(|v| v.ordered_indices.len())
                .unwrap_or(0);
            if total == 0 {
                (0, None)
            } else {
                let np = if forward {
                    (current_pos + 1) % total
                } else if current_pos == 0 || current_pos >= total {
                    total - 1
                } else {
                    current_pos - 1
                };
                let key = self
                    .active_tab()
                    .committed
                    .as_ref()
                    .and_then(|v| v.entry_index_at_row(np).map(|ei| v.snapshot.entry_key(ei)));
                (np, key.map(|k| (np, k)))
            }
        } else {
            let len = ordered_keys.len();
            let mut np = current_pos;
            let mut found: Option<(usize, EntryKey)> = None;
            for _ in 0..len {
                np = if forward {
                    (np + 1) % len
                } else if np == 0 {
                    len - 1
                } else {
                    np - 1
                };
                let cand_key = &ordered_keys[np];
                if let Some(ref view) = self.active_tab().committed
                    && let Some(row) = view
                        .ordered_indices
                        .iter()
                        .position(|&ei| view.snapshot.entry_key_matches(ei as usize, cand_key))
                {
                    found = Some((row, cand_key.clone()));
                    break;
                }
            }
            (np, found)
        };

        let Some((next_row, next_key)) = target_row else {
            self.inline_mode = None;
            self.pending_sync.inline_hide = true;
            if let Some(child_u16) = renamed_child_u16 {
                self.reveal_created_or_renamed(&dir, &child_u16, "Renamed item");
            } else {
                self.pending_sync.focus_target = Some(self.listview.hwnd);
            }
            return;
        };

        let lv_hwnd = self.listview.hwnd;
        let plan = {
            let idx = self.active_tab;
            let Some(ref mut view) = self.tabs[idx].committed else {
                return;
            };
            view.selected_keys.clear();
            view.selected_keys.insert(next_key.clone());
            view.focused_key = Some(next_key);
            SelectionSyncPlan {
                select_all: false,
                selected_rows: vec![next_row],
                focused_row: Some(next_row),
                top_anchor_row: None,
                ensure_visible_row: Some(next_row),
            }
        };
        let count = self
            .active_tab()
            .committed
            .as_ref()
            .map(|v| v.ordered_indices.len())
            .unwrap_or(0);
        self.listview.suppressing_sel_events = true;
        apply_virtual_count_and_selection(lv_hwnd, count, false, false, Some(&plan));
        self.listview.suppressing_sel_events = false;

        self.begin_inline_rename_row(next_row, ordered_keys, next_pos);
        self.refresh_chrome_only();
    }

    pub(super) fn finish_rename(
        &mut self,
        dir: &WidePath,
        old_name_u16: &[u16],
        new_name: &str,
        expected_id: Option<FileIdentity>,
    ) {
        let old_path = dir.join_child(old_name_u16);
        let new_u16: Vec<u16> = new_name.encode_utf16().collect();
        let new_path = dir.join_child(&new_u16);
        if self
            .in_flight_ops()
            .blocks_rename(&old_path, Some(&new_path))
        {
            self.deferred_ui = Some(DeferredUiAction::MessageError {
                title: "Rename".to_string(),
                msg:
                    "Cannot rename because the source or target conflicts with an active transfer."
                        .to_string(),
            });
            return;
        }
        match rename_item_safe(dir, old_name_u16, new_name, expected_id) {
            Ok(renamed) => {
                let old_str = String::from_utf16_lossy(old_name_u16);
                let new_str = String::from_utf16_lossy(renamed.file_name_u16());
                if old_str != new_str {
                    self.undo_stack.push(UndoOp::Rename {
                        dir: dir.clone(),
                        old_name: old_str,
                        new_name: new_str,
                        identity: capture_file_identity(&renamed),
                    });
                }
                self.inline_mode = None;
                self.pending_sync.inline_hide = true;
                self.reveal_created_or_renamed(dir, renamed.file_name_u16(), "Renamed item");
            }
            Err(msg) => {
                self.deferred_ui = Some(DeferredUiAction::MessageError {
                    title: "Rename".to_string(),
                    msg,
                });
            }
        }
    }
}

pub(super) fn configure_inline_edit_metrics(hwnd_edit: HWND, font: HFONT) {
    unsafe {
        SendMessageW(
            hwnd_edit,
            WM_SETFONT_MSG,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(0)),
        );
        SendMessageW(
            hwnd_edit,
            EM_SETMARGINS_MSG,
            Some(WPARAM(EC_LEFTMARGIN | EC_RIGHTMARGIN)),
            Some(LPARAM(0)),
        );
    }
}

pub(super) fn measure_font_height(hwnd: HWND, font: HFONT) -> i32 {
    unsafe {
        let hdc = GetDC(Some(hwnd));
        if hdc.is_invalid() {
            return 16;
        }
        let old = SelectObject(hdc, HGDIOBJ(font.0));
        let mut tm = TEXTMETRICW::default();
        let ok = GetTextMetricsW(hdc, &mut tm).as_bool();
        if !old.is_invalid() {
            SelectObject(hdc, old);
        }
        let _ = ReleaseDC(Some(hwnd), hdc);
        if ok { tm.tmHeight.max(1) } else { 16 }
    }
}

pub(super) fn compute_inline_rename_rect(
    list_rect: RECT,
    cell_rc: RECT,
    text_h: i32,
    border_y: i32,
    header_h: i32,
    view_mode: FolderViewMode,
    dpi: &DpiMetrics,
) -> RECT {
    let cell_h = (cell_rc.bottom - cell_rc.top).max(1);
    let edit_h = (text_h + 2 * border_y + 2).min(cell_h.max(text_h + 2 * border_y));
    let raw_top = if view_mode == FolderViewMode::Thumbnails {
        list_rect.top + cell_rc.top
    } else {
        list_rect.top + cell_rc.top + (cell_h - edit_h) / 2
    };
    let min_top = list_rect.top + header_h.max(0);
    let max_top = (list_rect.bottom - edit_h).max(min_top);
    let top = raw_top.clamp(min_top, max_top);
    let left = (list_rect.left + cell_rc.left).max(list_rect.left);
    let max_w = (list_rect.right - left - dpi.scale(2)).max(dpi.scale(32));
    let width = (cell_rc.right - cell_rc.left)
        .max(dpi.scale(160))
        .min(max_w);
    RECT {
        left,
        top,
        right: left + width,
        bottom: top + edit_h,
    }
}

pub(super) fn create_inline_edit(parent: HWND, hinst: HINSTANCE, id: usize) -> HWND {
    let cls: Vec<u16> = "EDIT\0".encode_utf16().collect();
    let style = WS_CHILD
        | WS_BORDER
        | WS_TABSTOP
        | WS_CLIPSIBLINGS
        | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(0x80); // ES_AUTOHSCROLL
    unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls.as_ptr()),
            PCWSTR::null(),
            style,
            0,
            0,
            160,
            24,
            Some(parent),
            Some(HMENU(id as *mut _)),
            Some(hinst),
            None,
        )
        .expect("CreateWindowExW inline EDIT")
    }
}
