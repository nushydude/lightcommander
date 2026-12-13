use crate::model::entry::DirSnapshot;
use crate::model::sort::{SortSpec, sort_indices};
use regex_lite::{Regex, RegexBuilder};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMatchMode {
    Literal,
    Wildcard,
    Regex,
}

#[derive(Clone, Debug, Default)]
pub struct ProjectionStats {
    pub total_visible: usize,
    pub hidden_only_count: usize,
    pub matched_count: usize,
}

#[derive(Clone, Debug)]
enum QueryMatcher {
    Empty,
    Literal {
        needle_chars: Vec<char>,
        ascii_needle: Option<Vec<u8>>,
    },
    Wildcard {
        pattern_chars: Vec<char>,
        ascii_pattern: Option<Vec<u8>>,
    },
    Regex(Regex),
}

#[derive(Clone, Debug)]
pub struct CompiledQuery {
    raw: String,
    mode: SearchMatchMode,
    matcher: QueryMatcher,
}

impl CompiledQuery {
    pub fn empty() -> Self {
        Self {
            raw: String::new(),
            mode: SearchMatchMode::Literal,
            matcher: QueryMatcher::Empty,
        }
    }

    pub fn compile(pattern: &str, use_regex: bool) -> Result<Self, String> {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            return Ok(Self {
                raw: String::new(),
                mode: if use_regex {
                    SearchMatchMode::Regex
                } else {
                    SearchMatchMode::Literal
                },
                matcher: QueryMatcher::Empty,
            });
        }

        if use_regex {
            let re = RegexBuilder::new(trimmed)
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("Invalid regular expression: {e}"))?;
            return Ok(Self {
                raw: trimmed.to_string(),
                mode: SearchMatchMode::Regex,
                matcher: QueryMatcher::Regex(re),
            });
        }

        let chars_lower: Vec<char> = trimmed.chars().flat_map(|c| c.to_lowercase()).collect();
        let ascii_lower = if chars_lower.iter().all(|c| c.is_ascii()) {
            Some(chars_lower.iter().map(|&c| c as u8).collect())
        } else {
            None
        };

        if trimmed.contains('*') || trimmed.contains('?') {
            Ok(Self {
                raw: trimmed.to_string(),
                mode: SearchMatchMode::Wildcard,
                matcher: QueryMatcher::Wildcard {
                    pattern_chars: chars_lower,
                    ascii_pattern: ascii_lower,
                },
            })
        } else {
            Ok(Self {
                raw: trimmed.to_string(),
                mode: SearchMatchMode::Literal,
                matcher: QueryMatcher::Literal {
                    needle_chars: chars_lower,
                    ascii_needle: ascii_lower,
                },
            })
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        matches!(self.matcher, QueryMatcher::Empty)
    }

    #[inline]
    pub fn mode(&self) -> SearchMatchMode {
        self.mode
    }

    #[inline]
    pub fn raw_pattern(&self) -> &str {
        &self.raw
    }

    #[inline]
    pub fn matches(&self, name: &[u16]) -> bool {
        match &self.matcher {
            QueryMatcher::Empty => true,
            QueryMatcher::Literal {
                needle_chars,
                ascii_needle,
            } => {
                if let Some(an) = ascii_needle {
                    if name.iter().all(|&u| u < 128) {
                        contains_ascii_icase(name, an)
                    } else {
                        contains_unicode_icase(name, needle_chars)
                    }
                } else {
                    contains_unicode_icase(name, needle_chars)
                }
            }
            QueryMatcher::Wildcard {
                pattern_chars,
                ascii_pattern,
            } => {
                if let Some(ap) = ascii_pattern {
                    if name.iter().all(|&u| u < 128) {
                        wildcard_match_ascii_icase(name, ap)
                    } else {
                        wildcard_match_unicode_icase(name, pattern_chars)
                    }
                } else {
                    wildcard_match_unicode_icase(name, pattern_chars)
                }
            }
            QueryMatcher::Regex(re) => {
                let mut ascii_buf = [0u8; 260];
                if name.len() <= ascii_buf.len() && name.iter().all(|&u| u < 128) {
                    for (dst, &src) in ascii_buf.iter_mut().zip(name.iter()) {
                        *dst = src as u8;
                    }
                    std::str::from_utf8(&ascii_buf[..name.len()]).is_ok_and(|s| re.is_match(s))
                } else {
                    let s = String::from_utf16_lossy(name);
                    re.is_match(&s)
                }
            }
        }
    }
}

/// Filter an already-sorted index slice without re-sorting using a compiled query.
pub(crate) fn filter_sorted_indices_query(
    snap: &DirSnapshot,
    base_sorted: &[u32],
    query: &CompiledQuery,
) -> Vec<u32> {
    if query.is_empty() {
        return base_sorted.to_vec();
    }
    let mut out = Vec::with_capacity((base_sorted.len() / 8).max(64));
    for &idx in base_sorted {
        if query.matches(snap.name_slice(idx as usize)) {
            out.push(idx);
        }
    }
    out
}

/// Filter an already-sorted index slice without re-sorting (literal/wildcard mode).
#[allow(dead_code)]
pub(crate) fn filter_sorted_indices(
    snap: &DirSnapshot,
    base_sorted: &[u32],
    filter_text: &str,
) -> Vec<u32> {
    let query =
        CompiledQuery::compile(filter_text, false).unwrap_or_else(|_| CompiledQuery::empty());
    filter_sorted_indices_query(snap, base_sorted, &query)
}

/// Build filtered & sorted projection indices for `snap` using a compiled query.
pub fn build_projection_query(
    snap: &DirSnapshot,
    query: &CompiledQuery,
    show_hidden: bool,
    sort: SortSpec,
) -> (Vec<u32>, ProjectionStats) {
    let mut stats = ProjectionStats::default();

    let mut out = Vec::with_capacity(if query.is_empty() {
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

        if query.is_empty() || query.matches(snap.name_slice(idx)) {
            out.push(idx as u32);
        }
    }

    stats.matched_count = out.len();
    sort_indices(snap, &mut out, sort);
    (out, stats)
}

/// Build filtered projection indices for an entry sub-range without sorting (for streaming batches).
pub fn build_projection_range_query(
    snap: &DirSnapshot,
    range: std::ops::Range<usize>,
    query: &CompiledQuery,
    show_hidden: bool,
) -> (Vec<u32>, ProjectionStats) {
    let mut stats = ProjectionStats::default();
    let mut out = Vec::new();
    for idx in range {
        let rec = &snap.entries[idx];
        if rec.is_protected_system() {
            continue;
        }
        if rec.is_hidden() && !show_hidden {
            stats.hidden_only_count += 1;
            continue;
        }
        stats.total_visible += 1;
        if query.is_empty() || query.matches(snap.name_slice(idx)) {
            out.push(idx as u32);
        }
    }
    stats.matched_count = out.len();
    (out, stats)
}

/// Build filtered & sorted projection indices for `snap` (literal/wildcard mode).
pub fn build_projection(
    snap: &DirSnapshot,
    filter_text: &str,
    show_hidden: bool,
    sort: SortSpec,
) -> (Vec<u32>, ProjectionStats) {
    let query =
        CompiledQuery::compile(filter_text, false).unwrap_or_else(|_| CompiledQuery::empty());
    build_projection_query(snap, &query, show_hidden, sort)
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

#[inline]
fn wildcard_match_ascii_icase(haystack: &[u16], pat_lower: &[u8]) -> bool {
    let (mut hi, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_hi = 0usize;

    while hi < haystack.len() {
        if pi < pat_lower.len()
            && (pat_lower[pi] == b'?' || (haystack[hi] as u8).to_ascii_lowercase() == pat_lower[pi])
        {
            hi += 1;
            pi += 1;
        } else if pi < pat_lower.len() && pat_lower[pi] == b'*' {
            star_pi = Some(pi);
            star_hi = hi;
            pi += 1;
        } else if let Some(sp) = star_pi {
            star_hi += 1;
            hi = star_hi;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < pat_lower.len() && pat_lower[pi] == b'*' {
        pi += 1;
    }
    pi == pat_lower.len()
}

fn wildcard_match_unicode_icase(haystack: &[u16], pat_lower: &[char]) -> bool {
    let hay_lower: Vec<char> = char::decode_utf16(haystack.iter().copied())
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .flat_map(|c| c.to_lowercase())
        .collect();
    let (mut hi, mut pi) = (0usize, 0usize);
    let mut star_pi: Option<usize> = None;
    let mut star_hi = 0usize;

    while hi < hay_lower.len() {
        if pi < pat_lower.len() && (pat_lower[pi] == '?' || hay_lower[hi] == pat_lower[pi]) {
            hi += 1;
            pi += 1;
        } else if pi < pat_lower.len() && pat_lower[pi] == '*' {
            star_pi = Some(pi);
            star_hi = hi;
            pi += 1;
        } else if let Some(sp) = star_pi {
            star_hi += 1;
            hi = star_hi;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < pat_lower.len() && pat_lower[pi] == '*' {
        pi += 1;
    }
    pi == pat_lower.len()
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

    fn u16s(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn compiled_query_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<CompiledQuery>();
    }

    #[test]
    fn filter_visibility_and_unicode() {
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\T")));
        for (name, attrs) in [
            ("café_report.txt", 0x80),
            ("Café_2.txt", 0x80),
            (".hidden_café", FILE_ATTR_HIDDEN),
            ("sys_café.sys", FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM),
        ] {
            let u = u16s(name);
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

    #[test]
    fn wildcard_matching_ascii_unicode_and_adversarial() {
        let q = CompiledQuery::compile("*.png", false).unwrap();
        assert_eq!(q.mode(), SearchMatchMode::Wildcard);
        assert!(!q.is_empty());
        assert_eq!(q.raw_pattern(), "*.png");
        assert!(q.matches(&u16s("photo.png")));
        assert!(q.matches(&u16s("PHOTO.PNG")));
        assert!(q.matches(&u16s(".png")));
        assert!(!q.matches(&u16s("photo.png.bak")));
        assert!(!q.matches(&u16s("png")));

        let q_single = CompiledQuery::compile("a?c.txt", false).unwrap();
        assert_eq!(q_single.mode(), SearchMatchMode::Wildcard);
        assert!(q_single.matches(&u16s("AbC.TXT")));
        assert!(q_single.matches(&u16s("a1c.txt")));
        assert!(!q_single.matches(&u16s("ac.txt")));
        assert!(!q_single.matches(&u16s("abdc.txt")));

        let q_uni = CompiledQuery::compile("caf?_*.txt", false).unwrap();
        assert!(q_uni.matches(&u16s("CAFÉ_report.txt")));
        assert!(!q_uni.matches(&u16s("caf_report.txt")));

        // Adversarial repeated stars finish instantly without catastrophic backtracking
        let q_adv = CompiledQuery::compile("*a*a*a*a*a*a*b", false).unwrap();
        assert!(!q_adv.matches(&u16s(&"a".repeat(200))));
        assert!(q_adv.matches(&u16s(&format!("{}b", "a".repeat(200)))));
    }

    #[test]
    fn regex_matching_valid_and_invalid() {
        let q = CompiledQuery::compile(r"^img_\d+\.(png|jpe?g)$", true).unwrap();
        assert_eq!(q.mode(), SearchMatchMode::Regex);
        assert!(!q.is_empty());
        assert!(q.matches(&u16s("img_0042.PNG")));
        assert!(q.matches(&u16s("IMG_7.jpeg")));
        assert!(!q.matches(&u16s("img_abc.png")));
        assert!(!q.matches(&u16s("prefix_img_1.png")));

        let q_uni = CompiledQuery::compile(r"café_\d+", true).unwrap();
        assert!(q_uni.matches(&u16s("my_café_99.txt")));

        let err = CompiledQuery::compile(r"[unclosed", true).unwrap_err();
        assert!(!err.is_empty());

        // Empty query in regex mode is valid and matches everything
        let q_empty = CompiledQuery::compile("   ", true).unwrap();
        assert!(q_empty.is_empty());
        assert!(q_empty.matches(&u16s("anything.bin")));
    }

    #[test]
    fn filter_sorted_indices_and_projection_support_wildcards_and_regex() {
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"D:\")));
        for name in ["hero.png", "icon.PNG", "notes.txt", "screenshot_01.png"] {
            let u = u16s(name);
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend_from_slice(&u);
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: u.len() as u16,
                ext_offset: compute_ext_offset(&u, false),
                attrs: 0x20,
                reparse_tag: 0,
                size: 10,
                modified_ft: 1,
            });
        }

        let sort = SortSpec::default();
        let (base, _) = build_projection(&snap, "", true, sort);
        assert_eq!(base.len(), 4);

        let png_rows = filter_sorted_indices(&snap, &base, "*.png");
        assert_eq!(png_rows.len(), 3);

        let re_q = CompiledQuery::compile(r"_\d+\.png$", true).unwrap();
        let re_rows = filter_sorted_indices_query(&snap, &base, &re_q);
        assert_eq!(re_rows.len(), 1);
        assert_eq!(
            String::from_utf16_lossy(snap.name_slice(re_rows[0] as usize)),
            "screenshot_01.png"
        );

        let (proj_rows, stats) = build_projection_query(&snap, &re_q, true, sort);
        assert_eq!(proj_rows, re_rows);
        assert_eq!(stats.total_visible, 4);
        assert_eq!(stats.matched_count, 1);

        let (range_rows, range_stats) = build_projection_range_query(&snap, 0..4, &re_q, true);
        assert_eq!(range_rows, re_rows);
        assert_eq!(range_stats.total_visible, 4);
        assert_eq!(range_stats.matched_count, 1);
    }
}
