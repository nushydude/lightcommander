use crate::model::entry::DirSnapshot;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub enum SortColumn {
    #[default]
    Name,
    DateModified,
    Type,
    Size,
    Folder,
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
pub struct SortSpec {
    pub column: SortColumn,
    pub direction: SortDirection,
}

pub fn sort_indices(snap: &DirSnapshot, indices: &mut [u32], spec: SortSpec) {
    indices.sort_unstable_by(|&ia, &ib| compare_entries(snap, ia as usize, ib as usize, spec));
}

pub fn compare_entries(snap: &DirSnapshot, a_idx: usize, b_idx: usize, spec: SortSpec) -> Ordering {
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
                Ordering::Equal
            } else {
                a.size.cmp(&b.size)
            }
        }
        SortColumn::Type => {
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
        SortColumn::Folder => {
            let dir_a = snap.entry_rel_dir(a_idx);
            let dir_b = snap.entry_rel_dir(b_idx);
            natural_cmp_u16(dir_a, dir_b)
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

#[inline]
fn is_ascii_digit_u16(c: u16) -> bool {
    c >= b'0' as u16 && c <= b'9' as u16
}

/// Zero-allocation natural sort on UTF-16 code units (case-insensitive ASCII + Unicode lowercase,
/// natural numeric runs so `file2` < `file10`).
pub fn natural_cmp_u16(a: &[u16], b: &[u16]) -> Ordering {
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
            // Equal numeric magnitude: more leading zeros sorts later (consistent with StrCmpLogicalW)
            if zeros_a != zeros_b {
                return zeros_b.cmp(&zeros_a);
            }
            continue;
        }

        // Fast ASCII path
        if ca < 128 && cb < 128 {
            let la = (ca as u8).to_ascii_lowercase();
            let lb = (cb as u8).to_ascii_lowercase();
            if la != lb {
                return la.cmp(&lb);
            }
            ia += 1;
            ib += 1;
            continue;
        }

        // Unicode BMP / surrogate pair decode
        let (cha, adv_a) = decode_one_u16(&a[ia..]);
        let (chb, adv_b) = decode_one_u16(&b[ib..]);
        let ord = cha.to_lowercase().cmp(chb.to_lowercase());
        if ord != Ordering::Equal {
            return ord;
        }
        ia += adv_a;
        ib += adv_b;
    }

    a.len().saturating_sub(ia).cmp(&b.len().saturating_sub(ib))
}

#[inline]
fn decode_one_u16(slice: &[u16]) -> (char, usize) {
    let w0 = slice[0];
    if (0xD800..=0xDBFF).contains(&w0) && slice.len() >= 2 {
        let w1 = slice[1];
        if (0xDC00..=0xDFFF).contains(&w1) {
            let cp = 0x10000 + (((w0 as u32 - 0xD800) << 10) | (w1 as u32 - 0xDC00));
            if let Some(c) = char::from_u32(cp) {
                return (c, 2);
            }
        }
    }
    (char::from_u32(w0 as u32).unwrap_or('\u{FFFD}'), 1)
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
}
