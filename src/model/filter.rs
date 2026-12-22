use crate::model::entry::{DirSnapshot, EntryKey};
use crate::model::sort::{SortColumn, SortContext, SortSpec, sort_indices_cancellable};
use regex_lite::{Regex, RegexBuilder};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchMatchMode {
    Literal,
    Wildcard,
    Regex,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TypeFilter {
    #[default]
    Any,
    DirsOnly,
    FilesOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SizeOp {
    Gt,
    Ge,
    Lt,
    Le,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizePredicate {
    pub op: SizeOp,
    pub bytes: u64,
}

impl SizePredicate {
    #[inline]
    pub fn matches(self, size: u64) -> bool {
        match self.op {
            SizeOp::Gt => size > self.bytes,
            SizeOp::Ge => size >= self.bytes,
            SizeOp::Lt => size < self.bytes,
            SizeOp::Le => size <= self.bytes,
        }
    }
}

/// What a list of rows was made for. If the tab wants something else, it must be made again.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectionInputs {
    pub sort: SortSpec,
    pub filter: String,
    pub use_regex: bool,
    pub show_hidden: bool,
    pub show_protected: bool,
    /// Sorted by size with calculated folder sizes, which can be forgotten later.
    pub by_folder_sizes: bool,
}

impl ProjectionInputs {
    pub fn new(
        query: &CompiledQuery,
        show_hidden: bool,
        show_protected: bool,
        sort: SortSpec,
        folder_sizes: Option<&HashMap<EntryKey, u64>>,
    ) -> Self {
        Self {
            sort,
            filter: query.raw_pattern().to_string(),
            use_regex: !query.is_empty() && query.mode() == SearchMatchMode::Regex,
            show_hidden,
            show_protected,
            by_folder_sizes: sort.column == SortColumn::Size
                && folder_sizes.is_some_and(|sizes| !sizes.is_empty()),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ProjectionStats {
    pub total_visible: usize,
    pub hidden_only_count: usize,
    pub matched_count: usize,
    /// `None` if the rows are not known to match any settings, such as while they are arriving.
    pub made_for: Option<ProjectionInputs>,
}

#[derive(Clone, Debug)]
enum SingleMatcher {
    Literal {
        needle_chars: Vec<char>,
        ascii_needle: Option<Vec<u8>>,
    },
    Wildcard {
        pattern_chars: Vec<char>,
        ascii_pattern: Option<Vec<u8>>,
    },
}

impl SingleMatcher {
    fn from_term(term: &str) -> Self {
        let chars_lower: Vec<char> = term.chars().flat_map(|c| c.to_lowercase()).collect();
        let ascii_lower = if chars_lower.iter().all(|c| c.is_ascii()) {
            Some(chars_lower.iter().map(|&c| c as u8).collect())
        } else {
            None
        };
        if term.contains('*') || term.contains('?') {
            Self::Wildcard {
                pattern_chars: chars_lower,
                ascii_pattern: ascii_lower,
            }
        } else {
            Self::Literal {
                needle_chars: chars_lower,
                ascii_needle: ascii_lower,
            }
        }
    }

    #[inline]
    fn matches(&self, name: &[u16]) -> bool {
        match self {
            Self::Literal {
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
            Self::Wildcard {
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
        }
    }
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
    MultiMask(Vec<SingleMatcher>),
    Regex(Regex),
}

#[derive(Clone, Debug)]
pub struct CompiledQuery {
    raw: String,
    #[allow(dead_code)]
    name_raw: String,
    mode: SearchMatchMode,
    matcher: QueryMatcher,
    type_filter: TypeFilter,
    size_filters: Vec<SizePredicate>,
}

impl CompiledQuery {
    pub fn empty() -> Self {
        Self {
            raw: String::new(),
            name_raw: String::new(),
            mode: SearchMatchMode::Literal,
            matcher: QueryMatcher::Empty,
            type_filter: TypeFilter::Any,
            size_filters: Vec::new(),
        }
    }

    pub fn compile(pattern: &str, use_regex: bool) -> Result<Self, String> {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            return Ok(Self {
                raw: String::new(),
                name_raw: String::new(),
                mode: if use_regex {
                    SearchMatchMode::Regex
                } else {
                    SearchMatchMode::Literal
                },
                matcher: QueryMatcher::Empty,
                type_filter: TypeFilter::Any,
                size_filters: Vec::new(),
            });
        }

        if use_regex {
            let re = RegexBuilder::new(trimmed)
                .case_insensitive(true)
                .build()
                .map_err(|e| format!("Invalid regular expression: {e}"))?;
            return Ok(Self {
                raw: trimmed.to_string(),
                name_raw: trimmed.to_string(),
                mode: SearchMatchMode::Regex,
                matcher: QueryMatcher::Regex(re),
                type_filter: TypeFilter::Any,
                size_filters: Vec::new(),
            });
        }

        let (type_filter, size_filters, name_pattern) = split_power_tokens(trimmed);
        if name_pattern.is_empty() {
            return Ok(Self {
                raw: trimmed.to_string(),
                name_raw: String::new(),
                mode: SearchMatchMode::Literal,
                matcher: QueryMatcher::Empty,
                type_filter,
                size_filters,
            });
        }

        if name_pattern.contains(';') {
            let parts: Vec<SingleMatcher> = name_pattern
                .split(';')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(SingleMatcher::from_term)
                .collect();
            if parts.is_empty() {
                return Ok(Self {
                    raw: trimmed.to_string(),
                    name_raw: String::new(),
                    mode: SearchMatchMode::Literal,
                    matcher: QueryMatcher::Empty,
                    type_filter,
                    size_filters,
                });
            }
            if parts.len() == 1 {
                let single = parts.into_iter().next().unwrap();
                let (mode, matcher) = match single {
                    SingleMatcher::Literal {
                        needle_chars,
                        ascii_needle,
                    } => (
                        SearchMatchMode::Literal,
                        QueryMatcher::Literal {
                            needle_chars,
                            ascii_needle,
                        },
                    ),
                    SingleMatcher::Wildcard {
                        pattern_chars,
                        ascii_pattern,
                    } => (
                        SearchMatchMode::Wildcard,
                        QueryMatcher::Wildcard {
                            pattern_chars,
                            ascii_pattern,
                        },
                    ),
                };
                return Ok(Self {
                    raw: trimmed.to_string(),
                    name_raw: name_pattern,
                    mode,
                    matcher,
                    type_filter,
                    size_filters,
                });
            }
            let any_wild = parts
                .iter()
                .any(|m| matches!(m, SingleMatcher::Wildcard { .. }));
            return Ok(Self {
                raw: trimmed.to_string(),
                name_raw: name_pattern,
                mode: if any_wild {
                    SearchMatchMode::Wildcard
                } else {
                    SearchMatchMode::Literal
                },
                matcher: QueryMatcher::MultiMask(parts),
                type_filter,
                size_filters,
            });
        }

        let chars_lower: Vec<char> = name_pattern
            .chars()
            .flat_map(|c| c.to_lowercase())
            .collect();
        let ascii_lower = if chars_lower.iter().all(|c| c.is_ascii()) {
            Some(chars_lower.iter().map(|&c| c as u8).collect())
        } else {
            None
        };

        if name_pattern.contains('*') || name_pattern.contains('?') {
            Ok(Self {
                raw: trimmed.to_string(),
                name_raw: name_pattern,
                mode: SearchMatchMode::Wildcard,
                matcher: QueryMatcher::Wildcard {
                    pattern_chars: chars_lower,
                    ascii_pattern: ascii_lower,
                },
                type_filter,
                size_filters,
            })
        } else {
            Ok(Self {
                raw: trimmed.to_string(),
                name_raw: name_pattern,
                mode: SearchMatchMode::Literal,
                matcher: QueryMatcher::Literal {
                    needle_chars: chars_lower,
                    ascii_needle: ascii_lower,
                },
                type_filter,
                size_filters,
            })
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        matches!(self.matcher, QueryMatcher::Empty)
            && self.type_filter == TypeFilter::Any
            && self.size_filters.is_empty()
    }

    #[inline]
    pub fn mode(&self) -> SearchMatchMode {
        self.mode
    }

    #[inline]
    pub fn matcher_cost_multiplier(&self) -> usize {
        match &self.matcher {
            QueryMatcher::MultiMask(parts) => parts.len().max(1),
            _ => 1,
        }
    }

    #[inline]
    pub fn raw_pattern(&self) -> &str {
        &self.raw
    }

    /// Name-only portion of the pattern (with `dir:`/`file:`/size tokens stripped).
    #[inline]
    #[allow(dead_code)]
    pub fn name_pattern(&self) -> &str {
        &self.name_raw
    }

    #[inline]
    #[allow(dead_code)]
    pub fn type_filter(&self) -> TypeFilter {
        self.type_filter
    }

    #[inline]
    #[allow(dead_code)]
    pub fn size_filters(&self) -> &[SizePredicate] {
        &self.size_filters
    }

    #[inline]
    #[allow(dead_code)]
    pub fn has_entry_predicates(&self) -> bool {
        self.type_filter != TypeFilter::Any || !self.size_filters.is_empty()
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
            QueryMatcher::MultiMask(parts) => parts.iter().any(|p| p.matches(name)),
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

    #[inline]
    pub fn matches_entry(&self, name: &[u16], is_dir: bool, size: u64) -> bool {
        match self.type_filter {
            TypeFilter::Any => {}
            TypeFilter::DirsOnly if !is_dir => return false,
            TypeFilter::FilesOnly if is_dir => return false,
            _ => {}
        }
        if !self.size_filters.is_empty() {
            if is_dir {
                return false;
            }
            if !self.size_filters.iter().all(|p| p.matches(size)) {
                return false;
            }
        }
        self.matches(name)
    }
}

fn split_power_tokens(trimmed: &str) -> (TypeFilter, Vec<SizePredicate>, String) {
    let mut type_filter = TypeFilter::Any;
    let mut size_filters = Vec::new();
    let mut kept_tokens: Vec<&str> = Vec::new();
    let mut saw_predicate = false;

    for tok in trimmed.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        if lower == "dir:" || lower == "folder:" {
            type_filter = TypeFilter::DirsOnly;
            saw_predicate = true;
            continue;
        }
        if lower == "file:" {
            type_filter = TypeFilter::FilesOnly;
            saw_predicate = true;
            continue;
        }
        if let Some(rest) =
            strip_prefix_icase(tok, "dir:").or_else(|| strip_prefix_icase(tok, "folder:"))
        {
            type_filter = TypeFilter::DirsOnly;
            saw_predicate = true;
            if !rest.is_empty() {
                kept_tokens.push(rest);
            }
            continue;
        }
        if let Some(rest) = strip_prefix_icase(tok, "file:") {
            type_filter = TypeFilter::FilesOnly;
            saw_predicate = true;
            if !rest.is_empty() {
                kept_tokens.push(rest);
            }
            continue;
        }
        if let Some(pred) = parse_size_predicate(tok) {
            size_filters.push(pred);
            saw_predicate = true;
            continue;
        }
        kept_tokens.push(tok);
    }

    if !saw_predicate {
        (TypeFilter::Any, Vec::new(), trimmed.to_string())
    } else {
        (type_filter, size_filters, kept_tokens.join(" "))
    }
}

fn strip_prefix_icase<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_size_predicate(tok: &str) -> Option<SizePredicate> {
    let (op, rest) = if let Some(r) = tok.strip_prefix(">=") {
        (SizeOp::Ge, r)
    } else if let Some(r) = tok.strip_prefix("<=") {
        (SizeOp::Le, r)
    } else if let Some(r) = tok.strip_prefix('>') {
        (SizeOp::Gt, r)
    } else {
        (SizeOp::Lt, tok.strip_prefix('<')?)
    };
    if rest.is_empty() {
        return None;
    }
    let split_idx = rest
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(rest.len());
    let num_str = &rest[..split_idx];
    let unit_str = &rest[split_idx..];
    if num_str.is_empty() || !num_str.bytes().any(|b| b.is_ascii_digit()) {
        return None;
    }
    let val: f64 = num_str.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let mult: u64 = match unit_str.to_ascii_lowercase().as_str() {
        "" | "b" => 1,
        "k" | "kb" | "kib" => 1024,
        "m" | "mb" | "mib" => 1024 * 1024,
        "g" | "gb" | "gib" => 1024 * 1024 * 1024,
        "t" | "tb" | "tib" => 1024 * 1024 * 1024 * 1024,
        _ => return None,
    };
    let bytes = (val * mult as f64).round().clamp(0.0, u64::MAX as f64) as u64;
    Some(SizePredicate { op, bytes })
}

/// Maximum cached-snapshot entries to filter synchronously on the UI thread for each query class.
/// Beyond these thresholds (or when pruning a very large selection), cached filtering offloads to
/// the latest-slot projection worker without re-sorting so `WM_NULL` stays well below 50 ms.
pub const INLINE_FILTER_LITERAL_MAX_ENTRIES: usize = 24_000;
pub const INLINE_FILTER_WILDCARD_MAX_ENTRIES: usize = 16_000;
pub const INLINE_FILTER_REGEX_MAX_ENTRIES: usize = 4_000;
pub const INLINE_FILTER_MAX_SELECTED: usize = 8_000;
pub const INLINE_FILTER_REGEX_MAX_SELECTED: usize = 4_000;

/// Returns `true` when filtering a cached `base_sorted` snapshot can safely run synchronously on
/// the UI thread without risking a >50 ms frame stall.
pub fn should_filter_cached_inline(
    entry_count: usize,
    query: &CompiledQuery,
    selected_count: usize,
) -> bool {
    if query.is_empty() {
        return true;
    }
    let effective_entries = entry_count.saturating_mul(query.matcher_cost_multiplier());
    match query.mode() {
        SearchMatchMode::Regex => {
            effective_entries <= INLINE_FILTER_REGEX_MAX_ENTRIES
                && selected_count <= INLINE_FILTER_REGEX_MAX_SELECTED
        }
        SearchMatchMode::Wildcard => {
            effective_entries <= INLINE_FILTER_WILDCARD_MAX_ENTRIES
                && selected_count <= INLINE_FILTER_MAX_SELECTED
        }
        SearchMatchMode::Literal => {
            effective_entries <= INLINE_FILTER_LITERAL_MAX_ENTRIES
                && selected_count <= INLINE_FILTER_MAX_SELECTED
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
        let i = idx as usize;
        let rec = &snap.entries[i];
        if query.matches_entry(snap.name_slice(i), rec.is_dir(), rec.size) {
            out.push(idx);
        }
    }
    out
}

/// Cancellable variant of `filter_sorted_indices_query` for background projection workers.
/// Checks `cancel` periodically so stale regex/large-folder scans abort promptly on the next keystroke.
pub(crate) fn filter_sorted_indices_query_cancellable(
    snap: &DirSnapshot,
    base_sorted: &[u32],
    query: &CompiledQuery,
    cancel: &AtomicBool,
) -> Option<Vec<u32>> {
    if cancel.load(Ordering::Acquire) {
        return None;
    }
    if query.is_empty() {
        return Some(base_sorted.to_vec());
    }
    let mut out = Vec::with_capacity((base_sorted.len() / 8).max(64));
    for (step, &idx) in base_sorted.iter().enumerate() {
        if (step & 2047) == 0 && cancel.load(Ordering::Acquire) {
            return None;
        }
        let i = idx as usize;
        let rec = &snap.entries[i];
        if query.matches_entry(snap.name_slice(i), rec.is_dir(), rec.size) {
            out.push(idx);
        }
    }
    Some(out)
}

/// Prunes `selected_keys` to entries present in `ordered_indices`.
/// `listing_changed` says that the selection may come from another listing of the folder, so it can
/// name deleted items. Otherwise nothing can be missing while no visible entry is filtered out
/// (`ordered_indices.len() == total_visible`), and the O(N) pass is skipped completely.
pub(crate) fn prune_selected_keys_to_visible(
    snap: &DirSnapshot,
    ordered_indices: &[u32],
    total_visible: usize,
    listing_changed: bool,
    selected_keys: &mut HashSet<EntryKey>,
) {
    if selected_keys.is_empty() || (!listing_changed && ordered_indices.len() == total_visible) {
        return;
    }
    // Usually every item is still there, which ends the pass at the last selected row.
    let all_present = ordered_indices
        .iter()
        .filter(|&&ei| snap.is_idx_in_key_set(ei as usize, selected_keys))
        .nth(selected_keys.len() - 1)
        .is_some();
    if all_present {
        return;
    }
    let mut visible_sel = HashSet::with_capacity(selected_keys.len().min(ordered_indices.len()));
    for &ei in ordered_indices {
        let idx = ei as usize;
        if snap.is_idx_in_key_set(idx, selected_keys) {
            visible_sel.insert(snap.entry_key(idx));
        }
    }
    *selected_keys = visible_sel;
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
    show_protected_system: bool,
    sort: SortSpec,
) -> (Vec<u32>, ProjectionStats) {
    build_projection_query_with_context(
        snap,
        query,
        show_hidden,
        show_protected_system,
        sort,
        SortContext::default(),
        &AtomicBool::new(false),
    )
    .unwrap_or_default()
}

/// Build filtered & sorted projection indices with optional folder-size & type-name sort context.
/// Returns `None` when `cancel` was set before the work finished.
pub fn build_projection_query_with_context(
    snap: &DirSnapshot,
    query: &CompiledQuery,
    show_hidden: bool,
    show_protected_system: bool,
    sort: SortSpec,
    sort_ctx: SortContext<'_>,
    cancel: &AtomicBool,
) -> Option<(Vec<u32>, ProjectionStats)> {
    let mut stats = ProjectionStats {
        made_for: Some(ProjectionInputs::new(
            query,
            show_hidden,
            show_protected_system,
            sort,
            sort_ctx.folder_sizes,
        )),
        ..Default::default()
    };

    let mut out = Vec::with_capacity(if query.is_empty() {
        snap.entries.len()
    } else {
        (snap.entries.len() / 8).max(64)
    });

    for (idx, rec) in snap.entries.iter().enumerate() {
        if (idx & 2047) == 0 && cancel.load(Ordering::Acquire) {
            return None;
        }
        if rec.is_protected_system() {
            if !show_protected_system {
                continue;
            }
        } else if rec.is_hidden() && !show_hidden {
            stats.hidden_only_count += 1;
            continue;
        }
        stats.total_visible += 1;

        if query.is_empty() || query.matches_entry(snap.name_slice(idx), rec.is_dir(), rec.size) {
            out.push(idx as u32);
        }
    }

    stats.matched_count = out.len();
    sort_indices_cancellable(snap, &mut out, sort, sort_ctx, cancel).then_some((out, stats))
}

/// Build filtered projection indices for an entry sub-range without sorting (for streaming batches).
pub fn build_projection_range_query(
    snap: &DirSnapshot,
    range: std::ops::Range<usize>,
    query: &CompiledQuery,
    show_hidden: bool,
    show_protected_system: bool,
) -> (Vec<u32>, ProjectionStats) {
    let mut stats = ProjectionStats::default();
    let mut out = Vec::new();
    for idx in range {
        let rec = &snap.entries[idx];
        if rec.is_protected_system() {
            if !show_protected_system {
                continue;
            }
        } else if rec.is_hidden() && !show_hidden {
            stats.hidden_only_count += 1;
            continue;
        }
        stats.total_visible += 1;
        if query.is_empty() || query.matches_entry(snap.name_slice(idx), rec.is_dir(), rec.size) {
            out.push(idx as u32);
        }
    }
    stats.matched_count = out.len();
    (out, stats)
}

/// Build filtered & sorted projection indices for `snap` (literal/wildcard mode, protected OS hidden).
#[allow(dead_code)]
pub fn build_projection(
    snap: &DirSnapshot,
    filter_text: &str,
    show_hidden: bool,
    sort: SortSpec,
) -> (Vec<u32>, ProjectionStats) {
    let query =
        CompiledQuery::compile(filter_text, false).unwrap_or_else(|_| CompiledQuery::empty());
    build_projection_query(snap, &query, show_hidden, false, sort)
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

        let (proj_rows, stats) = build_projection_query(&snap, &re_q, true, false, sort);
        assert_eq!(proj_rows, re_rows);
        assert_eq!(stats.total_visible, 4);
        assert_eq!(stats.matched_count, 1);

        let (range_rows, range_stats) =
            build_projection_range_query(&snap, 0..4, &re_q, true, false);
        assert_eq!(range_rows, re_rows);
        assert_eq!(range_stats.total_visible, 4);
        assert_eq!(range_stats.matched_count, 1);
    }

    #[test]
    fn power_filter_tokens_and_protected_system_visibility() {
        use crate::model::entry::FILE_ATTR_DIRECTORY;

        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\T")));
        for (name, attrs, size) in [
            ("photos", FILE_ATTR_DIRECTORY, 0),
            ("a.png", 0x20, 500),
            ("b.jpg", 0x20, 2 * 1024 * 1024),
            ("c.txt", 0x20, 15 * 1024 * 1024),
            ("desktop.ini", FILE_ATTR_HIDDEN | FILE_ATTR_SYSTEM, 128),
        ] {
            let u = u16s(name);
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

        let sort = SortSpec::default();
        // Semicolon multi-mask
        let q_multi = CompiledQuery::compile("*.png;*.jpg", false).unwrap();
        let (rows, _) = build_projection_query(&snap, &q_multi, true, false, sort);
        assert_eq!(rows.len(), 2);

        // dir: token
        let q_dir = CompiledQuery::compile("dir:", false).unwrap();
        assert!(!q_dir.is_empty());
        let (rows, _) = build_projection_query(&snap, &q_dir, true, false, sort);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            String::from_utf16_lossy(snap.name_slice(rows[0] as usize)),
            "photos"
        );

        // file: + size predicate (>1MB)
        let q_big = CompiledQuery::compile("file: >1MB", false).unwrap();
        let (rows, _) = build_projection_query(&snap, &q_big, true, false, sort);
        assert_eq!(rows.len(), 2);

        // Size range (>=1MB <=10MB)
        let q_mid = CompiledQuery::compile(">=1MB <=10MB", false).unwrap();
        let (rows, _) = build_projection_query(&snap, &q_mid, true, false, sort);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            String::from_utf16_lossy(snap.name_slice(rows[0] as usize)),
            "b.jpg"
        );

        // <1KB matches only tiny files, not directories (which have size 0)
        let q_small = CompiledQuery::compile("<1KB", false).unwrap();
        let (rows, _) = build_projection_query(&snap, &q_small, true, false, sort);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            String::from_utf16_lossy(snap.name_slice(rows[0] as usize)),
            "a.png"
        );

        // show_protected_system = true reveals desktop.ini
        let empty = CompiledQuery::empty();
        let (rows_no_sys, _) = build_projection_query(&snap, &empty, true, false, sort);
        assert_eq!(rows_no_sys.len(), 4);
        let (rows_with_sys, _) = build_projection_query(&snap, &empty, true, true, sort);
        assert_eq!(rows_with_sys.len(), 5);
    }

    #[test]
    fn inline_filter_threshold_keeps_simple_filters_inline_and_offloads_expensive_cases() {
        let empty = CompiledQuery::empty();
        let literal = CompiledQuery::compile("report", false).unwrap();
        let wildcard = CompiledQuery::compile("*.pdf", false).unwrap();
        let regex = CompiledQuery::compile(r"(?:report|invoice)[_-]?\d{4}\.pdf$", true).unwrap();

        // Empty query always stays inline regardless of folder/selection size
        assert!(should_filter_cached_inline(100_000, &empty, 50_000));

        // Moderate folders stay inline for literal & wildcard
        assert!(should_filter_cached_inline(5_000, &literal, 100));
        assert!(should_filter_cached_inline(5_000, &wildcard, 100));
        assert!(should_filter_cached_inline(2_000, &regex, 100));

        // Near-cap folders and regex/large-selection stress cases offload
        assert!(!should_filter_cached_inline(50_000, &literal, 0));
        assert!(!should_filter_cached_inline(20_000, &wildcard, 0));
        assert!(!should_filter_cached_inline(10_000, &regex, 0));
        assert!(!should_filter_cached_inline(1_000, &literal, 10_000));
        assert!(!should_filter_cached_inline(1_000, &regex, 5_000));
    }

    #[test]
    fn cancellable_cached_filter_matches_sync_and_prunes_selection_cleanly() {
        let mut snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless(r"C:\Stress")));
        let count = 8_192usize;
        for i in 0..count {
            let name = if i % 16 == 0 {
                format!("report_{i:05}.pdf")
            } else {
                format!("document_{i:05}.txt")
            };
            let u = u16s(&name);
            let off = snap.name_arena.len() as u32;
            snap.name_arena.extend_from_slice(&u);
            snap.entries.push(EntryRecord {
                name_offset: off,
                name_len: u.len() as u16,
                ext_offset: compute_ext_offset(&u, false),
                attrs: 0x20,
                reparse_tag: 0,
                size: (i as u64) * 128,
                modified_ft: 1,
            });
        }
        let base_sorted: Vec<u32> = (0..count as u32).collect();
        let regex = CompiledQuery::compile(r"^report_\d{5}\.pdf$", true).unwrap();

        let sync_res = filter_sorted_indices_query(&snap, &base_sorted, &regex);
        let cancel = AtomicBool::new(false);
        let async_res =
            filter_sorted_indices_query_cancellable(&snap, &base_sorted, &regex, &cancel)
                .expect("uncancelled scan should complete");
        assert_eq!(sync_res, async_res);
        assert_eq!(sync_res.len(), count / 16);

        // Pre-cancelled scan aborts immediately
        cancel.store(true, Ordering::Release);
        assert!(
            filter_sorted_indices_query_cancellable(&snap, &base_sorted, &regex, &cancel).is_none()
        );
        assert!(
            build_projection_query_with_context(
                &snap,
                &CompiledQuery::empty(),
                true,
                true,
                SortSpec::default(),
                SortContext::default(),
                &cancel,
            )
            .is_none()
        );

        // Selection pruning skips work when unfiltered and prunes accurately when filtered
        let mut sel: HashSet<EntryKey> =
            [snap.entry_key(0), snap.entry_key(1)].into_iter().collect();
        prune_selected_keys_to_visible(&snap, &base_sorted, count, false, &mut sel);
        assert_eq!(sel.len(), 2);

        // A deleted item is dropped even though nothing is filtered out
        let deleted = EntryKey::from_slice(&[b'g' as u16]);
        sel.insert(deleted.clone());
        prune_selected_keys_to_visible(&snap, &base_sorted, count, true, &mut sel);
        assert_eq!(sel.len(), 2);
        assert!(!sel.contains(&deleted));

        prune_selected_keys_to_visible(&snap, &sync_res, count, false, &mut sel);
        assert_eq!(sel.len(), 1);
        assert!(sel.contains(&snap.entry_key(0)));
        assert!(!sel.contains(&snap.entry_key(1)));
    }
}
