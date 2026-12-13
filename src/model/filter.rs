use crate::model::entry::DirSnapshot;
use crate::model::sort::{SortSpec, sort_indices};

#[derive(Clone, Debug, Default)]
pub struct ProjectionStats {
    pub total_visible: usize,
    pub hidden_only_count: usize,
    pub matched_count: usize,
}

struct FilterNeedle {
    needle_chars: Vec<char>,
    ascii_needle: Option<Vec<u8>>,
}

impl FilterNeedle {
    fn new(filter_text: &str) -> Self {
        let trimmed = filter_text.trim();
        let needle_chars: Vec<char> = trimmed.chars().flat_map(|c| c.to_lowercase()).collect();
        let ascii_needle = if needle_chars.iter().all(|c| c.is_ascii()) {
            Some(needle_chars.iter().map(|&c| c as u8).collect())
        } else {
            None
        };
        Self {
            needle_chars,
            ascii_needle,
        }
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.needle_chars.is_empty()
    }

    #[inline]
    fn matches(&self, name: &[u16]) -> bool {
        if let Some(ref an) = self.ascii_needle {
            if name.iter().all(|&u| u < 128) {
                contains_ascii_icase(name, an)
            } else {
                contains_unicode_icase(name, &self.needle_chars)
            }
        } else {
            contains_unicode_icase(name, &self.needle_chars)
        }
    }
}

/// Filter an already-sorted index slice without re-sorting.
pub(crate) fn filter_sorted_indices(
    snap: &DirSnapshot,
    base_sorted: &[u32],
    filter_text: &str,
) -> Vec<u32> {
    let needle = FilterNeedle::new(filter_text);
    if needle.is_empty() {
        return base_sorted.to_vec();
    }
    let mut out = Vec::with_capacity((base_sorted.len() / 8).max(64));
    for &idx in base_sorted {
        if needle.matches(snap.name_slice(idx as usize)) {
            out.push(idx);
        }
    }
    out
}

/// Build filtered & sorted projection indices for `snap`.
pub fn build_projection(
    snap: &DirSnapshot,
    filter_text: &str,
    show_hidden: bool,
    sort: SortSpec,
) -> (Vec<u32>, ProjectionStats) {
    let mut stats = ProjectionStats::default();
    let needle = FilterNeedle::new(filter_text);

    let mut out = Vec::with_capacity(if needle.is_empty() {
        snap.entries.len()
    } else {
        (snap.entries.len() / 8).max(64)
    });

    for (idx, rec) in snap.entries.iter().enumerate() {
        if rec.is_protected_system() {
            continue;
        }
        if rec.is_hidden() && !show_hidden {
            stats.hidden_only_count += 1;
            continue;
        }
        stats.total_visible += 1;

        if needle.is_empty() || needle.matches(snap.name_slice(idx)) {
            out.push(idx as u32);
        }
    }

    stats.matched_count = out.len();
    sort_indices(snap, &mut out, sort);
    (out, stats)
}

#[inline]
fn contains_ascii_icase(haystack: &[u16], needle_lower: &[u8]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.len() < needle_lower.len() {
        return false;
    }
    let first = needle_lower[0];
    let limit = haystack.len() - needle_lower.len();
    'outer: for i in 0..=limit {
        if (haystack[i] as u8).to_ascii_lowercase() != first {
            continue;
        }
        for j in 1..needle_lower.len() {
            if (haystack[i + j] as u8).to_ascii_lowercase() != needle_lower[j] {
                continue 'outer;
            }
        }
        return true;
    }
    false
}

fn contains_unicode_icase(haystack: &[u16], needle_lower: &[char]) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    let hay_lower: Vec<char> = char::decode_utf16(haystack.iter().copied())
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .flat_map(|c| c.to_lowercase())
        .collect();
    if hay_lower.len() < needle_lower.len() {
        return false;
    }
    hay_lower
        .windows(needle_lower.len())
        .any(|w| w == needle_lower)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::{
        EntryRecord, FILE_ATTR_HIDDEN, FILE_ATTR_SYSTEM, compute_ext_offset,
    };
    use crate::model::location::WidePath;
    use crate::model::sort::{SortColumn, SortDirection};
    use std::sync::Arc;

    #[test]
    fn filter_visibility_and_unicode() {
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\T")));
        for (name, attrs) in [
            ("café_report.txt", 0x80),
            ("Café_2.txt", 0x80),
            (".hidden_café", FILE_ATTR_HIDDEN),
            ("sys_café.sys", FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM),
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
        }

        let sort = SortSpec {
            column: SortColumn::Name,
            direction: SortDirection::Ascending,
        };
        let (rows, stats) = build_projection(&snap, "CAFÉ", false, sort);
        assert_eq!(rows.len(), 2);
        assert_eq!(stats.total_visible, 2);
        assert_eq!(stats.hidden_only_count, 1);

        let (rows_h, stats_h) = build_projection(&snap, "café", true, sort);
        assert_eq!(rows_h.len(), 3);
        assert_eq!(stats_h.total_visible, 3);
        assert_eq!(stats_h.hidden_only_count, 0);
    }
}
