use crate::model::entry::EntryKey;
use crate::model::location::{Location, WidePath};
use crate::model::sort::SortColumn;
use crate::model::tab::TabState;
use crate::settings::FolderViewMode;
use crate::shell::ops_sta::InFlightOpsSnapshot;
use crate::update::UpdateChannel;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    NewTab,
    NewWindow,
    CloseTab,
    NextTab,
    PrevTab,
    SelectTabIndex(usize),
    SelectLastTab,
    Back,
    Forward,
    Up,
    Refresh,
    CancelPending,
    RetryNav,
    FocusAddress,
    FocusFilter,
    OpenFilterMenu,
    OpenInEverything,
    ConfigureEverything,
    ToggleDrawerOrTree,
    OpenMoreMenu,
    OpenSortMenu,
    OpenViewMenu,
    ToggleNavPane,
    ToggleHidden,
    ToggleCompactRows,
    SetFolderView(FolderViewMode),
    SortBy(SortColumn),
    NewFolder,
    Rename,
    Cut,
    Copy,
    Paste,
    DeleteRecycle,
    DeletePermanent,
    OpenFocused,
    OpenFocusedFolderInNewTab,
    OpenFocusedFolderInNewWindow,
    OpenInLightPad,
    OpenInLightFrame,
    ConfigureLightPad,
    ConfigureLightFrame,
    ConfigureDefaultExplorer,
    Properties,
    CopyAsPath,
    TogglePinCurrentOrFocused,
    ClearFilter,
    ToggleSearchRegex,
    ToggleSearchSubfolders,
    ToggleSearchEverything,
    OpenFileLocation,
    CycleRegion(bool), // forward = true
    CheckForUpdates,
    InstallUpdate,
    SetUpdateChannel(UpdateChannel),
    About,
    OpenFolderPicker,
    MoveSelectedTo,
    CopySelectedTo,
    ReopenClosedTab,
    DuplicateTab,
    RememberFolderSort,
    ResetFolderSort,
    OpenTerminalHere,
    CopyRelativePath,
    OpenWithDialog,
    ShowInExplorer,
    ShowLastTransferFiles,
    ScrollToTop,
    RestoreSelectedFromRecycle,
    RestoreAllFromRecycle,
    DeleteSelectedFromRecycle,
    EmptyRecycleBin,
    ToggleQuickLook,
    CompressToZip,
    CompressTo7z,
    ExtractHere,
    ExtractToSubfolder,
    ExtractToFolder,
    WindowsProperties,
    ShellMoreOptions,
    RunFile,
    RunAsAdmin,
    NewTextFile,
    CreateShortcut,
    PasteIntoFolder,
    PasteShortcut,
    DisconnectDrive,
    CopyNames,
    QuickDuplicate,
    Undo,
    Redo,
    ToggleProtectedSystem,
    SyncTreeToFolder,
    ComputeFolderSizes,
    InvertSelection,
    SelectByPattern,
    #[allow(dead_code)]
    TabCloseOthers,
    #[allow(dead_code)]
    TabCloseRight,
    OpenRecycleBinProperties,
    MultiRename,
    OpenCommandPalette,
}

/// Immutable captured target resolved before any dialog or worker dispatch (SPEC §4).
#[derive(Clone, Debug)]
pub struct CapturedSelection {
    pub committed_dir: WidePath,
    pub sources: Vec<WidePath>,
}

#[derive(Clone, Debug)]
pub struct CommandEligibility {
    pub can_back: bool,
    pub can_forward: bool,
    pub can_up: bool,
    pub can_refresh: bool,
    pub can_new_folder: bool,
    pub can_cut: bool,
    pub can_copy: bool,
    pub can_paste: bool,
    pub can_rename: bool,
    pub can_delete: bool,
    pub can_drag: bool,
    pub can_drop: bool,
    pub can_move_to: bool,
    pub can_copy_to: bool,
    pub can_open: bool,
    pub can_properties: bool,
    pub can_copy_as_path: bool,
    pub can_open_in_everything: bool,
}

impl CommandEligibility {
    pub fn compute(tab: &TabState, has_clipboard_files: bool, mutation_active: bool) -> Self {
        let can_back = tab.can_go_back();
        let can_forward = tab.can_go_forward();
        let can_up = tab.visible_location().parent().is_some();

        let pending = tab.pending.is_some();
        let has_err = tab.error.is_some();

        let (
            is_fs_committed,
            is_this_pc_committed,
            is_recycle_committed,
            is_archive_committed,
            is_complete_and_clean,
            is_recycle_clean,
            is_archive_clean,
            sel_count,
            has_focus,
            has_valid_list_context,
        ) = if let Some(ref c) = tab.committed {
            let is_fs = matches!(&c.location, Location::FsPath(p) if !p.is_unc_server_root());
            let is_this_pc = matches!(c.location, Location::ThisPc);
            let is_rb = matches!(c.location, Location::RecycleBin);
            let is_arc = matches!(c.location, Location::Archive { .. });
            let complete = !pending
                && !has_err
                && c.snapshot.is_complete
                && c.snapshot.truncated_reason.is_none();
            let clean = is_fs && complete;
            let rb_clean = is_rb && complete;
            let arc_clean = is_arc && complete;
            let sel = c.selected_keys.len();
            let foc = c
                .focused_key
                .as_ref()
                .is_some_and(|k| c.shown_entry(k).is_some());
            (
                is_fs,
                is_this_pc,
                is_rb,
                is_arc,
                clean,
                rb_clean,
                arc_clean,
                sel,
                foc,
                !pending && !has_err,
            )
        } else {
            (
                false, false, false, false, false, false, false, 0, false, false,
            )
        };

        let can_mutate = is_complete_and_clean && !mutation_active;
        let can_recycle_mutate = is_recycle_clean && !mutation_active;
        let has_targets = sel_count > 0 || has_focus;
        let single_target = sel_count == 1 || (sel_count == 0 && has_focus);

        Self {
            can_back,
            can_forward,
            can_up,
            can_refresh: !pending,
            can_new_folder: can_mutate,
            can_cut: can_mutate && sel_count > 0,
            can_copy: (is_complete_and_clean || is_archive_clean) && sel_count > 0,
            can_paste: can_mutate && has_clipboard_files,
            can_rename: can_mutate && single_target,
            can_delete: (can_mutate || can_recycle_mutate) && sel_count > 0,
            can_drag: can_mutate && sel_count > 0,
            can_drop: can_mutate,
            can_move_to: can_mutate && sel_count > 0,
            can_copy_to: can_mutate && sel_count > 0,
            can_open: has_valid_list_context && has_targets,
            can_properties: has_valid_list_context
                && (is_fs_committed
                    || ((is_this_pc_committed || is_recycle_committed) && single_target)),
            can_copy_as_path: has_valid_list_context
                && (is_fs_committed
                    || is_archive_committed
                    || (is_this_pc_committed && has_targets)),
            can_open_in_everything: is_fs_committed && !pending,
        }
    }

    /// Conflict-aware eligibility that keeps independent commands available while
    /// background transfers are running, blocking only overlapping sources/destinations.
    pub fn compute_with_in_flight(
        tab: &TabState,
        has_clipboard_files: bool,
        in_flight: &InFlightOpsSnapshot,
    ) -> Self {
        let mut elig = Self::compute(tab, has_clipboard_files, false);
        if in_flight.is_empty() {
            return elig;
        }
        let Some(ref c) = tab.committed else {
            return elig;
        };
        match &c.location {
            Location::FsPath(dir) => {
                if in_flight.blocks_new_item_in_dir(dir) {
                    elig.can_new_folder = false;
                    elig.can_paste = false;
                    elig.can_drop = false;
                }
                if !c.selected_keys.is_empty() {
                    // In a folder and in its search results, a key is the path below the folder.
                    let blocked = |is_mutating| {
                        let keys = c.selected_keys.iter().map(EntryKey::as_slice);
                        in_flight.blocks_items_in(&c.snapshot.parent, keys, is_mutating)
                    };
                    if blocked(true) {
                        elig.can_cut = false;
                        elig.can_move_to = false;
                        elig.can_delete = false;
                    }
                    if blocked(false) {
                        elig.can_copy_to = false;
                        elig.can_drag = false;
                    }
                }
                if elig.can_rename {
                    let only_selected = c.selected_keys.iter().next();
                    let target = only_selected
                        .filter(|_| c.selected_keys.len() == 1)
                        .and_then(|k| c.shown_entry(k))
                        .or_else(|| c.shown_entry(c.focused_key.as_ref()?))
                        .map(|idx| c.snapshot.entry_full_path(idx));
                    if target.is_some_and(|t| in_flight.blocks_rename(&t, None)) {
                        elig.can_rename = false;
                    }
                }
            }
            Location::RecycleBin if in_flight.uses_recycle_items() => {
                let selected_rb = capture_recycle_selection(tab);
                if !selected_rb.is_empty() && in_flight.blocks_recycle_items(&selected_rb) {
                    elig.can_delete = false;
                }
            }
            _ => {}
        }
        elig
    }
}

pub fn capture_selection(tab: &TabState) -> Option<CapturedSelection> {
    if tab.pending.is_some() || tab.error.is_some() {
        return None;
    }
    let c = tab.committed.as_ref()?;
    let Location::FsPath(ref dir) = c.location else {
        return None;
    };
    let mut sources = Vec::new();
    if !c.selected_keys.is_empty() {
        for &entry_idx in &c.ordered_indices {
            let idx = entry_idx as usize;
            if c.snapshot.is_idx_in_key_set(idx, &c.selected_keys) {
                sources.push(c.snapshot.entry_full_path(idx));
            }
        }
    }
    Some(CapturedSelection {
        committed_dir: dir.clone(),
        sources,
    })
}

pub fn capture_eligible_selection(
    tab: &TabState,
    mutation_active: bool,
) -> Option<CapturedSelection> {
    if mutation_active || tab.pending.is_some() || tab.error.is_some() {
        return None;
    }
    let c = tab.committed.as_ref()?;
    if !c.snapshot.is_complete || c.snapshot.truncated_reason.is_some() {
        return None;
    }
    let cap = capture_selection(tab)?;
    if cap.sources.is_empty() {
        return None;
    }
    Some(cap)
}

pub fn capture_conflict_free_selection(
    tab: &TabState,
    in_flight: &InFlightOpsSnapshot,
    is_mutating_source: bool,
) -> Option<CapturedSelection> {
    let cap = capture_eligible_selection(tab, false)?;
    if in_flight.blocks_selection(&cap.sources, is_mutating_source) {
        return None;
    }
    Some(cap)
}

pub fn capture_recycle_selection(tab: &TabState) -> Vec<WidePath> {
    if tab.pending.is_some() || tab.error.is_some() {
        return Vec::new();
    }
    let Some(ref c) = tab.committed else {
        return Vec::new();
    };
    if !matches!(c.location, Location::RecycleBin) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if !c.selected_keys.is_empty() {
        for &entry_idx in &c.ordered_indices {
            let idx = entry_idx as usize;
            if c.snapshot.is_idx_in_key_set(idx, &c.selected_keys) {
                out.push(c.snapshot.entry_full_path(idx));
            }
        }
    }
    if out.is_empty()
        && let Some(ref fk) = c.focused_key
        && let Some(idx) = c.shown_entry(fk)
    {
        out.push(c.snapshot.entry_full_path(idx));
    }
    out
}

pub fn capture_this_pc_selection(tab: &TabState) -> Vec<WidePath> {
    if tab.pending.is_some() || tab.error.is_some() {
        return Vec::new();
    }
    let Some(ref c) = tab.committed else {
        return Vec::new();
    };
    if !matches!(c.location, Location::ThisPc) {
        return Vec::new();
    }
    let mut out = Vec::new();
    if !c.selected_keys.is_empty() {
        for &entry_idx in &c.ordered_indices {
            let idx = entry_idx as usize;
            if c.snapshot.is_idx_in_key_set(idx, &c.selected_keys) {
                out.push(WidePath::from_slice(c.snapshot.name_slice(idx)));
            }
        }
    }
    if out.is_empty()
        && let Some(ref fk) = c.focused_key
        && let Some(idx) = c.shown_entry(fk)
    {
        out.push(WidePath::from_slice(c.snapshot.name_slice(idx)));
    }
    out
}

pub fn capture_all_recycle_items(tab: &TabState) -> Vec<WidePath> {
    if tab.pending.is_some() || tab.error.is_some() {
        return Vec::new();
    }
    let Some(ref c) = tab.committed else {
        return Vec::new();
    };
    if !matches!(c.location, Location::RecycleBin) {
        return Vec::new();
    }
    c.ordered_indices
        .iter()
        .map(|&entry_idx| c.snapshot.entry_full_path(entry_idx as usize))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::entry::{DirSnapshot, EntryKey, EntryRecord};
    use crate::model::filter::build_projection;
    use crate::model::location::WidePath;
    use crate::model::sort::SortSpec;
    use crate::model::tab::{CommittedView, NavError};
    use std::collections::HashSet;
    use std::sync::Arc;

    #[test]
    fn eligibility_blocks_mutations_when_busy_pending_or_incomplete() {
        let wp = Arc::new(WidePath::from_str_lossless(r"C:\Temp"));
        let loc = Location::FsPath(WidePath::from_str_lossless(r"C:\Temp"));
        let mut snap = DirSnapshot::new(wp);
        snap.entries.push(EntryRecord {
            name_offset: 0,
            name_len: 5,
            ext_offset: 1,
            attrs: 0x20,
            reparse_tag: 0,
            size: 10,
            modified_ft: 0,
        });
        snap.name_arena.extend("a.txt".encode_utf16());
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        let key = EntryKey::from_slice(&"a.txt".encode_utf16().collect::<Vec<u16>>());
        let mut sel = HashSet::new();
        sel.insert(key.clone());
        let committed = CommittedView {
            location: loc.clone(),
            snapshot: Arc::clone(&snap),
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: sel,
            focused_key: Some(key),
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        };
        let mut tab = TabState::new(1, loc.clone(), SortSpec::default(), true);
        tab.committed = Some(committed);

        let clean = CommandEligibility::compute(&tab, true, false);
        assert!(clean.can_delete);
        assert!(clean.can_rename);
        assert!(clean.can_paste);

        // Active mutation blocks all mutating commands (F4 single-batch + Shift+Del absent)
        let busy = CommandEligibility::compute(&tab, true, true);
        assert!(!busy.can_delete);
        assert!(!busy.can_rename);
        assert!(!busy.can_paste);
        assert!(!busy.can_new_folder);

        // Nav error blocks mutation even if committed view remains
        tab.error = Some(NavError {
            target: loc.clone(),
            title: "Err".into(),
            detail: "Denied".into(),
            can_go_back: false,
            after_partial: false,
        });
        let errored = CommandEligibility::compute(&tab, true, false);
        assert!(!errored.can_delete);
        assert!(!errored.can_drag);
        assert!(!errored.can_drop);
        assert!(!errored.can_move_to);
        assert!(!errored.can_copy_to);
    }

    #[test]
    fn compute_with_in_flight_unblocks_unrelated_commands_and_blocks_conflicts() {
        use crate::shell::ops_sta::{InFlightOp, WriteVerb};
        let wp = Arc::new(WidePath::from_str_lossless(r"C:\Temp"));
        let loc = Location::FsPath(WidePath::from_str_lossless(r"C:\Temp"));
        let mut snap = DirSnapshot::new(wp);
        snap.entries.push(EntryRecord {
            name_offset: 0,
            name_len: 5,
            ext_offset: 1,
            attrs: 0x20,
            reparse_tag: 0,
            size: 10,
            modified_ft: 0,
        });
        snap.name_arena.extend("a.txt".encode_utf16());
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        let key = EntryKey::from_slice(&"a.txt".encode_utf16().collect::<Vec<u16>>());
        let mut tab = TabState::new(1, loc.clone(), SortSpec::default(), true);
        tab.committed = Some(CommittedView {
            location: loc,
            snapshot: Arc::clone(&snap),
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::from([key.clone()]),
            focused_key: Some(key),
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });

        // Unrelated background Move in C:\Other -> D:\Dest must NOT block C:\Temp\a.txt.
        let unrelated = InFlightOpsSnapshot::from_ops(vec![InFlightOp {
            verb: WriteVerb::Move,
            sources: vec![WidePath::from_str_lossless(r"C:\Other\big.iso")],
            destination: Some(WidePath::from_str_lossless(r"D:\Dest")),
        }]);
        let ok = CommandEligibility::compute_with_in_flight(&tab, true, &unrelated);
        assert!(ok.can_new_folder);
        assert!(ok.can_rename);
        assert!(ok.can_cut);
        assert!(ok.can_copy);
        assert!(ok.can_paste);
        assert!(ok.can_delete);
        assert!(ok.can_move_to);
        assert!(ok.can_copy_to);
        assert!(ok.can_drag);
        assert!(ok.can_drop);

        // Background Move involving C:\Temp\a.txt itself blocks Rename/Cut/Move/Delete,
        // while keeping New Folder and Paste in C:\Temp available!
        let conflicting = InFlightOpsSnapshot::from_ops(vec![InFlightOp {
            verb: WriteVerb::Move,
            sources: vec![WidePath::from_str_lossless(r"C:\Temp\a.txt")],
            destination: Some(WidePath::from_str_lossless(r"D:\Dest")),
        }]);
        let gated = CommandEligibility::compute_with_in_flight(&tab, true, &conflicting);
        assert!(gated.can_new_folder);
        assert!(gated.can_paste);
        assert!(!gated.can_rename);
        assert!(!gated.can_cut);
        assert!(!gated.can_delete);
        assert!(!gated.can_move_to);
        assert!(!gated.can_copy_to);
        assert!(!gated.can_drag);
        assert!(gated.can_copy);

        // The same for an item that a search found in a subfolder.
        let root = Arc::new(WidePath::from_str_lossless(r"C:\Temp"));
        let mut found = DirSnapshot::new_recursive(root);
        let u16s = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        for name in ["one.txt", "two.txt"] {
            assert!(found.push_search_entry(&u16s(r"Sub\Deep"), &u16s(name), 0x20, 0, 1, 1));
        }
        found.is_complete = true;
        let (one, two) = (found.entry_key(0), found.entry_key(1));
        let view = tab.committed.as_mut().unwrap();
        (view.ordered_indices, view.stats) =
            build_projection(&found, "", true, SortSpec::default());
        view.snapshot = Arc::new(found);
        for (source, one_is_free) in [
            (r"c:\temp\sub\deep\ONE.txt", false),
            (r"C:\Temp\Sub", false),
            (r"C:\Temp\Sub\Deeper", true),
        ] {
            let ops = InFlightOpsSnapshot::from_ops(vec![InFlightOp {
                verb: WriteVerb::Move,
                sources: vec![WidePath::from_str_lossless(source)],
                destination: None,
            }]);
            let view = tab.committed.as_mut().unwrap();
            view.selected_keys = HashSet::from([one.clone()]);
            view.focused_key = Some(two.clone());
            let e = CommandEligibility::compute_with_in_flight(&tab, false, &ops);
            assert_eq!(
                (e.can_delete, e.can_rename),
                (one_is_free, one_is_free),
                "{source}"
            );
        }
    }

    #[test]
    fn drag_drop_move_copy_and_capture_eligible_selection_gates() {
        use crate::model::tab::PendingNav;
        let wp = Arc::new(WidePath::from_str_lossless(r"C:\Temp"));
        let loc = Location::FsPath(WidePath::from_str_lossless(r"C:\Temp"));
        let mut snap = DirSnapshot::new(wp);
        snap.entries.push(EntryRecord {
            name_offset: 0,
            name_len: 5,
            ext_offset: 1,
            attrs: 0x20,
            reparse_tag: 0,
            size: 10,
            modified_ft: 0,
        });
        snap.name_arena.extend("a.txt".encode_utf16());
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        let key = EntryKey::from_slice(&"a.txt".encode_utf16().collect::<Vec<u16>>());

        let mut tab = TabState::new(1, loc.clone(), SortSpec::default(), true);
        tab.committed = Some(CommittedView {
            location: loc.clone(),
            snapshot: Arc::clone(&snap),
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::from([key]),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });

        let elig = CommandEligibility::compute(&tab, false, false);
        assert!(elig.can_drag);
        assert!(elig.can_drop);
        assert!(elig.can_move_to);
        assert!(elig.can_copy_to);
        assert_eq!(
            capture_eligible_selection(&tab, false)
                .unwrap()
                .sources
                .len(),
            1
        );

        // Busy blocks everything
        let busy = CommandEligibility::compute(&tab, false, true);
        assert!(!busy.can_drag);
        assert!(!busy.can_drop);
        assert!(!busy.can_move_to);
        assert!(!busy.can_copy_to);
        assert!(capture_eligible_selection(&tab, true).is_none());

        // Incomplete (streaming) snapshot blocks mutation & eligible capture
        Arc::make_mut(&mut tab.committed.as_mut().unwrap().snapshot).is_complete = false;
        let streaming = CommandEligibility::compute(&tab, false, false);
        assert!(!streaming.can_drag);
        assert!(!streaming.can_drop);
        assert!(!streaming.can_move_to);
        assert!(!streaming.can_copy_to);
        assert!(capture_eligible_selection(&tab, false).is_none());

        // Truncated snapshot blocks mutation & eligible capture
        {
            let s = Arc::make_mut(&mut tab.committed.as_mut().unwrap().snapshot);
            s.is_complete = true;
            s.truncated_reason = Some("cap".to_string());
        }
        let trunc = CommandEligibility::compute(&tab, false, false);
        assert!(!trunc.can_drag);
        assert!(!trunc.can_drop);
        assert!(capture_eligible_selection(&tab, false).is_none());

        // Clean again, but empty selection allows drop and blocks drag/move_to/copy_to/capture
        Arc::make_mut(&mut tab.committed.as_mut().unwrap().snapshot).truncated_reason = None;
        tab.committed.as_mut().unwrap().selected_keys.clear();
        let no_sel = CommandEligibility::compute(&tab, false, false);
        assert!(!no_sel.can_drag);
        assert!(no_sel.can_drop);
        assert!(!no_sel.can_move_to);
        assert!(!no_sel.can_copy_to);
        assert!(capture_eligible_selection(&tab, false).is_none());

        // Pending blocks drop and capture even when committed is clean
        tab.pending = Some(PendingNav {
            generation: 1,
            target: loc,
            reveal_key: None,
            is_history_move: None,
            show_overlay: false,
            focus_was_in_list: false,
        });
        let pend = CommandEligibility::compute(&tab, false, false);
        assert!(!pend.can_drop);
        assert!(capture_eligible_selection(&tab, false).is_none());
    }

    #[test]
    fn capture_selection_resolves_subfolder_full_paths() {
        let root = WidePath::from_str_lossless(r"D:\");
        let loc = Location::FsPath(root.clone());
        let mut snap = DirSnapshot::new_recursive(Arc::new(root));
        let u16s = |s: &str| -> Vec<u16> { s.encode_utf16().collect() };
        assert!(snap.push_search_entry(&u16s(r"Photos\2026"), &u16s("img.png"), 0x20, 0, 10, 1));
        assert!(snap.push_search_entry(&u16s("Archive"), &u16s("img.png"), 0x20, 0, 10, 1));
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        let k0 = snap.entry_key(0);
        let k1 = snap.entry_key(1);
        let mut tab = TabState::new(1, loc.clone(), SortSpec::default(), true);
        tab.committed = Some(CommittedView {
            location: loc,
            snapshot: Arc::clone(&snap),
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: "*.png".to_string(),
            show_hidden: true,
            selected_keys: HashSet::from([k0, k1]),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });

        let cap = capture_selection(&tab).expect("capture");
        let mut paths: Vec<String> = cap.sources.iter().map(|p| p.to_string_lossy()).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![r"D:\Archive\img.png", r"D:\Photos\2026\img.png"]
        );
    }

    #[test]
    fn recycle_bin_eligibility_and_capture_selection() {
        use crate::model::entry::{RawBatch, RecycleItemMeta, StorageLimits, compute_ext_offset};

        let mut snap = DirSnapshot::new_recycle_bin();
        let name: Vec<u16> = "old.txt".encode_utf16().collect();
        let batch = RawBatch {
            name_arena: name.clone(),
            entries: vec![EntryRecord {
                name_offset: 0,
                name_len: name.len() as u16,
                ext_offset: compute_ext_offset(&name, false),
                attrs: 0x20,
                reparse_tag: 0,
                size: 128,
                modified_ft: 55,
            }],
            created_ft: Vec::new(),
            accessed_ft: Vec::new(),
            recycle_meta: Some(vec![RecycleItemMeta {
                recycle_path: WidePath::from_str_lossless(r"C:\$Recycle.Bin\S-1\$R1.txt"),
                original_dir: WidePath::from_str_lossless(r"C:\Temp"),
            }]),
        };
        snap.append_batch(&batch, StorageLimits::default())
            .expect("append");
        snap.is_complete = true;
        let snap = Arc::new(snap);
        let (ordered_indices, stats) = build_projection(&snap, "", true, SortSpec::default());
        let k0 = snap.entry_key(0);
        let mut tab = TabState::new(1, Location::RecycleBin, SortSpec::default(), true);
        tab.committed = Some(CommittedView {
            location: Location::RecycleBin,
            snapshot: Arc::clone(&snap),
            ordered_indices,
            base_sorted: None,
            stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::from([k0]),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });

        let elig = CommandEligibility::compute(&tab, true, false);
        assert!(elig.can_delete);
        assert!(elig.can_properties);
        assert!(!elig.can_cut);
        assert!(!elig.can_copy);
        assert!(!elig.can_paste);
        assert!(!elig.can_rename);
        assert!(!elig.can_new_folder);

        let sel = capture_recycle_selection(&tab);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].to_string_lossy(), r"C:\$Recycle.Bin\S-1\$R1.txt");
        assert_eq!(capture_all_recycle_items(&tab), sel);

        // The item with the focus counts as chosen, but not while a filter hides it.
        let view = tab.committed.as_mut().unwrap();
        view.focused_key = view.selected_keys.drain().next();
        assert_eq!(capture_recycle_selection(&tab).len(), 1);
        tab.committed.as_mut().unwrap().ordered_indices.clear();
        assert!(capture_recycle_selection(&tab).is_empty());
        assert!(!CommandEligibility::compute(&tab, true, false).can_open);
    }

    #[test]
    fn this_pc_archive_and_busy_copy_properties_eligibility() {
        use crate::fs::drives::{DRIVE_FIXED, DriveInfo, drives_to_raw_batch};
        use crate::model::entry::StorageLimits;

        // 1. This PC: single drive allows Properties + Copy as path; multi-drive allows Copy as path but not Properties
        let drives = vec![
            DriveInfo {
                root: WidePath::from_str_lossless(r"C:\"),
                volume_name: "OS".into(),
                drive_type: DRIVE_FIXED,
                total_bytes: None,
                free_bytes: None,
                ejectable: false,
                is_system: true,
                probed_label: true,
                probed_space: false,
                probed_space_at: None,
                probed_bus: true,
            },
            DriveInfo {
                root: WidePath::from_str_lossless(r"D:\"),
                volume_name: "Data".into(),
                drive_type: DRIVE_FIXED,
                total_bytes: None,
                free_bytes: None,
                ejectable: false,
                is_system: false,
                probed_label: true,
                probed_space: false,
                probed_space_at: None,
                probed_bus: true,
            },
        ];
        let mut pc_snap = DirSnapshot::new(Arc::new(WidePath::from_str_lossless("This PC")));
        pc_snap
            .append_batch(&drives_to_raw_batch(&drives), StorageLimits::default())
            .unwrap();
        pc_snap.is_complete = true;
        let pc_snap = Arc::new(pc_snap);
        let (pc_ord, pc_stats) = build_projection(&pc_snap, "", true, SortSpec::default());
        let kc = pc_snap.entry_key(0);
        let kd = pc_snap.entry_key(1);
        let mut pc_tab = TabState::new(1, Location::ThisPc, SortSpec::default(), true);
        pc_tab.committed = Some(CommittedView {
            location: Location::ThisPc,
            snapshot: Arc::clone(&pc_snap),
            ordered_indices: pc_ord,
            base_sorted: None,
            stats: pc_stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::from([kc.clone()]),
            focused_key: Some(kc.clone()),
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });
        let single_pc = CommandEligibility::compute(&pc_tab, false, false);
        assert!(single_pc.can_properties);
        assert!(single_pc.can_copy_as_path);
        assert!(!single_pc.can_cut);
        assert!(!single_pc.can_copy);
        assert!(!single_pc.can_delete);
        assert_eq!(capture_this_pc_selection(&pc_tab).len(), 1);

        pc_tab
            .committed
            .as_mut()
            .unwrap()
            .selected_keys
            .insert(kd.clone());
        let multi_pc = CommandEligibility::compute(&pc_tab, false, false);
        assert!(!multi_pc.can_properties);
        assert!(multi_pc.can_copy_as_path);
        assert_eq!(capture_this_pc_selection(&pc_tab).len(), 2);

        // 2. FsPath: copy & copy-as-path stay enabled during mutation_active; 0-selection copy-as-path & multi-select properties allowed
        let fs_dir = WidePath::from_str_lossless(r"C:\Work");
        let mut fs_snap = DirSnapshot::new(Arc::new(fs_dir.clone()));
        let n1: Vec<u16> = "a.txt".encode_utf16().collect();
        let n2: Vec<u16> = "b.txt".encode_utf16().collect();
        fs_snap.entries.push(EntryRecord {
            name_offset: 0,
            name_len: n1.len() as u16,
            ext_offset: 1,
            attrs: 0x20,
            reparse_tag: 0,
            size: 1,
            modified_ft: 0,
        });
        fs_snap.name_arena.extend_from_slice(&n1);
        fs_snap.entries.push(EntryRecord {
            name_offset: n1.len() as u32,
            name_len: n2.len() as u16,
            ext_offset: 1,
            attrs: 0x20,
            reparse_tag: 0,
            size: 2,
            modified_ft: 0,
        });
        fs_snap.name_arena.extend_from_slice(&n2);
        fs_snap.is_complete = true;
        let fs_snap = Arc::new(fs_snap);
        let (fs_ord, fs_stats) = build_projection(&fs_snap, "", true, SortSpec::default());
        let fk0 = fs_snap.entry_key(0);
        let fk1 = fs_snap.entry_key(1);
        let mut fs_tab = TabState::new(
            2,
            Location::FsPath(fs_dir.clone()),
            SortSpec::default(),
            true,
        );
        fs_tab.committed = Some(CommittedView {
            location: Location::FsPath(fs_dir),
            snapshot: Arc::clone(&fs_snap),
            ordered_indices: fs_ord,
            base_sorted: None,
            stats: fs_stats,
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::from([fk0, fk1]),
            focused_key: None,
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });
        let fs_busy = CommandEligibility::compute(&fs_tab, false, true);
        assert!(fs_busy.can_copy);
        assert!(fs_busy.can_copy_as_path);
        assert!(fs_busy.can_properties);
        assert!(!fs_busy.can_cut);
        assert!(!fs_busy.can_delete);

        fs_tab.committed.as_mut().unwrap().selected_keys.clear();
        let fs_empty_sel = CommandEligibility::compute(&fs_tab, false, false);
        assert!(fs_empty_sel.can_copy_as_path);
        assert!(fs_empty_sel.can_properties);

        // 3. Archive: allows Copy when selected + Copy as path
        let arc_loc = Location::Archive {
            archive: WidePath::from_str_lossless(r"C:\Work\pkg.zip"),
            inner: String::new(),
        };
        let mut arc_tab = TabState::new(3, arc_loc.clone(), SortSpec::default(), true);
        arc_tab.committed = Some(CommittedView {
            location: arc_loc,
            snapshot: Arc::clone(&fs_snap),
            ordered_indices: vec![0],
            base_sorted: None,
            stats: Default::default(),
            sort: SortSpec::default(),
            filter_text: String::new(),
            show_hidden: true,
            selected_keys: HashSet::from([fs_snap.entry_key(0)]),
            focused_key: Some(fs_snap.entry_key(0)),
            top_anchor_key: None,
            keep_focused_visible: true,
            is_streaming: false,
            is_dirty: false,
        });
        let arc_elig = CommandEligibility::compute(&arc_tab, false, true);
        assert!(arc_elig.can_copy);
        assert!(arc_elig.can_copy_as_path);
        assert!(!arc_elig.can_cut);
        assert!(!arc_elig.can_properties);
    }
}
