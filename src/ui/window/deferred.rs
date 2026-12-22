//! Dialogs, menus and other modal work that waits until the window state is not borrowed.

use super::*;

pub(super) enum DeferredUiAction {
    PopupMenu {
        items: Vec<PopupMenuEntry>,
        pt: POINT,
        kind: PopupKind,
        pin_path: Option<WidePath>,
    },
    MessageInfo {
        title: String,
        msg: String,
    },
    MessageInfoCopyable {
        title: String,
        msg: String,
        copy_text: String,
    },
    MessageError {
        title: String,
        msg: String,
    },
    OperationSummary {
        title: String,
        heading: String,
        body: String,
        details: Option<String>,
        icon: MessageIcon,
        copy_text: Option<String>,
    },
    ConfirmRecycle {
        sources: Vec<WidePath>,
        folder_name: String,
    },
    ConfirmPermanentDelete {
        sources: Vec<WidePath>,
        folder_name: String,
        reason: Option<String>,
        /// Set when the question follows a delete that was not recycled, not a direct command.
        veto: Option<RecycleVetoPrompt>,
    },
    ConfirmExtRename {
        dir: WidePath,
        old_name_u16: Vec<u16>,
        new_name: String,
        expected_id: Option<FileIdentity>,
    },
    ConfirmCloseWhileBusy,
    OpenQuickLook {
        target: WidePath,
        is_dir: bool,
        label: &'static str,
    },
    ShowChooseDetails,
    ReorderDetailsColumns(Vec<String>),
    StartDrag(Vec<WidePath>),
    PickEverythingExe,
    PickCompanionExe(CompanionApp),
    ShowProperties(WidePath),
    ShowPropertiesMulti(Vec<WidePath>),
    ShowDriveProperties(WidePath),
    ShowRecycleItemProperties(RecycleItemMeta),
    ShowRecycleBinProperties,
    OpenShellMoreOptions {
        paths: Vec<WidePath>,
        pt: POINT,
    },
    RunAsAdmin(WidePath),
    DisconnectDrive(WidePath),
    ConfirmUpdate(UpdateInfo),
    ResolveTransferConflict(Arc<TransferControl>, ConflictPrompt),
    ResolveLockedFile(Arc<TransferControl>, LockedFilePrompt),
    ConfirmElevatedRetry {
        verb: ElevatedVerb,
        sources: Vec<WidePath>,
        dest: Option<WidePath>,
        detail: String,
    },
    MultiRename {
        dir: WidePath,
        items: Vec<MultiRenameItem>,
        existing_names: Vec<String>,
    },
    SelectByPattern,
    ArchivePasswordPrompt {
        archive: WidePath,
        inner_paths: Vec<String>,
        intent: ArchiveTempIntent,
        /// The Quick Look request that needs the password.
        request: u64,
        wrong_prev: bool,
    },
    ArchiveExtractPasswordPrompt {
        sources: Vec<WidePath>,
        destination: WidePath,
        wrong_prev: bool,
    },
    ShowFolderPicker {
        mode: PickerDialogMode,
        captured: Option<CapturedTransferSources>,
    },
    OpenWithDialog(WidePath),
    OpenFileViaShell(WidePath),
    OpenTerminalHere(WidePath),
    ShowInExplorer {
        path: WidePath,
        select_item: bool,
    },
    ConfigureDefaultExplorer,
    ConfirmEject(WidePath),
    ConfirmDeleteFromRecycle {
        sources: Vec<WidePath>,
    },
    ConfirmEmptyRecycleBin {
        summary: Option<(u64, u64)>,
    },
    OpenRecycleBinInExplorer,
    PickExtractFolder {
        archive: WidePath,
        inner_filter: Vec<String>,
    },
    ShowRecentOpDetail {
        summary: String,
        detail: String,
        reveal_target: Option<(WidePath, Vec<EntryKey>)>,
    },
    OpenCommandPalette,
}

impl WindowInner {
    fn build_picker_session_data(
        &self,
        exclude_this_pc: bool,
    ) -> (Option<Location>, Vec<PickerCandidate>, HashSet<String>) {
        let current_loc = self.active_tab().visible_location().clone();
        let recent_locs: Vec<Location> = self
            .recent_destinations
            .iter()
            .cloned()
            .map(Location::FsPath)
            .collect();
        let mut candidates = build_candidates(
            &self.tabs,
            &self.settings.pins,
            Some(&current_loc),
            &recent_locs,
        );
        let mut seen_keys: HashSet<String> = candidates
            .iter()
            .map(|c| c.location.edit_string().to_lowercase())
            .collect();
        let mut child_dir_keys = HashSet::new();
        let base_view_for_picker = self
            .active_tab()
            .saved_base_view
            .as_ref()
            .or(self.active_tab().committed.as_ref());
        if let Some(view) = base_view_for_picker
            && !view.snapshot.is_recursive_search()
            && !matches!(view.location, Location::RecycleBin)
        {
            for ei in 0..view.snapshot.entries.len() {
                let rec = &view.snapshot.entries[ei];
                if !rec.is_dir() {
                    continue;
                }
                if !is_entry_visible(
                    rec.attrs,
                    view.show_hidden,
                    self.settings.show_protected_system,
                ) {
                    continue;
                }
                let name_u16 = view.snapshot.name_slice(ei);
                let loc = match &view.location {
                    Location::ThisPc => Location::FsPath(WidePath::from_slice(name_u16)),
                    Location::RecycleBin | Location::Archive { .. } => continue,
                    Location::FsPath(_) => Location::FsPath(view.snapshot.entry_full_path(ei)),
                };
                let key = loc.edit_string().to_lowercase();
                child_dir_keys.insert(key.clone());
                if seen_keys.insert(key) {
                    candidates.push(PickerCandidate {
                        label: loc.title_name(),
                        detail: loc.edit_string(),
                        location: loc,
                        source: PickerSourceKind::Parent,
                        tab_index: None,
                        score: 12,
                    });
                }
            }
        }
        if exclude_this_pc {
            candidates.retain(|c| {
                !matches!(
                    c.location,
                    Location::ThisPc | Location::RecycleBin | Location::Archive { .. }
                )
            });
        } else if seen_keys.insert("recycle bin".to_string()) {
            candidates.push(PickerCandidate {
                label: "Recycle Bin".to_string(),
                detail: "Recycle Bin".to_string(),
                location: Location::RecycleBin,
                source: PickerSourceKind::Recent,
                tab_index: None,
                score: 5,
            });
        }
        (Some(current_loc), candidates, child_dir_keys)
    }
}

fn pick_exe_dialog(owner: HWND, title: &str) -> Option<String> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog.SetOptions(opts | FOS_FILEMUSTEXIST).ok()?;
        let title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        if dialog.Show(Some(owner)).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = WidePath::from_slice(pwstr.as_wide()).to_string_lossy();
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Some(s)
    }
}

fn pick_everything_exe(owner: HWND) -> Option<String> {
    pick_exe_dialog(owner, "Locate Everything.exe")
}

fn pick_folder_dialog(owner: HWND, title: &str) -> Option<WidePath> {
    unsafe {
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let opts = dialog.GetOptions().ok()?;
        dialog
            .SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM)
            .ok()?;
        let title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let _ = dialog.SetTitle(PCWSTR(title_w.as_ptr()));
        if dialog.Show(Some(owner)).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let wp = WidePath::from_slice(pwstr.as_wide());
        CoTaskMemFree(Some(pwstr.0 as *const _));
        Some(wp)
    }
}

fn show_info_box(owner: HWND, palette: &Palette, title: &str, msg: &str, copy_text: Option<&str>) {
    let opts = MessageDialogOptions {
        title,
        heading: None,
        body: msg,
        details: None,
        icon: MessageIcon::Info,
        buttons: MessageButtons::Ok,
        default_button: MessageResult::Ok,
        copy_text,
    };
    let _ = show_message_dialog_palette(owner, palette, &opts);
}

fn restore_focus_if_main_focused(state: &Rc<RefCell<WindowInner>>) {
    let target = {
        let Ok(inner) = state.try_borrow() else {
            return;
        };
        if inner.in_modal_prompt
            || inner.focused_chrome_idx.is_some()
            || inner.inline_mode.is_some()
            || inner.address_editing
        {
            return;
        }
        if unsafe { GetForegroundWindow() } != inner.hwnd {
            return;
        }
        let foc = unsafe { GetFocus() };
        if foc != inner.hwnd && !foc.0.is_null() {
            return;
        }
        inner.compute_restore_focus_target()
    };
    if let Some(target_hwnd) = target {
        unsafe {
            let _ = SetFocus(Some(target_hwnd));
            let _ = InvalidateRect(Some(target_hwnd), None, false);
        }
    }
}

pub(super) fn build_delete_confirm_options<'a>(
    title: &'a str,
    body: &'a str,
) -> MessageDialogOptions<'a> {
    MessageDialogOptions {
        title,
        heading: None,
        body,
        details: None,
        icon: MessageIcon::Warning,
        buttons: MessageButtons::YesNo,
        default_button: MessageResult::Yes,
        copy_text: None,
    }
}

/// This question appears by itself while the user may be typing, so Enter must not delete.
pub(super) fn apply_recycle_veto<'a>(
    opts: &mut MessageDialogOptions<'a>,
    veto: &'a RecycleVetoPrompt,
) {
    opts.default_button = MessageResult::No;
    opts.details = veto.details.as_deref();
}

/// Marks that a dialog or menu is open. One can open over another, for example a question of a
/// running transfer, so the end of the guard brings back what was there before it.
pub(super) struct ModalPromptGuard<'a> {
    state: &'a Rc<RefCell<WindowInner>>,
    was_in_prompt: bool,
}

impl<'a> ModalPromptGuard<'a> {
    pub(super) fn enter(state: &'a Rc<RefCell<WindowInner>>) -> Self {
        let was_in_prompt = {
            let mut inner = state.borrow_mut();
            inner.remember_current_focus_child();
            std::mem::replace(&mut inner.in_modal_prompt, true)
        };
        Self {
            state,
            was_in_prompt,
        }
    }
}

impl Drop for ModalPromptGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut inner) = self.state.try_borrow_mut() {
            inner.in_modal_prompt = self.was_in_prompt;
        }
    }
}

pub(super) fn drain_deferred_ui(state: &Rc<RefCell<WindowInner>>) {
    flush_win_sync(state);
    let mut ran_any = false;
    loop {
        // Borrowed means that a control sent a notification from inside one of our own calls to
        // it. Such a notification cannot have queued anything, and the code that made the call
        // drains the queue itself.
        let Ok(mut inner) = state.try_borrow_mut() else {
            break;
        };
        let Some(action) = inner.deferred_ui.take() else {
            break;
        };
        drop(inner);
        ran_any = true;
        let hwnd = state.borrow().hwnd;
        match action {
            DeferredUiAction::PopupMenu {
                items,
                pt,
                kind,
                pin_path,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, dpi) = {
                    let inner = state.borrow();
                    (inner.theme.palette, inner.dpi.dpi)
                };
                unsafe {
                    let _ = SetForegroundWindow(hwnd);
                }
                let cmd = show_popup_menu(hwnd, pt, &items, palette, dpi);
                unsafe {
                    let _ = PostMessageW(Some(hwnd), 0, WPARAM(0), LPARAM(0));
                }
                drop(_guard);
                state
                    .borrow_mut()
                    .dispatch_popup_command(kind, cmd, pin_path);
            }
            DeferredUiAction::MessageInfo { title, msg } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                show_info_box(hwnd, &palette, &title, &msg, None);
            }
            DeferredUiAction::MessageInfoCopyable {
                title,
                msg,
                copy_text,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                show_info_box(hwnd, &palette, &title, &msg, Some(&copy_text));
            }
            DeferredUiAction::MessageError { title, msg } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let opts = MessageDialogOptions {
                    title: &title,
                    heading: None,
                    body: &msg,
                    details: None,
                    icon: MessageIcon::Error,
                    buttons: MessageButtons::Ok,
                    default_button: MessageResult::Ok,
                    copy_text: None,
                };
                let _ = show_message_dialog_palette(hwnd, &palette, &opts);
            }
            DeferredUiAction::OperationSummary {
                title,
                heading,
                body,
                details,
                icon,
                copy_text,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let opts = MessageDialogOptions {
                    title: &title,
                    heading: Some(&heading),
                    body: &body,
                    details: details.as_deref(),
                    icon,
                    buttons: MessageButtons::Ok,
                    default_button: MessageResult::Ok,
                    copy_text: copy_text.as_deref(),
                };
                let _ = show_message_dialog_palette(hwnd, &palette, &opts);
            }
            DeferredUiAction::ConfirmRecycle {
                sources,
                folder_name,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let desc = if sources.len() == 1 {
                    format!("'{}'", sources[0].display_name())
                } else {
                    format!("{} selected items", sources.len())
                };
                let prompt = format!(
                    "Move {desc} in \"{folder_name}\" to the Recycle Bin?\n\nYou can restore items from the Recycle Bin later."
                );
                let opts = build_delete_confirm_options("Confirm Delete", &prompt);
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let hwnd_main = inner.hwnd;
                    let sources_meta = sources.clone();
                    let ops = inner.ensure_ops_sta();
                    match ops.submit(WriteVerb::Recycle, sources, None, false, hwnd_main) {
                        Ok(op_id) => {
                            inner.pending_op_meta.insert(
                                op_id,
                                PendingOpMeta {
                                    sources: sources_meta,
                                    dest: None,
                                    suppress_undo: false,
                                    undo_transition: None,
                                    kept_selection: None,
                                },
                            );
                            if let Some(ref tw) = inner.transfer_win {
                                tw.set_queued_count(ops.queued_count());
                            }
                            inner.refresh_chrome_only();
                            unsafe {
                                SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                            }
                        }
                        Err(e) => {
                            inner.deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Delete".to_string(),
                                msg: e.message(),
                            });
                        }
                    }
                }
            }
            DeferredUiAction::ConfirmPermanentDelete {
                sources,
                folder_name,
                reason,
                veto,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let desc = if sources.len() == 1 {
                    format!("'{}'", sources[0].display_name())
                } else {
                    format!("{} selected items", sources.len())
                };
                let prompt = if let Some(ref veto) = veto {
                    veto.body.clone()
                } else if let Some(why) = reason {
                    format!(
                        "{why}\n\nPermanently delete {desc} in \"{folder_name}\" instead? This cannot be undone."
                    )
                } else {
                    format!(
                        "Permanently delete {desc} in \"{folder_name}\"?\n\nThis skips the Recycle Bin and cannot be undone."
                    )
                };
                let mut opts = build_delete_confirm_options("Confirm Permanent Delete", &prompt);
                if let Some(ref veto) = veto {
                    apply_recycle_veto(&mut opts, veto);
                }
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let hwnd_main = inner.hwnd;
                    let sources_meta = sources.clone();
                    let ops = inner.ensure_ops_sta();
                    let submitted = match veto {
                        Some(v) => ops.submit_confirmed_delete(sources, v.identities, hwnd_main),
                        None => {
                            ops.submit(WriteVerb::PermanentDelete, sources, None, false, hwnd_main)
                        }
                    };
                    match submitted {
                        Ok(op_id) => {
                            inner.pending_op_meta.insert(
                                op_id,
                                PendingOpMeta {
                                    sources: sources_meta,
                                    dest: None,
                                    suppress_undo: false,
                                    undo_transition: None,
                                    kept_selection: None,
                                },
                            );
                            if let Some(ref tw) = inner.transfer_win {
                                tw.set_queued_count(ops.queued_count());
                            }
                            inner.refresh_chrome_only();
                            unsafe {
                                SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                            }
                        }
                        Err(e) => {
                            inner.deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Permanent Delete".to_string(),
                                msg: e.message(),
                            });
                        }
                    }
                }
            }
            DeferredUiAction::ConfirmExtRename {
                dir,
                old_name_u16,
                new_name,
                expected_id,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let opts = MessageDialogOptions {
                    title: "Rename",
                    heading: None,
                    body: "If you change a file name extension, the file might become unusable.\n\nAre you sure you want to change it?",
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::YesNo,
                    default_button: MessageResult::No,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    state
                        .borrow_mut()
                        .finish_rename(&dir, &old_name_u16, &new_name, expected_id);
                }
            }
            DeferredUiAction::ConfirmCloseWhileBusy => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let opts = MessageDialogOptions {
                    title: "File operation in progress",
                    heading: None,
                    body: "A file operation is still running.\n\nPress OK to request cancellation and wait for shutdown, or Cancel to keep the window open.",
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::OkCancel,
                    default_button: MessageResult::Cancel,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Ok {
                    let mut inner = state.borrow_mut();
                    if let Some(ref ops) = inner.ops_sta {
                        ops.request_cancel();
                    }
                    inner.close_after_ops = true;
                }
            }
            DeferredUiAction::StartDrag(sources) => {
                let _guard = ModalPromptGuard::enter(state);
                start_shell_drag(&sources);
            }
            DeferredUiAction::ShowChooseDetails => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, catalog, current_cols) = {
                    let mut inner = state.borrow_mut();
                    if !inner.column_catalog_loaded {
                        inner.column_catalog = enumerate_os_column_descriptors();
                        inner.column_catalog_loaded = true;
                    }
                    (
                        inner.theme.palette,
                        inner.column_catalog.clone(),
                        inner.settings.effective_details_columns(),
                    )
                };
                let chosen = show_choose_details_dialog(hwnd, &palette, &catalog, &current_cols);
                drop(_guard);
                if let Some(new_cols) = chosen {
                    state.borrow_mut().apply_details_columns(new_cols);
                    flush_win_sync(state);
                }
            }
            DeferredUiAction::ReorderDetailsColumns(new_cols) => {
                state.borrow_mut().apply_details_columns(new_cols);
                flush_win_sync(state);
            }
            DeferredUiAction::PickEverythingExe => {
                let _guard = ModalPromptGuard::enter(state);
                if let Some(p) = pick_everything_exe(hwnd) {
                    drop(_guard);
                    let mut inner = state.borrow_mut();
                    inner.settings.everything_mode = EverythingMode::Custom;
                    inner.settings.everything_custom_path = p;
                    inner.dirty_settings.everything = true;
                    inner.everything_available = None;
                    inner.companion_icons.invalidate(AppIconSlot::Everything);
                    inner.request_settings_save();
                }
            }
            DeferredUiAction::PickCompanionExe(app) => {
                let _guard = ModalPromptGuard::enter(state);
                let title = format!("Locate {} executable", app.display_name());
                if let Some(p) = pick_exe_dialog(hwnd, &title) {
                    drop(_guard);
                    let mut inner = state.borrow_mut();
                    match app {
                        CompanionApp::LightPad => {
                            inner.settings.lightpad_mode = EverythingMode::Custom;
                            inner.settings.lightpad_custom_path = p;
                            inner.lightpad_available = None;
                            inner.companion_icons.invalidate(AppIconSlot::LightPad);
                        }
                        CompanionApp::LightFrame => {
                            inner.settings.lightframe_mode = EverythingMode::Custom;
                            inner.settings.lightframe_custom_path = p;
                            inner.lightframe_available = None;
                            inner.companion_icons.invalidate(AppIconSlot::LightFrame);
                        }
                    }
                    inner.dirty_settings.companions = true;
                    inner.request_settings_save();
                }
            }
            DeferredUiAction::ShowProperties(path) => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, lp_avail, lf_avail, probes) = {
                    let mut inner = state.borrow_mut();
                    let lp = inner.is_companion_available(CompanionApp::LightPad);
                    let lf = inner.is_companion_available(CompanionApp::LightFrame);
                    (inner.theme.palette, lp, lf, inner.jobs.path_probes())
                };
                let action_res =
                    show_properties_dialog(hwnd, &path, &palette, lp_avail, lf_avail, &probes);
                drop(_guard);
                match action_res {
                    PropertiesDialogAction::OpenInLightPad => {
                        let (mode, custom) = {
                            let inner = state.borrow();
                            (
                                inner.settings.lightpad_mode,
                                inner.settings.lightpad_custom_path.clone(),
                            )
                        };
                        if let Err(err) = launch_companion(
                            CompanionApp::LightPad,
                            mode,
                            &custom,
                            std::slice::from_ref(&path),
                        ) {
                            state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "LightPad".to_string(),
                                msg: err,
                            });
                        }
                    }
                    PropertiesDialogAction::OpenInLightFrame => {
                        let (mode, custom) = {
                            let inner = state.borrow();
                            (
                                inner.settings.lightframe_mode,
                                inner.settings.lightframe_custom_path.clone(),
                            )
                        };
                        if let Err(err) = launch_companion(
                            CompanionApp::LightFrame,
                            mode,
                            &custom,
                            std::slice::from_ref(&path),
                        ) {
                            state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "LightFrame".to_string(),
                                msg: err,
                            });
                        }
                    }
                    PropertiesDialogAction::OpenWindowsProperties => {
                        if let Err(err) = open_shell_properties(hwnd, &path) {
                            state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Windows Properties".to_string(),
                                msg: err,
                            });
                        }
                    }
                    PropertiesDialogAction::Closed => {}
                }
            }
            DeferredUiAction::ShowPropertiesMulti(paths) => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_multi_shell_properties(hwnd, &paths);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Properties".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::ShowDriveProperties(path) => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_shell_properties(hwnd, &path);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Properties".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::ShowRecycleItemProperties(meta) => {
                // First try O(1) direct ParseDisplayName lookup (never enumerates Recycle Bin).
                // If unsupported, dispatch the enumeration fallback to a background STA worker so
                // the UI thread never blocks on large Recycle Bins.
                let _guard = ModalPromptGuard::enter(state);
                let direct = try_open_recycle_item_properties_direct(hwnd, &meta);
                drop(_guard);
                if direct.is_err() {
                    let owner_raw = hwnd.0 as isize;
                    let _ = std::thread::Builder::new()
                        .name("lc-rb-props".into())
                        .spawn(move || {
                            let _ =
                                open_recycle_item_properties_sta(HWND(owner_raw as *mut _), &meta);
                        });
                }
            }
            DeferredUiAction::ShowRecycleBinProperties => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_recycle_bin_properties(hwnd);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Recycle Bin Properties".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::OpenShellMoreOptions { paths, pt } => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_shell_context_menu(hwnd, &paths, pt.x, pt.y);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "More options".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::RunAsAdmin(path) => {
                let _guard = ModalPromptGuard::enter(state);
                let res = run_as_administrator(hwnd, &path);
                drop(_guard);
                if let Err(err) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Run as administrator".to_string(),
                        msg: err,
                    });
                }
            }
            DeferredUiAction::DisconnectDrive(root) => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let prompt = format!(
                    "Disconnect mapped network drive \"{}\"?",
                    root.display_name()
                );
                let opts = MessageDialogOptions {
                    title: "Disconnect Network Drive",
                    heading: None,
                    body: &prompt,
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::YesNo,
                    default_button: MessageResult::No,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    match disconnect_network_drive(&root) {
                        Ok(()) => {
                            let mut inner = state.borrow_mut();
                            inner.status_banner_notice =
                                Some(format!("Disconnected {}.", root.display_name()));
                            inner.maybe_refresh_drives(true);
                            if inner
                                .active_tab()
                                .visible_location()
                                .as_fs_path()
                                .is_some_and(|p| same_drive_letter(p, &root))
                            {
                                let active = inner.active_tab;
                                inner.start_navigation(active, Location::ThisPc, None, None);
                            }
                            inner.pending_sync.repaint_main = true;
                        }
                        Err(msg) => {
                            state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Disconnect Network Drive".to_string(),
                                msg,
                            });
                        }
                    }
                }
            }
            DeferredUiAction::ConfirmUpdate(info) => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let accepted = show_update_dialog(hwnd, &info, &palette);
                drop(_guard);
                if accepted {
                    state.borrow_mut().start_update_install(info);
                }
            }
            DeferredUiAction::ResolveTransferConflict(ctrl, prompt) => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let decision = show_conflict_dialog(hwnd, &prompt, &palette);
                drop(_guard);
                ctrl.resolve_conflict(decision);
            }
            DeferredUiAction::ResolveLockedFile(ctrl, prompt) => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                if let Some(shortage) = prompt.shortage {
                    let body = format!(
                        "The files need about {}, but only {} is free there.\nFree up some space and choose Try Again, or continue until the space runs out.",
                        format_transfer_bytes(shortage.needed),
                        format_transfer_bytes(shortage.free)
                    );
                    let details = format!("Destination: {}", prompt.path);
                    let opts = MessageDialogOptions {
                        title: "Not Enough Space",
                        heading: Some("The files may not fit at the destination"),
                        body: &body,
                        details: Some(&details),
                        icon: MessageIcon::Warning,
                        buttons: MessageButtons::RetryContinueCancel,
                        default_button: MessageResult::Retry,
                        copy_text: None,
                    };
                    let res = show_message_dialog_palette(hwnd, &palette, &opts);
                    drop(_guard);
                    ctrl.resolve_locked_file(match res {
                        MessageResult::Retry => LockedFileResolution::Retry,
                        MessageResult::Skip => LockedFileResolution::Skip,
                        _ => LockedFileResolution::Cancel,
                    });
                    continue;
                }
                let heading = if prompt.locking_processes.is_empty() {
                    "This file is currently in use"
                } else {
                    "This file is open in another app"
                };
                let body = if prompt.locking_processes.is_empty() {
                    format!(
                        "{}\nClose any app using this file and choose Try Again, or skip it.",
                        prompt.error_message
                    )
                } else {
                    "Close the app below and choose Try Again, or skip this file.".to_string()
                };
                let mut detail_lines = vec![format!("File: {}", prompt.file_name)];
                if let (Some(parent), _) = split_parent_and_leaf(&prompt.path) {
                    detail_lines.push(format!("Folder: {parent}"));
                }
                if prompt.locking_processes.len() == 1 {
                    detail_lines.push(format!("Open in: {}", prompt.locking_processes[0]));
                } else if !prompt.locking_processes.is_empty() {
                    detail_lines.push("Open in:".to_string());
                    for proc_name in &prompt.locking_processes {
                        detail_lines.push(format!("  {proc_name}"));
                    }
                }
                let details = detail_lines.join("\n");
                let opts = MessageDialogOptions {
                    title: "File in Use",
                    heading: Some(heading),
                    body: &body,
                    details: Some(&details),
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::RetrySkipAllCancel,
                    default_button: MessageResult::Retry,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                let resolution = match res {
                    MessageResult::Retry => LockedFileResolution::Retry,
                    MessageResult::Skip => LockedFileResolution::Skip,
                    MessageResult::SkipAll => LockedFileResolution::SkipAll,
                    _ => LockedFileResolution::Cancel,
                };
                ctrl.resolve_locked_file(resolution);
            }
            DeferredUiAction::ConfirmElevatedRetry {
                verb,
                sources,
                dest,
                detail,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let body = format!(
                    "Administrator permission is required to complete this operation.\n\n{detail}\n\nRetry as Administrator?"
                );
                let opts = MessageDialogOptions {
                    title: "Permission Required",
                    heading: Some("Administrator permission required"),
                    body: &body,
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::YesNo,
                    default_button: MessageResult::Yes,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let _guard2 = ModalPromptGuard::enter(state);
                    let elev_res = execute_elevated_file_op(hwnd, verb, &sources, dest.as_ref());
                    drop(_guard2);
                    state.borrow_mut().finish_elevated_op(verb, elev_res);
                }
            }
            DeferredUiAction::MultiRename {
                dir,
                items,
                existing_names,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let name_path = |item: &MultiRenameItem| {
                    dir.join_child(&item.name.encode_utf16().collect::<Vec<u16>>())
                };
                let chosen = ChosenItems::read(items.iter().map(name_path).collect());
                let planned = show_multi_rename_dialog(hwnd, &palette, &items, &existing_names);
                drop(_guard);
                if let Some(pairs) = planned
                    && !pairs.is_empty()
                {
                    state
                        .borrow_mut()
                        .dispatch_multi_rename(&dir, &pairs, chosen);
                }
            }
            DeferredUiAction::SelectByPattern => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let pat = show_text_input_modal(
                    hwnd,
                    &palette,
                    "Select by Pattern",
                    "Enter wildcard or filter pattern (e.g. *.png;*.jpg, >10MB, dir:):",
                    "*.*",
                    false,
                );
                drop(_guard);
                if let Some(p) = pat {
                    state.borrow_mut().apply_select_by_pattern(&p);
                }
            }
            DeferredUiAction::OpenQuickLook {
                target,
                is_dir,
                label,
            } => {
                let (palette, probes) = {
                    let inner = state.borrow();
                    (inner.theme.palette, inner.jobs.path_probes())
                };
                match QuickLookWindow::create(hwnd, palette, probes) {
                    Ok(ql) => {
                        ql.show_item(&target, is_dir, label);
                        let prev = {
                            let mut inner = state.borrow_mut();
                            inner.quicklook.replace(ql)
                        };
                        if let Some(old_ql) = prev {
                            old_ql.close();
                        }
                    }
                    Err(msg) => {
                        state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                            title: "Quick Look".to_string(),
                            msg,
                        });
                    }
                }
            }
            DeferredUiAction::ArchivePasswordPrompt {
                archive,
                inner_paths,
                intent,
                request,
                wrong_prev,
            } => {
                let jobs = Rc::clone(&state.borrow().jobs);
                let is_wanted = || {
                    intent != ArchiveTempIntent::QuickLook
                        || jobs.is_current_archive_preview(request)
                };
                if !is_wanted() {
                    continue;
                }
                let known = state.borrow().password_entered_since(&archive, wrong_prev);
                let pw = known.or_else(|| {
                    let _guard = ModalPromptGuard::enter(state);
                    let palette = state.borrow().theme.palette;
                    let prompt = if wrong_prev {
                        format!(
                            "Incorrect password for \"{}\". Enter password:",
                            archive.display_name()
                        )
                    } else {
                        format!("Enter password for \"{}\":", archive.display_name())
                    };
                    show_text_input_modal(hwnd, &palette, "Archive Password", &prompt, "", true)
                });
                if let Some(password) = pw {
                    let mut inner = state.borrow_mut();
                    let key = archive.to_string_lossy().to_lowercase();
                    inner.archive_passwords.insert(key, password.clone());
                    if !is_wanted() {
                        continue;
                    }
                    if let (Some(ql), [first]) = (&inner.quicklook, inner_paths.as_slice())
                        && intent == ArchiveTempIntent::QuickLook
                    {
                        ql.show_loading(inner_leaf(first));
                    }
                    let tab_id = inner.active_tab().tab_id;
                    inner.jobs.spawn_extract_archive_temp(
                        tab_id,
                        archive,
                        inner_paths,
                        Some(password),
                        intent,
                    );
                }
            }
            DeferredUiAction::ArchiveExtractPasswordPrompt {
                sources,
                destination,
                wrong_prev,
            } => {
                let Some(archive_name) = sources.first().map(|p| p.display_name()) else {
                    continue;
                };
                let known = sources
                    .first()
                    .and_then(|a| state.borrow().password_entered_since(a, wrong_prev));
                let pw = known.or_else(|| {
                    let _guard = ModalPromptGuard::enter(state);
                    let palette = state.borrow().theme.palette;
                    let prompt = if wrong_prev {
                        format!("Incorrect password for \"{archive_name}\". Enter password:")
                    } else {
                        format!("Enter password for \"{archive_name}\":")
                    };
                    show_text_input_modal(hwnd, &palette, "Archive Password", &prompt, "", true)
                });
                if let Some(password) = pw {
                    let mut inner = state.borrow_mut();
                    if let Some(archive) = sources.first() {
                        inner
                            .archive_passwords
                            .insert(archive.to_string_lossy().to_lowercase(), password);
                    }
                    inner.submit_archive_op(
                        WriteVerb::ExtractArchive,
                        sources,
                        destination.clone(),
                        destination,
                    );
                }
            }
            DeferredUiAction::ShowFolderPicker { mode, captured } => {
                let _guard = ModalPromptGuard::enter(state);
                let exclude_this_pc = !matches!(mode, PickerDialogMode::GoTo);
                let (palette, dpi, current_loc, candidates, child_dir_keys) = {
                    let inner = state.borrow();
                    let (cur, cands, child_keys) = inner.build_picker_session_data(exclude_this_pc);
                    (inner.theme.palette, inner.dpi, cur, cands, child_keys)
                };
                let picker_theme = ThemeResources::new(palette, dpi.dpi);
                let loc_table: RefCell<Vec<Location>> = RefCell::new(Vec::new());
                let id_map: RefCell<HashMap<String, usize>> = RefCell::new(HashMap::new());
                let selection = show_folder_picker(hwnd, &picker_theme, &dpi, mode, |query| {
                    let mut ranked = filter_and_rank(&candidates, query, current_loc.as_ref());
                    if exclude_this_pc {
                        ranked.retain(|c| {
                            !matches!(
                                c.location,
                                Location::ThisPc | Location::RecycleBin | Location::Archive { .. }
                            )
                        });
                    }
                    let mut locs = loc_table.borrow_mut();
                    let mut ids = id_map.borrow_mut();
                    ranked
                        .into_iter()
                        .map(|c| {
                            let dedup_key = c.location.edit_string().to_lowercase();
                            let id = if let Some(&existing_id) = ids.get(&dedup_key) {
                                existing_id
                            } else {
                                let next_id = locs.len();
                                locs.push(c.location.clone());
                                ids.insert(dedup_key, next_id);
                                next_id
                            };
                            let badge = picker_badge_for_candidate(&c, &child_dir_keys).to_string();
                            PickerDisplayItem {
                                id,
                                title: c.label,
                                subtitle: String::new(),
                                badge,
                                path_display: c.detail,
                            }
                        })
                        .collect()
                });
                drop(picker_theme);
                drop(_guard);

                if let Some(sel) = selection
                    && let Some(chosen_loc) = loc_table.borrow().get(sel.item_id).cloned()
                {
                    match mode {
                        PickerDialogMode::GoTo => {
                            let mut inner = state.borrow_mut();
                            if sel.open_in_new_tab {
                                inner.open_tab(chosen_loc, true);
                            } else {
                                let existing_idx = inner.tabs.iter().position(|t| {
                                    locations_equal_ci(t.visible_location(), &chosen_loc)
                                });
                                if let Some(idx) = existing_idx {
                                    if idx != inner.active_tab {
                                        inner.switch_to_tab(idx);
                                    } else {
                                        inner.pending_sync.focus_target = Some(inner.listview.hwnd);
                                    }
                                } else {
                                    let active = inner.active_tab;
                                    inner.start_navigation(active, chosen_loc, None, None);
                                }
                            }
                        }
                        PickerDialogMode::MoveTo { .. } | PickerDialogMode::CopyTo { .. } => {
                            let is_move = matches!(mode, PickerDialogMode::MoveTo { .. });
                            let Location::FsPath(dest_dir) = chosen_loc else {
                                state.borrow_mut().deferred_ui =
                                    Some(DeferredUiAction::MessageError {
                                        title: if is_move { "Move" } else { "Copy" }.to_string(),
                                        msg: "Destination must be a filesystem folder.".to_string(),
                                    });
                                continue;
                            };
                            let Some(cap) = captured else {
                                continue;
                            };
                            // The file worker checks that they are still the chosen ones.
                            state.borrow_mut().dispatch_checked_transfer(
                                cap.sources,
                                dest_dir,
                                is_move,
                                None,
                                Some(cap.items),
                            );
                        }
                        PickerDialogMode::CommandPalette => {}
                    }
                }
            }
            DeferredUiAction::OpenWithDialog(path) => {
                let _guard = ModalPromptGuard::enter(state);
                let res = open_with_dialog(&path, hwnd);
                drop(_guard);
                if let Err(msg) = res {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Open with".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::OpenFileViaShell(path) => {
                // No borrow is held here: ShellExecuteExW can pump messages.
                if let Err(msg) = open_with_default_verb(hwnd, &path) {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Open".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::OpenTerminalHere(dir) => {
                if let Err(msg) = open_terminal_at(&dir) {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Open terminal".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::ShowInExplorer { path, select_item } => {
                if let Err(msg) = show_in_file_explorer(&path, select_item) {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Show in File Explorer".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::ConfigureDefaultExplorer => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, open_in_tab) = {
                    let inner = state.borrow();
                    (
                        inner.theme.palette,
                        inner.settings.open_external_in_existing_window,
                    )
                };
                let res = show_default_explorer_dialog(hwnd, &palette, open_in_tab);
                drop(_guard);
                let mut inner = state.borrow_mut();
                if res.open_external_in_existing_window
                    != inner.settings.open_external_in_existing_window
                {
                    inner.settings.open_external_in_existing_window =
                        res.open_external_in_existing_window;
                    inner.dirty_settings.default_explorer = true;
                    inner.request_settings_save();
                }
                if let Some(msg) = res.status_notice {
                    inner.status_banner_notice = Some(msg);
                    inner.layout_children();
                    inner.pending_sync.repaint_main = true;
                }
            }
            DeferredUiAction::ConfirmEject(root) => {
                let _guard = ModalPromptGuard::enter(state);
                let (palette, label) = {
                    let inner = state.borrow();
                    let lbl = inner
                        .drives
                        .iter()
                        .find(|drive| same_drive_letter(&root, &drive.root))
                        .map(|drive| drive.list_name())
                        .unwrap_or_else(|| root.display_name());
                    (inner.theme.palette, lbl)
                };
                let prompt = format!("Eject {label}?\n\nClose files on this drive first.");
                let opts = MessageDialogOptions {
                    title: "Eject drive",
                    heading: None,
                    body: &prompt,
                    details: None,
                    icon: MessageIcon::Warning,
                    buttons: MessageButtons::YesNo,
                    default_button: MessageResult::No,
                    copy_text: None,
                };
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let allowed = inner
                        .drives
                        .iter()
                        .any(|drive| same_drive_letter(&root, &drive.root) && eject_allowed(drive));
                    if !allowed {
                        inner.status_banner_notice =
                            Some("That drive can no longer be ejected.".to_string());
                        inner.layout_children();
                        inner.pending_sync.repaint_main = true;
                    } else if !inner.eject_busy {
                        if inner
                            .watched_dir
                            .as_ref()
                            .is_some_and(|w| same_drive_letter(w, &root))
                        {
                            inner.watcher.take();
                            inner.watched_dir = None;
                        }
                        inner.eject_busy = true;
                        inner.jobs.spawn_eject(root);
                    }
                }
            }
            DeferredUiAction::ConfirmDeleteFromRecycle { sources } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let desc = if sources.len() == 1 {
                    "this item".to_string()
                } else {
                    format!("these {} items", sources.len())
                };
                let prompt = format!(
                    "Are you sure you want to permanently delete {desc} from the Recycle Bin?\n\nThis cannot be undone."
                );
                let opts = build_delete_confirm_options("Delete from Recycle Bin", &prompt);
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let hwnd_main = inner.hwnd;
                    let ops = inner.ensure_ops_sta();
                    match ops.submit(
                        WriteVerb::DeleteFromRecycle,
                        sources,
                        None,
                        false,
                        hwnd_main,
                    ) {
                        Ok(_) => {
                            inner.refresh_chrome_only();
                            unsafe {
                                SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                            }
                        }
                        Err(e) => {
                            inner.deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Delete from Recycle Bin".to_string(),
                                msg: e.message(),
                            });
                        }
                    }
                }
            }
            DeferredUiAction::ConfirmEmptyRecycleBin { summary } => {
                let _guard = ModalPromptGuard::enter(state);
                let palette = state.borrow().theme.palette;
                let prompt = match summary {
                    Some((item_count, total_bytes)) => {
                        let noun = if item_count == 1 { "item" } else { "items" };
                        format!(
                            "Are you sure you want to permanently delete {item_count} {noun} ({}) from the Recycle Bin?\n\nThis cannot be undone.",
                            format_total_size_human(total_bytes)
                        )
                    }
                    None => "Are you sure you want to permanently empty the Recycle Bin?\n\nThis cannot be undone.".to_string(),
                };
                let opts = build_delete_confirm_options("Empty Recycle Bin", &prompt);
                let res = show_message_dialog_palette(hwnd, &palette, &opts);
                drop(_guard);
                if res == MessageResult::Yes {
                    let mut inner = state.borrow_mut();
                    let hwnd_main = inner.hwnd;
                    let ops = inner.ensure_ops_sta();
                    match ops.submit(
                        WriteVerb::EmptyRecycleBin,
                        Vec::new(),
                        None,
                        false,
                        hwnd_main,
                    ) {
                        Ok(_) => {
                            inner.refresh_chrome_only();
                            unsafe {
                                SetTimer(Some(hwnd_main), IDT_TRANSFER_SHOW, 180, None);
                            }
                        }
                        Err(e) => {
                            inner.deferred_ui = Some(DeferredUiAction::MessageError {
                                title: "Empty Recycle Bin".to_string(),
                                msg: e.message(),
                            });
                        }
                    }
                }
            }
            DeferredUiAction::OpenRecycleBinInExplorer => {
                if let Err(msg) = open_recycle_bin_in_explorer() {
                    state.borrow_mut().deferred_ui = Some(DeferredUiAction::MessageError {
                        title: "Open in File Explorer".to_string(),
                        msg,
                    });
                }
            }
            DeferredUiAction::PickExtractFolder {
                archive,
                inner_filter,
            } => {
                let _guard = ModalPromptGuard::enter(state);
                let dest = pick_folder_dialog(hwnd, "Choose Destination Folder for Extraction");
                drop(_guard);
                if let Some(dest_dir) = dest {
                    let mut sources = Vec::with_capacity(1 + inner_filter.len());
                    sources.push(archive);
                    for rel in inner_filter {
                        sources.push(WidePath::from_str_lossless(&rel));
                    }
                    state.borrow_mut().submit_archive_op(
                        WriteVerb::ExtractArchive,
                        sources,
                        dest_dir.clone(),
                        dest_dir,
                    );
                }
            }
            DeferredUiAction::ShowRecentOpDetail {
                summary,
                detail,
                reveal_target,
            } => {
                let pal = state.borrow().theme.palette;
                let has_reveal = reveal_target.is_some();
                let body = if has_reveal {
                    format!("{detail}\n\nReveal completed items in the destination folder?")
                } else {
                    detail.clone()
                };
                let _guard = ModalPromptGuard::enter(state);
                let res = show_message_dialog_palette(
                    hwnd,
                    &pal,
                    &MessageDialogOptions {
                        title: "Recent Operation",
                        heading: Some(&summary),
                        body: &body,
                        details: None,
                        icon: MessageIcon::Info,
                        buttons: if has_reveal {
                            MessageButtons::YesNo
                        } else {
                            MessageButtons::Ok
                        },
                        default_button: if has_reveal {
                            MessageResult::Yes
                        } else {
                            MessageResult::Ok
                        },
                        copy_text: Some(&detail),
                    },
                );
                drop(_guard);
                if res == MessageResult::Yes
                    && let Some((dest_dir, keys)) = reveal_target
                {
                    state.borrow_mut().reveal_transfer_targets(dest_dir, keys);
                }
            }
            DeferredUiAction::OpenCommandPalette => {
                let (entries, palette, dpi) = {
                    let s = state.borrow();
                    let in_flight = s.in_flight_ops();
                    let elig = CommandEligibility::compute_with_in_flight(
                        s.active_tab(),
                        has_clipboard_files(),
                        &in_flight,
                    );
                    let can_ql = s.focused_row_target().is_some()
                        || matches!(s.active_tab().visible_location(), Location::Archive { .. });
                    let is_fs = s.active_tab().visible_location().as_fs_path().is_some();
                    let entries = build_command_reference(
                        &elig,
                        can_ql,
                        s.undo_stack.can_undo(),
                        s.undo_stack.can_redo(),
                        is_fs,
                    );
                    (entries, s.theme.palette, s.dpi)
                };
                let picker_theme = ThemeResources::new(palette, dpi.dpi);
                let entries_for_query = entries.clone();
                let _guard = ModalPromptGuard::enter(state);
                let sel = show_folder_picker(
                    hwnd,
                    &picker_theme,
                    &dpi,
                    PickerDialogMode::CommandPalette,
                    move |query| {
                        filter_command_reference(&entries_for_query, query)
                            .into_iter()
                            .map(|(idx, entry)| {
                                let status = if entry.enabled {
                                    entry.category.to_string()
                                } else {
                                    format!("{} · Unavailable here", entry.category)
                                };
                                PickerDisplayItem {
                                    id: idx,
                                    title: entry.title.to_string(),
                                    subtitle: status,
                                    badge: entry.shortcut.to_string(),
                                    path_display: String::new(),
                                }
                            })
                            .collect()
                    },
                );
                drop(_guard);
                if let Some(choice) = sel
                    && let Some(entry) = entries.get(choice.item_id)
                {
                    if entry.enabled {
                        state.borrow_mut().execute_command(entry.command);
                    } else {
                        let mut s = state.borrow_mut();
                        s.status_banner_notice = Some(format!(
                            "\"{}\" is not available in the current view.",
                            entry.title
                        ));
                        s.refresh_chrome_only();
                    }
                }
            }
        }
        flush_win_sync(state);
    }
    if ran_any {
        restore_focus_if_main_focused(state);
    }
}

/// Compact themed single-line input prompt (for Select by Pattern & Archive Password).
fn show_text_input_modal(
    owner: HWND,
    palette: &Palette,
    title: &str,
    prompt: &str,
    initial: &str,
    is_password: bool,
) -> Option<String> {
    use std::cell::Cell;
    use std::sync::Once;
    use windows::Win32::Graphics::Gdi::{
        CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, FONT_CHARSET, FONT_CLIP_PRECISION,
        FONT_OUTPUT_PRECISION, HBRUSH, HDC, SetBkColor,
    };
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        BS_DEFPUSHBUTTON, BS_PUSHBUTTON, DestroyWindow, DispatchMessageW, ES_AUTOHSCROLL,
        ES_PASSWORD, GetMessageW, IDCANCEL, IDOK, IsDialogMessageW, MSG, TranslateMessage,
        WINDOW_STYLE, WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_SETFONT, WS_EX_DLGMODALFRAME, WS_POPUP,
        WS_SYSMENU,
    };

    struct InputDlgState {
        palette: Palette,
        paper_brush: HBRUSH,
        input_brush: HBRUSH,
        accepted: Cell<bool>,
        done: Cell<bool>,
    }

    unsafe extern "system" fn input_dlg_proc(
        hwnd: HWND,
        msg: u32,
        w: WPARAM,
        l: LPARAM,
    ) -> LRESULT {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const InputDlgState;
        if ptr.is_null() {
            return unsafe { DefWindowProcW(hwnd, msg, w, l) };
        }
        let st = unsafe { &*ptr };
        match msg {
            WM_ERASEBKGND => {
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetClientRect(hwnd, &mut rc);
                    FillRect(HDC(w.0 as *mut _), &rc, st.paper_brush);
                }
                LRESULT(1)
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(w.0 as *mut _);
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.input_bg);
                }
                LRESULT(st.input_brush.0 as isize)
            }
            WM_CTLCOLORSTATIC => {
                let hdc = HDC(w.0 as *mut _);
                unsafe {
                    SetTextColor(hdc, st.palette.text);
                    SetBkColor(hdc, st.palette.page);
                }
                LRESULT(st.paper_brush.0 as isize)
            }
            WM_CTLCOLORBTN => {
                unsafe {
                    SetBkColor(HDC(w.0 as *mut _), st.palette.page);
                }
                LRESULT(st.paper_brush.0 as isize)
            }
            WM_COMMAND => {
                let id = (w.0 & 0xFFFF) as i32;
                if id == IDOK.0 {
                    st.accepted.set(true);
                    st.done.set(true);
                    return LRESULT(0);
                } else if id == IDCANCEL.0 {
                    st.accepted.set(false);
                    st.done.set(true);
                    return LRESULT(0);
                }
                unsafe { DefWindowProcW(hwnd, msg, w, l) }
            }
            WM_CLOSE => {
                st.accepted.set(false);
                st.done.set(true);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
        }
    }

    static REG: Once = Once::new();
    let instance: HINSTANCE = unsafe { GetModuleHandleW(None).map(Into::into).unwrap_or_default() };
    let cls_w: Vec<u16> = "LightCommanderInputDialog\0".encode_utf16().collect();
    REG.call_once(|| {
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(input_dlg_proc),
            hInstance: instance,
            hIcon: load_app_icon(false),
            hIconSm: load_app_icon(true),
            hCursor: unsafe { LoadCursorW(None, IDC_ARROW).unwrap_or_default() },
            lpszClassName: PCWSTR(cls_w.as_ptr()),
            ..Default::default()
        };
        unsafe {
            RegisterClassExW(&wc);
        }
    });

    let dpi = if !owner.0.is_null() {
        let d = unsafe { GetDpiForWindow(owner) };
        if d > 0 { d } else { 96 }
    } else {
        96
    };
    let text_scale = crate::ui::theme::read_text_scale_factor();
    let s = |v: i32| ((v * dpi as i32 + 48) / 96).max(1);
    let sf = |v: i32| ((s(v) * text_scale as i32 + 50) / 100).max(1);
    let win_w = s(440);
    let win_h = s(172).max(sf(160));
    let rc = center_and_clamp_dialog(owner, win_w, win_h);

    let title_w: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let Ok(dlg) = (unsafe {
        CreateWindowExW(
            WS_EX_DLGMODALFRAME,
            PCWSTR(cls_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            WS_POPUP | WINDOW_STYLE(0x00C0_0000) | WS_SYSMENU, // WS_CAPTION | WS_SYSMENU
            rc.left,
            rc.top,
            (rc.right - rc.left).max(1),
            (rc.bottom - rc.top).max(1),
            Some(owner),
            None,
            Some(instance),
            None,
        )
    }) else {
        return None;
    };

    let dark = palette.kind == ThemeKind::Dark;
    let hc = palette.kind == ThemeKind::HighContrast;
    let paper_brush = unsafe { CreateSolidBrush(palette.page) };
    let input_brush = unsafe { CreateSolidBrush(palette.input_bg) };
    let face_w: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
    let body_font = unsafe {
        CreateFontW(
            -sf(13),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            CLEARTYPE_QUALITY,
            0,
            PCWSTR(face_w.as_ptr()),
        )
    };
    apply_immersive_dark_titlebar(dlg, palette);

    let mut client = RECT::default();
    unsafe {
        let _ = GetClientRect(dlg, &mut client);
    }
    let cw = client.right - client.left;
    let ch = client.bottom - client.top;
    let margin = s(16);
    let inner_w = (cw - margin * 2).max(1);

    let cls_static: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let cls_edit: Vec<u16> = "EDIT\0".encode_utf16().collect();
    let cls_button: Vec<u16> = "BUTTON\0".encode_utf16().collect();
    let prompt_w: Vec<u16> = prompt.encode_utf16().chain(Some(0)).collect();
    let init_w: Vec<u16> = initial.encode_utf16().chain(Some(0)).collect();
    let ok_w: Vec<u16> = "OK\0".encode_utf16().collect();
    let cancel_w: Vec<u16> = "Cancel\0".encode_utf16().collect();

    let lbl = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_static.as_ptr()),
            PCWSTR(prompt_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WINDOW_STYLE(0x0080),
            margin,
            s(14),
            inner_w,
            sf(34).max(s(32)),
            Some(dlg),
            None,
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let mut ed_flags = ES_AUTOHSCROLL as u32;
    if is_password {
        ed_flags |= ES_PASSWORD as u32;
    }
    let edit_hwnd = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_edit.as_ptr()),
            PCWSTR(init_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | WINDOW_STYLE(ed_flags),
            margin,
            s(52),
            inner_w,
            sf(24).max(s(24)),
            Some(dlg),
            Some(HMENU(4601isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let btn_h = s(28).max(sf(26));
    let btn_y = ch - margin - btn_h;
    let btn_w = s(84);
    let gap = s(8);
    let ok_x = cw - margin - btn_w;
    let cancel_x = ok_x - gap - btn_w;

    let cancel_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(cancel_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_PUSHBUTTON as u32),
            cancel_x,
            btn_y,
            btn_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDCANCEL.0 as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };
    let ok_btn = unsafe {
        CreateWindowExW(
            Default::default(),
            PCWSTR(cls_button.as_ptr()),
            PCWSTR(ok_w.as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(BS_DEFPUSHBUTTON as u32),
            ok_x,
            btn_y,
            btn_w,
            btn_h,
            Some(dlg),
            Some(HMENU(IDOK.0 as isize as *mut _)),
            Some(instance),
            None,
        )
        .unwrap_or_default()
    };

    for ctrl in [lbl, edit_hwnd, cancel_btn, ok_btn] {
        if !ctrl.0.is_null() {
            unsafe {
                let _ = SendMessageW(
                    ctrl,
                    WM_SETFONT,
                    Some(WPARAM(body_font.0 as usize)),
                    Some(LPARAM(0)),
                );
            }
            if !hc {
                apply_control_theme(ctrl, dark);
            }
        }
    }
    if !edit_hwnd.0.is_null() {
        unsafe {
            let _ = SendMessageW(edit_hwnd, EM_SETSEL_MSG, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
    }

    let state = InputDlgState {
        palette: *palette,
        paper_brush,
        input_brush,
        accepted: Cell::new(false),
        done: Cell::new(false),
    };
    unsafe {
        SetWindowLongPtrW(dlg, GWLP_USERDATA, &state as *const InputDlgState as isize);
    }
    let was_enabled = !owner.0.is_null() && unsafe { IsWindowEnabled(owner).as_bool() };
    if !owner.0.is_null() {
        unsafe {
            let _ = EnableWindow(owner, false);
        }
    }
    unsafe {
        let _ = ShowWindow(dlg, SW_SHOWNORMAL);
        let _ = SetForegroundWindow(dlg);
        if !edit_hwnd.0.is_null() {
            let _ = SetFocus(Some(edit_hwnd));
        }
    }

    let mut msg = MSG::default();
    while !state.done.get() {
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0).0 };
        if ret <= 0 {
            if ret == 0 {
                unsafe {
                    PostQuitMessage(msg.wParam.0 as i32);
                }
            }
            break;
        }
        if !unsafe { IsDialogMessageW(dlg, &msg).as_bool() } {
            unsafe {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    let result = if state.accepted.get() {
        Some(get_window_text_string(edit_hwnd))
    } else {
        None
    };
    if was_enabled {
        unsafe {
            let _ = EnableWindow(owner, true);
        }
    }
    unsafe {
        SetWindowLongPtrW(dlg, GWLP_USERDATA, 0);
        let _ = DestroyWindow(dlg);
        if !owner.0.is_null() && IsWindow(Some(owner)).as_bool() {
            let _ = SetForegroundWindow(owner);
        }
        for obj in [
            HGDIOBJ(paper_brush.0),
            HGDIOBJ(input_brush.0),
            HGDIOBJ(body_font.0),
        ] {
            if !obj.0.is_null() {
                let _ = DeleteObject(obj);
            }
        }
    }
    result
}

fn locations_equal_ci(a: &Location, b: &Location) -> bool {
    match (a, b) {
        (Location::ThisPc, Location::ThisPc) => true,
        (Location::RecycleBin, Location::RecycleBin) => true,
        (Location::FsPath(pa), Location::FsPath(pb)) => {
            eq_ignore_ascii_case_u16(pa.as_slice(), pb.as_slice())
        }
        (
            Location::Archive {
                archive: aa,
                inner: ia,
            },
            Location::Archive {
                archive: ab,
                inner: ib,
            },
        ) => eq_ignore_ascii_case_u16(aa.as_slice(), ab.as_slice()) && ia.eq_ignore_ascii_case(ib),
        _ => false,
    }
}

fn picker_badge_for_candidate(
    c: &PickerCandidate,
    child_dir_keys: &HashSet<String>,
) -> &'static str {
    match c.source {
        PickerSourceKind::TypedPath => "Path",
        PickerSourceKind::OpenTab => "Open tab",
        PickerSourceKind::Pin => "Pinned",
        PickerSourceKind::Parent => {
            if child_dir_keys.contains(&c.detail.to_lowercase()) {
                "Folder"
            } else {
                "Ancestor"
            }
        }
        PickerSourceKind::Recent => "Recent",
    }
}
