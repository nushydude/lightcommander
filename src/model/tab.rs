use crate::model::entry::{DirSnapshot, EntryKey, INACTIVE_CACHE_MAX_BYTES};
use crate::model::filter::ProjectionStats;
use crate::model::location::Location;
use crate::model::sort::SortSpec;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

pub const MAX_HISTORY_PER_TAB: usize = 64;
pub const MAX_HISTORY_SELECTION_KEYS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusRegion {
    Tree,
    List,
}

#[derive(Clone, Debug)]
pub struct HistoryEntry {
    pub location: Location,
    pub filter_text: String,
    pub sort: SortSpec,
    pub focused_key: Option<EntryKey>,
    pub top_anchor_key: Option<EntryKey>,
    pub selection_sample: Vec<EntryKey>,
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
    pub base_sorted: Option<(SortSpec, bool, Vec<u32>)>,
    pub stats: ProjectionStats,
    pub sort: SortSpec,
    pub filter_text: String,
    pub show_hidden: bool,
    pub selected_keys: HashSet<EntryKey>,
    pub focused_key: Option<EntryKey>,
    pub top_anchor_key: Option<EntryKey>,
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
            let key = self.snapshot.entry_key(entry_idx as usize);
            if self.selected_keys.contains(&key) {
                rows.push(row_idx);
            }
        }
        rows
    }

    pub fn entry_index_at_row(&self, row: usize) -> Option<usize> {
        self.ordered_indices.get(row).map(|&i| i as usize)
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
        }
    }

    pub fn matches_generation(&self, tab_id: u64, nav_gen: u64) -> bool {
        self.tab_id == tab_id && self.nav_gen == nav_gen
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
        let c = self.committed.as_ref()?;
        let selection_sample: Vec<EntryKey> = c
            .selected_keys
            .iter()
            .take(MAX_HISTORY_SELECTION_KEYS)
            .cloned()
            .collect();
        Some(HistoryEntry {
            location: c.location.clone(),
            filter_text: c.filter_text.clone(),
            sort: c.sort,
            focused_key: c.focused_key.clone(),
            top_anchor_key: c.top_anchor_key.clone(),
            selection_sample,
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

/// Shared 16 MiB LRU cache for inactive tab snapshots.
pub struct InactiveCache {
    max_bytes: usize,
    total_bytes: usize,
    entries: VecDeque<(u64, Arc<DirSnapshot>, usize)>,
}

impl InactiveCache {
    pub fn new() -> Self {
        Self {
            max_bytes: INACTIVE_CACHE_MAX_BYTES,
            total_bytes: 0,
            entries: VecDeque::new(),
        }
    }

    pub fn put(&mut self, tab_id: u64, snap: Arc<DirSnapshot>) {
        self.remove(tab_id);
        let bytes = snap.memory_bytes();
        if bytes > self.max_bytes {
            return;
        }
        while self.total_bytes + bytes > self.max_bytes {
            if let Some((_, _, evicted_bytes)) = self.entries.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(evicted_bytes);
            } else {
                break;
            }
        }
        self.total_bytes += bytes;
        self.entries.push_back((tab_id, snap, bytes));
    }

    pub fn take(&mut self, tab_id: u64) -> Option<Arc<DirSnapshot>> {
        if let Some(pos) = self.entries.iter().position(|(id, _, _)| *id == tab_id) {
            let (_, snap, bytes) = self.entries.remove(pos)?;
            self.total_bytes = self.total_bytes.saturating_sub(bytes);
            Some(snap)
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
}

impl Default for InactiveCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::{EntryRecord, compute_ext_offset};
    use crate::model::location::WidePath;

    fn make_history_entry(path: &str) -> HistoryEntry {
        HistoryEntry {
            location: Location::FsPath(WidePath::from_str_lossless(path)),
            filter_text: String::new(),
            sort: SortSpec::default(),
            focused_key: None,
            top_anchor_key: None,
            selection_sample: Vec::new(),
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
    fn inactive_cache_evicts_lru_within_16_mib() {
        let mut cache = InactiveCache::new();
        for tab_id in 1..=20u64 {
            let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\Big")));
            for i in 0..25_000 {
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
            cache.put(tab_id, Arc::new(snap));
            assert!(cache.total_bytes() <= INACTIVE_CACHE_MAX_BYTES);
        }
        assert!(cache.take(1).is_none());
        assert!(cache.take(20).is_some());
    }

    #[test]
    fn stale_generation_rejected() {
        let mut tab = TabState::new(7, Location::ThisPc, SortSpec::default(), false);
        tab.nav_gen = 3;
        assert!(tab.matches_generation(7, 3));
        assert!(!tab.matches_generation(7, 2));
        assert!(!tab.matches_generation(8, 3));
    }
}
