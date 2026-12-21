use crate::model::entry::{DirSnapshot, EntryKey};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use windows::Win32::Foundation::LPARAM;
use windows::Win32::Globalization::{
    LCMAP_SORTKEY, LCMapStringEx, NORM_IGNORECASE, NORM_LINGUISTIC_CASING, SORT_DIGITSASNUMBERS,
};
use windows::Win32::UI::Shell::StrCmpLogicalW;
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
    // Precompute O(unique_ext) dense type ranks once so SortColumn::Type avoids O(N log N)
    // String/Vec<u16> allocations per comparison.
    let precomputed_type_ranks: Option<Vec<u32>> = if spec.column == SortColumn::Type
        && indices.len() >= 16
        && let Some(map) = ctx.type_names
    {
        let mut unique_exts: HashMap<&[u16], usize> = HashMap::new();
        let mut ext_labels: Vec<(Vec<u16>, &[u16])> = Vec::new();
        let mut entry_ext_id: Vec<u32> = vec![0; snap.entries.len()];
        for &raw_idx in indices.iter() {
            let idx = raw_idx as usize;
            if snap.entries[idx].is_dir() {
                continue;
            }
            let ext = snap.ext_slice(idx);
            let id = *unique_exts.entry(ext).or_insert_with(|| {
                let id = ext_labels.len();
                let label_u16: Vec<u16> = resolve_type_label(ext, map).encode_utf16().collect();
                ext_labels.push((label_u16, ext));
                id
            });
            entry_ext_id[idx] = id as u32;
        }
        let mut order: Vec<usize> = (0..ext_labels.len()).collect();
        order.sort_unstable_by(|&a, &b| {
            let (ref la, ea) = ext_labels[a];
            let (ref lb, eb) = ext_labels[b];
            let ord = natural_cmp_u16(la, lb);
            if ord != Ordering::Equal {
                return ord;
            }
            if ea.is_empty() && !eb.is_empty() {
                Ordering::Less
            } else if !ea.is_empty() && eb.is_empty() {
                Ordering::Greater
            } else {
                natural_cmp_u16(ea, eb)
            }
        });
        let mut rank_of_ext = vec![0u32; ext_labels.len()];
        for (rank, &ext_id) in order.iter().enumerate() {
            rank_of_ext[ext_id] = rank as u32;
        }
        let mut entry_ranks = vec![0u32; snap.entries.len()];
        for &raw_idx in indices.iter() {
            let idx = raw_idx as usize;
            if !snap.entries[idx].is_dir() {
                entry_ranks[idx] = rank_of_ext[entry_ext_id[idx] as usize];
            }
        }
        Some(entry_ranks)
    } else {
        None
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
        if let Some(ref ranks) = precomputed_type_ranks {
            return compare_primary_with_type_ranks(snap, a_idx, b_idx, spec, ranks);
        }
        if let Some(ref ftable) = precomputed_folder_sizes {
            return compare_primary_with_folder_sizes(snap, a_idx, b_idx, spec, ftable);
        }
        compare_primary(snap, a_idx, b_idx, spec, ctx)
    };
    let names_descending = spec.names_descending();

    if indices.len() < KEYED_SORT_MIN {
        indices.sort_unstable_by(|&a, &b| {
            primary(a, b)
                .then_with(|| compare_names(snap, a as usize, b as usize, names_descending))
        });
        return !cancel.load(AtomicOrdering::Acquire);
    }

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
        if !sort_by_name(snap, ties, names_descending, cancel) {
            return false;
        }
        rest = tail;
    }
    true
}

/// Below this many names, building sort keys costs more than the comparisons they save.
const KEYED_SORT_MIN: usize = 32;
/// Elements sorted or merged between two checks of the cancel flag.
const CANCEL_STRIDE: usize = 4096;
/// Names longer than this (no NTFS component is) are compared directly.
const MAX_KEYED_NAME: usize = 255;
const MAX_KEY_BYTES: usize = 4096;
/// Names that do not fit in this much key data are compared directly.
const MAX_KEY_ARENA_BYTES: usize = 256 * 1024 * 1024;

/// One name to sort. `key_len == 0` means the name has no sort key.
#[derive(Clone, Copy)]
struct NameRec {
    /// First key bytes, big-endian and zero-padded, so most comparisons never touch the arena.
    prefix: u64,
    key_start: u32,
    idx: u32,
    key_len: u16,
    ascii_alnum: bool,
}

/// Sorts entries by name alone. Each pair compares exactly as [`compare_names`] would.
fn sort_by_name(
    snap: &DirSnapshot,
    indices: &mut [u32],
    descending: bool,
    cancel: &AtomicBool,
) -> bool {
    // ASCII alphanumeric names compare without a system call, so keys would only slow them down.
    if indices.len() < KEYED_SORT_MIN
        || indices
            .iter()
            .all(|&i| is_ascii_alnum_name(snap.name_slice(i as usize)))
    {
        return sort_cancellable(indices, cancel, |&a, &b| {
            compare_names(snap, a as usize, b as usize, descending)
        });
    }
    let Some((mut recs, arena)) = build_name_keys(snap, indices, MAX_KEY_ARENA_BYTES, cancel)
    else {
        return false;
    };
    let sorted = sort_cancellable(&mut recs, cancel, |a, b| {
        compare_name_recs(snap, &arena, a, b, descending)
    });
    if sorted {
        for (slot, rec) in indices.iter_mut().zip(&recs) {
            *slot = rec.idx;
        }
    }
    sorted
}

/// Same result as [`compare_names`], from the sort keys whenever both names have one.
#[inline]
fn compare_name_recs(
    snap: &DirSnapshot,
    arena: &[u8],
    a: &NameRec,
    b: &NameRec,
    descending: bool,
) -> Ordering {
    let (a_idx, b_idx) = (a.idx as usize, b.idx as usize);
    // Two ASCII alphanumeric names follow natural_cmp_u16's own rules, which differ from the sort
    // keys in locales that tailor ASCII letters (Danish "aa", Czech "ch").
    if a.key_len == 0 || b.key_len == 0 || (a.ascii_alnum && b.ascii_alnum) {
        return compare_names(snap, a_idx, b_idx, descending);
    }
    let key = |r: &NameRec| &arena[r.key_start as usize..][..r.key_len as usize];
    let by_key = a.prefix.cmp(&b.prefix).then_with(|| key(a).cmp(key(b)));
    let directed = if descending { by_key.reverse() } else { by_key };
    directed.then_with(|| snap.name_slice(a_idx).cmp(snap.name_slice(b_idx)))
}

/// Builds the sort key of every eligible name into one arena. Names that are not eligible, or that
/// come after `max_arena` or available memory runs out, get no key. `None` means cancelled.
fn build_name_keys(
    snap: &DirSnapshot,
    indices: &[u32],
    max_arena: usize,
    cancel: &AtomicBool,
) -> Option<(Vec<NameRec>, Vec<u8>)> {
    // StrCmpLogicalW compares with exactly these flags in the user default locale.
    let flags = LCMAP_SORTKEY | (NORM_IGNORECASE | NORM_LINGUISTIC_CASING | SORT_DIGITSASNUMBERS).0;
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
    // LCMapStringEx writes bytes here but counts the buffer length it is given as bytes too, so
    // only the first half of this buffer is ever used.
    let mut buf = [0u16; MAX_KEY_BYTES];
    for (step, &idx) in indices.iter().enumerate() {
        if step % 1024 == 0 && cancel.load(AtomicOrdering::Acquire) {
            return None;
        }
        let name = snap.name_slice(idx as usize);
        let mut rec = NameRec {
            prefix: 0,
            key_start: arena.len() as u32,
            idx,
            key_len: 0,
            ascii_alnum: is_ascii_alnum_name(name),
        };
        if !arena_full && sort_key_matches_logical_order(name) {
            let len = unsafe {
                LCMapStringEx(
                    PCWSTR::null(),
                    flags,
                    name,
                    Some(&mut buf),
                    None,
                    None,
                    LPARAM(0),
                )
            }
            .max(0) as usize;
            if arena.len() + len > max_arena || arena.try_reserve(len).is_err() {
                arena_full = true;
            } else {
                arena.extend(buf.iter().flat_map(|u| u.to_ne_bytes()).take(len));
                let key = &arena[rec.key_start as usize..];
                let mut head = [0u8; 8];
                let n = len.min(8);
                head[..n].copy_from_slice(&key[..n]);
                rec.prefix = u64::from_be_bytes(head);
                rec.key_len = len as u16;
            }
        }
        recs.push(rec);
    }
    Some((recs, arena))
}

/// Whether comparing this name's sort key with that of another such name gives the same result as
/// `StrCmpLogicalW`. That does not hold for combining marks, digits of other scripts, or iteration
/// and prolonged sound marks, so only ranges that were checked against `StrCmpLogicalW` are listed
/// here. Everything else is compared directly.
fn sort_key_matches_logical_order(name: &[u16]) -> bool {
    if name.is_empty() || name.len() > MAX_KEYED_NAME {
        return false;
    }
    let mut i = 0usize;
    while i < name.len() {
        let c = name[i];
        i += 1;
        let ok = match c {
            // ASCII, Latin (without superscript digits, fractions and soft hyphen)
            0x20..=0x7E
            | 0xA0..=0xAC
            | 0xAE..=0xB1
            | 0xB4..=0xB8
            | 0xBA..=0xBB
            | 0xBF..=0x1BA
            | 0x1C0..=0x24F
            | 0x1E00..=0x1EFF => true,
            // Greek, Cyrillic, Hebrew, Arabic and Thai letters
            0x386..=0x481
            | 0x48A..=0x52F
            | 0x5D0..=0x5EA
            | 0x621..=0x63A
            | 0x641..=0x64A
            | 0xE01..=0xE46 => true,
            // Punctuation, currency, trademark, symbols, emoji joiners
            0x200D
            | 0x2010..=0x2027
            | 0x2030..=0x205E
            | 0x20A0..=0x20BF
            | 0x2122
            | 0x2600..=0x267F
            | 0x2690..=0x2775
            | 0x2794..=0x27BF
            | 0xFE0F => true,
            // CJK punctuation, kana, ideographs, Hangul, fullwidth forms without digits
            0x3001..=0x3004
            | 0x3006
            | 0x3008..=0x3020
            | 0x3041..=0x3096
            | 0x30A1..=0x30FB
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7A3
            | 0xFF01..=0xFF0F
            | 0xFF1A..=0xFF5E => true,
            // Emoji pairs
            0xD83C..=0xD83E => {
                let first_low = if c == 0xD83C { 0xDF00 } else { 0xDC00 };
                let paired = name
                    .get(i)
                    .is_some_and(|low| (first_low..=0xDFFF).contains(low));
                i += 1;
                paired
            }
            _ => false,
        };
        if !ok {
            return false;
        }
    }
    true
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

/// Natural name order, reversed when `descending`, then ascending UTF-16 code units so that the
/// order is total.
fn compare_names(snap: &DirSnapshot, a_idx: usize, b_idx: usize, descending: bool) -> Ordering {
    let name_a = snap.name_slice(a_idx);
    let name_b = snap.name_slice(b_idx);
    let natural = natural_cmp_u16(name_a, name_b);
    let natural = if descending {
        natural.reverse()
    } else {
        natural
    };
    natural.then_with(|| name_a.cmp(name_b))
}

fn compare_primary_with_type_ranks(
    snap: &DirSnapshot,
    a_idx: usize,
    b_idx: usize,
    spec: SortSpec,
    ranks: &[u32],
) -> Ordering {
    let a = &snap.entries[a_idx];
    let b = &snap.entries[b_idx];
    match (a.is_dir(), b.is_dir()) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }
    let primary = if a.is_dir() && b.is_dir() {
        Ordering::Equal
    } else {
        ranks[a_idx].cmp(&ranks[b_idx])
    };
    directed(primary, spec.direction)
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

#[allow(dead_code)]
pub fn compare_entries(snap: &DirSnapshot, a_idx: usize, b_idx: usize, spec: SortSpec) -> Ordering {
    compare_entries_with_context(snap, a_idx, b_idx, spec, SortContext::default())
}

pub fn compare_entries_with_context(
    snap: &DirSnapshot,
    a_idx: usize,
    b_idx: usize,
    spec: SortSpec,
    ctx: SortContext<'_>,
) -> Ordering {
    compare_primary(snap, a_idx, b_idx, spec, ctx)
        .then_with(|| compare_names(snap, a_idx, b_idx, spec.names_descending()))
}

/// Folders first, then the sort column in its direction. Names are left to the caller, including
/// for the Name column.
fn compare_primary(
    snap: &DirSnapshot,
    a_idx: usize,
    b_idx: usize,
    spec: SortSpec,
    ctx: SortContext<'_>,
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
        SortColumn::Type => {
            if a.is_dir() && b.is_dir() {
                Ordering::Equal
            } else {
                compare_file_types(snap, a_idx, b_idx, ctx.type_names)
            }
        }
        SortColumn::Folder => {
            let dir_a = snap.entry_rel_dir(a_idx);
            let dir_b = snap.entry_rel_dir(b_idx);
            natural_cmp_u16(dir_a, dir_b)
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
        SortColumn::Extension => {
            if a.is_dir() && b.is_dir() {
                Ordering::Equal
            } else {
                let ext_a = snap.ext_slice(a_idx);
                let ext_b = snap.ext_slice(b_idx);
                if ext_a.is_empty() && !ext_b.is_empty() {
                    Ordering::Less
                } else if !ext_a.is_empty() && ext_b.is_empty() {
                    Ordering::Greater
                } else {
                    natural_cmp_u16(ext_a, ext_b)
                }
            }
        }
    };

    directed(primary, spec.direction)
}

fn compare_file_types(
    snap: &DirSnapshot,
    a_idx: usize,
    b_idx: usize,
    type_names: Option<&HashMap<String, String>>,
) -> Ordering {
    let ext_a = snap.ext_slice(a_idx);
    let ext_b = snap.ext_slice(b_idx);
    if let Some(map) = type_names {
        let label_a = resolve_type_label(ext_a, map);
        let label_b = resolve_type_label(ext_b, map);
        let u16_a: Vec<u16> = label_a.encode_utf16().collect();
        let u16_b: Vec<u16> = label_b.encode_utf16().collect();
        let ord = natural_cmp_u16(&u16_a, &u16_b);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    if ext_a.is_empty() && !ext_b.is_empty() {
        Ordering::Less
    } else if !ext_a.is_empty() && ext_b.is_empty() {
        Ordering::Greater
    } else {
        natural_cmp_u16(ext_a, ext_b)
    }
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

#[inline]
fn is_ascii_digit_u16(c: u16) -> bool {
    c >= b'0' as u16 && c <= b'9' as u16
}

#[inline]
fn is_ascii_alnum_u16(c: u16) -> bool {
    (c >= b'0' as u16 && c <= b'9' as u16)
        || (c >= b'A' as u16 && c <= b'Z' as u16)
        || (c >= b'a' as u16 && c <= b'z' as u16)
}

#[inline]
fn is_ascii_alnum_name(name: &[u16]) -> bool {
    name.iter().all(|&c| is_ascii_alnum_u16(c))
}

/// Zero-allocation natural sort on UTF-16 code units:
/// - Fast zero-alloc ASCII path when both strings are pure ASCII alphanumerics (`0-9`, `A-Z`, `a-z`),
///   which is strictly order-isomorphic to Windows `StrCmpLogicalW`.
/// - Zero-alloc stack-buffered `StrCmpLogicalW` for strings containing punctuation or non-ASCII
///   code units so the comparator is strictly transitive across all mixed folders.
pub fn natural_cmp_u16(a: &[u16], b: &[u16]) -> Ordering {
    if !is_ascii_alnum_name(a) || !is_ascii_alnum_name(b) {
        return str_cmp_logical_u16(a, b);
    }

    let mut ia = 0usize;
    let mut ib = 0usize;

    while ia < a.len() && ib < b.len() {
        let ca = a[ia];
        let cb = b[ib];

        if is_ascii_digit_u16(ca) && is_ascii_digit_u16(cb) {
            let start_a = ia;
            let start_b = ib;
            while ia < a.len() && a[ia] == b'0' as u16 {
                ia += 1;
            }
            while ib < b.len() && b[ib] == b'0' as u16 {
                ib += 1;
            }
            let zeros_a = ia - start_a;
            let zeros_b = ib - start_b;

            let nz_a = ia;
            let nz_b = ib;
            while ia < a.len() && is_ascii_digit_u16(a[ia]) {
                ia += 1;
            }
            while ib < b.len() && is_ascii_digit_u16(b[ib]) {
                ib += 1;
            }
            let len_a = ia - nz_a;
            let len_b = ib - nz_b;

            if len_a != len_b {
                return len_a.cmp(&len_b);
            }
            for k in 0..len_a {
                let da = a[nz_a + k];
                let db = b[nz_b + k];
                if da != db {
                    return da.cmp(&db);
                }
            }
            // Equal numeric magnitude: more leading zeros sorts earlier (consistent with StrCmpLogicalW: "01" < "1")
            if zeros_a != zeros_b {
                return zeros_b.cmp(&zeros_a);
            }
            continue;
        }

        let la = (ca as u8).to_ascii_lowercase();
        let lb = (cb as u8).to_ascii_lowercase();
        if la != lb {
            return la.cmp(&lb);
        }
        ia += 1;
        ib += 1;
    }

    a.len().saturating_sub(ia).cmp(&b.len().saturating_sub(ib))
}

fn str_cmp_logical_u16(a: &[u16], b: &[u16]) -> Ordering {
    const STACK_CAP: usize = 260;
    if a.len() < STACK_CAP && b.len() < STACK_CAP {
        let mut buf_a = [0u16; STACK_CAP];
        let mut buf_b = [0u16; STACK_CAP];
        buf_a[..a.len()].copy_from_slice(a);
        buf_b[..b.len()].copy_from_slice(b);
        // Replace any interior NULs so StrCmpLogicalW compares the entire slice.
        for c in &mut buf_a[..a.len()] {
            if *c == 0 {
                *c = 1;
            }
        }
        for c in &mut buf_b[..b.len()] {
            if *c == 0 {
                *c = 1;
            }
        }
        let cmp = unsafe { StrCmpLogicalW(PCWSTR(buf_a.as_ptr()), PCWSTR(buf_b.as_ptr())) };
        return cmp.cmp(&0);
    }

    let mut va = Vec::with_capacity(a.len() + 1);
    va.extend(a.iter().map(|&c| if c == 0 { 1 } else { c }));
    va.push(0);
    let mut vb = Vec::with_capacity(b.len() + 1);
    vb.extend(b.iter().map(|&c| if c == 0 { 1 } else { c }));
    vb.push(0);
    let cmp = unsafe { StrCmpLogicalW(PCWSTR(va.as_ptr()), PCWSTR(vb.as_ptr())) };
    cmp.cmp(&0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::{EntryRecord, FILE_ATTR_DIRECTORY, compute_ext_offset};
    use crate::model::location::WidePath;
    use std::sync::Arc;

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

        // Non-ASCII accented letter sorts before 'z' via StrCmpLogicalW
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

    /// The comparator is not a total order on these classes, so they have no single correct order
    /// and only pairs are compared. `StrCmpLogicalW` itself has "11" < "²" < "2." < "11", and it
    /// disagrees with the ASCII rules of `natural_cmp_u16` on digit runs over 19 long.
    const NO_TOTAL_ORDER: &[&str] = &[
        "long digit runs",
        "repeat marks",
        "superscripts and fractions",
        "mathematical digits",
    ];
    /// Has a total order alone, but `StrCmpLogicalW` has cycles between combining and repeat marks.
    const NO_TOTAL_ORDER_WHEN_MIXED: &str = "combining marks";

    #[test]
    fn keyed_sort_matches_comparator_sort_for_each_class() {
        for (class, names) in order_corpus(900) {
            if NO_TOTAL_ORDER.contains(&class) {
                continue;
            }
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
            let (recs, arena) = build_name_keys(&snap, &all, MAX_KEY_ARENA_BYTES, &live).unwrap();
            for a in &recs {
                for b in &recs {
                    assert_eq!(
                        compare_name_recs(&snap, &arena, a, b, false),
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
            .filter(|(class, _)| {
                !NO_TOTAL_ORDER.contains(class) && *class != NO_TOTAL_ORDER_WHEN_MIXED
            })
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
        // No type names: with them, sort_indices ranks extensions that differ only in case apart,
        // which the comparator does not.
        let ctx = SortContext {
            folder_sizes: Some(&folder_sizes),
            type_names: None,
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
    fn names_without_a_key_fall_back_to_the_comparator() {
        let live = AtomicBool::new(false);
        let (_, names) = order_corpus(900).swap_remove(1);
        let snap = snapshot_of(&names);
        let all: Vec<u32> = (0..names.len() as u32).collect();
        let (recs, arena) = build_name_keys(&snap, &all, 4_000, &live).unwrap();
        assert!(arena.len() <= 4_000);
        assert!(recs.iter().any(|r| r.key_len > 0));
        assert!(recs.iter().any(|r| r.key_len == 0));
        let mut by_partial_keys = recs.clone();
        assert!(sort_cancellable(&mut by_partial_keys, &live, |a, b| {
            compare_name_recs(&snap, &arena, a, b, false)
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
        assert!(build_name_keys(&snap, &all, MAX_KEY_ARENA_BYTES, &cancelled).is_none());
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
}
