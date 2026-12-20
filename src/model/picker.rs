use crate::model::commands::{Command, CommandEligibility};
use crate::model::location::{Location, WidePath, parse_address_input};
use crate::model::tab::TabState;
use crate::settings::PinEntry;
use std::collections::HashSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PickerSourceKind {
    TypedPath,
    OpenTab,
    Pin,
    Parent,
    Recent,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerCandidate {
    pub location: Location,
    pub label: String,
    pub detail: String,
    pub source: PickerSourceKind,
    pub tab_index: Option<usize>,
    pub score: i32,
}

fn location_dedup_key(loc: &Location) -> String {
    match loc {
        Location::ThisPc => "<this_pc>".to_string(),
        Location::RecycleBin => "<recycle_bin>".to_string(),
        Location::FsPath(wp) => wp.to_string_lossy().to_lowercase(),
        Location::Archive { archive, inner } => format!(
            "<archive>::{}::{}",
            archive.to_string_lossy().to_lowercase(),
            inner.to_lowercase()
        ),
    }
}

fn source_priority_bonus(source: PickerSourceKind) -> i32 {
    match source {
        PickerSourceKind::TypedPath => 30,
        PickerSourceKind::OpenTab => 20,
        PickerSourceKind::Pin => 15,
        PickerSourceKind::Parent => 10,
        PickerSourceKind::Recent => 5,
    }
}

pub fn build_candidates(
    tabs: &[TabState],
    pins: &[PinEntry],
    current_location: Option<&Location>,
    recent_locations: &[Location],
) -> Vec<PickerCandidate> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    // 1. Open tabs
    for (idx, tab) in tabs.iter().enumerate() {
        let loc = tab.visible_location().clone();
        let key = location_dedup_key(&loc);
        if seen.insert(key) {
            out.push(PickerCandidate {
                label: loc.title_name(),
                detail: loc.edit_string(),
                location: loc,
                source: PickerSourceKind::OpenTab,
                tab_index: Some(idx),
                score: source_priority_bonus(PickerSourceKind::OpenTab),
            });
        }
    }

    // 2. Pinned folders
    for pin in pins {
        let raw = pin.path.trim();
        if raw.is_empty() {
            continue;
        }
        let loc = if raw.eq_ignore_ascii_case("This PC") {
            Location::ThisPc
        } else if raw.eq_ignore_ascii_case("Recycle Bin") {
            Location::RecycleBin
        } else {
            Location::FsPath(WidePath::from_str_lossless(raw))
        };
        let key = location_dedup_key(&loc);
        if seen.insert(key) {
            let label = if pin.label.trim().is_empty() {
                loc.title_name()
            } else {
                pin.label.trim().to_string()
            };
            out.push(PickerCandidate {
                detail: loc.edit_string(),
                label,
                location: loc,
                source: PickerSourceKind::Pin,
                tab_index: None,
                score: source_priority_bonus(PickerSourceKind::Pin),
            });
        }
    }

    // 3. Ancestor / parent folders of current location
    if let Some(cur) = current_location {
        let mut cursor = cur.parent();
        while let Some(parent_loc) = cursor {
            let next = parent_loc.parent();
            let key = location_dedup_key(&parent_loc);
            if seen.insert(key) {
                out.push(PickerCandidate {
                    label: parent_loc.title_name(),
                    detail: parent_loc.edit_string(),
                    location: parent_loc,
                    source: PickerSourceKind::Parent,
                    tab_index: None,
                    score: source_priority_bonus(PickerSourceKind::Parent),
                });
            }
            cursor = next;
        }
    }

    // 4. Recent locations
    for loc in recent_locations {
        let key = location_dedup_key(loc);
        if seen.insert(key) {
            out.push(PickerCandidate {
                label: loc.title_name(),
                detail: loc.edit_string(),
                location: loc.clone(),
                source: PickerSourceKind::Recent,
                tab_index: None,
                score: source_priority_bonus(PickerSourceKind::Recent),
            });
        }
    }

    out
}

pub fn filter_and_rank(
    candidates: &[PickerCandidate],
    query: &str,
    committed_base: Option<&Location>,
) -> Vec<PickerCandidate> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(candidates.len());
        for c in candidates {
            if seen.insert(location_dedup_key(&c.location)) {
                let mut item = c.clone();
                item.score = source_priority_bonus(c.source);
                out.push(item);
            }
        }
        return out;
    }

    let tokens: Vec<String> = trimmed
        .split_whitespace()
        .map(|t| t.to_lowercase())
        .collect();

    let mut seen = HashSet::new();
    let mut ranked = Vec::new();

    for c in candidates {
        let key = location_dedup_key(&c.location);
        if !seen.insert(key) {
            continue;
        }
        if let Some(score) = score_candidate(c, &tokens) {
            let mut item = c.clone();
            item.score = score;
            ranked.push(item);
        }
    }

    if is_path_like_query(trimmed)
        && let Ok(parsed_loc) = parse_address_input(trimmed, committed_base)
    {
        let parsed_key = location_dedup_key(&parsed_loc);
        if let Some(existing) = ranked
            .iter_mut()
            .find(|c| location_dedup_key(&c.location) == parsed_key)
        {
            existing.score = existing.score.max(1000);
        } else if let Some(orig) = candidates
            .iter()
            .find(|c| location_dedup_key(&c.location) == parsed_key)
        {
            let mut item = orig.clone();
            item.score = 1000;
            ranked.push(item);
        } else {
            ranked.push(PickerCandidate {
                label: parsed_loc.title_name(),
                detail: parsed_loc.edit_string(),
                location: parsed_loc,
                source: PickerSourceKind::TypedPath,
                tab_index: None,
                score: 1000,
            });
        }
    }

    ranked.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.source.cmp(&b.source))
            .then_with(|| a.detail.len().cmp(&b.detail.len()))
            .then_with(|| a.detail.to_lowercase().cmp(&b.detail.to_lowercase()))
    });

    ranked
}

fn is_path_like_query(trimmed: &str) -> bool {
    trimmed.contains('\\')
        || trimmed.contains('/')
        || trimmed.contains(':')
        || trimmed.starts_with('.')
        || trimmed.starts_with('"')
        || trimmed.starts_with('%')
        || trimmed.eq_ignore_ascii_case("this pc")
        || trimmed.eq_ignore_ascii_case("recycle bin")
}

fn score_candidate(c: &PickerCandidate, tokens: &[String]) -> Option<i32> {
    let raw_segments: Vec<&str> = c
        .detail
        .split(['\\', '/'])
        .filter(|s| !s.is_empty())
        .collect();

    let mut total_score = source_priority_bonus(c.source);
    let mut prev_seg_idx: Option<usize> = None;
    let mut ordered_hits = 0i32;

    for tok in tokens {
        let mut best_score = score_segment(&c.label, tok, true).saturating_sub(5);
        let mut best_seg_idx: Option<usize> = None;

        for (seg_idx, &seg) in raw_segments.iter().enumerate() {
            let is_leaf = seg_idx + 1 == raw_segments.len();
            let s = score_segment(seg, tok, is_leaf);
            if s > best_score {
                best_score = s;
                best_seg_idx = Some(seg_idx);
            }
        }

        if best_score == 0 {
            return None;
        }
        total_score = total_score.saturating_add(best_score);

        if let Some(cur_idx) = best_seg_idx {
            if let Some(prev) = prev_seg_idx
                && cur_idx > prev
            {
                ordered_hits += 1;
            }
            prev_seg_idx = Some(cur_idx);
        }
    }

    if tokens.len() > 1 && ordered_hits > 0 {
        total_score = total_score.saturating_add(ordered_hits * 25);
    }

    Some(total_score)
}

fn score_segment(segment_orig: &str, tok_lower: &str, is_leaf: bool) -> i32 {
    if tok_lower.is_empty() {
        return 0;
    }
    let seg_lower = segment_orig.to_lowercase();
    let base = if seg_lower == tok_lower {
        120
    } else if seg_lower.starts_with(tok_lower) {
        95
    } else if word_initials(segment_orig).starts_with(tok_lower) {
        80
    } else if seg_lower.contains(tok_lower) {
        65
    } else if is_subsequence(&seg_lower, tok_lower) {
        30
    } else {
        0
    };

    if base == 0 {
        0
    } else if is_leaf {
        base
    } else {
        (base * 2) / 3
    }
}

fn word_initials(s: &str) -> String {
    let mut out = String::new();
    let mut prev_sep = true;
    let mut prev_lower_or_digit = false;
    for ch in s.chars() {
        if ch == ' ' || ch == '-' || ch == '_' || ch == '.' {
            prev_sep = true;
            prev_lower_or_digit = false;
            continue;
        }
        let is_camel = prev_lower_or_digit && ch.is_uppercase();
        if prev_sep || is_camel {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        }
        prev_sep = false;
        prev_lower_or_digit = ch.is_lowercase() || ch.is_ascii_digit();
    }
    out
}

fn is_subsequence(haystack: &str, needle: &str) -> bool {
    let mut needle_chars = needle.chars();
    let Some(mut cur) = needle_chars.next() else {
        return true;
    };
    for h in haystack.chars() {
        if h == cur {
            if let Some(next) = needle_chars.next() {
                cur = next;
            } else {
                return true;
            }
        }
    }
    false
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandReferenceEntry {
    pub command: Command,
    pub title: &'static str,
    pub category: &'static str,
    pub shortcut: &'static str,
    pub keywords: &'static str,
    pub enabled: bool,
}

/// Builds the live in-memory command & shortcut reference with current eligibility.
pub fn build_command_reference(
    elig: &CommandEligibility,
    can_quicklook: bool,
    can_undo: bool,
    can_redo: bool,
    is_fs_folder: bool,
) -> Vec<CommandReferenceEntry> {
    vec![
        CommandReferenceEntry {
            command: Command::ToggleQuickLook,
            title: "Quick Look preview",
            category: "Preview",
            shortcut: "Space",
            keywords: "preview inspect image pdf text markdown json html xml",
            enabled: can_quicklook,
        },
        CommandReferenceEntry {
            command: Command::FocusFilter,
            title: "Filter current folder",
            category: "Filter & Search",
            shortcut: "Ctrl+F",
            keywords: "search find wildcard size dir: file:",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::ToggleSearchSubfolders,
            title: "Toggle search subfolders",
            category: "Filter & Search",
            shortcut: "Ctrl+Shift+F",
            keywords: "recursive subfolders deep search everything",
            enabled: is_fs_folder,
        },
        CommandReferenceEntry {
            command: Command::ToggleSearchRegex,
            title: "Toggle regex filter mode",
            category: "Filter & Search",
            shortcut: "Alt+R",
            keywords: "regular expression pattern match",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::ClearFilter,
            title: "Clear active filter",
            category: "Filter & Search",
            shortcut: "Esc",
            keywords: "reset search query",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::OpenInEverything,
            title: "Search in Everything",
            category: "Filter & Search",
            shortcut: "",
            keywords: "voidtools index external search",
            enabled: elig.can_open_in_everything,
        },
        CommandReferenceEntry {
            command: Command::SelectByPattern,
            title: "Select items by pattern…",
            category: "Selection",
            shortcut: "Ctrl+Shift+S",
            keywords: "wildcard glob mask select matching",
            enabled: is_fs_folder,
        },
        CommandReferenceEntry {
            command: Command::InvertSelection,
            title: "Invert selection",
            category: "Selection",
            shortcut: "Ctrl+Shift+I",
            keywords: "flip toggle selected items",
            enabled: is_fs_folder,
        },
        CommandReferenceEntry {
            command: Command::OpenFolderPicker,
            title: "Go to folder…",
            category: "Navigation",
            shortcut: "Ctrl+K",
            keywords: "jump quick switch palette tabs pins recents",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::FocusAddress,
            title: "Edit address bar",
            category: "Navigation",
            shortcut: "Ctrl+L / Alt+D",
            keywords: "path location url breadcrumb",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::Back,
            title: "Navigate back",
            category: "Navigation",
            shortcut: "Alt+Left",
            keywords: "history previous folder",
            enabled: elig.can_back,
        },
        CommandReferenceEntry {
            command: Command::Forward,
            title: "Navigate forward",
            category: "Navigation",
            shortcut: "Alt+Right",
            keywords: "history next folder",
            enabled: elig.can_forward,
        },
        CommandReferenceEntry {
            command: Command::Up,
            title: "Go up to parent folder",
            category: "Navigation",
            shortcut: "Alt+Up",
            keywords: "parent directory",
            enabled: elig.can_up,
        },
        CommandReferenceEntry {
            command: Command::Refresh,
            title: "Refresh current folder",
            category: "Navigation",
            shortcut: "F5",
            keywords: "reload directory",
            enabled: elig.can_refresh,
        },
        CommandReferenceEntry {
            command: Command::NewFolder,
            title: "New folder",
            category: "File",
            shortcut: "Ctrl+Shift+N",
            keywords: "mkdir create directory",
            enabled: elig.can_new_folder,
        },
        CommandReferenceEntry {
            command: Command::Rename,
            title: "Rename selected item",
            category: "File",
            shortcut: "F2",
            keywords: "inline edit filename",
            enabled: elig.can_rename,
        },
        CommandReferenceEntry {
            command: Command::MultiRename,
            title: "Batch rename selected items…",
            category: "File",
            shortcut: "Ctrl+M",
            keywords: "multi rename bulk pattern regex counter",
            enabled: elig.can_copy,
        },
        CommandReferenceEntry {
            command: Command::MoveSelectedTo,
            title: "Move selected to folder…",
            category: "File",
            shortcut: "Ctrl+Shift+M",
            keywords: "transfer picker destination",
            enabled: elig.can_move_to,
        },
        CommandReferenceEntry {
            command: Command::CopySelectedTo,
            title: "Copy selected to folder…",
            category: "File",
            shortcut: "",
            keywords: "transfer picker destination",
            enabled: elig.can_copy_to,
        },
        CommandReferenceEntry {
            command: Command::CopyAsPath,
            title: "Copy as path",
            category: "File",
            shortcut: "Ctrl+Shift+C",
            keywords: "clipboard full path",
            enabled: elig.can_copy_as_path,
        },
        CommandReferenceEntry {
            command: Command::DeleteRecycle,
            title: "Delete to Recycle Bin",
            category: "File",
            shortcut: "Del",
            keywords: "trash remove recycle",
            enabled: elig.can_delete,
        },
        CommandReferenceEntry {
            command: Command::DeletePermanent,
            title: "Permanently delete",
            category: "File",
            shortcut: "Shift+Del",
            keywords: "erase destroy permanent remove",
            enabled: elig.can_delete,
        },
        CommandReferenceEntry {
            command: Command::Properties,
            title: "Properties",
            category: "File",
            shortcut: "Alt+Enter",
            keywords: "metadata attributes details info",
            enabled: elig.can_properties,
        },
        CommandReferenceEntry {
            command: Command::Undo,
            title: "Undo last file operation",
            category: "File",
            shortcut: "Ctrl+Z",
            keywords: "revert rename move recycle",
            enabled: can_undo,
        },
        CommandReferenceEntry {
            command: Command::Redo,
            title: "Redo file operation",
            category: "File",
            shortcut: "Ctrl+Y",
            keywords: "reapply undo",
            enabled: can_redo,
        },
        CommandReferenceEntry {
            command: Command::OpenTerminalHere,
            title: "Open terminal here",
            category: "Tools",
            shortcut: "",
            keywords: "powershell cmd console wt shell",
            enabled: is_fs_folder,
        },
        CommandReferenceEntry {
            command: Command::ComputeFolderSizes,
            title: "Compute folder sizes",
            category: "View",
            shortcut: "Alt+Shift+S",
            keywords: "directory size disk usage",
            enabled: is_fs_folder,
        },
        CommandReferenceEntry {
            command: Command::ToggleHidden,
            title: "Toggle hidden files",
            category: "View",
            shortcut: "Ctrl+H",
            keywords: "show hide dotfiles",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::ToggleCompactRows,
            title: "Toggle compact rows",
            category: "View",
            shortcut: "",
            keywords: "density spacing list height",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::NewTab,
            title: "New tab",
            category: "Tabs",
            shortcut: "Ctrl+T",
            keywords: "open tab",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::ReopenClosedTab,
            title: "Reopen closed tab",
            category: "Tabs",
            shortcut: "Ctrl+Shift+T",
            keywords: "restore tab history",
            enabled: true,
        },
        CommandReferenceEntry {
            command: Command::TogglePinCurrentOrFocused,
            title: "Pin / unpin folder to sidebar",
            category: "Navigation",
            shortcut: "",
            keywords: "favorite bookmark quick access",
            enabled: is_fs_folder,
        },
    ]
}

/// Filters and ranks command reference entries by query tokens across title, category, shortcut,
/// and keywords. Enabled commands rank ahead of disabled ones.
pub fn filter_command_reference<'a>(
    entries: &'a [CommandReferenceEntry],
    query: &str,
) -> Vec<(usize, &'a CommandReferenceEntry)> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();

    let mut scored: Vec<(i32, usize, &'a CommandReferenceEntry)> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        let title_l = entry.title.to_ascii_lowercase();
        let cat_l = entry.category.to_ascii_lowercase();
        let key_l = entry.shortcut.to_ascii_lowercase();
        let kw_l = entry.keywords.to_ascii_lowercase();

        let mut score = if entry.enabled { 100 } else { 0 };
        let mut matched = true;
        for tok in &tokens {
            if title_l.starts_with(tok.as_str()) {
                score += 60;
            } else if title_l.contains(tok.as_str()) {
                score += 40;
            } else if key_l.contains(tok.as_str()) {
                score += 35;
            } else if cat_l.contains(tok.as_str()) {
                score += 25;
            } else if kw_l.contains(tok.as_str()) {
                score += 15;
            } else {
                matched = false;
                break;
            }
        }
        if matched {
            scored.push((score, idx, entry));
        }
    }

    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, idx, e)| (idx, e)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::sort::SortSpec;

    fn make_tab(id: u64, path: &str) -> TabState {
        TabState::new(
            id,
            Location::FsPath(WidePath::from_str_lossless(path)),
            SortSpec::default(),
            false,
        )
    }

    #[test]
    fn build_candidates_deduplicates_across_sources_in_priority_order() {
        let tabs = vec![make_tab(1, r"C:\Users\Alex\Downloads")];
        let pins = vec![
            PinEntry {
                label: "Downloads".to_string(),
                path: r"c:\users\alex\downloads\".to_string(),
            },
            PinEntry {
                label: "Releases".to_string(),
                path: r"D:\Work\LightCommander\releases".to_string(),
            },
        ];
        let current = Location::FsPath(WidePath::from_str_lossless(r"C:\Users\Alex\Downloads"));
        let recent = vec![
            Location::FsPath(WidePath::from_str_lossless(r"C:\Users\Alex")),
            Location::FsPath(WidePath::from_str_lossless(r"E:\Archive\releases")),
        ];

        let cands = build_candidates(&tabs, &pins, Some(&current), &recent);
        let keys: Vec<String> = cands
            .iter()
            .map(|c| location_dedup_key(&c.location))
            .collect();
        let unique: HashSet<String> = keys.iter().cloned().collect();
        assert_eq!(keys.len(), unique.len());

        // Downloads came from OpenTab (with tab_index 0), not duplicated by Pin
        let dl = cands
            .iter()
            .find(|c| c.detail.eq_ignore_ascii_case(r"C:\Users\Alex\Downloads"))
            .unwrap();
        assert_eq!(dl.source, PickerSourceKind::OpenTab);
        assert_eq!(dl.tab_index, Some(0));

        // C:\Users\Alex came from Parent before Recent
        let alex = cands
            .iter()
            .find(|c| c.detail.eq_ignore_ascii_case(r"C:\Users\Alex"))
            .unwrap();
        assert_eq!(alex.source, PickerSourceKind::Parent);
    }

    #[test]
    fn filter_and_rank_matches_tokens_across_segments_and_initials() {
        let tabs = vec![make_tab(1, r"C:\Users\Alex\Downloads")];
        let pins = vec![
            PinEntry {
                label: "releases".to_string(),
                path: r"D:\Work\LightCommander\releases".to_string(),
            },
            PinEntry {
                label: "releases".to_string(),
                path: r"E:\OtherApp\releases".to_string(),
            },
        ];
        let cands = build_candidates(&tabs, &pins, None, &[]);

        // "lc rel" matches LightCommander\releases via initials + prefix
        let ranked = filter_and_rank(&cands, "lc rel", None);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].detail, r"D:\Work\LightCommander\releases");

        // Duplicate leaf name "releases" shows distinct full parent/drive details
        let both_rel = filter_and_rank(&cands, "rel", None);
        assert_eq!(both_rel.len(), 2);
        assert_ne!(both_rel[0].detail, both_rel[1].detail);
    }

    #[test]
    fn filter_and_rank_resolves_typed_and_pasted_paths() {
        let tabs = vec![make_tab(1, r"C:\Users\Alex\Projects")];
        let cands = build_candidates(&tabs, &[], None, &[]);
        let base = Location::FsPath(WidePath::from_str_lossless(r"C:\Users\Alex\Projects"));

        // Pasted quoted absolute path
        let abs = filter_and_rank(&cands, r#" "D:\Builds\v0.7" "#, Some(&base));
        assert_eq!(abs[0].source, PickerSourceKind::TypedPath);
        assert_eq!(abs[0].detail, r"D:\Builds\v0.7");

        // Relative path against committed base
        let rel = filter_and_rank(&cands, r"..\Downloads", Some(&base));
        assert_eq!(rel[0].source, PickerSourceKind::TypedPath);
        assert_eq!(rel[0].detail, r"C:\Users\Alex\Downloads");

        // Typed "This PC" and "Recycle Bin"
        let pc = filter_and_rank(&cands, "This PC", Some(&base));
        assert_eq!(pc[0].location, Location::ThisPc);

        let rb = filter_and_rank(&cands, "Recycle Bin", Some(&base));
        assert_eq!(rb[0].location, Location::RecycleBin);

        // Pinned Recycle Bin resolves to Location::RecycleBin
        let pins_rb = vec![PinEntry {
            label: "Recycle Bin".to_string(),
            path: "Recycle Bin".to_string(),
        }];
        let cands_rb = build_candidates(&tabs, &pins_rb, None, &[]);
        assert!(
            cands_rb
                .iter()
                .any(|c| c.location == Location::RecycleBin && c.source == PickerSourceKind::Pin)
        );
    }

    #[test]
    fn command_reference_surfaces_shortcuts_eligibility_and_ranks_enabled_matches() {
        let mut elig = CommandEligibility {
            can_back: true,
            can_forward: false,
            can_up: true,
            can_refresh: true,
            can_new_folder: true,
            can_cut: false,
            can_copy: true,
            can_paste: false,
            can_rename: false,
            can_delete: false,
            can_drag: false,
            can_drop: false,
            can_move_to: false,
            can_copy_to: true,
            can_open: true,
            can_properties: true,
            can_copy_as_path: true,
            can_open_in_everything: true,
        };
        let entries = build_command_reference(&elig, true, false, false, true);
        assert!(entries.len() >= 24);

        // Quick Look surfaces with Space shortcut and live eligibility
        let ql = filter_command_reference(&entries, "quick look");
        assert!(!ql.is_empty());
        assert_eq!(ql[0].1.command, Command::ToggleQuickLook);
        assert_eq!(ql[0].1.shortcut, "Space");
        assert!(ql[0].1.enabled);

        // Searching by shortcut finds Go to folder
        let goto = filter_command_reference(&entries, "ctrl+k");
        assert!(!goto.is_empty());
        assert_eq!(goto[0].1.command, Command::OpenFolderPicker);

        // Searching by category finds selection commands
        let sel = filter_command_reference(&entries, "selection");
        assert!(
            sel.iter()
                .any(|(_, e)| e.command == Command::InvertSelection)
        );
        assert!(
            sel.iter()
                .any(|(_, e)| e.command == Command::SelectByPattern)
        );

        // Disabled command is reflected accurately
        let ren = filter_command_reference(&entries, "rename");
        assert!(
            ren.iter()
                .any(|(_, e)| e.command == Command::Rename && !e.enabled)
        );

        elig.can_rename = true;
        let entries_en = build_command_reference(&elig, true, true, true, true);
        let ren_en = filter_command_reference(&entries_en, "rename");
        assert!(
            ren_en
                .iter()
                .any(|(_, e)| e.command == Command::Rename && e.enabled)
        );
    }
}
