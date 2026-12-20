use crate::model::entry::{DirSnapshot, EntryKey};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::collections::HashMap;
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

pub fn sort_indices(snap: &DirSnapshot, indices: &mut [u32], spec: SortSpec) {
    sort_indices_with_context(snap, indices, spec, SortContext::default());
}

pub fn sort_indices_with_context(
    snap: &DirSnapshot,
    indices: &mut [u32],
    spec: SortSpec,
    ctx: SortContext<'_>,
) {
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

    indices.sort_unstable_by(|&ia, &ib| {
        let a_idx = ia as usize;
        let b_idx = ib as usize;
        if let Some(ref ranks) = precomputed_type_ranks {
            return compare_entries_with_type_ranks(snap, a_idx, b_idx, spec, ranks);
        }
        if let Some(ref ftable) = precomputed_folder_sizes {
            return compare_entries_with_folder_sizes(snap, a_idx, b_idx, spec, ftable);
        }
        compare_entries_with_context(snap, a_idx, b_idx, spec, ctx)
    });
}

fn finish_directed_compare(
    snap: &DirSnapshot,
    a_idx: usize,
    b_idx: usize,
    spec: SortSpec,
    primary: Ordering,
) -> Ordering {
    let directed = match spec.direction {
        SortDirection::Ascending => primary,
        SortDirection::Descending => primary.reverse(),
    };
    if directed != Ordering::Equal {
        return directed;
    }
    let name_a = snap.name_slice(a_idx);
    let name_b = snap.name_slice(b_idx);
    if spec.column != SortColumn::Name {
        let name_ord = natural_cmp_u16(name_a, name_b);
        if name_ord != Ordering::Equal {
            return name_ord;
        }
    }
    name_a.cmp(name_b)
}

fn compare_entries_with_type_ranks(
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
    finish_directed_compare(snap, a_idx, b_idx, spec, primary)
}

fn compare_entries_with_folder_sizes(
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
    finish_directed_compare(snap, a_idx, b_idx, spec, primary)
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
    let a = &snap.entries[a_idx];
    let b = &snap.entries[b_idx];

    // SPEC §3: Folders first in either direction.
    match (a.is_dir(), b.is_dir()) {
        (true, false) => return Ordering::Less,
        (false, true) => return Ordering::Greater,
        _ => {}
    }

    let name_a = snap.name_slice(a_idx);
    let name_b = snap.name_slice(b_idx);

    let primary = match spec.column {
        SortColumn::Name => natural_cmp_u16(name_a, name_b),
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

    let directed = match spec.direction {
        SortDirection::Ascending => primary,
        SortDirection::Descending => primary.reverse(),
    };

    if directed != Ordering::Equal {
        return directed;
    }

    // Deterministic name tiebreaker (always ascending unless Name descending already applied)
    if spec.column != SortColumn::Name {
        let name_ord = natural_cmp_u16(name_a, name_b);
        if name_ord != Ordering::Equal {
            return name_ord;
        }
    }

    // Exact UTF-16 code-unit tiebreaker for strict total order
    name_a.cmp(name_b)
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

/// Zero-allocation natural sort on UTF-16 code units:
/// - Fast zero-alloc ASCII path when both strings are pure ASCII alphanumerics (`0-9`, `A-Z`, `a-z`),
///   which is strictly order-isomorphic to Windows `StrCmpLogicalW`.
/// - Zero-alloc stack-buffered `StrCmpLogicalW` for strings containing punctuation or non-ASCII
///   code units so the comparator is strictly transitive across all mixed folders.
pub fn natural_cmp_u16(a: &[u16], b: &[u16]) -> Ordering {
    if !a.iter().all(|&c| is_ascii_alnum_u16(c)) || !b.iter().all(|&c| is_ascii_alnum_u16(c)) {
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
}
