use crate::model::entry::{DirSnapshot, EntryKey, INACTIVE_CACHE_MAX_BYTES};
use crate::model::filter::{ProjectionInputs, ProjectionStats};
use crate::model::location::{Location, WidePath, eq_ignore_ascii_case_u16};
use crate::model::sort::SortSpec;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

pub const MAX_HISTORY_PER_TAB: usize = 64;
pub const MAX_HISTORY_SELECTION_KEYS: usize = 256;
pub const MAX_CLOSED_TABS: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusRegion {
    Tree,
    List,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchBackend {
    Everything,
    Filesystem,
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub location: Location,
    pub filter_text: String,
    pub sort: SortSpec,
    pub focused_key: Option<EntryKey>,
    pub top_anchor_key: Option<EntryKey>,
    pub keep_focused_visible: bool,
    pub selection_sample: Vec<EntryKey>,
    pub selection_truncated: bool,
}

#[derive(Clone, Debug)]
pub struct InPlaceRefreshState {
    pub history_cursor: Option<usize>,
    pub filter_text: String,
    pub sort: SortSpec,
    pub selected_keys: HashSet<EntryKey>,
    pub focused_key: Option<EntryKey>,
    pub top_anchor_key: Option<EntryKey>,
    pub keep_focused_visible: bool,
}

/// What to select and show once an off-screen refresh is swapped in.
#[derive(Clone, Debug)]
pub struct PendingReveal {
    pub state: InPlaceRefreshState,
    /// The selection when this was requested. If the user selects something else before the swap,
    /// their selection wins.
    pub selection_before: HashSet<EntryKey>,
}

#[derive(Clone, Debug)]
pub struct ClosedTabRecord {
    pub location: Location,
    pub sort: SortSpec,
    pub filter_text: String,
    #[allow(dead_code)]
    pub show_hidden: bool,
    pub focused_key: Option<EntryKey>,
}

#[derive(Clone, Debug)]
pub struct PendingNav {
    pub generation: u64,
    pub target: Location,
    pub reveal_key: Option<EntryKey>,
    pub is_history_move: Option<usize>, // target history cursor
    pub show_overlay: bool,
    pub focus_was_in_list: bool,
}

#[derive(Clone, Debug)]
pub struct NavError {
    pub target: Location,
    pub title: String,
    pub detail: String,
    pub can_go_back: bool,
    pub after_partial: bool,
}

#[derive(Clone, Debug)]
pub struct CommittedView {
    pub location: Location,
    pub snapshot: Arc<DirSnapshot>,
    pub ordered_indices: Vec<u32>,
    /// The rows without a filter, and what they were made for.
    pub base_sorted: Option<(ProjectionInputs, Arc<Vec<u32>>)>,
    pub stats: ProjectionStats,
    pub sort: SortSpec,
    pub filter_text: String,
    #[allow(dead_code)]
    pub show_hidden: bool,
    pub selected_keys: HashSet<EntryKey>,
    pub focused_key: Option<EntryKey>,
    pub top_anchor_key: Option<EntryKey>,
    pub keep_focused_visible: bool,
    pub is_streaming: bool,
    pub is_dirty: bool,
}

impl CommittedView {
    pub fn selected_row_indices(&self) -> Vec<usize> {
        if self.selected_keys.is_empty() {
            return Vec::new();
        }
        let mut rows = Vec::with_capacity(self.selected_keys.len().min(self.ordered_indices.len()));
        for (row_idx, &entry_idx) in self.ordered_indices.iter().enumerate() {
            if self
                .snapshot
                .is_idx_in_key_set(entry_idx as usize, &self.selected_keys)
            {
                rows.push(row_idx);
            }
        }
        rows
    }

    /// The entry with this key if it has a row. A filter can hide the entry that has the focus,
    /// and a command must not act on something that is not shown.
    pub fn shown_entry(&self, key: &EntryKey) -> Option<usize> {
        let entry = self.snapshot.find_by_key(key)?;
        self.ordered_indices
            .contains(&(entry as u32))
            .then_some(entry)
    }

    pub fn entry_index_at_row(&self, row: usize) -> Option<usize> {
        self.ordered_indices.get(row).map(|&i| i as usize)
    }

    pub fn memory_bytes(&self) -> usize {
        let snap_bytes = self.snapshot.memory_bytes();
        let ordered_bytes = self.ordered_indices.capacity().saturating_mul(4);
        let base_sorted_bytes = self
            .base_sorted
            .as_ref()
            .map_or(0, |(_, v)| v.capacity().saturating_mul(4));
        let selected_bytes = self
            .selected_keys
            .capacity()
            .saturating_mul(std::mem::size_of::<EntryKey>())
            .saturating_add(
                self.selected_keys
                    .iter()
                    .map(|k| k.as_slice().len().saturating_mul(2))
                    .sum::<usize>(),
            );
        snap_bytes
            .saturating_add(ordered_bytes)
            .saturating_add(base_sorted_bytes)
            .saturating_add(selected_bytes)
    }
}

pub struct TabState {
    pub tab_id: u64,
    pub nav_gen: u64,
    pub view_rev: u64,
    pub committed: Option<CommittedView>,
    pub logical_location: Location,
    pub saved_sort: SortSpec,
    pub saved_filter: String,
    pub saved_show_hidden: bool,
    pub pending: Option<PendingNav>,
    pub error: Option<NavError>,
    pub history: Vec<HistoryEntry>,
    pub history_cursor: Option<usize>,
    pub last_focused_region: FocusRegion,
    pub last_dirty: bool,
    pub pending_refresh: Option<InPlaceRefreshState>,
    /// From a refresh that a switch to another tab cut short, for the one that makes up for it.
    pub parked_reveal: Option<PendingReveal>,
    pub dirty_during_pending: bool,
    pub needs_reconcile: bool,
    pub saved_focused_key: Option<EntryKey>,
    pub saved_top_anchor_key: Option<EntryKey>,
    pub saved_keep_focused_visible: bool,
    pub saved_selection_sample: Vec<EntryKey>,
    pub saved_selection_truncated: bool,
    pub search_regex: bool,
    pub search_subfolders: bool,
    pub search_gen: u64,
    pub search_in_progress: bool,
    pub search_backend: Option<SearchBackend>,
    pub search_total_matches: Option<u32>,
    pub search_dirs_scanned: Option<u64>,
    pub search_truncated: bool,
    pub search_error: Option<String>,
    pub search_error_is_regex: bool,
    pub saved_base_view: Option<CommittedView>,
}

impl TabState {
    pub fn new(
        tab_id: u64,
        initial_location: Location,
        default_sort: SortSpec,
        show_hidden: bool,
    ) -> Self {
        Self {
            tab_id,
            nav_gen: 0,
            view_rev: 0,
            committed: None,
            logical_location: initial_location,
            saved_sort: default_sort,
            saved_filter: String::new(),
            saved_show_hidden: show_hidden,
            pending: None,
            error: None,
            history: Vec::new(),
            history_cursor: None,
            last_focused_region: FocusRegion::List,
            last_dirty: false,
            pending_refresh: None,
            parked_reveal: None,
            dirty_during_pending: false,
            needs_reconcile: false,
            saved_focused_key: None,
            saved_top_anchor_key: None,
            saved_keep_focused_visible: true,
            saved_selection_sample: Vec::new(),
            saved_selection_truncated: false,
            search_regex: false,
            search_subfolders: false,
            search_gen: 0,
            search_in_progress: false,
            search_backend: None,
            search_total_matches: None,
            search_dirs_scanned: None,
            search_truncated: false,
            search_error: None,
            search_error_is_regex: false,
            saved_base_view: None,
        }
    }

    pub fn matches_generation(&self, tab_id: u64, nav_gen: u64) -> bool {
        self.tab_id == tab_id && self.nav_gen == nav_gen
    }

    pub fn matches_search_generation(&self, tab_id: u64, nav_gen: u64, search_gen: u64) -> bool {
        self.tab_id == tab_id && self.nav_gen == nav_gen && self.search_gen == search_gen
    }

    pub fn clear_search_runtime_state(&mut self) {
        self.search_gen = self.search_gen.wrapping_add(1);
        self.search_in_progress = false;
        self.search_backend = None;
        self.search_total_matches = None;
        self.search_dirs_scanned = None;
        self.search_truncated = false;
        self.search_error = None;
        self.search_error_is_regex = false;
        self.saved_base_view = None;
    }

    pub fn is_showing_search_results(&self) -> bool {
        self.committed
            .as_ref()
            .is_some_and(|c| c.snapshot.is_recursive_search())
    }

    pub fn visible_location(&self) -> &Location {
        if let Some(ref p) = self.pending {
            &p.target
        } else if let Some(ref e) = self.error {
            &e.target
        } else if let Some(ref c) = self.committed {
            &c.location
        } else {
            &self.logical_location
        }
    }

    pub fn can_go_back(&self) -> bool {
        if self.pending.is_some() && self.committed.is_some() {
            return true;
        }
        matches!(self.history_cursor, Some(c) if c > 0)
    }

    pub fn can_go_forward(&self) -> bool {
        if self.pending.is_some() {
            return false;
        }
        matches!(self.history_cursor, Some(c) if c + 1 < self.history.len())
    }

    pub fn snapshot_for_history(&self) -> Option<HistoryEntry> {
        let c = if self
            .committed
            .as_ref()
            .is_some_and(|v| v.snapshot.is_recursive_search())
        {
            self.saved_base_view.as_ref()?
        } else {
            self.committed.as_ref()?
        };
        let sort = if c.sort.column == crate::model::sort::SortColumn::Folder {
            if self.saved_sort.column == crate::model::sort::SortColumn::Folder {
                SortSpec::default()
            } else {
                self.saved_sort
            }
        } else {
            c.sort
        };
        let selection_truncated = c.selected_keys.len() > MAX_HISTORY_SELECTION_KEYS;
        let selection_sample: Vec<EntryKey> = c
            .selected_keys
            .iter()
            .take(MAX_HISTORY_SELECTION_KEYS)
            .cloned()
            .collect();
        Some(HistoryEntry {
            location: c.location.clone(),
            filter_text: c.filter_text.clone(),
            sort,
            focused_key: c.focused_key.clone(),
            top_anchor_key: c.top_anchor_key.clone(),
            keep_focused_visible: c.keep_focused_visible,
            selection_sample,
            selection_truncated,
        })
    }

    /// Commit a new history location on successful fresh navigation.
    pub fn record_committed_history(&mut self, entry: HistoryEntry) {
        if let Some(cursor) = self.history_cursor {
            if cursor + 1 < self.history.len() {
                self.history.truncate(cursor + 1);
            }
            if let Some(cur) = self.history.get(cursor)
                && cur.location == entry.location
            {
                self.history[cursor] = entry;
                return;
            }
        }
        self.history.push(entry);
        if self.history.len() > MAX_HISTORY_PER_TAB {
            let excess = self.history.len() - MAX_HISTORY_PER_TAB;
            self.history.drain(0..excess);
        }
        self.history_cursor = Some(self.history.len() - 1);
    }

    /// Update current history snapshot in place before navigating away.
    pub fn update_current_history_snapshot(&mut self) {
        if let Some(cursor) = self.history_cursor
            && let Some(snap) = self.snapshot_for_history()
            && let Some(slot) = self.history.get_mut(cursor)
            && slot.location == snap.location
        {
            *slot = snap;
        }
    }
}

/// Parked inactive tab state stored in `InactiveViewCache`, budgeting both the
/// displayed view (`committed`) and any recursive-search base folder view (`base_view`).
#[derive(Clone)]
pub struct ParkedTabViews {
    pub committed: Option<CommittedView>,
    pub base_view: Option<CommittedView>,
}

impl ParkedTabViews {
    pub fn memory_bytes(&self) -> usize {
        self.committed
            .as_ref()
            .map_or(0, CommittedView::memory_bytes)
            .saturating_add(
                self.base_view
                    .as_ref()
                    .map_or(0, CommittedView::memory_bytes),
            )
    }

    pub fn is_empty(&self) -> bool {
        self.committed.is_none() && self.base_view.is_none()
    }
}

/// Shared 16 MiB LRU cache owning inactive `CommittedView` instances (including
/// recursive-search base views) directly (AUD-005 / AUD-006).
pub struct InactiveViewCache {
    max_bytes: usize,
    total_bytes: usize,
    entries: VecDeque<(u64, ParkedTabViews, usize)>,
}

impl InactiveViewCache {
    pub fn new() -> Self {
        Self::with_max_bytes(INACTIVE_CACHE_MAX_BYTES)
    }

    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            total_bytes: 0,
            entries: VecDeque::new(),
        }
    }

    #[cfg(test)]
    pub fn put_view(&mut self, tab_id: u64, view: CommittedView) {
        self.put_views(tab_id, Some(view), None);
    }

    pub fn put_views(
        &mut self,
        tab_id: u64,
        committed: Option<CommittedView>,
        mut base_view: Option<CommittedView>,
    ) {
        self.remove(tab_id);
        let mut parked = ParkedTabViews {
            committed,
            base_view: base_view.take(),
        };
        if parked.is_empty() {
            return;
        }
        let mut bytes = parked.memory_bytes();
        // If combined committed + base_view exceeds the entire cache cap, drop the
        // recoverable base_view first and try keeping committed alone.
        if bytes > self.max_bytes && parked.base_view.is_some() && parked.committed.is_some() {
            parked.base_view = None;
            bytes = parked.memory_bytes();
        }
        if bytes > self.max_bytes {
            return;
        }
        while self.total_bytes.saturating_add(bytes) > self.max_bytes {
            if let Some((_, _, evicted_bytes)) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted_bytes);
            } else {
                break;
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(bytes);
        self.entries.push_back((tab_id, parked, bytes));
    }

    #[cfg(test)]
    pub fn take_view(&mut self, tab_id: u64) -> Option<CommittedView> {
        self.take_views(tab_id).and_then(|p| p.committed)
    }

    pub fn take_views(&mut self, tab_id: u64) -> Option<ParkedTabViews> {
        if let Some(pos) = self.entries.iter().position(|(id, _, _)| *id == tab_id) {
            let (_, parked, bytes) = self.entries.remove(pos)?;
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
            Some(parked)
        } else {
            None
        }
    }

    pub fn remove(&mut self, tab_id: u64) {
        if let Some(pos) = self.entries.iter().position(|(id, _, _)| *id == tab_id)
            && let Some((_, _, bytes)) = self.entries.remove(pos)
        {
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
        }
    }

    #[cfg(test)]
    pub fn total_bytes(&self) -> usize {
        self.total_bytes
    }

    #[cfg(test)]
    pub fn contains(&self, tab_id: u64) -> bool {
        self.entries.iter().any(|(id, _, _)| *id == tab_id)
    }

    pub fn mark_dirty_for_path(&mut self, path: &WidePath) {
        for (_, parked, _) in &mut self.entries {
            if let Some(ref mut view) = parked.committed
                && let Location::FsPath(ref wp) = view.location
                && eq_ignore_ascii_case_u16(wp.as_slice(), path.as_slice())
            {
                view.is_dirty = true;
            }
            if let Some(ref mut base) = parked.base_view
                && let Location::FsPath(ref wp) = base.location
                && eq_ignore_ascii_case_u16(wp.as_slice(), path.as_slice())
            {
                base.is_dirty = true;
            }
        }
    }
}

impl Default for InactiveViewCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::{EntryRecord, compute_ext_offset};
    use crate::model::filter::{CompiledQuery, build_projection};
    use crate::model::location::WidePath;

    fn make_history_entry(path: &str) -> HistoryEntry {
        HistoryEntry {
            location: Location::FsPath(WidePath::from_str_lossless(path)),
            filter_text: String::new(),
            sort: SortSpec::default(),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            selection_sample: Vec::new(),
            selection_truncated: false,
        }
    }

    fn make_large_committed_view(path: &str, count: usize) -> CommittedView {
        let wp = WidePath::from_str_lossless(path);
        let mut snap = DirSnapshot::new(Arc::new(wp.clone()));
        for i in 0..count {
            let name: Vec<u16> = format!("entry_{i:06}.txt").encode_utf16().collect();
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend_from_slice(&name);
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: name.len() as u16,
                ext_offset: compute_ext_offset(&name, false),
                attrs: 0x80,
                reparse_tag: 0,
                size: 10,
                modified_ft: 1,
            });
        }
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        CommittedView {
            location: Location::FsPath(wp),
            snapshot: snap,
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::new(),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        }
    }

    #[test]
    fn history_capped_at_64_and_truncates_forward() {
        let mut tab = TabState::new(1, Location::ThisPc, SortSpec::default(), false);
        for i in 0..70 {
            tab.record_committed_history(make_history_entry(&format!(r"C:\Folder_{i}")));
        }
        assert_eq!(tab.history.len(), MAX_HISTORY_PER_TAB);
        assert_eq!(tab.history_cursor, Some(MAX_HISTORY_PER_TAB - 1));

        // Simulate navigating back to index 10 and committing a fresh navigation
        tab.history_cursor = Some(10);
        tab.record_committed_history(make_history_entry(r"C:\Branch"));
        assert_eq!(tab.history.len(), 12);
        assert_eq!(tab.history_cursor, Some(11));
        assert!(!tab.can_go_forward());
    }

    #[test]
    fn inactive_view_cache_owns_views_evicts_drops_snapshots_and_marks_dirty() {
        let mut cache = InactiveViewCache::new();
        let mut weak_snaps = Vec::new();
        for tab_id in 1..=20u64 {
            let mut view = make_large_committed_view(&format!(r"C:\Big_{tab_id}"), 25_000);
            let made_for = ProjectionInputs::new(
                &CompiledQuery::empty(),
                true,
                false,
                SortSpec::default(),
                None,
            );
            view.base_sorted = Some((made_for, Arc::new(vec![0; 1024])));
            let expected_bytes = view.memory_bytes();
            assert!(expected_bytes > view.snapshot.memory_bytes());
            weak_snaps.push((tab_id, Arc::downgrade(&view.snapshot)));
            cache.put_view(tab_id, view);
            assert!(cache.total_bytes() <= INACTIVE_CACHE_MAX_BYTES);
        }
        // Evicted tab 1 actually dropped its snapshot (no extra Arc retained)
        assert!(!cache.contains(1));
        assert!(weak_snaps[0].1.strong_count() == 0);
        // Tab 20 is retained and owned
        assert!(cache.contains(20));
        assert_eq!(weak_snaps[19].1.strong_count(), 1);

        // Case-insensitive mark_dirty_for_path sets is_dirty on matching cached view
        cache.mark_dirty_for_path(&WidePath::from_str_lossless(r"c:\big_20"));
        let before_take = cache.total_bytes();
        let taken = cache.take_view(20).expect("tab 20 should be cached");
        assert!(taken.is_dirty);
        assert!(!cache.contains(20));
        assert_eq!(cache.total_bytes(), before_take - taken.memory_bytes());

        for tab_id in 1..20u64 {
            cache.remove(tab_id);
        }
        assert_eq!(cache.total_bytes(), 0);
    }

    #[test]
    fn selection_truncated_and_in_place_refresh_state() {
        let mut tab = TabState::new(
            1,
            Location::FsPath(WidePath::from_str_lossless(r"C:\Many")),
            SortSpec::default(),
            true,
        );
        assert!(tab.pending_refresh.is_none());
        assert!(!tab.dirty_during_pending);
        assert!(!tab.needs_reconcile);
        assert!(!tab.saved_selection_truncated);

        let mut view = make_large_committed_view(r"C:\Many", 300);
        for i in 0..260 {
            let k = view.snapshot.entry_key(i);
            view.selected_keys.insert(k);
        }
        let first_key = view.snapshot.entry_key(0);
        view.focused_key = Some(first_key.clone());
        tab.committed = Some(view);

        let he = tab.snapshot_for_history().expect("history snapshot");
        assert!(he.selection_truncated);
        assert_eq!(he.selection_sample.len(), MAX_HISTORY_SELECTION_KEYS);

        let refresh = InPlaceRefreshState {
            history_cursor: Some(0),
            filter_text: "entry".to_string(),
            sort: SortSpec::default(),
            selected_keys: HashSet::from([first_key.clone()]),
            focused_key: Some(first_key),
            top_anchor_key: None,
            keep_focused_visible: true,
        };
        tab.pending_refresh = Some(refresh);
        assert_eq!(tab.pending_refresh.as_ref().unwrap().filter_text, "entry");
    }

    #[test]
    fn stale_generation_rejected() {
        let mut tab = TabState::new(7, Location::ThisPc, SortSpec::default(), false);
        tab.nav_gen = 3;
        assert!(tab.matches_generation(7, 3));
        assert!(!tab.matches_generation(7, 2));
        assert!(!tab.matches_generation(8, 3));

        assert!(!tab.search_regex);
        assert!(!tab.search_subfolders);
        assert!(!tab.search_in_progress);
        assert!(!tab.is_showing_search_results());
        tab.search_gen = 5;
        tab.search_in_progress = true;
        tab.search_backend = Some(SearchBackend::Everything);
        tab.search_total_matches = Some(42);
        tab.search_truncated = true;
        tab.search_error = Some("err".to_string());
        tab.search_error_is_regex = true;
        assert!(tab.matches_search_generation(7, 3, 5));
        assert!(!tab.matches_search_generation(7, 3, 4));
        tab.clear_search_runtime_state();
        assert_eq!(tab.search_gen, 6);
        assert!(!tab.search_in_progress);
        assert_eq!(tab.search_backend, None);
        assert_eq!(tab.search_total_matches, None);
        assert!(!tab.search_truncated);
        assert_eq!(tab.search_error, None);
        assert!(!tab.search_error_is_regex);
        assert!(tab.saved_base_view.is_none());
    }

    #[test]
    fn history_snapshot_uses_saved_base_view_during_recursive_search() {
        let root = WidePath::from_str_lossless(r"D:\");
        let loc = Location::FsPath(root.clone());
        let base_view = make_large_committed_view(r"D:\", 3);
        let mut rec_snap = DirSnapshot::new_recursive(Arc::new(root));
        let u16s = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        assert!(rec_snap.push_search_entry(&u16s("Sub"), &u16s("a.png"), 0x20, 0, 10, 1));
        rec_snap.is_complete = true;
        let rec_snap = Arc::new(rec_snap);
        let (ordered_indices, stats) = build_projection(&rec_snap, "", true, SortSpec::default());
        let mut tab = TabState::new(1, loc.clone(), SortSpec::default(), true);
        tab.saved_base_view = Some(base_view);
        tab.committed = Some(CommittedView {
            location: loc,
            snapshot: rec_snap,
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec {
                column: crate::model::sort::SortColumn::Folder,
                direction: crate::model::sort::SortDirection::Ascending,
            },
            filter_text: "*.png".to_string(),
            show_hidden: true,
            selected_keys: HashSet::new(),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });

        let he = tab.snapshot_for_history().expect("history from base view");
        assert_eq!(he.filter_text, "");
        assert_eq!(he.sort.column, crate::model::sort::SortColumn::Name);
    }

    #[test]
    fn inactive_cache_budgets_both_committed_and_base_views_and_handles_eviction() {
        let v1 = make_large_committed_view(r"C:\Dir1", 200);
        let b1 = make_large_committed_view(r"C:\Dir1", 200);
        let single_bytes = v1.memory_bytes();
        assert!(single_bytes > 0);

        // Cap fits 3 single views: storing committed+base (2 views) fits cleanly and tracks both.
        let mut cache = InactiveViewCache::with_max_bytes(single_bytes * 3);
        cache.put_views(1, Some(v1.clone()), Some(b1.clone()));
        assert_eq!(cache.total_bytes(), single_bytes * 2);
        assert!(cache.contains(1));

        // Marking path dirty invalidates both committed and base_view.
        cache.mark_dirty_for_path(&WidePath::from_str_lossless(r"C:\Dir1"));
        let taken = cache.take_views(1).expect("tab 1 cached");
        assert!(taken.committed.as_ref().unwrap().is_dirty);
        assert!(taken.base_view.as_ref().unwrap().is_dirty);
        assert_eq!(cache.total_bytes(), 0);

        // If combined committed+base exceeds max_bytes, base_view is dropped first while committed stays.
        let mut tight = InactiveViewCache::with_max_bytes(single_bytes + single_bytes / 2);
        tight.put_views(2, Some(v1.clone()), Some(b1.clone()));
        assert_eq!(tight.total_bytes(), single_bytes);
        let taken2 = tight.take_views(2).expect("committed alone should fit");
        assert!(taken2.committed.is_some());
        assert!(taken2.base_view.is_none());
    }
}
