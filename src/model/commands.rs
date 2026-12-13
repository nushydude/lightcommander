use crate::model::location::{Location, WidePath};
use crate::model::sort::SortColumn;
use crate::model::tab::TabState;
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
    Properties,
    CopyAsPath,
    TogglePinCurrentOrFocused,
    ClearFilter,
    CycleRegion(bool), // forward = true
    CheckForUpdates,
    InstallUpdate,
    SetUpdateChannel(UpdateChannel),
    About,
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

        let (is_fs_committed, is_complete_and_clean, sel_count, has_focus, has_valid_list_context) =
            if let Some(ref c) = tab.committed {
                let is_fs = matches!(c.location, Location::FsPath(_));
                let clean = is_fs
                    && !pending
                    && !has_err
                    && c.snapshot.is_complete
                    && c.snapshot.truncated_reason.is_none();
                let sel = c.selected_keys.len();
                let foc = c
                    .focused_key
                    .as_ref()
                    .is_some_and(|k| c.snapshot.find_by_key(k).is_some());
                (is_fs, clean, sel, foc, !pending && !has_err)
            } else {
                (false, false, 0, false, false)
            };

        let can_mutate = is_complete_and_clean && !mutation_active;
        let has_targets = sel_count > 0 || has_focus;

        Self {
            can_back,
            can_forward,
            can_up,
            can_refresh: !pending,
            can_new_folder: can_mutate,
            can_cut: can_mutate && sel_count > 0,
            can_copy: can_mutate && sel_count > 0,
            can_paste: can_mutate && has_clipboard_files,
            can_rename: can_mutate && (sel_count == 1 || (sel_count == 0 && has_focus)),
            can_delete: can_mutate && sel_count > 0,
            can_open: has_valid_list_context && has_targets,
            can_properties: has_valid_list_context
                && is_fs_committed
                && (sel_count == 1 || (sel_count == 0 && has_focus)),
            can_copy_as_path: has_valid_list_context && is_fs_committed && sel_count > 0,
            can_open_in_everything: is_fs_committed && !pending,
        }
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
    for &entry_idx in &c.ordered_indices {
        let key = c.snapshot.entry_key(entry_idx as usize);
        if c.selected_keys.contains(&key) {
            sources.push(dir.join_child(key.as_slice()));
        }
    }
    Some(CapturedSelection {
        committed_dir: dir.clone(),
        sources,
    })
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
            target: loc,
            title: "Err".into(),
            detail: "Denied".into(),
            can_go_back: false,
            after_partial: false,
        });
        let errored = CommandEligibility::compute(&tab, true, false);
        assert!(!errored.can_delete);
    }
}
