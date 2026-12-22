use crate::model::entry::{DirSnapshot, EntryKey};
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Globalization::{
    GetUserDefaultLocaleName, LCMAP_SORTKEY, LCMapStringEx, NORM_IGNORECASE,
    NORM_LINGUISTIC_CASING, SORT_DIGITSASNUMBERS,
};
use windows::core::PCWSTR;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortColumn {
    #[default]
    Name,
    DateModified,
    Type,
    Size,
    Folder,
    DateCreated,
    DateAccessed,
    Attributes,
    Extension,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortDirection {
    #[default]
    Ascending,
    Descending,
}

impl SortDirection {
    pub fn flipped(self) -> Self {
        match self {
            Self::Ascending => Self::Descending,
            Self::Descending => Self::Ascending,
        }
    }
}

/// Default initial sort direction when switching to a column (Explorer parity:
/// Date Modified and Size start Descending so newest/largest appear first).
pub fn default_direction_for_column(col: SortColumn) -> SortDirection {
    match col {
        SortColumn::DateModified
        | SortColumn::DateCreated
        | SortColumn::DateAccessed
        | SortColumn::Size => SortDirection::Descending,
        SortColumn::Name
        | SortColumn::Type
        | SortColumn::Folder
        | SortColumn::Attributes
        | SortColumn::Extension => SortDirection::Ascending,
    }
}

/// Optional external sort context (computed on-demand folder sizes and cached shell type names).
#[derive(Clone, Copy, Default)]
pub struct SortContext<'a> {
    pub folder_sizes: Option<&'a HashMap<EntryKey, u64>>,
    pub type_names: Option<&'a HashMap<String, String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct SortSpec {
    pub column: SortColumn,
    pub direction: SortDirection,
}

impl SortSpec {
    /// Names used as a tiebreaker always ascend; only the Name column itself can descend.
    fn names_descending(self) -> bool {
        self.column == SortColumn::Name && self.direction == SortDirection::Descending
    }
}

pub fn sort_indices(snap: &DirSnapshot, indices: &mut [u32], spec: SortSpec) {
    sort_indices_with_context(snap, indices, spec, SortContext::default());
}

pub fn sort_indices_with_context(
    snap: &DirSnapshot,
    indices: &mut [u32],
    spec: SortSpec,
    ctx: SortContext<'_>,
) {
    sort_indices_cancellable(snap, indices, spec, ctx, &AtomicBool::new(false));
}

/// Same order as [`sort_indices_with_context`]. Returns `false` when `cancel` was seen, in which
/// case the contents of `indices` are unspecified and must be discarded.
pub fn sort_indices_cancellable(
    snap: &DirSnapshot,
    indices: &mut [u32],
    spec: SortSpec,
    ctx: SortContext<'_>,
    cancel: &AtomicBool,
) -> bool {
    let mut keys = SortKeys::for_user();
    let text_ranks = match spec.column {
        SortColumn::Type | SortColumn::Folder | SortColumn::Extension => {
            match rank_text_column(snap, indices, spec.column, ctx, &mut keys, cancel) {
                Some(ranks) => ranks,
                None => return false,
            }
        }
        _ => Vec::new(),
    };

    // Precompute folder sizes once in O(N) when sorting recursive snapshots by Size.
    let precomputed_folder_sizes: Option<Vec<Option<u64>>> = if spec.column == SortColumn::Size
        && (snap.rel_dirs.is_some() || snap.recycle_meta.is_some())
        && let Some(sizes) = ctx.folder_sizes
    {
        let mut table = vec![None; snap.entries.len()];
        for &raw_idx in indices.iter() {
            let idx = raw_idx as usize;
            if snap.entries[idx].is_dir() {
                table[idx] = sizes.get(&snap.entry_key(idx)).copied();
            }
        }
        Some(table)
    } else {
        None
    };

    let primary = |ia: u32, ib: u32| {
        let a_idx = ia as usize;
        let b_idx = ib as usize;
        if let Some(ref ftable) = precomputed_folder_sizes {
            return compare_primary_with_folder_sizes(snap, a_idx, b_idx, spec, ftable);
        }
        compare_primary(snap, a_idx, b_idx, spec, ctx, &text_ranks)
    };
    let names_descending = spec.names_descending();

    // Order by the column alone first, then order each run of ties by name, so that sort keys are
    // only built for names that really decide the order.
    if !sort_cancellable(indices, cancel, |&a, &b| primary(a, b)) {
        return false;
    }
    let mut rest = indices;
    while let Some(&first) = rest.first() {
        if cancel.load(AtomicOrdering::Acquire) {
            return false;
        }
        let run = rest
            .iter()
            .take_while(|&&i| primary(first, i) != Ordering::Less)
            .count();
        let (ties, tail) = rest.split_at_mut(run);
        if !sort_by_name(snap, ties, names_descending, &mut keys, cancel) {
            return false;
        }
        rest = tail;
    }
    true
}

/// Elements sorted or merged between two checks of the cancel flag.
const CANCEL_STRIDE: usize = 4096;
/// Beyond this much key data, a key is built again for each comparison that needs it.
const MAX_KEY_ARENA_BYTES: usize = 256 * 1024 * 1024;
/// Enough for the key of any NTFS name. The buffer grows for longer text.
const KEY_BUFFER_BYTES: usize = 4096;

/// Builds the sort keys that order file, folder and type names: digits by value, case ignored,
/// letters as the locale orders them. These are the rules of `StrCmpLogicalW`, but that function
/// must not be used for sorting: it has cycles ("11" < "²" < "2." < "11"), and Rust's sorts
/// may panic on those. A key depends on its own text alone and keys compare as plain bytes, so
/// their order cannot have a cycle, whatever the text or the locale is.
pub struct SortKeys {
    /// Null-terminated, and read only once, so that one sort never mixes the keys of two locales.
    locale: Vec<u16>,
    /// `LCMapStringEx` writes each key here as bytes. It counts the length of this in bytes too, so
    /// only the first half is ever used.
    buf: Vec<u16>,
}

impl SortKeys {
    pub fn for_user() -> Self {
        let mut name = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
        let len = unsafe { GetUserDefaultLocaleName(&mut name) }.max(0) as usize;
        // Without a name this is the invariant locale, which orders text as well.
        Self::for_locale(&name[..len.saturating_sub(1)])
    }

    fn for_locale(name: &[u16]) -> Self {
        let mut locale = name.to_vec();
        locale.push(0);
        Self {
            locale,
            buf: vec![0; KEY_BUFFER_BYTES],
        }
    }

    /// The key of `text`: empty, which sorts first, for empty text or if Windows cannot map it.
    /// Different texts can have equal keys, so callers need a tie-break.
    pub fn key(&mut self, text: &[u16]) -> &[u8] {
        if text.is_empty() {
            return &[];
        }
        let mut len = self.map(text, true);
        if len == 0 {
            let needed = self.map(text, false);
            if needed > self.buf.len() {
                self.buf.resize(needed, 0);
                len = self.map(text, true);
            }
        }
        // SAFETY: `len` is at most `buf.len()`, so these bytes are inside the buffer.
        unsafe { std::slice::from_raw_parts(self.buf.as_ptr().cast::<u8>(), len) }
    }

    /// Writes the key of `text` to the buffer and returns its length, or 0 on failure. Without
    /// `write` it only returns the length.
    fn map(&mut self, text: &[u16], write: bool) -> usize {
        let flags =
            LCMAP_SORTKEY | (NORM_IGNORECASE | NORM_LINGUISTIC_CASING | SORT_DIGITSASNUMBERS).0;
        let len = unsafe {
            LCMapStringEx(
                PCWSTR(self.locale.as_ptr()),
                flags,
                text,
                write.then_some(&mut self.buf[..]),
                None,
                None,
                LPARAM(0),
            )
        };
        len.max(0) as usize
    }
}

/// The rank of each listed entry by its text in `column`, indexed by entry. Texts that differ only
/// in ways the keys ignore, such as ".TXT" and ".txt", share a rank. `None` means cancelled.
fn rank_text_column(
    snap: &DirSnapshot,
    indices: &[u32],
    column: SortColumn,
    ctx: SortContext<'_>,
    keys: &mut SortKeys,
    cancel: &AtomicBool,
) -> Option<Vec<u32>> {
    let text = |idx: usize| match column {
        SortColumn::Folder => snap.entry_rel_dir(idx),
        _ => snap.ext_slice(idx),
    };
    let type_names = ctx.type_names.filter(|_| column == SortColumn::Type);

    let mut ids: HashMap<&[u16], u32> = HashMap::new();
    let mut text_keys: Vec<(Vec<u8>, Vec<u8>)> = Vec::new();
    // Holds text ids first, then the ranks of those texts.
    let mut ranks = vec![0u32; snap.entries.len()];
    for (step, &idx) in indices.iter().enumerate() {
        if step % 1024 == 0 && cancel.load(AtomicOrdering::Acquire) {
            return None;
        }
        let text = text(idx as usize);
        ranks[idx as usize] = *ids.entry(text).or_insert_with(|| {
            let label: Vec<u16> = type_names
                .map(|map| resolve_type_label(text, map).encode_utf16().collect())
                .unwrap_or_default();
            text_keys.push((keys.key(&label).to_vec(), keys.key(text).to_vec()));
            text_keys.len() as u32 - 1
        });
    }

    let mut order: Vec<u32> = (0..text_keys.len() as u32).collect();
    let key = |id: u32| &text_keys[id as usize];
    if !sort_cancellable(&mut order, cancel, |&a, &b| key(a).cmp(key(b))) {
        return None;
    }
    let mut rank_of_id = vec![0u32; order.len()];
    for pair in order.windows(2) {
        let step = u32::from(key(pair[0]) != key(pair[1]));
        rank_of_id[pair[1] as usize] = rank_of_id[pair[0] as usize] + step;
    }
    for &idx in indices {
        let slot = &mut ranks[idx as usize];
        *slot = rank_of_id[*slot as usize];
    }
    Some(ranks)
}

/// One name to sort.
#[derive(Clone, Copy)]
struct NameRec {
    /// First key bytes, big-endian and zero-padded, so most comparisons never touch the arena.
    prefix: u64,
    key_start: u32,
    /// 0 when the arena had no room for the key.
    key_len: u32,
    idx: u32,
}

/// Sorts entries by name alone: by sort key, reversed when `descending`, then by ascending UTF-16
/// code units, then by where the entry is. No two entries are equal in all of these, so the result
/// does not depend on the order they arrive in. Returns `false` when cancelled.
fn sort_by_name(
    snap: &DirSnapshot,
    indices: &mut [u32],
    descending: bool,
    keys: &mut SortKeys,
    cancel: &AtomicBool,
) -> bool {
    if indices.len() < 2 {
        return true;
    }
    let Some((mut recs, arena)) = build_name_keys(snap, indices, MAX_KEY_ARENA_BYTES, keys, cancel)
    else {
        return false;
    };
    let keys = RefCell::new(keys);
    let sorted = sort_cancellable(&mut recs, cancel, |a, b| {
        compare_name_recs(snap, &arena, &keys, a, b, descending)
    });
    if sorted {
        for (slot, rec) in indices.iter_mut().zip(&recs) {
            *slot = rec.idx;
        }
    }
    sorted
}

#[inline]
fn compare_name_recs(
    snap: &DirSnapshot,
    arena: &[u8],
    keys: &RefCell<&mut SortKeys>,
    a: &NameRec,
    b: &NameRec,
    descending: bool,
) -> Ordering {
    let (a_idx, b_idx) = (a.idx as usize, b.idx as usize);
    let (name_a, name_b) = (snap.name_slice(a_idx), snap.name_slice(b_idx));
    let by_key = a.prefix.cmp(&b.prefix).then_with(|| {
        let stored = |r: &NameRec| &arena[r.key_start as usize..][..r.key_len as usize];
        if a.key_len > 0 && b.key_len > 0 {
            return stored(a).cmp(stored(b));
        }
        let mut keys = keys.borrow_mut();
        let key_a = keys.key(name_a).to_vec();
        key_a.as_slice().cmp(keys.key(name_b))
    });
    let directed = if descending { by_key.reverse() } else { by_key };
    directed
        .then_with(|| name_a.cmp(name_b))
        .then_with(|| compare_places(snap, a_idx, b_idx))
}

/// Orders entries of the same name in search results and in the Recycle Bin.
#[cold]
fn compare_places(snap: &DirSnapshot, a_idx: usize, b_idx: usize) -> Ordering {
    let by_folder = snap.entry_rel_dir(a_idx).cmp(snap.entry_rel_dir(b_idx));
    by_folder.then_with(|| {
        let (a, b) = (snap.entry_key(a_idx), snap.entry_key(b_idx));
        a.as_slice().cmp(b.as_slice())
    })
}

/// Builds the sort key of every name into one arena. Names that come after `max_arena` or available
/// memory runs out only get their prefix. `None` means cancelled.
fn build_name_keys(
    snap: &DirSnapshot,
    indices: &[u32],
    max_arena: usize,
    keys: &mut SortKeys,
    cancel: &AtomicBool,
) -> Option<(Vec<NameRec>, Vec<u8>)> {
    let mut recs = Vec::with_capacity(indices.len());
    let mut arena: Vec<u8> = Vec::new();
    // Typical keys need two bytes per code unit and a few more. A failure here is not final: the
    // arena then grows as needed, until that fails too.
    let expected: usize = indices
        .iter()
        .map(|&i| snap.entries[i as usize].name_len as usize * 2 + 8)
        .sum();
    let _ = arena.try_reserve_exact(expected.min(max_arena));
    let mut arena_full = false;
    for (step, &idx) in indices.iter().enumerate() {
        if step % 1024 == 0 && cancel.load(AtomicOrdering::Acquire) {
            return None;
        }
        let key = keys.key(snap.name_slice(idx as usize));
        let mut head = [0u8; 8];
        for (slot, &byte) in head.iter_mut().zip(key) {
            *slot = byte;
        }
        arena_full |= arena.len() + key.len() > max_arena || arena.try_reserve(key.len()).is_err();
        let key_start = arena.len() as u32;
        if !arena_full {
            arena.extend_from_slice(key);
        }
        recs.push(NameRec {
            prefix: u64::from_be_bytes(head),
            key_start,
            key_len: arena.len() as u32 - key_start,
            idx,
        });
    }
    Some((recs, arena))
}

/// Sorts in chunks and merges them, because `slice::sort_unstable_by` cannot be interrupted.
/// Returns `false` when cancelled, leaving `items` with unspecified contents.
fn sort_cancellable<T: Copy>(
    items: &mut [T],
    cancel: &AtomicBool,
    cmp: impl Fn(&T, &T) -> Ordering,
) -> bool {
    let cancelled = || cancel.load(AtomicOrdering::Acquire);
    for chunk in items.chunks_mut(CANCEL_STRIDE) {
        if cancelled() {
            return false;
        }
        chunk.sort_unstable_by(&cmp);
    }
    if items.len() <= CANCEL_STRIDE {
        return !cancelled();
    }

    let mut spare = items.to_vec();
    let (mut src, mut dst) = (&mut *items, &mut spare[..]);
    let mut result_in_spare = false;
    let mut width = CANCEL_STRIDE;
    while width < src.len() {
        for (from, to) in src.chunks(width * 2).zip(dst.chunks_mut(width * 2)) {
            let (left, right) = from.split_at(width.min(from.len()));
            let (mut l, mut r) = (0usize, 0usize);
            for out in to.chunks_mut(CANCEL_STRIDE) {
                if cancelled() {
                    return false;
                }
                for slot in out {
                    let take_right = l == left.len()
                        || (r < right.len() && cmp(&right[r], &left[l]) == Ordering::Less);
                    if take_right {
                        *slot = right[r];
                        r += 1;
                    } else {
                        *slot = left[l];
                        l += 1;
                    }
                }
            }
        }
        std::mem::swap(&mut src, &mut dst);
        result_in_spare = !result_in_spare;
        width *= 2;
    }
    if result_in_spare {
        dst.copy_from_slice(src);
    }
    true
}

fn directed(primary: Ordering, direction: SortDirection) -> Ordering {
    match direction {
        SortDirection::Ascending => primary,
        SortDirection::Descending => primary.reverse(),
    }
}

fn compare_primary_with_folder_sizes(
    snap: &DirSnapshot,
    a_idx: usize,
    b_idx: usize,
    spec: SortSpec,
    ftable: &[Option<u64>],
) -> Ordering {
    let a = &snap.entries[a_idx];
    let b = &snap.entries[b_idx];
    match (a.is_dir(), b.is_dir()) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }
    let primary = if a.is_dir() && b.is_dir() {
        match (ftable[a_idx], ftable[b_idx]) {
            (Some(va), Some(vb)) => va.cmp(&vb),
            (Some(_), None) => return Ordering::Less,
            (None, Some(_)) => return Ordering::Greater,
            (None, None) => Ordering::Equal,
        }
    } else {
        a.size.cmp(&b.size)
    };
    directed(primary, spec.direction)
}

#[inline]
fn format_file_attributes_stack(attrs: u32) -> ([u8; 8], usize) {
    let mut buf = [0u8; 8];
    let mut n = 0usize;
    if (attrs & 0x0001) != 0 {
        buf[n] = b'R';
        n += 1;
    }
    if (attrs & 0x0002) != 0 {
        buf[n] = b'H';
        n += 1;
    }
    if (attrs & 0x0004) != 0 {
        buf[n] = b'S';
        n += 1;
    }
    if (attrs & 0x0020) != 0 {
        buf[n] = b'A';
        n += 1;
    }
    if (attrs & 0x0800) != 0 {
        buf[n] = b'C';
        n += 1;
    }
    if (attrs & 0x4000) != 0 {
        buf[n] = b'E';
        n += 1;
    }
    if (attrs & 0x1000) != 0 {
        buf[n] = b'O';
        n += 1;
    }
    (buf, n)
}

/// Folders first, then the sort column in its direction. Names are left to the caller, including
/// for the Name column. `text_ranks` comes from [`rank_text_column`] for the columns that need it.
fn compare_primary(
    snap: &DirSnapshot,
    a_idx: usize,
    b_idx: usize,
    spec: SortSpec,
    ctx: SortContext<'_>,
    text_ranks: &[u32],
) -> Ordering {
    let a = &snap.entries[a_idx];
    let b = &snap.entries[b_idx];

    // SPEC §3: Folders first in either direction.
    match (a.is_dir(), b.is_dir()) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }

    let primary = match spec.column {
        SortColumn::Name => Ordering::Equal,
        SortColumn::DateModified => match (a.modified_ft, b.modified_ft) {
            (0, 0) => Ordering::Equal,
            (0, _) => return Ordering::Greater, // missing metadata always last
            (_, 0) => return Ordering::Less,
            (ta, tb) => ta.cmp(&tb),
        },
        SortColumn::Size => {
            if a.is_dir() && b.is_dir() {
                if let Some(sizes) = ctx.folder_sizes {
                    let sa = if snap.rel_dirs.is_none() && snap.recycle_meta.is_none() {
                        sizes.get(snap.name_slice(a_idx)).copied()
                    } else {
                        sizes.get(&snap.entry_key(a_idx)).copied()
                    };
                    let sb = if snap.rel_dirs.is_none() && snap.recycle_meta.is_none() {
                        sizes.get(snap.name_slice(b_idx)).copied()
                    } else {
                        sizes.get(&snap.entry_key(b_idx)).copied()
                    };
                    match (sa, sb) {
                        (Some(va), Some(vb)) => va.cmp(&vb),
                        (Some(_), None) => return Ordering::Less, // computed sizes before uncomputed
                        (None, Some(_)) => return Ordering::Greater,
                        (None, None) => Ordering::Equal,
                    }
                } else {
                    Ordering::Equal
                }
            } else {
                a.size.cmp(&b.size)
            }
        }
        SortColumn::Type | SortColumn::Folder | SortColumn::Extension => {
            text_ranks[a_idx].cmp(&text_ranks[b_idx])
        }
        SortColumn::DateCreated => {
            match (snap.entry_created_ft(a_idx), snap.entry_created_ft(b_idx)) {
                (0, 0) => Ordering::Equal,
                (0, _) => return Ordering::Greater,
                (_, 0) => return Ordering::Less,
                (ta, tb) => ta.cmp(&tb),
            }
        }
        SortColumn::DateAccessed => {
            match (snap.entry_accessed_ft(a_idx), snap.entry_accessed_ft(b_idx)) {
                (0, 0) => Ordering::Equal,
                (0, _) => return Ordering::Greater,
                (_, 0) => return Ordering::Less,
                (ta, tb) => ta.cmp(&tb),
            }
        }
        SortColumn::Attributes => {
            let (ba, la) = format_file_attributes_stack(a.attrs);
            let (bb, lb) = format_file_attributes_stack(b.attrs);
            ba[..la].cmp(&bb[..lb])
        }
    };

    directed(primary, spec.direction)
}

fn resolve_type_label(ext_u16: &[u16], map: &HashMap<String, String>) -> String {
    let ext_lower = String::from_utf16_lossy(ext_u16).to_ascii_lowercase();
    if let Some(t) = map.get(&ext_lower)
        && !t.is_empty()
    {
        return t.clone();
    }
    if ext_lower.is_empty() {
        "File".to_string()
    } else {
        format!(
            "{} File",
            ext_lower.trim_start_matches('.').to_ascii_uppercase()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::{EntryRecord, FILE_ATTR_DIRECTORY, compute_ext_offset};
    use crate::model::location::WidePath;
    use std::sync::Arc;
    use windows::Win32::UI::Shell::StrCmpLogicalW;

    /// What the sorts must agree with: one pair at a time, with new keys for each.
    fn natural_cmp_u16(a: &[u16], b: &[u16]) -> Ordering {
        if a == b {
            return Ordering::Equal;
        }
        thread_local!(static KEYS: RefCell<SortKeys> = RefCell::new(SortKeys::for_user()));
        KEYS.with_borrow_mut(|keys| {
            let key_a = keys.key(a).to_vec();
            key_a.as_slice().cmp(keys.key(b))
        })
    }

    fn compare_names(snap: &DirSnapshot, a_idx: usize, b_idx: usize, descending: bool) -> Ordering {
        let (name_a, name_b) = (snap.name_slice(a_idx), snap.name_slice(b_idx));
        let natural = natural_cmp_u16(name_a, name_b);
        let natural = if descending {
            natural.reverse()
        } else {
            natural
        };
        natural.then_with(|| name_a.cmp(name_b))
    }

    fn compare_entries_with_context(
        snap: &DirSnapshot,
        a_idx: usize,
        b_idx: usize,
        spec: SortSpec,
        ctx: SortContext<'_>,
    ) -> Ordering {
        let (ext_a, ext_b) = (snap.ext_slice(a_idx), snap.ext_slice(b_idx));
        let by_text = match spec.column {
            SortColumn::Folder => {
                natural_cmp_u16(snap.entry_rel_dir(a_idx), snap.entry_rel_dir(b_idx))
            }
            SortColumn::Type | SortColumn::Extension => {
                let label = |ext| match ctx.type_names {
                    Some(map) if spec.column == SortColumn::Type => {
                        resolve_type_label(ext, map).encode_utf16().collect()
                    }
                    _ => Vec::new(),
                };
                natural_cmp_u16(&label(ext_a), &label(ext_b))
                    .then_with(|| natural_cmp_u16(ext_a, ext_b))
            }
            _ => compare_primary(snap, a_idx, b_idx, spec, ctx, &[]),
        };
        let is_dir = |idx: usize| snap.entries[idx].is_dir();
        let primary = match spec.column {
            SortColumn::Folder | SortColumn::Type | SortColumn::Extension => is_dir(b_idx)
                .cmp(&is_dir(a_idx))
                .then(directed(by_text, spec.direction)),
            _ => by_text,
        };
        primary.then_with(|| compare_names(snap, a_idx, b_idx, spec.names_descending()))
    }

    #[test]
    fn natural_order_and_folders_first() {
        assert_eq!(
            natural_cmp_u16(
                &"file2.txt".encode_utf16().collect::<Vec<_>>(),
                &"file10.txt".encode_utf16().collect::<Vec<_>>()
            ),
            Ordering::Less
        );

        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\T")));
        for (name, attrs, ft) in [
            ("file10.txt", 0x80, 10),
            ("file2.txt", 0x80, 20),
            ("z_dir", FILE_ATTR_DIRECTORY, 0),
            ("a_dir", FILE_ATTR_DIRECTORY, 30),
        ] {
            let u: Vec<u16> = name.encode_utf16().collect();
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend_from_slice(&u);
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: u.len() as u16,
                ext_offset: compute_ext_offset(&u, (attrs & FILE_ATTR_DIRECTORY) != 0),
                attrs,
                reparse_tag: 0,
                size: 0,
                modified_ft: ft,
            });
        }

        let mut idx: Vec<u32> = (0..4).collect();
        sort_indices(
            &snap,
            &mut idx,
            SortSpec {
                column: SortColumn::Name,
                direction: SortDirection::Descending,
            },
        );
        // Folders still first even in descending!
        let names: Vec<String> = idx
            .iter()
            .map(|&i| String::from_utf16_lossy(snap.name_slice(i as usize)))
            .collect();
        assert_eq!(names, vec!["z_dir", "a_dir", "file10.txt", "file2.txt"]);

        // Missing date (0) always last even in descending
        sort_indices(
            &snap,
            &mut idx,
            SortSpec {
                column: SortColumn::DateModified,
                direction: SortDirection::Descending,
            },
        );
        let names_dt: Vec<String> = idx
            .iter()
            .map(|&i| String::from_utf16_lossy(snap.name_slice(i as usize)))
            .collect();
        assert_eq!(names_dt, vec!["a_dir", "z_dir", "file2.txt", "file10.txt"]);
    }

    #[test]
    fn sort_by_folder_groups_folders_first_and_orders_rel_dirs_naturally() {
        let mut snap = DirSnapshot::new_recursive(Arc::new(WidePath::from_str_lossless(r"D:\")));
        let u16s = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        assert!(snap.push_search_entry(&u16s("dir10"), &u16s("a.png"), 0x20, 0, 10, 1));
        assert!(snap.push_search_entry(&u16s("dir2"), &u16s("z.png"), 0x20, 0, 10, 1));
        assert!(snap.push_search_entry(&u16s("dir2"), &u16s("b.png"), 0x20, 0, 10, 1));
        assert!(snap.push_search_entry(&[], &u16s("root.png"), 0x20, 0, 10, 1));
        assert!(snap.push_search_entry(&u16s("dir9"), &u16s("sub"), FILE_ATTR_DIRECTORY, 0, 0, 1));

        let mut idx: Vec<u32> = (0..5).collect();
        sort_indices(
            &snap,
            &mut idx,
            SortSpec {
                column: SortColumn::Folder,
                direction: SortDirection::Ascending,
            },
        );
        let keys: Vec<String> = idx
            .iter()
            .map(|&i| String::from_utf16_lossy(snap.entry_key(i as usize).as_slice()))
            .collect();
        assert_eq!(
            keys,
            vec![
                r"dir9\sub",
                "root.png",
                r"dir2\b.png",
                r"dir2\z.png",
                r"dir10\a.png",
            ]
        );

        sort_indices(
            &snap,
            &mut idx,
            SortSpec {
                column: SortColumn::Folder,
                direction: SortDirection::Descending,
            },
        );
        let keys_desc: Vec<String> = idx
            .iter()
            .map(|&i| String::from_utf16_lossy(snap.entry_key(i as usize).as_slice()))
            .collect();
        assert_eq!(
            keys_desc,
            vec![
                r"dir9\sub",
                r"dir10\a.png",
                r"dir2\b.png",
                r"dir2\z.png",
                "root.png",
            ]
        );
    }

    #[test]
    fn default_directions_and_contextual_folder_size_and_type_sort() {
        assert_eq!(
            default_direction_for_column(SortColumn::DateModified),
            SortDirection::Descending
        );
        assert_eq!(
            default_direction_for_column(SortColumn::Size),
            SortDirection::Descending
        );
        assert_eq!(
            default_direction_for_column(SortColumn::Name),
            SortDirection::Ascending
        );
        assert_eq!(
            default_direction_for_column(SortColumn::Type),
            SortDirection::Ascending
        );

        // Non-ASCII accented letter sorts before 'z'
        assert_eq!(
            natural_cmp_u16(
                &"éclair.txt".encode_utf16().collect::<Vec<_>>(),
                &"zebra.txt".encode_utf16().collect::<Vec<_>>()
            ),
            Ordering::Less
        );

        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\T")));
        for (name, attrs, size) in [
            ("small_dir", FILE_ATTR_DIRECTORY, 0),
            ("big_dir", FILE_ATTR_DIRECTORY, 0),
            ("uncomputed_dir", FILE_ATTR_DIRECTORY, 0),
            ("a.doc", 0x20, 100),
            ("b.exe", 0x20, 100),
        ] {
            let u: Vec<u16> = name.encode_utf16().collect();
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend_from_slice(&u);
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: u.len() as u16,
                ext_offset: compute_ext_offset(&u, (attrs & FILE_ATTR_DIRECTORY) != 0),
                attrs,
                reparse_tag: 0,
                size,
                modified_ft: 1,
            });
        }

        let mut folder_sizes = HashMap::new();
        folder_sizes.insert(snap.entry_key(0), 500);
        folder_sizes.insert(snap.entry_key(1), 50_000);
        let mut idx: Vec<u32> = (0..5).collect();
        sort_indices_with_context(
            &snap,
            &mut idx,
            SortSpec {
                column: SortColumn::Size,
                direction: SortDirection::Descending,
            },
            SortContext {
                folder_sizes: Some(&folder_sizes),
                type_names: None,
            },
        );
        let names: Vec<String> = idx
            .iter()
            .map(|&i| String::from_utf16_lossy(snap.name_slice(i as usize)))
            .collect();
        assert_eq!(names[0], "big_dir");
        assert_eq!(names[1], "small_dir");
        assert_eq!(names[2], "uncomputed_dir");

        let mut type_names = HashMap::new();
        type_names.insert(".doc".to_string(), "Word Document".to_string());
        type_names.insert(".exe".to_string(), "Application".to_string());
        sort_indices_with_context(
            &snap,
            &mut idx,
            SortSpec {
                column: SortColumn::Type,
                direction: SortDirection::Ascending,
            },
            SortContext {
                folder_sizes: None,
                type_names: Some(&type_names),
            },
        );
        let file_names: Vec<String> = idx[3..]
            .iter()
            .map(|&i| String::from_utf16_lossy(snap.name_slice(i as usize)))
            .collect();
        assert_eq!(file_names, vec!["b.exe", "a.doc"]);
    }

    #[test]
    fn created_accessed_attributes_and_extension_sorting() {
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\Test")));
        for (name, attrs, created, accessed) in [
            ("alpha.txt", 0x20u32, 100u64, 300u64),
            ("beta.rs", 0x01u32, 300u64, 100u64),
            ("gamma.doc", 0x03u32, 200u64, 200u64),
        ] {
            let u: Vec<u16> = name.encode_utf16().collect();
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend_from_slice(&u);
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: u.len() as u16,
                ext_offset: compute_ext_offset(&u, false),
                attrs,
                reparse_tag: 0,
                size: 10,
                modified_ft: 1,
            });
            snap.created_ft.push(created);
            snap.accessed_ft.push(accessed);
        }

        let order_names = |col: SortColumn, dir: SortDirection| -> Vec<String> {
            let mut idx: Vec<u32> = (0..3).collect();
            sort_indices(
                &snap,
                &mut idx,
                SortSpec {
                    column: col,
                    direction: dir,
                },
            );
            idx.iter()
                .map(|&i| String::from_utf16_lossy(snap.name_slice(i as usize)))
                .collect()
        };

        assert_eq!(
            order_names(SortColumn::DateCreated, SortDirection::Descending),
            vec!["beta.rs", "gamma.doc", "alpha.txt"]
        );
        assert_eq!(
            order_names(SortColumn::DateAccessed, SortDirection::Descending),
            vec!["alpha.txt", "gamma.doc", "beta.rs"]
        );
        assert_eq!(
            order_names(SortColumn::Attributes, SortDirection::Ascending),
            vec!["alpha.txt", "beta.rs", "gamma.doc"] // "A" < "R" < "RH"
        );
        assert_eq!(
            order_names(SortColumn::Extension, SortDirection::Ascending),
            vec!["gamma.doc", "beta.rs", "alpha.txt"]
        );
    }

    #[test]
    fn natural_cmp_u16_is_strictly_transitive_across_ascii_punctuation_and_unicode() {
        let samples: Vec<Vec<u16>> = [
            "0", "01", "1", "2", "10", "_", "-", ".", "~", "{", "a", "A", "file2", "file10", "z",
            "é", "Ä",
        ]
        .iter()
        .map(|s| s.encode_utf16().collect())
        .collect();

        for (i, a) in samples.iter().enumerate() {
            assert_eq!(natural_cmp_u16(a, a), Ordering::Equal);
            for (j, b) in samples.iter().enumerate() {
                let ab = natural_cmp_u16(a, b);
                let ba = natural_cmp_u16(b, a);
                assert_eq!(ab, ba.reverse(), "antisymmetry failed for ({i}, {j})");
                for (k, c) in samples.iter().enumerate() {
                    let bc = natural_cmp_u16(b, c);
                    let ac = natural_cmp_u16(a, c);
                    if ab == Ordering::Less && bc == Ordering::Less {
                        assert_eq!(
                            ac,
                            Ordering::Less,
                            "transitivity failed for ({i}, {j}, {k})"
                        );
                    }
                }
            }
        }
    }

    fn snapshot_of(names: &[Vec<u16>]) -> DirSnapshot {
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\Order")));
        for (i, name) in names.iter().enumerate() {
            let is_dir = i % 7 == 0;
            let offset = snap.name_arena.len() as u32;
            snap.name_arena.extend_from_slice(name);
            snap.entries.push(EntryRecord {
                name_offset: offset,
                name_len: name.len() as u16,
                ext_offset: compute_ext_offset(name, is_dir),
                attrs: if is_dir { FILE_ATTR_DIRECTORY } else { 0x20 },
                reparse_tag: 0,
                size: (i % 5) as u64,
                modified_ft: (i % 4) as u64,
            });
            snap.created_ft.push((i % 3) as u64);
            snap.accessed_ft.push((i % 6) as u64);
        }
        snap
    }

    /// Deterministic, duplicate-free names that mix the pieces of one class.
    fn names_from(pieces: &[&[u16]], count: usize, seed: &mut u64) -> Vec<Vec<u16>> {
        let mut next = |n: usize| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            ((*seed >> 11) % n as u64) as usize
        };
        let mut names: Vec<Vec<u16>> = Vec::new();
        for _ in 0..count {
            let mut name = Vec::new();
            for _ in 0..1 + next(6) {
                name.extend_from_slice(pieces[next(pieces.len())]);
            }
            // A near copy makes the comparison depend on late or low-weight differences.
            let mut near = name.clone();
            let at = next(near.len() + 1);
            near.splice(at..at, pieces[next(pieces.len())].iter().copied());
            names.push(name);
            names.push(near);
        }
        names
    }

    fn order_corpus(per_class: usize) -> Vec<(&'static str, Vec<Vec<u16>>)> {
        let classes: &[(&str, &str)] = &[
            ("dots and digits", "a B . 1 2 10 01 007 0 9 .txt .TXT"),
            (
                "realistic",
                "IMG_ report file (1) (2) - 2024 01 10 v1.2 v1.10 .jpg .tar.gz 's",
            ),
            (
                "hyphens and apostrophes",
                "a b A co-op coop ' - -- it's its . 1",
            ),
            (
                "ascii symbols",
                "a _ ( ) [ ] ~ ! # $ % & + = , ; @ ^ ` { } 1 .",
            ),
            (
                "long digit runs",
                "a . 0 1 9 00000000000000000000 99999999999999999999 12345678901234567890",
            ),
            ("accents and case", "e é è E É ß ss æ ae ø o ñ n ı İ i . 1"),
            ("combining marks", "e é e\u{301} \u{301} \u{308} a . 1"),
            ("cjk", "中 文 件 あ ア か カ が ガ 漢 가 각 한 1 10 - ."),
            ("repeat marks", "ー 々 ヽ ゝ 1 - ' a 漢 が"),
            ("other digits", "٣ ٤ १ １ ２ 1 2 a ."),
            ("superscripts and fractions", "² ½ ① 1 2 a ."),
            ("emoji", "😀 😁 🎉 👍 ❤ \u{200d} \u{fe0f} 🄀 a 1 ."),
            ("mathematical digits", "𝟏 𝟐 😀 a 1 ."),
            (
                "ignorable",
                "\u{1} \u{7f} \u{a0} \u{ad} \u{200b} \u{200d} \u{feff} a b",
            ),
            ("other scripts", "я Я б ё α ά β σ ς א ב ك ة ก แ ำ 1 - ."),
            (
                "extension only",
                ". .a .b .gitignore .GitIgnore .1 .01 .10 .env",
            ),
        ];
        let mut seed = 0x9E37_79B9_7F4A_7C15;
        let mut corpus: Vec<(&str, Vec<Vec<u16>>)> = classes
            .iter()
            .map(|(class, pieces)| {
                let pieces: Vec<Vec<u16>> = pieces
                    .split_ascii_whitespace()
                    .map(|p| p.encode_utf16().collect())
                    .collect();
                let pieces: Vec<&[u16]> = pieces.iter().map(Vec::as_slice).collect();
                (*class, names_from(&pieces, per_class, &mut seed))
            })
            .collect();

        let units: &[&[u16]] = &[
            &[0xD83D],
            &[0xDE00],
            &[0xD800],
            &[0xDFFF],
            &[0xD83D, 0xDE00],
            &[0x0061],
            &[0x0031],
            &[0x002E],
        ];
        corpus.push((
            "unpaired surrogates",
            names_from(units, per_class, &mut seed),
        ));

        let filler: Vec<u16> = vec![b'n' as u16; 120];
        let spaces: Vec<u16> = " x ".encode_utf16().collect();
        let long: &[&[u16]] = &[&filler, &spaces, &[0x0031], &[0x002E], &[0x0000], &[0x00E9]];
        let mut long_names = names_from(long, 300, &mut seed);
        long_names.push(Vec::new());
        long_names.push(vec![b'.' as u16; 32_000]);
        long_names.push([vec![b'.' as u16; 31_999], vec![b'a' as u16]].concat());
        corpus.push(("empty and very long", long_names));

        for (_, names) in &mut corpus {
            let mut seen = std::collections::HashSet::new();
            names.retain(|name| seen.insert(name.clone()));
        }
        corpus
    }

    /// `StrCmpLogicalW` has cycles in these classes, so no valid order can agree with it. It has
    /// "11" < "²" < "2." < "11", for example.
    const STRCMPLOGICALW_HAS_CYCLES: &[&str] = &[
        "combining marks",
        "repeat marks",
        "superscripts and fractions",
        "mathematical digits",
    ];

    #[test]
    fn other_names_keep_the_order_of_strcmplogicalw() {
        for (class, mut names) in order_corpus(250) {
            if STRCMPLOGICALW_HAS_CYCLES.contains(&class) {
                continue;
            }
            // StrCmpLogicalW ends at a null.
            names.retain(|name| !name.contains(&0));
            for name in &mut names {
                name.push(0);
            }
            let mut keys = SortKeys::for_user();
            let keyed: Vec<Vec<u8>> = names
                .iter()
                .map(|name| keys.key(&name[..name.len() - 1]).to_vec())
                .collect();
            for (a, key_a) in names.iter().zip(&keyed) {
                for (b, key_b) in names.iter().zip(&keyed) {
                    // To StrCmpLogicalW an empty name equals one of control characters only.
                    if key_a.is_empty() || key_b.is_empty() {
                        continue;
                    }
                    let expected =
                        unsafe { StrCmpLogicalW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr())) }.cmp(&0);
                    assert_eq!(key_a.cmp(key_b), expected, "{class}: {a:04X?} {b:04X?}");
                }
            }
        }
    }

    #[test]
    fn keyed_sort_matches_comparator_sort_for_each_class() {
        for (class, names) in order_corpus(900) {
            let snap = snapshot_of(&names);
            for descending in [false, true] {
                let mut expected: Vec<u32> = (0..names.len() as u32).collect();
                let mut actual = expected.clone();
                expected.sort_unstable_by(|&a, &b| {
                    compare_names(&snap, a as usize, b as usize, descending)
                });
                assert!(sort_by_name(
                    &snap,
                    &mut actual,
                    descending,
                    &mut SortKeys::for_user(),
                    &AtomicBool::new(false)
                ));
                assert!(actual == expected, "{class}, descending: {descending}");
            }
        }
    }

    #[test]
    fn keyed_name_comparison_matches_natural_cmp_for_every_pair() {
        let live = AtomicBool::new(false);
        for (class, names) in order_corpus(250) {
            let snap = snapshot_of(&names);
            let all: Vec<u32> = (0..names.len() as u32).collect();
            let mut keys = SortKeys::for_user();
            let (recs, arena) =
                build_name_keys(&snap, &all, MAX_KEY_ARENA_BYTES, &mut keys, &live).unwrap();
            let keys = RefCell::new(&mut keys);
            for a in &recs {
                for b in &recs {
                    assert_eq!(
                        compare_name_recs(&snap, &arena, &keys, a, b, false),
                        compare_names(&snap, a.idx as usize, b.idx as usize, false),
                        "{class}: {:04X?} against {:04X?}",
                        names[a.idx as usize],
                        names[b.idx as usize],
                    );
                }
            }
        }
    }

    #[test]
    fn keyed_sort_matches_comparator_sort_for_every_column_and_direction() {
        let corpus = order_corpus(900);
        let mixed: Vec<Vec<u16>> = corpus
            .iter()
            .flat_map(|(_, names)| names.iter().cloned())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        assert!(mixed.len() > 2 * CANCEL_STRIDE, "must exercise merging");
        let snap = snapshot_of(&mixed);
        let mut folder_sizes = HashMap::new();
        for i in (0..mixed.len()).step_by(14) {
            folder_sizes.insert(snap.entry_key(i), (i % 3) as u64);
        }
        let type_names = HashMap::from([(".txt".to_string(), "Text Document".to_string())]);
        let ctx = SortContext {
            folder_sizes: Some(&folder_sizes),
            type_names: Some(&type_names),
        };
        for column in [
            SortColumn::Name,
            SortColumn::DateModified,
            SortColumn::Type,
            SortColumn::Size,
            SortColumn::Folder,
            SortColumn::DateCreated,
            SortColumn::DateAccessed,
            SortColumn::Attributes,
            SortColumn::Extension,
        ] {
            for direction in [SortDirection::Ascending, SortDirection::Descending] {
                let spec = SortSpec { column, direction };
                let mut expected: Vec<u32> = (0..mixed.len() as u32).collect();
                let mut actual = expected.clone();
                expected.sort_unstable_by(|&a, &b| {
                    compare_entries_with_context(&snap, a as usize, b as usize, spec, ctx)
                });
                sort_indices_with_context(&snap, &mut actual, spec, ctx);
                assert!(actual == expected, "order differs for {spec:?}");
            }
        }
    }

    #[test]
    fn names_without_a_stored_key_get_it_for_each_comparison() {
        let live = AtomicBool::new(false);
        let (_, names) = order_corpus(900).swap_remove(1);
        let snap = snapshot_of(&names);
        let all: Vec<u32> = (0..names.len() as u32).collect();
        let mut keys = SortKeys::for_user();
        let (recs, arena) = build_name_keys(&snap, &all, 4_000, &mut keys, &live).unwrap();
        let keys = RefCell::new(&mut keys);
        assert!(arena.len() <= 4_000);
        assert!(recs.iter().any(|r| r.key_len > 0));
        assert!(recs.iter().any(|r| r.key_len == 0));
        let mut by_partial_keys = recs.clone();
        assert!(sort_cancellable(&mut by_partial_keys, &live, |a, b| {
            compare_name_recs(&snap, &arena, &keys, a, b, false)
        }));
        let mut expected = all.clone();
        expected.sort_unstable_by(|&a, &b| compare_names(&snap, a as usize, b as usize, false));
        let actual: Vec<u32> = by_partial_keys.iter().map(|r| r.idx).collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn cancel_stops_key_building_sorting_and_merging() {
        let names: Vec<Vec<u16>> = (0..200u32)
            .map(|i| format!("file {i}.txt").encode_utf16().collect())
            .collect();
        let snap = snapshot_of(&names);
        let all: Vec<u32> = (0..200).collect();
        let cancelled = AtomicBool::new(true);
        let mut keys = SortKeys::for_user();
        assert!(build_name_keys(&snap, &all, MAX_KEY_ARENA_BYTES, &mut keys, &cancelled).is_none());
        assert!(!sort_indices_cancellable(
            &snap,
            &mut all.clone(),
            SortSpec::default(),
            SortContext::default(),
            &cancelled,
        ));

        // Cancel after a given number of comparisons: before the first chunk is done, and while
        // the sorted chunks are being merged.
        let len = CANCEL_STRIDE * 4;
        let input: Vec<u32> = (0..len as u32)
            .map(|i| i.wrapping_mul(2_654_435_761))
            .collect();
        let run = |cancel_after: usize| {
            let cancel = AtomicBool::new(false);
            let calls = std::cell::Cell::new(0usize);
            let done = sort_cancellable(&mut input.clone(), &cancel, |a, b| {
                calls.set(calls.get() + 1);
                if calls.get() == cancel_after {
                    cancel.store(true, AtomicOrdering::Release);
                }
                a.cmp(b)
            });
            (done, calls.get())
        };
        let (done, total) = run(usize::MAX);
        assert!(done);
        for cancel_after in [1, total - 2 * CANCEL_STRIDE] {
            let (done, calls) = run(cancel_after);
            assert!(!done);
            assert!(calls < total, "stopped early: {calls} of {total}");
        }
    }

    /// Deterministic shuffle of `0..len`.
    fn shuffled(len: usize, seed: &mut u64) -> Vec<u32> {
        let mut order: Vec<u32> = (0..len as u32).collect();
        for i in (1..len).rev() {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            order.swap(i, ((*seed >> 11) % (i as u64 + 1)) as usize);
        }
        order
    }

    #[test]
    fn a_cycle_of_strcmplogicalw_does_not_reach_the_sort() {
        // "11" < "²" < "2." < "11" and "1" < "0…09" < "0." < "1", many times over.
        for cycle in [["11", "²", "2."], ["1", "000000000000000000009", "0."]] {
            let names: Vec<Vec<u16>> = (0..200)
                .flat_map(|i| cycle.map(|n| format!("{n}{}", ".".repeat(i % 3))))
                .map(|n| n.encode_utf16().collect())
                .collect();
            assert_same_order_for_every_arrival(&names, "cycle");
        }
    }

    #[test]
    fn awkward_names_sort_the_same_for_every_arrival_order() {
        let mut all = Vec::new();
        for (class, names) in order_corpus(300) {
            assert_same_order_for_every_arrival(&names, class);
            all.extend(names);
        }
        assert_same_order_for_every_arrival(&all, "all classes");
    }

    fn assert_same_order_for_every_arrival(names: &[Vec<u16>], what: &str) {
        let snap = snapshot_of(names);
        let mut seed = 0x2545_F491_4F6C_DD1D;
        for direction in [SortDirection::Ascending, SortDirection::Descending] {
            let spec = SortSpec {
                column: SortColumn::Name,
                direction,
            };
            let mut first: Option<Vec<&[u16]>> = None;
            for _ in 0..6 {
                let mut order = shuffled(names.len(), &mut seed);
                sort_indices(&snap, &mut order, spec);
                let sorted: Vec<&[u16]> =
                    order.iter().map(|&i| snap.name_slice(i as usize)).collect();
                order.sort_unstable();
                assert!(order.iter().copied().eq(0..names.len() as u32), "{what}");
                let first = first.get_or_insert_with(|| sorted.clone());
                assert!(*first == sorted, "{what}: {direction:?}");
            }
        }
    }

    #[test]
    fn names_have_a_valid_order_in_every_locale() {
        let mut names: Vec<Vec<u16>> = [
            "",
            "0",
            "1",
            "01",
            "001",
            "2",
            "2.",
            "9",
            "10",
            "11",
            "11.",
            "0.",
            "²",
            "2²",
            "½",
            "①",
            "٣",
            "１",
            "000000000000000000009",
            "99999999999999999999",
            "100000000000000000000",
            "a",
            "A",
            "aa",
            "AA",
            "å",
            "ab",
            "z",
            "ch",
            "c",
            "cz",
            "d",
            "dd",
            "h",
            "i",
            "I",
            "ı",
            "İ",
            "j",
            "ll",
            "lz",
            "ng",
            "nz",
            "y",
            "ø",
            "é",
            "e\u{301}",
            "e",
            "e\u{301}.",
            "\u{301}",
            "co-op",
            "coop",
            "a.txt",
            "a.TXT",
            "データ",
            "デエタ",
            "時々",
            "時時",
            "1ー",
            "1'1",
            "ゝ",
            "\u{ad}",
            "\u{200b}",
            "\u{1}",
            "\u{0}",
            "😀",
            "𝟏",
        ]
        .iter()
        .map(|n| n.encode_utf16().collect())
        .collect();
        names.extend([
            vec![0xD800],
            vec![0xDC00],
            vec![0xDC00, 0xD800],
            vec![b'a' as u16; 32_000],
        ]);
        let snap = snapshot_of(&names);
        let all: Vec<u32> = (0..names.len() as u32).collect();
        let live = AtomicBool::new(false);
        let mut seed = 0x2545_F491_4F6C_DD1D;
        for locale in [
            "", "en-US", "da-DK", "cs-CZ", "tr-TR", "cy-GB", "hu-HU", "lt-LT", "sv-SE", "ja-JP",
            "zh-CN", "ar-SA", "th-TH",
        ] {
            let mut keys = SortKeys::for_locale(&locale.encode_utf16().collect::<Vec<_>>());
            let mut sorted = all.clone();
            assert!(sort_by_name(&snap, &mut sorted, false, &mut keys, &live));
            for _ in 0..8 {
                let mut again = shuffled(names.len(), &mut seed);
                assert!(sort_by_name(&snap, &mut again, false, &mut keys, &live));
                assert_eq!(again, sorted, "{locale}");
            }

            let (recs, arena) =
                build_name_keys(&snap, &all, MAX_KEY_ARENA_BYTES, &mut keys, &live).unwrap();
            assert!(
                recs.iter()
                    .all(|r| r.key_len > 0 || names[r.idx as usize].is_empty()),
                "{locale}: Windows made a key for every name"
            );
            let keys = RefCell::new(&mut keys);
            let cmp: Vec<Vec<Ordering>> = recs
                .iter()
                .map(|a| {
                    let row = recs.iter();
                    row.map(|b| compare_name_recs(&snap, &arena, &keys, a, b, false))
                        .collect()
                })
                .collect();
            for a in 0..names.len() {
                for b in 0..names.len() {
                    assert_eq!(cmp[a][b] == Ordering::Equal, a == b, "{locale} {a} {b}");
                    assert_eq!(cmp[a][b], cmp[b][a].reverse(), "{locale} {a} {b}");
                    for c in 0..names.len() {
                        if cmp[a][b] == Ordering::Less && cmp[b][c] == Ordering::Less {
                            assert_eq!(cmp[a][c], Ordering::Less, "{locale} {a} {b} {c}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn letters_and_digits_follow_the_locale() {
        let order = |locale: &str, names: &str| -> String {
            let names: Vec<Vec<u16>> = names
                .split(' ')
                .map(|n| n.encode_utf16().collect())
                .collect();
            let mut order: Vec<u32> = (0..names.len() as u32).collect();
            let mut keys = SortKeys::for_locale(&locale.encode_utf16().collect::<Vec<_>>());
            let live = AtomicBool::new(false);
            assert!(sort_by_name(
                &snapshot_of(&names),
                &mut order,
                false,
                &mut keys,
                &live
            ));
            let sorted: Vec<String> = order
                .iter()
                .map(|&i| String::from_utf16_lossy(&names[i as usize]))
                .collect();
            sorted.join(" ")
        };
        assert_eq!(order("en-US", "z ab10 aa ab9"), "aa ab9 ab10 z");
        assert_eq!(order("da-DK", "z ab10 aa ab9"), "ab9 ab10 z aa");
        assert_eq!(order("en-US", "ch cz d h i"), "ch cz d h i");
        assert_eq!(order("cs-CZ", "ch cz d h i"), "cz d h ch i");
    }

    #[test]
    fn text_columns_and_equal_names_do_not_depend_on_arrival_order() {
        let mut snap = DirSnapshot::new_recursive(Arc::new(WidePath::from_str_lossless(r"D:\")));
        for i in 0..240 {
            let dir = ["11", "²", "2.", "", "Sub", "sub"][i / 40];
            let name = [
                "a.TXT", "b.txt", "c.Txt", "d.²", "e.11", "f.2-", "g", "h.rs",
            ][i / 5 % 8];
            let name = format!("{}{name}", i % 5);
            let [dir, name] = [dir, &name].map(|s| s.encode_utf16().collect::<Vec<u16>>());
            assert!(snap.push_search_entry(&dir, &name, 0x20, 0, 10, 1));
        }
        let type_names = HashMap::from([(".txt".to_string(), "Text Document".to_string())]);
        let mut seed = 0x2545_F491_4F6C_DD1D;
        for column in [
            SortColumn::Name,
            SortColumn::Type,
            SortColumn::Folder,
            SortColumn::Extension,
        ] {
            for direction in [SortDirection::Ascending, SortDirection::Descending] {
                let spec = SortSpec { column, direction };
                let mut sort = || {
                    let mut order = shuffled(snap.entries.len(), &mut seed);
                    let ctx = SortContext {
                        folder_sizes: None,
                        type_names: Some(&type_names),
                    };
                    sort_indices_with_context(&snap, &mut order, spec, ctx);
                    order
                };
                let first = sort();
                for _ in 0..8 {
                    assert_eq!(sort(), first, "{spec:?}");
                }
            }
        }
    }
}
