//! Refreshing the folder of the active tab off screen while the old list stays usable.

use super::*;

/// After a load, the next refresh for a change on disk waits this many times as long as the load
/// took, so a folder that keeps changing cannot keep the disk and processor busy.
const REFRESH_WAIT_FACTOR: u32 = 4;
pub(super) const REFRESH_WAIT_MAX: Duration = Duration::from_secs(30);
/// Marks the background jobs of a tab's off-screen refresh, so that they and the jobs of the
/// visible view never cancel each other or get mixed up.
pub(super) const REFRESH_JOB_BIT: u64 = 1 << 63;

/// A new listing of the active tab's folder, read and sorted while the old list stays usable.
pub(super) struct OffScreenRefresh {
    pub(super) tab_id: u64,
    pub(super) generation: u64,
    pub(super) started: Instant,
    pub(super) snapshot: Arc<DirSnapshot>,
    projected_for: Option<ProjectionInputs>,
    /// Counts the projection requests. Only the answer to the last one is used.
    pub(super) projection: u64,
    pub(super) reveal: Option<PendingReveal>,
    pub(super) by_user: bool,
    pub(super) show_status: bool,
    pub(super) changed_again: bool,
    pub(super) rerun_now: bool,
}

impl WindowInner {
    pub(super) fn start_in_place_refresh(&mut self, tab_idx: usize, silent: bool) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        if self.tabs[tab_idx].is_showing_search_results()
            || (self.tabs[tab_idx].search_subfolders
                && !self.tabs[tab_idx].saved_filter.trim().is_empty())
        {
            self.tabs[tab_idx].last_dirty = false;
            self.tabs[tab_idx].needs_reconcile = false;
            if let Some(ref mut base) = self.tabs[tab_idx].saved_base_view {
                base.is_dirty = true;
            }
            if tab_idx == self.active_tab {
                let text = self.tabs[tab_idx].saved_filter.clone();
                self.apply_filter_text(text);
            } else {
                self.tabs[tab_idx].last_dirty = true;
            }
            return;
        }
        if self.can_refresh_off_screen(tab_idx) {
            let parked = self.tabs[tab_idx].parked_reveal.take();
            let reveal = self.refresh.take().and_then(|r| r.reveal).or(parked);
            self.start_off_screen_refresh(!silent, reveal);
            return;
        }
        let existing_pending_refresh = self.tabs[tab_idx].pending_refresh.clone();
        if tab_idx == self.active_tab {
            self.read_active_list_state();
        }
        let history_cursor = self.tabs[tab_idx].history_cursor;
        let tab_saved_sort = self.tabs[tab_idx].saved_sort;
        let refresh = if let Some(prev) = existing_pending_refresh {
            prev
        } else if let Some(ref view) = self.tabs[tab_idx].committed {
            let safe_sort = if view.sort.column == SortColumn::Folder {
                if tab_saved_sort.column == SortColumn::Folder {
                    SortSpec::default()
                } else {
                    tab_saved_sort
                }
            } else {
                view.sort
            };
            let r = InPlaceRefreshState {
                history_cursor,
                filter_text: view.filter_text.clone(),
                sort: safe_sort,
                selected_keys: view.selected_keys.clone(),
                focused_key: view.focused_key.clone(),
                top_anchor_key: view.top_anchor_key.clone(),
                keep_focused_visible: view.keep_focused_visible,
            };
            self.tabs[tab_idx].update_current_history_snapshot();
            r
        } else {
            let tab = &self.tabs[tab_idx];
            let safe_sort = if tab.saved_sort.column == SortColumn::Folder {
                SortSpec::default()
            } else {
                tab.saved_sort
            };
            InPlaceRefreshState {
                history_cursor: tab.history_cursor,
                filter_text: tab.saved_filter.clone(),
                sort: safe_sort,
                selected_keys: tab.saved_selection_sample.iter().cloned().collect(),
                focused_key: tab.saved_focused_key.clone(),
                top_anchor_key: tab.saved_top_anchor_key.clone(),
                keep_focused_visible: tab.saved_keep_focused_visible,
            }
        };
        self.tabs[tab_idx].last_dirty = false;
        self.tabs[tab_idx].needs_reconcile = false;
        let loc = self.tabs[tab_idx].visible_location().clone();
        self.start_navigation_inner(tab_idx, loc, None, None, Some(refresh), !silent);
    }

    /// Whether the tab shows a complete list that can stay on screen during a refresh. A first
    /// visit, an unfinished load, an error page and search results do not: the folder is then loaded
    /// into the list directly.
    fn can_refresh_off_screen(&self, tab_idx: usize) -> bool {
        let tab = &self.tabs[tab_idx];
        tab_idx == self.active_tab
            && tab.pending.is_none()
            && tab.error.is_none()
            && !tab.search_in_progress
            && !tab.is_showing_search_results()
            && tab.committed.as_ref().is_some_and(|v| !v.is_streaming)
    }

    /// Read the active tab's folder again off screen. Selection, focus and position are kept,
    /// unless there is an item to reveal.
    fn start_off_screen_refresh(&mut self, by_user: bool, reveal: Option<PendingReveal>) {
        let idx = self.active_tab;
        let tab = &mut self.tabs[idx];
        tab.last_dirty = false;
        tab.needs_reconcile = false;
        let tab_id = tab.tab_id;
        let target = tab.visible_location().clone();
        self.refresh_generation += 1;
        let generation = self.refresh_generation;
        self.refresh = Some(OffScreenRefresh {
            tab_id,
            generation,
            started: Instant::now(),
            snapshot: Arc::new(new_snapshot_for(&target)),
            projected_for: None,
            projection: 0,
            reveal,
            by_user,
            show_status: false,
            changed_again: false,
            rerun_now: false,
        });
        self.jobs.cancel_tab(tab_id | REFRESH_JOB_BIT);
        self.attach_watcher_for_active_tab();
        if by_user {
            unsafe {
                SetTimer(Some(self.hwnd), IDT_PENDING_OVERLAY, 150, None);
            }
        }
        if let Some(ref m) = self.metrics {
            m.record("refresh_start", Some(tab_id), Some(generation), None, None);
        }
        if matches!(target, Location::ThisPc) {
            self.maybe_refresh_drives(false);
        }
        let fake = if self.fake_target.as_ref() == Some(&target) {
            self.fake_mode.clone()
        } else {
            None
        };
        self.jobs
            .request_read(tab_id | REFRESH_JOB_BIT, generation, target, fake);
    }

    /// Give up the tab's off-screen refresh. The tab stays marked as changed, so that the refresh
    /// is made up for when its list is used again.
    pub(super) fn drop_off_screen_refresh(&mut self, tab_idx: usize) {
        let tab_id = self.tabs[tab_idx].tab_id;
        if self.refresh.take_if(|r| r.tab_id == tab_id).is_some() {
            self.jobs.cancel_tab(tab_id | REFRESH_JOB_BIT);
            self.tabs[tab_idx].last_dirty = true;
        }
    }

    /// The active tab's folder changed on disk. `urgent` skips the wait after the last load: the
    /// user is waiting for the result of their own action.
    pub(super) fn active_folder_changed(&mut self, urgent: bool) {
        let idx = self.active_tab;
        let tab = &mut self.tabs[idx];
        if tab.is_showing_search_results() || tab.search_in_progress {
            tab.last_dirty = false;
            if let Some(ref mut b) = tab.saved_base_view {
                b.is_dirty = true;
            }
        } else if tab.pending.is_some() || tab.committed.as_ref().is_some_and(|c| c.is_streaming) {
            tab.dirty_during_pending = true;
        } else if let Some(ref mut refresh) = self.refresh {
            if urgent {
                refresh.rerun_now = true;
            } else {
                refresh.changed_again = true;
            }
        } else if self.inline_mode.is_some() {
            tab.needs_reconcile = true;
        } else if urgent {
            self.start_in_place_refresh(idx, true);
        } else {
            self.refresh_when_due(idx);
        }
    }

    /// The user came back from another program, which may have changed the folder without a report:
    /// some drives send none, and a watcher that failed is only started again by a refresh.
    pub(super) fn recheck_folder_on_return(&mut self) {
        // An open folder handle would make a running eject fail.
        if self.refresh.is_none()
            && !self.eject_busy
            && self.fake_mode.is_none()
            && self.active_tab().visible_location().as_fs_path().is_some()
            && self.can_refresh_off_screen(self.active_tab)
        {
            self.active_folder_changed(false);
        }
    }

    /// Refresh the active tab now, or once the wait after its last load is over. The timer makes
    /// sure that the last change is always picked up.
    pub(super) fn refresh_when_due(&mut self, tab_idx: usize) {
        let tab = &mut self.tabs[tab_idx];
        tab.last_dirty = true;
        if tab_idx != self.active_tab {
            return;
        }
        let wait = self
            .refresh_not_before
            .filter(|(tab_id, _)| *tab_id == tab.tab_id)
            .map_or(Duration::ZERO, |(_, at)| {
                at.saturating_duration_since(Instant::now())
            });
        if wait.is_zero() {
            self.start_in_place_refresh(tab_idx, true);
        } else {
            unsafe {
                SetTimer(
                    Some(self.hwnd),
                    IDT_REFRESH_DUE,
                    wait.as_millis() as u32 + 1,
                    None,
                );
            }
        }
    }

    pub(super) fn note_load_finished(&mut self, tab_id: u64, started: Instant) {
        let wait = started
            .elapsed()
            .saturating_mul(REFRESH_WAIT_FACTOR)
            .min(REFRESH_WAIT_MAX);
        self.refresh_not_before = Some((tab_id, Instant::now() + wait));
    }

    /// The filter of the active tab's list, and what its rows have to be made for.
    fn active_projection_inputs(&self) -> Option<(CompiledQuery, ProjectionInputs)> {
        let tab = self.active_tab();
        let view = tab.committed.as_ref()?;
        let query = CompiledQuery::compile(&view.filter_text, tab.search_regex)
            .unwrap_or_else(|_| CompiledQuery::empty());
        let show_protected = self.settings.show_protected_system;
        let inputs = ProjectionInputs::new(
            &query,
            view.show_hidden,
            show_protected,
            view.sort,
            self.folder_sizes.get(&tab.tab_id),
        );
        Some((query, inputs))
    }

    /// Whether the active tab's rows match its sort, filter and visibility settings. They do not
    /// if a projection got lost, failed, or was not requested in the background.
    fn active_rows_are_current(&self) -> bool {
        let tab = self.active_tab();
        let Some((_, wanted)) = self.active_projection_inputs() else {
            return false;
        };
        // More folder sizes may have become known after the rows were sorted by them.
        !wanted.by_folder_sizes
            && tab
                .committed
                .as_ref()
                .is_some_and(|v| v.stats.made_for.as_ref() == Some(&wanted))
    }

    pub(super) fn handle_refresh_read_event(&mut self, ev: ReadEvent) {
        let (ReadEvent::Batch { nav_gen, .. }
        | ReadEvent::End { nav_gen, .. }
        | ReadEvent::Failure { nav_gen, .. }) = ev;
        let limits = self.limits;
        let Some(refresh) = self.refresh.as_mut().filter(|r| r.generation == nav_gen) else {
            if let Some(ref m) = self.metrics {
                m.record_drop();
            }
            return;
        };
        match ev {
            ReadEvent::Batch { batch, .. } => {
                // Past the limit the snapshot records why it is cut off, as in a first load.
                let _ = Arc::make_mut(&mut refresh.snapshot).append_batch(&batch, limits);
            }
            ReadEvent::End { .. } => {
                Arc::make_mut(&mut refresh.snapshot).is_complete = true;
                let snapshot = Arc::clone(&refresh.snapshot);
                if self.set_refresh_aside() {
                    return;
                }
                let unchanged = self
                    .active_tab()
                    .committed
                    .as_ref()
                    .is_some_and(|v| same_listing(&v.snapshot, &snapshot));
                if unchanged && self.active_rows_are_current() {
                    self.finish_refresh(None);
                } else {
                    self.request_refresh_projection();
                }
            }
            ReadEvent::Failure { title, detail, .. } => {
                let started = refresh.started;
                self.refresh = None;
                unsafe {
                    let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
                }
                let tab = self.active_tab_mut();
                let tab_id = tab.tab_id;
                tab.error = Some(NavError {
                    target: tab.visible_location().clone(),
                    title,
                    detail,
                    can_go_back: true,
                    after_partial: false,
                });
                self.note_load_finished(tab_id, started);
                self.refresh_chrome_and_overlays();
                announce_accessibility(self.hwnd);
            }
        }
    }

    /// Drop a finished refresh that must not replace the list now: search results are on screen,
    /// or a name is being edited in a row. Each is followed by a refresh of its own.
    fn set_refresh_aside(&mut self) -> bool {
        let inline = self.inline_mode.is_some();
        let tab = self.active_tab_mut();
        if tab.is_showing_search_results() || tab.search_in_progress {
            if let Some(ref mut base) = tab.saved_base_view {
                base.is_dirty = true;
            }
        } else if inline {
            tab.needs_reconcile = true;
        } else {
            return false;
        }
        self.refresh = None;
        true
    }

    pub(super) fn request_refresh_projection(&mut self) {
        let Some((query, inputs)) = self.active_projection_inputs() else {
            self.refresh = None;
            return;
        };
        let Some(ref mut refresh) = self.refresh else {
            return;
        };
        refresh.projection += 1;
        self.jobs.request_projection_with_context(
            refresh.tab_id | REFRESH_JOB_BIT,
            refresh.generation,
            refresh.projection,
            Arc::clone(&refresh.snapshot),
            query,
            inputs.show_hidden,
            inputs.show_protected,
            inputs.sort,
            self.folder_sizes
                .get(&refresh.tab_id)
                .cloned()
                .map(Arc::new),
            None,
        );
        refresh.projected_for = Some(inputs);
    }

    pub(super) fn handle_refresh_projection(&mut self, pres: crate::jobs::ProjectionResult) {
        let current = self.active_projection_inputs().map(|(_, inputs)| inputs);
        let Some(refresh) = self
            .refresh
            .as_ref()
            .filter(|r| r.generation == pres.nav_gen && r.projection == pres.view_rev)
        else {
            return;
        };
        let up_to_date = refresh.projected_for == current;
        if self.set_refresh_aside() {
            return;
        }
        if up_to_date {
            self.finish_refresh(Some((pres.ordered_indices, pres.stats)));
        } else {
            // The user sorted or filtered in the meantime.
            self.request_refresh_projection();
        }
    }

    /// Swap in the refreshed listing with its projected rows, or only end the refresh if there is
    /// nothing new (`None`).
    fn finish_refresh(&mut self, projected: Option<(Vec<u32>, ProjectionStats)>) {
        self.read_active_list_state();
        let Some(refresh) = self.refresh.take() else {
            return;
        };
        let idx = self.active_tab;
        let tab = &mut self.tabs[idx];
        let Some(ref mut view) = tab.committed else {
            return;
        };
        let reveal = refresh
            .reveal
            .filter(|r| r.selection_before == view.selected_keys)
            .map(|r| r.state);
        let swapped = projected.is_some();
        let revealed = reveal.is_some();
        let count = refresh.snapshot.len();
        if let Some(reveal) = reveal {
            view.selected_keys = reveal.selected_keys;
            view.focused_key = reveal.focused_key;
            view.top_anchor_key = reveal.top_anchor_key;
            view.keep_focused_visible = reveal.keep_focused_visible;
        }
        view.is_dirty = false;
        if let Some((ordered_indices, stats)) = projected {
            swap_listing(view, refresh.snapshot, ordered_indices, stats);
            tab.view_rev += 1;
            self.proj_pending = false;
            self.cancel_pending_click_rename();
        }
        if let Some(ref m) = self.metrics {
            let event = if swapped {
                "refresh_swap"
            } else {
                "refresh_unchanged"
            };
            m.record(
                event,
                Some(refresh.tab_id),
                Some(refresh.generation),
                Some(count),
                None,
            );
        }
        if swapped || refresh.by_user {
            self.thumb_failed.clear();
        }
        if swapped || revealed {
            self.sync_active_view_to_listview(true, false);
            self.refresh_chrome_and_overlays();
            announce_accessibility(self.hwnd);
            self.pending_sync.force_update_window = true;
        } else if refresh.by_user {
            self.request_visible_thumbnails();
        }
        if refresh.by_user {
            unsafe {
                let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
            }
            self.pending_sync.repaint_main = true;
        }
        self.note_load_finished(refresh.tab_id, refresh.started);
        if refresh.rerun_now {
            self.start_in_place_refresh(idx, true);
        } else if refresh.changed_again {
            self.refresh_when_due(idx);
        }
    }

    /// Refresh the active tab, which shows the folder already, and then select and show an item.
    pub(super) fn start_reveal_refresh(&mut self, refresh: InPlaceRefreshState, arm_overlay: bool) {
        let idx = self.active_tab;
        if self.can_refresh_off_screen(idx) {
            self.read_active_list_state();
            let Some(ref mut view) = self.tabs[idx].committed else {
                return;
            };
            let selection_before = view.selected_keys.clone();
            // The filter is set here, once: the user may type another one before the swap.
            if view.filter_text != refresh.filter_text {
                view.filter_text = refresh.filter_text.clone();
                self.request_tab_projection(idx);
            }
            let reveal = PendingReveal {
                state: refresh,
                selection_before,
            };
            self.tabs[idx].parked_reveal = None;
            self.start_off_screen_refresh(false, Some(reveal));
        } else {
            let tab = &mut self.tabs[idx];
            let target = tab.visible_location().clone();
            // The folder replaces search results for good, with the list kept from before them.
            tab.clear_search_runtime_state();
            self.start_navigation_inner(idx, target, None, None, Some(refresh), arm_overlay);
        }
    }

    /// Sorting the staged listing ended without a result. The old list stays in use.
    pub(super) fn handle_refresh_projection_failed(&mut self, generation: u64, projection: u64) {
        let current = self.active_projection_inputs().map(|(_, inputs)| inputs);
        let Some(refresh) = self
            .refresh
            .as_ref()
            .filter(|r| r.generation == generation && r.projection == projection)
        else {
            return;
        };
        let up_to_date = refresh.projected_for == current;
        if self.set_refresh_aside() {
            return;
        }
        if !up_to_date {
            // The user sorted or filtered in the meantime, which may well work.
            self.request_refresh_projection();
            return;
        }
        // An item to reveal is given up too: the user may select another before the next refresh.
        let Some(refresh) = self.refresh.take() else {
            return;
        };
        unsafe {
            let _ = KillTimer(Some(self.hwnd), IDT_PENDING_OVERLAY);
        }
        let idx = self.active_tab;
        self.tabs[idx].last_dirty = true;
        self.note_load_finished(refresh.tab_id, refresh.started);
        self.status_banner_notice =
            Some("This list could not be refreshed. Press F5 to try again.".to_string());
        self.refresh_chrome_and_overlays();
        if refresh.rerun_now || refresh.changed_again {
            self.refresh_when_due(idx);
        }
    }
}

/// Whether two complete listings of one folder hold the same items, in the same order on disk.
pub(super) fn same_listing(a: &DirSnapshot, b: &DirSnapshot) -> bool {
    a.is_complete
        && b.is_complete
        && a.rel_dirs.is_none()
        && b.rel_dirs.is_none()
        && a.entries.len() == b.entries.len()
        && a.truncated_reason == b.truncated_reason
        && a.name_arena == b.name_arena
        && a.created_ft == b.created_ft
        && a.accessed_ft == b.accessed_ft
        && a.recycle_meta == b.recycle_meta
        && a.entries.iter().zip(&b.entries).all(|(x, y)| {
            x.name_offset == y.name_offset
                && x.name_len == y.name_len
                && x.attrs == y.attrs
                && x.reparse_tag == y.reparse_tag
                && x.size == y.size
                && x.modified_ft == y.modified_ft
        })
}

/// Replace the view's listing by a newer one of the same folder. Selection, focus and scroll
/// position stay on the same items. If the focused or the topmost item is gone, the one that is
/// now in its row takes over. In a list that was empty, the first item gets the focus.
pub(super) fn swap_listing(
    view: &mut CommittedView,
    snapshot: Arc<DirSnapshot>,
    ordered_indices: Vec<u32>,
    stats: ProjectionStats,
) {
    let row_of = |view: &CommittedView, key: &EntryKey| {
        view.ordered_indices
            .iter()
            .position(|&ei| view.snapshot.entry_key_matches(ei as usize, key))
    };
    let was_empty = view.ordered_indices.is_empty();
    let old_rows = [&view.focused_key, &view.top_anchor_key]
        .map(|key| key.as_ref().and_then(|k| row_of(view, k)));
    view.base_sorted = stats
        .made_for
        .clone()
        .filter(|_| view.filter_text.is_empty() && snapshot.is_complete)
        .map(|made_for| (made_for, Arc::new(ordered_indices.clone())));
    view.snapshot = snapshot;
    view.ordered_indices = ordered_indices;
    view.stats = stats;
    prune_selected_keys_to_visible(
        &view.snapshot,
        &view.ordered_indices,
        view.stats.total_visible,
        true,
        &mut view.selected_keys,
    );
    let keep_or_replace = |key: &Option<EntryKey>, old_row: Option<usize>| {
        let key = key.as_ref()?;
        if row_of(view, key).is_some() {
            return Some(key.clone());
        }
        let row = old_row?.min(view.ordered_indices.len().checked_sub(1)?);
        let entry = view.entry_index_at_row(row)?;
        Some(view.snapshot.entry_key(entry))
    };
    let focused = keep_or_replace(&view.focused_key, old_rows[0]);
    let anchor = keep_or_replace(&view.top_anchor_key, old_rows[1]);
    let first = || {
        view.entry_index_at_row(0)
            .map(|entry| view.snapshot.entry_key(entry))
    };
    view.focused_key = if was_empty {
        focused.or_else(first)
    } else {
        focused
    };
    view.top_anchor_key = anchor;
}

/// Re-read the tab's folder, keeping its filter and sort, with only `key` selected and in view.
pub(super) fn reveal_refresh_state(tab: &TabState, key: EntryKey) -> InPlaceRefreshState {
    InPlaceRefreshState {
        history_cursor: tab.history_cursor,
        filter_text: tab.saved_filter.clone(),
        sort: tab.committed.as_ref().map_or(tab.saved_sort, |v| v.sort),
        selected_keys: HashSet::from([key.clone()]),
        focused_key: Some(key),
        top_anchor_key: None,
        keep_focused_visible: true,
    }
}
