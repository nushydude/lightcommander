use crate::model::location::WidePath;
use std::collections::HashMap;
use std::sync::Arc;

pub const FILE_ATTR_DIRECTORY: u32 = 0x10;
pub const FILE_ATTR_HIDDEN: u32 = 0x02;
pub const FILE_ATTR_SYSTEM: u32 = 0x04;

/// Default limits per SPEC §5.9.
pub const DEFAULT_MAX_ENTRIES: usize = 1_000_000;
pub const DEFAULT_MAX_STORAGE_BYTES: usize = 96 * 1024 * 1024;
pub const INACTIVE_CACHE_MAX_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct EntryKey(pub Box<[u16]>);

impl EntryKey {
    pub fn from_slice(s: &[u16]) -> Self {
        Self(s.into())
    }

    pub fn as_slice(&self) -> &[u16] {
        &self.0
    }
}

/// Compact 32-byte row record stored alongside a flat UTF-16 name arena.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EntryRecord {
    pub name_offset: u32,
    pub name_len: u16,
    /// Offset of the dot of the extension relative to name start (`u16::MAX` if none).
    pub ext_offset: u16,
    pub attrs: u32,
    pub reparse_tag: u32,
    pub size: u64,
    pub modified_ft: u64,
}

const _: () = assert!(std::mem::size_of::<EntryRecord>() == 32);

impl EntryRecord {
    pub fn is_dir(&self) -> bool {
        (self.attrs & FILE_ATTR_DIRECTORY) != 0
    }

    pub fn is_hidden(&self) -> bool {
        (self.attrs & FILE_ATTR_HIDDEN) != 0
    }

    pub fn is_protected_system(&self) -> bool {
        (self.attrs & (FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM))
            == (FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecycleItemMeta {
    pub recycle_path: WidePath,
    pub original_dir: WidePath,
}

/// Raw batch emitted by the enumeration worker before committing into `DirSnapshot`.
#[derive(Clone, Debug)]
pub struct RawBatch {
    pub name_arena: Vec<u16>,
    pub entries: Vec<EntryRecord>,
    pub recycle_meta: Option<Vec<RecycleItemMeta>>,
}

/// Storage limits (configurable in tests for N5).
#[derive(Clone, Copy, Debug)]
pub struct StorageLimits {
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl Default for StorageLimits {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_bytes: DEFAULT_MAX_STORAGE_BYTES,
        }
    }
}

/// Interned relative parent-directory table for recursive search snapshots.
/// `dir_id == 0` always represents `""` (direct child of the search root).
#[derive(Clone, Debug)]
pub struct RelDirTable {
    dir_arena: Vec<u16>,
    dir_spans: Vec<(u32, u32)>,
    lookup: HashMap<Box<[u16]>, u32>,
    entry_dir_ids: Vec<u32>,
}

impl RelDirTable {
    pub fn new() -> Self {
        Self {
            dir_arena: Vec::new(),
            dir_spans: vec![(0, 0)],
            lookup: HashMap::new(),
            entry_dir_ids: Vec::new(),
        }
    }

    /// Intern a relative directory slice (without leading/trailing `\`) and return its `dir_id`.
    /// Empty slices always map to `0`.
    pub fn intern(&mut self, rel_dir: &[u16]) -> u32 {
        let trimmed = trim_backslashes_u16(rel_dir);
        if trimmed.is_empty() {
            return 0;
        }
        if let Some(&id) = self.lookup.get(trimmed) {
            return id;
        }
        let Ok(off) = u32::try_from(self.dir_arena.len()) else {
            return 0;
        };
        let Ok(len) = u32::try_from(trimmed.len()) else {
            return 0;
        };
        let Ok(id) = u32::try_from(self.dir_spans.len()) else {
            return 0;
        };
        self.dir_arena.extend_from_slice(trimmed);
        self.dir_spans.push((off, len));
        self.lookup.insert(trimmed.into(), id);
        id
    }

    pub fn push_entry_dir(&mut self, dir_id: u32) {
        self.entry_dir_ids.push(dir_id);
    }

    pub fn ensure_entry_len(&mut self, len: usize) {
        if self.entry_dir_ids.len() < len {
            self.entry_dir_ids.resize(len, 0);
        }
    }

    pub fn dir_slice(&self, dir_id: u32) -> &[u16] {
        let Some(&(off, len)) = self.dir_spans.get(dir_id as usize) else {
            return &[];
        };
        let start = off as usize;
        let end = start.saturating_add(len as usize);
        if end <= self.dir_arena.len() {
            &self.dir_arena[start..end]
        } else {
            &[]
        }
    }

    pub fn entry_dir_slice(&self, entry_idx: usize) -> &[u16] {
        let Some(&dir_id) = self.entry_dir_ids.get(entry_idx) else {
            return &[];
        };
        if dir_id == 0 {
            return &[];
        }
        self.dir_slice(dir_id)
    }

    #[allow(dead_code)]
    pub fn unique_dir_count(&self) -> usize {
        self.dir_spans.len()
    }

    pub fn memory_bytes(&self) -> usize {
        let arena = self.dir_arena.capacity().saturating_mul(2);
        let spans = self.dir_spans.capacity().saturating_mul(8);
        let ids = self.entry_dir_ids.capacity().saturating_mul(4);
        let lookup_overhead = self
            .lookup
            .capacity()
            .saturating_mul(std::mem::size_of::<(Box<[u16]>, u32)>())
            .saturating_add(self.dir_arena.len().saturating_mul(2));
        arena
            .saturating_add(spans)
            .saturating_add(ids)
            .saturating_add(lookup_overhead)
    }
}

impl Default for RelDirTable {
    fn default() -> Self {
        Self::new()
    }
}

#[inline]
fn trim_backslashes_u16(mut s: &[u16]) -> &[u16] {
    let slash = b'\\' as u16;
    while let Some(&first) = s.first() {
        if first == slash {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = s.last() {
        if last == slash {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

#[derive(Clone, Debug)]
pub struct DirSnapshot {
    pub parent: Arc<WidePath>,
    pub name_arena: Vec<u16>,
    pub entries: Vec<EntryRecord>,
    pub rel_dirs: Option<RelDirTable>,
    pub recycle_meta: Option<Vec<RecycleItemMeta>>,
    pub is_complete: bool,
    pub truncated_reason: Option<String>,
}

impl DirSnapshot {
    pub fn new(parent: Arc<WidePath>) -> Self {
        Self {
            parent,
            name_arena: Vec::new(),
            entries: Vec::new(),
            rel_dirs: None,
            recycle_meta: None,
            is_complete: false,
            truncated_reason: None,
        }
    }

    pub fn new_recursive(parent: Arc<WidePath>) -> Self {
        Self {
            parent,
            name_arena: Vec::new(),
            entries: Vec::new(),
            rel_dirs: Some(RelDirTable::new()),
            recycle_meta: None,
            is_complete: false,
            truncated_reason: None,
        }
    }

    pub fn new_recycle_bin() -> Self {
        Self {
            parent: Arc::new(WidePath::from_str_lossless("Recycle Bin")),
            name_arena: Vec::new(),
            entries: Vec::new(),
            rel_dirs: None,
            recycle_meta: Some(Vec::new()),
            is_complete: false,
            truncated_reason: None,
        }
    }

    pub fn is_recursive_search(&self) -> bool {
        self.rel_dirs.is_some()
    }

    #[allow(dead_code)]
    pub fn is_recycle_bin(&self) -> bool {
        self.recycle_meta.is_some()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[allow(dead_code)]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn memory_bytes(&self) -> usize {
        let arena_bytes = self.name_arena.capacity().saturating_mul(2);
        let rec_bytes = self
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<EntryRecord>());
        let parent_bytes = self.parent.as_slice().len().saturating_mul(2);
        let rel_bytes = self.rel_dirs.as_ref().map_or(0, RelDirTable::memory_bytes);
        let recycle_bytes = self.recycle_meta.as_ref().map_or(0, |meta| {
            meta.capacity()
                .saturating_mul(std::mem::size_of::<RecycleItemMeta>())
                .saturating_add(
                    meta.iter()
                        .map(|m| {
                            (m.recycle_path.as_slice().len() + m.original_dir.as_slice().len())
                                .saturating_mul(2)
                        })
                        .sum::<usize>(),
                )
        });
        arena_bytes
            .saturating_add(rec_bytes)
            .saturating_add(parent_bytes)
            .saturating_add(rel_bytes)
            .saturating_add(recycle_bytes)
    }

    pub fn name_slice(&self, idx: usize) -> &[u16] {
        let r = &self.entries[idx];
        let start = r.name_offset as usize;
        let end = start + r.name_len as usize;
        &self.name_arena[start..end]
    }

    pub fn entry_rel_dir(&self, idx: usize) -> &[u16] {
        if let Some(ref meta) = self.recycle_meta {
            return meta.get(idx).map_or(&[], |m| m.original_dir.as_slice());
        }
        match self.rel_dirs {
            Some(ref table) => table.entry_dir_slice(idx),
            None => &[],
        }
    }

    pub fn entry_parent_dir(&self, idx: usize) -> WidePath {
        let rel = self.entry_rel_dir(idx);
        if rel.is_empty() {
            self.parent.as_ref().clone()
        } else {
            self.parent.join_child(rel)
        }
    }

    pub fn entry_full_path(&self, idx: usize) -> WidePath {
        if let Some(ref meta) = self.recycle_meta {
            return meta
                .get(idx)
                .map(|m| m.recycle_path.clone())
                .unwrap_or_else(|| self.parent.join_child(self.name_slice(idx)));
        }
        let name = self.name_slice(idx);
        let rel = self.entry_rel_dir(idx);
        if rel.is_empty() {
            self.parent.join_child(name)
        } else {
            self.parent.join_child(rel).join_child(name)
        }
    }

    pub fn ext_slice(&self, idx: usize) -> &[u16] {
        let r = &self.entries[idx];
        if r.is_dir() || r.ext_offset == u16::MAX {
            return &[];
        }
        let start = r.name_offset as usize + r.ext_offset as usize;
        let end = r.name_offset as usize + r.name_len as usize;
        if start < end {
            &self.name_arena[start..end]
        } else {
            &[]
        }
    }

    pub fn entry_key(&self, idx: usize) -> EntryKey {
        if let Some(ref meta) = self.recycle_meta {
            return meta
                .get(idx)
                .map(|m| EntryKey::from_slice(m.recycle_path.as_slice()))
                .unwrap_or_else(|| EntryKey::from_slice(self.name_slice(idx)));
        }
        let name = self.name_slice(idx);
        let rel = self.entry_rel_dir(idx);
        if rel.is_empty() {
            EntryKey::from_slice(name)
        } else {
            let mut key = Vec::with_capacity(rel.len() + 1 + name.len());
            key.extend_from_slice(rel);
            key.push(b'\\' as u16);
            key.extend_from_slice(name);
            EntryKey(key.into_boxed_slice())
        }
    }

    pub fn find_by_key(&self, key: &EntryKey) -> Option<usize> {
        let target = key.as_slice();
        if let Some(ref meta) = self.recycle_meta {
            return meta
                .iter()
                .position(|m| m.recycle_path.as_slice() == target);
        }
        if self.rel_dirs.is_none() {
            return (0..self.entries.len()).find(|&i| self.name_slice(i) == target);
        }
        let slash = b'\\' as u16;
        (0..self.entries.len()).find(|&i| {
            let rel = self.entry_rel_dir(i);
            let name = self.name_slice(i);
            if rel.is_empty() {
                name == target
            } else {
                target.len() == rel.len() + 1 + name.len()
                    && target[rel.len()] == slash
                    && &target[..rel.len()] == rel
                    && &target[rel.len() + 1..] == name
            }
        })
    }

    /// Append a recursive search entry, interning `rel_dir` in `RelDirTable`.
    /// Returns `false` if name offset/length exceeds `EntryRecord` capacity.
    #[allow(clippy::too_many_arguments)]
    pub fn push_search_entry(
        &mut self,
        rel_dir: &[u16],
        name: &[u16],
        attrs: u32,
        reparse_tag: u32,
        size: u64,
        modified_ft: u64,
    ) -> bool {
        let Ok(name_offset) = u32::try_from(self.name_arena.len()) else {
            return false;
        };
        let Ok(name_len) = u16::try_from(name.len()) else {
            return false;
        };
        let existing_len = self.entries.len();
        let table = self.rel_dirs.get_or_insert_with(RelDirTable::new);
        table.ensure_entry_len(existing_len);
        let dir_id = table.intern(rel_dir);

        let is_dir = (attrs & FILE_ATTR_DIRECTORY) != 0;
        let ext_offset = compute_ext_offset(name, is_dir);
        self.name_arena.extend_from_slice(name);
        self.entries.push(EntryRecord {
            name_offset,
            name_len,
            ext_offset,
            attrs,
            reparse_tag,
            size: if is_dir { 0 } else { size },
            modified_ft,
        });
        table.push_entry_dir(dir_id);
        true
    }

    /// Append a recursive search entry while enforcing `StorageLimits`.
    #[allow(clippy::too_many_arguments, dead_code)]
    pub fn try_push_search_entry(
        &mut self,
        rel_dir: &[u16],
        name: &[u16],
        attrs: u32,
        reparse_tag: u32,
        size: u64,
        modified_ft: u64,
        limits: StorageLimits,
    ) -> Result<(), String> {
        if self.entries.len() >= limits.max_entries {
            let msg = format!(
                "Search limit reached ({} entries). Showing partial results.",
                limits.max_entries
            );
            self.truncated_reason = Some(msg.clone());
            return Err(msg);
        }
        let Some(new_arena_len) = self.name_arena.len().checked_add(name.len()) else {
            let msg = "Name arena overflow.".to_string();
            self.truncated_reason = Some(msg.clone());
            return Err(msg);
        };
        let next_count = self.entries.len() + 1;
        let rel_bytes = self.rel_dirs.as_ref().map_or(0, RelDirTable::memory_bytes);
        let estimated_bytes = new_arena_len
            .saturating_mul(2)
            .saturating_add(next_count.saturating_mul(std::mem::size_of::<EntryRecord>() + 12))
            .saturating_add(rel_bytes);
        if estimated_bytes > limits.max_bytes {
            let msg = format!(
                "Search memory limit reached ({} MiB). Showing partial results.",
                limits.max_bytes / (1024 * 1024)
            );
            self.truncated_reason = Some(msg.clone());
            return Err(msg);
        }
        if !self.push_search_entry(rel_dir, name, attrs, reparse_tag, size, modified_ft) {
            let msg = "Search name capacity reached.".to_string();
            self.truncated_reason = Some(msg.clone());
            return Err(msg);
        }
        Ok(())
    }

    /// Append a raw batch while checking integer overflow and storage caps.
    /// Returns `Err(reason)` if the protection cap was hit (some or zero entries appended).
    pub fn append_batch(&mut self, batch: &RawBatch, limits: StorageLimits) -> Result<(), String> {
        for (i, rec) in batch.entries.iter().enumerate() {
            if self.entries.len() >= limits.max_entries {
                let msg = format!(
                    "Listing limit reached ({} entries). Showing partial results.",
                    limits.max_entries
                );
                self.truncated_reason = Some(msg.clone());
                return Err(msg);
            }
            let src_start = rec.name_offset as usize;
            let src_len = rec.name_len as usize;
            let Some(src_end) = src_start.checked_add(src_len) else {
                let msg = "Entry name offset overflow.".to_string();
                self.truncated_reason = Some(msg.clone());
                return Err(msg);
            };
            if src_end > batch.name_arena.len() {
                continue;
            }
            // Account for estimated storage including ~8 bytes per projection index
            let new_arena_len = match self.name_arena.len().checked_add(src_len) {
                Some(v) => v,
                None => {
                    let msg = "Name arena overflow.".to_string();
                    self.truncated_reason = Some(msg.clone());
                    return Err(msg);
                }
            };
            let next_count = self.entries.len() + 1;
            let estimated_bytes = new_arena_len
                .saturating_mul(2)
                .saturating_add(next_count.saturating_mul(std::mem::size_of::<EntryRecord>() + 8));
            if estimated_bytes > limits.max_bytes {
                let msg = format!(
                    "Listing memory limit reached ({} MiB). Showing partial results.",
                    limits.max_bytes / (1024 * 1024)
                );
                self.truncated_reason = Some(msg.clone());
                return Err(msg);
            }
            let Ok(new_offset) = u32::try_from(self.name_arena.len()) else {
                let msg = "Name arena u32 capacity reached.".to_string();
                self.truncated_reason = Some(msg.clone());
                return Err(msg);
            };
            self.name_arena
                .extend_from_slice(&batch.name_arena[src_start..src_end]);
            let mut adjusted = *rec;
            adjusted.name_offset = new_offset;
            self.entries.push(adjusted);
            if let Some(ref mut table) = self.rel_dirs {
                table.push_entry_dir(0);
            }
            if let Some(ref batch_meta) = batch.recycle_meta
                && let Some(item_meta) = batch_meta.get(i)
            {
                self.recycle_meta
                    .get_or_insert_with(Vec::new)
                    .push(item_meta.clone());
            }
        }
        Ok(())
    }
}

/// Compute extension offset (pointing at the `.`) for a file basename.
/// Lone dotfiles like `.gitignore` have no extension (`u16::MAX`).
pub fn compute_ext_offset(name: &[u16], is_dir: bool) -> u16 {
    if is_dir {
        return u16::MAX;
    }
    let dot = b'.' as u16;
    if let Some(pos) = name.iter().rposition(|&c| c == dot)
        && pos > 0
        && pos + 1 < name.len()
        && let Ok(off) = u16::try_from(pos)
    {
        return off;
    }
    u16::MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    fn u16s(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn storage_cap_truncates_cleanly() {
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\Test")));
        let mut batch = RawBatch {
            name_arena: Vec::new(),
            entries: Vec::new(),
            recycle_meta: None,
        };
        for i in 0..10 {
            let name = u16s(&format!("file_{i}.txt"));
            let off = batch.name_arena.len() as u32;
            batch.name_arena.extend_from_slice(&name);
            batch.entries.push(EntryRecord {
                name_offset: off,
                name_len: name.len() as u16,
                ext_offset: compute_ext_offset(&name, false),
                attrs: 0x80,
                reparse_tag: 0,
                size: 100,
                modified_ft: 1,
            });
        }
        let limits = StorageLimits {
            max_entries: 5,
            max_bytes: DEFAULT_MAX_STORAGE_BYTES,
        };
        let res = snap.append_batch(&batch, limits);
        assert!(res.is_err());
        assert_eq!(snap.len(), 5);
        assert!(snap.truncated_reason.is_some());
    }

    #[test]
    fn rel_dir_table_interning_paths_and_unique_entry_keys() {
        let mut snap = DirSnapshot::new_recursive(Arc::new(WidePath::from_str_lossless(r"D:\")));
        assert!(snap.is_recursive_search());

        // Root item
        assert!(snap.push_search_entry(&[], &u16s("index.png"), 0x20, 0, 100, 10));
        // Duplicate basename in Sub\Deep
        assert!(snap.push_search_entry(&u16s(r"Sub\Deep"), &u16s("index.png"), 0x20, 0, 200, 20));
        // Second item in same Sub\Deep (must share interned dir_id)
        assert!(snap.push_search_entry(&u16s(r"\Sub\Deep\"), &u16s("other.png"), 0x20, 0, 300, 30));
        // Duplicate basename in another folder
        assert!(snap.push_search_entry(&u16s("Archive"), &u16s("index.png"), 0x20, 0, 400, 40));

        let table = snap.rel_dirs.as_ref().unwrap();
        // 0 = "", 1 = "Sub\Deep", 2 = "Archive"
        assert_eq!(table.unique_dir_count(), 3);

        // Paths for drive root
        assert_eq!(snap.entry_rel_dir(0), &[] as &[u16]);
        assert_eq!(snap.entry_parent_dir(0).to_string_lossy(), r"D:\");
        assert_eq!(snap.entry_full_path(0).to_string_lossy(), r"D:\index.png");

        assert_eq!(String::from_utf16_lossy(snap.entry_rel_dir(1)), r"Sub\Deep");
        assert_eq!(snap.entry_parent_dir(1).to_string_lossy(), r"D:\Sub\Deep");
        assert_eq!(
            snap.entry_full_path(1).to_string_lossy(),
            r"D:\Sub\Deep\index.png"
        );

        assert_eq!(snap.entry_parent_dir(2).to_string_lossy(), r"D:\Sub\Deep");
        assert_eq!(
            snap.entry_full_path(2).to_string_lossy(),
            r"D:\Sub\Deep\other.png"
        );

        // Duplicate basenames produce distinct EntryKeys and resolve via find_by_key
        let k0 = snap.entry_key(0);
        let k1 = snap.entry_key(1);
        let k3 = snap.entry_key(3);
        assert_ne!(k0, k1);
        assert_ne!(k1, k3);
        assert_ne!(k0, k3);
        assert_eq!(snap.find_by_key(&k0), Some(0));
        assert_eq!(snap.find_by_key(&k1), Some(1));
        assert_eq!(snap.find_by_key(&k3), Some(3));

        // Non-drive-root parent joining
        let mut sub_snap =
            DirSnapshot::new_recursive(Arc::new(WidePath::from_str_lossless(r"C:\Users\Alex")));
        assert!(sub_snap.push_search_entry(&u16s(r"Docs\2026"), &u16s("notes.md"), 0x20, 0, 50, 1));
        assert_eq!(
            sub_snap.entry_parent_dir(0).to_string_lossy(),
            r"C:\Users\Alex\Docs\2026"
        );
        assert_eq!(
            sub_snap.entry_full_path(0).to_string_lossy(),
            r"C:\Users\Alex\Docs\2026\notes.md"
        );

        // try_push_search_entry enforces StorageLimits cleanly
        let mut capped = DirSnapshot::new_recursive(Arc::new(WidePath::from_str_lossless(r"D:\")));
        assert!(capped.is_empty());
        let lim = StorageLimits {
            max_entries: 2,
            max_bytes: DEFAULT_MAX_STORAGE_BYTES,
        };
        assert!(
            capped
                .try_push_search_entry(&[], &u16s("a.txt"), 0x20, 0, 1, 1, lim)
                .is_ok()
        );
        assert!(
            capped
                .try_push_search_entry(&u16s("sub"), &u16s("b.txt"), 0x20, 0, 1, 1, lim)
                .is_ok()
        );
        assert!(
            capped
                .try_push_search_entry(&u16s("sub"), &u16s("c.txt"), 0x20, 0, 1, 1, lim)
                .is_err()
        );
        assert_eq!(capped.len(), 2);
        assert!(capped.truncated_reason.is_some());
    }

    #[test]
    fn recycle_bin_snapshot_keys_duplicate_names_uniquely_and_exposes_original_dir() {
        let mut snap = DirSnapshot::new_recycle_bin();
        assert!(snap.is_recycle_bin());

        let mut batch = RawBatch {
            name_arena: Vec::new(),
            entries: Vec::new(),
            recycle_meta: Some(Vec::new()),
        };
        let specs = [
            (
                "notes.txt",
                r"C:\$Recycle.Bin\S-1-5-21\R1.txt",
                r"C:\Docs\Work",
            ),
            (
                "notes.txt",
                r"C:\$Recycle.Bin\S-1-5-21\R2.txt",
                r"C:\Docs\Personal",
            ),
        ];
        for (name, rpath, orig_dir) in specs {
            let n_u16 = u16s(name);
            let off = batch.name_arena.len() as u32;
            batch.name_arena.extend_from_slice(&n_u16);
            batch.entries.push(EntryRecord {
                name_offset: off,
                name_len: n_u16.len() as u16,
                ext_offset: compute_ext_offset(&n_u16, false),
                attrs: 0x20,
                reparse_tag: 0,
                size: 42,
                modified_ft: 1234,
            });
            batch.recycle_meta.as_mut().unwrap().push(RecycleItemMeta {
                recycle_path: WidePath::from_str_lossless(rpath),
                original_dir: WidePath::from_str_lossless(orig_dir),
            });
        }
        snap.append_batch(&batch, StorageLimits::default())
            .expect("append recycle batch");

        let k0 = snap.entry_key(0);
        let k1 = snap.entry_key(1);
        assert_ne!(k0, k1);
        assert_eq!(snap.find_by_key(&k0), Some(0));
        assert_eq!(snap.find_by_key(&k1), Some(1));
        assert_eq!(
            String::from_utf16_lossy(snap.entry_rel_dir(0)),
            r"C:\Docs\Work"
        );
        assert_eq!(
            snap.entry_full_path(1).to_string_lossy(),
            r"C:\$Recycle.Bin\S-1-5-21\R2.txt"
        );
    }
}
