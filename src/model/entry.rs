use crate::model::location::WidePath;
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

/// Raw batch emitted by the enumeration worker before committing into `DirSnapshot`.
#[derive(Clone, Debug)]
pub struct RawBatch {
    pub name_arena: Vec<u16>,
    pub entries: Vec<EntryRecord>,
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

#[derive(Clone, Debug)]
pub struct DirSnapshot {
    pub parent: Arc<WidePath>,
    pub name_arena: Vec<u16>,
    pub entries: Vec<EntryRecord>,
    pub is_complete: bool,
    pub truncated_reason: Option<String>,
}

impl DirSnapshot {
    pub fn new(parent: Arc<WidePath>) -> Self {
        Self {
            parent,
            name_arena: Vec::new(),
            entries: Vec::new(),
            is_complete: false,
            truncated_reason: None,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn memory_bytes(&self) -> usize {
        let arena_bytes = self.name_arena.capacity().saturating_mul(2);
        let rec_bytes = self
            .entries
            .capacity()
            .saturating_mul(std::mem::size_of::<EntryRecord>());
        let parent_bytes = self.parent.as_slice().len().saturating_mul(2);
        arena_bytes
            .saturating_add(rec_bytes)
            .saturating_add(parent_bytes)
    }

    pub fn name_slice(&self, idx: usize) -> &[u16] {
        let r = &self.entries[idx];
        let start = r.name_offset as usize;
        let end = start + r.name_len as usize;
        &self.name_arena[start..end]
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
        EntryKey::from_slice(self.name_slice(idx))
    }

    pub fn find_by_key(&self, key: &EntryKey) -> Option<usize> {
        let target = key.as_slice();
        (0..self.entries.len()).find(|&i| self.name_slice(i) == target)
    }

    /// Append a raw batch while checking integer overflow and storage caps.
    /// Returns `Err(reason)` if the protection cap was hit (some or zero entries appended).
    pub fn append_batch(&mut self, batch: &RawBatch, limits: StorageLimits) -> Result<(), String> {
        for rec in &batch.entries {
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

    #[test]
    fn storage_cap_truncates_cleanly() {
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\Test")));
        let mut batch = RawBatch {
            name_arena: Vec::new(),
            entries: Vec::new(),
        };
        for i in 0..10 {
            let name: Vec<u16> = format!("file_{i}.txt").encode_utf16().collect();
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
}
